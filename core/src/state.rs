//! Engine-owned playback state.
//!
//! This module owns the state that previously lived in the Flick Player
//! Flutter FFI layer: pending playback settings, DSD negotiation context and
//! the engine manager. The engine reads only from this module; host adapters
//! write to it through the public functions rather than being a state store
//! the core reaches back into.

use crate::audio::crossfader::CrossfadeCurve;
use crate::audio::dsd_engine::dsd::{DsdOutputMode, DsdRate};
use crate::audio::equalizer::EqBandSpec;
use crate::audio::manager::EngineManager;
use crate::audio::strategy::OutputStrategy;
use log::info as log_info;
use once_cell::sync::Lazy;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard};

pub static ENGINE_MANAGER: Lazy<EngineManager> = Lazy::new(EngineManager::new);

static DSD_OUTPUT_MODE: AtomicU8 = AtomicU8::new(3);
static CURRENT_DSD_TRACK_RATE: AtomicU32 = AtomicU32::new(0);
static CURRENT_DSD_SOURCE_CHANNELS: AtomicU32 = AtomicU32::new(0);
static DSD_CONTEXT_GENERATION: AtomicU32 = AtomicU32::new(0);
static DSD_CONTEXT_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

fn lock_dsd_context() -> MutexGuard<'static, ()> {
    DSD_CONTEXT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

static PENDING_VOLUME: AtomicU32 = AtomicU32::new(0);
const PENDING_VOLUME_NONE: u32 = 0xFFFF_FFFF;

// Mirror of the last volume the host pushed. PENDING_VOLUME is one-shot and is
// consumed on the first engine recreate, so reopening the stream on a
// sample-rate change would otherwise drop the new engine to full scale.
static LAST_VOLUME: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

static PENDING_XF_ENABLED: AtomicU8 = AtomicU8::new(u8::MAX);
static PENDING_XF_DURATION: AtomicU32 = AtomicU32::new(0xFFFF_FFFF);
static PENDING_XF_CURVE: AtomicU8 = AtomicU8::new(u8::MAX);

// While crossfade is enabled the output clock stays pinned to the rate of the
// track that started playback, so mismatched-rate successors can still be
// queued and faded; explicit plays still renegotiate to the native rate.
static CROSSFADE_PINS_OUTPUT_RATE: AtomicBool = AtomicBool::new(false);

// Pending EQ so it survives engine recreation. The band list is a Vec, so this
// needs a Mutex rather than an atomic.
static PENDING_EQ: Lazy<Mutex<Option<(bool, f32, Vec<EqBandSpec>)>>> =
    Lazy::new(|| Mutex::new(None));

static PENDING_CROSSFEED: AtomicU32 = AtomicU32::new(u32::MAX);

static LAST_DSD_NATIVE_FAILURE: Lazy<Mutex<Option<String>>> = Lazy::new(|| Mutex::new(None));

#[cfg(all(target_os = "android", feature = "uac2"))]
#[derive(Clone, PartialEq, Eq)]
enum UsbReconnectTarget {
    Device(String),
    Idle(u64),
    Cancelled(Option<u64>),
}

// Scoped by a serialized reconnect request. Also covers the second engine
// negotiation after the decoder discovers the actual rate.
#[cfg(all(target_os = "android", feature = "uac2"))]
static USB_RECONNECT_TARGET: Lazy<parking_lot::Mutex<Option<UsbReconnectTarget>>> =
    Lazy::new(|| parking_lot::Mutex::new(None));

pub fn current_dsd_output_mode() -> DsdOutputMode {
    match DSD_OUTPUT_MODE.load(Ordering::Relaxed) {
        1 => DsdOutputMode::Dop,
        2 => DsdOutputMode::Native,
        3 => DsdOutputMode::Auto,
        _ => DsdOutputMode::PcmDecimation,
    }
}

pub fn set_dsd_output_mode(mode: DsdOutputMode) {
    let raw = match mode {
        DsdOutputMode::PcmDecimation => 0,
        DsdOutputMode::Dop => 1,
        DsdOutputMode::Native => 2,
        DsdOutputMode::Auto => 3,
    };
    DSD_OUTPUT_MODE.store(raw, Ordering::Relaxed);
}

/// Label for the user's DSD preference, distinct from the delivered mode.
pub fn dsd_output_mode_label(mode: DsdOutputMode) -> &'static str {
    match mode {
        DsdOutputMode::PcmDecimation => "pcm",
        DsdOutputMode::Dop => "dop",
        DsdOutputMode::Native => "native",
        DsdOutputMode::Auto => "auto",
    }
}

