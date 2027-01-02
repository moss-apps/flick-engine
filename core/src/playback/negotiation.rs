//! Output negotiation and DSD carrier verification.
//!
//! The control flow intentionally mirrors the proven host adapter ordering:
//! resolve the wire format, create/reuse the engine with explicit exclusions,
//! then verify the actual payload mode and clock before accepting playback.

use crate::audio::decoder_handle::detect_file_type;
use crate::audio::dsd_engine::dsd::{resolve_dsd_pcm_sample_rate, DsdOutputMode, DsdRate};
use crate::audio::engine::{AudioEngineHandle, AudioOutputRuntimeState};
use crate::audio::source::SourceInfo;
use crate::audio::strategy::OutputStrategy;
use crate::engine::FlickEngine;
use crate::playback::error::PlaybackError;
use crate::state::DopFallback;
use log::info as log_info;
use std::path::Path;
use std::sync::{atomic::AtomicBool, Arc};

pub const DEFAULT_ENGINE_SAMPLE_RATE: u32 = 48_000;

struct DsdDelivery {
    source_rate: u32,
    requested: DsdOutputMode,
    dop_fallback: Option<DopFallback>,
}

pub(crate) struct PlaybackOutput {
    instance: Arc<AtomicBool>,
    pub(crate) sample_rate: u32,
    pub(crate) channels: usize,
    pub(crate) mode: DsdOutputMode,
    pub(crate) runtime: AudioOutputRuntimeState,
    delivery: Option<DsdDelivery>,
    requested_pcm_rate: Option<u32>,
}

impl PlaybackOutput {
    pub(crate) fn snapshot(handle: &AudioEngineHandle) -> Self {
        Self {
            instance: handle.instance_token(),
            sample_rate: handle.sample_rate(),
            channels: handle.channels(),
            mode: handle.dsd_output_mode(),
            runtime: handle.output_runtime().clone(),
            delivery: None,
            requested_pcm_rate: None,
        }
    }

    fn check_instance(&self, handle: &AudioEngineHandle) -> Result<(), String> {
        if !handle.matches_instance(&self.instance) {
            return Err("Output unavailable: audio output changed during preparation".into());
        }
        Ok(())
    }

    pub(crate) fn check_prepared(
        &self,
        handle: &AudioEngineHandle,
        info: &SourceInfo,
    ) -> Result<(), String> {
        self.check_instance(handle)?;
        let mode = match info.dsd_mode {
            Some(DsdOutputMode::Native) => DsdOutputMode::Native,
            Some(DsdOutputMode::Dop) => DsdOutputMode::Dop,
            _ => DsdOutputMode::PcmDecimation,
        };
        // The native decoder publishes bytes. On USB, the verified clock
        // counts subslots, each of which can carry more than one byte.
        if mode != self.mode
            || info.channels != self.channels
            || (mode != DsdOutputMode::Native && info.output_sample_rate != self.sample_rate)
        {
            return Err("Prepared decoder does not match the negotiated output format".into());
        }
        Ok(())
    }

    pub(crate) fn apply_track_metadata(&self, handle: &mut AudioEngineHandle) {
        if let Some(rate) = self.requested_pcm_rate {
            handle.report_pcm_requested_rate(rate);
        }
        match &self.delivery {
            Some(dsd) => {
                handle.set_dsd_runtime_context(
                    Some(dsd.source_rate),
                    Some(dsd.requested),
                    dsd.dop_fallback,
                );
            }
            None => handle.set_dsd_runtime_context(None, None, None),
        }
    }
}

pub(crate) fn read_audio_engine<T>(
    engine: &FlickEngine,
    f: impl FnOnce(&AudioEngineHandle) -> T,
) -> Option<T> {
    engine.manager().with_optional_rust_handle(|handle| {
        engine.ensure_active().ok()?;
        handle.map(f)
    })
}

pub(crate) fn with_audio_engine<T>(
    engine: &FlickEngine,
    f: impl FnOnce(&AudioEngineHandle) -> Result<T, String>,
) -> Result<T, PlaybackError> {
    engine.manager().with_optional_rust_handle(|handle| {
        engine.ensure_active()?;
        f(handle.ok_or(PlaybackError::EngineNotInitialized)?)
            .map_err(|error| PlaybackError::from_engine_message("audio engine", error))
    })
}

