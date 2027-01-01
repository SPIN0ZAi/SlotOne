# SlotOne roadmap v2

Reviewed on 31 December 2026 against `main` at `2858266`. Work in order. A phase is done when its **gate** passes.

## Where the project stands

Phase 1 of the old roadmap is in (PRs #8 to #18). Checked independently on Linux:

- `cargo test --workspace`: 29 tests pass (there were 13).
- All five original attacks now fail: empty-save eviction, sync path traversal, pruned backups returning, one bad JSON locking history, skipped symlinks.
- A save folder that is itself a symlink stays a link after restore.

**Not verified:** Windows, NTFS junctions, restore while a game holds files open, the fuzz harnesses, the app window, CI status.

**Not started:** automatic backup, Google Drive, broader save discovery.

## Phase 1: finish the safety work

- [x] Show `health_warning` in the app. It reaches the CLI only, so a player cannot see that a backup looks empty or shrunken.
- [x] "Restore" and "Load & Play" default to the last **healthy** backup and confirm before using a flagged one.
- [x] Restore swaps folders. On Windows, test with the game running and with a locked file, and say "Close the game first".
- [x] A junction save folder survives restore (Windows test).
- [x] One tampered manifest stops the whole sync. Skip and report that game, continue the rest.
- [x] Run each fuzz target and record how long it ran. (`manifest`: 638,172 runs in 31s; `snapshot_meta`: 2,558,129 runs in 31s; `archive`: 55,091 runs in 31s via Linux `fuzz-smoke` CI run `53071330495`, 0 crashes.)

**Gate:** the above pass on Windows.

## Phase 2: UI overhaul and motion

### Why it can read as generated
- Nearly everything is a rounded card or a pill, with similar weight.
- Gradient and glass effects decorate without saying anything.
- Cover badges show the store, not the thing that matters: is this save safe?
- Cover art often has the title in it, and the title is printed over it again.
- Games showing 0.0 KiB appear beside real saves.

### Direction: the memory card
The name comes from memory card slot 1. Build on that one idea.

- Each backup is a **block** on the game's card. Block height shows size, colour and icon show health, a notch shows pinned.
- Home answers one question first: **"Are my saves safe?"** Then a short "needs attention" list, then recent games.
- Keep the mahogany and coral identity. Use flat solid surfaces. Coral means action only; green and amber mean status only.
- Glass effect only on things that float (drawer, dialogs).
- Bundle two open-licence fonts: Bricolage Grotesque for titles, Atkinson Hyperlegible Next for text. Allow them in the CSP as embedded files.
- Three corner sizes: blocks 4px, controls 8px, panels 16px.

```
┌ rail ┬───────────────────────────────┬ activity ─┐
│      │ 16 games protected            │ Backed up │
│      │ 2 need you   [Fix now]        │ Uploading │
│      ├───────────────────────────────┤ Verified  │
│      │ cover  name   ▮▮▮▮▯  4 min    │           │
│      │ cover  name   ▮▮▮    changed  │           │
└──────┴───────────────────────────────┴───────────┘
```

### Motion
Every animation must show that something changed. Use CSS and the View Transitions / Web Animations APIs; no library needed.

| Moment | Motion | Time |
|---|---|---|
| Open a game | Cover travels from grid into the detail page | 280 ms |
| Backup verified | A new block drops into the card and clicks into place (signature moment) | 350 ms |
| Restore | Timeline winds back to the chosen block, which lifts | 450 ms |
| Upload | The block fills from the bottom with real progress | live |
| Scan | Games appear as they are found | as found |
| Filter or sort | Cards move to new positions | 220 ms |
| Danger | One short amber pulse, never looping | 200 ms |

Remove the endlessly rotating statistics rings. Honour reduced motion. Animate mainly `transform` and `opacity`. Optional sounds, off by default.

### Engineering
- Split `app.js` (about 2,000 lines) into modules, with design tokens in one file.
- Add a browser preview with mock IPC, then screenshot tests (Playwright) for both themes.
- Virtualise long grids. Controller and keyboard navigation. WCAG AA contrast.

**Gate:** before and after screenshots, smooth on a 300-game mock library on a modest PC, and three gamers can restore a save without help.

## Phase 3: find every save
- [x] Fetch the [Ludusavi manifest](https://github.com/mtkennerly/ludusavi-manifest) automatically and cache it. Credit it and PCGamingWiki.
- [x] Scan AppData Local, LocalLow and Roaming through the manifest. Add GOG, EA, Battle.net, Xbox app, and Steam emulator folders.
- [x] Follow the real Windows Documents location (OneDrive redirection).
- [x] Add registry saves.
- [x] **"Find my save":** save in game, SlotOne shows what changed, one click tracks it.

**Gate:** a 30-game fixture set is detected, with no drive, home or system folder accepted.

## Phase 4: automatic backup
- [x] Opt-in tray app. Watch folders (`notify-debouncer-full`) and game processes (`sysinfo`).
- [x] Back up after writes settle and on game exit.
- [x] Keep all recent, then daily, weekly, monthly. Never remove the last healthy or a pinned backup.

**Gate:** an hour of real play, restorable from several points, with no clicks.

## Phase 5: Google Drive inside the app

Until this ships, the existing folder sync can point at a Google Drive for desktop folder.

- [x] Scope **`drive.file` only**. Google treats it as non-sensitive. It sees only files the app created or the user picked, so files dragged into the folder by hand are invisible to it.
- [x] Desktop OAuth with PKCE, system browser, `127.0.0.1` loopback.
- [x] Store the refresh token in Windows Credential Manager (`keyring`). Never in JSON or logs.
- Set the consent screen to **In production**. In Testing, refresh tokens expire after 7 days and automatic upload would stop.
- [x] Put a `Remote` trait under `sync.rs` (folder, Drive) so validation, tombstones and conflict rules are shared.
- [x] Upload blobs first, manifests last. Resumable uploads, retry with backoff, offline queue.
- [x] Verify hashes after download. Treat Drive content as hostile.
- [x] UI: Connect, account, space used, last successful upload, pause, Disconnect (revoke). Handle full storage.
- [x] Optional encryption, with a plain warning that a lost password means lost backups.
- **Owner does this by hand:** create the Google Cloud project, enable the Drive API, create a "Desktop app" client, publish the consent screen.

**Gate:** two PCs sync through one account; a conflict keeps both; pulling the network mid-upload corrupts nothing; still connected after 8 days.

## Phase 6: Save Finder (100% and other saves)

No source has a save for every game. The promise is: **search everywhere allowed, and say honestly when there is nothing.**

- [x] One search box per game. Providers: the existing GameBanana, Archive.org, NX_Saves, Apollo and PCSX2 sources, plus Nexus Mods.
- [x] Nexus: register the app before public release ([API policy](https://help.nexusmods.com/article/114-api-acceptable-use-policy)). Free accounts click "Mod Manager Download" on the site, then SlotOne catches the `nxm://` link. Premium can download directly.
- [x] Where no permitted API exists, open the site's search page and accept the dropped file. No scraping.
- [x] Filters: 100%, before final boss, new game plus, starter. Show platform, game version, date, size, author, account-bound warning.
- [x] **Try safely:** snapshot your save, install, play, one button back to yours.
- [x] **Cloud guard:** warn that Steam Cloud may put the old save back, and explain how to pause it.
- [x] Warn against using downloaded saves online (ban risk).
- Later: a `slotone-save-index` repo with links and compatibility reports, added by pull request. No rehosting.

**Gate:** ten popular games give either a working install and undo, or a clear "nothing found".

## Phase 7: features players need (Complete)

| Player problem | Feature |
|---|---|
| [Cloud overwrote progress](https://steamcommunity.com/discussions/forum/0/4343239957173923131/) | [x] "Cloud shield": back up before launch, compare after sync, offer to undo |
| [Saves not in the cloud](https://steamcommunity.com/app/1903340/discussions/0/592896433808516259) | [x] "Not covered by Steam Cloud" badge and format-day wizard |
| [Crash left a corrupt save](https://steamcommunity.com/app/1501750/discussions/0/3880472899718413789) | [x] "Last healthy version" button |
| Conflict popup with two timestamps | [x] Compare both: time, size, files changed; keep both |
| Moving between PC and Steam Deck | [x] Map Windows and Proton paths |
| Cannot find the save folder | [x] "Find my save" |

- [x] Format-day wizard that test-restores before saying "safe", named playthroughs and branches, before-mod snapshot, shareable progress card, Spanish, French and Arabic.

## Phase 8: ship and get noticed
- [x] Portable zip release workflow (`.github/workflows/release.yml`), `winget` & `Scoop` manifest templates (`packaging/`). *(Manual owner step: apply to [SignPath Foundation](https://signpath.org/terms) for Authenticode signing.)*
- README with a 15-second GIF: delete a save, get it back *(owner manual recording)*.
- [x] `docs/adr/`, threat model (`docs/THREAT_MODEL.md`), contributing guide (`CONTRIBUTING.md`), good first issues, honest benchmark (`docs/BENCHMARKS.md`).
- [x] Studied [Hoard](https://github.com/rleeon/hoard) positioning (clean-room MIT; differentiated on verified restore, format-day test-restore, and safe save trials).
- Show HN, r/rust, r/pcgaming, r/SteamDeck, following their rules *(owner manual launch)*.
