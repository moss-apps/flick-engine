//! Track engine planning and gapless queue compatibility.

use crate::audio::dsd_engine::dsd::DsdOutputMode;
use crate::audio::source::PlaybackRange;
use crate::engine::FlickEngine;
use crate::playback::error::PlaybackError;
use crate::playback::negotiation::{
    resolve_dsd_engine_sample_rate, resolve_track_playback_output_sample_rate,
    DEFAULT_ENGINE_SAMPLE_RATE,
};
use crate::playback::preparation::ProbedTrack;
use std::path::Path;

/// Output configuration a track needs if it is started with the full
/// negotiation path. Gapless queueing is only valid when the live engine
/// already matches this plan; otherwise the engine must be renegotiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackEnginePlan {
    /// Output rate the engine would run at for this track.
    pub sample_rate: u32,
    /// True when the track's samples must be pushed as raw DSD wire words
    /// (DoP carrier or native byte stream).
    pub is_raw: bool,
    /// Effective DSD delivery mode for DSD tracks; None for PCM.
    pub dsd_mode: Option<DsdOutputMode>,
    pub dsd_source_rate: Option<u32>,
}

/// Compute the engine configuration a track would require, mirroring the
/// negotiation `play` performs for the same file.
pub fn plan_track_engine_config(
    engine: &FlickEngine,
    path: &Path,
) -> Result<TrackEnginePlan, PlaybackError> {
    plan_probed_track(
        engine,
        &ProbedTrack::local(path, PlaybackRange::default(), None)?,
    )
}

pub(crate) fn plan_probed_track(
    engine: &FlickEngine,
    track: &ProbedTrack<'_>,
) -> Result<TrackEnginePlan, PlaybackError> {
    engine.ensure_active()?;
    if let Some((rate, channels)) = track.dsd() {
        let mode = engine
            .engine_state()
            .effective_dsd_output_mode_for_rate_and_channels(
                engine.engine_state().current_dsd_output_mode(),
                Some(rate),
                Some(channels),
            );
        let sample_rate = resolve_dsd_engine_sample_rate(engine, rate, channels, mode, false)?
            .unwrap_or(DEFAULT_ENGINE_SAMPLE_RATE);
        return Ok(TrackEnginePlan {
            sample_rate,
            is_raw: raw_wire_mode(Some(mode)).is_some(),
            dsd_mode: Some(mode),
            dsd_source_rate: Some(rate.sample_rate()),
        });
    }
    let sample_rate =
        resolve_track_playback_output_sample_rate(engine, Some(track.sample_rate()), false)?
            .unwrap_or(DEFAULT_ENGINE_SAMPLE_RATE);
    Ok(TrackEnginePlan {
        sample_rate,
        is_raw: false,
        dsd_mode: None,
        dsd_source_rate: None,
    })
}

/// Raw wire mode (native DSD or DoP), or None for PCM, including decimated DSD.
/// The exact encoding matters: DSD1024 DoP and DSD2048 native U32 can share the
/// same numeric clock, but the engine pipeline cannot switch between them.
pub fn raw_wire_mode(mode: Option<DsdOutputMode>) -> Option<DsdOutputMode> {
    mode.filter(|mode| matches!(mode, DsdOutputMode::Dop | DsdOutputMode::Native))
}

/// True when a track can ride the live engine's fixed clock and pipeline
/// state without renegotiation. Raw DSD↔PCM, native-vs-DoP, and rate-changing
/// boundaries are incompatible. Decimated DSD carries PCM and can share a
/// matching PCM clock, subject to the direct USB session's constraints.
pub fn queue_compatible_with_engine(
    engine_sample_rate: u32,
    engine_dsd_mode: Option<DsdOutputMode>,
    plan: &TrackEnginePlan,
) -> bool {
    engine_sample_rate == plan.sample_rate
        && raw_wire_mode(engine_dsd_mode) == raw_wire_mode(plan.dsd_mode)
}

/// What to do with a successor track against the live engine's fixed config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueuePlanDecision {
    /// Same clock and pipeline: queue as-is for gapless/crossfade.
    Compatible,
    /// Crossfade pins the output clock: decode the successor at the engine
    /// rate so the boundary can still crossfade.
    PinResampleToEngineRate,
    /// Let the track-ended fallback renegotiate the output.
    Skip,
}