/// Ensure a PCM/no-DSD engine is initialized at the preferred rate.
pub fn ensure_audio_engine(
    engine: &FlickEngine,
    preferred_sample_rate: Option<u32>,
) -> Result<(), PlaybackError> {
    let _transition = engine.lock_transition()?;
    engine.claim_output()?;
    let preferred_sample_rate = preferred_sample_rate.or(engine.config().preferred_sample_rate);
    engine
        .manager()
        .ensure_rust_engine(preferred_sample_rate, vec![], None)
        .map_err(|error| PlaybackError::from_engine_message("audio engine initialization", error))
}

pub fn ensure_dsd_audio_engine(
    engine: &FlickEngine,
    preferred_sample_rate: Option<u32>,
    excluded: Vec<OutputStrategy>,
    dsd_mode: DsdOutputMode,
) -> Result<(), PlaybackError> {
    let _transition = engine.lock_transition()?;
    engine.claim_output()?;
    engine
        .manager()
        .ensure_rust_engine(preferred_sample_rate, excluded, Some(dsd_mode))
        .map_err(PlaybackError::from_negotiation)
}

pub(crate) fn configure_pcm_output(
    engine: &FlickEngine,
    source_rate: Option<u32>,
) -> Result<PlaybackOutput, PlaybackError> {
    engine.claim_output()?;
    let requested = pcm_track_requested_rate(engine, source_rate);
    let preferred = resolve_track_playback_output_sample_rate_raw(engine, requested, true)
        .map_err(PlaybackError::from_negotiation)?;
    engine
        .manager()
        .ensure_rust_engine_and_read(preferred, vec![], None, |handle| {
            let mut output = PlaybackOutput::snapshot(handle);
            output.requested_pcm_rate = requested.or(preferred);
            output
        })
        .map_err(PlaybackError::from_negotiation)
}

/// Clear the runtime portion of a retired DSD context while holding the
/// engine's transition lock.
pub(crate) fn clear_dsd_runtime(engine: &FlickEngine) {
    let _ = engine.manager().with_rust_handle_mut(|handle| {
        handle.set_dsd_runtime_context(None, None, None);
        Ok(())
    });
}

/// Stage the config read by output creation. If preparation or submission
/// fails on a reused engine, its active track retains its previous context.
/// The caller holds the transition lock through negotiation and submission.
pub(crate) fn with_track_context<T>(
    engine: &FlickEngine,
    dsd: Option<(DsdRate, u16)>,
    prepare_and_submit: impl FnOnce() -> Result<T, PlaybackError>,
) -> Result<T, PlaybackError> {
    let previous = read_audio_engine(engine, AudioEngineHandle::instance_token);
    let change = engine
        .engine_state()
        .stage_dsd_context(dsd.map(|(rate, channels)| (rate.sample_rate(), channels)));
    let result = prepare_and_submit();
    if result.is_ok() {
        change.commit();
    } else {
        let retained = previous.is_some_and(|previous| {
            read_audio_engine(engine, |handle| handle.matches_instance(&previous)).unwrap_or(false)
        });
        if change.rollback(retained) {
            clear_dsd_runtime(engine);
        }
    }
    result
}

fn resolve_pcm_output_sample_rate_raw(
    engine: &FlickEngine,
    preferred_sample_rate: Option<u32>,
    negotiate_wire: bool,
) -> Result<Option<u32>, String> {
    #[cfg(all(feature = "uac2", target_os = "android"))]
    {
        use crate::uac2::DirectUsbFormatRequest::Pcm;
        let idle_ticket = engine.engine_state().armed_usb_idle_resume();
        return if negotiate_wire {
            crate::uac2::negotiate_android_direct_output_sample_rate(
                Pcm,
                preferred_sample_rate,
                idle_ticket,
            )
        } else {
            Ok(crate::uac2::preview_android_direct_output_sample_rate(
                Pcm,
                preferred_sample_rate,
            ))
        };
    }

    #[cfg(not(all(feature = "uac2", target_os = "android")))]
    {
        let _ = (engine, negotiate_wire);
        Ok(preferred_sample_rate)
    }
}

