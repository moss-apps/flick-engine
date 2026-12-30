# Flick Engine

An Android-first, open-source high-fidelity audio engine library, extracted
from [Flick Player](https://github.com/moss-apps/Flick).

> **Status: incubation.** The engine is being extracted from Flick Player.
> The public API, packaging, and release process are not finalized yet.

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
  output route, clock and transport health; no silent resampling,
  truncation, or format substitution

Flick Player is the reference implementation and first consumer.

## Planned layout

```text
core/           # Rust playback engine
decoders/       # Format decoders
dsp/            # DSP chain
usb/            # UAC 2.0 USB audio
android/        # Kotlin SDK + JNI
bindings/       # Thin host adapters (e.g. Flutter)
examples/       # Standalone Android player demo
docs/           # SDK documentation
```

The layout will be introduced incrementally as the extraction progresses.

## Platform

- Android only, minSdk 26
- Core written in Rust
- No ads, tracking, telemetry, or premium gating

## License

MIT — see [`LICENSE`](LICENSE). Native dependencies are subject to their own
licenses; a redistribution audit is required before publishing binaries.
