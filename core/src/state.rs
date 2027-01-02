//! Engine-owned playback state.
//!
//! Every explicit [`crate::FlickEngine`] owns one [`EngineState`]. The state
//! that previously lived in the Flick Player Flutter FFI layer (pending
//! settings, DSD negotiation context and the USB reconnect target) is stored
//! here behind that owned object. Host adapters configure or query the engine
//! handle rather than acting as a process-global state store the core reads
//! back from.

use crate::audio::crossfader::CrossfadeCurve;
use crate::audio::crossfeed::CrossfeedLevel;
use crate::audio::dsd_engine::dsd::{DsdOutputMode, DsdRate};
use crate::audio::engine::AudioEngineHandle;
use crate::audio::equalizer::EqBandSpec;
use crate::audio::strategy::OutputStrategy;
use log::info as log_info;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;

fn dsd_mode_to_u8(mode: DsdOutputMode) -> u8 {
    match mode {
        DsdOutputMode::PcmDecimation => 0,
        DsdOutputMode::Dop => 1,
        DsdOutputMode::Native => 2,
        DsdOutputMode::Auto => 3,
    }
}

fn dsd_mode_from_u8(raw: u8) -> DsdOutputMode {
    match raw {
        1 => DsdOutputMode::Dop,
        2 => DsdOutputMode::Native,
        3 => DsdOutputMode::Auto,
        _ => DsdOutputMode::PcmDecimation,
    }
}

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

/// Reconnect intent installed by a host for one explicit engine.
#[cfg_attr(not(all(target_os = "android", feature = "uac2")), allow(dead_code))]
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum UsbReconnectTarget {
    Device(String),
    Idle(u64),
    Cancelled(Option<u64>),
}

#[cfg_attr(not(all(target_os = "android", feature = "uac2")), allow(dead_code))]
#[derive(Clone, Default)]
pub(crate) struct UsbReconnectState {
    pub(crate) target: Option<UsbReconnectTarget>,
    pub(crate) revision: u64,
    /// Ticket captured by this engine, even when a retry hasn't armed it yet.
    pub(crate) captured_idle_ticket: Option<u64>,
}

#[cfg_attr(not(all(target_os = "android", feature = "uac2")), allow(dead_code))]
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

    pub(crate) fn set_device_target(&mut self, device_name: Option<String>, cancel: bool) {
        if cancel {
            if self.target.is_some() {
                self.replace(Some(UsbReconnectTarget::Cancelled(self.idle_ticket())));
            }
        } else {
            self.replace(device_name.map(UsbReconnectTarget::Device));
        }
    }
}

const PENDING_VOLUME_NONE: u32 = 0xFFFF_FFFF;

/// Mutable state owned by one engine handle.
///
/// Keeping this in a normal object (rather than process-global statics) means
/// two engines cannot leak saved volume, DSD context, pending settings, or USB
/// reconnect intent into each other.
pub struct EngineState {
    dsd_output_mode: AtomicU8,
    current_dsd_track_rate: AtomicU32,
    current_dsd_source_channels: AtomicU32,
    dsd_context_generation: AtomicU32,
    dsd_context_lock: Mutex<()>,
    pending_volume: AtomicU32,
    last_volume: AtomicU32,
    crossfade_pins_output_rate: AtomicBool,
    output_settings: Mutex<OutputSettings>,
    last_dsd_native_failure: Mutex<Option<String>>,
    dap_bit_perfect_enabled: AtomicBool,
    tuning_432hz_enabled: AtomicBool,
    usb_reconnect_target: Mutex<UsbReconnectState>,
}

impl Default for EngineState {
    fn default() -> Self {
        Self {
            dsd_output_mode: AtomicU8::new(dsd_mode_to_u8(DsdOutputMode::Auto)),
            current_dsd_track_rate: AtomicU32::new(0),
            current_dsd_source_channels: AtomicU32::new(0),
            dsd_context_generation: AtomicU32::new(0),
            dsd_context_lock: Mutex::new(()),
            pending_volume: AtomicU32::new(PENDING_VOLUME_NONE),
            last_volume: AtomicU32::new(1.0f32.to_bits()),
            crossfade_pins_output_rate: AtomicBool::new(false),
            output_settings: Mutex::new(OutputSettings::default()),
            last_dsd_native_failure: Mutex::new(None),
            dap_bit_perfect_enabled: AtomicBool::new(true),
            tuning_432hz_enabled: AtomicBool::new(false),
            usb_reconnect_target: Mutex::new(UsbReconnectState::default()),
        }
    }
}

