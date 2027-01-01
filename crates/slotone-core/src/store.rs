#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Result, SlotOneError, io_err};
use crate::path_safety::{
    atomic_write_bytes, current_device_name, format_unix_utc, normalize_rel_path, now_unix_secs,
    sync_dir_best_effort, unique_temp_path, validate_sha256_hex, validate_vault_id,
};

pub const VAULT_VERSION: u32 = 1;
pub const ZSTD_LEVEL: i32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileEntry {
    /// POSIX-normalized relative path inside the game's save root.
    pub rel_path: String,
    /// Uncompressed file size in bytes.
    pub size: u64,
    /// Lowercase SHA-256 hex digest of uncompressed content.
    pub sha256: String,
    /// Original file modification time (unix seconds), when available.
    pub mtime_unix: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub id: String,
    pub game_id: String,
    pub game_name: String,
    pub source_kind: String,
    pub source_root: String,
    pub created_unix: u64,
    pub created_utc: String,
    pub device: String,
    pub note: Option<String>,
    pub pinned: bool,
    pub parent_snapshot_id: Option<String>,
    pub file_count: usize,
    pub total_bytes: u64,
    pub stored_blob_bytes: u64,
    pub files: Vec<FileEntry>,
    /// Deterministic SHA-256 hash over `(rel_path, size, sha256)` sorted lexicographically.
    pub tree_hash: String,
    /// Present when the snapshot is empty or sharply shrunken compared to the last healthy backup.
    /// Additive field (defaults to `None` on legacy v1 snapshot manifests).
    #[serde(default)]
    pub health_warning: Option<String>,
    /// Tokenized portable save root (e.g. `{winDocuments}/My Games/Hades`) for cross-PC restores.
    /// Additive field (defaults to `None` on legacy v1 snapshot manifests).
    #[serde(default)]
    pub portable_root: Option<String>,
    /// Optional named playthrough or branch label (e.g. `"NG+2"`, `"pre-mod"`).
    #[serde(default)]
    pub branch: Option<String>,
    /// Unix timestamp of the last explicit pin/unpin mutation for sync conflict resolution.
    #[serde(default)]
    pub pinned_updated_unix: u64,
    /// Unix timestamp of the last note edit for sync conflict resolution.
    #[serde(default)]
    pub note_updated_unix: u64,
}

impl SnapshotMeta {
    /// Returns `true` only when a snapshot holds non-empty save data and carries no health warning.
    pub fn is_healthy(&self) -> bool {
        self.file_count > 0 && self.total_bytes > 0 && self.health_warning.is_none()
    }

    /// Returns the explicit `health_warning` when present, or a fallback warning message for
    /// legacy v1 empty or zero-byte manifests so CLI and GUI always agree on unhealthy saves.
    pub fn effective_health_warning(&self) -> Option<&str> {
        if let Some(ref warning) = self.health_warning {
            return Some(warning.as_str());
        }
        if self.file_count == 0 {
            return Some("Empty save folder (0 files) — cannot replace last healthy backup");
        }
        if self.total_bytes == 0 {
            return Some("Save files total 0 bytes — cannot replace last healthy backup");
        }
        None
    }
}

