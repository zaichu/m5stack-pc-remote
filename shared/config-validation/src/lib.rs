//! firmwareの実行時設定値のvalidation・有効範囲の正本。
//! `firmware` はESP32専用でhostビルドできないため、入力検証だけを分離してhostで
//! テストする(`shared/*` 共通の方針)。**DNS解決やネットワーク接続はしない。**
//!
//! 範囲の定義はここが唯一の正本(Issue #228)。Telegram入力・ビルド時
//! (`firmware/build.rs`)・NVSイメージ生成(`scripts/provision-firmware-nvs.py`)・
//! 起動時(`firmware/src/app_config.rs`)の全入口が同じ定数・判定関数を使う。

use std::net::{Ipv4Addr, SocketAddr};
use std::str::FromStr;

/// `pc_ip_address` として妥当なIPv4アドレスか検証する。
/// ホスト名は受け付けない(bridgeへの接続先を直接組み立てるため、DNS解決の
/// 失敗経路を増やさない)。
pub fn validate_ipv4(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    Ipv4Addr::from_str(trimmed)
        .map(|_| trimmed.to_string())
        .map_err(|_| format!("`{trimmed}` はIPv4アドレスとして解釈できません(例: 192.168.1.50)"))
}

/// STATUS確認(TCP probe)の接続先を組み立てる。
///
/// hostを別の設定値として持つと直し忘れで「電源操作は通るのにSTATUSが常にオフ」に
/// なるため、**読み出し時に組み立てる**(Issue #176)。DNS解決はしない
/// (`check_pc_online` の高速経路に乗せる。Issue #130-3)。
pub fn compose_status_addr(pc_ip_address: &str, status_port: u16) -> String {
    format!("{}:{status_port}", pc_ip_address.trim())
}

/// STATUS確認先を `SocketAddr` へ変換する。IPリテラル専用でDNSは引かない。
/// UIループのホットパス用。ホスト名(旧NVSの互換)は `None` になり、呼び出し側は
/// 起動時に1回だけ解決した値を保持して使うこと。
pub fn parse_status_socket_addr(addr_text: &str) -> Option<SocketAddr> {
    addr_text.trim().parse().ok()
}

/// STATUS確認先を解決する。IPリテラルはDNSを引かずに1件だけ返し、ホスト名の
/// ときだけ `resolve_hostname` を1回呼ぶ。呼び出し側は起動時に1回だけ呼び、
/// 結果全体を保持する。複数アドレスの順次確認は既存の挙動(Issue #130-3の
/// A/AAAAフォールバック)を保つため、先頭1件への切り捨てはここではしない。
/// DNS・ネットワーク自体はこの関数ではなく `resolve_hostname` 側の責務。
pub fn resolve_status_addr_with(
    addr_text: &str,
    resolve_hostname: impl FnOnce(&str) -> Vec<SocketAddr>,
) -> Vec<SocketAddr> {
    let trimmed = addr_text.trim();
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return vec![addr];
    }
    resolve_hostname(trimmed)
}

/// STATUS確認先portの既定値。`firmware/config_keys.toml` の
/// `pc_status_port` の default(80)と同じ値にすること。
pub const DEFAULT_STATUS_PORT: u16 = 80;

pub const fn normalize_status_port(port: u16) -> u16 {
    if port == 0 { DEFAULT_STATUS_PORT } else { port }
}

pub fn validate_wol_port(input: &str) -> Result<u16, String> {
    validate_port(input.trim())
}

pub const fn is_valid_port(port: u16) -> bool {
    port != 0
}

pub const fn is_valid_telegram_timeout_secs(seconds: u64) -> bool {
    seconds > 0 && seconds <= i64::MAX as u64
}

/// `timezone_offset_hours` の有効範囲(両端含む)。実在するUTCオフセットは
/// UTC-12〜UTC+14。
pub const TIMEZONE_OFFSET_MIN_HOURS: i64 = -12;
pub const TIMEZONE_OFFSET_MAX_HOURS: i64 = 14;

/// `daily_report_hour` で「送らない」を表す値。有効なのはこの値と
/// 0〜`DAILY_REPORT_HOUR_MAX` だけ。
pub const DAILY_REPORT_DISABLED: i64 = -1;
pub const DAILY_REPORT_HOUR_MAX: i64 = 23;

/// `timezone_offset_hours` として有効な値か。
pub fn is_valid_timezone_offset_hours(hours: i64) -> bool {
    (TIMEZONE_OFFSET_MIN_HOURS..=TIMEZONE_OFFSET_MAX_HOURS).contains(&hours)
}

