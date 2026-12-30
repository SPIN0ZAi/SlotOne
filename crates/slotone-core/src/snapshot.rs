#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use crate::error::{Result, SlotOneError, io_err};
use crate::path_safety::{
    current_device_name, format_unix_utc, normalize_rel_path, now_unix_secs, safe_join,
    validate_vault_id,
};
use crate::store::{FileEntry, SnapshotMeta, Vault, compute_tree_hash};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub modified: Vec<String>,
    pub unchanged: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreReport {
    pub restored_files: usize,
    pub safety_snapshot_id: Option<String>,
    pub target_root: String,
}

/// Capture a content-addressed, Zstd-compressed snapshot of `source_root` inside `vault`.
/// If `skip_if_unchanged` is true and the latest snapshot has the exact same `tree_hash`,
/// returns the existing snapshot without duplicating metadata.
pub fn create_snapshot(
    vault: &Vault,
    game_id: &str,
    game_name: &str,
    source_kind: &str,
    source_root: &Path,
    note: Option<String>,
    skip_if_unchanged: bool,
) -> Result<(SnapshotMeta, bool)> {
    validate_vault_id(game_id)?;
    if !source_root.exists() {
        return Err(SlotOneError::GameNotFound(
            source_root.display().to_string(),
        ));
    }

    let collected = collect_files(source_root)?;
    let mut files = Vec::with_capacity(collected.len());
    let mut total_bytes = 0u64;
    let mut stored_blob_bytes = 0u64;
    let mut seen_hashes = std::collections::HashSet::new();

    for (abs_path, rel_posix) in collected {
        let (sha, raw_size, blob_size) = vault.put_file(&abs_path)?;
        let mtime_unix = fs::metadata(&abs_path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        total_bytes += raw_size;
        if seen_hashes.insert(sha.clone()) {
            stored_blob_bytes += blob_size;
        }
        files.push(FileEntry {
            rel_path: rel_posix,
            size: raw_size,
            sha256: sha,
            mtime_unix,
        });
    }

    files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let tree_hash = compute_tree_hash(&files);

    let existing = vault.list_snapshots(game_id)?;
    let parent_snapshot_id = existing.first().map(|s| s.id.clone());

    if skip_if_unchanged
        && let Some(latest) = existing.first()
        && latest.tree_hash == tree_hash
    {
        return Ok((latest.clone(), false));
    }

    let last_healthy = existing.iter().find(|s| s.is_healthy());
    let health_warning = detect_snapshot_health_warning(files.len(), total_bytes, last_healthy);

    let now = now_unix_secs();
    let short_hash = &tree_hash[..8];
    let id = format!("{now}-{short_hash}");

    let meta = SnapshotMeta {
        id,
        game_id: game_id.to_string(),
        game_name: game_name.to_string(),
        source_kind: source_kind.to_string(),
        source_root: source_root.display().to_string(),
        created_unix: now,
        created_utc: format_unix_utc(now),
        device: current_device_name(),
        note: note.filter(|s| !s.trim().is_empty()),
        pinned: false,
        parent_snapshot_id,
        file_count: files.len(),
        total_bytes,
        stored_blob_bytes,
        files,
        tree_hash,
        health_warning,
    };

    vault.write_snapshot(&meta)?;
    Ok((meta, true))
}

fn detect_snapshot_health_warning(
    file_count: usize,
    total_bytes: u64,
    last_healthy: Option<&SnapshotMeta>,
) -> Option<String> {
    if file_count == 0 {
        return Some("Empty save folder (0 files) — cannot replace last healthy backup".into());
    }
    if total_bytes == 0 {
        return Some("Save files total 0 bytes — cannot replace last healthy backup".into());
    }
    if let Some(prev) = last_healthy {
        if prev.total_bytes >= 1024 && total_bytes.saturating_mul(10) < prev.total_bytes {
            return Some(format!(
                "Save shrank sharply ({} -> {} bytes, <10% of last healthy snapshot)",
                prev.total_bytes, total_bytes
            ));
        }
        if prev.file_count >= 4 && file_count.saturating_mul(4) < prev.file_count {
            return Some(format!(
                "File count dropped sharply ({} -> {} files, <25% of last healthy snapshot)",
                prev.file_count, file_count
            ));
        }
    }
    None
}

/// Restore a snapshot to `target_root` (defaults to the recorded `source_root`).
///
/// Directly addresses Ludusavi #423: ALWAYS creates missing destination directories and
/// files safely (never fails just because the game folder was wiped or reinstalled!).
/// When `create_safety_backup` is true and `target_root` already exists with files,
/// takes an automatic pre-restore safety snapshot first so a rollback can itself be undone.
pub fn restore_snapshot(
    vault: &Vault,
    game_id: &str,
    snapshot_id: &str,
    target_root_override: Option<&Path>,
    create_safety_backup: bool,
) -> Result<RestoreReport> {
    let snap = vault.load_snapshot(game_id, snapshot_id)?;
    let dest_root = target_root_override
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(&snap.source_root));

    let mut safety_snapshot_id = None;
    if create_safety_backup && dest_root.exists() {
        let (count, _, _) = crate::discovery::quick_dir_stats(&dest_root);
        if count > 0 {
            let (safety, created) = create_snapshot(
                vault,
                game_id,
                &snap.game_name,
                &snap.source_kind,
                &dest_root,
                Some(format!("Auto safety backup before restoring {snapshot_id}")),
                true,
            )?;
            if created {
                safety_snapshot_id = Some(safety.id);
            }
        }
    }

    // Ensure destination exists even if wiped completely (Ludusavi #423)
    fs::create_dir_all(&dest_root).map_err(|e| io_err(&dest_root, e))?;

    let mut restored_files = 0usize;
    for entry in &snap.files {
        let dest_path = safe_join(&dest_root, &entry.rel_path)?;
        vault.read_blob_to_file(&entry.sha256, &dest_path)?;
        restored_files += 1;
    }

    Ok(RestoreReport {
        restored_files,
        safety_snapshot_id,
        target_root: dest_root.display().to_string(),
    })
}

