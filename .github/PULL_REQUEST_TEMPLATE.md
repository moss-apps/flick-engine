## Summary

<!-- What changed and why. Write it like a changelog entry. Link the issue if one exists. -->

## Related issue

<!-- Closes #… or "none". -->

## Checklist

- [ ] `cargo fmt --all -- --check` passes (if Rust code changed)
- [ ] `cargo clippy --workspace --all-targets` passes (if Rust code changed)
- [ ] `cargo test --workspace` passes (if Rust code changed)
- [ ] Android SDK checks pass (if Kotlin/Android code changed)
- [ ] Tested on real hardware if the change touches USB/DAC output or the audio path
- [ ] `CHANGELOG.md` updated for user-facing changes
- [ ] No secrets, keys, tokens, or machine-local files committed
- [ ] One change per PR; no unrelated reformatting in the same diff
- [ ] Audio format/packing/DSP/routing/verification changes: docs updated and claims match source
- [ ] Evidence claims distinguish implemented, tests present/executed, and hardware-observed; no bit-perfect claim without source-to-wire evidence