/// `daily_report_hour` として有効な値か。-1(無効)と0〜23のみが有効で、
/// 連続rangeと同値。
pub fn is_valid_daily_report_hour(hour: i64) -> bool {
    (DAILY_REPORT_DISABLED..=DAILY_REPORT_HOUR_MAX).contains(&hour)
}

/// 画面の明るさの有効上限。有効範囲は0〜`BRIGHTNESS_MAX_PERCENT`(Issue #167)。
pub const BRIGHTNESS_MAX_PERCENT: u8 = 100;

/// 明るさ(%)として有効な値か。下限の0はu8の型範囲が担保する。
pub const fn is_valid_brightness_percent(percent: u8) -> bool {
    percent <= BRIGHTNESS_MAX_PERCENT
}

/// 画面の明るさ(0〜100)を検証する(Issue #167)。
/// 0%は「消灯」の意味にしない(消灯はIssue #168のスリープ機能の役割)。
/// 範囲だけを見て、電圧への丸めは `brightness_percent_to_dcdc3_mv` が担当。
pub fn validate_brightness_percent(input: &str) -> Result<u8, String> {
    let trimmed = input.trim();
    let percent: u8 = trimmed.parse().map_err(|_| {
        format!("`{trimmed}` は明るさ(0〜{BRIGHTNESS_MAX_PERCENT}の数値)ではありません(例: 80)")
    })?;
    if !is_valid_brightness_percent(percent) {
        return Err(format!(
            "`{trimmed}` は範囲外です。明るさは0〜{BRIGHTNESS_MAX_PERCENT}で指定してください"
        ));
    }
    Ok(percent)
}

/// 明るさ100%に対応するDCDC3電圧(mV)。従来の固定値であり実機で動作確認済み。
pub const BRIGHTNESS_DCDC3_MAX_MV: u16 = 2800;
/// 明るさ0%に対応するDCDC3電圧(mV)。
///
/// 実機未検証の暫定値(後日実機で追い込む前提。Issue #167)。AXP192のDCDC3範囲
/// (700〜3500mV/25mVステップ)はIC仕様上の値で、バックライトLEDが安全に点灯する
/// 範囲ではないため保守的に絞る。0%でも「暗いが点いている」状態に留める
/// (消灯はIssue #168の役割)。LDO2(LCD+タッチ電源、3300mV固定)は変更しないこと。
pub const BRIGHTNESS_DCDC3_MIN_MV: u16 = 2500;

/// 明るさ(0〜100)をDCDC3電圧(mV)へ線形変換する。MIN〜MAXへ割り付けて
/// AXP192の25mVステップへ切り捨てる(`set_dcdc3_voltage` と同じ丸めで実電圧と一致させる)。
/// 不正値は上限へ丸める(消灯側へは倒さない)。
pub fn brightness_percent_to_dcdc3_mv(percent: u8) -> u16 {
    let clamped = percent.min(BRIGHTNESS_MAX_PERCENT);
    let range = BRIGHTNESS_DCDC3_MAX_MV - BRIGHTNESS_DCDC3_MIN_MV;
    let mv =
        BRIGHTNESS_DCDC3_MIN_MV + range * u16::from(clamped) / u16::from(BRIGHTNESS_MAX_PERCENT);
    mv - (mv % 25)
}

/// Telegram許可ユーザーIDの前後空白を取り除く。
///
/// 判定側だけがtrimして照合側がしていなかったため、空白混入で正規ユーザーが
/// 全拒否される事故があった(Issue #130-1)。再発防止のため正規化はこの関数に
/// 一本化し、呼び出し側は生文字列を直接触らないこと。
pub fn normalize_telegram_user_id(input: &str) -> &str {
    input.trim()
}

/// 正規化してから `from.id` と一致するかを判定する。
/// 文字列比較のままにする(数値化すると `+123` 等の表記ゆれまで通ってしまう)。
pub fn telegram_user_id_matches(config_value: &str, from_id: i64) -> bool {
    from_id.to_string() == normalize_telegram_user_id(config_value)
}

/// private chatの送信先(chat_id)として使える数値IDを取り出す。
/// 前後空白は許容するが、空文字や非数値は `None` になる。
pub fn parse_telegram_user_id(config_value: &str) -> Option<i64> {
    normalize_telegram_user_id(config_value).parse::<i64>().ok()
}

