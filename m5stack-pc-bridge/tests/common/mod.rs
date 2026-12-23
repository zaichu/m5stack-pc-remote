use m5stack_pc_bridge::app_config::AgentConfig;
use pc_remote_signing::sign_request as sign_request_result;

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