/// Structured fallback reason for diagnostics. Only reports a mismatch between
/// the requested DSD preference and the engine's actual delivered mode; never
/// claims a transport the runtime is not using.
pub fn dsd_fallback_reason(
    requested: DsdOutputMode,
    effective_mode: Option<&str>,
    transport: Option<&str>,
    excluded_strategies: &[OutputStrategy],
) -> Option<&'static str> {
    let effective = effective_mode?;
    if transport == Some("usb-pcm-folddown") {
        return Some("multichannel_folddown");
    }
    match requested {
        DsdOutputMode::Dop if effective != "dop" => {
            Some(if excluded_strategies.contains(&OutputStrategy::DsdDoP) {
                "dop_verification_failed"
            } else {
                "dop_unavailable"
            })
        }
        DsdOutputMode::Native if effective != "native" => Some("native_unavailable"),
        DsdOutputMode::Auto
            if effective == "pcm" && excluded_strategies.contains(&OutputStrategy::DsdDoP) =>
        {
            Some("dop_verification_failed")
        }
        _ => None,
    }
}

pub fn effective_dsd_output_mode(requested: DsdOutputMode) -> DsdOutputMode {
    let dsd_rate = current_dsd_track_rate().and_then(DsdRate::from_sample_rate);
    effective_dsd_output_mode_for_rate_and_channels(
        requested,
        dsd_rate,
        current_dsd_source_channels(),
    )
}

pub fn effective_dsd_output_mode_for_rate(
    requested: DsdOutputMode,
    dsd_rate: Option<DsdRate>,
) -> DsdOutputMode {
    effective_dsd_output_mode_for_rate_and_channels(requested, dsd_rate, None)
}

#[cfg(all(feature = "uac2", target_os = "android"))]
fn usb_dsd_output_mode_for_channels(
    requested: DsdOutputMode,
    usb_native_capable: bool,
    source_channels: Option<u16>,
) -> DsdOutputMode {
    let multichannel = source_channels.is_some_and(|channels| channels > 2);
    match requested {
        DsdOutputMode::PcmDecimation => DsdOutputMode::PcmDecimation,
        DsdOutputMode::Dop => DsdOutputMode::Dop,
        DsdOutputMode::Auto if multichannel => DsdOutputMode::PcmDecimation,
        DsdOutputMode::Native | DsdOutputMode::Auto if usb_native_capable => DsdOutputMode::Native,
        _ => DsdOutputMode::Dop,
    }
}

