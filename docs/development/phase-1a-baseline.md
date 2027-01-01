# Phase 1A baseline and extraction record

Date: 2026-01-01

## Source baseline

- Flick Player branch: `versionF`
- Flick Player baseline commit: `f2907ec14b1bc64ec445c1fbecc6fec7ea0b0106`
  (`Add Direct USB audio path explanations and artwork strings`)
- Flick Engine working branch: `versionF` (development/testing branch,
  created from `main` to mirror Flick Player's `versionF`)
- Extraction was performed in-tree in the Flick Engine repository while the
  Flick Player checkout was left unmodified.

The source files copied into `core/src/audio` and `core/src/uac2` were taken
from the Player working tree at that commit; Player's existing uncommitted Dart
changes were not touched.

## Regression baseline

Automated checks run locally on host (Linux):

- `cargo test --workspace` — **494 unit tests + 1 boundary test passed, 0 failed**
- `cargo fmt --all -- --check` — clean after extraction formatting
- `cargo clippy --workspace --all-targets` — passes with existing inherited
  warnings (no deny-level lints remaining)
- `cargo ndk --target aarch64-linux-android build -p flick-engine-core` —
  **passes** locally with the Android NDK
- Flick Player `cargo test --lib --manifest-path rust/Cargo.toml` — **562
  passed, 0 failed** on the same machine before modifying Flick Player
- Hardware validation: **not run** for this refactor; no audio behavior changes
  are claimed on hardware. Existing Flick Player hardware results remain
  user-run and unchanged.

## Extraction changes in this commit series

1. Added root Cargo workspace and `core` crate (`flick-engine-core`).
2. Copied playback modules: `audio/` (decoders, DSP, playback, DSD, Android
   outputs) and `uac2/` (descriptors, negotiation, USB transport).
3. Removed Flutter Rust Bridge annotations/imports from the copied UAC2 types.
4. Moved Flutter-owned state from `audio_api.rs` into `core/src/state.rs`:
   pending volume/crossfade/EQ/crossfeed, DSD context, native-DSD failure
   context, USB reconnect/idle-resume state.
5. Replaced application log sink dependency with a core logging hook
   (`core/src/logging.rs`).
6. Moved UAC2 device info type into the core device module.
7. Made the native DSD JNI class host-configurable
   (`configure_dsd_jni_class`) instead of hardcoding Flick Player's package.
8. Added boundary test blocking FRB/application API imports in the core.
9. Copied vendored/native dependency sources required to build the core.

Not yet done in Phase 1A:

- Flick Player dependency swap to `flick-engine-core` (Phase 1C/E).
- Explicit owned engine handle and public Rust facade (Phase 1D).
- Android SDK, standalone demo, licensing audit completion.
