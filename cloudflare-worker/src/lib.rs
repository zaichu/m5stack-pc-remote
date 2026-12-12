#[cfg(target_arch = "wasm32")]
use alexa_command::PUT_PATH;
use alexa_command::{AlexaCommand, TAKE_METHOD, TAKE_PATH, bearer_matches};

pub const DB_BINDING: &str = "COMMANDS_DB";
pub const ALEXA_PATH: &str = "/alexa";
pub const MAX_BODY_BYTES: usize = 256;
pub const MAX_ALEXA_BODY_BYTES: usize = 8192;
pub const ALEXA_TIMESTAMP_SKEW_SECS: i64 = 150;
pub const ALEXA_CERT_CACHE_SECS: i64 = 86400;
pub const NONCE_KEEP_SECS: i64 = 600;

pub const SQL_UPSERT_PENDING: &str = "INSERT INTO pending_command (id, command, created_at) VALUES (1, ?1, ?2) ON CONFLICT (id) DO UPDATE SET command = excluded.command, created_at = excluded.created_at";
pub const SQL_CLEANUP_EXPIRED: &str =
    "DELETE FROM pending_command WHERE id = 1 AND created_at < ?1";
pub const SQL_TAKE_PENDING: &str =
    "DELETE FROM pending_command WHERE id = 1 RETURNING command, created_at";
pub const SQL_FIND_NONCE: &str = "SELECT 1 FROM seen_nonces WHERE nonce = ?1";
pub const SQL_INSERT_NONCE: &str = "INSERT INTO seen_nonces (nonce, created_at) VALUES (?1, ?2)";
pub const SQL_CLEANUP_NONCES: &str = "DELETE FROM seen_nonces WHERE created_at < ?1";
pub const SQL_FIND_CERT: &str = "SELECT pem, fetched_at FROM alexa_certs WHERE url = ?1";
pub const SQL_UPSERT_CERT: &str = "INSERT INTO alexa_certs (url, pem, fetched_at) VALUES (?1, ?2, ?3) ON CONFLICT (url) DO UPDATE SET pem = excluded.pem, fetched_at = excluded.fetched_at";

pub const TRUSTED_CHAIN_CA_SPKI_SHA256: &str =
    "25b41b506e4930952823a6eb9f1d31def645ea38a5c6c6a96d71957e384df058";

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

