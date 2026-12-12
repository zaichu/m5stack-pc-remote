use std::error::Error;
use std::time::Duration;

use embedded_svc::http::Method;
use embedded_svc::http::client::Client as HttpClient;
use esp_idf_svc::http::client::{Configuration as HttpConfiguration, EspHttpConnection};

use crate::app_config::AppConfig;
use crate::bridge_client;
use crate::telegram::{HttpsLock, lock_https};

pub const POLL_INTERVAL: Duration = Duration::from_secs(alexa_command::TAKE_POLL_INTERVAL_SECS);
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_MAX_BYTES: usize = alexa_command::TAKE_RESPONSE_MAX_BYTES;

pub fn is_configured(config: &AppConfig) -> bool {
    !config.alexa_worker_url.trim().is_empty()
}

pub fn take_url(base: &str) -> Option<String> {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.is_empty() || !trimmed.starts_with("https://") {
        return None;
    }
    Some(format!("{}{}", trimmed, alexa_command::TAKE_PATH))
}

pub fn fetch_pending(
    config: &AppConfig,
    https: &HttpsLock,
) -> Result<Option<alexa_command::PendingCommand>, Box<dyn Error>> {
    let Some(url) = take_url(&config.alexa_worker_url) else {
        return Ok(None);
    };
    let timestamp = bridge_client::unix_now()?;
    let request_nonce = bridge_client::nonce();
    let signature = bridge_client::request_signature(
        config.bridge_shared_secret.as_bytes(),
        alexa_command::TAKE_METHOD,
        alexa_command::TAKE_PATH,
        timestamp,
        &request_nonce,
        b"",
    )?;
    let timestamp_text = timestamp.to_string();
    let headers = [
        (bridge_client::HEADER_TIMESTAMP, timestamp_text.as_str()),
        (bridge_client::HEADER_NONCE, request_nonce.as_str()),
        (bridge_client::HEADER_SIGNATURE, signature.as_str()),
    ];
    let body = {
        let _guard = lock_https(https);
        let mut client = HttpClient::wrap(EspHttpConnection::new(&HttpConfiguration {
            crt_bundle_attach: Some(esp_idf_sys::esp_crt_bundle_attach),
            timeout: Some(FETCH_TIMEOUT),
            ..Default::default()
        })?);
        let request = client.request(Method::Get, &url, &headers)?;
        let mut response = request.submit()?;
        if response.status() != 200 {
            return Err(format!("alexa take failed: {}", response.status()).into());
        }
        let mut body = Vec::new();
        let mut chunk = [0u8; 256];
        loop {
            let read = response.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            if body.len() + read > RESPONSE_MAX_BYTES {
                return Ok(None);
            }
            body.extend_from_slice(&chunk[..read]);
        }
        body
    };
    Ok(alexa_command::parse_take_response(&body, timestamp as i64))
}
