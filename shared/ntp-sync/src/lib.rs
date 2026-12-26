use core::time::Duration;

pub const NTP_SYNC_WAIT: Duration = Duration::from_secs(2);

pub const fn is_ntp_synced(unix_seconds: i64) -> bool {
    unix_seconds >= 1_700_000_000
}

#[derive(Default)]
pub struct DailyReport {
    initialized: bool,
    last_sent_day: Option<i64>,
}

impl DailyReport {
    pub fn due_day(
        &mut self,
        now: Duration,
        uptime: Duration,
        timezone_offset_hours: i64,
        report_hour: i64,
    ) -> Option<i64> {
        if !(0..=23).contains(&report_hour) || !is_ntp_synced(now.as_secs().cast_signed()) {
            return None;
        }
        let local_time = |time: Duration| {
            let local = time.as_secs().cast_signed() + timezone_offset_hours * 3600;
            (local.div_euclid(86_400), local.rem_euclid(86_400) / 3600)
        };
        if !self.initialized {
            // 同期を待つ間に送信時刻をまたいでも、起動時点で過ぎていた日だけを除外する。
            let (day, hour) = local_time(now.checked_sub(uptime)?);
            self.last_sent_day = (hour >= report_hour).then_some(day);
            self.initialized = true;
        }
        let (day, hour) = local_time(now);
        (hour == report_hour && self.last_sent_day != Some(day)).then_some(day)
    }

    pub const fn mark_sent(&mut self, day: i64) {
        self.last_sent_day = Some(day);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NINE_JST: Duration = Duration::from_hours(20_819 * 24);
    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn sync_after_restart_in_report_hour_skips_only_that_day() {
        let mut report = DailyReport::default();
        assert_eq!(report.due_day(Duration::ZERO, Duration::ZERO, 9, 9), None);
        let synced = NINE_JST + MINUTE * 11;
        assert_eq!(report.due_day(synced, MINUTE, 9, 9), None);
        let day = Duration::from_hours(24);
        assert!(report.due_day(synced + day, MINUTE + day, 9, 9).is_some());
    }

    #[test]
    fn sync_across_report_hour_retries_until_success() {
        let mut report = DailyReport::default();
        assert_eq!(report.due_day(Duration::ZERO, Duration::ZERO, 9, 9), None);
        let now = NINE_JST + MINUTE;
        let day = report.due_day(now, MINUTE * 2, 9, 9).unwrap();
        assert_eq!(report.due_day(now + MINUTE, MINUTE * 3, 9, 9), Some(day));
        report.mark_sent(day);
        assert_eq!(report.due_day(now + MINUTE * 2, MINUTE * 4, 9, 9), None);
    }

    #[test]
    fn sync_after_local_midnight_does_not_skip_new_day() {
        let mut report = DailyReport::default();
        let midnight = NINE_JST + Duration::from_hours(15);
        assert!(report.due_day(midnight, MINUTE, 9, 0).is_some());
    }

    #[test]
    fn first_check_uses_boot_time_even_if_clock_is_already_synced() {
        let mut report = DailyReport::default();
        assert!(report.due_day(NINE_JST, MINUTE, 9, 9).is_some());
        let mut at_hour = DailyReport::default();
        assert_eq!(at_hour.due_day(NINE_JST + MINUTE, MINUTE, 9, 9), None);
    }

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
