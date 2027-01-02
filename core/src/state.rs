//! Engine-owned playback state.
//!
//! This module owns the state that previously lived in the Flick Player
//! Flutter FFI layer: pending playback settings, DSD negotiation context and
//! the engine manager. The engine reads only from this module; host adapters
//! write to it through the public functions rather than being a state store
//! the core reaches back into.

use crate::audio::crossfader::CrossfadeCurve;
use crate::audio::crossfeed::CrossfeedLevel;
use crate::audio::dsd_engine::dsd::{DsdOutputMode, DsdRate};
use crate::audio::engine::AudioEngineHandle;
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

// While crossfade is enabled the output clock stays pinned to the rate of the
// track that started playback, so mismatched-rate successors can still be
// queued and faded; explicit plays still renegotiate to the native rate.
static CROSSFADE_PINS_OUTPUT_RATE: AtomicBool = AtomicBool::new(false);

static OUTPUT_SETTINGS: Lazy<parking_lot::Mutex<OutputSettings>> =
    Lazy::new(|| parking_lot::Mutex::new(OutputSettings::default()));

// Keep the latest value even after consuming the one-shot pending update.
// Every replacement output needs the saved configuration.
struct RetainedSetting<T> {
    value: Option<T>,
    pending: bool,
}

impl<T> Default for RetainedSetting<T> {
    fn default() -> Self {
        Self {
            value: None,
            pending: false,
        }
    }
}

impl<T: Clone> RetainedSetting<T> {
    fn set(&mut self, value: T) {
        self.value = Some(value);
        self.pending = true;
    }

    fn take_pending(&mut self) -> Option<T> {
        if std::mem::take(&mut self.pending) {
            self.value.clone()
        } else {
            None
        }
    }

    fn reapply(&mut self, apply: impl FnOnce(T) -> Result<(), String>) -> Result<(), String> {
        if let Some(value) = self.value.clone() {
            apply(value)?;
            self.pending = false;
        }
        Ok(())
    }
}

#[derive(Default)]
struct OutputSettings {
    crossfade: RetainedSetting<(bool, f32)>,
    crossfade_curve: RetainedSetting<CrossfadeCurve>,
    equalizer: RetainedSetting<(bool, f32, Vec<EqBandSpec>)>,
    crossfeed: RetainedSetting<u8>,
}

impl OutputSettings {
    fn reapply(&mut self, handle: &AudioEngineHandle) -> Result<(), String> {
        self.crossfade
            .reapply(|(enabled, duration)| handle.set_crossfade(enabled, duration))?;
        self.crossfade_curve
            .reapply(|curve| handle.set_crossfade_curve(curve))?;
        self.equalizer
            .reapply(|(enabled, preamp, specs)| handle.set_equalizer(enabled, preamp, specs))?;
        self.crossfeed
            .reapply(|level| handle.set_crossfeed(CrossfeedLevel::from_u8(level)))
    }
}

static LAST_DSD_NATIVE_FAILURE: Lazy<Mutex<Option<String>>> = Lazy::new(|| Mutex::new(None));

#[cfg(any(test, all(target_os = "android", feature = "uac2")))]
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum UsbReconnectTarget {
    Device(String),
    Idle(u64),
    Cancelled(Option<u64>),
}

#[cfg(any(test, all(target_os = "android", feature = "uac2")))]
#[derive(Clone, Default)]
pub(crate) struct UsbReconnectState {
    pub(crate) target: Option<UsbReconnectTarget>,
    pub(crate) revision: u64,
}

