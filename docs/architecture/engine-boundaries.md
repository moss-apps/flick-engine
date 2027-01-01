# Flick Engine architecture and dependency boundaries

Status: Phase 1 extraction (working tree). This document describes the rules the
reusable core must keep as it evolves; see the private roadmap note at the
repository root for the full phased plan.

## Repository layout

```text
flick-engine/
├── Cargo.toml                 # workspace + shared patch/profile
├── .cargo/config.toml         # Android linker flags for cpal/oboe C++
├── core/                      # flick-engine-core (Rust playback engine)
│   ├── src/audio/             # decoders, DSP, playback, DSD, Oboe/AAudio
│   ├── src/uac2/              # UAC 2.0 descriptors, negotiation, USB transport
│   ├── src/state.rs           # engine-owned settings and DSD context
│   ├── src/logging.rs         # host-programmable diagnostic sink
│   └── tests/boundaries.rs    # guards against host coupling returning
├── vendor/                    # patched/native dependencies
└── docs/
```

Flick Player remains a separate host application. Its Flutter Rust Bridge
adapter stays in the Flick Player repository and consumes this core; the core
does not depend on Flutter, Dart, or Flick Player application modules.

## Direction of dependencies

```text
 Flutter adapter (Flick Player)              Android SDK (planned)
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

## State ownership

`core/src/state.rs` owns the state previously stored in Flick Player's
`audio_api.rs`:

- pending volume, crossfade, equalizer and crossfeed settings;
- DSD preference, track rate, source channel count and context generation;
- native DSD failure reporting;
- the engine manager and (Android) USB reconnect target.

Playback settings survive engine recreation (output stream reopen, sample-rate
change, USB rebuild) through this module. Host adapters call the state setters
and queries rather than acting as the store the engine reads back from.

The current implementation retains process-global statics for behavioral
equivalence with Flick Player. Moving these behind an explicit owned engine
handle (single active engine per process) is the next Phase 1 step and must
preserve the existing regression cases.

## Platform and fidelity invariants

- Android only, minSdk 26.
- Never silently resample, truncate, or substitute a format.
- Requested vs. negotiated output and fallback reasons are reportable.
- Source-to-wire identity remains `not_measured` without independent
  measurement.
- No ads, tracking, telemetry, or feature gating.
