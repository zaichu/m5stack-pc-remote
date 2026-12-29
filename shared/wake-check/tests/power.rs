use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use bridge_client::CommandOutcome;
use power::{Denied, PowerController, Source};
use wake_check::{PowerAction, WakeNotice};

#[path = "../../notify-stable/src/lib.rs"]
pub mod notify_stable;
use notify_stable::{StableNotify, VersionOrder, compare_versions};

// 通信だけを差し替え、実機と同じ排他・送信・監視経路を通す。
#[path = "../../../firmware/src/pc_monitor.rs"]
mod pc_monitor;
#[path = "../../../firmware/src/power.rs"]
mod power;

#[derive(Default)]
struct AppConfig {
    pc_mac_address: String,
}

#[derive(Default)]
struct RuntimeSettings {
    port: u16,
    address: String,
}

impl RuntimeSettings {
    const fn wol_port(&self) -> u16 {
        self.port
    }
    fn pc_status_addr(&self) -> String {
        self.address.clone()
    }
    fn pc_ip_address(&self) -> String {
        self.address.clone()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Wake,
    Probe,
    Command(PowerAction),
}

thread_local! {
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
    static WOL_OK: Cell<bool> = const { Cell::new(true) };
    static ONLINE: Cell<Option<bool>> = const { Cell::new(Some(false)) };
    static RESPONSE: Cell<CommandOutcome> = const { Cell::new(CommandOutcome::Accepted) };
}

mod net {
    use super::{Duration, EVENTS, Event, ONLINE, WOL_OK};

    pub const STATUS_PROBE_TIMEOUT: Duration = Duration::ZERO;

    pub fn send_wake_on_lan(_: &str, _: u16) -> Result<(), &'static str> {
        EVENTS.with_borrow_mut(|log| log.push(Event::Wake));
        WOL_OK.get().then_some(()).ok_or("failed")
    }

    pub fn check_pc_online(_: &str, _: Duration) -> Option<bool> {
        EVENTS.with_borrow_mut(|log| log.push(Event::Probe));
        ONLINE.get()
    }
}

mod bridge_client {
    use super::{AppConfig, EVENTS, Event, RESPONSE};
    pub use wake_check::PowerAction;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum CommandOutcome {
        Accepted,
        DryRun,
        Rejected(u16),
        Failed,
    }

    pub fn send_command(action: PowerAction, _: &AppConfig, _: &str) -> CommandOutcome {
        EVENTS.with_borrow_mut(|log| log.push(Event::Command(action)));
        RESPONSE.get()
    }
}

fn controller() -> PowerController {
    PowerController::new(Arc::default(), Arc::default())
}

#[test]
fn a_new_target_starts_its_own_baseline_and_reports_later_changes_once() {
    let power = controller();
    let mut target = String::from("A");
    let mut changes = Vec::new();
    for (tick, online) in [
        true, true, false, false, true, true, true, false, false, false,
    ]
    .into_iter()
    .enumerate()
    {
        let next = if tick < 2 { "A" } else { "B" };
        assert_eq!(
            power.update_status_target(&mut target, next.into()),
            tick == 2
        );
        if power.observe(online).notify_change {
            changes.push(((tick + 1) * 10, online));
        }
    }
    assert_eq!(changes, [(60, true), (90, false)]);
}

