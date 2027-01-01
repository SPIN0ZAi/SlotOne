#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::manifest::{CustomGamesFile, GameDefinition, resolve_existing_paths};
use crate::path_safety::{slugify_id, walk_save_tree};

/// File extensions treated as strong indicators that a directory holds real game saves.
pub const SAVE_EXTENSIONS: &[&str] = &[
    "sav", "save", "sl2", "sl3", "sol", "sfs", "dat", "bin", "bak", "ps2", "p2s", "mcd", "mcr",
    "gci", "raw", "vmp", "srm", "state", "ess", "fos", "skse", "json", "xml", "cfg", "ini",
    "profile", "slot", "savegame", "savx", "lsv", "db", "sqlite",
];

/// Legitimate publisher / studio container directories expanded 1 level so individual games appear.
const PUBLISHER_CONTAINERS: &[&str] = &[
    "cd projekt red",
    "rockstar games",
    "ea games",
    "electronic arts",
    "square enix",
    "bioware",
    "eidos",
    "mercurysteam",
    "capcom",
    "nbgi",
    "koeitecmo",
    "arkane studios",
    "avalanche studios",
    "frontier developments",
    "mojang studios",
    "quantic dream",
    "acmegs",
    "id software",
    "machinegames",
    "respawn",
    "tangogameworks",
    "flying wild hog",
];

/// Non-game utility subfolders skipped when expanding publisher containers.
const SUBDIR_IGNORE: &[&str] = &[
    "launcher",
    "social club",
    "unrealengine",
    "unrealengine3",
    "crashreportclient",
    "cache",
    "logs",
    "temp",
    "character creator",
    "dragon age the veilguard character creator",
    "settings",
];

/// Non-game folders in `Documents` that should never be misclassified as game saves.
const DOCS_IGNORE: &[&str] = &[
    "3dmark",
    "autohotkey",
    "bates",
    "blackmagic design",
    "centre de soutien - sauvegardes système",
    "centre soutien",
    "coollector",
    "custom office templates",
    "cyberlink",
    "dbs",
    "default project",
    "downloads",
    "epic",
    "fiddler2",
    "flutter_inappwebview",
    "frameview",
    "github",
    "iisexpress",
    "isunshare file deletion genius",
    "letsview",
    "lively wallpaper",
    "matlab",
    "maxon",
    "mega",
    "mega downloads",
    "my data sources",
    "my games",
    "my logseq",
    "my music",
    "my pictures",
    "my videos",
    "obsidian vault",
    "ocean",
    "onenote notebooks",
    "outlook files",
    "pcsx2",
    "pcsx2_backup",
    "plantillas personalizadas de office",
    "powershell",
    "presentmon",
    "project backups",
    "rainmeter",
    "saved games",
    "spectracal",
    "steam",
    "visual studio 2022",
    "windowspowershell",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredSave {
    pub game_id: String,
    pub game_name: String,
    pub source_kind: String,
    /// Human-friendly launcher/emulator label (e.g. "Steam", "Ryujinx", "Cemu", "PCSX2").
    pub source_app: String,
    pub external_id: Option<String>,
    pub path: PathBuf,
    pub exists: bool,
    pub file_count: usize,
    pub total_bytes: u64,
    pub last_modified_unix: Option<u64>,
    pub playtime: Option<String>,
    /// Optional public HTTPS artwork URL (e.g. Steam capsule poster).
    pub cover_url: Option<String>,
    /// Optional local cover/icon image file on disk (e.g. PCSX2 cover PNG or Ryujinx app.ico).
    pub cover_local_path: Option<PathBuf>,
    pub note: Option<String>,
}

#[cfg(windows)]
fn read_windows_user_shell_personal() -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders",
            "/v",
            "Personal",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Personal")
            && let Some(idx) = trimmed.find("REG_")
        {
            let rest = &trimmed[idx..];
            if let Some(val) = rest.split_once(char::is_whitespace).map(|(_, v)| v.trim())
                && !val.is_empty()
            {
                return Some(val.to_string());
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn read_windows_user_shell_personal() -> Option<String> {
    None
}

/// Resolve the real Windows `Documents` directory, honouring OneDrive Known Folder Move
/// (`User Shell Folders\Personal`) and `%OneDrive%\Documents` redirection.
pub fn resolve_windows_documents_from(
    home: &Path,
    shell_personal_raw: Option<&str>,
    onedrive_env: Option<&str>,
) -> PathBuf {
    let home_str = home.display().to_string();
    if let Some(raw) = shell_personal_raw.map(str::trim).filter(|s| !s.is_empty()) {
        let mut expanded = raw.replace("%USERPROFILE%", &home_str);
        if let Some(od) = onedrive_env {
            expanded = expanded.replace("%OneDrive%", od).replace("%ONEDRIVE%", od);
        }
        if !expanded.contains('%') {
            if !cfg!(windows) {
                expanded = expanded.replace('\\', "/");
            }
            return PathBuf::from(expanded);
        }
    }
    let default_docs = home.join("Documents");
    if !default_docs.is_dir()
        && let Some(od) = onedrive_env
    {
        let od_docs = Path::new(od).join("Documents");
        if od_docs.is_dir() {
            return od_docs;
        }
    }
    default_docs
}

/// Returns `true` when `path` points to a drive root, user home directory, top-level AppData /
/// Documents / Saved Games container, or OS system folder that must never be treated as a game save.
pub fn is_unsafe_save_root(path: &Path, vars: &HashMap<String, String>) -> bool {
    let norm = |p: &str| {
        let mut s = p.trim().replace('/', "\\");
        while s.contains("\\\\") {
            s = s.replace("\\\\", "\\");
        }
        s.trim_end_matches('\\').to_ascii_lowercase()
    };
    let s = norm(&path.display().to_string());
    if s.is_empty() {
        return true;
    }
    // Drive root like "c:" or "/"
    if s.len() <= 2 && s.ends_with(':') {
        return true;
    }
    // OS system folders
    for sys_prefix in [
        "c:\\windows",
        "c:\\program files",
        "c:\\program files (x86)",
        "/usr",
        "/bin",
        "/sbin",
        "/etc",
        "/var",
        "/system",
    ] {
        if s == sys_prefix || (sys_prefix == "c:\\windows" && s.starts_with("c:\\windows\\")) {
            return true;
        }
    }
    // User home or top-level container directories
    if let Some(home) = vars.get("home") {
        let h = norm(home);
        if s == h || s == format!("{h}\\appdata") {
            return true;
        }
    }
    for key in [
        "winAppData",
        "winLocalAppData",
        "winLocalLow",
        "winDocuments",
        "winSavedGames",
        "winProgramData",
        "winPublic",
        "xdgConfig",
        "xdgData",
    ] {
        if let Some(v) = vars.get(key)
            && s == norm(v)
        {
            return true;
        }
    }
    false
}

/// Build platform environment variable map for template expansion.
pub fn system_template_vars() -> HashMap<String, String> {
    let mut vars = HashMap::new();
    let onedrive = std::env::var("OneDrive").ok();
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        vars.insert("home".into(), home.clone());
        if cfg!(windows) {
            let docs = resolve_windows_documents_from(
                Path::new(&home),
                read_windows_user_shell_personal().as_deref(),
                onedrive.as_deref(),
            );
            vars.insert("winDocuments".into(), docs.display().to_string());
            vars.insert("winSavedGames".into(), format!("{home}\\Saved Games"));
            vars.insert("winLocalLow".into(), format!("{home}\\AppData\\LocalLow"));
        } else {
            vars.insert("xdgConfig".into(), format!("{home}/.config"));
            vars.insert("xdgData".into(), format!("{home}/.local/share"));
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        vars.insert("winAppData".into(), appdata);
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        vars.insert("winLocalAppData".into(), local);
    }
    if let Ok(pd) = std::env::var("PROGRAMDATA") {
        vars.insert("winProgramData".into(), pd);
    }
    if let Ok(pub_dir) = std::env::var("PUBLIC") {
        vars.insert("winPublic".into(), pub_dir);
    }
    if let Some(od) = onedrive {
        vars.insert("OneDrive".into(), od);
    }
    vars
}

/// Parse Steam `libraryfolders.vdf` to extract every library path across multiple drives.
pub fn parse_steam_library_folders_vdf(vdf_content: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for line in vdf_content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("\"path\"") {
            let val = rest.trim().trim_matches('"').replace("\\\\", "\\");
            if !val.is_empty() {
                paths.push(PathBuf::from(val));
            }
        }
    }
    paths
}

/// Parse a Steam `appmanifest_<id>.acf` file into `(appid, game_name)`.
pub fn parse_steam_appmanifest_acf(content: &str) -> Option<(String, String)> {
    let mut appid: Option<String> = None;
    let mut name: Option<String> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if appid.is_none()
            && let Some(rest) = trimmed.strip_prefix("\"appid\"")
        {
            let v = rest.trim().trim_matches('"').to_string();
            if v.chars().all(|c| c.is_ascii_digit()) && !v.is_empty() {
                appid = Some(v);
            }
        } else if name.is_none()
            && let Some(rest) = trimmed.strip_prefix("\"name\"")
        {
            let v = rest.trim().trim_matches('"').to_string();
            if !v.is_empty() {
                name = Some(v);
            }
        }
        if appid.is_some() && name.is_some() {
            break;
        }
    }
    match (appid, name) {
        (Some(id), Some(nm)) => {
            if nm.starts_with("appid_") {
                None
            } else {
                Some((id, nm))
            }
        }
        _ => None,
    }
}

/// Build `appid -> human game name` map across all Steam library folders.
pub fn build_steam_name_map(steam_root: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    // Small well-known utility/redistributable map for cleaner labels when ACF is missing
    map.insert("7".into(), "Steam Client Config".into());
    map.insert("241100".into(), "Steam Controller Config".into());
    map.insert("431960".into(), "Wallpaper Engine".into());
    map.insert("1091500".into(), "Cyberpunk 2077".into());

    let mut libs = vec![steam_root.to_path_buf()];
    let vdf_path = steam_root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(vdf) = fs::read_to_string(&vdf_path) {
        for lib in parse_steam_library_folders_vdf(&vdf) {
            if !libs.contains(&lib) {
                libs.push(lib);
            }
        }
    }

    for lib in libs {
        let steamapps = lib.join("steamapps");
        let Ok(entries) = fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if fname.starts_with("appmanifest_")
                && fname.ends_with(".acf")
                && let Ok(content) = fs::read_to_string(entry.path())
                && let Some((id, name)) = parse_steam_appmanifest_acf(&content)
            {
                map.insert(id, name);
            }
        }
    }
    map
}

