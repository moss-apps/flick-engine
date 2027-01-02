//! Public owned engine handle and lifecycle.
//!
//! [`FlickEngine`] is the explicit engine object hosts create, configure, use
//! and release. Playback state is owned by that object. One engine at a time
//! may reserve local playback output in the process.

use crate::audio::decoder::{
    plausible_sample_rate, MAX_PLAUSIBLE_SAMPLE_RATE, MIN_PLAUSIBLE_SAMPLE_RATE,
};
use crate::audio::dsd_engine::dsd::DsdOutputMode;
use crate::audio::engine::AudioApiPreference;
use crate::audio::manager::EngineManager;
use crate::playback::error::PlaybackError;
use crate::state::EngineState;
use parking_lot::{Mutex, MutexGuard};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Configuration applied when an engine is created or reconfigured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineConfig {
    /// Preferred rate for ordinary PCM tracks. `None` follows the source rate.
    /// Platform routing may choose a different rate. DSD uses its own policy.
    pub preferred_sample_rate: Option<u32>,
    pub high_res_mode: bool,
    pub dap_bit_perfect: bool,
    pub audio_api_preference: AudioApiPreference,
    pub dsd_output_mode: DsdOutputMode,
    pub repeat_one: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            preferred_sample_rate: None,
            high_res_mode: false,
            dap_bit_perfect: true,
            audio_api_preference: AudioApiPreference::Auto,
            dsd_output_mode: DsdOutputMode::Auto,
            repeat_one: false,
        }
    }
}

impl EngineConfig {
    fn validate(&self) -> Result<(), PlaybackError> {
        if self
            .preferred_sample_rate
            .is_some_and(|rate| !plausible_sample_rate(rate))
        {
            return Err(PlaybackError::InvalidConfiguration(format!(
                "preferred PCM sample rate must be {MIN_PLAUSIBLE_SAMPLE_RATE}–{MAX_PLAUSIBLE_SAMPLE_RATE} Hz"
            )));
        }
        Ok(())
    }
}

static SHARED_ENGINE: Mutex<Option<FlickEngine>> = Mutex::new(None);

struct EngineContext {
    state: Arc<EngineState>,
    manager: EngineManager,
    transition: Mutex<()>,
    released: AtomicBool,
    config: Mutex<EngineConfig>,
}

impl EngineContext {
    fn new(config: EngineConfig) -> Arc<Self> {
        let state = Arc::new(EngineState::new());
        state.set_dsd_output_mode(config.dsd_output_mode);
        let manager = EngineManager::with_state(Arc::clone(&state));
        manager.set_high_res_mode(config.high_res_mode);
        manager.set_audio_api_preference(config.audio_api_preference);
        manager.set_dap_bit_perfect_enabled(config.dap_bit_perfect);
        // No handle exists yet, so repeat-one is only retained for the first
        // engine install and cannot fail here.
        let _ = manager.set_repeat_one(config.repeat_one);
        Arc::new(Self {
            state,
            manager,
            transition: Mutex::new(()),
            released: AtomicBool::new(false),
            config: Mutex::new(config),
        })
    }
}

/// Owned public engine handle.
///
/// Clones share the same engine and release lease. Commands sent after
/// [`FlickEngine::release`] return [`PlaybackError::EngineReleased`].
#[derive(Clone)]
pub struct FlickEngine {
    context: Arc<EngineContext>,
}

impl fmt::Debug for FlickEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlickEngine")
            .field("config", &*self.context.config.lock())
            .field("released", &self.is_released())
            .finish()
    }
}

impl Default for FlickEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl FlickEngine {
    /// Create an isolated handle that reserves output on its first output
    /// negotiation or initialization.
    pub fn new() -> Self {
        Self {
            context: EngineContext::new(EngineConfig::default()),
        }
    }

    /// Clone the process-wide convenience engine. It reserves output on first
    /// use. After release, the next call creates a fresh convenience engine.
    pub fn shared() -> Self {
        let mut shared = SHARED_ENGINE.lock();
        if shared.as_ref().is_some_and(Self::is_released) {
            *shared = None;
        }
        shared.get_or_insert_with(Self::new).clone()
    }

