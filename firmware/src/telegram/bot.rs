use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use embedded_svc::http::Method;
use serde_json::{Value, json};

use notify_stable::AlertThrottle;
use online_state::{
    STATUS_CB_REBOOT, STATUS_CB_REFRESH, STATUS_CB_SHUTDOWN, STATUS_CB_UNLOCK, STATUS_CB_WAKE,
};
use telegram_cursor::UpdateCursor;

use crate::Shared;
use crate::app_config::AppConfig;
use crate::bridge_client::{self, CommandOutcome, PowerAction, PowerActionLabel};
use crate::net;
use crate::power::{Denied, PowerController, Source};
use crate::settings::RuntimeSettings;

use super::{
    ALLOWED_WHILE_LOCKED, Api, BACKOFF_MAX, BACKOFF_MIN, FIRMWARE_VERSION, SharedBattery, State,
    allowed_chat_id, ensure_root_ca, lock_battery, lock_https, lock_state,
};

mod confirmation;
mod ota;

use self::confirmation::Confirmation;

const LOCKED_REPLY: &str = "操作はロック中です。/unlock で解除してから実行してください。";
const OTA_RETRY: &str = "更新中の電源操作は受け付けません。更新後にもう一度操作してください。";
const STALE_RETRY: &str = "操作が遅れて届いたため実行しませんでした。もう一度操作してください。";

/// 確認待ちの操作。電源操作(REBOOT/SHUTDOWN)と設定変更(/set_*)とfirmware更新
/// (/update)が、同じ「単回使用nonce付き確認」フローを共有する。同時に保留できるのは1件のみ。
enum PendingKind {
    Power(PowerAction),
    Config(ConfigChange),
    FirmwareUpdate(pc_remote_signing::OtaManifest),
}

impl PendingKind {
    fn label_ja(&self) -> String {
        match self {
            Self::Power(action) => action.label_ja().to_string(),
            Self::Config(change) => change.label_ja().to_string(),
            Self::FirmwareUpdate(_) => "firmware更新".to_string(),
        }
    }
}

/// ボタンから届くcallback_dataの種類。値そのもの(新しいIP等)は載せず、
/// 識別子とnonceだけにする(Codexレビュー方針)。実際の中身は`pending`側が持つ。
enum Callback {
    /// `confirm:<target>:<nonce>` / `cancel:<target>:<nonce>`
    Decision {
        confirm: bool,
        target: ConfirmationTarget,
        nonce: String,
    },
    /// `setedit:<slug>`。設定値の入力を開始する。
    EditSetting(SettingKind),
    /// `lock:on` / `lock:off`。操作ロックの切り替え。
    SetLock(bool),
    /// `/status` のボタン(`status:*`)。
    Status(StatusAction),
}

#[derive(Clone, Copy)]
enum StatusAction {
    Refresh,
    Wake,
    Reboot,
    Shutdown,
}

impl Callback {
    /// ログ用の種別名。nonceや値は含めない。
    const fn log_label(&self) -> &'static str {
        match self {
            Self::Decision { confirm: true, .. } => "confirm",
            Self::Decision { confirm: false, .. } => "cancel",
            Self::EditSetting(_) => "setedit",
            Self::SetLock(true) => "lock:on",
            Self::SetLock(false) => STATUS_CB_UNLOCK,
            Self::Status(StatusAction::Refresh) => STATUS_CB_REFRESH,
            Self::Status(StatusAction::Wake) => STATUS_CB_WAKE,
            Self::Status(StatusAction::Reboot) => STATUS_CB_REBOOT,
            Self::Status(StatusAction::Shutdown) => STATUS_CB_SHUTDOWN,
        }
    }
}

/// callback_dataが指す確認の対象。値そのもの(新しいIP等)はcallback_dataに
/// 入れない(Codexレビュー方針)。nonceだけで、実際の中身は`pending`側が持つ。
#[derive(Clone, Copy)]
enum ConfirmationTarget {
    Power(PowerAction),
    Config,
    FirmwareUpdate,
}

impl ConfirmationTarget {
    /// ボタンが指す対象と、実際に保留されている確認が一致するか。
    /// 一致しないボタン(古いメッセージ、別種類の保留との衝突)は無効として扱う。
    fn matches(self, kind: &PendingKind) -> bool {
        match (self, kind) {
            (Self::Power(a), PendingKind::Power(b)) => a == *b,
            (Self::Config, PendingKind::Config(_))
            | (Self::FirmwareUpdate, PendingKind::FirmwareUpdate(_)) => true,
            _ => false,
        }
    }
}

/// 変更できる設定項目の識別子。値を持たないので、ボタンの`callback_data`と
/// 「いまどの項目の入力を待っているか」の記録に使える。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingKind {
    PcIp,
    WolPort,
    Brightness,
}

impl SettingKind {
    const ALL: [Self; 3] = [Self::PcIp, Self::WolPort, Self::Brightness];

