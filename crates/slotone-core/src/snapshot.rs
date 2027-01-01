#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::discovery::system_template_vars;
use crate::error::{Result, SlotOneError, io_err};
use crate::path_safety::{
    current_device_name, format_unix_utc, now_unix_secs, safe_join, sync_dir_best_effort,
    unique_temp_path, validate_vault_id, walk_save_tree,
};
use crate::rescue::{expand_portable_template, to_portable_template};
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
    create_snapshot_on_branch(
        vault,
        game_id,
        game_name,
        source_kind,
        source_root,
        note,
        skip_if_unchanged,
        None,
        false,
    )
}

/// Capture a snapshot tagged with an optional named playthrough `branch` and `pinned` flag.
#[allow(clippy::too_many_arguments)]
pub fn create_snapshot_on_branch(
    vault: &Vault,
    game_id: &str,
    game_name: &str,
    source_kind: &str,
    source_root: &Path,
    note: Option<String>,
    skip_if_unchanged: bool,
    branch: Option<String>,
    pinned: bool,
) -> Result<(SnapshotMeta, bool)> {
    validate_vault_id(game_id)?;
    if !source_root.exists() {
        return Err(SlotOneError::GameNotFound(
            source_root.display().to_string(),
        ));
    }

    let _vault_lock = vault.lock_exclusive()?;
    let collected = walk_save_tree(source_root, false)?;
    let mut files = Vec::with_capacity(collected.len());
    let mut total_bytes = 0u64;
    let mut stored_blob_bytes = 0u64;
    let mut seen_hashes = std::collections::HashSet::new();

    for wf in collected {
        let (sha, raw_size, blob_size) = vault.put_file(&wf.abs_path)?;
        total_bytes += raw_size;
        if seen_hashes.insert(sha.clone()) {
            stored_blob_bytes += blob_size;
        }
        files.push(FileEntry {
            rel_path: wf.rel_path,
            size: raw_size,
            sha256: sha,
            mtime_unix: wf.modified_unix,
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
    let vars = system_template_vars();
    let tpl = to_portable_template(source_root, &vars);
    let portable_root = if tpl.starts_with('{') {
        Some(tpl)
    } else {
        None
    };

    let clean_note = note.filter(|s| !s.trim().is_empty());
    let clean_branch = branch
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let meta = SnapshotMeta {
        id,
        game_id: game_id.to_string(),
        game_name: game_name.to_string(),
        source_kind: source_kind.to_string(),
        source_root: source_root.display().to_string(),
        created_unix: now,
        created_utc: format_unix_utc(now),
        device: current_device_name(),
        pinned_updated_unix: if pinned { now } else { 0 },
        note_updated_unix: if clean_note.is_some() { now } else { 0 },
        note: clean_note,
        pinned,
        parent_snapshot_id,
        file_count: files.len(),
        total_bytes,
        stored_blob_bytes,
        files,
        tree_hash,
        health_warning,
        portable_root,
        branch: clean_branch,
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

/// Resolve a snapshot's `source_root` onto the active machine using its portable template
/// or legacy user-profile directory mapping when `source_root` originated on another PC/user.
pub fn resolve_cross_pc_source_root(
    snap: &SnapshotMeta,
    vars: &HashMap<String, String>,
) -> PathBuf {
    let raw = Path::new(&snap.source_root);
    if raw.exists() {
        return raw.to_path_buf();
    }

    if let Some(ref tpl) = snap.portable_root {
        let expanded = expand_portable_template(tpl, &snap.source_root, vars);
        if expanded.to_string_lossy() != snap.source_root {
            return expanded;
        }
    }

    // Proton <-> Windows path mapping:
    // 1. If snapshot came from a Proton prefix (`/pfx/drive_c/users/steamuser/<tail>`),
    //    `extract_profile_subpath` won't match `/home/...` directly; extract the `steamuser/` tail
    //    so it maps cleanly to Windows `winAppData`/`winDocuments`/etc. or a local Proton prefix.
    let norm = snap.source_root.replace('\\', "/");
    let proton_tail = extract_proton_subpath(&norm);
    if let Some(tail) = proton_tail.or_else(|| extract_profile_subpath(&norm)) {
        if let Some(proton_prefix) = vars.get("protonPrefix").filter(|p| !p.trim().is_empty()) {
            return push_clean_segments(
                PathBuf::from(proton_prefix).join("drive_c/users/steamuser"),
                tail,
            );
        }
        let tail_low = tail.to_ascii_lowercase();
        let known_mappings = [
            ("appdata/roaming/", "winAppData"),
            ("appdata/local/", "winLocalAppData"),
            ("appdata/locallow/", "winLocalLow"),
            ("documents/", "winDocuments"),
            ("saved games/", "winSavedGames"),
            (".config/", "xdgConfig"),
            (".local/share/", "xdgData"),
        ];
        for (prefix, var_key) in known_mappings {
            if tail_low.starts_with(prefix)
                && let Some(base) = vars.get(var_key)
                && !base.trim().is_empty()
            {
                return push_clean_segments(PathBuf::from(base), &tail[prefix.len()..]);
            }
        }
        if let Some(home) = vars.get("home")
            && !home.trim().is_empty()
        {
            return push_clean_segments(PathBuf::from(home), tail);
        }
    }

    raw.to_path_buf()
}

/// Map a Windows user-profile save path (`C:\Users\<user>\...`) into a Steam Proton `pfx` path.
pub fn map_windows_to_proton_path(win_path: &str, proton_pfx: &Path) -> Option<PathBuf> {
    let norm = win_path.replace('\\', "/");
    let tail = extract_profile_subpath(&norm)?;
    Some(push_clean_segments(
        proton_pfx.join("drive_c/users/steamuser"),
        tail,
    ))
}

/// Map a Steam Proton `pfx` save path (`.../pfx/drive_c/users/steamuser/...`) back to Windows.
pub fn map_proton_to_windows_path(
    proton_path: &str,
    vars: &HashMap<String, String>,
) -> Option<PathBuf> {
    let norm = proton_path.replace('\\', "/");
    let tail = extract_proton_subpath(&norm)?;
    let tail_low = tail.to_ascii_lowercase();
    let known = [
        ("appdata/roaming/", "winAppData"),
        ("appdata/local/", "winLocalAppData"),
        ("appdata/locallow/", "winLocalLow"),
        ("documents/", "winDocuments"),
        ("saved games/", "winSavedGames"),
    ];
    for (prefix, key) in known {
        if tail_low.starts_with(prefix)
            && let Some(base) = vars.get(key)
            && !base.trim().is_empty()
        {
            return Some(push_clean_segments(
                PathBuf::from(base),
                &tail[prefix.len()..],
            ));
        }
    }
    vars.get("home")
        .filter(|h| !h.trim().is_empty())
        .map(|h| push_clean_segments(PathBuf::from(h), tail))
}

fn extract_proton_subpath(norm: &str) -> Option<&str> {
    let low = norm.to_ascii_lowercase();
    let marker = "/drive_c/users/steamuser/";
    let idx = low.find(marker)?;
    let tail = &norm[idx + marker.len()..];
    (!tail.is_empty()).then_some(tail)
}

fn extract_profile_subpath(norm: &str) -> Option<&str> {
    let bytes = norm.as_bytes();
    let after_root = if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":/"
    {
        let rest = &norm[3..];
        let low = rest.to_ascii_lowercase();
        low.starts_with("users/").then(|| &rest[6..])?
    } else if let Some(rest) = norm.strip_prefix("/home/") {
        rest
    } else if norm.len() >= 7 && norm[..7].eq_ignore_ascii_case("/users/") {
        &norm[7..]
    } else {
        return None;
    };

    let (user, tail) = after_root.split_once('/')?;
    if user.is_empty()
        || user.eq_ignore_ascii_case("public")
        || user.eq_ignore_ascii_case("default")
        || tail.is_empty()
    {
        return None;
    }
    Some(tail)
}

fn push_clean_segments(mut base: PathBuf, rel: &str) -> PathBuf {
    for seg in rel.split('/') {
        if !seg.is_empty() && seg != "." && seg != ".." {
            base.push(seg);
        }
    }
    base
}

/// Restore a snapshot to `target_root` (defaults to the recorded `source_root`, remapped
/// for the current machine if synced from another PC).
///
/// Directly addresses Ludusavi #423: ALWAYS creates missing destination directories and
/// files safely (never fails just because the game folder was wiped or reinstalled!).
///
/// Performs a **staged atomic swap**: all blobs are first decompressed and SHA-256 verified
/// into a sibling staging folder before touching the live save directory, leaving existing
/// saves 100% intact if any blob fails verification or decompression, and cleanly removing
/// stale post-snapshot files on success.
pub fn restore_snapshot(
    vault: &Vault,
    game_id: &str,
    snapshot_id: &str,
    target_root_override: Option<&Path>,
    create_safety_backup: bool,
) -> Result<RestoreReport> {
    let vars = system_template_vars();
    restore_snapshot_with_vars(
        vault,
        game_id,
        snapshot_id,
        target_root_override,
        create_safety_backup,
        &vars,
    )
}

/// Testable / variable-injectable implementation of `restore_snapshot`.
pub fn restore_snapshot_with_vars(
    vault: &Vault,
    game_id: &str,
    snapshot_id: &str,
    target_root_override: Option<&Path>,
    create_safety_backup: bool,
    vars: &HashMap<String, String>,
) -> Result<RestoreReport> {
    let snap = vault.load_snapshot(game_id, snapshot_id)?;
    let dest_root = target_root_override
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_cross_pc_source_root(&snap, vars));

    let _vault_lock = vault.lock_exclusive()?;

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

    // Resolve top-level symlink/junction target so atomic swap replaces files inside the
    // linked directory without clobbering the user's symlink/NTFS junction.
    let swap_target = if fs::symlink_metadata(&dest_root).is_ok_and(|m| m.file_type().is_symlink())
    {
        fs::canonicalize(&dest_root).unwrap_or_else(|_| dest_root.clone())
    } else {
        dest_root.clone()
    };

    // Single regular file destination (already atomic via read_blob_to_file temp+sync+rename)
    if fs::metadata(&swap_target).is_ok_and(|m| m.is_file()) && snap.files.len() == 1 {
        vault
            .read_blob_to_file(&snap.files[0].sha256, &swap_target)
            .map_err(|e| match e {
                crate::error::SlotOneError::Io { path, source } => {
                    crate::error::restore_io_err(path, source)
                }
                other => other,
            })?;
        return Ok(RestoreReport {
            restored_files: 1,
            safety_snapshot_id,
            target_root: dest_root.display().to_string(),
        });
    }

    if let Some(parent) = swap_target.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }

    // 1. Decompress & SHA-256 verify ALL entries into sibling staging dir before touching live saves
    let stage_dir = unique_temp_path(&swap_target, "slotone.restore.staging");
    fs::create_dir_all(&stage_dir).map_err(|e| io_err(&stage_dir, e))?;

    let mut restored_files = 0usize;
    let stage_res = (|| -> Result<()> {
        for entry in &snap.files {
            let staged_path = safe_join(&stage_dir, &entry.rel_path)?;
            vault.read_blob_to_file(&entry.sha256, &staged_path)?;
            restored_files += 1;
        }
        Ok(())
    })();
    if let Err(e) = stage_res {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(e);
    }

    // 2. Atomically swap staged directory into place (with rollback if final rename fails)
    if swap_target.exists() {
        let rollback_dir = unique_temp_path(&swap_target, "slotone.restore.old");
        if let Err(e) = fs::rename(&swap_target, &rollback_dir) {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(crate::error::restore_io_err(&swap_target, e));
        }
        if let Err(e) = fs::rename(&stage_dir, &swap_target) {
            let _ = fs::rename(&rollback_dir, &swap_target);
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(crate::error::restore_io_err(&swap_target, e));
        }
        sync_dir_best_effort(&swap_target);
        let _ = fs::remove_dir_all(&rollback_dir);
    } else {
        if let Err(e) = fs::rename(&stage_dir, &swap_target) {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(crate::error::restore_io_err(&swap_target, e));
        }
        sync_dir_best_effort(&swap_target);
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
