use std::time::Duration;

use battery::{DisplayState, power_irq, power_state_notification_ja};
use battery_read::{PowerMonitor, power_flags};

fn replay(status: impl Fn(u64) -> Option<u8>, events: &[u64]) -> (Vec<u64>, Vec<(u64, String)>) {
    replay_irqs(
        30,
        status,
        |t| {
            if events.contains(&t) {
                [0x20, 0]
            } else {
                [0; 2]
            }
        },
        |_| [0; 2],
        None,
    )
}

fn replay_irqs(
    until: u64,
    status: impl Fn(u64) -> Option<u8>,
    before: impl Fn(u64) -> [u8; 2],
    during: impl Fn(u64) -> [u8; 2],
    failed_irq_read: Option<u64>,
) -> (Vec<u64>, Vec<(u64, String)>) {
    let mut power = PowerMonitor::default();
    let mut latched = [0u8; 2];
    let mut last_read = 0;
    let mut reads = Vec::new();
    let mut notices = Vec::new();
    for second in 1..=until {
        let [a, b] = before(second);
        latched[0] |= a;
        latched[1] |= b;
        let irq = (failed_irq_read != Some(second)).then_some(latched);
        if !power.should_read(irq, Duration::from_secs(second - last_read)) {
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
        let [a, b] = during(second);
        latched[0] |= a;
        latched[1] |= b;
        if update.clear_irq {
            for (reg, bits) in power_irq::clear_writes(irq) {
                latched[usize::from(reg - 0x44)] &= !bits;
            }
        }
        if let Some(message) = update.notification {
            notices.push((second, message));
        }
    }
    (reads, notices)
}

#[test]
fn outage_during_measurement_and_later_recovery_notify_once_each() {
    for (input, removed, inserted) in [(0x80, 0x20, 0x40), (0x20, 0x04, 0x08)] {
        for charging_irq in [0, 0x04, 0x08] {
            let (_, notices) = replay_irqs(
                40,
                |t| Some(if (21..29).contains(&t) { 0 } else { input }),
                |t| match t {
                    20 => [0, charging_irq],
                    29 => [inserted, 0],
                    _ => [0; 2],
                },
                |t| if t == 20 { [removed, 0] } else { [0; 2] },
                None,
            );
            assert_eq!(
                notices,
                [
                    (25, power_state_notification_ja(false, 50)),
                    (33, power_state_notification_ja(true, 50)),
                ]
            );
        }
    }
}

#[test]
fn recovery_during_measurement_survives_clearing_an_earlier_removal() {
    let (_, notices) = replay_irqs(
        40,
        |t| Some(if (21..30).contains(&t) { 0x80 } else { 0 }),
        |t| {
            if t == 20 || t == 30 {
                [0x20, 0]
            } else {
                [0; 2]
            }
        },
        |t| if t == 20 { [0x40, 0] } else { [0; 2] },
        None,
    );
    assert_eq!(
        notices,
        [
            (25, power_state_notification_ja(true, 50)),
            (34, power_state_notification_ja(false, 50)),
        ]
    );
}

#[test]
fn failed_irq_read_forces_measurement_and_preserves_the_latch() {
    let (reads, _) = replay_irqs(
        40,
        |_| Some(0x80),
        |t| if t == 11 { [0x40, 0] } else { [0; 2] },
        |_| [0; 2],
        Some(11),
    );
    assert_eq!(reads, [10, 11, 12, 22, 32]);
}

#[test]
fn clear_only_observed_power_bits_in_each_register() {
    let writes: Vec<_> = power_irq::clear_writes(Some([0xC0, 0x0A])).collect();
    assert_eq!(writes, [(0x44, 0x40), (0x45, 0x08)]);
    assert!(power_irq::clear_writes(Some([0x80, 0x02])).next().is_none());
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
