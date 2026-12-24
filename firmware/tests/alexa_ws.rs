#![allow(
    non_camel_case_types,
    non_upper_case_globals,
    reason = "esp-idf-sys のバインディングと同じ名前でテストするため"
)]

extern crate self as esp_idf_sys;

#[path = "../src/alexa/ws.rs"]
mod ws;

use std::cell::Cell;
use std::ffi::{c_char, c_void};
use std::ptr;
use ws::{WsEvent, destroy_client, start_client};

type esp_event_base_t = *const c_char;
type esp_websocket_client_handle_t = *const esp_websocket_client_config_t;
type Callback = unsafe extern "C" fn(*mut c_void, esp_event_base_t, i32, *mut c_void);

#[derive(Default)]
struct esp_websocket_client_config_t {
    registration: i32,
    start: i32,
    callback: Cell<Option<Callback>>,
    destroyed: Cell<usize>,
}

struct esp_websocket_event_data_t {
    op_code: u8,
    data_ptr: *const c_char,
    data_len: i32,
}

const ESP_OK: i32 = 0;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_ANY: i32 = -1;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_ERROR: i32 = 0;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_CONNECTED: i32 = 1;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_DISCONNECTED: i32 = 2;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_DATA: i32 = 3;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_CLOSED: i32 = 4;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_BEFORE_CONNECT: i32 = 5;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_BEGIN: i32 = 6;
const esp_websocket_event_id_t_WEBSOCKET_EVENT_FINISH: i32 = 7;

struct EspError;

impl EspError {
    fn convert(code: i32) -> Result<(), std::io::Error> {
        if code == ESP_OK {
            Ok(())
        } else {
            Err(std::io::Error::other("ws"))
        }
    }
}

unsafe fn esp_websocket_client_init(
    config: *const esp_websocket_client_config_t,
) -> esp_websocket_client_handle_t {
    config
}

unsafe fn esp_websocket_register_events(
    client: esp_websocket_client_handle_t,
    _: i32,
    callback: Option<Callback>,
    _: *mut c_void,
) -> i32 {
    let client = unsafe { &*client };
    client.callback.set(callback);
    client.registration
}

unsafe fn esp_websocket_client_start(client: esp_websocket_client_handle_t) -> i32 {
    let client = unsafe { &*client };
    assert_eq!(client.registration, ESP_OK);
    client.start
}

unsafe fn esp_websocket_client_destroy(client: esp_websocket_client_handle_t) -> i32 {
    let client = unsafe { &*client };
    client.destroyed.set(client.destroyed.get() + 1);
    ESP_OK
}

#[test]
fn retries_after_registration_and_start_errors_and_receives_events_in_order() {
    let mut config = esp_websocket_client_config_t {
        registration: -1,
        ..Default::default()
    };
    assert!(start_client(&config).is_err());
    assert_eq!(config.destroyed.get(), 1);

    config.registration = ESP_OK;
    config.start = -1;
    assert!(start_client(&config).is_err());
    assert_eq!(config.destroyed.get(), 2);

    config.start = ESP_OK;
    let (handle, rx) = start_client(&config).unwrap();
    let callback = config.callback.get().unwrap();
    let emit = |id, data| unsafe { callback(ptr::null_mut(), ptr::null(), id, data) };
    for id in [
        esp_websocket_event_id_t_WEBSOCKET_EVENT_BEGIN,
        esp_websocket_event_id_t_WEBSOCKET_EVENT_BEFORE_CONNECT,
        esp_websocket_event_id_t_WEBSOCKET_EVENT_CONNECTED,
    ] {
        emit(id, ptr::null_mut());
    }
    assert!(matches!(rx.try_recv(), Ok(WsEvent::Connected)));

    let mut bytes = *b"hello";
    let mut frame = esp_websocket_event_data_t {
        op_code: 1,
        data_ptr: bytes.as_ptr().cast(),
        data_len: bytes.len() as i32,
    };
    let send_frame = |frame: &mut esp_websocket_event_data_t| {
        emit(
            esp_websocket_event_id_t_WEBSOCKET_EVENT_DATA,
            ptr::from_mut(frame).cast(),
        );
    };
    send_frame(&mut frame);
    bytes.fill(0xff);
    assert!(matches!(rx.try_recv(), Ok(WsEvent::Message(bytes)) if bytes == b"hello"));
    frame.data_ptr = bytes.as_ptr().cast();
    send_frame(&mut frame);
    assert!(matches!(rx.try_recv(), Ok(WsEvent::Disconnected)));

    frame.op_code = 8;
    send_frame(&mut frame);
    assert!(matches!(rx.try_recv(), Ok(WsEvent::Disconnected)));
    emit(
        esp_websocket_event_id_t_WEBSOCKET_EVENT_FINISH,
        ptr::null_mut(),
    );
    assert!(matches!(rx.try_recv(), Ok(WsEvent::Disconnected)));
    destroy_client(handle);
    assert_eq!(config.destroyed.get(), 3);
    assert!(matches!(
        rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Disconnected)
    ));
}
