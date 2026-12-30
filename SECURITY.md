# Security Policy

Flick Engine is an audio playback library for Android. It has no account system,
no telemetry, and no network transport of its own beyond optional host-supplied
sources. Security reports are taken seriously.

## Supported versions

There is no published release yet. Until the first release, only the latest
commit on `main` is supported.

## Reporting a vulnerability

**Do not open a public issue for security problems.**

- Preferred: use GitHub's private vulnerability reporting —
  [Report a vulnerability](https://github.com/moss-apps/flick-engine/security/advisories/new).
- Or email **moss_apps@proton.me** with steps to reproduce.

You should get a response within a few days. Please include the engine version
or commit, device/Android version, and as much detail as you can without
exposing real credentials or private file paths.

## In scope

- Unsafe Rust FFI or memory-safety issues in the engine and decoders
  (Symphonia, rusb/libusb, cpal/Oboe, wavpack-sys, opus-sys, SoundTouch, JNI
  boundary)
- Path traversal, unintended file access, or unsafe handling of host-supplied
  `Uri`/file descriptors
- USB DAC / UAC 2.0 handling issues that could expose or corrupt data
- Android surface issues in the SDK (exported components, permissions, intent
  handling)
- Secrets or credentials leaking into logs, crash output, or the public API

## Out of scope

- Issues in third-party dependencies — report those upstream (Symphonia,
  libusb, Oboe, libopus, libwavpack, SoundTouch, …)
- Vulnerabilities in host applications built on the engine
- Compromised, rooted, or physically accessed devices
- Denial of service from malformed local media files the host chose to open
- Social engineering

## Design guarantees we aim to uphold

- No ads, no tracking, no telemetry, no premium tier.
- No network calls from the engine itself.
- Hosts control device access; the SDK reports what it did and never silently
  changes audio output format.

Thank you for helping keep users safe.
