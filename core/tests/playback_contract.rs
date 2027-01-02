//! Public contract tests for Phase 1B playback orchestration.

use flick_engine_core::audio::dsd_engine::dsd::{DsdOutputMode, DsdRate};
use flick_engine_core::audio::source::{PlaybackRange, SourceIdentity};
use flick_engine_core::playback::controller::{wait_for_native_completion, wait_for_play_start};
use flick_engine_core::playback::preparation::{
    playback_range_for_path, prepare_decoder_source, validate_play_position,
    validate_playback_range,
};
use flick_engine_core::playback::queue::{
    decide_queue_plan, queue_compatible_with_engine, raw_wire_mode, QueueOutcome,
    QueuePlanDecision, QueueSkipReason, TrackEnginePlan,
};
#[cfg(not(all(target_os = "android", feature = "uac2")))]
use flick_engine_core::playback::usb_resume::{
    arm_usb_idle_resume, armed_usb_idle_resume, finish_usb_idle_resume, has_usb_idle_resume,
    release_paused_usb_output,
};
use flick_engine_core::playback::{
    FidelityStatus, PlaybackController, PlaybackError, DEFAULT_ENGINE_SAMPLE_RATE,
};
use flick_engine_core::state::effective_dsd_output_mode_for_rate_and_channels;
use std::path::Path;

#[test]
fn invalid_positions_and_ranges_are_typed_errors() {
    assert!(validate_play_position(None).is_ok());
    assert!(matches!(
        validate_play_position(Some(-0.1)),
        Err(PlaybackError::InvalidPosition(_))
    ));
    assert!(matches!(
        validate_playback_range(Some(10.0), Some(10.0)),
        Err(PlaybackError::InvalidPosition(_))
    ));
}

#[test]
fn cue_ranges_are_explicitly_unsupported_on_dsd_and_wavpack() {
    let error = playback_range_for_path(Path::new("track.dsf"), Some(1.0), Some(2.0))
        .expect_err("CUE range on DSD must fail");
    assert!(matches!(error, PlaybackError::UnsupportedFormat(_)));
    assert!(matches!(
        playback_range_for_path(Path::new("track.wv"), None, Some(2.0)),
        Err(PlaybackError::UnsupportedFormat(_))
    ));
    let range = PlaybackRange {
        start_secs: 1.0,
        end_secs: Some(2.0),
    };
    for path in ["track.dsf", "track.wv"] {
        assert!(matches!(
            prepare_decoder_source(Path::new(path), None, 48_000, 2, range),
            Err(PlaybackError::UnsupportedFormat(_))
        ));
    }
}

#[test]
fn queue_planner_never_crosses_dsd_pcm_or_native_dop_boundaries() {
    let pcm = TrackEnginePlan {
        sample_rate: 44_100,
        is_raw: false,
        dsd_mode: None,
        dsd_source_rate: None,
    };
    assert!(queue_compatible_with_engine(44_100, None, &pcm));
    assert!(!queue_compatible_with_engine(
        176_400,
        Some(DsdOutputMode::Dop),
        &pcm
    ));
    assert_eq!(
        decide_queue_plan(44_100, None, &pcm, true),
        QueuePlanDecision::Compatible
    );

    let dsd_dop = TrackEnginePlan {
        sample_rate: 2_822_400,
        is_raw: true,
        dsd_mode: Some(DsdOutputMode::Dop),
        dsd_source_rate: Some(DsdRate::Dsd1024.sample_rate()),
    };
    assert!(!queue_compatible_with_engine(
        2_822_400,
        Some(DsdOutputMode::Native),
        &dsd_dop
    ));
    assert_eq!(raw_wire_mode(Some(DsdOutputMode::PcmDecimation)), None);
    assert_eq!(
        decide_queue_plan(44_100, None, &dsd_dop, true),
        QueuePlanDecision::Skip
    );

    let pcm_96 = TrackEnginePlan {
        sample_rate: 96_000,
        is_raw: false,
        dsd_mode: None,
        dsd_source_rate: None,
    };
    assert_eq!(
        decide_queue_plan(44_100, None, &pcm_96, true),
        QueuePlanDecision::PinResampleToEngineRate
    );
    assert_eq!(DEFAULT_ENGINE_SAMPLE_RATE, 48_000);
}

#[test]
fn explicit_pcm_policy_stays_pcm_for_all_dsd_rates() {
    for rate in [DsdRate::Dsd64, DsdRate::Dsd256, DsdRate::Dsd1024] {
        assert_eq!(
            effective_dsd_output_mode_for_rate_and_channels(
                DsdOutputMode::PcmDecimation,
                Some(rate),
                Some(2),
            ),
            DsdOutputMode::PcmDecimation
        );
    }
}

#[test]
fn queue_outcome_reports_queued_and_skipped_without_errors() {
    let queued = QueueOutcome::Queued {
        resampled_for_crossfade: true,
    };
    assert!(queued.is_queued());
    assert!(!queued.is_skipped());

    let skipped = QueueOutcome::Skipped(QueueSkipReason::Incompatible);
    assert!(skipped.is_skipped());
    assert!(!skipped.is_queued());
}

#[test]
fn completion_ack_contract_returns_identity_and_reports_closed_output() {
    let (done_tx, done_rx) = crossbeam_channel::bounded(1);
    done_tx.send(()).unwrap();
    let identity = SourceIdentity {
        path: "track.wav".into(),
        range: PlaybackRange::default(),
        playback_id: 9,
    };
    assert_eq!(
        wait_for_play_start((done_rx, identity.clone())).unwrap(),
        identity
    );

    let (sender, receiver) = crossbeam_channel::bounded::<()>(1);
    drop(sender);
    let error = wait_for_native_completion(receiver, "Audio stop").unwrap_err();
    assert!(matches!(error, PlaybackError::OutputUnavailable(_)));
}

#[test]
fn uninitialized_controller_reports_typed_lifecycle_failure() {
    let controller = PlaybackController::new();
    assert!(!controller.is_initialized());
    assert_eq!(controller.state(), None);
    assert_eq!(controller.state_label(), "uninitialized");
    assert!(matches!(
        controller.pause(),
        Err(PlaybackError::EngineNotInitialized)
    ));
    assert!(matches!(
        controller.play("missing.wav", None, None, Some(-1.0)),
        Err(PlaybackError::InvalidPosition(_))
    ));
}

#[test]
fn diagnostics_never_claim_fidelity_beyond_not_measured() {
    let diagnostics = PlaybackController::new().diagnostics();
    assert_eq!(diagnostics.fidelity.status, FidelityStatus::NotMeasured);
    let json = serde_json::to_value(&diagnostics).unwrap();
    assert_eq!(json["fidelity"]["status"].as_str(), Some("not_measured"));
}

#[test]
#[cfg(not(all(target_os = "android", feature = "uac2")))]
fn usb_resume_mechanisms_are_unavailable_without_android_uac2() {
    assert_eq!(armed_usb_idle_resume(), None);
    assert!(!has_usb_idle_resume());
    assert_eq!(release_paused_usb_output().unwrap(), None);
    assert!(finish_usb_idle_resume(1, false).is_ok());
    assert!(matches!(
        arm_usb_idle_resume(1),
        Err(PlaybackError::OutputUnavailable(_))
    ));
}
