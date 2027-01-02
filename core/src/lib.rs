//! Flick Engine playback core.
//!
//! The crate owns the Rust playback implementation and has no Flutter or host
//! application dependencies. Host adapters (Flutter/Rust Bridge, Android JNI)
//! translate their own APIs into the engine's public surface.

pub mod audio;
pub mod engine;
pub mod logging;
pub mod playback;
pub mod state;
pub mod uac2;

pub use engine::{EngineConfig, FlickEngine};

use std::sync::atomic::AtomicBool;

#[cfg(target_os = "android")]
pub static DEVELOPER_MODE: AtomicBool = AtomicBool::new(false);
#[cfg(not(target_os = "android"))]
pub static DEVELOPER_MODE: AtomicBool = AtomicBool::new(true);

/// Route diagnostic messages through the host-installed log sink.
#[macro_export]
macro_rules! dev_eprintln {
    ($($arg:tt)*) => {
        if $crate::DEVELOPER_MODE.load(std::sync::atomic::Ordering::Relaxed) {
            let __msg = format!($($arg)*);
            eprintln!("{}", __msg);
            log::info!("{}", __msg);
            $crate::logging::forward_to_sink(__msg);
        }
    };
}
