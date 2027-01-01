# SlotOne Benchmarks & Design Differentiation

## Methodology
All vault operations are measured against isolated temporary directories (`tempfile::tempdir()`) using Zstd content-addressed deduplication and SHA-256 verification on both snapshot creation and atomic restore.

### Key Characteristics
- **Deduplicated checkpoints:** Unchanged save files share the exact same `<sha256>.zst` blob across manual, auto-backup, pre-launch Cloud Shield, and Before-Mod snapshots.
- **Zero-daemon sync:** `SyncRemote` runs in-process without spawning `rclone` child processes.
- **Verified restore:** Every restored file is staged into a sibling temp directory and verified before replacing live saves (`SaveInUse` check on Windows locked files).
- **UI scalability:** 300-game libraries render incrementally via `requestAnimationFrame` chunking and `content-visibility: auto`.

## Clean-Room Differentiation (vs. Hoard)
SlotOne is MIT-licensed and shares no code with AGPL projects. Its focus areas are:
1. Verified atomic restore (`Last healthy version`, `SaveInUse` protection, NTFS junction preservation).
2. Format-day Rescue Pack with isolated **test-restore verification** before declaring a PC safe to format.
3. **Try Safely** community save trials with 1-button `"Back to my save"` undo and Steam Cloud overwrite guard.
