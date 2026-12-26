use alexa_command::{
    AlexaCommand, PUSH_DO_NAME, WS_ALLOWED_SKEW_SECS, WS_METHOD, WS_PATH, bearer_matches,
};

pub const DO_BINDING: &str = "PUSH_DO";
pub const PUSH_PATH: &str = "/push";
pub const MAX_BODY_BYTES: usize = 256;

pub const DO_NAME: &str = PUSH_DO_NAME;

pub fn verify_ws_signature(
    secret: &[u8],
    timestamp: i64,
    nonce: &str,
    signature_hex: &str,
) -> bool {
    pc_remote_signing::verify_signature(
        secret,
        WS_METHOD,
        WS_PATH,
        timestamp,
        nonce,
        b"",
        signature_hex,
    )
}

pub fn parse_ws_query(query: &str) -> Option<(i64, String, String)> {
    let mut timestamp = None;
    let mut nonce = None;
    let mut signature = None;
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "timestamp" => timestamp = value.trim().parse::<i64>().ok(),
            "nonce" => nonce = Some(value.into_owned()),
            "signature" => signature = Some(value.into_owned()),
            _ => {}
        }
    }
    match (timestamp, nonce, signature) {
        (Some(timestamp), Some(nonce), Some(signature))
            if !nonce.is_empty() && !signature.is_empty() =>
        {
            Some((timestamp, nonce, signature))
        }
        _ => None,
    }
}

pub fn is_ws_auth_valid(
    secret: &[u8],
    timestamp: i64,
    nonce: &str,
    signature_hex: &str,
    now: i64,
) -> bool {
    if now.abs_diff(timestamp) > WS_ALLOWED_SKEW_SECS.max(0).unsigned_abs() {
        return false;
    }
    if !is_nonce_syntax_ok(nonce) {
        return false;
    }
    verify_ws_signature(secret, timestamp, nonce, signature_hex)
}

pub fn push_message(command: AlexaCommand, created_at: i64, now: i64) -> Option<String> {
    alexa_command::command_is_fresh(created_at, now).then(|| {
        serde_json::json!({ "command": command.as_str(), "created_at": created_at }).to_string()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsUpgrade {
    Reject,
    AcceptFresh,
    AcceptReplace,
}

pub const fn ws_authenticated(signature_ok: bool, nonce_unused: bool) -> bool {
    signature_ok && nonce_unused
}

pub const fn decide_ws_upgrade(authenticated: bool, has_old: bool) -> WsUpgrade {
    if !authenticated {
        WsUpgrade::Reject
    } else if has_old {
        WsUpgrade::AcceptReplace
    } else {
        WsUpgrade::AcceptFresh
    }
}

pub const fn ws_auto_response() -> (&'static str, &'static str) {
    (alexa_command::WS_PING_TEXT, alexa_command::WS_PONG_TEXT)
}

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
