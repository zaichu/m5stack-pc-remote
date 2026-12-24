//! PCの起動指示後の待機状態と期限判定の純粋ロジック。
//! `firmware` はESP32専用でhostビルドできないため、判定だけを分離してhostで
//! テストする(`shared/*` 共通の方針)。時刻は扱わず単調時計の経過秒だけを受け取る
//! (NTP未同期でも壊れない)。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};

/// 起動指示後にPCがオンになるのを待つ期限(秒)。
/// Windows起動1〜2分 + STATUS安定判定20秒 + bridge起動のばらつきを見込んだ3分。
/// **実機未測定。** ずれる場合はこの定数だけを変える(判定式は変えない)。
pub const WAKE_WATCH_TIMEOUT_SECS: u64 = 180;

/// 起動指示後の待機状態。`firmware` 側は開始時刻を `Option<Instant>`
/// (`None`=待機なし)として持ち、`waiting=is_some()` と対応する。
/// 時刻自体は持たず、経過秒だけを `poll` へ渡す。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WakeWatch {
    pub waiting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeNotice {
    /// 待機中にPCがオンになった。既存の「PCが起動しました。」に所要時間を添えて送る。
    Succeeded,
    /// 期限までにPCがオンにならなかった。1回だけ送る。
    TimedOut,
}

impl WakeWatch {
    pub const fn idle() -> Self {
        Self { waiting: false }
    }

    /// 起動指示時の更新。WOL送信に成功した呼び出し側だけが呼ぶ。
    /// オンなら待機しない(残っていた待機は終わらせる)。オフなら待機開始。
    /// 再指示時の期限更新(開始時刻の置き換え)は呼び出し側が行うため、ここでは待機継続を返す。
    /// 戻り値は(次の状態, 待機を開始したか)。
    pub const fn begin(self, pc_online: bool) -> (Self, bool) {
        if pc_online {
            (Self { waiting: false }, false)
        } else {
            (Self { waiting: true }, true)
        }
    }

    /// STATUS確認周期ごとの更新。`elapsed_secs` は指示からの経過秒(単調時計由来)。
    /// 戻り値は(次の状態, 通知の要否と種別)。
    /// 待機なしでは何も送らない(既存の状態変化通知と二重になるため)。
    /// 成功・期限到達のどちらでも待機を終わらせる(期限通知は1回だけ)。
    pub const fn poll(self, pc_online: bool, elapsed_secs: u64) -> (Self, Option<WakeNotice>) {
        if !self.waiting {
            return (self, None);
        }
        if pc_online {
            return (Self { waiting: false }, Some(WakeNotice::Succeeded));
        }
        if elapsed_secs >= WAKE_WATCH_TIMEOUT_SECS {
            return (Self { waiting: false }, Some(WakeNotice::TimedOut));
        }
        (self, None)
    }
}

/// スリープ指示後のオフ通知の抑止状態(Issue #217)。
/// `WakeWatch` と同じ発想の純粋ロジックで、時刻は持たず呼び出し側が
/// `SharedSleepWatch`(`Arc<Mutex<SleepWatch>>`)として持つ。poll回数で
/// 上限を数える(STATUS周期ベースで、時刻型を持たない方針に合わせる)。
///
/// スリープを指示した直後、PCはTCP probeに応答しなくなり「オフ」に見える。
/// そのままでは `pc_state_notification_ja(false)`(「PCが停止しました。」)が
/// 飛ぶため、オフになるのを待ってから(`Armed`)、オフ確認後はオンに戻るまで
/// (`Suppressing`)オフ通知を抑止する。オンに戻ったときの
/// 「PCが起動しました。」は抑止しない(復帰は知らせる)。
/// 指示後にオフにならないまま上限を超えたら抑止をやめ(`Idle`)、
/// 後の本物のオフ通知を永遠に抑止しない。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SleepWatch {
    phase: SleepPhase,
}

/// STATUS確認周期(`firmware/src/main.rs` の `STATUS_INTERVAL`=10秒)で
/// 6回=約60秒。受理後にスリープへ入るのは数秒のはずで、十分に余裕がある。
/// 値を変えたらテスト(`sleep_armed_expires_without_going_off`)も更新する。
pub const SLEEP_ARM_MAX_POLLS: u32 = 6;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SleepPhase {
    #[default]
    Idle,
    Armed {
        polls: u32,
    },
    Suppressing,
}

