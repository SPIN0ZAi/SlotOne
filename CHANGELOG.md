# Changelog

All notable changes to SlotOne are documented here.

## Unreleased

### Fixed (Phase 1 — Vault Safety)
- **Bug 1:** Empty or sharply shrunken save snapshots (`file_count == 0`, `total_bytes == 0`, `<10%` of last healthy size when `>= 1024 B`, or `<25%` of last healthy file count when `>= 4` files) are now flagged with additive `health_warning` metadata (`SnapshotMeta::is_healthy()`). `Vault::clean` tracks healthy and unhealthy snapshots separately so an emptied or shrunken save folder can never evict the last healthy backup. Legacy v1 snapshot JSON files without `health_warning` continue to load cleanly and are treated as unhealthy if empty or zero-byte.
- CLI `slotone snapshot` prints a `WARNING:` line on stderr and `slotone history` displays `[UNHEALTHY: ...]` tags when a snapshot is flagged.
