use std::collections::HashMap;
use std::fs;

use slotone_core::discovery::{
    discover_bottles_prefixes, discover_cemu_saves, discover_epic_manifests,
    discover_ryujinx_saves, discover_steam_roots, parse_cemu_meta_title, parse_ryujinx_title_id,
    parse_steam_appmanifest_acf, parse_steam_library_folders_vdf,
};
use slotone_core::manifest::{CustomGamesFile, parse_ludusavi_manifest_yaml};
use slotone_core::path_safety::{expand_template, normalize_rel_path, safe_join};
use slotone_core::snapshot::{create_snapshot, diff_snapshots, restore_snapshot};
use slotone_core::store::Vault;
use slotone_core::sync::sync_vaults;
use tempfile::tempdir;

/// Verifies Ludusavi #250: Windows/POSIX separators normalize safely and traversal is blocked.
#[test]
fn path_normalization_and_traversal_guard() {
    assert_eq!(
        normalize_rel_path(r"slot1\profile\save.bin").unwrap(),
        "slot1/profile/save.bin"
    );
    assert_eq!(normalize_rel_path("a//b/./c.sav").unwrap(), "a/b/c.sav");
    assert!(normalize_rel_path("../escape.sav").is_err());
    assert!(normalize_rel_path("slot1/../../etc/passwd").is_err());
    assert!(normalize_rel_path("/abs/path.sav").is_err());
    assert!(normalize_rel_path("C:/Windows/win.ini").is_err());

    let root = tempdir().unwrap();
    assert!(safe_join(root.path(), "sub/save.dat").is_ok());
    assert!(safe_join(root.path(), "../outside.dat").is_err());
}

/// Verifies Ludusavi #236: empty/missing template tokens never collapse to parent dirs.
#[test]
fn template_expansion_rejects_empty_store_user_id() {
    let mut vars = HashMap::new();
    vars.insert(
        "winAppData".to_string(),
        "C:\\Users\\Ada\\AppData\\Roaming".to_string(),
    );
    vars.insert("storeUserId".to_string(), "   ".to_string());
    assert!(expand_template("<winAppData>/Game/<storeUserId>", &vars).is_err());

    vars.insert("storeUserId".to_string(), "123456".to_string());
    let expanded = expand_template("<winAppData>/Game/<storeUserId>", &vars).unwrap();
    assert!(expanded.to_string_lossy().contains("123456"));
}

/// Verifies Ludusavi #317 (dedup Zstd blobs), #341 (timestamps), #716 (notes),
/// #423 (restore even when target dir is wiped), and #253/#269 (safe pin-respecting cleanup).
#[test]
fn snapshot_dedup_restore_missing_dir_verify_and_clean() {
    let tmp = tempdir().unwrap();
    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let save_dir = tmp.path().join("pcsx2_memcards");
    fs::create_dir_all(&save_dir).unwrap();

    let mc = save_dir.join("Mcd001.ps2");
    fs::write(&mc, vec![0xAB; 64 * 1024]).unwrap();

    let (s1, created1) = create_snapshot(
        &vault,
        "ps2-gow",
        "God of War II",
        "ps2",
        &save_dir,
        Some("Before final boss".into()),
        true,
    )
    .unwrap();
    assert!(created1);
    assert!(
        s1.stored_blob_bytes < s1.total_bytes,
        "Zstd should compress repetitive save data"
    );

    // Duplicate unchanged snapshot should be skipped
    let (s1_dup, created_dup) = create_snapshot(
        &vault,
        "ps2-gow",
        "God of War II",
        "ps2",
        &save_dir,
        None,
        true,
    )
    .unwrap();
    assert!(!created_dup);
    assert_eq!(s1_dup.id, s1.id);

    // Modify save & pin s1
    vault.toggle_pin("ps2-gow", &s1.id, true).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    fs::write(&mc, vec![0xCD; 64 * 1024]).unwrap();
    let (s2, created2) = create_snapshot(
        &vault,
        "ps2-gow",
        "God of War II",
        "ps2",
        &save_dir,
        None,
        true,
    )
    .unwrap();
    assert!(created2);

    // Diff detects modification
    let diff = diff_snapshots(&s1, &s2);
    assert_eq!(diff.modified, vec!["Mcd001.ps2".to_string()]);
    assert!(diff.added.is_empty());

    // Wipe destination directory completely (Ludusavi #423 scenario!)
    fs::remove_dir_all(&save_dir).unwrap();
    assert!(!save_dir.exists());

    let rep = restore_snapshot(&vault, "ps2-gow", &s1.id, None, true).unwrap();
    assert_eq!(rep.restored_files, 1);
    assert_eq!(fs::read(&mc).unwrap(), vec![0xAB; 64 * 1024]);

    // Verify integrity
    let vrep = vault.verify().unwrap();
    assert!(vrep.ok);
    assert_eq!(vrep.missing_blobs.len(), 0);
    assert_eq!(vrep.corrupt_blobs.len(), 0);

    // Clean keep=1 MUST still keep pinned s1 AND latest s2
    let crep = vault.clean(1).unwrap();
    assert_eq!(crep.snapshots_pruned, 0);
    assert_eq!(vault.list_snapshots("ps2-gow").unwrap().len(), 2);
}

