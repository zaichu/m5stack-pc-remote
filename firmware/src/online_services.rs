use std::sync::{Arc, Mutex};

use online_state::{OnlineEvent, OnlineState};

use crate::{alexa, app_config::AppConfig, net, settings::RuntimeSettings, telegram};

#[derive(Default)]
pub(crate) struct OnlineServices {
    sntp: Option<esp_idf_svc::sntp::EspSntp<'static>>,
    telegram_started: bool,
    alexa_started: bool,
    pub(crate) notifier: Option<telegram::Notifier>,
}

impl OnlineServices {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_if_connected(
        &mut self,
        connected: bool,
        power_lock: &telegram::PowerLock,
        operation_lock: &telegram::OperationLock,
        telegram_state: &Arc<Mutex<telegram::State>>,
        app_config: &Arc<AppConfig>,
        settings: &Arc<RuntimeSettings>,
        https_lock: &telegram::HttpsLock,
        battery: &telegram::SharedBattery,
        wake_watch: &telegram::SharedWakeWatch,
        sleep_watch: &telegram::SharedSleepWatch,
    ) {
        if !connected {
            return;
        }
        let (_, actions) = OnlineState::from_parts(
            connected,
            self.sntp.is_some(),
            self.notifier.is_some(),
            self.telegram_started,
            self.alexa_started,
        )
        .transition(
            OnlineEvent::WifiConnected,
            telegram::is_configured(app_config.as_ref()),
            alexa::is_configured(app_config.as_ref()),
        );

        if actions.start_sntp {
            // m5stack-pc-bridgeはtimestampを検証するため、電源操作前に時計同期が必要になる。
            // ここではSNTP開始だけ行い、同期待ちは別スレッド側に任せる。
            match net::start_sntp() {
                Ok(started) => {
                    println!("SNTP started");
                    self.sntp = Some(started);
                }
                Err(e) => println!("SNTP start failed: {e}"),
            }
        }

        if actions.start_notifier {
            // PC状態変化などをUIループから送るための送信専用スレッド。
            self.notifier = telegram::start_notifier(
                Arc::clone(app_config),
                Arc::clone(settings),
                https_lock.clone(),
            );
        }

        if actions.start_telegram {
            let client = telegram::Client::new(
                Arc::clone(power_lock),
                operation_lock.clone(),
                Arc::clone(app_config),
                Arc::clone(settings),
                https_lock.clone(),
                battery.clone(),
                wake_watch.clone(),
                sleep_watch.clone(),
            );
            let state_handle = Arc::clone(telegram_state);
            // long pollingでUIやSTATUS更新を止めないよう、Telegramは専用スレッドで動かす。
            match std::thread::Builder::new()
                .stack_size(12 * 1024)
                .spawn(move || client.run(state_handle))
            {
                Ok(_) => {
                    self.telegram_started = true;
                    println!("telegram: polling task started");
                    // 起動通知は polling 開始の初回だけ送る。この `if actions.start_telegram`
                    // ブロックは未起動のときだけ通り、起動後は要求自体が出ないため、
                    // 再接続で誤発火しない。
                    // `Notifier::notify` は mpsc 送信だけで即戻り、送信失敗も
                    // 通知スレッド側でログに留めるため、起動処理を止めない。
                    if let Some(notifier) = self.notifier.as_ref() {
                        notifier.notify(telegram::boot_notification_text());
                    }
                }
                Err(e) => println!("telegram: failed to start polling thread: {e}"),
            }
        }

        if actions.start_alexa {
            let cfg = Arc::clone(app_config);
            let st = Arc::clone(settings);
            let pl = Arc::clone(power_lock);
            let ol = operation_lock.clone();
            let ww = wake_watch.clone();
            match std::thread::Builder::new()
                .stack_size(12 * 1024)
                .spawn(move || crate::alexa::run(cfg, st, pl, ol, ww))
            {
                Ok(_) => {
                    self.alexa_started = true;
                    println!("alexa: ws task started");
                }
                Err(e) => println!("alexa: failed to start ws thread: {e}"),
            }
        }
    }
}
