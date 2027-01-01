use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};
use slotone_core::discovery::list_save_files;
use slotone_core::{
    CustomGamesFile, InstalledGame, LaunchTarget, SnapshotMeta, Vault, apply_save_install,
    create_snapshot_on_branch, discover_installed_games, export_rescue_pack, format_bytes,
    format_unix_utc, inspect_rescue_pack, inspect_save_install, launch_game_target,
    link_save_to_game, make_custom_game, normalize_match_key, restore_rescue_pack,
    restore_snapshot, scan_all, sync_vault_with_remote, sync_vaults_cancellable,
};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::window::WindowBuilder;
use wry::http::{Response, header};
use wry::{DragDropEvent, WebViewBuilder};

use crate::artwork::{AppSettings, ArtworkCache, ArtworkRequest};
use crate::community::{
    CommunitySaveItem, download_allowlisted_file, resolve_gamebanana_file, search_community_saves,
};
use crate::drive_auth::{
    KeyringTokenStore, LoopbackOAuthListener, TokenStore, build_authorize_url,
    exchange_code_for_tokens, generate_pkce, refresh_access_token, revoke_token,
};
use crate::drive_sync::{DriveOfflineQueue, DriveRemote};
use crate::nxm::{
    NxmLink, is_nxm_handler_registered, register_nxm_handler, resolve_and_download_nxm,
    unregister_nxm_handler,
};
use crate::telemetry::{
    ActiveSessions, StoreMetaCache, TelemetryStore, fetch_steam_store_metadata, franchise_key,
    inspect_local_game_info, now_unix,
};

const INDEX_HTML: &str = include_str!("../static/index.html");
const TOKENS_CSS: &str = include_str!("../static/tokens.css");
const STYLES_CSS: &str = include_str!("../static/styles.css");
const IPC_JS: &str = include_str!("../static/modules/ipc.js");
const FORMAT_JS: &str = include_str!("../static/modules/format.js");
const HEALTH_JS: &str = include_str!("../static/modules/health.js");
const BLOCKS_JS: &str = include_str!("../static/modules/blocks.js");
const I18N_JS: &str = include_str!("../static/modules/i18n.js");
const APP_JS: &str = include_str!("../static/app.js");
const FONT_DISPLAY_700: &[u8] = include_bytes!("../static/fonts/bricolage-grotesque-700.woff2");
const FONT_SANS_400: &[u8] = include_bytes!("../static/fonts/atkinson-hyperlegible-next-400.woff2");
const FONT_SANS_700: &[u8] = include_bytes!("../static/fonts/atkinson-hyperlegible-next-700.woff2");

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn embedded_font_faces_css() -> String {
    format!(
        "@font-face{{font-family:\"Bricolage Grotesque\";font-style:normal;font-weight:700;font-display:swap;src:url(\"data:font/woff2;base64,{}\") format(\"woff2\");}}\n\
         @font-face{{font-family:\"Atkinson Hyperlegible Next\";font-style:normal;font-weight:400;font-display:swap;src:url(\"data:font/woff2;base64,{}\") format(\"woff2\");}}\n\
         @font-face{{font-family:\"Atkinson Hyperlegible Next\";font-style:normal;font-weight:700;font-display:swap;src:url(\"data:font/woff2;base64,{}\") format(\"woff2\");}}",
        encode_base64(FONT_DISPLAY_700),
        encode_base64(FONT_SANS_400),
        encode_base64(FONT_SANS_700),
    )
}

pub(crate) fn assemble_frontend_html() -> String {
    let css = format!(
        "{}\n{}\n{}",
        embedded_font_faces_css(),
        TOKENS_CSS,
        STYLES_CSS
    );
    let js = format!("{IPC_JS}\n{FORMAT_JS}\n{HEALTH_JS}\n{BLOCKS_JS}\n{I18N_JS}\n{APP_JS}");
    INDEX_HTML
        .replace("/*__SLOTONE_CSS__*/", &css)
        .replace("/*__SLOTONE_JS__*/", &js)
}

#[derive(Debug)]
enum UserEvent {
    EvalScript(String),
    TrayShow,
    TrayQuit,
}

type LocalGameInfo = (Option<String>, Option<String>, Option<u64>);

struct UiContext {
    vault: Vault,
    data_root: PathBuf,
    custom_path: PathBuf,
    settings_path: PathBuf,
    telemetry_path: PathBuf,
    store_meta_path: PathBuf,
    artwork: ArtworkCache,
    telemetry: Arc<Mutex<TelemetryStore>>,
    store_meta: Arc<Mutex<StoreMetaCache>>,
    active_sessions: ActiveSessions,
    fetch_gen: Arc<AtomicU64>,
    launch_map: Arc<Mutex<HashMap<String, LaunchTarget>>>,
    local_info_cache: Arc<Mutex<HashMap<String, LocalGameInfo>>>,
    initial_nxm: Arc<Mutex<Option<String>>>,
    op_cancels: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    find_save_baseline: Arc<Mutex<Option<slotone_core::discovery::SaveBaseline>>>,
    auto_backup: Arc<crate::auto_backup::AutoBackupService>,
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

pub fn run_gui(
    vault_dir: PathBuf,
    custom_path: PathBuf,
    initial_nxm: Option<String>,
) -> Result<(), String> {
    let vault = Vault::open(&vault_dir).map_err(|e| e.to_string())?;
    let data_root = custom_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let settings_path = data_root.join("settings.json");
    let telemetry_path = data_root.join("telemetry.json");
    let store_meta_path = data_root.join("covers").join("store_meta.json");
    let artwork = ArtworkCache::open(&data_root);
    let telemetry = Arc::new(Mutex::new(TelemetryStore::load(&telemetry_path)));
    let store_meta = Arc::new(Mutex::new(StoreMetaCache::load(&store_meta_path)));
    let active_sessions: ActiveSessions = Arc::new(Mutex::new(HashMap::new()));

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let manifest_data_root = data_root.clone();
    thread::spawn(move || {
        let _ = crate::manifest_sync::refresh_ludusavi_manifest_cache(&manifest_data_root, false);
    });

    let window = WindowBuilder::new()
        .with_title("SlotOne — Save Library & Game Hub")
        .with_inner_size(tao::dpi::LogicalSize::new(1420.0, 890.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(1020.0, 660.0))
        .build(&event_loop)
        .map_err(|e| e.to_string())?;

    let html = assemble_frontend_html();

    let initial_settings = AppSettings::load(&settings_path);
    let auto_backup = crate::auto_backup::AutoBackupService::start(
        vault.clone(),
        initial_settings.auto_backup_enabled,
    );
    let ctx = Arc::new(UiContext {
        vault,
        data_root,
        custom_path,
        settings_path,
        telemetry_path,
        store_meta_path,
        artwork: artwork.clone(),
        telemetry,
        store_meta,
        active_sessions,
        fetch_gen: Arc::new(AtomicU64::new(0)),
        launch_map: Arc::new(Mutex::new(HashMap::new())),
        local_info_cache: Arc::new(Mutex::new(HashMap::new())),
        initial_nxm: Arc::new(Mutex::new(initial_nxm)),
        op_cancels: Arc::new(Mutex::new(HashMap::new())),
        find_save_baseline: Arc::new(Mutex::new(None)),
        auto_backup,
        proxy: proxy.clone(),
    });

    let ctx_ipc = ctx.clone();
    let dnd_proxy = ctx.proxy.clone();
    let art_proto = artwork;
    let webview = WebViewBuilder::new()
        .with_drag_drop_handler(move |event| {
            match event {
                DragDropEvent::Enter { .. } => {
                    let _ = dnd_proxy.send_event(UserEvent::EvalScript(
                        "window.__slotoneEvent && window.__slotoneEvent({\"type\":\"drag_state\",\"active\":true});".into(),
                    ));
                    true
                }
                DragDropEvent::Leave => {
                    let _ = dnd_proxy.send_event(UserEvent::EvalScript(
                        "window.__slotoneEvent && window.__slotoneEvent({\"type\":\"drag_state\",\"active\":false});".into(),
                    ));
                    true
                }
                DragDropEvent::Drop { paths, .. } => {
                    let strs: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                    let ev = json!({ "type": "file_dropped", "paths": strs });
                    let enc = serde_json::to_string(&ev).unwrap_or_default();
                    let _ = dnd_proxy.send_event(UserEvent::EvalScript(format!(
                        "window.__slotoneEvent && window.__slotoneEvent({enc});"
                    )));
                    true
                }
                _ => false,
            }
        })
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
            let Ok(msg) = serde_json::from_str::<Value>(&body) else {
                send_ipc_reply(
                    &ctx_ipc.proxy,
                    json!({ "id": null, "ok": false, "error": "Invalid JSON IPC message" }),
                );
                return;
            };
            let req_id = msg.get("id").cloned().unwrap_or(Value::Null);
            let req_num = req_id.as_u64();
            let action = msg.get("action").and_then(|v| v.as_str()).unwrap_or("");

            if action == "cancel_op" {
                let target_id = msg.get("opId").and_then(|v| v.as_u64());
                let mut cancelled = 0usize;
                if let Ok(guard) = ctx_ipc.op_cancels.lock() {
                    if let Some(tid) = target_id {
                        if let Some(flag) = guard.get(&tid) {
                            flag.store(true, Ordering::Relaxed);
                            cancelled = 1;
                        }
                    } else {
                        for flag in guard.values() {
                            flag.store(true, Ordering::Relaxed);
                            cancelled += 1;
                        }
                    }
                }
                send_ipc_reply(
                    &ctx_ipc.proxy,
                    json!({ "id": req_id, "ok": true, "data": { "cancelledCount": cancelled } }),
                );
                return;
            }

            if action == "preview_rescue" {
                let Some(zip_path) = rfd::FileDialog::new()
                    .add_filter("SlotOne Rescue Pack", &["zip"])
                    .pick_file()
                else {
                    send_ipc_reply(
                        &ctx_ipc.proxy,
                        json!({ "id": req_id, "ok": true, "data": { "cancelled": true } }),
                    );
                    return;
                };
                let proxy = ctx_ipc.proxy.clone();
                let cancels = ctx_ipc.op_cancels.clone();
                let cancel = Arc::new(AtomicBool::new(false));
                if let Some(n) = req_num
                    && let Ok(mut g) = cancels.lock()
                {
                    g.insert(n, Arc::clone(&cancel));
                }
                emit_event(
                    &proxy,
                    &json!({ "type": "op_progress", "opId": req_num, "action": "preview_rescue", "label": "Inspecting Rescue Pack…", "active": true }),
                );
                thread::spawn(move || {
                    let reply = match inspect_rescue_pack(&zip_path) {
                        Ok(preview) if !cancel.load(Ordering::Relaxed) => json!({
                            "id": req_id,
                            "ok": true,
                            "data": { "zipPath": zip_path.display().to_string(), "preview": preview }
                        }),
                        Ok(_) => {
                            json!({ "id": req_id, "ok": false, "error": "Cancelled by user." })
                        }
                        Err(e) => json!({ "id": req_id, "ok": false, "error": e.to_string() }),
                    };
                    if let Some(n) = req_num
                        && let Ok(mut g) = cancels.lock()
                    {
                        g.remove(&n);
                    }
                    emit_event(
                        &proxy,
                        &json!({ "type": "op_progress", "opId": req_num, "active": false }),
                    );
                    send_ipc_reply(&proxy, reply);
                });
                return;
            }

            if is_blocking_worker_action(action) {
                let ctx_w = Arc::clone(&ctx_ipc);
                let action_str = action.to_string();
                let cancel = Arc::new(AtomicBool::new(false));
                if let Some(n) = req_num
                    && let Ok(mut g) = ctx_w.op_cancels.lock()
                {
                    g.insert(n, Arc::clone(&cancel));
                }
                if let Some(label) = operation_progress_label(&action_str) {
                    emit_event(
                        &ctx_w.proxy,
                        &json!({ "type": "op_progress", "opId": req_num, "action": action_str, "label": label, "active": true }),
                    );
                }
                thread::spawn(move || {
                    let reply = handle_ipc_parsed(&msg, &ctx_w, &cancel);
                    if let Some(n) = req_num
                        && let Ok(mut g) = ctx_w.op_cancels.lock()
                    {
                        g.remove(&n);
                    }
                    if operation_progress_label(&action_str).is_some() {
                        emit_event(
                            &ctx_w.proxy,
                            &json!({ "type": "op_progress", "opId": req_num, "active": false }),
                        );
                    }
                    send_ipc_reply(&ctx_w.proxy, reply);
                });
                return;
            }

            let dummy_cancel = AtomicBool::new(false);
            let reply = handle_ipc_parsed(&msg, &ctx_ipc, &dummy_cancel);
            send_ipc_reply(&ctx_ipc.proxy, reply);
        })
        .build(&window)
        .map_err(|e| e.to_string())?;