fn steam_cover_url(app_id: &str) -> String {
    format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{app_id}/library_600x900.jpg")
}

/// Discover Steam `userdata/<accountId>/<appId>` remote save roots and multi-library Proton prefixes.
pub fn discover_steam_roots(steam_root: &Path) -> Vec<DiscoveredSave> {
    let mut out = Vec::new();
    let names = build_steam_name_map(steam_root);
    let userdata = steam_root.join("userdata");

    if userdata.is_dir()
        && let Ok(users) = fs::read_dir(&userdata)
    {
        for user_entry in users.flatten() {
            let user_path = user_entry.path();
            if !user_path.is_dir() {
                continue;
            }
            let user_id = user_entry.file_name().to_string_lossy().into_owned();
            if !user_id.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if let Ok(apps) = fs::read_dir(&user_path) {
                for app_entry in apps.flatten() {
                    let app_id = app_entry.file_name().to_string_lossy().into_owned();
                    if !app_id.chars().all(|c| c.is_ascii_digit()) || app_id == "0" {
                        continue;
                    }
                    // Skip Steam client internal/config pseudo-apps to reduce library clutter
                    if app_id == "7" || app_id == "241100" || app_id == "228980" {
                        continue;
                    }
                    let remote = app_entry.path().join("remote");
                    let target = if remote.is_dir() {
                        remote
                    } else {
                        app_entry.path()
                    };
                    let (count, bytes, mtime) = quick_dir_stats(&target);
                    if count == 0 {
                        continue;
                    }
                    let game_name = names
                        .get(&app_id)
                        .cloned()
                        .unwrap_or_else(|| format!("Steam App {app_id}"));
                    out.push(DiscoveredSave {
                        game_id: format!("steam-{app_id}-{user_id}"),
                        game_name,
                        source_kind: "steam".into(),
                        source_app: "Steam".into(),
                        external_id: Some(app_id.clone()),
                        path: target,
                        exists: true,
                        file_count: count,
                        total_bytes: bytes,
                        last_modified_unix: mtime,
                        playtime: None,
                        cover_url: Some(steam_cover_url(&app_id)),
                        cover_local_path: None,
                        note: None,
                    });
                }
            }
        }
    }

    // Check additional library folders for Wine/Proton compatdata prefixes
    let vdf_path = steam_root.join("steamapps").join("libraryfolders.vdf");
    if let Ok(vdf) = fs::read_to_string(&vdf_path) {
        for lib in parse_steam_library_folders_vdf(&vdf) {
            let compat = lib.join("steamapps").join("compatdata");
            if compat.is_dir() {
                out.extend(discover_compatdata_prefixes(&compat, "steam", &names));
            }
        }
    }
    out
}

/// Discover Proton / Wine compatdata prefixes containing `pfx/drive_c/users/steamuser`.
pub fn discover_compatdata_prefixes(
    compat_dir: &Path,
    source_kind: &str,
    names: &HashMap<String, String>,
) -> Vec<DiscoveredSave> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(compat_dir) else {
        return out;
    };
    for e in entries.flatten() {
        let app_id = e.file_name().to_string_lossy().into_owned();
        let saved_games = e
            .path()
            .join("pfx")
            .join("drive_c")
            .join("users")
            .join("steamuser")
            .join("Saved Games");
        if saved_games.is_dir() {
            let (count, bytes, mtime) = quick_dir_stats(&saved_games);
            if count > 0 {
                let game_name = names
                    .get(&app_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Proton App {app_id}"));
                out.push(DiscoveredSave {
                    game_id: format!("proton-{app_id}"),
                    game_name,
                    source_kind: source_kind.into(),
                    source_app: "Steam Proton".into(),
                    external_id: Some(app_id.clone()),
                    path: saved_games,
                    exists: true,
                    file_count: count,
                    total_bytes: bytes,
                    last_modified_unix: mtime,
                    playtime: None,
                    cover_url: if app_id.chars().all(|c| c.is_ascii_digit()) {
                        Some(steam_cover_url(&app_id))
                    } else {
                        None
                    },
                    cover_local_path: None,
                    note: None,
                });
            }
        }
    }
    out
}