impl SleepWatch {
    pub const fn idle() -> Self {
        Self {
            phase: SleepPhase::Idle,
        }
    }

    /// スリープ指示を受け付けたときの更新。bridgeが受理した呼び出し側だけが呼ぶ
    /// (拒否・送信失敗ではPCは起きたままのはずで、後の本物のオフを抑止しない)。
    #[must_use]
    pub const fn begin(self) -> Self {
        Self {
            phase: SleepPhase::Armed { polls: 0 },
        }
    }

    /// STATUS確認周期ごとの更新。戻り値は(次の状態, オフ通知を抑止するか)。
    /// - `Idle` は何も抑止しない。
    /// - `Armed` + online は `Armed` のまま(受理直後はまだオンなので解除しない)。
    /// - `Armed`/`Suppressing` + offline は `Suppressing` へ進み/留まり抑止する。
    /// - `Suppressing` + online は `Idle` に戻し、そのpoll自体は抑止しない。
    /// - `Armed` のまま上限を超えたら `Idle` に戻す。
    pub const fn poll(self, pc_online: bool) -> (Self, bool) {
        match self.phase {
            SleepPhase::Idle => (self, false),
            SleepPhase::Armed { polls } => {
                if !pc_online {
                    (
                        Self {
                            phase: SleepPhase::Suppressing,
                        },
                        true,
                    )
                } else if polls + 1 >= SLEEP_ARM_MAX_POLLS {
                    (Self::idle(), false)
                } else {
                    (
                        Self {
                            phase: SleepPhase::Armed { polls: polls + 1 },
                        },
                        false,
                    )
                }
            }
            SleepPhase::Suppressing => {
                if pc_online {
                    (Self::idle(), false)
                } else {
                    (self, true)
                }
            }
        }
    }
}
/// 起動指示を受け付けたときの応答文(日本語)。用語は `docs/glossary.md` が正本。
/// WOLは内部手段のため文言に使わない。
pub const fn wake_request_text() -> &'static str {
    "PCの起動を指示しました。"
}

/// 起動指示自体に失敗したときの応答文(日本語)。成功文と対になる書き出しにする。
pub const fn wake_request_failed_text() -> &'static str {
    "PCの起動の指示に失敗しました。"
}

/// 待機中にPCがオンになったときの通知文(日本語)。
/// 「PCが起動しました。」へ所要時間を添えたもの。
pub fn wake_succeeded_text(elapsed_secs: u64) -> String {
    format!(
        "PCが起動しました(所要時間 {})。",
        format_elapsed_ja(elapsed_secs)
    )
}

/// 期限到達時の通知文(日本語)。Issue #182指定の「指示から N 分経過」を含める。
/// 分未満は切り捨てる(180秒→「3分」)。
pub fn wake_timed_out_text(elapsed_secs: u64) -> String {
    format!(
        "PCが起動しませんでした(指示から {}分経過)。",
        elapsed_secs / 60
    )
}

