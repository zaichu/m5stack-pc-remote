use std::time::Duration;

use battery::{DisplayState, power_state_notification_ja};
use battery_read::{PowerMonitor, power_flags};

fn replay(status: impl Fn(u64) -> Option<u8>, events: &[u64]) -> (Vec<u64>, Vec<(u64, String)>) {
    let mut power = PowerMonitor::default();
    let mut pending = false;
    let mut last_read = 0;
    let mut reads = Vec::new();
    let mut notices = Vec::new();
    for second in 1..=30 {
        pending |= events.contains(&second);
        if !power.should_read(pending, Duration::from_secs(second - last_read)) {
            continue;
        }
        reads.push(second);
        last_read = second;
        let sample = status(second).map(|bits| {
            let (charging, powered) = power_flags(bits);
            DisplayState {
                percent: 50,
                charging,
                powered,
            }
        });
        let update = power.observe(sample);
        if update.clear_irq {
            pending = false;
        }
        if let Some(message) = update.notification {
            notices.push((second, message));
        }
    }
    (reads, notices)
}

#[test]
fn failed_read_keeps_the_event_until_the_outage_is_seen() {
    let (reads, notices) = replay(
        |t| match t {
            11 => None,
            12..=18 => Some(0),
            _ => Some(0x80),
        },
        &[11, 19],
    );
    assert_eq!(
        notices,
        [
            (16, power_state_notification_ja(false, 50)),
            (23, power_state_notification_ja(true, 50)),
        ]
    );
    assert_eq!(reads, [10, 11, 12, 13, 14, 15, 16, 19, 20, 21, 22, 23]);
}

#[test]
fn missing_sample_during_confirmation_restarts_the_count_without_another_irq() {
    let (_, notices) = replay(
        |t| match t {
            12 => None,
            11..=18 => Some(0),
            _ => Some(0x80),
        },
        &[11, 19],
    );
    assert_eq!(
        notices,
        [
            (17, power_state_notification_ja(false, 50)),
            (23, power_state_notification_ja(true, 50)),
        ]
    );
}

#[test]
fn recovery_without_another_irq_cancels_a_pending_outage() {
    let (reads, notices) = replay(|t| Some(if t == 11 { 0 } else { 0x80 }), &[11]);
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(reads, [10, 11, 12, 22]);
}

#[test]
fn missing_samples_separate_two_short_outages() {
    let (_, notices) = replay(
        |t| match t {
            11..=13 | 17..=18 => Some(0),
            14..=16 => None,
            _ => Some(0x80),
        },
        &[11, 14, 17, 19],
    );
    assert!(notices.is_empty(), "{notices:?}");
}

#[test]
fn charging_without_an_input_flag_still_counts_as_powered() {
    let (_, notices) = replay(
        |t| Some(if (11..21).contains(&t) { 0x04 } else { 0x80 }),
        &[11, 21],
    );
    assert!(notices.is_empty(), "{notices:?}");
}

#[test]
fn stable_power_only_needs_periodic_reads() {
    let (reads, notices) = replay(|_| Some(0x80), &[]);
    assert_eq!(reads, [10, 20, 30]);
    assert!(notices.is_empty(), "{notices:?}");
}

#[test]
fn outage_and_recovery_notify_once_on_each_fifth_sample() {
    let (_, notices) = replay(
        |t| Some(if (11..19).contains(&t) { 0 } else { 0x80 }),
        &[11, 19],
    );
    assert_eq!(
        notices,
        [
            (15, power_state_notification_ja(false, 50)),
            (23, power_state_notification_ja(true, 50)),
        ]
    );
}