    const fn slug(self) -> &'static str {
        match self {
            Self::PcIp => "pc_ip",
            Self::WolPort => "wol_port",
            Self::Brightness => "brightness",
        }
    }

    fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.slug() == slug)
    }

    const fn label_ja(self) -> &'static str {
        match self {
            Self::PcIp => "PC IPアドレス",
            Self::WolPort => "WOLポート",
            Self::Brightness => "画面の明るさ",
        }
    }

    /// 入力例。入力欄のplaceholderと案内文へ出す。
    const fn example(self) -> &'static str {
        match self {
            Self::PcIp => "192.168.1.50",
            Self::WolPort => "9",
            Self::Brightness => "80",
        }
    }

    fn current(self, settings: &RuntimeSettings) -> String {
        match self {
            Self::PcIp => settings.pc_ip_address(),
            Self::WolPort => settings.wol_port().to_string(),
            Self::Brightness => settings.brightness_percent().to_string(),
        }
    }

    /// 入力値を検証し、確認待ちの変更内容へ変換する。
    fn parse(self, raw: &str) -> Result<ConfigChange, String> {
        match self {
            Self::PcIp => config_validation::validate_ipv4(raw).map(ConfigChange::PcIpAddress),
            Self::WolPort => config_validation::validate_wol_port(raw).map(ConfigChange::WolPort),
            Self::Brightness => {
                config_validation::validate_brightness_percent(raw).map(ConfigChange::Brightness)
            }
        }
    }
}

/// 値の入力を待っている状態。ボタンを押してから次の1通を値として受け取る。
struct PendingInput {
    kind: SettingKind,
    expires_at: Instant,
}

/// `/set_ip` 等で保留される設定変更。値は検証済みのものだけがここに入る
/// (確認nonce発行前に `config_validation` を通す)。
#[derive(Clone)]
enum ConfigChange {
    PcIpAddress(String),
    WolPort(u16),
    Brightness(u8),
}

impl ConfigChange {
    const fn label_ja(&self) -> &'static str {
        match self {
            Self::PcIpAddress(_) => "PC IPアドレス",
            Self::WolPort(_) => "WOLポート",
            Self::Brightness(_) => "画面の明るさ",
        }
    }

    fn display_value(&self) -> String {
        match self {
            Self::PcIpAddress(value) => value.clone(),
            Self::WolPort(value) => value.to_string(),
            Self::Brightness(value) => value.to_string(),
        }
    }

    /// NVSへ永続化し、成功したときだけメモリ上の値も更新する。
    /// 明るさの画面への反映はUIループ側(pollingスレッドはI2Cドライバを持たない)。
    fn apply(&self, settings: &RuntimeSettings) -> Result<(), esp_idf_sys::EspError> {
        match self {
            Self::PcIpAddress(value) => settings.set_pc_ip_address(value.clone()),
            Self::WolPort(value) => settings.set_wol_port(*value),
            Self::Brightness(value) => settings.set_brightness_percent(*value),
        }
    }
}

pub struct Client {
    /// `getUpdates` の offset 進行。純粋ロジックは `telegram_cursor` 側にあり、
    /// hostテストで取りこぼしなしを固定する。
    cursor: UpdateCursor,
    boot_notifier: Option<super::Notifier>,
    pending_ota_results: Vec<(i64, String, u8)>,
    pending: Confirmation<PendingKind>,
    /// 設定変更ボタンを押した後、値の入力を待っている項目。
    pending_input: Option<PendingInput>,
    power: Arc<PowerController>,
    config: Arc<AppConfig>,
    settings: Arc<RuntimeSettings>,
    api: Api,
    /// UIループが更新する最新のバッテリー状態(`/status` で読むだけ)。
    battery: SharedBattery,
    /// 未許可アクセスの検知数と、直近でアラートを送った時刻。
    unauthorized_alerts: AlertThrottle,
}
impl Client {
    pub fn new(shared: &Shared, boot_notifier: Option<super::Notifier>) -> Self {
        Self {
            cursor: UpdateCursor::new(shared.config.telegram_confirm_ttl_secs),
            boot_notifier,
            pending_ota_results: Vec::new(),
            pending: Confirmation::default(),
            pending_input: None,
            power: Arc::clone(&shared.power),
            api: Api {
                config: Arc::clone(&shared.config),
                https: shared.https_lock.clone(),
            },
            config: Arc::clone(&shared.config),
            settings: Arc::clone(&shared.settings),
            battery: shared.battery.clone(),
            // 抑制ポリシー(閾値・間隔)はbridgeと共有する。
            unauthorized_alerts: AlertThrottle::default(),
        }
    }

    /// 未許可ユーザーからのアクセスを記録し、閾値を超えたらアラートを送る。
    ///
    /// 通知には送信者のIDやメッセージ本文を一切含めない。相手が自由に決められる
    /// 文字列をそのまま自分のチャットへ流すと、なりすましや誘導の材料になるため。
    fn record_unauthorized_access(&mut self) {
        let Some(count) = self.unauthorized_alerts.record(Instant::now()) else {
            return;
        };
        println!("telegram: unauthorized access detected ({count})");

        if let Some(chat_id) = allowed_chat_id(self.config.as_ref()) {
            self.api.send_message(
                chat_id,
                &format!(
                    "未許可ユーザーからのアクセスを{count}回検知しました。\n操作は実行されていません。"
                ),
            );
        }
    }

