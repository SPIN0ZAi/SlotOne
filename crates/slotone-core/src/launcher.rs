#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::discovery::{
    DiscoveredSave, build_steam_name_map, parse_steam_appmanifest_acf,
    parse_steam_library_folders_vdf,
};
use crate::path_safety::slugify_id;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value")]
pub enum LaunchTarget {
    #[serde(rename = "steam")]
    SteamAppId(String),
    #[serde(rename = "exe")]
    Executable(PathBuf),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledGame {
    pub game_key: String,
    pub title: String,
    pub source_app: String,
    pub external_id: Option<String>,
    pub install_dir: PathBuf,
    pub launch_target: LaunchTarget,
}

const SKIP_EXE_SUBSTRINGS: &[&str] = &[
    "unins",
    "uninst",
    "crash",
    "unitycrashhandler",
    "ue4prereq",
    "ueprereq",
    "vc_redist",
    "vcredist",
    "dxsetup",
    "dxwebsetup",
    "directx",
    "dotnet",
    "physx",
    "easyanticheat",
    "battleye",
    "beservice",
    "updater",
    "autoupdate",
    "patcher",
    "helper",
    "redist",
    "setup",
    "installer",
    "benchmark",
    "reporttool",
    "sendrpt",
    "bugreport",
    "activation",
    "cefprocess",
    "webhelper",
    "crs-handler",
    "crashpad",
    "cleanup",
    "firewall",
    "touchup",
    "register",
    "settings",
    "modmanager",
    "launcher",
    "vstor_redist",
    "visualcppredist",
    "oalinst",
    "windowsdesktop-runtime",
    "quicksfv",
    "ggsetup",
    "gguninst",
    "saveremovertool",
    "testapp",
    "dsptool",
    "steamshim",
    "gtaencoder",
    "dxcfg",
    "playgtav",
    "playgtaiv",
    "play - gta",
    "wrapper",
    "demo new",
];

const SKIP_GAME_DIRS: &[&str] = &[
    "steamworks shared",
    "_commonredist",
    "commonredist",
    "directx",
    "redist",
    "system volume information",
    "$recycle.bin",
    "riot games",
    "denuvo games",
];

/// Strip catalog ID suffixes (e.g. `Balatro-768` -> `Balatro`), normalize dots/double spaces,
/// and reuse `humanize_game_title` so installed games match save entries cleanly.
pub fn clean_installed_game_title(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip trailing `-<1..6 digits>` catalog suffixes
    if let Some(dash) = s.rfind('-') {
        let tail = s[dash + 1..].trim();
        if (1..=6).contains(&tail.len()) && tail.chars().all(|c| c.is_ascii_digit()) {
            s.truncate(dash);
        }
    }
    let s = s.replace('.', " ");
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::discovery::humanize_game_title(&collapsed)
}

/// Normalize a game title into a punctuation-free comparison key for matching saves to executables.
pub fn normalize_match_key(raw: &str) -> String {
    let stop: HashSet<&str> = [
        "the",
        "of",
        "and",
        "a",
        "an",
        "edition",
        "remastered",
        "remaster",
        "complete",
        "definitive",
        "director",
        "directors",
        "cut",
        "steam",
        "epic",
        "goty",
        "hd",
        "tm",
    ]
    .into_iter()
    .collect();
    let cleaned = raw
        .replace([':', '-', '_', '™', '®'], " ")
        .to_ascii_lowercase();
    cleaned
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty() && !stop.contains(t))
        .collect::<Vec<_>>()
        .join("")
}

