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
