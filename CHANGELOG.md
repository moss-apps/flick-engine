# Changelog

All notable changes to Flick Engine will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html)
once releases begin.

## [Unreleased]

### Added

- Initial repository scaffolding: README, license, contributing guide, code of
  conduct, security policy, issue/PR templates, and CI.
- `flick-engine-core` Cargo workspace containing the extracted audio decoders,
  DSP chain, playback engine, DSD paths, UAC2 implementation, and Android
  output backends.
- Core-owned engine state module for pending playback settings and DSD/ USB
  context, plus a host-programmable logging sink.
- Boundary test preventing Flutter Rust Bridge and Flick Player application
  imports from returning to the core.
- Dependency-boundary architecture notes, native dependency licensing inventory,
  and Phase 1A regression baseline record.
- Android arm64 Rust cross-build check in CI.
- Host-independent playback orchestration in `core/src/playback/`:
  source/range preparation, output and DSD negotiation with verification,
  gapless/crossfade queue planning, direct USB reconnect and idle-resume
  guards, and a `PlaybackController` lifecycle facade.
- Typed `PlaybackError` variants, explicit `QueueOutcome` reporting, and
  structured diagnostics with fidelity capped at `not_measured`.
- Playback contract tests and CI triggers for the `versionF` branch.
- Phase 1D owned `FlickEngine` public Rust handle and lifecycle
  (`create`, `configure`, playback, `release`), with typed `EngineAlreadyActive`,
  `EngineReleased`, and `InvalidConfiguration` errors.
- Per-engine `EngineState`: pending settings, DSD negotiation context, USB
  reconnect target, and runtime configuration moved out of process-global
  statics into the owned handle, while preserving output-recreation settings
  retention and Phase 1B orchestration contracts.
