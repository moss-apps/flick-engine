//! Direct USB reconnect and paused-output idle-resume guards.
//!
//! The engine owns the mechanisms; hosts decide when to arm an idle resume or
//! initiate a reconnect. Android + UAC2 is the only platform with live USB
//! session ownership, so the other builds preserve the same API as no-ops or
//! explicit unavailability.

use crate::audio::engine::AudioEngineHandle;
use crate::playback::error::PlaybackError;
use crate::state::ENGINE_MANAGER;

#[cfg(all(target_os = "android", feature = "uac2"))]
use crate::playback::OUTPUT_TRANSITION;
#[cfg(all(target_os = "android", feature = "uac2"))]
use crate::state::{UsbReconnectState, UsbReconnectTarget, USB_RECONNECT_TARGET};

/// Install or clear the host's reconnect intent for the next play.
///
/// `cancel = true` converts an existing request into a cancellation token and
/// preserves an idle-resume ticket for the later finish call.
pub fn set_usb_reconnect_target(device_name: Option<String>, cancel: bool) {
    #[cfg(all(target_os = "android", feature = "uac2"))]
    {
        crate::state::set_android_usb_reconnect_target(device_name, cancel);
    }
    #[cfg(not(all(target_os = "android", feature = "uac2")))]
    {
        let _ = (device_name, cancel);
    }
}

/// The armed idle-resume ticket, if any.
pub fn armed_usb_idle_resume() -> Option<u64> {
    #[cfg(all(target_os = "android", feature = "uac2"))]
    {
        crate::state::armed_usb_idle_resume()
    }
    #[cfg(not(all(target_os = "android", feature = "uac2")))]
    {
        None
    }
}

/// Whether a direct USB idle session is waiting to be resumed.
pub fn has_usb_idle_resume() -> bool {
    #[cfg(all(target_os = "android", feature = "uac2"))]
    {
        crate::uac2::has_usb_idle_resume()
    }
    #[cfg(not(all(target_os = "android", feature = "uac2")))]
    {
        false
    }
}

/// Release a genuinely paused direct USB output, keeping the registered DAC.
/// Returns a ticket that cannot be reused after USB registration changes.
pub fn release_paused_usb_output() -> Result<Option<u64>, PlaybackError> {
    #[cfg(all(target_os = "android", feature = "uac2"))]
    {
        use crate::audio::commands::PlaybackState;
        let _transition = OUTPUT_TRANSITION.lock();
        let is_paused_usb = |handle: &AudioEngineHandle| {
            handle.state() == PlaybackState::Paused && handle.output_runtime().direct_usb_active
        };
        let Some(output) = ENGINE_MANAGER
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
        match ENGINE_MANAGER.shutdown_if(|handle| {
            handle.is_some_and(|handle| handle.matches_instance(&output) && is_paused_usb(handle))
        }) {
            Ok(true) => Ok(Some(ticket)),
            Ok(false) => {
                crate::uac2::forget_usb_idle_resume(ticket);
                Ok(None)
            }
            Err(error) if ENGINE_MANAGER.is_rust_initialized() => {
                crate::uac2::forget_usb_idle_resume(ticket);
                Err(PlaybackError::from_engine_message(
                    "release paused USB output",
                    error,
                ))
            }
            Err(error) => {
                // The manager detached the handle before teardown failed.
                log::error!("Direct USB idle output teardown failed: {error}");
                Ok(Some(ticket))
            }
        }
    }
    #[cfg(not(all(target_os = "android", feature = "uac2")))]
    Ok(None)
}

