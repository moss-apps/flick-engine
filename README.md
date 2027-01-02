# Flick Engine

[![CI](https://github.com/moss-apps/flick-engine/actions/workflows/ci.yml/badge.svg)](https://github.com/moss-apps/flick-engine/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Status: incubation](https://img.shields.io/badge/status-incubation-orange.svg)](#status)

An Android-first, open-source high-fidelity audio engine library, extracted
from [Flick Player](https://github.com/moss-apps/Flick).

> **Status: early extraction.** The Rust playback core has been extracted into
> this repository and builds independently of Flutter/Flick Player. There is no
> publishable SDK or binary release yet. The public API, packaging, and release
> process are still being designed.

## Goal

Give Android developers a reusable playback engine with the audiophile
capabilities Flick Player is built on:

- Bit-perfect PCM paths on compatible hardware
- Direct USB DAC output (UAC 2.0)
- Native DSD (DSF, DFF including DST, WavPack) and DSD over PCM (DoP)
- Hi-res internal-DAC output via Oboe/AAudio exclusive mode
- Full DSP chain (31-band PEQ, dynamics, convolution reverb, crossfeed)
- Gapless playback and crossfade
- Explicit, honest output diagnostics — requested vs. negotiated format,
  output route, clock and transport health — with no silent resampling,
  truncation, or format substitution

Flick Player is the reference implementation and first consumer of the engine.

## Design principles

- **Android only, minSdk 26.** No desktop or iOS paths.
- **One engine implementation.** Host adapters (Kotlin SDK, Flutter binding)
  stay thin; no host reimplements playback.
- **Engine reports, host decides.** Requested vs. negotiated format and any
  fallback are reported explicitly so the host can choose its policy.
- **Honest fidelity claims.** Diagnostics distinguish configured, negotiated,
  transport-healthy, and independently verified output. Source-to-wire identity
  is not claimed without measurement.
- **No ads, tracking, telemetry, or premium gating.**

## Layout (in progress)

```text
core/           # flick-engine-core: decoders, DSP, playback, UAC2
vendor/         # Patched/native dependency sources
android/        # Kotlin SDK + JNI (planned)
bindings/       # Thin host adapters (planned; Flutter adapter stays in Flick Player)
examples/       # Standalone Android player demo (planned)
docs/           # Architecture, development records, licensing inventory, SDK docs
```

## Rust core API (early)

```rust
use flick_engine_core::{EngineConfig, FlickEngine};

let engine = FlickEngine::create(EngineConfig::default())?;
let track = engine.play("track.flac", None, None, None)?;
engine.pause()?;
engine.seek(30.0)?;
engine.release()?;
```

One engine at a time can reserve local playback output in the process.
`FlickEngine::create` reserves it immediately; `new` and `shared` do so when
they first negotiate or open output. `engine.configure(&config)` updates
runtime configuration. Diagnostics report requested versus negotiated output
and keep fidelity at `not_measured`.

The layout is introduced incrementally as the extraction progresses. See
[`docs/architecture/engine-boundaries.md`](docs/architecture/engine-boundaries.md)
for the current dependency rules and
[`docs/licensing/native-dependency-inventory.md`](docs/licensing/native-dependency-inventory.md)
for the pre-release licensing audit status.

## Roadmap

1. **In progress:** extract the Rust playback core into this repository and
   decouple it from Flick Player and Flutter Rust Bridge. The core modules are
   here and host-independent at the source/import boundary, and the owned
   public `FlickEngine` Rust handle/state API is available; the Flick Player
   dependency swap is next.
2. Provide a Kotlin-first Android SDK with JNI bindings, USB permission and
   attachment handling, and prebuilt AARs.
3. Prove the boundary with a standalone Kotlin demo app that uses only the
   public SDK.
4. Complete the native-dependency licensing audit, then publish versioned
   releases.
5. Planned follow-ups: Media3 adapter, public Flutter plugin, multi-instance
   engine support, and extended ABI/emulator coverage.

See [`CHANGELOG.md`](CHANGELOG.md) for progress.

## Contributing

Contributions are welcome — see [`CONTRIBUTING.md`](CONTRIBUTING.md). Please
follow the [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md). For security issues, do
**not** open a public issue — follow [`SECURITY.md`](SECURITY.md).

## License

MIT — see [`LICENSE`](LICENSE). Native dependencies are subject to their own
licenses; a redistribution audit is required before publishing binaries.