pub fn resolve_pcm_output_sample_rate(
    engine: &FlickEngine,
    preferred_sample_rate: Option<u32>,
    negotiate_wire: bool,
) -> Result<Option<u32>, PlaybackError> {
    let _transition = lock_wire_negotiation(engine, negotiate_wire)?;
    resolve_pcm_output_sample_rate_raw(engine, preferred_sample_rate, negotiate_wire)
        .map_err(PlaybackError::from_negotiation)
}

fn lock_wire_negotiation(
    engine: &FlickEngine,
    negotiate_wire: bool,
) -> Result<Option<parking_lot::MutexGuard<'_, ()>>, PlaybackError> {
    if negotiate_wire {
        let guard = engine.lock_transition()?;
        engine.claim_output()?;
        Ok(Some(guard))
    } else {
        engine.ensure_active()?;
        Ok(None)
    }
}

fn pcm_track_requested_rate(engine: &FlickEngine, source_rate: Option<u32>) -> Option<u32> {
    // Lying container headers (1 Hz ALAC stsd) must not become output configs.
    engine
        .config()
        .preferred_sample_rate
        .or_else(|| source_rate.filter(|rate| crate::audio::decoder::plausible_sample_rate(*rate)))
}

fn resolve_track_playback_output_sample_rate_raw(
    engine: &FlickEngine,
    preferred_sample_rate: Option<u32>,
    negotiate_wire: bool,
) -> Result<Option<u32>, String> {
    #[cfg(target_os = "android")]
    {
        let route_type = engine.manager().capability_route_type();
        #[cfg(feature = "uac2")]
        let usb_direct_active = crate::uac2::android_direct_usb_enabled();
        #[cfg(not(feature = "uac2"))]
        let usb_direct_active = false;
        let should_preserve_existing_rate = !engine.manager().is_high_res_mode_enabled()
            && !engine.manager().get_dap_bit_perfect_enabled()
            && matches!(route_type.as_str(), "unknown" | "internal" | "wired")
            && crate::audio::device::current_device_profile()
                .is_some_and(|profile| profile.is_dap())
            && !usb_direct_active;
        if let Some(existing_rate) = should_preserve_existing_rate
            .then(|| read_audio_engine(engine, |handle| handle.sample_rate()))
            .flatten()
            .filter(|rate| crate::audio::decoder::plausible_sample_rate(*rate))
        {
            return Ok(Some(existing_rate));
        }
    }

    resolve_pcm_output_sample_rate_raw(engine, preferred_sample_rate, negotiate_wire)
}

pub fn resolve_track_playback_output_sample_rate(
    engine: &FlickEngine,
    source_rate: Option<u32>,
    negotiate_wire: bool,
) -> Result<Option<u32>, PlaybackError> {
    let _transition = lock_wire_negotiation(engine, negotiate_wire)?;
    resolve_track_playback_output_sample_rate_raw(
        engine,
        pcm_track_requested_rate(engine, source_rate),
        negotiate_wire,
    )
    .map_err(PlaybackError::from_negotiation)
}

