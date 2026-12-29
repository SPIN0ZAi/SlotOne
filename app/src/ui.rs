use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};
use slotone_core::discovery::list_save_files;
use slotone_core::{
    CustomGamesFile, InstalledGame, LaunchTarget, Vault, create_snapshot, discover_installed_games,
    format_bytes, format_unix_utc, launch_game_target, link_save_to_game, make_custom_game,
    normalize_match_key, restore_snapshot, scan_all, sync_vaults,
};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::WindowBuilder;
use wry::WebViewBuilder;
use wry::http::{Response, header};

use crate::artwork::{AppSettings, ArtworkCache, ArtworkRequest};

const INDEX_HTML: &str = include_str!("../static/index.html");
const STYLES_CSS: &str = include_str!("../static/styles.css");
const APP_JS: &str = include_str!("../static/app.js");

#[derive(Debug)]
enum UserEvent {
    EvalScript(String),
}

struct UiContext {
    vault: Vault,
    custom_path: PathBuf,
    settings_path: PathBuf,
    artwork: ArtworkCache,
    fetch_gen: Arc<AtomicU64>,
    launch_map: Arc<Mutex<HashMap<String, LaunchTarget>>>,
    proxy: EventLoopProxy<UserEvent>,
}

fn default_steam_roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        vec![PathBuf::from("C:\\Program Files (x86)\\Steam")]
    } else if let Ok(home) = std::env::var("HOME") {
        vec![
            PathBuf::from(format!("{home}/.local/share/Steam")),
            PathBuf::from(format!("{home}/.steam/steam")),
        ]
    } else {
        Vec::new()
    }
}

fn default_epic_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var("PROGRAMDATA")
            .ok()
            .map(|pd| PathBuf::from(pd).join("Epic\\EpicGamesLauncher\\Data\\Manifests"))
    } else {
        None
    }
}

pub fn run_gui(vault_dir: PathBuf, custom_path: PathBuf) -> Result<(), String> {
    let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
    let data_root = custom_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let settings_path = data_root.join("settings.json");
    let artwork = ArtworkCache::open(&data_root);

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("SlotOne — Save Library & Game Hub")
        .with_inner_size(tao::dpi::LogicalSize::new(1420.0, 890.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(1020.0, 660.0))
        .build(&event_loop)
        .map_err(|e| e.to_string())?;

    let html = INDEX_HTML
        .replace("/*__SLOTONE_CSS__*/", STYLES_CSS)
        .replace("/*__SLOTONE_JS__*/", APP_JS);

    let ctx = Arc::new(UiContext {
        vault,
        custom_path,
        settings_path,
        artwork: artwork.clone(),
        fetch_gen: Arc::new(AtomicU64::new(0)),
        launch_map: Arc::new(Mutex::new(HashMap::new())),
        proxy: proxy.clone(),
    });

    let ctx_ipc = ctx.clone();
    let art_proto = artwork;
    let webview = WebViewBuilder::new()
        .with_custom_protocol("slotoneart".into(), move |_wv_id, req| {
            let raw_path = req.uri().path().trim_start_matches('/');
            let mut parts = raw_path.splitn(2, '/');
            let kind = parts.next().unwrap_or("poster");
            let safe_id = parts.next().unwrap_or("");
            if let Some((bytes, mime)) = art_proto.serve_bytes(kind, safe_id) {
                Response::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, mime)
                    .header(header::CACHE_CONTROL, "public, max-age=86400")
                    .body(Cow::Owned(bytes))
                    .unwrap_or_else(|_| {
                        Response::builder()
                            .status(500)
                            .body(Cow::Borrowed(&[][..]))
                            .unwrap()
                    })
            } else {
                Response::builder()
                    .status(404)
                    .header(header::CONTENT_TYPE, "text/plain")
                    .body(Cow::Borrowed(&b"not found"[..]))
                    .unwrap()
            }
        })
        .with_html(html)
        .with_ipc_handler(move |req| {
            let body = req.body().to_string();
            let reply = handle_ipc(&body, &ctx_ipc);
            let encoded = serde_json::to_string(&reply).unwrap_or_else(|_| "\"\"".to_string());
            let script = format!("window.__slotoneReceive && window.__slotoneReceive({encoded});");
            let _ = ctx_ipc.proxy.send_event(UserEvent::EvalScript(script));
        })
        .build(&window)
        .map_err(|e| e.to_string())?;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::EvalScript(script)) => {
                let _ = webview.evaluate_script(&script);
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}