/// Discover Bottles Wine prefixes on Linux.
pub fn discover_bottles_prefixes(bottles_root: &Path) -> Vec<DiscoveredSave> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(bottles_root) else {
        return out;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let p = e.path().join("drive_c").join("users");
        if !p.is_dir() {
            continue;
        }
        let Ok(users) = fs::read_dir(&p) else {
            continue;
        };
        for u in users.flatten() {
            let sg = u.path().join("Saved Games");
            if sg.is_dir() {
                let (count, bytes, mtime) = quick_dir_stats(&sg);
                if count > 0 {
                    out.push(DiscoveredSave {
                        game_id: format!("bottles-{}", slugify_id(&name)),
                        game_name: format!("Bottle: {name}"),
                        source_kind: "bottles".into(),
                        source_app: "Bottles".into(),
                        external_id: None,
                        path: sg,
                        exists: true,
                        file_count: count,
                        total_bytes: bytes,
                        last_modified_unix: mtime,
                        playtime: None,
                        cover_url: None,
                        cover_local_path: None,
                        note: None,
                    });
                }
            }
        }
    }
    out
}

/// Parse Epic Games Launcher `.item` manifest JSON files to detect installed games.
pub fn discover_epic_manifests(manifests_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(manifests_dir) else {
        return out;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.extension().and_then(|x| x.to_str()) != Some("item") {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let (Some(name), Some(install)) = (
                val.get("DisplayName").and_then(|v| v.as_str()),
                val.get("InstallLocation").and_then(|v| v.as_str()),
            )
        {
            let p = PathBuf::from(install);
            if p.exists() {
                out.push((name.to_string(), p));
            }
        }
    }
    out
}

/// Parse Ryujinx per-game saves (`bis/user/save/<slot>/`) using `ExtraData0` (little-endian u64
/// Title ID at offset 0) and resolve human names, playtime, and icons from `games/<tid>/gui/metadata.json`.
pub fn discover_ryujinx_saves(ryujinx_root: &Path) -> Vec<DiscoveredSave> {
    let save_root = ryujinx_root.join("bis").join("user").join("save");
    let games_root = ryujinx_root.join("games");
    let Ok(slots) = fs::read_dir(&save_root) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for entry in slots.flatten() {
        let slot_dir = entry.path();
        if !slot_dir.is_dir() {
            continue;
        }
        let slot_name = entry.file_name().to_string_lossy().into_owned();
        let extra0 = slot_dir.join("ExtraData0");
        let title_id_hex = fs::read(&extra0)
            .ok()
            .and_then(|b| parse_ryujinx_title_id(&b));

        let (game_name, playtime, icon_path) = if let Some(ref tid) = title_id_hex {
            let meta_dir = games_root.join(tid.to_ascii_lowercase());
            let meta_json = meta_dir.join("gui").join("metadata.json");
            let mut title = format!("Switch Title {tid}");
            let mut pt = None;
            if let Ok(raw) = fs::read_to_string(&meta_json)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            {
                if let Some(t) = val.get("title").and_then(|v| v.as_str())
                    && !t.trim().is_empty()
                {
                    title = t.trim().to_string();
                }
                if let Some(ts) = val.get("timespan_played").and_then(|v| v.as_str())
                    && !ts.trim().is_empty()
                {
                    pt = Some(ts.trim().to_string());
                }
            }
            let ico = meta_dir.join("app.ico");
            let local_ico = if ico.is_file() { Some(ico) } else { None };
            (title, pt, local_ico)
        } else {
            (format!("Ryujinx Slot {slot_name}"), None, None)
        };

        let (count, bytes, mtime) = quick_dir_stats(&slot_dir);
        if count == 0 {
            continue;
        }
        let id_suffix = title_id_hex
            .as_deref()
            .map(|t| format!("{}-{}", t.to_ascii_lowercase(), slot_name))
            .unwrap_or_else(|| slot_name.clone());
        let short_slot = slot_name.trim_start_matches('0');
        let slot_label = if short_slot.is_empty() {
            "0".to_string()
        } else {
            short_slot.to_string()
        };
        out.push(DiscoveredSave {
            game_id: format!("switch-ryu-{id_suffix}"),
            game_name,
            source_kind: "switch".into(),
            source_app: "Ryujinx".into(),
            external_id: title_id_hex,
            path: slot_dir,
            exists: true,
            file_count: count,
            total_bytes: bytes,
            last_modified_unix: mtime,
            playtime,
            cover_url: None,
            cover_local_path: icon_path,
            note: Some(format!("Ryujinx slot {slot_label}")),
        });
    }
    // Disambiguate when the same Title ID has multiple save slots (e.g. main vs device/cache slot)
    let mut title_counts: HashMap<String, usize> = HashMap::new();
    for item in &out {
        if let Some(ref tid) = item.external_id {
            *title_counts.entry(tid.clone()).or_insert(0) += 1;
        }
    }
    for item in &mut out {
        if let Some(ref tid) = item.external_id
            && title_counts.get(tid).copied().unwrap_or(0) > 1
            && let Some(ref slot_note) = item.note
            && let Some(slot_id) = slot_note.strip_prefix("Ryujinx slot ")
        {
            item.game_name = format!("{} (Slot {})", item.game_name, slot_id.to_ascii_uppercase());
        }
    }
    out
}

pub fn parse_ryujinx_title_id(extra_data0: &[u8]) -> Option<String> {
    if extra_data0.len() < 8 {
        return None;
    }
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&extra_data0[0..8]);
    let tid = u64::from_le_bytes(arr);
    if tid == 0 {
        None
    } else {
        Some(format!("{tid:016X}"))
    }
}

/// Parse Cemu Wii U per-game saves (`mlc01/usr/save/00050000/<low>/`) and read `<longname_en>`
/// / `<shortname_en>` from `meta/meta.xml`.
pub fn discover_cemu_saves(cemu_root: &Path) -> Vec<DiscoveredSave> {
    let base = cemu_root
        .join("mlc01")
        .join("usr")
        .join("save")
        .join("00050000");
    let Ok(entries) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let dir = e.path();
        if !dir.is_dir() {
            continue;
        }
        let low = e.file_name().to_string_lossy().into_owned();
        let meta_xml = dir.join("meta").join("meta.xml");
        let name = fs::read_to_string(&meta_xml)
            .ok()
            .and_then(|xml| parse_cemu_meta_title(&xml))
            .unwrap_or_else(|| format!("Wii U Title {low}"));
        let (count, bytes, mtime) = quick_dir_stats(&dir);
        if count == 0 {
            continue;
        }
        out.push(DiscoveredSave {
            game_id: format!("wiiu-cemu-{}", low.to_ascii_lowercase()),
            game_name: name,
            source_kind: "wiiu".into(),
            source_app: "Cemu".into(),
            external_id: Some(format!("00050000{low}")),
            path: dir,
            exists: true,
            file_count: count,
            total_bytes: bytes,
            last_modified_unix: mtime,
            playtime: None,
            cover_url: None,
            cover_local_path: None,
            note: None,
        });
    }
    out
}

