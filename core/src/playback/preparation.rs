//! Source validation and decoder preparation.

use crate::audio::decoder::{probe_file, DecoderThread, PositionedProbe, ProbeResult};
use crate::audio::decoder_handle::{detect_file_type, DecoderHandle, FileType};
use crate::audio::dsd_engine::dsd::{DsdOutputMode, DsdRate};
use crate::audio::dsd_engine::format::open_dsd_decoder;
use crate::audio::dsd_engine::DsdDecoderThread;
use crate::audio::source::{AudioSource, PlaybackRange};
use crate::audio::wavpack_thread::{wavpack_pcm_sample_rate, WavpackDecoderThread};
use crate::engine::FlickEngine;
use crate::playback::error::PlaybackError;
use crate::playback::negotiation::verify_dsd_engine_rate;
use log::{info as log_info, warn as log_warn};
use std::collections::HashMap;
use std::path::Path;

/// Validate an optional seek position. Playback positions are relative to the
/// logical track range and must be finite and non-negative.
pub fn validate_play_position(position_secs: Option<f64>) -> Result<Option<f64>, PlaybackError> {
    if position_secs.is_some_and(|position| !position.is_finite() || position < 0.0) {
        return Err(PlaybackError::InvalidPosition(
            "Playback position must be finite and non-negative".into(),
        ));
    }
    Ok(position_secs)
}

/// Validate a logical track range.
pub fn validate_playback_range(
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> Result<PlaybackRange, PlaybackError> {
    PlaybackRange {
        start_secs: start_secs.unwrap_or(0.0),
        end_secs,
    }
    .validate()
    .map_err(PlaybackError::InvalidPosition)
}

/// Build and validate a local track range. CUE ranges are PCM-only.
pub fn playback_range_for_path(
    path: &Path,
    start_secs: Option<f64>,
    end_secs: Option<f64>,
) -> Result<PlaybackRange, PlaybackError> {
    let range = validate_playback_range(start_secs, end_secs)?;
    if range != PlaybackRange::default() {
        validate_range_for_type(range, &detect_file_type(path))?;
    }
    Ok(range)
}

fn validate_range_for_type(
    range: PlaybackRange,
    file_type: &FileType,
) -> Result<(), PlaybackError> {
    if range != PlaybackRange::default() && !matches!(file_type, FileType::Standard) {
        return Err(PlaybackError::UnsupportedFormat(
            "CUE playback ranges are not supported for DSD/WavPack sources".into(),
        ));
    }
    Ok(())
}

/// Probe a local PCM/standard source.
pub fn probe_local(path: &Path) -> Result<ProbeResult, PlaybackError> {
    probe_file(path).map_err(|error| {
        PlaybackError::from_decoder(format!("Failed to probe {}", path.display()), error)
    })
}

/// Probe a remote HTTP PCM stream.
pub fn probe_http_stream(
    url: &str,
    headers: HashMap<String, String>,
) -> Result<ProbeResult, PlaybackError> {
    crate::audio::decoder::probe_http(url, headers)
        .map_err(|error| PlaybackError::from_decoder("Failed to probe HTTP stream", error))
}

pub(crate) fn probe_dsd(path: &Path) -> Result<(DsdRate, u16), PlaybackError> {
    let decoder = open_dsd_decoder(path).map_err(|error| {
        PlaybackError::DecoderFailure(format!("Failed to probe DSD {}: {error}", path.display()))
    })?;
    let sample_rate = decoder.sample_rate();
    let rate = DsdRate::from_sample_rate(sample_rate).ok_or_else(|| {
        PlaybackError::UnsupportedFormat(format!("Unsupported DSD sample rate: {sample_rate}"))
    })?;
    Ok((rate, decoder.channels()))
}

/// Carry a single probe from output planning through decoder startup. Standard
/// sources keep the positioned reader open so neither probing nor seeking
/// needs to run during output negotiation. DSD and WavPack reopen on spawn.
pub(crate) enum ProbedTrack<'a> {
    Standard(Box<PositionedProbe>),
    WavPack {
        path: &'a Path,
        sample_rate: u32,
        position: Option<f64>,
    },
    Dsd {
        path: &'a Path,
        rate: DsdRate,
        channels: u16,
        position: Option<f64>,
    },
}

