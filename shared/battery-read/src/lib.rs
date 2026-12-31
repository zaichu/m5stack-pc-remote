//! バッテリー読み出しの要否と給電状態の判定。
//! `firmware` はESP32専用でhostビルドできないため、判定だけを分離してhostで
//! テストする(`shared/*` 共通の方針)。
//!
//! IRQラッチと給電変化の確定待ちを1秒ごとに確認し、平常時は10秒ごとに読む。
//! I2C操作・描画・通知送信は呼び出し側で行う。

use battery::{DisplayState, PowerNotify};
use core::time::Duration;

/// ラッチ無しでもフル読み出しを行う間隔。取りこぼしの保険。
/// PC状態確認周期の正本も兼ねる(`STATUS_INTERVAL` が参照する)。
pub const FULL_READ_INTERVAL: Duration = Duration::from_secs(10);

/// フル読み出しが必要かを返す。
/// - `pending` はIRQラッチの有無(読み失敗時は呼び出し側が安全側のtrueへ倒す)。
/// - `elapsed_since_read` は前回のフル読み出しからの経過時間(単調時計由来)。
pub fn should_read(pending: bool, elapsed_since_read: Duration) -> bool {
    pending || elapsed_since_read >= FULL_READ_INTERVAL
}

#[derive(Default)]
pub struct PowerMonitor {
    power: PowerNotify,
    confirming: bool,
}

pub struct PowerUpdate {
    pub clear_irq: bool,
    pub notification: Option<String>,
}

impl PowerMonitor {
    pub fn should_read(&self, irq: Option<[u8; 2]>, elapsed: Duration) -> bool {
        let pending = irq
            .is_none_or(|[status44, status45]| battery::power_irq::is_pending(status44, status45));
        self.confirming || should_read(pending, elapsed)
    }

    pub fn observe(&mut self, reading: Option<DisplayState>) -> PowerUpdate {
        let Some(sample) = reading else {
            // 抜き挿しのラッチを既に消した後でも、確定待ちなら次の秒に再試行する。
            self.power.streak = 0;
            return PowerUpdate {
                clear_irq: false,
                notification: None,
            };
        };
        let powered =
            battery::classify(sample.charging, sample.powered) != battery::PowerState::OnBattery;
        let (next, notify) = self.power.poll(powered);
        self.power = next;
        self.confirming = next.streak != 0;
        PowerUpdate {
            clear_irq: true,
            notification: notify
                .then(|| battery::power_state_notification_ja(powered, sample.percent)),
        }
    }
}

pub const fn power_flags(status: u8) -> (bool, bool) {
    const CHARGING: u8 = 1 << 2;
    const ACIN_PRESENT: u8 = 1 << 7;
    const VBUS_PRESENT: u8 = 1 << 5;
    (
        status & CHARGING != 0,
        status & (ACIN_PRESENT | VBUS_PRESENT) != 0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charging_and_input_presence_are_independent_of_other_flags() {
        for status in 0..=u8::MAX {
            let charging = status & 0x04 != 0;
            let powered = status & 0x80 != 0 || status & 0x20 != 0;
            assert_eq!(power_flags(status), (charging, powered), "{status:#04x}");
        }
    }

    #[test]
    fn interval_is_ten_seconds() {
        // 保険間隔の変更は読み頻度・I2C負荷に直結するため値を固定する。
        // PC状態確認周期の正本でもあるため、変えるとSTATUS確認の周期も変わる。
        assert_eq!(FULL_READ_INTERVAL, Duration::from_secs(10));
    }

    #[test]
    fn pending_reads_without_waiting_for_interval() {
        // ラッチ有りは保険期限前でもすぐ読む(抜き挿しを約1秒で反映するため)。
        for elapsed in [
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::from_secs(9),
            FULL_READ_INTERVAL,
            Duration::from_secs(3_600),
        ] {
            assert!(should_read(true, elapsed), "elapsed={elapsed:?}");
        }
    }

    #[test]
    fn no_pending_waits_for_interval() {
        // ラッチ無しは保険期限まで読まない(I2C負荷を抑えるため)。
        for elapsed in [
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::from_millis(9_999),
        ] {
            assert!(!should_read(false, elapsed), "elapsed={elapsed:?}");
        }
    }

    #[test]
    fn interval_boundary_is_inclusive() {
        // 期限ちょうどで読む(`>=`。`>` だと1周期遅れる)。
        assert!(!should_read(
            false,
            FULL_READ_INTERVAL.saturating_sub(Duration::from_nanos(1))
        ));
        assert!(should_read(false, FULL_READ_INTERVAL));
    }

    #[test]
    fn no_pending_reads_after_interval() {
        // ラッチ無しでも期限超過後は読む(取りこぼしの保険)。
        for elapsed in [
            Duration::from_secs(11),
            Duration::from_secs(3_600),
            Duration::MAX,
        ] {
            assert!(should_read(false, elapsed), "elapsed={elapsed:?}");
        }
    }
}