pub fn parse_cemu_meta_title(xml: &str) -> Option<String> {
    for tag in ["shortname_en", "longname_en"] {
        let open_prefix = format!("<{tag}");
        if let Some(start) = xml.find(&open_prefix)
            && let Some(gt) = xml[start..].find('>')
        {
            let after = &xml[start + gt + 1..];
            let close = format!("</{tag}>");
            if let Some(end) = after.find(&close) {
                let cleaned = after[..end]
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }
    None
}

/// Discover individual PCSX2 memory cards and `.p2s` savestates across both `memcards/` and
/// `sstates/`, pointing each serial entry to its newest `.p2s` file and matching local covers
/// from `PCSX2/covers/<SERIAL>.png`.
pub fn discover_pcsx2_saves(pcsx2_root: &Path) -> Vec<DiscoveredSave> {
    let mut out = Vec::new();
    let memcards = pcsx2_root.join("memcards");
    let sstates = pcsx2_root.join("sstates");
    let covers = pcsx2_root.join("covers");
    let mut latest_by_serial: HashMap<String, (PathBuf, u64, Option<u64>)> = HashMap::new();

    for dir in [&memcards, &sstates] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_file() {
                continue;
            }
            let fname = e.file_name().to_string_lossy().into_owned();
            let ext = p
                .extension()
                .and_then(|x| x.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let (_, bytes, mtime) = quick_dir_stats(&p);

            if ext == "ps2" && dir == &memcards {
                let label = p
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or(fname.clone());
                out.push(DiscoveredSave {
                    game_id: format!("ps2-mc-{}", slugify_id(&label)),
                    game_name: format!("PS2 Memory Card ({label})"),
                    source_kind: "ps2".into(),
                    source_app: "PCSX2".into(),
                    external_id: None,
                    path: p,
                    exists: true,
                    file_count: 1,
                    total_bytes: bytes,
                    last_modified_unix: mtime,
                    playtime: None,
                    cover_url: None,
                    cover_local_path: None,
                    note: Some("PCSX2 Memory Card image".into()),
                });
            } else if ext == "p2s"
                && let Some(serial) = extract_ps2_serial(&fname)
            {
                let replace = match latest_by_serial.get(&serial) {
                    None => true,
                    Some((_, _, prev_mt)) => mtime.unwrap_or(0) > prev_mt.unwrap_or(0),
                };
                if replace {
                    latest_by_serial.insert(serial, (p, bytes, mtime));
                }
            }
        }
    }

    let mut serials: Vec<_> = latest_by_serial.into_iter().collect();
    serials.sort_by(|a, b| a.0.cmp(&b.0));
    for (serial, (path, bytes, mtime)) in serials {
        let cover = covers.join(format!("{serial}.png"));
        let local_cover = if cover.is_file() { Some(cover) } else { None };
        out.push(DiscoveredSave {
            game_id: format!("ps2-serial-{}", slugify_id(&serial)),
            game_name: format!("PS2 State ({serial})"),
            source_kind: "ps2".into(),
            source_app: "PCSX2".into(),
            external_id: Some(serial),
            path,
            exists: true,
            file_count: 1,
            total_bytes: bytes,
            last_modified_unix: mtime,
            playtime: None,
            cover_url: None,
            cover_local_path: local_cover,
            note: Some("PCSX2 save state".into()),
        });
    }
    out
}

fn extract_ps2_serial(filename: &str) -> Option<String> {
    let up = filename.to_ascii_uppercase();
    for prefix in [
        "SLUS-", "SCUS-", "SLES-", "SCES-", "SLPM-", "SLPS-", "SCPS-",
    ] {
        if let Some(pos) = up.find(prefix)
            && up.len() >= pos + 10
        {
            let cand = &up[pos..pos + 10];
            if cand[5..10].chars().all(|c| c.is_ascii_digit()) {
                return Some(cand.to_string());
            }
        }
    }
    None
}

/// Scan standard Windows game folders (`Saved Games`, `Documents\My Games`, and direct game/publisher
/// folders inside `Documents`), expanding known publisher containers and generic numeric-AppID wrapper
/// folders so individual game titles surface cleanly without referencing any unofficial group names.
pub fn discover_standard_pc_folders(vars: &HashMap<String, String>) -> Vec<DiscoveredSave> {
    let mut out = Vec::new();
    let ignore_set: HashSet<&str> = DOCS_IGNORE
        .iter()
        .copied()
        .chain(["unrealengine", "unrealengine3"])
        .collect();
    let steam_names = if cfg!(windows) {
        build_steam_name_map(Path::new("C:\\Program Files (x86)\\Steam"))
    } else {
        HashMap::new()
    };

    if let Some(sg) = vars.get("winSavedGames") {
        let sg_path = Path::new(sg);
        if let Ok(entries) = fs::read_dir(sg_path) {
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                push_pc_folder_or_children(
                    &mut out,
                    &p,
                    &name,
                    "saved-games",
                    "Saved Games",
                    &steam_names,
                );
            }
        }
    }

    if let Some(docs) = vars.get("winDocuments") {
        let mg_path = Path::new(docs).join("My Games");
        if let Ok(entries) = fs::read_dir(&mg_path) {
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                if ignore_set.contains(name.to_ascii_lowercase().as_str()) {
                    continue;
                }
                push_pc_folder_or_children(
                    &mut out,
                    &p,
                    &name,
                    "my-games",
                    "My Games",
                    &steam_names,
                );
            }
        }

        // Direct game/publisher/container folders under Documents that actually contain save-like files
        let docs_path = Path::new(docs);
        if let Ok(entries) = fs::read_dir(docs_path) {
            for e in entries.flatten() {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                let low = name.to_ascii_lowercase();
                if ignore_set.contains(low.as_str())
                    || low.starts_with('.')
                    || low.contains("icon pack")
                {
                    continue;
                }
                if !is_publisher_container(&low)
                    && !has_numeric_appid_children(&p)
                    && !contains_save_like_file(&p, 3)
                {
                    continue;
                }
                push_pc_folder_or_children(
                    &mut out,
                    &p,
                    &name,
                    "documents",
                    "Documents",
                    &steam_names,
                );
            }
        }
    }

    out
}

fn is_publisher_container(low_name: &str) -> bool {
    PUBLISHER_CONTAINERS.contains(&low_name)
}

fn is_numeric_appid(name: &str) -> bool {
    (4..=8).contains(&name.len()) && name.chars().all(|c| c.is_ascii_digit())
}

fn has_numeric_appid_children(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut subdirs = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            let n = e.file_name().to_string_lossy().into_owned();
            if is_numeric_appid(&n) {
                return true;
            }
            subdirs.push(p);
        }
    }
    // Check one nested container level (e.g. wrapper/<subwrapper>/<appid>)
    if subdirs.len() == 1
        && let Ok(inner) = fs::read_dir(&subdirs[0])
    {
        return inner
            .flatten()
            .any(|e| e.path().is_dir() && is_numeric_appid(&e.file_name().to_string_lossy()));
    }
    false
}