/// 経過秒の日本語表記。分が0なら秒だけ、秒が0なら分だけ出す(「3分0秒」を避ける)。
fn format_elapsed_ja(elapsed_secs: u64) -> String {
    let minutes = elapsed_secs / 60;
    let seconds = elapsed_secs % 60;
    match (minutes, seconds) {
        (0, s) => format!("{s}秒"),
        (m, 0) => format!("{m}分"),
        (m, s) => format!("{m}分{s}秒"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_is_three_minutes() {
        // 期限の変更は誤警告・気づきの遅れに直結するため、値を固定して検知する。
        // 根拠は `WAKE_WATCH_TIMEOUT_SECS` のコメント参照(実機未測定)。
        assert_eq!(WAKE_WATCH_TIMEOUT_SECS, 180);
    }

    #[test]
    fn begin_starts_wait_when_off() {
        // 待機なし→指示(オフ)→待機。戻り値のtrueは「待機を開始した」の意味。
        let (next, started) = WakeWatch::idle().begin(false);
        assert_eq!(next, WakeWatch { waiting: true });
        assert!(started);
    }

    #[test]
    fn begin_does_not_wait_when_already_on() {
        // すでにオンなら待機しない。残っていた待機があっても終わらせる。
        let (next, started) = WakeWatch::idle().begin(true);
        assert_eq!(next, WakeWatch::idle());
        assert!(!started);
        let (next, started) = WakeWatch { waiting: true }.begin(true);
        assert_eq!(next, WakeWatch::idle());
        assert!(!started);
    }

    #[test]
    fn poll_without_wait_never_notifies() {
        // 待機がないときのPC状態変化では何も送らない(既存の通知と二重にしない)。
        // オン・オフ・期限超過のいずれの入力でも通知なし・状態不変。
        for (online, elapsed) in [
            (false, 0),
            (true, 0),
            (false, 179),
            (false, 180),
            (true, 10_000),
        ] {
            let (next, notice) = WakeWatch::idle().poll(online, elapsed);
            assert_eq!(next, WakeWatch::idle(), "online={online} elapsed={elapsed}");
            assert_eq!(notice, None, "online={online} elapsed={elapsed}");
        }
    }

    #[test]
    fn poll_waiting_off_before_timeout_stays_waiting() {
        // 待機中のオフ・期限前は通知なし・待機継続。
        for elapsed in [0, 1, 179] {
            let (next, notice) = WakeWatch { waiting: true }.poll(false, elapsed);
            assert_eq!(next, WakeWatch { waiting: true }, "elapsed={elapsed}");
            assert_eq!(notice, None, "elapsed={elapsed}");
        }
    }

    #[test]
    fn poll_timeout_boundary_is_inclusive() {
        // 期限ちょうどで発火する(`>=`。`>` だと1秒遅れる)。
        let (_, before) = WakeWatch { waiting: true }.poll(false, WAKE_WATCH_TIMEOUT_SECS - 1);
        assert_eq!(before, None);
        let (next, notice) = WakeWatch { waiting: true }.poll(false, WAKE_WATCH_TIMEOUT_SECS);
        assert_eq!(next, WakeWatch::idle());
        assert_eq!(notice, Some(WakeNotice::TimedOut));
    }

    #[test]
    fn poll_timeout_notifies_only_once() {
        // 期限後は待機なしになるため、同じ入力を繰り返しても重複送信しない。
        let (next, notice) = WakeWatch { waiting: true }.poll(false, WAKE_WATCH_TIMEOUT_SECS);
        assert_eq!(notice, Some(WakeNotice::TimedOut));
        let (again, notice) = next.poll(false, WAKE_WATCH_TIMEOUT_SECS + 60);
        assert_eq!(again, WakeWatch::idle());
        assert_eq!(notice, None);
    }

    #[test]
    fn poll_waiting_online_succeeds() {
        // 待機中のオンで成功・待機終了。経過時間によらず成功する。
        for elapsed in [0, 30, 179, 180, 10_000] {
            let (next, notice) = WakeWatch { waiting: true }.poll(true, elapsed);
            assert_eq!(next, WakeWatch::idle(), "elapsed={elapsed}");
            assert_eq!(notice, Some(WakeNotice::Succeeded), "elapsed={elapsed}");
        }
    }

    #[test]
    fn re_instruction_keeps_waiting() {
        // 待機中の再指示(オフ)は待機継続。期限の更新(開始時刻の置き換え)は
        // 呼び出し側が行い、ここでは待機が終わらないことを担保する。
        let (next, started) = WakeWatch { waiting: true }.begin(false);
        assert_eq!(next, WakeWatch { waiting: true });
        assert!(started);
    }

    #[test]
    fn request_texts_follow_glossary() {
        // 実際の文面を固定する。WOLは内部手段のためユーザー向け文言に使わない。
        assert_eq!(wake_request_text(), "PCの起動を指示しました。");
        assert_eq!(wake_request_failed_text(), "PCの起動の指示に失敗しました。");
        assert!(!wake_request_text().contains("WOL"));
        assert!(!wake_request_failed_text().contains("WOL"));
    }

    #[test]
    fn succeeded_text_appends_elapsed() {
        // 既存の「PCが起動しました」に所要時間を添える。
        assert_eq!(wake_succeeded_text(45), "PCが起動しました(所要時間 45秒)。");
        assert_eq!(
            wake_succeeded_text(65),
            "PCが起動しました(所要時間 1分5秒)。"
        );
        assert_eq!(wake_succeeded_text(180), "PCが起動しました(所要時間 3分)。");
        assert_eq!(wake_succeeded_text(0), "PCが起動しました(所要時間 0秒)。");
    }

    #[test]
    fn timed_out_text_reports_minutes() {
        // Issue #182指定の「指示から N 分経過」。分未満は切り捨てる。
        assert_eq!(
            wake_timed_out_text(180),
            "PCが起動しませんでした(指示から 3分経過)。"
        );
        assert_eq!(
            wake_timed_out_text(185),
            "PCが起動しませんでした(指示から 3分経過)。"
        );
        assert_eq!(
            wake_timed_out_text(240),
            "PCが起動しませんでした(指示から 4分経過)。"
        );
    }

    #[test]
    fn sleep_idle_never_suppresses() {
        // 抑止なしではオン・オフのいずれでも抑止しない(通常の通知を邪魔しない)。
        for online in [false, true] {
            let (next, suppress) = SleepWatch::idle().poll(online);
            assert_eq!(next, SleepWatch::idle(), "online={online}");
            assert!(!suppress, "online={online}");
        }
    }

    #[test]
    fn sleep_armed_online_does_not_disarm() {
        // 受理直後はPCがまだオンなのが通常なので、Armedのまま解除しない。
        // この1回のonlineで解除すると、後のオフで誤通知が出て機能しない。
        let armed = SleepWatch::idle().begin();
        let (next, suppress) = armed.poll(true);
        assert!(!suppress);
        // まだオフを見ていないので、オフが来れば抑止できる(Idleに戻っていない)。
        let (next, suppress) = next.poll(false);
        assert!(suppress);
        assert_ne!(next, SleepWatch::idle());
    }

    #[test]
    fn sleep_suppresses_off_until_back_on() {
        // オフを確認してからオンに戻るまで抑止し、オンに戻ったら終わる。
        // オンに戻ったときの通知は抑止しない(復帰は知らせる)。
        let armed = SleepWatch::idle().begin();
        // 受理直後のオンは解除しない。
        let (armed, suppress) = armed.poll(true);
        assert!(!suppress);
        // オフ確認で抑止開始。
        let (suppressing, suppress) = armed.poll(false);
        assert!(suppress);
        for _ in 0..3 {
            let (next, suppress) = suppressing.poll(false);
            assert_eq!(next, suppressing);
            assert!(suppress);
        }
        let (next, suppress) = suppressing.poll(true);
        assert_eq!(next, SleepWatch::idle());
        assert!(!suppress);
        // 終わった後はオフでも抑止しない。
        let (next, suppress) = next.poll(false);
        assert_eq!(next, SleepWatch::idle());
        assert!(!suppress);
    }

    #[test]
    fn sleep_armed_offline_suppresses_immediately() {
        // begin → poll(true) → poll(false) の系列でも抑止が続くこと。
        let (armed, suppress) = SleepWatch::idle().begin().poll(true);
        assert!(!suppress);
        let (next, suppress) = armed.poll(false);
        assert!(suppress);
        let (next, suppress) = next.poll(false);
        assert!(suppress);
        assert_ne!(next, SleepWatch::idle());
    }

    #[test]
    fn sleep_armed_expires_without_going_off() {
        // 指示後にPCがオフにならないまま上限を超えたら抑止をやめる。
        // 後の本物のオフ通知を永遠に抑止しないため。
        let mut state = SleepWatch::idle().begin();
        for _ in 0..(SLEEP_ARM_MAX_POLLS - 1) {
            let (next, suppress) = state.poll(true);
            assert!(!suppress);
            assert_ne!(next, SleepWatch::idle());
            state = next;
        }
        let (next, suppress) = state.poll(true);
        assert!(!suppress);
        assert_eq!(next, SleepWatch::idle());
        // 解除後のオフは抑止しない。
        let (next, suppress) = next.poll(false);
        assert!(!suppress);
        assert_eq!(next, SleepWatch::idle());
    }
}

/// 両側で共有する電源操作の識別子。パスとslugの対応をここ1箇所で決める
/// (canonical文字列にPATHが入るため片方だけ変えると署名が一致しない)。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerAction {
    Reboot,
    Shutdown,
    Sleep,
}

impl PowerAction {
    pub const ALL: [Self; 3] = [Self::Reboot, Self::Shutdown, Self::Sleep];

    /// callback_dataや監査ログで使う識別子(`:` 区切りで解析するため小文字)。
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Reboot => "reboot",
            Self::Shutdown => "shutdown",
            Self::Sleep => "sleep",
        }
    }

    /// 署名対象になるHTTPパス。slugへ `/` を付けたものと必ず一致する。
    pub const fn path(self) -> &'static str {
        match self {
            Self::Reboot => "/reboot",
            Self::Shutdown => "/shutdown",
            Self::Sleep => "/sleep",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.slug() == slug)
    }

    pub fn from_path(path: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.path() == path)
    }
}

