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
}

impl UpdateCursor {
    pub const fn poll_timeout(&self, configured: u32) -> u32 {
        if self.synced && !self.draining_after_ota {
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

    pub fn new() -> Self {
        Self::default()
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
        if empty {
            self.synced = true;
            self.draining_after_ota = false;
        }
        dispatch
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_polls_without_waiting_until_the_first_empty_response() {
        let mut cursor = UpdateCursor::new();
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
        let mut cursor = UpdateCursor::new();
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
        let mut cursor = UpdateCursor::new();
        assert!(!cursor.advance([10]));
        assert_eq!(cursor.offset(), 11);
    }

    #[test]
    fn backlog_drains_before_dispatch() {
        // limit=1 で滞留を1件ずつ吐き出し、空応答で同期完了。
        // 完了前の分は実行しない。
        let mut cursor = UpdateCursor::new();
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
        let mut cursor = UpdateCursor::new();
        assert!(!cursor.advance([10]));
        assert!(!cursor.advance([10]));
        assert!(!cursor.advance([9]));
        assert_eq!(cursor.offset(), 11);
    }

    #[test]
    fn a_week_without_new_updates_allows_a_lower_sequence() {
        let start = Instant::now();
        let week = Duration::from_hours(168);
        let mut cursor = UpdateCursor::new();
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
        let mut cursor = UpdateCursor::new();
        assert_eq!(cursor.poll_timeout(5), 0);
        assert!(!cursor.advance([]));
        assert_eq!(cursor.poll_timeout(5), 5);
        assert!(cursor.advance([5]));
        assert_eq!(cursor.offset(), 6);
    }
}
