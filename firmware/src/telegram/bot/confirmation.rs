use std::time::Instant;

pub(super) struct Confirmation<T>(Option<(T, String, Instant)>);

impl<T> Default for Confirmation<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T> Confirmation<T> {
    pub(super) fn issue(&mut self, kind: T, nonce: String, expires_at: Instant) {
        self.0 = Some((kind, nonce, expires_at));
    }

    pub(super) fn clear(&mut self) {
        self.0 = None;
    }

    pub(super) fn consume(
        &mut self,
        supplied: &str,
        matches: impl FnOnce(&T) -> bool,
    ) -> Option<T> {
        let (kind, nonce, expires_at) = self.0.take()?;
        if !supplied.is_empty()
            && nonce == supplied
            && Instant::now() < expires_at
            && matches(&kind)
        {
            Some(kind)
        } else {
            None
        }
    }
}

pub(super) fn matches_confirmed_version(confirmed: &str, offered: &str) -> bool {
    confirmed == offered
}

#[cfg(test)]
mod tests {
    use super::{Confirmation, matches_confirmed_version};
    use std::time::{Duration, Instant};

    #[test]
    fn issuing_replaces_the_previous_confirmation() {
        let mut pending = Confirmation::default();
        let expires_at = Instant::now() + Duration::from_secs(60);
        pending.issue("reboot", "old".into(), expires_at);
        pending.issue("update", "new".into(), expires_at);
        assert_eq!(
            pending.consume("new", |kind| *kind == "update"),
            Some("update")
        );
        assert_eq!(pending.consume("old", |_| true), None);
    }

    #[test]
    fn cancellation_consumes_the_confirmation_before_either_route_can_retry() {
        let mut pending = Confirmation::default();
        pending.issue(
            "update",
            "nonce".into(),
            Instant::now() + Duration::from_secs(60),
        );
        assert_eq!(
            pending.consume("nonce", |kind| *kind == "update"),
            Some("update")
        );
        assert_eq!(pending.consume("nonce", |kind| *kind == "update"), None);
    }

    #[test]
    fn clearing_discards_the_confirmation() {
        let mut pending = Confirmation::default();
        pending.issue(
            "update",
            "nonce".into(),
            Instant::now() + Duration::from_secs(60),
        );
        pending.clear();
        assert_eq!(pending.consume("nonce", |_| true), None);
    }

    #[test]
    fn expired_or_mismatched_attempts_consume_the_confirmation() {
        let mut pending = Confirmation::default();
        let now = Instant::now();
        let future = now + Duration::from_secs(60);
        for (target, nonce, expires_at) in [
            ("update", "nonce", now),
            ("config", "nonce", future),
            ("update", "wrong", future),
            ("update", "", future),
        ] {
            pending.issue("update", "nonce".into(), expires_at);
            assert_eq!(pending.consume(nonce, |kind| *kind == target), None);
            assert_eq!(pending.consume("nonce", |kind| *kind == "update"), None);
        }
    }

    #[test]
    fn ota_rejects_a_replacement_version_after_confirmation() {
        let mut pending = Confirmation::default();
        pending.issue(
            ("update", "0.12.0"),
            "nonce".into(),
            Instant::now() + Duration::from_secs(60),
        );
        let (_, version) = pending
            .consume("nonce", |(target, _)| *target == "update")
            .unwrap();
        assert!(matches_confirmed_version(version, "0.12.0"));
        assert!(!matches_confirmed_version(version, "0.12.1"));
        assert!(!matches_confirmed_version(version, "0.12.0-dev"));
        assert_eq!(pending.consume("nonce", |_| true), None);
    }
}
