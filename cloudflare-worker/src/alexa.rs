use alexa_command::AlexaCommand;
use std::collections::BTreeMap;

pub const ALEXA_PATH: &str = "/alexa";
pub const NOT_CONNECTED_TEXT: &str = "PCリモコンにつながっていません。";
pub const MAX_ALEXA_BODY_BYTES: usize = 8192;
pub const ALEXA_TIMESTAMP_SKEW_SECS: i64 = 150;
// 未来側の許容限界で受けた署名は、過去側の限界まで再送できる。
pub const ALEXA_DELIVERY_TTL_SECS: i64 = 2 * ALEXA_TIMESTAMP_SKEW_SECS + 1;

pub async fn deliver_alexa_once<E>(
    recent: &mut BTreeMap<String, i64>,
    request_id: &str,
    now: i64,
    connected: bool,
    mut save: impl AsyncFnMut(&BTreeMap<String, i64>) -> Result<(), E>,
    send: impl FnOnce() -> usize,
) -> Result<(bool, usize), E> {
    recent.retain(|_, expires_at| *expires_at > now);
    if recent.contains_key(request_id) {
        return Ok((true, 0));
    }
    if !connected {
        return Ok((false, 0));
    }
    recent.insert(request_id.to_owned(), now + ALEXA_DELIVERY_TTL_SECS);
    save(recent).await?;
    let count = send();
    if count == 0 {
        recent.remove(request_id);
        save(recent).await?;
    }
    Ok((count > 0, count))
}

pub fn not_connected_speech() -> AlexaSpeech {
    AlexaSpeech {
        text: NOT_CONNECTED_TEXT.to_string(),
        reprompt: None,
        pending: None,
        end_session: true,
    }
}

pub fn decide_push_reply(
    planned: Option<AlexaCommand>,
    delivered: bool,
    speech: AlexaSpeech,
) -> AlexaSpeech {
    match (planned, delivered) {
        (None, _) | (Some(_), true) => speech,
        (Some(_), false) => not_connected_speech(),
    }
}

pub fn alexa_cert_url_ok(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return false;
    }
    if parsed.host_str() != Some("s3.amazonaws.com") {
        return false;
    }
    if parsed.port().is_some() {
        return false;
    }
    if !parsed.path().starts_with("/echo.api/") {
        return false;
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return false;
    }
    true
}

pub fn alexa_request_time(timestamp_rfc3339: &str, now_unix: i64) -> Option<i64> {
    use time::format_description::well_known::Rfc3339;
    let timestamp = time::OffsetDateTime::parse(timestamp_rfc3339, &Rfc3339)
        .ok()?
        .unix_timestamp();
    (now_unix.abs_diff(timestamp) <= ALEXA_TIMESTAMP_SKEW_SECS.unsigned_abs()).then_some(timestamp)
}

pub fn decode_alexa_signature(value: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::prelude::BASE64_STANDARD.decode(value.trim()).ok()
}

pub fn verify_alexa_signature(public_key_pkcs1_der: &[u8], body: &[u8], signature: &[u8]) -> bool {
    use rsa::pkcs1::DecodeRsaPublicKey;
    let Ok(public_key) = rsa::PublicKey::from_pkcs1_der(public_key_pkcs1_der) else {
        return false;
    };
    public_key
        .pkcs1v15_verify::<sha2::Sha256>(body, signature)
        .is_ok()
}

pub fn leaf_cert_rsa_public_key(cert_der: &[u8], now_unix: i64) -> Option<Vec<u8>> {
    use x509_parser::prelude::*;
    let (_, cert) = X509Certificate::from_der(cert_der).ok()?;
    let now = ASN1Time::from_timestamp(now_unix).ok()?;
    if !cert.validity().is_valid_at(now) {
        return None;
    }
    let has_alexa_san = cert
        .subject_alternative_name()
        .ok()
        .flatten()
        .is_some_and(|san| {
            san.value.general_names.iter().any(|name| {
                matches!(name, GeneralName::DNSName(dns)
                    if AsRef::<str>::as_ref(dns) == "echo-api.amazon.com")
            })
        });
    if !has_alexa_san {
        return None;
    }
    let spki = &cert.tbs_certificate.subject_pki;
    if spki.algorithm.algorithm.to_id_string() != "1.2.840.113549.1.1.1" {
        return None;
    }
    Some(spki.subject_public_key.data.as_ref().to_vec())
}