#[cfg(any(test, all(target_os = "android", feature = "uac2")))]
impl UsbReconnectState {
    pub(crate) fn replace(&mut self, target: Option<UsbReconnectTarget>) {
        if self.target.is_some() || target.is_some() {
            self.target = target;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub(crate) fn idle_ticket(&self) -> Option<u64> {
        match self.target.as_ref() {
            Some(UsbReconnectTarget::Idle(ticket)) => Some(*ticket),
            Some(UsbReconnectTarget::Cancelled(ticket)) => *ticket,
            _ => None,
        }
    }

    pub(crate) fn clear_idle_ticket(&mut self, ticket: u64) {
        if self.idle_ticket() == Some(ticket) {
            self.replace(None);
        }
    }
}

// Scoped by a serialized reconnect request. Also covers the second engine
// negotiation after the decoder discovers the actual rate.
#[cfg(all(target_os = "android", feature = "uac2"))]
pub(crate) static USB_RECONNECT_TARGET: Lazy<parking_lot::Mutex<UsbReconnectState>> =
    Lazy::new(|| parking_lot::Mutex::new(UsbReconnectState::default()));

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
    let dop_fallback = excluded_strategies
        .contains(&OutputStrategy::DsdDoP)
        .then_some(DopFallback::VerificationFailed);
    dsd_delivery_fallback_reason(requested, effective_mode, transport, dop_fallback)
}

#[derive(Clone, Copy)]
pub(crate) enum DopFallback {
    Unavailable,
    VerificationFailed,
}

impl DopFallback {
    fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "dop_unavailable",
            Self::VerificationFailed => "dop_verification_failed",
        }
    }
}

pub(crate) fn dsd_delivery_fallback_reason(
    requested: DsdOutputMode,
    effective_mode: Option<&str>,
    transport: Option<&str>,
    dop_fallback: Option<DopFallback>,
) -> Option<&'static str> {
    let effective = effective_mode?;
    if transport == Some("usb-pcm-folddown") {
        return Some("multichannel_folddown");
    }
    match requested {
        DsdOutputMode::Dop if effective != "dop" => {
            Some(dop_fallback.unwrap_or(DopFallback::Unavailable).label())
        }
        DsdOutputMode::Native if effective != "native" => Some("native_unavailable"),
        DsdOutputMode::Auto if effective == "pcm" => dop_fallback.map(DopFallback::label),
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
    let _guard = lock_dsd_context();
    clear_dsd_context_locked();
    clear_engine_dsd_metadata();
}

