use core::time::Duration;

pub const NTP_SYNC_WAIT: Duration = Duration::from_secs(2);

pub const fn is_ntp_synced(unix_seconds: i64) -> bool {
    unix_seconds >= 1_700_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_negative_are_not_synced() {
        assert!(!is_ntp_synced(0));
        assert!(!is_ntp_synced(-1));
    }

    #[test]
    fn boundary_is_inclusive() {
        assert!(!is_ntp_synced(1_699_999_999));
        assert!(is_ntp_synced(1_700_000_000));
    }

    #[test]
    fn current_time_is_synced() {
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock before UNIX epoch")
                .as_secs(),
        )
        .expect("UNIX time fits in i64");
        assert!(is_ntp_synced(now));
        assert!(is_ntp_synced(now + 60));
    }

    #[test]
    fn sync_wait_is_two_seconds() {
        assert_eq!(NTP_SYNC_WAIT, Duration::from_secs(2));
    }
}