fn push_pc_folder_or_children(
    out: &mut Vec<DiscoveredSave>,
    dir: &Path,
    name: &str,
    source_kind: &str,
    source_app: &str,
    steam_names: &HashMap<String, String>,
) {
    let low = name.to_ascii_lowercase();
    let skip_sub: HashSet<&str> = SUBDIR_IGNORE.iter().copied().collect();

    // 1. Expand known publisher/studio folders 1 level down to individual games
    if is_publisher_container(&low)
        && let Ok(children) = fs::read_dir(dir)
    {
        let mut emitted = 0usize;
        for c in children.flatten() {
            let cp = c.path();
            if !cp.is_dir() {
                continue;
            }
            let cname = c.file_name().to_string_lossy().into_owned();
            let clow = cname.to_ascii_lowercase();
            if skip_sub.contains(clow.as_str()) {
                continue;
            }
            let (count, bytes, mtime) = quick_dir_stats(&cp);
            if count == 0 || is_autocloud_stub_only(&cp, count) {
                continue;
            }
            let ext_id = if is_numeric_appid(&cname) {
                Some(cname.clone())
            } else {
                None
            };
            let game_name = if let Some(ref aid) = ext_id {
                steam_names
                    .get(aid)
                    .cloned()
                    .unwrap_or_else(|| format!("Game App {aid}"))
            } else if low == "mojang studios" && clow == "dungeons" {
                "Minecraft Dungeons".into()
            } else {
                humanize_game_title(&cname)
            };
            let cover_url = ext_id.as_deref().map(steam_cover_url);
            out.push(DiscoveredSave {
                game_id: format!(
                    "{}-{}-{}",
                    slugify_id(source_kind),
                    slugify_id(name),
                    slugify_id(&cname)
                ),
                game_name,
                source_kind: source_kind.into(),
                source_app: source_app.into(),
                external_id: ext_id,
                path: cp,
                exists: true,
                file_count: count,
                total_bytes: bytes,
                last_modified_unix: mtime,
                playtime: None,
                cover_url,
                cover_local_path: None,
                note: Some(format!("Inside {name}")),
            });
            emitted += 1;
        }
        if emitted > 0 {
            return;
        }
    }

    // 2. Expand generic numeric-AppID wrapper directories ONLY inside `documents`
    // (In `saved-games` / `my-games`, numeric subfolders like `users/6144` or `6300451`
    // are per-player profile IDs inside real games like The Last of Us Part I or God of War!)
    if source_kind == "documents"
        && has_numeric_appid_children(dir)
        && let Ok(entries) = fs::read_dir(dir)
    {
        let mut scan_dirs = Vec::new();
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let n = e.file_name().to_string_lossy().into_owned();
            if is_numeric_appid(&n) {
                scan_dirs.push((n, p));
            } else if let Ok(inner) = fs::read_dir(&p) {
                for ie in inner.flatten() {
                    let ip = ie.path();
                    let iname = ie.file_name().to_string_lossy().into_owned();
                    if ip.is_dir() && is_numeric_appid(&iname) {
                        scan_dirs.push((iname, ip));
                    }
                }
            }
        }
        if !scan_dirs.is_empty() {
            for (aid, ap) in scan_dirs {
                let (count, bytes, mtime) = quick_dir_stats(&ap);
                if count == 0 || is_autocloud_stub_only(&ap, count) {
                    continue;
                }
                let game_name = steam_names
                    .get(&aid)
                    .cloned()
                    .unwrap_or_else(|| format!("Game App {aid}"));
                out.push(DiscoveredSave {
                    game_id: format!("appid-{aid}-{}", slugify_id(name)),
                    game_name,
                    source_kind: source_kind.into(),
                    source_app: "App Saves".into(),
                    external_id: Some(aid.clone()),
                    path: ap,
                    exists: true,
                    file_count: count,
                    total_bytes: bytes,
                    last_modified_unix: mtime,
                    playtime: None,
                    cover_url: Some(steam_cover_url(&aid)),
                    cover_local_path: None,
                    note: None,
                });
            }
            return;
        }
    }

    // 3. Regular standalone game save folder
    let (count, bytes, mtime) = quick_dir_stats(dir);
    if count == 0 || is_autocloud_stub_only(dir, count) {
        return;
    }
    let prefix = match source_kind {
        "saved-games" => "saved",
        "my-games" => "mygames",
        _ => "docs",
    };
    out.push(DiscoveredSave {
        game_id: format!("{prefix}-{}", slugify_id(name)),
        game_name: humanize_game_title(name),
        source_kind: source_kind.into(),
        source_app: source_app.into(),
        external_id: None,
        path: dir.to_path_buf(),
        exists: true,
        file_count: count,
        total_bytes: bytes,
        last_modified_unix: mtime,
        playtime: None,
        cover_url: None,
        cover_local_path: None,
        note: None,
    });
}

fn is_autocloud_stub_only(root: &Path, count: usize) -> bool {
    if count != 1 {
        return false;
    }
    let files = list_save_files(root, 2);
    files.len() == 1
        && Path::new(&files[0].0)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("steam_autocloud.vdf"))
}

fn contains_save_like_file(root: &Path, max_depth: usize) -> bool {
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        if visited > 120 {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_file() {
                let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
                let ext = path
                    .extension()
                    .and_then(|x| x.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if fname.contains("save") || SAVE_EXTENSIONS.contains(&ext.as_str()) {
                    return true;
                }
            } else if ft.is_dir() && depth < max_depth {
                stack.push((path, depth + 1));
            }
        }
    }
    false
}

/// Convert compact folder names like `LifeIsStrangeDoubleExposure`, `LostSoulAside`,
/// `FalloutNV`, or `VisionsofMana` into readable game titles for display & artwork matching.
pub fn humanize_game_title(raw: &str) -> String {
    let base = raw
        .replace('_', " ")
        .replace(" User Files", "")
        .replace(" (STEAM)", "")
        .replace(" (Epic)", "")
        .replace(" (GOG)", "")
        .trim()
        .to_string();
    if base.is_empty() {
        return raw.to_string();
    }
    let key = base.to_ascii_lowercase();
    let alias = match key.as_str() {
        "falloutnv" => Some("Fallout: New Vegas"),
        "fallout3" => Some("Fallout 3"),
        "afop" => Some("Avatar: Frontiers of Pandora"),
        "bioshockhd" => Some("BioShock Remastered"),
        "kingdomcome" => Some("Kingdom Come: Deliverance"),
        "kingdomcome2" => Some("Kingdom Come: Deliverance II"),
        "outlaws" => Some("Star Wars Outlaws"),
        "visionsofmana" => Some("Visions of Mana"),
        "wolong" => Some("Wo Long: Fallen Dynasty"),
        "nioh2" => Some("Nioh 2"),
        "ronin" => Some("Rise of the Ronin"),
        "devilmaycry4specialedition" => Some("Devil May Cry 4 Special Edition"),
        "doomternal" | "doometernal" => Some("DOOM Eternal"),
        "doomthedraages" | "doomthedarkages" => Some("DOOM: The Dark Ages"),
        "thegreatcircle" => Some("Indiana Jones and the Great Circle"),
        "jedifallenorder" => Some("Star Wars Jedi: Fallen Order"),
        "jedisurvivor" => Some("Star Wars Jedi: Survivor"),
        "ghostwire tokyo" => Some("Ghostwire: Tokyo"),
        "heavyrain" => Some("Heavy Rain"),
        "littlenightmaresiii" => Some("Little Nightmares III"),
        "theouterworlds2" => Some("The Outer Worlds 2"),
        "lostsoulaside" => Some("Lost Soul Aside"),
        "lifeisstrangedoubleexposure" => Some("Life Is Strange: Double Exposure"),
        "joyofprogramming" => Some("Joy of Programming"),
        "crysisremastered" => Some("Crysis Remastered"),
        "gta iii definitive edition" => Some("Grand Theft Auto III – The Definitive Edition"),
        "gta vice city definitive edition" => {
            Some("Grand Theft Auto: Vice City – The Definitive Edition")
        }
        "gta san andreas definitive edition" => {
            Some("Grand Theft Auto: San Andreas – The Definitive Edition")
        }
        "gta iv" => Some("Grand Theft Auto IV"),
        "gta v" => Some("Grand Theft Auto V"),
        "gtav enhanced" => Some("Grand Theft Auto V Enhanced"),
        "resident evil 5" => Some("Resident Evil 5"),
        "resident evil 6" => Some("Resident Evil 6"),
        "asterigos" => Some("Asterigos: Curse of the Stars"),
        _ => None,
    };
    if let Some(pretty) = alias {
        return pretty.to_string();
    }
    // Split CamelCase & word-digit boundaries when the folder has no spaces yet
    if !base.contains(' ') {
        let chars: Vec<char> = base.chars().collect();
        let mut spaced = String::with_capacity(base.len() + 8);
        for (i, &c) in chars.iter().enumerate() {
            if i > 0 {
                let prev = chars[i - 1];
                let next = chars.get(i + 1).copied();
                let upper_after_lower = c.is_ascii_uppercase() && prev.is_ascii_lowercase();
                let digit_boundary = (c.is_ascii_digit() && prev.is_ascii_alphabetic())
                    || (c.is_ascii_alphabetic() && prev.is_ascii_digit());
                let acronym_end = c.is_ascii_uppercase()
                    && prev.is_ascii_uppercase()
                    && next.is_some_and(|n| n.is_ascii_lowercase());
                if upper_after_lower || digit_boundary || acronym_end {
                    spaced.push(' ');
                }
            }
            spaced.push(c);
        }
        return spaced;
    }
    base
}

