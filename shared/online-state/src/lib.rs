//! Wi-Fi接続中に開始すべきオンラインサービスの判定。
//! `firmware` はESP32専用でhostビルドできないため、副作用のない判定だけを分離して
//! hostでテストする(`shared/*` 共通の方針)。
//!
//! NTP未同期でも開始要求自体は止めない。電源操作の送信側が未同期の時計を拒否する
//! 挙動(`bridge_client` の時刻検査)はこのcrateの外にあり、変えていない。

/// オンラインサービスの起動状況。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "各サービスの起動有無は互いに独立しており、1つの状態にまとめられない"
)]
pub struct Services {
    pub sntp_started: bool,
    pub notifier_started: bool,
    pub telegram_started: bool,
    pub alexa_started: bool,
}

/// 呼び出し側が行うべき副作用の一覧。すべてhostテスト可能な純粋な判定結果。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "各サービスの開始要求は互いに独立しており、1つの状態にまとめられない"
)]
pub struct OnlineActions {
    pub start_sntp: bool,
    pub start_notifier: bool,
    pub start_telegram: bool,
    pub start_alexa: bool,
}

impl Services {
    pub const fn to_start(
        self,
        telegram_configured: bool,
        alexa_configured: bool,
    ) -> OnlineActions {
        OnlineActions {
            start_sntp: !self.sntp_started,
            start_notifier: !self.notifier_started,
            start_telegram: !self.telegram_started && telegram_configured,
            start_alexa: !self.alexa_started && alexa_configured,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_only_configured_services_that_have_not_started() {
        for mask in 0u8..64 {
            let services = Services {
                sntp_started: mask & 1 != 0,
                notifier_started: mask & 2 != 0,
                telegram_started: mask & 4 != 0,
                alexa_started: mask & 8 != 0,
            };
            let telegram = mask & 16 != 0;
            let alexa = mask & 32 != 0;
            let actions = services.to_start(telegram, alexa);
            assert_eq!(actions.start_sntp, !services.sntp_started);
            assert_eq!(actions.start_notifier, !services.notifier_started);
            assert_eq!(
                actions.start_telegram,
                telegram && !services.telegram_started
            );
            assert_eq!(actions.start_alexa, alexa && !services.alexa_started);
        }
    }
}

/// bridgeの `GET /status` 応答の解釈(Issue #183)。`agent_online` の形は
/// wire protocolのためここが正本。
/// `GET /status` は無認証で返すのは固定値だけ。**稼働時間などの環境情報を載せるなら
/// 認証付きの別エンドポイントが要る。**
pub const BRIDGE_STATUS_PATH: &str = "/status";

pub fn bridge_response_accepted(status: u16) -> bool {
    (200..300).contains(&status)
}

pub fn bridge_command_dry_run(body: &[u8]) -> Result<bool, &'static str> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|value| value["dry_run"].as_bool())
        .ok_or("invalid bridge command response")
}

/// `agent_online` がJSONの `true` のときだけtrueを返す。不正JSON・キー欠落・
/// 想定外の型・空本文はすべてfalse(解釈不能を「応答あり」へ倒さない)。
pub fn bridge_status_online(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    value
        .get("agent_online")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
}

/// 接続拒否でもホストは応答している。全候補がオフと判定できたときだけオフにする。
pub fn pc_online_from_probes(
    probes: impl IntoIterator<Item = Result<(), std::io::ErrorKind>>,
) -> Option<bool> {
    use std::io::ErrorKind::{ConnectionRefused, HostUnreachable, TimedOut};
    let mut offline = false;
    let mut unknown = false;
    for probe in probes {
        match probe {
            Ok(()) | Err(ConnectionRefused) => return Some(true),
            Err(TimedOut | HostUnreachable) => offline = true,
            Err(_) => unknown = true,
        }
    }
    (offline && !unknown).then_some(false)
}

#[derive(Clone, Copy, Debug)]
pub struct PcStatusSnapshot {
    pub pc_online: Option<bool>,
    pub bridge_online: bool,
    pub locked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PcControlStatus {
    Locked,
    Unknown,
    Off,
    Ready,
    BridgeUnavailable,
}

impl From<PcStatusSnapshot> for PcControlStatus {
    fn from(snapshot: PcStatusSnapshot) -> Self {
        match snapshot {
            PcStatusSnapshot { locked: true, .. } => Self::Locked,
            PcStatusSnapshot {
                pc_online: None, ..
            } => Self::Unknown,
            PcStatusSnapshot {
                pc_online: Some(false),
                ..
            } => Self::Off,
            PcStatusSnapshot {
                bridge_online: true,
                ..
            } => Self::Ready,
            _ => Self::BridgeUnavailable,
        }
    }
}

/// `/status` のボタン。`data` は `parse_callback_data` が解釈する固定文字列。
pub struct StatusButton {
    pub label: &'static str,
    pub data: &'static str,
}

pub const STATUS_CB_REFRESH: &str = "status:refresh";
pub const STATUS_CB_WAKE: &str = "status:wake";
pub const STATUS_CB_REBOOT: &str = "status:reboot";
pub const STATUS_CB_SHUTDOWN: &str = "status:shutdown";
/// 設定メニューのロック解除と同じcallback。
pub const STATUS_CB_UNLOCK: &str = "lock:off";

pub fn callback_allowed_while_locked(data: &str) -> bool {
    matches!(data, STATUS_CB_UNLOCK | STATUS_CB_REFRESH)
}

pub fn telegram_private_chat_id(from_id: i64, chat: &serde_json::Value) -> Option<i64> {
    (from_id > 0 && chat["type"] == "private" && chat["id"].as_i64() == Some(from_id))
        .then_some(from_id)
}

/// 編集済みならtrue、同じ内容が既に表示されていればfalse。
pub fn telegram_edit_result(status: u16, body: &[u8]) -> Result<bool, &'static str> {
    let response: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "invalid edit response")?;
    match (status, response["ok"].as_bool()) {
        (200..=299, Some(true)) => Ok(true),
        (400, Some(false))
            if response["description"]
                .as_str()
                .is_some_and(|s| s.starts_with("Bad Request: message is not modified")) =>
        {
            Ok(false)
        }
        _ => Err("telegram edit failed"),
    }
}

