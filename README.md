# SlotOne

**A fast, clean-room, content-addressed game save time machine built in Rust.**  
*Git-style SHA-256 + Zstd snapshots, conflict-safe folder sync, auto-discovery across storefronts & emulators, a Liquid Glass desktop UI, and full `--json` CLI parity.*

---

## Why SlotOne?

Backups shouldn't overwrite your 40-hour save, silently fail on missing directories, or require spinning up background cloud daemons. **SlotOne** fixes the top pain points reported by save-backup users in one zero-bloat Rust binary:

| Real-World Pain Point | How SlotOne Solves It |
| :--- | :--- |
| Duplicate full copies waste disk | **Content-addressed SHA-256 + Zstd blob vault** (`blobs/<prefix>/<hash>.zst`) — unchanged files consume 0 extra bytes |
| Restoring fails when a game folder was wiped | **Safe atomic restore** automatically recreates missing directories & takes a **pre-restore safety snapshot** first |
| Cross-OS path separator bugs & traversal | Strict POSIX `/` normalization & traversal guard on every archived relative path |
| Empty `<storeUserId>` collapsing to parent dirs | Strict template variable validation refuses to widen unresolved/empty tokens |
| Freezing on huge manifests | **Lazy on-disk scanning** — only stats roots that actually exist |
| Multi-library Steam / Proton / Bottles / Epic | Native parsers for `libraryfolders.vdf`, `compatdata`, Bottles prefixes, Epic `.item` manifests & major emulators |
| Lost saves from silent cloud overwrites | **Pure-Rust conflict-safe vault sync** over Syncthing, OneDrive, Google Drive, LAN SMB, or USB — divergent heads are preserved and flagged |
| Background sync daemon zombies | Zero external `rclone` child processes — deterministic in-process file I/O |
| Accessibility & scripting gaps | Semantic accessible DOM/ARIA WebView (`wry`/`tao`) **plus** 1:1 CLI parity with `--json` output |
| Accidental cleanup of important saves | Pin checkpoints & run `slotone clean` — never removes pinned or latest snapshots |
| Upstream manifest path changes | Records path fingerprints and requires `--accept-drift` before changing targets |

---

## Supported Discovery (100% Clean-Room)

- **PC Storefronts & Standard Folders:** Steam (multi-library `libraryfolders.vdf` + `appmanifest_*.acf` game names + official capsule posters + Proton `compatdata`), Epic `.item` manifests, Ubisoft Connect, Windows `Saved Games`, `Documents\My Games`, direct save-bearing `Documents` folders, Linux Bottles Wine prefixes, plus custom user-defined folders.
- **Per-Game Emulator Parsers:** Ryujinx (`ExtraData0` Title ID + `gui/metadata.json` title/playtime + local `app.ico`), Cemu (`meta/meta.xml` titles), PCSX2 (`.ps2` memory cards + `.p2s` save states across `memcards/` & `sstates/` matched to local `covers/<SERIAL>.png`).
- **Additional Emulators:** DuckStation (PS1), RPCS3 (PS3), shadPS4 (PS4), Vita3K (PS Vita), PPSSPP (PSP), Eden (Switch), Dolphin (GameCube/Wii), Xenia (Xbox 360), RetroArch.
- **External Manifests:** Import standard Ludusavi-format YAML manifests with `--os`, `--store`, and path-drift protection (`slotone import-manifest`).

## Desktop Library UI

- **Playnite × Liquid Glass × Slot 1 aesthetic** (`wry`/`tao` native desktop host) with Dark & Light themes, frosted platform sidebar with live counts, `Ctrl+K` instant search, sort controls, and Poster Grid / Compact List views.
- **Slide-over Game Detail Drawer** with blurred hero art, formatted playtime, exact save path, `Snapshot Now` / `Open Folder` / `Copy Path` actions, **Snapshots** timeline tab (restore + pin), and **Save Files** browser tab.

*(SlotOne contains zero game files, zero encryption keys, and zero third-party copyrighted assets.)*

---

## Quick Start

### Launch Desktop UI
```bash
cargo run --release
```

### CLI Parity (Scriptable with `--json`)
```bash
slotone scan --json
slotone snapshot-all --source ps2
slotone snapshot my-game "My Game" custom "C:\Path\To\Saves" --note "Before ending"
slotone history my-game
slotone diff my-game <older_id> <newer_id>
slotone restore my-game <snapshot_id>
slotone pin my-game <snapshot_id>
slotone verify
slotone clean --keep 10
slotone sync "D:\Synced\SlotOneVault"
slotone import-manifest path\to\manifest.yaml --os windows
slotone export-custom my_custom_games.json
```

---

## Building & Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
```

### Core Guarantees
- `#![forbid(unsafe_code)]` across the entire `slotone-core` crate
- Atomic temp-file + rename writes for every blob, snapshot manifest, and restored save file
- SHA-256 verification on restore and full `verify` audits

---

## License

MIT License — see [LICENSE](LICENSE).