impl EngineState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_dsd_output_mode(&self) -> DsdOutputMode {
        dsd_mode_from_u8(self.dsd_output_mode.load(Ordering::Relaxed))
    }

    pub fn set_dsd_output_mode(&self, mode: DsdOutputMode) {
        self.dsd_output_mode
            .store(dsd_mode_to_u8(mode), Ordering::Relaxed);
    }

    pub fn dap_bit_perfect_enabled(&self) -> bool {
        self.dap_bit_perfect_enabled.load(Ordering::Relaxed)
    }

    pub fn set_dap_bit_perfect_enabled(&self, enabled: bool) {
        self.dap_bit_perfect_enabled
            .store(enabled, Ordering::Relaxed);
    }

    pub fn tuning_432hz_enabled(&self) -> bool {
        self.tuning_432hz_enabled.load(Ordering::Relaxed)
    }

    pub fn set_tuning_432hz_enabled(&self, enabled: bool) {
        self.tuning_432hz_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn effective_dsd_output_mode(&self, requested: DsdOutputMode) -> DsdOutputMode {
        let dsd_rate = self
            .current_dsd_track_rate()
            .and_then(DsdRate::from_sample_rate);
        self.effective_dsd_output_mode_for_rate_and_channels(
            requested,
            dsd_rate,
            self.current_dsd_source_channels(),
        )
    }

    pub fn effective_dsd_output_mode_for_rate(
        &self,
        requested: DsdOutputMode,
        dsd_rate: Option<DsdRate>,
    ) -> DsdOutputMode {
        self.effective_dsd_output_mode_for_rate_and_channels(requested, dsd_rate, None)
    }

    pub fn effective_dsd_output_mode_for_rate_and_channels(
        &self,
        requested: DsdOutputMode,
        dsd_rate: Option<DsdRate>,
        source_channels: Option<u16>,
    ) -> DsdOutputMode {
        effective_dsd_output_mode_with_dap(
            requested,
            dsd_rate,
            source_channels,
            self.dap_bit_perfect_enabled(),
        )
    }

    pub fn set_dsd_track_rate(&self, rate: u32) {
        let _guard = self.dsd_context_lock.lock();
        self.current_dsd_track_rate.store(rate, Ordering::Relaxed);
        self.dsd_context_generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn last_dsd_native_failure(&self) -> Option<String> {
        self.last_dsd_native_failure.lock().clone()
    }

    pub fn clear_dsd_native_failure(&self) {
        *self.last_dsd_native_failure.lock() = None;
    }

    pub fn record_dsd_native_failure(&self, error: &str) {
        let reason = error
            .strip_prefix("DSD_NATIVE_FALLBACK:")
            .unwrap_or(error)
            .to_string();
        *self.last_dsd_native_failure.lock() = Some(reason);
    }

    pub fn clear_dsd_track_rate(&self) {
        let _guard = self.dsd_context_lock.lock();
        self.clear_dsd_context_locked();
    }

    fn clear_dsd_context_locked(&self) {
        self.current_dsd_track_rate.store(0, Ordering::Relaxed);
        self.current_dsd_source_channels.store(0, Ordering::Relaxed);
        self.dsd_context_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Retire the DSD negotiation context only if no newer track claimed it.
    pub fn clear_dsd_context_if_generation(&self, expected: u32) -> bool {
        let _guard = self.dsd_context_lock.lock();
        if self.dsd_context_generation.load(Ordering::Acquire) != expected {
            return false;
        }
        self.clear_dsd_context_locked();
        true
    }

    /// Context used while selecting an output for a prospective track. Runtime
    /// metadata on a reused handle is refreshed only after command submission,
    /// and the generation advances only once the new context is committed.
    pub(crate) fn stage_dsd_context(&self, track: Option<(u32, u16)>) -> DsdContextChange<'_> {
        let _guard = self.dsd_context_lock.lock();
        let (rate, channels) = track.unwrap_or_default();
        let previous_rate = self.current_dsd_track_rate.swap(rate, Ordering::Relaxed);
        let previous_channels = self
            .current_dsd_source_channels
            .swap(u32::from(channels), Ordering::Relaxed);
        DsdContextChange {
            state: self,
            previous_rate,
            previous_channels,
            generation: self.dsd_context_generation.load(Ordering::Acquire),
        }
    }

    pub fn dsd_context_generation(&self) -> u32 {
        self.dsd_context_generation.load(Ordering::Acquire)
    }

    pub fn current_dsd_track_rate(&self) -> Option<u32> {
        let rate = self.current_dsd_track_rate.load(Ordering::Relaxed);
        if rate > 0 {
            Some(rate)
        } else {
            None
        }
    }

    pub fn set_dsd_source_channels(&self, channels: u16) {
        let _guard = self.dsd_context_lock.lock();
        self.current_dsd_source_channels
            .store(u32::from(channels), Ordering::Relaxed);
        self.dsd_context_generation.fetch_add(1, Ordering::AcqRel);
    }

    pub fn current_dsd_source_channels(&self) -> Option<u16> {
        match self.current_dsd_source_channels.load(Ordering::Relaxed) {
            0 => None,
            channels => u16::try_from(channels).ok(),
        }
    }

    pub fn set_pending_volume(&self, volume: f32) {
        self.last_volume.store(volume.to_bits(), Ordering::Relaxed);
        self.pending_volume
            .store(volume.to_bits(), Ordering::Relaxed);
    }

    pub fn take_pending_volume(&self) -> Option<f32> {
        let bits = self
            .pending_volume
            .swap(PENDING_VOLUME_NONE, Ordering::Relaxed);
        (bits != PENDING_VOLUME_NONE).then(|| f32::from_bits(bits))
    }

    pub fn last_volume(&self) -> f32 {
        f32::from_bits(self.last_volume.load(Ordering::Relaxed))
    }

    pub fn set_pending_crossfade(&self, enabled: bool, duration_secs: f32) {
        self.output_settings
            .lock()
            .crossfade
            .set((enabled, duration_secs));
    }

    pub fn set_pending_crossfade_curve(&self, curve: CrossfadeCurve) {
        self.output_settings.lock().crossfade_curve.set(curve);
    }

    pub fn take_pending_crossfade(&self) -> Option<(bool, f32, CrossfadeCurve)> {
        let mut settings = self.output_settings.lock();
        let (enabled, duration_secs) = settings.crossfade.take_pending()?;
        let curve = settings
            .crossfade_curve
            .take_pending()
            .unwrap_or(CrossfadeCurve::EqualPower);
        Some((enabled, duration_secs, curve))
    }

    pub fn set_pending_equalizer(&self, enabled: bool, preamp_db: f32, specs: Vec<EqBandSpec>) {
        self.output_settings
            .lock()
            .equalizer
            .set((enabled, preamp_db, specs));
    }

    pub fn take_pending_equalizer(&self) -> Option<(bool, f32, Vec<EqBandSpec>)> {
        self.output_settings.lock().equalizer.take_pending()
    }

    pub fn set_pending_crossfeed(&self, level: u8) {
        self.output_settings.lock().crossfeed.set(level);
    }

    pub fn take_pending_crossfeed(&self) -> Option<u8> {
        self.output_settings.lock().crossfeed.take_pending()
    }

    pub(crate) fn restore_output_settings(&self, handle: &AudioEngineHandle) -> Result<(), String> {
        handle.set_volume(
            self.take_pending_volume()
                .unwrap_or_else(|| self.last_volume()),
        )?;
        let mut settings = self.output_settings.lock();
        settings.reapply(handle)?;
        if let Some((enabled, _)) = settings.crossfade.value {
            self.set_crossfade_pins_output_rate(enabled);
        }
        Ok(())
    }

    pub fn crossfade_pins_output_rate(&self) -> bool {
        self.crossfade_pins_output_rate.load(Ordering::Relaxed)
    }

    pub fn set_crossfade_pins_output_rate(&self, enabled: bool) {
        self.crossfade_pins_output_rate
            .store(enabled, Ordering::Relaxed);
    }

    pub(crate) fn usb_reconnect_snapshot(&self) -> UsbReconnectState {
        self.usb_reconnect_target.lock().clone()
    }

    #[cfg_attr(not(all(target_os = "android", feature = "uac2")), allow(dead_code))]
    pub(crate) fn with_usb_reconnect_target<T>(
        &self,
        f: impl FnOnce(&mut UsbReconnectState) -> T,
    ) -> T {
        f(&mut self.usb_reconnect_target.lock())
    }

    pub(crate) fn armed_usb_idle_resume(&self) -> Option<u64> {
        self.usb_reconnect_target.lock().idle_ticket()
    }
}

pub(crate) struct DsdContextChange<'a> {
    state: &'a EngineState,
    previous_rate: u32,
    previous_channels: u32,
    generation: u32,
}