/// Decide how to queue a successor against the live engine.
pub fn decide_queue_plan(
    engine_sample_rate: u32,
    engine_dsd_mode: Option<DsdOutputMode>,
    plan: &TrackEnginePlan,
    crossfade_pins_output_rate: bool,
) -> QueuePlanDecision {
    if queue_compatible_with_engine(engine_sample_rate, engine_dsd_mode, plan) {
        return QueuePlanDecision::Compatible;
    }
    let engine_is_raw = raw_wire_mode(engine_dsd_mode).is_some();
    if crossfade_pins_output_rate && !engine_is_raw && !plan.is_raw && plan.dsd_mode.is_none() {
        return QueuePlanDecision::PinResampleToEngineRate;
    }
    QueuePlanDecision::Skip
}

/// Why a successor was not installed in the live engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueSkipReason {
    RepeatOne,
    UsbIdleResume,
    UsbDsdChange,
    Incompatible,
}

/// Result of a queue request. Installation is acknowledged; the decoder
/// reports buffer readiness separately with `AudioEvent::NextTrackReady`.
/// A skip lets the caller decide how to handle the track boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueOutcome {
    Queued { resampled_for_crossfade: bool },
    Skipped(QueueSkipReason),
}

impl QueueOutcome {
    pub fn is_queued(self) -> bool {
        matches!(self, Self::Queued { .. })
    }

