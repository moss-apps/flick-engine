## Summary

<!-- What changed and why. Write it like a changelog entry. Link the issue if one exists. -->

## Related issue

<!-- Closes #… or "none". -->

## Checklist

- [ ] Rust changes: `cargo fmt --all -- --check` passes
- [ ] Rust changes: `cargo clippy --workspace --all-targets` passes
- [ ] Rust changes: `cargo test --workspace` passes
- [ ] Android SDK checks pass (if Kotlin/Android code changed)
- [ ] Built and ran the demo app if the change touches a playback path
- [ ] Generated code regenerated and committed if JNI/bridge models changed
- [ ] `CHANGELOG.md` updated for user-facing changes
- [ ] No secrets, keys, tokens, or machine-local files committed
- [ ] One change per PR; no unrelated reformatting in the same diff
- [ ] Hardware tested if the Rust audio engine or USB/DAC output changed
- [ ] Audio format/packing/DSP/routing/verification changes: linked docs updated and claims match source (N/A for docs-only or unrelated changes)
- [ ] Evidence claims distinguish implemented, tests present/executed, and hardware-observed; no new bit-perfect claim without source-to-wire evidence