/// 操作ロック。有効な間はWAKE / REBOOT / SHUTDOWN / SLEEPを一切実行しない。
/// Telegramの `/lock` `/unlock` で切り替え、本体パネル操作にも効く。
///
/// 状態はメモリ上だけで保持し、M5Stackを再起動すると解除される。再起動できる
/// 位置に居るなら本人が近くに居るとみなせるため、永続化はしない。
#[derive(Clone, Default)]
pub struct OperationLock(Arc<AtomicBool>);

impl OperationLock {
    pub fn is_locked(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub fn set(&self, power_lock: &PowerLock, locked: bool) {
        let _guard = power_lock
            .power
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.0.store(locked, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct PowerLock {
    power: Mutex<()>,
    ota: Mutex<()>,
}

impl PowerLock {
    pub fn lock_power(&self) -> Option<MutexGuard<'_, ()>> {
        let guard = self.power.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(self.ota.try_lock(), Err(TryLockError::WouldBlock)) {
            return None;
        }
        Some(guard)
    }

    pub fn lock_ota(&self) -> MutexGuard<'_, ()> {
        // 通常操作の完了を待ってからOTAへ移り、転送中は通常操作の列を塞がない。
        let _power = self.power.lock().unwrap_or_else(PoisonError::into_inner);
        self.ota.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod power_action_tests {
    use super::{OperationLock, PowerAction, PowerLock};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn operation_lock_waits_for_power_send() {
        let power = PowerLock::default();
        let operation = OperationLock::default();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let sending = power.lock_power().unwrap();
            scope.spawn(|| {
                operation.set(&power, true);
                tx.send(()).unwrap();
            });
            assert_eq!(
                rx.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            assert!(!operation.is_locked());
            drop(sending);
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(operation.is_locked());
        });
    }

    #[test]
    fn operation_lock_does_not_wait_for_ota() {
        let power = PowerLock::default();
        let operation = OperationLock::default();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let ota = power.lock_ota();
            scope.spawn(|| {
                operation.set(&power, true);
                tx.send(operation.is_locked()).unwrap();
            });
            let locked = rx.recv_timeout(Duration::from_secs(2));
            drop(ota);
            assert_eq!(locked, Ok(true));
        });
    }

    #[test]
    fn power_during_ota_is_rejected_and_can_be_retried_afterwards() {
        let lock = PowerLock::default();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let ota = lock.lock_ota();
            scope.spawn(|| tx.send(lock.lock_power().is_some()).unwrap());
            let accepted = rx.recv_timeout(Duration::from_secs(2));
            drop(ota);
            assert_eq!(accepted, Ok(false));
            assert!(lock.lock_power().is_some());
        });
    }

    #[test]
    fn ordinary_power_operations_wait_for_each_other() {
        let lock = PowerLock::default();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let first = lock.lock_power().unwrap();
            scope.spawn(|| tx.send(lock.lock_power().is_some()).unwrap());
            assert_eq!(
                rx.recv_timeout(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout)
            );
            drop(first);
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(true));
        });
    }

    #[test]
    fn path_is_slug_prefixed_with_slash() {
        for action in PowerAction::ALL {
            assert_eq!(action.path(), format!("/{}", action.slug()));
        }
    }

    #[test]
    fn slug_and_path_round_trip() {
        for action in PowerAction::ALL {
            assert_eq!(PowerAction::from_slug(action.slug()), Some(action));
            assert_eq!(PowerAction::from_path(action.path()), Some(action));
        }
        assert_eq!(PowerAction::from_slug("hibernate"), None);
        assert_eq!(PowerAction::from_path("/reboot/"), None);
    }

    #[test]
    fn slugs_and_paths_are_all_distinct() {
        // slug は callback_data と監査ログ、path は署名対象の HTTP パスに使う。
        // 重複があると別の操作として区別できないため、列挙全体で一意にする。
        use std::collections::HashSet;
        let slugs: HashSet<_> = PowerAction::ALL.iter().map(|a| a.slug()).collect();
        let paths: HashSet<_> = PowerAction::ALL.iter().map(|a| a.path()).collect();
        assert_eq!(slugs.len(), PowerAction::ALL.len());
        assert_eq!(paths.len(), PowerAction::ALL.len());
    }
}