pub fn effective_dsd_output_mode_for_rate_and_channels(
    requested: DsdOutputMode,
    dsd_rate: Option<DsdRate>,
    source_channels: Option<u16>,
) -> DsdOutputMode {
    let is_dsd256_plus = dsd_rate.is_some_and(|r| {
        matches!(
            r,
            DsdRate::Dsd256 | DsdRate::Dsd512 | DsdRate::Dsd1024 | DsdRate::Dsd2048
        )
    });

    #[cfg(all(feature = "uac2", target_os = "android"))]
    let (usb_registered, usb_native_capable, usb_dop_capable) = {
        let debug = crate::uac2::android_direct_debug_state();
        let carrier = dsd_rate.map(|r| r.dop_carrier_rate()).unwrap_or(0);
        let registered = crate::uac2::android_direct_usb_enabled() && debug.registered;
        let native = registered
            && debug.available_alt_settings.iter().any(|alt| {
                alt.format_tag == "DSD"
                    && alt.subslot_size > 0
                    && u32::from(alt.bit_resolution) <= u32::from(alt.subslot_size) * 8
                    && source_channels.map_or(true, |channels| alt.channels == channels)
                    && dsd_rate.is_some_and(|r| {
                        let wire = r.sample_rate() / (8 * u32::from(alt.subslot_size));
                        alt.supports_sample_rate(wire)
                    })
            });
        let dop = registered
            && debug.available_alt_settings.iter().any(|alt| {
                alt.format_tag == "PCM"
                    && alt.bit_resolution >= 24
                    && source_channels.map_or(true, |channels| alt.channels == channels)
                    && (!alt.sample_rate_ranges.is_empty() || !alt.sample_rates.is_empty())
                    && alt.supports_sample_rate(carrier)
            });
        (registered, native, dop)
    };
    #[cfg(not(all(feature = "uac2", target_os = "android")))]
    let (_usb_registered, _usb_native_capable, usb_dop_capable) = (false, false, false);
    #[cfg(not(all(feature = "uac2", target_os = "android")))]
    let _ = source_channels;

    #[cfg(all(feature = "uac2", target_os = "android"))]
    if usb_registered {
        let mode = usb_dsd_output_mode_for_channels(requested, usb_native_capable, source_channels);
        if requested == DsdOutputMode::Auto
            && source_channels.is_some_and(|channels| channels > 2)
            && mode == DsdOutputMode::PcmDecimation
        {
            log_info!(
                "[AUDIO] Auto DSD with {} source channels cannot ride the wired USB alts; using PCM decimation stereo fold-down",
                source_channels.unwrap_or(0)
            );
        }
        return mode;
    }

    match requested {
        DsdOutputMode::PcmDecimation => return DsdOutputMode::PcmDecimation,
        DsdOutputMode::Dop => {
            if is_dsd256_plus && !usb_dop_capable {
                log_info!(
                    "[AUDIO] DoP requested for DSD256+ but no UAC2 DoP-capable alt at carrier; \
                     falling back to PCM decimation"
                );
                return DsdOutputMode::PcmDecimation;
            }
            return DsdOutputMode::Dop;
        }
        DsdOutputMode::Native | DsdOutputMode::Auto => {}
    }

    #[cfg(all(feature = "uac2", target_os = "android"))]
    if usb_native_capable {
        log_info!(
            "[AUDIO] {:?} DSD: registered UAC2 DAC exposes a native-DSD alt; using native USB",
            requested
        );
        return DsdOutputMode::Native;
    }

    #[cfg(target_os = "android")]
    {
        let profile = crate::audio::device::current_device_profile();
        let supports_dsd = profile.as_ref().is_some_and(|p| p.supports_native_dsd);
        if supports_dsd {
            log_info!(
                "[AUDIO] {:?} DSD requested; device supports ENCODING_DSD, \
                 using Android DSD AudioTrack",
                requested
            );
            return DsdOutputMode::Native;
        }
    }

    if is_dsd256_plus && !usb_dop_capable {
        log_info!(
            "[AUDIO] DSD256+ with no native DSD or UAC2 DoP path; falling back to PCM decimation"
        );
        return DsdOutputMode::PcmDecimation;
    }

    if requested == DsdOutputMode::Auto {
        #[cfg(target_os = "android")]
        {
            let profile = crate::audio::device::current_device_profile();
            let is_dap = profile.as_ref().is_some_and(|p| p.is_dap());
            if is_dap {
                if ENGINE_MANAGER.get_dap_bit_perfect_enabled() {
                    log_info!(
                        "[AUDIO] Auto DSD: device is DAP with bit-perfect mode; \
                         attempting DoP"
                    );
                    return DsdOutputMode::Dop;
                }
                log_info!(
                    "[AUDIO] Auto DSD: device is DAP but the managed route cannot \
                     verify a DoP carrier (bit-perfect mode off); using PCM decimation"
                );
                return DsdOutputMode::PcmDecimation;
            }
        }

        #[cfg(all(feature = "uac2", target_os = "android"))]
        if usb_dop_capable {
            log_info!(
                "[AUDIO] Auto DSD: registered UAC2 DAC exposes a DoP-capable PCM alt; using DoP"
            );
            return DsdOutputMode::Dop;
        }

        log_info!(
            "[AUDIO] Auto DSD: no native DSD or DoP path available; \
             falling back to PCM decimation"
        );
        return DsdOutputMode::PcmDecimation;
    }

    #[cfg(target_os = "android")]
    if !(ENGINE_MANAGER.get_dap_bit_perfect_enabled()
        && crate::audio::device::current_device_profile().is_some_and(|p| p.is_dap()))
    {
        log_info!(
            "[AUDIO] Native DSD requested but no direct DSD path available and the \
             managed route cannot verify a DoP carrier; falling back to PCM decimation"
        );
        return DsdOutputMode::PcmDecimation;
    }

    log_info!(
        "[AUDIO] Native DSD requested but no direct DSD path available; \
         falling back to DoP (bit-perfect DSD over PCM carrier)"
    );
    DsdOutputMode::Dop
}

