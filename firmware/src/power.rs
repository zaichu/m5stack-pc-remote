use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::bridge_client::{self, CommandOutcome, PowerAction};
use crate::pc_monitor::{PcMonitor, PcNotices};
use crate::{AppConfig, RuntimeSettings, net};

#[derive(Clone, Copy)]
pub enum Source {
    Panel { pc_online: bool },
    Telegram { blocked: bool },
    Alexa,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    Locked,
    Ota,
}

pub struct PowerController {
    lock: wake_check::PowerLock,
    operation: wake_check::OperationLock,
    config: Arc<AppConfig>,
    settings: Arc<RuntimeSettings>,
    monitor: Mutex<PcMonitor>,
}

impl PowerController {
    pub fn new(config: Arc<AppConfig>, settings: Arc<RuntimeSettings>) -> Self {
        Self {
            lock: wake_check::PowerLock::default(),
            operation: wake_check::OperationLock::default(),
            config,
            settings,
            monitor: Mutex::default(),
        }
    }

    // 期限判定と待機解除の間に再指示を挟まず、通知の送信前に解放する。
    fn monitor(&self) -> MutexGuard<'_, PcMonitor> {
        self.monitor.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn observe(&self, online: bool) -> PcNotices {
        self.monitor().observe(online, Instant::now())
    }

    pub fn network_lost(&self) {
        self.monitor().reset_baseline();
    }

    pub fn update_status_target(&self, current: &mut String, next: String) -> bool {
        if *current == next {
            return false;
        }
        self.monitor().reset_baseline();
        *current = next;
        true
    }

    pub fn is_locked(&self) -> bool {
        self.operation.is_locked()
    }

    pub fn set_locked(&self, locked: bool) {
        self.operation.set(&self.lock, locked);
    }

    pub fn lock_ota(&self) -> MutexGuard<'_, ()> {
        self.lock.lock_ota()
    }

    pub fn execute<T>(
        &self,
        source: Source,
        run: impl FnOnce(Permitted<'_>) -> T,
    ) -> Result<T, Denied> {
        match source {
            Source::Panel { .. } if self.is_locked() => return Err(Denied::Locked),
            Source::Telegram { blocked: true } => return Err(Denied::Ota),
            _ => {}
        }
        let guard = self.lock.lock_power().ok_or(Denied::Ota)?;
        // 順番待ちの間に /lock が先に完了することがある。
        if self.is_locked() {
            return Err(Denied::Locked);
        }
        // 本体は画面の更新まで排他を保つ。遠隔は起動送信後の疎通確認前に解放する。
        let status = match source {
            Source::Panel { pc_online } => WakeStatus::Displayed(pc_online),
            Source::Telegram { .. } | Source::Alexa => WakeStatus::Probe(guard),
        };
        Ok(run(Permitted {
            power: self,
            status,
        }))
    }
}

enum WakeStatus<'a> {
    Displayed(bool),
    Probe(MutexGuard<'a, ()>),
}

pub struct Permitted<'a> {
    power: &'a PowerController,
    status: WakeStatus<'a>,
}

impl Permitted<'_> {
    pub fn wake(self) -> bool {
        let power = self.power;
        if let Err(e) =
            net::send_wake_on_lan(&power.config.pc_mac_address, power.settings.wol_port())
        {
            println!("WOL failed: {e}");
            return false;
        }
        println!("WOL sent");
        let online = match self.status {
            WakeStatus::Displayed(online) => Some(online),
            WakeStatus::Probe(guard) => {
                drop(guard);
                net::check_pc_online(&power.settings.pc_status_addr(), net::STATUS_PROBE_TIMEOUT)
            }
        };
        if let Some(online) = online {
            power.monitor().record_wake(online, Instant::now());
        }
        true
    }

    pub fn command(self, action: PowerAction) -> CommandOutcome {
        let address = self.power.settings.pc_ip_address();
        self.command_at(action, &address)
    }

    pub fn command_at(self, action: PowerAction, address: &str) -> CommandOutcome {
        let outcome = bridge_client::send_command(action, &self.power.config, address);
        if action == PowerAction::Sleep && matches!(outcome, CommandOutcome::Accepted) {
            self.power.monitor().record_sleep();
        }
        outcome
    }
}
