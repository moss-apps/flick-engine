//! High-level playback orchestration.
//!
//! `PlaybackController` is the host-independent lifecycle API: prepare and
//! negotiate output, start or queue playback, control transport, and expose
//! typed diagnostics. It keeps the process-global engine manager for Phase 1B;
//! moving ownership into an explicit handle is a later phase.

use crate::audio::commands::{AudioEvent, PlaybackProgress, PlaybackState};
use crate::audio::crossfader::CrossfadeCurve;
use crate::audio::crossfeed::CrossfeedLevel;
use crate::audio::engine::{AudioEngineHandle, AudioOutputRuntimeState, MAX_VOLUME};
use crate::audio::equalizer::EqBandSpec;
use crate::audio::source::{PlaybackRange, SourceIdentity};
use crate::playback::diagnostics::PlaybackDiagnostics;
use crate::playback::error::PlaybackError;
use crate::playback::negotiation::{
    configure_pcm_output, negotiate_dsd_output, read_audio_engine, verify_dsd_output,
    with_audio_engine, with_track_context, PlaybackOutput,
};
use crate::playback::preparation::{validate_play_position, validate_playback_range, ProbedTrack};
use crate::playback::queue::{
    decide_queue_plan, plan_probed_track, QueueOutcome, QueuePlanDecision, QueueSkipReason,
};
use crate::playback::usb_resume::{has_usb_idle_resume, UsbPlayRequest};
use crate::playback::OUTPUT_TRANSITION;
use crate::state::{
    clear_dsd_context_if_generation, crossfade_pins_output_rate, dsd_context_generation,
    set_crossfade_pins_output_rate, set_pending_crossfade, set_pending_crossfade_curve,
    set_pending_crossfeed, set_pending_equalizer, set_pending_volume, ENGINE_MANAGER,
};
use crossbeam_channel::{Receiver, RecvTimeoutError};
use log::info as log_info;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// How long transport commands wait for the native output acknowledgment.
pub const COMMAND_ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// Wait for a native engine acknowledgment. A closed channel means the
/// engine cannot acknowledge the command; it is distinct from a timeout.
pub fn wait_for_native_completion(
    completion: Receiver<()>,
    action: &str,
) -> Result<(), PlaybackError> {
    wait_for_ack(completion, action, COMMAND_ACK_TIMEOUT)
}

fn wait_for_ack<T>(
    completion: Receiver<T>,
    action: &str,
    timeout: Duration,
) -> Result<T, PlaybackError> {
    completion
        .recv_timeout(timeout)
        .map_err(|error| match error {
            RecvTimeoutError::Timeout => PlaybackError::CommandTimeout(action.into()),
            RecvTimeoutError::Disconnected => {
                PlaybackError::OutputUnavailable(format!("{action}: acknowledgment channel closed"))
            }
        })
}