/// Resolve the wire format for an incoming DSD track. Raw DSD owns its
/// carrier clock; only decimated PCM can use the selected PCM output format.
fn resolve_dsd_engine_sample_rate_raw(
    engine: &FlickEngine,
    dsd_rate: DsdRate,
    source_channels: u16,
    effective_mode: DsdOutputMode,
    negotiate_wire: bool,
) -> Result<Option<u32>, String> {
    let native = effective_mode == DsdOutputMode::Native;
    if native || effective_mode == DsdOutputMode::Dop {
        let rate = if native {
            dsd_rate.byte_rate()
        } else {
            dsd_rate.dop_carrier_rate()
        };
        #[cfg(all(feature = "uac2", target_os = "android"))]
        if crate::uac2::android_direct_usb_enabled() {
            use crate::uac2::{
                AndroidDirectUsbPlaybackFormat, DirectUsbFormatRequest, DsdTransportMode,
            };
            let debug = crate::uac2::android_direct_debug_state();
            if debug.registered {
                let mut format = AndroidDirectUsbPlaybackFormat {
                    sample_rate: rate,
                    bit_depth: dsd_rate.dop_bits_per_frame(),
                    channels: source_channels,
                    is_dop: !native,
                    dsd_transport: DsdTransportMode::DoP,
                    dsd_bit_rate: 0,
                };
                if native {
                    format.bit_depth = 1;
                    format.dsd_transport = DsdTransportMode::Native;
                    format.dsd_bit_rate = dsd_rate.sample_rate();
                    if !negotiate_wire && debug.transport_format.as_deref() == Some("DSD") {
                        // Queueing must fit the currently open alternate.
                        if let Some(size @ (1 | 2 | 4)) = debug.transport_subslot_size {
                            format.sample_rate = rate / u32::from(size);
                        }
                    }
                } else if let Some(depth) = debug
                    .available_alt_settings
                    .iter()
                    .filter(|alt| {
                        alt.format_tag == "PCM"
                            && alt.channels == source_channels
                            && matches!(alt.bit_resolution, 24 | 32)
                            && alt.supports_sample_rate(rate)
                    })
                    .map(|alt| alt.bit_resolution)
                    .min()
                {
                    format.bit_depth = depth;
                }
                let request = DirectUsbFormatRequest::Dsd(format);
                return if negotiate_wire {
                    let idle_ticket = engine.engine_state().armed_usb_idle_resume();
                    crate::uac2::negotiate_android_direct_output_sample_rate(
                        request,
                        Some(rate),
                        idle_ticket,
                    )
                } else {
                    Ok(crate::uac2::preview_android_direct_output_sample_rate(
                        request,
                        Some(rate),
                    ))
                };
            }
        }
        let _ = (engine, source_channels, negotiate_wire);
        return Ok(Some(rate));
    }
    let existing_rate = read_audio_engine(engine, |handle| handle.sample_rate()).unwrap_or(0);
    let target = resolve_dsd_pcm_sample_rate(dsd_rate, existing_rate);
    log_info!(
        "[AUDIO] DSD PCM decimation: dsd_rate={} Hz, existing_engine={} Hz -> target={} Hz",
        dsd_rate.sample_rate(),
        existing_rate,
        target
    );
    resolve_pcm_output_sample_rate_raw(engine, Some(target), negotiate_wire)
}

pub fn resolve_dsd_engine_sample_rate(
    engine: &FlickEngine,
    dsd_rate: DsdRate,
    source_channels: u16,
    effective_mode: DsdOutputMode,
    negotiate_wire: bool,
) -> Result<Option<u32>, PlaybackError> {
    let _transition = lock_wire_negotiation(engine, negotiate_wire)?;
    resolve_dsd_engine_sample_rate_raw(
        engine,
        dsd_rate,
        source_channels,
        effective_mode,
        negotiate_wire,
    )
    .map_err(PlaybackError::from_negotiation)
}

