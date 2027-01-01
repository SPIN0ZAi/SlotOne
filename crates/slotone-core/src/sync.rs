#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{Result, SlotOneError, io_err};
use crate::path_safety::{sync_dir_best_effort, unique_temp_path, validate_vault_id};
use crate::store::{DeletionTombstone, SnapshotMeta, Vault, verify_zstd_blob_sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncConflict {
    pub game_id: String,
    pub local_head_id: String,
    pub remote_head_id: String,
    pub local_tree_hash: String,
    pub remote_tree_hash: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncSkippedGame {
    pub game_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub pushed_snapshots: usize,
    pub pulled_snapshots: usize,
    pub pushed_blobs: usize,
    pub pulled_blobs: usize,
    pub conflicts: Vec<SyncConflict>,
    #[serde(default)]
    pub skipped_games: Vec<SyncSkippedGame>,
}

/// Pure-Rust, conflict-safe bidirectional vault sync over any shared folder
/// (Syncthing, OneDrive, Google Drive, Dropbox, LAN SMB/NFS share, USB drive).
///
/// Directly addresses Ludusavi #609 (deterministic progress) & #698 (zero spawned rclone zombies).
///
/// Conflict rule: if both vaults have a newer head snapshot with different `tree_hash`
/// and neither head is an ancestor of the other, **both snapshots are preserved** and a
/// `SyncConflict` is reported instead of silently overwriting progress!
///
/// Deletion tombstones recorded during `Vault::clean` propagate bidirectionally across
/// vaults so pruned unpinned snapshots are never resurrected from a peer vault, while any
/// pinned snapshot on a peer stays protected locally.
///
/// Security: validates every `game_id`, `snapshot_id`, tombstone, relative path, and SHA-256
/// hash loaded from both vaults BEFORE copying any blobs or writing/deleting any metadata.
pub fn sync_vaults(local: &Vault, remote: &Vault) -> Result<SyncReport> {
    sync_vaults_cancellable(local, remote, &AtomicBool::new(false))
}

/// Cancellable variant of `sync_vaults` for responsive background UI tasks.
pub fn sync_vaults_cancellable(
    local: &Vault,
    remote: &Vault,
    cancel: &AtomicBool,
) -> Result<SyncReport> {
    if cancel.load(Ordering::Relaxed) {
        return Err(SlotOneError::Cancelled);
    }
    let _locks = Vault::lock_two(local, remote)?;
    let mut pushed_blobs = 0usize;
    let mut pulled_blobs = 0usize;
    let mut pushed_snapshots = 0usize;
    let mut pulled_snapshots = 0usize;
    let mut conflicts = Vec::new();
    let mut skipped_games = Vec::new();

    // 1. Validate and load all snapshot manifests, tombstones & blob indexes BEFORE writing a single byte!
    let mut local_blobs = local.validated_blob_index()?;
    let mut remote_blobs = remote.validated_blob_index()?;
    let local_tombstones = local.load_all_tombstones()?;
    let remote_tombstones = remote.load_all_tombstones()?;

    let mut game_ids: BTreeSet<String> = BTreeSet::new();
    for g in local
        .list_game_ids()?
        .into_iter()
        .chain(remote.list_game_ids()?)
        .chain(local_tombstones.keys().cloned())
        .chain(remote_tombstones.keys().cloned())
    {
        if let Err(e) = validate_vault_id(&g) {
            if !skipped_games
                .iter()
                .any(|s: &SyncSkippedGame| s.game_id == g)
            {
                skipped_games.push(SyncSkippedGame {
                    game_id: g,
                    reason: format!("Invalid game ID: {e}"),
                });
            }
            continue;
        }
        game_ids.insert(g);
    }

    let mut per_game: BTreeMap<String, (Vec<SnapshotMeta>, Vec<SnapshotMeta>)> = BTreeMap::new();
    for gid in &game_ids {
        let l_snaps = match local.list_snapshots(gid) {
            Ok(s) => s,
            Err(e) => {
                skipped_games.push(SyncSkippedGame {
                    game_id: gid.clone(),
                    reason: format!("Local manifest error: {e}"),
                });
                continue;
            }
        };
        let r_snaps = match remote.list_snapshots(gid) {
            Ok(s) => s,
            Err(e) => {
                skipped_games.push(SyncSkippedGame {
                    game_id: gid.clone(),
                    reason: format!("Remote manifest error: {e}"),
                });
                continue;
            }
        };
        per_game.insert(gid.clone(), (l_snaps, r_snaps));
    }

    // Build validated union of deletion tombstones across non-skipped games.
    if cancel.load(Ordering::Relaxed) {
        return Err(SlotOneError::Cancelled);
    }
    let mut merged_tombstones: BTreeMap<String, BTreeMap<String, DeletionTombstone>> =
        BTreeMap::new();
    for gid in per_game.keys() {
        let mut combined: BTreeMap<String, DeletionTombstone> = BTreeMap::new();
        for src in [local_tombstones.get(gid), remote_tombstones.get(gid)]
            .into_iter()
            .flatten()
        {
            for (sid, entry) in src {
                let replace = combined
                    .get(sid)
                    .is_none_or(|prev| entry.deleted_unix > prev.deleted_unix);
                if replace {
                    combined.insert(sid.clone(), entry.clone());
                }
            }
        }
        if !combined.is_empty() {
            merged_tombstones.insert(gid.clone(), combined);
        }
    }

    // 2. Persist merged tombstones and prune tombstoned UNPINNED snapshots on both sides,
    //    reclaiming orphaned blobs before transferring any missing blobs.
    for (gid, map) in &merged_tombstones {
        local.merge_game_tombstones(gid, map)?;
        remote.merge_game_tombstones(gid, map)?;
    }

    let mut local_deleted_candidates: BTreeSet<String> = BTreeSet::new();
    let mut remote_deleted_candidates: BTreeSet<String> = BTreeSet::new();
    for (gid, (l_snaps, r_snaps)) in &mut per_game {
        if let Some(tomb_map) = merged_tombstones.get(gid) {
            prune_tombstoned_snaps(local, gid, l_snaps, tomb_map, &mut local_deleted_candidates)?;
            prune_tombstoned_snaps(
                remote,
                gid,
                r_snaps,
                tomb_map,
                &mut remote_deleted_candidates,
            )?;
        }
    }

    if !local_deleted_candidates.is_empty() {
        let live = collect_live_blobs(per_game.values().map(|(l, _)| l.as_slice()));
        local.gc_unreferenced_blobs(&live, Some(&local_deleted_candidates))?;
        local_blobs = local.validated_blob_index()?;
    }
    if !remote_deleted_candidates.is_empty() {
        let live = collect_live_blobs(per_game.values().map(|(_, r)| r.as_slice()));
        remote.gc_unreferenced_blobs(&live, Some(&remote_deleted_candidates))?;
        remote_blobs = remote.validated_blob_index()?;
    }

    // 3. Determine live/transferable snapshots (tombstoned snapshots are never resurrected)
    //    and copy only blobs required by surviving or newly synced snapshots.
    let mut need_on_remote: BTreeSet<String> = BTreeSet::new();
    let mut need_on_local: BTreeSet<String> = BTreeSet::new();
    for (gid, (l_snaps, r_snaps)) in &per_game {
        let l_ids: BTreeSet<&str> = l_snaps.iter().map(|s| s.id.as_str()).collect();
        let r_ids: BTreeSet<&str> = r_snaps.iter().map(|s| s.id.as_str()).collect();
        let tomb = merged_tombstones.get(gid);

        for snap in l_snaps {
            let tombstoned = tomb.is_some_and(|t| t.contains_key(&snap.id));
            if !r_ids.contains(snap.id.as_str()) && !tombstoned {
                for f in &snap.files {
                    need_on_remote.insert(f.sha256.clone());
                }
            }
        }
        for snap in r_snaps {
            let tombstoned = tomb.is_some_and(|t| t.contains_key(&snap.id));
            if !l_ids.contains(snap.id.as_str()) && !tombstoned {
                for f in &snap.files {
                    need_on_local.insert(f.sha256.clone());
                }
            }
        }
    }

    for sha in &need_on_remote {
        if cancel.load(Ordering::Relaxed) {
            return Err(SlotOneError::Cancelled);
        }
        if !remote_blobs.contains_key(sha)
            && let Some(src) = local_blobs.get(sha)
        {
            let dest = remote.try_blob_path(sha)?;
            copy_and_verify_blob(src, &dest, sha)?;
            pushed_blobs += 1;
        }
    }
    for sha in &need_on_local {
        if cancel.load(Ordering::Relaxed) {
            return Err(SlotOneError::Cancelled);
        }
        if !local_blobs.contains_key(sha)
            && let Some(src) = remote_blobs.get(sha)
        {
            let dest = local.try_blob_path(sha)?;
            copy_and_verify_blob(src, &dest, sha)?;
            pulled_blobs += 1;
        }
    }

    // 4. Detect divergent heads BEFORE merging metadata, then merge non-tombstoned snapshots
    for (gid, (l_snaps, r_snaps)) in per_game {
        let l_ids: BTreeSet<&str> = l_snaps.iter().map(|s| s.id.as_str()).collect();
        let r_ids: BTreeSet<&str> = r_snaps.iter().map(|s| s.id.as_str()).collect();
        let r_by_id: BTreeMap<&str, &SnapshotMeta> =
            r_snaps.iter().map(|s| (s.id.as_str(), s)).collect();
        let tomb = merged_tombstones.get(&gid);

        if let (Some(lh), Some(rh)) = (l_snaps.first(), r_snaps.first())
            && lh.id != rh.id
            && lh.tree_hash != rh.tree_hash
        {
            let l_knows_r = r_ids.contains(lh.id.as_str()) || is_ancestor(lh.id.as_str(), &r_snaps);
            let r_knows_l = l_ids.contains(rh.id.as_str()) || is_ancestor(rh.id.as_str(), &l_snaps);
            if !l_knows_r && !r_knows_l {
                conflicts.push(SyncConflict {
                    game_id: gid.clone(),
                    local_head_id: lh.id.clone(),
                    remote_head_id: rh.id.clone(),
                    local_tree_hash: lh.tree_hash.clone(),
                    remote_tree_hash: rh.tree_hash.clone(),
                    reason: "Divergent save histories on two devices — both snapshots preserved for manual choice".into(),
                });
            }
        }

        // Union-merge non-tombstoned snapshot JSON records & propagate newer pin/note annotations
        for snap in &l_snaps {
            let tombstoned = tomb.is_some_and(|t| t.contains_key(&snap.id));
            if tombstoned {
                continue;
            }
            if let Some(peer) = r_by_id.get(snap.id.as_str()) {
                let (merged_l, merged_r, l_changed, r_changed) = merge_annotations(snap, peer);
                if l_changed {
                    local.write_snapshot(&merged_l)?;
                }
                if r_changed {
                    remote.write_snapshot(&merged_r)?;
                }
            } else {
                remote.write_snapshot(snap)?;
                pushed_snapshots += 1;
            }
        }
        for snap in &r_snaps {
            let tombstoned = tomb.is_some_and(|t| t.contains_key(&snap.id));
            if !l_ids.contains(snap.id.as_str()) && !tombstoned {
                local.write_snapshot(snap)?;
                pulled_snapshots += 1;
            }
        }
    }

    Ok(SyncReport {
        pushed_snapshots,
        pulled_snapshots,
        pushed_blobs,
        pulled_blobs,
        conflicts,
        skipped_games,
    })
}

fn prune_tombstoned_snaps(
    vault: &Vault,
    game_id: &str,
    snaps: &mut Vec<SnapshotMeta>,
    tombstones: &BTreeMap<String, DeletionTombstone>,
    deleted_blob_candidates: &mut BTreeSet<String>,
) -> Result<()> {
    let mut kept = Vec::with_capacity(snaps.len());
    for snap in snaps.drain(..) {
        if tombstones.contains_key(&snap.id) && !snap.pinned {
            vault.remove_snapshot_file(game_id, &snap.id)?;
            for f in &snap.files {
                deleted_blob_candidates.insert(f.sha256.clone());
            }
        } else {
            kept.push(snap);
        }
    }
    *snaps = kept;
    Ok(())
}

fn collect_live_blobs<'a>(groups: impl Iterator<Item = &'a [SnapshotMeta]>) -> BTreeSet<String> {
    let mut live = BTreeSet::new();
    for snaps in groups {
        for snap in snaps {
            for f in &snap.files {
                live.insert(f.sha256.clone());
            }
        }
    }
    live
}

fn is_ancestor(candidate_id: &str, snaps: &[crate::store::SnapshotMeta]) -> bool {
    let by_id: std::collections::HashMap<&str, Option<&str>> = snaps
        .iter()
        .map(|s| (s.id.as_str(), s.parent_snapshot_id.as_deref()))
        .collect();
    let mut cur = snaps.first().and_then(|s| s.parent_snapshot_id.as_deref());
    let mut visited = BTreeSet::new();
    while let Some(id) = cur {
        if id == candidate_id {
            return true;
        }
        if !visited.insert(id) {
            break;
        }
        cur = by_id.get(id).copied().flatten();
    }
    false
}

fn merge_annotations(
    local: &SnapshotMeta,
    remote: &SnapshotMeta,
) -> (SnapshotMeta, SnapshotMeta, bool, bool) {
    let (pinned, pinned_ts) = if local.pinned_updated_unix > remote.pinned_updated_unix {
        (local.pinned, local.pinned_updated_unix)
    } else if remote.pinned_updated_unix > local.pinned_updated_unix {
        (remote.pinned, remote.pinned_updated_unix)
    } else {
        (local.pinned || remote.pinned, local.pinned_updated_unix)
    };

    let (note, note_ts) = if local.note_updated_unix > remote.note_updated_unix {
        (local.note.clone(), local.note_updated_unix)
    } else if remote.note_updated_unix > local.note_updated_unix {
        (remote.note.clone(), remote.note_updated_unix)
    } else if local.note.is_some() {
        (local.note.clone(), local.note_updated_unix)
    } else {
        (remote.note.clone(), remote.note_updated_unix)
    };

    let l_changed = local.pinned != pinned
        || local.pinned_updated_unix != pinned_ts
        || local.note != note
        || local.note_updated_unix != note_ts;
    let r_changed = remote.pinned != pinned
        || remote.pinned_updated_unix != pinned_ts
        || remote.note != note
        || remote.note_updated_unix != note_ts;

    let mut l_out = local.clone();
    l_out.pinned = pinned;
    l_out.pinned_updated_unix = pinned_ts;
    l_out.note = note.clone();
    l_out.note_updated_unix = note_ts;

    let mut r_out = remote.clone();
    r_out.pinned = pinned;
    r_out.pinned_updated_unix = pinned_ts;
    r_out.note = note;
    r_out.note_updated_unix = note_ts;

    (l_out, r_out, l_changed, r_changed)
}

fn copy_and_verify_blob(src: &Path, dest: &Path, expected_sha256: &str) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    let tmp = unique_temp_path(dest, "zst.tmp");
    let res = (|| -> Result<()> {
        let mut src_f = File::open(src).map_err(|e| io_err(src, e))?;
        let mut dst_f = File::create(&tmp).map_err(|e| io_err(&tmp, e))?;
        std::io::copy(&mut src_f, &mut dst_f).map_err(|e| io_err(&tmp, e))?;
        dst_f.flush().map_err(|e| io_err(&tmp, e))?;
        dst_f.sync_all().map_err(|e| io_err(&tmp, e))?;
        drop(dst_f);
        verify_zstd_blob_sha256(&tmp, expected_sha256).map_err(|e| {
            SlotOneError::CorruptVault(format!("synced blob verification failed ({e})"))
        })?;
        fs::rename(&tmp, dest).map_err(|e| io_err(dest, e))?;
        sync_dir_best_effort(dest);
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}
