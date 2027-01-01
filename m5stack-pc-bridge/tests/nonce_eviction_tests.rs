use m5stack_pc_bridge::auth::NonceStore;
use time::OffsetDateTime;

#[test]
fn rejects_nonce_longer_than_max_len() {
    let store = NonceStore::default();
    let base = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();

    assert!(
        store.insert_once(&"a".repeat(64), base.unix_timestamp(), base, 60),
        "64-char nonce should be accepted"
    );
    assert!(
        !store.insert_once(&"a".repeat(65), base.unix_timestamp(), base, 60),
        "65-char nonce should be rejected"
    );
}

/// 許可された文字種 (英数字と `-_.`) は受け付けること。
#[test]
fn accepts_nonce_with_allowed_characters() {
    let store = NonceStore::default();
    let base = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();

    for (i, nonce) in ["abcXYZ012", "with-dash_and.dot", "---___...", "a"]
        .iter()
        .enumerate()
    {
        assert!(
            store.insert_once(nonce, base.unix_timestamp(), base, 60),
            "allowed nonce {i} ({nonce}) should be accepted"
        );
    }
}

/// 空白や記号を含む nonce は拒否すること。
#[test]
fn rejects_nonce_with_disallowed_characters() {
    let store = NonceStore::default();
    let base = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();

    for nonce in [
        "has space",
        "tab\there",
        "semi;colon",
        "slash/x",
        "bang!",
        "colon:x",
        "at@sign",
        "hash#tag",
        "plus+plus",
        "uni\u{00e7}ode",
    ] {
        assert!(
            !store.insert_once(nonce, base.unix_timestamp(), base, 60),
            "nonce {nonce:?} should be rejected"
        );
    }
}

#[test]
fn rejects_empty_nonce() {
    let store = NonceStore::default();
    let base = OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap();
    assert!(
        !store.insert_once("", base.unix_timestamp(), base, 60),
        "empty nonce should be rejected"
    );
}
