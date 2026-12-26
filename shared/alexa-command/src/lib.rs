use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlexaCommand {
    Wake,
    Shutdown,
    Reboot,
}

impl AlexaCommand {
    pub const ALL: [Self; 3] = [Self::Wake, Self::Shutdown, Self::Reboot];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wake => "wake",
            Self::Shutdown => "shutdown",
            Self::Reboot => "reboot",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "wake" => Some(Self::Wake),
            "shutdown" => Some(Self::Shutdown),
            "reboot" => Some(Self::Reboot),
            _ => None,
        }
    }
}

pub const PUT_METHOD: &str = "POST";
pub const PUT_PATH: &str = "/command";
pub const WS_METHOD: &str = "GET";
pub const WS_PATH: &str = "/ws";
pub const WS_ALLOWED_SKEW_SECS: i64 = 60;
pub const WS_PING_TEXT: &str = "ping";
pub const WS_PONG_TEXT: &str = "pong";
pub const PUSH_DO_NAME: &str = "m5stack";
pub const PUSH_MAX_BYTES: usize = 1024;
pub const WS_KEEPALIVE_SECS: u64 = 30;
pub const WS_RECONNECT_INITIAL_SECS: u64 = 5;
pub const WS_RECONNECT_MAX_SECS: u64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCommand {
    pub command: AlexaCommand,
    pub created_at: i64,
}

