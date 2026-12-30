use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use slotone_core::format_bytes;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaySession {
    pub started_unix: u64,
    pub ended_unix: u64,
    pub duration_seconds: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GameTelemetry {
    #[serde(default)]
    pub total_seconds: u64,
    #[serde(default)]
    pub last_played_unix: Option<u64>,
    #[serde(default)]
    pub favorite: bool,
    #[serde(default)]
    pub sessions: Vec<PlaySession>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TelemetryStore {
    #[serde(default)]
    pub games: HashMap<String, GameTelemetry>,
}

impl TelemetryStore {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, body).map_err(|e| e.to_string())?;
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    pub fn toggle_favorite(&mut self, game_id: &str) -> bool {
        let entry = self.games.entry(game_id.to_string()).or_default();
        entry.favorite = !entry.favorite;
        entry.favorite
    }

    pub fn record_session(
        &mut self,
        game_id: &str,
        started_unix: u64,
        ended_unix: u64,
    ) -> PlaySession {
        let dur = ended_unix.saturating_sub(started_unix);
        let session = PlaySession {
            started_unix,
            ended_unix,
            duration_seconds: dur,
        };
        let entry = self.games.entry(game_id.to_string()).or_default();
        entry.total_seconds = entry.total_seconds.saturating_add(dur);
        entry.last_played_unix = Some(ended_unix);
        entry.sessions.insert(0, session.clone());
        entry.sessions.truncate(50);
        session
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AchievementHighlight {
    pub name: String,
    pub unlocked: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoreMetadata {
    pub app_id: Option<String>,
    pub short_description: Option<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    pub release_date: Option<String>,
    pub genres: Vec<String>,
    pub min_requirements: Option<String>,
    pub total_achievements: Option<u64>,
    pub achievements: Vec<AchievementHighlight>,
    pub store_url: Option<String>,
    pub guides_url: Option<String>,
    pub wiki_url: Option<String>,
    pub checked_unix: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoreMetaCache {
    #[serde(default)]
    pub entries: HashMap<String, StoreMetadata>,
}

impl StoreMetaCache {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(raw) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, raw).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Strip HTML tags from Steam `pc_requirements.minimum` safely into readable plain text.
pub fn strip_html_to_text(raw: &str) -> String {
    let normalized = raw
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</li>", "\n")
        .replace("<li>", "• ")
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">");
    let mut out = String::with_capacity(normalized.len());
    let mut in_tag = false;
    for ch in normalized.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Fetch rich Steam Store metadata (description, genres, developer, release date, min specs, achievements).
pub fn fetch_steam_store_metadata(app_id: &str, game_title: &str) -> StoreMetadata {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(4))
        .timeout_read(Duration::from_secs(7))
        .user_agent("SlotOne/0.5 (+https://github.com/SPIN0ZAi/SlotOne)")
        .build();

    let mut meta = StoreMetadata {
        app_id: Some(app_id.to_string()),
        store_url: Some(format!("https://store.steampowered.com/app/{app_id}/")),
        guides_url: Some(format!("https://steamcommunity.com/app/{app_id}/guides/")),
        wiki_url: Some(format!(
            "https://www.pcgamingwiki.com/w/index.php?search={}",
            urlencode_simple(game_title)
        )),
        checked_unix: now_unix(),
        ..Default::default()
    };

    let url = format!("https://store.steampowered.com/api/appdetails?appids={app_id}&l=english");
    let Ok(resp) = agent.get(&url).call() else {
        return meta;
    };
    let Ok(val) = resp.into_json::<serde_json::Value>() else {
        return meta;
    };
    let Some(entry) = val.get(app_id) else {
        return meta;
    };
    if entry.get("success").and_then(|v| v.as_bool()) != Some(true) {
        return meta;
    }
    let Some(data) = entry.get("data") else {
        return meta;
    };

    meta.short_description = data
        .get("short_description")
        .and_then(|v| v.as_str())
        .map(strip_html_to_text);
    meta.developer = data
        .get("developers")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .map(String::from);
    meta.publisher = data
        .get("publishers")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .map(String::from);
    meta.release_date = data
        .get("release_date")
        .and_then(|v| v.get("date"))
        .and_then(|v| v.as_str())
        .map(String::from);
    if let Some(gs) = data.get("genres").and_then(|v| v.as_array()) {
        meta.genres = gs
            .iter()
            .filter_map(|g| {
                g.get("description")
                    .and_then(|d| d.as_str())
                    .map(String::from)
            })
            .collect();
    }
    meta.min_requirements = data
        .get("pc_requirements")
        .and_then(|v| v.get("minimum"))
        .and_then(|v| v.as_str())
        .map(strip_html_to_text);
    if let Some(ach) = data.get("achievements") {
        meta.total_achievements = ach.get("total").and_then(|v| v.as_u64());
        if let Some(hl) = ach.get("highlighted").and_then(|v| v.as_array()) {
            meta.achievements = hl
                .iter()
                .filter_map(|a| {
                    a.get("name")
                        .and_then(|n| n.as_str())
                        .map(|n| AchievementHighlight {
                            name: n.to_string(),
                            unlocked: false,
                        })
                })
                .collect();
        }
    }
    meta
}

/// Fast local disk metadata for an installed game directory or save root (capped walk).
pub fn inspect_local_game_info(
    install_dir: Option<&Path>,
    exe_path: Option<&Path>,
    save_path: &Path,
) -> (Option<String>, Option<String>, Option<u64>) {
    let target = install_dir.filter(|p| p.exists()).unwrap_or(save_path);
    let installed_unix = fs::metadata(target)
        .ok()
        .and_then(|m| m.created().ok().or_else(|| m.modified().ok()))
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs());

    let size_bytes = capped_dir_size(target, 3500);
    let size_formatted = if size_bytes > 0 {
        Some(format_bytes(size_bytes))
    } else {
        None
    };

    let version = exe_path.and_then(read_windows_exe_version);
    (size_formatted, version, installed_unix)
}

fn capped_dir_size(root: &Path, max_files: usize) -> u64 {
    if root.is_file() {
        return fs::metadata(root).map(|m| m.len()).unwrap_or(0);
    }
    let mut stack = vec![root.to_path_buf()];
    let mut total = 0u64;
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        if seen >= max_files {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                seen += 1;
                if let Ok(md) = fs::metadata(&p) {
                    total = total.saturating_add(md.len());
                }
            }
        }
    }
    total
}

#[cfg(windows)]
fn read_windows_exe_version(exe: &Path) -> Option<String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    if !exe.is_file() {
        return None;
    }
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            "(Get-Item -LiteralPath $env:SLOTONE_VER_EXE).VersionInfo.FileVersion",
        ])
        .env("SLOTONE_VER_EXE", exe)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() || s == "0.0.0.0" {
        None
    } else {
        Some(s)
    }
}

