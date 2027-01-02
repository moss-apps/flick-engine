//! Direct USB reconnect and paused-output idle-resume guards.
//!
//! The engine handle owns the reconnect target; hosts decide when to arm an
//! idle resume or initiate a reconnect. Android + UAC2 is the only platform
//! with live USB session ownership, so the other builds preserve the same API
//! as no-ops or explicit unavailability.

use crate::audio::engine::AudioEngineHandle;
use crate::engine::FlickEngine;
use crate::playback::error::PlaybackError;

#[cfg(all(target_os = "android", feature = "uac2"))]
use crate::state::UsbReconnectTarget;

impl FlickEngine {
    /// Install or clear the host's reconnect intent for the next play.
    ///
    /// `cancel = true` converts an existing request into a cancellation token
    /// and preserves an idle-resume ticket for the later finish call.
    pub fn set_usb_reconnect_target(&self, device_name: Option<String>, cancel: bool) {
        #[cfg(all(target_os = "android", feature = "uac2"))]
        self.engine_state().with_usb_reconnect_target(|target| {
            if !self.is_released() {
                target.set_device_target(device_name, cancel);
            }
        });
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        let _ = (device_name, cancel);
    }

    /// The armed idle-resume ticket, if any.
    pub fn armed_usb_idle_resume(&self) -> Option<u64> {
        self.engine_state().armed_usb_idle_resume()
    }

    /// Whether this engine owns a direct USB idle session waiting to be resumed.
    pub fn has_usb_idle_resume(&self) -> bool {
        #[cfg(all(target_os = "android", feature = "uac2"))]
        {
            !self.is_released()
                && self
                    .engine_state()
                    .with_usb_reconnect_target(|target| target.captured_idle_ticket)
                    .is_some_and(crate::uac2::owns_usb_idle_resume)
        }
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        {
            false
        }
    }

    /// Release a genuinely paused direct USB output, keeping the registered DAC.
    /// Returns a ticket that cannot be reused after USB registration changes.
    pub fn release_paused_usb_output(&self) -> Result<Option<u64>, PlaybackError> {
        let _transition = self.lock_transition()?;
        #[cfg(all(target_os = "android", feature = "uac2"))]
        {
            use crate::audio::commands::PlaybackState;
            let manager = self.manager();
            let is_paused_usb = |handle: &AudioEngineHandle| {
                handle.state() == PlaybackState::Paused && handle.output_runtime().direct_usb_active
            };
            let Some(output) = manager
                .read_rust_handle(|handle| is_paused_usb(handle).then(|| handle.instance_token()))
                .flatten()
            else {
                return Ok(None);
            };
            let Some(ticket) = crate::uac2::capture_usb_idle_resume().map_err(|error| {
                PlaybackError::from_engine_message("capture USB idle resume", error)
            })?
            else {
                return Ok(None);
            };
            match manager.shutdown_if(|handle| {
                handle
                    .is_some_and(|handle| handle.matches_instance(&output) && is_paused_usb(handle))
            }) {
                Ok(true) => {}
                Ok(false) => {
                    crate::uac2::forget_usb_idle_resume(ticket);
                    return Ok(None);
                }
                Err(error) if manager.is_rust_initialized() => {
                    crate::uac2::forget_usb_idle_resume(ticket);
                    return Err(PlaybackError::from_engine_message(
                        "release paused USB output",
                        error,
                    ));
                }
                Err(error) => {
                    // The manager detached the handle before teardown failed.
                    log::error!("Direct USB idle output teardown failed: {error}");
                }
            }
            self.engine_state()
                .with_usb_reconnect_target(|target| target.captured_idle_ticket = Some(ticket));
            Ok(Some(ticket))
        }
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        Ok(None)
    }

    /// Guard the next play through both engine negotiation and decoder startup.
    pub fn arm_usb_idle_resume(&self, ticket: u64) -> Result<(), PlaybackError> {
        let _transition = self.lock_transition()?;
        #[cfg(all(target_os = "android", feature = "uac2"))]
        {
            // USB negotiation reads the reconnect target while holding the USB
            // state lock. Never hold the target lock while reading USB ownership.
            let owned = crate::uac2::owns_usb_idle_resume(ticket);
            let mut armed = false;
            self.engine_state().with_usb_reconnect_target(|target| {
                if target.target.is_some() || target.captured_idle_ticket != Some(ticket) || !owned
                {
                    return;
                }
                target.replace(Some(UsbReconnectTarget::Idle(ticket)));
                armed = true;
            });
            if !armed {
                return Err(PlaybackError::UsbDisconnected(
                    "The paused USB DAC is no longer available".into(),
                ));
            }
            Ok(())
        }
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        {
            let _ = ticket;
            Err(PlaybackError::OutputUnavailable(
                "Direct USB idle resume is unavailable".into(),
            ))
        }
    }

    /// Close a failed reopen without releasing the DAC. A successful play retires
    /// the ticket; cancellation remains armed until any provisional output closes.
    pub fn finish_usb_idle_resume(&self, ticket: u64, started: bool) -> Result<(), PlaybackError> {
        let _transition = self.lock_transition()?;
        #[cfg(all(target_os = "android", feature = "uac2"))]
        {
            if self.armed_usb_idle_resume() != Some(ticket) {
                return Ok(());
            }
            let result = if started {
                crate::uac2::forget_usb_idle_resume(ticket);
                Ok(())
            } else {
                self.manager()
                    .shutdown_if(|_| self.armed_usb_idle_resume() == Some(ticket))
                    .map(|_| ())
                    .map_err(|error| {
                        PlaybackError::from_engine_message("close USB idle resume", error)
                    })
            };
            self.engine_state().with_usb_reconnect_target(|target| {
                target.clear_idle_ticket(ticket);
                if started && target.captured_idle_ticket == Some(ticket) {
                    target.captured_idle_ticket = None;
                }
            });
            result
        }
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        {
            let _ = (ticket, started);
            Ok(())
        }
    }