    let tray_menu = tray_icon::menu::Menu::new();
    let tray_show = tray_icon::menu::MenuItem::new("Open SlotOne", true, None);
    let tray_quit = tray_icon::menu::MenuItem::new("Quit SlotOne", true, None);
    let show_id = tray_show.id().clone();
    let quit_id = tray_quit.id().clone();
    let _ = tray_menu.append_items(&[&tray_show, &tray_quit]);
    let tray_rgba = [232u8, 95, 96, 255].repeat(16 * 16);
    let _tray_icon = tray_icon::Icon::from_rgba(tray_rgba, 16, 16)
        .ok()
        .and_then(|icon| {
            tray_icon::TrayIconBuilder::new()
                .with_menu(Box::new(tray_menu))
                .with_tooltip("SlotOne — Save Time Machine")
                .with_icon(icon)
                .build()
                .ok()
        });
    let tray_proxy = proxy.clone();
    thread::spawn(move || {
        let rx = tray_icon::menu::MenuEvent::receiver();
        while let Ok(ev) = rx.recv() {
            if ev.id == show_id {
                let _ = tray_proxy.send_event(UserEvent::TrayShow);
            } else if ev.id == quit_id {
                let _ = tray_proxy.send_event(UserEvent::TrayQuit);
            }
        }
    });

    let close_settings_path = ctx.settings_path.clone();
    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::UserEvent(UserEvent::EvalScript(script)) => {
                let _ = webview.evaluate_script(&script);
            }
            Event::UserEvent(UserEvent::TrayShow) => {
                window.set_visible(true);
                window.set_focus();
            }
            Event::UserEvent(UserEvent::TrayQuit) => {
                *control_flow = ControlFlow::Exit;
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if AppSettings::load(&close_settings_path).minimize_to_tray {
                    window.set_visible(false);
                } else {
                    *control_flow = ControlFlow::Exit;
                }
            }
            _ => {}
        }
    });
}

fn send_ipc_reply(proxy: &EventLoopProxy<UserEvent>, reply: Value) {
    let encoded = serde_json::to_string(&reply).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!("window.__slotoneReceive && window.__slotoneReceive({encoded});");
    let _ = proxy.send_event(UserEvent::EvalScript(script));
}

pub(crate) fn is_blocking_worker_action(action: &str) -> bool {
    matches!(
        action,
        "scan"
            | "history"
            | "snapshot"
            | "restore"
            | "restore_and_play"
            | "pin"
            | "verify"
            | "clean"
            | "sync_folder"
            | "drive_status"
            | "drive_connect"
            | "drive_sync_now"
            | "drive_toggle_pause"
            | "drive_disconnect"
            | "cloud_shield_check"
            | "rescue_test_restore"
            | "compare_conflict"
            | "get_settings"
            | "launch_game"
            | "game_details"
            | "game_files"
            | "restore_rescue"
            | "inspect_save_install"
            | "apply_save_install"
            | "search_community_saves"
            | "download_community_save"
            | "resolve_nxm"
            | "find_save_start"
            | "find_save_diff"
    )
}

fn operation_progress_label(action: &str) -> Option<&'static str> {
    match action {
        "scan" => Some("Scanning libraries…"),
        "snapshot" => Some("Saving snapshot…"),
        "restore" => Some("Restoring save safely…"),
        "restore_and_play" => Some("Restoring & launching…"),
        "verify" => Some("Verifying vault blobs…"),
        "clean" => Some("Cleaning old snapshots…"),
        "sync_folder" => Some("Syncing vault folder…"),
        "apply_save_install" => Some("Installing save pack…"),
        "find_save_start" => Some("Capturing save baseline…"),
        "find_save_diff" => Some("Checking changed save folders…"),
        _ => None,
    }
}

