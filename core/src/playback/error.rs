//! Typed playback errors for engine orchestration.
//!
//! Host adapters can map these variants to their own user-facing error
//! presentation without parsing diagnostic strings.

use crate::audio::decoder::DecoderError;
use thiserror::Error;

/// A playback orchestration failure.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PlaybackError {
    #[error("invalid source: {0}")]
    InvalidSource(String),
    #[error("invalid playback position: {0}")]
    InvalidPosition(String),
    #[error("unsupported format: {0}")]
    UnsupportedFormat(String),
    #[error("decoder failure: {0}")]
    DecoderFailure(String),
    #[error("output unavailable: {0}")]
    OutputUnavailable(String),
    #[error("output negotiation failed: {0}")]
    NegotiationFailed(String),
    #[error("USB device disconnected: {0}")]
    UsbDisconnected(String),
    #[error("USB request cancelled: {0}")]
    UsbRequestCancelled(String),
    #[error("command timed out: {0}")]
    CommandTimeout(String),
    #[error("audio engine is not initialized")]
    EngineNotInitialized,
    #[error("an engine is already active in this process")]
    EngineAlreadyActive,
    #[error("audio engine handle has been released")]
    EngineReleased,
    #[error("invalid engine configuration: {0}")]
    InvalidConfiguration(String),
    #[error("internal playback error: {0}")]
    Internal(String),
}

impl PlaybackError {
    /// Map a decoder failure, preserving the distinction between an
    /// unsupported source and a decoder/runtime failure.
    pub fn from_decoder(context: impl AsRef<str>, error: DecoderError) -> Self {
        let context = context.as_ref();
        let with_context = |detail: String| {
            if context.is_empty() {
                detail
            } else {
                format!("{context}: {detail}")
            }
        };
        match error {
            DecoderError::UnsupportedFormat(detail) => {
                Self::UnsupportedFormat(with_context(detail))
            }
            DecoderError::NoAudioTrack => {
                Self::UnsupportedFormat(with_context("source has no audio track".into()))
            }
            DecoderError::IoError(error) => {
                Self::InvalidSource(with_context(format!("I/O error: {error}")))
            }
            DecoderError::DecodingFailed(detail) => Self::DecoderFailure(with_context(detail)),
            DecoderError::ResamplingFailed(detail) => Self::DecoderFailure(with_context(detail)),
        }
    }

    /// Map an error returned by the engine manager or engine handle.
    pub fn from_engine_message(context: impl Into<String>, message: impl Into<String>) -> Self {
        let context = context.into();
        let message = message.into();
        if message == "Rust audio engine is not initialized" {
            return Self::EngineNotInitialized;
        }
        let lower = message.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "direct usb playback request was cancelled" | "direct usb reconnect was cancelled"
        ) {
            return Self::UsbRequestCancelled(message);
        }
        if lower.contains("usb")
            && (lower.contains("no longer available")
                || lower.contains("no longer owns")
                || lower.contains("did not reopen the original dac")
                || lower.contains("refused a managed output")
                || lower.contains("is being released")
                || lower.contains("dac disconnected"))
        {
            return Self::UsbDisconnected(message);
        }
        if lower.contains("initialization skipped")
            || lower.contains("output unavailable")
            || lower.contains("direct usb idle resume is unavailable")
            || lower.contains("no default output device")
            || lower.contains("disconnected channel")
        {
            return Self::OutputUnavailable(message);
        }
        if context.is_empty() {
            Self::Internal(message)
        } else {
            Self::Internal(format!("{context}: {message}"))
        }
    }

    /// Map an output-negotiation failure.
    pub fn from_negotiation(message: impl Into<String>) -> Self {
        let message = message.into();
        let classified = Self::from_engine_message("", message.clone());
        match classified {
            Self::EngineNotInitialized
            | Self::UsbDisconnected(_)
            | Self::UsbRequestCancelled(_)
            | Self::OutputUnavailable(_) => classified,
            _ => Self::NegotiationFailed(message),
        }
    }
}

impl From<DecoderError> for PlaybackError {
    fn from(error: DecoderError) -> Self {
        Self::from_decoder("", error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_handle_maps_to_engine_not_initialized() {
        assert_eq!(
            PlaybackError::from_engine_message("play", "Rust audio engine is not initialized"),
            PlaybackError::EngineNotInitialized
        );
    }

    #[test]
    fn usb_cancellation_is_distinct_from_disconnect() {
        assert!(matches!(
            PlaybackError::from_engine_message("play", "Direct USB playback request was cancelled"),
            PlaybackError::UsbRequestCancelled(_)
        ));
        assert!(matches!(
            PlaybackError::from_negotiation("USB DSD output refused: USB DAC disconnected"),
            PlaybackError::UsbDisconnected(_)
        ));
        assert!(matches!(
            PlaybackError::from_negotiation("AudioTrack open was cancelled"),
            PlaybackError::NegotiationFailed(_)
        ));
    }

    #[test]
    fn unavailable_output_and_closed_command_channel_are_typed() {
        for message in [
            "No default output device",
            "Failed to send command: sending on a disconnected channel",
        ] {
            assert!(matches!(
                PlaybackError::from_engine_message("play", message),
                PlaybackError::OutputUnavailable(_)
            ));
        }
    }

    #[test]
    fn unsupported_decoder_format_stays_typed() {
        let error = PlaybackError::from(DecoderError::UnsupportedFormat("unknown codec".into()));
        assert!(
            matches!(error, PlaybackError::UnsupportedFormat(detail) if detail == "unknown codec")
        );
        assert!(matches!(
            PlaybackError::from(DecoderError::NoAudioTrack),
            PlaybackError::UnsupportedFormat(_)
        ));
    }
}