fn handle_ipc(raw: &str, ctx: &UiContext) -> Value {
    let Ok(msg) = serde_json::from_str::<Value>(raw) else {
        return json!({ "id": null, "ok": false, "error": "Invalid JSON IPC message" });
    };
    let req_id = msg.get("id").cloned().unwrap_or(Value::Null);
    let action = msg.get("action").and_then(|v| v.as_str()).unwrap_or("");

    let result: Result<Value, String> = (|| match action {
        "scan" => {
            let filter = msg.get("source").and_then(|v| v.as_str());
            let custom = CustomGamesFile::load(&ctx.custom_path).map_err(|e| e.to_string())?;
            let settings = AppSettings::load(&ctx.settings_path);
            let items = scan_all(&custom, &[], filter, false);

            let extra_dirs: Vec<PathBuf> = settings
                .game_install_dirs
                .iter()
                .map(PathBuf::from)
                .collect();
            let epic_dir = default_epic_dir();
            let installed =
                discover_installed_games(&default_steam_roots(), epic_dir.as_deref(), &extra_dirs);
            let by_appid: HashMap<&str, &InstalledGame> = installed
                .iter()
                .filter_map(|g| g.external_id.as_deref().map(|a| (a, g)))
                .collect();
            let by_key: HashMap<String, &InstalledGame> = installed
                .iter()
                .map(|g| (normalize_match_key(&g.title), g))
                .filter(|(k, _)| k.len() >= 4)
                .collect();

            let vault_bytes = ctx.vault.total_blob_storage_bytes();
            let backed_games = ctx.vault.list_game_ids().map(|v| v.len()).unwrap_or(0);
            let mut enriched: Vec<Value> = Vec::with_capacity(items.len() + installed.len());
            let mut pc_group_index: HashMap<String, usize> = HashMap::new();
            let mut linked_game_keys: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut memory_cards: Vec<Value> = Vec::new();
            let mut recent_snaps: Vec<Value> = Vec::new();
            let mut new_launch_map: HashMap<String, LaunchTarget> = HashMap::new();
            let mut hidden_count = 0usize;

            for it in items {
                if settings.ignored_game_ids.contains(&it.game_id) {
                    hidden_count += 1;
                    continue;
                }
                if let Some(ref lp) = it.cover_local_path {
                    ctx.artwork.register_local_cover(&it.game_id, lp);
                }
                let has_local = it.cover_local_path.as_ref().is_some_and(|p| p.is_file());
                let (poster_url, hero_url, resolved_title) =
                    ctx.artwork.cached_info(&it.game_id, has_local);
                let display_name = resolved_title.unwrap_or_else(|| it.game_name.clone());

                let snaps = ctx.vault.list_snapshots(&it.game_id).unwrap_or_default();
                if let Some(latest) = snaps.first() {
                    recent_snaps.push(json!({
                        "gameId": it.game_id,
                        "gameName": display_name,
                        "sourceKind": it.source_kind,
                        "sourceApp": it.source_app,
                        "snapshotId": latest.id,
                        "createdUtc": latest.created_utc,
                        "totalFormatted": format_bytes(latest.total_bytes),
                        "fileCount": latest.file_count,
                        "pinned": latest.pinned,
                        "note": latest.note,
                    }));
                }

                // Separate raw PS2 Memory Card images from the individual Games grid
                if it.game_id.starts_with("ps2-mc-") {
                    memory_cards.push(json!({
                        "gameId": it.game_id,
                        "gameName": display_name,
                        "sourceKind": it.source_kind,
                        "sourceApp": it.source_app,
                        "path": it.path.display().to_string(),
                        "fileCount": it.file_count,
                        "totalBytes": it.total_bytes,
                        "totalFormatted": format_bytes(it.total_bytes),
                        "lastModifiedUnix": it.last_modified_unix,
                        "lastModifiedUtc": it.last_modified_unix.map(format_unix_utc),
                        "snapshotCount": snaps.len(),
                    }));
                    continue;
                }

                // Resolve launch target: manual user link > auto-matched Steam/Epic/Local game
                let matched_installed = link_save_to_game(&it, &installed, &by_appid, &by_key);
                if let Some(m) = matched_installed {
                    linked_game_keys.insert(m.game_key.clone());
                }
                let launch_target: Option<LaunchTarget> = settings
                    .custom_game_exes
                    .get(&it.game_id)
                    .map(|p| LaunchTarget::Executable(PathBuf::from(p)))
                    .filter(|t| matches!(t, LaunchTarget::Executable(p) if p.is_file()))
                    .or_else(|| matched_installed.map(|g| g.launch_target.clone()));
                let launch_label = launch_target.as_ref().map(|t| match t {
                    LaunchTarget::SteamAppId(_) => "Steam",
                    LaunchTarget::Executable(_) => "EXE",
                });
                let launch_path_str = launch_target.as_ref().map(|t| match t {
                    LaunchTarget::SteamAppId(id) => format!("steam://rungameid/{id}"),
                    LaunchTarget::Executable(p) => p.display().to_string(),
                });
                if let Some(ref lt) = launch_target {
                    new_launch_map.insert(it.game_id.clone(), lt.clone());
                }

                let root_entry = json!({
                    "gameId": it.game_id,
                    "sourceKind": it.source_kind,
                    "sourceApp": it.source_app,
                    "path": it.path.display().to_string(),
                    "fileCount": it.file_count,
                    "totalBytes": it.total_bytes,
                    "totalFormatted": format_bytes(it.total_bytes),
                    "lastModifiedUnix": it.last_modified_unix,
                    "lastModifiedUtc": it.last_modified_unix.map(format_unix_utc),
                    "snapshotCount": snaps.len(),
                });

                // Merge duplicate PC save folders (e.g. Cyberpunk 2077 in Steam + Saved Games + Documents)
                // into ONE unified card while keeping emulator/console platforms distinct!
                let is_pc_source = matches!(
                    it.source_kind.as_str(),
                    "steam"
                        | "saved-games"
                        | "my-games"
                        | "documents"
                        | "epic"
                        | "gog"
                        | "ea"
                        | "ubisoft"
                );
                let merge_key = if is_pc_source && !display_name.starts_with("Game App ") {
                    let k = normalize_match_key(&display_name);
                    if k.len() >= 4 { Some(k) } else { None }
                } else {
                    None
                };

                if let Some(ref mk) = merge_key
                    && let Some(&idx) = pc_group_index.get(mk)
                {
                    let existing = &mut enriched[idx];
                    let prev_files = existing["fileCount"].as_u64().unwrap_or(0);
                    let prev_bytes = existing["totalBytes"].as_u64().unwrap_or(0);
                    let prev_snaps = existing["snapshotCount"].as_u64().unwrap_or(0);
                    let new_bytes = prev_bytes + it.total_bytes;
                    existing["fileCount"] = json!(prev_files + it.file_count as u64);
                    existing["totalBytes"] = json!(new_bytes);
                    existing["totalFormatted"] = json!(format_bytes(new_bytes));
                    existing["snapshotCount"] = json!(prev_snaps + snaps.len() as u64);
                    if let Some(mt) = it.last_modified_unix
                        && mt > existing["lastModifiedUnix"].as_u64().unwrap_or(0)
                    {
                        existing["lastModifiedUnix"] = json!(mt);
                        existing["lastModifiedUtc"] = json!(format_unix_utc(mt));
                    }
                    if existing["coverUrl"].is_null() && poster_url.is_some() {
                        existing["coverUrl"] = json!(poster_url);
                    }
                    if existing["heroUrl"].is_null() && hero_url.is_some() {
                        existing["heroUrl"] = json!(hero_url);
                    }
                    if existing["canPlay"].as_bool() != Some(true) && launch_target.is_some() {
                        existing["canPlay"] = json!(true);
                        existing["launchLabel"] = json!(launch_label);
                        existing["launchPath"] = json!(launch_path_str);
                        if let Some(ref lt) = launch_target {
                            let primary_gid = existing["gameId"].as_str().unwrap_or("").to_string();
                            if !primary_gid.is_empty() {
                                new_launch_map.insert(primary_gid, lt.clone());
                            }
                        }
                    }
                    if existing["externalId"].is_null() && it.external_id.is_some() {
                        existing["externalId"] = json!(it.external_id);
                    }
                    if let Some(arr) = existing["saveRoots"].as_array_mut() {
                        arr.push(root_entry);
                    }
                    // Show cleaner platform pill when Steam is present among merged roots
                    if it.source_kind == "steam" {
                        existing["sourceKind"] = json!("steam");
                        existing["sourceApp"] = json!("Steam");
                    }
                    continue;
                }

                let idx = enriched.len();
                if let Some(mk) = merge_key {
                    pc_group_index.insert(mk, idx);
                }

                enriched.push(json!({
                    "gameId": it.game_id,
                    "gameName": display_name,
                    "sourceKind": it.source_kind,
                    "sourceApp": it.source_app,
                    "externalId": it.external_id,
                    "path": it.path.display().to_string(),
                    "fileCount": it.file_count,
                    "totalBytes": it.total_bytes,
                    "totalFormatted": format_bytes(it.total_bytes),
                    "lastModifiedUnix": it.last_modified_unix,
                    "lastModifiedUtc": it.last_modified_unix.map(format_unix_utc),
                    "playtime": it.playtime,
                    "coverUrl": poster_url,
                    "heroUrl": hero_url,
                    "canPlay": launch_target.is_some(),
                    "launchLabel": launch_label,
                    "launchPath": launch_path_str,
                    "snapshotCount": snaps.len(),
                    "latestSnapshotUtc": snaps.first().map(|s| s.created_utc.clone()),
                    "note": it.note,
                    "hasSave": true,
                    "saveRoots": [root_entry],
                }));
            }

            // Surface ALL unmatched installed games (Steam, Epic & user-added local folders)
            // so games added via Settings -> Installed Game Folders ALWAYS appear in the Library!
            for ig in &installed {
                if linked_game_keys.contains(&ig.game_key) {
                    continue;
                }
                let gid = format!("inst-{}", ig.game_key);
                if settings.ignored_game_ids.contains(&gid) {
                    hidden_count += 1;
                    continue;
                }
                let mk = normalize_match_key(&ig.title);
                if mk.len() >= 4
                    && let Some(&idx) = pc_group_index.get(&mk)
                {
                    let existing = &mut enriched[idx];
                    if existing["canPlay"].as_bool() != Some(true) {
                        let lbl = match &ig.launch_target {
                            LaunchTarget::SteamAppId(_) => "Steam",
                            LaunchTarget::Executable(_) => "EXE",
                        };
                        let lpath = match &ig.launch_target {
                            LaunchTarget::SteamAppId(id) => format!("steam://rungameid/{id}"),
                            LaunchTarget::Executable(p) => p.display().to_string(),
                        };
                        existing["canPlay"] = json!(true);
                        existing["launchLabel"] = json!(lbl);
                        existing["launchPath"] = json!(lpath);
                        let primary_gid = existing["gameId"].as_str().unwrap_or("").to_string();
                        if !primary_gid.is_empty() {
                            new_launch_map.insert(primary_gid, ig.launch_target.clone());
                        }
                    }
                    continue;
                }
                let (poster_url, hero_url, _) = ctx.artwork.cached_info(&gid, false);
                let launch_label = match &ig.launch_target {
                    LaunchTarget::SteamAppId(_) => "Steam",
                    LaunchTarget::Executable(_) => "EXE",
                };
                let launch_path_str = match &ig.launch_target {
                    LaunchTarget::SteamAppId(id) => format!("steam://rungameid/{id}"),
                    LaunchTarget::Executable(p) => p.display().to_string(),
                };
                new_launch_map.insert(gid.clone(), ig.launch_target.clone());
                let kind = if ig.source_app == "Steam" {
                    "steam"
                } else if ig.source_app == "Epic" {
                    "epic"
                } else {
                    "installed"
                };
                let mtime = std::fs::metadata(&ig.install_dir)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs());

                enriched.push(json!({
                    "gameId": gid,
                    "gameName": ig.title,
                    "sourceKind": kind,
                    "sourceApp": ig.source_app,
                    "externalId": ig.external_id,
                    "path": ig.install_dir.display().to_string(),
                    "fileCount": 0,
                    "totalBytes": 0,
                    "totalFormatted": "Installed",
                    "lastModifiedUnix": mtime,
                    "lastModifiedUtc": mtime.map(format_unix_utc),
                    "playtime": null,
                    "coverUrl": poster_url,
                    "heroUrl": hero_url,
                    "canPlay": true,
                    "launchLabel": launch_label,
                    "launchPath": launch_path_str,
                    "snapshotCount": 0,
                    "latestSnapshotUtc": null,
                    "note": "Installed game (no save folder linked yet)",
                    "hasSave": false,
                    "saveRoots": [],
                }));
            }

            if let Ok(mut lm) = ctx.launch_map.lock() {
                *lm = new_launch_map;
            }

            recent_snaps.sort_by(|a, b| {
                b["createdUtc"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(a["createdUtc"].as_str().unwrap_or(""))
            });
            recent_snaps.truncate(6);

            let user_name = std::env::var("USERNAME")
                .or_else(|_| std::env::var("USER"))
                .unwrap_or_else(|_| "Player".into());

            Ok(json!({
                "games": enriched,
                "memoryCards": memory_cards,
                "recentSnapshots": recent_snaps,
                "hiddenCount": hidden_count,
                "installedCount": installed.len(),
                "sidebarCollapsed": settings.sidebar_collapsed,
                "userName": user_name,
                "hasSgdbKey": settings.steamgriddb_api_key.as_deref().is_some_and(|k| !k.trim().is_empty()),
                "vaultRoot": ctx.vault.root().display().to_string(),
                "vaultBytesFormatted": format_bytes(vault_bytes),
                "backedUpGames": backed_games,
            }))
        }
        "fetch_artwork" => {
            let force = msg.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
            let generation = ctx.fetch_gen.fetch_add(1, Ordering::SeqCst) + 1;

            let custom = CustomGamesFile::load(&ctx.custom_path).map_err(|e| e.to_string())?;
            let settings = AppSettings::load(&ctx.settings_path);
            let items = scan_all(&custom, &[], None, false);
            let extra_dirs: Vec<PathBuf> = settings
                .game_install_dirs
                .iter()
                .map(PathBuf::from)
                .collect();
            let epic_dir = default_epic_dir();
            let installed =
                discover_installed_games(&default_steam_roots(), epic_dir.as_deref(), &extra_dirs);
            let mut queue: Vec<ArtworkRequest> = items
                .into_iter()
                .filter(|it| !settings.ignored_game_ids.contains(&it.game_id))
                .map(|it| ArtworkRequest {
                    game_id: it.game_id,
                    game_name: it.game_name,
                    source_kind: it.source_kind,
                    external_id: it.external_id,
                    local_cover_path: it.cover_local_path,
                })
                .filter(|req| ctx.artwork.needs_fetch(req, force))
                .collect();
            for ig in installed {
                let gid = format!("inst-{}", ig.game_key);
                if settings.ignored_game_ids.contains(&gid) {
                    continue;
                }
                let req = ArtworkRequest {
                    game_id: gid,
                    game_name: ig.title,
                    source_kind: if ig.source_app == "Steam" {
                        "steam".into()
                    } else {
                        "installed".into()
                    },
                    external_id: ig.external_id,
                    local_cover_path: None,
                };
                if ctx.artwork.needs_fetch(&req, force) {
                    queue.push(req);
                }
            }

            let total = queue.len();
            if total == 0 {
                return Ok(json!({ "started": false, "total": 0 }));
            }

            let cache = ctx.artwork.clone();
            let gen_ref = ctx.fetch_gen.clone();
            let proxy = ctx.proxy.clone();
            let sgdb_key = settings.steamgriddb_api_key.clone();

            thread::spawn(move || {
                let workers = 3.min(total.max(1));
                let work = Arc::new(Mutex::new(queue));
                let done = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let found = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let mut handles = Vec::with_capacity(workers);

                for _ in 0..workers {
                    let work = work.clone();
                    let done = done.clone();
                    let found = found.clone();
                    let cache = cache.clone();
                    let gen_ref = gen_ref.clone();
                    let proxy = proxy.clone();
                    let sgdb_key = sgdb_key.clone();

                    handles.push(thread::spawn(move || {
                        loop {
                            if gen_ref.load(Ordering::SeqCst) != generation {
                                break;
                            }
                            let next = work.lock().ok().and_then(|mut q| q.pop());
                            let Some(req) = next else { break };
                            let (poster_url, hero_url, resolved_title) =
                                cache.fetch_for_game(&req, sgdb_key.as_deref());
                            if gen_ref.load(Ordering::SeqCst) != generation {
                                break;
                            }
                            let idx = done.fetch_add(1, Ordering::Relaxed) + 1;
                            if poster_url.is_some()
                                || hero_url.is_some()
                                || resolved_title.is_some()
                            {
                                found.fetch_add(1, Ordering::Relaxed);
                            }
                            let payload = json!({
                                "type": "artwork",
                                "gameId": req.game_id,
                                "coverUrl": poster_url,
                                "heroUrl": hero_url,
                                "resolvedTitle": resolved_title,
                                "done": idx,
                                "total": total,
                            });
                            let enc = serde_json::to_string(&payload).unwrap_or_default();
                            let script =
                                format!("window.__slotoneEvent && window.__slotoneEvent({enc});");
                            let _ = proxy.send_event(UserEvent::EvalScript(script));
                        }
                    }));
                }

                for h in handles {
                    let _ = h.join();
                }
                if gen_ref.load(Ordering::SeqCst) == generation {
                    cache.save_index();
                    let finish = json!({
                        "type": "artwork_done",
                        "total": total,
                        "found": found.load(Ordering::Relaxed),
                    });
                    let enc = serde_json::to_string(&finish).unwrap_or_default();
                    let script = format!("window.__slotoneEvent && window.__slotoneEvent({enc});");
                    let _ = proxy.send_event(UserEvent::EvalScript(script));
                }
            });

            Ok(json!({ "started": true, "total": total }))
        }
        "launch_game" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let target = ctx
                .launch_map
                .lock()
                .ok()
                .and_then(|m| m.get(gid).cloned())
                .ok_or_else(|| {
                    "No executable linked to this game yet. Click 'Link .exe' first.".to_string()
                })?;
            launch_game_target(&target)?;
            Ok(json!({ "launched": true }))
        }
        "restore_and_play" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let sid = msg.get("snapshotId").and_then(|v| v.as_str()).unwrap_or("");
            let rep =
                restore_snapshot(&ctx.vault, gid, sid, None, true).map_err(|e| e.to_string())?;
            let target = ctx.launch_map.lock().ok().and_then(|m| m.get(gid).cloned());
            let mut launched = false;
            if let Some(t) = target {
                launch_game_target(&t)?;
                launched = true;
            }
            Ok(json!({ "report": rep, "launched": launched }))
        }
        "pick_exe" => {
            let picked = rfd::FileDialog::new()
                .add_filter("Executable", &["exe"])
                .pick_file()
                .map(|p| p.display().to_string());
            Ok(json!({ "path": picked }))
        }
        "link_exe" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let exe = msg.get("exePath").and_then(|v| v.as_str()).unwrap_or("");
            if gid.is_empty() || !Path::new(exe).is_file() {
                return Err("Select a valid .exe file.".into());
            }
            let mut s = AppSettings::load(&ctx.settings_path);
            s.custom_game_exes.insert(gid.to_string(), exe.to_string());
            s.save(&ctx.settings_path)?;
            if let Ok(mut lm) = ctx.launch_map.lock() {
                lm.insert(
                    gid.to_string(),
                    LaunchTarget::Executable(PathBuf::from(exe)),
                );
            }
            Ok(json!({ "linked": true, "exePath": exe }))
        }
        "add_game_dir" => {
            let dir = msg.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if dir.trim().is_empty() || !Path::new(dir.trim()).is_dir() {
                return Err("Select a valid folder.".into());
            }
            let mut s = AppSettings::load(&ctx.settings_path);
            if !s.game_install_dirs.iter().any(|x| x == dir.trim()) {
                s.game_install_dirs.push(dir.trim().to_string());
                s.save(&ctx.settings_path)?;
            }
            Ok(json!({ "dirs": s.game_install_dirs }))
        }
        "remove_game_dir" => {
            let dir = msg.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let mut s = AppSettings::load(&ctx.settings_path);
            s.game_install_dirs.retain(|x| x != dir);
            s.save(&ctx.settings_path)?;
            Ok(json!({ "dirs": s.game_install_dirs }))
        }
        "set_sidebar" => {
            let collapsed = msg
                .get("collapsed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut s = AppSettings::load(&ctx.settings_path);
            s.sidebar_collapsed = collapsed;
            s.save(&ctx.settings_path)?;
            Ok(json!({ "collapsed": collapsed }))
        }
        "get_settings" => {
            let s = AppSettings::load(&ctx.settings_path);
            let custom = CustomGamesFile::load(&ctx.custom_path).unwrap_or_default();
            let all_items = scan_all(&custom, &[], None, false);
            let hidden_games: Vec<Value> = all_items
                .into_iter()
                .filter(|it| s.ignored_game_ids.contains(&it.game_id))
                .map(|it| json!({ "gameId": it.game_id, "gameName": it.game_name, "sourceApp": it.source_app }))
                .collect();
            Ok(json!({
                "hasSgdbKey": s.steamgriddb_api_key.as_deref().is_some_and(|k| !k.trim().is_empty()),
                "steamgriddbApiKey": s.steamgriddb_api_key.unwrap_or_default(),
                "gameInstallDirs": s.game_install_dirs,
                "hiddenGames": hidden_games,
            }))
        }
        "save_settings" => {
            let mut s = AppSettings::load(&ctx.settings_path);
            if let Some(key) = msg.get("steamgriddbApiKey").and_then(|v| v.as_str()) {
                let t = key.trim();
                s.steamgriddb_api_key = if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                };
            }
            s.save(&ctx.settings_path)?;
            if msg.get("clearCache").and_then(|v| v.as_bool()) == Some(true) {
                ctx.fetch_gen.fetch_add(1, Ordering::SeqCst);
                ctx.artwork.clear()?;
            }
            Ok(json!({ "saved": true }))
        }
        "hide_game" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            if !gid.is_empty() {
                let mut s = AppSettings::load(&ctx.settings_path);
                if !s.ignored_game_ids.iter().any(|x| x == gid) {
                    s.ignored_game_ids.push(gid.to_string());
                    s.save(&ctx.settings_path)?;
                }
            }
            Ok(json!({ "hidden": true }))
        }
        "unhide_game" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let mut s = AppSettings::load(&ctx.settings_path);
            s.ignored_game_ids.retain(|x| x != gid);
            s.save(&ctx.settings_path)?;
            Ok(json!({ "hidden": false }))
        }
        "history" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let snaps = ctx.vault.list_snapshots(gid).map_err(|e| e.to_string())?;
            Ok(json!({ "snapshots": snaps }))
        }
        "game_files" => {
            let path = msg.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let items = list_save_files(Path::new(path), 80);
            let mapped: Vec<Value> = items
                .into_iter()
                .map(|(name, size, mt)| {
                    json!({
                        "name": name,
                        "sizeFormatted": format_bytes(size),
                        "modifiedUtc": mt.map(format_unix_utc),
                    })
                })
                .collect();
            Ok(json!({ "files": mapped }))
        }
        "open_folder" => {
            let raw_path = msg.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let p = Path::new(raw_path);
            let dir = if p.is_file() {
                p.parent().unwrap_or(p)
            } else {
                p
            };
            if !dir.exists() {
                return Err("Folder does not exist on disk.".into());
            }
            open_in_file_manager(dir)?;
            Ok(json!({ "opened": true }))
        }
        "snapshot" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let name = msg.get("gameName").and_then(|v| v.as_str()).unwrap_or(gid);
            let kind = msg
                .get("sourceKind")
                .and_then(|v| v.as_str())
                .unwrap_or("custom");
            let path = msg.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let note = msg
                .get("note")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let (meta, created) =
                create_snapshot(&ctx.vault, gid, name, kind, Path::new(path), note, true)
                    .map_err(|e| e.to_string())?;
            Ok(json!({ "snapshot": meta, "created": created }))
        }
        "restore" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let sid = msg.get("snapshotId").and_then(|v| v.as_str()).unwrap_or("");
            let rep =
                restore_snapshot(&ctx.vault, gid, sid, None, true).map_err(|e| e.to_string())?;
            Ok(json!({ "report": rep }))
        }
        "pin" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let sid = msg.get("snapshotId").and_then(|v| v.as_str()).unwrap_or("");
            let pinned = msg.get("pinned").and_then(|v| v.as_bool()).unwrap_or(true);
            let meta = ctx
                .vault
                .toggle_pin(gid, sid, pinned)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "snapshot": meta }))
        }
        "verify" => {
            let rep = ctx.vault.verify().map_err(|e| e.to_string())?;
            Ok(json!({ "report": rep }))
        }
        "clean" => {
            let keep = msg.get("keep").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
            let rep = ctx.vault.clean(keep).map_err(|e| e.to_string())?;
            Ok(json!({ "report": rep }))
        }
        "pick_folder" => {
            let picked = rfd::FileDialog::new()
                .pick_folder()
                .map(|p| p.display().to_string());
            Ok(json!({ "path": picked }))
        }
        "add_custom" => {
            let name = msg.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let kind = msg
                .get("sourceKind")
                .and_then(|v| v.as_str())
                .unwrap_or("custom");
            let path = msg.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let note = msg
                .get("note")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if name.trim().is_empty() || path.trim().is_empty() {
                Err("Name and folder path are required.".to_string())
            } else {
                let mut file =
                    CustomGamesFile::load(&ctx.custom_path).map_err(|e| e.to_string())?;
                let def = make_custom_game(name.trim(), kind, vec![path.trim().to_string()], note);
                let id = def.id.clone();
                file.games.retain(|g| g.id != id);
                file.path_fingerprints.insert(id.clone(), def.paths.clone());
                file.games.push(def);
                file.save(&ctx.custom_path).map_err(|e| e.to_string())?;
                Ok(json!({ "gameId": id }))
            }
        }
        "sync_folder" => {
            let remote_dir = msg.get("path").and_then(|v| v.as_str()).unwrap_or("");
            if remote_dir.trim().is_empty() {
                Err("Select a sync folder first.".to_string())
            } else {
                let remote =
                    Vault::open(PathBuf::from(remote_dir.trim())).map_err(|e| e.to_string())?;
                let rep = sync_vaults(&ctx.vault, &remote).map_err(|e| e.to_string())?;
                Ok(json!({ "report": rep }))
            }
        }
        other => Err(format!("Unknown action: {other}")),
    })();

    match result {
        Ok(data) => json!({ "id": req_id, "ok": true, "data": data }),
        Err(err) => json!({ "id": req_id, "ok": false, "error": err }),
    }
}

fn open_in_file_manager(dir: &Path) -> Result<(), String> {
    let status = if cfg!(windows) {
        std::process::Command::new("explorer").arg(dir).spawn()
    } else if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(dir).spawn()
    } else {
        std::process::Command::new("xdg-open").arg(dir).spawn()
    };
    status.map(|_| ()).map_err(|e| e.to_string())
}