pub fn parse_leaf_pem(chain_pem: &str) -> Option<Vec<u8>> {
    let first = pem::parse(chain_pem).ok()?;
    if first.tag() != "CERTIFICATE" {
        return None;
    }
    Some(first.into_contents())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlexaParseError {
    InvalidJson,
    UnknownShape,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlexaView {
    pub request_id: String,
    pub request_type: String,
    pub intent_name: Option<String>,
    pub timestamp: String,
    pub session_pending: Option<String>,
    pub application_id: Option<String>,
}

pub fn is_skill_allowed(request_application_id: Option<&str>, expected: &str) -> bool {
    match request_application_id {
        Some(actual) => !expected.is_empty() && actual == expected,
        None => false,
    }
}

pub fn parse_alexa_request(body: &[u8]) -> Result<AlexaView, AlexaParseError> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| AlexaParseError::InvalidJson)?;
    let request_type = value
        .pointer("/request/type")
        .and_then(|entry| entry.as_str())
        .ok_or(AlexaParseError::UnknownShape)?
        .to_string();
    if request_type.is_empty() {
        return Err(AlexaParseError::UnknownShape);
    }
    let request_id = value
        .pointer("/request/requestId")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or(AlexaParseError::UnknownShape)?
        .to_string();
    let timestamp = value
        .pointer("/request/timestamp")
        .and_then(|entry| entry.as_str())
        .ok_or(AlexaParseError::UnknownShape)?
        .to_string();
    let intent_name = value
        .pointer("/request/intent/name")
        .and_then(|entry| entry.as_str())
        .map(str::to_string);
    let session_pending = value
        .pointer("/session/attributes/pending")
        .and_then(|entry| entry.as_str())
        .map(str::to_string);
    let application_id = value
        .pointer("/context/System/application/applicationId")
        .and_then(|entry| entry.as_str())
        .map(str::to_string);
    Ok(AlexaView {
        request_id,
        request_type,
        intent_name,
        timestamp,
        session_pending,
        application_id,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlexaSpeech {
    pub text: String,
    pub reprompt: Option<String>,
    pub pending: Option<String>,
    pub end_session: bool,
}

fn end_session(text: &str) -> AlexaSpeech {
    AlexaSpeech {
        text: text.to_string(),
        reprompt: None,
        pending: None,
        end_session: true,
    }
}

fn ask_confirm(text: &str, reprompt: &str, pending: &str) -> AlexaSpeech {
    AlexaSpeech {
        text: text.to_string(),
        reprompt: Some(reprompt.to_string()),
        pending: Some(pending.to_string()),
        end_session: false,
    }
}

pub fn plan_alexa(
    request_type: &str,
    intent_name: Option<&str>,
    pending: Option<&str>,
) -> (Option<AlexaCommand>, AlexaSpeech) {
    if request_type == "LaunchRequest" {
        return (
            None,
            AlexaSpeech {
                text: "パソコンリモコンです。起動、シャットダウン、再起動ができます。".to_string(),
                reprompt: Some("起動、シャットダウン、再起動のどれにしますか。".to_string()),
                pending: None,
                end_session: false,
            },
        );
    }
    if request_type == "SessionEndedRequest" {
        return (
            None,
            AlexaSpeech {
                text: String::new(),
                reprompt: None,
                pending: None,
                end_session: true,
            },
        );
    }
    if request_type != "IntentRequest" {
        return (
            None,
            AlexaSpeech {
                text: "すみません、聞き取れませんでした。".to_string(),
                reprompt: Some("起動、シャットダウン、再起動のどれにしますか。".to_string()),
                pending: None,
                end_session: false,
            },
        );
    }
    match intent_name {
        Some("WakeIntent") => (
            Some(AlexaCommand::Wake),
            end_session("パソコンの起動指示を送信しました。"),
        ),
        Some("ShutdownIntent") => (
            None,
            ask_confirm(
                "パソコンをシャットダウンします。よろしいですか。",
                "シャットダウンしますか。はいかいいえで答えてください。",
                "shutdown",
            ),
        ),
        Some("RebootIntent") => (
            None,
            ask_confirm(
                "パソコンを再起動します。よろしいですか。",
                "再起動しますか。はいかいいえで答えてください。",
                "reboot",
            ),
        ),
        Some("AMAZON.YesIntent") => match pending {
            Some("shutdown") => (
                Some(AlexaCommand::Shutdown),
                end_session("パソコンのシャットダウン指示を送信しました。"),
            ),
            Some("reboot") => (
                Some(AlexaCommand::Reboot),
                end_session("パソコンの再起動指示を送信しました。"),
            ),
            _ => (None, end_session("何も予約されていません。")),
        },
        Some("AMAZON.NoIntent") => (None, end_session("キャンセルしました。")),
        Some("AMAZON.CancelIntent" | "AMAZON.StopIntent") => {
            (None, end_session("わかりました。"))
        }
        Some("AMAZON.HelpIntent") => (
            None,
            AlexaSpeech {
                text: "パソコンをつけて、消して、再起動して、と言ってください。消すときと再起動するときは確認します。"
                    .to_string(),
                reprompt: Some("起動、シャットダウン、再起動のどれにしますか。".to_string()),
                pending: None,
                end_session: false,
            },
        ),
        _ => (
            None,
            AlexaSpeech {
                text: "すみません、聞き取れませんでした。".to_string(),
                reprompt: Some("起動、シャットダウン、再起動のどれにしますか。".to_string()),
                pending: None,
                end_session: false,
            },
        ),
    }
}

pub fn alexa_response_json(speech: &AlexaSpeech) -> String {
    let mut response = serde_json::json!({
        "version": "1.0",
        "response": {
            "shouldEndSession": speech.end_session,
        },
    });
    if !speech.text.is_empty() {
        response["response"]["outputSpeech"] = serde_json::json!({
            "type": "PlainText",
            "text": speech.text,
        });
    }
    if let Some(reprompt) = &speech.reprompt {
        response["response"]["reprompt"] = serde_json::json!({
            "outputSpeech": { "type": "PlainText", "text": reprompt },
        });
    }
    if let Some(pending) = &speech.pending {
        response["sessionAttributes"] = serde_json::json!({ "pending": pending });
    }
    serde_json::to_string(&response).unwrap_or_default()
}