    fn generate_nonce() -> String {
        const CHARSET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
        (0..6)
            .map(|_| {
                let r = unsafe { esp_idf_sys::esp_random() } as usize;
                CHARSET[r % CHARSET.len()] as char
            })
            .collect()
    }

    /// `/status` の本文(HTML)と操作ボタン。
    fn status_message(&self) -> (String, Value) {
        let online =
            net::check_pc_online(&self.settings.pc_status_addr(), net::STATUS_PROBE_TIMEOUT);
        let battery_line = match *lock_battery(&self.battery) {
            Some(battery) => {
                let state = battery::classify(battery.charging, battery.powered);
                battery::status_ja(battery.percent, state)
            }
            None => "不明".to_string(),
        };
        let locked = self.power.is_locked();
        // 操作できる可能性があるときだけbridgeへの800msの待ちを許容する。
        let bridge_online = !locked
            && online == Some(true)
            && bridge_client::check_bridge_online(
                self.config.as_ref(),
                &self.settings.pc_ip_address(),
            );
        let snapshot = online_state::PcStatusSnapshot {
            pc_online: online,
            bridge_online,
            locked,
        };
        let status: online_state::PcControlStatus = snapshot.into();
        let text = online_state::status_message_html(
            status,
            net::pc_online_label_ja(online),
            &battery_line,
            FIRMWARE_VERSION,
        );
        let rows: Vec<Value> = online_state::status_buttons(status)
            .into_iter()
            .map(|row| {
                row.iter()
                    .map(|b| json!({ "text": b.label, "callback_data": b.data }))
                    .collect::<Vec<Value>>()
                    .into()
            })
            .collect();
        (text, rows.into())
    }

    /// `/settings` の応答。現在値と、そこから実行できる操作をボタンで出す。
    ///
    /// `/set_*` と `/lock` `/unlock` はTelegramのコマンド一覧(setMyCommands)へ
    /// 登録しない。日常的に使うのは電源操作だけで、設定変更とロックまで一覧へ出すと
    /// 選びにくくなる。またコマンド一覧から `/set_ip` をタップすると引数なしで
    /// 送信されてしまい、値の入力手段としては使えない。代わりにこのメニューを
    /// 入口にして、ボタン→値の入力→確認、の流れで完結させる。
    fn send_settings_menu(&self, chat_id: i64) {
        let locked = self.power.is_locked();
        let (pc_ip_address, wol_port, brightness_percent) = self.settings.snapshot();
        let mut text = format!(
            "現在の設定\n\
             ・PC IPアドレス: {pc_ip_address}\n\
             ・WOLポート: {wol_port}\n\
             ・画面の明るさ: {brightness_percent}%\n\
             ・操作ロック: {}",
            if locked { "ロック中" } else { "解除中" }
        );

        let mut rows = Vec::new();
        if locked {
            rows.push(json!([{ "text": "ロックを解除", "callback_data": STATUS_CB_UNLOCK }]));
        } else {
            text.push_str("\n\n変更したい項目のボタンを押してください。");
            for kind in SettingKind::ALL {
                rows.push(json!([{
                    "text": format!("{}を変更", kind.label_ja()),
                    "callback_data": format!("setedit:{}", kind.slug()),
                }]));
            }
            rows.push(json!([{ "text": "電源操作をロック", "callback_data": "lock:on" }]));
        }

        self.api
            .send_message_with_keyboard(chat_id, &text, &json!(rows));
    }

    /// 値の入力待ちを開始する。次に届いた非コマンドのテキストを値として扱う。
    fn start_setting_input(&mut self, chat_id: i64, kind: SettingKind) {
        self.pending_input = Some(PendingInput {
            kind,
            expires_at: Instant::now() + Duration::from_secs(self.config.telegram_confirm_ttl_secs),
        });
        let text = format!(
            "{}の新しい値を送信してください。\n現在: {}\n例: {}",
            kind.label_ja(),
            kind.current(&self.settings),
            kind.example()
        );
        self.api.send_force_reply(chat_id, &text, kind.example());
    }

    /// 入力待ちを取り出す。期限切れなら消費だけして`None`を返す。
    fn take_pending_input(&mut self) -> Option<SettingKind> {
        let pending = self.pending_input.take()?;
        (Instant::now() < pending.expires_at).then_some(pending.kind)
    }

    /// 入力された値を検証し、通れば既存の確認フロー(確認/キャンセルボタン)へ渡す。
    /// 検証に落ちた場合は入力待ちを張り直し、打ち直せるようにする。
    fn handle_setting_input(&mut self, chat_id: i64, kind: SettingKind, raw: &str) {
        match kind.parse(raw) {
            Ok(change) => {
                let current = kind.current(&self.settings);
                self.request_config_confirmation(chat_id, change, &current);
            }
            Err(message) => {
                self.pending_input = Some(PendingInput {
                    kind,
                    expires_at: Instant::now()
                        + Duration::from_secs(self.config.telegram_confirm_ttl_secs),
                });
                self.api.send_force_reply(chat_id, &message, kind.example());
            }
        }
    }