fn verify_dsd_engine_rate_raw(
    output: &PlaybackOutput,
    mode: DsdOutputMode,
    dsd_rate: Option<DsdRate>,
) -> Result<(), String> {
    let expected_payload = if mode == DsdOutputMode::Auto {
        DsdOutputMode::PcmDecimation
    } else {
        mode
    };
    if output.mode != expected_payload {
        return Err(format!(
            "DSD {:?} playback requires an engine carrying {:?} payload, but the engine is carrying {:?}",
            mode, expected_payload, output.mode
        ));
    }
    if !matches!(mode, DsdOutputMode::Native | DsdOutputMode::Dop) {
        return Ok(());
    }
    let dsd_rate = dsd_rate.ok_or("Missing DSD source rate")?;
    let required_rate = match mode {
        DsdOutputMode::Native => {
            #[cfg(all(feature = "uac2", target_os = "android"))]
            if output.runtime.direct_usb_active {
                let debug = crate::uac2::android_direct_debug_state();
                if !output.runtime.direct_usb_verified {
                    return Err("USB native DSD clock is not verified".into());
                }
                let subslot = debug
                    .transport_subslot_size
                    .filter(|&size| matches!(size, 1 | 2 | 4))
                    .ok_or_else(|| "USB native DSD subslot is not verified".to_string())?;
                dsd_rate.sample_rate() / (8 * u32::from(subslot))
            } else {
                dsd_rate.byte_rate()
            }
            #[cfg(not(all(feature = "uac2", target_os = "android")))]
            {
                dsd_rate.byte_rate()
            }
        }
        DsdOutputMode::Dop => dsd_rate.dop_carrier_rate(),
        _ => return Ok(()),
    };
    if output.sample_rate != required_rate || output.runtime.actual_sample_rate != required_rate {
        return Err(format!(
            "DSD {:?} playback requires the output to run at exactly {} Hz, \
             but the engine is running at {} Hz. The current audio backend \
             does not support this DSD mode. Switch to PCM Decimation or \
             connect a DSD-capable DAC and enable direct USB mode.",
            mode, required_rate, output.runtime.actual_sample_rate
        ));
    }
    Ok(())
}

pub fn verify_dsd_engine_rate(
    engine: &FlickEngine,
    path: &Path,
    mode: DsdOutputMode,
    engine_rate: u32,
) -> Result<(), PlaybackError> {
    engine.ensure_active()?;
    let rate = if matches!(mode, DsdOutputMode::Native | DsdOutputMode::Dop) {
        Some(crate::playback::preparation::probe_dsd(path)?.0)
    } else {
        None
    };
    let output = read_audio_engine(engine, PlaybackOutput::snapshot)
        .ok_or(PlaybackError::EngineNotInitialized)?;
    if output.sample_rate != engine_rate {
        return Err(PlaybackError::OutputUnavailable(
            "Audio output changed during DSD verification".into(),
        ));
    }
    verify_dsd_engine_rate_raw(&output, mode, rate).map_err(PlaybackError::from_negotiation)
}

fn verify_dop_passthrough_raw(
    runtime: &AudioOutputRuntimeState,
    engine_rate: u32,
) -> Result<(), String> {
    if runtime.strategy == OutputStrategy::DsdDoP.as_str()
        && runtime.actual_sample_rate == engine_rate
        && runtime.requested_sample_rate == engine_rate
        && runtime.passthrough_allowed
        && !runtime.resampler_active
        && (!runtime.direct_usb_active || runtime.direct_usb_verified)
    {
        log_info!(
            "[AUDIO] DoP carrier pre-flight OK: wire_rate={}",
            engine_rate
        );
        return Ok(());
    }
    Err(format!(
        "DoP carrier verification failed at {} Hz; select PCM Decimation explicitly if needed",
        engine_rate
    ))
}

pub fn verify_dop_passthrough(engine: &FlickEngine, engine_rate: u32) -> Result<(), PlaybackError> {
    engine.ensure_active()?;
    read_audio_engine(engine, |handle| {
        verify_dop_passthrough_raw(handle.output_runtime(), engine_rate)
    })
    .ok_or(PlaybackError::EngineNotInitialized)?
    .map_err(PlaybackError::from_negotiation)
}

pub(crate) fn verify_dsd_output(
    output: &PlaybackOutput,
    mode: DsdOutputMode,
    rate: DsdRate,
    require_direct_usb: bool,
) -> Result<(), String> {
    if require_direct_usb && !output.runtime.direct_usb_active {
        return Err("USB DSD output is no longer available; refusing a managed output".into());
    }
    verify_dsd_engine_rate_raw(output, mode, Some(rate))?;
    if mode == DsdOutputMode::Dop {
        verify_dop_passthrough_raw(&output.runtime, output.sample_rate)?;
    }
    Ok(())
}

/// Result of DSD policy negotiation plus carrier verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NegotiatedDsdPlayback {
    pub effective_mode: DsdOutputMode,
    pub output_sample_rate: u32,
    pub output_channels: usize,
}

