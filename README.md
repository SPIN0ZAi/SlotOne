<p align="center">
  <img src="docs/brand/slotone-mark.svg" width="96" height="96" alt="SlotOne Logo" />
</p>

<h1 align="center">SlotOne</h1>

<p align="center">
  <strong>Content-addressed game save time machine, unified Game Hub &amp; launcher — built in Rust.</strong><br/>
  <em>SHA-256 + Zstd deduplicated snapshots · Zero-daemon conflict-safe sync · Live playtime &amp; session telemetry · Auto-discovery across storefronts &amp; emulators · Full <code>--json</code> CLI parity.</em>
</p>

<p align="center">
  <a href="https://github.com/SPIN0ZAi/SlotOne/actions/workflows/ci.yml"><img src="https://github.com/SPIN0ZAi/SlotOne/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <img src="https://img.shields.io/badge/Rust-2024%20Edition-e85f60?style=flat-square&logo=rust&logoColor=white" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/unsafe-forbid-34d399?style=flat-square" alt="forbid(unsafe_code)" />
  <img src="https://img.shields.io/badge/License-MIT-fce3cf?style=flat-square&labelColor=3b171c" alt="MIT License" />
  <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20Linux-8b6ff7?style=flat-square" alt="Windows | Linux" />
</p>

<p align="center">
  <a href="#showcase">Showcase</a> ·
  <a href="#why-slotone">Why SlotOne?</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#brand--palette">Brand Palette</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#cli-reference">CLI Reference</a>
</p>

---

## Showcase

<p align="center">
  <img src="docs/assets/home-dark.png" alt="SlotOne Home Dashboard — Wine Mahogany Glass (Dark Mode)" width="100%" />
</p>

<table>
  <tr>
    <td width="50%"><img src="docs/assets/library-dark.png" alt="Unified Game Library with Favorites, Playable Filter & Cached HD Posters" /><br/><sub><b>Unified Game Library</b> — 1 card per game across saves &amp; installed binaries, <code>★ Favorites</code>, <code>Playable</code> filter, and zero-flicker cached artwork.</sub></td>
    <td width="50%"><img src="docs/assets/game-hub-drawer.png" alt="5-Tab Game Detail Drawer with Store Metadata, Specs, Sessions & Recommendations" /><br/><sub><b>5-Tab Game Hub Drawer</b> — Overview, Saves (<code>Load &amp; Play</code>), Sessions, Achievements, Files, Store/Guides links, Min Specs &amp; franchise recommendations.</sub></td>
  </tr>
  <tr>
    <td colspan="2" align="center"><img src="docs/assets/home-light.png" alt="SlotOne Rose-Cream Light Theme" width="88%" /><br/><sub><b>Rose-Cream Light Theme</b> — Switch themes anytime with <code>◐</code>; respects <code>prefers-reduced-motion</code> and full keyboard navigation.</sub></td>
  </tr>
</table>

---

## Why SlotOne?

Traditional save backup tools overwrite full folders, silently break on missing directories, freeze on large manifests, or spawn brittle background sync daemons. **SlotOne** engineers every layer around data safety and speed:

| Real-World Problem | How SlotOne Solves It |
| :--- | :--- |
| Duplicate full backups eat disk | **Content-addressed SHA-256 + Zstd blob vault** (`blobs/<prefix>/<hash>.zst`) — unchanged files occupy **0 extra bytes**. |
| Restoring fails when a save dir was wiped | **Atomic safe restore** recreates missing parent directories & creates an **auto pre-restore safety snapshot** first. |
| Cross-OS separator & traversal bugs | Strict POSIX `/` normalization and `safe_join` traversal guard on every archived relative path. |
| Empty `<storeUserId>` collapsing to parent dirs | Template expansion rejects unresolved or empty tokens before scanning. |
| Duplicate cards across Steam + Saved Games + Documents | **Unified Game Hub** merges matching PC save roots into **one card** (`saveRoots[]`) while keeping emulator platforms distinct. |
| Broken external cover hotlinks in WebView2 | Native **`slotoneart` custom protocol** serves cached local bytes directly from disk — zero base64 IPC lag, offline-ready, zero hover flicker. |
| Silent cloud overwrites & zombie `rclone` processes | **Pure-Rust conflict-safe vault sync** over Google Drive, OneDrive, Dropbox, Syncthing, USB, or LAN SMB — divergent heads are preserved and flagged. |
| Forgetting which save corresponds to which playthrough | **Pin checkpoints**, attach notes, browse files inside any save slot, or launch directly with **`Load & Play`**. |
| No playtime or install visibility | Local **`telemetry.json`** tracks **Total Played**, **Last Played**, **Session History**, **Live Timers**, **Favorites (`★`)**, install size, install date & PE `FileVersion`. |
| Poor accessibility / missing scripting | Labeled collapsible HCI sidebar + ARIA roles + full **1:1 `--json` CLI parity**. |