const REFRESH_ROW: &[StatusButton] = &[StatusButton {
    label: "↻ 最新の状態に更新",
    data: STATUS_CB_REFRESH,
}];

/// 押された時点で意味のあるボタンだけを出す。ただし**古いメッセージのボタンは
/// 後から押せる**ので、呼び出し側はここに出ていないことを根拠にしない。
pub fn status_buttons(status: PcControlStatus) -> Vec<&'static [StatusButton]> {
    let first: &[StatusButton] = match status {
        PcControlStatus::Ready => &[
            StatusButton {
                label: "🔄 PCを再起動",
                data: STATUS_CB_REBOOT,
            },
            StatusButton {
                label: "⏻ シャットダウン",
                data: STATUS_CB_SHUTDOWN,
            },
        ],
        PcControlStatus::Off => &[StatusButton {
            label: "⏻ PCを起動",
            data: STATUS_CB_WAKE,
        }],
        PcControlStatus::Locked => &[StatusButton {
            label: "🔓 ロックを解除",
            data: STATUS_CB_UNLOCK,
        }],
        PcControlStatus::Unknown | PcControlStatus::BridgeUnavailable => &[],
    };
    if first.is_empty() {
        vec![REFRESH_ROW]
    } else {
        vec![first, REFRESH_ROW]
    }
}

