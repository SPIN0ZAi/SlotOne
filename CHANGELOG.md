# Changelog

All notable changes to SlotOne are documented here.

## Unreleased

### Fixed (Phase 1 — Vault Safety, Sync Security & CI)
- **Bug 5:** Extracted shared `path_safety::walk_save_tree` across snapshot capture (`snapshot.rs`), save size/listing discovery (`discovery.rs`), and PC Rescue export (`rescue.rs`) to safely follow non-cyclic symlinks and Windows NTFS junctions while preventing symlink/junction cycles (canonical ancestor guard + max depth 64) and skipping dangling links with a warning instead of dropping or looping.
- **Bug 4:** Empty or syntactically malformed snapshot JSON manifests in `snapshots/<game_id>/` are now quarantined atomically into `quarantine/<game_id>/` instead of locking up `list_snapshots`, `clean`, or `verify`, and quarantined entries are surfaced via `VerifyReport.quarantined_manifests`, CLI warnings, and the Verify status readout (while valid JSON with unsafe/tampered IDs still fails loudly).
- **Bug 3:** `Vault::clean` now records validated deletion tombstones in `tombstones/<game_id>.json`, and `sync_vaults` validates, merges, and applies those tombstones bidirectionally before transferring blobs—preventing pruned snapshots from being resurrected by peer syncs while still protecting pinned peer snapshots from silent deletion.
- **CI Gate:** Enforced `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` on `verify-linux` (matching `verify-windows`), added apt retry/timeout flags on Ubuntu runners, and scoped `std::process::Command` in `telemetry.rs` to `#[cfg(windows)]` so Linux builds compile warning-free.
- **Bug 1:** Empty or sharply shrunken save snapshots (`file_count == 0`, `total_bytes == 0`, `<10%` of last healthy size when `>= 1024 B`, or `<25%` of last healthy file count when `>= 4` files) are now flagged with additive `health_warning` metadata (`SnapshotMeta::is_healthy()`). `Vault::clean` tracks healthy and unhealthy snapshots separately so an emptied or shrunken save folder can never evict the last healthy backup. Legacy v1 snapshot JSON files without `health_warning` continue to load cleanly and are treated as unhealthy if empty or zero-byte.
- CLI `slotone snapshot` prints a `WARNING:` line on stderr and `slotone history` displays `[UNHEALTHY: ...]` tags when a snapshot is flagged.
- **Bug 2:** Strict character-set validation (`validate_vault_id` restricting IDs to `[A-Za-z0-9_-]{1,128}` and `validate_sha256_hex` requiring 64 lowercase hex digits) is now enforced on every snapshot manifest, `game_id`, `snapshot_id`, `parent_snapshot_id`, `tree_hash`, `FileEntry` (`rel_path`, `sha256`), and blob path/index loaded from disk or synced via `sync_vaults`.
- `sync_vaults` now validates all local and remote manifests and blob hashes *before* copying any blob or writing any snapshot JSON, preventing tampered shared folders from writing outside the local vault.
