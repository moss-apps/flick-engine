//! Host-independent playback orchestration.
//!
//! This module owns the lifecycle that host adapters previously duplicated:
//! source validation and decoder preparation, output negotiation and DSD
//! carrier verification, gapless/crossfade queue planning, USB reconnect
//! guards, typed errors and diagnostics.

pub mod controller;
pub mod diagnostics;
pub mod error;
pub mod negotiation;
pub mod preparation;
pub mod queue;
pub mod usb_resume;

// Serialize output transitions that use the shared negotiation state. Source
// probes and waits for command acknowledgments run outside this lock.
static OUTPUT_TRANSITION: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

pub use controller::{PlaybackController, COMMAND_ACK_TIMEOUT};
pub use diagnostics::{FidelitySnapshot, FidelityStatus, PlaybackDiagnostics, SourceDiagnostics};
pub use error::PlaybackError;
pub use negotiation::{NegotiatedDsdPlayback, DEFAULT_ENGINE_SAMPLE_RATE};
pub use queue::{
    decide_queue_plan, plan_track_engine_config, queue_compatible_with_engine, raw_wire_mode,
    QueueOutcome, QueuePlanDecision, QueueSkipReason, TrackEnginePlan,
};
