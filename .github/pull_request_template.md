## Summary

<!-- Briefly describe what this PR changes and why. -->

## Related Issue

<!-- Fixes #... -->

## Checklist

- [ ] `cargo fmt --all -- --check` passes
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` passes
- [ ] `cargo test --workspace` passes
- [ ] No `openssl` dependency added (`cargo tree -i openssl` returns none)
- [ ] No keys, tokens, or personal/internal environment details included
- [ ] Relevant documentation and tests updated
