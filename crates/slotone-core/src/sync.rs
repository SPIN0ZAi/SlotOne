#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Result, io_err};
use crate::path_safety::{sync_dir_best_effort, unique_temp_path, validate_vault_id};
use crate::store::{DeletionTombstone, SnapshotMeta, Vault};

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
pub struct SyncReport {
    pub pushed_snapshots: usize,
    pub pulled_snapshots: usize,
    pub pushed_blobs: usize,
    pub pulled_blobs: usize,
    pub conflicts: Vec<SyncConflict>,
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
    let _locks = Vault::lock_two(local, remote)?;
    let mut pushed_blobs = 0usize;
    let mut pulled_blobs = 0usize;
    let mut pushed_snapshots = 0usize;
    let mut pulled_snapshots = 0usize;
    let mut conflicts = Vec::new();

    // 1. Validate and load all snapshot manifests, tombstones & blob indexes BEFORE writing a single byte!
    let mut local_blobs = local.validated_blob_index()?;
    let mut remote_blobs = remote.validated_blob_index()?;
    let local_tombstones = local.load_all_tombstones()?;
    let remote_tombstones = remote.load_all_tombstones()?;

    let mut game_ids: BTreeSet<String> = BTreeSet::new();
    for g in local.list_game_ids()? {
        validate_vault_id(&g)?;
        game_ids.insert(g);
    }
    for g in remote.list_game_ids()? {
        validate_vault_id(&g)?;
        game_ids.insert(g);
    }
    for g in local_tombstones.keys().chain(remote_tombstones.keys()) {
        validate_vault_id(g)?;
        game_ids.insert(g.clone());
    }

    let mut per_game: BTreeMap<String, (Vec<SnapshotMeta>, Vec<SnapshotMeta>)> = BTreeMap::new();
    for gid in &game_ids {
        let l_snaps = local.list_snapshots(gid)?;
        let r_snaps = remote.list_snapshots(gid)?;
        per_game.insert(gid.clone(), (l_snaps, r_snaps));
    }

    // Build validated union of deletion tombstones across both vaults.
    let mut merged_tombstones: BTreeMap<String, BTreeMap<String, DeletionTombstone>> =
        BTreeMap::new();
    for gid in &game_ids {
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
        if !remote_blobs.contains_key(sha)
            && let Some(src) = local_blobs.get(sha)
        {
            let dest = remote.try_blob_path(sha)?;
            copy_atomic(src, &dest)?;
            pushed_blobs += 1;
        }
    }
    for sha in &need_on_local {
        if !local_blobs.contains_key(sha)
            && let Some(src) = remote_blobs.get(sha)
        {
            let dest = local.try_blob_path(sha)?;
            copy_atomic(src, &dest)?;
            pulled_blobs += 1;
        }
    }

    // 4. Detect divergent heads BEFORE merging metadata, then merge non-tombstoned snapshots
    for (gid, (l_snaps, r_snaps)) in per_game {
        let l_ids: BTreeSet<&str> = l_snaps.iter().map(|s| s.id.as_str()).collect();
        let r_ids: BTreeSet<&str> = r_snaps.iter().map(|s| s.id.as_str()).collect();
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

        // Union-merge non-tombstoned immutable snapshot JSON records
        for snap in &l_snaps {
            let tombstoned = tomb.is_some_and(|t| t.contains_key(&snap.id));
            if !r_ids.contains(snap.id.as_str()) && !tombstoned {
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

fn copy_atomic(src: &Path, dest: &Path) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    let tmp = unique_temp_path(dest, "zst.tmp");
    let res = (|| -> std::io::Result<()> {
        let mut src_f = File::open(src)?;
        let mut dst_f = File::create(&tmp)?;
        std::io::copy(&mut src_f, &mut dst_f)?;
        dst_f.flush()?;
        dst_f.sync_all()?;
        drop(dst_f);
        fs::rename(&tmp, dest)?;
        sync_dir_best_effort(dest);
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(dest, e));
    }
    Ok(())
}
