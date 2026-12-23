#![allow(dead_code)]

use axum::{body::Body, http::Request};
use m5stack_pc_bridge::app_config::AgentConfig;
use pc_remote_signing::sign_request as sign_request_result;
use time::OffsetDateTime;

pub const SECRET: &[u8] = b"local-development-secret";

pub fn sign_request(
    secret: &[u8],
    method: &str,
    path: &str,
    timestamp: i64,
    nonce: &str,
    body: &[u8],
) -> String {
    sign_request_result(secret, method, path, timestamp, nonce, body)
        .expect("test HMAC initialization succeeds")
}

pub fn config() -> AgentConfig {
    AgentConfig {
        bind: "127.0.0.1:0".to_string(),
        shared_secret: "local-development-secret".to_string(),
        allowed_skew_seconds: 60,
        dry_run: true,
        telegram_bot_token: None,
        telegram_chat_id: None,
    }
}

pub fn config_nondry() -> AgentConfig {
    AgentConfig {
        dry_run: false,
        ..config()
    }
}

pub fn signed_post(path: &str, nonce: &str, body: &str) -> Request<Body> {
    let timestamp = OffsetDateTime::now_utc().unix_timestamp();
    let signature = sign_request(SECRET, "POST", path, timestamp, nonce, body.as_bytes());

    Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .header("x-timestamp", timestamp.to_string())
        .header("x-nonce", nonce)
        .header("x-signature", signature)
        .body(Body::from(body.to_owned()))
        .unwrap()
}

pub fn signed_get(path: &str, nonce: &str) -> Request<Body> {
    let timestamp = OffsetDateTime::now_utc().unix_timestamp();
    let signature = sign_request(SECRET, "GET", path, timestamp, nonce, b"");

    Request::builder()
        .method("GET")
        .uri(path)
        .header("x-timestamp", timestamp.to_string())
        .header("x-nonce", nonce)
        .header("x-signature", signature)
        .body(Body::empty())
        .unwrap()
}
