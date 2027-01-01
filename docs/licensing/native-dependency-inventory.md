# Native dependency and licensing inventory

Status: **inventory started; redistribution audit not complete.** No binary
release (AAR or otherwise) may be published until this audit is recorded as
complete.

This document records the currently known native components in
`flick-engine-core` and the Rust crate graph. It is an engineering inventory,
not legal advice. Versions refer to the locked workspace (`Cargo.lock`).

## Native/vendored components

| Component | Source in this tree | License evidence | Packaging consideration |
|---|---|---|---|
| SoundTouch | `vendor/soundtouch-sys/soundtouch/` | LGPL-2.1-or-later (`soundtouch/COPYING.TXT`, source headers) | LGPL obligations: relinkability/object availability and notices. Static linking inside one `.so` needs a deliberate compliance decision. |
| Opus (libopus) | `vendor/opus-sys/opus/` | BSD-style 3-clause (`opus/COPYING`) | Preserve notice in binary distribution. |
| WavPack (libwavpack) | `vendor/wavpack-sys/` | BSD-3-Clause (`COPYING`) | Preserve notice in binary distribution. |
| cpal (patched) | `vendor/cpal/` | Apache-2.0 (`LICENSE`) | Preserve license and NOTICE if present. Patch is local to this repository. |
| Oboe Rust wrapper (patched) | `vendor/oboe/` | Apache-2.0 crate metadata | Preserve license and patch provenance. Oboe C++ is pulled by `oboe-sys`; verify that package's notices. |
| libusb | via `libusb1-sys` | crate metadata says MIT; underlying libusb is LGPL-2.1-or-later | **Verify** the Android build/linking source and relinkability obligations before packaging. |

## Rust crate graph (metadata snapshot)

`cargo metadata --format-version 1` reports the locked dependency tree. Most
crates are MIT and/or Apache-2.0. Items that need explicit attention:

| License reported by crate metadata | Crates (examples) |
|---|---|
| MPL-2.0 | `symphonia` and its sub-crates |
| Apache-2.0 | `alsa`, `cpal`, `oboe`, `oboe-sys`, `ring` (also ISC), `bindgen`, `clang-sys`, `hound` |
| ISC | `libloading`, `rustls-webpki`, `untrusted` |
| CDLA-Permissive-2.0 | `webpki-roots` variants |
| Unicode-3.0 | `icu_*`, `litemap`, `tinystr`, `writeable`, `yoke`, `zerovec`, `zerotrie` |
| BSD-3-Clause / BSD-2-Clause | `subtle`, `mach2`, `bindgen`, `num_enum` (dual/triple options) |
| LGPL-2.1-or-later (optional license branch) | `r-efi` (`MIT OR Apache-2.0 OR LGPL-2.1-or-later`) — choose a permissive branch when producing notices |
| Local vendor crates with `UNKNOWN` metadata | `opus-sys`, `soundtouch-sys`, `wavpack-sys` — licenses are recorded above from their bundled sources |

Local `_sys` crates (`opus-sys`, `soundtouch-sys`, `wavpack-sys`) do not declare
a Cargo `license` field; the bundled upstream license files must be included in
the AAR notices.

## Required work before any binary publication

1. Freeze the exact feature set and target ABIs for an AAR build.
2. Produce a complete transitive crate license report from the locked build.
3. Decide how LGPL components (SoundTouch, libusb if shipped) will satisfy
   relinkability and source/object availability.
4. Include all required license and NOTICE texts in the AAR and source
   distribution.
5. Record the audited result in this document with date and commit/tag.
6. Only then publish binaries. Source-only publication still requires the same
   inventory and compliance review.

## Reproduce the crate-metadata inventory

```bash
cargo metadata --format-version 1 > /tmp/flick-engine-metadata.json
python3 - <<'PY'
import json
with open('/tmp/flick-engine-metadata.json') as f:
    data = json.load(f)
for package in sorted(data['packages'], key=lambda p: p['name']):
    license = package.get('license') or package.get('license_file') or 'UNKNOWN'
    print(f"{package['name']} {package['version']} | {license}")
PY
```
