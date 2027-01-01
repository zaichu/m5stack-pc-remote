use dashmap::DashMap;
use thiserror::Error;
use time::OffsetDateTime;

// `secret` を含むため `Debug` は手書きし、値を出力しない。
// ログや panic メッセージへ `{:?}` で secret が漏れる事故を防ぐ。
#[derive(Clone)]
pub struct AuthConfig {
    pub secret: Vec<u8>,
    pub allowed_skew_seconds: i64,
}

impl std::fmt::Debug for AuthConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthConfig")
            .field("secret", &"[REDACTED]")
            .field("allowed_skew_seconds", &self.allowed_skew_seconds)
            .finish()
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("timestamp is outside the allowed clock skew")]
    TimestampSkew,
    #[error("nonce has already been used")]
    Replay,
    #[error("bad request signature")]
    BadSignature,
    #[error("missing authentication header")]
    MissingHeader,
}

#[derive(Debug, Default)]
pub struct NonceStore {
    seen: DashMap<String, i64>,
}

impl NonceStore {
    const MAX_ENTRIES: usize = 10_000;

    pub fn insert_once(
        &self,
        nonce: &str,
        timestamp: i64,
        now: OffsetDateTime,
        ttl_seconds: i64,
    ) -> bool {
        // 毎リクエストの全走査 O(N) を避けるため、100件ごとに間引きする。
        // 上限到達時は必ず掃除する。並行挿入の競合で上限を超えた非倍数サイズに
        // 留まると間引きが二度と走らず、期限切れが残っても拒否し続けるため。
        if self.seen.len().is_multiple_of(100) || self.seen.len() >= Self::MAX_ENTRIES {
            self.evict_expired(now.unix_timestamp(), ttl_seconds);
        }
        if !pc_remote_signing::is_nonce_syntax_ok(nonce) || self.seen.len() >= Self::MAX_ENTRIES {
            return false;
        }
        self.seen.insert(nonce.to_owned(), timestamp).is_none()
    }

    fn evict_expired(&self, now: i64, ttl_seconds: i64) {
        self.seen
            .retain(|_, timestamp| pc_remote_signing::within_skew(now, *timestamp, ttl_seconds));
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "署名対象のヘッダと本文は互いに独立した入力で、呼び出し元がリクエストから個別に取り出す"
)]
pub fn verify_request(
    config: &AuthConfig,
    nonces: &NonceStore,
    method: &str,
    path: &str,
    timestamp: i64,
    nonce: &str,
    body: &[u8],
    signature_hex: &str,
    now: OffsetDateTime,
) -> Result<(), AuthError> {
    if !pc_remote_signing::within_skew(now.unix_timestamp(), timestamp, config.allowed_skew_seconds)
    {
        return Err(AuthError::TimestampSkew);
    }

    if !pc_remote_signing::verify_signature(
        &config.secret,
        method,
        path,
        timestamp,
        nonce,
        body,
        signature_hex,
    ) {
        return Err(AuthError::BadSignature);
    }

    if !nonces.insert_once(nonce, timestamp, now, config.allowed_skew_seconds) {
        return Err(AuthError::Replay);
    }

    Ok(())
}

#[cfg(test)]
mod capacity_tests {
    use super::{NonceStore, OffsetDateTime};
    use std::sync::Barrier;
    use time::Duration;

    const TTL: i64 = 60;

    fn prefill(count: usize) -> (NonceStore, OffsetDateTime) {
        let store = NonceStore::default();
        let base = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();
        for i in 0..count {
            assert!(store.insert_once(&i.to_string(), base.unix_timestamp(), base, TTL));
        }
        (store, base)
    }

    #[test]
    fn full_store_rejects_until_expiry_then_accepts_more_entries() {
        let (store, base) = prefill(NonceStore::MAX_ENTRIES);
        assert!(!store.insert_once("full", base.unix_timestamp(), base, TTL));
        let later = base + Duration::seconds(TTL + 1);
        for nonce in ["first", "second"] {
            assert!(store.insert_once(nonce, later.unix_timestamp(), later, TTL));
        }
    }

    #[test]
    fn mixed_capacity_recovery_keeps_unexpired() {
        let (store, base) = prefill(NonceStore::MAX_ENTRIES - 1);
        let mid = base + Duration::seconds(30);
        assert!(store.insert_once("recent", mid.unix_timestamp(), mid, TTL));
        assert!(!store.insert_once("full", mid.unix_timestamp(), mid, TTL));
        let later = base + Duration::seconds(TTL + 1);
        assert!(store.insert_once("new", later.unix_timestamp(), later, TTL));
        assert!(!store.insert_once("recent", mid.unix_timestamp(), later, TTL));
    }

    #[test]
    fn overfull_store_with_expired_entries_recovers() {
        let (store, base) = prefill(NonceStore::MAX_ENTRIES);
        // 並行挿入で上限を超え、100件ごとの掃除が走らない状態を再現する。
        store.seen.insert("overflow".into(), base.unix_timestamp());
        assert!(!store.insert_once("full", base.unix_timestamp(), base, TTL));
        let later = base + Duration::seconds(TTL + 1);
        assert!(store.insert_once("after-expiry", later.unix_timestamp(), later, TTL));
    }

    #[test]
    fn concurrent_fill_recovers_after_expiry() {
        const THREADS: usize = 8;
        let (store, base) = prefill(NonceStore::MAX_ENTRIES - 1);
        let barrier = Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for t in 0..THREADS {
                let store = &store;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    for a in 0..20 {
                        let nonce = format!("r-{t}-{a}");
                        let _ = store.insert_once(&nonce, base.unix_timestamp(), base, TTL);
                    }
                });
            }
        });

        assert!(store.seen.len() >= NonceStore::MAX_ENTRIES);
        assert!(!store.insert_once("probe-full", base.unix_timestamp(), base, TTL));
        let later = base + Duration::seconds(TTL + 1);
        assert!(store.insert_once("after-expiry", later.unix_timestamp(), later, TTL));
    }
}
