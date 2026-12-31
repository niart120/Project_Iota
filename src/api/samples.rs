//! 掲載例。引数と応答の組み合わせは契約試験で検証する。
use serde_json::{Value, json};

pub(super) const INSTANCE: &str = "b16b6f51c9c14d45bfc960f463a61cc0";

pub(super) fn status_disconnected() -> Value {
    json!({
        "audio": {"status": "disconnected", "device": null, "error": null, "format": null},
        "input": {"capabilities": null, "status": "disconnected", "target": null, "error": null, "pending_commands": 0, "state": null},
        "instance_id": INSTANCE,
        "limits": {"history": 10000, "max_captures": 32, "max_commands": 1024, "max_pending_commands": 16384, "max_wait_us": 30000000},
        "mcp":{"default_max_width":640,"default_max_height":480},
        "recording_errors": {},
        // 掲載例は固定し、製品の版更新だけでは OpenAPI を変更しない。
        "version": "1.1.0",
        "os": "windows", "arch": "x86_64",
        "video": {"status": "disconnected", "device": null, "error": null, "format": null}
    })
}
pub(super) fn input_list_usb() -> Value {
    json!({"devices":[{"name":"USB Serial Port","pid":"6001","port":"COM3","vid":"0403"}],"mock_available":false})
}
pub(super) fn input_connect_request_custom_speed() -> Value {
    json!({"baud_rate":115200,"port":"COM4","protocol":"pokecon"})
}
pub(super) fn input_connect_mock() -> Value {
    json!({
        "capabilities": {"buttons": ["A", "B", "CAPTURE", "HOME", "L", "LS", "MINUS", "PLUS", "R", "RS", "SELECT", "START", "X", "Y", "ZL", "ZR"], "dpad": true, "sticks": ["left", "right"], "touch": {"height": 240, "width": 320}},
        "status": "connected",
        "target": {"device":"mock"},
        "error": null,
        "pending_commands": 0,
        "state": {"buttons": [], "dpad": "CENTER", "left": [0, 0], "right": [0, 0], "touch": []}
    })
}
pub(super) fn input_disconnect_released() -> Value {
    json!({"capabilities":null,"status":"disconnected","target":null,"error":null,"pending_commands":0,"state":null})
}
pub(super) fn input_cancel_cancelled() -> Value {
    json!({
        "instance_id": INSTANCE,
        "request_id": "b16b6f51c9c14d45bfc960f463a61cc0-r17",
        "start_us": 5000000,
        "reason": {"code": "cancel", "detail": "この要求の予約を取り消しました"},
        "sent": 1,
        "sent_us": [5000120],
        "status": "cancelled",
        "total": 2
    })
}
pub(super) fn input_poll_request_wait() -> Value {
    json!({"instance_id":INSTANCE,"request_id":"b16b6f51c9c14d45bfc960f463a61cc0-r17","wait_us":220000})
}
pub(super) fn input_poll_completed() -> Value {
    json!({
        "instance_id": INSTANCE,
        "request_id": "b16b6f51c9c14d45bfc960f463a61cc0-r17",
        "start_us": 5000000,
        "reason": null,
        "sent": 2,
        "sent_us": [5000120, 5080040],
        "status": "completed",
        "total": 2
    })
}
pub(super) fn input_poll_failed() -> Value {
    json!({
        "instance_id": INSTANCE,
        "request_id": "b16b6f51c9c14d45bfc960f463a61cc0-r17",
        "start_us": 5000000,
        "reason": {"code": "write_failed", "detail": "書き込みに失敗しました"},
        "sent": 1,
        "sent_us": [5000120],
        "status": "failed",
        "total": 2
    })
}
pub(super) fn input_poll_running() -> Value {
    json!({
        "instance_id": INSTANCE,
        "request_id": "b16b6f51c9c14d45bfc960f463a61cc0-r17",
        "start_us": 5000000,
        "reason": null,
        "sent": 1,
        "sent_us": [5000120],
        "status": "running",
        "total": 2
    })
}
pub(super) fn input_dispatch_request_timed_press() -> Value {
    json!({"instance_id":INSTANCE,"commands":[{"patch":{"press":["A"]},"hold_us":80000}]})
}
pub(super) fn input_dispatch_accepted() -> Value {
    json!({"instance_id":INSTANCE,"request_id":"b16b6f51c9c14d45bfc960f463a61cc0-r17","start_us":5000000})
}
pub(super) fn video_list_mock() -> Value {
    json!({"devices":[{"device":"mock","name":"mock"}],"warnings":[]})
}
pub(super) fn video_connect_mock() -> Value {
    json!({
        "status": "connected",
        "device": "mock",
        "error": null,
        "format": {"fps": 60, "generation": "b16b6f51c9c14d45bfc960f463a61cc0-g7", "height": 1080, "codec":"h264","bitrate_bps":16000000,"pixel_format": "bgr24", "width": 1920}
    })
}
pub(super) fn video_disconnect_released() -> Value {
    json!({"status":"disconnected","device":null,"error":null,"format":null})
}
pub(super) fn video_format_mock() -> Value {
    json!({"fps":60,"generation":"b16b6f51c9c14d45bfc960f463a61cc0-g7","height":1080,"codec":"h264","bitrate_bps":16000000,"pixel_format":"bgr24","width":1920})
}
pub(super) fn audio_connect_mock() -> Value {
    json!({
        "status": "connected",
        "device": "mock",
        "error": null,
        "format": {"channels": 2, "generation": "b16b6f51c9c14d45bfc960f463a61cc0-g8", "rate": 48000, "sample": "s16le"}
    })
}
pub(super) fn audio_format_mock() -> Value {
    json!({"channels":2,"generation":"b16b6f51c9c14d45bfc960f463a61cc0-g8","rate":48000,"sample":"s16le"})
}
pub(super) fn video_observe_request_after_input() -> Value {
    json!({"after_us":5080040,"format":"raw","max_width":640,"wait_us":100000})
}
