//! Structured runtime and fidelity diagnostics.
//!
//! Fidelity reporting is deliberately capped at `not_measured`: the engine can
//! report factual runtime configuration, but it does not perform a measured
//! fidelity comparison against a reference signal.

use crate::audio::commands::PlaybackState;
use crate::audio::source::AudioSource;
use crate::engine::FlickEngine;
use crate::playback::negotiation::read_audio_engine;
use crate::state::dsd_output_mode_label;
use serde::Serialize;

/// Fidelity claim level. Only `NotMeasured` is currently produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FidelityStatus {
    NotMeasured,
}

/// Fidelity snapshot. Never claims more than `not_measured`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FidelitySnapshot {
    pub status: FidelityStatus,
}

impl Default for FidelitySnapshot {
    fn default() -> Self {
        Self {
            status: FidelityStatus::NotMeasured,
        }
    }
}

/// Source facts that are safe to expose without HTTP headers or credentials.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SourceDiagnostics {
    pub path: String,
    pub file_type: String,
    pub playback_id: u64,
    pub range_start_secs: f64,
    pub range_end_secs: Option<f64>,
    pub original_sample_rate: u32,
    pub output_sample_rate: u32,
    pub channels: usize,
    pub source_channels: usize,
    pub bits_per_sample: Option<u32>,
    pub dsd_mode: Option<String>,
    pub resampled: bool,
    pub remixed: bool,
    pub duration_secs: f64,
    pub remote_http: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaybackDiagnostics {
    pub initialized: bool,
    pub state: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<usize>,
    pub requested_dsd_mode: String,
    pub output_strategy: Option<String>,
    pub requested_sample_rate: Option<u32>,
    pub actual_sample_rate: Option<u32>,
    pub resampler_active: bool,
    pub passthrough_allowed: bool,
    pub verification_reason: Option<String>,
    pub direct_usb_active: bool,
    pub direct_usb_verified: bool,
    pub dsd_source_rate: Option<u32>,
    pub dsd_effective_mode: Option<String>,
    pub dsd_wire_rate: Option<u32>,
    pub dsd_transport: Option<String>,
    pub dsd_requested_mode: Option<String>,
    pub dsd_fallback_reason: Option<String>,
    pub active_audio_api: Option<String>,
    pub current_source: Option<SourceDiagnostics>,
    pub fidelity: FidelitySnapshot,
}

fn source_diagnostics(source: &AudioSource) -> SourceDiagnostics {
    let info = &source.info;
    let identity = source.identity();
    let remote_http = info.http_origin.is_some();
    let file_type = if info.dsd_mode.is_some() {
        "dsd"
    } else if !remote_http
        && info
            .path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wv"))
    {
        "wavpack"
    } else {
        "standard"
    };
    SourceDiagnostics {
        path: identity.path,
        file_type: file_type.to_string(),
        playback_id: identity.playback_id,
        range_start_secs: identity.range.start_secs,
        range_end_secs: identity.range.end_secs,
        original_sample_rate: info.original_sample_rate,
        output_sample_rate: info.output_sample_rate,
        channels: info.channels,
        source_channels: info.source_channels,
        bits_per_sample: info.bits_per_sample,
        dsd_mode: info.dsd_mode.map(dsd_output_mode_label).map(str::to_string),
        resampled: info.resampled,
        remixed: info.remixed,
        duration_secs: info.duration_secs,
        remote_http,
    }
}