/// Discover installed games from Steam libraries, Epic manifests, and user-added local folders.
pub fn discover_installed_games(
    steam_roots: &[PathBuf],
    epic_manifests_dir: Option<&Path>,
    extra_game_dirs: &[PathBuf],
) -> Vec<InstalledGame> {
    let mut out = Vec::new();
    let mut seen_keys = HashSet::new();

    // 1. Steam installed apps across all VDF libraries
    for root in steam_roots {
        if !root.is_dir() {
            continue;
        }
        let mut libs = vec![root.to_path_buf()];
        let vdf_path = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(vdf) = fs::read_to_string(&vdf_path) {
            for lib in parse_steam_library_folders_vdf(&vdf) {
                if !libs.contains(&lib) {
                    libs.push(lib);
                }
            }
        }
        let _ = build_steam_name_map(root);

        for lib in libs {
            let steamapps = lib.join("steamapps");
            let Ok(entries) = fs::read_dir(&steamapps) else {
                continue;
            };
            for e in entries.flatten() {
                let fname = e.file_name().to_string_lossy().into_owned();
                if !fname.starts_with("appmanifest_") || !fname.ends_with(".acf") {
                    continue;
                }
                let Ok(content) = fs::read_to_string(e.path()) else {
                    continue;
                };
                let Some((app_id, name)) = parse_steam_appmanifest_acf(&content) else {
                    continue;
                };
                if app_id == "228980" || app_id == "7" || app_id == "241100" {
                    continue;
                }
                let installdir = parse_acf_value(&content, "installdir")
                    .map(|d| steamapps.join("common").join(d))
                    .unwrap_or_else(|| steamapps.join("common"));
                let key = format!("steam-{app_id}");
                if seen_keys.insert(key.clone()) {
                    out.push(InstalledGame {
                        game_key: key,
                        title: name,
                        source_app: "Steam".into(),
                        external_id: Some(app_id.clone()),
                        install_dir: installdir,
                        launch_target: LaunchTarget::SteamAppId(app_id),
                    });
                }
            }
        }
    }

    // 2. Epic Games `.item` manifests
    if let Some(epic_dir) = epic_manifests_dir
        && epic_dir.is_dir()
        && let Ok(entries) = fs::read_dir(epic_dir)
    {
        for e in entries.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("item") {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&p) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            let Some(name) = val.get("DisplayName").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(install) = val.get("InstallLocation").and_then(|v| v.as_str()) else {
                continue;
            };
            let install_path = PathBuf::from(install);
            let exe = val
                .get("LaunchExecutable")
                .and_then(|v| v.as_str())
                .map(|rel| install_path.join(rel))
                .filter(|ep| ep.is_file())
                .or_else(|| find_main_game_exe(&install_path, name));
            if let Some(exe_path) = exe {
                let key = format!("epic-{}", slugify_id(name));
                if seen_keys.insert(key.clone()) {
                    out.push(InstalledGame {
                        game_key: key,
                        title: name.to_string(),
                        source_app: "Epic".into(),
                        external_id: None,
                        install_dir: install_path,
                        launch_target: LaunchTarget::Executable(exe_path),
                    });
                }
            }
        }
    }

    // 3. User-added local game library folders
    for root in extra_game_dirs {
        if !root.is_dir() {
            continue;
        }
        let Ok(children) = fs::read_dir(root) else {
            continue;
        };
        for child in children.flatten() {
            let game_dir = child.path();
            if !game_dir.is_dir() {
                continue;
            }
            let folder_name = child.file_name().to_string_lossy().into_owned();
            let low = folder_name.to_ascii_lowercase();
            if SKIP_GAME_DIRS.contains(&low.as_str()) || low.starts_with('.') {
                continue;
            }
            if let Some(exe_path) = find_main_game_exe(&game_dir, &folder_name) {
                let title = clean_installed_game_title(&folder_name);
                let key = format!("local-{}", slugify_id(&title));
                if seen_keys.insert(key.clone()) {
                    out.push(InstalledGame {
                        game_key: key,
                        title,
                        source_app: "Local".into(),
                        external_id: None,
                        install_dir: game_dir,
                        launch_target: LaunchTarget::Executable(exe_path),
                    });
                }
            }
        }
    }

    out.sort_by(|a, b| {
        a.title
            .to_ascii_lowercase()
            .cmp(&b.title.to_ascii_lowercase())
    });
    out
}

/// Find the most likely primary game `.exe` inside an installed game directory (depth <= 3).
pub fn find_main_game_exe(root: &Path, folder_name: &str) -> Option<PathBuf> {
    let target_key = normalize_match_key(folder_name);
    let mut best: Option<(i64, PathBuf)> = None;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if visited > 2000 {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            let p = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if depth < 4 {
                    let dn = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if dn != "_commonredist"
                        && dn != "redist"
                        && dn != "directx"
                        && dn != "crashreport"
                        && dn != "easyanticheat"
                        && dn != "battleye"
                        && dn != "commonredist"
                    {
                        stack.push((p, depth + 1));
                    }
                }
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            if !p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
            {
                continue;
            }
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if SKIP_EXE_SUBSTRINGS.iter().any(|bad| stem.contains(bad)) {
                continue;
            }
            let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            if size < 180 * 1024 {
                continue;
            }

            let mut score: i64 = (size / (1024 * 1024)).min(120) as i64;
            if depth == 0 {
                score += 20;
            } else if stem.contains("win64-shipping") || stem.contains("shipping") {
                score += 35;
            }
            let exe_key = normalize_match_key(&stem);
            if !target_key.is_empty() && !exe_key.is_empty() {
                if exe_key == target_key {
                    score += 80;
                } else if target_key.contains(&exe_key) || exe_key.contains(&target_key) {
                    score += 40;
                }
            }

            if best.as_ref().is_none_or(|(prev, _)| score > *prev) {
                best = Some((score, p));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// Match a discovered save entry to an installed game by AppID or normalized title.
pub fn link_save_to_game<'a>(
    save: &DiscoveredSave,
    installed: &'a [InstalledGame],
    by_appid: &HashMap<&str, &'a InstalledGame>,
    by_key: &HashMap<String, &'a InstalledGame>,
) -> Option<&'a InstalledGame> {
    if let Some(ref aid) = save.external_id
        && let Some(hit) = by_appid.get(aid.as_str())
    {
        return Some(*hit);
    }
    let key = normalize_match_key(&save.game_name);
    if key.len() >= 4
        && let Some(hit) = by_key.get(&key)
    {
        return Some(*hit);
    }
    let _ = installed;
    None
}

/// Safely launch a verified `LaunchTarget` without shell string interpolation.
pub fn launch_game_target(target: &LaunchTarget) -> Result<(), String> {
    match target {
        LaunchTarget::SteamAppId(app_id) => {
            if !app_id.chars().all(|c| c.is_ascii_digit()) {
                return Err("Invalid Steam AppID.".into());
            }
            let uri = format!("steam://rungameid/{app_id}");
            let res = if cfg!(windows) {
                Command::new("explorer").arg(&uri).spawn()
            } else if cfg!(target_os = "macos") {
                Command::new("open").arg(&uri).spawn()
            } else {
                Command::new("xdg-open").arg(&uri).spawn()
            };
            res.map(|_| ()).map_err(|e| e.to_string())
        }
        LaunchTarget::Executable(exe) => {
            if !exe.is_file() {
                return Err(format!("Executable not found: {}", exe.display()));
            }
            let mut cmd = Command::new(exe);
            if let Some(parent) = exe.parent() {
                cmd.current_dir(parent);
            }
            cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
        }
    }
}

fn parse_acf_value(content: &str, key: &str) -> Option<String> {
    let prefix = format!("\"{key}\"");
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            let val = rest.trim().trim_matches('"').to_string();
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}