#[test]
fn wifi_loss_and_reconnect_do_not_report_stop_or_start() {
    let power = controller();
    let mut changes = Vec::new();
    for status in [Some(true), None, None, Some(true), Some(true)] {
        match status {
            Some(online) if power.observe(online).notify_change => changes.push(online),
            Some(_) => {}
            None => power.network_lost(),
        }
    }
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn first_sample_after_reconnect_is_the_new_baseline() {
    let power = controller();
    power.observe(true);
    assert!(!power.observe(false).notify_change);
    power.network_lost();
    for online in [false, false] {
        assert!(!power.observe(online).notify_change);
    }
    for online in [true, false] {
        assert!(!power.observe(online).notify_change);
        assert!(power.observe(online).notify_change);
        assert!(!power.observe(online).notify_change);
    }
}

fn sources() -> [Source; 3] {
    [
        Source::Panel { pc_online: false },
        Source::Telegram { blocked: false },
        Source::Alexa,
    ]
}

#[test]
fn all_routes_reject_while_locked_or_updating_then_send_once() {
    let power = controller();
    let reboot = |source| power.execute(source, |permit| permit.command(PowerAction::Reboot));
    power.set_locked(true);
    for source in sources() {
        assert_eq!(reboot(source), Err(Denied::Locked));
    }
    power.set_locked(false);
    let ota = power.lock_ota();
    for source in sources() {
        assert_eq!(reboot(source), Err(Denied::Ota));
    }
    drop(ota);
    assert_eq!(reboot(Source::Telegram { blocked: true }), Err(Denied::Ota));
    assert_eq!(EVENTS.take(), []);
    for source in sources() {
        assert_eq!(reboot(source), Ok(CommandOutcome::Accepted));
        assert_eq!(EVENTS.take(), [Event::Command(PowerAction::Reboot)]);
    }
    power.observe(true);
    assert!(!power.observe(false).notify_change);
    assert!(power.observe(false).notify_change);
}

#[test]
fn lock_requested_during_send_blocks_the_next_operation() {
    let power = controller();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let outcome = power.execute(Source::Panel { pc_online: true }, |permit| {
            scope.spawn(|| {
                power.set_locked(true);
                tx.send(()).unwrap();
            });
            assert_eq!(
                rx.recv_timeout(Duration::from_millis(50)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            );
            permit.command(PowerAction::Shutdown)
        });
        assert_eq!(outcome, Ok(CommandOutcome::Accepted));
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let next = power.execute(Source::Alexa, |permit| permit.command(PowerAction::Reboot));
        assert_eq!(next, Err(Denied::Locked));
        assert_eq!(EVENTS.take(), [Event::Command(PowerAction::Shutdown)]);
    });
}

#[test]
fn wake_uses_displayed_status_or_probes_after_sending() {
    let power = controller();
    let wake = |source| {
        power
            .execute(source, |permit: power::Permitted<'_>| permit.wake())
            .unwrap()
    };
    ONLINE.set(Some(true));
    assert!(wake(Source::Panel { pc_online: false }));
    assert_eq!(EVENTS.take(), [Event::Wake]);
    assert!(matches!(
        power.observe(true).wake,
        Some((WakeNotice::Succeeded, _))
    ));
    for source in [Source::Telegram { blocked: false }, Source::Alexa] {
        assert!(wake(source));
        assert_eq!(EVENTS.take(), [Event::Wake, Event::Probe]);
        assert_eq!(power.observe(true).wake, None);
    }
    ONLINE.set(None);
    assert!(wake(Source::Alexa));
    assert_eq!(EVENTS.take(), [Event::Wake, Event::Probe]);
    assert_eq!(power.observe(true).wake, None);
    ONLINE.set(Some(false));
    assert!(wake(Source::Alexa));
    assert_eq!(EVENTS.take(), [Event::Wake, Event::Probe]);
    WOL_OK.set(false);
    assert!(!wake(Source::Telegram { blocked: false }));
    assert_eq!(EVENTS.take(), [Event::Wake]);
    assert!(matches!(
        power.observe(true).wake,
        Some((WakeNotice::Succeeded, _))
    ));
}

#[test]
fn only_accepted_sleep_suppresses_off_until_resume() {
    for result in [
        CommandOutcome::DryRun,
        CommandOutcome::Rejected(403),
        CommandOutcome::Failed,
        CommandOutcome::Accepted,
    ] {
        let power = controller();
        power.observe(true);
        RESPONSE.set(result);
        let outcome = power.execute(Source::Telegram { blocked: false }, |permit| {
            permit.command(PowerAction::Sleep)
        });
        assert_eq!(outcome, Ok(result));
        assert_eq!(EVENTS.take(), [Event::Command(PowerAction::Sleep)]);
        assert!(!power.observe(false).notify_change);
        assert_eq!(
            power.observe(false).notify_change,
            result != CommandOutcome::Accepted
        );
        assert!(!power.observe(true).notify_change);
        assert!(power.observe(true).notify_change);
    }
}
