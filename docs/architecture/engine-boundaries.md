# Flick Engine architecture and dependency boundaries

Status: Phase 1D owned engine handle. This document describes the rules the
reusable core must keep as it evolves; see the private roadmap note at the
repository root for the full phased plan.

## Repository layout

```text
flick-engine/
├── Cargo.toml                 # workspace + shared patch/profile
├── .cargo/config.toml         # Android linker flags for cpal/oboe C++
├── core/                      # flick-engine-core (Rust playback engine)
│   ├── src/audio/             # decoders, DSP, playback, DSD, Oboe/AAudio
│   ├── src/playback/          # host-independent playback orchestration
│   ├── src/uac2/              # UAC 2.0 descriptors, negotiation, USB transport
│   ├── src/engine.rs          # FlickEngine owned public handle/lifecycle
│   ├── src/state.rs           # EngineState owned settings and DSD context
│   ├── src/logging.rs         # host-programmable diagnostic sink
│   └── tests/                 # boundary + playback contract guards
├── vendor/                    # patched/native dependencies
└── docs/
```

Flick Player remains a separate host application. Its Flutter Rust Bridge
adapter stays in the Flick Player repository and will delegate to this core in
a later phase. The core has no Flutter, Dart, or Flick Player dependencies.

## Direction of dependencies

```text
 Flutter adapter (planned integration)      Android SDK (planned)
              │                                       │
              └───────────────────┬───────────────────┘
                                  │
                       flick-engine-core
                                  │
          ┌───────────┬───────────┼───────────┬───────────┐
       Decoders      DSP      Playback      UAC2      Android output
                                                        │
                                               Oboe / AAudio
                                               USB DAC
```

## Boundary rules

The core must not contain:

- `flutter_rust_bridge` or generated FRB modules;
- imports from `crate::api` or `crate::library_scan`;
- Flick Player JNI class/package names (`com.mossapps.flick`);
- application features such as library scanning, metadata editing, lyrics,
  Discord presence, TV relay, or UI state.

The boundary test in `core/tests/boundaries.rs` fails if these references
reappear in the core source or crate manifest.

## Engine handle and state ownership

`core/src/engine.rs` defines `FlickEngine`, the owned public Rust handle, and
`EngineConfig`. A process-wide lease allows one local playback engine at a
time. `FlickEngine::create` acquires it immediately; isolated handles from
`FlickEngine::new()` and the process-wide convenience handle from
`FlickEngine::shared()` acquire it on first output negotiation or
initialization. `PlaybackController` is a compatibility alias.

`core/src/state.rs` defines `EngineState`, owned per engine handle. It holds
the state previously stored in Flick Player's `audio_api.rs`:

- saved volume, crossfade, crossfade curve, equalizer and crossfeed settings;
- DSD preference, track rate, source channel count and context generation;
- native DSD failure reporting;
- Android USB reconnect target and idle-resume ticket;
- runtime configuration (DAP bit-perfect, 432 Hz tuning).

Each engine manager and audio handle receives the same owned `Arc<EngineState>`;
there are no process-global playback settings or DSD statics. Playback settings
survive output recreation (stream reopen, sample-rate change, USB rebuild)
within that engine. Host adapters configure or query the engine handle rather
than acting as the store the engine reads back from.

## Public lifecycle

`FlickEngine` exposes typed lifecycle operations: `create`, `configure`, `play`
(local/HTTP), queue, `pause`, `resume`, `seek`, `stop`, `skip_to_next`, events
and queries, diagnostics, settings, and `release` (`shutdown` on the
compatibility API). Errors use the typed `PlaybackError` enum, including
`EngineAlreadyActive`, `EngineReleased`, and `InvalidConfiguration`.

## Playback orchestration

`core/src/playback/` owns the lifecycle that host adapters previously had to
duplicate:

- `preparation`: position/range validation, local and HTTP probing, decoder
  spawning, and PCM/DSD/WavPack source preparation;
- `negotiation`: output-rate resolution, DSD policy negotiation and carrier
  verification, and explicit fallback reporting;
- `queue`: track engine plans, gapless compatibility, and crossfade rate
  pinning for PCM successors only;
- `usb_resume`: direct USB reconnect/idle-resume guards, keeping session
  ownership on Android + UAC2 and preserving host policy outside the engine;
- `controller`: `FlickEngine` playback methods (prepare/play/pause/resume/
  seek/stop/queue/skip/shutdown), settings, and read-only queries with native
  acknowledgment waits performed outside the manager lock;
- `error` and `diagnostics`: typed `PlaybackError` variants and structured
  runtime snapshots whose fidelity claim is always `not_measured`.

Queue requests return a `QueueOutcome` that reports whether the command thread
installed or skipped a successor. `NextTrackReady` separately reports when
audio is buffered. Host adapters remain responsible for UX policy,
playback-mode preferences and how diagnostics are presented.

## Platform and fidelity invariants

- Android only, minSdk 26.
- Never silently resample, truncate, or substitute a format.
- Requested vs. negotiated output and fallback reasons are reportable.
- Source-to-wire identity remains `not_measured` without independent
  measurement.
- No ads, tracking, telemetry, or feature gating.
