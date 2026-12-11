use alexa_command::{
    AlexaCommand, PendingCommand, TAKE_METHOD, TAKE_PATH, bearer_matches, is_expired,
};

pub const KV_BINDING: &str = "ALEXA_COMMANDS";
pub const KV_KEY_PENDING: &str = "pending-command";
pub const NONCE_KEY_PREFIX: &str = "nonce:";
pub const MAX_BODY_BYTES: usize = 256;
pub const STORE_TTL_SECS: u64 = 180;
pub const NONCE_TTL_SECS: u64 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutError {
    BodyTooLarge,
    InvalidJson,
    UnknownCommand,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PutBody {
    command: String,
}

pub fn parse_put_body(body: &[u8]) -> Result<AlexaCommand, PutError> {
    if body.len() > MAX_BODY_BYTES {
        return Err(PutError::BodyTooLarge);
    }
    let parsed: PutBody = serde_json::from_slice(body).map_err(|_| PutError::InvalidJson)?;
    AlexaCommand::parse(&parsed.command).ok_or(PutError::UnknownCommand)
}

pub fn is_bearer_authorized(header_value: &str, secret: &str) -> bool {
    match header_value.trim().strip_prefix("Bearer ") {
        Some(token) => bearer_matches(token, secret),
        None => false,
    }
}

pub fn is_nonce_syntax_ok(nonce: &str) -> bool {
    let bytes = nonce.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_' || *b == b'.')
}

pub fn verify_take_signature(
    secret: &[u8],
    timestamp: i64,
    nonce: &str,
    signature_hex: &str,
) -> bool {
    pc_remote_signing::verify_signature(
        secret,
        TAKE_METHOD,
        TAKE_PATH,
        timestamp,
        nonce,
        b"",
        signature_hex,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakeDecision {
    Empty,
    Expired,
    Hit(PendingCommand),
}

pub fn decide_take(stored_json: Option<&str>, now: i64) -> TakeDecision {
    let Some(raw) = stored_json else {
        return TakeDecision::Empty;
    };
    let Ok(pending) = serde_json::from_str::<PendingCommand>(raw) else {
        return TakeDecision::Expired;
    };
    if is_expired(pending.created_at, now) {
        TakeDecision::Expired
    } else {
        TakeDecision::Hit(pending)
    }
}

pub fn encode_pending(command: AlexaCommand, created_at: i64) -> String {
    serde_json::to_string(&PendingCommand {
        command,
        created_at,
    })
    .unwrap_or_default()
}

#[cfg(target_arch = "wasm32")]
mod entry {
    use super::*;
    use alexa_command::is_timestamp_fresh;
    use worker::{Context, Env, Method, Request, Response, Result, event};

    const SKILL_SECRET_BINDING: &str = "ALEXA_WORKER_SECRET";
    const BRIDGE_SECRET_BINDING: &str = "BRIDGE_SHARED_SECRET";

    #[event(fetch)]
    pub async fn fetch(mut req: Request, env: Env, _ctx: Context) -> Result<Response> {
        if req.path() != TAKE_PATH {
            return Response::error("not found", 404);
        }
        match req.method() {
            Method::Post => handle_put(&mut req, &env).await,
            Method::Get => handle_take(&req, &env).await,
            _ => Response::error("method not allowed", 405),
        }
    }

    async fn now_unix(env: &Env) -> i64 {
        let _ = env;
        (worker::Date::now().as_millis() / 1000) as i64
    }

    async fn handle_put(req: &mut Request, env: &Env) -> Result<Response> {
        let secret = env.secret(SKILL_SECRET_BINDING)?.to_string();
        let authorized = req
            .headers()
            .get("authorization")
            .ok()
            .flatten()
            .is_some_and(|value| is_bearer_authorized(&value, &secret));
        if !authorized {
            return Response::error("unauthorized", 401);
        }
        let body = req.text().await?;
        let command = match parse_put_body(body.as_bytes()) {
            Ok(command) => command,
            Err(_) => return Response::error("bad request", 400),
        };
        let now = now_unix(env).await;
        env.kv(KV_BINDING)?
            .put(KV_KEY_PENDING, encode_pending(command, now))?
            .expiration_ttl(STORE_TTL_SECS)
            .execute()
            .await?;
        Response::from_json(&serde_json::json!({ "ok": true }))
    }

    async fn handle_take(req: &Request, env: &Env) -> Result<Response> {
        let headers = req.headers();
        let timestamp = headers
            .get("x-timestamp")?
            .and_then(|value| value.trim().parse::<i64>().ok());
        let nonce = headers
            .get("x-nonce")?
            .map(|value| value.trim().to_string());
        let signature = headers
            .get("x-signature")?
            .map(|value| value.trim().to_string());
        let (timestamp, nonce, signature) = match (timestamp, nonce, signature) {
            (Some(timestamp), Some(nonce), Some(signature)) => (timestamp, nonce, signature),
            _ => return Response::error("unauthorized", 401),
        };
        if !is_nonce_syntax_ok(&nonce) {
            return Response::error("unauthorized", 401);
        }
        let now = now_unix(env).await;
        if !is_timestamp_fresh(timestamp, now) {
            return Response::error("unauthorized", 401);
        }
        let bridge_secret = env.secret(BRIDGE_SECRET_BINDING)?.to_string();
        if !verify_take_signature(bridge_secret.as_bytes(), timestamp, &nonce, &signature) {
            return Response::error("unauthorized", 401);
        }
        let kv = env.kv(KV_BINDING)?;
        let nonce_key = format!("{NONCE_KEY_PREFIX}{nonce}");
        if kv.get(nonce_key.as_str()).text().await?.is_some() {
            return Response::error("unauthorized", 401);
        }
        kv.put(nonce_key.as_str(), "1")?
            .expiration_ttl(NONCE_TTL_SECS)
            .execute()
            .await?;
        match decide_take(kv.get(KV_KEY_PENDING).text().await?.as_deref(), now) {
            TakeDecision::Hit(pending) => {
                kv.delete(KV_KEY_PENDING).await?;
                Response::from_json(&serde_json::json!({
                    "command": pending.command.as_str(),
                    "created_at": pending.created_at,
                }))
            }
            TakeDecision::Expired => {
                kv.delete(KV_KEY_PENDING).await?;
                Response::from_json(&serde_json::json!({ "command": null }))
            }
            TakeDecision::Empty => Response::from_json(&serde_json::json!({ "command": null })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pc_remote_signing::sign_request as sign_request_result;

    const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";
    const TIMESTAMP: i64 = 1_700_000_000;
    const NONCE: &str = "take-nonce-1";
    const SKILL_SECRET: &str = "replace-with-alexa-worker-secret";

    fn sign_take(timestamp: i64, nonce: &str, body: &[u8]) -> String {
        sign_request_result(SECRET, TAKE_METHOD, TAKE_PATH, timestamp, nonce, body)
            .expect("test HMAC initialization succeeds")
    }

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
        assert_eq!(parse_put_body(br#"{}"#), Err(PutError::InvalidJson));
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
    fn take_signature_binds_method_path_and_body() {
        let signature = sign_take(TIMESTAMP, NONCE, b"");
        assert!(verify_take_signature(SECRET, TIMESTAMP, NONCE, &signature));
        assert!(!verify_take_signature(
            b"wrong-secret-wrong-secret-wrong12",
            TIMESTAMP,
            NONCE,
            &signature
        ));
        assert!(!verify_take_signature(
            SECRET,
            TIMESTAMP,
            "other-nonce",
            &signature
        ));
        assert!(!verify_take_signature(
            SECRET,
            TIMESTAMP,
            NONCE,
            &sign_take(TIMESTAMP, NONCE, b"{}")
        ));
        assert!(!verify_take_signature(SECRET, TIMESTAMP, NONCE, "not-hex"));
    }

    #[test]
    fn take_signature_rejects_reused_bridge_signatures() {
        let reboot = sign_request_result(SECRET, "POST", "/reboot", TIMESTAMP, NONCE, b"")
            .expect("test HMAC initialization succeeds");
        assert!(!verify_take_signature(SECRET, TIMESTAMP, NONCE, &reboot));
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
    fn decide_take_returns_fresh_command() {
        let stored = encode_pending(AlexaCommand::Wake, TIMESTAMP);
        assert_eq!(
            decide_take(Some(&stored), TIMESTAMP + 10),
            TakeDecision::Hit(PendingCommand {
                command: AlexaCommand::Wake,
                created_at: TIMESTAMP,
            })
        );
    }

    #[test]
    fn decide_take_reports_empty_when_missing() {
        assert_eq!(decide_take(None, TIMESTAMP), TakeDecision::Empty);
    }

    #[test]
    fn decide_take_reports_expired_for_old_or_broken_values() {
        let stored = encode_pending(AlexaCommand::Shutdown, TIMESTAMP);
        assert_eq!(
            decide_take(Some(&stored), TIMESTAMP + 61),
            TakeDecision::Expired
        );
        assert_eq!(
            decide_take(Some("not json"), TIMESTAMP),
            TakeDecision::Expired
        );
        assert_eq!(
            decide_take(Some(r#"{"command":"wake"}"#), TIMESTAMP),
            TakeDecision::Expired
        );
    }
}