    /// Guard a play submission through the active direct USB reconnect target.
    /// The callback must only submit the command; await completion separately.
    pub fn start_guarded_play<T>(
        &self,
        start: impl FnOnce(&AudioEngineHandle) -> Result<T, String>,
    ) -> Result<T, PlaybackError> {
        let request = UsbPlayRequest::capture(self)?;
        let _transition = self.lock_transition()?;
        request.start(self, |handle| start(handle))
    }
}

/// Snapshot the request before probing so a replacement or cancellation during
/// preparation cannot authorize a play against a different request.
pub(crate) struct UsbPlayRequest {
    #[cfg_attr(not(all(target_os = "android", feature = "uac2")), allow(dead_code))]
    snapshot: crate::state::UsbReconnectState,
}

impl UsbPlayRequest {
    pub(crate) fn capture(engine: &FlickEngine) -> Result<Self, PlaybackError> {
        engine.ensure_active()?;
        let request = Self {
            snapshot: engine.engine_state().usb_reconnect_snapshot(),
        };
        request.check_current(engine)?;
        Ok(request)
    }

    pub(crate) fn check_current(&self, engine: &FlickEngine) -> Result<(), PlaybackError> {
        engine.ensure_active()?;
        #[cfg(all(target_os = "android", feature = "uac2"))]
        if engine
            .engine_state()
            .with_usb_reconnect_target(|target| target.revision != self.snapshot.revision)
            || matches!(self.snapshot.target, Some(UsbReconnectTarget::Cancelled(_)))
        {
            return Err(PlaybackError::UsbRequestCancelled(
                "Direct USB playback request was cancelled".into(),
            ));
        }
        Ok(())
    }

    /// The caller holds the engine's transition lock through submission.
    pub(crate) fn start<T>(
        &self,
        engine: &FlickEngine,
        start: impl FnOnce(&mut AudioEngineHandle) -> Result<T, String>,
    ) -> Result<T, PlaybackError> {
        #[cfg(all(target_os = "android", feature = "uac2"))]
        {
            self.check_current(engine)?;
            // Finish USB readback before taking the manager or target lock.
            let start_if_current = || {
                engine.manager().with_rust_handle_mut(|handle| {
                    // Keep cancellation ordered with the enqueue itself.
                    engine.engine_state().with_usb_reconnect_target(|current| {
                        if current.revision != self.snapshot.revision {
                            return Err("Direct USB playback request was cancelled".into());
                        }
                        if current.target.is_some() && !handle.output_runtime().direct_usb_active {
                            return Err("Direct USB resume refused a managed output".into());
                        }
                        start(handle)
                    })
                })
            };
            let result = match self.snapshot.target.as_ref() {
                None => start_if_current(),
                Some(UsbReconnectTarget::Cancelled(_)) => {
                    Err("Direct USB reconnect was cancelled".into())
                }
                Some(UsbReconnectTarget::Device(device)) => {
                    crate::uac2::with_live_usb_reconnect(device, start_if_current)
                }
                Some(UsbReconnectTarget::Idle(ticket)) => {
                    crate::uac2::with_live_usb_idle_resume(*ticket, start_if_current)
                }
            };
            result.map_err(|error| {
                self.check_current(engine)
                    .err()
                    .unwrap_or_else(|| PlaybackError::from_engine_message("audio play", error))
            })
        }
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        {
            engine
                .manager()
                .with_rust_handle_mut(start)
                .map_err(|error| PlaybackError::from_engine_message("audio play", error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacing_a_reconnect_request_for_the_same_device_invalidates_the_old_request() {
        use crate::state::{UsbReconnectState, UsbReconnectTarget};

        let mut state = UsbReconnectState::default();
        state.replace(Some(UsbReconnectTarget::Device("dac".into())));
        let old = state.clone();
        state.replace(Some(UsbReconnectTarget::Device("dac".into())));
        assert!(state.target == old.target);
        assert_ne!(state.revision, old.revision);
    }

    #[test]
    fn finishing_an_old_idle_ticket_preserves_a_replacement() {
        use crate::state::{UsbReconnectState, UsbReconnectTarget};

        let mut state = UsbReconnectState::default();
        state.replace(Some(UsbReconnectTarget::Idle(1)));
        state.set_device_target(None, true);
        assert!(matches!(
            state.target,
            Some(UsbReconnectTarget::Cancelled(Some(1)))
        ));
        assert_eq!(state.idle_ticket(), Some(1));
        state.replace(Some(UsbReconnectTarget::Idle(2)));
        state.clear_idle_ticket(1);
        assert_eq!(state.idle_ticket(), Some(2));
        state.clear_idle_ticket(2);
        assert_eq!(state.idle_ticket(), None);
    }

    #[test]
    fn non_initialized_guarded_play_reports_engine_not_initialized() {
        let engine = FlickEngine::new();
        assert!(matches!(
            engine.start_guarded_play(|_| Ok(())),
            Err(PlaybackError::EngineNotInitialized)
        ));
    }

    #[test]
    fn idle_resume_is_unavailable_off_android() {
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        {
            let engine = FlickEngine::new();
            assert!(matches!(
                engine.arm_usb_idle_resume(7),
                Err(PlaybackError::OutputUnavailable(_))
            ));
            assert_eq!(engine.release_paused_usb_output().unwrap(), None);
            assert_eq!(engine.armed_usb_idle_resume(), None);
            assert!(!engine.has_usb_idle_resume());
        }
    }
}