fn direct_usb_dsd_policy_active() -> bool {
    #[cfg(all(feature = "uac2", target_os = "android"))]
    {
        crate::uac2::android_direct_usb_enabled()
            && crate::uac2::android_direct_debug_state().registered
    }
    #[cfg(not(all(feature = "uac2", target_os = "android")))]
    {
        false
    }
}

/// Negotiate and verify DSD delivery from the requested user policy:
/// Auto/Native = Native -> DoP -> PCM on internal routes, Prefer DoP =
/// DoP -> PCM, explicit PCM stays PCM. Direct USB keeps hard format errors
/// instead of silently substituting a carrier or PCM.
pub fn negotiate_dsd_playback(
    engine: &FlickEngine,
    path: &Path,
    dsd_rate: DsdRate,
    source_channels: u16,
) -> Result<NegotiatedDsdPlayback, PlaybackError> {
    engine.ensure_active()?;
    let (probed_rate, probed_channels) = crate::playback::preparation::probe_dsd(path)?;
    if (probed_rate, probed_channels) != (dsd_rate, source_channels) {
        return Err(PlaybackError::InvalidSource(
            "DSD source rate or channels differ from the requested format".into(),
        ));
    }
    let _transition = engine.lock_transition()?;
    with_track_context(engine, Some((dsd_rate, source_channels)), || {
        let output = negotiate_dsd_output(engine, dsd_rate, source_channels)?;
        engine
            .manager()
            .with_rust_handle_mut(|handle| {
                output.check_instance(handle)?;
                output.apply_track_metadata(handle);
                Ok(())
            })
            .map_err(PlaybackError::from_negotiation)?;
        Ok(NegotiatedDsdPlayback {
            effective_mode: output.mode,
            output_sample_rate: output.sample_rate,
            output_channels: output.channels,
        })
    })
}

pub(crate) fn negotiate_dsd_output(
    engine: &FlickEngine,
    dsd_rate: DsdRate,
    source_channels: u16,
) -> Result<PlaybackOutput, PlaybackError> {
    engine.claim_output()?;
    engine.engine_state().clear_dsd_native_failure();
    let requested_mode = engine.engine_state().current_dsd_output_mode();
    let direct_usb = direct_usb_dsd_policy_active();
    let mut effective_mode = engine
        .engine_state()
        .effective_dsd_output_mode_for_rate_and_channels(
            requested_mode,
            Some(dsd_rate),
            Some(source_channels),
        );
    log_info!(
        "[AUDIO] DSD negotiation: requested={:?} dsd_rate={} channels={} initial={:?} direct_usb={}",
        requested_mode,
        dsd_rate.sample_rate(),
        source_channels,
        effective_mode,
        direct_usb
    );
    if effective_mode == DsdOutputMode::Native {
        crate::audio::dsd_native_jni::dsd_track_preload_class();
    }

    let mut excluded = Vec::new();
    let mut dop_fallback = None;
    loop {
        let preferred = if effective_mode == DsdOutputMode::PcmDecimation {
            resolve_pcm_output_sample_rate_raw(
                engine,
                Some(resolve_dsd_pcm_sample_rate(dsd_rate, 0)),
                true,
            )
        } else {
            resolve_dsd_engine_sample_rate_raw(
                engine,
                dsd_rate,
                source_channels,
                effective_mode,
                true,
            )
        };
        let attempt = preferred.and_then(|rate| {
            engine.manager().ensure_rust_engine_and_read(
                rate,
                excluded.clone(),
                Some(effective_mode),
                PlaybackOutput::snapshot,
            )
        });
        let (error, verification_failed) = match attempt {
            Ok(mut output) => {
                match verify_dsd_output(&output, effective_mode, dsd_rate, direct_usb) {
                    Ok(()) => {
                        output.delivery = Some(DsdDelivery {
                            source_rate: dsd_rate.sample_rate(),
                            requested: requested_mode,
                            dop_fallback,
                        });
                        return Ok(output);
                    }
                    Err(error) => (error, true),
                }
            }
            Err(error) => (error, false),
        };
        if direct_usb || direct_usb_dsd_policy_active() {
            return Err(PlaybackError::from_negotiation(error));
        }
        let next_mode = match effective_mode {
            DsdOutputMode::Native
                if verification_failed || error.starts_with("DSD_NATIVE_FALLBACK:") =>
            {
                engine.engine_state().record_dsd_native_failure(&error);
                excluded.push(OutputStrategy::DsdNative);
                DsdOutputMode::Dop
            }
            DsdOutputMode::Dop => {
                dop_fallback = Some(if verification_failed {
                    DopFallback::VerificationFailed
                } else {
                    DopFallback::Unavailable
                });
                if !excluded.contains(&OutputStrategy::DsdNative) {
                    excluded.push(OutputStrategy::DsdNative);
                }
                excluded.push(OutputStrategy::DsdDoP);
                DsdOutputMode::PcmDecimation
            }
            _ => return Err(PlaybackError::from_negotiation(error)),
        };
        log_info!("[AUDIO] DSD {effective_mode:?} failed ({error}); trying {next_mode:?}");
        effective_mode = next_mode;
    }
}