pub fn alexa_request_fresh(timestamp_rfc3339: &str, now_unix: i64) -> bool {
    use time::format_description::well_known::Rfc3339;
    let Ok(moment) = time::OffsetDateTime::parse(timestamp_rfc3339, &Rfc3339) else {
        return false;
    };
    now_unix.abs_diff(moment.unix_timestamp()) <= ALEXA_TIMESTAMP_SKEW_SECS.unsigned_abs()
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

pub fn verify_alexa_signature_legacy(
    public_key_pkcs1_der: &[u8],
    body: &[u8],
    signature: &[u8],
) -> bool {
    use rsa::pkcs1::DecodeRsaPublicKey;
    let Ok(public_key) = rsa::PublicKey::from_pkcs1_der(public_key_pkcs1_der) else {
        return false;
    };
    public_key
        .pkcs1v15_verify::<sha1::Sha1>(body, signature)
        .is_ok()
}

pub const fn d1_int(value: i64) -> f64 {
    value as f64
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

pub const fn cert_cache_fresh(fetched_at: i64, now_unix: i64) -> bool {
    now_unix.saturating_sub(fetched_at) <= ALEXA_CERT_CACHE_SECS
}

pub fn root_spki_sha256_hex(root_spki_der: &[u8]) -> String {
    use rsa::sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(root_spki_der);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
        hex.push(char::from_digit(u32::from(byte & 0x0f), 16).unwrap_or('0'));
    }
    hex
}

pub fn verify_cert_chain(
    chain_der: &[Vec<u8>],
    trusted_spki_sha256_hex: &str,
    now_unix: i64,
) -> Option<Vec<u8>> {
    use x509_parser::prelude::*;
    if chain_der.is_empty() {
        return None;
    }
    let mut certs = Vec::with_capacity(chain_der.len());
    for der in chain_der {
        let (_, cert) = X509Certificate::from_der(der).ok()?;
        certs.push(cert);
    }
    let now = ASN1Time::from_timestamp(now_unix).ok()?;
    for cert in &certs {
        if !cert.validity().is_valid_at(now) {
            return None;
        }
    }
    for pair in certs.windows(2) {
        if !cert_signed_by(&pair[0], &pair[1]) {
            return None;
        }
    }
    for (depth, issuer) in certs.iter().enumerate().skip(1) {
        let constraints = issuer.basic_constraints().ok()??;
        if !constraints.value.ca {
            return None;
        }
        if let Some(limit) = constraints.value.path_len_constraint {
            let below = depth.saturating_sub(1);
            if u32::try_from(below).is_ok_and(|below| limit < below) {
                return None;
            }
        }
        if issuer
            .key_usage()
            .ok()?
            .is_some_and(|usage| !usage.value.key_cert_sign())
        {
            return None;
        }
    }
    let trusted = certs.iter().skip(1).any(|cert| {
        let spki: &[u8] = cert.tbs_certificate.subject_pki.raw;
        root_spki_sha256_hex(spki) == trusted_spki_sha256_hex
    });
    if !trusted {
        return None;
    }
    Some(chain_der[0].clone())
}

fn cert_signed_by(
    child: &x509_parser::certificate::X509Certificate<'_>,
    issuer: &x509_parser::certificate::X509Certificate<'_>,
) -> bool {
    let issuer_spki = &issuer.tbs_certificate.subject_pki;
    if issuer_spki.algorithm.algorithm.to_id_string() != "1.2.840.113549.1.1.1" {
        return false;
    }
    let public_key = issuer_spki.subject_public_key.data.as_ref();
    let signed: &[u8] = child.tbs_certificate.as_ref();
    let signature = child.signature_value.data.as_ref();
    match child.signature_algorithm.algorithm.to_id_string().as_str() {
        "1.2.840.113549.1.1.11" => verify_alexa_signature(public_key, signed, signature),
        "1.2.840.113549.1.1.5" => verify_alexa_signature_legacy(public_key, signed, signature),
        _ => false,
    }
}

pub fn parse_chain_pems(chain_pem: &str) -> Vec<Vec<u8>> {
    pem::parse_many(chain_pem)
        .unwrap_or_default()
        .into_iter()
        .filter(|block| block.tag() == "CERTIFICATE")
        .map(|block| block.into_contents())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlexaParseError {
    InvalidJson,
    UnknownShape,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlexaView {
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
            end_session("パソコンを起動します。"),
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
                end_session("パソコンをシャットダウンします。"),
            ),
            Some("reboot") => (
                Some(AlexaCommand::Reboot),
                end_session("パソコンを再起動します。"),
            ),
            _ => (None, end_session("何も予約されていません。")),
        },
        Some("AMAZON.NoIntent") => (None, end_session("キャンセルしました。")),
        Some("AMAZON.CancelIntent") | Some("AMAZON.StopIntent") => {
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

#[cfg(target_arch = "wasm32")]
mod entry {
    use super::*;
    use alexa_command::{COMMAND_TTL_SECS, is_timestamp_fresh};
    use worker::wasm_bindgen::JsValue;
    use worker::{Context, Env, Fetch, Method, Request, Response, Result, Url, event};

    const SKILL_SECRET_BINDING: &str = "ALEXA_WORKER_SECRET";
    const BRIDGE_SECRET_BINDING: &str = "BRIDGE_SHARED_SECRET";
    const SKILL_ID_BINDING: &str = "ALEXA_SKILL_ID";

    fn now_unix() -> i64 {
        (worker::Date::now().as_millis() / 1000) as i64
    }

    #[derive(serde::Deserialize)]
    struct TakenRow {
        command: String,
        created_at: i64,
    }

    #[derive(serde::Deserialize)]
    struct CertRow {
        pem: String,
        fetched_at: i64,
    }

    #[event(fetch)]
    pub async fn fetch(req: Request, env: Env, _ctx: Context) -> Result<Response> {
        let path = req.path();
        match (req.method(), path.as_str()) {
            (Method::Post, PUT_PATH) => handle_put(req, &env).await,
            (Method::Get, TAKE_PATH) => handle_take(&req, &env).await,
            (Method::Post, ALEXA_PATH) => handle_alexa(req, &env).await,
            _ => Response::error("not found", 404),
        }
    }

    async fn handle_put(mut req: Request, env: &Env) -> Result<Response> {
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
        env.d1(DB_BINDING)?
            .prepare(SQL_UPSERT_PENDING)
            .bind(&[
                JsValue::from(command.as_str()),
                JsValue::from(d1_int(now_unix())),
            ])?
            .run()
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
        let now = now_unix();
        if !is_timestamp_fresh(timestamp, now) {
            return Response::error("unauthorized", 401);
        }
        let bridge_secret = env.secret(BRIDGE_SECRET_BINDING)?.to_string();
        if !verify_take_signature(bridge_secret.as_bytes(), timestamp, &nonce, &signature) {
            return Response::error("unauthorized", 401);
        }
        let db = env.d1(DB_BINDING)?;
        if db
            .prepare(SQL_FIND_NONCE)
            .bind(&[JsValue::from(nonce.as_str())])?
            .first::<serde_json::Value>(None)
            .await?
            .is_some()
        {
            return Response::error("unauthorized", 401);
        }
        db.prepare(SQL_INSERT_NONCE)
            .bind(&[JsValue::from(nonce.as_str()), JsValue::from(d1_int(now))])?
            .run()
            .await?;
        db.prepare(SQL_CLEANUP_EXPIRED)
            .bind(&[JsValue::from(d1_int(now - COMMAND_TTL_SECS))])?
            .run()
            .await?;
        db.prepare(SQL_CLEANUP_NONCES)
            .bind(&[JsValue::from(d1_int(now - NONCE_KEEP_SECS))])?
            .run()
            .await?;
        match db.prepare(SQL_TAKE_PENDING).first::<TakenRow>(None).await? {
            Some(row) => Response::from_json(&serde_json::json!({
                "command": row.command,
                "created_at": row.created_at,
            })),
            None => Response::from_json(&serde_json::json!({ "command": null })),
        }
    }

    async fn handle_alexa(mut req: Request, env: &Env) -> Result<Response> {
        let headers = req.headers();
        let signature_256 = headers
            .get("signature-256")?
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let signature_legacy = headers
            .get("signature")?
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let cert_url = headers
            .get("signaturecertchainurl")?
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let (signature, use_sha256, cert_url) = match (signature_256, signature_legacy, cert_url) {
            (Some(signature), _, Some(cert_url)) => (signature, true, cert_url),
            (None, Some(signature), Some(cert_url)) => (signature, false, cert_url),
            _ => return Response::error("bad request", 400),
        };
        if !alexa_cert_url_ok(&cert_url) {
            return Response::error("bad request", 400);
        }
        let body = req.text().await?;
        if body.len() > MAX_ALEXA_BODY_BYTES {
            return Response::error("bad request", 400);
        }
        let view = match parse_alexa_request(body.as_bytes()) {
            Ok(view) => view,
            Err(_) => return Response::error("bad request", 400),
        };
        let now = now_unix();
        if !alexa_request_fresh(&view.timestamp, now) {
            return Response::error("bad request", 400);
        }
        let skill_id = env.secret(SKILL_ID_BINDING)?.to_string();
        if !is_skill_allowed(view.application_id.as_deref(), &skill_id) {
            return Response::error("bad request", 400);
        }
        let Some(signature) = decode_alexa_signature(&signature) else {
            return Response::error("bad request", 400);
        };
        let Some(chain) = cached_or_fetch_chain(env, &cert_url, now).await? else {
            return Response::error("bad request", 400);
        };
        let Some(leaf_der) = verify_cert_chain(&chain, TRUSTED_CHAIN_CA_SPKI_SHA256, now) else {
            return Response::error("bad request", 400);
        };
        let Some(public_key) = leaf_cert_rsa_public_key(&leaf_der, now) else {
            return Response::error("bad request", 400);
        };
        let verified = if use_sha256 {
            verify_alexa_signature(&public_key, body.as_bytes(), &signature)
        } else {
            verify_alexa_signature_legacy(&public_key, body.as_bytes(), &signature)
        };
        if !verified {
            return Response::error("bad request", 400);
        }
        let (store, speech) = plan_alexa(
            &view.request_type,
            view.intent_name.as_deref(),
            view.session_pending.as_deref(),
        );
        if let Some(command) = store {
            env.d1(DB_BINDING)?
                .prepare(SQL_UPSERT_PENDING)
                .bind(&[JsValue::from(command.as_str()), JsValue::from(d1_int(now))])?
                .run()
                .await?;
        }
        let json: serde_json::Value =
            serde_json::from_str(&alexa_response_json(&speech)).unwrap_or_default();
        Response::from_json(&json)
    }

    async fn cached_or_fetch_chain(
        env: &Env,
        cert_url: &str,
        now: i64,
    ) -> Result<Option<Vec<Vec<u8>>>> {
        let db = env.d1(DB_BINDING)?;
        if let Some(row) = db
            .prepare(SQL_FIND_CERT)
            .bind(&[JsValue::from(cert_url)])?
            .first::<CertRow>(None)
            .await?
            && cert_cache_fresh(row.fetched_at, now)
        {
            let cached = parse_chain_pems(&row.pem);
            if !cached.is_empty() {
                return Ok(Some(cached));
            }
        }
        let parsed = match Url::parse(cert_url) {
            Ok(url) => url,
            Err(_) => return Ok(None),
        };
        let text = Fetch::Url(parsed).send().await?.text().await?;
        let chain = parse_chain_pems(&text);
        if chain.is_empty() {
            return Ok(None);
        }
        db.prepare(SQL_UPSERT_CERT)
            .bind(&[
                JsValue::from(cert_url),
                JsValue::from(text.as_str()),
                JsValue::from(d1_int(now)),
            ])?
            .run()
            .await?;
        Ok(Some(chain))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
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
        assert!(alexa_request_fresh(base, now));
        assert!(alexa_request_fresh(base, now + ALEXA_TIMESTAMP_SKEW_SECS));
        assert!(!alexa_request_fresh(
            base,
            now + ALEXA_TIMESTAMP_SKEW_SECS + 1
        ));
        assert!(!alexa_request_fresh(
            base,
            now - ALEXA_TIMESTAMP_SKEW_SECS - 1
        ));
        assert!(alexa_request_fresh("2026-12-12T09:00:00+09:00", now));
        assert!(!alexa_request_fresh("not a timestamp", now));
    }

    #[test]
    fn alexa_plan_routes_intents_to_commands_and_speech() {
        let (store, speech) = plan_alexa("LaunchRequest", None, None);
        assert_eq!(store, None);
        assert!(!speech.end_session);

        let (store, speech) = plan_alexa("IntentRequest", Some("WakeIntent"), None);
        assert_eq!(store, Some(AlexaCommand::Wake));
        assert_eq!(speech.text, "パソコンを起動します。");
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
        assert_eq!(view.request_type, "IntentRequest");
        assert_eq!(view.intent_name, Some("AMAZON.YesIntent".to_string()));
        assert_eq!(view.timestamp, "2026-12-12T00:00:00Z");
        assert_eq!(view.session_pending, Some("shutdown".to_string()));
        assert_eq!(view.application_id, Some("amzn1.ask.skill.123".to_string()));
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
    fn d1_int_keeps_unix_timestamps_exact() {
        assert_eq!(d1_int(1_700_000_000), 1_700_000_000.0);
        assert_eq!(d1_int(0), 0.0);
        assert_eq!(d1_int(9_007_199_254_740_991), 9_007_199_254_740_991.0);
    }

    #[test]
    fn root_spki_hash_is_stable_hex() {
        let first = root_spki_sha256_hex(b"root-a");
        let second = root_spki_sha256_hex(b"root-a");
        assert_eq!(first, second);
        assert_eq!(first.len(), 64);
        assert_ne!(first, root_spki_sha256_hex(b"root-b"));
    }

    #[test]
    fn parse_chain_pems_reads_every_certificate_block() {
        let first = rsa_test_cert_pem(vec!["a.example.com".to_string()]);
        let second = rsa_test_cert_pem(vec!["b.example.com".to_string()]);
        let chain = parse_chain_pems(&format!("{first}\n{second}"));
        assert_eq!(chain.len(), 2);
        assert!(parse_chain_pems("not pem").is_empty());
        assert!(parse_chain_pems("").is_empty());
    }

    fn rsa_test_spki_der(private: &rsa::PrivateKey) -> Vec<u8> {
        use rsa::pkcs8::EncodePublicKey;
        EncodePublicKey::to_public_key_der(&private.to_public_key())
            .unwrap()
            .as_bytes()
            .to_vec()
    }

    fn rsa_test_cert_pem(sans: Vec<String>) -> String {
        let params = rcgen::CertificateParams::new(sans).unwrap();
        params
            .self_signed(&RsaTestSigner::generate())
            .unwrap()
            .pem()
    }

    fn rsa_test_ca(
        sans: Vec<String>,
        path_len: Option<u8>,
        usages: Vec<rcgen::KeyUsagePurpose>,
    ) -> (Vec<u8>, Vec<u8>, rcgen::Issuer<'static, RsaTestSigner>) {
        let key = rsa_test_key();
        let public_der = rsa_test_public_der(&key);
        let spki = rsa_test_spki_der(&key);
        let signer = RsaTestSigner { key, public_der };
        let mut params = rcgen::CertificateParams::new(sans).unwrap();
        params.is_ca = match path_len {
            Some(limit) => rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(limit)),
            None => rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained),
        };
        params.key_usages = usages;
        let der = params.self_signed(&signer).unwrap().der().to_vec();
        let issuer = rcgen::Issuer::new(params, signer);
        (der, spki, issuer)
    }

    fn ca_usages() -> Vec<rcgen::KeyUsagePurpose> {
        use rcgen::KeyUsagePurpose::*;
        vec![DigitalSignature, KeyCertSign, CrlSign]
    }

    fn rsa_test_leaf(
        issuer: &rcgen::Issuer<RsaTestSigner>,
        sans: Vec<String>,
    ) -> (Vec<u8>, RsaTestSigner) {
        let signer = RsaTestSigner::generate();
        let params = rcgen::CertificateParams::new(sans).unwrap();
        let der = params.signed_by(&signer, issuer).unwrap().der().to_vec();
        (der, signer)
    }

    #[test]
    fn cert_chain_links_must_verify_against_pinned_ca() {
        let ca_usages = ca_usages();
        let (root_der, root_spki, root_issuer) = rsa_test_ca(
            vec!["root.example.com".to_string()],
            None,
            ca_usages.clone(),
        );
        let (leaf_der, _) = rsa_test_leaf(&root_issuer, vec!["echo-api.amazon.com".to_string()]);
        let trusted = root_spki_sha256_hex(&root_spki);
        let chain = [leaf_der.clone(), root_der.clone()];
        assert_eq!(
            verify_cert_chain(&chain, &trusted, TIMESTAMP),
            Some(leaf_der.clone())
        );

        assert_eq!(verify_cert_chain(&chain, "wrong", TIMESTAMP), None);

        let mut tampered = leaf_der.clone();
        tampered[10] ^= 0xff;
        assert_eq!(
            verify_cert_chain(&[tampered, root_der.clone()], &trusted, TIMESTAMP),
            None
        );

        assert_eq!(
            verify_cert_chain(&[root_der.clone(), leaf_der.clone()], &trusted, TIMESTAMP),
            None
        );

        assert_eq!(
            verify_cert_chain(std::slice::from_ref(&leaf_der), &trusted, TIMESTAMP),
            None
        );

        assert_eq!(verify_cert_chain(&[], &trusted, TIMESTAMP), None);
        assert_eq!(
            verify_cert_chain(&[b"bogus".to_vec()], &trusted, TIMESTAMP),
            None
        );
    }

    #[test]
    fn cert_chain_rejects_expired_leaf() {
        let (_, _, root_issuer) =
            rsa_test_ca(vec!["root.example.com".to_string()], None, ca_usages());
        let mut params =
            rcgen::CertificateParams::new(vec!["echo-api.amazon.com".to_string()]).unwrap();
        params.not_after = time::OffsetDateTime::from_unix_timestamp(1_000_000).unwrap();
        let signer = RsaTestSigner::generate();
        let leaf_der = params
            .signed_by(&signer, &root_issuer)
            .unwrap()
            .der()
            .to_vec();
        let (_, root_spki, _) =
            rsa_test_ca(vec!["root.example.com".to_string()], None, ca_usages());
        let trusted = root_spki_sha256_hex(&root_spki);
        assert_eq!(
            verify_cert_chain(std::slice::from_ref(&leaf_der), &trusted, TIMESTAMP),
            None
        );
    }

    #[test]
    fn cert_chain_rejects_non_ca_intermediate() {
        let (_, _, root_issuer) =
            rsa_test_ca(vec!["root.example.com".to_string()], None, ca_usages());
        let mid_signer = RsaTestSigner::generate();
        let mid_params =
            rcgen::CertificateParams::new(vec!["mid.example.com".to_string()]).unwrap();
        let mid_der = mid_params
            .signed_by(&mid_signer, &root_issuer)
            .unwrap()
            .der()
            .to_vec();
        let mid_issuer = rcgen::Issuer::new(mid_params, mid_signer);
        let (leaf_der, _) = rsa_test_leaf(&mid_issuer, vec!["echo-api.amazon.com".to_string()]);
        let (_, root_spki, _) =
            rsa_test_ca(vec!["root.example.com".to_string()], None, ca_usages());
        let trusted = root_spki_sha256_hex(&root_spki);
        assert_eq!(
            verify_cert_chain(&[leaf_der, mid_der], &trusted, TIMESTAMP),
            None
        );
    }

    #[test]
    fn cert_chain_rejects_issuer_without_key_cert_sign() {
        use rcgen::KeyUsagePurpose::*;
        let (_, _, root_issuer) = rsa_test_ca(
            vec!["root.example.com".to_string()],
            None,
            vec![DigitalSignature, CrlSign],
        );
        let (leaf_der, _) = rsa_test_leaf(&root_issuer, vec!["echo-api.amazon.com".to_string()]);
        let (_, root_spki, _) = rsa_test_ca(
            vec!["root.example.com".to_string()],
            None,
            vec![DigitalSignature, CrlSign],
        );
        let trusted = root_spki_sha256_hex(&root_spki);
        assert_eq!(
            verify_cert_chain(std::slice::from_ref(&leaf_der), &trusted, TIMESTAMP),
            None
        );
    }

    #[test]
    fn three_level_chain_verifies_against_pinned_intermediate() {
        let (root_der, _, root_issuer) =
            rsa_test_ca(vec!["root.example.com".to_string()], None, ca_usages());
        let inter_key = rsa_test_key();
        let inter_spki = rsa_test_spki_der(&inter_key);
        let inter_pkcs1 = rsa_test_public_der(&inter_key);
        let inter_signer = RsaTestSigner {
            key: inter_key,
            public_der: inter_pkcs1,
        };
        let mut inter_params =
            rcgen::CertificateParams::new(vec!["inter.example.com".to_string()]).unwrap();
        inter_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        inter_params.key_usages = ca_usages();
        let inter_der = inter_params
            .signed_by(&inter_signer, &root_issuer)
            .unwrap()
            .der()
            .to_vec();
        let inter_issuer = rcgen::Issuer::new(inter_params, inter_signer);

        let (leaf_der, _) = rsa_test_leaf(&inter_issuer, vec!["echo-api.amazon.com".to_string()]);

        let chain = [leaf_der.clone(), inter_der, root_der];
        let pin = root_spki_sha256_hex(&inter_spki);
        assert_eq!(verify_cert_chain(&chain, &pin, TIMESTAMP), Some(leaf_der));
        assert_eq!(verify_cert_chain(&chain, "wrong", TIMESTAMP), None);
    }

    #[test]
    fn cert_chain_rejects_path_len_violation() {
        let (_, _, root_issuer) =
            rsa_test_ca(vec!["root.example.com".to_string()], None, ca_usages());
        let mid_key = rsa_test_key();
        let mid_spki = rsa_test_spki_der(&mid_key);
        let mid_pkcs1 = rsa_test_public_der(&mid_key);
        let mid_signer = RsaTestSigner {
            key: mid_key,
            public_der: mid_pkcs1,
        };
        let mut mid_params =
            rcgen::CertificateParams::new(vec!["mid.example.com".to_string()]).unwrap();
        mid_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        mid_params.key_usages = ca_usages();
        let mid_der = mid_params
            .signed_by(&mid_signer, &root_issuer)
            .unwrap()
            .der()
            .to_vec();
        let mid_issuer = rcgen::Issuer::new(mid_params, mid_signer);

        let sub_key = rsa_test_key();
        let sub_pkcs1 = rsa_test_public_der(&sub_key);
        let sub_signer = RsaTestSigner {
            key: sub_key,
            public_der: sub_pkcs1,
        };
        let mut sub_params =
            rcgen::CertificateParams::new(vec!["sub.example.com".to_string()]).unwrap();
        sub_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        sub_params.key_usages = ca_usages();
        let sub_der = sub_params
            .signed_by(&sub_signer, &mid_issuer)
            .unwrap()
            .der()
            .to_vec();
        let sub_issuer = rcgen::Issuer::new(sub_params, sub_signer);

        let (leaf_der, _) = rsa_test_leaf(&sub_issuer, vec!["echo-api.amazon.com".to_string()]);
        let pin = root_spki_sha256_hex(&mid_spki);
        assert_eq!(
            verify_cert_chain(&[leaf_der, sub_der, mid_der], &pin, TIMESTAMP),
            None
        );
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
    fn cert_cache_freshness_matches_ttl() {
        assert!(cert_cache_fresh(1_000, 1_000 + ALEXA_CERT_CACHE_SECS));
        assert!(!cert_cache_fresh(1_000, 1_000 + ALEXA_CERT_CACHE_SECS + 1));
        assert!(cert_cache_fresh(2_000, 1_000));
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
    fn alexa_signature_legacy_verifies_rsa_sha1_over_body() {
        let private = rsa_test_key();
        let public_der = rsa_test_public_der(&private);
        let body = br#"{"version":"1.0"}"#;
        let signature = private.pkcs1v15_sign::<sha1::Sha1>(body).unwrap();
        assert!(verify_alexa_signature_legacy(
            &public_der,
            body,
            signature.as_ref()
        ));
        assert!(!verify_alexa_signature_legacy(
            &public_der,
            b"tampered",
            signature.as_ref()
        ));
        assert!(!verify_alexa_signature(
            &public_der,
            body,
            signature.as_ref()
        ));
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
}