    pub fn is_skipped(self) -> bool {
        matches!(self, Self::Skipped(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsd_engine::dsd::DsdRate;

    #[test]
    fn queue_compat_rejects_pcm_track_on_dsd_engine() {
        let flac_plan = TrackEnginePlan {
            sample_rate: 44_100,
            is_raw: false,
            dsd_mode: None,
            dsd_source_rate: None,
        };
        assert!(!queue_compatible_with_engine(
            176_400,
            Some(DsdOutputMode::Dop),
            &flac_plan
        ));
        assert!(!queue_compatible_with_engine(
            2_822_400,
            Some(DsdOutputMode::Native),
            &flac_plan
        ));
    }

    #[test]
    fn queue_compat_rejects_dsd_track_on_pcm_engine() {
        let dsd_plan = TrackEnginePlan {
            sample_rate: 2_822_400,
            is_raw: true,
            dsd_mode: Some(DsdOutputMode::Native),
            dsd_source_rate: Some(DsdRate::Dsd64.sample_rate()),
        };
        assert!(!queue_compatible_with_engine(44_100, None, &dsd_plan));
        assert!(!queue_compatible_with_engine(176_400, None, &dsd_plan));
    }

    #[test]
    fn queue_compat_accepts_matching_configs() {
        let pcm = TrackEnginePlan {
            sample_rate: 44_100,
            is_raw: false,
            dsd_mode: None,
            dsd_source_rate: None,
        };
        assert!(queue_compatible_with_engine(44_100, None, &pcm));

        let dop = TrackEnginePlan {
            sample_rate: 176_400,
            is_raw: true,
            dsd_mode: Some(DsdOutputMode::Dop),
            dsd_source_rate: Some(DsdRate::Dsd64.sample_rate()),
        };
        assert!(queue_compatible_with_engine(
            176_400,
            Some(DsdOutputMode::Dop),
            &dop
        ));
    }

    #[test]
    fn queue_compat_distinguishes_native_and_dop_at_the_same_clock() {
        let dsd1024_dop = TrackEnginePlan {
            sample_rate: 2_822_400,
            is_raw: true,
            dsd_mode: Some(DsdOutputMode::Dop),
            dsd_source_rate: Some(DsdRate::Dsd1024.sample_rate()),
        };
        assert!(queue_compatible_with_engine(
            2_822_400,
            Some(DsdOutputMode::Dop),
            &dsd1024_dop
        ));
        assert!(
            !queue_compatible_with_engine(2_822_400, Some(DsdOutputMode::Native), &dsd1024_dop),
            "native-vs-DoP must rebuild even at the same numeric clock"
        );
    }

    #[test]
    fn queue_compat_allows_decimated_dsd_and_pcm_at_same_clock() {
        let pcm_176 = TrackEnginePlan {
            sample_rate: 176_400,
            is_raw: false,
            dsd_mode: None,
            dsd_source_rate: None,
        };
        let dsd_pcm = TrackEnginePlan {
            sample_rate: 176_400,
            is_raw: false,
            dsd_mode: Some(DsdOutputMode::PcmDecimation),
            dsd_source_rate: Some(DsdRate::Dsd64.sample_rate()),
        };
        assert!(queue_compatible_with_engine(
            176_400,
            Some(DsdOutputMode::PcmDecimation),
            &pcm_176
        ));
        assert!(queue_compatible_with_engine(
            176_400,
            Some(DsdOutputMode::PcmDecimation),
            &dsd_pcm
        ));
        assert!(
            !queue_compatible_with_engine(176_400, Some(DsdOutputMode::Native), &dsd_pcm),
            "raw DSD payload must not be reused for PCM decimation"
        );
        assert!(
            !queue_compatible_with_engine(176_400, Some(DsdOutputMode::Dop), &pcm_176),
            "raw DoP payload must not be reused for ordinary PCM"
        );
    }

    #[test]
    fn queue_compat_rejects_rate_change_and_raw_flip() {
        let pcm_96 = TrackEnginePlan {
            sample_rate: 96_000,
            is_raw: false,
            dsd_mode: None,
            dsd_source_rate: None,
        };
        assert!(
            !queue_compatible_with_engine(44_100, None, &pcm_96),
            "rate change must skip"
        );

        let dop = TrackEnginePlan {
            sample_rate: 44_100,
            is_raw: true,
            dsd_mode: Some(DsdOutputMode::Dop),
            dsd_source_rate: Some(DsdRate::Dsd64.sample_rate()),
        };
        assert!(
            !queue_compatible_with_engine(44_100, None, &dop),
            "raw flip must skip"
        );
    }

    #[test]
    fn decide_queue_plan_pins_pcm_rate_change_when_crossfading() {
        let pcm_96 = TrackEnginePlan {
            sample_rate: 96_000,
            is_raw: false,
            dsd_mode: None,
            dsd_source_rate: None,
        };
        assert_eq!(
            decide_queue_plan(44_100, None, &pcm_96, true),
            QueuePlanDecision::PinResampleToEngineRate,
            "crossfade must be able to queue a rate-changing PCM successor"
        );

        let pcm_44 = TrackEnginePlan {
            sample_rate: 44_100,
            is_raw: false,
            dsd_mode: None,
            dsd_source_rate: None,
        };
        assert_eq!(
            decide_queue_plan(44_100, None, &pcm_44, true),
            QueuePlanDecision::Compatible
        );
        assert_eq!(
            decide_queue_plan(44_100, None, &pcm_96, false),
            QueuePlanDecision::Skip,
            "without the pin a rate change must still renegotiate"
        );
    }

    #[test]
    fn decide_queue_plan_never_pins_dsd_or_raw_engines() {
        let dsd_plan = TrackEnginePlan {
            sample_rate: 176_400,
            is_raw: true,
            dsd_mode: Some(DsdOutputMode::Dop),
            dsd_source_rate: Some(DsdRate::Dsd64.sample_rate()),
        };
        assert_eq!(
            decide_queue_plan(44_100, None, &dsd_plan, true),
            QueuePlanDecision::Skip,
            "DSD boundaries hard-cut instead of pinning"
        );

        let dsd_pcm = TrackEnginePlan {
            sample_rate: 44_100,
            is_raw: false,
            dsd_mode: Some(DsdOutputMode::PcmDecimation),
            dsd_source_rate: Some(DsdRate::Dsd64.sample_rate()),
        };
        assert_eq!(
            decide_queue_plan(96_000, None, &dsd_pcm, true),
            QueuePlanDecision::Skip
        );

        let pcm = TrackEnginePlan {
            sample_rate: 44_100,
            is_raw: false,
            dsd_mode: None,
            dsd_source_rate: None,
        };
        assert_eq!(
            decide_queue_plan(176_400, Some(DsdOutputMode::Native), &pcm, true),
            QueuePlanDecision::Skip,
            "a raw engine cannot take a PCM pin"
        );
    }

    fn write_test_wav(path: &Path, sample_rate: u32, channels: u16, frames: u32) {
        let bits: u16 = 16;
        let block_align = channels * bits / 8;
        let data_len = frames * u32::from(block_align);
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&channels.to_le_bytes());
        wav.extend_from_slice(&sample_rate.to_le_bytes());
        wav.extend_from_slice(&(sample_rate * u32::from(block_align)).to_le_bytes());
        wav.extend_from_slice(&block_align.to_le_bytes());
        wav.extend_from_slice(&bits.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.resize(wav.len() + data_len as usize, 0);
        std::fs::write(path, &wav).expect("write wav");
    }

    #[test]
    fn plan_pcm_file_targets_file_rate_without_raw() {
        let dir = std::env::temp_dir().join(format!("flick_plan_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("tone.wav");
        write_test_wav(&path, 44_100, 2, 64);

        let engine = FlickEngine::new();
        let plan = plan_track_engine_config(&engine, &path).expect("plan");
        assert!(!plan.is_raw);
        assert_eq!(plan.dsd_mode, None);
        #[cfg(not(target_os = "android"))]
        assert_eq!(plan.sample_rate, 44_100);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
