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

pub const COMMAND_TTL_SECS: i64 = 60;
pub const PUT_METHOD: &str = "POST";
pub const PUT_PATH: &str = "/command";
pub const TAKE_METHOD: &str = "GET";
pub const TAKE_PATH: &str = "/command";
pub const TAKE_ALLOWED_SKEW_SECS: i64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCommand {
    pub command: AlexaCommand,
    pub created_at: i64,
}

pub const fn is_expired(created_at: i64, now: i64) -> bool {
    now.saturating_sub(created_at) > COMMAND_TTL_SECS
}

pub fn is_timestamp_fresh(timestamp: i64, now: i64) -> bool {
    now.abs_diff(timestamp) <= TAKE_ALLOWED_SKEW_SECS.max(0).unsigned_abs()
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryQueue {
    pending: Option<PendingCommand>,
}

impl MemoryQueue {
    pub const fn put(&mut self, command: AlexaCommand, now: i64) {
        self.pending = Some(PendingCommand {
            command,
            created_at: now,
        });
    }

    pub fn take(&mut self, now: i64) -> Option<AlexaCommand> {
        let pending = self.pending.take()?;
        if is_expired(pending.created_at, now) {
            None
        } else {
            Some(pending.command)
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.pending.is_none()
    }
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
    fn take_returns_command_only_once() {
        let mut queue = MemoryQueue::default();
        assert!(queue.is_empty());
        queue.put(AlexaCommand::Wake, NOW);
        assert!(!queue.is_empty());
        assert_eq!(queue.take(NOW), Some(AlexaCommand::Wake));
        assert!(queue.is_empty());
        assert_eq!(queue.take(NOW), None);
    }

    #[test]
    fn take_from_empty_returns_none() {
        assert_eq!(MemoryQueue::default().take(NOW), None);
    }

    #[test]
    fn take_within_ttl_returns_command() {
        let mut queue = MemoryQueue::default();
        queue.put(AlexaCommand::Shutdown, NOW);
        assert_eq!(
            queue.take(NOW + COMMAND_TTL_SECS),
            Some(AlexaCommand::Shutdown)
        );
    }

    #[test]
    fn expired_command_is_discarded() {
        let mut queue = MemoryQueue::default();
        queue.put(AlexaCommand::Reboot, NOW);
        assert_eq!(queue.take(NOW + COMMAND_TTL_SECS + 1), None);
        assert!(queue.is_empty());
        assert_eq!(queue.take(NOW + COMMAND_TTL_SECS + 1), None);
    }

    #[test]
    fn future_created_at_is_not_expired() {
        assert!(!is_expired(NOW + 10, NOW));
    }

    #[test]
    fn latest_put_wins() {
        let mut queue = MemoryQueue::default();
        queue.put(AlexaCommand::Wake, NOW);
        queue.put(AlexaCommand::Shutdown, NOW + 1);
        assert_eq!(queue.take(NOW + 1), Some(AlexaCommand::Shutdown));
        assert_eq!(queue.take(NOW + 1), None);
    }

    #[test]
    fn timestamp_freshness_matches_allowed_skew() {
        assert!(is_timestamp_fresh(NOW, NOW));
        assert!(is_timestamp_fresh(NOW - TAKE_ALLOWED_SKEW_SECS, NOW));
        assert!(is_timestamp_fresh(NOW + TAKE_ALLOWED_SKEW_SECS, NOW));
        assert!(!is_timestamp_fresh(NOW - TAKE_ALLOWED_SKEW_SECS - 1, NOW));
        assert!(!is_timestamp_fresh(NOW + TAKE_ALLOWED_SKEW_SECS + 1, NOW));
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
}