fn handle_ipc_parsed(msg: &Value, ctx: &UiContext, cancel: &AtomicBool) -> Value {
    let req_id = msg.get("id").cloned().unwrap_or(Value::Null);
    let action = msg.get("action").and_then(|v| v.as_str()).unwrap_or("");

    let result: Result<Value, String> = (|| match action {
        "scan" => {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled by user.".into());
            }
            let filter = msg.get("source").and_then(|v| v.as_str());
            let custom = load_all_custom_and_manifest_games(&ctx.custom_path, &ctx.data_root);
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
                let backup_health = summarize_backups(&snaps);
                if let Some(latest) = snaps.first() {
                    recent_snaps.push(build_recent_snapshot_json(
                        &it.game_id,
                        &display_name,
                        &it.source_kind,
                        &it.source_app,
                        latest,
                    ));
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
                        "snapshotCount": backup_health.snapshot_count,
                        "healthySnapshotCount": backup_health.healthy_snapshot_count,
                        "unhealthySnapshotCount": backup_health.unhealthy_snapshot_count,
                        "latestHealthWarning": backup_health.latest_health_warning,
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
                    "snapshotCount": backup_health.snapshot_count,
                    "healthySnapshotCount": backup_health.healthy_snapshot_count,
                    "unhealthySnapshotCount": backup_health.unhealthy_snapshot_count,
                    "latestHealthWarning": backup_health.latest_health_warning,
                    "lastHealthySnapshotId": backup_health.last_healthy_snapshot_id,
                    "lastHealthySnapshotUtc": backup_health.last_healthy_snapshot_utc,
                    "recentBlocks": backup_health.recent_blocks,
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
                        | "battlenet"
                        | "xbox"
                        | "steam-emu"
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
                    let new_bytes = prev_bytes + it.total_bytes;
                    existing["fileCount"] = json!(prev_files + it.file_count as u64);
                    existing["totalBytes"] = json!(new_bytes);
                    existing["totalFormatted"] = json!(format_bytes(new_bytes));
                    merge_backup_health_into_game(existing, &backup_health);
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

                let (fav, total_played, last_played) = ctx
                    .telemetry
                    .lock()
                    .ok()
                    .and_then(|t| {
                        t.games
                            .get(&it.game_id)
                            .map(|g| (g.favorite, g.total_seconds, g.last_played_unix))
                    })
                    .unwrap_or((false, 0, None));
                let active_since = ctx
                    .active_sessions
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&it.game_id).copied());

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
                    "snapshotCount": backup_health.snapshot_count,
                    "healthySnapshotCount": backup_health.healthy_snapshot_count,
                    "unhealthySnapshotCount": backup_health.unhealthy_snapshot_count,
                    "latestSnapshotUtc": backup_health.latest_snapshot_utc,
                    "latestHealthWarning": backup_health.latest_health_warning,
                    "lastHealthySnapshotId": backup_health.last_healthy_snapshot_id,
                    "lastHealthySnapshotUtc": backup_health.last_healthy_snapshot_utc,
                    "recentBlocks": backup_health.recent_blocks,
                    "note": it.note,
                    "hasSave": true,
                    "favorite": fav,
                    "totalPlayedSeconds": total_played,
                    "lastPlayedUnix": last_played,
                    "activeSinceUnix": active_since,
                    "franchiseKey": franchise_key(&display_name),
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

                let (fav, total_played, last_played) = ctx
                    .telemetry
                    .lock()
                    .ok()
                    .and_then(|t| {
                        t.games
                            .get(&gid)
                            .map(|g| (g.favorite, g.total_seconds, g.last_played_unix))
                    })
                    .unwrap_or((false, 0, None));
                let active_since = ctx
                    .active_sessions
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&gid).copied());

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
                    "healthySnapshotCount": 0,
                    "unhealthySnapshotCount": 0,
                    "latestSnapshotUtc": null,
                    "latestHealthWarning": null,
                    "lastHealthySnapshotId": null,
                    "lastHealthySnapshotUtc": null,
                    "recentBlocks": [],
                    "note": "Installed game (no save folder linked yet)",
                    "hasSave": false,
                    "favorite": fav,
                    "totalPlayedSeconds": total_played,
                    "lastPlayedUnix": last_played,
                    "activeSinceUnix": active_since,
                    "franchiseKey": franchise_key(&ig.title),
                    "saveRoots": [],
                }));
            }

            if let Ok(mut lm) = ctx.launch_map.lock() {
                *lm = new_launch_map.clone();
            }
            let watch_targets: Vec<crate::auto_backup::WatchedSaveTarget> = enriched
                .iter()
                .filter(|g| g["hasSave"].as_bool() == Some(true))
                .filter_map(|g| {
                    let gid = g["gameId"].as_str()?.to_string();
                    let exe_name = new_launch_map.get(&gid).and_then(|t| match t {
                        LaunchTarget::Executable(p) => {
                            p.file_name().map(|n| n.to_string_lossy().to_string())
                        }
                        LaunchTarget::SteamAppId(_) => None,
                    });
                    Some(crate::auto_backup::WatchedSaveTarget {
                        game_id: gid,
                        game_name: g["gameName"].as_str().unwrap_or("").to_string(),
                        source_kind: g["sourceKind"].as_str().unwrap_or("custom").to_string(),
                        save_root: PathBuf::from(g["path"].as_str()?),
                        exe_name,
                    })
                })
                .collect();
            ctx.auto_backup.update_targets(watch_targets);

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

            let custom = load_all_custom_and_manifest_games(&ctx.custom_path, &ctx.data_root);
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
        "find_save_start" => {
            let vars = slotone_core::discovery::system_template_vars();
            let baseline = slotone_core::discovery::capture_save_baseline(&vars);
            let file_count = baseline.files.len();
            if let Ok(mut guard) = ctx.find_save_baseline.lock() {
                *guard = Some(baseline);
            }
            Ok(json!({ "baselineFiles": file_count }))
        }
        "find_save_diff" => {
            let guard = ctx
                .find_save_baseline
                .lock()
                .map_err(|_| "Baseline lock poisoned".to_string())?;
            let Some(ref before) = *guard else {
                return Err("Click 'Start Watching' first, then save inside your game.".into());
            };
            let vars = slotone_core::discovery::system_template_vars();
            let candidates = slotone_core::discovery::diff_save_baseline(before, &vars);
            Ok(json!({ "candidates": candidates }))
        }
        "launch_game" => {
            let gid = msg
                .get("gameId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let target = ctx
                .launch_map
                .lock()
                .ok()
                .and_then(|m| m.get(&gid).cloned())
                .ok_or_else(|| {
                    "No executable linked to this game yet. Click 'Link .exe' first.".to_string()
                })?;
            let save_path = msg.get("savePath").and_then(|v| v.as_str()).unwrap_or("");
            let mut shield_id: Option<String> = None;
            if !save_path.is_empty() && Path::new(save_path).exists() {
                let gname = msg.get("gameName").and_then(|v| v.as_str()).unwrap_or(&gid);
                let skind = msg
                    .get("sourceKind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("custom");
                if let Ok((meta, _)) = create_snapshot_on_branch(
                    &ctx.vault,
                    &gid,
                    gname,
                    skind,
                    Path::new(save_path),
                    Some("Cloud Shield pre-launch backup".into()),
                    true,
                    Some("cloud-shield".into()),
                    false,
                ) {
                    shield_id = Some(meta.id);
                }
            }
            let started = spawn_and_track_session(ctx, &gid, &target)?;
            Ok(json!({
                "launched": true,
                "startedUnix": started,
                "cloudShieldSnapshotId": shield_id,
            }))
        }
        "cloud_shield_check" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let snaps = ctx.vault.list_snapshots(gid).map_err(|e| e.to_string())?;
            let shield = snaps
                .iter()
                .find(|s| s.branch.as_deref() == Some("cloud-shield"));
            let latest = snaps.first();
            if let (Some(sh), Some(cur)) = (shield, latest)
                && sh.id != cur.id
                && sh.tree_hash != cur.tree_hash
            {
                let diff = slotone_core::diff_snapshots(sh, cur);
                let changed_count = diff.added.len() + diff.removed.len() + diff.modified.len();
                return Ok(json!({
                    "hasPreLaunch": true,
                    "preLaunchId": sh.id,
                    "preLaunchUtc": sh.created_utc,
                    "changed": true,
                    "changedFiles": changed_count,
                    "summary": format!(
                        "Cloud Shield: {} file(s) changed since pre-launch backup ({})",
                        changed_count, sh.created_utc
                    ),
                }));
            }
            Ok(json!({ "hasPreLaunch": shield.is_some(), "changed": false }))
        }
        "restore_and_play" => {
            let gid = msg
                .get("gameId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Ok(m) = ctx.active_sessions.lock() {
                ensure_session_inactive(&m, &gid)?;
            }
            let sid = msg.get("snapshotId").and_then(|v| v.as_str());
            let confirm_flagged = msg
                .get("confirmFlagged")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let target_snap = resolve_restore_target(&ctx.vault, &gid, sid, confirm_flagged)?;
            let rep = restore_snapshot(&ctx.vault, &gid, &target_snap.id, None, true)
                .map_err(|e| e.to_string())?;
            let target = ctx
                .launch_map
                .lock()
                .ok()
                .and_then(|m| m.get(&gid).cloned());
            let mut launched = false;
            let mut started_unix = None;
            if let Some(t) = target {
                started_unix = Some(spawn_and_track_session(ctx, &gid, &t)?);
                launched = true;
            }
            Ok(json!({ "report": rep, "launched": launched, "startedUnix": started_unix }))
        }
        "end_session" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let started = ctx
                .active_sessions
                .lock()
                .ok()
                .and_then(|mut m| m.remove(gid));
            if let Some(st) = started {
                let ended = now_unix();
                let mut t = ctx
                    .telemetry
                    .lock()
                    .map_err(|_| "lock poisoned".to_string())?;
                let session = t.record_session(gid, st, ended);
                t.save(&ctx.telemetry_path)?;
                let total = t.games.get(gid).map(|g| g.total_seconds).unwrap_or(0);
                Ok(
                    json!({ "recorded": true, "session": session, "totalSeconds": total, "lastPlayedUtc": format_unix_utc(ended) }),
                )
            } else {
                Ok(json!({ "recorded": false }))
            }
        }
        "toggle_favorite" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let mut t = ctx
                .telemetry
                .lock()
                .map_err(|_| "lock poisoned".to_string())?;
            let fav = t.toggle_favorite(gid);
            t.save(&ctx.telemetry_path)?;
            Ok(json!({ "favorite": fav }))
        }
        "game_details" => {
            let gid = msg
                .get("gameId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let title = msg
                .get("gameName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let ext_id = msg
                .get("externalId")
                .and_then(|v| v.as_str())
                .map(String::from);
            let save_path_str = msg
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            let target = ctx
                .launch_map
                .lock()
                .ok()
                .and_then(|m| m.get(&gid).cloned());
            let (exe_path, install_dir) = match &target {
                Some(LaunchTarget::Executable(p)) => {
                    (Some(p.clone()), p.parent().map(PathBuf::from))
                }
                _ => (None, None),
            };
            let cached_local = ctx
                .local_info_cache
                .lock()
                .ok()
                .and_then(|c| c.get(&gid).cloned());

            let (disk_size, version, installed_unix) = match cached_local {
                Some(info) => info,
                None => {
                    // Never block the UI thread on directory walks or PE FileVersion subprocesses!
                    let cache_ref = ctx.local_info_cache.clone();
                    let proxy = ctx.proxy.clone();
                    let gid_bg = gid.clone();
                    let save_bg = PathBuf::from(&save_path_str);
                    thread::spawn(move || {
                        let (ds, ver, inst) = inspect_local_game_info(
                            install_dir.as_deref(),
                            exe_path.as_deref(),
                            &save_bg,
                        );
                        if let Ok(mut guard) = cache_ref.lock() {
                            guard.insert(gid_bg.clone(), (ds.clone(), ver.clone(), inst));
                        }
                        emit_event(
                            &proxy,
                            &json!({
                                "type": "game_local_info",
                                "gameId": gid_bg,
                                "diskSize": ds,
                                "version": ver,
                                "installedUtc": inst.map(format_unix_utc),
                            }),
                        );
                    });
                    (None, None, None)
                }
            };

            let telem = ctx
                .telemetry
                .lock()
                .ok()
                .and_then(|t| t.games.get(&gid).cloned())
                .unwrap_or_default();
            let active_since = ctx
                .active_sessions
                .lock()
                .ok()
                .and_then(|m| m.get(&gid).copied());

            let cached_store = ctx
                .store_meta
                .lock()
                .ok()
                .and_then(|m| m.entries.get(&gid).cloned());

            let resolved_appid = ext_id
                .filter(|id| id.chars().all(|c| c.is_ascii_digit()))
                .or_else(|| cached_store.as_ref().and_then(|s| s.app_id.clone()));

            if cached_store.is_none()
                && let Some(aid) = resolved_appid
            {
                let sm = ctx.store_meta.clone();
                let sm_path = ctx.store_meta_path.clone();
                let proxy = ctx.proxy.clone();
                let gid_bg = gid.clone();
                let title_bg = title.clone();
                thread::spawn(move || {
                    let meta = fetch_steam_store_metadata(&aid, &title_bg);
                    if let Ok(mut guard) = sm.lock() {
                        guard.entries.insert(gid_bg.clone(), meta.clone());
                        guard.save(&sm_path);
                    }
                    let payload = json!({
                        "type": "store_meta",
                        "gameId": gid_bg,
                        "store": meta,
                    });
                    let enc = serde_json::to_string(&payload).unwrap_or_default();
                    let script = format!("window.__slotoneEvent && window.__slotoneEvent({enc});");
                    let _ = proxy.send_event(UserEvent::EvalScript(script));
                });
            }

            Ok(json!({
                "diskSize": disk_size,
                "version": version,
                "installedUtc": installed_unix.map(format_unix_utc),
                "telemetry": {
                    "totalSeconds": telem.total_seconds,
                    "lastPlayedUtc": telem.last_played_unix.map(format_unix_utc),
                    "favorite": telem.favorite,
                    "activeSinceUnix": active_since,
                    "sessions": telem.sessions.iter().map(|s| json!({
                        "startedUtc": format_unix_utc(s.started_unix),
                        "endedUtc": format_unix_utc(s.ended_unix),
                        "durationSeconds": s.duration_seconds,
                    })).collect::<Vec<_>>(),
                },
                "store": cached_store,
                "franchiseKey": franchise_key(&title),
            }))
        }
        "open_url" => {
            let url = msg.get("url").and_then(|v| v.as_str()).unwrap_or("");
            let allowed = url.starts_with("https://store.steampowered.com/")
                || url.starts_with("https://steamcommunity.com/")
                || url.starts_with("https://www.pcgamingwiki.com/")
                || url.starts_with("https://gamebanana.com/")
                || url.starts_with("https://www.nexusmods.com/")
                || url.starts_with("https://archive.org/")
                || url.starts_with("https://www.gta5-mods.com/")
                || url.starts_with("https://github.com/Viren070/")
                || url.starts_with("https://github.com/bucanero/")
                || url.starts_with("https://github.com/PokemonHacker1337/");
            if !allowed {
                return Err("Blocked non-allowlisted URL.".into());
            }
            open_external_url(url).map(|_| json!({ "opened": true }))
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
                "hasNexusKey": s.nexus_api_key.as_deref().is_some_and(|k| !k.trim().is_empty()),
                "nexusApiKey": s.nexus_api_key.unwrap_or_default(),
                "nxmRegistered": is_nxm_handler_registered(),
                "gameInstallDirs": s.game_install_dirs,
                "hiddenGames": hidden_games,
                "autoBackupEnabled": s.auto_backup_enabled,
                "minimizeToTray": s.minimize_to_tray,
                "driveClientId": s.drive_client_id.unwrap_or_default(),
                "driveEncryptEnabled": s.drive_encrypt_enabled,
            }))
        }
        "save_settings" => {
            let mut s = AppSettings::load(&ctx.settings_path);
            if let Some(on) = msg.get("autoBackupEnabled").and_then(|v| v.as_bool()) {
                s.auto_backup_enabled = on;
                ctx.auto_backup.set_enabled(on);
            }
            if let Some(tray) = msg.get("minimizeToTray").and_then(|v| v.as_bool()) {
                s.minimize_to_tray = tray;
            }
            if let Some(cid) = msg.get("driveClientId").and_then(|v| v.as_str()) {
                let t = cid.trim();
                s.drive_client_id = if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                };
            }
            if let Some(enc) = msg.get("driveEncryptEnabled").and_then(|v| v.as_bool()) {
                s.drive_encrypt_enabled = enc;
            }
            if let Some(key) = msg.get("steamgriddbApiKey").and_then(|v| v.as_str()) {
                let t = key.trim();
                s.steamgriddb_api_key = if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                };
            }
            if let Some(key) = msg.get("nexusApiKey").and_then(|v| v.as_str()) {
                let t = key.trim();
                s.nexus_api_key = if t.is_empty() {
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
        "drive_status" => {
            let s = AppSettings::load(&ctx.settings_path);
            let connected = KeyringTokenStore
                .load_refresh_token("default")
                .ok()
                .flatten()
                .is_some();
            let q_path = ctx.data_root.join("drive_offline_queue.json");
            let q = DriveOfflineQueue::load(&q_path);
            Ok(json!({
                "connected": connected,
                "clientId": resolve_drive_client_id(&s).unwrap_or_default(),
                "accountEmail": s.drive_account_email,
                "usedBytes": s.drive_used_bytes,
                "limitBytes": s.drive_limit_bytes,
                "lastSyncUnix": s.drive_last_sync_unix,
                "paused": s.drive_paused,
                "offlineQueued": q.pending_sync,
                "lastQueueError": q.last_error,
                "encryptEnabled": s.drive_encrypt_enabled,
            }))
        }
        "drive_connect" => {
            let mut s = AppSettings::load(&ctx.settings_path);
            if let Some(cid) = msg.get("clientId").and_then(|v| v.as_str()) {
                let t = cid.trim();
                if !t.is_empty() {
                    s.drive_client_id = Some(t.to_string());
                }
            }
            let client_id = resolve_drive_client_id(&s).ok_or_else(|| {
                "Enter your Google Cloud Desktop OAuth Client ID first (or set SLOTONE_DRIVE_CLIENT_ID).".to_string()
            })?;
            let pkce = generate_pkce()?;
            let listener = LoopbackOAuthListener::bind()?;
            let auth_url = build_authorize_url(&client_id, &listener.redirect_uri, &pkce);
            open_external_url(&auth_url)?;
            let code = listener.wait_for_code(&pkce.state, std::time::Duration::from_secs(180))?;
            let tokens = exchange_code_for_tokens(
                &client_id,
                &code,
                &listener.redirect_uri,
                &pkce.verifier,
            )?;
            let refresh = tokens.refresh_token.ok_or_else(|| {
                "Google did not return a refresh token. Revoke app access and try connecting again.".to_string()
            })?;
            KeyringTokenStore.save_refresh_token("default", &refresh)?;

            let remote = DriveRemote::new(&tokens.access_token);
            if let Ok(q) = remote.fetch_quota_info() {
                s.drive_account_email = q.account_email;
                s.drive_used_bytes = Some(q.used_bytes);
                s.drive_limit_bytes = Some(q.limit_bytes);
            }
            s.drive_paused = false;
            s.save(&ctx.settings_path)?;
            Ok(json!({
                "connected": true,
                "accountEmail": s.drive_account_email,
                "usedBytes": s.drive_used_bytes,
                "limitBytes": s.drive_limit_bytes,
            }))
        }
        "drive_sync_now" => {
            let mut s = AppSettings::load(&ctx.settings_path);
            if s.drive_paused {
                return Err("Google Drive sync is paused. Resume it first.".into());
            }
            let client_id = resolve_drive_client_id(&s)
                .ok_or_else(|| "Google Drive OAuth Client ID is missing.".to_string())?;
            let refresh = KeyringTokenStore
                .load_refresh_token("default")?
                .ok_or_else(|| "Google Drive is not connected.".to_string())?;
            let tokens = refresh_access_token(&client_id, &refresh)?;
            let remote = DriveRemote::new(&tokens.access_token);
            let q_path = ctx.data_root.join("drive_offline_queue.json");
            match sync_vault_with_remote(&ctx.vault, &remote) {
                Ok(report) => {
                    DriveOfflineQueue::clear(&q_path);
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    s.drive_last_sync_unix = Some(now);
                    if let Ok(q) = remote.fetch_quota_info() {
                        s.drive_account_email = q.account_email;
                        s.drive_used_bytes = Some(q.used_bytes);
                        s.drive_limit_bytes = Some(q.limit_bytes);
                    }
                    s.save(&ctx.settings_path)?;
                    Ok(json!({
                        "report": report,
                        "lastSyncUnix": s.drive_last_sync_unix,
                        "usedBytes": s.drive_used_bytes,
                        "limitBytes": s.drive_limit_bytes,
                    }))
                }
                Err(e) => {
                    let msg_err = e.to_string();
                    DriveOfflineQueue::mark_pending(&q_path, &msg_err);
                    Err(msg_err)
                }
            }
        }
        "drive_toggle_pause" => {
            let mut s = AppSettings::load(&ctx.settings_path);
            s.drive_paused = !s.drive_paused;
            s.save(&ctx.settings_path)?;
            Ok(json!({ "paused": s.drive_paused }))
        }
        "drive_disconnect" => {
            let mut s = AppSettings::load(&ctx.settings_path);
            if let Ok(Some(refresh)) = KeyringTokenStore.load_refresh_token("default") {
                let _ = revoke_token(&refresh);
            }
            let _ = KeyringTokenStore.delete_refresh_token("default");
            s.drive_account_email = None;
            s.drive_last_sync_unix = None;
            s.drive_used_bytes = None;
            s.drive_limit_bytes = None;
            s.drive_paused = false;
            s.save(&ctx.settings_path)?;
            DriveOfflineQueue::clear(&ctx.data_root.join("drive_offline_queue.json"));
            Ok(json!({ "connected": false }))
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
            let gid = msg
                .get("gameId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let path = msg
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let proxy = ctx.proxy.clone();
            thread::spawn(move || {
                let items = list_save_files(Path::new(&path), 80);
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
                emit_event(
                    &proxy,
                    &json!({ "type": "game_files_done", "gameId": gid, "files": mapped }),
                );
            });
            Ok(json!({ "started": true }))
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
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled by user.".into());
            }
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
            let branch = msg
                .get("branch")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let pinned = msg.get("pinned").and_then(|v| v.as_bool()).unwrap_or(false);
            let skip_if_unchanged = !pinned && branch.is_none();
            let (meta, created) = create_snapshot_on_branch(
                &ctx.vault,
                gid,
                name,
                kind,
                Path::new(path),
                note,
                skip_if_unchanged,
                branch,
                pinned,
            )
            .map_err(|e| e.to_string())?;
            Ok(json!({ "snapshot": meta, "created": created }))
        }
        "restore" => {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled by user.".into());
            }
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            if let Ok(m) = ctx.active_sessions.lock() {
                ensure_session_inactive(&m, gid)?;
            }
            let sid = msg.get("snapshotId").and_then(|v| v.as_str());
            let confirm_flagged = msg
                .get("confirmFlagged")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let target_snap = resolve_restore_target(&ctx.vault, gid, sid, confirm_flagged)?;
            let rep = restore_snapshot(&ctx.vault, gid, &target_snap.id, None, true)
                .map_err(|e| e.to_string())?;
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
            let rep = ctx
                .vault
                .verify_cancellable(cancel)
                .map_err(|e| e.to_string())?;
            Ok(json!({ "report": rep }))
        }
        "clean" => {
            if cancel.load(Ordering::Relaxed) {
                return Err("Cancelled by user.".into());
            }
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
                let rep = sync_vaults_cancellable(&ctx.vault, &remote, cancel)
                    .map_err(|e| e.to_string())?;
                Ok(json!({ "report": rep }))
            }
        }
        "export_rescue" => {
            let default_name = format!(
                "SlotOne-PC-Rescue-{}.zip",
                format_unix_utc(now_unix())
                    .chars()
                    .take(10)
                    .collect::<String>()
            );
            let Some(out_zip) = rfd::FileDialog::new()
                .set_file_name(&default_name)
                .add_filter("ZIP Archive", &["zip"])
                .save_file()
            else {
                return Ok(json!({ "cancelled": true }));
            };
            let custom_path = ctx.custom_path.clone();
            let telem_path = ctx.telemetry_path.clone();
            let proxy = ctx.proxy.clone();
            thread::spawn(move || {
                let custom = match CustomGamesFile::load(&custom_path) {
                    Ok(c) => c,
                    Err(e) => {
                        emit_event(
                            &proxy,
                            &json!({ "type": "rescue_export_done", "ok": false, "error": e.to_string() }),
                        );
                        return;
                    }
                };
                let saves = scan_all(&custom, &[], None, false);
                let res = export_rescue_pack(
                    &saves,
                    &out_zip,
                    telem_path.is_file().then_some(telem_path.as_path()),
                    custom_path.is_file().then_some(custom_path.as_path()),
                    |done, total, name| {
                        let ev = json!({
                            "type": "rescue_progress",
                            "phase": "export",
                            "done": done,
                            "total": total,
                            "name": name,
                        });
                        emit_event(&proxy, &ev);
                    },
                );
                let ev = match res {
                    Ok(rep) => json!({ "type": "rescue_export_done", "ok": true, "report": rep }),
                    Err(e) => {
                        json!({ "type": "rescue_export_done", "ok": false, "error": e.to_string() })
                    }
                };
                emit_event(&proxy, &ev);
            });
            Ok(json!({ "started": true }))
        }
        "preview_rescue" => unreachable!("handled asynchronously by IPC dispatcher"),
        "restore_rescue" => {
            let zip_str = msg.get("zipPath").and_then(|v| v.as_str()).unwrap_or("");
            if zip_str.trim().is_empty() {
                return Err("Missing Rescue Pack ZIP path.".into());
            }
            let zip_path = PathBuf::from(zip_str);
            let vault = ctx.vault.clone();
            let telem_path = ctx.telemetry_path.clone();
            let custom_path = ctx.custom_path.clone();
            let telem_ref = ctx.telemetry.clone();
            let proxy = ctx.proxy.clone();
            thread::spawn(move || {
                let res = restore_rescue_pack(
                    &zip_path,
                    Some(&vault),
                    Some(&telem_path),
                    Some(&custom_path),
                    None,
                    |done, total, name| {
                        let ev = json!({
                            "type": "rescue_progress",
                            "phase": "restore",
                            "done": done,
                            "total": total,
                            "name": name,
                        });
                        let enc = serde_json::to_string(&ev).unwrap_or_default();
                        let _ = proxy.send_event(UserEvent::EvalScript(format!(
                            "window.__slotoneEvent && window.__slotoneEvent({enc});"
                        )));
                    },
                );
                let ev = match res {
                    Ok(rep) => {
                        if rep.telemetry_restored
                            && let Ok(mut guard) = telem_ref.lock()
                        {
                            *guard = TelemetryStore::load(&telem_path);
                        }
                        json!({ "type": "rescue_restore_done", "ok": true, "report": rep })
                    }
                    Err(e) => {
                        json!({ "type": "rescue_restore_done", "ok": false, "error": e.to_string() })
                    }
                };
                let enc = serde_json::to_string(&ev).unwrap_or_default();
                let _ = proxy.send_event(UserEvent::EvalScript(format!(
                    "window.__slotoneEvent && window.__slotoneEvent({enc});"
                )));
            });
            Ok(json!({ "started": true }))
        }
        "rescue_test_restore" => {
            let zip_str = msg.get("zipPath").and_then(|v| v.as_str()).unwrap_or("");
            if zip_str.trim().is_empty() {
                return Err("Missing Rescue Pack ZIP path.".into());
            }
            let tmp_dir = tempfile::tempdir().map_err(|e| e.to_string())?;
            let report = restore_rescue_pack(
                Path::new(zip_str),
                None,
                None,
                None,
                Some(tmp_dir.path()),
                |_, _, _| {},
            )
            .map_err(|e| e.to_string())?;
            if !report.checksum_errors.is_empty() {
                return Err(format!(
                    "Checksum verification failed for {} file(s): {}",
                    report.checksum_errors.len(),
                    report.checksum_errors.join(", ")
                ));
            }
            Ok(json!({
                "verified": true,
                "restoredGames": report.games_restored,
                "restoredFiles": report.files_restored,
                "dirsCreated": report.dirs_created,
            }))
        }
        "compare_conflict" => {
            let gid = msg.get("gameId").and_then(|v| v.as_str()).unwrap_or("");
            let local_id = msg
                .get("localHeadId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let remote_id = msg
                .get("remoteHeadId")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let snaps = ctx.vault.list_snapshots(gid).map_err(|e| e.to_string())?;
            let local_snap = snaps
                .iter()
                .find(|s| s.id == local_id)
                .ok_or_else(|| format!("Local snapshot '{local_id}' not found."))?;
            let remote_snap = snaps
                .iter()
                .find(|s| s.id == remote_id)
                .ok_or_else(|| format!("Remote snapshot '{remote_id}' not found."))?;
            let diff = slotone_core::diff_snapshots(local_snap, remote_snap);
            Ok(json!({
                "gameId": gid,
                "gameName": local_snap.game_name,
                "local": {
                    "id": local_snap.id,
                    "createdUtc": local_snap.created_utc,
                    "fileCount": local_snap.file_count,
                    "totalBytes": local_snap.total_bytes,
                    "device": local_snap.device,
                },
                "remote": {
                    "id": remote_snap.id,
                    "createdUtc": remote_snap.created_utc,
                    "fileCount": remote_snap.file_count,
                    "totalBytes": remote_snap.total_bytes,
                    "device": remote_snap.device,
                },
                "added": diff.added,
                "removed": diff.removed,
                "modified": diff.modified,
            }))
        }
        "consume_initial_nxm" => {
            let url = ctx.initial_nxm.lock().ok().and_then(|mut g| g.take());
            Ok(json!({ "url": url }))
        }
        "toggle_nxm_handler" => {
            let enable = msg.get("enable").and_then(|v| v.as_bool()).unwrap_or(true);
            if enable {
                let exe = std::env::current_exe().map_err(|e| e.to_string())?;
                register_nxm_handler(&exe)?;
            } else {
                unregister_nxm_handler()?;
            }
            Ok(json!({ "registered": is_nxm_handler_registered() }))
        }
        "pick_save_source" => {
            let mode = msg.get("mode").and_then(|v| v.as_str()).unwrap_or("file");
            let picked = if mode == "folder" {
                rfd::FileDialog::new().pick_folder()
            } else {
                rfd::FileDialog::new()
                    .add_filter(
                        "Save Archives & Files",
                        &[
                            "zip", "7z", "rar", "sav", "sl2", "sl3", "p2s", "ps2", "psu", "gci",
                            "dat", "bin", "ess", "fos", "lsv", "sol",
                        ],
                    )
                    .pick_file()
            };
            Ok(json!({ "path": picked.map(|p| p.display().to_string()) }))
        }
        "inspect_save_install" => {
            let src = msg
                .get("sourcePath")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if src.trim().is_empty() {
                return Err("Missing save archive or folder path.".into());
            }
            let target_gid = msg
                .get("targetGameId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            let custom = CustomGamesFile::load(&ctx.custom_path).map_err(|e| e.to_string())?;
            let proxy = ctx.proxy.clone();
            thread::spawn(move || {
                let saves = scan_all(&custom, &[], None, false);
                let ev = match inspect_save_install(Path::new(&src), &saves, target_gid.as_deref())
                {
                    Ok(preview) => {
                        json!({ "type": "save_inspect_done", "ok": true, "preview": preview })
                    }
                    Err(e) => {
                        json!({ "type": "save_inspect_done", "ok": false, "error": e.to_string() })
                    }
                };
                emit_event(&proxy, &ev);
            });
            Ok(json!({ "started": true }))
        }
        "apply_save_install" => {
            let src = msg
                .get("sourcePath")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let target_gid = msg
                .get("gameId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let create_safety = msg
                .get("createSafety")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if src.trim().is_empty() || target_gid.trim().is_empty() {
                return Err("Select a save source and target game first.".into());
            }
            let custom = CustomGamesFile::load(&ctx.custom_path).map_err(|e| e.to_string())?;
            let vault = ctx.vault.clone();
            let proxy = ctx.proxy.clone();
            thread::spawn(move || {
                let saves = scan_all(&custom, &[], None, false);
                let Some(target) = saves.iter().find(|s| s.game_id == target_gid) else {
                    emit_event(
                        &proxy,
                        &json!({ "type": "save_apply_done", "ok": false, "error": "Selected game save folder is no longer detected." }),
                    );
                    return;
                };
                let ev = match apply_save_install(
                    Path::new(&src),
                    target,
                    Some(&vault),
                    create_safety,
                ) {
                    Ok(report) => {
                        json!({ "type": "save_apply_done", "ok": true, "report": report })
                    }
                    Err(e) => {
                        json!({ "type": "save_apply_done", "ok": false, "error": e.to_string() })
                    }
                };
                emit_event(&proxy, &ev);
            });
            Ok(json!({ "started": true }))
        }
        "search_community_saves" => {
            let gid = msg
                .get("gameId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let name = msg
                .get("query")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| msg.get("gameName").and_then(|v| v.as_str()))
                .unwrap_or("")
                .to_string();
            let kind = msg
                .get("sourceKind")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let ext_id = msg
                .get("externalId")
                .and_then(|v| v.as_str())
                .map(String::from);
            let cache_dir = ctx.data_root.join("covers");
            let proxy = ctx.proxy.clone();
            thread::spawn(move || {
                let res = search_community_saves(&cache_dir, &kind, &name, ext_id.as_deref());
                emit_event(
                    &proxy,
                    &json!({ "type": "community_saves_done", "gameId": gid, "result": res }),
                );
            });
            Ok(json!({ "started": true }))
        }
        "download_community_save" => {
            let item_val = msg.get("item").cloned().unwrap_or(Value::Null);
            let item: CommunitySaveItem = serde_json::from_value(item_val)
                .map_err(|e| format!("Invalid community save item: {e}"))?;
            let target_gid = msg
                .get("targetGameId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from);
            let dl_dir = ctx.data_root.join("downloads");
            let custom = CustomGamesFile::load(&ctx.custom_path).map_err(|e| e.to_string())?;
            let proxy = ctx.proxy.clone();
            thread::spawn(move || {
                let resolved = if let Some(url) = item.download_url.clone() {
                    Ok((
                        url,
                        item.file_name
                            .clone()
                            .unwrap_or_else(|| "community-save.zip".into()),
                    ))
                } else if let (Some(t), Some(id)) = (&item.gb_item_type, item.gb_item_id) {
                    resolve_gamebanana_file(t, id)
                } else {
                    Err("No direct download URL available for this item.".into())
                };
                let (url, fname) = match resolved {
                    Ok(pair) => pair,
                    Err(e) => {
                        emit_event(
                            &proxy,
                            &json!({ "type": "community_download_done", "ok": false, "error": e }),
                        );
                        return;
                    }
                };
                let downloaded = match download_allowlisted_file(&url, &dl_dir, &fname, &[]) {
                    Ok(p) => p,
                    Err(e) => {
                        emit_event(
                            &proxy,
                            &json!({ "type": "community_download_done", "ok": false, "error": e }),
                        );
                        return;
                    }
                };
                let saves = scan_all(&custom, &[], None, false);
                let ev = match inspect_save_install(&downloaded, &saves, target_gid.as_deref()) {
                    Ok(preview) => {
                        json!({ "type": "community_download_done", "ok": true, "preview": preview })
                    }
                    Err(e) => {
                        json!({ "type": "community_download_done", "ok": false, "error": e.to_string() })
                    }
                };
                emit_event(&proxy, &ev);
            });
            Ok(json!({ "started": true }))
        }
        "resolve_nxm" => {
            let raw_url = msg
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let link = NxmLink::parse(&raw_url)?;
            let settings = AppSettings::load(&ctx.settings_path);
            let api_key = settings.nexus_api_key.unwrap_or_default();
            let dl_dir = ctx.data_root.join("downloads");
            let custom = CustomGamesFile::load(&ctx.custom_path).map_err(|e| e.to_string())?;
            let proxy = ctx.proxy.clone();
            thread::spawn(move || {
                let downloaded = match resolve_and_download_nxm(&link, &api_key, &dl_dir) {
                    Ok(p) => p,
                    Err(e) => {
                        emit_event(
                            &proxy,
                            &json!({ "type": "nxm_ready", "ok": false, "link": link, "error": e }),
                        );
                        return;
                    }
                };
                let saves = scan_all(&custom, &[], None, false);
                let ev = match inspect_save_install(&downloaded, &saves, None) {
                    Ok(preview) => {
                        json!({ "type": "nxm_ready", "ok": true, "link": link, "preview": preview })
                    }
                    Err(e) => {
                        json!({ "type": "nxm_ready", "ok": false, "link": link, "error": e.to_string() })
                    }
                };
                emit_event(&proxy, &ev);
            });
            Ok(json!({ "started": true }))
        }
        other => Err(format!("Unknown action: {other}")),
    })();

    match result {
        Ok(data) => json!({ "id": req_id, "ok": true, "data": data }),
        Err(err) => json!({ "id": req_id, "ok": false, "error": err }),
    }
}

fn spawn_and_track_session(
    ctx: &UiContext,
    gid: &str,
    target: &LaunchTarget,
) -> Result<u64, String> {
    let started = now_unix();
    if let Ok(mut active) = ctx.active_sessions.lock() {
        active.insert(gid.to_string(), started);
    }
    match target {
        LaunchTarget::Executable(exe) => {
            if !exe.is_file() {
                if let Ok(mut active) = ctx.active_sessions.lock() {
                    active.remove(gid);
                }
                return Err(format!("Executable not found: {}", exe.display()));
            }
            let mut cmd = std::process::Command::new(exe);
            if let Some(parent) = exe.parent() {
                cmd.current_dir(parent);
            }
            let mut child = cmd.spawn().map_err(|e| e.to_string())?;
            let active_ref = ctx.active_sessions.clone();
            let telem_ref = ctx.telemetry.clone();
            let telem_path = ctx.telemetry_path.clone();
            let proxy = ctx.proxy.clone();
            let gid_bg = gid.to_string();
            thread::spawn(move || {
                let _ = child.wait();
                let ended = now_unix();
                if let Ok(mut a) = active_ref.lock() {
                    a.remove(&gid_bg);
                }
                let total = if let Ok(mut t) = telem_ref.lock() {
                    let _ = t.record_session(&gid_bg, started, ended);
                    let _ = t.save(&telem_path);
                    t.games.get(&gid_bg).map(|g| g.total_seconds).unwrap_or(0)
                } else {
                    0
                };
                let payload = json!({
                    "type": "session_ended",
                    "gameId": gid_bg,
                    "totalSeconds": total,
                    "lastPlayedUtc": format_unix_utc(ended),
                });
                let enc = serde_json::to_string(&payload).unwrap_or_default();
                let script = format!("window.__slotoneEvent && window.__slotoneEvent({enc});");
                let _ = proxy.send_event(UserEvent::EvalScript(script));
            });
            Ok(started)
        }
        LaunchTarget::SteamAppId(_) => {
            launch_game_target(target)?;
            Ok(started)
        }
    }
}

fn emit_event(proxy: &EventLoopProxy<UserEvent>, payload: &Value) {
    let enc = serde_json::to_string(payload).unwrap_or_default();
    let script = format!("window.__slotoneEvent && window.__slotoneEvent({enc});");
    let _ = proxy.send_event(UserEvent::EvalScript(script));
}

fn resolve_drive_client_id(s: &AppSettings) -> Option<String> {
    s.drive_client_id
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("SLOTONE_DRIVE_CLIENT_ID")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
}

/// Launch an HTTPS URL safely in the user's default browser without `explorer.exe`
/// splitting on commas (`,`) or mangling query strings (`&`).
fn open_external_url(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                "Start-Process -FilePath $env:SLOTONE_OPEN_URL",
            ])
            .env("SLOTONE_OPEN_URL", url)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

