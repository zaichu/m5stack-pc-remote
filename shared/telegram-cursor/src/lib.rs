//! Telegram `getUpdates` の offset 進行の純粋ロジック(Issue #250)。
//! `firmware` はESP32専用でhostビルドできないため、取りこぼしが起きないこと
//! (offset の進め方)だけを分離してhostでテストする(`shared/*` 共通の方針)。

use std::time::{Duration, Instant};

// Telegram は新着が1週間ないと次の update_id をランダムに選び直す。
const ID_RESET_INTERVAL: Duration = Duration::from_hours(7 * 24);

/// 1回の `getUpdates` で取る件数。
/// 1件ずつ取り切ることで応答全体を小さく保ち、ESP32のヒープピークを下げる。
/// 取りこぼしは起きない(offsetは処理した分だけ進み、次回pollで続きを取る)。
pub const GET_UPDATES_LIMIT: u32 = 1;

/// `getUpdates` 応答の受信上限(バイト)。
/// `limit=1` でも1件のupdateは長い本文(最大4096文字。日本語はJSON escapeで
/// 膨らむ)で数十KBになり得るため、下げるとoffsetが進まず同じupdateで毎回
/// エラーになりpollingが詰まる。32KBのまま残す。
pub const GET_UPDATES_MAX_BYTES: usize = 32 * 1024;

/// `getUpdates` の offset 進行状態。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateCursor {
    next_offset: i64,
    last_update_at: Option<Instant>,
    synced: bool,
    draining_after_ota: bool,
    ttl_secs: u64,
    failed_since: Option<Instant>,
    draining_after_gap: bool,
}

impl UpdateCursor {
    pub const fn poll_timeout(&self, configured: u32) -> u32 {
        if self.synced && self.failed_since.is_none() && !self.stale_callbacks() {
            configured
        } else {
            0
        }
    }

    pub fn after_ota(&mut self) {
        self.draining_after_ota = true;
    }

    pub const fn power_blocked(&self) -> bool {
        self.draining_after_ota
    }

    pub fn new(ttl_secs: u64) -> Self {
        Self {
            ttl_secs,
            ..Self::default()
        }
    }

    pub fn poll_failed(&mut self, started: Instant) {
        self.failed_since.get_or_insert(started);
    }

    // callbackのmessage.dateはボタンを押した時刻ではなく、元の投稿の時刻。
    pub const fn stale_callbacks(&self) -> bool {
        self.draining_after_gap || self.draining_after_ota
    }

    pub fn command_expired(&self, command: &str, sent: Option<u64>, now: Option<u64>) -> bool {
        matches!(command, "/wake" | "/unlock")
            && match now {
                Some(now) => sent.is_none_or(|date| now.saturating_sub(date) >= self.ttl_secs),
                None => self.stale_callbacks(),
            }
    }

    /// 次回 `getUpdates` へ渡す `offset`。
    pub fn offset(&self) -> i64 {
        self.next_offset
    }

    /// 1回分の `result` の update_id 列を受けて offset を進める。
    /// 戻り値はその回分を処理してよいか。起動直後の未同期中は古い命令を
    /// 実行せず、空応答(=滞留なし)が返るまで同期中とする。
    pub fn advance<I>(&mut self, update_ids: I) -> bool
    where
        I: IntoIterator<Item = i64>,
    {
        self.advance_at(update_ids, Instant::now())
    }