/// OTA受信サイズがmanifestの申告サイズを超えたかの判定。
///
/// 超えた時点で正規imageになり得ないため、呼び出し側はflashへ書かず即座に打ち切る
/// (Issue #130-2。最後まで書いてから落とすと無駄な消去・書き込みが続く)。
/// 早期return時はOTAハンドルのDropがabortするためboot切替は起きない。
pub const fn ota_received_too_large(received: u64, manifest_size: u64) -> bool {
    received > manifest_size
}

fn validate_port(input: &str) -> Result<u16, String> {
    let port: u16 = input
        .parse()
        .map_err(|_| format!("`{input}` はport番号(1-65535)ではありません"))?;
    if !is_valid_port(port) {
        return Err("portは1以上を指定してください".to_string());
    }
    Ok(port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_ipv4() {
        assert_eq!(validate_ipv4("192.168.1.50").unwrap(), "192.168.1.50");
        // 前後の空白は許容してtrimする(Telegramのコピペ経由の値を想定)。
        assert_eq!(validate_ipv4("  192.168.1.50 \n").unwrap(), "192.168.1.50");
    }

    #[test]
    fn rejects_non_ipv4() {
        assert!(validate_ipv4("not-an-ip").is_err());
        assert!(validate_ipv4("192.168.1.256").is_err());
        assert!(validate_ipv4("").is_err());
        // ホスト名は対象外(このcrateの責務としてDNSを引かない)。
        assert!(validate_ipv4("my-pc.local").is_err());
        // IPv6も対象外(pc_ip_addressはIPv4専用として組み立てる)。
        assert!(validate_ipv4("::1").is_err());
    }

    #[test]
    fn composes_status_addr() {
        assert_eq!(compose_status_addr("192.168.1.50", 80), "192.168.1.50:80");
        assert_eq!(
            compose_status_addr("192.168.1.50", 8080),
            "192.168.1.50:8080"
        );
        assert_eq!(compose_status_addr("10.0.0.1", 65535), "10.0.0.1:65535");
        // 前後の空白はtrimする(Telegramのコピペ経由の値を想定)。
        assert_eq!(
            compose_status_addr("  192.168.1.50 \n", 80),
            "192.168.1.50:80"
        );
    }

    #[test]
    fn composed_status_addr_parses_as_socket_addr() {
        // Issue #130-3の方針: IPリテラル連結のため、`check_pc_online` の
        // `SocketAddr` 高速経路(DNSを引かない)に乗ること。
        use std::net::SocketAddr;
        for (ip, port) in [
            ("192.168.1.50", 80),
            ("10.0.0.1", 8080),
            ("172.16.0.2", 65535),
        ] {
            let addr = compose_status_addr(ip, port);
            assert!(
                addr.parse::<SocketAddr>().is_ok(),
                "{addr} は SocketAddr としてparseできること"
            );
        }
    }

    #[test]
    fn parses_status_socket_addr_without_dns() {
        // IPリテラルはそのまま `SocketAddr` になる。前後空白も許容する。
        assert_eq!(
            parse_status_socket_addr("192.168.1.50:80"),
            Some("192.168.1.50:80".parse().unwrap())
        );
        assert_eq!(
            parse_status_socket_addr("  192.168.1.50:8080 \n"),
            Some("192.168.1.50:8080".parse().unwrap())
        );
        // ホスト名・port欠落・空文字は `None`(DNSは引かない)。
        assert_eq!(parse_status_socket_addr("my-pc.local:80"), None);
        assert_eq!(parse_status_socket_addr("192.168.1.50"), None);
        assert_eq!(parse_status_socket_addr(""), None);
    }

    #[test]
    fn resolves_status_addr_calling_dns_only_for_hostnames() {
        use std::cell::Cell;
        // IPリテラルではDNS相当のクロージャを呼ばない(UIループで止まらないこと)。
        let called = Cell::new(false);
        assert_eq!(
            resolve_status_addr_with("192.168.1.50:80", |_| {
                called.set(true);
                Vec::new()
            }),
            vec!["192.168.1.50:80".parse().unwrap()]
        );
        assert!(!called.get());
        // ホスト名はクロージャへ1回だけ委ね、複数アドレスは順序どおり保つ
        // (先頭1件への切り捨てはA/AAAAフォールバックを壊す)。
        let called = Cell::new(0);
        let resolved: Vec<SocketAddr> = vec![
            "10.0.0.9:80".parse().unwrap(),
            "10.0.0.10:80".parse().unwrap(),
        ];
        assert_eq!(
            resolve_status_addr_with("my-pc.local:80", |trimmed| {
                called.set(called.get() + 1);
                assert_eq!(trimmed, "my-pc.local:80");
                resolved.clone()
            }),
            resolved
        );
        assert_eq!(called.get(), 1);
        // 解決不能は空(呼び出し側はSTATUSをオフ扱いにする)。
        assert_eq!(
            resolve_status_addr_with("my-pc.local:80", |_| Vec::new()),
            Vec::new()
        );
    }

    #[test]
    fn normalizes_status_port() {
        assert_eq!(DEFAULT_STATUS_PORT, 80);
        assert_eq!(normalize_status_port(0), 80);
        assert_eq!(normalize_status_port(80), 80);
        assert_eq!(normalize_status_port(8080), 8080);
        assert_eq!(normalize_status_port(65535), 65535);
    }

    #[test]
    fn accepts_valid_wol_port() {
        assert_eq!(validate_wol_port("9").unwrap(), 9);
        assert_eq!(validate_wol_port(" 65535 ").unwrap(), 65535);
    }

    #[test]
    fn rejects_invalid_wol_port() {
        assert!(validate_wol_port("0").is_err(), "0はport指定として無効");
        assert!(validate_wol_port("65536").is_err(), "u16範囲外");
        assert!(validate_wol_port("-1").is_err(), "負数");
        assert!(validate_wol_port("nine").is_err(), "数値でない");
        assert!(validate_wol_port("").is_err(), "空文字");
    }

    #[test]
    fn nvs_ports_exclude_zero_except_for_status_default() {
        assert!(!is_valid_port(0));
        assert!(is_valid_port(1));
        assert!(is_valid_port(u16::MAX));
        assert_eq!(normalize_status_port(0), DEFAULT_STATUS_PORT);
    }

    #[test]
    fn telegram_timeouts_must_be_positive_toml_integers() {
        assert!(!is_valid_telegram_timeout_secs(0));
        assert!(is_valid_telegram_timeout_secs(1));
        assert!(is_valid_telegram_timeout_secs(u64::from(u32::MAX)));
        assert!(is_valid_telegram_timeout_secs(i64::MAX as u64));
        assert!(!is_valid_telegram_timeout_secs(i64::MAX as u64 + 1));
    }

    #[test]
    fn validates_timezone_offset_hours() {
        // Issue #228: 正本は実在するUTCオフセットの範囲(-12〜+14)。
        // 旧provisioning側の-14〜14とずれていて、-13/-14が保存できるのに
        // 起動時に0へ変わる不具合があった。
        assert_eq!(TIMEZONE_OFFSET_MIN_HOURS, -12);
        assert_eq!(TIMEZONE_OFFSET_MAX_HOURS, 14);
        assert!(is_valid_timezone_offset_hours(-12));
        assert!(is_valid_timezone_offset_hours(0));
        assert!(is_valid_timezone_offset_hours(14));
        assert!(!is_valid_timezone_offset_hours(-13));
        assert!(!is_valid_timezone_offset_hours(15));
        assert!(!is_valid_timezone_offset_hours(i64::MIN));
        assert!(!is_valid_timezone_offset_hours(i64::MAX));
    }

    #[test]
    fn validates_daily_report_hour() {
        // -1(無効)と0〜23だけが有効。-2以下は「無効」とは区別して拒否する。
        assert_eq!(DAILY_REPORT_DISABLED, -1);
        assert_eq!(DAILY_REPORT_HOUR_MAX, 23);
        assert!(is_valid_daily_report_hour(-1));
        assert!(is_valid_daily_report_hour(0));
        assert!(is_valid_daily_report_hour(23));
        assert!(!is_valid_daily_report_hour(-2));
        assert!(!is_valid_daily_report_hour(24));
    }

    #[test]
    fn validates_brightness_percent_range() {
        assert_eq!(BRIGHTNESS_MAX_PERCENT, 100);
        assert!(is_valid_brightness_percent(0));
        assert!(is_valid_brightness_percent(100));
        assert!(!is_valid_brightness_percent(101));
        assert!(!is_valid_brightness_percent(u8::MAX));
    }

    #[test]
    fn accepts_valid_brightness_percent() {
        assert_eq!(validate_brightness_percent("0").unwrap(), 0);
        assert_eq!(validate_brightness_percent("80").unwrap(), 80);
        assert_eq!(validate_brightness_percent("100").unwrap(), 100);
        // 前後の空白は許容してtrimする(Telegramのコピペ経由の値を想定)。
        assert_eq!(validate_brightness_percent("  80 \n").unwrap(), 80);
    }

    #[test]
    fn rejects_invalid_brightness_percent() {
        // Issue #167: 境界値は 0/100 が有効、101 が無効。
        assert!(validate_brightness_percent("101").is_err(), "101は範囲外");
        assert!(
            validate_brightness_percent("255").is_err(),
            "u8範囲内だが範囲外"
        );
        assert!(validate_brightness_percent("256").is_err(), "u8範囲外");
        assert!(validate_brightness_percent("-1").is_err(), "負数");
        assert!(validate_brightness_percent("abc").is_err(), "数値でない");
        assert!(validate_brightness_percent("").is_err(), "空文字");
        assert!(
            validate_brightness_percent("80%").is_err(),
            "単位付きは拒否"
        );
        assert!(validate_brightness_percent("8.5").is_err(), "小数は拒否");
    }

    #[test]
    fn maps_brightness_percent_endpoints_to_dcdc3_mv() {
        // Issue #167: 0%は下限(消灯ではない)、100%は現状の2800mV。
        assert_eq!(brightness_percent_to_dcdc3_mv(0), BRIGHTNESS_DCDC3_MIN_MV);
        assert_eq!(brightness_percent_to_dcdc3_mv(100), BRIGHTNESS_DCDC3_MAX_MV);
        assert_eq!(BRIGHTNESS_DCDC3_MAX_MV, 2800);
    }

    #[test]
    fn maps_brightness_percent_monotonically_in_25mv_steps() {
        // 全域で単調非減少・範囲内・25mVステップであること。
        // 境界の切り捨て(`>` と `>=` の取り違え等)を殺すため全点を検証する。
        let mut prev = brightness_percent_to_dcdc3_mv(0);
        for percent in 0..=100u8 {
            let mv = brightness_percent_to_dcdc3_mv(percent);
            assert!(
                (BRIGHTNESS_DCDC3_MIN_MV..=BRIGHTNESS_DCDC3_MAX_MV).contains(&mv),
                "{percent}% -> {mv}mV は範囲外"
            );
            assert_eq!(mv % 25, 0, "{percent}% -> {mv}mV は25mVステップでない");
            assert!(mv >= prev, "{percent}% で減少した");
            prev = mv;
        }
        // 中点の代表値。線形補間の向き(上限・下限の取り違え)を殺す。
        assert_eq!(brightness_percent_to_dcdc3_mv(50), 2650);
    }

    #[test]
    fn clamps_out_of_range_brightness_to_max() {
        // `validate_brightness_percent` を素通りした不正値は上限へ丸める。
        // 下限(消灯側)へ倒さないこと。
        assert_eq!(brightness_percent_to_dcdc3_mv(101), BRIGHTNESS_DCDC3_MAX_MV);
        assert_eq!(
            brightness_percent_to_dcdc3_mv(u8::MAX),
            BRIGHTNESS_DCDC3_MAX_MV
        );
    }

    #[test]
    fn normalizes_telegram_user_id() {
        // Issue #130-1: 前後空白を除いた値で判定・照合・パースをそろえる。
        assert_eq!(normalize_telegram_user_id("  12345 \n"), "12345");
        assert_eq!(normalize_telegram_user_id("12345"), "12345");
        assert_eq!(normalize_telegram_user_id(""), "");
    }

    #[test]
    fn matches_telegram_user_id_with_surrounding_whitespace() {
        // 設定値に空白が混じっても正規ユーザーを拒否しない。
        // 旧実装(`from_id.to_string() != config値` の直接比較)はここで不一致になった。
        assert!(telegram_user_id_matches("12345", 12345));
        assert!(telegram_user_id_matches("  12345 \n", 12345));
        assert!(!telegram_user_id_matches("  12345 \n", 54321));
        assert!(!telegram_user_id_matches("", 12345));
    }

    #[test]
    fn parses_telegram_user_id_with_surrounding_whitespace() {
        // 旧実装(`config値.parse::<i64>()` の直接パース)は空白混じりで
        // 失敗し、notifierが起動しなかった。
        assert_eq!(parse_telegram_user_id("12345"), Some(12345));
        assert_eq!(parse_telegram_user_id("  12345 \n"), Some(12345));
        assert_eq!(parse_telegram_user_id(""), None);
        assert_eq!(parse_telegram_user_id("not-a-number"), None);
    }

    #[test]
    fn detects_ota_oversize() {
        // Issue #130-2: 超過した瞬間に打ち切るため、境界は `>` である。
        assert!(!ota_received_too_large(0, 0));
        assert!(!ota_received_too_large(100, 100), "一致は打ち切らない");
        assert!(!ota_received_too_large(99, 100));
        assert!(ota_received_too_large(101, 100), "1バイト超過で打ち切る");
    }
}