/// Return additional legitimate emulator save directory candidates for the current OS.
pub fn known_emulator_candidates(
    vars: &HashMap<String, String>,
) -> Vec<(&'static str, &'static str, &'static str, String)> {
    let mut list = Vec::new();
    if let Some(docs) = vars.get("winDocuments") {
        list.push((
            "ps1",
            "DuckStation",
            "DuckStation (Memory Cards)",
            format!("{docs}\\DuckStation\\memcards"),
        ));
        list.push((
            "gc-wii",
            "Dolphin",
            "Dolphin Emulator (GC)",
            format!("{docs}\\Dolphin Emulator\\GC"),
        ));
        list.push((
            "gc-wii",
            "Dolphin",
            "Dolphin Emulator (Wii)",
            format!("{docs}\\Dolphin Emulator\\Wii"),
        ));
        list.push((
            "psp",
            "PPSSPP",
            "PPSSPP (Savedata)",
            format!("{docs}\\PPSSPP\\PSP\\SAVEDATA"),
        ));
        list.push((
            "xbox360",
            "Xenia",
            "Xenia (Content)",
            format!("{docs}\\Xenia\\content"),
        ));
    }
    if let Some(appdata) = vars.get("winAppData") {
        list.push((
            "ps1",
            "DuckStation",
            "DuckStation (AppData)",
            format!("{appdata}\\DuckStation\\memcards"),
        ));
        list.push((
            "ps3",
            "RPCS3",
            "RPCS3 (HDD0 Savedata)",
            format!("{appdata}\\rpcs3\\dev_hdd0\\home\\00000001\\savedata"),
        ));
        list.push((
            "ps4",
            "shadPS4",
            "shadPS4 (User Savedata)",
            format!("{appdata}\\shadPS4\\user\\savedata"),
        ));
        list.push((
            "psp",
            "PPSSPP",
            "PPSSPP (AppData)",
            format!("{appdata}\\PPSSPP\\PSP\\SAVEDATA"),
        ));
        list.push((
            "switch",
            "Eden",
            "Eden (Switch Saves)",
            format!("{appdata}\\eden\\nand\\user\\save"),
        ));
        list.push((
            "retroarch",
            "RetroArch",
            "RetroArch (Saves)",
            format!("{appdata}\\RetroArch\\saves"),
        ));
        list.push((
            "psvita",
            "Vita3K",
            "Vita3K (UX0 User)",
            format!("{appdata}\\Vita3K\\Vita3K\\ux0\\user\\00\\savedata"),
        ));
    }
    if let Some(home) = vars.get("home") {
        if cfg!(not(windows)) {
            list.push((
                "ps1",
                "DuckStation",
                "DuckStation (Memory Cards)",
                format!("{home}/.local/share/duckstation/memcards"),
            ));
            list.push((
                "ps2",
                "PCSX2",
                "PCSX2 (Memory Cards)",
                format!("{home}/.config/PCSX2/memcards"),
            ));
            list.push((
                "ps3",
                "RPCS3",
                "RPCS3 (HDD0 Savedata)",
                format!("{home}/.config/rpcs3/dev_hdd0/home/00000001/savedata"),
            ));
            list.push((
                "ps4",
                "shadPS4",
                "shadPS4 (User Savedata)",
                format!("{home}/.local/share/shadPS4/user/savedata"),
            ));
            list.push((
                "gc-wii",
                "Dolphin",
                "Dolphin Emulator (GC)",
                format!("{home}/.local/share/dolphin-emu/GC"),
            ));
            list.push((
                "psp",
                "PPSSPP",
                "PPSSPP (Savedata)",
                format!("{home}/.config/ppsspp/PSP/SAVEDATA"),
            ));
            list.push((
                "retroarch",
                "RetroArch",
                "RetroArch (Saves)",
                format!("{home}/.config/retroarch/saves"),
            ));
        } else {
            list.push((
                "ubisoft",
                "Ubisoft Connect",
                "Ubisoft Connect Savegames",
                "C:\\Program Files (x86)\\Ubisoft\\Ubisoft Game Launcher\\savegames".to_string(),
            ));
        }
    }
    list
}