---

## Formatting Your PC? One-Click PC Wipe Rescue

Reinstalling Windows or switching laptops? Click **`PC Rescue`** in the top bar (or inside **Sync & Health**) to:
1. **Export everything** into one portable, ZIP64 + Deflate `.zip` archive (`SlotOne-PC-Rescue-YYYY-MM-DD.zip`) containing every discovered save folder, your **Favorites (`★`)**, playtime/session history (`telemetry.json`), custom folders (`custom_games.json`), and per-file **SHA-256** checksums.
2. **Restore on a fresh PC** with **one click** — SlotOne previews every destination, **automatically remaps paths across different Windows usernames** (`{winSavedGames}`, `{winDocuments}`, `{winAppData}`, `{winLocalAppData}`), creates every missing directory, takes pre-restore safety backups if files already exist, blocks Zip-Slip path traversal, and verifies every SHA-256 checksum.

---

## Smart Drop-In Save Installer & Community Save Hub

Want to try a 100% save, starter save, or boss checkpoint? Drag and drop any `.zip`, `.7z`, `.rar`, save folder, or raw save file directly onto SlotOne — or open the **`Community`** tab inside any game drawer:
- **Zero-guesswork matching:** Peels random wrapper folders (`"100% Save by X/"`), ignores `README.txt` / OS clutter, matches existing save filenames & TitleIDs/serials, and **remaps foreign profile/account ID folders** (e.g. `users/7656119...` → your local folder).
- **Security first:** Blocks executables/scripts (`.exe`, `.dll`, `.bat`, `.ps1`, `.vbs`, `.lnk`, etc.), enforces Zip-Slip & decompression-bomb limits, warns honestly on account/checksum-bound saves (FromSoftware `.sl2`, RE Engine, etc.), and takes an **auto pre-install Vault snapshot** with a 1-click **Undo & Restore Original** button.
- **Clean, keyless Community Save sources:** Queries **GameBanana API v11** (filtered strictly to save files, excluding code mods), **Internet Archive (`archive.org`)**, **`Viren070/NX_Saves`** (Switch), **`bucanero/apollo-saves`** (PS1/PS2/PS3/PS4/PSP/PSV), and **`PCSX2-Save-Files`** directly upstream — no scraping, no re-hosting, and HTTPS domain allowlisting on downloads.
- **Optional Nexus Mods `nxm://` handler:** Opt-in per-user Windows URI registration (`HKCU\Software\Classes\nxm`, zero admin required) + local personal API key support for catching *Mod Manager Download* links straight into the safety preview.

---

## Features at a Glance

### Unified Save Discovery (100% Clean-Room)
- **Storefronts & PC Folders:** Multi-library Steam (`libraryfolders.vdf` + `appmanifest_*.acf` + Proton `compatdata`), Epic `.item` manifests, Ubisoft Connect, Linux Bottles prefixes, Windows `Saved Games`, `Documents\My Games`, direct save-bearing `Documents` folders, and custom user directories.
- **Per-Game Emulator Parsers:** Ryujinx (`ExtraData0` Title ID + `metadata.json` playtime + `app.ico` + slot disambiguation), Cemu (`meta/meta.xml` titles), PCSX2 (`.ps2` memory cards isolated from the games grid + `.p2s` savestates across `memcards/` & `sstates/` matched to local `covers/<SERIAL>.png`).
- **Additional Emulators:** DuckStation (PS1), RPCS3 (PS3), shadPS4 (PS4), Vita3K (PS Vita), PPSSPP (PSP), Dolphin (GC/Wii), Eden (Switch), Xenia (Xbox 360), RetroArch.
- **Publisher Container Expansion:** Automatically drills 1 level inside multi-game studio directories so individual titles surface cleanly without hiding saves behind studio names.
- **External Manifests:** Import standard Ludusavi-format YAML manifests with `--os`, `--store`, and path-drift protection (`--accept-drift`).