impl<'a> ProbedTrack<'a> {
    pub(crate) fn local(
        path: &'a Path,
        range: PlaybackRange,
        position: Option<f64>,
    ) -> Result<Self, PlaybackError> {
        let file_type = detect_file_type(path);
        validate_range_for_type(range, &file_type)?;
        match file_type {
            FileType::Standard => Self::standard(probe_local(path)?, range, position),
            FileType::WavPack => {
                let sample_rate = wavpack_pcm_sample_rate(path).ok_or_else(|| {
                    PlaybackError::InvalidSource(format!(
                        "Could not read PCM WavPack sample rate for {}",
                        path.display()
                    ))
                })?;
                Ok(Self::WavPack {
                    path,
                    sample_rate,
                    position,
                })
            }
            FileType::Dsd => {
                let (rate, channels) = probe_dsd(path)?;
                Ok(Self::Dsd {
                    path,
                    rate,
                    channels,
                    position,
                })
            }
        }
    }

    pub(crate) fn http(
        url: &str,
        headers: HashMap<String, String>,
        range: PlaybackRange,
        position: Option<f64>,
    ) -> Result<Self, PlaybackError> {
        Self::standard(probe_http_stream(url, headers)?, range, position)
    }

    fn standard(
        probe: ProbeResult,
        range: PlaybackRange,
        position: Option<f64>,
    ) -> Result<Self, PlaybackError> {
        let positioned = position_standard_source(probe, position, range)?;
        Ok(Self::Standard(Box::new(positioned)))
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        match self {
            Self::Standard(probe) => probe.source_info().original_sample_rate,
            Self::WavPack { sample_rate, .. } => *sample_rate,
            Self::Dsd { rate, .. } => rate.sample_rate(),
        }
    }

    pub(crate) fn dsd(&self) -> Option<(DsdRate, u16)> {
        match self {
            Self::Dsd { rate, channels, .. } => Some((*rate, *channels)),
            _ => None,
        }
    }

    pub(crate) fn spawn(
        self,
        mode: DsdOutputMode,
        output_sample_rate: u32,
        output_channels: usize,
    ) -> Result<(AudioSource, DecoderHandle), PlaybackError> {
        let probed_rate = self.sample_rate();
        let dsd_channels = self.dsd().map(|(_, channels)| usize::from(channels));
        let (source, decoder) = match self {
            Self::Standard(probe) => {
                spawn_positioned_decoder(*probe, output_sample_rate, output_channels)
            }
            Self::WavPack { path, position, .. } => {
                spawn_wavpack_decoder(path, output_sample_rate, output_channels, position)
            }
            Self::Dsd { path, position, .. } => {
                spawn_dsd_decoder(path, mode, output_sample_rate, output_channels, position)
            }
        }?;
        if source.info.original_sample_rate != probed_rate
            || dsd_channels.is_some_and(|channels| source.info.source_channels != channels)
        {
            return Err(PlaybackError::InvalidSource(
                "The source format changed during preparation".into(),
            ));
        }
        Ok((source, decoder))
    }
}

/// Spawn a standard PCM decoder from an existing probe result.
pub fn spawn_standard_decoder(
    probe_result: ProbeResult,
    output_sample_rate: u32,
    output_channels: usize,
    position_secs: Option<f64>,
    range: PlaybackRange,
) -> Result<(AudioSource, DecoderHandle), PlaybackError> {
    let positioned = position_standard_source(probe_result, position_secs, range)?;
    spawn_positioned_decoder(positioned, output_sample_rate, output_channels)
}

fn position_standard_source(
    probe: ProbeResult,
    position: Option<f64>,
    range: PlaybackRange,
) -> Result<PositionedProbe, PlaybackError> {
    validate_play_position(position)?;
    let range = range.validate().map_err(PlaybackError::InvalidPosition)?;
    PositionedProbe::new(probe, position, range)
        .map_err(|error| PlaybackError::from_decoder("Failed to position source", error))
}

fn spawn_positioned_decoder(
    probe: PositionedProbe,
    output_sample_rate: u32,
    output_channels: usize,
) -> Result<(AudioSource, DecoderHandle), PlaybackError> {
    let info = probe.source_info();
    log_rate_choice(
        output_sample_rate,
        info.original_sample_rate,
        info.http_origin.is_some().then_some("http"),
    );
    let (source, thread) =
        DecoderThread::spawn_from_positioned_probe(probe, output_sample_rate, output_channels)
            .map_err(|error| PlaybackError::from_decoder("Failed to decode source", error))?;
    Ok((source, DecoderHandle::Symphonia(thread)))
}