/// `parse_mode=HTML` で送るため、値に含まれる `&` `<` `>` を実体参照へ置き換える。
pub fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn status_message_html(
    status: PcControlStatus,
    pc_label: &str,
    battery_text: &str,
    version: &str,
) -> String {
    let actions = match status {
        PcControlStatus::Locked => {
            "🔒 操作をロック中\n解除するまで起動・再起動・シャットダウンはできません"
        }
        PcControlStatus::Unknown => "通信を確認してください。",
        PcControlStatus::Off => "起動できます",
        PcControlStatus::Ready => "再起動・シャットダウンができます",
        PcControlStatus::BridgeUnavailable => {
            "⚠️ 再起動・シャットダウンはできません\nPC側の操作サービスが応答していません"
        }
    };
    format!(
        "🖥️ <b>PC ・ {}</b>\n{actions}\n\n📱 <b>M5Stack</b>\n🔋 {}\n🏷️ v{}",
        escape_html(pc_label),
        escape_html(battery_text),
        escape_html(version)
    )
}

#[cfg(test)]
mod bridge_status_tests {
    use super::{BRIDGE_STATUS_PATH, bridge_response_accepted, bridge_status_online};

    #[test]
    fn command_requires_an_explicit_mode() {
        use super::bridge_command_dry_run;
        for dry_run in [true, false] {
            let body = format!(r#"{{"result":"accepted","dry_run":{dry_run}}}"#);
            assert_eq!(bridge_command_dry_run(body.as_bytes()), Ok(dry_run));
        }
        for body in ["", "{}", r#"{"dry_run":"true"}"#, r#"{"dry_run":false"#] {
            assert!(bridge_command_dry_run(body.as_bytes()).is_err());
        }
    }

    #[test]
    fn accepts_only_2xx_responses() {
        assert!(!bridge_response_accepted(199));
        assert!(bridge_response_accepted(200));
        assert!(bridge_response_accepted(299));
        assert!(!bridge_response_accepted(300));
    }

    #[test]
    fn status_path_is_slash_status() {
        // bridge側(`server.rs`)のrouteと一致させること。署名対象ではないため
        // 変えても署名の互換性には影響しないが、確認先がずれる。
        assert_eq!(BRIDGE_STATUS_PATH, "/status");
    }

    #[test]
    fn accepts_agent_online_true_with_extra_keys() {
        // bridgeの実際の応答(`agent`・`status`付き)を受け入れること。
        assert!(bridge_status_online(
            br#"{"agent_online":true,"agent":"m5stack-pc-bridge","status":"ok"}"#
        ));
        // 余分な空白・改行があっても受け入れること。
        assert!(bridge_status_online(b"{\n  \"agent_online\" : true\n}"));
    }

    #[test]
    fn rejects_agent_online_false() {
        assert!(!bridge_status_online(
            br#"{"agent_online":false,"agent":"m5stack-pc-bridge","status":"ok"}"#
        ));
    }

    #[test]
    fn rejects_missing_key() {
        assert!(!bridge_status_online(br#"{"agent":"m5stack-pc-bridge"}"#));
        assert!(!bridge_status_online(b"{}"));
    }

    #[test]
    fn rejects_invalid_json_and_empty_body() {
        assert!(!bridge_status_online(b"{not json"));
        assert!(!bridge_status_online(b""));
        // JSONとしては有効だがオブジェクトではない。
        assert!(!bridge_status_online(b"[true]"));
        assert!(!bridge_status_online(b"true"));
    }

    #[test]
    fn rejects_unexpected_types_without_treating_as_online() {
        // 想定外の型はすべて「応答なし」に倒す。truthyな値でもtrueにしない。
        for body in [
            r#"{"agent_online":"true"}"#,
            r#"{"agent_online":1}"#,
            r#"{"agent_online":null}"#,
            r#"{"agent_online":{}}"#,
            r#"{"agent_online":[]}"#,
        ] {
            assert!(!bridge_status_online(body.as_bytes()), "{body}");
        }
    }
}

#[cfg(test)]
mod status_text_tests {
    use super::{
        PcControlStatus, PcStatusSnapshot, STATUS_CB_REBOOT, STATUS_CB_REFRESH, STATUS_CB_SHUTDOWN,
        STATUS_CB_UNLOCK, STATUS_CB_WAKE, status_buttons, status_message_html,
    };

    #[test]
    fn only_the_senders_private_chat_is_accepted() {
        use super::telegram_private_chat_id;
        use serde_json::json;
        let chat = json!({"type":"private","id":42});
        assert_eq!(telegram_private_chat_id(42, &chat), Some(42));
        assert_eq!(telegram_private_chat_id(43, &chat), None);
        for other in [
            json!({"type":"group","id":42}),
            json!({"type":"supergroup","id":-42}),
            json!({"id":42}),
            json!({"type":"private"}),
            json!(null),
        ] {
            assert_eq!(telegram_private_chat_id(42, &other), None);
        }
    }

    #[test]
    fn edit_distinguishes_unchanged_content_from_other_errors() {
        use super::telegram_edit_result;
        let unchanged =
            br#"{"ok":false,"description":"Bad Request: message is not modified: same content"}"#;
        assert_eq!(telegram_edit_result(200, br#"{"ok":true}"#), Ok(true));
        assert_eq!(telegram_edit_result(400, unchanged), Ok(false));
        assert!(telegram_edit_result(503, unchanged).is_err());
        assert!(
            telegram_edit_result(
                400,
                br#"{"ok":false,"description":"Bad Request: message to edit not found"}"#
            )
            .is_err()
        );
        assert!(telegram_edit_result(200, br#"{"ok":false}"#).is_err());
        assert!(telegram_edit_result(400, b"").is_err());
    }

    fn status(pc_online: bool, bridge_online: bool, locked: bool) -> PcControlStatus {
        PcStatusSnapshot {
            pc_online: Some(pc_online),
            bridge_online,
            locked,
        }
        .into()
    }

    #[test]
    fn route_failure_or_no_address_leaves_only_refresh_until_recovery() {
        use super::pc_online_from_probes;
        use std::io::ErrorKind::{
            ConnectionRefused, HostUnreachable, NetworkUnreachable, TimedOut,
        };
        for probes in [
            vec![],
            vec![Err(NetworkUnreachable)],
            vec![Err(TimedOut), Err(NetworkUnreachable)],
            vec![Err(NetworkUnreachable), Err(HostUnreachable)],
        ] {
            let snapshot = PcStatusSnapshot {
                pc_online: pc_online_from_probes(probes),
                bridge_online: false,
                locked: false,
            };
            assert_eq!(PcControlStatus::from(snapshot), PcControlStatus::Unknown);
            assert_eq!(data(snapshot.into()), vec![vec![STATUS_CB_REFRESH]]);
        }
        assert_eq!(
            pc_online_from_probes([Err(TimedOut), Err(HostUnreachable)]),
            Some(false)
        );
        assert_eq!(
            pc_online_from_probes([Err(NetworkUnreachable), Err(ConnectionRefused)]),
            Some(true)
        );
        assert_eq!(pc_online_from_probes([Ok(())]), Some(true));
    }

    fn render(
        pc_online: bool,
        bridge_online: bool,
        locked: bool,
        label: &str,
        battery: &str,
    ) -> String {
        status_message_html(
            status(pc_online, bridge_online, locked),
            label,
            battery,
            "0.13.0",
        )
    }

    fn data(status: PcControlStatus) -> Vec<Vec<&'static str>> {
        status_buttons(status)
            .into_iter()
            .map(|row| row.iter().map(|b| b.data).collect())
            .collect()
    }

    #[test]
    fn a_pc_on_ready() {
        assert_eq!(
            render(
                true,
                true,
                false,
                "オン",
                &battery::status_ja(100, battery::PowerState::Powered)
            ),
            "🖥️ <b>PC ・ オン</b>\n再起動・シャットダウンができます\n\n📱 <b>M5Stack</b>\n🔋 100% 満充電・給電中\n🏷️ v0.13.0"
        );
        assert_eq!(
            data(status(true, true, false)),
            vec![
                vec![STATUS_CB_REBOOT, STATUS_CB_SHUTDOWN],
                vec![STATUS_CB_REFRESH]
            ]
        );
    }

    #[test]
    fn b_pc_off() {
        for bridge_online in [false, true] {
            assert_eq!(
                render(
                    false,
                    bridge_online,
                    false,
                    "オフ",
                    &battery::status_ja(78, battery::PowerState::OnBattery)
                ),
                "🖥️ <b>PC ・ オフ</b>\n起動できます\n\n📱 <b>M5Stack</b>\n🔋 78% 電池駆動\n🏷️ v0.13.0"
            );
            assert_eq!(
                data(status(false, bridge_online, false)),
                vec![vec![STATUS_CB_WAKE], vec![STATUS_CB_REFRESH]]
            );
        }
    }

    #[test]
    fn c_bridge_unavailable() {
        assert_eq!(
            render(
                true,
                false,
                false,
                "オン",
                &battery::status_ja(100, battery::PowerState::Powered)
            ),
            "🖥️ <b>PC ・ オン</b>\n⚠️ 再起動・シャットダウンはできません\nPC側の操作サービスが応答していません\n\n📱 <b>M5Stack</b>\n🔋 100% 満充電・給電中\n🏷️ v0.13.0"
        );
        // 電源操作が通らない状態なので、押せるのは更新だけ。
        assert_eq!(
            data(status(true, false, false)),
            vec![vec![STATUS_CB_REFRESH]]
        );
    }

    #[test]
    fn d_locked() {
        assert_eq!(
            render(
                true,
                true,
                true,
                "オン",
                &battery::status_ja(100, battery::PowerState::Powered)
            ),
            "🖥️ <b>PC ・ オン</b>\n🔒 操作をロック中\n解除するまで起動・再起動・シャットダウンはできません\n\n📱 <b>M5Stack</b>\n🔋 100% 満充電・給電中\n🏷️ v0.13.0"
        );
        assert_eq!(
            data(status(true, true, true)),
            vec![vec![STATUS_CB_UNLOCK], vec![STATUS_CB_REFRESH]]
        );
    }

    #[test]
    fn locked_callbacks_accept_visible_buttons_and_reject_stale_actions() {
        for button in status_buttons(PcControlStatus::Locked)
            .into_iter()
            .flatten()
        {
            assert!(super::callback_allowed_while_locked(button.data));
        }
        for data in [
            STATUS_CB_WAKE,
            STATUS_CB_REBOOT,
            STATUS_CB_SHUTDOWN,
            "setedit:brightness",
            "confirm:shutdown:nonce",
            "cancel:config:nonce",
            "lock:on",
            "status:unknown",
        ] {
            assert!(!super::callback_allowed_while_locked(data));
        }
    }

    #[test]
    fn unknown_battery() {
        assert_eq!(
            render(false, false, false, "オフ", "不明"),
            "🖥️ <b>PC ・ オフ</b>\n起動できます\n\n📱 <b>M5Stack</b>\n🔋 不明\n🏷️ v0.13.0"
        );
    }

    #[test]
    fn lock_takes_priority_over_bridge_unavailable() {
        assert_eq!(status(true, false, true), PcControlStatus::Locked);
        assert_eq!(
            data(status(true, false, true)),
            vec![vec![STATUS_CB_UNLOCK], vec![STATUS_CB_REFRESH]]
        );
    }

    #[test]
    fn lock_takes_priority_over_pc_off() {
        assert_eq!(status(false, false, true), PcControlStatus::Locked);
    }

    #[test]
    fn refresh_is_always_available() {
        for s in [
            PcControlStatus::Ready,
            PcControlStatus::Off,
            PcControlStatus::Locked,
            PcControlStatus::BridgeUnavailable,
        ] {
            let rows = data(s);
            assert_eq!(rows.last().unwrap(), &vec![STATUS_CB_REFRESH], "{s:?}");
        }
    }

    #[test]
    fn escapes_html_in_interpolated_values() {
        // 値にHTMLが混ざっても書式を壊さない。
        let text = super::status_message_html(PcControlStatus::Off, "オフ", "<b>&", "0.13.0<");
        assert!(text.contains("🔋 &lt;b&gt;&amp;"), "{text}");
        assert!(text.contains("🏷️ v0.13.0&lt;"), "{text}");
    }
}
