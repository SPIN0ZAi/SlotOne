# SlotOne Threat Model

## Assets Protected
- Player save files and historical vault snapshots (`blobs/`, `snapshots/`).
- Google Drive OAuth refresh tokens (stored in OS Credential Manager / `keyring`).
- User filesystem outside discovered/explicit save roots.

## Trust Boundaries & Mitigations

| Boundary | Threat | Mitigation |
|---|---|---|
| **Synced / Cloud Vaults** | Tampered manifests, path traversal (`../`), corrupt blobs | `validate_vault_id`, `validate_sha256_hex`, `verify_and_install_blob` (SHA-256 check on temp file before atomic rename); invalid games are isolated into `skipped_games` or `quarantine/`. |
| **Community Save Archives** | Zip Slip, symlinks, executables (`.exe`, `.bat`, `.ps1`, `.dll`) | `is_dangerous_extension` blocks executables; `normalize_rel_path` + `safe_join` reject traversal; HTTPS allowlist + redirect check blocks unapproved hosts. |
| **WebView UI** | XSS / remote script injection | Strict CSP (`default-src 'none'`, `connect-src 'none'`); zero `innerHTML` enforced by `ui_static_xss_and_csp_invariants`; bundled fonts & CSS/JS. |
| **Windows Save Paths & Symlinks** | Junction/symlink cycles, unsafe root (`C:\`, `%USERPROFILE%`) | `is_unsafe_save_root()` pre-stat guard; cycle-safe `walk_save_tree`; NTFS junction preservation on restore. |
| **OAuth Tokens** | Plaintext credential leakage | `drive.file` scope only; `OAuthTokens` & `PkceChallenge` redact secrets in `Debug`; refresh tokens stored only in OS `keyring`. |