/// Guard the next play through both engine negotiation and decoder startup.
pub fn arm_usb_idle_resume(ticket: u64) -> Result<(), PlaybackError> {
    #[cfg(all(target_os = "android", feature = "uac2"))]
    {
        // USB negotiation reads the reconnect target while holding the USB
        // state lock. Never hold the target lock while reading USB ownership.
        let owned = crate::uac2::owns_usb_idle_resume(ticket);
        let mut target = USB_RECONNECT_TARGET.lock();
        if target.target.is_some() || !owned {
            return Err(PlaybackError::UsbDisconnected(
                "The paused USB DAC is no longer available".into(),
            ));
        }
        target.replace(Some(UsbReconnectTarget::Idle(ticket)));
        return Ok(());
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
pub fn finish_usb_idle_resume(ticket: u64, started: bool) -> Result<(), PlaybackError> {
    #[cfg(all(target_os = "android", feature = "uac2"))]
    {
        let _transition = OUTPUT_TRANSITION.lock();
        if armed_usb_idle_resume() != Some(ticket) {
            return Ok(());
        }
        let result = if started {
            crate::uac2::forget_usb_idle_resume(ticket);
            Ok(())
        } else {
            ENGINE_MANAGER
                .shutdown_if(|_| armed_usb_idle_resume() == Some(ticket))
                .map(|_| ())
                .map_err(|error| PlaybackError::from_engine_message("close USB idle resume", error))
        };
        USB_RECONNECT_TARGET.lock().clear_idle_ticket(ticket);
        return result;
    }
    #[cfg(not(all(target_os = "android", feature = "uac2")))]
    {
        let _ = (ticket, started);
        Ok(())
    }
}

/// Snapshot the request before probing so a replacement or cancellation during
/// preparation cannot authorize a play against a different request.
pub(crate) struct UsbPlayRequest {
    #[cfg(all(target_os = "android", feature = "uac2"))]
    snapshot: UsbReconnectState,
}

impl UsbPlayRequest {
    pub(crate) fn capture() -> Result<Self, PlaybackError> {
        let request = Self {
            #[cfg(all(target_os = "android", feature = "uac2"))]
            snapshot: USB_RECONNECT_TARGET.lock().clone(),
        };
        request.check_current()?;
        Ok(request)
    }

    pub(crate) fn check_current(&self) -> Result<(), PlaybackError> {
        #[cfg(all(target_os = "android", feature = "uac2"))]
        if USB_RECONNECT_TARGET.lock().revision != self.snapshot.revision
            || matches!(self.snapshot.target, Some(UsbReconnectTarget::Cancelled(_)))
        {
            return Err(PlaybackError::UsbRequestCancelled(
                "Direct USB playback request was cancelled".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn start<T>(
        &self,
        start: impl FnOnce(&mut AudioEngineHandle) -> Result<T, String>,
    ) -> Result<T, PlaybackError> {
        #[cfg(all(target_os = "android", feature = "uac2"))]
        {
            self.check_current()?;
            // Finish USB readback before taking the manager or target lock.
            let start_if_current = || {
                ENGINE_MANAGER.with_rust_handle_mut(|handle| {
                    let current = USB_RECONNECT_TARGET.lock();
                    if current.revision != self.snapshot.revision {
                        return Err("Direct USB playback request was cancelled".into());
                    }
                    if current.target.is_some() && !handle.output_runtime().direct_usb_active {
                        return Err("Direct USB resume refused a managed output".into());
                    }
                    start(handle)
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
                self.check_current()
                    .err()
                    .unwrap_or_else(|| PlaybackError::from_engine_message("audio play", error))
            })
        }
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        {
            ENGINE_MANAGER
                .with_rust_handle_mut(start)
                .map_err(|error| PlaybackError::from_engine_message("audio play", error))
        }
    }
}

/// Guard a play submission through the active direct USB reconnect target.
pub fn start_guarded_play<T>(
    start: impl FnOnce(&AudioEngineHandle) -> Result<T, String>,
) -> Result<T, PlaybackError> {
    UsbPlayRequest::capture()?.start(|handle| start(handle))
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
        state.replace(Some(UsbReconnectTarget::Cancelled(Some(1))));
        assert_eq!(state.idle_ticket(), Some(1));
        state.replace(Some(UsbReconnectTarget::Idle(2)));
        state.clear_idle_ticket(1);
        assert_eq!(state.idle_ticket(), Some(2));
        state.clear_idle_ticket(2);
        assert_eq!(state.idle_ticket(), None);
    }

    #[test]
    fn non_initialized_guarded_play_reports_engine_not_initialized() {
        // Integration tests run in a fresh process with no engine configured.
        let result = start_guarded_play(|_| Ok(()));
        if crate::state::ENGINE_MANAGER.is_rust_initialized() {
            return;
        }
        assert!(matches!(result, Err(PlaybackError::EngineNotInitialized)));
    }

    #[test]
    fn idle_resume_is_unavailable_off_android() {
        #[cfg(not(all(target_os = "android", feature = "uac2")))]
        {
            assert!(matches!(
                arm_usb_idle_resume(7),
                Err(PlaybackError::OutputUnavailable(_))
            ));
            assert_eq!(release_paused_usb_output().unwrap(), None);
            assert_eq!(armed_usb_idle_resume(), None);
            assert!(!has_usb_idle_resume());
        }
    }
}
