mod alexa;
mod app_config;
mod board;
mod bridge_client;
mod net;
mod online_services;
mod ota;
mod settings;
mod telegram;
mod telegram_root_ca;
mod ui;

/// Git管理外の `config.toml` からビルド時に生成する設定。secretをRustソースへ
/// 直接置くと、コンパイラ警告がソース行をビルドログへ出して漏えいする。
#[expect(dead_code, reason = "生成する定数のうち一部だけを使う")]
mod build_config {
    include!(concat!(env!("OUT_DIR"), "/generated_config.rs"));
}

use std::cell::RefCell;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use embedded_hal_bus::i2c::RefCellDevice;
use esp_idf_hal::i2c::I2cDriver;
use esp_idf_hal::peripherals::Peripherals;
use esp_idf_svc::nvs::EspDefaultNvsPartition;

use app_config::AppConfig;
use backlight::{Action as BacklightAction, SLEEP_TIMEOUT};
use board::{DISPLAY_HEIGHT, DISPLAY_WIDTH, DisplayPins};
use bridge_client::{CommandOutcome, PowerAction};
use online_services::OnlineServices;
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

type Axp<'a, 'd> = axp192::Axp192<RefCellDevice<'a, I2cDriver<'d>>>;
type Touch<'a, 'd> = ft6x36::Ft6x36<RefCellDevice<'a, I2cDriver<'d>>>;

/// タッチUIの現在画面。
enum Screen {
    Main,
    Calendar,
    Confirm(PowerAction),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoopAction {
    Continue,
    Proceed,
}

/// UIループ・Telegram・Alexaの各スレッドで共有する部品。
#[derive(Clone)]
struct Shared {
    config: Arc<AppConfig>,
    /// Telegramから実行時に変更できる設定値(pc_ip_address/wol_port/brightness)。
    /// AppConfigは起動時の読み取り専用スナップショットのまま残す。
    settings: Arc<RuntimeSettings>,
    /// UI操作とTelegram操作からの電源操作を直列化する。
    power_lock: telegram::PowerLock,
    /// Telegramの /lock で操作を止められるようにする。パネル操作にも効かせるため
    /// UIループとTelegramスレッドで共有する。
    operation_lock: telegram::OperationLock,
    telegram_state: Arc<Mutex<telegram::State>>,
    /// Telegramのpollingスレッドと通知スレッドで共有するTLS直列化ロック。
    /// mbedTLSは実質同時1本のため、両スレッドへ同じものを渡す(Issue #127)。
    https_lock: telegram::HttpsLock,
    /// UIループが読んだ最新のバッテリー状態をpollingスレッドと共有する。
    /// I2Cドライバ自体は共有せず、読み取り結果の値だけを渡す(Issue #153)。
    /// 初期値はNoneで、最初の読み取りが終わるまでの `/status` は「不明」と出す。
    battery: telegram::SharedBattery,
    /// 起動指示後の待機開始時刻。画面ボタンからはUIループ、`/wake` からは
    /// pollingスレッドが書き、UIループのSTATUS確認で読む(Issue #182)。
    /// 初期値はNone(待機なし)。
    wake_watch: telegram::SharedWakeWatch,
    /// スリープ指示後のオフ通知の抑止状態。`/sleep` 受理でpollingスレッドが書き、
    /// UIループのSTATUS確認で読む(Issue #217)。初期値は抑止なし。
    sleep_watch: telegram::SharedSleepWatch,
}

/// UIループの状態。
struct App<'d> {
    shared: Shared,
    display: board::Core2Display<'d>,
    status: Status<'static>,
    toast_text: Option<String>,
    toast_at: Instant,
    screen: Screen,
    /// 画面に出ている時計の内容を表すキー(Issue #172)。
    /// 全画面再描画と分更新のたびに更新する。
    clock_minute: i64,
    /// Calendar画面に出ている日付(Issue #173)。未同期時はNone。
    /// 日付が変わったときだけCalendarを描き直すために使う。
    calendar_day: Option<ui::CalendarDay>,
    status_at: Instant,
    /// STATUS確認先は起動時に解決し、結果を保持する。UIループ内で毎回
    /// `to_socket_addrs()` を実行すると旧NVSのホスト名で画面もタッチも止まる
    /// (Issue #248)。Wi-Fi未接続の起動時はDNSを引かず、接続後の最初の
    /// STATUS確認で1回だけ解決する。
    status_target_text: String,
    status_targets: Vec<SocketAddr>,
    /// DNSを試したか。未試行と解決失敗を区別し、失敗後の再解決で
    /// UIループを止め続けないための旗。
    status_dns_tried: bool,
    /// 画面表示とは別に持ち、瞬断での連投を防ぐ。起動直後の最初の観測は通知せず
    /// 基準値として取り込む(そうしないと再起動のたびに通知が飛ぶ)。
    /// 判定はhostテスト済みの `notify_stable::StableNotify::poll` に寄せる。
    stable_notify: notify_stable::StableNotify,
    /// OTA後の新slotをvalidとマークしたか。Wi-Fi接続中にSTATUS周期(10秒)で
    /// 再試行する。一時的な接続失敗だけで正常firmwareを戻さないため。
    /// `mark_app_valid_after_self_test` は未pendingの通常起動ではno-opなので、
    /// 毎起動呼んでも無害(詳細は `ota.rs` のコメントを参照)。
    ota_validated: bool,
    /// バッテリー読みはPC状態確認とは別周期で回す(Wi-Fi断でも止めないため)。
    battery_at: Instant,
    /// IRQラッチ確認の高速周期。フル読み出しの要否判定だけに使う。
    battery_fast_at: Instant,
    /// Telegramへ通知済みの給電状態。PC状態通知と同じ考え方で、
    /// 起動直後の最初の観測は通知せず基準値として取り込み、同じ観測が
    /// `battery::POWER_NOTIFY_STABLE_POLLS` 回連続したときだけ通知する。
    /// 判定はhostテスト済みの `battery::PowerNotify::poll` に寄せる。
    power_notify: battery::PowerNotify,
    wifi_check_at: Instant,
    /// 直近にDCDC3へ反映した明るさ。`init_power` で起動時の保存値を反映済みのため
    /// 初期値は現在値にし、起動直後の余計なI2C書き込みをしない。
    applied_brightness: u8,
    /// スリープ(Issue #168)。バックライトの点灯状態と、最後にタッチを検知した
    /// 時刻を持つ。起動直後は点灯・今を基準にする。
    backlight_on: bool,
    last_touch_activity_at: Instant,
}

