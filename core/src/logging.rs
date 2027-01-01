//! Host-programmable diagnostic log forwarding.
//!
//! The core never depends on a UI bridge or Android logger. A host registers
//! a sink and receives the same messages that are emitted through `log`.

use std::sync::{Mutex, OnceLock};

type LogSink = Box<dyn Fn(String) + Send + Sync>;

static LOG_SINK: OnceLock<Mutex<Option<LogSink>>> = OnceLock::new();

/// Install or replace the host log sink.
pub fn set_log_sink(sink: impl Fn(String) + Send + Sync + 'static) {
    let cell = LOG_SINK.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = cell.lock() {
        *guard = Some(Box::new(sink));
    }
}

pub(crate) fn forward_to_sink(message: String) {
    let Some(cell) = LOG_SINK.get() else {
        return;
    };
    let Ok(guard) = cell.try_lock() else {
        return;
    };
    if let Some(sink) = guard.as_ref() {
        sink(message);
    }
}