    fn advance_at(&mut self, update_ids: impl IntoIterator<Item = i64>, now: Instant) -> bool {
        let mut empty = true;
        for id in update_ids {
            empty = false;
            if id >= self.next_offset
                || self
                    .last_update_at
                    .is_some_and(|last| now.duration_since(last) >= ID_RESET_INTERVAL)
            {
                self.next_offset = id + 1;
                self.last_update_at = Some(now);
            }
        }
        let dispatch = self.synced;
        if let Some(started) = self.failed_since.take() {
            self.draining_after_gap |= now.duration_since(started).as_secs() >= self.ttl_secs;
        }
        if empty {
            self.synced = true;
            self.draining_after_ota = false;
            self.draining_after_gap = false;
        }
        dispatch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_immediate_commands_expire_with_the_confirmation_ttl() {
        let cursor = UpdateCursor::new(45);
        for command in ["/wake", "/unlock"] {
            assert!(!cursor.command_expired(command, Some(956), Some(1000)));
            assert!(cursor.command_expired(command, Some(955), Some(1000)));
            assert!(cursor.command_expired(command, None, Some(1000)));
            assert!(!cursor.command_expired(command, Some(1), None));
        }
        for command in ["/status", "/lock", "/settings"] {
            assert!(!cursor.command_expired(command, Some(1), Some(1000)));
        }
    }

    #[test]
    fn long_poll_failure_blocks_undated_operations_until_an_empty_batch() {
        let mut cursor = UpdateCursor::new(60);
        let start = Instant::now();
        cursor.advance_at([], start);
        cursor.poll_failed(start);
        cursor.poll_failed(start + Duration::from_secs(1799));
        let now = start + Duration::from_mins(30);
        for id in [10, 11] {
            assert!(cursor.advance_at([id], now));
            assert!(cursor.stale_callbacks());
            assert!(cursor.command_expired("/unlock", Some(1), None));
            assert!(!cursor.command_expired("/wake", Some(999), Some(1000)));
            assert_eq!(cursor.poll_timeout(20), 0);
            assert_eq!(cursor.offset(), id + 1);
        }
        assert!(cursor.advance_at([], now));
        assert!(!cursor.stale_callbacks());
        assert_eq!(cursor.poll_timeout(20), 20);
    }

    #[test]
    fn first_retry_checks_for_an_empty_queue_without_waiting_for_a_new_button() {
        let mut cursor = UpdateCursor::new(60);
        let start = Instant::now();
        cursor.advance_at([], start);
        cursor.poll_failed(start);
        assert_eq!(cursor.poll_timeout(20), 0);
        let recovered = start + Duration::from_mins(30);
        cursor.advance_at([], recovered);
        assert_eq!(cursor.poll_timeout(20), 20);
        cursor.advance_at([1], recovered);
        assert!(!cursor.stale_callbacks());
    }

    #[test]
    fn short_failures_and_healthy_long_polls_keep_buttons_active() {
        let mut cursor = UpdateCursor::new(60);
        let start = Instant::now();
        cursor.advance_at([], start);
        cursor.poll_failed(start);
        cursor.advance_at([1], start + Duration::from_secs(59));
        assert!(!cursor.stale_callbacks());
        cursor.advance_at([2], start + Duration::from_secs(180));
        assert!(!cursor.stale_callbacks());
    }

    #[test]
    fn startup_polls_without_waiting_until_the_first_empty_response() {
        let mut cursor = UpdateCursor::new(60);
        for id in [10, 11] {
            assert_eq!(cursor.poll_timeout(20), 0);
            assert!(!cursor.advance([id]));
        }
        assert_eq!(cursor.poll_timeout(20), 0);
        assert!(!cursor.advance([]));
        assert_eq!(cursor.poll_timeout(20), 20);
        assert!(cursor.advance([12]));
    }

    #[test]
    fn after_ota_only_power_is_blocked_until_the_backlog_drains() {
        let mut cursor = UpdateCursor::new(60);
        cursor.advance([]);
        cursor.after_ota();
        for id in [10, 11] {
            assert_eq!(cursor.poll_timeout(20), 0);
            assert!(cursor.advance([id]));
            assert!(cursor.power_blocked());
            assert_eq!(cursor.offset(), id + 1);
        }
        cursor.advance([]);
        assert_eq!(cursor.poll_timeout(20), 20);
        assert!(cursor.advance([12]));
        assert!(!cursor.power_blocked());
    }

    #[test]
    fn limit_is_one() {
        // ヒープピーク削減の要。変えたら実機のヒープ再確認が要る。
        assert_eq!(GET_UPDATES_LIMIT, 1);
    }

    #[test]
    fn max_bytes_covers_worst_single_update() {
        // 1件のupdateは長い本文で数十KBになり得る。下げる変更は
        // polling詰まりの回帰リスクがあるため値を固定して検知する。
        assert_eq!(GET_UPDATES_MAX_BYTES, 32 * 1024);
    }

    #[test]
    fn first_batch_only_advances_offset() {
        // 起動前に届いた古い命令を実行しない。
        let mut cursor = UpdateCursor::new(60);
        assert!(!cursor.advance([10]));
        assert_eq!(cursor.offset(), 11);
    }

    #[test]
    fn backlog_drains_before_dispatch() {
        // limit=1 で滞留を1件ずつ吐き出し、空応答で同期完了。
        // 完了前の分は実行しない。
        let mut cursor = UpdateCursor::new(60);
        assert!(!cursor.advance([10]));
        assert!(!cursor.advance([11]));
        assert!(!cursor.advance([]));
        assert_eq!(cursor.offset(), 12);
        // 同期後は新しい分を処理する。
        assert!(cursor.advance([12]));
        assert_eq!(cursor.offset(), 13);
    }

    #[test]
    fn recent_duplicates_do_not_move_the_offset_back() {
        // 重複・古い id でoffsetを戻さない(取りこぼし防止)。
        let mut cursor = UpdateCursor::new(60);
        assert!(!cursor.advance([10]));
        assert!(!cursor.advance([10]));
        assert!(!cursor.advance([9]));
        assert_eq!(cursor.offset(), 11);
    }

    #[test]
    fn a_week_without_new_updates_allows_a_lower_sequence() {
        let start = Instant::now();
        let week = Duration::from_hours(168);
        let mut cursor = UpdateCursor::new(60);
        cursor.advance_at([], start);
        assert!(cursor.advance_at([9_000_000], start));
        cursor.advance_at([], start + week / 2);
        let just_before = week.checked_sub(Duration::from_secs(1)).unwrap();
        cursor.advance_at([8_999_999], start + just_before);
        assert_eq!(cursor.offset(), 9_000_001);

        assert!(cursor.advance_at([3_000_000], start + week));
        assert_eq!(cursor.offset(), 3_000_001);
        cursor.advance_at([2_999_999], start + week);
        assert_eq!(cursor.offset(), 3_000_001);
        assert!(cursor.advance_at([3_000_001], start + week));
        assert_eq!(cursor.offset(), 3_000_002);
    }

    #[test]
    fn empty_first_poll_syncs_immediately() {
        // 滞留が無ければ最初の空応答で同期完了し、次回から処理する。
        let mut cursor = UpdateCursor::new(60);
        assert_eq!(cursor.poll_timeout(5), 0);
        assert!(!cursor.advance([]));
        assert_eq!(cursor.poll_timeout(5), 5);
        assert!(cursor.advance([5]));
        assert_eq!(cursor.offset(), 6);
    }
}