#[cfg(not(windows))]
fn read_windows_exe_version(_exe: &Path) -> Option<String> {
    None
}

/// Extract a clean franchise prefix (e.g. `"Grand Theft Auto"`, `"Assassin's Creed"`,
/// `"Resident Evil"`, `"Far Cry"`, `"Fallout"`, `"Final Fantasy"`, `"Silent Hill"`)
/// for local "More Like This in Your Library" recommendations.
pub fn franchise_key(title: &str) -> Option<String> {
    let low = title.to_ascii_lowercase();
    for prefix in [
        "grand theft auto",
        "assassin's creed",
        "resident evil",
        "silent hill",
        "far cry",
        "fallout",
        "final fantasy",
        "the legend of zelda",
        "super mario",
        "mario",
        "watch dogs",
        "star wars",
        "god of war",
        "the last of us",
        "horizon",
        "marvel's spider-man",
        "kingdom come",
        "borderlands",
        "call of duty",
        "katamari",
        "life is strange",
        "dragon age",
        "outlast",
        "doom",
        "wolfenstein",
        "nier",
        "dishonored",
        "dying light",
        "the outer worlds",
        "the evil within",
    ] {
        if low.starts_with(prefix) {
            return Some(prefix.to_string());
        }
    }
    None
}

fn urlencode_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => out.push(b as char),
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(hex_nibble(b >> 4));
                out.push(hex_nibble(b & 0x0F));
            }
        }
    }
    out
}

fn hex_nibble(v: u8) -> char {
    const H: &[u8; 16] = b"0123456789ABCDEF";
    H[v as usize] as char
}

/// Shared handle type for tracking active game play timers.
pub type ActiveSessions = Arc<Mutex<HashMap<String, u64>>>;
