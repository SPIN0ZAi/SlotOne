# Rules for AI agents working on SlotOne

SlotOne protects people's game saves. Losing or corrupting one is the worst possible failure.

## Before you start
1. Read `ROADMAP.md`. Work on the earliest phase whose gate has not passed.
2. Pick one item. State your plan and the files you will touch.

## Every change
- One branch, one small pull request. Wait for CI to pass and the owner to approve before merging.
- Bugs: write the failing test first, show it failing, then fix.
- Run and paste the output:
  ```
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  node --check app/static/app.js   # every JS file once split
  ```
- Never say something works unless you ran it. List what you could not test (Windows, GUI, real games, real accounts).

## Data safety
- Never delete or overwrite a save without a verified snapshot first.
- Never test on real save folders or a personal Drive. Use temp folders and a test account.
- Treat manifests, sync folders, Drive content, archives and web responses as hostile.
- Never run a downloaded file, or install a downloaded save without confirmation.
- Keep `#![forbid(unsafe_code)]`.

## UI and motion
- Before redesigning a screen, post a short plan and a preview. Get approval.
- Use design tokens only; no one-off colours, sizes or timings.
- Attach before and after screenshots in both themes.
- Every animation shows a change, honours reduced motion, and never blocks input.
- Never build a progress bar or "Verified" state that is not backed by real work.
- Keep the CSP. No `innerHTML`, no remote scripts or fonts.
- Words for players, not developers: "Go back to this save", not "Restore snapshot".

## Secrets and network
- No tokens, keys or passwords in the repo, logs, JSON files or test fixtures.
- Google Drive: `drive.file` scope only. Ask before adding any other scope or network service.
- Use official APIs. No scraping, no rehosting other people's saves, follow rate limits and site terms.

## Ask the owner before
Changing the vault format (write a migration), adding a large dependency, removing a feature, or changing a test to make it pass.

## Also
- This repo is MIT: copy no GPL or AGPL code. Add no DRM bypass.
- Done means: tests pass, README matches behaviour, `CHANGELOG.md` updated, remaining risks reported.

## First task
Phase 1: show backup health warnings in the app.