impl<'d> App<'d> {
    fn new(
        app_config: Arc<AppConfig>,
        settings: Arc<RuntimeSettings>,
        display: board::Core2Display<'d>,
    ) -> Self {
        let now = Instant::now();
        Self {
            clock_minute: current_clock_minute(&app_config),
            status_target_text: settings.pc_status_addr(),
            applied_brightness: settings.brightness_percent(),
            shared: Shared {
                config: app_config,
                settings,
                power_lock: Arc::new(Mutex::new(())),
                operation_lock: telegram::OperationLock::default(),
                telegram_state: Arc::new(Mutex::new(telegram::State::Disabled)),
                https_lock: Arc::new(Mutex::new(())),
                battery: Arc::new(Mutex::new(None)),
                wake_watch: Arc::new(Mutex::new(None)),
                sleep_watch: Arc::new(Mutex::new(wake_check::SleepWatch::idle())),
            },
            display,
            status: Status {
                wifi_connected: false,
                pc_online: false,
                telegram: TelegramState::Disabled,
                locked: false,
                battery: None,
                toast: None,
            },
            toast_text: None,
            toast_at: now,
            screen: Screen::Main,
            calendar_day: None,
            status_at: now,
            status_targets: Vec::new(),
            status_dns_tried: false,
            stable_notify: notify_stable::StableNotify::new(),
            ota_validated: false,
            battery_at: now,
            battery_fast_at: now,
            power_notify: battery::PowerNotify::new(),
            wifi_check_at: now,
            backlight_on: true,
            last_touch_activity_at: now,
        }
    }

