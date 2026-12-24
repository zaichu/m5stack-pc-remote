// Telegram Bot APIクライアント。外向きHTTPS long pollingで、受信portを開けずに
// スマホ操作を受け取る。
//
// 守るべき挙動:
//   - `from.id` が許可ユーザーIDと一致するupdateだけ処理する
//   - /reboot と /shutdown と /sleep と /update は即実行せず、単回使用の確認nonceを発行する
//   - 確認は成功・失敗・期限切れのいずれでも消費し、再利用させない
//   - 起動直後の最初のgetUpdates結果はoffset更新だけにし、起動前に届いた古い命令を実行しない
//   - bot tokenとメッセージ内容をログへ出さない

use std::error::Error;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::app_config::AppConfig;
use crate::board::Battery;
use crate::telegram_root_ca::TELEGRAM_ROOT_CA_PEM;

pub(crate) mod api;
pub(crate) mod bot;
pub(crate) mod report;

pub(crate) use api::Api;
pub use bot::Client;
pub use report::{Notifier, start_notifier};

/// ロック中でも受け付けるコマンド。これ以外は拒否する(default-deny)。
/// 追加するときは「ロック中の利用者に許してよいか」を必ず考えること。
pub(crate) const ALLOWED_WHILE_LOCKED: [&str; 4] = ["/status", "/settings", "/lock", "/unlock"];

const PLACEHOLDER_TOKEN: &str = "replace-with-your-telegram-bot-token";
const PLACEHOLDER_USER_ID: &str = "replace-with-your-telegram-user-id";

/// OTAで配るイメージの版と同じ値になるため、利用者が更新の成否を確認できる。
pub(crate) const FIRMWARE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) const BACKOFF_MIN: Duration = Duration::from_secs(5);
pub(crate) const BACKOFF_MAX: Duration = Duration::from_secs(60);
pub(crate) const RESPONSE_BUFFER: usize = 4096;

/// UIスレッドへ共有するTelegram状態。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Disabled,
    Polling,
    Error,
}

/// Telegram HTTPS接続の直列化ロック(Issue #127)。
///
/// Telegramの2本(long pollと通知・応答)はmbedTLSの領域を共有するため直列化する。
/// TLSの領域はPSRAMに置く(`sdkconfig.defaults` の `CONFIG_MBEDTLS_EXTERNAL_MEM_ALLOC`)。
/// それでもAlexaのWebSocketと合わせた総数を抑えるため、Telegram側の2本は
/// 直列化したままにする。内蔵RAMだけの構成では同時に1本しか張れず、
/// long poll保持中に2本目を開くと `ESP_ERR_HTTP_CONNECT` で失敗し、
/// **通知が黙って消える**(ログにも残らない)。
/// pollingスレッドと通知スレッドで共有して直列化する。
///
/// トレードオフ: long poll中(最大 `long_poll_timeout+10` 秒)は通知がそのぶん遅れる。
/// 「遅れて届く」は許容し「黙って消える」は許さない、という選択。
///
/// **leafとして扱う。** 握ったまま他のロック(power/state)を取らず、他のロックの
/// 内側でも取らない。std Mutexは再入不可のため、握ったまま `send_message` 系を
/// 呼ぶと自己デッドロックする。送信箇所を増やすときもこの順序を守ること。
pub type HttpsLock = Arc<Mutex<()>>;

/// Telegram HTTPSの排他を取る。poisonしていても排他は維持する。
pub fn lock_https(https_lock: &HttpsLock) -> std::sync::MutexGuard<'_, ()> {
    https_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// UIスレッドへ共有するTelegram状態の排他を取る。poisonしていても排他は維持する。
pub fn lock_state(state: &Mutex<State>) -> std::sync::MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// UIループが読んだ最新のバッテリー状態。pollingスレッドはI2Cドライバを持たない
/// (AXP192はUIループ側の `axp` 経由でしか読めない)ため、読み取り結果の値だけを共有する。
pub type SharedBattery = Arc<Mutex<Option<Battery>>>;

/// 共有バッテリー状態の排他を取る。poisonしていても排他は維持する。
pub fn lock_battery(
    battery: &Mutex<Option<Battery>>,
) -> std::sync::MutexGuard<'_, Option<Battery>> {
    battery
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// M5Stackの起動通知の文面。`firmware/Cargo.toml` の `version` が正本で、
/// `/status` のバージョン表示(`FIRMWARE_VERSION`)と同じ値を使う。
/// OTA後に新版が動いているかの確認と、M5Stackの予期しない再起動の検知が目的。
/// 用語は `docs/glossary.md` が正本(M5Stack自身の立ち上がりは「M5Stackが起動しました」)。
pub fn boot_notification_text() -> String {
    format!("M5Stackが起動しました ({FIRMWARE_VERSION})")
}

pub fn is_configured(config: &AppConfig) -> bool {
    // trimしないと ` token ` のような値がplaceholder判定をすり抜ける(Issue #130-1)。
    let token = config.telegram_bot_token.trim();
    let user_id = config_validation::normalize_telegram_user_id(&config.telegram_allowed_user_id);
    !token.is_empty()
        && token != PLACEHOLDER_TOKEN
        && !user_id.is_empty()
        && user_id != PLACEHOLDER_USER_ID
}

/// ピン留めしたルートCAをesp-tlsのglobal CA storeへ登録する。
/// HTTPSリクエスト前に1回だけ実行する。
fn install_root_ca() -> Result<(), Box<dyn Error>> {
    let pem = TELEGRAM_ROOT_CA_PEM.as_bytes();
    let pem_len = u32::try_from(pem.len())?;
    esp_idf_sys::esp!(unsafe { esp_idf_sys::esp_tls_init_global_ca_store() })?;
    esp_idf_sys::esp!(unsafe { esp_idf_sys::esp_tls_set_global_ca_store(pem.as_ptr(), pem_len) })?;
    Ok(())
}

/// `Once` は使わない。失敗しても「完了」扱いになり、heap不足等で1回失敗すると
/// 以降どのスレッドも再試行できずCA store未設定のままHTTPSを使ってしまう。
static ROOT_CA_INSTALLED: AtomicBool = AtomicBool::new(false);
static ROOT_CA_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn ensure_root_ca() -> Result<(), Box<dyn Error>> {
    let _guard = ROOT_CA_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if ROOT_CA_INSTALLED.load(Ordering::Acquire) {
        return Ok(());
    }
    install_root_ca()?;
    ROOT_CA_INSTALLED.store(true, Ordering::Release);
    Ok(())
}

/// private chatではchat_idがuser_idと一致するため、許可ユーザーIDをそのまま
/// 送信先として使う。能動送信(pollingの応答ではない通知)で必要になる。
pub(crate) fn allowed_chat_id(config: &AppConfig) -> Option<i64> {
    // Issue #130-1: 正規化を `config_validation` に一本化する(3箇所が別々にtrimするとずれる)。
    config_validation::parse_telegram_user_id(&config.telegram_allowed_user_id)
}
