use std::time::Duration;

use crate::Shared;
use crate::app_config::AppConfig;
use crate::bridge_client::{self, CommandOutcome, PowerAction};
use crate::power::{Denied, Permitted, Source};

pub fn is_configured(config: &AppConfig) -> bool {
    !config.alexa_worker_url.trim().is_empty()
}

pub fn build_ws_url(base: &str, timestamp: i64, nonce: &str, signature: &str) -> Option<String> {
    alexa_command::ws_url(base, timestamp, nonce, signature)
}

#[cfg(target_os = "espidf")]
pub fn run(shared: &Shared) {
    let mut delay_secs = alexa_command::WS_RECONNECT_INITIAL_SECS;
    loop {
        if !is_configured(&shared.config) {
            std::thread::sleep(Duration::from_secs(60));
            continue;
        }
        match connect_and_serve(shared) {
            Ok(()) => {
                delay_secs = alexa_command::WS_RECONNECT_INITIAL_SECS;
                std::thread::sleep(Duration::from_secs(delay_secs));
                delay_secs = alexa_command::next_reconnect_delay_secs(delay_secs);
            }
            Err(e) => {
                println!("alexa ws error: {e}");
                std::thread::sleep(Duration::from_secs(delay_secs));
                delay_secs = alexa_command::next_reconnect_delay_secs(delay_secs);
            }
        }
    }
}

#[cfg(target_os = "espidf")]
mod ws;

#[cfg(target_os = "espidf")]
use ws::{WsEvent, destroy_client};

#[cfg(target_os = "espidf")]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(target_os = "espidf")]
fn connect_and_serve(shared: &Shared) -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::mpsc;

    let timestamp = bridge_client::unix_now()?;
    let nonce = bridge_client::nonce();
    let signature = bridge_client::request_signature(
        shared.config.bridge_shared_secret.as_bytes(),
        alexa_command::WS_METHOD,
        alexa_command::WS_PATH,
        timestamp,
        &nonce,
        b"",
    )?;
    let url = build_ws_url(
        &shared.config.alexa_worker_url,
        timestamp.cast_signed(),
        &nonce,
        &signature,
    )
    .ok_or("alexa ws url is not a valid https URL")?;
    let (client, rx) = open_client(&url)?;
    let first = rx.recv_timeout(CONNECT_TIMEOUT);
    let mut connected;
    let mut last: Option<alexa_command::PendingCommand> = None;
    match first {
        Ok(WsEvent::Connected) => {
            connected = true;
            println!("alexa ws connected");
        }
        Ok(WsEvent::Message(bytes)) => {
            connected = true;
            println!("alexa ws connected");
            handle_message(shared, &mut last, &bytes);
        }
        Ok(WsEvent::Disconnected) => {
            destroy_client(client);
            return Err("alexa ws disconnected before connect".into());
        }
        Err(_) => {
            destroy_client(client);
            return Err("alexa ws connect timeout".into());
        }
    }
    let result: Result<(), Box<dyn std::error::Error>> = loop {
        match rx.recv_timeout(Duration::from_secs(alexa_command::WS_KEEPALIVE_SECS + 30)) {
            Ok(WsEvent::Connected) => {
                connected = true;
            }
            Ok(WsEvent::Message(bytes)) => {
                connected = true;
                handle_message(shared, &mut last, &bytes);
            }
            Ok(WsEvent::Disconnected) => {
                if connected {
                    break Ok(());
                }
                break Err("alexa ws disconnected".into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !unsafe { esp_idf_sys::esp_websocket_client_is_connected(client) } {
                    if connected {
                        break Ok(());
                    }
                    break Err("alexa ws lost".into());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if connected {
                    break Ok(());
                }
                break Err("alexa ws channel closed".into());
            }
        }
    };
    destroy_client(client);
    result
}

#[cfg(target_os = "espidf")]
fn open_client(
    url: &str,
) -> Result<
    (
        esp_idf_sys::esp_websocket_client_handle_t,
        std::sync::mpsc::Receiver<WsEvent>,
    ),
    Box<dyn std::error::Error>,
> {
    use esp_idf_sys as sys;

    let uri = std::ffi::CString::new(url)?;
    let ws_config = sys::esp_websocket_client_config_t {
        uri: uri.as_ptr(),
        crt_bundle_attach: Some(sys::esp_crt_bundle_attach),
        disable_auto_reconnect: true,
        ping_interval_sec: alexa_command::WS_KEEPALIVE_SECS as usize,
        pingpong_timeout_sec: 10,
        keep_alive_enable: true,
        keep_alive_idle: alexa_command::WS_KEEPALIVE_SECS as i32,
        keep_alive_interval: alexa_command::WS_KEEPALIVE_SECS as i32,
        buffer_size: 1024,
        task_stack: 4096,
        network_timeout_ms: 5000,
        reconnect_timeout_ms: 1000,
        ..Default::default()
    };
    ws::start_client(&ws_config)
}

#[cfg(target_os = "espidf")]
fn handle_message(shared: &Shared, last: &mut Option<alexa_command::PendingCommand>, bytes: &[u8]) {
    if bytes == alexa_command::WS_PONG_TEXT.as_bytes() {
        return;
    }
    let Some(pending) = alexa_command::parse_push_message(bytes) else {
        return;
    };
    let now = bridge_client::unix_now().ok().map(u64::cast_signed);
    if !alexa_command::should_execute(*last, pending, now) {
        return;
    }
    *last = Some(pending);
    let result = shared.power.execute(Source::Alexa, |permit| {
        // 他の操作の完了待ちで期限を超えることがある。
        if !bridge_client::unix_now()
            .is_ok_and(|now| alexa_command::command_is_fresh(pending.created_at, now.cast_signed()))
        {
            return;
        }
        match pending.command {
            alexa_command::AlexaCommand::Wake => {
                permit.wake();
            }
            alexa_command::AlexaCommand::Shutdown => run_bridge(permit, PowerAction::Shutdown),
            alexa_command::AlexaCommand::Reboot => run_bridge(permit, PowerAction::Reboot),
        }
    });
    match result {
        Err(Denied::Ota) => println!("alexa: OTA in progress, retry later"),
        Err(Denied::Locked) => println!("alexa: locked, skipping"),
        Ok(()) => {}
    }
}

#[cfg(target_os = "espidf")]
fn run_bridge(permit: Permitted<'_>, action: PowerAction) {
    match permit.command(action) {
        CommandOutcome::Accepted => {
            println!("alexa bridge accepted: {}", action.slug());
        }
        CommandOutcome::DryRun => {
            println!("alexa bridge test mode: {}", action.slug());
        }
        CommandOutcome::Rejected(code) => {
            println!("alexa bridge rejected: {} ({code})", action.slug());
        }
        CommandOutcome::Failed(e) => {
            println!("alexa bridge failed: {e}");
        }
    }
}
