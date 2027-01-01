# ADR 0003: Google Drive `drive.file` Scope, PKCE Loopback OAuth, and OS Keyring

- **Status:** Accepted
- **Date:** 2027-01-01

## Context
Cloud save sync needs access to user-owned Google Drive storage without requesting broad `drive` read/write access over unrelated personal files or storing plaintext refresh tokens in `settings.json`.

## Decision
1. Request strictly `https://www.googleapis.com/auth/drive.file` (non-sensitive scope; sees only files created by SlotOne).
2. Authenticate using Desktop OAuth 2.0 PKCE (`S256`) via system browser + `127.0.0.1:0` loopback listener with CSRF `state` verification.
3. Store refresh tokens exclusively in the OS credential store via `keyring` (`KeyringTokenStore`), never in JSON files or debug logs.

## Consequences
- Minimal blast radius if a token is compromised.
- Maintainer/owner publishes a Google Cloud Desktop OAuth client (`In production` consent screen) so refresh tokens do not expire after 7 days.
