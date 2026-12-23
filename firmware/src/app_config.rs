// 実行時設定。NVSの `m5remote` namespace に値があれば優先し、無ければ
// build.rs が生成したconfigを使う。
// 秘密値を含むため Debug は実装しない。ログへ値を出さないこと。

use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};

use crate::build_config;

/// `settings` moduleも同じNVS namespaceへ書き込むため、ここで公開する。
pub(crate) const NAMESPACE: &str = "m5remote";
const MAX_STRING_LEN: usize = 512;

#[derive(Clone)]
pub struct AppConfig {
    pub wifi_ssid: String,
    pub wifi_password: String,
    pub pc_mac_address: String,
    pub wol_port: u16,
    pub pc_status_port: u16,
    pub bridge_port: u16,
    pub bridge_shared_secret: String,
    pub pc_ip_address: String,
    pub telegram_bot_token: String,
    pub telegram_allowed_user_id: String,
    pub telegram_long_poll_timeout_seconds: u32,
    pub telegram_confirm_ttl_secs: u64,
    /// 定期レポートを送るローカル時刻(0-23)。範囲外なら送らない。
    pub daily_report_hour: i64,
    /// UTCからのローカル時刻のずれ(時間)。JSTなら9。
    pub timezone_offset_hours: i64,
    /// 画面の明るさ(0〜100、Issue #167)。DCDC3変換は `board::brightness_percent_to_dcdc3_mv`。
    pub brightness: u8,
    pub alexa_worker_url: String,
}

impl AppConfig {
    pub fn load(partition: EspDefaultNvsPartition) -> Self {
        let mut app_config = Self::from_build_config();

        match EspNvs::new(partition, NAMESPACE, false) {
            Ok(nvs) => {
                app_config.apply_nvs(&nvs);
                println!("NVS設定を読み込みました");
            }
            Err(e) => {
                println!("NVS設定なし。ビルド時configを使用します: {e}");
            }
        }

        app_config.clamp_ranges();
        app_config
    }

    fn from_build_config() -> Self {
        Self {
            wifi_ssid: build_config::WIFI_SSID.to_string(),
            wifi_password: build_config::WIFI_PASSWORD.to_string(),
            pc_mac_address: build_config::PC_MAC_ADDRESS.to_string(),
            wol_port: build_config::WOL_PORT,
            pc_status_port: build_config::PC_STATUS_PORT,
            bridge_port: build_config::BRIDGE_PORT,
            bridge_shared_secret: build_config::BRIDGE_SHARED_SECRET.to_string(),
            pc_ip_address: build_config::PC_IP_ADDRESS.to_string(),
            telegram_bot_token: build_config::TELEGRAM_BOT_TOKEN.to_string(),
            telegram_allowed_user_id: build_config::TELEGRAM_ALLOWED_USER_ID.to_string(),
            telegram_long_poll_timeout_seconds: build_config::TELEGRAM_LONG_POLL_TIMEOUT_SECONDS,
            telegram_confirm_ttl_secs: build_config::TELEGRAM_CONFIRM_TTL_SECS,
            daily_report_hour: build_config::DAILY_REPORT_HOUR,
            timezone_offset_hours: build_config::TIMEZONE_OFFSET_HOURS,
            brightness: build_config::BRIGHTNESS,
            alexa_worker_url: build_config::ALEXA_WORKER_URL.to_string(),
        }
    }

    /// NVS由来の値はbuild.rs側の検証を迂回するため、明らかに不正な範囲外の値を
    /// 既定値へ戻す(`timezone_offset_hours` が極端だと `unix + offset * 3600` で
    /// 日付がずれ、定期レポートが意図しない時刻に出る)。
    /// 有効範囲の正本は config-validation crate(Issue #228)。
    fn clamp_ranges(&mut self) {
        if !config_validation::is_valid_port(self.wol_port) {
            self.wol_port = build_config::WOL_PORT;
        }
        if !config_validation::is_valid_port(self.bridge_port) {
            self.bridge_port = build_config::BRIDGE_PORT;
        }
        if !config_validation::is_valid_telegram_timeout_secs(u64::from(
            self.telegram_long_poll_timeout_seconds,
        )) {
            self.telegram_long_poll_timeout_seconds =
                build_config::TELEGRAM_LONG_POLL_TIMEOUT_SECONDS;
        }
        if !config_validation::is_valid_telegram_timeout_secs(self.telegram_confirm_ttl_secs) {
            self.telegram_confirm_ttl_secs = build_config::TELEGRAM_CONFIRM_TTL_SECS;
        }
        if !config_validation::is_valid_timezone_offset_hours(self.timezone_offset_hours) {
            println!(
                "timezone_offset_hours={} は範囲外({}〜{})です。0として扱います",
                self.timezone_offset_hours,
                config_validation::TIMEZONE_OFFSET_MIN_HOURS,
                config_validation::TIMEZONE_OFFSET_MAX_HOURS
            );
            self.timezone_offset_hours = 0;
        }
        // 範囲外は「無効(送らない)」を意味する -1 に寄せる。
        if !config_validation::is_valid_daily_report_hour(self.daily_report_hour) {
            println!(
                "daily_report_hour={} は範囲外です。無効(-1)として扱います",
                self.daily_report_hour
            );
            self.daily_report_hour = config_validation::DAILY_REPORT_DISABLED;
        }
        // 0なら既定値へ丸める。hostは持たず `pc_ip_address` から組み立てる(Issue #176)。
        let normalized = config_validation::normalize_status_port(self.pc_status_port);
        if normalized != self.pc_status_port {
            println!(
                "pc_status_port={} は範囲外(0は既定値扱い)です。{}として扱います",
                self.pc_status_port, normalized
            );
            self.pc_status_port = normalized;
        }
        if !config_validation::is_valid_brightness_percent(self.brightness) {
            println!(
                "brightness={} は範囲外(0〜{})です。{}として扱います",
                self.brightness,
                config_validation::BRIGHTNESS_MAX_PERCENT,
                config_validation::BRIGHTNESS_MAX_PERCENT
            );
            self.brightness = config_validation::BRIGHTNESS_MAX_PERCENT;
        }
    }

