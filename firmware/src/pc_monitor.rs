use std::time::Instant;

use crate::StableNotify;
use wake_check::{SleepWatch, WakeNotice, WakeWatch};

#[derive(Default)]
pub struct PcMonitor {
    wake_started: Option<Instant>,
    sleep: SleepWatch,
    stable: StableNotify,
}

// 期限切れと通常の停止通知は同じ観測で確定し得る。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PcNotices {
    pub wake: Option<(WakeNotice, u64)>,
    pub notify_change: bool,
}

impl PcMonitor {
    pub fn reset_baseline(&mut self) {
        self.stable = StableNotify::default();
    }

    pub fn record_wake(&mut self, online: bool, now: Instant) {
        let (_, started) = WakeWatch::idle().begin(online);
        self.wake_started = started.then_some(now);
    }

    pub fn record_sleep(&mut self) {
        self.sleep = self.sleep.begin();
    }

    pub fn observe(&mut self, online: bool, now: Instant) -> PcNotices {
        let wake = self.wake_started.and_then(|start| {
            let elapsed = now.duration_since(start).as_secs();
            let (next, notice) = WakeWatch { waiting: true }.poll(online, elapsed);
            self.wake_started = next.waiting.then_some(start);
            notice.map(|notice| (notice, elapsed))
        });
        let succeeded = matches!(wake, Some((WakeNotice::Succeeded, _)));
        if succeeded {
            // 所要時間付きの起動通知を送るので、通常通知もオンまで進める。
            self.stable = StableNotify {
                notified_online: Some(true),
                notify_streak: 0,
            };
        }
        let (sleep, suppress_off) = self.sleep.poll(online);
        self.sleep = sleep;
        let (stable, notify_change) = self.stable.poll(online, succeeded, suppress_off);
        self.stable = stable;
        PcNotices {
            wake,
            notify_change,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PcMonitor, PcNotices};
    use std::time::{Duration, Instant};
    use wake_check::WakeNotice::{Succeeded, TimedOut};

    #[test]
    fn repeated_wake_restarts_timeout_and_success_replaces_regular_notice() {
        let mut monitor = PcMonitor::default();
        let start = Instant::now();
        let retry = start + Duration::from_secs(170);
        assert_eq!(monitor.observe(false, start), PcNotices::default());
        monitor.record_wake(false, start);
        monitor.record_wake(false, retry);
        assert_eq!(
            monitor.observe(false, start + Duration::from_secs(180)),
            PcNotices::default()
        );
        let deadline = retry + Duration::from_secs(180);
        assert_eq!(
            monitor.observe(true, deadline),
            PcNotices {
                wake: Some((Succeeded, 180)),
                notify_change: false,
            }
        );
        for _ in 0..2 {
            assert_eq!(monitor.observe(true, deadline), PcNotices::default());
        }
        assert_eq!(monitor.observe(false, deadline), PcNotices::default());
        assert!(monitor.observe(false, deadline).notify_change);
    }

    #[test]
    fn already_online_cancels_wait_without_skipping_regular_notice() {
        let mut monitor = PcMonitor::default();
        let now = Instant::now();
        monitor.observe(false, now);
        monitor.record_wake(false, now);
        monitor.record_wake(true, now);
        assert_eq!(monitor.observe(true, now), PcNotices::default());
        assert!(monitor.observe(true, now).notify_change);
    }

    #[test]
    fn timeout_and_confirmed_stop_can_coincide_once() {
        let mut monitor = PcMonitor::default();
        let start = Instant::now();
        monitor.observe(true, start);
        monitor.record_wake(false, start);
        assert_eq!(
            monitor.observe(false, start + Duration::from_secs(179)),
            PcNotices::default()
        );
        let deadline = start + Duration::from_secs(180);
        assert_eq!(
            monitor.observe(false, deadline),
            PcNotices {
                wake: Some((TimedOut, 180)),
                notify_change: true,
            }
        );
        assert_eq!(monitor.observe(false, deadline), PcNotices::default());
    }

    #[test]
    fn wake_during_sleep_ends_suppression_without_duplicate_resume() {
        let mut monitor = PcMonitor::default();
        let now = Instant::now();
        monitor.observe(true, now);
        monitor.record_sleep();
        for _ in 0..2 {
            assert_eq!(monitor.observe(false, now), PcNotices::default());
        }
        monitor.record_wake(false, now);
        assert_eq!(
            monitor.observe(true, now),
            PcNotices {
                wake: Some((Succeeded, 0)),
                notify_change: false,
            }
        );
        assert_eq!(monitor.observe(true, now), PcNotices::default());
        assert_eq!(monitor.observe(false, now), PcNotices::default());
        assert!(monitor.observe(false, now).notify_change);
    }
}
