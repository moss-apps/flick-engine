# Contributing to Flick Engine

Contributions are welcome. Bug fixes, decoder work, DSP improvements, USB DAC
compatibility fixes, Android SDK work, and documentation all count.

## Before you write code

1. Check open issues and PRs first. If your change isn't listed, open an issue
   describing it so we can talk it through before you sink time into it —
   especially anything that touches the audio path, DSP/gain eligibility, or
   DAC output formats. Those are opinionated by design.
2. Work off `main`. Fork, push to your fork, and open a PR against `main`.
   Rebase if `main` has moved.

## What this project cares about

- **Bit-perfect and native-format output are the goal.** Never silently
  resample, truncate, or substitute a format. If a requested format or route
  cannot be delivered, report it explicitly and let the host decide.
- **Android only, minSdk 26.** Don't add desktop or iOS paths.
- **Reports match reality.** Diagnostics must distinguish requested vs.
  negotiated format, transport health, and independently verified output. Do
  not claim source-to-wire identity without measurement.
- **No new dependencies without a reason.** Prefer the standard library or an
  existing dependency.
- **No ads, tracking, telemetry, or premium tier.** Nothing phones home or
  gates features.
- **MIT.** Your contribution lands under the same license.

## Documentation and evidence

- If you change audio formats, wire packing, DSD conversion, DSP/gain
  eligibility, routing, or verification, update the relevant documentation in
  the same PR.
- State what is implemented, what has test coverage, what was actually
  executed, and what was hardware-observed. Do not call DAC lock, listening
  results, or another player's capture proof of source-to-wire identity.
- Hardware claims require hardware runs. Label local-only results as such.

## Code

- Core is Rust; the Android SDK is Kotlin with JNI. Keep host adapters thin.
- Match the style of the files you're touching. Don't reformat unrelated code
  in the same diff.
- Run the checks before opening a PR (once code is present):
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets
  cargo test --workspace
  ```
- If you touch USB/DAC output or the audio path, test on real hardware when
  possible. A USB DAC behaves differently from an emulator's virtual device.
- Never commit signing material, secrets, tokens, or machine-local files.

## PRs

- One change per PR. Mixed refactors and features get bounced.
- Write the PR description like a changelog entry: what changed, why, how you
  tested it.
- Keep diffs small. If a change needs 1000 lines, split it.
- Update [`CHANGELOG.md`](CHANGELOG.md) for user-facing changes.

## Hardware notes

Some DACs only accept `S24_3LE`, not `S24_LE`, and cpal maps `i24` to
`S24_LE`. Handle that deliberately; don't paper over it with a 32-bit container
unless the audio path already decided to.

## Reporting bugs and requesting features

Use the issue templates. For security issues, do **not** open a public issue —
follow [SECURITY.md](SECURITY.md). Questions and ideas can use
[Discussions](https://github.com/moss-apps/flick-engine/discussions).

## Code of conduct

Participation is governed by [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
