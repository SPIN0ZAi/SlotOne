mod artwork;
mod auto_backup;
mod community;
mod drive_auth;
mod drive_sync;
mod manifest_sync;
mod nxm;
mod telemetry;
mod ui;

use std::fs;
use std::path::{Path, PathBuf};

use slotone_core::{
    CustomGamesFile, Vault, apply_save_install, create_snapshot, diff_snapshots,
    export_rescue_pack, format_bytes, inspect_rescue_pack, inspect_save_install, make_custom_game,
    parse_ludusavi_manifest_yaml, restore_rescue_pack, restore_snapshot, scan_all, sync_vaults,
};

fn default_data_root() -> PathBuf {
    if cfg!(windows) {
        std::env::var("LOCALAPPDATA")
            .map(|p| PathBuf::from(p).join("SlotOne"))
            .unwrap_or_else(|_| PathBuf::from(".").join("slotone_data"))
    } else {
        std::env::var("XDG_DATA_HOME")
            .map(|p| PathBuf::from(p).join("slotone"))
            .or_else(|_| {
                std::env::var("HOME").map(|h| PathBuf::from(h).join(".local/share/slotone"))
            })
            .unwrap_or_else(|_| PathBuf::from(".").join("slotone_data"))
    }
}

fn default_vault_dir() -> PathBuf {
    default_data_root().join("vault")
}

fn default_custom_games_path() -> PathBuf {
    default_data_root().join("custom_games.json")
}