    /// `/set_*` の直接入力。引数が無ければボタンと同じ入力待ちへ倒す。
    fn handle_set_command(&mut self, chat_id: i64, kind: SettingKind, args: &str) {
        if args.is_empty() {
            self.start_setting_input(chat_id, kind);
            return;
        }
        self.handle_setting_input(chat_id, kind, args);
    }

    /// 操作ロックを切り替える。ロック時は保留中の確認と入力待ちも捨てる
    /// (ロック直前に発行したものを解除後に使い回せてしまうのを防ぐ)。
    fn set_operation_lock(&mut self, locked: bool) {
        self.power.set_locked(locked);
        if locked {
            self.pending.clear();
            self.pending_input = None;
        }
    }

    /// `/wake` と `/status` の起動ボタンの共通処理。
    fn do_wake(&mut self, chat_id: i64) {
        let source = Source::Telegram {
            blocked: self.cursor.power_blocked(),
        };
        let reply = match self.power.execute(source, |permit| permit.wake()) {
            Ok(true) => wake_check::wake_request_text(),
            Ok(false) => wake_check::wake_request_failed_text(),
            Err(Denied::Ota) => OTA_RETRY,
            Err(Denied::Locked) => LOCKED_REPLY,
        };
        self.api.send_message(chat_id, reply);
    }

    fn request_confirmation(&mut self, chat_id: i64, action: PowerAction) {
        if self.cursor.power_blocked() {
            self.api.send_message(chat_id, OTA_RETRY);
            return;
        }
        let nonce = self.issue_confirmation(PendingKind::Power(action));

        let confirm_command = match action {
            PowerAction::Reboot => "/confirm_reboot",
            PowerAction::Shutdown => "/confirm_shutdown",
            PowerAction::Sleep => "/confirm_sleep",
        };
        let text = format!(
            "PCを{}しますか？\nボタンを押すと実行します。\n手入力する場合: {confirm_command} {nonce}",
            action.label_ja()
        );
        let confirm_data = format!("confirm:{}:{nonce}", action.slug());
        let cancel_data = format!("cancel:{}:{nonce}", action.slug());
        self.api.send_message_with_confirm_buttons(
            chat_id,
            &text,
            action.label_ja(),
            &confirm_data,
            &cancel_data,
        );
    }

    /// 検証済みの設定変更に対して確認を発行する。`current_value` は変更前の値
    /// (確認メッセージの「現在」欄に出すだけで、検証や書き込みには使わない)。
    fn request_config_confirmation(
        &mut self,
        chat_id: i64,
        change: ConfigChange,
        current_value: &str,
    ) {
        let label = change.label_ja();
        let new_value = change.display_value();
        let nonce = self.issue_confirmation(PendingKind::Config(change));

        let text = format!(
            "{label}を変更しますか？\n現在: {current_value}\n変更後: {new_value}\n\
             ボタンを押すと反映します。\n手入力する場合: /confirm_set {nonce}"
        );
        let confirm_data = format!("confirm:config:{nonce}");
        let cancel_data = format!("cancel:config:{nonce}");
        // ボタンのラベルは動作にする。電源操作は「再起動」「シャットダウン」が
        // そのまま動作として読めるが、設定変更で項目名(「PC IPアドレス」)を
        // 出すと「キャンセル」と並んだときに何が起きるか読めない。
        self.api.send_message_with_confirm_buttons(
            chat_id,
            &text,
            "登録",
            &confirm_data,
            &cancel_data,
        );
    }

    fn issue_confirmation(&mut self, kind: PendingKind) -> String {
        let nonce = Self::generate_nonce();
        self.pending.issue(
            kind,
            nonce.clone(),
            Instant::now() + Duration::from_secs(self.config.telegram_confirm_ttl_secs),
        );
        nonce
    }

    fn consume_pending(
        &mut self,
        target: ConfirmationTarget,
        supplied: &str,
    ) -> Option<PendingKind> {
        self.pending.consume(supplied, |kind| target.matches(kind))
    }

    fn run_power_action(&self, action: PowerAction) -> String {
        let source = Source::Telegram {
            blocked: self.cursor.power_blocked(),
        };
        match self.power.execute(source, |permit| permit.command(action)) {
            Err(Denied::Ota) => OTA_RETRY.to_string(),
            Err(Denied::Locked) => LOCKED_REPLY.to_string(),
            Ok(CommandOutcome::Accepted) => bridge_client::accepted_text(action),
            Ok(CommandOutcome::DryRun) => bridge_client::dry_run_text(action),
            Ok(CommandOutcome::Rejected(code)) => bridge_client::rejected_text(action, code),
            Ok(CommandOutcome::Failed(e)) => {
                println!("bridge command failed: {e}");
                bridge_client::failed_text(action)
            }
        }
    }

