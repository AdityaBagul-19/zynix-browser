# Zynix Browser — Contributing

## Workflow
- Fork or branch from `main`.
- Make changes, run `cargo check` and `cargo test -p zynix-core`.
- Open a pull request against `main`.

## Coding conventions
- Rust 2024 edition, rust-version 1.88.
- Conventional commits.
- Platform-neutral code goes in `zynix-core`; UI toolkit code stays in `zynix-desktop` /
  `zynix-android`.
- No secrets, no private data, no telemetry in the repository.
- Original Zynix branding only.

## Requirements for new features
- Add unit tests in `zynix-core` (target 80%+ coverage).
- Document user-facing behavior and platform limitations honestly.
- Update BUILD.md / ARCHITECTURE.md when tooling or dependencies change.

## License
MIT. Contributions are licensed under the same terms.