impl PlaybackDiagnostics {
    /// Capture the live engine configuration and the audible source's identity
    /// and metadata. The source fields are read together during track handoff.
    pub fn capture(engine: &FlickEngine) -> Self {
        let requested_dsd_mode =
            dsd_output_mode_label(engine.engine_state().current_dsd_output_mode()).to_string();
        let snapshot = read_audio_engine(engine, |handle| {
            let runtime = handle.output_runtime().clone();
            let state = match handle.state() {
                PlaybackState::Idle => "idle",
                PlaybackState::Playing => "playing",
                PlaybackState::Paused => "paused",
                PlaybackState::Buffering => "buffering",
                PlaybackState::Crossfading => "crossfading",
                PlaybackState::Stopped => "stopped",
            }
            .to_string();
            (
                state,
                handle.sample_rate(),
                handle.channels(),
                runtime,
                handle.with_active_source(source_diagnostics),
            )
        });

        let Some((state, sample_rate, channels, runtime, current_source)) = snapshot else {
            return Self {
                initialized: false,
                state: None,
                sample_rate: None,
                channels: None,
                requested_dsd_mode,
                output_strategy: None,
                requested_sample_rate: None,
                actual_sample_rate: None,
                resampler_active: false,
                passthrough_allowed: false,
                verification_reason: None,
                direct_usb_active: false,
                direct_usb_verified: false,
                dsd_source_rate: None,
                dsd_effective_mode: None,
                dsd_wire_rate: None,
                dsd_transport: None,
                dsd_requested_mode: None,
                dsd_fallback_reason: None,
                active_audio_api: None,
                current_source: None,
                fidelity: FidelitySnapshot::default(),
            };
        };

        Self {
            initialized: true,
            state: Some(state),
            sample_rate: Some(sample_rate),
            channels: Some(channels),
            requested_dsd_mode,
            output_strategy: Some(runtime.strategy),
            requested_sample_rate: Some(runtime.requested_sample_rate),
            actual_sample_rate: Some(runtime.actual_sample_rate),
            resampler_active: runtime.resampler_active,
            passthrough_allowed: runtime.passthrough_allowed,
            verification_reason: runtime.verification_reason,
            direct_usb_active: runtime.direct_usb_active,
            direct_usb_verified: runtime.direct_usb_verified,
            dsd_source_rate: runtime.dsd_source_rate,
            dsd_effective_mode: runtime.dsd_effective_mode,
            dsd_wire_rate: runtime.dsd_wire_rate,
            dsd_transport: runtime.dsd_transport,
            dsd_requested_mode: runtime.dsd_requested_mode,
            dsd_fallback_reason: runtime.dsd_fallback_reason,
            active_audio_api: runtime.active_audio_api,
            current_source,
            fidelity: FidelitySnapshot::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::source::{PlaybackRange, SourceInfo};
    use std::collections::HashMap;

    #[test]
    fn fidelity_never_claims_more_than_not_measured() {
        let snapshot = FidelitySnapshot::default();
        assert_eq!(snapshot.status, FidelityStatus::NotMeasured);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(json.contains("not_measured"));
    }

    #[test]
    fn remote_diagnostics_use_the_label_without_the_http_origin() {
        let (source, _) = AudioSource::new(SourceInfo {
            path: "track.wav".into(),
            range: PlaybackRange {
                start_secs: 1.0,
                end_secs: Some(2.0),
            },
            original_sample_rate: 44_100,
            output_sample_rate: 48_000,
            channels: 2,
            source_channels: 2,
            bits_per_sample: Some(16),
            dsd_mode: None,
            resampled: true,
            remixed: false,
            total_samples: 96_000,
            duration_secs: 1.0,
            http_origin: Some((
                "https://example.test/track.wav?token=query-secret".into(),
                HashMap::from([("Authorization".into(), "Bearer header-secret".into())]),
            )),
        });
        let diagnostics = source_diagnostics(&source);
        assert_eq!(diagnostics.path, "track.wav");
        assert_eq!(diagnostics.playback_id, source.identity().playback_id);
        assert_eq!(diagnostics.range_start_secs, 1.0);
        assert!(diagnostics.remote_http && diagnostics.resampled);
        let json = serde_json::to_string(&diagnostics).unwrap();
        assert!(!json.contains("secret"));
        assert!(!json.contains("https://"));
    }
}