/// Scan GOG, EA, Battle.net, Xbox App (WGS), and Steam emulator save directories.
pub fn discover_store_and_emu_saves(vars: &HashMap<String, String>) -> Vec<DiscoveredSave> {
    let mut out = Vec::new();
    let push_dir = |kind: &str,
                    app: &str,
                    id_prefix: &str,
                    name: String,
                    ext_id: Option<String>,
                    path: PathBuf,
                    out_vec: &mut Vec<DiscoveredSave>| {
        if is_unsafe_save_root(&path, vars) || !path.is_dir() {
            return;
        }
        let (count, bytes, mtime) = quick_dir_stats(&path);
        if count == 0 {
            return;
        }
        out_vec.push(DiscoveredSave {
            game_id: format!("{id_prefix}-{}", slugify_id(&name)),
            game_name: name,
            source_kind: kind.to_string(),
            source_app: app.to_string(),
            external_id: ext_id,
            path,
            exists: true,
            file_count: count,
            total_bytes: bytes,
            last_modified_unix: mtime,
            playtime: None,
            cover_url: None,
            cover_local_path: None,
            note: None,
        });
    };

    let scan_children = |root: PathBuf,
                         kind: &str,
                         app: &str,
                         id_prefix: &str,
                         out_vec: &mut Vec<DiscoveredSave>| {
        let Ok(rd) = fs::read_dir(&root) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            let raw = entry.file_name().to_string_lossy().to_string();
            if raw.starts_with('.') {
                continue;
            }
            let (count, bytes, mtime) = quick_dir_stats(&p);
            if count == 0 {
                continue;
            }
            let is_digits = raw.chars().all(|c| c.is_ascii_digit());
            let ext_id = if is_digits { Some(raw.clone()) } else { None };
            let name = if is_digits {
                format!("{app} App {raw}")
            } else {
                humanize_game_title(&raw)
            };
            out_vec.push(DiscoveredSave {
                game_id: format!("{id_prefix}-{}", slugify_id(&raw)),
                game_name: name,
                source_kind: kind.to_string(),
                source_app: app.to_string(),
                external_id: ext_id,
                path: p,
                exists: true,
                file_count: count,
                total_bytes: bytes,
                last_modified_unix: mtime,
                playtime: None,
                cover_url: None,
                cover_local_path: None,
                note: None,
            });
        }
    };

    if let Some(local) = vars.get("winLocalAppData") {
        scan_children(
            Path::new(local).join("GOG.com/Galaxy/Storage"),
            "gog",
            "GOG Galaxy",
            "gog",
            &mut out,
        );

        // Xbox / Microsoft Store WGS saves: Packages/<PkgFamily>/SystemAppData/wgs
        let pkgs = Path::new(local).join("Packages");
        if let Ok(rd) = fs::read_dir(&pkgs) {
            for entry in rd.flatten() {
                let pkg_path = entry.path();
                let wgs = pkg_path.join("SystemAppData/wgs");
                if !wgs.is_dir() {
                    continue;
                }
                let pkg_name = entry.file_name().to_string_lossy().to_string();
                let without_hash = pkg_name.split('_').next().unwrap_or(&pkg_name);
                let title_raw = without_hash
                    .split_once('.')
                    .map(|(_, r)| r)
                    .unwrap_or(without_hash);
                let title = humanize_game_title(title_raw);
                push_dir(
                    "xbox",
                    "Xbox App",
                    "xbox",
                    title,
                    Some(pkg_name),
                    wgs,
                    &mut out,
                );
            }
        }
    }

    if let Some(docs) = vars.get("winDocuments") {
        scan_children(Path::new(docs).join("GOG"), "gog", "GOG", "gog", &mut out);
        scan_children(
            Path::new(docs).join("EA Games"),
            "ea",
            "EA App",
            "ea",
            &mut out,
        );
        scan_children(
            Path::new(docs).join("Electronic Arts"),
            "ea",
            "EA App",
            "ea",
            &mut out,
        );
        scan_children(
            Path::new(docs).join("SKIDROW"),
            "steam-emu",
            "SKIDROW",
            "emu-skidrow",
            &mut out,
        );

        for title in [
            "StarCraft II",
            "Diablo IV",
            "Diablo III",
            "Warcraft III",
            "Heroes of the Storm",
        ] {
            push_dir(
                "battlenet",
                "Battle.net",
                "bnet",
                title.to_string(),
                None,
                Path::new(docs).join(title),
                &mut out,
            );
        }
    }

    if let Some(appdata) = vars.get("winAppData") {
        scan_children(
            Path::new(appdata).join("Goldberg SteamEmu Saves"),
            "steam-emu",
            "Goldberg",
            "emu-goldberg",
            &mut out,
        );
        scan_children(
            Path::new(appdata).join("GSE Saves"),
            "steam-emu",
            "GSE",
            "emu-gse",
            &mut out,
        );
        scan_children(
            Path::new(appdata).join("EMPRESS"),
            "steam-emu",
            "EMPRESS",
            "emu-empress",
            &mut out,
        );
    }

    if let Some(pub_dir) = vars.get("winPublic") {
        scan_children(
            Path::new(pub_dir).join("Documents/Steam/CODEX"),
            "steam-emu",
            "CODEX",
            "emu-codex",
            &mut out,
        );
        scan_children(
            Path::new(pub_dir).join("Documents/Steam/RUNE"),
            "steam-emu",
            "RUNE",
            "emu-rune",
            &mut out,
        );
        scan_children(
            Path::new(pub_dir).join("Documents/OnlineFix"),
            "steam-emu",
            "OnlineFix",
            "emu-onlinefix",
            &mut out,
        );
    }

    out
}

/// Perform a fast, per-game discovery scan across Steam, Ryujinx, Cemu, PCSX2, other major
/// emulators, Windows `Saved Games` / `My Games` / `Documents`, Linux Bottles, and custom entries.
pub fn scan_all(
    custom_games: &CustomGamesFile,
    extra_steam_roots: &[PathBuf],
    source_filter: Option<&str>,
    include_missing: bool,
) -> Vec<DiscoveredSave> {
    let vars = system_template_vars();
    scan_all_with_vars(
        custom_games,
        extra_steam_roots,
        source_filter,
        include_missing,
        &vars,
    )
}

/// Variable-injectable variant of `scan_all` for deterministic fixture testing without touching real saves.
pub fn scan_all_with_vars(
    custom_games: &CustomGamesFile,
    extra_steam_roots: &[PathBuf],
    source_filter: Option<&str>,
    include_missing: bool,
    vars: &HashMap<String, String>,
) -> Vec<DiscoveredSave> {
    let mut found: Vec<DiscoveredSave> = Vec::new();
    let mut seen_ids = HashSet::new();

    let mut push_unique = |item: DiscoveredSave| {
        if is_unsafe_save_root(&item.path, vars) {
            return;
        }
        if let Some(filter) = source_filter
            && !filter.eq_ignore_ascii_case("all")
            && !item.source_kind.eq_ignore_ascii_case(filter)
        {
            return;
        }
        if !include_missing && !item.exists {
            return;
        }
        if seen_ids.insert(item.game_id.clone()) {
            found.push(item);
        }
    };

    // 1. Steam roots (multi-library ACF names + Proton)
    let mut steam_roots: Vec<PathBuf> = extra_steam_roots.to_vec();
    if cfg!(windows) {
        steam_roots.push(PathBuf::from("C:\\Program Files (x86)\\Steam"));
    } else if let Some(home) = vars.get("home") {
        steam_roots.push(PathBuf::from(format!("{home}/.local/share/Steam")));
        steam_roots.push(PathBuf::from(format!("{home}/.steam/steam")));
    }
    for sr in &steam_roots {
        if sr.is_dir() {
            for item in discover_steam_roots(sr) {
                push_unique(item);
            }
        }
    }

    // 2. Per-game emulator parsers (Ryujinx, Cemu, PCSX2)
    if let Some(appdata) = vars.get("winAppData") {
        let ryu = Path::new(appdata).join("Ryujinx");
        if ryu.is_dir() {
            for item in discover_ryujinx_saves(&ryu) {
                push_unique(item);
            }
        }
        let cemu = Path::new(appdata).join("Cemu");
        if cemu.is_dir() {
            for item in discover_cemu_saves(&cemu) {
                push_unique(item);
            }
        }
    }
    if let Some(home) = vars.get("home")
        && cfg!(not(windows))
    {
        let ryu = Path::new(home).join(".config/Ryujinx");
        if ryu.is_dir() {
            for item in discover_ryujinx_saves(&ryu) {
                push_unique(item);
            }
        }
    }
    if let Some(docs) = vars.get("winDocuments") {
        let pcsx2 = Path::new(docs).join("PCSX2");
        if pcsx2.is_dir() {
            for item in discover_pcsx2_saves(&pcsx2) {
                push_unique(item);
            }
        }
    }

    // 3. Other emulator save roots
    for (kind, app, name, raw_path) in known_emulator_candidates(vars) {
        let p = PathBuf::from(&raw_path);
        if p.is_dir() {
            let (count, bytes, mtime) = quick_dir_stats(&p);
            if count > 0 || include_missing {
                push_unique(DiscoveredSave {
                    game_id: format!("{kind}-{}", slugify_id(name)),
                    game_name: name.to_string(),
                    source_kind: kind.to_string(),
                    source_app: app.to_string(),
                    external_id: None,
                    path: p,
                    exists: true,
                    file_count: count,
                    total_bytes: bytes,
                    last_modified_unix: mtime,
                    playtime: None,
                    cover_url: None,
                    cover_local_path: None,
                    note: None,
                });
            }
        }
    }

    // 4. Standard PC save folders (Saved Games, My Games, Documents)
    for item in discover_standard_pc_folders(vars) {
        push_unique(item);
    }

    // 4b. Storefront & Steam emulator save folders (GOG, EA, Battle.net, Xbox, Goldberg/CODEX/RUNE/EMPRESS/SKIDROW/OnlineFix)
    for item in discover_store_and_emu_saves(vars) {
        push_unique(item);
    }

    // 5. Linux Bottles prefixes
    if let Some(home) = vars.get("home") {
        let bottles = PathBuf::from(format!(
            "{home}/.var/app/com.usebottles.bottles/data/bottles/bottles"
        ));
        if bottles.is_dir() {
            for item in discover_bottles_prefixes(&bottles) {
                push_unique(item);
            }
        }
    }

    // 6. Custom games & imported manifests
    for def in &custom_games.games {
        let existing = resolve_existing_paths(def, vars);
        if existing.is_empty() {
            if include_missing && let Some(first) = def.paths.first() {
                push_unique(DiscoveredSave {
                    game_id: def.id.clone(),
                    game_name: def.name.clone(),
                    source_kind: def.source_kind.clone(),
                    source_app: "Custom".into(),
                    external_id: def.external_id.clone(),
                    path: PathBuf::from(first),
                    exists: false,
                    file_count: 0,
                    total_bytes: 0,
                    last_modified_unix: None,
                    playtime: None,
                    cover_url: None,
                    cover_local_path: None,
                    note: def.note.clone(),
                });
            }
            continue;
        }
        for p in existing {
            if is_unsafe_save_root(&p, vars) {
                continue;
            }
            let (count, bytes, mtime) = quick_dir_stats(&p);
            push_unique(DiscoveredSave {
                game_id: def.id.clone(),
                game_name: def.name.clone(),
                source_kind: def.source_kind.clone(),
                source_app: "Custom".into(),
                external_id: def.external_id.clone(),
                path: p,
                exists: true,
                file_count: count,
                total_bytes: bytes,
                last_modified_unix: mtime,
                playtime: None,
                cover_url: None,
                cover_local_path: None,
                note: def.note.clone(),
            });
        }
    }

    found.sort_by(|a, b| {
        b.last_modified_unix
            .cmp(&a.last_modified_unix)
            .then_with(|| {
                a.game_name
                    .to_ascii_lowercase()
                    .cmp(&b.game_name.to_ascii_lowercase())
            })
    });
    found
}

