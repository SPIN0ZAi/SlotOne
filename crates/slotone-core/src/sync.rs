#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{Result, io_err};
use crate::path_safety::validate_vault_id;
use crate::store::{SnapshotMeta, Vault};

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
/// Security: validates every `game_id`, `snapshot_id`, relative path, and SHA-256 hash loaded
/// from both vaults BEFORE copying any blobs or writing any snapshot metadata.
pub fn sync_vaults(local: &Vault, remote: &Vault) -> Result<SyncReport> {
    let mut pushed_blobs = 0usize;
    let mut pulled_blobs = 0usize;
    let mut pushed_snapshots = 0usize;
    let mut pulled_snapshots = 0usize;
    let mut conflicts = Vec::new();

    // 1. Validate and load all snapshot manifests & blob indexes BEFORE writing a single byte!
    let local_blobs = local.validated_blob_index()?;
    let remote_blobs = remote.validated_blob_index()?;

    let mut game_ids: BTreeSet<String> = BTreeSet::new();
    for g in local.list_game_ids()? {
        validate_vault_id(&g)?;
        game_ids.insert(g);
    }
    for g in remote.list_game_ids()? {
        validate_vault_id(&g)?;
        game_ids.insert(g);
    }

    let mut per_game: BTreeMap<String, (Vec<SnapshotMeta>, Vec<SnapshotMeta>)> = BTreeMap::new();
    for gid in &game_ids {
        let l_snaps = local.list_snapshots(gid)?;
        let r_snaps = remote.list_snapshots(gid)?;
        per_game.insert(gid.clone(), (l_snaps, r_snaps));
    }

    // 2. Copy missing blobs both directions using validated SHA-256 destinations
    for (sha, src) in &local_blobs {
        if !remote_blobs.contains_key(sha) {
            let dest = remote.try_blob_path(sha)?;
            copy_atomic(src, &dest)?;
            pushed_blobs += 1;
        }
    }
    for (sha, src) in &remote_blobs {
        if !local_blobs.contains_key(sha) {
            let dest = local.try_blob_path(sha)?;
            copy_atomic(src, &dest)?;
            pulled_blobs += 1;
        }
    }

    // 3. Detect divergent heads BEFORE merging metadata, then merge validated snapshots
    for (gid, (l_snaps, r_snaps)) in per_game {
        let l_ids: BTreeSet<&str> = l_snaps.iter().map(|s| s.id.as_str()).collect();
        let r_ids: BTreeSet<&str> = r_snaps.iter().map(|s| s.id.as_str()).collect();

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

        // Union-merge immutable snapshot JSON records (never delete or overwrite!)
        for snap in &l_snaps {
            if !r_ids.contains(snap.id.as_str()) {
                remote.write_snapshot(snap)?;
                pushed_snapshots += 1;
            }
        }
        for snap in &r_snaps {
            if !l_ids.contains(snap.id.as_str()) {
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
    let tmp = dest.with_extension("zst.tmp");
    fs::copy(src, &tmp).map_err(|e| io_err(&tmp, e))?;
    fs::rename(&tmp, dest).map_err(|e| io_err(dest, e))?;
    Ok(())
}
