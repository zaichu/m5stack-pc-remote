pub const fn pc_online_label_ja(online: Option<bool>) -> &'static str {
    match online {
        Some(true) => "オン",
        Some(false) => "オフ",
        None => "不明",
    }
}

pub const fn pc_state_notification_ja(online: bool) -> &'static str {
    if online {
        "PCが起動しました。"
    } else {
        "PCが停止しました。"
    }
}

pub const fn pc_online_label_ascii(online: Option<bool>) -> &'static str {
    match online {
        Some(true) => "ONLINE",
        Some(false) => "OFFLINE",
        None => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_three_states_have_distinct_labels() {
        for label in [pc_online_label_ja, pc_online_label_ascii] {
            for state in [None, Some(true), Some(false)] {
                assert_ne!(label(state), "");
            }
            assert_ne!(label(Some(true)), label(Some(false)));
            assert_ne!(label(None), label(Some(true)));
            assert_ne!(label(None), label(Some(false)));
        }
        for state in [None, Some(true), Some(false)] {
            assert!(pc_online_label_ascii(state).is_ascii());
        }
    }

    #[test]
    fn boot_and_stop_notifications_differ() {
        assert_ne!(
            pc_state_notification_ja(true),
            pc_state_notification_ja(false)
        );
    }
}
