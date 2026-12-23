use std::time::Duration;

use crate::app_config::AppConfig;
use crate::bridge_client;
use crate::settings::RuntimeSettings;
use crate::telegram::{OperationLock, PowerLock, SharedWakeWatch, begin_wake_watch, lock_power};

pub fn is_configured(config: &AppConfig) -> bool {
    !config.alexa_worker_url.trim().is_empty()
}

pub fn build_ws_url(base: &str, timestamp: i64, nonce: &str, signature: &str) -> Option<String> {
    alexa_command::ws_url(base, timestamp, nonce, signature)
}

#[cfg(target_os = "espidf")]
pub fn run(
    config: &AppConfig,
    settings: &RuntimeSettings,
    power_lock: &PowerLock,
    operation_lock: &OperationLock,
    wake_watch: &SharedWakeWatch,
) {
    let mut delay_secs = alexa_command::WS_RECONNECT_INITIAL_SECS;
    loop {
        if !is_configured(config) {
            std::thread::sleep(Duration::from_secs(60));
            continue;
        }
        match connect_and_serve(config, settings, power_lock, operation_lock, wake_watch) {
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
enum WsEvent {
    Connected,
    Message(Vec<u8>),
    Disconnected,
}

#[cfg(target_os = "espidf")]
static WS_EVENT_TX: std::sync::Mutex<Option<std::sync::mpsc::Sender<WsEvent>>> =
    std::sync::Mutex::new(None);

#[cfg(target_os = "espidf")]
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(target_os = "espidf")]
fn connect_and_serve(
    config: &AppConfig,
    settings: &RuntimeSettings,
    power_lock: &PowerLock,
    operation_lock: &OperationLock,
    wake_watch: &SharedWakeWatch,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::sync::mpsc;

    let timestamp = bridge_client::unix_now()?;
    let nonce = bridge_client::nonce();
    let signature = bridge_client::request_signature(
        config.bridge_shared_secret.as_bytes(),
        alexa_command::WS_METHOD,
        alexa_command::WS_PATH,
        timestamp,
        &nonce,
        b"",
    )?;
    let url = build_ws_url(
        &config.alexa_worker_url,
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
            handle_message(
                config,
                settings,
                power_lock,
                operation_lock,
                wake_watch,
                &mut last,
                &bytes,
            );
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
                handle_message(
                    config,
                    settings,
                    power_lock,
                    operation_lock,
                    wake_watch,
                    &mut last,
                    &bytes,
                );
            }
            Ok(WsEvent::Disconnected) => {
                if connected {
                    break Ok(());
                }
                break Err("alexa ws disconnected".into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !client.is_connected() {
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
        esp_idf_svc::ws::client::EspWebSocketClient<'static>,
        std::sync::mpsc::Receiver<WsEvent>,
    ),
    Box<dyn std::error::Error>,
> {
    use esp_idf_svc::ws::client::{EspWebSocketClient, EspWebSocketClientConfig};
    use std::sync::mpsc;

    let ws_config = EspWebSocketClientConfig {
        crt_bundle_attach: Some(esp_idf_sys::esp_crt_bundle_attach),
        disable_auto_reconnect: true,
        disable_pingpong_discon: false,
        ping_interval_sec: Duration::from_secs(alexa_command::WS_KEEPALIVE_SECS),
        pingpong_timeout_sec: Duration::from_secs(10),
        keep_alive_idle: Some(Duration::from_secs(alexa_command::WS_KEEPALIVE_SECS)),
        keep_alive_interval: Some(Duration::from_secs(alexa_command::WS_KEEPALIVE_SECS)),
        buffer_size: 1024,
        task_stack: 4096,
        network_timeout_ms: Duration::from_secs(5),
        reconnect_timeout_ms: Duration::from_secs(1),
        ..Default::default()
    };
    let (tx, rx) = mpsc::channel::<WsEvent>();
    *WS_EVENT_TX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);
    match EspWebSocketClient::new(url, &ws_config, Duration::from_secs(3), {
        move |event| {
            let guard = WS_EVENT_TX
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(tx) = guard.as_ref() else {
                return;
            };
            match event {
                Ok(event) => match &event.event_type {
                    esp_idf_svc::ws::client::WebSocketEventType::Connected => {
                        let _ = tx.send(WsEvent::Connected);
                    }
                    esp_idf_svc::ws::client::WebSocketEventType::Text(text) => {
                        let _ = tx.send(WsEvent::Message(text.as_bytes().to_vec()));
                    }
                    esp_idf_svc::ws::client::WebSocketEventType::Disconnected
                    | esp_idf_svc::ws::client::WebSocketEventType::Closed
                    | esp_idf_svc::ws::client::WebSocketEventType::Close(_) => {
                        let _ = tx.send(WsEvent::Disconnected);
                    }
                    _ => {}
                },
                Err(_) => {
                    let _ = tx.send(WsEvent::Disconnected);
                }
            }
        }
    }) {
        Ok(client) => Ok((client, rx)),
        Err(e) => {
            *WS_EVENT_TX
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            Err(e.into())
        }
    }
}

#[cfg(target_os = "espidf")]
fn destroy_client(client: esp_idf_svc::ws::client::EspWebSocketClient<'static>) {
    use esp_idf_svc::handle::RawHandle;
    *WS_EVENT_TX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    let handle = client.handle();
    std::mem::forget(client);
    unsafe {
        if esp_idf_sys::esp_websocket_client_destroy(handle) != esp_idf_sys::ESP_OK {
            println!("alexa ws destroy failed");
        }
    }
}

#[cfg(target_os = "espidf")]
fn handle_message(
    config: &AppConfig,
    settings: &RuntimeSettings,
    power_lock: &PowerLock,
    operation_lock: &OperationLock,
    wake_watch: &SharedWakeWatch,
    last: &mut Option<alexa_command::PendingCommand>,
    bytes: &[u8],
) {
    if bytes == alexa_command::WS_PONG_TEXT.as_bytes() {
        return;
    }
    let Some(pending) = alexa_command::parse_push_message(bytes) else {
        return;
    };
    if !alexa_command::should_execute(*last, pending) {
        return;
    }
    *last = Some(pending);
    execute(
        config,
        settings,
        power_lock,
        operation_lock,
        wake_watch,
        pending,
    );
}

#[cfg(target_os = "espidf")]
fn execute(
    config: &AppConfig,
    settings: &RuntimeSettings,
    power_lock: &PowerLock,
    operation_lock: &OperationLock,
    wake_watch: &SharedWakeWatch,
    pending: alexa_command::PendingCommand,
) {
    if operation_lock.is_locked() {
        println!("alexa: locked, skipping");
        return;
    }
    match pending.command {
        alexa_command::AlexaCommand::Wake => {
            let guard = lock_power(power_lock);
            match crate::net::send_wake_on_lan(&config.pc_mac_address, settings.wol_port()) {
                Ok(()) => {
                    println!("WOL sent");
                    drop(guard);
                    let online_now = crate::net::check_pc_online(
                        &settings.pc_status_addr(),
                        crate::net::STATUS_PROBE_TIMEOUT,
                    );
                    begin_wake_watch(wake_watch, online_now);
                }
                Err(e) => {
                    println!("WOL failed: {e}");
                }
            }
        }
        alexa_command::AlexaCommand::Shutdown => {
            run_bridge(
                power_lock,
                config,
                settings,
                bridge_client::PowerAction::Shutdown,
            );
        }
        alexa_command::AlexaCommand::Reboot => {
            run_bridge(
                power_lock,
                config,
                settings,
                bridge_client::PowerAction::Reboot,
            );
        }
    }
}

#[cfg(target_os = "espidf")]
fn run_bridge(
    power_lock: &PowerLock,
    config: &AppConfig,
    settings: &RuntimeSettings,
    action: bridge_client::PowerAction,
) {
    let _guard = lock_power(power_lock);
    let pc_ip_address = settings.pc_ip_address();
    match bridge_client::send_command(action, config, &pc_ip_address) {
        Ok(code) if bridge_client::is_accepted(code) => {
            println!("alexa bridge accepted: {}", action.slug());
        }
        Ok(code) => {
            println!("alexa bridge rejected: {} ({code})", action.slug());
        }
        Err(e) => {
            println!("alexa bridge failed: {e}");
        }
    }
}
