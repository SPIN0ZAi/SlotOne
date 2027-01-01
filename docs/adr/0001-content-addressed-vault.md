# ADR 0001: Content-Addressed Zstd Vault & Atomic Restore

- **Status:** Accepted
- **Date:** 2027-01-01

## Context
Traditional save managers either copy full save folders repeatedly (wasting disk space) or overwrite live save directories in place (risking half-written saves if a process crashes, a disk fills up, or a file is locked by a running game).

## Decision
1. Store every save file once as a Zstd-compressed blob named by its SHA-256 hex digest (`blobs/<prefix>/<sha256>.zst`).
2. Store immutable JSON snapshot manifests (`snapshots/<game_id>/<snapshot_id>.json`) with deterministic `tree_hash`, optional `health_warning`, `portable_root`, and `branch`.
3. Stage restores into a sibling temporary directory, verify every restored byte/hash, and atomically swap or fall back cleanly on failure (`SaveInUse` if a file is exclusively locked).
4. Never evict `pinned` snapshots or the last healthy snapshot during `Vault::clean` / `Vault::clean_tiered`.

## Consequences
- Deduplicated storage across automatic and manual checkpoints.
- Zero-data-loss restore semantics and verifiable integrity (`slotone verify`).
