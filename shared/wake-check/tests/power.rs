use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bridge_client::CommandOutcome;
use power::{Denied, PowerController, Source};
use wake_check::{PowerAction, SleepWatch, WakeNotice, WakeWatch};

// 通信と監視の記録先を差し替え、実機と同じ排他・送信経路を通す。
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
    static ONLINE: Cell<bool> = const { Cell::new(false) };
    static RESPONSE: Cell<CommandOutcome> = const { Cell::new(CommandOutcome::Accepted) };
}

mod net {
    use super::{Duration, EVENTS, Event, ONLINE, WOL_OK};

    pub const STATUS_PROBE_TIMEOUT: Duration = Duration::ZERO;

    pub fn send_wake_on_lan(_: &str, _: u16) -> Result<(), &'static str> {
        EVENTS.with_borrow_mut(|log| log.push(Event::Wake));
        WOL_OK.get().then_some(()).ok_or("failed")
    }

    pub fn check_pc_online(_: &str, _: Duration) -> bool {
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
        Rejected(u16),
        Failed,
    }

    pub fn send_command(action: PowerAction, _: &AppConfig, _: &str) -> CommandOutcome {
        EVENTS.with_borrow_mut(|log| log.push(Event::Command(action)));
        RESPONSE.get()
    }
}

mod telegram {
    use super::{Arc, Mutex, SleepWatch, WakeWatch};

    pub type SharedWakeWatch = Arc<Mutex<WakeWatch>>;
    pub type SharedSleepWatch = Arc<Mutex<SleepWatch>>;

    pub fn begin_wake_watch(watch: &SharedWakeWatch, online: bool) {
        *watch.lock().unwrap() = WakeWatch::idle().begin(online).0;
    }

    pub fn begin_sleep_watch(watch: &SharedSleepWatch) {
        *watch.lock().unwrap() = SleepWatch::idle().begin();
    }
}

fn controller() -> PowerController {
    PowerController::new(Arc::default(), Arc::default())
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
    assert_eq!(*power.sleep_watch.lock().unwrap(), SleepWatch::idle());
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
    ONLINE.set(true);
    assert!(wake(Source::Panel { pc_online: false }));
    assert_eq!(EVENTS.take(), [Event::Wake]);
    assert_eq!(
        power.wake_watch.lock().unwrap().poll(false, 180).1,
        Some(WakeNotice::TimedOut)
    );
    for source in [Source::Telegram { blocked: false }, Source::Alexa] {
        assert!(wake(source));
        assert_eq!(EVENTS.take(), [Event::Wake, Event::Probe]);
        assert_eq!(*power.wake_watch.lock().unwrap(), WakeWatch::idle());
    }
    ONLINE.set(false);
    assert!(wake(Source::Alexa));
    assert_eq!(EVENTS.take(), [Event::Wake, Event::Probe]);
    WOL_OK.set(false);
    assert!(!wake(Source::Telegram { blocked: false }));
    assert_eq!(EVENTS.take(), [Event::Wake]);
    assert_eq!(
        power.wake_watch.lock().unwrap().poll(true, 1).1,
        Some(WakeNotice::Succeeded)
    );
}

#[test]
fn only_accepted_sleep_suppresses_off_until_resume() {
    for result in [
        CommandOutcome::Rejected(403),
        CommandOutcome::Failed,
        CommandOutcome::Accepted,
    ] {
        let power = controller();
        RESPONSE.set(result);
        let outcome = power.execute(Source::Telegram { blocked: false }, |permit| {
            permit.command(PowerAction::Sleep)
        });
        assert_eq!(outcome, Ok(result));
        assert_eq!(EVENTS.take(), [Event::Command(PowerAction::Sleep)]);
        let (watch, suppressed) = power.sleep_watch.lock().unwrap().poll(false);
        assert_eq!(suppressed, result == CommandOutcome::Accepted);
        assert_eq!(watch.poll(true), (SleepWatch::idle(), false));
    }
}
