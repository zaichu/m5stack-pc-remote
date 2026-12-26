mod alexa;
mod push;

#[cfg(target_arch = "wasm32")]
mod entry;

pub use alexa::*;
pub use push::*;

#[cfg(test)]
mod tests {
    use super::*;
    use alexa_command::{AlexaCommand, WS_ALLOWED_SKEW_SECS, WS_METHOD, WS_PATH};
    use base64::Engine as _;
    use pc_remote_signing::sign_request as sign_request_result;

    const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";
    const TIMESTAMP: i64 = 1_700_000_000;
    const NONCE: &str = "ws-nonce-1";
    const SKILL_SECRET: &str = "replace-with-alexa-worker-secret";

    #[test]
    fn parse_put_body_accepts_the_three_commands() {
        for command in AlexaCommand::ALL {
            let body = format!(r#"{{"command":"{}"}}"#, command.as_str());
            assert_eq!(parse_put_body(body.as_bytes()), Ok(command));
        }
    }

    #[test]
    fn parse_put_body_rejects_unknown_command() {
        assert_eq!(
            parse_put_body(br#"{"command":"sleep"}"#),
            Err(PutError::UnknownCommand)
        );
        assert_eq!(
            parse_put_body(br#"{"command":"WAKE"}"#),
            Err(PutError::UnknownCommand)
        );
        assert_eq!(
            parse_put_body(br#"{"command":""}"#),
            Err(PutError::UnknownCommand)
        );
    }

    #[test]
    fn parse_put_body_rejects_malformed_input() {
        assert_eq!(parse_put_body(b"not json"), Err(PutError::InvalidJson));
        assert_eq!(parse_put_body(b""), Err(PutError::InvalidJson));
        assert_eq!(
            parse_put_body(br#"{"command":"wake","extra":1}"#),
            Err(PutError::InvalidJson)
        );
        assert_eq!(parse_put_body(br"{}"), Err(PutError::InvalidJson));
    }

    #[test]
    fn parse_put_body_rejects_oversized_body() {
        let big = vec![b'x'; MAX_BODY_BYTES + 1];
        assert_eq!(parse_put_body(&big), Err(PutError::BodyTooLarge));
    }

    #[test]
    fn bearer_authorization_needs_exact_secret() {
        let header = format!("Bearer {SKILL_SECRET}");
        assert!(is_bearer_authorized(&header, SKILL_SECRET));
        assert!(!is_bearer_authorized(
            "Bearer wrong-secret-value",
            SKILL_SECRET
        ));
        assert!(!is_bearer_authorized(SKILL_SECRET, SKILL_SECRET));
        assert!(!is_bearer_authorized("", SKILL_SECRET));
        assert!(!is_bearer_authorized("Bearer ", SKILL_SECRET));
    }

    #[test]
    fn nonce_syntax_matches_bridge_rules() {
        assert!(is_nonce_syntax_ok("abc-XYZ_0.9"));
        assert!(!is_nonce_syntax_ok(""));
        assert!(!is_nonce_syntax_ok("has space"));
        assert!(!is_nonce_syntax_ok("slash/ok"));
        assert!(!is_nonce_syntax_ok(&"x".repeat(65)));
        assert!(is_nonce_syntax_ok(&"x".repeat(64)));
    }

    #[test]
    fn alexa_cert_url_allows_only_amazon_echo_path() {
        assert!(alexa_cert_url_ok(
            "https://s3.amazonaws.com/echo.api/echo-api-cert.pem"
        ));
        assert!(!alexa_cert_url_ok(
            "http://s3.amazonaws.com/echo.api/echo-api-cert.pem"
        ));
        assert!(!alexa_cert_url_ok(
            "https://s3.amazonaws.com.evil.example.com/echo.api/cert.pem"
        ));
        assert!(!alexa_cert_url_ok(
            "https://s3.amazonaws.com/other/cert.pem"
        ));
        assert!(alexa_cert_url_ok(
            "https://s3.amazonaws.com:443/echo.api/cert.pem"
        ));
        assert!(!alexa_cert_url_ok(
            "https://s3.amazonaws.com/echo.api/cert.pem?x=1"
        ));
        assert!(!alexa_cert_url_ok("not a url"));
        assert!(alexa_cert_url_ok(
            "https://S3.AMAZONAWS.COM/echo.api/cert.pem"
        ));
    }

    #[test]
    fn alexa_request_freshness_matches_documented_skew() {
        use time::format_description::well_known::Rfc3339;
        let base = "2026-12-12T00:00:00Z";
        let now = time::OffsetDateTime::parse(base, &Rfc3339)
            .unwrap()
            .unix_timestamp();
        assert_eq!(alexa_request_time(base, now), Some(now));
        for skew in [ALEXA_TIMESTAMP_SKEW_SECS, -ALEXA_TIMESTAMP_SKEW_SECS] {
            assert_eq!(alexa_request_time(base, now + skew), Some(now));
            assert_eq!(alexa_request_time(base, now + skew + skew.signum()), None);
        }
        assert_eq!(
            alexa_request_time("2026-12-12T09:00:00+09:00", now),
            Some(now)
        );
        assert_eq!(alexa_request_time("not a timestamp", now), None);
    }

    #[test]
    fn alexa_plan_routes_intents_to_commands_and_speech() {
        let (store, speech) = plan_alexa("LaunchRequest", None, None);
        assert_eq!(store, None);
        assert!(!speech.end_session);

        let (store, speech) = plan_alexa("IntentRequest", Some("WakeIntent"), None);
        assert_eq!(store, Some(AlexaCommand::Wake));
        assert!(speech.end_session);
        assert_eq!(speech.pending, None);

        let (store, speech) = plan_alexa("IntentRequest", Some("ShutdownIntent"), None);
        assert_eq!(store, None);
        assert_eq!(speech.pending, Some("shutdown".to_string()));
        assert!(!speech.end_session);

        let (store, speech) = plan_alexa("IntentRequest", Some("RebootIntent"), None);
        assert_eq!(store, None);
        assert_eq!(speech.pending, Some("reboot".to_string()));
        assert!(!speech.end_session);
    }

    #[test]
    fn alexa_plan_repeats_confirmation_instead_of_executing() {
        let (store, speech) = plan_alexa("IntentRequest", Some("ShutdownIntent"), Some("shutdown"));
        assert_eq!(store, None);
        assert_eq!(speech.pending, Some("shutdown".to_string()));
        assert!(!speech.end_session);

        let (store, speech) = plan_alexa("IntentRequest", Some("RebootIntent"), Some("reboot"));
        assert_eq!(store, None);
        assert_eq!(speech.pending, Some("reboot".to_string()));
        assert!(!speech.end_session);
    }

    #[test]
    fn alexa_plan_executes_pending_only_on_yes() {
        let (store, speech) =
            plan_alexa("IntentRequest", Some("AMAZON.YesIntent"), Some("shutdown"));
        assert_eq!(store, Some(AlexaCommand::Shutdown));
        assert!(speech.end_session);

        let (store, speech) = plan_alexa("IntentRequest", Some("AMAZON.YesIntent"), Some("reboot"));
        assert_eq!(store, Some(AlexaCommand::Reboot));
        assert!(speech.end_session);

        let (store, speech) = plan_alexa("IntentRequest", Some("AMAZON.YesIntent"), None);
        assert_eq!(store, None);
        assert_eq!(speech.text, "何も予約されていません。");

        let (store, speech) =
            plan_alexa("IntentRequest", Some("AMAZON.NoIntent"), Some("shutdown"));
        assert_eq!(store, None);
        assert_eq!(speech.text, "キャンセルしました。");
    }

    #[test]
    fn alexa_response_json_carries_session_pending() {
        let (_, speech) = plan_alexa("IntentRequest", Some("ShutdownIntent"), None);
        let raw = alexa_response_json(&speech);
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["version"], "1.0");
        assert_eq!(value["response"]["shouldEndSession"], false);
        assert_eq!(
            value["response"]["outputSpeech"]["text"],
            "パソコンをシャットダウンします。よろしいですか。"
        );
        assert_eq!(value["sessionAttributes"]["pending"], "shutdown");

        let (_, speech) = plan_alexa("IntentRequest", Some("WakeIntent"), None);
        let value: serde_json::Value = serde_json::from_str(&alexa_response_json(&speech)).unwrap();
        assert_eq!(value["response"]["shouldEndSession"], true);
        assert!(value.get("sessionAttributes").is_none());

        let (store, speech) = plan_alexa("SessionEndedRequest", None, None);
        assert_eq!(store, None);
        let value: serde_json::Value = serde_json::from_str(&alexa_response_json(&speech)).unwrap();
        assert!(value["response"].get("outputSpeech").is_none());
    }

    #[test]
    fn parse_alexa_request_reads_intent_session_and_skill() {
        let body = serde_json::json!({
            "version": "1.0",
            "session": { "attributes": { "pending": "shutdown" } },
            "context": {
                "System": { "application": { "applicationId": "amzn1.ask.skill.123" } },
            },
            "request": {
                "type": "IntentRequest",
                "requestId": "id",
                "timestamp": "2026-12-12T00:00:00Z",
                "intent": { "name": "AMAZON.YesIntent" },
            },
        });
        let view = parse_alexa_request(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(view.request_id, "id");
        assert_eq!(view.request_type, "IntentRequest");
        assert_eq!(view.intent_name, Some("AMAZON.YesIntent".to_string()));
        assert_eq!(view.timestamp, "2026-12-12T00:00:00Z");
        assert_eq!(view.session_pending, Some("shutdown".to_string()));
        assert_eq!(view.application_id, Some("amzn1.ask.skill.123".to_string()));
    }

    #[test]
    fn confirmed_operations_keep_distinct_request_ids() {
        let parse = |id| {
            let body = serde_json::json!({
                "session": { "attributes": { "pending": "reboot" } },
                "request": {
                    "type": "IntentRequest",
                    "requestId": id,
                    "timestamp": "2026-12-12T00:00:00Z",
                    "intent": { "name": "AMAZON.YesIntent" }
                }
            });
            parse_alexa_request(&serde_json::to_vec(&body).unwrap())
        };
        assert_ne!(
            parse(Some("first")).unwrap(),
            parse(Some("second")).unwrap()
        );
        for id in [None, Some(""), Some(" ")] {
            assert_eq!(parse(id), Err(AlexaParseError::UnknownShape));
        }
    }

    fn run_ready<T>(future: impl Future<Output = T>) -> T {
        use std::task::{Context, Poll, Waker};
        match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("unexpected pending operation"),
        }
    }

    #[test]
    fn alexa_does_not_send_if_storage_fails() {
        let mut recent = std::collections::BTreeMap::new();
        let result = run_ready(deliver_alexa_once(
            &mut recent,
            "id",
            TIMESTAMP,
            true,
            async |_| Err(()),
            || panic!(),
        ));
        assert!(result.is_err());
    }

    #[test]
    fn alexa_skips_storage_when_disconnected() {
        let mut recent = std::collections::BTreeMap::new();
        let result = run_ready(deliver_alexa_once(
            &mut recent,
            "id",
            TIMESTAMP,
            false,
            async |_| Err(()),
            || panic!(),
        ));
        assert_eq!(result, Ok((false, 0)));
    }

    #[test]
    fn alexa_replay_acknowledges_success_without_sending_again() {
        let mut recent = std::collections::BTreeMap::new();
        let mut send = |id, now| {
            run_ready(deliver_alexa_once(
                &mut recent,
                id,
                now,
                true,
                async |_| Ok::<_, ()>(()),
                || 1,
            ))
            .unwrap()
        };
        assert_eq!(send("first", TIMESTAMP), (true, 1));
        assert_eq!(send("second", TIMESTAMP), (true, 1));
        assert_eq!(send("first", TIMESTAMP + 1), (true, 0));
        let last_valid = TIMESTAMP + 2 * ALEXA_TIMESTAMP_SKEW_SECS;
        assert_eq!(send("first", last_valid), (true, 0));
        assert_eq!(send("first", last_valid + 1), (true, 1));
        assert!(!recent.contains_key("second"));
    }

    #[test]
    fn alexa_retries_until_a_socket_accepts_the_message() {
        let mut recent = std::collections::BTreeMap::new();
        let mut writes = Vec::new();
        let mut sends = 0;
        let mut attempt = |now, count| {
            run_ready(deliver_alexa_once(
                &mut recent,
                "id",
                now,
                true,
                async |ids| {
                    writes.push(ids.contains_key("id"));
                    Ok::<_, ()>(())
                },
                || {
                    sends += 1;
                    count
                },
            ))
            .unwrap()
        };
        assert_eq!(attempt(TIMESTAMP, 0), (false, 0));
        assert_eq!(attempt(TIMESTAMP + 1, 1), (true, 1));
        assert_eq!(attempt(TIMESTAMP + 2, 1), (true, 0));
        assert_eq!(sends, 2);
        assert_eq!(writes, [true, false, true]);
    }

    #[test]
    fn skill_id_check_needs_exact_match() {
        assert!(is_skill_allowed(
            Some("amzn1.ask.skill.123"),
            "amzn1.ask.skill.123"
        ));
        assert!(!is_skill_allowed(
            Some("amzn1.ask.skill.999"),
            "amzn1.ask.skill.123"
        ));
        assert!(!is_skill_allowed(None, "amzn1.ask.skill.123"));
        assert!(!is_skill_allowed(Some("amzn1.ask.skill.123"), ""));
    }

    #[test]
    fn parse_alexa_request_rejects_broken_shapes() {
        assert_eq!(
            parse_alexa_request(b"not json"),
            Err(AlexaParseError::InvalidJson)
        );
        assert_eq!(
            parse_alexa_request(br#"{"version":"1.0"}"#),
            Err(AlexaParseError::UnknownShape)
        );
        assert_eq!(
            parse_alexa_request(br#"{"request":{"type":""}}"#),
            Err(AlexaParseError::UnknownShape)
        );
    }

    #[test]
    fn parse_leaf_pem_reads_first_certificate_block() {
        let params =
            rcgen::CertificateParams::new(vec!["echo-api.amazon.com".to_string()]).unwrap();
        let pem = params
            .self_signed(&RsaTestSigner::generate())
            .unwrap()
            .pem();
        assert!(parse_leaf_pem(&pem).is_some());
        assert_eq!(parse_leaf_pem("not pem"), None);
        assert_eq!(parse_leaf_pem(""), None);
        assert_eq!(parse_leaf_pem(&pem.replace("CERTIFICATE", "FOO")), None);
    }

    #[test]
    fn decode_alexa_signature_accepts_standard_base64() {
        let raw = b"test-signature-bytes";
        let encoded = base64::prelude::BASE64_STANDARD.encode(raw);
        assert_eq!(decode_alexa_signature(&encoded), Some(raw.to_vec()));
        assert_eq!(decode_alexa_signature("!!!"), None);
    }

    fn rsa_test_key() -> rsa::PrivateKey {
        rsa::PrivateKey::new(&mut rand::rngs::SysRng, 1024).unwrap()
    }

    fn rsa_test_public_der(private: &rsa::PrivateKey) -> Vec<u8> {
        rsa::pkcs1::EncodeRsaPublicKey::to_pkcs1_der(&private.to_public_key())
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    struct RsaTestSigner {
        key: rsa::PrivateKey,
        public_der: Vec<u8>,
    }

    impl RsaTestSigner {
        fn generate() -> Self {
            let key = rsa_test_key();
            let public_der = rsa_test_public_der(&key);
            Self { key, public_der }
        }
    }

    impl rcgen::PublicKeyData for RsaTestSigner {
        fn der_bytes(&self) -> &[u8] {
            &self.public_der
        }

        fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
            &rcgen::PKCS_RSA_SHA256
        }
    }

    impl rcgen::SigningKey for RsaTestSigner {
        fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
            self.key
                .pkcs1v15_sign::<rsa::sha2::Sha256>(msg)
                .map_err(|_| rcgen::Error::RingUnspecified)
        }
    }

    fn rsa_test_cert(sans: Vec<String>) -> Vec<u8> {
        let params = rcgen::CertificateParams::new(sans).unwrap();
        let cert = params.self_signed(&RsaTestSigner::generate()).unwrap();
        cert.der().to_vec()
    }

    #[test]
    fn alexa_signature_verifies_rsa_sha256_over_body() {
        let private = rsa_test_key();
        let public_der = rsa_test_public_der(&private);
        let body = br#"{"version":"1.0"}"#;
        let signature = private.pkcs1v15_sign::<sha2::Sha256>(body).unwrap();
        assert!(verify_alexa_signature(
            &public_der,
            body,
            signature.as_ref()
        ));
        assert!(!verify_alexa_signature(
            &public_der,
            b"tampered",
            signature.as_ref()
        ));
        assert!(!verify_alexa_signature(&public_der, body, b"bogus"));
        assert!(!verify_alexa_signature(b"bogus", body, signature.as_ref()));
    }

    #[test]
    fn leaf_cert_check_accepts_fresh_rsa_cert_with_san() {
        let private = rsa_test_key();
        let public_der = rsa_test_public_der(&private);
        let params = rcgen::CertificateParams::new(vec!["echo-api.amazon.com".to_string()]);
        let params = params.unwrap();
        let signer = RsaTestSigner {
            key: private,
            public_der: public_der.clone(),
        };
        let cert = params.self_signed(&signer).unwrap();
        let der = cert.der().to_vec();
        assert_eq!(leaf_cert_rsa_public_key(&der, TIMESTAMP), Some(public_der));
        assert_eq!(leaf_cert_rsa_public_key(b"bogus", TIMESTAMP), None);
        let bare = rsa_test_cert(Vec::new());
        assert_eq!(leaf_cert_rsa_public_key(&bare, TIMESTAMP), None);
        let other = rsa_test_cert(vec!["other.example.com".to_string()]);
        assert_eq!(leaf_cert_rsa_public_key(&other, TIMESTAMP), None);
    }

    #[test]
    fn leaf_cert_check_rejects_expired_cert() {
        let private = rsa_test_key();
        let public_der = rsa_test_public_der(&private);
        let mut params =
            rcgen::CertificateParams::new(vec!["echo-api.amazon.com".to_string()]).unwrap();
        params.not_after = time::OffsetDateTime::from_unix_timestamp(1_000_000).unwrap();
        let signer = RsaTestSigner {
            key: private,
            public_der,
        };
        let cert = params.self_signed(&signer).unwrap();
        let der = cert.der().to_vec();
        assert_eq!(leaf_cert_rsa_public_key(&der, TIMESTAMP), None);
    }

    fn sign_ws(timestamp: i64, nonce: &str) -> String {
        sign_request_result(SECRET, WS_METHOD, WS_PATH, timestamp, nonce, b"")
            .expect("test HMAC initialization succeeds")
    }

    #[test]
    fn ws_signature_binds_method_and_path() {
        let signature = sign_ws(TIMESTAMP, NONCE);
        assert!(verify_ws_signature(SECRET, TIMESTAMP, NONCE, &signature));
        assert!(!verify_ws_signature(
            b"wrong-secret-wrong-secret-wrong12",
            TIMESTAMP,
            NONCE,
            &signature
        ));
        assert!(!verify_ws_signature(
            SECRET,
            TIMESTAMP,
            "other-nonce",
            &signature
        ));
        assert!(!verify_ws_signature(SECRET, TIMESTAMP, NONCE, "not-hex"));
        let reboot = sign_request_result(SECRET, "POST", "/reboot", TIMESTAMP, NONCE, b"")
            .expect("test HMAC initialization succeeds");
        assert!(!verify_ws_signature(SECRET, TIMESTAMP, NONCE, &reboot));
    }

    #[test]
    fn ws_auth_rejects_bad_timestamp_nonce_and_signature() {
        let signature = sign_ws(TIMESTAMP, NONCE);
        assert!(is_ws_auth_valid(
            SECRET, TIMESTAMP, NONCE, &signature, TIMESTAMP
        ));
        assert!(!is_ws_auth_valid(
            SECRET,
            TIMESTAMP - WS_ALLOWED_SKEW_SECS - 1,
            NONCE,
            &sign_ws(TIMESTAMP - WS_ALLOWED_SKEW_SECS - 1, NONCE),
            TIMESTAMP
        ));
        assert!(!is_ws_auth_valid(
            SECRET,
            TIMESTAMP,
            "bad nonce",
            &signature,
            TIMESTAMP
        ));
        assert!(!is_ws_auth_valid(
            SECRET, TIMESTAMP, NONCE, "not-hex", TIMESTAMP
        ));
        assert!(!is_ws_auth_valid(
            b"wrong-secret-wrong-secret-wrong12",
            TIMESTAMP,
            NONCE,
            &signature,
            TIMESTAMP
        ));
    }

    #[test]
    fn ws_query_parsing_reads_auth_parts() {
        let signature = sign_ws(TIMESTAMP, NONCE);
        let query = format!("timestamp={TIMESTAMP}&nonce={NONCE}&signature={signature}");
        assert_eq!(
            parse_ws_query(&query),
            Some((TIMESTAMP, NONCE.to_string(), signature))
        );
        assert_eq!(parse_ws_query("timestamp=1&nonce=a"), None);
        assert_eq!(parse_ws_query(""), None);
        assert_eq!(parse_ws_query("timestamp=bad&nonce=a&signature=b"), None);
    }

    #[test]
    fn delayed_request_does_not_get_a_fresh_timestamp_when_forwarded() {
        let now = TIMESTAMP + 31;
        let created_at = alexa_request_time("2023-11-14T22:13:20Z", now).unwrap();
        assert_eq!(push_message(AlexaCommand::Shutdown, created_at, now), None);
    }

    #[test]
    fn push_message_round_trips_through_push_parser() {
        for command in AlexaCommand::ALL {
            let raw = push_message(command, TIMESTAMP, TIMESTAMP + 30).unwrap();
            let pending = alexa_command::parse_push_message(raw.as_bytes())
                .expect("push message keeps push shape");
            assert_eq!(pending.command, command);
            assert_eq!(pending.created_at, TIMESTAMP);
        }
    }

    #[test]
    fn ws_upgrade_rejects_before_touching_old_connections() {
        assert!(ws_authenticated(true, true));
        assert!(!ws_authenticated(true, false));
        assert!(!ws_authenticated(false, true));
        assert!(!ws_authenticated(false, false));
        assert_eq!(
            decide_ws_upgrade(ws_authenticated(true, false), true),
            WsUpgrade::Reject
        );
        assert_eq!(decide_ws_upgrade(false, false), WsUpgrade::Reject);
        assert_eq!(decide_ws_upgrade(false, true), WsUpgrade::Reject);
        assert_eq!(decide_ws_upgrade(true, false), WsUpgrade::AcceptFresh);
        assert_eq!(decide_ws_upgrade(true, true), WsUpgrade::AcceptReplace);
    }

    #[test]
    fn not_connected_speech_reports_remote_state() {
        let speech = not_connected_speech();
        assert_eq!(speech.text, NOT_CONNECTED_TEXT);
        assert!(speech.text.contains("つながっていません"));
        assert!(speech.end_session);
        assert_eq!(speech.pending, None);
        assert_eq!(speech.reprompt, None);
    }

    #[test]
    fn send_without_device_ack_only_reports_dispatch() {
        for (intent, pending) in [
            ("WakeIntent", None),
            ("AMAZON.YesIntent", Some("shutdown")),
            ("AMAZON.YesIntent", Some("reboot")),
        ] {
            let (planned, speech) = plan_alexa("IntentRequest", Some(intent), pending);
            let reply = decide_push_reply(planned, true, speech);
            assert!(reply.text.contains("送信"), "{}", reply.text);
        }
    }

    #[test]
    fn push_reply_keeps_success_or_reports_not_connected() {
        let (_, prompt) = plan_alexa("IntentRequest", Some("ShutdownIntent"), None);
        assert_eq!(
            decide_push_reply(None, false, prompt.clone()).text,
            prompt.text
        );

        let (_, success) = plan_alexa("IntentRequest", Some("WakeIntent"), None);
        assert_eq!(
            decide_push_reply(Some(AlexaCommand::Wake), true, success.clone()).text,
            success.text
        );

        let speech = decide_push_reply(Some(AlexaCommand::Wake), false, success.clone());
        assert_eq!(speech.text, NOT_CONNECTED_TEXT);
        assert!(speech.end_session);

        let (_, confirm) = plan_alexa("IntentRequest", Some("AMAZON.YesIntent"), Some("shutdown"));
        let speech = decide_push_reply(Some(AlexaCommand::Shutdown), false, confirm.clone());
        assert_eq!(speech.text, NOT_CONNECTED_TEXT);
        assert!(speech.end_session);
    }

    #[test]
    fn auto_response_uses_ping_pong() {
        assert_eq!(
            ws_auto_response(),
            (alexa_command::WS_PING_TEXT, alexa_command::WS_PONG_TEXT)
        );
    }
}
