mod alexa;
mod app_config;
mod board;
mod bridge_client;
mod net;
mod ota;
mod settings;
mod telegram;
mod telegram_root_ca;
mod ui;

/// Git管理外の `config.toml` からビルド時に生成する設定。secretをRustソースへ
/// 直接置くと、コンパイラ警告がソース行をビルドログへ出して漏えいする。
mod build_config {
    include!(concat!(env!("OUT_DIR"), "/generated_config.rs"));
}

use std::cell::RefCell;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use esp_idf_hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;

use app_config::AppConfig;
use backlight::{Action as BacklightAction, SLEEP_TIMEOUT};
use board::{DISPLAY_HEIGHT, DISPLAY_WIDTH, DisplayPins};
use bridge_client::PowerAction;
use settings::RuntimeSettings;
use ui::{Status, TelegramState};

const STATUS_INTERVAL: Duration = battery_read::FULL_READ_INTERVAL;
/// バッテリーIRQラッチの確認周期。USB抜き挿し・充電開始/完了はAXP192が
/// ラッチするので、ここで気づけば最大約1秒で画面へ反映できる。
/// フル読み出し(`read_battery`)はラッチ有りか10秒保険のときだけ行い、
/// 普段は2レジスタ読みだけなのでI2C負荷は無視できる。
const BATTERY_POLL_INTERVAL: Duration = Duration::from_secs(1);
const WIFI_RECONNECT_INTERVAL: Duration = Duration::from_secs(15);
/// タッチのポーリング間隔。取りこぼさない程度に短く、CPUを回しすぎない程度に長く。
const TOUCH_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// タッチUIの現在画面。
enum Screen {
    Main,
    Calendar,
    Confirm(PowerAction),
}

/// Wi-Fi接続後にだけ意味があるサービス(SNTPとTelegram poller)を開始する。
/// 再接続時に何度呼んでもよい。NTP同期は待たない(UIループを止めない。
/// 未同期の時計は電源操作側が拒否する)。
/// 何を始めるかの判定は副作用のない `online_state::OnlineState::transition` に寄せ、
/// ここでは開始の実行だけを行う。
#[allow(clippy::too_many_arguments)]
fn start_online_services(
    sntp: &mut Option<esp_idf_svc::sntp::EspSntp<'static>>,
    telegram_started: &mut bool,
    alexa_started: &mut bool,
    power_lock: &telegram::PowerLock,
    operation_lock: &telegram::OperationLock,
    telegram_state: &Arc<Mutex<telegram::State>>,
    notifier: &mut Option<telegram::Notifier>,
    app_config: &Arc<AppConfig>,
    settings: &Arc<RuntimeSettings>,
    // Telegramのpollingスレッドと通知スレッドで共有するTLS直列化ロック
    // (Issue #127。mbedTLSは実質同時1本のため、両スレッドで同じものを渡す)。
    https_lock: &telegram::HttpsLock,
    // UIループが読んだ最新のバッテリー状態。pollingスレッドはI2Cを持たないため、
    // 読み取り結果の値だけを共有する(Issue #153。`telegram_state` と同じ方式)。
    battery: &telegram::SharedBattery,
    // 起動指示後の待機開始時刻。画面ボタンからの指示はUIループ、`/wake` からの
    // 指示はpollingスレッドで書き、UIループのSTATUS確認で読む(Issue #182)。
    wake_watch: &telegram::SharedWakeWatch,
    // スリープ指示後のオフ通知の抑止状態。`/sleep` 受理でpollingスレッドが書き、
    // UIループのSTATUS確認で読む(Issue #217)。オフになるのを待ってから、
    // オフ確認後はオンに戻るまで抑止する。
    sleep_watch: &telegram::SharedSleepWatch,
) {
    let (_, actions) = online_state::OnlineState::from_parts(
        true,
        sntp.is_some(),
        notifier.is_some(),
        *telegram_started,
    )
    .transition(
        online_state::OnlineEvent::WifiConnected,
        telegram::is_configured(app_config.as_ref()),
    );
    apply_online_actions(
        actions,
        sntp,
        telegram_started,
        alexa_started,
        power_lock,
        operation_lock,
        telegram_state,
        notifier,
        app_config,
        settings,
        https_lock,
        battery,
        wake_watch,
        sleep_watch,
    );
}