impl SnapshotMeta {
    /// Validate every untrusted identifier, relative file path, and SHA-256 digest
    /// inside a snapshot manifest (used both before writing and when loading from disk/sync).
    pub fn validate(&self) -> Result<()> {
        validate_vault_id(&self.id)?;
        validate_vault_id(&self.game_id)?;
        if let Some(ref parent) = self.parent_snapshot_id {
            validate_vault_id(parent)?;
        }
        validate_sha256_hex(&self.tree_hash)?;
        for entry in &self.files {
            normalize_rel_path(&entry.rel_path)?;
            validate_sha256_hex(&entry.sha256)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultConfig {
    pub version: u32,
    pub created_utc: String,
    pub default_retention_keep: usize,
    pub custom_manifest_urls: Vec<String>,
}

impl Default for VaultConfig {
    fn default() -> Self {
        Self {
            version: VAULT_VERSION,
            created_utc: format_unix_utc(now_unix_secs()),
            default_retention_keep: 10,
            custom_manifest_urls: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    pub snapshots_checked: usize,
    pub blobs_checked: usize,
    pub missing_blobs: Vec<String>,
    pub corrupt_blobs: Vec<String>,
    /// Corrupt or empty snapshot manifests moved to `quarantine/<game_id>/`.
    #[serde(default)]
    pub quarantined_manifests: Vec<String>,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanReport {
    pub snapshots_pruned: usize,
    pub blobs_removed: usize,
    pub bytes_reclaimed: u64,
}

/// Tiered retention policy: keep all recent backups, then daily, weekly, and monthly
/// checkpoints, while never removing pinned backups or the last healthy backup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub keep_recent: usize,
    pub recent_window_secs: u64,
    pub keep_daily: usize,
    pub keep_weekly: usize,
    pub keep_monthly: usize,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            keep_recent: 5,
            recent_window_secs: 86_400,
            keep_daily: 7,
            keep_weekly: 4,
            keep_monthly: 6,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeletionTombstone {
    pub game_id: String,
    pub snapshot_id: String,
    pub deleted_unix: u64,
    pub device: String,
}

impl DeletionTombstone {
    /// Validate that tombstone IDs are single-component safe identifiers.
    pub fn validate(&self) -> Result<()> {
        validate_vault_id(&self.game_id)?;
        validate_vault_id(&self.snapshot_id)?;
        Ok(())
    }
}

/// Content-addressed, Zstd-compressed snapshot vault ("Git for saves").
///
/// Layout:
/// ```text
/// <vault_root>/
///   vault.json
///   blobs/<2-char-prefix>/<sha256>.zst
///   snapshots/<game_id>/<snapshot_id>.json
///   tombstones/<game_id>.json
/// ```
///
/// Addresses Ludusavi #317 (solid/compressed dedup storage), #253 & #269 (safe retention/GC).
struct ProcVaultSlot {
    locked: Mutex<bool>,
    cv: Condvar,
}

static VAULT_PROC_SLOTS: OnceLock<Mutex<HashMap<PathBuf, Arc<ProcVaultSlot>>>> = OnceLock::new();

thread_local! {
    static HELD_VAULT_LOCKS: RefCell<HashMap<PathBuf, usize>> = RefCell::new(HashMap::new());
}

/// Reentrant in-process + cross-process advisory OS lock bound to `<vault>/.slotone.lock`.
pub struct VaultLockGuard {
    key: PathBuf,
    _file: Option<File>,
    proc_slot: Option<Arc<ProcVaultSlot>>,
}

impl Drop for VaultLockGuard {
    fn drop(&mut self) {
        let unlocked_top_level = HELD_VAULT_LOCKS.with(|map| {
            let mut m = map.borrow_mut();
            if let Some(depth) = m.get_mut(&self.key) {
                if *depth > 1 {
                    *depth -= 1;
                    return false;
                }
                m.remove(&self.key);
                true
            } else {
                false
            }
        });
        // Drop file lock handle BEFORE releasing the in-process slot so peer threads
        // never observe a released Condvar while the OS file handle is still locked.
        self._file.take();
        if unlocked_top_level && let Some(slot) = self.proc_slot.take() {
            let mut busy = slot.locked.lock().unwrap_or_else(|e| e.into_inner());
            *busy = false;
            slot.cv.notify_one();
        }
    }
}

#[derive(Debug, Clone)]
pub struct Vault {
    root: PathBuf,
}

impl Vault {
    fn canonical_lock_key(&self) -> PathBuf {
        fs::canonicalize(&self.root).unwrap_or_else(|_| self.root.clone())
    }

    /// Acquire a reentrant per-vault mutex + cross-process OS advisory lock (`File::lock`).
    pub fn lock_exclusive(&self) -> Result<VaultLockGuard> {
        let key = self.canonical_lock_key();
        let nested = HELD_VAULT_LOCKS.with(|map| {
            let mut m = map.borrow_mut();
            if let Some(depth) = m.get_mut(&key) {
                *depth += 1;
                true
            } else {
                false
            }
        });
        if nested {
            return Ok(VaultLockGuard {
                key,
                _file: None,
                proc_slot: None,
            });
        }

        let slot = {
            let table = VAULT_PROC_SLOTS.get_or_init(|| Mutex::new(HashMap::new()));
            let mut guard = table.lock().unwrap_or_else(|e| e.into_inner());
            Arc::clone(guard.entry(key.clone()).or_insert_with(|| {
                Arc::new(ProcVaultSlot {
                    locked: Mutex::new(false),
                    cv: Condvar::new(),
                })
            }))
        };

        {
            let mut busy = slot.locked.lock().unwrap_or_else(|e| e.into_inner());
            while *busy {
                busy = slot.cv.wait(busy).unwrap_or_else(|e| e.into_inner());
            }
            *busy = true;
        }

        let acquire_file = || -> Result<File> {
            fs::create_dir_all(&self.root).map_err(|e| io_err(&self.root, e))?;
            let lock_path = self.root.join(".slotone.lock");
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&lock_path)
                .map_err(|e| io_err(&lock_path, e))?;
            file.lock().map_err(|e| io_err(&lock_path, e))?;
            Ok(file)
        };

        match acquire_file() {
            Ok(file) => {
                HELD_VAULT_LOCKS.with(|map| {
                    map.borrow_mut().insert(key.clone(), 1);
                });
                Ok(VaultLockGuard {
                    key,
                    _file: Some(file),
                    proc_slot: Some(slot),
                })
            }
            Err(e) => {
                let mut busy = slot.locked.lock().unwrap_or_else(|e| e.into_inner());
                *busy = false;
                slot.cv.notify_one();
                Err(e)
            }
        }
    }

    /// Lock two vaults in canonical path order to guarantee deadlock-free bidirectional sync.
    pub fn lock_two(a: &Vault, b: &Vault) -> Result<(VaultLockGuard, Option<VaultLockGuard>)> {
        let ka = a.canonical_lock_key();
        let kb = b.canonical_lock_key();
        if ka == kb {
            Ok((a.lock_exclusive()?, None))
        } else if ka < kb {
            let ga = a.lock_exclusive()?;
            let gb = b.lock_exclusive()?;
            Ok((ga, Some(gb)))
        } else {
            let gb = b.lock_exclusive()?;
            let ga = a.lock_exclusive()?;
            Ok((gb, Some(ga)))
        }
    }

    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let blobs = root.join("blobs");
        let snaps = root.join("snapshots");
        fs::create_dir_all(&blobs).map_err(|e| io_err(&blobs, e))?;
        fs::create_dir_all(&snaps).map_err(|e| io_err(&snaps, e))?;

        let cfg_path = root.join("vault.json");
        if !cfg_path.exists() {
            let cfg = VaultConfig::default();
            atomic_write_json(&cfg_path, &cfg)?;
        }
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.root.join("blobs")
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.root.join("snapshots")
    }

    pub fn tombstones_dir(&self) -> PathBuf {
        self.root.join("tombstones")
    }

    pub fn try_game_tombstones_path(&self, game_id: &str) -> Result<PathBuf> {
        let valid = validate_vault_id(game_id)?;
        Ok(self.tombstones_dir().join(format!("{valid}.json")))
    }

    pub fn quarantine_dir(&self) -> PathBuf {
        self.root.join("quarantine")
    }

    pub fn try_game_quarantine_dir(&self, game_id: &str) -> Result<PathBuf> {
        let valid = validate_vault_id(game_id)?;
        Ok(self.quarantine_dir().join(valid))
    }

    fn quarantine_manifest_file(&self, valid_gid: &str, src_path: &Path) -> Result<PathBuf> {
        let qdir = self.try_game_quarantine_dir(valid_gid)?;
        fs::create_dir_all(&qdir).map_err(|e| io_err(&qdir, e))?;
        let fname = src_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("corrupt.json");
        let stem = src_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("corrupt");
        let mut dest = qdir.join(fname);
        let mut suffix = 1usize;
        while dest.exists() {
            dest = qdir.join(format!("{stem}-{suffix}.json"));
            suffix += 1;
        }
        fs::rename(src_path, &dest).map_err(|e| io_err(&dest, e))?;
        eprintln!(
            "slotone: quarantined corrupt snapshot manifest '{}' -> '{}'",
            src_path.display(),
            dest.display()
        );
        Ok(dest)
    }

    /// List previously quarantined snapshot manifests (`<game_id>/<filename>`), sorted.
    pub fn list_quarantined(&self) -> Result<Vec<String>> {
        let mut items = Vec::new();
        let qroot = self.quarantine_dir();
        if !qroot.exists() {
            return Ok(items);
        }
        for game_entry in fs::read_dir(&qroot).map_err(|e| io_err(&qroot, e))? {
            let game_entry = game_entry.map_err(|e| io_err(&qroot, e))?;
            if !game_entry
                .file_type()
                .map_err(|e| io_err(game_entry.path(), e))?
                .is_dir()
            {
                continue;
            }
            let gid = game_entry.file_name().to_string_lossy().into_owned();
            validate_vault_id(&gid)?;
            for f_entry in
                fs::read_dir(game_entry.path()).map_err(|e| io_err(game_entry.path(), e))?
            {
                let f_entry = f_entry.map_err(|e| io_err(game_entry.path(), e))?;
                if f_entry.path().is_file() {
                    let fname = f_entry.file_name().to_string_lossy().into_owned();
                    items.push(format!("{gid}/{fname}"));
                }
            }
        }
        items.sort();
        Ok(items)
    }

    pub fn game_snapshots_dir(&self, game_id: &str) -> PathBuf {
        self.snapshots_dir().join(game_id)
    }

    /// Validated single-component snapshot directory for `game_id`.
    pub fn try_game_snapshots_dir(&self, game_id: &str) -> Result<PathBuf> {
        let valid = validate_vault_id(game_id)?;
        Ok(self.snapshots_dir().join(valid))
    }

    pub fn blob_path(&self, sha256_hex: &str) -> PathBuf {
        let prefix = sha256_hex.get(0..2).unwrap_or("00");
        self.blobs_dir()
            .join(prefix)
            .join(format!("{sha256_hex}.zst"))
    }

    /// Validated blob path ensuring `sha256_hex` is strictly 64 lowercase hex characters.
    pub fn try_blob_path(&self, sha256_hex: &str) -> Result<PathBuf> {
        let valid = validate_sha256_hex(sha256_hex)?;
        let prefix = &valid[0..2];
        Ok(self.blobs_dir().join(prefix).join(format!("{valid}.zst")))
    }

    /// Store raw bytes as a deduplicated Zstd blob in a **single read pass**
    /// (simultaneous SHA-256 + Zstd compression + size/mtime recheck) to eliminate
    /// TOCTOU hash mismatches against active writes, with `sync_all` + unique temp files.
    /// Returns `(sha256_hex, raw_size, compressed_blob_size)`.
    pub fn put_file(&self, src: &Path) -> Result<(String, u64, u64)> {
        let _lock = self.lock_exclusive()?;
        let blobs_root = self.blobs_dir();
        fs::create_dir_all(&blobs_root).map_err(|e| io_err(&blobs_root, e))?;

        const MAX_ATTEMPTS: usize = 3;
        for attempt in 0..MAX_ATTEMPTS {
            let staging = unique_temp_path(&blobs_root.join("put"), "zst.tmp");
            let mut input = File::open(src).map_err(|e| io_err(src, e))?;
            let meta_before = input.metadata().map_err(|e| io_err(src, e))?;
            let len_before = meta_before.len();
            let mtime_before = meta_before.modified().ok();

            let stream_res = (|| -> Result<(String, u64)> {
                let out_file = File::create(&staging).map_err(|e| io_err(&staging, e))?;
                let mut encoder =
                    zstd::Encoder::new(out_file, ZSTD_LEVEL).map_err(|e| io_err(&staging, e))?;
                let mut hasher = Sha256::new();
                let mut buf = [0u8; 65_536];
                let mut raw_size = 0u64;
                loop {
                    let n = input.read(&mut buf).map_err(|e| io_err(src, e))?;
                    if n == 0 {
                        break;
                    }
                    hasher.update(&buf[..n]);
                    encoder
                        .write_all(&buf[..n])
                        .map_err(|e| io_err(&staging, e))?;
                    raw_size += n as u64;
                }
                let mut inner = encoder.finish().map_err(|e| io_err(&staging, e))?;
                inner.flush().map_err(|e| io_err(&staging, e))?;
                inner.sync_all().map_err(|e| io_err(&staging, e))?;
                Ok((to_hex(&hasher.finalize()), raw_size))
            })();
            drop(input);

            let (sha, raw_size) = match stream_res {
                Ok(v) => v,
                Err(e) => {
                    let _ = fs::remove_file(&staging);
                    return Err(e);
                }
            };

            let changed = match fs::metadata(src) {
                Ok(meta_after) => {
                    raw_size != len_before
                        || meta_after.len() != raw_size
                        || meta_after.modified().ok() != mtime_before
                }
                Err(_) => true,
            };
            if changed {
                let _ = fs::remove_file(&staging);
                if attempt + 1 < MAX_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
                return Err(io_err(
                    src,
                    std::io::Error::other(
                        "source file changed concurrently while snapshotting; retry after closing the game",
                    ),
                ));
            }

            let blob_path = self.try_blob_path(&sha)?;
            if blob_path.exists() {
                let _ = fs::remove_file(&staging);
                let existing_len = fs::metadata(&blob_path)
                    .map_err(|e| io_err(&blob_path, e))?
                    .len();
                return Ok((sha, raw_size, existing_len));
            }

            if let Some(parent) = blob_path.parent() {
                fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
            }
            if let Err(e) = fs::rename(&staging, &blob_path) {
                let _ = fs::remove_file(&staging);
                return Err(io_err(&blob_path, e));
            }
            sync_dir_best_effort(&blob_path);
            let compressed_len = fs::metadata(&blob_path)
                .map_err(|e| io_err(&blob_path, e))?
                .len();
            return Ok((sha, raw_size, compressed_len));
        }

        Err(io_err(
            src,
            std::io::Error::other("source file changed concurrently while snapshotting"),
        ))
    }

    /// Decompress a blob directly to `dest` via unique atomic temp-file + `sync_all` + rename,
    /// verifying SHA-256 against `sha256_hex`.
    pub fn read_blob_to_file(&self, sha256_hex: &str, dest: &Path) -> Result<()> {
        let blob_path = self.try_blob_path(sha256_hex)?;
        if !blob_path.exists() {
            return Err(SlotOneError::CorruptVault(format!(
                "missing blob {sha256_hex}"
            )));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        }
        let tmp = unique_temp_path(dest, "slotone.tmp");
        let write_res = (|| -> Result<()> {
            let blob_file = File::open(&blob_path).map_err(|e| io_err(&blob_path, e))?;
            let mut decoder = zstd::Decoder::new(blob_file).map_err(|e| io_err(&blob_path, e))?;
            let mut out = File::create(&tmp).map_err(|e| io_err(&tmp, e))?;
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 65_536];
            loop {
                let n = decoder.read(&mut buf).map_err(|e| io_err(&blob_path, e))?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n]).map_err(|e| io_err(&tmp, e))?;
                hasher.update(&buf[..n]);
            }
            out.flush().map_err(|e| io_err(&tmp, e))?;
            out.sync_all().map_err(|e| io_err(&tmp, e))?;
            drop(out);

            let actual = to_hex(&hasher.finalize());
            if actual != sha256_hex {
                return Err(SlotOneError::CorruptVault(format!(
                    "blob hash mismatch: expected {sha256_hex}, got {actual}"
                )));
            }
            fs::rename(&tmp, dest).map_err(|e| io_err(dest, e))?;
            sync_dir_best_effort(dest);
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    pub fn write_snapshot(&self, meta: &SnapshotMeta) -> Result<PathBuf> {
        meta.validate()?;
        let _lock = self.lock_exclusive()?;
        let dir = self.try_game_snapshots_dir(&meta.game_id)?;
        fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
        let path = dir.join(format!("{}.json", meta.id));
        atomic_write_json(&path, meta)?;
        Ok(path)
    }

    pub fn list_game_ids(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        let dir = self.snapshots_dir();
        if !dir.exists() {
            return Ok(ids);
        }
        for entry in fs::read_dir(&dir).map_err(|e| io_err(&dir, e))? {
            let entry = entry.map_err(|e| io_err(&dir, e))?;
            if entry
                .file_type()
                .map_err(|e| io_err(entry.path(), e))?
                .is_dir()
            {
                let name = entry.file_name().to_string_lossy().into_owned();
                validate_vault_id(&name)?;
                ids.push(name);
            }
        }
        ids.sort();
        Ok(ids)
    }

    fn parse_or_quarantine_snapshot(
        &self,
        valid_gid: &str,
        expected_sid: &str,
        path: &Path,
    ) -> Result<Option<SnapshotMeta>> {
        let raw = fs::read_to_string(path).map_err(|e| io_err(path, e))?;
        let meta: SnapshotMeta = if raw.trim().is_empty() {
            self.quarantine_manifest_file(valid_gid, path)?;
            return Ok(None);
        } else {
            match serde_json::from_str(&raw) {
                Ok(parsed) => parsed,
                Err(_) => {
                    self.quarantine_manifest_file(valid_gid, path)?;
                    return Ok(None);
                }
            }
        };
        meta.validate()?;
        if meta.game_id != valid_gid || meta.id != expected_sid {
            return Err(SlotOneError::UnsafePath(format!(
                "snapshot manifest identity mismatch in '{}': expected {valid_gid}/{expected_sid}, found {}/{}",
                path.display(),
                meta.game_id,
                meta.id
            )));
        }
        Ok(Some(meta))
    }

    /// List snapshots for a game, newest first, validating every manifest ID, path & hash.
    /// Empty or syntactically corrupt JSON files are quarantined under `quarantine/<game_id>/`
    /// so one broken manifest never locks history or cleanup.
    pub fn list_snapshots(&self, game_id: &str) -> Result<Vec<SnapshotMeta>> {
        let valid_gid = validate_vault_id(game_id)?;
        let _lock = self.lock_exclusive()?;
        let dir = self.try_game_snapshots_dir(valid_gid)?;
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut snaps = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| io_err(&dir, e))? {
            let entry = entry.map_err(|e| io_err(&dir, e))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| SlotOneError::UnsafePath(path.display().to_string()))?;
                validate_vault_id(stem)?;
                if let Some(meta) = self.parse_or_quarantine_snapshot(valid_gid, stem, &path)? {
                    snaps.push(meta);
                }
            }
        }
        snaps.sort_by(|a, b| {
            b.created_unix
                .cmp(&a.created_unix)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(snaps)
    }

    /// Returns the newest healthy snapshot for `game_id`, skipping empty or flagged backups.
    pub fn latest_healthy_snapshot(&self, game_id: &str) -> Result<Option<SnapshotMeta>> {
        let snaps = self.list_snapshots(game_id)?;
        Ok(snaps.into_iter().find(SnapshotMeta::is_healthy))
    }

    pub fn load_snapshot(&self, game_id: &str, snapshot_id: &str) -> Result<SnapshotMeta> {
        let valid_gid = validate_vault_id(game_id)?;
        let valid_sid = validate_vault_id(snapshot_id)?;
        let path = self
            .try_game_snapshots_dir(valid_gid)?
            .join(format!("{valid_sid}.json"));
        if !path.exists() {
            return Err(SlotOneError::SnapshotNotFound(format!(
                "{game_id}/{snapshot_id}"
            )));
        }
        match self.parse_or_quarantine_snapshot(valid_gid, valid_sid, &path)? {
            Some(meta) => Ok(meta),
            None => Err(SlotOneError::CorruptVault(format!(
                "corrupt or empty snapshot manifest '{valid_gid}/{valid_sid}' was quarantined"
            ))),
        }
    }

    pub fn toggle_pin(
        &self,
        game_id: &str,
        snapshot_id: &str,
        pinned: bool,
    ) -> Result<SnapshotMeta> {
        let _lock = self.lock_exclusive()?;
        let mut meta = self.load_snapshot(game_id, snapshot_id)?;
        meta.pinned = pinned;
        meta.pinned_updated_unix = now_unix_secs().max(meta.pinned_updated_unix.saturating_add(1));
        self.write_snapshot(&meta)?;
        Ok(meta)
    }

    pub fn set_note(
        &self,
        game_id: &str,
        snapshot_id: &str,
        note: Option<String>,
    ) -> Result<SnapshotMeta> {
        let _lock = self.lock_exclusive()?;
        let mut meta = self.load_snapshot(game_id, snapshot_id)?;
        meta.note = note.filter(|s| !s.trim().is_empty());
        meta.note_updated_unix = now_unix_secs().max(meta.note_updated_unix.saturating_add(1));
        self.write_snapshot(&meta)?;
        Ok(meta)
    }

    /// Delete one validated snapshot manifest JSON file if it exists, returning whether it was removed.
    pub fn remove_snapshot_file(&self, game_id: &str, snapshot_id: &str) -> Result<bool> {
        let _lock = self.lock_exclusive()?;
        let dir = self.try_game_snapshots_dir(game_id)?;
        let valid_sid = validate_vault_id(snapshot_id)?;
        let path = dir.join(format!("{valid_sid}.json"));
        if path.exists() {
            fs::remove_file(&path).map_err(|e| io_err(&path, e))?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Load deletion tombstones for a single validated game ID, keyed by `snapshot_id`.
    pub fn load_game_tombstones(
        &self,
        game_id: &str,
    ) -> Result<BTreeMap<String, DeletionTombstone>> {
        let valid_gid = validate_vault_id(game_id)?;
        let path = self.try_game_tombstones_path(valid_gid)?;
        if !path.exists() {
            return Ok(BTreeMap::new());
        }
        let raw = fs::read_to_string(&path).map_err(|e| io_err(&path, e))?;
        let entries: Vec<DeletionTombstone> = serde_json::from_str(&raw)?;
        let mut map = BTreeMap::new();
        for entry in entries {
            entry.validate()?;
            if entry.game_id != valid_gid {
                return Err(SlotOneError::UnsafePath(format!(
                    "tombstone identity mismatch in '{}': expected {valid_gid}, found {}",
                    path.display(),
                    entry.game_id
                )));
            }
            let replace = map
                .get(&entry.snapshot_id)
                .is_none_or(|prev: &DeletionTombstone| entry.deleted_unix > prev.deleted_unix);
            if replace {
                map.insert(entry.snapshot_id.clone(), entry);
            }
        }
        Ok(map)
    }

    /// Load and validate all per-game deletion tombstones in the vault.
    pub fn load_all_tombstones(
        &self,
    ) -> Result<BTreeMap<String, BTreeMap<String, DeletionTombstone>>> {
        let mut all = BTreeMap::new();
        let dir = self.tombstones_dir();
        if !dir.exists() {
            return Ok(all);
        }
        for entry in fs::read_dir(&dir).map_err(|e| io_err(&dir, e))? {
            let entry = entry.map_err(|e| io_err(&dir, e))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or_else(|| SlotOneError::UnsafePath(path.display().to_string()))?;
                let gid = validate_vault_id(stem)?;
                let map = self.load_game_tombstones(gid)?;
                all.insert(gid.to_string(), map);
            }
        }
        Ok(all)
    }

    /// Union-merge incoming deletion tombstones for `game_id` and persist atomically when changed.
    pub fn merge_game_tombstones(
        &self,
        game_id: &str,
        incoming: &BTreeMap<String, DeletionTombstone>,
    ) -> Result<bool> {
        let _lock = self.lock_exclusive()?;
        let valid_gid = validate_vault_id(game_id)?;
        let mut merged = self.load_game_tombstones(valid_gid)?;
        let mut changed = false;
        for (sid, entry) in incoming {
            entry.validate()?;
            if entry.game_id != valid_gid || entry.snapshot_id != *sid {
                return Err(SlotOneError::UnsafePath(format!(
                    "tombstone identity mismatch for {valid_gid}/{sid}"
                )));
            }
            let replace = merged
                .get(sid)
                .is_none_or(|prev| entry.deleted_unix > prev.deleted_unix);
            if replace {
                merged.insert(sid.clone(), entry.clone());
                changed = true;
            }
        }
        if changed {
            let dir = self.tombstones_dir();
            fs::create_dir_all(&dir).map_err(|e| io_err(&dir, e))?;
            let list: Vec<&DeletionTombstone> = merged.values().collect();
            let path = self.try_game_tombstones_path(valid_gid)?;
            atomic_write_json(&path, &list)?;
        }
        Ok(changed)
    }

    /// Deep integrity check: verifies every snapshot's referenced blobs exist and decompress
    /// to their recorded SHA-256 hash.
    pub fn verify(&self) -> Result<VerifyReport> {
        self.verify_cancellable(&AtomicBool::new(false))
    }

    /// Deep integrity check with cooperative cancellation support for background UI workers.
    pub fn verify_cancellable(&self, cancel: &AtomicBool) -> Result<VerifyReport> {
        let mut needed: BTreeSet<String> = BTreeSet::new();
        let mut snapshots_checked = 0usize;
        for gid in self.list_game_ids()? {
            if cancel.load(Ordering::Relaxed) {
                return Err(SlotOneError::Cancelled);
            }
            for snap in self.list_snapshots(&gid)? {
                snapshots_checked += 1;
                for f in snap.files {
                    needed.insert(f.sha256);
                }
            }
        }

        let mut missing_blobs = Vec::new();
        let mut corrupt_blobs = Vec::new();
        for sha in &needed {
            if cancel.load(Ordering::Relaxed) {
                return Err(SlotOneError::Cancelled);
            }
            let p = self.try_blob_path(sha)?;
            if !p.exists() {
                missing_blobs.push(sha.clone());
                continue;
            }
            if verify_zstd_blob_sha256(&p, sha).is_err() {
                corrupt_blobs.push(sha.clone());
            }
        }

        let quarantined_manifests = self.list_quarantined()?;
        let ok = missing_blobs.is_empty() && corrupt_blobs.is_empty();
        Ok(VerifyReport {
            snapshots_checked,
            blobs_checked: needed.len(),
            missing_blobs,
            corrupt_blobs,
            quarantined_manifests,
            ok,
        })
    }

    /// Safely prune unpinned snapshots older than the newest `keep_last` per game, then
    /// garbage-collect unreferenced blobs.
    ///
    /// Retention guarantees:
    /// - Pinned snapshots are never removed.
    /// - Empty or flagged-unhealthy snapshots (`!snap.is_healthy()`) never consume a healthy
    ///   retention slot and can never push out the newest `keep_last` healthy snapshot(s).
    /// - Unhealthy snapshots are kept separately up to `keep_last` newest entries for forensics.
    ///
    /// Directly addresses Ludusavi #253 (safe cleanup ordering) & #269 (cleanup utility).
    pub fn clean(&self, keep_last: usize) -> Result<CleanReport> {
        let _lock = self.lock_exclusive()?;
        let effective_keep = keep_last.max(1);
        let mut snapshots_pruned = 0usize;
        let mut live_blobs: BTreeSet<String> = BTreeSet::new();
        let now = now_unix_secs();
        let device = current_device_name();

        for gid in self.list_game_ids()? {
            let snaps = self.list_snapshots(&gid)?;
            let mut healthy_kept = 0usize;
            let mut unhealthy_kept = 0usize;
            let mut pruned_tombstones = BTreeMap::new();
            for snap in &snaps {
                let keep = if snap.pinned {
                    true
                } else if snap.is_healthy() {
                    if healthy_kept < effective_keep {
                        healthy_kept += 1;
                        true
                    } else {
                        false
                    }
                } else if unhealthy_kept < effective_keep {
                    unhealthy_kept += 1;
                    true
                } else {
                    false
                };

                if keep {
                    for f in &snap.files {
                        live_blobs.insert(f.sha256.clone());
                    }
                } else if self.remove_snapshot_file(&gid, &snap.id)? {
                    snapshots_pruned += 1;
                    pruned_tombstones.insert(
                        snap.id.clone(),
                        DeletionTombstone {
                            game_id: gid.clone(),
                            snapshot_id: snap.id.clone(),
                            deleted_unix: now,
                            device: device.clone(),
                        },
                    );
                }
            }
            if !pruned_tombstones.is_empty() {
                self.merge_game_tombstones(&gid, &pruned_tombstones)?;
            }
        }

        let (blobs_removed, bytes_reclaimed) = self.gc_unreferenced_blobs(&live_blobs, None)?;

        Ok(CleanReport {
            snapshots_pruned,
            blobs_removed,
            bytes_reclaimed,
        })
    }

    /// Prune snapshots according to a tiered `RetentionPolicy` (recent, daily, weekly, monthly),
    /// recording deletion tombstones and never removing pinned backups or the last healthy backup.
    pub fn clean_tiered(&self, policy: &RetentionPolicy, now_unix: u64) -> Result<CleanReport> {
        let _lock = self.lock_exclusive()?;
        let min_healthy = policy.keep_recent.max(1);
        let day_secs = 86_400u64;
        let daily_cutoff = (policy.keep_daily as u64).saturating_mul(day_secs);
        let weekly_cutoff =
            daily_cutoff.saturating_add((policy.keep_weekly as u64).saturating_mul(7 * day_secs));
        let monthly_cutoff = weekly_cutoff
            .saturating_add((policy.keep_monthly as u64).saturating_mul(30 * day_secs));

        let mut snapshots_pruned = 0usize;
        let mut live_blobs: BTreeSet<String> = BTreeSet::new();
        let device = current_device_name();

        for gid in self.list_game_ids()? {
            let snaps = self.list_snapshots(&gid)?;
            let mut healthy_kept = 0usize;
            let mut unhealthy_kept = 0usize;
            let mut daily_buckets = BTreeSet::new();
            let mut weekly_buckets = BTreeSet::new();
            let mut monthly_buckets = BTreeSet::new();
            let mut pruned_tombstones = BTreeMap::new();

            for snap in &snaps {
                let age = now_unix.saturating_sub(snap.created_unix);
                let day_b = snap.created_unix / day_secs;
                let week_b = snap.created_unix / (7 * day_secs);
                let month_b = snap.created_unix / (30 * day_secs);

                let keep = if snap.pinned {
                    true
                } else if snap.is_healthy() {
                    let take = if healthy_kept < min_healthy || age <= policy.recent_window_secs {
                        true
                    } else if age <= daily_cutoff {
                        daily_buckets.insert(day_b)
                    } else if age <= weekly_cutoff {
                        weekly_buckets.insert(week_b)
                    } else if age <= monthly_cutoff {
                        monthly_buckets.insert(month_b)
                    } else {
                        false
                    };
                    if take {
                        healthy_kept += 1;
                        daily_buckets.insert(day_b);
                        weekly_buckets.insert(week_b);
                        monthly_buckets.insert(month_b);
                    }
                    take
                } else if unhealthy_kept == 0 {
                    unhealthy_kept += 1;
                    true
                } else {
                    false
                };

                if keep {
                    for f in &snap.files {
                        live_blobs.insert(f.sha256.clone());
                    }
                } else if self.remove_snapshot_file(&gid, &snap.id)? {
                    snapshots_pruned += 1;
                    pruned_tombstones.insert(
                        snap.id.clone(),
                        DeletionTombstone {
                            game_id: gid.clone(),
                            snapshot_id: snap.id.clone(),
                            deleted_unix: now_unix,
                            device: device.clone(),
                        },
                    );
                }
            }
            if !pruned_tombstones.is_empty() {
                self.merge_game_tombstones(&gid, &pruned_tombstones)?;
            }
        }

        let (blobs_removed, bytes_reclaimed) = self.gc_unreferenced_blobs(&live_blobs, None)?;

        Ok(CleanReport {
            snapshots_pruned,
            blobs_removed,
            bytes_reclaimed,
        })
    }

    /// Garbage-collect `.zst` blobs not present in `live_blobs`.
    /// When `only_candidates` is `Some`, only removes unreferenced blobs whose hash is in that set.
    pub fn gc_unreferenced_blobs(
        &self,
        live_blobs: &BTreeSet<String>,
        only_candidates: Option<&BTreeSet<String>>,
    ) -> Result<(usize, u64)> {
        let mut blobs_removed = 0usize;
        let mut bytes_reclaimed = 0u64;
        let blobs_root = self.blobs_dir();
        if !blobs_root.exists() {
            return Ok((0, 0));
        }
        for prefix_entry in fs::read_dir(&blobs_root).map_err(|e| io_err(&blobs_root, e))? {
            let prefix_entry = prefix_entry.map_err(|e| io_err(&blobs_root, e))?;
            let prefix_path = prefix_entry.path();
            if !prefix_path.is_dir() {
                continue;
            }
            for blob_entry in fs::read_dir(&prefix_path).map_err(|e| io_err(&prefix_path, e))? {
                let blob_entry = blob_entry.map_err(|e| io_err(&prefix_path, e))?;
                let bp = blob_entry.path();
                if bp.extension().and_then(|e| e.to_str()) != Some("zst") {
                    continue;
                }
                let stem = bp
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let is_candidate = only_candidates.is_none_or(|c| c.contains(&stem));
                if is_candidate && !live_blobs.contains(&stem) {
                    let len = fs::metadata(&bp).map(|m| m.len()).unwrap_or(0);
                    fs::remove_file(&bp).map_err(|e| io_err(&bp, e))?;
                    blobs_removed += 1;
                    bytes_reclaimed += len;
                }
            }
        }
        Ok((blobs_removed, bytes_reclaimed))
    }

    pub fn load_config(&self) -> Result<VaultConfig> {
        let p = self.root.join("vault.json");
        let raw = fs::read_to_string(&p).map_err(|e| io_err(&p, e))?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save_config(&self, cfg: &VaultConfig) -> Result<()> {
        atomic_write_json(&self.root.join("vault.json"), cfg)
    }

    pub fn total_blob_storage_bytes(&self) -> u64 {
        let mut sum = 0u64;
        if let Ok(prefixes) = fs::read_dir(self.blobs_dir()) {
            for p in prefixes.flatten() {
                if let Ok(files) = fs::read_dir(p.path()) {
                    for f in files.flatten() {
                        if f.path().extension().and_then(|e| e.to_str()) == Some("zst") {
                            sum += f.metadata().map(|m| m.len()).unwrap_or(0);
                        }
                    }
                }
            }
        }
        sum
    }

    /// Return deduplicated map of `sha256 -> blob_path` across all blobs on disk.
    pub fn blob_index(&self) -> BTreeMap<String, PathBuf> {
        self.validated_blob_index().unwrap_or_default()
    }

    /// Strictly enumerate blobs on disk, rejecting any invalid prefix or non-SHA256 filename.
    pub fn validated_blob_index(&self) -> Result<BTreeMap<String, PathBuf>> {
        let mut map = BTreeMap::new();
        let blobs_root = self.blobs_dir();
        if !blobs_root.exists() {
            return Ok(map);
        }
        for p in fs::read_dir(&blobs_root).map_err(|e| io_err(&blobs_root, e))? {
            let p = p.map_err(|e| io_err(&blobs_root, e))?;
            if !p.file_type().map_err(|e| io_err(p.path(), e))?.is_dir() {
                continue;
            }
            let prefix_name = p.file_name().to_string_lossy().into_owned();
            if prefix_name.len() != 2
                || !prefix_name
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            {
                return Err(SlotOneError::UnsafePath(format!("blobs/{prefix_name}")));
            }
            for f in fs::read_dir(p.path()).map_err(|e| io_err(p.path(), e))? {
                let f = f.map_err(|e| io_err(p.path(), e))?;
                let path = f.path();
                if path.extension().and_then(|e| e.to_str()) == Some("zst") {
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .ok_or_else(|| SlotOneError::UnsafePath(path.display().to_string()))?;
                    let sha = validate_sha256_hex(stem)?;
                    if !sha.starts_with(&prefix_name) {
                        return Err(SlotOneError::UnsafePath(format!(
                            "blob prefix mismatch: {prefix_name}/{sha}"
                        )));
                    }
                    map.insert(sha.to_string(), path);
                }
            }
        }
        Ok(map)
    }
}

/// Decompress a `.zst` blob on disk and verify that its uncompressed SHA-256 equals `expected_sha256`.
pub fn verify_zstd_blob_sha256(path: &Path, expected_sha256: &str) -> Result<()> {
    let file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut decoder = zstd::Decoder::new(file).map_err(|e| io_err(path, e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    loop {
        let n = decoder.read(&mut buf).map_err(|e| io_err(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = to_hex(&hasher.finalize());
    if actual != expected_sha256 {
        return Err(SlotOneError::CorruptVault(format!(
            "blob hash mismatch: expected {expected_sha256}, got {actual}"
        )));
    }
    Ok(())
}

pub fn sha256_file(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| io_err(path, e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((to_hex(&hasher.finalize()), size))
}

pub fn compute_tree_hash(files: &[FileEntry]) -> String {
    let mut sorted: Vec<&FileEntry> = files.iter().collect();
    sorted.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let mut hasher = Sha256::new();
    for f in sorted {
        hasher.update(f.rel_path.as_bytes());
        hasher.update([0u8]);
        hasher.update(f.size.to_le_bytes());
        hasher.update(f.sha256.as_bytes());
        hasher.update(*b"\n");
    }
    to_hex(&hasher.finalize())
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let data = serde_json::to_vec_pretty(value)?;
    atomic_write_bytes(path, "json.tmp", &data)
}
