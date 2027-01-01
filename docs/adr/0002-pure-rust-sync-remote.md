# ADR 0002: Pure-Rust `SyncRemote` Trait Without External `rclone` Processes

- **Status:** Accepted
- **Date:** 2027-01-01

## Context
Spawning external `rclone` processes causes zombie processes on crash/cancel, fragile stdout progress parsing, and duplicated validation logic.

## Decision
Define a pure-Rust `SyncRemote` trait in `crates/slotone-core/src/sync.rs` shared by `FolderRemote` (Syncthing, OneDrive, SMB, USB) and `DriveRemote` (Google Drive API v3 via `ureq`). All remotes share:
- Strict `game_id`, `snapshot_id`, and `sha256` validation before any write.
- Blobs uploaded/downloaded and SHA-256 verified before snapshot manifests are written.
- Bidirectional deletion tombstones and non-destructive conflict preservation (`SyncConflict`).

## Consequences
- Zero external daemon/binary dependencies and deterministic cancellation.
- Single security boundary for hostile or corrupted remote bytes.
