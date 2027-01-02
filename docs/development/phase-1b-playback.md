# Phase 1B playback orchestration record

> Historical phase record. The process-global state referenced below was
> replaced by the owned handle in Phase 1D; see `phase-1d-owned-engine.md`.

## Scope

Phase 1B moves playback orchestration into `flick-engine-core` so the Rust core
is independently usable before the Android SDK or an owned engine handle is
introduced. This work is engine-only:

- Flick Player was not modified and has not yet switched to a core dependency.
- No Kotlin SDK, JNI facade, AAR/Maven publishing, public API stability promise,
  Media3 integration, multi-instance support, or new codecs/DSP were added.
- The owned engine handle (Phase 1D) remains follow-up work; the current
  orchestration deliberately retains the process-global `ENGINE_MANAGER` and
  state module for behavioral equivalence.

## Implemented modules

`core/src/playback/`:

- `preparation`: playback position/range validation, CUE-range rejection for
  DSD/WavPack, local and HTTP probing, decoder spawning, and source preparation.
- `negotiation`: PCM/DSD output-rate resolution, DSD policy negotiation
  (Native -> DoP -> PCM on internal routes with hard errors for direct USB),
  payload-mode/clock verification, DoP carrier preflight, and metadata sync.
- `queue`: `TrackEnginePlan`, wire-mode compatibility, PCM-only crossfade
  rate pinning, explicit `QueueOutcome` and skip reasons.
- `usb_resume`: reconnect-target and paused-output idle-resume guards, with
  Android + UAC2 ownership checks and no-op/unavailable behavior elsewhere.
- `controller`: `PlaybackController` covering local and HTTP playback, pause,
  resume, seek, stop, queue, skip, shutdown, settings, and read-only queries.
- `error`: typed `PlaybackError` variants (`InvalidSource`, `InvalidPosition`,
  `UnsupportedFormat`, `DecoderFailure`, `OutputUnavailable`,
  `NegotiationFailed`, `UsbDisconnected`, `UsbRequestCancelled`,
  `CommandTimeout`, `EngineNotInitialized`, `Internal`).
- `diagnostics`: output configuration and a coherent snapshot of the audible
  source. Fidelity remains `not_measured`. Diagnostics report HTTP sources
  using a filename label without credentials, headers, or a query string.

## Preserved invariants

- DSD negotiation uses the probed rate and channel count. A failed preparation
  restores the previous DSD context if its output is still live. Stop retires
  only the context generation it observed.
- Native/DoP carriers are verified against the actual payload mode and exact
  clock; direct USB does not silently substitute carriers or PCM.
- Gapless queueing requires compatible wire payloads and clocks. Decimated DSD
  can share a PCM clock outside direct USB. On direct USB a DSD source-rate
  change requires renegotiation. Only PCM successors can be pinned to the
  current PCM clock for a crossfade.
- Queueing does not change the active render mode. `QueueOutcome::Queued`
  reports acceptance by the command thread; `NextTrackReady` reports buffered
  audio. Raw DSD successors can transition gaplessly without a fade.
- Play, queue, pause, resume and stop wait for acknowledgments outside the
  engine manager lock. A prepared source can be submitted only to the output
  instance it was prepared for.
- USB idle-release/reopen guards preserve ticket ownership and reject stale
  reconnect requests.
- Volume, crossfade, crossfade curve, EQ and crossfeed settings survive
  repeated output recreation.

## Validation

Local host (Linux):

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --workspace --all-targets` — passes with existing inherited
  warnings; no new playback-orchestration warnings.
- `cargo test --workspace` — **532 unit tests + 9 playback contract tests + 1
  boundary test passed, 0 failed** (Phase 1A baseline: 494 unit + 1 boundary).
- `cargo ndk --target aarch64-linux-android check -p flick-engine-core --all-targets`
  — passes.
- `cargo ndk --target aarch64-linux-android build -p flick-engine-core` —
  passes.

Hardware validation: **not run** for Phase 1B. No audio behavior claim on
hardware is made by this refactor; existing Flick Player hardware results are
unchanged.

## Follow-up

- Flick Player adapter delegation and dependency swap (Phase 1C/E).
- Explicit owned engine handle replacing process-global statics (Phase 1D).
- Android SDK, demo, publishing and licensing audit completion (Phase 2).