/// Wait for `PlayPrepared` to be accepted and return its source identity.
pub fn wait_for_play_start(
    (completion, source): (Receiver<()>, SourceIdentity),
) -> Result<SourceIdentity, PlaybackError> {
    wait_for_native_completion(completion, "Audio play")?;
    Ok(source)
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PlaybackController;

impl PlaybackController {
    pub fn new() -> Self {
        Self
    }

    pub fn is_initialized(&self) -> bool {
        ENGINE_MANAGER.is_rust_initialized()
    }

    /// Play a local file from an optional position relative to its range.
    pub fn play(
        &self,
        path: impl AsRef<Path>,
        start_secs: Option<f64>,
        end_secs: Option<f64>,
        position_secs: Option<f64>,
    ) -> Result<SourceIdentity, PlaybackError> {
        let position_secs = validate_play_position(position_secs)?;
        let range = validate_playback_range(start_secs, end_secs)?;
        Self::play_track(|| ProbedTrack::local(path.as_ref(), range, position_secs))
    }

    /// Play a remote HTTP PCM stream. DSD/WavPack are not supported over HTTP.
    pub fn play_from_http(
        &self,
        url: &str,
        headers: HashMap<String, String>,
        start_secs: Option<f64>,
        end_secs: Option<f64>,
        position_secs: Option<f64>,
    ) -> Result<SourceIdentity, PlaybackError> {
        let position_secs = validate_play_position(position_secs)?;
        let range = validate_playback_range(start_secs, end_secs)?;
        Self::play_track(|| ProbedTrack::http(url, headers, range, position_secs))
    }

    fn play_track<'a>(
        probe: impl FnOnce() -> Result<ProbedTrack<'a>, PlaybackError>,
    ) -> Result<SourceIdentity, PlaybackError> {
        let request = UsbPlayRequest::capture()?;
        let submitted = (|| {
            let track = probe()?;
            let _transition = OUTPUT_TRANSITION.lock();
            request.check_current()?;
            with_track_context(track.dsd(), || {
                let output = Self::configure_output(&track)?;
                let (source, decoder) =
                    track.spawn(output.mode, output.sample_rate, output.channels)?;
                request.start(|handle| {
                    output.check_prepared(handle, &source.info)?;
                    let completion = handle.play_prepared(source, decoder)?;
                    output.apply_dsd_metadata(handle);
                    Ok(completion)
                })
            })
        })();
        let completion =
            submitted.map_err(|error| request.check_current().err().unwrap_or(error))?;
        wait_for_play_start(completion)
    }

    /// Queue a local successor track for gapless playback.
    pub fn queue_next(
        &self,
        path: impl AsRef<Path>,
        start_secs: Option<f64>,
        end_secs: Option<f64>,
    ) -> Result<QueueOutcome, PlaybackError> {
        Self::queue_track(start_secs, end_secs, |range| {
            ProbedTrack::local(path.as_ref(), range, None)
        })
    }

    /// Queue a remote HTTP PCM stream for gapless playback.
    pub fn queue_next_from_http(
        &self,
        url: &str,
        headers: HashMap<String, String>,
        start_secs: Option<f64>,
        end_secs: Option<f64>,
    ) -> Result<QueueOutcome, PlaybackError> {
        Self::queue_track(start_secs, end_secs, |range| {
            ProbedTrack::http(url, headers, range, None)
        })
    }

    fn queue_track<'a>(
        start_secs: Option<f64>,
        end_secs: Option<f64>,
        probe: impl FnOnce(PlaybackRange) -> Result<ProbedTrack<'a>, PlaybackError>,
    ) -> Result<QueueOutcome, PlaybackError> {
        if ENGINE_MANAGER.is_repeat_one() {
            return Ok(QueueOutcome::Skipped(QueueSkipReason::RepeatOne));
        }
        let range = validate_playback_range(start_secs, end_secs)?;
        if !ENGINE_MANAGER.is_rust_initialized() && has_usb_idle_resume() {
            return Ok(QueueOutcome::Skipped(QueueSkipReason::UsbIdleResume));
        }
        let track = probe(range)?;
        let (completion, resampled_for_crossfade) = {
            let _transition = OUTPUT_TRANSITION.lock();
            if ENGINE_MANAGER.is_repeat_one() {
                return Ok(QueueOutcome::Skipped(QueueSkipReason::RepeatOne));
            }
            if let Some(output) = read_audio_engine(PlaybackOutput::snapshot) {
                let plan = plan_probed_track(&track)?;
                if output.runtime.direct_usb_active
                    && output.runtime.dsd_source_rate != plan.dsd_source_rate
                {
                    log_info!("[AUDIO] queue_next: renegotiation required at USB DSD boundary");
                    return Ok(QueueOutcome::Skipped(QueueSkipReason::UsbDsdChange));
                }
                let decision = decide_queue_plan(
                    output.sample_rate,
                    Some(output.mode),
                    &plan,
                    crossfade_pins_output_rate(),
                );
                if decision == QueuePlanDecision::Skip {
                    log_info!(
                        "[AUDIO] queue_next: successor needs {} Hz / {:?}, output is {} Hz / {:?}; deferring to renegotiation",
                        plan.sample_rate, plan.dsd_mode, output.sample_rate, output.mode
                    );
                    return Ok(QueueOutcome::Skipped(QueueSkipReason::Incompatible));
                }
                if let (Some((rate, channels)), Some(mode)) = (track.dsd(), plan.dsd_mode) {
                    if plan.is_raw && usize::from(channels) != output.channels {
                        return Ok(QueueOutcome::Skipped(QueueSkipReason::Incompatible));
                    }
                    verify_dsd_output(&output, mode, rate, false)
                        .map_err(PlaybackError::from_negotiation)?;
                }
                Self::submit_queue(
                    track,
                    &output,
                    false,
                    decision == QueuePlanDecision::PinResampleToEngineRate,
                )?
            } else {
                // Idle teardown can finish while a successor is being probed.
                if has_usb_idle_resume() {
                    return Ok(QueueOutcome::Skipped(QueueSkipReason::UsbIdleResume));
                }
                with_track_context(track.dsd(), || {
                    let output = Self::configure_output(&track)?;
                    Self::submit_queue(track, &output, true, false)
                })?
            }
        };
        if wait_for_ack(completion, "Queue next track", COMMAND_ACK_TIMEOUT)? {
            Ok(QueueOutcome::Queued {
                resampled_for_crossfade,
            })
        } else {
            Ok(QueueOutcome::Skipped(QueueSkipReason::RepeatOne))
        }
    }

    fn submit_queue(
        track: ProbedTrack<'_>,
        output: &PlaybackOutput,
        initialized_for_queue: bool,
        crossfade_pin: bool,
    ) -> Result<(Receiver<bool>, bool), PlaybackError> {
        let (source, decoder) = track.spawn(output.mode, output.sample_rate, output.channels)?;
        let resampled_for_crossfade = crossfade_pin && source.info.resampled;
        let completion = ENGINE_MANAGER
            .with_rust_handle_mut(|handle| {
                output.check_prepared(handle, &source.info)?;
                let completion = handle.queue_next_prepared_with_ack(source, decoder)?;
                if initialized_for_queue {
                    output.apply_dsd_metadata(handle);
                }
                Ok(completion)
            })
            .map_err(|error| PlaybackError::from_engine_message("queue next track", error))?;
        Ok((completion, resampled_for_crossfade))
    }

    fn configure_output(track: &ProbedTrack<'_>) -> Result<PlaybackOutput, PlaybackError> {
        match track.dsd() {
            Some((rate, channels)) => negotiate_dsd_output(rate, channels),
            None => configure_pcm_output(Some(track.sample_rate())),
        }
    }

    pub fn pause(&self) -> Result<(), PlaybackError> {
        let completion = with_audio_engine(|handle| handle.pause())?;
        wait_for_native_completion(completion, "Audio pause")
    }

    pub fn resume(&self) -> Result<(), PlaybackError> {
        let completion = with_audio_engine(|handle| handle.resume())?;
        wait_for_native_completion(completion, "Audio resume")
    }

    pub fn stop(&self) -> Result<(), PlaybackError> {
        let (generation, completion) = {
            let _transition = OUTPUT_TRANSITION.lock();
            (
                dsd_context_generation(),
                with_audio_engine(|handle| handle.stop())?,
            )
        };
        wait_for_native_completion(completion, "Audio stop")?;
        // Retire only the context this stop observed. A concurrent play may
        // have installed newer DSD metadata while the transport wound down.
        let _transition = OUTPUT_TRANSITION.lock();
        clear_dsd_context_if_generation(generation);
        Ok(())
    }

    pub fn seek(&self, position_secs: f64) -> Result<(), PlaybackError> {
        validate_play_position(Some(position_secs))?;
        with_audio_engine(|handle| handle.seek(position_secs))
    }

    pub fn skip_to_next(&self) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| handle.skip_to_next())
    }

    pub fn shutdown(&self) -> Result<(), PlaybackError> {
        let _transition = OUTPUT_TRANSITION.lock();
        let generation = dsd_context_generation();
        ENGINE_MANAGER
            .shutdown()
            .map_err(|error| PlaybackError::from_engine_message("audio shutdown", error))?;
        clear_dsd_context_if_generation(generation);
        Ok(())
    }

    // ---------------------------------------------------------------------
    // Settings
    // ---------------------------------------------------------------------

    fn update_output_setting(
        apply: impl FnOnce(&AudioEngineHandle) -> Result<(), String>,
        remember: impl FnOnce(),
    ) -> Result<(), PlaybackError> {
        ENGINE_MANAGER.with_optional_rust_handle(|handle| {
            let applied = handle.map(apply).transpose().map_err(|error| {
                PlaybackError::from_engine_message("update output setting", error)
            })?;
            remember();
            applied.ok_or(PlaybackError::EngineNotInitialized)
        })
    }

    pub fn set_volume(&self, volume: f32) -> Result<(), PlaybackError> {
        let clamped = volume.clamp(0.0, MAX_VOLUME);
        match Self::update_output_setting(
            |handle| handle.set_volume(clamped),
            || set_pending_volume(clamped),
        ) {
            Err(PlaybackError::EngineNotInitialized) => Ok(()),
            result => result,
        }
    }

    pub fn set_replaygain(&self, gain_db: f32) -> Result<(), PlaybackError> {
        let clamped = gain_db.clamp(-60.0, 30.0);
        with_audio_engine(|handle| handle.set_replaygain(clamped))
    }

    pub fn set_replaygain_default(&self, gain_db: f32) -> Result<(), PlaybackError> {
        let clamped = gain_db.clamp(-60.0, 30.0);
        with_audio_engine(|handle| handle.set_replaygain_default(clamped))
    }

    pub fn set_equalizer(
        &self,
        enabled: bool,
        preamp_db: f32,
        specs: Vec<EqBandSpec>,
    ) -> Result<(), PlaybackError> {
        let live_specs = specs.clone();
        Self::update_output_setting(
            |handle| handle.set_equalizer(enabled, preamp_db, live_specs),
            || set_pending_equalizer(enabled, preamp_db, specs),
        )
    }

    pub fn set_crossfeed(&self, level: u8) -> Result<(), PlaybackError> {
        Self::update_output_setting(
            |handle| handle.set_crossfeed(CrossfeedLevel::from_u8(level)),
            || set_pending_crossfeed(level),
        )
    }

    pub fn set_crossfade(&self, enabled: bool, duration_secs: f32) -> Result<(), PlaybackError> {
        // While crossfade is on, keep the output clock pinned to the rate of
        // the track that started playback so mismatched-rate successors can
        // still be queued and faded; explicit plays renegotiate natively.
        let _transition = OUTPUT_TRANSITION.lock();
        Self::update_output_setting(
            |handle| handle.set_crossfade(enabled, duration_secs),
            || {
                set_pending_crossfade(enabled, duration_secs);
                set_crossfade_pins_output_rate(enabled);
            },
        )
    }

    pub fn set_crossfade_curve(&self, curve: CrossfadeCurve) -> Result<(), PlaybackError> {
        Self::update_output_setting(
            |handle| handle.set_crossfade_curve(curve),
            || set_pending_crossfade_curve(curve),
        )
    }

    pub fn set_repeat_one(&self, enabled: bool) -> Result<(), PlaybackError> {
        ENGINE_MANAGER
            .set_repeat_one(enabled)
            .map_err(|error| PlaybackError::from_engine_message("set repeat one", error))
    }

    pub fn set_playback_speed(&self, speed: f32) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| handle.set_playback_speed(speed))
    }

    pub fn set_pitch_shift(&self, semitones: f32) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| handle.set_pitch_shift(semitones))
    }

    pub fn set_compressor(
        &self,
        enabled: bool,
        threshold_db: f32,
        ratio: f32,
        attack_ms: f32,
        release_ms: f32,
        makeup_gain_db: f32,
    ) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| {
            handle.set_compressor(
                enabled,
                threshold_db,
                ratio,
                attack_ms,
                release_ms,
                makeup_gain_db,
            )
        })
    }

    pub fn set_limiter(
        &self,
        enabled: bool,
        input_gain_db: f32,
        ceiling_db: f32,
        release_ms: f32,
    ) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| {
            handle.set_limiter(enabled, input_gain_db, ceiling_db, release_ms)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_fx(
        &self,
        enabled: bool,
        balance: f32,
        tempo: f32,
        damp: f32,
        filter_hz: f32,
        delay_ms: f32,
        size: f32,
        mix: f32,
        feedback: f32,
        width: f32,
    ) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| {
            handle.set_fx(
                enabled, balance, tempo, damp, filter_hz, delay_ms, size, mix, feedback, width,
            )
        })
    }

    pub fn set_convolver(&self, enabled: bool, mix: f32) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| handle.set_convolver(enabled, mix))
    }

    pub fn set_convolver_ir(&self, coeffs: Vec<Vec<f32>>) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| handle.set_convolver_ir(coeffs))
    }

    pub fn clear_convolver_ir(&self) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| handle.clear_convolver_ir())
    }

    pub fn load_ir(&self, path: impl AsRef<Path>) -> Result<(), PlaybackError> {
        let rate = with_audio_engine(|handle| Ok(handle.sample_rate()))?;
        let coeffs = crate::audio::ir_loader::load_ir(path.as_ref(), rate).map_err(|error| {
            PlaybackError::DecoderFailure(format!("Failed to load impulse response: {error}"))
        })?;
        with_audio_engine(|handle| handle.set_convolver_ir(coeffs))
    }

    pub fn set_pipeline_passthrough(&self, passthrough: bool) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| handle.set_pipeline_mode_passthrough(passthrough))
    }

    pub fn set_pipeline_volume_only(&self, volume_only: bool) -> Result<(), PlaybackError> {
        with_audio_engine(|handle| handle.set_pipeline_mode_volume_only(volume_only))
    }

    // ---------------------------------------------------------------------
    // Read-only queries
    // ---------------------------------------------------------------------

    pub fn state(&self) -> Option<PlaybackState> {
        read_audio_engine(|handle| handle.state())
    }

    pub fn state_label(&self) -> String {
        match self.state() {
            None => "uninitialized".to_string(),
            Some(PlaybackState::Idle) => "idle".to_string(),
            Some(PlaybackState::Playing) => "playing".to_string(),
            Some(PlaybackState::Paused) => "paused".to_string(),
            Some(PlaybackState::Buffering) => "buffering".to_string(),
            Some(PlaybackState::Crossfading) => "crossfading".to_string(),
            Some(PlaybackState::Stopped) => "stopped".to_string(),
        }
    }

    pub fn progress(&self) -> Option<PlaybackProgress> {
        read_audio_engine(|handle| handle.get_progress()).flatten()
    }

    pub fn poll_event(&self) -> Option<AudioEvent> {
        read_audio_engine(|handle| handle.try_recv_event()).flatten()
    }

    pub fn sample_rate(&self) -> Option<u32> {
        read_audio_engine(|handle| handle.sample_rate())
    }

    pub fn channels(&self) -> Option<usize> {
        read_audio_engine(|handle| handle.channels())
    }

    pub fn current_path(&self) -> Option<String> {
        read_audio_engine(|handle| handle.get_current_path())
            .flatten()
            .map(|path| path.to_string_lossy().to_string())
    }

    pub fn current_source(&self) -> Option<SourceIdentity> {
        read_audio_engine(|handle| handle.get_current_source()).flatten()
    }

    pub fn has_queued_next(&self) -> bool {
        !ENGINE_MANAGER.is_repeat_one()
            && read_audio_engine(|handle| handle.has_queued_next()).unwrap_or(false)
    }

    pub fn output_runtime(&self) -> Option<AudioOutputRuntimeState> {
        read_audio_engine(|handle| handle.output_runtime().clone())
    }

    pub fn diagnostics(&self) -> PlaybackDiagnostics {
        PlaybackDiagnostics::capture()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{clear_dsd_track_rate, set_dsd_source_channels, set_dsd_track_rate};

    #[test]
    fn uninitialized_controller_reports_uninitialized_state() {
        if ENGINE_MANAGER.is_rust_initialized() {
            return;
        }
        let controller = PlaybackController::new();
        assert_eq!(controller.state(), None);
        assert_eq!(controller.state_label(), "uninitialized");
        assert!(!controller.has_queued_next());
        assert!(!controller.is_initialized());
    }

    #[test]
    fn controller_rejects_invalid_positions_before_touching_engine() {
        let controller = PlaybackController::new();
        assert!(matches!(
            controller.play("does-not-exist.wav", None, None, Some(-1.0)),
            Err(PlaybackError::InvalidPosition(_))
        ));
        assert!(matches!(
            controller.seek(f64::NAN),
            Err(PlaybackError::InvalidPosition(_))
        ));
    }

    #[test]
    fn controller_validation_rejects_inverted_ranges() {
        let controller = PlaybackController::new();
        assert!(matches!(
            controller.play("track.wav", Some(5.0), Some(2.0), None),
            Err(PlaybackError::InvalidPosition(_))
        ));
    }

    #[test]
    fn diagnostics_fidelity_stays_not_measured() {
        let diagnostics = PlaybackController::new().diagnostics();
        assert_eq!(
            diagnostics.fidelity.status,
            crate::playback::diagnostics::FidelityStatus::NotMeasured
        );
    }

    #[test]
    fn dsd_stop_generation_check_is_preserved() {
        let _transition = OUTPUT_TRANSITION.lock();
        clear_dsd_track_rate();
        set_dsd_track_rate(176_400);
        set_dsd_source_channels(2);
        let observed = dsd_context_generation();
        // A newer play installs a new context while the old stop is pending.
        set_dsd_track_rate(352_800);
        set_dsd_source_channels(2);
        assert!(!clear_dsd_context_if_generation(observed));
        assert_eq!(crate::state::current_dsd_track_rate(), Some(352_800));
        let newer = dsd_context_generation();
        assert!(clear_dsd_context_if_generation(newer));
        assert_eq!(crate::state::current_dsd_track_rate(), None);
        assert_eq!(crate::state::current_dsd_source_channels(), None);
    }

    #[test]
    fn failed_output_preparation_does_not_retire_a_retained_dsd_context() {
        let _transition = OUTPUT_TRANSITION.lock();
        crate::state::stage_dsd_context(Some((2_822_400, 2))).commit();
        let before = dsd_context_generation();

        let change = crate::state::stage_dsd_context(Some((5_644_800, 4)));
        change.rollback(true);

        assert_eq!(dsd_context_generation(), before);
        assert_eq!(crate::state::current_dsd_track_rate(), Some(2_822_400));
        assert_eq!(crate::state::current_dsd_source_channels(), Some(2));
        assert!(clear_dsd_context_if_generation(before));
    }

    #[test]
    fn live_ack_sender_without_a_response_times_out() {
        let (_sender, completion) = crossbeam_channel::bounded::<()>(1);
        assert!(matches!(
            wait_for_ack(completion, "test command", Duration::ZERO),
            Err(PlaybackError::CommandTimeout(_))
        ));
    }
}