fn parse_flag_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn print_help() {
    println!(
        "\
SlotOne — Content-Addressed Game Save Time Machine (v{})

USAGE:
  slotone                                     Launch Liquid Glass desktop UI
  slotone gui                                 Launch desktop UI
  slotone scan [--source <kind>] [--all] [--json]
                                              Discover emulator, storefront & custom save roots
  slotone snapshot <game_id> <name> <kind> <path> [--note <text>] [--vault <dir>] [--json]
                                              Take a deduplicated Zstd snapshot
  slotone snapshot-all [--source <kind>] [--vault <dir>] [--json]
                                              Snapshot every discovered save folder
  slotone list [--vault <dir>] [--json]       List backed-up games in the vault
  slotone history <game_id> [--vault <dir>] [--json]
                                              Show snapshot timeline for a game
  slotone restore <game_id> <snapshot_id> [--target <dir>] [--no-safety] [--vault <dir>] [--json]
                                              Restore a snapshot (creates missing dirs automatically)
  slotone diff <game_id> <older_id> <newer_id> [--vault <dir>] [--json]
                                              Show added/removed/modified files between snapshots
  slotone pin <game_id> <snapshot_id> [--unpin] [--vault <dir>]
                                              Pin/unpin a snapshot so cleanup keeps it forever
  slotone note <game_id> <snapshot_id> <text> [--vault <dir>]
                                              Attach or update a snapshot note
  slotone verify [--vault <dir>] [--json]     Verify SHA-256 integrity of every blob & snapshot
  slotone clean [--keep <N>] [--vault <dir>] [--json]
                                              Safely prune old unpinned snapshots & orphan blobs
  slotone sync <remote_vault_dir> [--vault <dir>] [--json]
                                              Conflict-safe bidirectional sync with a shared folder
  slotone add-custom <name> <kind> <path> [--note <text>]
                                              Register a custom save directory
  slotone import-manifest <yaml_file> [--os windows|linux] [--store <name>] [--accept-drift]
                                              Import a Ludusavi-format YAML manifest with drift safety
  slotone export-custom <out_json_file>       Export registered custom games & fingerprints
  slotone export-pc <out.zip> [--json]        Pack every discovered save + favorites into a portable ZIP
  slotone import-pc <in.zip> [--dry-run] [--json]
                                              Preview or restore a PC Rescue ZIP onto this machine
  slotone install-save <file_or_dir> [--game <id>] [--dry-run] [--no-safety] [--json]
                                              Smart-match & install a .zip/.7z/.rar/folder save pack
  slotone nxm <nxm://...>                     Open SlotOne to inspect & install a Nexus Mods link
  slotone --help | -h                         Show this help
",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "gui" {
        let vault_dir = parse_flag_value(&args, "--vault")
            .map(PathBuf::from)
            .unwrap_or_else(default_vault_dir);
        let custom_path = default_custom_games_path();
        if let Err(e) = ui::run_gui(vault_dir, custom_path, None) {
            eprintln!("SlotOne UI error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if args[0] == "nxm" && args.len() >= 2 {
        let vault_dir = default_vault_dir();
        let custom_path = default_custom_games_path();
        if let Err(e) = ui::run_gui(vault_dir, custom_path, Some(args[1].clone())) {
            eprintln!("SlotOne UI error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if args[0].starts_with("nxm://") {
        let vault_dir = default_vault_dir();
        let custom_path = default_custom_games_path();
        if let Err(e) = ui::run_gui(vault_dir, custom_path, Some(args[0].clone())) {
            eprintln!("SlotOne UI error: {e}");
            std::process::exit(1);
        }
        return;
    }

    if let Err(e) = run_cli(&args) {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

fn run_cli(args: &[String]) -> Result<(), String> {
    let cmd = args[0].as_str();
    let json_out = has_flag(args, "--json");
    let vault_dir = parse_flag_value(args, "--vault")
        .map(PathBuf::from)
        .unwrap_or_else(default_vault_dir);
    let custom_path = default_custom_games_path();

    match cmd {
        "--help" | "-h" | "help" => {
            print_help();
            Ok(())
        }
        "scan" => {
            let source = parse_flag_value(args, "--source");
            let include_missing = has_flag(args, "--all");
            let custom = CustomGamesFile::load(&custom_path).map_err(|e| e.to_string())?;
            let items = scan_all(&custom, &[], source.as_deref(), include_missing);
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&items).map_err(|e| e.to_string())?
                );
            } else if items.is_empty() {
                println!("No save folders detected. Use `slotone add-custom` to register one.");
            } else {
                for it in &items {
                    println!(
                        "[{:<10}] {:<36} {:>4} files {:>10}  {}",
                        it.source_kind,
                        it.game_name,
                        it.file_count,
                        format_bytes(it.total_bytes),
                        it.path.display()
                    );
                }
            }
            Ok(())
        }
        "snapshot" => {
            if args.len() < 5 {
                return Err(
                    "Usage: slotone snapshot <game_id> <name> <kind> <path> [--note <text>] [--vault <dir>]"
                        .into(),
                );
            }
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let note = parse_flag_value(args, "--note");
            let (meta, created) = create_snapshot(
                &vault,
                &args[1],
                &args[2],
                &args[3],
                Path::new(&args[4]),
                note,
                true,
            )
            .map_err(|e| e.to_string())?;
            if json_out {
                let payload = serde_json::json!({ "created": created, "snapshot": meta });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
                );
            } else if created {
                println!(
                    "Snapshot created: {}/{} ({} files, {} raw, {} stored)",
                    meta.game_id,
                    meta.id,
                    meta.file_count,
                    format_bytes(meta.total_bytes),
                    format_bytes(meta.stored_blob_bytes)
                );
                if let Some(ref warn) = meta.health_warning {
                    eprintln!("WARNING: {warn}");
                }
            } else {
                println!(
                    "Unchanged since latest snapshot: {}/{}",
                    meta.game_id, meta.id
                );
            }
            Ok(())
        }
        "snapshot-all" => {
            let source = parse_flag_value(args, "--source");
            let custom = CustomGamesFile::load(&custom_path).map_err(|e| e.to_string())?;
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let items = scan_all(&custom, &[], source.as_deref(), false);
            let mut results = Vec::new();
            for it in &items {
                if let Ok((meta, created)) = create_snapshot(
                    &vault,
                    &it.game_id,
                    &it.game_name,
                    &it.source_kind,
                    &it.path,
                    None,
                    true,
                ) {
                    results.push(serde_json::json!({
                        "game_id": it.game_id,
                        "snapshot_id": meta.id,
                        "created": created,
                        "file_count": meta.file_count,
                        "total_bytes": meta.total_bytes,
                    }));
                }
            }
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&results).map_err(|e| e.to_string())?
                );
            } else {
                let new_count = results
                    .iter()
                    .filter(|r| r["created"].as_bool() == Some(true))
                    .count();
                println!(
                    "Scanned {} save root(s); created {} new snapshot(s).",
                    results.len(),
                    new_count
                );
            }
            Ok(())
        }
        "list" => {
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let ids = vault.list_game_ids().map_err(|e| e.to_string())?;
            let mut rows = Vec::new();
            for id in ids {
                let snaps = vault.list_snapshots(&id).map_err(|e| e.to_string())?;
                if let Some(latest) = snaps.first() {
                    rows.push(serde_json::json!({
                        "game_id": id,
                        "game_name": latest.game_name,
                        "source_kind": latest.source_kind,
                        "snapshot_count": snaps.len(),
                        "latest_id": latest.id,
                        "latest_utc": latest.created_utc,
                        "total_bytes": latest.total_bytes,
                    }));
                }
            }
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rows).map_err(|e| e.to_string())?
                );
            } else if rows.is_empty() {
                println!("Vault is empty.");
            } else {
                for r in &rows {
                    println!(
                        "{:<32} {:>3} snap(s)  latest {}  ({})",
                        r["game_id"].as_str().unwrap_or(""),
                        r["snapshot_count"].as_u64().unwrap_or(0),
                        r["latest_utc"].as_str().unwrap_or(""),
                        format_bytes(r["total_bytes"].as_u64().unwrap_or(0))
                    );
                }
            }
            Ok(())
        }
        "history" => {
            if args.len() < 2 {
                return Err("Usage: slotone history <game_id> [--vault <dir>] [--json]".into());
            }
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let snaps = vault.list_snapshots(&args[1]).map_err(|e| e.to_string())?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&snaps).map_err(|e| e.to_string())?
                );
            } else {
                for s in &snaps {
                    let pin = if s.pinned { " [PIN]" } else { "" };
                    let warn = s
                        .effective_health_warning()
                        .map(|w| format!(" [UNHEALTHY: {w}]"))
                        .unwrap_or_default();
                    let note = s
                        .note
                        .as_deref()
                        .map(|n| format!(" — {n}"))
                        .unwrap_or_default();
                    println!(
                        "{}  {}  {} files  {}{}{}{}",
                        s.id,
                        s.created_utc,
                        s.file_count,
                        format_bytes(s.total_bytes),
                        pin,
                        warn,
                        note
                    );
                }
            }
            Ok(())
        }
        "restore" => {
            if args.len() < 3 {
                return Err(
                    "Usage: slotone restore <game_id> <snapshot_id> [--target <dir>] [--no-safety] [--vault <dir>]"
                        .into(),
                );
            }
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let target = parse_flag_value(args, "--target").map(PathBuf::from);
            let safety = !has_flag(args, "--no-safety");
            let rep = restore_snapshot(&vault, &args[1], &args[2], target.as_deref(), safety)
                .map_err(|e| e.to_string())?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Restored {} file(s) -> {}",
                    rep.restored_files, rep.target_root
                );
                if let Some(sid) = rep.safety_snapshot_id {
                    println!("Pre-restore safety snapshot saved: {sid}");
                }
            }
            Ok(())
        }
        "diff" => {
            if args.len() < 4 {
                return Err(
                    "Usage: slotone diff <game_id> <older_id> <newer_id> [--vault <dir>] [--json]"
                        .into(),
                );
            }
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let older = vault
                .load_snapshot(&args[1], &args[2])
                .map_err(|e| e.to_string())?;
            let newer = vault
                .load_snapshot(&args[1], &args[3])
                .map_err(|e| e.to_string())?;
            let d = diff_snapshots(&older, &newer);
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&d).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "+{} added, ~{} modified, -{} removed, {} unchanged",
                    d.added.len(),
                    d.modified.len(),
                    d.removed.len(),
                    d.unchanged
                );
            }
            Ok(())
        }
        "pin" => {
            if args.len() < 3 {
                return Err("Usage: slotone pin <game_id> <snapshot_id> [--unpin]".into());
            }
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let meta = vault
                .toggle_pin(&args[1], &args[2], !has_flag(args, "--unpin"))
                .map_err(|e| e.to_string())?;
            println!("{} pinned={}", meta.id, meta.pinned);
            Ok(())
        }
        "note" => {
            if args.len() < 4 {
                return Err("Usage: slotone note <game_id> <snapshot_id> <text>".into());
            }
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let meta = vault
                .set_note(&args[1], &args[2], Some(args[3].clone()))
                .map_err(|e| e.to_string())?;
            println!("Updated note on {}", meta.id);
            Ok(())
        }
        "verify" => {
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let rep = vault.verify().map_err(|e| e.to_string())?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else if rep.ok {
                println!(
                    "OK — {} snapshot(s), {} unique blob(s) verified.",
                    rep.snapshots_checked, rep.blobs_checked
                );
                if !rep.quarantined_manifests.is_empty() {
                    eprintln!(
                        "WARNING: {} corrupt snapshot manifest(s) quarantined in quarantine/: {}",
                        rep.quarantined_manifests.len(),
                        rep.quarantined_manifests.join(", ")
                    );
                }
            } else {
                println!(
                    "CORRUPT — {} missing, {} corrupt blob(s).",
                    rep.missing_blobs.len(),
                    rep.corrupt_blobs.len()
                );
                return Err("Vault verification failed".into());
            }
            Ok(())
        }
        "clean" => {
            let keep = parse_flag_value(args, "--keep")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(10);
            let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let rep = vault.clean(keep).map_err(|e| e.to_string())?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Pruned {} snapshot(s), removed {} orphan blob(s), reclaimed {}.",
                    rep.snapshots_pruned,
                    rep.blobs_removed,
                    format_bytes(rep.bytes_reclaimed)
                );
            }
            Ok(())
        }
        "sync" => {
            if args.len() < 2 {
                return Err(
                    "Usage: slotone sync <remote_vault_dir> [--vault <dir>] [--json]".into(),
                );
            }
            let local = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
            let remote = Vault::open(PathBuf::from(&args[1])).map_err(|e| e.to_string())?;
            let rep = sync_vaults(&local, &remote).map_err(|e| e.to_string())?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else {
                println!(
                    "Sync complete: pushed {} snap(s)/{} blob(s), pulled {} snap(s)/{} blob(s), {} conflict(s), {} skipped.",
                    rep.pushed_snapshots,
                    rep.pushed_blobs,
                    rep.pulled_snapshots,
                    rep.pulled_blobs,
                    rep.conflicts.len(),
                    rep.skipped_games.len()
                );
                for c in &rep.conflicts {
                    println!(
                        "  CONFLICT [{}]: local={} vs remote={} ({})",
                        c.game_id, c.local_head_id, c.remote_head_id, c.reason
                    );
                }
                for s in &rep.skipped_games {
                    println!("  SKIPPED [{}]: {}", s.game_id, s.reason);
                }
            }
            Ok(())
        }
        "add-custom" => {
            if args.len() < 4 {
                return Err(
                    "Usage: slotone add-custom <name> <kind> <path> [--note <text>]".into(),
                );
            }
            let note = parse_flag_value(args, "--note");
            let mut file = CustomGamesFile::load(&custom_path).map_err(|e| e.to_string())?;
            let def = make_custom_game(&args[1], &args[2], vec![args[3].clone()], note);
            let id = def.id.clone();
            file.games.retain(|g| g.id != id);
            file.path_fingerprints.insert(id.clone(), def.paths.clone());
            file.games.push(def);
            file.save(&custom_path).map_err(|e| e.to_string())?;
            println!("Registered custom game '{id}' -> {}", custom_path.display());
            Ok(())
        }
        "import-manifest" => {
            if args.len() < 2 {
                return Err(
                    "Usage: slotone import-manifest <yaml_file> [--os windows|linux] [--store <name>] [--accept-drift]"
                        .into(),
                );
            }
            let raw = fs::read_to_string(&args[1]).map_err(|e| e.to_string())?;
            let filter_os = parse_flag_value(args, "--os");
            let filter_store = parse_flag_value(args, "--store");
            let accept_drift = has_flag(args, "--accept-drift");
            let incoming =
                parse_ludusavi_manifest_yaml(&raw, filter_os.as_deref(), filter_store.as_deref());
            let mut file = CustomGamesFile::load(&custom_path).map_err(|e| e.to_string())?;
            let warnings = file.detect_drift(&incoming);
            if !warnings.is_empty() && !accept_drift {
                for w in &warnings {
                    eprintln!(
                        "DRIFT WARNING [{}]: {:?} -> {:?}",
                        w.game_id, w.old_paths, w.new_paths
                    );
                }
                return Err(
                    "Manifest paths changed for existing games. Re-run with --accept-drift after reviewing."
                        .into(),
                );
            }
            let count = incoming.len();
            for g in incoming {
                file.path_fingerprints.insert(g.id.clone(), g.paths.clone());
                file.games.retain(|old| old.id != g.id);
                file.games.push(g);
            }
            file.save(&custom_path).map_err(|e| e.to_string())?;
            println!("Imported {count} manifest definition(s).");
            Ok(())
        }
        "export-custom" => {
            if args.len() < 2 {
                return Err("Usage: slotone export-custom <out_json_file>".into());
            }
            let file = CustomGamesFile::load(&custom_path).map_err(|e| e.to_string())?;
            let data = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
            fs::write(&args[1], data).map_err(|e| e.to_string())?;
            println!(
                "Exported {} custom game(s) to {}",
                file.games.len(),
                args[1]
            );
            Ok(())
        }
        "export-pc" => {
            if args.len() < 2 {
                return Err("Usage: slotone export-pc <out.zip> [--json]".into());
            }
            let custom = CustomGamesFile::load(&custom_path).map_err(|e| e.to_string())?;
            let saves = scan_all(&custom, &[], None, false);
            let telem_path = default_data_root().join("telemetry.json");
            let rep = export_rescue_pack(
                &saves,
                Path::new(&args[1]),
                telem_path.is_file().then_some(telem_path.as_path()),
                custom_path.is_file().then_some(custom_path.as_path()),
                |i, n, name| {
                    if !json_out {
                        eprint!("\r[{i}/{n}] Packing {name:<40}");
                    }
                },
            )
            .map_err(|e| e.to_string())?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                );
            } else {
                eprintln!();
                println!(
                    "PC Rescue Pack saved: {} ({} games, {} files, {} raw -> {} compressed)",
                    rep.archive_path,
                    rep.games_packed,
                    rep.files_packed,
                    format_bytes(rep.raw_bytes),
                    format_bytes(rep.archive_bytes)
                );
            }
            Ok(())
        }
        "import-pc" => {
            if args.len() < 2 {
                return Err("Usage: slotone import-pc <in.zip> [--dry-run] [--json]".into());
            }
            let zip_path = Path::new(&args[1]);
            if has_flag(args, "--dry-run") {
                let preview = inspect_rescue_pack(zip_path).map_err(|e| e.to_string())?;
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&preview).map_err(|e| e.to_string())?
                    );
                } else {
                    println!(
                        "Rescue Pack from {} ({}): {} games, {} files, {} raw",
                        preview.source_host,
                        preview.created_utc,
                        preview.total_games,
                        preview.total_files,
                        format_bytes(preview.total_raw_bytes)
                    );
                    for g in preview.games.iter().take(20) {
                        println!(
                            "  - {} ({} files) -> {}{}",
                            g.game_name,
                            g.file_count,
                            g.destination_path,
                            if g.will_create_dir { " [NEW DIR]" } else { "" }
                        );
                    }
                }
            } else {
                let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
                let telem_path = default_data_root().join("telemetry.json");
                let rep = restore_rescue_pack(
                    zip_path,
                    Some(&vault),
                    Some(&telem_path),
                    Some(&custom_path),
                    None,
                    |i, n, name| {
                        if !json_out {
                            eprint!("\r[{i}/{n}] Restoring {name:<40}");
                        }
                    },
                )
                .map_err(|e| e.to_string())?;
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                    );
                } else {
                    eprintln!();
                    println!(
                        "Welcome back! Restored {} games ({} files, {} dir(s) created, {} safety backup(s), {} checksum error(s)).",
                        rep.games_restored,
                        rep.files_restored,
                        rep.dirs_created,
                        rep.safety_snapshots,
                        rep.checksum_errors.len()
                    );
                }
            }
            Ok(())
        }
        "install-save" => {
            if args.len() < 2 {
                return Err(
                    "Usage: slotone install-save <file_or_dir> [--game <id>] [--dry-run] [--no-safety] [--json]"
                        .into(),
                );
            }
            let source = Path::new(&args[1]);
            let target_id = parse_flag_value(args, "--game");
            let custom = CustomGamesFile::load(&custom_path).map_err(|e| e.to_string())?;
            let saves = scan_all(&custom, &[], None, false);
            if has_flag(args, "--dry-run") {
                let preview = inspect_save_install(source, &saves, target_id.as_deref())
                    .map_err(|e| e.to_string())?;
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&preview).map_err(|e| e.to_string())?
                    );
                } else {
                    println!(
                        "Source: {} ({} files, {})",
                        preview.source_kind,
                        preview.total_staged_files,
                        format_bytes(preview.total_bytes)
                    );
                    if !preview.blocked_dangerous.is_empty() {
                        println!(
                            "BLOCKED dangerous files: {}",
                            preview.blocked_dangerous.join(", ")
                        );
                    }
                    if let Some(lw) = &preview.lock_warning {
                        println!("WARNING: {lw}");
                    }
                    for c in &preview.candidates {
                        println!(
                            "  [{}%] {} ({}) -> {}",
                            c.confidence, c.game_name, c.game_id, c.target_path
                        );
                    }
                }
            } else {
                let picked_id = if let Some(id) = target_id {
                    id
                } else {
                    let preview =
                        inspect_save_install(source, &saves, None).map_err(|e| e.to_string())?;
                    preview
                        .candidates
                        .first()
                        .map(|c| c.game_id.clone())
                        .ok_or_else(|| {
                            "Could not auto-match a game. Pass --game <id> explicitly.".to_string()
                        })?
                };
                let target = saves
                    .iter()
                    .find(|s| s.game_id == picked_id)
                    .ok_or_else(|| format!("Game ID '{picked_id}' not found in local scan."))?;
                let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
                let safety = !has_flag(args, "--no-safety");
                let rep = apply_save_install(source, target, Some(&vault), safety)
                    .map_err(|e| e.to_string())?;
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&rep).map_err(|e| e.to_string())?
                    );
                } else {
                    println!(
                        "Installed {} file(s) ({}) for {} -> {}",
                        rep.files_installed,
                        format_bytes(rep.bytes_installed),
                        rep.game_name,
                        rep.target_path
                    );
                    if let Some(sid) = rep.safety_snapshot_id {
                        println!("Pre-install safety snapshot: {sid}");
                    }
                }
            }
            Ok(())
        }
        other => Err(format!("Unknown command '{other}'. Run `slotone --help`.")),
    }
}