    /// 検証・確認済みの設定変更をNVSへ反映する。
    fn apply_config_change(&self, change: &ConfigChange) -> String {
        match change.apply(&self.settings) {
            Ok(()) => format!(
                "{}を変更しました。\n新しい値: {}",
                change.label_ja(),
                change.display_value()
            ),
            Err(e) => {
                println!("settings: failed to persist {}: {e}", change.label_ja());
                format!(
                    "{}の保存に失敗しました。設定は変更されていません。",
                    change.label_ja()
                )
            }
        }
    }

    fn handle_confirmation(&mut self, chat_id: i64, action: PowerAction, supplied: &str) {
        let reply = match self.consume_pending(ConfirmationTarget::Power(action), supplied) {
            Some(PendingKind::Power(_)) => self.run_power_action(action),
            _ => format!(
                "有効なPCの{}確認がありません。期限切れ、使用済み、またはnonce不一致です。\nもう一度 /{} から実行してください。",
                action.label_ja(),
                action.slug()
            ),
        };
        self.api.send_message(chat_id, &reply);
    }

    /// `/confirm_set <nonce>` の手入力フォールバック。ボタンが押せない場合に使う。
    fn handle_config_confirmation(&mut self, chat_id: i64, supplied: &str) {
        let reply = match self.consume_pending(ConfirmationTarget::Config, supplied) {
            Some(PendingKind::Config(change)) => self.apply_config_change(&change),
            _ => "有効な設定変更確認がありません。期限切れ、使用済み、または\
                  nonce不一致です。\nもう一度 /set_ip 等から実行してください。"
                .to_string(),
        };
        self.api.send_message(chat_id, &reply);
    }

    fn dispatch_command(&mut self, chat_id: i64, command: &str, args: &str) {
        // default-deny: 通すものだけを列挙する。禁止側を列挙すると、コマンド追加時に
        // 書き忘れたものがロック中に実行できてしまう(失敗の向きが危険側になる)。
        if self.power.is_locked() && !ALLOWED_WHILE_LOCKED.contains(&command) {
            self.api.send_message(chat_id, LOCKED_REPLY);
            return;
        }

        match command {
            "/status" => {
                let (text, rows) = self.status_message();
                self.api.send_status(chat_id, &text, &rows);
            }
            "/settings" => self.send_settings_menu(chat_id),
            "/lock" => {
                self.set_operation_lock(true);
                self.api
                    .send_message(chat_id, "操作をロックしました。/unlock で解除できます。");
            }
            "/unlock" => {
                self.set_operation_lock(false);
                self.api
                    .send_message(chat_id, "操作のロックを解除しました。");
            }
            "/wake" => self.do_wake(chat_id),
            "/reboot" => self.request_confirmation(chat_id, PowerAction::Reboot),
            "/shutdown" => self.request_confirmation(chat_id, PowerAction::Shutdown),
            "/sleep" => self.request_confirmation(chat_id, PowerAction::Sleep),
            "/confirm_reboot" => self.handle_confirmation(chat_id, PowerAction::Reboot, args),
            "/confirm_shutdown" => self.handle_confirmation(chat_id, PowerAction::Shutdown, args),
            "/confirm_sleep" => self.handle_confirmation(chat_id, PowerAction::Sleep, args),
            "/update" => self.handle_update_command(chat_id),
            "/confirm_update" => self.handle_update_confirmation(chat_id, args),
            "/set_ip" => self.handle_set_command(chat_id, SettingKind::PcIp, args),
            "/set_wol_port" => self.handle_set_command(chat_id, SettingKind::WolPort, args),
            "/set_brightness" => self.handle_set_command(chat_id, SettingKind::Brightness, args),
            "/confirm_set" => self.handle_config_confirmation(chat_id, args),
            // 未知のコマンドは静かに無視する。
            _ => {}
        }
    }

    /// callback_dataを解析する。形式外、古いボタン、別bot由来の値は拒否する。
    fn parse_callback_data(data: &str) -> Option<Callback> {
        fn decision(confirm: bool, target: &str, nonce: &str) -> Option<Callback> {
            let target = if target == "config" {
                ConfirmationTarget::Config
            } else if target == "update" {
                ConfirmationTarget::FirmwareUpdate
            } else {
                ConfirmationTarget::Power(PowerAction::from_slug(target)?)
            };
            Some(Callback::Decision {
                confirm,
                target,
                nonce: nonce.to_string(),
            })
        }

        match data {
            "lock:on" => return Some(Callback::SetLock(true)),
            STATUS_CB_UNLOCK => return Some(Callback::SetLock(false)),
            STATUS_CB_REFRESH => return Some(Callback::Status(StatusAction::Refresh)),
            STATUS_CB_WAKE => return Some(Callback::Status(StatusAction::Wake)),
            STATUS_CB_REBOOT => return Some(Callback::Status(StatusAction::Reboot)),
            STATUS_CB_SHUTDOWN => return Some(Callback::Status(StatusAction::Shutdown)),
            _ => {}
        }
        let parts: Vec<&str> = data.split(':').collect();
        match parts.as_slice() {
            ["confirm", target, nonce] if !nonce.is_empty() => decision(true, target, nonce),
            ["cancel", target, nonce] if !nonce.is_empty() => decision(false, target, nonce),
            ["setedit", slug] => Some(Callback::EditSetting(SettingKind::from_slug(slug)?)),
            _ => None,
        }
    }

