use core::time::Duration;

pub const TOAST_TTL: Duration = Duration::from_secs(3);

pub fn is_expired(has_toast: bool, elapsed: Duration) -> bool {
    has_toast && elapsed >= TOAST_TTL
}

pub const SENDING_TEXT: &str = "Sending...";
pub const BRIDGE_UNREACHABLE_TEXT: &str = "Bridge unreachable";
pub const COMMAND_FAILED_TEXT: &str = "Command failed";

pub fn send_failed_text(bridge_unreachable: bool) -> &'static str {
    if bridge_unreachable {
        BRIDGE_UNREACHABLE_TEXT
    } else {
        COMMAND_FAILED_TEXT
    }
}

pub fn is_bridge_unreachable(error: &str) -> bool {
    const MARKERS: &[&str] = &[
        "unreachable",
        "refused",
        "timed out",
        "timeout",
        "no route to host",
        "broken pipe",
        "reset by peer",
        "failed to connect",
        "connection reset",
        "esp_err_http",
        "esp_fail",
        "esp_err_timeout",
        "esp_err_tcp_transport",
        "unknown error",
    ];
    if error.eq_ignore_ascii_case("error") {
        return true;
    }
    let haystack = error.as_bytes();
    MARKERS
        .iter()
        .any(|marker| contains_case_insensitive(haystack, marker.as_bytes()))
}

fn contains_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|window| {
        window
            .iter()
            .zip(needle.iter())
            .all(|(hay, ndl)| hay.to_ascii_lowercase() == *ndl)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_is_three_seconds() {
        // トーストの表示時間の変更は操作感に直結するため、値を固定して検知する。
        assert_eq!(TOAST_TTL, Duration::from_secs(3));
    }

    #[test]
    fn stays_visible_while_toast_is_present_but_ttl_has_not_passed() {
        for elapsed in [
            Duration::ZERO,
            Duration::from_secs(1),
            Duration::from_millis(2_999),
        ] {
            assert!(!is_expired(true, elapsed));
        }
    }

    #[test]
    fn expires_when_toast_is_present_and_ttl_has_passed() {
        for elapsed in [
            TOAST_TTL,
            Duration::from_secs(4),
            Duration::from_secs(3_600),
            Duration::MAX,
        ] {
            assert!(is_expired(true, elapsed));
        }
    }

    #[test]
    fn never_expires_without_toast_regardless_of_elapsed() {
        for elapsed in [
            Duration::ZERO,
            Duration::from_millis(2_999),
            TOAST_TTL,
            Duration::from_secs(3_600),
            Duration::MAX,
        ] {
            assert!(!is_expired(false, elapsed));
        }
    }

    #[test]
    fn sending_text_is_short_ascii_and_distinct_from_results() {
        assert!(SENDING_TEXT.is_ascii());
        assert!(SENDING_TEXT.len() <= 16);
        assert_ne!(SENDING_TEXT, COMMAND_FAILED_TEXT);
        assert_ne!(SENDING_TEXT, BRIDGE_UNREACHABLE_TEXT);
    }

    #[test]
    fn failed_texts_are_short_ascii_and_distinct() {
        for text in [COMMAND_FAILED_TEXT, BRIDGE_UNREACHABLE_TEXT] {
            assert!(text.is_ascii());
            assert!(text.len() <= 24);
        }
        assert_ne!(COMMAND_FAILED_TEXT, BRIDGE_UNREACHABLE_TEXT);
    }

    #[test]
    fn send_failed_text_selects_bridge_or_generic() {
        assert_eq!(send_failed_text(true), BRIDGE_UNREACHABLE_TEXT);
        assert_eq!(send_failed_text(false), COMMAND_FAILED_TEXT);
    }

    #[test]
    fn detects_connection_level_failures_as_bridge_unreachable() {
        for error in [
            "connection refused",
            "Connection Refused",
            "connection reset by peer",
            "request timed out",
            "Request Timeout",
            "network unreachable",
            "No route to host",
            "broken pipe",
            "failed to connect to host",
            "ESP_ERR_HTTP_CONNECT",
            "ESP_ERR_HTTP_EAGAIN",
            "ESP_ERR_HTTP_FETCH_HEADER",
            "ESP_ERR_HTTP_WRITE_DATA",
            "ESP_ERR_HTTP_CONNECTING",
            "ESP_ERR_HTTP_CONNECTION_CLOSED",
            "ESP_ERR_HTTP_INVALID_TRANSPORT",
            "ESP_FAIL",
            "ESP_ERR_TIMEOUT",
            "ESP_ERR_TCP_TRANSPORT_CONNECTION_TIMEOUT",
            "UNKNOWN ERROR",
            "ERROR",
        ] {
            assert!(is_bridge_unreachable(error), "{error}");
        }
    }

    #[test]
    fn keeps_non_connection_failures_as_generic() {
        for error in [
            "",
            "system clock is not NTP-synced yet",
            "invalid signature",
            "invalid PC_MAC_ADDRESS",
            "Command rejected (500)",
        ] {
            assert!(!is_bridge_unreachable(error), "{error}");
        }
    }
}