    fn run(
        &mut self,
        wifi: &mut Option<net::Wifi>,
        nvs_partition: &EspDefaultNvsPartition,
        online_services: &mut OnlineServices,
        i2c_bus: &board::SharedI2c<'_>,
        axp: &mut Axp<'_, '_>,
        touch: &mut Touch<'_, '_>,
    ) -> Result<(), Box<dyn Error>> {
        // 起動自己診断の材料。display初期化と描画がここまで `?` で通ったことが
        // 「画面が動いた」の証拠になる。失敗していたらmain自体がErrで終わり、
        // 下のvalidマークへは届かない(壊れたfirmwareはvalidにならない)。
        let display_ok = true;
        let mut touch_was_down = false;

        loop {
            self.poll_wifi(wifi, nvs_partition, online_services)?;
            self.sync_telegram_indicator()?;
            self.poll_battery(i2c_bus, axp, online_services.notifier.as_ref())?;
            self.poll_pc_status(online_services.notifier.as_ref(), display_ok)?;
            self.sync_lock_indicator()?;
            self.apply_brightness_change(axp);

            // タッチの立ち上がりだけを見ることで、1回のタップで1回だけ実行する。
            let touch_point = match touch.get_touch_event() {
                Ok(event) => event.p1.map(|p| (i32::from(p.x), i32::from(p.y))),
                Err(_) => None,
            };
            let touch_down = touch_point.is_some();
            let touch_rising_edge = touch_down && !touch_was_down;

            if self.handle_backlight(touch_rising_edge, axp)? == LoopAction::Continue {
                touch_was_down = touch_down;
                std::thread::sleep(TOUCH_POLL_INTERVAL);
                continue;
            }

            if self.handle_touch_action(
                touch_point,
                touch_was_down,
                online_services.notifier.as_ref(),
            )? == LoopAction::Continue
            {
                touch_was_down = touch_down;
                std::thread::sleep(TOUCH_POLL_INTERVAL);
                continue;
            }
            touch_was_down = touch_down;

            self.expire_toast()?;
            self.update_clock_band()?;
            self.update_calendar_view()?;

            std::thread::sleep(TOUCH_POLL_INTERVAL);
        }
    }

    fn poll_wifi(
        &mut self,
        wifi: &mut Option<net::Wifi>,
        nvs_partition: &EspDefaultNvsPartition,
        online_services: &mut OnlineServices,
    ) -> Result<(), Box<dyn Error>> {
        // Wi-Fi切断時は一定間隔で再接続を試す。
        if self.wifi_check_at.elapsed() >= WIFI_RECONNECT_INTERVAL {
            self.wifi_check_at = Instant::now();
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
                    &self.shared.config.wifi_ssid,
                    &self.shared.config.wifi_password,
                ) {
                    Ok(w) => {
                        println!("Wi-Fi connected");
                        *wifi = Some(w);
                    }
                    Err(e) => println!("Wi-Fi connect retry failed: {e}"),
                }
            }