    /// keyを複数渡した場合は先に見つかったものを使う(2つ目以降は旧key名)。
    /// NVSのkeyは15文字までなので短縮名になっている。
    fn apply_nvs(&mut self, nvs: &EspNvs<NvsDefault>) {
        replace(nvs, build_config::NVS_KEYS_WIFI_SSID, &mut self.wifi_ssid);
        replace(
            nvs,
            build_config::NVS_KEYS_WIFI_PASSWORD,
            &mut self.wifi_password,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_PC_MAC_ADDRESS,
            &mut self.pc_mac_address,
        );
        replace(nvs, build_config::NVS_KEYS_WOL_PORT, &mut self.wol_port);
        replace(
            nvs,
            build_config::NVS_KEYS_PC_STATUS_PORT,
            &mut self.pc_status_port,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_BRIDGE_PORT,
            &mut self.bridge_port,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_BRIDGE_SHARED_SECRET,
            &mut self.bridge_shared_secret,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_PC_IP_ADDRESS,
            &mut self.pc_ip_address,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_TELEGRAM_BOT_TOKEN,
            &mut self.telegram_bot_token,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_TELEGRAM_ALLOWED_USER_ID,
            &mut self.telegram_allowed_user_id,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_TELEGRAM_LONG_POLL_TIMEOUT_SECONDS,
            &mut self.telegram_long_poll_timeout_seconds,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_TELEGRAM_CONFIRM_TTL_SECS,
            &mut self.telegram_confirm_ttl_secs,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_DAILY_REPORT_HOUR,
            &mut self.daily_report_hour,
        );
        replace(
            nvs,
            build_config::NVS_KEYS_TIMEZONE_OFFSET_HOURS,
            &mut self.timezone_offset_hours,
        );
        replace(nvs, build_config::NVS_KEYS_BRIGHTNESS, &mut self.brightness);
        replace(
            nvs,
            build_config::NVS_KEYS_ALEXA_WORKER_URL,
            &mut self.alexa_worker_url,
        );
    }
}

/// NVSから読めて型へparseできたときだけ上書きする。壊れた値はビルド時configへ
/// フォールバックする。
///
/// ログにはkey名だけを出し値は出さない(ここを通る値にはWi-Fiパスワードやbot tokenが含まれる)。
fn replace<T>(nvs: &EspNvs<NvsDefault>, keys: &[&str], target: &mut T)
where
    T: std::str::FromStr,
{
    let Some((key, raw)) = keys
        .iter()
        .find_map(|key| read_string(nvs, key).map(|raw| (*key, raw)))
    else {
        return;
    };
    match raw.parse() {
        Ok(value) => *target = value,
        // 無言でfallbackすると壊れたNVS値(" 80" 等)に気づけないためログを出す。
        Err(_) => println!("NVS `{key}` の値を解釈できませんでした。ビルド時configを使います"),
    }
}

fn read_string(nvs: &EspNvs<NvsDefault>, key: &str) -> Option<String> {
    let len = nvs.str_len(key).ok().flatten()?;
    if len == 0 {
        println!("NVS `{key}` が空です。ビルド時configを使います");
        return None;
    }
    if len > MAX_STRING_LEN {
        println!("NVS `{key}` が長すぎます({len} > {MAX_STRING_LEN})。ビルド時configを使います");
        return None;
    }

    let mut buffer = vec![0_u8; len];
    nvs.get_str(key, &mut buffer)
        .ok()
        .flatten()
        .map(str::to_owned)
}