### Game Hub, Launcher & Telemetry
- **Installed Game & `.exe` Scanner:** Auto-discovers Steam apps, Epic manifests, and user-added local game library folders (depth ≤ 4 heuristic scoring skipping uninstallers/redistributables/crash handlers).
- **Save-Swap & Launch (`▶ Load & Play`):** Safely snapshots your current progress, restores the chosen checkpoint, and launches the game immediately.
- **Session Tracking & Favorites:** Automatic exit waiter for direct `.exe` launches, live in-drawer timer for Steam URI launches, **Favorites (`★`)** persisted locally.
- **Store Metadata & Local Discovery:** Optional keyless Steam Store `appdetails` enrichment (description, genres, minimum requirements, achievement count/highlights, allowlisted Store/Guides/PCGamingWiki links) + **More in Your Library** franchise cross-links.

### Artwork Pipeline (Zero API Key Required)
1. Local emulator artwork (`PCSX2/covers/<SERIAL>.png`, Ryujinx `app.ico`).
2. Direct Steam AppID posters (`library_600x900.jpg`) & hero art (`library_hero.jpg`) via Cloudflare & Akamai CDNs.
3. Public PS2 serial covers (`xlenore/ps2-covers`).
4. Optional **SteamGridDB API v2** key (stored strictly locally in `settings.json`) for Switch, Wii U & custom art with token-similarity guards.
5. Keyless Steam Store Search fallback + CamelCase title humanizer (`LostSoulAside` → `Lost Soul Aside`, `FalloutNV` → `Fallout: New Vegas`, `GTAV Enhanced` → `Grand Theft Auto V Enhanced`).

---

## Architecture

```mermaid
flowchart LR
    subgraph Sources["Local Sources (Read-Only Scan)"]
        S1["Steam VDF / ACF\nEpic .item / Local .exe"]
        S2["Ryujinx · Cemu · PCSX2\nDolphin · RPCS3 · RetroArch"]
        S3["Saved Games · My Games\nDocuments · Custom Folders"]
    end

    subgraph Core["slotone-core (#![forbid(unsafe_code)])"]
        D["discovery.rs\n& launcher.rs"]
        V["store.rs\nSHA-256 + Zstd Vault"]
        SN["snapshot.rs\nDiff & Safe Restore"]
        SY["sync.rs\nConflict-Safe Merge"]
        M["manifest.rs\nYAML + Drift Guard"]
    end

    subgraph App["slotone Desktop & CLI"]
        ART["artwork.rs\nslotoneart:// Cache"]
        TEL["telemetry.rs\nSessions · Favorites · Store"]
        UI["wry / tao WebView\nWarm Glass UI"]
        CLI["1:1 --json CLI"]
    end

    Sources --> D
    D --> UI
    D --> CLI
    UI --> SN --> V
    CLI --> SN
    V --> SY
    ART --> UI
    TEL --> UI
    M --> D
```

---

## Brand & Palette

SlotOne's visual identity combines **PS2 Memory Card Slot 1** nostalgia with warm frosted mahogany glass:

| Token | Hex | Role |
| :--- | :--- | :--- |
| **Wine Mahogany** | `#3B171C` / `#2B0F14` | Primary app frame & dark backdrop |
| **Espresso Glass** | `#260F14` | Elevated frosted cards & drawers |
| **SlotOne Coral** | `#E85F60` / `#FF7F76` | Primary CTAs, active indicators & Play buttons |
| **Warm Peach Cream** | `#FCE3CF` | Status pills, light theme highlights |
| **Memory Card Plum** | `#8B6FF7` | Statistics accents & PS2 system badges |
| **Emerald Safe Sync** | `#34D399` | Verified backups, `Ready to Play`, live session dot |
| **Rose-Cream Canvas** | `#F6E0DD` | Alternate light theme shell |

---

## Quick Start

### Build & Run Desktop App
```bash
git clone https://github.com/SPIN0ZAi/SlotOne.git
cd SlotOne
cargo run --release
```

### Launch Prebuilt Binary (Windows)
```powershell
.\target\release\slotone.exe
```