/// Helper to register a clean custom game definition.
pub fn make_custom_game(
    name: &str,
    source_kind: &str,
    paths: Vec<String>,
    note: Option<String>,
) -> GameDefinition {
    GameDefinition {
        id: format!("{}-{}", slugify_id(source_kind), slugify_id(name)),
        name: name.to_string(),
        source_kind: source_kind.to_string(),
        external_id: None,
        paths,
        registry_keys: Vec::new(),
        note,
    }
}

/// Snapshot of file sizes and modification times across user save roots for "Find my save".
#[derive(Debug, Clone)]
pub struct SaveBaseline {
    pub files: std::collections::BTreeMap<PathBuf, (u64, u64)>,
}

/// A save folder that changed since `capture_save_baseline`.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedSaveCandidate {
    pub folder_path: String,
    pub suggested_name: String,
    pub changed_files: usize,
    pub total_bytes: u64,
}

fn collect_baseline_dir(
    dir: &Path,
    depth: usize,
    out: &mut std::collections::BTreeMap<PathBuf, (u64, u64)>,
) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "temp" | "cache" | "caches" | "crashdumps" | "logs" | "microsoft" | "google"
            ) {
                continue;
            }
            collect_baseline_dir(&p, depth + 1, out);
        } else if meta.is_file() {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            out.insert(p, (meta.len(), mtime));
        }
    }
}

fn baseline_scan_roots(vars: &HashMap<String, String>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in [
        "winSavedGames",
        "winDocuments",
        "winLocalLow",
        "winAppData",
        "winLocalAppData",
        "xdgData",
        "xdgConfig",
    ] {
        if let Some(p) = vars.get(key) {
            let pb = PathBuf::from(p);
            if pb.is_dir() {
                roots.push(pb);
            }
        }
    }
    roots
}

/// Capture a lightweight baseline of user save roots before saving in-game.
pub fn capture_save_baseline(vars: &HashMap<String, String>) -> SaveBaseline {
    let mut files = std::collections::BTreeMap::new();
    for r in baseline_scan_roots(vars) {
        collect_baseline_dir(&r, 0, &mut files);
    }
    SaveBaseline { files }
}

/// Compare current user save roots against `before` and return changed save folders.
pub fn diff_save_baseline(
    before: &SaveBaseline,
    vars: &HashMap<String, String>,
) -> Vec<ChangedSaveCandidate> {
    let after = capture_save_baseline(vars);
    let mut by_folder: std::collections::BTreeMap<PathBuf, (usize, u64)> =
        std::collections::BTreeMap::new();

    for (path, (size, mtime)) in &after.files {
        let changed = match before.files.get(path) {
            Some((old_size, old_mtime)) => old_size != size || old_mtime != mtime,
            None => true,
        };
        if !changed {
            continue;
        }
        let Some(parent) = path.parent() else {
            continue;
        };
        if is_unsafe_save_root(parent, vars) {
            continue;
        }
        let entry = by_folder.entry(parent.to_path_buf()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 = entry.1.saturating_add(*size);
    }

    let mut candidates: Vec<ChangedSaveCandidate> = by_folder
        .into_iter()
        .map(|(dir, (changed_files, total_bytes))| {
            let raw_name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "Detected Game".into());
            ChangedSaveCandidate {
                folder_path: dir.display().to_string(),
                suggested_name: humanize_game_title(&raw_name),
                changed_files,
                total_bytes,
            }
        })
        .collect();
    candidates.sort_by_key(|a| std::cmp::Reverse(a.changed_files));
    candidates.truncate(20);
    candidates
}

/// Export a Windows `HKEY_CURRENT_USER\Software\...` registry save key to a `.reg` file.
#[cfg(windows)]
pub fn export_registry_save_to_file(key_path: &str, out_file: &Path) -> crate::error::Result<bool> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let normalized = key_path.trim().replace('/', "\\");
    if !normalized
        .to_ascii_lowercase()
        .starts_with("hkey_current_user\\software\\")
    {
        return Ok(false);
    }
    let status = std::process::Command::new("reg")
        .args(["export", &normalized, &out_file.display().to_string(), "/y"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| crate::error::io_err(out_file, e))?;
    Ok(status.status.success())
}

#[cfg(not(windows))]
pub fn export_registry_save_to_file(
    _key_path: &str,
    _out_file: &Path,
) -> crate::error::Result<bool> {
    Ok(false)
}

/// Fast recursive file count, byte sum & latest modification timestamp.
/// Follows non-cyclic symlinks and NTFS junctions safely via `walk_save_tree`.
pub fn quick_dir_stats(root: &Path) -> (usize, u64, Option<u64>) {
    let files = walk_save_tree(root, true).unwrap_or_default();
    let count = files.len();
    let mut bytes = 0u64;
    let mut latest: Option<u64> = None;
    for wf in files {
        bytes = bytes.saturating_add(wf.size);
        if let Some(t) = wf.modified_unix {
            latest = Some(latest.map_or(t, |cur| cur.max(t)));
        }
    }
    (count, bytes, latest)
}

/// List individual save files inside a game save root (capped for snappy UI browsing).
pub fn list_save_files(root: &Path, limit: usize) -> Vec<(String, u64, Option<u64>)> {
    let mut files: Vec<(String, u64, Option<u64>)> = walk_save_tree(root, true)
        .unwrap_or_default()
        .into_iter()
        .map(|wf| (wf.rel_path, wf.size, wf.modified_unix))
        .collect();
    files.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    files.truncate(limit);
    files
}
