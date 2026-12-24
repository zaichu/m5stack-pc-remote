use esp_idf_sys as sys;
use std::sync::{Mutex, mpsc};

pub(super) enum WsEvent {
    Connected,
    Message(Vec<u8>),
    Disconnected,
}

static WS_EVENT_TX: Mutex<Option<mpsc::Sender<WsEvent>>> = Mutex::new(None);

pub(super) fn start_client(
    config: &sys::esp_websocket_client_config_t,
) -> Result<(sys::esp_websocket_client_handle_t, mpsc::Receiver<WsEvent>), Box<dyn std::error::Error>>
{
    let handle = unsafe { sys::esp_websocket_client_init(config) };
    if handle.is_null() {
        return Err("alexa ws init failed".into());
    }
    let (tx, rx) = mpsc::channel();
    *WS_EVENT_TX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(tx);

    // esp-idf-svc 0.51 は開始失敗時にも Drop で未起動の接続を close して panic する。
    let result = sys::EspError::convert(unsafe {
        sys::esp_websocket_register_events(
            handle,
            sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_ANY,
            Some(on_ws_event),
            std::ptr::null_mut(),
        )
    })
    .and_then(|()| sys::EspError::convert(unsafe { sys::esp_websocket_client_start(handle) }));
    if let Err(e) = result {
        destroy_client(handle);
        return Err(e.into());
    }
    Ok((handle, rx))
}

unsafe extern "C" fn on_ws_event(
    _: *mut std::ffi::c_void,
    _: sys::esp_event_base_t,
    id: i32,
    data: *mut std::ffi::c_void,
) {
    let event = match id {
        sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_BEGIN
        | sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_BEFORE_CONNECT => return,
        sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_CONNECTED => WsEvent::Connected,
        sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_DISCONNECTED
        | sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_CLOSED
        | sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_ERROR
        | sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_FINISH => WsEvent::Disconnected,
        sys::esp_websocket_event_id_t_WEBSOCKET_EVENT_DATA => {
            let Some(frame) = (unsafe { data.cast::<sys::esp_websocket_event_data_t>().as_ref() })
            else {
                return;
            };
            match frame.op_code {
                1 if frame.data_len > 0 && !frame.data_ptr.is_null() => {
                    // 受信バッファはコールバックから戻ると再利用される。
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            frame.data_ptr.cast::<u8>(),
                            frame.data_len as usize,
                        )
                    };
                    if std::str::from_utf8(bytes).is_ok() {
                        WsEvent::Message(bytes.to_vec())
                    } else {
                        WsEvent::Disconnected
                    }
                }
                1 if frame.data_len == 0 => WsEvent::Message(Vec::new()),
                2 | 9 | 10 => return,
                _ => WsEvent::Disconnected,
            }
        }
        _ => return,
    };
    let guard = WS_EVENT_TX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(tx) = guard.as_ref() {
        let _ = tx.send(event);
    }
}

pub(super) fn destroy_client(handle: sys::esp_websocket_client_handle_t) {
    *WS_EVENT_TX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    if unsafe { sys::esp_websocket_client_destroy(handle) } != sys::ESP_OK {
        println!("alexa ws destroy failed");
    }
}
