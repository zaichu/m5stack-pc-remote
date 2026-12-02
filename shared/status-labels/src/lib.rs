pub const fn pc_online_label_ja(online: bool) -> &'static str {
    if online { "オン" } else { "オフ" }
}

pub const fn pc_state_notification_ja(online: bool) -> &'static str {
    if online {
        "PCが起動しました。"
    } else {
        "PCが停止しました。"
    }
}

pub const fn pc_online_label_ascii(online: bool) -> &'static str {
    if online { "ONLINE" } else { "OFFLINE" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn online_and_offline_map_to_different_non_empty_labels() {
        assert_ne!(pc_online_label_ja(true), pc_online_label_ja(false));
        assert!(!pc_online_label_ja(true).is_empty());
        assert!(!pc_online_label_ja(false).is_empty());
    }

    #[test]
    fn boot_and_stop_notifications_differ() {
        assert_ne!(
            pc_state_notification_ja(true),
            pc_state_notification_ja(false)
        );
    }

    #[test]
    fn ascii_labels_are_ascii_and_differ() {
        assert!(pc_online_label_ascii(true).is_ascii());
        assert!(pc_online_label_ascii(false).is_ascii());
        assert_ne!(pc_online_label_ascii(true), pc_online_label_ascii(false));
    }
}