fn clear_engine_dsd_metadata() {
    let _ = ENGINE_MANAGER.with_rust_handle_mut(|handle| {
        handle.set_dsd_runtime_context(None, None, None);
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
    let _guard = lock_dsd_context();
    if DSD_CONTEXT_GENERATION.load(Ordering::Acquire) != expected {
        return false;
    }
    clear_dsd_context_locked();
    clear_engine_dsd_metadata();
    true
}

/// Context used while selecting an output for a prospective track. Runtime
/// metadata on a reused handle is refreshed only after command submission,
/// and the generation advances only once the new context is committed.
pub(crate) struct DsdContextChange {
    previous_rate: u32,
    previous_channels: u32,
    generation: u32,
}

pub(crate) fn stage_dsd_context(track: Option<(u32, u16)>) -> DsdContextChange {
    let _guard = lock_dsd_context();
    let (rate, channels) = track.unwrap_or_default();
    let previous_rate = CURRENT_DSD_TRACK_RATE.swap(rate, Ordering::Relaxed);
    let previous_channels =
        CURRENT_DSD_SOURCE_CHANNELS.swap(u32::from(channels), Ordering::Relaxed);
    DsdContextChange {
        previous_rate,
        previous_channels,
        generation: DSD_CONTEXT_GENERATION.load(Ordering::Acquire),
    }
}

impl DsdContextChange {
    pub(crate) fn commit(self) {
        let _guard = lock_dsd_context();
        if DSD_CONTEXT_GENERATION.load(Ordering::Acquire) == self.generation {
            DSD_CONTEXT_GENERATION.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub(crate) fn rollback(self, previous_output_retained: bool) {
        if !previous_output_retained {
            clear_dsd_context_if_generation(self.generation);
            return;
        }
        let _guard = lock_dsd_context();
        if DSD_CONTEXT_GENERATION.load(Ordering::Acquire) == self.generation {
            CURRENT_DSD_TRACK_RATE.store(self.previous_rate, Ordering::Relaxed);
            CURRENT_DSD_SOURCE_CHANNELS.store(self.previous_channels, Ordering::Relaxed);
        }
    }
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
    LAST_VOLUME.store(volume.to_bits(), Ordering::Relaxed);
    PENDING_VOLUME.store(volume.to_bits(), Ordering::Relaxed);
}

pub fn take_pending_volume() -> Option<f32> {
    let bits = PENDING_VOLUME.swap(PENDING_VOLUME_NONE, Ordering::Relaxed);
    (bits != PENDING_VOLUME_NONE).then(|| f32::from_bits(bits))
}

pub fn last_volume() -> f32 {
    f32::from_bits(LAST_VOLUME.load(Ordering::Relaxed))
}

pub fn set_pending_crossfade(enabled: bool, duration_secs: f32) {
    OUTPUT_SETTINGS
        .lock()
        .crossfade
        .set((enabled, duration_secs));
}

pub fn set_pending_crossfade_curve(curve: CrossfadeCurve) {
    OUTPUT_SETTINGS.lock().crossfade_curve.set(curve);
}

pub fn take_pending_crossfade() -> Option<(bool, f32, CrossfadeCurve)> {
    let mut settings = OUTPUT_SETTINGS.lock();
    let (enabled, duration_secs) = settings.crossfade.take_pending()?;
    let curve = settings
        .crossfade_curve
        .take_pending()
        .unwrap_or(CrossfadeCurve::EqualPower);
    Some((enabled, duration_secs, curve))
}

pub fn set_pending_equalizer(enabled: bool, preamp_db: f32, specs: Vec<EqBandSpec>) {
    OUTPUT_SETTINGS
        .lock()
        .equalizer
        .set((enabled, preamp_db, specs));
}

pub fn take_pending_equalizer() -> Option<(bool, f32, Vec<EqBandSpec>)> {
    OUTPUT_SETTINGS.lock().equalizer.take_pending()
}

pub fn set_pending_crossfeed(level: u8) {
    OUTPUT_SETTINGS.lock().crossfeed.set(level);
}

pub fn take_pending_crossfeed() -> Option<u8> {
    OUTPUT_SETTINGS.lock().crossfeed.take_pending()
}

pub(crate) fn restore_output_settings(handle: &AudioEngineHandle) -> Result<(), String> {
    handle.set_volume(take_pending_volume().unwrap_or_else(last_volume))?;
    let mut settings = OUTPUT_SETTINGS.lock();
    settings.reapply(handle)?;
    if let Some((enabled, _)) = settings.crossfade.value {
        set_crossfade_pins_output_rate(enabled);
    }
    Ok(())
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
        if target.target.is_some() {
            let idle = target.idle_ticket();
            target.replace(Some(UsbReconnectTarget::Cancelled(idle)));
        }
    } else {
        target.replace(device_name.map(UsbReconnectTarget::Device));
    }
}

#[cfg(all(target_os = "android", feature = "uac2"))]
pub fn armed_usb_idle_resume() -> Option<u64> {
    USB_RECONNECT_TARGET.lock().idle_ticket()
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
    fn saved_settings_are_reapplied_to_each_replacement_output() {
        use crate::audio::commands::AudioCommand;
        use crate::audio::equalizer::EqBandType;

        let mut settings = OutputSettings::default();
        settings.crossfade.set((true, 2.5));
        settings.crossfade_curve.set(CrossfadeCurve::Linear);
        settings.equalizer.set((
            true,
            -1.0,
            vec![EqBandSpec {
                band_type: EqBandType::Peaking,
                freq_hz: 1_000.0,
                gain_db: 3.0,
                q: 1.2,
            }],
        ));
        settings.crossfeed.set(CrossfeedLevel::CrossfeedEasy as u8);
        for rate in [44_100, 48_000] {
            let (handle, commands) = AudioEngineHandle::without_output_for_test(rate);
            settings.reapply(&handle).unwrap();
            assert!(matches!(
                commands.try_recv(),
                Ok(AudioCommand::SetCrossfade {
                    enabled: true,
                    duration_secs: 2.5
                })
            ));
            assert!(matches!(
                commands.try_recv(),
                Ok(AudioCommand::SetCrossfadeCurve {
                    curve: CrossfadeCurve::Linear
                })
            ));
            assert!(matches!(
                commands.try_recv(),
                Ok(AudioCommand::SetEqualizer { enabled: true, preamp_db: -1.0, specs })
                    if specs.len() == 1 && specs[0].freq_hz == 1_000.0
            ));
            assert!(matches!(
                commands.try_recv(),
                Ok(AudioCommand::SetCrossfeed {
                    level: CrossfeedLevel::CrossfeedEasy
                })
            ));
            assert!(settings.crossfade.take_pending().is_none());
            assert!(settings.crossfade_curve.take_pending().is_none());
            assert!(settings.equalizer.take_pending().is_none());
            assert!(settings.crossfeed.take_pending().is_none());
        }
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