    /// Create an engine and reserve local playback output immediately.
    pub fn create(config: EngineConfig) -> Result<Self, PlaybackError> {
        config.validate()?;
        let engine = Self {
            context: EngineContext::new(config),
        };
        engine.claim_output()?;
        Ok(engine)
    }

    /// Apply a new configuration to this engine handle. Output preferences
    /// take effect on the next negotiation; repeat-one applies to live output.
    pub fn configure(&self, config: &EngineConfig) -> Result<(), PlaybackError> {
        let _transition = self.lock_transition()?;
        config.validate()?;
        // Submit the only fallible change before publishing the new settings.
        let manager = self.manager();
        manager
            .set_repeat_one(config.repeat_one)
            .map_err(|error| PlaybackError::from_engine_message("configure repeat one", error))?;
        manager.set_high_res_mode(config.high_res_mode);
        manager.set_audio_api_preference(config.audio_api_preference);
        manager.set_dap_bit_perfect_enabled(config.dap_bit_perfect);
        self.engine_state()
            .set_dsd_output_mode(config.dsd_output_mode);
        *self.context.config.lock() = config.clone();
        Ok(())
    }

    pub fn set_repeat_one(&self, enabled: bool) -> Result<(), PlaybackError> {
        let _transition = self.lock_transition()?;
        self.manager()
            .set_repeat_one(enabled)
            .map_err(|error| PlaybackError::from_engine_message("set repeat one", error))?;
        self.context.config.lock().repeat_one = enabled;
        Ok(())
    }

    /// Current configuration snapshot.
    pub fn config(&self) -> EngineConfig {
        self.context.config.lock().clone()
    }

    /// True once [`FlickEngine::release`] has been called.
    pub fn is_released(&self) -> bool {
        self.context.released.load(Ordering::Acquire)
    }

    /// Shut down the live output and permanently retire this handle. The
    /// process-wide single-active lease is freed, so a later
    /// [`FlickEngine::create`] may succeed.
    pub fn release(&self) -> Result<(), PlaybackError> {
        let _transition = self.context.transition.lock();
        if self.context.released.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let result = self
            .manager()
            .shutdown()
            .map_err(|error| PlaybackError::from_engine_message("audio release", error));
        self.engine_state().clear_dsd_track_rate();
        result
    }

    pub(crate) fn ensure_active(&self) -> Result<(), PlaybackError> {
        if self.is_released() {
            Err(PlaybackError::EngineReleased)
        } else {
            Ok(())
        }
    }

    pub(crate) fn engine_state(&self) -> &EngineState {
        &self.context.state
    }

    pub(crate) fn manager(&self) -> &EngineManager {
        &self.context.manager
    }

    pub(crate) fn lock_transition(&self) -> Result<MutexGuard<'_, ()>, PlaybackError> {
        let guard = self.context.transition.lock();
        self.ensure_active()?;
        Ok(guard)
    }

    /// The caller holds the transition lock unless this engine is still being
    /// constructed and is private to the caller.
    pub(crate) fn claim_output(&self) -> Result<(), PlaybackError> {
        if self.manager().try_claim_output() {
            Ok(())
        } else {
            Err(PlaybackError::EngineAlreadyActive)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::engine::AudioEngineHandle;

    #[test]
    fn failed_live_configuration_preserves_previous_policy() {
        let engine = FlickEngine::new();
        let (output, commands) = AudioEngineHandle::without_output_for_test(48_000);
        engine
            .manager()
            .install_rust_handle(output, |_| ())
            .unwrap();
        drop(commands);
        let before = engine.config();
        assert!(matches!(
            engine.configure(&EngineConfig {
                preferred_sample_rate: Some(96_000),
                high_res_mode: true,
                dap_bit_perfect: false,
                audio_api_preference: AudioApiPreference::OpenSLES,
                dsd_output_mode: DsdOutputMode::Native,
                repeat_one: true,
            }),
            Err(PlaybackError::OutputUnavailable(_))
        ));
        assert_eq!(engine.config(), before);
        assert!(!engine.manager().is_high_res_mode_enabled());
        assert!(engine.manager().get_dap_bit_perfect_enabled());
        assert_eq!(
            engine.manager().get_audio_api_preference(),
            AudioApiPreference::Auto
        );
        assert!(!engine.manager().is_repeat_one());
        assert_eq!(engine.diagnostics().requested_dsd_mode, "auto");
    }
}