/// True when the source extension is one of the raw/DSD-capable formats that
/// cannot be treated as standard streaming PCM.
pub fn is_dsd_or_wavpack_path(path: &std::path::Path) -> bool {
    !matches!(
        detect_file_type(path),
        crate::audio::decoder_handle::FileType::Standard
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_pcm_policy_never_resolves_to_raw_dsd() {
        use crate::state::effective_dsd_output_mode_for_rate_and_channels;
        assert_eq!(
            effective_dsd_output_mode_for_rate_and_channels(
                DsdOutputMode::PcmDecimation,
                Some(DsdRate::Dsd64),
                Some(2),
            ),
            DsdOutputMode::PcmDecimation
        );
        assert_eq!(
            effective_dsd_output_mode_for_rate_and_channels(
                DsdOutputMode::PcmDecimation,
                Some(DsdRate::Dsd512),
                Some(2),
            ),
            DsdOutputMode::PcmDecimation
        );
    }

    #[test]
    fn prepared_output_rejects_an_identical_format_on_a_replacement_engine() {
        let (original, _commands) = AudioEngineHandle::without_output_for_test(48_000);
        let (replacement, _replacement_commands) =
            AudioEngineHandle::without_output_for_test(48_000);
        let output = PlaybackOutput::snapshot(&original);
        assert!(output.check_instance(&original).is_ok());
        assert!(matches!(
            output
                .check_instance(&replacement)
                .map_err(PlaybackError::from_negotiation),
            Err(PlaybackError::OutputUnavailable(_))
        ));
    }

    #[test]
    fn direct_usb_dsd_does_not_accept_a_managed_pcm_output() {
        let (managed, _commands) = AudioEngineHandle::without_output_for_test(48_000);
        let output = PlaybackOutput::snapshot(&managed);
        let verify = |require_usb| {
            verify_dsd_output(
                &output,
                DsdOutputMode::PcmDecimation,
                DsdRate::Dsd64,
                require_usb,
            )
            .map_err(PlaybackError::from_negotiation)
        };
        assert!(verify(false).is_ok());
        assert!(matches!(
            verify(true),
            Err(PlaybackError::UsbDisconnected(_))
        ));
    }

    #[test]
    fn fallback_reports_whether_dop_opened_before_verification_failed() {
        let (mut managed, _commands) = AudioEngineHandle::without_output_for_test(48_000);
        let mut output = PlaybackOutput::snapshot(&managed);
        for (stage, reason) in [
            (DopFallback::Unavailable, "dop_unavailable"),
            (DopFallback::VerificationFailed, "dop_verification_failed"),
        ] {
            output.delivery = Some(DsdDelivery {
                source_rate: DsdRate::Dsd64.sample_rate(),
                requested: DsdOutputMode::Auto,
                dop_fallback: Some(stage),
            });
            output.apply_track_metadata(&mut managed);
            assert_eq!(
                managed.output_runtime().dsd_fallback_reason.as_deref(),
                Some(reason)
            );
        }
    }
}