            let now_connected = wifi.as_ref().is_some_and(net::Wifi::is_up);
            if now_connected != self.status.wifi_connected {
                self.status.wifi_connected = now_connected;
                if !self.status.wifi_connected {
                    self.status.pc_online = false;
                }
                // Calendar滞在中もヘッダー(Wi-Fiランプ等)が破綻しないよう追随する。
                self.refresh_current_screen()?;
            }
            online_services.start_if_connected(now_connected, &self.shared);
        }
        Ok(())
    }

    fn sync_telegram_indicator(&mut self) -> Result<(), Box<dyn Error>> {
        let now_telegram = match *telegram::lock_state(&self.shared.telegram_state) {
            telegram::State::Disabled => TelegramState::Disabled,
            telegram::State::Polling => TelegramState::Polling,
            telegram::State::Error => TelegramState::Error,
        };
        if now_telegram != self.status.telegram {
            self.status.telegram = now_telegram;
            // Calendar滞在中もヘッダー(Telegramランプ)が破綻しないよう追随する。
            self.refresh_current_screen()?;
        }
        Ok(())
    }

    fn poll_battery(
        &mut self,
        i2c_bus: &board::SharedI2c<'_>,
        axp: &mut Axp<'_, '_>,
        notifier: Option<&telegram::Notifier>,
    ) -> Result<(), Box<dyn Error>> {
        // Wi-Fi断中も電池表示を止めないため、PC状態の確認とは条件を分ける。
        // 1秒ごとにIRQラッチだけ見て、立っていればすぐ読む。10秒の無条件読みは
        // 取りこぼしの保険。量産Core2はIRQピンが未接続なのでISRは使えない。
        if self.battery_fast_at.elapsed() >= BATTERY_POLL_INTERVAL {
            self.battery_fast_at = Instant::now();
            // ラッチ読みに失敗したら安全側に倒して読む側にする。
            let pending = board::power_event_pending(&mut *i2c_bus.borrow_mut()).unwrap_or(true);
            if battery_read::should_read(pending, self.battery_at.elapsed()) {
                self.battery_at = Instant::now();
                let now_battery = board::read_battery(axp);
                // ラッチが出っぱなしになると次の抜き挿しを見分けられないため、
                // 読み出し後は必ずクリアする。失敗しても次の周期で再試行する。
                if let Err(e) = board::clear_power_irq_status(&mut *i2c_bus.borrow_mut()) {
                    println!("battery: failed to clear AXP192 IRQ status (will retry): {e:?}");
                }
                // pollingスレッドはI2Cを持たないため、読み取り結果の値を共有する。
                // 変化の有無に関わらず毎回書く。1秒に1回のMutex獲得は無視できる。
                *telegram::lock_battery(&self.shared.battery) = now_battery;
                // 表示に使う値が変わったときだけ描き直す。毎回描くとちらつく。
                // 判定式はhostテスト済みの `battery::needs_redraw` を使う。
                // 描き直しはヘッダー帯だけ(`redraw_header`)にし、全画面clearは
                // しない。バッテリー表示はヘッダー内にしか無いため(判定自体は
                // PR #161のまま変えない)。
                let prev_state = self.status.battery.map(board::Battery::display_state);
                let next_state = now_battery.map(board::Battery::display_state);
                if battery::needs_redraw(prev_state, next_state) {
                    self.status.battery = now_battery;
                    // `redraw_header` はヘッダー帯だけ塗り直すため、Mainでも
                    // Calendarでも安全に呼べる。Calendar滞在中も電池表示が固まらない。
                    if matches!(self.screen, Screen::Main | Screen::Calendar) {
                        ui::redraw_header(
                            &mut self.display,
                            &with_toast(&self.status, self.toast_text.as_deref()),
                        )?;
                    }
                }
            }
            // 毎秒この判定を回すことで5回=約5秒で確定する。読み取り失敗(None)の間は
            // 前回値を観測するので、失敗が通知を誘発しない。
            // 停電ではルーターも落ちるため、復帰後に「戻りました」だけ届くことがある。
            if let Some(known) = self.status.battery {
                let (next_power, should_notify) = self.power_notify.poll(known.powered);
                self.power_notify = next_power;
                if should_notify && let Some(notifier) = notifier {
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

    fn poll_pc_status(
        &mut self,
        notifier: Option<&telegram::Notifier>,
        display_ok: bool,
    ) -> Result<(), Box<dyn Error>> {
        if self.status.wifi_connected && self.status_at.elapsed() >= STATUS_INTERVAL {
            self.status_at = Instant::now();
            let previous_online = self.status.pc_online;
            let addr_text = self.shared.settings.pc_status_addr();
            if addr_text != self.status_target_text {
                self.status_target_text = addr_text;
                // 実行時の変更はIPv4検証済みのためparseのみ。DNSは引かない。
                self.status_targets =
                    config_validation::parse_status_socket_addr(&self.status_target_text)
                        .into_iter()
                        .collect();
                self.status_dns_tried = false;
            }
            if self.status_targets.is_empty() && !self.status_dns_tried {
                // 未解決のままなら1回だけ解決を試みる。失敗しても再試行は
                // せず、設定変更時まで未解決として保持する。
                self.status_dns_tried = true;
                self.status_targets = net::resolve_status_addr_once(&self.status_target_text);
            }
            let now_online =
                net::check_pc_online_cached(&self.status_targets, net::STATUS_PROBE_TIMEOUT);
            if now_online != self.status.pc_online {
                self.status.pc_online = now_online;
                println!("PC status changed: online={}", self.status.pc_online);
            }

            self.notify_pc_state(now_online, notifier);

            // 表示内容が変わったときだけ描き直す。`draw_main`は全画面消去から
            // 始まるため、10秒ごとに無条件で呼ぶとその周期で画面がちらつく。
            // PC状態の変化はカード・ボタン配置に影響するため全画面描き直す
            // (Issue #160)。バッテリーの変化はポーリング側でヘッダーだけ描き直す。
            // Calendar滞在中もPC状態の変化に追随し、REBOOT/SHUTDOWNの
            // 表示条件をMainと一致させる。
            if self.status.pc_online != previous_online {
                self.refresh_current_screen()?;
            }

            // 通ったときだけ新slotをvalidにする。通らなければ次回起動で旧slotへ戻る。
            // 失敗してもpanicしない(戻る方向が安全側)。
            if !self.ota_validated && display_ok {
                let checks = pc_remote_signing::BootChecks {
                    display_ok,
                    wifi_connected: self.status.wifi_connected,
                };
                match crate::ota::mark_app_valid_after_self_test(checks) {
                    Ok(true) => {
                        self.ota_validated = true;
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

    fn notify_pc_state(&mut self, now_online: bool, notifier: Option<&telegram::Notifier>) {
        // 単調時計の経過秒で判定する(NTPに依存しない)。成功時は所要時間付きで
        // 送り、安定通知側を既済に進める(10秒後の通知と二重にしない)。
        // **ガードを `match *lock(..)` の対象に置いたまま取り直さない。**
        // `match` が終わるまで解放されず自己デッドロックする(Issue #182)。
        let started = telegram::wake_watch_started(&self.shared.wake_watch);
        let wake_notice = match started {
            None => None,
            Some(started_at) => {
                let elapsed_secs = started_at.elapsed().as_secs();
                let (next, notice) =
                    wake_check::WakeWatch { waiting: true }.poll(now_online, elapsed_secs);
                if !next.waiting {
                    telegram::clear_wake_watch(&self.shared.wake_watch);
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
                self.stable_notify.notified_online = Some(true);
                self.stable_notify.notify_streak = 0;
                if let Some(notifier) = notifier {
                    // 文言の正本は `wake_check::wake_succeeded_text`。
                    notifier.notify(wake_check::wake_succeeded_text(elapsed_secs));
                }
            }
            Some((wake_check::WakeNotice::TimedOut, elapsed_secs)) => {
                if let Some(notifier) = notifier {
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
        let suppress_off = telegram::poll_sleep_watch(&self.shared.sleep_watch, now_online);
        let (next_stable, should_notify) =
            self.stable_notify
                .poll(now_online, wake_succeeded, suppress_off);
        self.stable_notify = next_stable;
        if should_notify && let Some(notifier) = notifier {
            // 状態表示(オン/オフ)ではなく出来事(起動/停止)で通知する。
            // 文言の正本は `net::pc_state_notification_ja`。
            notifier.notify(net::pc_state_notification_ja(now_online).to_string());
        }
    }

    fn sync_lock_indicator(&mut self) -> Result<(), Box<dyn Error>> {
        // ロック状態はTelegramスレッド側から変わるので、画面表示へ反映する。
        let now_locked = self.shared.operation_lock.is_locked();
        if now_locked != self.status.locked {
            self.status.locked = now_locked;
            // Calendar滞在中もLOCK表示とボタンの有効・無効表示を追随させる。
            self.refresh_current_screen()?;
        }
        Ok(())
    }

    fn apply_brightness_change(&mut self, axp: &mut Axp<'_, '_>) {
        // 明るさ設定の即時反映(Issue #167)。Telegramでの変更確定はpollingスレッドが
        // NVSと共有メモリまで更新するため、I2Cを持つUIループが変化を見てDCDC3へ
        // 適用する。変化時のみI2Cを触り、通常時はMutex取得1回だけで済ませる。
        // 値はパーセントでありsecretではないためログへ出してよい。
        let now_brightness = self.shared.settings.brightness_percent();
        if now_brightness != self.applied_brightness {
            match board::apply_brightness(axp, now_brightness) {
                Ok(()) => {
                    println!(
                        "brightness changed: {} -> {now_brightness}",
                        self.applied_brightness
                    );
                    self.applied_brightness = now_brightness;
                }
                Err(e) => println!("brightness apply failed: {e:?}"),
            }
        }
    }

    fn handle_backlight(
        &mut self,
        touch_rising_edge: bool,
        axp: &mut Axp<'_, '_>,
    ) -> Result<LoopAction, Box<dyn Error>> {
        // スリープ(Issue #168)。LDO2(LCD+タッチ電源)は触らないため、消灯中も
        // タッチ検出自体は生きている。復帰用の最初のタッチはここで消費し、
        // 下のボタン判定へは渡さない(誤操作防止)。
        match backlight::decide(
            self.backlight_on,
            touch_rising_edge,
            self.last_touch_activity_at.elapsed(),
        ) {
            BacklightAction::None => {}
            BacklightAction::ResetIdle => {
                self.last_touch_activity_at = Instant::now();
            }
            BacklightAction::TurnOff => match board::set_backlight_on(axp, false) {
                Ok(()) => {
                    self.backlight_on = false;
                    println!("sleep: backlight off (idle {}s)", SLEEP_TIMEOUT.as_secs());
                }
                Err(e) => println!("sleep: backlight off failed: {e:?}"),
            },
            BacklightAction::Wake => {
                match board::apply_brightness(axp, self.applied_brightness) {
                    Ok(()) => {
                        self.backlight_on = true;
                        self.last_touch_activity_at = Instant::now();
                        println!("sleep: backlight on (touch)");
                    }
                    Err(e) => println!("sleep: backlight on failed: {e:?}"),
                }
                // 復帰時の再描画(Issue #172)。消灯中は描画しないため、ここで現在の
                // 画面を描き直して時計帯を最新の分へ戻す。`screen` は変えず、
                // 確認画面を開いたまま消灯した場合も復帰後に確認画面を維持する。
                if let Screen::Confirm(action) = self.screen {
                    ui::draw_confirm(&mut self.display, action)?;
                } else {
                    self.refresh_current_screen()?;
                }
                return Ok(LoopAction::Continue);
            }
        }
        Ok(LoopAction::Proceed)
    }

    fn handle_touch_action(
        &mut self,
        touch_point: Option<(i32, i32)>,
        touch_was_down: bool,
        notifier: Option<&telegram::Notifier>,
    ) -> Result<LoopAction, Box<dyn Error>> {
        let Some((x, y)) = touch_point else {
            return Ok(LoopAction::Proceed);
        };
        if touch_was_down {
            return Ok(LoopAction::Proceed);
        }
        // 判定対象は今表示している画面のボタンだけにする。全画面分を見ると
        // Main画面の空白(OK_BUTTONの領域)をタップしただけでトーストが出る。
        // CANCELは電源操作ではないため
        // ロック中でも通す(でないと確認画面から戻れない)。
        let power_button_tapped = match self.screen {
            Screen::Main | Screen::Calendar => {
                ui::WAKE_BUTTON.contains(x, y)
                    || ui::REBOOT_BUTTON.contains(x, y)
                    || ui::SHUTDOWN_BUTTON.contains(x, y)
            }
            Screen::Confirm(_) => ui::OK_BUTTON.contains(x, y),
        };
        if power_button_tapped && self.shared.operation_lock.is_locked() {
            self.reject_locked()?;
            return Ok(LoopAction::Continue);
        }

        match self.screen {
            // 電源ボタン行はMain/Calendarで共通のため、電源操作はまとめて
            // 処理し、画面固有の遷移(時計帯・BACK)だけ分ける。
            Screen::Main | Screen::Calendar => self.handle_main_tap(x, y, notifier),
            Screen::Confirm(action) => self.handle_confirm_tap(action, x, y, notifier),
        }
    }

    fn handle_main_tap(
        &mut self,
        x: i32,
        y: i32,
        notifier: Option<&telegram::Notifier>,
    ) -> Result<LoopAction, Box<dyn Error>> {
        if ui::WAKE_BUTTON.contains(x, y) {
            println!("WAKE tapped at x={x} y={y}");
            let power_lock = Arc::clone(&self.shared.power_lock);
            let _guard = telegram::lock_power(&power_lock);
            // status.lockedはループ先頭で読んだ値なので、判定から
            // ここまでの間にTelegramの/lockが通っている可能性がある。
            // 実行直前に共有状態を直接見る。
            if self.shared.operation_lock.is_locked() {
                self.reject_locked()?;
                return Ok(LoopAction::Continue);
            }
            self.show_toast(toast_expiry::SENDING_TEXT.to_string());
            self.refresh_current_screen()?;
            let (toast, report) = match net::send_wake_on_lan(
                &self.shared.config.pc_mac_address,
                self.shared.settings.wol_port(),
            ) {
                Ok(()) => {
                    println!("WOL sent");
                    // 画面のトーストはASCIIフォントのため英語のまま。
                    telegram::begin_wake_watch(&self.shared.wake_watch, self.status.pc_online);
                    ("Magic packet sent", wake_check::wake_request_text())
                }
                Err(e) => {
                    println!("WOL failed: {e}");
                    ("WOL failed", wake_check::wake_request_failed_text())
                }
            };
            notify_panel_action(notifier, report);
            self.show_toast(toast.to_string());
            self.refresh_current_screen()?;
        } else if self.status.pc_online && ui::REBOOT_BUTTON.contains(x, y) {
            self.screen = Screen::Confirm(PowerAction::Reboot);
            ui::draw_confirm(&mut self.display, PowerAction::Reboot)?;
        } else if self.status.pc_online && ui::SHUTDOWN_BUTTON.contains(x, y) {
            self.screen = Screen::Confirm(PowerAction::Shutdown);
            ui::draw_confirm(&mut self.display, PowerAction::Shutdown)?;
        } else if matches!(self.screen, Screen::Main) && ui::CLOCK_TAP_ZONE.contains(x, y) {
            // 時計帯タップでCalendar画面へ(Issue #173)。
            // 電源操作ではないためLOCK中でも許可する。
            // タップ領域は電源ボタン行と重ならない内側に絞ってある。
            println!("clock tapped at x={x} y={y}");
            self.screen = Screen::Calendar;
            self.refresh_calendar()?;
        } else if matches!(self.screen, Screen::Calendar) && ui::CALENDAR_BACK_BUTTON.contains(x, y)
        {
            // BACKボタン。電源ボタン行と重ならない専用座標のため、
            // 電源ボタン判定の後に置いても見た目と結果が一致する。
            // LOCK中でも表示切替は許可する。
            println!("calendar BACK tapped at x={x} y={y}");
            self.screen = Screen::Main;
            self.refresh_main()?;
        }
        // カレンダーグリッド等の空白タップは何も起こさない。
        Ok(LoopAction::Proceed)
    }

    fn handle_confirm_tap(
        &mut self,
        action: PowerAction,
        x: i32,
        y: i32,
        notifier: Option<&telegram::Notifier>,
    ) -> Result<LoopAction, Box<dyn Error>> {
        if ui::CANCEL_BUTTON.contains(x, y) {
            println!("{} cancelled", action.slug());
            self.screen = Screen::Main;
            self.toast_text = None;
            self.refresh_main()?;
        } else if ui::OK_BUTTON.contains(x, y) {
            println!("{} confirmed", action.slug());
            let power_lock = Arc::clone(&self.shared.power_lock);
            let _guard = telegram::lock_power(&power_lock);
            // WAKEと同じ理由で、実行直前にロックを再確認する。
            if self.shared.operation_lock.is_locked() {
                self.reject_locked()?;
                return Ok(LoopAction::Continue);
            }
            let pc_ip_address = self.shared.settings.pc_ip_address();
            self.screen = Screen::Main;
            self.show_toast(toast_expiry::SENDING_TEXT.to_string());
            self.refresh_main()?;
            let (toast, report) = match bridge_client::send_command(
                action,
                self.shared.config.as_ref(),
                &pc_ip_address,
            ) {
                CommandOutcome::Accepted => (
                    "Command accepted".to_string(),
                    bridge_client::accepted_text(action),
                ),
                CommandOutcome::Rejected(code) => (
                    format!("Command rejected ({code})"),
                    bridge_client::rejected_text(action, code),
                ),
                CommandOutcome::Failed(e) => {
                    println!("bridge command failed: {e}");
                    (
                        toast_expiry::send_failed_text(toast_expiry::is_bridge_unreachable(
                            &e.to_string(),
                        ))
                        .to_string(),
                        bridge_client::failed_text(action),
                    )
                }
            };
            notify_panel_action(notifier, &report);
            self.show_toast(toast);
            self.screen = Screen::Main;
            self.refresh_main()?;
        }
        Ok(LoopAction::Proceed)
    }

    fn expire_toast(&mut self) -> Result<(), Box<dyn Error>> {
        if toast_expiry::is_expired(self.toast_text.is_some(), self.toast_at.elapsed()) {
            self.toast_text = None;
            self.refresh_current_screen()?;
        }
        Ok(())
    }

    fn update_clock_band(&mut self) -> Result<(), Box<dyn Error>> {
        // 時計帯の更新(Issue #172)。表示中の分が変わったときだけ帯を描き直し、
        // 秒単位の描画や余計なちらつきを避ける。消灯中はスキップし、復帰時の
        // 再描画で最新表示へ戻す。Calendar滞在中は走らせない(Issue #173)。
        if self.backlight_on && matches!(self.screen, Screen::Main) {
            let now_minute = current_clock_minute(&self.shared.config);
            if now_minute != self.clock_minute {
                self.clock_minute = now_minute;
                ui::redraw_clock(&mut self.display, &current_clock(&self.shared.config))?;
            }
        }
        Ok(())
    }

    fn update_calendar_view(&mut self) -> Result<(), Box<dyn Error>> {
        // Calendar滞在中の日付変化(Issue #173)。時計帯の分更新は走らせないが、
        // 日が変わったときだけグリッドとハイライトを描き直す。消灯中は
        // スキップし、復帰時の再描画に任せる。未同期->同期の遷移(None->Some)でも
        // 1回描き直し、`NO CLOCK` から当月グリッドへ切り替える。
        if self.backlight_on && matches!(self.screen, Screen::Calendar) {
            let now_day =
                ui::calendar_date(now_unix_secs(), self.shared.config.timezone_offset_hours);
            if calendar_update::needs_redraw(self.calendar_day, now_day) {
                self.refresh_calendar()?;
            }
        }
        Ok(())
    }

    fn show_toast(&mut self, text: String) {
        self.toast_text = Some(text);
        self.toast_at = Instant::now();
    }

    /// ロック中の操作を弾き、理由をトーストで表示してメイン画面へ戻す。
    /// 呼び出し側はこの後ループを`continue`する。
    fn reject_locked(&mut self) -> Result<(), Box<dyn Error>> {
        self.show_toast(LOCKED_TOAST.to_string());
        self.screen = Screen::Main;
        self.refresh_main()
    }

    /// 時計を含めてメイン画面全体を描き直す。
    /// 表示した分を記録し、全画面描画直後の時計帯だけの再描画を避ける。
    fn refresh_main(&mut self) -> Result<(), Box<dyn Error>> {
        refresh_main(
            &mut self.display,
            &with_toast(&self.status, self.toast_text.as_deref()),
            &self.shared.config,
            &mut self.clock_minute,
        )
    }

    /// Calendar画面全体を描き直す(Issue #173)。
    /// 表示した日付を記録し、日付変化の検出に使う。未同期時はNoneのまま残し、
    /// 同期した瞬間の遷移も検出できるようにする。
    fn refresh_calendar(&mut self) -> Result<(), Box<dyn Error>> {
        let unix = now_unix_secs();
        let tz_offset_hours = self.shared.config.timezone_offset_hours;
        self.calendar_day = ui::calendar_date(unix, tz_offset_hours);
        ui::draw_calendar(
            &mut self.display,
            &with_toast(&self.status, self.toast_text.as_deref()),
            &ui::calendar_view(unix, tz_offset_hours),
        )
    }

    /// 現在の画面(Main/Calendar)を状態に合わせて描き直す。
    /// Confirm画面は操作途中の表示を保つため描き直さない(消灯復帰など明示的な
    /// 場面だけが `ui::draw_confirm` を呼ぶ)。
    fn refresh_current_screen(&mut self) -> Result<(), Box<dyn Error>> {
        match self.screen {
            Screen::Main => self.refresh_main(),
            Screen::Calendar => self.refresh_calendar(),
            Screen::Confirm(_) => Ok(()),
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    esp_idf_sys::link_patches();
    esp_idf_svc::log::EspLogger::initialize_default();

    println!("m5remote-rust boot (pure Rust stack)");

    let peripherals = Peripherals::take()?;
    let nvs_partition = EspDefaultNvsPartition::take()?;
    let app_config = Arc::new(AppConfig::load(nvs_partition.clone()));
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

    let display = board::init_display(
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

    let mut app = App::new(app_config, settings, display);
    refresh_main(
        &mut app.display,
        &Status {
            toast: Some("connecting Wi-Fi..."),
            ..app.status
        },
        &app.shared.config,
        &mut app.clock_minute,
    )?;

    let mut online_services = OnlineServices::default();
    if !telegram::is_configured(app.shared.config.as_ref()) {
        println!("telegram: disabled (token or user id is a placeholder)");
    }

    // Wifiハンドルは接続維持に必要なのでプログラム終了まで保持する。
    // 初回接続に失敗しても、下の再接続処理で定期的に復旧を試す。
    let mut wifi = match net::Wifi::connect(
        peripherals.modem,
        nvs_partition.clone(),
        &app.shared.config.wifi_ssid,
        &app.shared.config.wifi_password,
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
    app.status.wifi_connected = wifi.as_ref().is_some_and(net::Wifi::is_up);
    app.status_targets = if app.status.wifi_connected {
        net::resolve_status_addr_once(&app.status_target_text)
    } else {
        config_validation::parse_status_socket_addr(&app.status_target_text)
            .into_iter()
            .collect()
    };
    app.status_dns_tried = app.status.wifi_connected;
    online_services.start_if_connected(app.status.wifi_connected, &app.shared);

    app.refresh_main()?;

    app.run(
        &mut wifi,
        &nvs_partition,
        &mut online_services,
        &i2c_bus,
        &mut axp,
        &mut touch,
    )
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

/// UNIX時刻(秒)。システム時刻を読めない場合は0を返す。
/// 信頼できる時刻かどうかは呼び出し側が `net::is_ntp_synced` で判定する。
fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs().cast_signed())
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

fn refresh_main(
    display: &mut board::Core2Display<'_>,
    status: &Status<'_>,
    app_config: &AppConfig,
    clock_minute: &mut i64,
) -> Result<(), Box<dyn Error>> {
    *clock_minute = current_clock_minute(app_config);
    ui::draw_main(display, status, &current_clock(app_config))
}

const fn with_toast<'a>(status: &Status<'a>, toast: Option<&'a str>) -> Status<'a> {
    Status { toast, ..*status }
}
