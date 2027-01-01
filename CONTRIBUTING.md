# Contributing to SlotOne

Thank you for helping make game saves safer!

## Development Setup
1. Install Rust (stable) and Node.js (for JS syntax checks).
2. On Linux, install WebKitGTK & xdo dev packages:
   ```bash
   sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libxdo-dev
   ```
3. Run the full verification suite before opening a PR:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   node --check app/static/app.js
   ```

## Safety Rules
- **Never test against real user save folders** — always use `tempfile::tempdir()`.
- **Never use `innerHTML`** in frontend JS (enforced by `ui_static_xss_and_csp_invariants`).
- **Keep `slotone-core` `#![forbid(unsafe_code)]`**.
- Do not copy code from AGPL projects (such as Hoard); study ideas and write clean-room MIT-licensed Rust.

## Good First Issues
- Add new emulator/store save path templates with unit tests in `crates/slotone-core/src/discovery.rs`.
- Add translations or expand strings in `app/static/modules/i18n.js`.
- Add property-based tests in `crates/slotone-core/tests/proptest_vault.rs`.
- Submit compatibility links to the community save index (no rehosting).