    fn handle_status_callback(
        &mut self,
        callback: &Value,
        id: &str,
        chat_id: i64,
        action: StatusAction,
    ) {
        match action {
            StatusAction::Refresh => {
                let message_id = callback["message"]["message_id"]
                    .as_i64()
                    .unwrap_or_default();
                const RETRY: &str = "状態を更新できませんでした。/status で再取得してください。";
                if chat_id == 0 || message_id == 0 {
                    self.api.answer_callback_query(id, RETRY);
                    return;
                }
                let (text, rows) = self.status_message();
                match self.api.edit_status(chat_id, message_id, &text, &rows) {
                    Ok(true) => self.api.answer_callback_query(id, "最新の状態にしました"),
                    Ok(false) => self.api.answer_callback_query(id, "状態に変更はありません"),
                    Err(e) => {
                        println!("telegram: editMessageText(status) failed: {e}");
                        self.api
                            .answer_callback_query_and_send(id, RETRY, chat_id, RETRY);
                    }
                }
            }
            _ if self.cursor.power_blocked() => {
                self.api
                    .answer_callback_query_and_send(id, OTA_RETRY, chat_id, OTA_RETRY);
            }
            StatusAction::Wake => {
                self.api.answer_callback_query(id, "PCの起動を指示します");
                if chat_id != 0 {
                    self.do_wake(chat_id);
                }
            }
            StatusAction::Reboot | StatusAction::Shutdown => {
                let power = if matches!(action, StatusAction::Reboot) {
                    PowerAction::Reboot
                } else {
                    PowerAction::Shutdown
                };
                self.api.answer_callback_query(id, power.label_ja());
                if chat_id != 0 {
                    self.request_confirmation(chat_id, power);
                }
            }
        }
    }

    fn handle_lock_callback(&mut self, id: &str, chat_id: i64, locked: bool) {
        self.set_operation_lock(locked);
        let reply = if locked {
            "操作をロックしました"
        } else {
            "操作のロックを解除しました"
        };
        self.api.answer_callback_query(id, reply);
        if chat_id != 0 {
            // 切り替え後の状態でメニューを出し直す。
            self.send_settings_menu(chat_id);
        }
    }

    fn handle_callback_query(&mut self, callback: &Value) {
        let id = callback["id"].as_str().unwrap_or_default().to_string();
        let from_id = callback["from"]["id"].as_i64().unwrap_or_default();
        // Issue #130-1: 設定値の前後空白を除いてから照合する。正規化は
        // `config_validation` に一本化し、`is_configured`・chat_id化と同じ値を使う。
        if !config_validation::telegram_user_id_matches(
            &self.config.telegram_allowed_user_id,
            from_id,
        ) {
            // 権限がない場合はpending確認を触らず、Telegram側の読み込み状態だけ終わらせる。
            self.api.answer_callback_query(&id, "権限がありません");
            self.record_unauthorized_access();
            return;
        }

        let Some(chat_id) =
            online_state::telegram_private_chat_id(from_id, &callback["message"]["chat"])
        else {
            self.api
                .answer_callback_query(&id, "個人チャットで操作してください。");
            return;
        };
        let data = callback["data"].as_str().unwrap_or_default();
        let Some(parsed) = Self::parse_callback_data(data) else {
            // nonceを含み得るためdata本体は出さない。種類だけ分かれば切り分けできる。
            println!("telegram: callback rejected (unparsable)");
            self.api.answer_callback_query(&id, "無効なボタンです");
            return;
        };
        println!("telegram: callback {}", parsed.log_label());

        if self.power.is_locked() && !online_state::callback_allowed_while_locked(data) {
            self.api.answer_callback_query(&id, "操作はロック中です");
            return;
        }

        if self.cursor.stale_callbacks()
            && matches!(
                parsed,
                Callback::Status(StatusAction::Wake) | Callback::SetLock(false)
            )
        {
            self.api
                .answer_callback_query_and_send(&id, STALE_RETRY, chat_id, STALE_RETRY);
            return;
        }

        let (confirm, target, nonce) = match parsed {
            Callback::Decision {
                confirm,
                target,
                nonce,
            } => (confirm, target, nonce),
            Callback::EditSetting(kind) => {
                self.api.answer_callback_query(&id, kind.label_ja());
                if chat_id != 0 {
                    self.start_setting_input(chat_id, kind);
                }
                return;
            }
            Callback::Status(action) => {
                // ロック中の拒否は上の共通判定で済んでいる。ここでは
                // 既存のコマンドと同じ入口へ渡すだけにして、経路を二重に持たない。
                self.handle_status_callback(callback, &id, chat_id, action);
                return;
            }
            Callback::SetLock(locked) => {
                self.handle_lock_callback(&id, chat_id, locked);
                return;
            }
        };

        let valid = self.consume_pending(target, &nonce);

        if !confirm {
            let answer_text = if valid.is_some() {
                "キャンセルしました"
            } else {
                "処理済みです"
            };
            let reply = match &valid {
                Some(kind) => format!("{}をキャンセルしました。", kind.label_ja()),
                None => "有効な確認がありません。期限切れ、使用済み、またはnonce不一致です。"
                    .to_string(),
            };
            // Issue #163 a0: answerとsendを1ハンドルで連続送信する。
            if chat_id != 0 {
                self.api
                    .answer_callback_query_and_send(&id, answer_text, chat_id, &reply);
            } else {
                self.api.answer_callback_query(&id, answer_text);
            }
            return;
        }

        let Some(kind) = valid else {
            // Issue #163 a0: answerとsendを1ハンドルで連続送信する。
            if chat_id != 0 {
                self.api.answer_callback_query_and_send(
                    &id,
                    "期限切れまたは処理済みです",
                    chat_id,
                    "有効な確認がありません。期限切れ、使用済み、またはnonce不一致です。\
                      \nもう一度実行してください。",
                );
            } else {
                self.api
                    .answer_callback_query(&id, "期限切れまたは処理済みです");
            }
            return;
        };

        let result = match kind {
            PendingKind::Power(action) => self.run_power_action(action),
            PendingKind::Config(change) => self.apply_config_change(&change),
            PendingKind::FirmwareUpdate(confirmed) => {
                // OTAはrebootを伴うため、通常の「結果をanswer+送信」とは別経路にする。
                // 先に開始をanswerして接続を閉じてから `execute_ota_update` へ渡す。
                // ヒープ制約(long polling接続を開いたままOTAを呼ばない)の詳細は
                // `ota.rs` の冒頭コメントと `poll_once` 内のコメントを参照。
                self.api.answer_callback_query(&id, "更新を開始します");
                self.execute_confirmed_ota_update(chat_id, &confirmed);
                return;
            }
        };
        // Issue #163 a0: answerとsendを1ハンドルで連続送信する。
        // OTAはrebootを伴うため対象外で、上でanswer後に別経路へ渡している。
        if chat_id != 0 {
            self.api
                .answer_callback_query_and_send(&id, &result, chat_id, &result);
        } else {
            self.api.answer_callback_query(&id, &result);
        }
    }