fn load_all_custom_and_manifest_games(custom_path: &Path, data_root: &Path) -> CustomGamesFile {
    let mut custom = CustomGamesFile::load(custom_path).unwrap_or_default();
    let mut seen: std::collections::HashSet<String> =
        custom.games.iter().map(|g| g.id.clone()).collect();
    for g in crate::manifest_sync::load_cached_ludusavi_games(data_root).games {
        if seen.insert(g.id.clone()) {
            custom.games.push(g);
        }
    }
    custom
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

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MemoryBlockSummary {
    pub id: String,
    pub total_bytes: u64,
    pub is_healthy: bool,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BackupHealthSummary {
    pub snapshot_count: usize,
    pub healthy_snapshot_count: usize,
    pub unhealthy_snapshot_count: usize,
    pub latest_snapshot_utc: Option<String>,
    pub latest_health_warning: Option<String>,
    pub last_healthy_snapshot_id: Option<String>,
    pub last_healthy_snapshot_utc: Option<String>,
    pub recent_blocks: Vec<MemoryBlockSummary>,
}

pub(crate) fn summarize_backups(snaps: &[SnapshotMeta]) -> BackupHealthSummary {
    let last_healthy = snaps.iter().find(|s| s.is_healthy());
    let recent_blocks = snaps
        .iter()
        .take(8)
        .map(|s| MemoryBlockSummary {
            id: s.id.clone(),
            total_bytes: s.total_bytes,
            is_healthy: s.is_healthy(),
            pinned: s.pinned,
        })
        .collect();
    BackupHealthSummary {
        snapshot_count: snaps.len(),
        healthy_snapshot_count: snaps.iter().filter(|s| s.is_healthy()).count(),
        unhealthy_snapshot_count: snaps.iter().filter(|s| !s.is_healthy()).count(),
        latest_snapshot_utc: snaps.first().map(|s| s.created_utc.clone()),
        latest_health_warning: snaps
            .first()
            .and_then(|s| s.effective_health_warning().map(str::to_string)),
        last_healthy_snapshot_id: last_healthy.map(|s| s.id.clone()),
        last_healthy_snapshot_utc: last_healthy.map(|s| s.created_utc.clone()),
        recent_blocks,
    }
}

pub(crate) fn merge_backup_health_into_game(existing: &mut Value, incoming: &BackupHealthSummary) {
    let prev_snaps = existing["snapshotCount"].as_u64().unwrap_or(0);
    let prev_healthy = existing["healthySnapshotCount"].as_u64().unwrap_or(0);
    let prev_unhealthy = existing["unhealthySnapshotCount"].as_u64().unwrap_or(0);
    existing["snapshotCount"] = json!(prev_snaps + incoming.snapshot_count as u64);
    existing["healthySnapshotCount"] = json!(prev_healthy + incoming.healthy_snapshot_count as u64);
    existing["unhealthySnapshotCount"] =
        json!(prev_unhealthy + incoming.unhealthy_snapshot_count as u64);

    let incoming_newer = incoming
        .latest_snapshot_utc
        .as_deref()
        .is_some_and(|inc| inc > existing["latestSnapshotUtc"].as_str().unwrap_or(""));
    if incoming_newer {
        existing["latestSnapshotUtc"] = json!(incoming.latest_snapshot_utc);
    }
    // Preserve any active latest-backup health warning across merged PC save roots so a broken
    // root (e.g. Saved Games) is never masked by a healthy sibling root (e.g. Steam).
    if let Some(ref warn) = incoming.latest_health_warning
        && (existing["latestHealthWarning"].is_null() || incoming_newer)
    {
        existing["latestHealthWarning"] = json!(warn);
    }

    if let (Some(inc_id), Some(inc_utc)) = (
        incoming.last_healthy_snapshot_id.as_deref(),
        incoming.last_healthy_snapshot_utc.as_deref(),
    ) && inc_utc > existing["lastHealthySnapshotUtc"].as_str().unwrap_or("")
    {
        existing["lastHealthySnapshotId"] = json!(inc_id);
        existing["lastHealthySnapshotUtc"] = json!(inc_utc);
    }
}

pub(crate) fn ensure_session_inactive(
    active_sessions: &HashMap<String, u64>,
    game_id: &str,
) -> Result<(), String> {
    if active_sessions.contains_key(game_id) {
        return Err("Close the game first — this game is currently running.".to_string());
    }
    Ok(())
}

pub(crate) fn resolve_restore_target(
    vault: &Vault,
    game_id: &str,
    snapshot_id: Option<&str>,
    confirm_flagged: bool,
) -> Result<SnapshotMeta, String> {
    if let Some(sid) = snapshot_id.map(str::trim).filter(|s| !s.is_empty()) {
        let meta = vault
            .load_snapshot(game_id, sid)
            .map_err(|e| e.to_string())?;
        if !meta.is_healthy() && !confirm_flagged {
            let reason = meta
                .effective_health_warning()
                .unwrap_or("This backup is flagged as unhealthy.");
            return Err(format!(
                "Flagged backup '{}' requires confirmation before restoring: {}",
                meta.id, reason
            ));
        }
        return Ok(meta);
    }

    vault
        .latest_healthy_snapshot(game_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| {
            "No healthy backup found for this game. Open History to inspect or confirm a flagged backup.".to_string()
        })
}

fn build_recent_snapshot_json(
    game_id: &str,
    game_name: &str,
    source_kind: &str,
    source_app: &str,
    latest: &SnapshotMeta,
) -> Value {
    json!({
        "gameId": game_id,
        "gameName": game_name,
        "sourceKind": source_kind,
        "sourceApp": source_app,
        "snapshotId": latest.id,
        "createdUtc": latest.created_utc,
        "totalFormatted": format_bytes(latest.total_bytes),
        "fileCount": latest.file_count,
        "pinned": latest.pinned,
        "note": latest.note,
        "isHealthy": latest.is_healthy(),
        "healthWarning": latest.effective_health_warning(),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        APP_JS, BLOCKS_JS, FORMAT_JS, HEALTH_JS, I18N_JS, INDEX_HTML, IPC_JS, STYLES_CSS,
        TOKENS_CSS, assemble_frontend_html, build_recent_snapshot_json, ensure_session_inactive,
        is_blocking_worker_action, merge_backup_health_into_game, resolve_restore_target,
        summarize_backups,
    };
    use serde_json::json;
    use slotone_core::{SnapshotMeta, Vault, create_snapshot};
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn ui_exposes_and_renders_backup_health_warnings() {
        let tmp = tempdir().unwrap();
        let vault = Vault::open(tmp.path().join("vault")).unwrap();
        let save_dir = tmp.path().join("saves");
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(save_dir.join("slot0.sav"), vec![0x42; 4096]).unwrap();

        let (healthy, _) =
            create_snapshot(&vault, "rpg", "RPG", "steam", &save_dir, None, true).unwrap();
        let healthy_recent = build_recent_snapshot_json("rpg", "RPG", "steam", "Steam", &healthy);
        assert_eq!(healthy_recent["isHealthy"].as_bool(), Some(true));
        assert!(healthy_recent["healthWarning"].is_null());

        // Shrink save to <10% of healthy backup -> scan payload must expose healthWarning!
        std::thread::sleep(std::time::Duration::from_secs(1));
        fs::write(save_dir.join("slot0.sav"), vec![0x42; 64]).unwrap();
        let (shrunken, _) =
            create_snapshot(&vault, "rpg", "RPG", "steam", &save_dir, None, true).unwrap();
        let flagged_recent = build_recent_snapshot_json("rpg", "RPG", "steam", "Steam", &shrunken);
        assert_eq!(flagged_recent["isHealthy"].as_bool(), Some(false));
        assert!(
            flagged_recent["healthWarning"]
                .as_str()
                .is_some_and(|w| w.contains("shrank sharply")),
            "recent snapshot JSON omitted healthWarning: {flagged_recent}"
        );

        let snaps = vault.list_snapshots("rpg").unwrap();
        let summary = summarize_backups(&snaps);
        assert_eq!(summary.snapshot_count, 2);
        assert_eq!(summary.healthy_snapshot_count, 1);
        assert_eq!(summary.unhealthy_snapshot_count, 1);
        assert!(
            summary
                .latest_health_warning
                .as_deref()
                .is_some_and(|w| w.contains("shrank sharply"))
        );

        // Merged multi-root PC games must never hide a flagged sibling root behind a healthy one
        let mut merged_card = json!({
            "snapshotCount": 1,
            "healthySnapshotCount": 1,
            "unhealthySnapshotCount": 0,
            "latestSnapshotUtc": "2099-01-01T00:00:00Z",
            "latestHealthWarning": null,
        });
        merge_backup_health_into_game(&mut merged_card, &summary);
        assert_eq!(merged_card["snapshotCount"].as_u64(), Some(3));
        assert_eq!(merged_card["healthySnapshotCount"].as_u64(), Some(2));
        assert_eq!(merged_card["unhealthySnapshotCount"].as_u64(), Some(1));
        assert!(merged_card["latestHealthWarning"].is_string());

        // Legacy v1 empty manifest (health_warning = None, file_count = 0) must still warn!
        let mut legacy_empty: SnapshotMeta = healthy;
        legacy_empty.file_count = 0;
        legacy_empty.total_bytes = 0;
        legacy_empty.files.clear();
        legacy_empty.health_warning = None;
        let legacy_recent =
            build_recent_snapshot_json("rpg", "RPG", "steam", "Steam", &legacy_empty);
        assert_eq!(legacy_recent["isHealthy"].as_bool(), Some(false));
        assert!(
            legacy_recent["healthWarning"]
                .as_str()
                .is_some_and(|w| !w.is_empty()),
            "legacy empty snapshot JSON omitted fallback healthWarning: {legacy_recent}"
        );

        // Frontend UI must surface warnings, player wording, and design-token-only warning styles
        assert!(
            INDEX_HTML.contains("id=\"drawer-health-banner\""),
            "index.html missing drawer-health-banner"
        );
        for needle in [
            "drawer-health-banner",
            "snap-warning",
            "chip-warn",
            "latestHealthWarning",
            "Go back to this save",
        ] {
            assert!(
                APP_JS.contains(needle),
                "app.js missing backup health UI wiring: {needle}"
            );
        }
        for token in [
            "--warn-bg:",
            "--warn-border:",
            "--warn-ink:",
            "--warn-chip-bg:",
            "--warn-chip-ink:",
        ] {
            assert!(
                TOKENS_CSS.matches(token).count() >= 2,
                "tokens.css must define {token} in both dark and light themes"
            );
        }
        // Verify new warning CSS blocks contain zero one-off hex/rgba colors or px/ms/s literals
        let (_, warn_section) = STYLES_CSS
            .split_once("/* ── Backup Health Warnings")
            .expect("missing Backup Health Warnings token section");
        let has_numeric_unit = warn_section.split_whitespace().any(|tok| {
            let t = tok.trim_end_matches([';', ',']);
            t.bytes().next().is_some_and(|b| b.is_ascii_digit())
                && (t.ends_with("px") || t.ends_with("ms") || t.ends_with('s'))
        });
        assert!(
            !warn_section.contains('#') && !warn_section.contains("rgba(") && !has_numeric_unit,
            "Backup Health Warnings CSS must use design tokens exclusively"
        );
    }

    #[test]
    fn ui_static_xss_and_csp_invariants() {
        for (name, src) in [
            ("ipc.js", IPC_JS),
            ("format.js", FORMAT_JS),
            ("health.js", HEALTH_JS),
            ("blocks.js", BLOCKS_JS),
            ("i18n.js", I18N_JS),
            ("app.js", APP_JS),
        ] {
            assert!(
                !src.contains("innerHTML"),
                "{name} must not use innerHTML sinks"
            );
        }
        let html = assemble_frontend_html();
        assert!(html.contains("--warn-bg:"));
        assert!(html.contains("window.SlotOne"));
        assert!(html.contains("Bricolage Grotesque"));
        assert!(html.contains("Atkinson Hyperlegible Next"));
        assert!(html.contains("data:font/woff2;base64,"));
        for tok in [
            "--font-display:",
            "--font-sans:",
            "--radius-block:",
            "--radius-control:",
            "--radius-panel:",
        ] {
            assert!(TOKENS_CSS.contains(tok), "tokens.css missing {tok}");
        }
        assert!(
            !STYLES_CSS.contains("@keyframes driftA") && !STYLES_CSS.contains("@keyframes driftB"),
            "endlessly rotating stats rings must stay removed"
        );
        assert!(
            INDEX_HTML.contains("Content-Security-Policy"),
            "index.html must include a Content-Security-Policy meta header"
        );
        assert!(INDEX_HTML.contains("default-src 'none'"));
        assert!(INDEX_HTML.contains("connect-src 'none'"));
        for action in [
            "scan",
            "history",
            "snapshot",
            "restore",
            "restore_and_play",
            "verify",
            "clean",
            "sync_folder",
            "inspect_save_install",
            "apply_save_install",
        ] {
            assert!(
                is_blocking_worker_action(action),
                "{action} must execute off the WebView UI thread"
            );
        }
    }

    #[test]
    fn restore_defaults_to_last_healthy_and_requires_confirmation_for_flagged() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = Vault::open(tmp.path().join("vault")).unwrap();
        let save_dir = tmp.path().join("save");
        std::fs::create_dir_all(&save_dir).unwrap();
        std::fs::write(save_dir.join("slot0.sav"), vec![b'S'; 4096]).unwrap();

        let (healthy, _) =
            create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, false).unwrap();

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(save_dir.join("slot0.sav"), b"tiny").unwrap();
        let (flagged, _) =
            create_snapshot(&vault, "rpg", "RPG", "custom", &save_dir, None, true).unwrap();

        // 1. Summary exposes last healthy backup metadata
        let snaps = vault.list_snapshots("rpg").unwrap();
        let summary = summarize_backups(&snaps);
        assert_eq!(
            summary.last_healthy_snapshot_id.as_deref(),
            Some(healthy.id.as_str())
        );
        assert_eq!(
            summary.last_healthy_snapshot_utc.as_deref(),
            Some(healthy.created_utc.as_str())
        );

        // 2. Omitting snapshotId defaults to the last healthy backup
        let default_target = resolve_restore_target(&vault, "rpg", None, false).unwrap();
        assert_eq!(default_target.id, healthy.id);

        // 3. Flagged snapshot requires explicit confirmation
        let unconfirmed = resolve_restore_target(&vault, "rpg", Some(&flagged.id), false);
        assert!(
            unconfirmed.is_err(),
            "restoring a flagged backup without confirmFlagged must fail"
        );
        let confirmed = resolve_restore_target(&vault, "rpg", Some(&flagged.id), true).unwrap();
        assert_eq!(confirmed.id, flagged.id);

        // 4. Game with no healthy backup fails clearly when defaulting
        let empty_dir = tmp.path().join("empty");
        std::fs::create_dir_all(&empty_dir).unwrap();
        create_snapshot(&vault, "only_bad", "Bad", "custom", &empty_dir, None, true).unwrap();
        assert!(resolve_restore_target(&vault, "only_bad", None, false).is_err());

        // 5. Frontend has confirmation dialog & last-healthy controls wired
        for id in [
            "id=\"flagged-restore-dialog\"",
            "id=\"btn-drawer-restore-healthy\"",
            "id=\"btn-drawer-load-healthy\"",
        ] {
            assert!(INDEX_HTML.contains(id), "index.html missing {id}");
        }
        for needle in [
            "lastHealthySnapshotId",
            "confirmFlagged",
            "flagged-restore-dialog",
        ] {
            assert!(APP_JS.contains(needle), "app.js missing {needle}");
        }
    }

    #[test]
    fn restore_rejects_when_game_session_is_active() {
        let mut active = std::collections::HashMap::new();
        active.insert("steam-367520".to_string(), 1_798_742_400u64);
        let err = ensure_session_inactive(&active, "steam-367520")
            .expect_err("restore must refuse while game session is active");
        assert!(
            err.contains("Close the game first"),
            "active-session error must say 'Close the game first', got: {err}"
        );
        assert!(ensure_session_inactive(&active, "other-game").is_ok());
    }

    #[test]
    fn ui_exposes_try_safely_cloud_guard_and_online_ban_warning() {
        assert!(INDEX_HTML.contains("id=\"install-safety-warnings\""));
        assert!(INDEX_HTML.contains("Steam Cloud"));
        assert!(INDEX_HTML.contains("ban risk"));
        assert!(INDEX_HTML.contains("id=\"btn-comm-trial-undo\""));
        assert!(INDEX_HTML.contains("Back to my save"));
        assert!(APP_JS.contains("saveActiveTrial"));
        assert!(APP_JS.contains("Try Safely"));
    }

    #[test]
    fn cloud_shield_pre_launch_and_steam_cloud_badge_wired() {
        assert!(INDEX_HTML.contains("id=\"drawer-cloud-badge\""));
        assert!(INDEX_HTML.contains("Not covered by Steam Cloud"));
        assert!(INDEX_HTML.contains("id=\"drawer-cloud-shield\""));
        assert!(INDEX_HTML.contains("id=\"btn-cloud-shield-undo\""));
        assert!(APP_JS.contains("cloud_shield_check"));
        assert!(is_blocking_worker_action("cloud_shield_check"));
    }

    #[test]
    fn format_day_test_restore_and_conflict_compare_wired() {
        assert!(INDEX_HTML.contains("js-rescue-test"));
        assert!(INDEX_HTML.contains("id=\"conflict-compare-dialog\""));
        assert!(APP_JS.contains("rescue_test_restore"));
        assert!(APP_JS.contains("compare_conflict"));
        assert!(is_blocking_worker_action("rescue_test_restore"));
        assert!(is_blocking_worker_action("compare_conflict"));
    }

    #[test]
    fn share_card_and_multilang_i18n_wired() {
        assert!(INDEX_HTML.contains("id=\"btn-drawer-share-card\""));
        assert!(INDEX_HTML.contains("id=\"share-card-dialog\""));
        assert!(INDEX_HTML.contains("id=\"lang-select\""));
        for code in ["es:", "fr:", "ar:"] {
            assert!(I18N_JS.contains(code), "i18n.js missing {code}");
        }
        assert!(I18N_JS.contains("\"rtl\""));
        assert!(APP_JS.contains("applyLanguage"));
    }
}