/// `transition` が要求した開始だけを実行する。判定は行わない。
#[allow(clippy::too_many_arguments)]
fn apply_online_actions(
    actions: online_state::OnlineActions,
    sntp: &mut Option<esp_idf_svc::sntp::EspSntp<'static>>,
    telegram_started: &mut bool,
    alexa_started: &mut bool,
    power_lock: &telegram::PowerLock,
    operation_lock: &telegram::OperationLock,
    telegram_state: &Arc<Mutex<telegram::State>>,
    notifier: &mut Option<telegram::Notifier>,
    app_config: &Arc<AppConfig>,
    settings: &Arc<RuntimeSettings>,
    https_lock: &telegram::HttpsLock,
    battery: &telegram::SharedBattery,
    wake_watch: &telegram::SharedWakeWatch,
    sleep_watch: &telegram::SharedSleepWatch,
) {
    if actions.start_sntp {
        // m5stack-pc-bridgeはtimestampを検証するため、電源操作前に時計同期が必要になる。
        // ここではSNTP開始だけ行い、同期待ちは別スレッド側に任せる。
        match net::start_sntp() {
            Ok(started) => {
                println!("SNTP started");
                *sntp = Some(started);
            }
            Err(e) => println!("SNTP start failed: {e}"),
        }
    }

    if actions.start_notifier {
        // PC状態変化などをUIループから送るための送信専用スレッド。
        *notifier = telegram::start_notifier(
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
                *telegram_started = true;
                println!("telegram: polling task started");
                // 起動通知は polling 開始の初回だけ送る。この `if actions.start_telegram`
                // ブロックは未起動のときだけ通り、起動後は要求自体が出ないため、
                // 再接続で誤発火しない。
                // `Notifier::notify` は mpsc 送信だけで即戻り、送信失敗も
                // 通知スレッド側でログに留めるため、起動処理を止めない。
                if let Some(notifier) = notifier.as_ref() {
                    notifier.notify(telegram::boot_notification_text());
                }
            }
            Err(e) => println!("telegram: failed to start polling thread: {e}"),
        }
    }

    if !*alexa_started && crate::alexa::is_configured(app_config.as_ref()) {
        let cfg = Arc::clone(app_config);
        let st = Arc::clone(settings);
        let pl = Arc::clone(power_lock);
        let ol = operation_lock.clone();
        let ww = wake_watch.clone();
        let hl = https_lock.clone();
        match std::thread::Builder::new()
            .stack_size(12 * 1024)
            .spawn(move || crate::alexa::run(cfg, st, pl, ol, ww, hl))
        {
            Ok(_) => {
                *alexa_started = true;
                println!("alexa: ws task started");
            }
            Err(e) => println!("alexa: failed to start ws thread: {e}"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoopAction {
    Continue,
    Proceed,
}

#[allow(clippy::too_many_arguments)]
fn poll_wifi(
    wifi_check_at: &mut Instant,
    wifi: &mut Option<net::Wifi>,
    nvs_partition: &EspDefaultNvsPartition,
    app_config: &Arc<AppConfig>,
    status: &mut Status<'_>,
    sntp: &mut Option<esp_idf_svc::sntp::EspSntp<'static>>,
    telegram_started: &mut bool,
    alexa_started: &mut bool,
    power_lock: &telegram::PowerLock,
    operation_lock: &telegram::OperationLock,
    telegram_state: &Arc<Mutex<telegram::State>>,
    notifier: &mut Option<telegram::Notifier>,
    settings: &Arc<RuntimeSettings>,
    https_lock: &telegram::HttpsLock,
    battery_shared: &telegram::SharedBattery,
    wake_watch_shared: &telegram::SharedWakeWatch,
    sleep_watch_shared: &telegram::SharedSleepWatch,
    display: &mut board::Core2Display<'_>,
    toast_text: &Option<String>,
    screen: &Screen,
    clock_minute: &mut i64,
    calendar_day: &mut Option<ui::CalendarDay>,
) -> Result<(), Box<dyn Error>> {
    // Wi-Fi切断時は一定間隔で再接続を試す。
    if wifi_check_at.elapsed() >= WIFI_RECONNECT_INTERVAL {
        *wifi_check_at = Instant::now();
        if let Some(w) = wifi.as_mut() {
            if !w.is_up() {
                println!("Wi-Fi down; reconnecting");
                match w.reconnect() {
                    Ok(()) => println!("Wi-Fi reconnected"),
                    Err(e) => println!("Wi-Fi reconnect failed: {e}"),
                }
            }
        } else {
            // 初回接続失敗時はModemも破棄されるため、再取得して接続を試す。
            println!("Wi-Fi never connected; retrying");
            match net::Wifi::connect_retry(
                nvs_partition.clone(),
                &app_config.wifi_ssid,
                &app_config.wifi_password,
            ) {
                Ok(w) => {
                    println!("Wi-Fi connected");
                    *wifi = Some(w);
                }
                Err(e) => println!("Wi-Fi connect retry failed: {e}"),
            }
        }

        let event = if wifi.as_ref().is_some_and(net::Wifi::is_up) {
            online_state::OnlineEvent::WifiConnected
        } else {
            online_state::OnlineEvent::WifiDisconnected
        };
        let (next, actions) = online_state::OnlineState::from_parts(
            status.wifi_connected,
            sntp.is_some(),
            notifier.is_some(),
            *telegram_started,
        )
        .transition(event, telegram::is_configured(app_config.as_ref()));
        let now_connected = next.is_online();
        if now_connected != status.wifi_connected {
            status.wifi_connected = now_connected;
            if !status.wifi_connected {
                status.pc_online = false;
            }
            // Calendar滞在中もヘッダー(Wi-Fiランプ等)が破綻しないよう追随する。
            refresh_current_screen(
                display,
                &with_toast(status, toast_text),
                screen,
                app_config,
                clock_minute,
                calendar_day,
            )?;
        }
        if now_connected {
            apply_online_actions(
                actions,
                sntp,
                telegram_started,
                alexa_started,
                power_lock,
                operation_lock,
                telegram_state,
                notifier,
                app_config,
                settings,
                https_lock,
                battery_shared,
                wake_watch_shared,
                sleep_watch_shared,
            );
        }
    }
    Ok(())
}

fn sync_telegram_indicator(
    telegram_state: &Arc<Mutex<telegram::State>>,
    status: &mut Status<'_>,
    display: &mut board::Core2Display<'_>,
    toast_text: &Option<String>,
    screen: &Screen,
    app_config: &AppConfig,
    clock_minute: &mut i64,
    calendar_day: &mut Option<ui::CalendarDay>,
) -> Result<(), Box<dyn Error>> {
    let now_telegram = match *telegram::lock_state(telegram_state) {
        telegram::State::Disabled => TelegramState::Disabled,
        telegram::State::Polling => TelegramState::Polling,
        telegram::State::Error => TelegramState::Error,
    };
    if now_telegram != status.telegram {
        status.telegram = now_telegram;
        // Calendar滞在中もヘッダー(Telegramランプ)が破綻しないよう追随する。
        refresh_current_screen(
            display,
            &with_toast(status, toast_text),
            screen,
            app_config,
            clock_minute,
            calendar_day,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn poll_battery(
    battery_fast_at: &mut Instant,
    battery_at: &mut Instant,
    i2c_bus: &RefCell<esp_idf_hal::i2c::I2cDriver<'_>>,
    axp: &mut axp192::Axp192<
        embedded_hal_bus::i2c::RefCellDevice<'_, esp_idf_hal::i2c::I2cDriver<'_>>,
    >,
    battery_shared: &telegram::SharedBattery,
    status: &mut Status<'_>,
    display: &mut board::Core2Display<'_>,
    toast_text: &Option<String>,
    screen: &Screen,
    power_notify: &mut battery::PowerNotify,
    notifier: &Option<telegram::Notifier>,
) -> Result<(), Box<dyn Error>> {
    // Wi-Fi断中も電池表示を止めないため、PC状態の確認とは条件を分ける。
    // 1秒ごとにIRQラッチだけ見て、立っていればすぐ読む。10秒の無条件読みは
    // 取りこぼしの保険。量産Core2はIRQピンが未接続なのでISRは使えない。
    if battery_fast_at.elapsed() >= BATTERY_POLL_INTERVAL {
        *battery_fast_at = Instant::now();
        // ラッチ読みに失敗したら安全側に倒して読む側にする。
        let pending = board::power_event_pending(&mut *i2c_bus.borrow_mut()).unwrap_or(true);
        if battery_read::should_read(pending, battery_at.elapsed()) {
            *battery_at = Instant::now();
            let now_battery = board::read_battery(axp);
            // ラッチが出っぱなしになると次の抜き挿しを見分けられないため、
            // 読み出し後は必ずクリアする。失敗しても次の周期で再試行する。
            if let Err(e) = board::clear_power_irq_status(&mut *i2c_bus.borrow_mut()) {
                println!("battery: failed to clear AXP192 IRQ status (will retry): {e:?}");
            }
            // pollingスレッドはI2Cを持たないため、読み取り結果の値を共有する。
            // 変化の有無に関わらず毎回書く。1秒に1回のMutex獲得は無視できる。
            *telegram::lock_battery(battery_shared) = now_battery;
            // 表示に使う値が変わったときだけ描き直す。毎回描くとちらつく。
            // 判定式はhostテスト済みの `battery::needs_redraw` を使う。
            // 描き直しはヘッダー帯だけ(`redraw_header`)にし、全画面clearは
            // しない。バッテリー表示はヘッダー内にしか無いため(判定自体は
            // PR #161のまま変えない)。
            let prev_state = status.battery.map(|b| b.display_state());
            let next_state = now_battery.map(|b| b.display_state());
            if battery::needs_redraw(prev_state, next_state) {
                status.battery = now_battery;
                // `redraw_header` はヘッダー帯だけ塗り直すため、Mainでも
                // Calendarでも安全に呼べる。Calendar滞在中も電池表示が固まらない。
                if matches!(screen, Screen::Main) || matches!(screen, Screen::Calendar) {
                    ui::redraw_header(display, &with_toast(status, toast_text))?;
                }
            }
        }
        // 毎秒この判定を回すことで5回=約5秒で確定する。読み取り失敗(None)の間は
        // 前回値を観測するので、失敗が通知を誘発しない。
        // 停電ではルーターも落ちるため、復帰後に「戻りました」だけ届くことがある。
        if let Some(known) = status.battery {
            let (next_power, should_notify) = power_notify.poll(known.powered);
            *power_notify = next_power;
            if should_notify && let Some(notifier) = notifier.as_ref() {
                // 文言の正本は `battery::power_state_notification_ja`。
                notifier.notify(battery::power_state_notification_ja(
                    known.powered,
                    known.percent,
                ));
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn poll_pc_status(
    status: &mut Status<'_>,
    status_at: &mut Instant,
    settings: &Arc<RuntimeSettings>,
    status_target_text: &mut String,
    status_targets: &mut Vec<std::net::SocketAddr>,
    status_dns_tried: &mut bool,
    display: &mut board::Core2Display<'_>,
    toast_text: &Option<String>,
    screen: &Screen,
    app_config: &Arc<AppConfig>,
    clock_minute: &mut i64,
    calendar_day: &mut Option<ui::CalendarDay>,
    wake_watch_shared: &telegram::SharedWakeWatch,
    sleep_watch_shared: &telegram::SharedSleepWatch,
    stable_notify: &mut notify_stable::StableNotify,
    notifier: &Option<telegram::Notifier>,
    ota_validated: &mut bool,
    display_ok: bool,
) -> Result<(), Box<dyn Error>> {
    if status.wifi_connected && status_at.elapsed() >= STATUS_INTERVAL {
        *status_at = Instant::now();
        let previous_online = status.pc_online;
        let addr_text = settings.pc_status_addr();
        if addr_text != *status_target_text {
            *status_target_text = addr_text;
            // 実行時の変更はIPv4検証済みのためparseのみ。DNSは引かない。
            *status_targets = config_validation::parse_status_socket_addr(status_target_text)
                .into_iter()
                .collect();
            *status_dns_tried = false;
        }
        if status_targets.is_empty() && !*status_dns_tried {
            // 未解決のままなら1回だけ解決を試みる。失敗しても再試行は
            // せず、設定変更時まで未解決として保持する。
            *status_dns_tried = true;
            *status_targets = net::resolve_status_addr_once(status_target_text);
        }
        let now_online = net::check_pc_online_cached(status_targets, net::STATUS_PROBE_TIMEOUT);
        if now_online != status.pc_online {
            status.pc_online = now_online;
            println!("PC status changed: online={}", status.pc_online);
        }

        // 単調時計の経過秒で判定する(NTPに依存しない)。成功時は所要時間付きで
        // 送り、安定通知側を既済に進める(10秒後の通知と二重にしない)。
        // **ガードを `match *lock(..)` の対象に置いたまま取り直さない。**
        // `match` が終わるまで解放されず自己デッドロックする(Issue #182)。
        let started = telegram::wake_watch_started(wake_watch_shared);
        let wake_notice = match started {
            None => None,
            Some(started_at) => {
                let elapsed_secs = started_at.elapsed().as_secs();
                let (next, notice) =
                    wake_check::WakeWatch { waiting: true }.poll(now_online, elapsed_secs);
                if !next.waiting {
                    telegram::clear_wake_watch(wake_watch_shared);
                }
                notice.map(|notice| (notice, elapsed_secs))
            }
        };
        let wake_succeeded = matches!(wake_notice, Some((wake_check::WakeNotice::Succeeded, _)));
        // 成功時は安定通知側を既済に進めたため、下の安定通知は回さない。
        // そうしないと10秒後に同じオンが「PCが起動しました。」として
        // もう一度飛ぶ。
        match wake_notice {
            Some((wake_check::WakeNotice::Succeeded, elapsed_secs)) => {
                stable_notify.notified_online = Some(true);
                stable_notify.notify_streak = 0;
                if let Some(notifier) = notifier.as_ref() {
                    // 文言の正本は `wake_check::wake_succeeded_text`。
                    notifier.notify(wake_check::wake_succeeded_text(elapsed_secs));
                }
            }
            Some((wake_check::WakeNotice::TimedOut, elapsed_secs)) => {
                if let Some(notifier) = notifier.as_ref() {
                    // 文言の正本は `wake_check::wake_timed_out_text`。
                    notifier.notify(wake_check::wake_timed_out_text(elapsed_secs));
                }
            }
            None => {}
        }

        // 安定通知の判定(`notify_stable::StableNotify::poll`、Issue #217の抑止を含む)は
        // 純粋ロジックに寄せ、ここでは送信だけ行う。起動成功通知で既済のときは
        // 同じオンを送らない(上の `wake_succeeded` 判定で既済化済み)。
        // **ガードは `poll_sleep_watch` の中で一度だけ取り、その中で
        // `poll`→書き戻しまで行う。**
        let suppress_off = telegram::poll_sleep_watch(sleep_watch_shared, now_online);
        let (next_stable, should_notify) =
            stable_notify.poll(now_online, wake_succeeded, suppress_off);
        *stable_notify = next_stable;
        if should_notify && let Some(notifier) = notifier.as_ref() {
            // 状態表示(オン/オフ)ではなく出来事(起動/停止)で通知する。
            // 文言の正本は `net::pc_state_notification_ja`。
            notifier.notify(net::pc_state_notification_ja(now_online).to_string());
        }
        // 表示内容が変わったときだけ描き直す。`draw_main`は全画面消去から
        // 始まるため、10秒ごとに無条件で呼ぶとその周期で画面がちらつく。
        // PC状態の変化はカード・ボタン配置に影響するため全画面描き直す
        // (Issue #160)。バッテリーの変化はポーリング側でヘッダーだけ描き直す。
        // Calendar滞在中もPC状態の変化に追随し、REBOOT/SHUTDOWNの
        // 表示条件をMainと一致させる。
        if status.pc_online != previous_online {
            refresh_current_screen(
                display,
                &with_toast(status, toast_text),
                screen,
                app_config,
                clock_minute,
                calendar_day,
            )?;
        }

        // 通ったときだけ新slotをvalidにする。通らなければ次回起動で旧slotへ戻る。
        // 失敗してもpanicしない(戻る方向が安全側)。
        if !*ota_validated && display_ok {
            let checks = pc_remote_signing::BootChecks {
                display_ok,
                wifi_connected: status.wifi_connected,
            };
            match crate::ota::mark_app_valid_after_self_test(&checks) {
                Ok(true) => {
                    *ota_validated = true;
                    println!("ota: boot self-test passed, marked app valid");
                }
                // この呼び出し条件(display_ok・wifi_connectedともに真)では
                // 自己診断は必ず通る。将来条件が変わっても ota_validated を
                // 立てなければ次周期に再評価されるため、何もしない。
                Ok(false) => {}
                Err(e) => println!("ota: mark app valid failed (will retry): {e}"),
            }
        }
    }
    Ok(())
}

fn sync_lock_indicator(
    operation_lock: &telegram::OperationLock,
    status: &mut Status<'_>,
    display: &mut board::Core2Display<'_>,
    toast_text: &Option<String>,
    screen: &Screen,
    app_config: &AppConfig,
    clock_minute: &mut i64,
    calendar_day: &mut Option<ui::CalendarDay>,
) -> Result<(), Box<dyn Error>> {
    // ロック状態はTelegramスレッド側から変わるので、画面表示へ反映する。
    let now_locked = operation_lock.is_locked();
    if now_locked != status.locked {
        status.locked = now_locked;
        // Calendar滞在中もLOCK表示とボタンの有効・無効表示を追随させる。
        refresh_current_screen(
            display,
            &with_toast(status, toast_text),
            screen,
            app_config,
            clock_minute,
            calendar_day,
        )?;
    }
    Ok(())
}

fn apply_brightness_change(
    settings: &Arc<RuntimeSettings>,
    applied_brightness: &mut u8,
    axp: &mut axp192::Axp192<
        embedded_hal_bus::i2c::RefCellDevice<'_, esp_idf_hal::i2c::I2cDriver<'_>>,
    >,
) {
    // 明るさ設定の即時反映(Issue #167)。Telegramでの変更確定はpollingスレッドが
    // NVSと共有メモリまで更新するため、I2Cを持つUIループが変化を見てDCDC3へ
    // 適用する。変化時のみI2Cを触り、通常時はMutex取得1回だけで済ませる。
    // 値はパーセントでありsecretではないためログへ出してよい。
    let now_brightness = settings.brightness_percent();
    if now_brightness != *applied_brightness {
        match board::apply_brightness(axp, now_brightness) {
            Ok(()) => {
                println!("brightness changed: {applied_brightness} -> {now_brightness}");
                *applied_brightness = now_brightness;
            }
            Err(e) => println!("brightness apply failed: {e:?}"),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_backlight(
    backlight_on: &mut bool,
    touch_rising_edge: bool,
    last_touch_activity_at: &mut Instant,
    axp: &mut axp192::Axp192<
        embedded_hal_bus::i2c::RefCellDevice<'_, esp_idf_hal::i2c::I2cDriver<'_>>,
    >,
    applied_brightness: u8,
    display: &mut board::Core2Display<'_>,
    status: &Status<'_>,
    toast_text: &Option<String>,
    screen: &Screen,
    app_config: &AppConfig,
    clock_minute: &mut i64,
    calendar_day: &mut Option<ui::CalendarDay>,
) -> Result<LoopAction, Box<dyn Error>> {
    // スリープ(Issue #168)。LDO2(LCD+タッチ電源)は触らないため、消灯中も
    // タッチ検出自体は生きている。復帰用の最初のタッチはここで消費し、
    // 下のボタン判定へは渡さない(誤操作防止)。
    match backlight::decide(
        *backlight_on,
        touch_rising_edge,
        last_touch_activity_at.elapsed(),
    ) {
        BacklightAction::None => {}
        BacklightAction::ResetIdle => {
            *last_touch_activity_at = Instant::now();
        }
        BacklightAction::TurnOff => match board::set_backlight_on(axp, false) {
            Ok(()) => {
                *backlight_on = false;
                println!("sleep: backlight off (idle {}s)", SLEEP_TIMEOUT.as_secs());
            }
            Err(e) => println!("sleep: backlight off failed: {e:?}"),
        },
        BacklightAction::Wake => {
            match board::apply_brightness(axp, applied_brightness) {
                Ok(()) => {
                    *backlight_on = true;
                    *last_touch_activity_at = Instant::now();
                    println!("sleep: backlight on (touch)");
                }
                Err(e) => println!("sleep: backlight on failed: {e:?}"),
            }
            // 復帰時の再描画(Issue #172)。消灯中は描画しないため、ここで現在の
            // 画面を描き直して時計帯を最新の分へ戻す。`screen` は借用だけにし、
            // 確認画面を開いたまま消灯した場合も復帰後に確認画面を維持する。
            if let Screen::Confirm(action) = screen {
                ui::draw_confirm(display, *action)?;
            } else {
                refresh_current_screen(
                    display,
                    &with_toast(status, toast_text),
                    screen,
                    app_config,
                    clock_minute,
                    calendar_day,
                )?;
            }
            return Ok(LoopAction::Continue);
        }
    }
    Ok(LoopAction::Proceed)
}

#[allow(clippy::too_many_arguments)]
fn handle_touch_action(
    touch_point: Option<(i32, i32)>,
    touch_was_down: bool,
    screen: &mut Screen,
    display: &mut board::Core2Display<'_>,
    status: &Status<'_>,
    toast_text: &mut Option<String>,
    toast_at: &mut Instant,
    app_config: &Arc<AppConfig>,
    settings: &Arc<RuntimeSettings>,
    power_lock: &telegram::PowerLock,
    operation_lock: &telegram::OperationLock,
    wake_watch_shared: &telegram::SharedWakeWatch,
    notifier: &Option<telegram::Notifier>,
    clock_minute: &mut i64,
    calendar_day: &mut Option<ui::CalendarDay>,
) -> Result<LoopAction, Box<dyn Error>> {
    if let Some((x, y)) = touch_point
        && !touch_was_down
    {
        // 判定対象は今表示している画面のボタンだけにする。全画面分を見ると
        // Main画面の空白(OK_BUTTONの領域)をタップしただけでトーストが出る。
        // CANCELは電源操作ではないため
        // ロック中でも通す(でないと確認画面から戻れない)。
        let power_button_tapped = match screen {
            Screen::Main | Screen::Calendar => {
                ui::WAKE_BUTTON.contains(x, y)
                    || ui::REBOOT_BUTTON.contains(x, y)
                    || ui::SHUTDOWN_BUTTON.contains(x, y)
            }
            Screen::Confirm(_) => ui::OK_BUTTON.contains(x, y),
        };
        if power_button_tapped && operation_lock.is_locked() {
            reject_locked(
                display,
                status,
                toast_text,
                toast_at,
                screen,
                app_config,
                clock_minute,
            )?;
            return Ok(LoopAction::Continue);
        }

        match screen {
            // 電源ボタン行はMain/Calendarで共通のため、電源操作はまとめて
            // 処理し、画面固有の遷移(時計帯・BACK)だけ分ける。
            Screen::Main | Screen::Calendar => {
                if ui::WAKE_BUTTON.contains(x, y) {
                    println!("WAKE tapped at x={x} y={y}");
                    let _guard = telegram::lock_power(power_lock);
                    // status.lockedはループ先頭で読んだ値なので、判定から
                    // ここまでの間にTelegramの/lockが通っている可能性がある。
                    // 実行直前に共有状態を直接見る。
                    if operation_lock.is_locked() {
                        reject_locked(
                            display,
                            status,
                            toast_text,
                            toast_at,
                            screen,
                            app_config,
                            clock_minute,
                        )?;
                        return Ok(LoopAction::Continue);
                    }
                    *toast_text = Some(toast_expiry::SENDING_TEXT.to_string());
                    *toast_at = Instant::now();
                    refresh_current_screen(
                        display,
                        &with_toast(status, toast_text),
                        screen,
                        app_config,
                        clock_minute,
                        calendar_day,
                    )?;
                    let (toast, report) = match net::send_wake_on_lan(
                        &app_config.pc_mac_address,
                        settings.wol_port(),
                    ) {
                        Ok(()) => {
                            println!("WOL sent");
                            // 画面のトーストはASCIIフォントのため英語のまま。
                            telegram::begin_wake_watch(wake_watch_shared, status.pc_online);
                            ("Magic packet sent", wake_check::wake_request_text())
                        }
                        Err(e) => {
                            println!("WOL failed: {e}");
                            ("WOL failed", wake_check::wake_request_failed_text())
                        }
                    };
                    notify_panel_action(notifier.as_ref(), report);
                    *toast_text = Some(toast.to_string());
                    *toast_at = Instant::now();
                    refresh_current_screen(
                        display,
                        &with_toast(status, toast_text),
                        screen,
                        app_config,
                        clock_minute,
                        calendar_day,
                    )?;
                } else if status.pc_online && ui::REBOOT_BUTTON.contains(x, y) {
                    *screen = Screen::Confirm(PowerAction::Reboot);
                    ui::draw_confirm(display, PowerAction::Reboot)?;
                } else if status.pc_online && ui::SHUTDOWN_BUTTON.contains(x, y) {
                    *screen = Screen::Confirm(PowerAction::Shutdown);
                    ui::draw_confirm(display, PowerAction::Shutdown)?;
                } else if matches!(screen, Screen::Main) && ui::CLOCK_TAP_ZONE.contains(x, y) {
                    // 時計帯タップでCalendar画面へ(Issue #173)。
                    // 電源操作ではないためLOCK中でも許可する。
                    // タップ領域は電源ボタン行と重ならない内側に絞ってある。
                    println!("clock tapped at x={x} y={y}");
                    *screen = Screen::Calendar;
                    refresh_calendar(
                        display,
                        &with_toast(status, toast_text),
                        app_config,
                        calendar_day,
                    )?;
                } else if matches!(screen, Screen::Calendar)
                    && ui::CALENDAR_BACK_BUTTON.contains(x, y)
                {
                    // BACKボタン。電源ボタン行と重ならない専用座標のため、
                    // 電源ボタン判定の後に置いても見た目と結果が一致する。
                    // LOCK中でも表示切替は許可する。
                    println!("calendar BACK tapped at x={x} y={y}");
                    *screen = Screen::Main;
                    refresh_main(
                        display,
                        &with_toast(status, toast_text),
                        app_config,
                        clock_minute,
                    )?;
                }
                // カレンダーグリッド等の空白タップは何も起こさない。
            }
            Screen::Confirm(action) => {
                let action = *action;
                if ui::CANCEL_BUTTON.contains(x, y) {
                    println!("{} cancelled", action.slug());
                    *screen = Screen::Main;
                    *toast_text = None;
                    refresh_main(display, status, app_config, clock_minute)?;
                } else if ui::OK_BUTTON.contains(x, y) {
                    println!("{} confirmed", action.slug());
                    let _guard = telegram::lock_power(power_lock);
                    // WAKEと同じ理由で、実行直前にロックを再確認する。
                    if operation_lock.is_locked() {
                        reject_locked(
                            display,
                            status,
                            toast_text,
                            toast_at,
                            screen,
                            app_config,
                            clock_minute,
                        )?;
                        return Ok(LoopAction::Continue);
                    }
                    let pc_ip_address = settings.pc_ip_address();
                    *screen = Screen::Main;
                    *toast_text = Some(toast_expiry::SENDING_TEXT.to_string());
                    *toast_at = Instant::now();
                    refresh_main(
                        display,
                        &with_toast(status, toast_text),
                        app_config,
                        clock_minute,
                    )?;
                    let (toast, report) = match bridge_client::send_command(
                        action,
                        app_config.as_ref(),
                        &pc_ip_address,
                    ) {
                        Ok(code) if bridge_client::is_accepted(code) => (
                            "Command accepted".to_string(),
                            bridge_client::accepted_text(action),
                        ),
                        Ok(code) => (
                            format!("Command rejected ({code})"),
                            bridge_client::rejected_text(action, code),
                        ),
                        Err(e) => {
                            println!("bridge command failed: {e}");
                            (
                                toast_expiry::send_failed_text(
                                    toast_expiry::is_bridge_unreachable(&e.to_string()),
                                )
                                .to_string(),
                                bridge_client::failed_text(action),
                            )
                        }
                    };
                    notify_panel_action(notifier.as_ref(), &report);
                    *toast_text = Some(toast);
                    *toast_at = Instant::now();
                    *screen = Screen::Main;
                    refresh_main(
                        display,
                        &with_toast(status, toast_text),
                        app_config,
                        clock_minute,
                    )?;
                }
            }
        }
    }
    Ok(LoopAction::Proceed)
}

fn expire_toast(
    toast_text: &mut Option<String>,
    toast_at: Instant,
    display: &mut board::Core2Display<'_>,
    status: &Status<'_>,
    screen: &Screen,
    app_config: &AppConfig,
    clock_minute: &mut i64,
    calendar_day: &mut Option<ui::CalendarDay>,
) -> Result<(), Box<dyn Error>> {
    if toast_expiry::is_expired(toast_text.is_some(), toast_at.elapsed()) {
        *toast_text = None;
        refresh_current_screen(
            display,
            status,
            screen,
            app_config,
            clock_minute,
            calendar_day,
        )?;
    }
    Ok(())
}

fn update_clock_band(
    backlight_on: bool,
    screen: &Screen,
    app_config: &AppConfig,
    clock_minute: &mut i64,
    display: &mut board::Core2Display<'_>,
) -> Result<(), Box<dyn Error>> {
    // 時計帯の更新(Issue #172)。表示中の分が変わったときだけ帯を描き直し、
    // 秒単位の描画や余計なちらつきを避ける。消灯中はスキップし、復帰時の
    // 再描画で最新表示へ戻す。Calendar滞在中は走らせない(Issue #173)。
    if backlight_on && matches!(screen, Screen::Main) {
        let now_minute = current_clock_minute(app_config);
        if now_minute != *clock_minute {
            *clock_minute = now_minute;
            ui::redraw_clock(display, &current_clock(app_config))?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_calendar_view(
    backlight_on: bool,
    screen: &Screen,
    app_config: &AppConfig,
    calendar_day: &mut Option<ui::CalendarDay>,
    display: &mut board::Core2Display<'_>,
    toast_text: &Option<String>,
    status: &Status<'_>,
) -> Result<(), Box<dyn Error>> {
    // Calendar滞在中の日付変化(Issue #173)。時計帯の分更新は走らせないが、
    // 日が変わったときだけグリッドとハイライトを描き直す。消灯中は
    // スキップし、復帰時の再描画に任せる。未同期->同期の遷移(None->Some)でも
    // 1回描き直し、`NO CLOCK` から当月グリッドへ切り替える。
    if backlight_on && matches!(screen, Screen::Calendar) {
        let now_day = ui::calendar_date(now_unix_secs(), app_config.timezone_offset_hours);
        if calendar_update::needs_redraw(*calendar_day, now_day) {
            refresh_calendar(
                display,
                &with_toast(status, toast_text),
                app_config,
                calendar_day,
            )?;
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    esp_idf_sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    println!("m5remote-rust boot (pure Rust stack)");

    let peripherals = Peripherals::take()?;
    let nvs_partition = EspDefaultNvsPartition::take()?;
    let app_config = Arc::new(AppConfig::load(nvs_partition.clone()));
    // Telegramから実行時に変更できる設定値(pc_ip_address/wol_port/brightness)。
    // AppConfigは起動時の読み取り専用スナップショットのまま残す。
    let settings = Arc::new(RuntimeSettings::new(&app_config, nvs_partition.clone())?);

    // AXP192とタッチコントローラーは同じI2Cバスを共有する。
    let mut i2c = board::new_i2c(
        peripherals.i2c0,
        peripherals.pins.gpio21.into(),
        peripherals.pins.gpio22.into(),
    )?;
    // 給電・充電系のIRQだけ有効化する。他用途のビットは温存する。
    // 量産Core2のAXP192 IRQピンはESP32に未接続のためGPIO割り込みは使わず、
    // ラッチをメインループで確認する方式にする(詳細は `board.rs` のコメント)。
    board::enable_power_irqs(&mut i2c).map_err(|e| format!("AXP192 IRQ init failed: {e:?}"))?;
    println!("AXP192 power IRQs enabled");
    let i2c_bus = RefCell::new(i2c);

    let mut axp = board::new_axp(&i2c_bus);
    board::init_power(&mut axp, settings.brightness_percent())
        .map_err(|e| format!("AXP192 init failed: {e:?}"))?;
    println!("AXP192 initialized");

    let mut display = board::init_display(
        peripherals.spi2,
        DisplayPins {
            sclk: peripherals.pins.gpio18,
            mosi: peripherals.pins.gpio23,
            dc: peripherals.pins.gpio15,
            cs: peripherals.pins.gpio5,
        },
    )?;
    println!("display initialized: {DISPLAY_WIDTH}x{DISPLAY_HEIGHT}");

    let mut touch = board::new_touch(&i2c_bus);
    match touch.init() {
        Ok(()) => println!("touch initialized: info={:?}", touch.get_info()),
        Err(e) => println!("touch init failed: {e:?}"),
    }

    let mut status = Status {
        wifi_connected: false,
        pc_online: false,
        telegram: TelegramState::Disabled,
        locked: false,
        battery: None,
        toast: None,
    };
    let mut toast_text: Option<String> = None;
    // 画面に出ている時計の内容を表すキー(Issue #172)。
    // 全画面再描画と分更新のたびに更新する。
    let mut clock_minute = current_clock_minute(&app_config);
    // Calendar画面に出ている日付(Issue #173)。未同期時はNone。
    // 日付が変わったときだけCalendarを描き直すために使う。
    let mut calendar_day: Option<ui::CalendarDay> = None;
    refresh_main(
        &mut display,
        &Status {
            toast: Some("connecting Wi-Fi..."),
            ..status
        },
        &app_config,
        &mut clock_minute,
    )?;

    // UI操作とTelegram操作からの電源操作を直列化する。
    let power_lock: telegram::PowerLock = Arc::new(Mutex::new(()));
    // Telegramの /lock で操作を止められるようにする。パネル操作にも効かせるため
    // UIループとTelegramスレッドで共有する。
    let operation_lock = telegram::OperationLock::default();
    let telegram_state = Arc::new(Mutex::new(telegram::State::Disabled));
    let mut sntp: Option<esp_idf_svc::sntp::EspSntp<'static>> = None;
    let mut telegram_started = false;
    let mut alexa_started = false;
    let mut notifier: Option<telegram::Notifier> = None;
    // Telegramのpollingスレッドと通知スレッドで共有するTLS直列化ロック。
    // mbedTLSは実質同時1本のため、両スレッドへ同じものを渡す(Issue #127)。
    let https_lock: telegram::HttpsLock = Arc::new(Mutex::new(()));
    // UIループが読んだ最新のバッテリー状態をpollingスレッドと共有する。
    // I2Cドライバ自体は共有せず、読み取り結果の値だけを渡す(Issue #153)。
    // 初期値はNoneで、最初の読み取りが終わるまでの `/status` は「不明」と出す。
    let battery_shared: telegram::SharedBattery = Arc::new(Mutex::new(None));
    // 起動指示後の待機開始時刻。画面ボタンからはUIループ、`/wake` からは
    // pollingスレッドが書き、UIループのSTATUS確認で読む(Issue #182)。
    // 初期値はNone(待機なし)。
    let wake_watch_shared: telegram::SharedWakeWatch = Arc::new(Mutex::new(None));
    // スリープ指示後のオフ通知の抑止状態。`/sleep` 受理でpollingスレッドが書き、
    // UIループのSTATUS確認で読む(Issue #217)。初期値は抑止なし。
    let sleep_watch_shared: telegram::SharedSleepWatch =
        Arc::new(Mutex::new(wake_check::SleepWatch::idle()));
    if !telegram::is_configured(app_config.as_ref()) {
        println!("telegram: disabled (token or user id is a placeholder)");
    }

    // Wifiハンドルは接続維持に必要なのでプログラム終了まで保持する。
    // 初回接続に失敗しても、下の再接続処理で定期的に復旧を試す。
    let mut wifi = match net::Wifi::connect(
        peripherals.modem,
        nvs_partition.clone(),
        &app_config.wifi_ssid,
        &app_config.wifi_password,
    ) {
        Ok(wifi) => {
            println!("Wi-Fi connected");
            Some(wifi)
        }
        Err(e) => {
            println!("Wi-Fi connect failed: {e}");
            None
        }
    };
    status.wifi_connected = wifi.as_ref().is_some_and(net::Wifi::is_up);
    // STATUS確認先は起動時に解決し、結果を保持する。UIループ内で毎回
    // `to_socket_addrs()` を実行すると旧NVSのホスト名で画面もタッチも止まる
    // (Issue #248)。Wi-Fi未接続の起動時はDNSを引かず、接続後の最初の
    // STATUS確認で1回だけ解決する。
    let mut status_target_text = settings.pc_status_addr();
    let mut status_targets: Vec<std::net::SocketAddr> = if status.wifi_connected {
        net::resolve_status_addr_once(&status_target_text)
    } else {
        config_validation::parse_status_socket_addr(&status_target_text)
            .into_iter()
            .collect()
    };
    // DNSを試したか。未試行と解決失敗を区別し、失敗後の再解決で
    // UIループを止め続けないための旗。
    let mut status_dns_tried = status.wifi_connected;
    if status.wifi_connected {
        start_online_services(
            &mut sntp,
            &mut telegram_started,
            &mut alexa_started,
            &power_lock,
            &operation_lock,
            &telegram_state,
            &mut notifier,
            &app_config,
            &settings,
            &https_lock,
            &battery_shared,
            &wake_watch_shared,
            &sleep_watch_shared,
        );
    }

    refresh_main(&mut display, &status, &app_config, &mut clock_minute)?;

    // 起動自己診断の材料。display初期化と描画がここまで `?` で通ったことが
    // 「画面が動いた」の証拠になる。失敗していたらmain自体がErrで終わり、
    // 下のvalidマークへは届かない(壊れたfirmwareはvalidにならない)。
    let display_ok = true;
    // OTA後の新slotをvalidとマークしたか。Wi-Fi接続中にSTATUS周期(10秒)で
    // 再試行する。一時的な接続失敗だけで正常firmwareを戻さないため。
    // `mark_app_valid_after_self_test` は未pendingの通常起動ではno-opなので、
    // 毎起動呼んでも無害(詳細は `ota.rs` のコメントを参照)。
    let mut ota_validated = false;

    let mut screen = Screen::Main;
    let mut status_at = Instant::now();
    // バッテリー読みはPC状態確認とは別周期で回す(Wi-Fi断でも止めないため)。
    let mut battery_at = Instant::now();
    // IRQラッチ確認の高速周期。フル読み出しの要否判定だけに使う。
    let mut battery_fast_at = Instant::now();
    let mut wifi_check_at = Instant::now();
    let mut toast_at = Instant::now();
    let mut touch_was_down = false;
    // 画面表示とは別に持ち、瞬断での連投を防ぐ。起動直後の最初の観測は通知せず
    // 基準値として取り込む(そうしないと再起動のたびに通知が飛ぶ)。
    // 判定はhostテスト済みの `notify_stable::StableNotify::poll` に寄せる。
    let mut stable_notify = notify_stable::StableNotify::new();
    // Telegramへ通知済みの給電状態。PC状態通知と同じ考え方で、
    // 起動直後の最初の観測は通知せず基準値として取り込み、同じ観測が
    // `battery::POWER_NOTIFY_STABLE_POLLS` 回連続したときだけ通知する。
    // 判定はhostテスト済みの `battery::PowerNotify::poll` に寄せる。
    let mut power_notify = battery::PowerNotify::new();
    // 直近にDCDC3へ反映した明るさ。`init_power` で起動時の保存値を反映済みのため
    // 初期値は現在値にし、起動直後の余計なI2C書き込みをしない。
    let mut applied_brightness = settings.brightness_percent();
    // スリープ(Issue #168)。バックライトの点灯状態と、最後にタッチを検知した
    // 時刻を持つ。起動直後は点灯・今を基準にする。
    let mut backlight_on = true;
    let mut last_touch_activity_at = Instant::now();

    loop {
        poll_wifi(
            &mut wifi_check_at,
            &mut wifi,
            &nvs_partition,
            &app_config,
            &mut status,
            &mut sntp,
            &mut telegram_started,
            &mut alexa_started,
            &power_lock,
            &operation_lock,
            &telegram_state,
            &mut notifier,
            &settings,
            &https_lock,
            &battery_shared,
            &wake_watch_shared,
            &sleep_watch_shared,
            &mut display,
            &toast_text,
            &screen,
            &mut clock_minute,
            &mut calendar_day,
        )?;

        sync_telegram_indicator(
            &telegram_state,
            &mut status,
            &mut display,
            &toast_text,
            &screen,
            &app_config,
            &mut clock_minute,
            &mut calendar_day,
        )?;

        poll_battery(
            &mut battery_fast_at,
            &mut battery_at,
            &i2c_bus,
            &mut axp,
            &battery_shared,
            &mut status,
            &mut display,
            &toast_text,
            &screen,
            &mut power_notify,
            &notifier,
        )?;

        poll_pc_status(
            &mut status,
            &mut status_at,
            &settings,
            &mut status_target_text,
            &mut status_targets,
            &mut status_dns_tried,
            &mut display,
            &toast_text,
            &screen,
            &app_config,
            &mut clock_minute,
            &mut calendar_day,
            &wake_watch_shared,
            &sleep_watch_shared,
            &mut stable_notify,
            &notifier,
            &mut ota_validated,
            display_ok,
        )?;

        sync_lock_indicator(
            &operation_lock,
            &mut status,
            &mut display,
            &toast_text,
            &screen,
            &app_config,
            &mut clock_minute,
            &mut calendar_day,
        )?;

        apply_brightness_change(&settings, &mut applied_brightness, &mut axp);

        // タッチの立ち上がりだけを見ることで、1回のタップで1回だけ実行する。
        let touch_point = match touch.get_touch_event() {
            Ok(event) => event.p1.map(|p| (i32::from(p.x), i32::from(p.y))),
            Err(_) => None,
        };
        let touch_down = touch_point.is_some();
        let touch_rising_edge = touch_down && !touch_was_down;

        if handle_backlight(
            &mut backlight_on,
            touch_rising_edge,
            &mut last_touch_activity_at,
            &mut axp,
            applied_brightness,
            &mut display,
            &status,
            &toast_text,
            &screen,
            &app_config,
            &mut clock_minute,
            &mut calendar_day,
        )? == LoopAction::Continue
        {
            touch_was_down = touch_down;
            std::thread::sleep(TOUCH_POLL_INTERVAL);
            continue;
        }

        if handle_touch_action(
            touch_point,
            touch_was_down,
            &mut screen,
            &mut display,
            &status,
            &mut toast_text,
            &mut toast_at,
            &app_config,
            &settings,
            &power_lock,
            &operation_lock,
            &wake_watch_shared,
            &notifier,
            &mut clock_minute,
            &mut calendar_day,
        )? == LoopAction::Continue
        {
            touch_was_down = touch_down;
            std::thread::sleep(TOUCH_POLL_INTERVAL);
            continue;
        }
        touch_was_down = touch_down;

        expire_toast(
            &mut toast_text,
            toast_at,
            &mut display,
            &status,
            &screen,
            &app_config,
            &mut clock_minute,
            &mut calendar_day,
        )?;

        update_clock_band(
            backlight_on,
            &screen,
            &app_config,
            &mut clock_minute,
            &mut display,
        )?;

        update_calendar_view(
            backlight_on,
            &screen,
            &app_config,
            &mut calendar_day,
            &mut display,
            &toast_text,
            &status,
        )?;

        std::thread::sleep(TOUCH_POLL_INTERVAL);
    }
}

/// 本体パネルからの操作結果をTelegramへ通知する。
///
/// Telegram経由の操作はその場でチャットへ返信されるが、パネル操作は画面の
/// トーストで完結してしまう。外出中に「誰かが本体を触った」ことへ気づける
/// ように、パネル操作であることが分かる文言で送る。
fn notify_panel_action(notifier: Option<&telegram::Notifier>, text: &str) {
    if let Some(notifier) = notifier {
        notifier.notify(format!("[本体パネル操作] {text}"));
    }
}

/// ロック中に電源操作を弾いたときのトースト。無反応だと故障と区別がつかない
/// ため、解除方法まで出す。画面はASCIIフォントなので英語。
const LOCKED_TOAST: &str = "Locked (/unlock in Telegram)";

/// ロック中の操作を弾き、理由をトーストで表示してメイン画面へ戻す。
/// 呼び出し側はこの後ループを`continue`する。
fn reject_locked(
    display: &mut board::Core2Display<'_>,
    status: &Status<'_>,
    toast_text: &mut Option<String>,
    toast_at: &mut Instant,
    screen: &mut Screen,
    app_config: &AppConfig,
    clock_minute: &mut i64,
) -> Result<(), Box<dyn std::error::Error>> {
    *toast_text = Some(LOCKED_TOAST.to_string());
    *toast_at = Instant::now();
    *screen = Screen::Main;
    refresh_main(
        display,
        &with_toast(status, toast_text),
        app_config,
        clock_minute,
    )
}

/// UNIX時刻(秒)。システム時刻を読めない場合は0を返す。
/// 信頼できる時刻かどうかは呼び出し側が `net::is_ntp_synced` で判定する。
fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// メイン画面へ表示する時計文字列(Issue #172)。
/// 既存の `timezone_offset_hours` を使い、新しい設定は増やさない。
fn current_clock(app_config: &AppConfig) -> ui::ClockStrings {
    ui::clock_strings(now_unix_secs(), app_config.timezone_offset_hours)
}

/// 画面に出ている時計内容を表すローカル分の値。
/// NTP未同期中は `i64::MIN` にし、同期状態が変わったときも必ず1回描き直す。
fn current_clock_minute(app_config: &AppConfig) -> i64 {
    let unix = now_unix_secs();
    if !net::is_ntp_synced(unix) {
        return i64::MIN;
    }
    (unix + app_config.timezone_offset_hours * 3600).div_euclid(60)
}

/// 時計を含めてメイン画面全体を描き直す。
/// 表示した分を記録し、全画面描画直後の時計帯だけの再描画を避ける。
fn refresh_main(
    display: &mut board::Core2Display<'_>,
    status: &Status<'_>,
    app_config: &AppConfig,
    clock_minute: &mut i64,
) -> Result<(), Box<dyn std::error::Error>> {
    *clock_minute = current_clock_minute(app_config);
    ui::draw_main(display, status, &current_clock(app_config))
}

/// Calendar画面全体を描き直す(Issue #173)。
/// 表示した日付を記録し、日付変化の検出に使う。未同期時はNoneのまま残し、
/// 同期した瞬間の遷移も検出できるようにする。
fn refresh_calendar(
    display: &mut board::Core2Display<'_>,
    status: &Status<'_>,
    app_config: &AppConfig,
    calendar_day: &mut Option<ui::CalendarDay>,
) -> Result<(), Box<dyn std::error::Error>> {
    let unix = now_unix_secs();
    *calendar_day = ui::calendar_date(unix, app_config.timezone_offset_hours);
    ui::draw_calendar(
        display,
        status,
        &ui::calendar_view(unix, app_config.timezone_offset_hours),
    )
}

/// 現在の画面(Main/Calendar)を状態に合わせて描き直す。
/// Confirm画面は操作途中の表示を保つため描き直さない(消灯復帰など明示的な
/// 場面だけが `ui::draw_confirm` を呼ぶ)。
fn refresh_current_screen(
    display: &mut board::Core2Display<'_>,
    status: &Status<'_>,
    screen: &Screen,
    app_config: &AppConfig,
    clock_minute: &mut i64,
    calendar_day: &mut Option<ui::CalendarDay>,
) -> Result<(), Box<dyn std::error::Error>> {
    match screen {
        Screen::Main => refresh_main(display, status, app_config, clock_minute),
        Screen::Calendar => refresh_calendar(display, status, app_config, calendar_day),
        Screen::Confirm(_) => Ok(()),
    }
}

fn with_toast<'a>(status: &Status<'a>, toast: &'a Option<String>) -> Status<'a> {
    Status {
        toast: toast.as_deref(),
        ..*status
    }
}