    fn handle_message(&mut self, message: &Value) {
        let from_id = message["from"]["id"].as_i64().unwrap_or_default();
        // Issue #130-1: callback側と同じ正規化で照合する。
        if !config_validation::telegram_user_id_matches(
            &self.config.telegram_allowed_user_id,
            from_id,
        ) {
            // 権限がないユーザーには返信しない(相手にbotの存在を確かめさせない)。
            // 自分宛のアラートだけ、閾値を超えたときに送る。
            self.record_unauthorized_access();
            return;
        }
        let Some(chat_id) = online_state::telegram_private_chat_id(from_id, &message["chat"])
        else {
            return;
        };
        let text = message["text"].as_str().unwrap_or_default().trim();
        if text.is_empty() {
            return;
        }

        // 設定変更ボタンの直後に届いた非コマンドのテキストは、値の入力として扱う。
        if !text.starts_with('/') {
            if let Some(kind) = self.take_pending_input() {
                if self.power.is_locked() {
                    self.api.send_message(chat_id, LOCKED_REPLY);
                    return;
                }
                self.handle_setting_input(chat_id, kind, text);
            }
            // 入力待ちが無いテキストは静かに無視する(コマンドではないため)。
            return;
        }

        let (command, args) = match text.split_once(' ') {
            Some((c, a)) => (c, a.trim()),
            None => (text, ""),
        };
        let command = command.split('@').next().unwrap_or(command);
        if self.cursor.command_expired(
            command,
            message["date"].as_u64(),
            bridge_client::unix_now().ok(),
        ) {
            self.api.send_message(chat_id, STALE_RETRY);
            return;
        }
        self.dispatch_command(chat_id, command, args);
    }

    fn process_updates(&mut self, results: &[Value]) {
        // offsetは受けた分だけ進める(取りこぼしなし)。起動直後の滞留分は
        // 実行せず、空応答が返るまで同期中とする。判定は `telegram_cursor` 側。
        let dispatch = self.cursor.advance(
            results
                .iter()
                .map(|item| item["update_id"].as_i64().unwrap_or_default()),
        );
        // 通知を見てすぐに届く操作を受け付けられるよう、最初の空応答を待つ。
        if !dispatch {
            if results.is_empty() {
                let text = super::boot_notification_text();
                if let Some(notifier) = self.boot_notifier.take() {
                    notifier.notify(text);
                } else if let Some(chat_id) = allowed_chat_id(self.config.as_ref()) {
                    self.api.send_message(chat_id, &text);
                }
            }
            return;
        }
        if results.is_empty() {
            notify_stable::notify_ota_results(&mut self.pending_ota_results, |chat_id, result| {
                self.api.send_message(chat_id, result)
            });
        }
        for item in results {
            // 受信した種類だけ残す。本文やnonceは出さない。
            // 「ボタンを押しても無反応」のとき、updateが届いていないのか
            // 処理側で落ちているのかを切り分けるために必要。
            let is_callback = item.get("callback_query").is_some_and(|v| !v.is_null());
            println!(
                "telegram: update {}",
                if is_callback {
                    "callback_query"
                } else if item.get("message").is_some_and(|v| !v.is_null()) {
                    "message"
                } else {
                    "other"
                }
            );

            if let Some(callback) = item.get("callback_query")
                && !callback.is_null()
            {
                self.handle_callback_query(callback);
                continue;
            }
            if let Some(message) = item.get("message")
                && !message.is_null()
            {
                self.handle_message(message);
            }
        }
    }