/// Spawn a DSD decoder at the negotiated mode and clock.
pub fn spawn_dsd_decoder(
    path: &Path,
    effective_mode: DsdOutputMode,
    output_sample_rate: u32,
    output_channels: usize,
    position_secs: Option<f64>,
) -> Result<(AudioSource, DecoderHandle), PlaybackError> {
    validate_play_position(position_secs)?;
    let (source, thread) = DsdDecoderThread::spawn_with_seek(
        path.to_path_buf(),
        effective_mode,
        output_sample_rate,
        output_channels,
        position_secs,
    )
    .map_err(|error| {
        PlaybackError::DecoderFailure(format!("Failed to decode DSD {}: {error}", path.display()))
    })?;
    Ok((source, DecoderHandle::Dsd(thread)))
}

/// Spawn a PCM WavPack decoder at the negotiated rate.
pub fn spawn_wavpack_decoder(
    path: &Path,
    output_sample_rate: u32,
    output_channels: usize,
    position_secs: Option<f64>,
) -> Result<(AudioSource, DecoderHandle), PlaybackError> {
    validate_play_position(position_secs)?;
    let (source, handle) = WavpackDecoderThread::spawn_with_seek(
        path.to_path_buf(),
        output_sample_rate,
        output_channels,
        position_secs,
    )
    .map_err(|error| {
        PlaybackError::DecoderFailure(format!(
            "Failed to decode WavPack {}: {error}",
            path.display()
        ))
    })?;
    Ok((source, handle))
}

fn log_rate_choice(output_sample_rate: u32, file_rate: u32, context: Option<&str>) {
    let prefix = context
        .map(|value| format!("{value}: "))
        .unwrap_or_default();
    if output_sample_rate != file_rate {
        log_warn!(
            "[AUDIO] {prefix}engine_sample_rate_hz={} decoded_file_sample_rate_hz={} — decoder resampling active",
            output_sample_rate,
            file_rate
        );
    } else {
        log_info!(
            "[AUDIO] {prefix}engine_sample_rate_hz matches decoded_file_sample_rate_hz ({} Hz); decoder resampling off",
            file_rate
        );
    }
}

/// Prepare a decoder source for queueing at an already selected engine clock.
pub fn prepare_decoder_source(
    engine: &FlickEngine,
    path: &Path,
    planned_dsd_mode: Option<DsdOutputMode>,
    output_sample_rate: u32,
    output_channels: usize,
    range: PlaybackRange,
) -> Result<(AudioSource, DecoderHandle), PlaybackError> {
    let range = range.validate().map_err(PlaybackError::InvalidPosition)?;
    let track = ProbedTrack::local(path, range, None)?;
    let mode = if let Some((rate, channels)) = track.dsd() {
        let mode = planned_dsd_mode.unwrap_or_else(|| {
            engine
                .engine_state()
                .effective_dsd_output_mode_for_rate_and_channels(
                    engine.engine_state().current_dsd_output_mode(),
                    Some(rate),
                    Some(channels),
                )
        });
        verify_dsd_engine_rate(engine, path, mode, output_sample_rate)?;
        mode
    } else {
        DsdOutputMode::PcmDecimation
    };
    track.spawn(mode, output_sample_rate, output_channels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_positions_are_rejected() {
        assert!(validate_play_position(None).is_ok());
        assert!(validate_play_position(Some(0.0)).is_ok());
        assert!(matches!(
            validate_play_position(Some(-1.0)),
            Err(PlaybackError::InvalidPosition(_))
        ));
        assert!(matches!(
            validate_play_position(Some(f64::NAN)),
            Err(PlaybackError::InvalidPosition(_))
        ));
        assert!(matches!(
            validate_play_position(Some(f64::INFINITY)),
            Err(PlaybackError::InvalidPosition(_))
        ));
    }

    #[test]
    fn invalid_ranges_are_rejected() {
        assert!(validate_playback_range(None, None).is_ok());
        assert!(matches!(
            validate_playback_range(Some(5.0), Some(5.0)),
            Err(PlaybackError::InvalidPosition(_))
        ));
        assert!(matches!(
            validate_playback_range(Some(-0.5), None),
            Err(PlaybackError::InvalidPosition(_))
        ));
    }

    #[test]
    fn cue_ranges_are_rejected_for_dsd_and_wavpack_extensions() {
        let dsd = Path::new("track.dsf");
        assert!(matches!(
            playback_range_for_path(dsd, Some(1.0), Some(2.0)),
            Err(PlaybackError::UnsupportedFormat(_))
        ));
        assert!(matches!(
            playback_range_for_path(Path::new("track.wv"), Some(1.0), None),
            Err(PlaybackError::UnsupportedFormat(_))
        ));
        // A default range carries no CUE restriction.
        assert!(playback_range_for_path(dsd, None, None).is_ok());
    }
}