/// Verifies Ludusavi #609/#698: conflict-safe bidirectional sync preserves divergent saves.
#[test]
fn sync_detects_divergent_heads_without_data_loss() {
    let tmp = tempdir().unwrap();
    let vault_a = Vault::open(tmp.path().join("pc_vault")).unwrap();
    let vault_b = Vault::open(tmp.path().join("deck_vault")).unwrap();

    let dir_a = tmp.path().join("save_a");
    let dir_b = tmp.path().join("save_b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    fs::write(dir_a.join("slot1.bin"), b"PC_PROGRESS_HOUR_40").unwrap();
    fs::write(dir_b.join("slot1.bin"), b"DECK_PROGRESS_HOUR_42").unwrap();

    create_snapshot(
        &vault_a,
        "switch-totk",
        "Switch Game",
        "switch",
        &dir_a,
        None,
        true,
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    create_snapshot(
        &vault_b,
        "switch-totk",
        "Switch Game",
        "switch",
        &dir_b,
        None,
        true,
    )
    .unwrap();

    let report = sync_vaults(&vault_a, &vault_b).unwrap();
    assert_eq!(
        report.conflicts.len(),
        1,
        "must report divergent save heads"
    );
    assert_eq!(vault_a.list_snapshots("switch-totk").unwrap().len(), 2);
    assert_eq!(vault_b.list_snapshots("switch-totk").unwrap().len(), 2);
    assert!(vault_a.verify().unwrap().ok);
    assert!(vault_b.verify().unwrap().ok);
}

/// Verifies Ludusavi #217/#689/#325: YAML manifest import, store filtering & path drift warnings.
#[test]
fn manifest_yaml_import_and_drift_detection() {
    let yaml = r#"
Sample Adventure:
  files:
    "<winDocuments>/SampleAdventure/saves":
      when:
        - os: windows
          store: steam
    "<home>/.local/share/SampleAdventure":
      when:
        - os: linux
          store: gog
"#;
    let win_games = parse_ludusavi_manifest_yaml(yaml, Some("windows"), None);
    assert_eq!(win_games.len(), 1);
    assert_eq!(win_games[0].paths.len(), 1);
    assert_eq!(win_games[0].source_kind, "steam");

    let mut store = CustomGamesFile::default();
    store
        .path_fingerprints
        .insert(win_games[0].id.clone(), vec!["<winAppData>/OldPath".into()]);
    let warnings = store.detect_drift(&win_games);
    assert_eq!(warnings.len(), 1);
}

/// Verifies Ludusavi #496, #268, #723: Steam VDF, Bottles Wine prefixes & Epic `.item` manifests.
#[test]
fn discovery_parsers_handle_steam_bottles_and_epic() {
    let vdf = r#"
"libraryfolders"
{
    "0"
    {
        "path" "C:\\Program Files (x86)\\Steam"
    }
    "1"
    {
        "path" "D:\\Games\\SteamLibrary"
    }
}
"#;
    let libs = parse_steam_library_folders_vdf(vdf);
    assert_eq!(libs.len(), 2);

    let tmp = tempdir().unwrap();
    // Steam userdata
    let remote = tmp.path().join("userdata/99999/123456/remote");
    fs::create_dir_all(&remote).unwrap();
    fs::write(remote.join("save.dat"), b"hello").unwrap();
    let steam = discover_steam_roots(tmp.path());
    assert_eq!(steam.len(), 1);
    assert_eq!(steam[0].source_kind, "steam");

    // Bottles Wine prefix
    let sg = tmp
        .path()
        .join("bottles/MyBottle/drive_c/users/steamuser/Saved Games");
    fs::create_dir_all(&sg).unwrap();
    fs::write(sg.join("save1.sav"), b"wine").unwrap();
    let bottles = discover_bottles_prefixes(&tmp.path().join("bottles"));
    assert_eq!(bottles.len(), 1);
    assert_eq!(bottles[0].source_kind, "bottles");

    // Epic .item manifest
    let epic_dir = tmp.path().join("epic");
    let game_dir = tmp.path().join("EpicGameInstall");
    fs::create_dir_all(&epic_dir).unwrap();
    fs::create_dir_all(&game_dir).unwrap();
    let item = serde_json::json!({
        "DisplayName": "Example Epic Game",
        "InstallLocation": game_dir.display().to_string()
    });
    fs::write(epic_dir.join("sample.item"), item.to_string()).unwrap();
    let epics = discover_epic_manifests(&epic_dir);
    assert_eq!(epics.len(), 1);
    assert_eq!(epics[0].0, "Example Epic Game");
}

/// Verifies per-game human title parsing for Steam ACF, Ryujinx ExtraData0 + metadata.json & Cemu meta.xml.
#[test]
fn emulator_and_steam_title_parsers() {
    let acf = r#"
"AppState"
{
    "appid" "1030300"
    "name"  "Hollow Knight: Silksong"
}
"#;
    let (id, name) = parse_steam_appmanifest_acf(acf).unwrap();
    assert_eq!(id, "1030300");
    assert_eq!(name, "Hollow Knight: Silksong");

    let tid_u64: u64 = 0x0100_0000_0001_0000;
    assert_eq!(
        parse_ryujinx_title_id(&tid_u64.to_le_bytes()).as_deref(),
        Some("0100000000010000")
    );

    let xml = r#"<menu><longname_en type="string">THE LEGEND OF ZELDA
The Wind Waker HD</longname_en><shortname_en type="string">The Wind Waker HD</shortname_en></menu>"#;
    assert_eq!(
        parse_cemu_meta_title(xml).as_deref(),
        Some("The Wind Waker HD")
    );

    let tmp = tempdir().unwrap();
    // Ryujinx mock slot
    let slot = tmp.path().join("ryu/bis/user/save/0000000000000001");
    fs::create_dir_all(&slot).unwrap();
    fs::write(slot.join("ExtraData0"), tid_u64.to_le_bytes()).unwrap();
    fs::write(slot.join("save.bin"), b"mario").unwrap();
    let gui = tmp.path().join("ryu/games/0100000000010000/gui");
    fs::create_dir_all(&gui).unwrap();
    fs::write(
        gui.join("metadata.json"),
        r#"{"title":"SUPER MARIO ODYSSEY","timespan_played":"02:15:00"}"#,
    )
    .unwrap();
    let ryu_items = discover_ryujinx_saves(&tmp.path().join("ryu"));
    assert_eq!(ryu_items.len(), 1);
    assert_eq!(ryu_items[0].game_name, "SUPER MARIO ODYSSEY");
    assert_eq!(ryu_items[0].playtime.as_deref(), Some("02:15:00"));

    // Cemu mock save
    let cemu_meta = tmp
        .path()
        .join("cemu/mlc01/usr/save/00050000/1010ec00/meta");
    fs::create_dir_all(&cemu_meta).unwrap();
    fs::write(cemu_meta.join("meta.xml"), xml).unwrap();
    let cemu_items = discover_cemu_saves(&tmp.path().join("cemu"));
    assert_eq!(cemu_items.len(), 1);
    assert_eq!(cemu_items[0].game_name, "The Wind Waker HD");
}

/// Verifies PC Wipe Rescue: portable path templating across different Windows usernames,
/// ZIP64 export/inspect/restore round-trip, SHA-256 integrity, and Zip-Slip blocking.
#[test]
fn rescue_pack_portability_roundtrip_and_zip_slip_guard() {
    use slotone_core::{
        DiscoveredSave, expand_portable_template, export_rescue_pack, inspect_rescue_pack,
        restore_rescue_pack, to_portable_template,
    };
    use std::collections::HashMap;

    // 1. Cross-username portable template remapping
    let mut old_vars = HashMap::new();
    old_vars.insert("home".into(), r"C:\Users\OldUser".into());
    old_vars.insert(
        "winSavedGames".into(),
        r"C:\Users\OldUser\Saved Games".into(),
    );
    let tpl = to_portable_template(
        std::path::Path::new(r"C:\Users\OldUser\Saved Games\Cyberpunk 2077\slot0"),
        &old_vars,
    );
    assert_eq!(tpl, "{winSavedGames}/Cyberpunk 2077/slot0");

    let mut new_vars = HashMap::new();
    new_vars.insert("home".into(), r"C:\Users\FreshWin".into());
    new_vars.insert(
        "winSavedGames".into(),
        r"C:\Users\FreshWin\Saved Games".into(),
    );
    let expanded = expand_portable_template(&tpl, "fallback", &new_vars);
    assert!(expanded.to_string_lossy().contains("FreshWin"));
    assert!(expanded.to_string_lossy().contains("Cyberpunk 2077"));

    // 2. Full export -> dry-run preview -> restore round-trip with SHA-256 + telemetry
    let tmp = tempdir().unwrap();
    let save_dir = tmp.path().join("old_pc/GodOfWar");
    fs::create_dir_all(save_dir.join("slot1")).unwrap();
    fs::write(save_dir.join("slot1/save.dat"), b"kratos-progress-42").unwrap();
    let telem_src = tmp.path().join("telemetry.json");
    fs::write(&telem_src, r#"{"games":{"god-of-war":{"favorite":true}}}"#).unwrap();

    let save_entry = DiscoveredSave {
        game_id: "saved-god-of-war".into(),
        game_name: "God of War".into(),
        source_kind: "saved-games".into(),
        source_app: "Saved Games".into(),
        external_id: None,
        path: save_dir.clone(),
        exists: true,
        file_count: 1,
        total_bytes: 18,
        last_modified_unix: Some(1_700_000_000),
        playtime: None,
        cover_url: None,
        cover_local_path: None,
        note: None,
    };

    let zip_path = tmp.path().join("SlotOne-PC-Rescue.zip");
    let exp = export_rescue_pack(
        &[save_entry],
        &zip_path,
        Some(&telem_src),
        None,
        |_, _, _| {},
    )
    .unwrap();
    assert_eq!(exp.games_packed, 1);
    assert_eq!(exp.files_packed, 1);

    let preview = inspect_rescue_pack(&zip_path).unwrap();
    assert_eq!(preview.total_games, 1);
    assert!(preview.has_telemetry);

    let restore_root = tmp.path().join("new_pc");
    let telem_dest = tmp.path().join("new_telemetry.json");
    let rep = restore_rescue_pack(
        &zip_path,
        None,
        Some(&telem_dest),
        None,
        Some(&restore_root),
        |_, _, _| {},
    )
    .unwrap();
    assert_eq!(rep.games_restored, 1);
    assert_eq!(rep.files_restored, 1);
    assert!(rep.checksum_errors.is_empty());
    assert!(rep.telemetry_restored);
    assert_eq!(
        fs::read(restore_root.join("saved-god-of-war/slot1/save.dat")).unwrap(),
        b"kratos-progress-42"
    );
    assert!(
        fs::read_to_string(&telem_dest)
            .unwrap()
            .contains("favorite")
    );

    // 3. Zip-Slip traversal guard: evil relative path must be skipped, never written outside target
    let evil_zip = tmp.path().join("evil.zip");
    {
        let mut zw = zip::ZipWriter::new(fs::File::create(&evil_zip).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("saves/g/evil.txt", opts).unwrap();
        std::io::Write::write_all(&mut zw, b"boom").unwrap();
        let bad_manifest = serde_json::json!({
            "format_version": 1,
            "created_utc": "2026-12-29T00:00:00Z",
            "source_host": "OLD",
            "source_user": "old",
            "total_games": 1,
            "total_files": 1,
            "total_raw_bytes": 4,
            "has_telemetry": false,
            "has_custom_games": false,
            "games": [{
                "game_id": "g",
                "game_name": "Evil",
                "source_kind": "custom",
                "source_app": "Custom",
                "is_file": false,
                "original_path": "C:\\x",
                "portable_template": "C:/x",
                "files": [{
                    "archive_path": "saves/g/evil.txt",
                    "rel_path": "../../escape.txt",
                    "size_bytes": 4,
                    "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
                }]
            }]
        });
        zw.start_file("slotone_rescue_manifest.json", opts).unwrap();
        std::io::Write::write_all(&mut zw, bad_manifest.to_string().as_bytes()).unwrap();
        zw.finish().unwrap();
    }
    let evil_target = tmp.path().join("safe_dest");
    let evil_rep = restore_rescue_pack(
        &evil_zip,
        None,
        None,
        None,
        Some(&evil_target),
        |_, _, _| {},
    )
    .unwrap();
    assert_eq!(evil_rep.files_restored, 0);
    assert_eq!(evil_rep.skipped_entries.len(), 1);
    assert!(!tmp.path().join("escape.txt").exists());
}

/// Verifies Phase 1 Smart Save Installer: wrapper stripping, README/noise filtering,
/// executable/script malware blocking, foreign profile-ID remapping, FromSoftware lock warning,
/// pre-apply Vault safety snapshot, and 1-click undo back to original save bytes.
#[test]
fn smart_save_installer_unwrap_remap_block_and_undo() {
    use slotone_core::{
        DiscoveredSave, Vault, apply_save_install, detect_save_lock_warning, inspect_save_install,
        is_dangerous_extension, is_noise_file, restore_snapshot,
    };

    assert!(is_dangerous_extension("100%_Save/trainer.EXE"));
    assert!(is_dangerous_extension("scripts/install.bat"));
    assert!(!is_dangerous_extension("slot0/ER0000.sl2"));
    assert!(is_noise_file("100%_Save/ReadMe.txt"));
    assert!(is_noise_file("__MACOSX/._save.dat"));
    assert!(detect_save_lock_warning("Elden Ring", &["ER0000.sl2".into()]).is_some());
    assert!(detect_save_lock_warning("Indie Platformer", &["slot0.sav".into()]).is_none());

    let tmp = tempdir().unwrap();
    let local_save_root = tmp.path().join("Saved Games/The Last of Us Part I");
    let local_user_dir = local_save_root.join("users/6144");
    fs::create_dir_all(&local_user_dir).unwrap();
    fs::write(local_user_dir.join("savedata.dat"), b"original-progress").unwrap();

    let target = DiscoveredSave {
        game_id: "tlou-part-1".into(),
        game_name: "The Last of Us Part I".into(),
        source_kind: "saved-games".into(),
        source_app: "Saved Games".into(),
        external_id: None,
        path: local_save_root.clone(),
        exists: true,
        file_count: 1,
        total_bytes: 17,
        last_modified_unix: Some(1_700_000_000),
        playtime: None,
        cover_url: None,
        cover_local_path: None,
        note: None,
    };

    // Build a messy community ZIP with outer wrapper, foreign SteamID folder, README, and evil .exe
    let archive_path = tmp.path().join("The_Last_of_Us_Part_I_100%_Save_v2.zip");
    {
        let mut zw = zip::ZipWriter::new(fs::File::create(&archive_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("100% Save by Someone/README.txt", opts)
            .unwrap();
        std::io::Write::write_all(&mut zw, b"put this in saved games").unwrap();
        zw.start_file("100% Save by Someone/helper.exe", opts)
            .unwrap();
        std::io::Write::write_all(&mut zw, b"MZ-not-safe").unwrap();
        zw.start_file(
            "100% Save by Someone/users/76561199999999999/savedata.dat",
            opts,
        )
        .unwrap();
        std::io::Write::write_all(&mut zw, b"100-percent-save!").unwrap();
        zw.start_file("../../escape.sav", opts).unwrap();
        std::io::Write::write_all(&mut zw, b"zip-slip").unwrap();
        zw.finish().unwrap();
    }

    let preview = inspect_save_install(&archive_path, std::slice::from_ref(&target), None).unwrap();
    assert_eq!(preview.source_kind, "zip");
    assert_eq!(preview.total_staged_files, 1);
    assert_eq!(
        preview.blocked_dangerous,
        vec!["100% Save by Someone/helper.exe"]
    );
    assert_eq!(
        preview.skipped_noise,
        vec!["100% Save by Someone/README.txt"]
    );
    assert!(preview.lock_warning.is_some());
    assert_eq!(preview.candidates.len(), 1);

    let best = &preview.candidates[0];
    assert_eq!(best.game_id, "tlou-part-1");
    assert!(best.confidence >= 50);
    assert_eq!(
        best.remapped_ids,
        vec![("76561199999999999".to_string(), "6144".to_string())]
    );
    assert_eq!(best.file_mappings[0].dest_rel, "users/6144/savedata.dat");

    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let rep = apply_save_install(&archive_path, &target, Some(&vault), true).unwrap();
    assert_eq!(rep.files_installed, 1);
    assert!(rep.safety_snapshot_id.is_some());
    assert!(!local_save_root.join("100% Save by Someone").exists());
    assert!(!local_save_root.join("helper.exe").exists());
    assert!(!tmp.path().join("escape.sav").exists());
    assert_eq!(
        fs::read(local_user_dir.join("savedata.dat")).unwrap(),
        b"100-percent-save!"
    );

    // One-click undo via the auto pre-apply safety snapshot restores original bytes
    let undo_id = rep.safety_snapshot_id.unwrap();
    restore_snapshot(&vault, &target.game_id, &undo_id, None, false).unwrap();
    assert_eq!(
        fs::read(local_user_dir.join("savedata.dat")).unwrap(),
        b"original-progress"
    );
}

/// Phase 1, Bug 1: An emptied or sharply shrunken save folder must NEVER push out
/// the last healthy snapshot during `Vault::clean`.
#[test]
fn empty_and_shrunken_snapshots_never_evict_last_good() {
    let tmp = tempdir().unwrap();
    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let save_dir = tmp.path().join("save_data");
    fs::create_dir_all(&save_dir).unwrap();

    for i in 0..5 {
        fs::write(save_dir.join(format!("slot{i}.sav")), vec![0x42 + i; 2048]).unwrap();
    }

    let (good, created) = create_snapshot(
        &vault,
        "test-rpg",
        "Test RPG",
        "custom",
        &save_dir,
        Some("Healthy run".into()),
        true,
    )
    .unwrap();
    assert!(created);
    assert!(good.is_healthy());
    assert!(good.health_warning.is_none());
    assert_eq!(good.file_count, 5);
    assert_eq!(good.total_bytes, 10 * 1024);

    // Simulate a wiped/emptied save folder on the next backup
    for i in 0..5 {
        fs::remove_file(save_dir.join(format!("slot{i}.sav"))).unwrap();
    }
    std::thread::sleep(std::time::Duration::from_secs(1));
    let (empty_snap, empty_created) = create_snapshot(
        &vault, "test-rpg", "Test RPG", "custom", &save_dir, None, true,
    )
    .unwrap();
    assert!(empty_created);
    assert_eq!(empty_snap.file_count, 0);
    assert!(!empty_snap.is_healthy());
    assert!(empty_snap.health_warning.is_some());

    // `clean(1)` must NOT evict `good` just because `empty_snap` is newer!
    vault.clean(1).unwrap();
    let remaining_ids: Vec<String> = vault
        .list_snapshots("test-rpg")
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(
        remaining_ids.contains(&good.id),
        "clean(1) evicted the last healthy snapshot! remaining={remaining_ids:?}"
    );

    // Simulate a sharply shrunken save (1 file, 100 bytes < 10% of 10 KiB)
    std::thread::sleep(std::time::Duration::from_secs(1));
    fs::write(save_dir.join("slot0.sav"), vec![0x01; 100]).unwrap();
    let (shrunken, _) = create_snapshot(
        &vault, "test-rpg", "Test RPG", "custom", &save_dir, None, true,
    )
    .unwrap();
    assert!(!shrunken.is_healthy());
    assert!(
        shrunken
            .health_warning
            .as_deref()
            .is_some_and(|w| w.contains("shrank sharply"))
    );

    // Even with both an empty and a shrunken snapshot newer than `good`, `clean(1)` keeps `good`!
    vault.clean(1).unwrap();
    let after_shrunk_ids: Vec<String> = vault
        .list_snapshots("test-rpg")
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(
        after_shrunk_ids.contains(&good.id),
        "clean(1) evicted the last healthy snapshot after shrinkage! remaining={after_shrunk_ids:?}"
    );
    assert!(
        after_shrunk_ids.contains(&shrunken.id),
        "newest unhealthy snapshot should stay for forensics"
    );
    assert!(
        !after_shrunk_ids.contains(&empty_snap.id),
        "older unhealthy snapshot should be pruned when keep_last=1"
    );

    // Simulate a sharp file-count drop (5 files -> 1 file, same total size)
    std::thread::sleep(std::time::Duration::from_secs(1));
    fs::write(save_dir.join("slot0.sav"), vec![0x99; 10 * 1024]).unwrap();
    let (dropped_files, _) = create_snapshot(
        &vault, "test-rpg", "Test RPG", "custom", &save_dir, None, true,
    )
    .unwrap();
    assert!(!dropped_files.is_healthy());
    assert!(
        dropped_files
            .health_warning
            .as_deref()
            .is_some_and(|w| w.contains("File count dropped"))
    );

    // Backwards compatibility: legacy v1 snapshot JSON with NO `health_warning` field
    // and 0 files must still be treated as unhealthy and must not evict `good`.
    let legacy_id = "2000000000-e3b0c442";
    let legacy_path = vault
        .game_snapshots_dir("test-rpg")
        .join(format!("{legacy_id}.json"));
    let legacy_json = serde_json::json!({
        "id": legacy_id,
        "game_id": "test-rpg",
        "game_name": "Test RPG",
        "source_kind": "custom",
        "source_root": save_dir.display().to_string(),
        "created_unix": 2000000000u64,
        "created_utc": "2033-05-18T03:33:20Z",
        "device": "OLD",
        "note": null,
        "pinned": false,
        "parent_snapshot_id": null,
        "file_count": 0,
        "total_bytes": 0,
        "stored_blob_bytes": 0,
        "files": [],
        "tree_hash": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    });
    fs::write(&legacy_path, legacy_json.to_string()).unwrap();
    let loaded_legacy = vault.load_snapshot("test-rpg", legacy_id).unwrap();
    assert!(!loaded_legacy.is_healthy());
    assert!(loaded_legacy.health_warning.is_none());
    assert!(
        loaded_legacy
            .effective_health_warning()
            .is_some_and(|w| w.contains("0 files"))
    );
    assert!(good.effective_health_warning().is_none());

    vault.clean(1).unwrap();
    let final_ids: Vec<String> = vault
        .list_snapshots("test-rpg")
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(final_ids.contains(&good.id));
    assert!(vault.verify().unwrap().ok);

    // Confirm all 5 original healthy files restore byte-for-byte
    let restore_dir = tmp.path().join("restored");
    let rep = restore_snapshot(&vault, "test-rpg", &good.id, Some(&restore_dir), false).unwrap();
    assert_eq!(rep.restored_files, 5);
    for i in 0..5 {
        assert_eq!(
            fs::read(restore_dir.join(format!("slot{i}.sav"))).unwrap(),
            vec![0x42 + i; 2048]
        );
    }
}

/// Phase 1, Bug 2: A tampered remote vault JSON containing path traversal in `game_id`,
/// `id`, `parent_snapshot_id`, `sha256`, `tree_hash`, or `rel_path` must NEVER write files
/// outside the local vault during `sync_vaults`.
#[test]
fn sync_rejects_tampered_remote_ids_and_hashes() {
    use slotone_core::{validate_sha256_hex, validate_vault_id};

    // Strict ID & SHA-256 character-set checks
    assert!(validate_vault_id("steam-1091500-7656119").is_ok());
    assert!(validate_vault_id("my_game_01").is_ok());
    assert!(validate_vault_id("").is_err());
    assert!(validate_vault_id("..").is_err());
    assert!(validate_vault_id("../evil").is_err());
    assert!(validate_vault_id("bad/id").is_err());
    assert!(validate_vault_id("bad\\id").is_err());
    assert!(validate_vault_id("has space").is_err());
    assert!(validate_sha256_hex(&"a".repeat(64)).is_ok());
    assert!(validate_sha256_hex(&"A".repeat(64)).is_err());
    assert!(validate_sha256_hex("not-hex").is_err());

    let valid_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let base_snap = |id: &str, game_id: &str, tree_hash: &str, files: serde_json::Value| {
        serde_json::json!({
            "id": id,
            "game_id": game_id,
            "game_name": "Legit Game",
            "source_kind": "custom",
            "source_root": "C:\\Saves\\Legit",
            "created_unix": 1_700_000_000u64,
            "created_utc": "2023-11-14T22:13:20Z",
            "device": "EVIL",
            "note": null,
            "pinned": false,
            "parent_snapshot_id": null,
            "file_count": 0,
            "total_bytes": 0,
            "stored_blob_bytes": 0,
            "files": files,
            "tree_hash": tree_hash
        })
    };

    // 1. Traversal in JSON `game_id` (`../../../escaped_game`) must abort before touching local vault
    let tmp = tempdir().unwrap();
    let local_root = tmp.path().join("sandbox/local_vault");
    let local = Vault::open(&local_root).unwrap();
    let remote = Vault::open(tmp.path().join("tampered_remote")).unwrap();
    let remote_snap_dir = remote.snapshots_dir().join("legit-game");
    fs::create_dir_all(&remote_snap_dir).unwrap();
    fs::write(
        remote_snap_dir.join("pwned.json"),
        base_snap(
            "pwned",
            "../../../escaped_game",
            valid_sha,
            serde_json::json!([]),
        )
        .to_string(),
    )
    .unwrap();

    let r1 = sync_vaults(&local, &remote).unwrap();
    assert_eq!(r1.skipped_games.len(), 1);
    assert_eq!(r1.skipped_games[0].game_id, "legit-game");
    assert_eq!(r1.pulled_snapshots, 0);
    assert!(!tmp.path().join("escaped_game/pwned.json").exists());
    assert!(!local.snapshots_dir().join("legit-game").exists());

    // 2. Traversal in JSON `id` or filename mismatch must be skipped & reported
    fs::write(
        remote_snap_dir.join("pwned.json"),
        base_snap(
            "../../pwned",
            "legit-game",
            valid_sha,
            serde_json::json!([]),
        )
        .to_string(),
    )
    .unwrap();
    let r2 = sync_vaults(&local, &remote).unwrap();
    assert_eq!(r2.skipped_games.len(), 1);
    assert_eq!(r2.skipped_games[0].game_id, "legit-game");
    assert_eq!(r2.pulled_snapshots, 0);

    // 3. Invalid file entry `sha256` or `rel_path` must be skipped & reported
    fs::write(
        remote_snap_dir.join("pwned.json"),
        base_snap(
            "pwned",
            "legit-game",
            valid_sha,
            serde_json::json!([{
                "rel_path": "../../outside.sav",
                "size": 10,
                "sha256": valid_sha,
                "mtime_unix": null
            }]),
        )
        .to_string(),
    )
    .unwrap();
    let r3 = sync_vaults(&local, &remote).unwrap();
    assert_eq!(r3.skipped_games.len(), 1);
    assert_eq!(r3.skipped_games[0].game_id, "legit-game");
    assert_eq!(r3.pulled_snapshots, 0);

    fs::write(
        remote_snap_dir.join("pwned.json"),
        base_snap(
            "pwned",
            "legit-game",
            valid_sha,
            serde_json::json!([{
                "rel_path": "slot0.sav",
                "size": 10,
                "sha256": "../../badhash",
                "mtime_unix": null
            }]),
        )
        .to_string(),
    )
    .unwrap();
    let r4 = sync_vaults(&local, &remote).unwrap();
    assert_eq!(r4.skipped_games.len(), 1);
    assert_eq!(r4.skipped_games[0].game_id, "legit-game");
    assert_eq!(r4.pulled_snapshots, 0);

    // 4. Invalid blob filename in remote `blobs/` must be rejected before copying
    fs::remove_dir_all(remote.snapshots_dir()).unwrap();
    fs::create_dir_all(remote.snapshots_dir()).unwrap();
    let bad_blob_dir = remote.blobs_dir().join("aa");
    fs::create_dir_all(&bad_blob_dir).unwrap();
    fs::write(bad_blob_dir.join("not-a-sha256.zst"), b"bad").unwrap();
    assert!(sync_vaults(&local, &remote).is_err());

    // 5. Direct vault methods also reject traversal IDs and non-SHA hashes
    assert!(local.load_snapshot("../evil", "snap").is_err());
    assert!(local.try_blob_path("../evil").is_err());
    assert!(create_snapshot(&local, "../evil", "Evil", "custom", tmp.path(), None, true).is_err());
}

/// Phase 1, Bug 3: Pruning old unpinned snapshots via `Vault::clean` must record
/// deletion tombstones so subsequent `sync_vaults` calls do NOT resurrect deleted snapshots
/// from peer vaults (and propagate deletions to unpinned peer copies while sparing pinned ones).
#[test]
fn clean_tombstones_prevent_sync_resurrection() {
    let tmp = tempdir().unwrap();
    let save_dir = tmp.path().join("save_dir");
    fs::create_dir_all(&save_dir).unwrap();

    let vault_a = Vault::open(tmp.path().join("vault_a")).unwrap();
    let vault_b = Vault::open(tmp.path().join("vault_b")).unwrap();

    // Create 3 distinct snapshots on vault_a
    fs::write(save_dir.join("slot.sav"), b"v1").unwrap();
    let (s1, _) = create_snapshot(&vault_a, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));

    fs::write(save_dir.join("slot.sav"), b"v2").unwrap();
    let (s2, _) = create_snapshot(&vault_a, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));

    fs::write(save_dir.join("slot.sav"), b"v3").unwrap();
    let (s3, _) = create_snapshot(&vault_a, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();

    // Initial sync: vault_b receives S1, S2, S3
    let r1 = sync_vaults(&vault_a, &vault_b).unwrap();
    assert_eq!(r1.pushed_snapshots, 3);
    assert_eq!(vault_b.list_snapshots("rpg").unwrap().len(), 3);

    // Case A: Prune S1 and S2 on vault_a -> after sync, vault_a keeps only S3 and vault_b drops unpinned S1/S2
    vault_a.clean(1).unwrap();
    assert_eq!(vault_a.list_snapshots("rpg").unwrap().len(), 1);
    assert_eq!(vault_a.list_snapshots("rpg").unwrap()[0].id, s3.id);

    let r2 = sync_vaults(&vault_a, &vault_b).unwrap();
    assert_eq!(r2.pulled_snapshots, 0);
    let a_after: Vec<String> = vault_a
        .list_snapshots("rpg")
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    let b_after: Vec<String> = vault_b
        .list_snapshots("rpg")
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(a_after, vec![s3.id.clone()]);
    assert_eq!(b_after, vec![s3.id.clone()]);
    assert!(!vault_b.blob_index().contains_key(&s1.files[0].sha256));
    assert!(!vault_b.blob_index().contains_key(&s2.files[0].sha256));
    assert!(vault_a.verify().unwrap().ok);
    assert!(vault_b.verify().unwrap().ok);

    // Case B: Peer pins S3, primary creates S4 & cleans down to 1 -> peer keeps pinned S3 safely
    vault_b.toggle_pin("rpg", &s3.id, true).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    fs::write(save_dir.join("slot.sav"), b"v4").unwrap();
    let (s4, _) = create_snapshot(&vault_a, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();
    vault_a.clean(1).unwrap();
    assert_eq!(
        vault_a
            .list_snapshots("rpg")
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![s4.id.clone()]
    );

    let _r3 = sync_vaults(&vault_a, &vault_b).unwrap();
    let b_pinned_preserved: Vec<String> = vault_b
        .list_snapshots("rpg")
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(b_pinned_preserved.contains(&s3.id));
    assert!(b_pinned_preserved.contains(&s4.id));
    assert_eq!(
        vault_a
            .list_snapshots("rpg")
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect::<Vec<_>>(),
        vec![s4.id]
    );
    assert!(vault_a.verify().unwrap().ok);
    assert!(vault_b.verify().unwrap().ok);

    // Case C: Tampered tombstone ID fails before mutating local vault
    let tomb_dir = vault_b.root().join("tombstones");
    fs::create_dir_all(&tomb_dir).unwrap();
    fs::write(
        tomb_dir.join("rpg.json"),
        serde_json::json!([{
            "game_id": "../evil",
            "snapshot_id": "bad",
            "deleted_unix": 1_700_000_000u64,
            "device": "EVIL"
        }])
        .to_string(),
    )
    .unwrap();
    assert!(sync_vaults(&vault_a, &vault_b).is_err());
}

/// Phase 1, Bug 4: Empty (0-byte) or malformed snapshot JSON files in `snapshots/<game_id>/`
/// must NEVER lock up `list_snapshots`, `clean`, `create_snapshot`, or `verify`:
/// they must be quarantined into `quarantine/<game_id>/` and surfaced cleanly.
/// Meanwhile, valid JSON containing tampered traversal IDs must still be rejected as `Err`.
#[test]
fn corrupt_and_empty_snapshots_are_quarantined() {
    let tmp = tempdir().unwrap();
    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let save_dir = tmp.path().join("save_dir");
    fs::create_dir_all(&save_dir).unwrap();

    fs::write(save_dir.join("slot.sav"), b"healthy-1").unwrap();
    let (s1, _) = create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));

    fs::write(save_dir.join("slot.sav"), b"healthy-2").unwrap();
    let (s2, _) = create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();

    // Inject an empty 0-byte JSON manifest AND a truncated/malformed JSON manifest
    let snap_dir = vault.game_snapshots_dir("rpg");
    fs::write(snap_dir.join("1700000000-empty000.json"), b"").unwrap();
    fs::write(
        snap_dir.join("1700000001-corrupt1.json"),
        b"{\"id\":\"truncated",
    )
    .unwrap();

    // History, clean, verify, and new snapshots must all succeed cleanly
    let loaded = vault.list_snapshots("rpg").unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(loaded.iter().any(|s| s.id == s1.id));
    assert!(loaded.iter().any(|s| s.id == s2.id));

    // Quarantined manifests moved out of snapshots/ into quarantine/rpg/
    let q_dir = vault.root().join("quarantine/rpg");
    assert!(q_dir.join("1700000000-empty000.json").exists());
    assert!(q_dir.join("1700000001-corrupt1.json").exists());
    assert!(!snap_dir.join("1700000000-empty000.json").exists());
    assert!(!snap_dir.join("1700000001-corrupt1.json").exists());

    // Clean and verify must continue working and surface quarantined warnings
    let clean_rep = vault.clean(1).unwrap();
    assert_eq!(clean_rep.snapshots_pruned, 1);

    let vrep = vault.verify().unwrap();
    assert!(vrep.ok);
    assert_eq!(vrep.snapshots_checked, 1);
    assert_eq!(vrep.quarantined_manifests.len(), 2);
    assert!(
        vrep.quarantined_manifests
            .iter()
            .any(|p| p.contains("rpg/1700000000-empty000.json"))
    );
    assert!(
        vrep.quarantined_manifests
            .iter()
            .any(|p| p.contains("rpg/1700000001-corrupt1.json"))
    );

    // Valid JSON with path-traversal identity MUST still error (Bug 2 security invariant)
    fs::write(
        snap_dir.join("evil.json"),
        serde_json::json!({
            "id": "evil",
            "game_id": "../escape",
            "game_name": "Evil",
            "source_kind": "custom",
            "source_root": "C:\\Saves\\Evil",
            "created_unix": 1_700_000_002u64,
            "created_utc": "2023-11-14T22:13:22Z",
            "device": "EVIL",
            "note": null,
            "pinned": false,
            "parent_snapshot_id": null,
            "file_count": 0,
            "total_bytes": 0,
            "stored_blob_bytes": 0,
            "files": [],
            "tree_hash": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        })
        .to_string(),
    )
    .unwrap();
    assert!(vault.list_snapshots("rpg").is_err());
}

/// Phase 1, Bug 5: Non-cyclic symlinks / Windows NTFS junctions inside save folders must
/// be discovered, sized, snapshotted, and rescued cleanly, while cycles and broken links
/// must never panic or loop infinitely.
#[test]
fn symlinks_and_junctions_followed_without_cycles() {
    use slotone_core::discovery::{list_save_files, quick_dir_stats};
    use slotone_core::{DiscoveredSave, export_rescue_pack};

    let tmp = tempdir().unwrap();
    let external_target = tmp.path().join("external_dlc_saves");
    fs::create_dir_all(&external_target).unwrap();
    fs::write(external_target.join("dlc_slot.sav"), b"dlc-progress-bytes").unwrap();

    let save_dir = tmp.path().join("game_saves");
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(save_dir.join("main.sav"), b"main-progress").unwrap();

    let linked_sub = save_dir.join("dlc_link");
    let cycle_link = external_target.join("loop_back");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        symlink(&external_target, &linked_sub).unwrap();
        symlink(&save_dir, &cycle_link).unwrap();
        // Broken dangling symlink should be skipped gracefully without aborting snapshot
        symlink(
            tmp.path().join("nonexistent.sav"),
            save_dir.join("broken.sav"),
        )
        .unwrap();
    }

    #[cfg(windows)]
    {
        let create_junction = |link: &std::path::Path, target: &std::path::Path| {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .status()
                .expect("spawn cmd mklink /J");
            assert!(status.success(), "mklink /J failed for {}", link.display());
        };
        create_junction(&linked_sub, &external_target);
        create_junction(&cycle_link, &save_dir);
    }

    // 1. Discovery stats & file listing must follow the non-cyclic link without looping
    let (count, bytes, _mtime) = quick_dir_stats(&save_dir);
    assert_eq!(count, 2, "expected main.sav + dlc_link/dlc_slot.sav");
    assert_eq!(
        bytes,
        (b"main-progress".len() + b"dlc-progress-bytes".len()) as u64
    );
    let listed = list_save_files(&save_dir, 20);
    assert_eq!(listed.len(), 2);

    // 2. Snapshot + restore must preserve both main.sav and dlc_link/dlc_slot.sav
    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let (snap, created) = create_snapshot(
        &vault,
        "linked-rpg",
        "Linked RPG",
        "custom",
        &save_dir,
        None,
        true,
    )
    .unwrap();
    assert!(created);
    assert_eq!(snap.file_count, 2);
    assert!(snap.files.iter().any(|f| f.rel_path == "main.sav"));
    assert!(
        snap.files
            .iter()
            .any(|f| f.rel_path == "dlc_link/dlc_slot.sav")
    );

    let restored = tmp.path().join("restored_saves");
    restore_snapshot(&vault, "linked-rpg", &snap.id, Some(&restored), false).unwrap();
    assert_eq!(
        fs::read(restored.join("main.sav")).unwrap(),
        b"main-progress"
    );
    assert_eq!(
        fs::read(restored.join("dlc_link/dlc_slot.sav")).unwrap(),
        b"dlc-progress-bytes"
    );

    // 3. Rescue pack export also handles linked saves cleanly without infinite recursion
    let ds = DiscoveredSave {
        game_id: "linked-rpg".into(),
        game_name: "Linked RPG".into(),
        source_kind: "custom".into(),
        source_app: "Custom".into(),
        external_id: None,
        path: save_dir.clone(),
        exists: true,
        file_count: count,
        total_bytes: bytes,
        last_modified_unix: None,
        playtime: None,
        cover_url: None,
        cover_local_path: None,
        note: None,
    };
    let rescue_zip = tmp.path().join("rescue.zip");
    let r_rep = export_rescue_pack(&[ds], &rescue_zip, None, None, |_, _, _| {}).unwrap();
    assert_eq!(r_rep.files_packed, 2);
}

/// Phase 1 Risks: `put_file` must be single-pass (TOCTOU-safe against concurrent writes),
/// use unique temp files + Vault lock to prevent multi-thread temp collisions, and fsync cleanly.
#[test]
fn put_file_concurrent_threads_and_toctou_safety() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::thread;

    let tmp = tempdir().unwrap();
    let vault = Arc::new(Vault::open(tmp.path().join("vault")).unwrap());

    // 1. Concurrent writers hashing/compressing the SAME uncached payload simultaneously
    let shared_src = tmp.path().join("shared_payload.bin");
    let big: Vec<u8> = (0..512 * 1024).map(|i| (i % 251) as u8).collect();
    fs::write(&shared_src, &big).unwrap();

    let mut handles = Vec::new();
    for t in 0..6 {
        let v = Arc::clone(&vault);
        let p = shared_src.clone();
        handles.push(thread::spawn(move || {
            v.put_file(&p)
                .unwrap_or_else(|e| panic!("thread {t} put_file failed: {e}"))
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let first_sha = &results[0].0;
    for r in &results {
        assert_eq!(&r.0, first_sha);
    }

    // 2. Concurrent active-game mutation during `put_file` must NEVER store a mismatched hash blob
    let live_file = tmp.path().join("live_save.bin");
    fs::write(&live_file, vec![0x11u8; 1024 * 1024]).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let writer_path = live_file.clone();
    let stop_flag = Arc::clone(&stop);
    let writer = thread::spawn(move || {
        let mut byte = 0x22u8;
        while !stop_flag.load(Ordering::Relaxed) {
            byte = byte.wrapping_add(1);
            let _ = fs::write(&writer_path, vec![byte; 1024 * 1024]);
        }
    });

    for idx in 0..12 {
        // Any completed snapshot/put_file must refer strictly to a valid hash-verified blob
        if let Ok((sha, _, _)) = vault.put_file(&live_file) {
            let verify_out = tmp.path().join(format!("verified_{idx}.bin"));
            vault.read_blob_to_file(&sha, &verify_out).unwrap();
        }
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();

    // Every blob stored in vault must verify cleanly (no TOCTOU corrupt hash mismatches)
    let mut dummy_snap_files = Vec::new();
    for (sha, _) in vault.blob_index() {
        let p = vault.try_blob_path(&sha).unwrap();
        assert!(p.exists());
        let check_out = tmp.path().join(format!("check_{sha}.bin"));
        vault.read_blob_to_file(&sha, &check_out).unwrap();
        dummy_snap_files.push((sha, fs::metadata(&check_out).unwrap().len()));
    }
    assert!(!dummy_snap_files.is_empty());

    // 3. Opposite-direction concurrent `sync_vaults(a, b)` & `sync_vaults(b, a)` must never deadlock
    let vault_a = Arc::new(Vault::open(tmp.path().join("sync_a")).unwrap());
    let vault_b = Arc::new(Vault::open(tmp.path().join("sync_b")).unwrap());
    let dir_a = tmp.path().join("save_a");
    let dir_b = tmp.path().join("save_b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    fs::write(dir_a.join("a.sav"), b"from-a").unwrap();
    fs::write(dir_b.join("b.sav"), b"from-b").unwrap();
    create_snapshot(&vault_a, "game-a", "Game A", "custom", &dir_a, None, true).unwrap();
    create_snapshot(&vault_b, "game-b", "Game B", "custom", &dir_b, None, true).unwrap();

    let a1 = Arc::clone(&vault_a);
    let b1 = Arc::clone(&vault_b);
    let a2 = Arc::clone(&vault_a);
    let b2 = Arc::clone(&vault_b);
    let t1 = thread::spawn(move || sync_vaults(&a1, &b1).unwrap());
    let t2 = thread::spawn(move || sync_vaults(&b2, &a2).unwrap());
    t1.join().unwrap();
    t2.join().unwrap();
    assert!(vault_a.verify().unwrap().ok);
    assert!(vault_b.verify().unwrap().ok);
}

/// Phase 1 Risk: Mid-restore blob corruption/missing failure must leave existing saves
/// 100% untouched (staged atomic folder swap), and a healthy restore must remove stale files.
#[test]
fn restore_is_atomic_on_blob_failure_and_removes_stale_files() {
    let tmp = tempdir().unwrap();
    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let save_dir = tmp.path().join("game_saves");
    fs::create_dir_all(save_dir.join("sub")).unwrap();

    fs::write(save_dir.join("slot0.sav"), b"v1-slot0-healthy").unwrap();
    fs::write(save_dir.join("sub/slot1.sav"), b"v1-slot1-healthy").unwrap();
    let (s1, _) = create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();

    // Advance saves on disk + create a stale post-snapshot file
    fs::write(save_dir.join("slot0.sav"), b"current-progress-v2").unwrap();
    fs::write(save_dir.join("sub/slot1.sav"), b"current-sub-v2").unwrap();
    fs::write(save_dir.join("stale_post_s1.sav"), b"stale-extra-file").unwrap();

    // Corrupt/delete one of s1's blobs (leave the other intact) -> restore must fail atomically
    let victim_sha = s1
        .files
        .iter()
        .find(|f| f.rel_path == "sub/slot1.sav")
        .unwrap()
        .sha256
        .clone();
    let survivor_sha = s1
        .files
        .iter()
        .find(|f| f.rel_path == "slot0.sav")
        .unwrap()
        .sha256
        .clone();
    let victim_blob = vault.try_blob_path(&victim_sha).unwrap();
    let backup_blob_bytes = fs::read(&victim_blob).unwrap();
    fs::write(&victim_blob, b"corrupted-zstd-payload").unwrap();

    let err = restore_snapshot(&vault, "rpg", &s1.id, Some(&save_dir), false);
    assert!(err.is_err(), "expected corrupt blob restore failure");
    // Original live files MUST remain 100% untouched (no half-restored state!)
    assert_eq!(
        fs::read(save_dir.join("slot0.sav")).unwrap(),
        b"current-progress-v2"
    );
    assert_eq!(
        fs::read(save_dir.join("sub/slot1.sav")).unwrap(),
        b"current-sub-v2"
    );
    assert!(save_dir.join("stale_post_s1.sav").exists());

    // Repair blob and run restore cleanly -> exact S1 state, stale file removed, no leftover staging dirs
    assert!(vault.try_blob_path(&survivor_sha).unwrap().exists());
    fs::write(&victim_blob, backup_blob_bytes).unwrap();
    let rep = restore_snapshot(&vault, "rpg", &s1.id, Some(&save_dir), false).unwrap();
    assert_eq!(rep.restored_files, 2);
    assert_eq!(
        fs::read(save_dir.join("slot0.sav")).unwrap(),
        b"v1-slot0-healthy"
    );
    assert_eq!(
        fs::read(save_dir.join("sub/slot1.sav")).unwrap(),
        b"v1-slot1-healthy"
    );
    assert!(
        !save_dir.join("stale_post_s1.sav").exists(),
        "stale post-snapshot file should be cleaned on full restore"
    );
    // Ensure zero leftover staging/rollback directories around save_dir
    for entry in fs::read_dir(tmp.path()).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains("slotone.restore."), "leftover dir: {name}");
    }
}

/// Phase 1 Risk: Restoring synced snapshots from another PC (both with `portable_root`
/// and legacy snapshots lacking `portable_root`) remaps user profile paths cleanly onto the
/// current machine without needing a manual override path.
#[test]
fn cross_pc_restore_remaps_source_root_paths() {
    use slotone_core::{resolve_cross_pc_source_root, restore_snapshot_with_vars};
    use std::collections::HashMap;

    let tmp = tempdir().unwrap();
    let bob_home = tmp.path().join("Users/Bob");
    let bob_docs = bob_home.join("Documents");
    let bob_appdata = bob_home.join("AppData/Roaming");
    let bob_xdg_data = bob_home.join(".local/share");
    let mut bob_vars: HashMap<String, String> = HashMap::new();
    bob_vars.insert("home".into(), bob_home.display().to_string());
    bob_vars.insert("winDocuments".into(), bob_docs.display().to_string());
    bob_vars.insert("winAppData".into(), bob_appdata.display().to_string());
    bob_vars.insert("xdgData".into(), bob_xdg_data.display().to_string());

    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let src_dir = tmp.path().join("alice_src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("progress.sav"), b"alice-save-data").unwrap();

    // Put blob and write a snapshot mimicking PC-A ("Alice") with `{winDocuments}/MyRPG`
    let (sha, size, blob_bytes) = vault.put_file(&src_dir.join("progress.sav")).unwrap();
    let file_entry = slotone_core::FileEntry {
        rel_path: "progress.sav".into(),
        size,
        sha256: sha.clone(),
        mtime_unix: None,
    };
    let tree_hash = slotone_core::store::compute_tree_hash(std::slice::from_ref(&file_entry));
    let alice_snap = slotone_core::SnapshotMeta {
        id: "1700000100-aaaaaaaa".into(),
        game_id: "alice-rpg".into(),
        game_name: "Alice RPG".into(),
        source_kind: "custom".into(),
        source_root: "C:\\Users\\Alice\\Documents\\MyRPG".into(),
        created_unix: 1_700_000_100,
        created_utc: "2023-11-14T22:15:00Z".into(),
        device: "ALICE-PC".into(),
        note: None,
        pinned: false,
        parent_snapshot_id: None,
        file_count: 1,
        total_bytes: size,
        stored_blob_bytes: blob_bytes,
        files: vec![file_entry.clone()],
        tree_hash: tree_hash.clone(),
        health_warning: None,
        portable_root: Some("{winDocuments}/MyRPG".into()),
        branch: None,
        pinned_updated_unix: 0,
        note_updated_unix: 0,
    };
    vault.write_snapshot(&alice_snap).unwrap();

    let rep = restore_snapshot_with_vars(
        &vault,
        "alice-rpg",
        "1700000100-aaaaaaaa",
        None,
        false,
        &bob_vars,
    )
    .unwrap();
    let expected_dest = bob_docs.join("MyRPG");
    assert_eq!(
        std::path::Path::new(&rep.target_root),
        expected_dest.as_path()
    );
    assert_eq!(
        fs::read(expected_dest.join("progress.sav")).unwrap(),
        b"alice-save-data"
    );

    // Legacy v1 snapshot WITHOUT `portable_root` still remaps Windows & Unix profile paths!
    let mut legacy_win = alice_snap.clone();
    legacy_win.portable_root = None;
    legacy_win.source_root = "C:\\Users\\Alice\\AppData\\Roaming\\Balatro\\1".into();
    assert_eq!(
        resolve_cross_pc_source_root(&legacy_win, &bob_vars),
        bob_appdata.join("Balatro").join("1")
    );

    let mut legacy_linux = alice_snap;
    legacy_linux.portable_root = None;
    legacy_linux.source_root = "/home/alice/.local/share/StardewValley/Saves".into();
    assert_eq!(
        resolve_cross_pc_source_root(&legacy_linux, &bob_vars),
        bob_xdg_data.join("StardewValley").join("Saves")
    );
}

/// Phase 1 Risks: Syncing must decompress and SHA-256 verify copied blobs before
/// accepting them (rejecting corrupt source blobs cleanly), and pin/note edits on existing
/// snapshots must propagate across `sync_vaults`.
#[test]
fn sync_verifies_copied_blobs_and_propagates_pins_and_notes() {
    let tmp = tempdir().unwrap();
    let save_dir = tmp.path().join("save_dir");
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(save_dir.join("slot0.sav"), b"authentic-save-payload").unwrap();

    let vault_a = Vault::open(tmp.path().join("vault_a")).unwrap();
    let vault_b = Vault::open(tmp.path().join("vault_b")).unwrap();
    let (s1, _) = create_snapshot(&vault_a, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();
    let sha = s1.files[0].sha256.clone();

    // 1. Corrupt blob on source vault -> sync MUST reject it and leave dest untouched
    let a_blob = vault_a.try_blob_path(&sha).unwrap();
    let valid_blob_bytes = fs::read(&a_blob).unwrap();
    fs::write(&a_blob, b"corrupted-sync-blob").unwrap();

    assert!(
        sync_vaults(&vault_a, &vault_b).is_err(),
        "sync must fail when a transferred blob fails SHA-256/Zstd verification"
    );
    assert!(
        !vault_b.try_blob_path(&sha).unwrap().exists(),
        "corrupt blob must never land in destination vault"
    );
    assert!(vault_b.list_snapshots("rpg").unwrap().is_empty());

    // 2. Restore authentic blob -> sync succeeds cleanly
    fs::write(&a_blob, valid_blob_bytes).unwrap();
    sync_vaults(&vault_a, &vault_b).unwrap();
    assert!(vault_b.verify().unwrap().ok);

    // 3. Pin & note edit on vault_a must propagate to vault_b for an already-synced snapshot
    vault_a.toggle_pin("rpg", &s1.id, true).unwrap();
    vault_a
        .set_note("rpg", &s1.id, Some("Before final boss".into()))
        .unwrap();
    sync_vaults(&vault_a, &vault_b).unwrap();

    let b_snap = vault_b.load_snapshot("rpg", &s1.id).unwrap();
    assert!(b_snap.pinned, "pin update must propagate across sync");
    assert_eq!(b_snap.note.as_deref(), Some("Before final boss"));

    // 4. Subsequent unpin & note update on vault_b must propagate back to vault_a
    vault_b.toggle_pin("rpg", &s1.id, false).unwrap();
    vault_b
        .set_note("rpg", &s1.id, Some("Cleared postgame".into()))
        .unwrap();
    sync_vaults(&vault_a, &vault_b).unwrap();

    let a_snap = vault_a.load_snapshot("rpg", &s1.id).unwrap();
    assert!(
        !a_snap.pinned,
        "unpin update must propagate back across sync"
    );
    assert_eq!(a_snap.note.as_deref(), Some("Cleared postgame"));

    // 5. Cancellable verify & sync abort cleanly when signalled without mutating vaults
    use std::sync::atomic::AtomicBool;
    let cancel = AtomicBool::new(true);
    assert!(matches!(
        vault_a.verify_cancellable(&cancel),
        Err(slotone_core::SlotOneError::Cancelled)
    ));
    let vault_c = Vault::open(tmp.path().join("vault_c")).unwrap();
    assert!(matches!(
        slotone_core::sync_vaults_cancellable(&vault_a, &vault_c, &cancel),
        Err(slotone_core::SlotOneError::Cancelled)
    ));
    assert!(vault_c.list_snapshots("rpg").unwrap().is_empty());
}

/// Phase 1 Item 2: `Vault::latest_healthy_snapshot` must skip newer empty or flagged snapshots
/// and return `None` when no healthy backup exists.
#[test]
fn latest_healthy_snapshot_skips_flagged_and_empty_snapshots() {
    let tmp = tempdir().unwrap();
    let save_dir = tmp.path().join("save_dir");
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(save_dir.join("slot0.sav"), vec![b'A'; 4096]).unwrap();

    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let (healthy, _) =
        create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, false).unwrap();
    assert!(healthy.is_healthy());

    // Newer shrunken (flagged) snapshot
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(save_dir.join("slot0.sav"), b"tiny").unwrap();
    let (flagged, _) =
        create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();
    assert!(!flagged.is_healthy());

    let picked = vault
        .latest_healthy_snapshot("rpg")
        .unwrap()
        .expect("should fall back to older healthy snapshot");
    assert_eq!(picked.id, healthy.id);

    // Game with only an empty snapshot has no healthy backup
    let empty_dir = tmp.path().join("empty_dir");
    fs::create_dir_all(&empty_dir).unwrap();
    create_snapshot(
        &vault,
        "empty_rpg",
        "Empty RPG",
        "custom",
        &empty_dir,
        None,
        true,
    )
    .unwrap();
    assert!(
        vault
            .latest_healthy_snapshot("empty_rpg")
            .unwrap()
            .is_none()
    );
}

/// Phase 1 Item 3: On Windows, restoring while a game holds an exclusive/non-shared lock on a save
/// file or folder must fail safely, leave live saves untouched, and say "Close the game first".
#[cfg(windows)]
#[test]
fn restore_says_close_game_first_when_save_file_is_locked_on_windows() {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = tempdir().unwrap();
    let save_dir = tmp.path().join("game_saves");
    fs::create_dir_all(&save_dir).unwrap();
    let save_file = save_dir.join("slot0.sav");
    fs::write(&save_file, b"clean-v1-save").unwrap();

    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let (s1, _) = create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, false).unwrap();

    fs::write(&save_file, b"in-progress-v2").unwrap();

    // Simulate a running Windows game holding a handle without FILE_SHARE_DELETE (share_mode = 0)
    let locked_handle = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&save_file)
        .unwrap();

    let err = restore_snapshot(&vault, "rpg", &s1.id, None, false)
        .expect_err("restore must fail while a game holds a locked save file");
    let msg = err.to_string();
    assert!(
        matches!(err, slotone_core::SlotOneError::SaveInUse { .. }),
        "expected SaveInUse error, got: {msg}"
    );
    assert!(
        msg.contains("Close the game first"),
        "error message must instruct player to close the game first, got: {msg}"
    );
    // Live save must remain untouched
    drop(locked_handle);
    assert_eq!(fs::read(&save_file).unwrap(), b"in-progress-v2");

    // Once the game closes and releases the lock, restore succeeds cleanly
    let rep = restore_snapshot(&vault, "rpg", &s1.id, None, false).unwrap();
    assert_eq!(rep.restored_files, 1);
    assert_eq!(fs::read(&save_file).unwrap(), b"clean-v1-save");

    // Single-file save locked on Windows must also report "Close the game first"
    let single_file = tmp.path().join("single.sav");
    fs::write(&single_file, b"single-v1").unwrap();
    let (s_single, _) = create_snapshot(
        &vault,
        "single",
        "Single",
        "custom",
        &single_file,
        None,
        false,
    )
    .unwrap();
    fs::write(&single_file, b"single-v2").unwrap();

    let single_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(&single_file)
        .unwrap();
    let single_err = restore_snapshot(&vault, "single", &s_single.id, None, false)
        .expect_err("single-file restore must fail while file is locked");
    let single_msg = single_err.to_string();
    assert!(
        matches!(single_err, slotone_core::SlotOneError::SaveInUse { .. })
            && single_msg.contains("Close the game first"),
        "expected SaveInUse with 'Close the game first', got: {single_msg}"
    );
    drop(single_lock);
}

/// Phase 1 Item 4: On Windows, a save folder that is an NTFS junction (`mklink /J`) must
/// remain a junction pointing to its real target after `restore_snapshot` swaps folders.
#[cfg(windows)]
#[test]
fn junction_save_folder_survives_restore() {
    let tmp = tempdir().unwrap();
    let real_target = tmp.path().join("real_save_target");
    let save_junction = tmp.path().join("save_junction");
    fs::create_dir_all(&real_target).unwrap();
    fs::write(real_target.join("slot0.sav"), b"junction-v1").unwrap();

    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&save_junction)
        .arg(&real_target)
        .status()
        .expect("spawn cmd mklink /J");
    assert!(status.success(), "mklink /J failed");

    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let (s1, _) = create_snapshot(
        &vault,
        "junc",
        "Junction Game",
        "custom",
        &save_junction,
        None,
        false,
    )
    .unwrap();

    fs::write(real_target.join("slot0.sav"), b"junction-v2").unwrap();
    fs::write(real_target.join("stale.sav"), b"stale").unwrap();

    let rep = restore_snapshot(&vault, "junc", &s1.id, Some(&save_junction), false).unwrap();
    assert_eq!(rep.restored_files, 1);

    let meta = fs::symlink_metadata(&save_junction).unwrap();
    assert!(
        meta.file_type().is_symlink(),
        "save_junction must remain a symlink/junction reparse point after restore"
    );
    assert_eq!(
        fs::canonicalize(&save_junction).unwrap(),
        fs::canonicalize(&real_target).unwrap(),
        "save_junction must still resolve to real_target after restore"
    );
    assert_eq!(
        fs::read(real_target.join("slot0.sav")).unwrap(),
        b"junction-v1"
    );
    assert!(!real_target.join("stale.sav").exists());
}

/// Phase 1 Item 5: A tampered manifest for one game must skip and report that game
/// instead of aborting `sync_vaults` for all other healthy games.
#[test]
fn sync_skips_tampered_game_and_continues_healthy_games() {
    let tmp = tempdir().unwrap();
    let local = Vault::open(tmp.path().join("local_vault")).unwrap();
    let remote = Vault::open(tmp.path().join("remote_vault")).unwrap();

    // Healthy remote game to pull
    let remote_save = tmp.path().join("remote_save");
    fs::create_dir_all(&remote_save).unwrap();
    fs::write(remote_save.join("slot0.sav"), b"remote-healthy-save").unwrap();
    create_snapshot(
        &remote,
        "healthy-remote",
        "Healthy Remote",
        "custom",
        &remote_save,
        None,
        false,
    )
    .unwrap();

    // Healthy local game to push
    let local_save = tmp.path().join("local_save");
    fs::create_dir_all(&local_save).unwrap();
    fs::write(local_save.join("slot0.sav"), b"local-healthy-save").unwrap();
    create_snapshot(
        &local,
        "healthy-local",
        "Healthy Local",
        "custom",
        &local_save,
        None,
        false,
    )
    .unwrap();

    // Tampered manifest in a third game on remote
    let bad_dir = remote.snapshots_dir().join("bad-game");
    fs::create_dir_all(&bad_dir).unwrap();
    let valid_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    fs::write(
        bad_dir.join("pwned.json"),
        serde_json::json!({
            "id": "pwned",
            "game_id": "../../../escaped_game",
            "game_name": "Bad Game",
            "source_kind": "custom",
            "source_root": "C:\\Saves\\Bad",
            "created_unix": 1_700_000_000u64,
            "created_utc": "2023-11-14T22:13:20Z",
            "device": "EVIL",
            "note": null,
            "pinned": false,
            "parent_snapshot_id": null,
            "file_count": 0,
            "total_bytes": 0,
            "stored_blob_bytes": 0,
            "files": [],
            "tree_hash": valid_sha
        })
        .to_string(),
    )
    .unwrap();

    let rep = sync_vaults(&local, &remote).unwrap();
    assert_eq!(rep.skipped_games.len(), 1);
    assert_eq!(rep.skipped_games[0].game_id, "bad-game");
    assert!(!rep.skipped_games[0].reason.is_empty());

    // Both healthy games still synced!
    assert_eq!(local.list_snapshots("healthy-remote").unwrap().len(), 1);
    assert_eq!(remote.list_snapshots("healthy-local").unwrap().len(), 1);

    // Tampered game was never written to local or outside the sandbox
    assert!(!local.snapshots_dir().join("bad-game").exists());
    assert!(!tmp.path().join("escaped_game/pwned.json").exists());
}

/// Phase 3 Item 3 + Gate: Windows OneDrive Documents redirection & unsafe root guard
/// (never accepting drive, home, or system directories).
#[test]
fn onedrive_documents_redirection_and_unsafe_root_guard() {
    use slotone_core::discovery::{
        is_unsafe_save_root, resolve_windows_documents_from, scan_all_with_vars,
    };
    use std::collections::HashMap;
    use std::path::Path;

    let tmp = tempdir().unwrap();
    let home = tmp.path().join("Users/Alice");
    let onedrive = home.join("OneDrive");
    let onedrive_docs = onedrive.join("Documents");
    let real_save = onedrive_docs.join("My Games/Hades");
    fs::create_dir_all(&real_save).unwrap();
    fs::write(real_save.join("Profile1.sav"), b"hades-save").unwrap();

    // 1. Registry User Shell Folders `Personal` pointing to %USERPROFILE%\OneDrive\Documents
    let resolved = resolve_windows_documents_from(
        &home,
        Some("%USERPROFILE%\\OneDrive\\Documents"),
        Some(onedrive.to_str().unwrap()),
    );
    assert_eq!(resolved, onedrive_docs);

    // 2. Fallback to %OneDrive%\Documents when default {home}\Documents is absent
    let resolved_fallback =
        resolve_windows_documents_from(&home, None, Some(onedrive.to_str().unwrap()));
    assert_eq!(resolved_fallback, onedrive_docs);

    // 3. Unsafe root guard rejects drive, home, AppData, Documents, Saved Games & system dirs
    let mut vars = HashMap::new();
    vars.insert("home".into(), home.display().to_string());
    vars.insert("winDocuments".into(), onedrive_docs.display().to_string());
    vars.insert(
        "winSavedGames".into(),
        home.join("Saved Games").display().to_string(),
    );
    vars.insert(
        "winAppData".into(),
        home.join("AppData/Roaming").display().to_string(),
    );
    vars.insert(
        "winLocalAppData".into(),
        home.join("AppData/Local").display().to_string(),
    );
    vars.insert(
        "winLocalLow".into(),
        home.join("AppData/LocalLow").display().to_string(),
    );
    vars.insert("winProgramData".into(), "C:\\ProgramData".into());

    assert!(is_unsafe_save_root(Path::new("C:\\"), &vars));
    assert!(is_unsafe_save_root(Path::new("/"), &vars));
    assert!(is_unsafe_save_root(&home, &vars));
    assert!(is_unsafe_save_root(&onedrive_docs, &vars));
    assert!(is_unsafe_save_root(&home.join("AppData"), &vars));
    assert!(is_unsafe_save_root(&home.join("AppData/LocalLow"), &vars));
    assert!(is_unsafe_save_root(Path::new("C:\\Windows"), &vars));
    assert!(is_unsafe_save_root(Path::new("C:\\Program Files"), &vars));
    assert!(!is_unsafe_save_root(&real_save, &vars));

    // 4. `scan_all_with_vars` discovers the OneDrive-redirected My Games\Hades save
    let custom = CustomGamesFile::default();
    let found = scan_all_with_vars(&custom, &[], None, false, &vars);
    assert!(
        found.iter().any(|g| g.game_name == "Hades"),
        "expected Hades inside OneDrive\\Documents\\My Games, got: {:?}",
        found.iter().map(|g| &g.game_name).collect::<Vec<_>>()
    );
}

/// Phase 3 Item 2: Discover GOG, EA, Battle.net, Xbox app (WGS), and Steam emulator
/// (Goldberg, GSE Saves, EMPRESS, CODEX, RUNE, OnlineFix, SKIDROW) save folders without
/// ever returning container roots as games.
#[test]
fn discovers_gog_ea_battlenet_xbox_and_steam_emu_saves() {
    use slotone_core::discovery::{discover_store_and_emu_saves, scan_all_with_vars};
    use std::collections::HashMap;

    let tmp = tempdir().unwrap();
    let home = tmp.path().join("Users/Alice");
    let appdata = home.join("AppData/Roaming");
    let local = home.join("AppData/Local");
    let locallow = home.join("AppData/LocalLow");
    let docs = home.join("Documents");
    let public = tmp.path().join("Users/Public");

    // 1. GOG Galaxy storage
    let gog_save = local.join("GOG.com/Galaxy/Storage/1207658924");
    fs::create_dir_all(&gog_save).unwrap();
    fs::write(gog_save.join("save0.dat"), b"gog-save").unwrap();

    // 2. EA Games
    let ea_save = docs.join("EA Games/Mass Effect Legendary Edition/Save");
    fs::create_dir_all(&ea_save).unwrap();
    fs::write(ea_save.join("Char1.pcsav"), b"ea-save").unwrap();

    // 3. Battle.net (StarCraft II)
    let bnet_save = docs.join("StarCraft II/Accounts/12345/Saves");
    fs::create_dir_all(&bnet_save).unwrap();
    fs::write(bnet_save.join("campaign.SC2Save"), b"bnet-save").unwrap();

    // 4. Xbox App (Microsoft Store WGS)
    let xbox_save = local.join("Packages/BethesdaSoftworks.Starfield_3275kfvn8vcwc/SystemAppData/wgs/0009000001_0000000000000000000000007BF7/slot1");
    fs::create_dir_all(&xbox_save).unwrap();
    fs::write(xbox_save.join("container.1"), b"xbox-save").unwrap();

    // 5. Steam Emulators (Goldberg, GSE Saves, EMPRESS, CODEX, RUNE, OnlineFix, SKIDROW)
    for p in [
        appdata.join("Goldberg SteamEmu Saves/1091500/remote"),
        appdata.join("GSE Saves/1245620/remote"),
        appdata.join("EMPRESS/1659040/remote"),
        public.join("Documents/Steam/CODEX/1174180/remote"),
        public.join("Documents/Steam/RUNE/2358720/remote"),
        public.join("Documents/OnlineFix/1966720/Saves"),
        docs.join("SKIDROW/292030/Saves"),
    ] {
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("save.bin"), b"emu-save").unwrap();
    }

    let mut vars = HashMap::new();
    vars.insert("home".into(), home.display().to_string());
    vars.insert("winAppData".into(), appdata.display().to_string());
    vars.insert("winLocalAppData".into(), local.display().to_string());
    vars.insert("winLocalLow".into(), locallow.display().to_string());
    vars.insert("winDocuments".into(), docs.display().to_string());
    vars.insert(
        "winSavedGames".into(),
        home.join("Saved Games").display().to_string(),
    );
    vars.insert("winPublic".into(), public.display().to_string());

    let items = discover_store_and_emu_saves(&vars);
    let kinds: Vec<&str> = items.iter().map(|i| i.source_kind.as_str()).collect();
    assert!(kinds.contains(&"gog"), "missing gog: {kinds:?}");
    assert!(kinds.contains(&"ea"), "missing ea: {kinds:?}");
    assert!(kinds.contains(&"battlenet"), "missing battlenet: {kinds:?}");
    assert!(kinds.contains(&"xbox"), "missing xbox: {kinds:?}");
    assert!(
        items
            .iter()
            .filter(|i| i.source_kind == "steam-emu")
            .count()
            >= 7,
        "expected all 7 steam-emu entries, got: {:?}",
        items
            .iter()
            .map(|i| (&i.source_kind, &i.game_name))
            .collect::<Vec<_>>()
    );

    // Xbox package name should be humanized cleanly
    assert!(
        items
            .iter()
            .any(|i| i.source_kind == "xbox" && i.game_name.contains("Starfield")),
        "expected humanized Starfield Xbox save, got: {:?}",
        items
            .iter()
            .filter(|i| i.source_kind == "xbox")
            .map(|i| &i.game_name)
            .collect::<Vec<_>>()
    );

    // scan_all_with_vars integrates them seamlessly
    let all = scan_all_with_vars(&CustomGamesFile::default(), &[], None, false, &vars);
    assert!(all.iter().any(|g| g.source_kind == "xbox"));
    assert!(all.iter().any(|g| g.source_kind == "steam-emu"));
}

/// Phase 3 Gate: A 30-game fixture set across AppData Local, LocalLow, Roaming (via Ludusavi
/// manifest), OneDrive Documents, GOG, EA, Battle.net, Xbox App, and Steam emulators is detected,
/// while adversarial drive, home, and system paths in the manifest are rejected.
#[test]
fn phase3_gate_30_game_fixture_and_no_unsafe_roots() {
    use slotone_core::discovery::{is_unsafe_save_root, scan_all_with_vars};
    use slotone_core::parse_ludusavi_manifest_yaml;
    use std::collections::HashMap;

    let tmp = tempdir().unwrap();
    let home = tmp.path().join("Users/Player");
    let appdata = home.join("AppData/Roaming");
    let local = home.join("AppData/Local");
    let locallow = home.join("AppData/LocalLow");
    let docs = home.join("OneDrive/Documents");
    let public = tmp.path().join("Users/Public");

    let mut yaml = String::new();
    // 10 AppData\Local games
    for i in 1..=10 {
        let dir = local.join(format!("StudioL{i}/GameLocal{i}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("save.dat"), b"local-save").unwrap();
        yaml.push_str(&format!(
            "\"Game Local {i}\":\n  files:\n    \"<winLocalAppData>/StudioL{i}/GameLocal{i}\":\n      when:\n        - os: windows\n"
        ));
    }
    // 5 AppData\LocalLow games
    for i in 1..=5 {
        let dir = locallow.join(format!("UnityDev{i}/GameLow{i}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("slot.sav"), b"low-save").unwrap();
        yaml.push_str(&format!(
            "\"Game Low {i}\":\n  files:\n    \"<winLocalLow>/UnityDev{i}/GameLow{i}\":\n      when:\n        - os: windows\n"
        ));
    }
    // 5 AppData\Roaming games
    for i in 1..=5 {
        let dir = appdata.join(format!("IndieR{i}/GameRoam{i}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("progress.bin"), b"roam-save").unwrap();
        yaml.push_str(&format!(
            "\"Game Roam {i}\":\n  files:\n    \"<winAppData>/IndieR{i}/GameRoam{i}\":\n      when:\n        - os: windows\n"
        ));
    }
    // Adversarial unsafe roots in manifest — MUST NOT be accepted!
    yaml.push_str(
        "\"Bad Drive\":\n  files:\n    \"C:\\\\\":\n      when:\n        - os: windows\n\
         \"Bad Home\":\n  files:\n    \"<home>\":\n      when:\n        - os: windows\n\
         \"Bad AppData\":\n  files:\n    \"<winAppData>\":\n      when:\n        - os: windows\n\
         \"Bad Windows\":\n  files:\n    \"C:\\\\Windows\":\n      when:\n        - os: windows\n",
    );

    // 3 OneDrive Documents\My Games titles
    for i in 1..=3 {
        let d = docs.join(format!("My Games/OneDriveTitle{i}"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("save.sav"), b"docs-save").unwrap();
    }
    // 7 store / emulator titles (GOG, EA, Battle.net, Xbox, Goldberg, CODEX, RUNE)
    for d in [
        local.join("GOG.com/Galaxy/Storage/1111111"),
        docs.join("EA Games/DragonAge"),
        docs.join("Diablo IV"),
        local.join("Packages/Publisher.HaloInfinite_8wekyb3d8bbwe/SystemAppData/wgs/u1"),
        appdata.join("Goldberg SteamEmu Saves/570"),
        public.join("Documents/Steam/CODEX/730"),
        public.join("Documents/Steam/RUNE/440"),
    ] {
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("save.bin"), b"store-save").unwrap();
    }

    let mut vars = HashMap::new();
    vars.insert("home".into(), home.display().to_string());
    vars.insert("winAppData".into(), appdata.display().to_string());
    vars.insert("winLocalAppData".into(), local.display().to_string());
    vars.insert("winLocalLow".into(), locallow.display().to_string());
    vars.insert("winDocuments".into(), docs.display().to_string());
    vars.insert(
        "winSavedGames".into(),
        home.join("Saved Games").display().to_string(),
    );
    vars.insert("winPublic".into(), public.display().to_string());

    let custom = CustomGamesFile {
        version: 1,
        games: parse_ludusavi_manifest_yaml(&yaml, Some("windows"), None),
        path_fingerprints: Default::default(),
    };
    let found = scan_all_with_vars(&custom, &[], None, false, &vars);

    assert!(
        found.len() >= 30,
        "expected >= 30 detected games in Phase 3 fixture, got {} ({:?})",
        found.len(),
        found.iter().map(|g| &g.game_name).collect::<Vec<_>>()
    );
    for g in &found {
        assert!(
            !is_unsafe_save_root(&g.path, &vars),
            "unsafe save root leaked into scan results: {}",
            g.path.display()
        );
        assert!(
            !g.game_name.starts_with("Bad "),
            "adversarial manifest entry should have been rejected: {}",
            g.game_name
        );
    }
}

/// Phase 3 Items 4 & 5: Registry save parsing from Ludusavi YAML and "Find my save"
/// baseline capture + diff detection.
#[test]
fn registry_saves_and_find_my_save_baseline_diff() {
    use slotone_core::discovery::{capture_save_baseline, diff_save_baseline};
    use slotone_core::parse_ludusavi_manifest_yaml;
    use std::collections::HashMap;

    // 1. Registry entries in Ludusavi manifest YAML are captured on GameDefinition
    let yaml = r#"
"Registry Game":
  registry:
    "HKEY_CURRENT_USER/Software/IndieDev/RegistryGame":
      when:
        - os: windows
"#;
    let defs = parse_ludusavi_manifest_yaml(yaml, Some("windows"), None);
    assert_eq!(defs.len(), 1);
    assert_eq!(
        defs[0].registry_keys,
        vec!["HKEY_CURRENT_USER/Software/IndieDev/RegistryGame"]
    );

    // 2. "Find my save": capture baseline -> player saves in game -> diff finds the changed folder
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("Users/Player");
    let locallow = home.join("AppData/LocalLow");
    let existing_dir = locallow.join("OldStudio/ExistingGame");
    fs::create_dir_all(&existing_dir).unwrap();
    fs::write(existing_dir.join("old.sav"), b"old").unwrap();

    let mut vars = HashMap::new();
    vars.insert("home".into(), home.display().to_string());
    vars.insert("winLocalLow".into(), locallow.display().to_string());
    vars.insert(
        "winDocuments".into(),
        home.join("Documents").display().to_string(),
    );
    vars.insert(
        "winSavedGames".into(),
        home.join("Saved Games").display().to_string(),
    );
    vars.insert(
        "winAppData".into(),
        home.join("AppData/Roaming").display().to_string(),
    );
    vars.insert(
        "winLocalAppData".into(),
        home.join("AppData/Local").display().to_string(),
    );

    let baseline = capture_save_baseline(&vars);
    let new_save_dir = locallow.join("NewStudio/BrandNewGame");
    fs::create_dir_all(&new_save_dir).unwrap();
    fs::write(new_save_dir.join("slot0.sav"), b"fresh-in-game-save").unwrap();

    let candidates = diff_save_baseline(&baseline, &vars);
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].suggested_name, "Brand New Game");
    assert_eq!(candidates[0].changed_files, 1);
}

/// Phase 4 Item 3: Tiered retention keeps all recent backups, then daily, weekly, monthly,
/// plus every pinned backup and always the last healthy backup.
#[test]
fn tiered_retention_keeps_recent_daily_weekly_monthly_pinned_and_last_healthy() {
    use slotone_core::{RetentionPolicy, SnapshotMeta};

    let tmp = tempdir().unwrap();
    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let save_dir = tmp.path().join("save");
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(save_dir.join("slot0.sav"), b"payload").unwrap();

    let (base, _) =
        create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, false).unwrap();
    // Remove the initial snapshot file so we can seed deterministic timestamps
    let base_file = vault
        .try_game_snapshots_dir("rpg")
        .unwrap()
        .join(format!("{}.json", base.id));
    fs::remove_file(base_file).unwrap();

    let now: u64 = 1_800_000_000;
    let day = 86_400u64;
    let seed = |id: &str, age_secs: u64, pinned: bool| {
        let mut m: SnapshotMeta = base.clone();
        m.id = id.to_string();
        m.created_unix = now - age_secs;
        m.created_utc = slotone_core::format_unix_utc(m.created_unix);
        m.pinned = pinned;
        vault.write_snapshot(&m).unwrap();
    };

    // Recent (< 24h): all 3 kept
    seed("r1", 60, false);
    seed("r2", 3600, false);
    seed("r3", 7200, false);

    // Same day 2 days ago: only newest (d1) kept
    seed("d1", 2 * day + 100, false);
    seed("d2", 2 * day + 200, false);

    // Same week 14 days ago (outside daily=7): only newest (w1) kept
    seed("w1", 14 * day + 100, false);
    seed("w2", 14 * day + 200, false);

    // Same month 60 days ago (outside weekly=4): only newest (m1) kept
    seed("m1", 60 * day + 100, false);
    seed("m2", 60 * day + 200, false);

    // Very old (400 days ago): pinned kept, unpinned pruned
    seed("old_pin", 400 * day, true);
    seed("old_drop", 400 * day + 100, false);

    let policy = RetentionPolicy {
        keep_recent: 2,
        recent_window_secs: day,
        keep_daily: 7,
        keep_weekly: 4,
        keep_monthly: 6,
    };
    let rep = vault.clean_tiered(&policy, now).unwrap();
    assert_eq!(rep.snapshots_pruned, 4);

    let kept_ids: Vec<String> = vault
        .list_snapshots("rpg")
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    for id in ["r1", "r2", "r3", "d1", "w1", "m1", "old_pin"] {
        assert!(kept_ids.contains(&id.to_string()), "expected {id} kept");
    }
    for id in ["d2", "w2", "m2", "old_drop"] {
        assert!(!kept_ids.contains(&id.to_string()), "expected {id} pruned");
    }
}

#[test]
fn windows_and_proton_paths_map_bidirectionally() {
    use slotone_core::{map_proton_to_windows_path, map_windows_to_proton_path};
    use std::collections::HashMap;

    let pfx =
        std::path::PathBuf::from("/home/deck/.local/share/Steam/steamapps/compatdata/1245620/pfx");
    let mapped_proton = map_windows_to_proton_path(
        r"C:\Users\Alice\AppData\Roaming\EldenRing\76561198000000000",
        &pfx,
    )
    .unwrap();
    assert_eq!(
        mapped_proton.to_string_lossy().replace('\\', "/"),
        "/home/deck/.local/share/Steam/steamapps/compatdata/1245620/pfx/drive_c/users/steamuser/AppData/Roaming/EldenRing/76561198000000000"
    );

    let mut vars = HashMap::new();
    vars.insert(
        "winAppData".to_string(),
        r"C:\Users\Bob\AppData\Roaming".to_string(),
    );
    vars.insert(
        "winDocuments".to_string(),
        r"C:\Users\Bob\Documents".to_string(),
    );
    let mapped_win = map_proton_to_windows_path(
        "/home/deck/.local/share/Steam/steamapps/compatdata/1245620/pfx/drive_c/users/steamuser/AppData/Roaming/EldenRing/76561198000000000",
        &vars,
    )
    .unwrap();
    assert_eq!(
        mapped_win.to_string_lossy().replace('\\', "/"),
        "C:/Users/Bob/AppData/Roaming/EldenRing/76561198000000000"
    );
}

#[test]
fn named_playthrough_branches_and_before_mod_snapshot_persist() {
    use slotone_core::create_snapshot_on_branch;

    let tmp = tempdir().unwrap();
    let vault = Vault::open(tmp.path().join("vault")).unwrap();
    let save_dir = tmp.path().join("save");
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(save_dir.join("slot.sav"), b"vanilla-save").unwrap();

    let (pre_mod, created) = create_snapshot_on_branch(
        &vault,
        "skyrim",
        "Skyrim",
        "steam",
        &save_dir,
        Some("Before-Mod Snapshot".into()),
        false,
        Some("pre-mod".into()),
        true,
    )
    .unwrap();
    assert!(created);
    assert!(pre_mod.pinned);
    assert_eq!(pre_mod.branch.as_deref(), Some("pre-mod"));

    let snaps = vault.list_snapshots("skyrim").unwrap();
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].branch.as_deref(), Some("pre-mod"));
    assert!(snaps[0].pinned);
}