pub fn bearer_matches(provided: &str, expected: &str) -> bool {
    let (got, want) = (provided.as_bytes(), expected.as_bytes());
    if got.is_empty() || want.is_empty() || got.len() != want.len() {
        return false;
    }
    got.iter()
        .zip(want.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

pub fn parse_push_message(body: &[u8]) -> Option<PendingCommand> {
    if body.len() > PUSH_MAX_BYTES {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let command = match value.get("command") {
        Some(serde_json::Value::String(s)) => AlexaCommand::parse(s)?,
        _ => return None,
    };
    let created_at = match value.get("created_at") {
        Some(serde_json::Value::Number(n)) => n.as_i64()?,
        _ => return None,
    };
    Some(PendingCommand {
        command,
        created_at,
    })
}

pub const fn command_is_fresh(created_at: i64, now: i64) -> bool {
    created_at <= now && now.abs_diff(created_at) <= 30
}

pub fn should_execute(
    last: Option<PendingCommand>,
    next: PendingCommand,
    now: Option<i64>,
) -> bool {
    Some(next) != last && now.is_some_and(|now| command_is_fresh(next.created_at, now))
}

pub const fn next_reconnect_delay_secs(current_secs: u64) -> u64 {
    if current_secs >= WS_RECONNECT_MAX_SECS {
        WS_RECONNECT_MAX_SECS
    } else {
        let doubled = current_secs.saturating_mul(2);
        if doubled > WS_RECONNECT_MAX_SECS {
            WS_RECONNECT_MAX_SECS
        } else {
            doubled
        }
    }
}

pub fn ws_url(base: &str, timestamp: i64, nonce: &str, signature: &str) -> Option<String> {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.is_empty() || nonce.is_empty() || signature.is_empty() {
        return None;
    }
    let ws_base = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if trimmed.starts_with("wss://") {
        trimmed.to_string()
    } else {
        return None;
    };
    Some(format!(
        "{ws_base}{WS_PATH}?timestamp={timestamp}&nonce={nonce}&signature={signature}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000;

    #[test]
    fn parse_accepts_only_the_three_commands() {
        for command in AlexaCommand::ALL {
            assert_eq!(AlexaCommand::parse(command.as_str()), Some(command));
        }
    }

    #[test]
    fn parse_rejects_unknown_commands() {
        for unknown in ["", "sleep", "status", "WAKE", " wake", "wake ", "reboot\n"] {
            assert_eq!(AlexaCommand::parse(unknown), None, "{unknown:?}");
        }
    }

    #[test]
    fn bearer_matches_only_exact_secret() {
        let secret = "replace-with-alexa-worker-secret";
        assert!(bearer_matches(secret, secret));
        assert!(!bearer_matches("wrong-secret-value-here", secret));
        assert!(!bearer_matches("", secret));
        assert!(!bearer_matches(secret, ""));
        assert!(!bearer_matches("", ""));
        assert!(!bearer_matches("short", secret));
        assert!(!bearer_matches(&format!("{secret}x"), secret));
    }

    #[test]
    fn pending_command_json_round_trip() {
        let pending = PendingCommand {
            command: AlexaCommand::Reboot,
            created_at: NOW,
        };
        let raw = serde_json::to_string(&pending).unwrap();
        assert_eq!(
            serde_json::from_str::<PendingCommand>(&raw).unwrap(),
            pending
        );
    }

    #[test]
    fn parse_push_message_accepts_command_with_created_at() {
        for command in AlexaCommand::ALL {
            let raw = serde_json::json!({ "command": command.as_str(), "created_at": NOW });
            let body = serde_json::to_vec(&raw).unwrap();
            assert_eq!(
                parse_push_message(&body),
                Some(PendingCommand {
                    command,
                    created_at: NOW
                })
            );
        }
    }

    #[test]
    fn parse_push_message_rejects_empty_and_broken() {
        assert_eq!(parse_push_message(br#"{"command":null}"#), None);
        assert_eq!(parse_push_message(b"{}"), None);
        assert_eq!(parse_push_message(b"not json"), None);
        assert_eq!(parse_push_message(b""), None);
        assert_eq!(parse_push_message(br#"{"command":"wake"}"#), None);
        assert_eq!(
            parse_push_message(br#"{"command":"sleep","created_at":1700000000}"#),
            None
        );
        assert_eq!(
            parse_push_message(br#"{"command":"WAKE","created_at":1700000000}"#),
            None
        );
    }

    #[test]
    fn parse_push_message_rejects_float_created_at() {
        assert_eq!(
            parse_push_message(br#"{"command":"reboot","created_at":1700000000.5}"#),
            None
        );
        assert_eq!(
            parse_push_message(br#"{"command":"wake","created_at":"1700000000"}"#),
            None
        );
    }

    #[test]
    fn parse_push_message_rejects_oversized_and_keepalive() {
        let big = vec![b'x'; PUSH_MAX_BYTES + 1];
        assert_eq!(parse_push_message(&big), None);
        assert_eq!(parse_push_message(WS_PING_TEXT.as_bytes()), None);
        assert_eq!(parse_push_message(WS_PONG_TEXT.as_bytes()), None);
    }

    #[test]
    fn command_expires_after_thirty_seconds() {
        for command in AlexaCommand::ALL {
            for age in [0, 30, 31] {
                let pending = PendingCommand {
                    command,
                    created_at: NOW - age,
                };
                assert_eq!(
                    should_execute(None, pending, Some(NOW)),
                    age <= 30,
                    "{command:?} {age}"
                );
            }
        }
    }

    #[test]
    fn no_command_runs_without_a_clock_or_with_an_invalid_timestamp() {
        for command in AlexaCommand::ALL {
            let pending = PendingCommand {
                command,
                created_at: NOW,
            };
            assert!(!should_execute(None, pending, None));
            for created_at in [NOW + 1, i64::MIN, i64::MAX] {
                assert!(!should_execute(
                    None,
                    PendingCommand {
                        command,
                        created_at
                    },
                    Some(NOW)
                ));
            }
        }
    }

    #[test]
    fn should_execute_skips_same_command_and_created_at() {
        let pending = PendingCommand {
            command: AlexaCommand::Wake,
            created_at: NOW,
        };
        assert!(should_execute(None, pending, Some(NOW)));
        assert!(!should_execute(Some(pending), pending, Some(NOW)));
        assert!(should_execute(
            Some(PendingCommand {
                command: AlexaCommand::Shutdown,
                created_at: NOW
            }),
            pending,
            Some(NOW)
        ));
        assert!(should_execute(
            Some(PendingCommand {
                command: AlexaCommand::Wake,
                created_at: NOW + 1
            }),
            pending,
            Some(NOW)
        ));
    }

    #[test]
    fn reconnect_delay_doubles_until_max() {
        assert_eq!(
            next_reconnect_delay_secs(WS_RECONNECT_INITIAL_SECS),
            WS_RECONNECT_INITIAL_SECS * 2
        );
        assert_eq!(next_reconnect_delay_secs(20), 40);
        assert_eq!(next_reconnect_delay_secs(40), WS_RECONNECT_MAX_SECS);
        assert_eq!(
            next_reconnect_delay_secs(WS_RECONNECT_MAX_SECS),
            WS_RECONNECT_MAX_SECS
        );
        assert_eq!(next_reconnect_delay_secs(u64::MAX), WS_RECONNECT_MAX_SECS);
    }

    #[test]
    fn ws_url_converts_https_to_wss_with_auth_query() {
        let url = ws_url("https://example.workers.dev", NOW, "abc-123", "deadbeef").unwrap();
        assert_eq!(
            url,
            "wss://example.workers.dev/ws?timestamp=1700000000&nonce=abc-123&signature=deadbeef"
        );
    }

    #[test]
    fn ws_url_rejects_bad_base_and_empty_auth() {
        assert_eq!(ws_url("", NOW, "n", "s"), None);
        assert_eq!(ws_url("ftp://example.dev", NOW, "n", "s"), None);
        assert_eq!(ws_url("http://example.dev", NOW, "n", "s"), None);
        assert_eq!(ws_url("ws://example.dev", NOW, "n", "s"), None);
        assert_eq!(ws_url("wss://example.dev", NOW, "", "s"), None);
        assert_eq!(ws_url("https://example.dev", NOW, "n", ""), None);
        let wss = ws_url("wss://example.dev", NOW, "n", "s").unwrap();
        assert!(wss.starts_with("wss://example.dev/ws?"));
    }

    #[test]
    fn ws_url_trims_slash_and_whitespace() {
        let url = ws_url("  https://example.workers.dev/ ", NOW, "n", "s").unwrap();
        assert!(url.starts_with("wss://example.workers.dev/ws?"));
    }
}