impl DsdContextChange<'_> {
    pub(crate) fn commit(self) {
        let _guard = self.state.dsd_context_lock.lock();
        if self.state.dsd_context_generation.load(Ordering::Acquire) == self.generation {
            self.state
                .dsd_context_generation
                .fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Return true when the negotiated context was cleared so the caller can
    /// retire the corresponding runtime metadata on a replacement output.
    pub(crate) fn rollback(self, previous_output_retained: bool) -> bool {
        if !previous_output_retained {
            return self.state.clear_dsd_context_if_generation(self.generation);
        }
        let _guard = self.state.dsd_context_lock.lock();
        if self.state.dsd_context_generation.load(Ordering::Acquire) == self.generation {
            self.state
                .current_dsd_track_rate
                .store(self.previous_rate, Ordering::Relaxed);
            self.state
                .current_dsd_source_channels
                .store(self.previous_channels, Ordering::Relaxed);
        }
        false
    }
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

/// Pure DSD policy helper retained for callers that only have the track format.
/// Engines use [`EngineState::effective_dsd_output_mode`] so the configured
/// DAP bit-perfect mode is honoured on Android.
pub fn effective_dsd_output_mode_for_rate_and_channels(
    requested: DsdOutputMode,
    dsd_rate: Option<DsdRate>,
    source_channels: Option<u16>,
) -> DsdOutputMode {
    effective_dsd_output_mode_with_dap(requested, dsd_rate, source_channels, true)
}

fn effective_dsd_output_mode_with_dap(
    requested: DsdOutputMode,
    dsd_rate: Option<DsdRate>,
    source_channels: Option<u16>,
    dap_bit_perfect_enabled: bool,
) -> DsdOutputMode {
    #[cfg(not(target_os = "android"))]
    let _ = dap_bit_perfect_enabled;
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
                if dap_bit_perfect_enabled {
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
    if !(dap_bit_perfect_enabled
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

/// Convenience constructor for code that needs the shared state behind an
/// explicit handle. The state is not a process singleton.
pub fn new_engine_state() -> Arc<EngineState> {
    Arc::new(EngineState::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_crossfade_round_trip() {
        let state = EngineState::new();
        state.set_pending_crossfade(true, 2.5);
        state.set_pending_crossfade_curve(CrossfadeCurve::Linear);
        assert_eq!(
            state.take_pending_crossfade(),
            Some((true, 2.5, CrossfadeCurve::Linear))
        );
        assert_eq!(state.take_pending_crossfade(), None);
    }

    #[test]
    fn pending_equalizer_round_trip() {
        let state = EngineState::new();
        let specs = vec![EqBandSpec {
            band_type: crate::audio::equalizer::EqBandType::Peaking,
            freq_hz: 1000.0,
            gain_db: 3.0,
            q: 1.2,
        }];
        state.set_pending_equalizer(true, -1.0, specs);
        let (enabled, preamp_db, bands) = state.take_pending_equalizer().expect("pending eq");
        assert!(enabled);
        assert_eq!(preamp_db, -1.0);
        assert_eq!(bands.len(), 1);
        assert_eq!(bands[0].freq_hz, 1000.0);
        assert!(state.take_pending_equalizer().is_none());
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
        let state = EngineState::new();
        state.set_pending_volume(0.25);
        assert_eq!(state.take_pending_volume(), Some(0.25));
        assert_eq!(state.take_pending_volume(), None);
        assert_eq!(state.last_volume(), 0.25);
    }

    #[test]
    fn dsd_output_mode_labels_distinguish_request_from_delivery() {
        assert_eq!(dsd_output_mode_label(DsdOutputMode::PcmDecimation), "pcm");
        assert_eq!(dsd_output_mode_label(DsdOutputMode::Dop), "dop");
        assert_eq!(dsd_output_mode_label(DsdOutputMode::Native), "native");
        assert_eq!(dsd_output_mode_label(DsdOutputMode::Auto), "auto");
    }

    #[test]
    fn two_engine_states_do_not_share_saved_settings_or_dsd_context() {
        let first = EngineState::new();
        let second = EngineState::new();
        first.set_volume_pending_for_test(0.25);
        first.set_dsd_output_mode(DsdOutputMode::Native);
        first.set_dsd_track_rate(2_822_400);

        assert_eq!(second.last_volume(), 1.0);
        assert_eq!(second.current_dsd_output_mode(), DsdOutputMode::Auto);
        assert_eq!(second.current_dsd_track_rate(), None);
    }

    impl EngineState {
        fn set_volume_pending_for_test(&self, volume: f32) {
            self.set_pending_volume(volume);
        }
    }
}