    fn poll_once(&mut self) -> Result<(), Box<dyn Error>> {
        ensure_root_ca()?;

        // allowed_updatesはBot API側に前回値が残り続ける。省略すると、過去に
        // 誰かが別の値で呼んだ設定を引きずってcallback_queryが届かなくなり得るため、
        // 必要な種類を毎回明示する。値はJSON配列をpercent-encodeした固定文字列。
        const ALLOWED_UPDATES: &str = "%5B%22message%22%2C%22callback_query%22%5D";
        let long_poll_timeout = self
            .cursor
            .poll_timeout(self.config.telegram_long_poll_timeout_seconds);
        let url = format!(
            "{}?timeout={}&offset={}&limit={}&allowed_updates={ALLOWED_UPDATES}",
            self.api.api_url("getUpdates"),
            long_poll_timeout,
            self.cursor.offset(),
            telegram_cursor::GET_UPDATES_LIMIT,
        );
        // long pollingの接続はここで閉じ切ってから、updateの処理へ移る。
        //
        // 処理側(answerCallbackQuery / sendMessage)は新しいHTTPS接続を張る。
        // long pollingの接続を開いたまま2本目を張ると、ESP32ではmbedTLSの
        // ヒープが足りず `ESP_ERR_HTTP_CONNECT` で失敗する。実機では
        // 「ボタンを押してもトーストが出ない(answerCallbackQueryだけ落ちる)」
        // という形で表面化した。clientとresponseをこのブロックへ閉じ込め、
        // dropさせてから `process_updates` を呼ぶ。
        //
        // Issue #127: このブロックは通知スレッドとも共有のHTTPSロックで守る。
        // 以前の構造は単一スレッド内の順序付けで、通知スレッドの `sendMessage`
        // とは同期していなかった。`process_updates` の送信はこのブロックの
        // 外=ロックを離してから行い、再取得にする(std Mutexは再入不可のため、
        // 握ったまま送ると自己デッドロックする)。
        let body = {
            // long pollは最大 `long_poll_timeout+10` 秒この接続を保持するため、
            // その間通知スレッドはロック待ちになる(通知が遅れる上限)。
            // 握らないと2本同時TLSで通知側が落ち、黙って消える。
            let _https_guard = lock_https(&self.api.https);
            // Issue #163 c0: 接続確立から応答完了までの所要時間を出す。
            // URL(tokenを含む)は出さず、method名とミリ秒だけ。
            let started = Instant::now();
            let mut client = Api::http_client_with_timeout(Duration::from_secs(
                u64::from(long_poll_timeout) + 10,
            ))?;
            let request = client.request(Method::Get, &url, &[])?;
            let mut response = request.submit()?;
            let status = response.status();
            if status != 200 {
                return Err(format!("getUpdates failed: {status}").into());
            }

            let mut body = Vec::new();
            let mut chunk = [0u8; 512];
            loop {
                let read = response.read(&mut chunk)?;
                if read == 0 {
                    break;
                }
                if body.len() + read > telegram_cursor::GET_UPDATES_MAX_BYTES {
                    return Err(format!(
                        "getUpdates response exceeds {} bytes",
                        telegram_cursor::GET_UPDATES_MAX_BYTES
                    )
                    .into());
                }
                body.extend_from_slice(&chunk[..read]);
            }
            println!(
                "telegram: getUpdates took {}ms",
                started.elapsed().as_millis()
            );
            body
        };

        let parsed: Value = serde_json::from_slice(&body)?;
        drop(body);
        // `result` が配列でない応答(APIエラー本文など)を空扱いで握り潰すと、
        // 異常に気づけないまま無言で回り続ける。エラーにしてbackoffへ回す。
        let Some(results) = parsed["result"].as_array() else {
            return Err("getUpdates response has no result array".into());
        };
        self.process_updates(results);
        Ok(())
    }

    /// 専用スレッドでlong pollingを継続する。
    pub fn run(mut self, state: &Mutex<State>) {
        // NTP同期を短時間だけ待つ。未同期でもpollingは開始し、電源操作の送信側で拒否する。
        net::wait_for_time_sync(net::NTP_SYNC_WAIT);

        let mut backoff = BACKOFF_MIN;
        *lock_state(state) = State::Polling;

        loop {
            let started = Instant::now();
            match self.poll_once() {
                Ok(()) => {
                    backoff = BACKOFF_MIN;
                    *lock_state(state) = State::Polling;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    self.cursor.poll_failed(started);
                    println!("telegram poll error: {e}");
                    *lock_state(state) = State::Error;
                    std::thread::sleep(backoff);
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                }
            }
        }
    }
}
