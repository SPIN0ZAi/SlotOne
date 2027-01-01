#![allow(dead_code)]
//! Google Drive API v3 `SyncRemote` implementation (`drive.file` scope only).
//!
//! Security & reliability invariants:
//! - Blobs are uploaded before snapshot manifests (guaranteed by `SyncRemote`).
//! - Uses Drive resumable uploads (`uploadType=resumable`) with exponential backoff on 429/5xx.
//! - Treats all Drive filenames, JSON metadata, and downloaded bytes as hostile: validates IDs,
//!   hashes, and verifies every downloaded blob's SHA-256 via `verify_and_install_blob`.
//! - Persists only non-secret sync metadata (`drive_offline_queue.json`); tokens live in `keyring`.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use slotone_core::path_safety::{unique_temp_path, validate_sha256_hex, validate_vault_id};
use slotone_core::sync::{SyncRemote, verify_and_install_blob};
use slotone_core::{DeletionTombstone, Result, SlotOneError, SnapshotMeta, Vault};

pub const GOOGLE_DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
pub const GOOGLE_DRIVE_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";
const ROOT_FOLDER_NAME: &str = "SlotOne";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveQuotaInfo {
    pub account_email: Option<String>,
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DriveOfflineQueue {
    pub pending_sync: bool,
    pub queued_at_unix: u64,
    pub last_error: Option<String>,
}

impl DriveOfflineQueue {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into());
        fs::write(path, json)
    }

    pub fn mark_pending(path: &Path, err: &str) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let q = Self {
            pending_sync: true,
            queued_at_unix: now,
            last_error: Some(err.to_string()),
        };
        let _ = q.save(path);
    }

    pub fn clear(path: &Path) {
        let _ = fs::remove_file(path);
    }
}

#[derive(Debug, Deserialize)]
struct DriveAboutResp {
    user: Option<DriveUser>,
    #[serde(rename = "storageQuota")]
    storage_quota: Option<DriveStorageQuota>,
}

