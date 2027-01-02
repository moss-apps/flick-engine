# Phase 1D owned engine handle record

## Scope

Phase 1D introduces an explicit owned Rust engine handle and moves playback
state out of process-global statics. This work is engine-only:

- Flick Player was not modified and has not yet switched to a core dependency
  (Phase 1C/E).
- No Kotlin SDK, JNI facade, AAR/Maven publishing, public API stability promise,
  Media3 integration, new codecs, or hardware validation claims were added.
- Existing Phase 1A/1B behavior and regression contracts were preserved.

## Implemented API

`core/src/engine.rs`:

- `FlickEngine` is the owned, cloneable public engine handle. Clones share the
  same owned state and lifecycle; commands after `release()` return
  `PlaybackError::EngineReleased`.
- `EngineConfig` covers preferred PCM sample rate, high-res mode, DAP
  bit-perfect mode, Android audio API preference, DSD output mode, and
  repeat-one. A configured PCM rate is used for playback and queue planning;
  diagnostics report the requested and negotiated rates.
- Lifecycle: `FlickEngine::create(config)`, `configure(&config)`, `release()`,
  plus `FlickEngine::new()` for isolated compatibility/test handles and
  `FlickEngine::shared()` as the process-wide convenience wrapper.
- Playback methods from `PlaybackController` are implemented on `FlickEngine`:
  `play`, `play_from_http`, `queue_next`, `queue_next_from_http`, `pause`,
  `resume`, `seek`, `stop`, `skip_to_next`, settings, queries, events,
  `diagnostics`, and `shutdown` (which releases the handle).
- `PlaybackController` remains as a compatibility alias for `FlickEngine`.
- New typed lifecycle errors: `EngineAlreadyActive`, `EngineReleased`, and
  `InvalidConfiguration`.

Single-active policy: all local playback entry points share the same
process-wide output lease. `FlickEngine::create` acquires it immediately;
`FlickEngine::new()` and `shared()` acquire it on their first output
negotiation or initialization. Releasing the engine or dropping its last
handle closes the output before relinquishing the lease. After releasing
the shared engine, the next `shared()` call returns a fresh one.

## Owned state

`core/src/state.rs` now defines `EngineState`, owned by each `FlickEngine`
through its `EngineContext`. It holds:

- DSD preference and negotiation context (track rate, source channels,
  generation, native failure);
- saved/pending volume, crossfade, curve, EQ, and crossfeed settings;
- crossfade output-rate pinning;
- Android USB reconnect target and idle-resume ticket;
- runtime configuration (DAP bit-perfect and 432 Hz tuning).

`EngineManager` and `AudioEngineHandle` receive the same `Arc<EngineState>` for
their instance. Output signature/runtime construction, DSD metadata updates,
setting restoration, diagnostics, and UAC2 idle-resume lookup all read the
handle's state rather than global statics. The transition lock is also per
engine. Playback settings still survive output recreation within that engine.

The local playback lease coordinates output ownership across handles. UAC2
kernel/USB session tracking and device-profile detection remain platform-global.
Each engine retires its own idle-resume ticket during shutdown.

## Preserved invariants

- Phase 1B DSD negotiation, queue compatibility, acknowledgement, USB
  reconnect/idle-resume, and diagnostics/fidelity contracts remain intact.
- Diagnostics fidelity remains `not_measured`.
- Host/platform policy ownership is unchanged: scanning, UI, idle-timeout and
  device refusal policy stay outside the core.

## Validation

Local host (Linux):

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --workspace --all-targets` — passes with existing inherited
  warnings; no new owned-engine warnings.
- `cargo test --workspace` — **536 unit tests + 11 playback contract tests + 1
  boundary test passed, 0 failed**.
- `cargo ndk --target aarch64-linux-android check -p flick-engine-core --all-targets`
  — passes.

Hardware validation: **not run** for Phase 1D. No audio behavior claim on
hardware is made by this refactor.

## Follow-up

- Flick Player adapter delegation and dependency swap (Phase 1C/E).
- Android SDK, standalone Kotlin demo, publishing and licensing audit
  completion (Phases 2-4).
- Multi-instance support remains deferred.