pub fn set_dsd_track_rate(rate: u32) {
    let _guard = lock_dsd_context();
    CURRENT_DSD_TRACK_RATE.store(rate, Ordering::Relaxed);
    DSD_CONTEXT_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn last_dsd_native_failure() -> Option<String> {
    LAST_DSD_NATIVE_FAILURE
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
}

pub fn clear_dsd_native_failure() {
    if let Ok(mut guard) = LAST_DSD_NATIVE_FAILURE.lock() {
        *guard = None;
    }
}

pub fn record_dsd_native_failure(error: &str) {
    let reason = error
        .strip_prefix("DSD_NATIVE_FALLBACK:")
        .unwrap_or(error)
        .to_string();
    if let Ok(mut guard) = LAST_DSD_NATIVE_FAILURE.lock() {
        *guard = Some(reason);
    }
}

pub fn clear_dsd_track_rate() {
    {
        let _guard = lock_dsd_context();
        clear_dsd_context_locked();
    }
    sync_engine_dsd_metadata(None, None, &[]);
}

fn sync_engine_dsd_metadata(
    source_rate: Option<u32>,
    requested: Option<DsdOutputMode>,
    excluded_strategies: &[OutputStrategy],
) {
    let _ = ENGINE_MANAGER.with_rust_handle_mut(|handle| {
        handle.set_dsd_runtime_context(source_rate, requested, excluded_strategies);
        Ok(())
    });
}

fn clear_dsd_context_locked() {
    CURRENT_DSD_TRACK_RATE.store(0, Ordering::Relaxed);
    CURRENT_DSD_SOURCE_CHANNELS.store(0, Ordering::Relaxed);
    DSD_CONTEXT_GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Retire the DSD negotiation context only if no newer track claimed it.
pub fn clear_dsd_context_if_generation(expected: u32) -> bool {
    let cleared = {
        let _guard = lock_dsd_context();
        if DSD_CONTEXT_GENERATION.load(Ordering::Acquire) == expected {
            clear_dsd_context_locked();
            true
        } else {
            false
        }
    };
    if cleared {
        sync_engine_dsd_metadata(None, None, &[]);
    }
    cleared
}

pub fn dsd_context_generation() -> u32 {
    DSD_CONTEXT_GENERATION.load(Ordering::Acquire)
}

pub fn current_dsd_track_rate() -> Option<u32> {
    let rate = CURRENT_DSD_TRACK_RATE.load(Ordering::Relaxed);
    if rate > 0 {
        Some(rate)
    } else {
        None
    }
}

pub fn set_dsd_source_channels(channels: u16) {
    let _guard = lock_dsd_context();
    CURRENT_DSD_SOURCE_CHANNELS.store(u32::from(channels), Ordering::Relaxed);
    DSD_CONTEXT_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn current_dsd_source_channels() -> Option<u16> {
    match CURRENT_DSD_SOURCE_CHANNELS.load(Ordering::Relaxed) {
        0 => None,
        channels => u16::try_from(channels).ok(),
    }
}

pub fn set_pending_volume(volume: f32) {
    PENDING_VOLUME.store(volume.to_bits(), Ordering::Relaxed);
    LAST_VOLUME.store(volume.to_bits(), Ordering::Relaxed);
}

pub fn take_pending_volume() -> Option<f32> {
    let bits = PENDING_VOLUME.load(Ordering::Relaxed);
    if bits == PENDING_VOLUME_NONE {
        return None;
    }
    PENDING_VOLUME.store(PENDING_VOLUME_NONE, Ordering::Relaxed);
    Some(f32::from_bits(bits))
}

pub fn last_volume() -> f32 {
    f32::from_bits(LAST_VOLUME.load(Ordering::Relaxed))
}

pub fn set_pending_crossfade(enabled: bool, duration_secs: f32) {
    PENDING_XF_ENABLED.store(if enabled { 1 } else { 0 }, Ordering::Relaxed);
    PENDING_XF_DURATION.store(duration_secs.to_bits(), Ordering::Relaxed);
}

pub fn set_pending_crossfade_curve(curve: CrossfadeCurve) {
    let raw = match curve {
        CrossfadeCurve::EqualPower => 0,
        CrossfadeCurve::Linear => 1,
        CrossfadeCurve::SquareRoot => 2,
        CrossfadeCurve::SCurve => 3,
    };
    PENDING_XF_CURVE.store(raw, Ordering::Relaxed);
}

pub fn take_pending_crossfade() -> Option<(bool, f32, CrossfadeCurve)> {
    let enabled_raw = PENDING_XF_ENABLED.swap(u8::MAX, Ordering::Relaxed);
    if enabled_raw == u8::MAX {
        return None;
    }
    let enabled = enabled_raw == 1;
    let dur_bits = PENDING_XF_DURATION.swap(0xFFFF_FFFF, Ordering::Relaxed);
    let duration_secs = if dur_bits == 0xFFFF_FFFF {
        3.0
    } else {
        f32::from_bits(dur_bits)
    };
    let curve_raw = PENDING_XF_CURVE.swap(u8::MAX, Ordering::Relaxed);
    let curve = match curve_raw {
        1 => CrossfadeCurve::Linear,
        2 => CrossfadeCurve::SquareRoot,
        3 => CrossfadeCurve::SCurve,
        _ => CrossfadeCurve::EqualPower,
    };
    Some((enabled, duration_secs, curve))
}

pub fn set_pending_equalizer(enabled: bool, preamp_db: f32, specs: Vec<EqBandSpec>) {
    *PENDING_EQ.lock().expect("pending eq poisoned") = Some((enabled, preamp_db, specs));
}

pub fn take_pending_equalizer() -> Option<(bool, f32, Vec<EqBandSpec>)> {
    PENDING_EQ.lock().expect("pending eq poisoned").take()
}

pub fn set_pending_crossfeed(level: u8) {
    PENDING_CROSSFEED.store(level as u32, Ordering::Relaxed);
}

pub fn take_pending_crossfeed() -> Option<u8> {
    let raw = PENDING_CROSSFEED.swap(u32::MAX, Ordering::Relaxed);
    if raw == u32::MAX {
        None
    } else {
        Some(raw as u8)
    }
}

pub fn crossfade_pins_output_rate() -> bool {
    CROSSFADE_PINS_OUTPUT_RATE.load(Ordering::Relaxed)
}

pub fn set_crossfade_pins_output_rate(enabled: bool) {
    CROSSFADE_PINS_OUTPUT_RATE.store(enabled, Ordering::Relaxed);
}

#[cfg(all(target_os = "android", feature = "uac2"))]
pub fn set_android_usb_reconnect_target(device_name: Option<String>, cancel: bool) {
    let mut target = USB_RECONNECT_TARGET.lock();
    if cancel {
        if let Some(current) = target.as_ref() {
            let idle = match current {
                UsbReconnectTarget::Idle(ticket) => Some(*ticket),
                UsbReconnectTarget::Cancelled(ticket) => *ticket,
                UsbReconnectTarget::Device(_) => None,
            };
            *target = Some(UsbReconnectTarget::Cancelled(idle));
        }
    } else {
        *target = device_name.map(UsbReconnectTarget::Device);
    }
}

#[cfg(all(target_os = "android", feature = "uac2"))]
pub fn armed_usb_idle_resume() -> Option<u64> {
    let target = USB_RECONNECT_TARGET.lock();
    match target.as_ref() {
        Some(UsbReconnectTarget::Idle(ticket)) => Some(*ticket),
        Some(UsbReconnectTarget::Cancelled(ticket)) => *ticket,
        _ => None,
    }
}

#[cfg(not(all(target_os = "android", feature = "uac2")))]
pub fn armed_usb_idle_resume() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn pending_crossfade_round_trip() {
        let _guard = TEST_LOCK.lock().unwrap();
        set_pending_crossfade(true, 2.5);
        set_pending_crossfade_curve(CrossfadeCurve::Linear);
        assert_eq!(
            take_pending_crossfade(),
            Some((true, 2.5, CrossfadeCurve::Linear))
        );
        assert_eq!(take_pending_crossfade(), None);
    }

    #[test]
    fn pending_equalizer_round_trip() {
        let _guard = TEST_LOCK.lock().unwrap();
        let specs = vec![EqBandSpec {
            band_type: crate::audio::equalizer::EqBandType::Peaking,
            freq_hz: 1000.0,
            gain_db: 3.0,
            q: 1.2,
        }];
        set_pending_equalizer(true, -1.0, specs);
        let (enabled, preamp_db, bands) = take_pending_equalizer().expect("pending eq");
        assert!(enabled);
        assert_eq!(preamp_db, -1.0);
        assert_eq!(bands.len(), 1);
        assert_eq!(bands[0].freq_hz, 1000.0);
        assert!(take_pending_equalizer().is_none());
    }

    #[test]
    fn pending_volume_consumes_once_and_preserves_last_value() {
        let _guard = TEST_LOCK.lock().unwrap();
        set_pending_volume(0.25);
        assert_eq!(take_pending_volume(), Some(0.25));
        assert_eq!(take_pending_volume(), None);
        assert_eq!(last_volume(), 0.25);
    }

    #[test]
    fn dsd_output_mode_labels_distinguish_request_from_delivery() {
        assert_eq!(dsd_output_mode_label(DsdOutputMode::PcmDecimation), "pcm");
        assert_eq!(dsd_output_mode_label(DsdOutputMode::Dop), "dop");
        assert_eq!(dsd_output_mode_label(DsdOutputMode::Native), "native");
        assert_eq!(dsd_output_mode_label(DsdOutputMode::Auto), "auto");
    }
}