#[derive(Debug, Deserialize)]
struct DriveUser {
    #[serde(rename = "emailAddress")]
    email_address: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DriveStorageQuota {
    usage: Option<String>,
    limit: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct DriveFileItem {
    id: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct DriveFileListResp {
    files: Vec<DriveFileItem>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

pub struct DriveRemote {
    access_token: String,
    api_base: String,
    upload_base: String,
    agent: ureq::Agent,
    root_folder_id: Mutex<Option<String>>,
    file_index: Mutex<Option<BTreeMap<String, String>>>,
}

impl DriveRemote {
    pub fn new(access_token: impl Into<String>) -> Self {
        Self::with_endpoints(
            access_token,
            GOOGLE_DRIVE_API_BASE,
            GOOGLE_DRIVE_UPLOAD_BASE,
        )
    }

    pub fn with_endpoints(
        access_token: impl Into<String>,
        api_base: impl Into<String>,
        upload_base: impl Into<String>,
    ) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(30))
            .build();
        Self {
            access_token: access_token.into(),
            api_base: api_base.into().trim_end_matches('/').to_string(),
            upload_base: upload_base.into().trim_end_matches('/').to_string(),
            agent,
            root_folder_id: Mutex::new(None),
            file_index: Mutex::new(None),
        }
    }

    pub fn fetch_quota_info(&self) -> Result<DriveQuotaInfo> {
        let url = format!(
            "{}/about?fields=user(emailAddress),storageQuota(usage,limit)",
            self.api_base
        );
        let resp: DriveAboutResp = self.get_json(&url)?;
        Ok(DriveQuotaInfo {
            account_email: resp.user.and_then(|u| u.email_address),
            used_bytes: resp
                .storage_quota
                .as_ref()
                .and_then(|q| q.usage.as_deref())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            limit_bytes: resp
                .storage_quota
                .as_ref()
                .and_then(|q| q.limit.as_deref())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
        })
    }

    fn ensure_root_folder_id(&self) -> Result<String> {
        if let Some(id) = self.root_folder_id.lock().unwrap().clone() {
            return Ok(id);
        }
        let query = format!(
            "name='{ROOT_FOLDER_NAME}' and mimeType='application/vnd.google-apps.folder' and trashed=false"
        );
        let url = format!(
            "{}/files?q={}&fields=files(id,name)",
            self.api_base,
            pct_encode(&query)
        );
        let list: DriveFileListResp = self.get_json(&url)?;
        let id = if let Some(existing) = list.files.into_iter().next() {
            existing.id
        } else {
            let create_url = format!("{}/files?fields=id,name", self.api_base);
            let body = serde_json::json!({
                "name": ROOT_FOLDER_NAME,
                "mimeType": "application/vnd.google-apps.folder"
            });
            let created: DriveFileItem = self.post_json(&create_url, &body)?;
            created.id
        };
        *self.root_folder_id.lock().unwrap() = Some(id.clone());
        Ok(id)
    }

    fn ensure_file_index(&self) -> Result<BTreeMap<String, String>> {
        if let Some(idx) = self.file_index.lock().unwrap().clone() {
            return Ok(idx);
        }
        let folder_id = self.ensure_root_folder_id()?;
        let mut map = BTreeMap::new();
        let mut page_token: Option<String> = None;
        loop {
            let query = format!("'{folder_id}' in parents and trashed=false");
            let mut url = format!(
                "{}/files?q={}&pageSize=1000&fields=nextPageToken,files(id,name)",
                self.api_base,
                pct_encode(&query)
            );
            if let Some(tok) = &page_token {
                url.push_str("&pageToken=");
                url.push_str(&pct_encode(tok));
            }
            let list: DriveFileListResp = self.get_json(&url)?;
            for item in list.files {
                map.insert(item.name, item.id);
            }
            match list.next_page_token {
                Some(tok) if !tok.is_empty() => page_token = Some(tok),
                _ => break,
            }
        }
        *self.file_index.lock().unwrap() = Some(map.clone());
        Ok(map)
    }

    fn download_bytes(&self, file_id: &str) -> Result<Vec<u8>> {
        let url = format!("{}/files/{}?alt=media", self.api_base, pct_encode(file_id));
        self.retry_request(|| {
            let resp = self
                .agent
                .get(&url)
                .set("Authorization", &format!("Bearer {}", self.access_token))
                .call()
                .map_err(map_ureq_err)?;
            let mut buf = Vec::new();
            resp.into_reader()
                .take(128 * 1024 * 1024)
                .read_to_end(&mut buf)
                .map_err(|e| drive_err(format!("Drive read failed: {e}")))?;
            Ok(buf)
        })
    }

    fn upload_resumable(&self, name: &str, mime_type: &str, bytes: &[u8]) -> Result<String> {
        let folder_id = self.ensure_root_folder_id()?;
        let existing_id = self.ensure_file_index()?.get(name).cloned();

        let (method, init_url, meta) = if let Some(id) = existing_id {
            (
                "PATCH",
                format!(
                    "{}/files/{}?uploadType=resumable",
                    self.upload_base,
                    pct_encode(&id)
                ),
                serde_json::json!({ "name": name }),
            )
        } else {
            (
                "POST",
                format!("{}/files?uploadType=resumable", self.upload_base),
                serde_json::json!({
                    "name": name,
                    "parents": [folder_id],
                    "mimeType": mime_type
                }),
            )
        };

        let session_uri = self.retry_request(|| {
            let resp = self
                .agent
                .request(method, &init_url)
                .set("Authorization", &format!("Bearer {}", self.access_token))
                .set("X-Upload-Content-Type", mime_type)
                .set("X-Upload-Content-Length", &bytes.len().to_string())
                .send_json(meta.clone())
                .map_err(map_ureq_err)?;
            resp.header("Location")
                .map(|s| {
                    if s.starts_with("http://") || s.starts_with("https://") {
                        s.to_string()
                    } else {
                        format!("{}{}", self.upload_base, s)
                    }
                })
                .ok_or_else(|| drive_err("Drive resumable init missing Location header"))
        })?;

        let uploaded: DriveFileItem = self.retry_request(|| {
            let resp = self
                .agent
                .put(&session_uri)
                .set("Content-Type", mime_type)
                .send_bytes(bytes)
                .map_err(map_ureq_err)?;
            resp.into_json::<DriveFileItem>()
                .map_err(|e| drive_err(format!("Drive upload JSON parse error: {e}")))
        })?;

        if let Some(idx) = self.file_index.lock().unwrap().as_mut() {
            idx.insert(name.to_string(), uploaded.id.clone());
        }
        Ok(uploaded.id)
    }

    fn delete_file(&self, name: &str) -> Result<()> {
        let maybe_id = self.ensure_file_index()?.get(name).cloned();
        if let Some(id) = maybe_id {
            let url = format!("{}/files/{}", self.api_base, pct_encode(&id));
            self.retry_request(|| {
                let _ = self
                    .agent
                    .delete(&url)
                    .set("Authorization", &format!("Bearer {}", self.access_token))
                    .call()
                    .map_err(map_ureq_err)?;
                Ok(())
            })?;
            if let Some(idx) = self.file_index.lock().unwrap().as_mut() {
                idx.remove(name);
            }
        }
        Ok(())
    }

    fn get_json<T: for<'de> Deserialize<'de>>(&self, url: &str) -> Result<T> {
        self.retry_request(|| {
            let resp = self
                .agent
                .get(url)
                .set("Authorization", &format!("Bearer {}", self.access_token))
                .call()
                .map_err(map_ureq_err)?;
            resp.into_json::<T>()
                .map_err(|e| drive_err(format!("Drive JSON parse error: {e}")))
        })
    }

    fn post_json<T: for<'de> Deserialize<'de>>(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<T> {
        self.retry_request(|| {
            let resp = self
                .agent
                .post(url)
                .set("Authorization", &format!("Bearer {}", self.access_token))
                .send_json(body.clone())
                .map_err(map_ureq_err)?;
            resp.into_json::<T>()
                .map_err(|e| drive_err(format!("Drive JSON parse error: {e}")))
        })
    }

    fn retry_request<T, F>(&self, mut op: F) -> Result<T>
    where
        F: FnMut() -> Result<T>,
    {
        let delays_ms = [150u64, 400, 1000];
        let mut attempt = 0usize;
        loop {
            match op() {
                Ok(v) => return Ok(v),
                Err(e) if is_retryable_err(&e) && attempt < delays_ms.len() => {
                    std::thread::sleep(Duration::from_millis(delays_ms[attempt]));
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }
}

impl SyncRemote for DriveRemote {
    fn lock_with_local(&self, local: &Vault) -> Result<Box<dyn Any>> {
        Ok(Box::new(local.lock_exclusive()?))
    }

    fn list_blobs(&self) -> Result<BTreeSet<String>> {
        let idx = self.ensure_file_index()?;
        let mut out = BTreeSet::new();
        for name in idx.keys() {
            if let Some(sha) = parse_blob_filename(name)
                && validate_sha256_hex(sha).is_ok()
            {
                out.insert(sha.to_string());
            }
        }
        Ok(out)
    }

    fn load_all_tombstones(&self) -> Result<BTreeMap<String, BTreeMap<String, DeletionTombstone>>> {
        let idx = self.ensure_file_index()?;
        let mut out = BTreeMap::new();
        for (name, id) in &idx {
            if let Some(gid) = parse_tombstone_filename(name)
                && validate_vault_id(gid).is_ok()
            {
                let bytes = self.download_bytes(id)?;
                let map: BTreeMap<String, DeletionTombstone> = serde_json::from_slice(&bytes)
                    .map_err(|e| {
                        SlotOneError::CorruptVault(format!(
                            "Invalid Drive tombstone JSON for {gid}: {e}"
                        ))
                    })?;
                out.insert(gid.to_string(), map);
            }
        }
        Ok(out)
    }

    fn list_game_ids(&self) -> Result<Vec<String>> {
        let idx = self.ensure_file_index()?;
        let mut set = BTreeSet::new();
        for name in idx.keys() {
            if let Some((gid, _)) = parse_snap_filename(name) {
                set.insert(gid.to_string());
            }
        }
        Ok(set.into_iter().collect())
    }

    fn list_snapshots(&self, game_id: &str) -> Result<Vec<SnapshotMeta>> {
        validate_vault_id(game_id)?;
        let idx = self.ensure_file_index()?;
        let mut snaps = Vec::new();
        for (name, id) in &idx {
            if let Some((gid, sid)) = parse_snap_filename(name)
                && gid == game_id
            {
                validate_vault_id(sid)?;
                let bytes = self.download_bytes(id)?;
                let snap: SnapshotMeta = serde_json::from_slice(&bytes).map_err(|e| {
                    SlotOneError::CorruptVault(format!("Invalid Drive snapshot JSON {name}: {e}"))
                })?;
                if snap.game_id != game_id || snap.id != sid {
                    return Err(SlotOneError::CorruptVault(format!(
                        "Drive snapshot ID mismatch in {name}"
                    )));
                }
                snaps.push(snap);
            }
        }
        snaps.sort_by(|a, b| {
            b.created_unix
                .cmp(&a.created_unix)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(snaps)
    }

    fn merge_game_tombstones(
        &self,
        game_id: &str,
        entries: &BTreeMap<String, DeletionTombstone>,
    ) -> Result<()> {
        validate_vault_id(game_id)?;
        let name = tombstone_filename(game_id);
        let mut existing: BTreeMap<String, DeletionTombstone> =
            if let Some(id) = self.ensure_file_index()?.get(&name).cloned() {
                let bytes = self.download_bytes(&id)?;
                serde_json::from_slice(&bytes).unwrap_or_default()
            } else {
                BTreeMap::new()
            };
        let mut changed = false;
        for (sid, entry) in entries {
            validate_vault_id(sid)?;
            let replace = existing
                .get(sid)
                .is_none_or(|prev| entry.deleted_unix > prev.deleted_unix);
            if replace {
                existing.insert(sid.clone(), entry.clone());
                changed = true;
            }
        }
        if changed {
            let json = serde_json::to_vec_pretty(&existing)
                .map_err(|e| drive_err(format!("Tombstone serialize error: {e}")))?;
            self.upload_resumable(&name, "application/json", &json)?;
        }
        Ok(())
    }

    fn remove_snapshot(&self, game_id: &str, snapshot_id: &str) -> Result<()> {
        validate_vault_id(game_id)?;
        validate_vault_id(snapshot_id)?;
        self.delete_file(&snap_filename(game_id, snapshot_id))
    }

    fn gc_unreferenced_blobs(
        &self,
        live: &BTreeSet<String>,
        candidates: Option<&BTreeSet<String>>,
    ) -> Result<()> {
        let existing = self.list_blobs()?;
        for sha in existing {
            if !live.contains(&sha) && candidates.is_none_or(|c| c.contains(&sha)) {
                self.delete_file(&blob_filename(&sha))?;
            }
        }
        Ok(())
    }

    fn upload_blob(&self, sha256: &str, local_blob_path: &Path) -> Result<()> {
        validate_sha256_hex(sha256)?;
        let bytes = fs::read(local_blob_path)
            .map_err(|e| slotone_core::error::io_err(local_blob_path, e))?;
        self.upload_resumable(&blob_filename(sha256), "application/zstd", &bytes)?;
        Ok(())
    }

    fn download_blob(&self, sha256: &str, local_dest_path: &Path) -> Result<()> {
        validate_sha256_hex(sha256)?;
        let name = blob_filename(sha256);
        let id = self
            .ensure_file_index()?
            .get(&name)
            .cloned()
            .ok_or_else(|| SlotOneError::CorruptVault(format!("Missing Drive blob {name}")))?;
        let bytes = self.download_bytes(&id)?;
        let tmp = unique_temp_path(local_dest_path, "drive.dl.tmp");
        if let Some(parent) = tmp.parent() {
            fs::create_dir_all(parent).map_err(|e| slotone_core::error::io_err(parent, e))?;
        }
        fs::write(&tmp, &bytes).map_err(|e| slotone_core::error::io_err(&tmp, e))?;
        let res = verify_and_install_blob(&tmp, local_dest_path, sha256);
        let _ = fs::remove_file(&tmp);
        res
    }

    fn write_snapshot(&self, snap: &SnapshotMeta) -> Result<()> {
        validate_vault_id(&snap.game_id)?;
        validate_vault_id(&snap.id)?;
        let json = serde_json::to_vec_pretty(snap)
            .map_err(|e| drive_err(format!("Snapshot serialize error: {e}")))?;
        self.upload_resumable(
            &snap_filename(&snap.game_id, &snap.id),
            "application/json",
            &json,
        )?;
        Ok(())
    }
}

fn blob_filename(sha256: &str) -> String {
    format!("blob_{sha256}.zst")
}

fn parse_blob_filename(name: &str) -> Option<&str> {
    name.strip_prefix("blob_")?.strip_suffix(".zst")
}

fn snap_filename(game_id: &str, snapshot_id: &str) -> String {
    format!("snap_{game_id}__{snapshot_id}.json")
}

fn parse_snap_filename(name: &str) -> Option<(&str, &str)> {
    let body = name.strip_prefix("snap_")?.strip_suffix(".json")?;
    body.split_once("__")
}

fn tombstone_filename(game_id: &str) -> String {
    format!("tombstones_{game_id}.json")
}

fn parse_tombstone_filename(name: &str) -> Option<&str> {
    name.strip_prefix("tombstones_")?.strip_suffix(".json")
}

fn drive_err(msg: impl Into<String>) -> SlotOneError {
    SlotOneError::Io {
        path: PathBuf::from("google-drive"),
        source: std::io::Error::other(msg.into()),
    }
}

fn is_retryable_err(err: &SlotOneError) -> bool {
    let msg = err.to_string();
    msg.contains("[retryable]")
}

fn map_ureq_err(err: ureq::Error) -> SlotOneError {
    match err {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            if code == 507 || (code == 403 && body.contains("storageQuotaExceeded")) {
                drive_err(
                    "Google Drive storage is full (storageQuotaExceeded). Free up Drive space or disable non-essential backups.",
                )
            } else if code == 429 || (500..600).contains(&code) {
                drive_err(format!("[retryable] Google Drive HTTP {code}: {body}"))
            } else {
                drive_err(format!("Google Drive HTTP {code}: {body}"))
            }
        }
        ureq::Error::Transport(t) => {
            drive_err(format!("[retryable] Google Drive network error: {t}"))
        }
    }
}

fn pct_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use slotone_core::{create_snapshot, sync_vault_with_remote};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct MockDriveState {
        files: Mutex<BTreeMap<String, (String, Vec<u8>)>>,
        quota_full: AtomicBool,
        corrupt_downloads: AtomicBool,
        ops: Mutex<Vec<String>>,
    }

    fn spawn_mock_drive() -> (String, Arc<MockDriveState>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://127.0.0.1:{addr_port}", addr_port = addr.port());
        let state = Arc::new(MockDriveState {
            files: Mutex::new(BTreeMap::new()),
            quota_full: AtomicBool::new(false),
            corrupt_downloads: AtomicBool::new(false),
            ops: Mutex::new(Vec::new()),
        });
        let st = Arc::clone(&state);
        let base_clone = base.clone();
        std::thread::spawn(move || {
            let mut next_id = 1u64;
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                if reader.read_line(&mut req_line).is_err() || req_line.is_empty() {
                    continue;
                }
                let mut parts = req_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let target = parts.next().unwrap_or("");

                let mut content_len = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).is_err() || h == "\r\n" || h.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; content_len];
                if content_len > 0 {
                    let _ = reader.read_exact(&mut body);
                }

                let mut out_stream = stream;
                if method == "GET" && target.starts_with("/about") {
                    let resp = r#"{"user":{"emailAddress":"player@example.com"},"storageQuota":{"usage":"1048576","limit":"16106127360"}}"#;
                    send_http(
                        &mut out_stream,
                        200,
                        "application/json",
                        resp.as_bytes(),
                        &[],
                    );
                } else if method == "GET" && target.starts_with("/files?") {
                    let files = st.files.lock().unwrap();
                    let list: Vec<_> = files
                        .iter()
                        .map(|(id, (name, _))| serde_json::json!({"id": id, "name": name}))
                        .collect();
                    let json = serde_json::to_vec(&serde_json::json!({ "files": list })).unwrap();
                    send_http(&mut out_stream, 200, "application/json", &json, &[]);
                } else if method == "POST"
                    && target.starts_with("/files?")
                    && !target.contains("uploadType=resumable")
                {
                    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    let name = v["name"].as_str().unwrap().to_string();
                    let id = format!("f_{next_id}");
                    next_id += 1;
                    st.files
                        .lock()
                        .unwrap()
                        .insert(id.clone(), (name.clone(), Vec::new()));
                    let json =
                        serde_json::to_vec(&serde_json::json!({"id": id, "name": name})).unwrap();
                    send_http(&mut out_stream, 200, "application/json", &json, &[]);
                } else if (method == "POST" || method == "PATCH")
                    && target.contains("uploadType=resumable")
                {
                    if st.quota_full.load(Ordering::Relaxed) {
                        let err = r#"{"error":{"errors":[{"reason":"storageQuotaExceeded"}]}}"#;
                        send_http(
                            &mut out_stream,
                            403,
                            "application/json",
                            err.as_bytes(),
                            &[],
                        );
                        continue;
                    }
                    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    let name = v["name"].as_str().unwrap().to_string();
                    let id = if method == "PATCH" {
                        target
                            .trim_start_matches("/files/")
                            .split('?')
                            .next()
                            .unwrap()
                            .to_string()
                    } else {
                        let id = format!("f_{next_id}");
                        next_id += 1;
                        st.files
                            .lock()
                            .unwrap()
                            .insert(id.clone(), (name.clone(), Vec::new()));
                        id
                    };
                    let loc = format!("{base_clone}/upload_session/{id}");
                    send_http(
                        &mut out_stream,
                        200,
                        "application/json",
                        b"{}",
                        &[("Location", &loc)],
                    );
                } else if method == "PUT" && target.starts_with("/upload_session/") {
                    let id = target.trim_start_matches("/upload_session/");
                    let mut files = st.files.lock().unwrap();
                    let name = files.get(id).map(|(n, _)| n.clone()).unwrap_or_default();
                    st.ops.lock().unwrap().push(format!("upload:{name}"));
                    files.insert(id.to_string(), (name.clone(), body));
                    let json =
                        serde_json::to_vec(&serde_json::json!({"id": id, "name": name})).unwrap();
                    send_http(&mut out_stream, 200, "application/json", &json, &[]);
                } else if method == "GET"
                    && target.starts_with("/files/")
                    && target.ends_with("?alt=media")
                {
                    let id = target
                        .trim_start_matches("/files/")
                        .trim_end_matches("?alt=media");
                    let (name, bytes) = st
                        .files
                        .lock()
                        .unwrap()
                        .get(id)
                        .cloned()
                        .unwrap_or_default();
                    let payload = if st.corrupt_downloads.load(Ordering::Relaxed)
                        && name.starts_with("blob_")
                    {
                        b"hostile-corrupted-payload".to_vec()
                    } else {
                        bytes
                    };
                    send_http(
                        &mut out_stream,
                        200,
                        "application/octet-stream",
                        &payload,
                        &[],
                    );
                } else if method == "DELETE" && target.starts_with("/files/") {
                    let id = target.trim_start_matches("/files/");
                    st.files.lock().unwrap().remove(id);
                    send_http(&mut out_stream, 204, "application/json", b"", &[]);
                } else {
                    send_http(&mut out_stream, 404, "text/plain", b"not found", &[]);
                }
            }
        });
        (base, state)
    }

    fn send_http(
        stream: &mut std::net::TcpStream,
        status: u16,
        content_type: &str,
        body: &[u8],
        extra_headers: &[(&str, &str)],
    ) {
        let mut head = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (k, v) in extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    #[test]
    fn drive_remote_syncs_blobs_first_verifies_hashes_and_handles_quota() {
        let (base, state) = spawn_mock_drive();
        let dir = tempfile::tempdir().unwrap();

        let save_a = dir.path().join("save_a");
        fs::create_dir_all(&save_a).unwrap();
        fs::write(save_a.join("profile.sav"), b"save-data-v1").unwrap();

        let vault_a = Vault::open(dir.path().join("vault_a")).unwrap();
        create_snapshot(
            &vault_a, "hades-2", "Hades II", "custom", &save_a, None, false,
        )
        .unwrap();

        let remote_a = DriveRemote::with_endpoints("tok", &base, &base);
        let quota = remote_a.fetch_quota_info().unwrap();
        assert_eq!(quota.account_email.as_deref(), Some("player@example.com"));
        assert_eq!(quota.used_bytes, 1_048_576);

        let r1 = sync_vault_with_remote(&vault_a, &remote_a).unwrap();
        assert_eq!(r1.pushed_snapshots, 1);
        assert_eq!(r1.pushed_blobs, 1);

        let ops = state.ops.lock().unwrap().clone();
        let blob_pos = ops
            .iter()
            .position(|o| o.starts_with("upload:blob_"))
            .unwrap();
        let snap_pos = ops
            .iter()
            .position(|o| o.starts_with("upload:snap_"))
            .unwrap();
        assert!(blob_pos < snap_pos);

        // Second PC pulls cleanly
        let vault_b = Vault::open(dir.path().join("vault_b")).unwrap();
        let remote_b = DriveRemote::with_endpoints("tok", &base, &base);
        let r2 = sync_vault_with_remote(&vault_b, &remote_b).unwrap();
        assert_eq!(r2.pulled_snapshots, 1);
        assert_eq!(r2.pulled_blobs, 1);

        // Hostile / corrupted Drive bytes are rejected
        state.corrupt_downloads.store(true, Ordering::Relaxed);
        let vault_c = Vault::open(dir.path().join("vault_c")).unwrap();
        let remote_c = DriveRemote::with_endpoints("tok", &base, &base);
        let err = sync_vault_with_remote(&vault_c, &remote_c).unwrap_err();
        assert!(matches!(err, SlotOneError::CorruptVault(_)));
        state.corrupt_downloads.store(false, Ordering::Relaxed);

        // Storage quota exceeded surfaces clear error and offline queue persists
        state.quota_full.store(true, Ordering::Relaxed);
        fs::write(save_a.join("profile.sav"), b"save-data-v2").unwrap();
        create_snapshot(
            &vault_a, "hades-2", "Hades II", "custom", &save_a, None, false,
        )
        .unwrap();
        let quota_err = sync_vault_with_remote(&vault_a, &remote_a).unwrap_err();
        assert!(quota_err.to_string().contains("storage is full"));

        let q_path = dir.path().join("drive_offline_queue.json");
        DriveOfflineQueue::mark_pending(&q_path, &quota_err.to_string());
        assert!(DriveOfflineQueue::load(&q_path).pending_sync);
        DriveOfflineQueue::clear(&q_path);
        assert!(!DriveOfflineQueue::load(&q_path).pending_sync);
    }
}