/// Compare two snapshots by relative file path and SHA-256 content hash.
pub fn diff_snapshots(older: &SnapshotMeta, newer: &SnapshotMeta) -> SnapshotDiff {
    let old_map: BTreeMap<&str, &str> = older
        .files
        .iter()
        .map(|f| (f.rel_path.as_str(), f.sha256.as_str()))
        .collect();
    let new_map: BTreeMap<&str, &str> = newer
        .files
        .iter()
        .map(|f| (f.rel_path.as_str(), f.sha256.as_str()))
        .collect();

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut modified = Vec::new();
    let mut unchanged = 0usize;

    for (path, new_hash) in &new_map {
        match old_map.get(path) {
            None => added.push((*path).to_string()),
            Some(old_hash) if old_hash != new_hash => modified.push((*path).to_string()),
            Some(_) => unchanged += 1,
        }
    }
    for path in old_map.keys() {
        if !new_map.contains_key(path) {
            removed.push((*path).to_string());
        }
    }

    SnapshotDiff {
        added,
        removed,
        modified,
        unchanged,
    }
}

fn collect_files(root: &Path) -> Result<Vec<(PathBuf, String)>> {
    let mut results = Vec::new();
    if root.is_file() {
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| SlotOneError::UnsafePath(root.display().to_string()))?;
        let rel = normalize_rel_path(&name)?;
        results.push((root.to_path_buf(), rel));
        return Ok(results);
    }

    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| io_err(&dir, e))? {
            let entry = entry.map_err(|e| io_err(&dir, e))?;
            let path = entry.path();
            let ft = entry.file_type().map_err(|e| io_err(&path, e))?;
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                // Skip temporary atomic write artifacts
                if path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".slotone.tmp"))
                {
                    continue;
                }
                let rel_os = path
                    .strip_prefix(root)
                    .map_err(|_| SlotOneError::UnsafePath(path.display().to_string()))?;
                let rel_str = rel_os.to_string_lossy();
                let rel_posix = normalize_rel_path(&rel_str)?;
                results.push((path, rel_posix));
            }
        }
    }
    Ok(results)
}
