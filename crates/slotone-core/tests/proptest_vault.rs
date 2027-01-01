use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use proptest::prelude::*;
use slotone_core::store::compute_tree_hash;
use slotone_core::{
    FileEntry, SnapshotMeta, Vault, create_snapshot, normalize_rel_path, restore_snapshot,
    safe_join, validate_sha256_hex, validate_vault_id,
};
use tempfile::tempdir;

fn arb_rel_filename() -> impl Strategy<Value = String> {
    prop::string::string_regex("[a-z0-9]{1,8}(\\.[a-z0-9]{1,4})?").unwrap()
}

fn make_synthetic_snap(
    id: String,
    created_unix: u64,
    pinned: bool,
    healthy: bool,
    sha: &str,
    blob_bytes: u64,
    save_dir: &Path,
) -> SnapshotMeta {
    let files = if healthy {
        vec![FileEntry {
            rel_path: "slot.sav".into(),
            size: 1024,
            sha256: sha.to_string(),
            mtime_unix: Some(created_unix),
        }]
    } else {
        Vec::new()
    };
    let total_bytes = if healthy { 1024 } else { 0 };
    SnapshotMeta {
        id,
        game_id: "prop-rpg".into(),
        game_name: "Property RPG".into(),
        source_kind: "custom".into(),
        source_root: save_dir.display().to_string(),
        created_unix,
        created_utc: "2025-01-01T00:00:00Z".into(),
        device: "PROP-PC".into(),
        note: None,
        pinned,
        parent_snapshot_id: None,
        file_count: files.len(),
        total_bytes,
        stored_blob_bytes: if healthy { blob_bytes } else { 0 },
        tree_hash: compute_tree_hash(&files),
        files,
        health_warning: if healthy {
            None
        } else {
            Some("Synthetic empty save".into())
        },
        portable_root: None,
        branch: None,
        pinned_updated_unix: 0,
        note_updated_unix: 0,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_normalize_rel_path_and_safe_join_never_escape(raw in ".*") {
        let base = Path::new("/sandbox/save_root");
        if let Ok(norm) = normalize_rel_path(&raw) {
            prop_assert!(!norm.is_empty());
            prop_assert!(!norm.starts_with('/'));
            prop_assert!(!norm.contains('\\'));
            prop_assert!(!norm.contains('\0'));
            prop_assert!(!norm.split('/').any(|seg| seg == ".." || seg == "." || seg.is_empty()));
            let b = norm.as_bytes();
            prop_assert!(!(b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'));
            let joined = safe_join(base, &norm)?;
            prop_assert!(joined.starts_with(base));
        }
    }

    #[test]
    fn prop_vault_id_and_sha256_enforce_strict_charset(raw in ".*") {
        if validate_vault_id(&raw).is_ok() {
            prop_assert!(!raw.is_empty() && raw.len() <= 128);
            prop_assert!(raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
            prop_assert!(!raw.contains(".."));
            prop_assert!(!raw.contains('/'));
            prop_assert!(!raw.contains('\\'));
        }
        if validate_sha256_hex(&raw).is_ok() {
            prop_assert_eq!(raw.len(), 64);
            prop_assert!(raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    #[test]
    fn prop_snapshot_restore_roundtrip_and_dedup(
        entries in prop::collection::btree_map(
            arb_rel_filename(),
            prop::collection::vec(any::<u8>(), 0..512),
            1..6,
        ),
        stale_name in arb_rel_filename(),
    ) {
        let tmp = tempdir().unwrap();
        let vault = Vault::open(tmp.path().join("vault")).unwrap();
        let save_dir = tmp.path().join("saves");
        fs::create_dir_all(&save_dir).unwrap();

        for (name, bytes) in &entries {
            fs::write(save_dir.join(name), bytes).unwrap();
        }

        let (snap1, created1) = create_snapshot(
            &vault, "prop-game", "Prop Game", "custom", &save_dir, None, true
        ).unwrap();
        prop_assert!(created1);
        prop_assert_eq!(snap1.file_count, entries.len());

        // Second unchanged run with `skip_if_unchanged = true` deduplicates cleanly
        let (_snap_dup, created2) = create_snapshot(
            &vault, "prop-game", "Prop Game", "custom", &save_dir, None, true
        ).unwrap();
        prop_assert!(!created2);

        // Corrupt live directory & add extra stale file -> restore recovers exact bytes & removes stale
        if !entries.contains_key(&stale_name) {
            fs::write(save_dir.join(&stale_name), b"stale").unwrap();
        }
        for name in entries.keys() {
            fs::write(save_dir.join(name), b"overwritten").unwrap();
        }

        restore_snapshot(&vault, "prop-game", &snap1.id, Some(&save_dir), false).unwrap();
        let actual: BTreeMap<String, Vec<u8>> = fs::read_dir(&save_dir)
            .unwrap()
            .filter_map(|e| {
                let e = e.ok()?;
                let name = e.file_name().to_string_lossy().into_owned();
                Some((name, fs::read(e.path()).ok()?))
            })
            .collect();
        prop_assert_eq!(actual, entries);
        prop_assert!(vault.verify().unwrap().ok);
    }

    #[test]
    fn prop_clean_never_drops_pinned_or_last_healthy_snapshot(
        timeline in prop::collection::vec((any::<bool>(), any::<bool>()), 1..14),
        keep_last in 1usize..=4,
    ) {
        let tmp = tempdir().unwrap();
        let vault = Vault::open(tmp.path().join("vault")).unwrap();
        let save_dir = tmp.path().join("saves");
        fs::create_dir_all(&save_dir).unwrap();
        let sample_file = save_dir.join("slot.sav");
        fs::write(&sample_file, vec![0x5Au8; 1024]).unwrap();
        let (sha, _, blob_bytes) = vault.put_file(&sample_file).unwrap();

        let mut pinned_ids = BTreeSet::new();
        let mut healthy_ids_newest_first = Vec::new();
        for (idx, (healthy, pinned)) in timeline.iter().enumerate().rev() {
            let ts = 1_700_000_000u64 + idx as u64;
            let sid = format!("{ts:010}-{idx:04}");
            let snap = make_synthetic_snap(
                sid.clone(),
                ts,
                *pinned,
                *healthy,
                &sha,
                blob_bytes,
                &save_dir,
            );
            vault.write_snapshot(&snap).unwrap();
            if *pinned {
                pinned_ids.insert(sid.clone());
            }
            if *healthy {
                healthy_ids_newest_first.push(sid);
            }
        }
        healthy_ids_newest_first.sort_by(|a, b| b.cmp(a));

        vault.clean(keep_last).unwrap();
        let remaining: BTreeSet<String> = vault
            .list_snapshots("prop-rpg")
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();

        // Pinned snapshots MUST always survive
        for pid in pinned_ids {
            prop_assert!(remaining.contains(&pid));
        }
        // Up to `keep_last` newest healthy snapshots MUST survive regardless of newer empty runs
        for hid in healthy_ids_newest_first.iter().take(keep_last) {
            prop_assert!(remaining.contains(hid));
        }
        prop_assert!(vault.verify().unwrap().ok);
    }
}

#[test]
fn regression_proptest_drive_segment_escape_rejected() {
    let base = Path::new("/sandbox/save_root");
    assert!(normalize_rel_path("\u{1}/a:").is_err());
    assert!(normalize_rel_path("sub/C:").is_err());
    assert!(safe_join(base, "\u{1}/a:").is_err());
    assert!(safe_join(base, "sub/C:").is_err());
}