### Local Data Paths (Never Committed)
- **Windows:** `%LOCALAPPDATA%\SlotOne\` (`vault/`, `covers/`, `settings.json`, `telemetry.json`, `custom_games.json`)
- **Linux:** `~/.local/share/slotone/`

---

## CLI Reference

Every core feature works headlessly with `--json` output for scripting and automation:

```bash
slotone scan --json
slotone snapshot-all --source ps2
slotone snapshot my-game "My Game" custom "C:\Path\To\Saves" --note "Before ending"
slotone list --json
slotone history my-game
slotone diff my-game <older_id> <newer_id>
slotone restore my-game <snapshot_id>
slotone pin my-game <snapshot_id>
slotone verify
slotone clean --keep 10
slotone sync "D:\Synced\SlotOneVault"
slotone add-custom "My Game" custom "C:\Path\To\Saves"
slotone import-manifest path\to\manifest.yaml --os windows
slotone export-custom my_custom_games.json
slotone export-pc "E:\SlotOne-PC-Rescue.zip"
slotone import-pc "E:\SlotOne-PC-Rescue.zip" --dry-run
slotone import-pc "E:\SlotOne-PC-Rescue.zip"
slotone install-save "C:\Downloads\100_percent_save.7z" --dry-run
slotone install-save "C:\Downloads\100_percent_save.zip"
slotone nxm "nxm://cyberpunk2077/mods/1234/files/5678?key=...&expires=..."
```

---

## Development & Verification

```bash
node --check app/static/app.js
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --manifest-path crates/slotone-core/fuzz/Cargo.toml
cargo build --release
```

### Engineering Guarantees
- `#![forbid(unsafe_code)]` across the entire `slotone-core` crate (verified by `proptest` invariants and `cargo-fuzz` libFuzzer+ASan runs on Linux via `.github/workflows/fuzz.yml` for YAML manifests, `SnapshotMeta` JSON, and save archives)
- Atomic unique temp-file (`PID + seq`) + `sync_all` + rename writes and advisory OS vault locks (`.slotone.lock`) across every blob, snapshot manifest, telemetry write, and restored file
- Single-pass SHA-256 + Zstd `put_file` streaming with source size/mtime stability verification (zero TOCTOU blob corruption)
- Staged atomic folder-swap snapshot restore with SHA-256 pre-verification, stale-file cleanup, automatic cross-PC user-profile path resolution, and explicit `"Close the game first"` protection (`SlotOneError::SaveInUse` + active-session check) when a game is running or holds a locked save file on Windows
- Empty or sharply shrunken snapshots are flagged (`health_warning` / `SnapshotMeta::effective_health_warning()`), surfaced visibly in both the desktop UI (drawer warning banner, per-backup warning cards/chips, library/home badges, and backup toasts) and CLI, and can never evict the last healthy backup during `clean`. Default **Go back to last healthy save** and **Load & Play (Healthy)** actions target `Vault::latest_healthy_snapshot`, and restoring or launching from any flagged backup requires explicit user confirmation (`confirmFlagged: true` via `#flagged-restore-dialog`).
- Zero external cloud daemons, zero analytics, zero API keys stored in git
- Strict allowlisted external browser links (`store.steampowered.com`, `steamcommunity.com`, `pcgamingwiki.com`, `gamebanana.com`, `www.nexusmods.com`, and verified open-source save repositories)
- Strict ID (`[A-Za-z0-9_-]`) and 64-char SHA-256 hex validation across vault reads, writes, and `sync` before any file copy occurs (games with tampered manifests are skipped and reported in `SyncReport.skipped_games` so healthy games still sync), plus Zstd + SHA-256 verification on synced blobs
- Strict HTTPS domain allowlist enforced on every HTTP download redirect hop (`.redirects(0)`) so community downloads cannot bounce to untrusted hosts
- Strict WebView Content-Security-Policy (`default-src 'none'`, `connect-src 'none'`), DOM-safe rendering with zero `innerHTML` sinks, and non-blocking cancellable background worker IPC for sync, scan, verify, snapshot, and restore operations
- Deletion tombstones (`tombstones/<game_id>.json`) keep pruned unpinned snapshots from resurrecting across `sync`, while protecting pinned peer backups
- Empty or corrupt snapshot JSON manifests are quarantined to `quarantine/<game_id>/` and surfaced in `verify` instead of locking history or cleanup
- Cycle-guarded save-tree traversal (`walk_save_tree`) safely follows symlinks and Windows NTFS junctions without infinite loops or broken-link crashes
- Direct safe executable spawning (no shell string interpolation)

---

## Free Cloud Sync Architecture

SlotOne intentionally uses **Bring Your Own Cloud (BYOC)** via conflict-safe folder sync (`slotone sync <folder>`). Point it at **OneDrive, Google Drive, Dropbox, Syncthing, USB, or a LAN share** for unlimited free cross-device backups with zero central server cost or Terms of Service risks.

---

## Contributing & Workflow

1. Branch from `main` (`feat/...`, `fix/...`, `docs/...`).
2. Keep PRs focused and include verification output (`fmt`, `clippy`, `test`).
3. Ensure CI (`verify-windows` & `verify-linux`) passes before merging.

## License

MIT License — see [LICENSE](LICENSE). Optional `.rar` extraction uses pure-Rust `unrar-rs` (extraction-only per RARLAB format terms; SlotOne never creates `.rar` archives).
