use ntp_sync::is_ntp_synced;
use std::error::Error;
use std::time::Duration;

pub fn start_sntp() -> Result<esp_idf_svc::sntp::EspSntp<'static>, Box<dyn Error>> {
    Ok(esp_idf_svc::sntp::EspSntp::new_default()?)
}

pub fn wait_for_time_sync(timeout: Duration) -> bool {
    use std::time::{SystemTime, UNIX_EPOCH};

    let start = std::time::Instant::now();
    loop {
        let synced = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .is_ok_and(|d| is_ntp_synced(d.as_secs().cast_signed()));
        if synced {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
