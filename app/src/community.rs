use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use slotone_core::normalize_match_key;

const INDEX_TTL_SECS: u64 = 6 * 3600;
const MAX_DOWNLOAD_BYTES: u64 = 150 * 1024 * 1024;
const USER_AGENT: &str = "SlotOne/0.1 (+https://github.com/SPIN0ZAi/SlotOne)";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CommunitySaveItem {
    pub id: String,
    pub provider: String,
    pub title: String,
    pub author: String,
    pub category: String,
    pub size_bytes: Option<u64>,
    pub likes: Option<u64>,
    pub page_url: String,
    /// Present for direct downloads (GitHub raw repos). Empty for GameBanana until resolved on click.
    pub download_url: Option<String>,
    pub gb_item_type: Option<String>,
    pub gb_item_id: Option<u64>,
    pub file_name: Option<String>,
    pub note: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub game_version: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub account_bound_warning: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommunitySearchResult {
    pub query: String,
    pub items: Vec<CommunitySaveItem>,
    pub providers_checked: Vec<String>,
    pub notes: Vec<String>,
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(12))
        .user_agent(USER_AGENT)
        .build()
}

pub(crate) fn http_agent_no_redirects() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(12))
        .redirects(0)
        .user_agent(USER_AGENT)
        .build()
}

fn resolve_redirect_url(current_url: &str, location: &str) -> Result<String, String> {
    if location.starts_with("https://") {
        return Ok(location.to_string());
    }
    if location.starts_with("http://") || location.starts_with("//") {
        return Err(format!("Blocked non-HTTPS redirect target: {location}"));
    }
    if location.starts_with('/') {
        let (scheme, rest) = current_url
            .split_once("://")
            .ok_or_else(|| format!("Invalid base URL: {current_url}"))?;
        let authority = rest.split('/').next().unwrap_or("");
        return Ok(format!("{scheme}://{authority}{location}"));
    }
    Err(format!("Blocked unsupported redirect location: {location}"))
}

fn call_with_redirect_allowlist<F>(
    initial_url: &str,
    extra_headers: &[(&str, &str)],
    allow_initial: F,
    allow_hop: fn(&str) -> bool,
) -> Result<ureq::Response, String>
where
    F: Fn(&str) -> bool,
{
    const MAX_REDIRECTS: usize = 5;
    let agent = http_agent_no_redirects();
    let mut current = initial_url.to_string();

    for hop in 0..=MAX_REDIRECTS {
        let allowed = if hop == 0 {
            allow_initial(&current)
        } else {
            allow_hop(&current)
        };
        if !allowed {
            return Err(format!(
                "Blocked redirect to non-allowlisted download domain: {current}"
            ));
        }

        let mut req = agent.get(&current);
        if hop == 0 {
            for (k, v) in extra_headers {
                req = req.set(k, v);
            }
        }
        let resp = req.call().map_err(|e| format!("Download failed: {e}"))?;
        let status = resp.status();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = resp
                .header("Location")
                .ok_or_else(|| format!("HTTP {status} redirect without Location header"))?;
            let next = resolve_redirect_url(&current, loc)?;
            if !allow_hop(&next) {
                return Err(format!(
                    "Blocked redirect to non-allowlisted download domain: {next}"
                ));
            }
            current = next;
            continue;
        }
        return Ok(resp);
    }
    Err("Too many HTTP redirects while downloading save".into())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn urlencode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push_str("%20");
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn is_allowed_download_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    let host = host_port
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let exact = [
        "github.com",
        "raw.githubusercontent.com",
        "objects.githubusercontent.com",
        "codeload.github.com",
        "release-assets.githubusercontent.com",
        "gamebanana.com",
        "archive.org",
    ];
    if exact.contains(&host.as_str()) {
        return true;
    }
    host.ends_with(".gamebanana.com")
        || host.ends_with(".githubusercontent.com")
        || host.ends_with(".archive.org")
        || host.ends_with(".nexus-cdn.com")
        || host.ends_with(".nexusmods.com")
}

pub fn sanitize_download_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("community-save.zip");
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim().trim_matches('.');
    if trimmed.is_empty() {
        "community-save.zip".into()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn fetch_cached_text(cache_dir: &Path, cache_name: &str, url: &str) -> Result<String, String> {
    let _ = fs::create_dir_all(cache_dir);
    let cache_path = cache_dir.join(cache_name);
    if let Ok(md) = fs::metadata(&cache_path)
        && let Ok(mod_t) = md.modified()
        && let Ok(age) = SystemTime::now().duration_since(mod_t)
        && age.as_secs() < INDEX_TTL_SECS
        && let Ok(text) = fs::read_to_string(&cache_path)
        && !text.is_empty()
    {
        return Ok(text);
    }

    let resp = http_agent()
        .get(url)
        .call()
        .map_err(|e| format!("Network error fetching {url}: {e}"))?;
    let body = resp
        .into_string()
        .map_err(|e| format!("Read error from {url}: {e}"))?;
    if !body.is_empty() {
        let _ = fs::write(&cache_path, &body);
    }
    Ok(body)
}

fn word_tokens(s: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the",
        "of",
        "and",
        "edition",
        "definitive",
        "remastered",
        "enhanced",
        "hd",
        "goty",
        "complete",
        "director",
        "cut",
        "switch",
        "ps2",
        "ps3",
        "pc",
        "for",
        "game",
        "slot",
    ];
    s.to_ascii_lowercase()
        .replace([':', '-', '_', '.', '(', ')', '[', ']', '/', '\''], " ")
        .split_whitespace()
        .filter(|w| w.len() >= 2 && !STOP.contains(w))
        .map(String::from)
        .collect()
}

fn titles_match(query: &str, candidate: &str) -> bool {
    let qk = normalize_match_key(query);
    let ck = normalize_match_key(candidate);
    if qk.len() >= 4 && ck.contains(&qk) {
        return true;
    }
    let qt = word_tokens(query);
    let ct = word_tokens(candidate);
    if qt.is_empty() || ct.is_empty() {
        return false;
    }
    let shared = qt.intersection(&ct).count();
    let needed = if qt.len() <= 2 {
        qt.len()
    } else {
        (qt.len() * 2).div_ceil(3)
    };
    shared >= needed.max(1)
}

/// Parse `Viren070/NX_Saves` `index.md` lines of format `[Title [Tags] [TitleID].zip](https://...)`.
pub fn parse_nx_saves_index(
    md: &str,
    game_title: &str,
    title_id: Option<&str>,
) -> Vec<CommunitySaveItem> {
    let tid_upper = title_id
        .map(|s| s.to_ascii_uppercase())
        .filter(|s| s.len() == 16 && s.chars().all(|c| c.is_ascii_hexdigit()));
    let mut out = Vec::new();
    for line in md.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix('[') else {
            continue;
        };
        let Some((label, url_part)) = rest.split_once("](") else {
            continue;
        };
        let Some(url) = url_part.strip_suffix(')') else {
            continue;
        };
        if !url.starts_with("https://github.com/Viren070/NX_Saves/") {
            continue;
        }
        let label_upper = label.to_ascii_uppercase();
        let id_match = tid_upper
            .as_deref()
            .is_some_and(|t| label_upper.contains(t));
        let title_match = titles_match(game_title, label);
        if !id_match && !title_match {
            continue;
        }
        let file_name = label.trim().to_string();
        out.push(CommunitySaveItem {
            id: format!(
                "nx-{}",
                normalize_match_key(&file_name)
                    .chars()
                    .take(28)
                    .collect::<String>()
            ),
            provider: "NX_Saves".into(),
            title: file_name.trim_end_matches(".zip").to_string(),
            author: "Viren070/NX_Saves".into(),
            category: "Switch Save".into(),
            size_bytes: None,
            likes: None,
            page_url: "https://github.com/Viren070/NX_Saves".into(),
            download_url: Some(url.to_string()),
            gb_item_type: None,
            gb_item_id: None,
            file_name: Some(sanitize_download_filename(&file_name)),
            note: if id_match {
                Some("Exact Switch TitleID match".into())
            } else {
                Some("Matched by title".into())
            },
            ..Default::default()
        });
        if out.len() >= 10 {
            break;
        }
    }
    out
}

/// Parse `bucanero/apollo-saves` platform README table rows (`| [Title](SERIAL/) | SERIAL |`).
pub fn parse_apollo_readme_serials(md: &str, game_title: &str) -> Vec<(String, String)> {
    let mut hits = Vec::new();
    for line in md.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("| [") {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if cols.len() < 3 {
            continue;
        }
        let col_title = cols[1];
        let serial = cols[2].to_ascii_uppercase();
        let Some(end_bracket) = col_title.find("](") else {
            continue;
        };
        let label = &col_title[1..end_bracket];
        if titles_match(game_title, label) && !serial.is_empty() {
            hits.push((serial, label.to_string()));
            if hits.len() >= 3 {
                break;
            }
        }
    }
    hits
}

fn apollo_platform_dir(source_kind: &str) -> Option<&'static str> {
    match source_kind {
        "ps1" => Some("PS1"),
        "ps2" => Some("PS2"),
        "ps3" => Some("PS3"),
        "ps4" => Some("PS4"),
        "psp" => Some("PSP"),
        "psv" => Some("PSV"),
        _ => None,
    }
}

fn search_apollo(
    cache_dir: &Path,
    source_kind: &str,
    game_title: &str,
    external_id: Option<&str>,
) -> Result<Vec<CommunitySaveItem>, String> {
    let Some(plat) = apollo_platform_dir(source_kind) else {
        return Ok(Vec::new());
    };
    let mut serials: Vec<(String, String)> = Vec::new();
    if let Some(ext) = external_id {
        let norm = ext.to_ascii_uppercase().replace(['-', '_'], "");
        if norm.len() >= 8 && norm.chars().take(4).all(|c| c.is_ascii_alphabetic()) {
            serials.push((norm, game_title.to_string()));
        }
    }
    if serials.is_empty() {
        let readme_url = format!(
            "https://raw.githubusercontent.com/bucanero/apollo-saves/master/{plat}/README.md"
        );
        let md = fetch_cached_text(cache_dir, &format!("apollo_{plat}.md"), &readme_url)?;
        serials = parse_apollo_readme_serials(&md, game_title);
    }
    let agent = http_agent();
    let mut out = Vec::new();
    for (serial, label) in serials.into_iter().take(2) {
        let api_url =
            format!("https://api.github.com/repos/bucanero/apollo-saves/contents/{plat}/{serial}");
        let Ok(resp) = agent.get(&api_url).call() else {
            continue;
        };
        let Ok(val) = resp.into_json::<Value>() else {
            continue;
        };
        let Some(arr) = val.as_array() else {
            continue;
        };
        for item in arr {
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if !name.to_ascii_lowercase().ends_with(".zip") {
                continue;
            }
            let Some(dl) = item.get("download_url").and_then(|v| v.as_str()) else {
                continue;
            };
            let size = item.get("size").and_then(|v| v.as_u64());
            out.push(CommunitySaveItem {
                id: format!("apollo-{plat}-{serial}-{name}"),
                provider: format!("Apollo ({plat})"),
                title: format!("{label} — {serial} ({name})"),
                author: "bucanero/apollo-saves".into(),
                category: format!("{plat} Save"),
                size_bytes: size,
                likes: None,
                page_url: format!(
                    "https://github.com/bucanero/apollo-saves/tree/master/{plat}/{serial}"
                ),
                download_url: Some(dl.to_string()),
                gb_item_type: None,
                gb_item_id: None,
                file_name: Some(sanitize_download_filename(&format!("{serial}_{name}"))),
                note: Some(format!("Verified Apollo DB {plat} title {serial}")),
                ..Default::default()
            });
            if out.len() >= 8 {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

fn search_pcsx2_repo(
    cache_dir: &Path,
    game_title: &str,
    external_id: Option<&str>,
) -> Result<Vec<CommunitySaveItem>, String> {
    let url = "https://api.github.com/repos/PokemonHacker1337/PCSX2-Save-Files/contents";
    let body = fetch_cached_text(cache_dir, "pcsx2_saves_root.json", url)?;
    let arr: Vec<Value> = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let norm_id = external_id.map(|s| s.to_ascii_uppercase().replace(['-', '_'], ""));
    let mut out = Vec::new();
    for entry in arr {
        let name = entry.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();
        if !(lower.ends_with(".psu") || lower.ends_with(".ps2") || lower.ends_with(".zip")) {
            continue;
        }
        let name_norm = name.to_ascii_uppercase().replace(['-', '_'], "");
        let id_hit = norm_id
            .as_deref()
            .is_some_and(|id| !id.is_empty() && name_norm.contains(id));
        if !id_hit && !titles_match(game_title, name) {
            continue;
        }
        let Some(dl) = entry.get("download_url").and_then(|v| v.as_str()) else {
            continue;
        };
        out.push(CommunitySaveItem {
            id: format!(
                "pcsx2-{}",
                normalize_match_key(name)
                    .chars()
                    .take(24)
                    .collect::<String>()
            ),
            provider: "PCSX2 Saves".into(),
            title: name.to_string(),
            author: "PCSX2-Save-Files".into(),
            category: "PS2 Save".into(),
            size_bytes: entry.get("size").and_then(|v| v.as_u64()),
            likes: None,
            page_url: "https://github.com/PokemonHacker1337/PCSX2-Save-Files".into(),
            download_url: Some(dl.to_string()),
            gb_item_type: None,
            gb_item_id: None,
            file_name: Some(sanitize_download_filename(name)),
            note: Some("Community PCSX2 save file".into()),
            ..Default::default()
        });
        if out.len() >= 6 {
            break;
        }
    }
    Ok(out)
}

/// Distinguish genuine downloadable save files from gameplay/UI mods on GameBanana
/// (e.g. rejects "BetterSaves (Infinite Save Slots)", "Save Anywhere", tutorials, WIPs).
pub fn is_likely_gamebanana_save_file(model: &str, title: &str, category: &str) -> bool {
    if !model.eq_ignore_ascii_case("Mod") {
        return false;
    }
    let t = title.to_ascii_lowercase();
    let c = category.to_ascii_lowercase();

    const REJECT_TERMS: &[&str] = &[
        "better save",
        "bettersave",
        "infinite save",
        "unlimited save",
        "save anywhere",
        "save slot",
        "save point",
        "save state mod",
        "save folder",
        "editor",
        "manager",
        "mover",
        "portrait",
        "how to",
        "tutorial",
        "multiplier",
        "plugin",
        "loader",
        "patch",
        "cheat",
        "trainer",
    ];
    if REJECT_TERMS.iter().any(|bad| t.contains(bad)) {
        return false;
    }

    const STRONG_SAVE_TERMS: &[&str] = &[
        "save file",
        "savefile",
        "savegame",
        "save game",
        "savedata",
        "save data",
        "100% save",
        "100% file",
        "complete save",
        "completed save",
        "starter save",
        "new game+",
        "ng+ save",
        "all unlocked save",
        "post-game save",
        "postgame save",
        "chapter save",
    ];
    let cat_is_save = c.contains("save file") || c == "saves" || c == "save data";
    cat_is_save
        || STRONG_SAVE_TERMS.iter().any(|good| t.contains(good))
        || (t.contains("100%") && t.contains("save"))
}

fn search_gamebanana(game_title: &str) -> Result<Vec<CommunitySaveItem>, String> {
    let agent = http_agent();
    let match_url = format!(
        "https://gamebanana.com/apiv11/Util/Game/NameMatch?_sName={}",
        urlencode_component(game_title)
    );
    let resp = agent
        .get(&match_url)
        .call()
        .map_err(|e| format!("GameBanana lookup failed: {e}"))?;
    let val: Value = resp.into_json().map_err(|e| e.to_string())?;
    let Some(records) = val.get("_aRecords").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let Some(best_game) = records.iter().find(|r| {
        let nm = r.get("_sName").and_then(|v| v.as_str()).unwrap_or("");
        titles_match(game_title, nm)
    }) else {
        return Ok(Vec::new());
    };
    let Some(gb_game_id) = best_game.get("_idRow").and_then(|v| v.as_u64()) else {
        return Ok(Vec::new());
    };

    let feed_url = format!(
        "https://gamebanana.com/apiv11/Game/{gb_game_id}/Subfeed?_sSort=default&_nPage=1&_sName=save"
    );
    let feed_resp = agent
        .get(&feed_url)
        .call()
        .map_err(|e| format!("GameBanana feed failed: {e}"))?;
    let feed_val: Value = feed_resp.into_json().map_err(|e| e.to_string())?;
    let Some(mods) = feed_val.get("_aRecords").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };

    let mut out = Vec::new();
    for m in mods {
        if m.get("_bHasFiles").and_then(|v| v.as_bool()) != Some(true) {
            continue;
        }
        let Some(item_id) = m.get("_idRow").and_then(|v| v.as_u64()) else {
            continue;
        };
        let model = m
            .get("_sModelName")
            .and_then(|v| v.as_str())
            .unwrap_or("Mod");
        let name = m
            .get("_sName")
            .and_then(|v| v.as_str())
            .unwrap_or("Save File");
        let cat = m
            .get("_aRootCategory")
            .and_then(|c| c.get("_sName"))
            .and_then(|v| v.as_str())
            .unwrap_or("Mod");
        if !is_likely_gamebanana_save_file(model, name, cat) {
            continue;
        }
        let author = m
            .get("_aSubmitter")
            .and_then(|s| s.get("_sName"))
            .and_then(|v| v.as_str())
            .unwrap_or("Community");
        let page_url = m
            .get("_sProfileUrl")
            .and_then(|v| v.as_str())
            .unwrap_or("https://gamebanana.com/")
            .to_string();
        let likes = m.get("_nLikeCount").and_then(|v| v.as_u64());
        out.push(CommunitySaveItem {
            id: format!("gb-{model}-{item_id}"),
            provider: "GameBanana".into(),
            title: name.to_string(),
            author: author.to_string(),
            category: cat.to_string(),
            size_bytes: None,
            likes,
            page_url,
            download_url: None,
            gb_item_type: Some(model.to_string()),
            gb_item_id: Some(item_id),
            file_name: None,
            note: Some("Verified save-file submission (mods filtered out)".into()),
            ..Default::default()
        });
        if out.len() >= 10 {
            break;
        }
    }
    Ok(out)
}

fn is_archive_save_candidate(title: &str) -> bool {
    let t = title.to_ascii_lowercase();
    const BAD: &[&str] = &[
        "repack",
        "retail",
        "dvd",
        "iso",
        "bios",
        "youtube",
        "commercial",
        "magazine",
        "demo",
        "soundtrack",
        "abandonware",
        "beta ",
        "real mod",
        "gta vi",
        "gta 6",
        "pack of all",
    ];
    if BAD.iter().any(|b| t.contains(b)) {
        return false;
    }
    t.contains("save") || t.contains("savegame") || t.contains("savedata")
}

/// Keyless search against Internet Archive (`archive.org`) for genuine PC/console save archives.
fn search_archive_org(game_title: &str) -> Result<Vec<CommunitySaveItem>, String> {
    let clean_q: String = game_title
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == ' ' {
                c
            } else {
                ' '
            }
        })
        .collect();
    let q_trimmed = clean_q.split_whitespace().collect::<Vec<_>>().join(" ");
    if q_trimmed.len() < 3 {
        return Ok(Vec::new());
    }
    let lucene = format!(
        "(mediatype:data OR mediatype:software) AND title:(save OR savegame OR savedata) AND title:(\"{q_trimmed}\")"
    );
    let url = format!(
        "https://archive.org/advancedsearch.php?q={}&fl[]=identifier&fl[]=title&fl[]=downloads&fl[]=creator&sort[]=downloads+desc&rows=8&output=json",
        urlencode_component(&lucene)
    );
    let agent = http_agent();
    let resp = agent
        .get(&url)
        .call()
        .map_err(|e| format!("Archive.org search failed: {e}"))?;
    let val: Value = resp.into_json().map_err(|e| e.to_string())?;
    let Some(docs) = val
        .get("response")
        .and_then(|r| r.get("docs"))
        .and_then(|d| d.as_array())
    else {
        return Ok(Vec::new());
    };

    const SAVE_ARCHIVE_EXTS: &[&str] = &[
        ".zip", ".7z", ".rar", ".sav", ".sl2", ".sl3", ".psu", ".ps2", ".p2s", ".gci", ".mcs",
        ".mcd",
    ];
    let mut out = Vec::new();
    for doc in docs {
        let Some(ident) = doc.get("identifier").and_then(|v| v.as_str()) else {
            continue;
        };
        let title = doc.get("title").and_then(|v| v.as_str()).unwrap_or(ident);
        if !is_archive_save_candidate(title) || !titles_match(game_title, title) {
            continue;
        }
        let meta_url = format!(
            "https://archive.org/metadata/{}",
            urlencode_component(ident)
        );
        let Ok(mresp) = agent.get(&meta_url).call() else {
            continue;
        };
        let Ok(mval) = mresp.into_json::<Value>() else {
            continue;
        };
        let Some(files) = mval.get("files").and_then(|f| f.as_array()) else {
            continue;
        };
        let picked = files.iter().find(|f| {
            let name = f
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let size = f
                .get("size")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                })
                .unwrap_or(0);
            size > 0
                && size <= 100 * 1024 * 1024
                && SAVE_ARCHIVE_EXTS.iter().any(|ext| name.ends_with(ext))
        });
        let Some(file_obj) = picked else {
            continue;
        };
        let fname = file_obj
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("save.zip");
        let size = file_obj.get("size").and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        });
        let dl_url = format!(
            "https://archive.org/download/{}/{}",
            urlencode_component(ident),
            fname
                .split('/')
                .map(urlencode_component)
                .collect::<Vec<_>>()
                .join("/")
        );
        let author = doc
            .get("creator")
            .and_then(|v| v.as_str())
            .unwrap_or("Internet Archive");
        let downloads = doc.get("downloads").and_then(|v| v.as_u64());
        out.push(CommunitySaveItem {
            id: format!("ia-{ident}"),
            provider: "Archive.org".into(),
            title: title.to_string(),
            author: author.to_string(),
            category: "Save Archive".into(),
            size_bytes: size,
            likes: downloads,
            page_url: format!("https://archive.org/details/{ident}"),
            download_url: Some(dl_url),
            gb_item_type: None,
            gb_item_id: None,
            file_name: Some(sanitize_download_filename(fname)),
            note: Some("Public archive download".into()),
            ..Default::default()
        });
        if out.len() >= 6 {
            break;
        }
    }
    Ok(out)
}

/// Resolve a GameBanana submission's direct file download URL via `Core/Item/Data`.
pub fn resolve_gamebanana_file(item_type: &str, item_id: u64) -> Result<(String, String), String> {
    let url = format!(
        "https://api.gamebanana.com/Core/Item/Data?itemtype[]={}&itemid[]={}&fields[]=Files().aFiles()",
        urlencode_component(item_type),
        item_id
    );
    let resp = http_agent()
        .get(&url)
        .call()
        .map_err(|e| format!("GameBanana file lookup failed: {e}"))?;
    let val: Value = resp.into_json().map_err(|e| e.to_string())?;
    let files_obj = val
        .as_array()
        .and_then(|a| a.first())
        .and_then(|b| b.as_array())
        .and_then(|b| b.first())
        .and_then(|c| c.as_object())
        .ok_or_else(|| "No downloadable files found on this GameBanana submission.".to_string())?;
    // Pick the first clean, non-archived file
    let picked = files_obj
        .values()
        .find(|f| f.get("_bIsArchived").and_then(|v| v.as_bool()) != Some(true))
        .or_else(|| files_obj.values().next())
        .ok_or_else(|| "Submission has an empty file list.".to_string())?;
    let dl = picked
        .get("_sDownloadUrl")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing _sDownloadUrl in GameBanana response.".to_string())?;
    let fname = picked
        .get("_sFile")
        .and_then(|v| v.as_str())
        .unwrap_or("gamebanana-save.zip");
    if !is_allowed_download_url(dl) {
        return Err(format!("Blocked non-allowlisted download URL: {dl}"));
    }
    Ok((dl.to_string(), sanitize_download_filename(fname)))
}

/// Search all clean, keyless community save repositories for a game.
pub fn search_community_saves(
    cache_dir: &Path,
    source_kind: &str,
    game_title: &str,
    external_id: Option<&str>,
) -> CommunitySearchResult {
    let mut items = Vec::new();
    let mut providers_checked = Vec::new();
    let mut notes = Vec::new();

    if source_kind == "switch" {
        providers_checked.push("NX_Saves".into());
        let url = "https://raw.githubusercontent.com/Viren070/NX_Saves/main/index.md";
        match fetch_cached_text(cache_dir, "nx_saves_index.md", url) {
            Ok(md) => items.extend(parse_nx_saves_index(&md, game_title, external_id)),
            Err(e) => notes.push(format!("NX_Saves offline: {e}")),
        }
    }

    if apollo_platform_dir(source_kind).is_some() {
        let label = format!("Apollo ({})", source_kind.to_ascii_uppercase());
        providers_checked.push(label);
        match search_apollo(cache_dir, source_kind, game_title, external_id) {
            Ok(found) => items.extend(found),
            Err(e) => notes.push(format!("Apollo DB offline: {e}")),
        }
    }

    if source_kind == "ps2" {
        providers_checked.push("PCSX2 Saves".into());
        match search_pcsx2_repo(cache_dir, game_title, external_id) {
            Ok(found) => items.extend(found),
            Err(e) => notes.push(format!("PCSX2 repo offline: {e}")),
        }
    }

    providers_checked.push("GameBanana".into());
    match search_gamebanana(game_title) {
        Ok(found) => items.extend(found),
        Err(e) => notes.push(format!("GameBanana offline: {e}")),
    }

    providers_checked.push("Archive.org".into());
    match search_archive_org(game_title) {
        Ok(found) => items.extend(found),
        Err(e) => notes.push(format!("Archive.org offline: {e}")),
    }

    for item in &mut items {
        enrich_community_item(item, source_kind);
    }

    CommunitySearchResult {
        query: game_title.to_string(),
        items,
        providers_checked,
        notes,
    }
}

pub fn classify_save_tags(title: &str, category: &str, note: Option<&str>) -> Vec<String> {
    let combined = format!(
        "{} {} {}",
        title.to_ascii_lowercase(),
        category.to_ascii_lowercase(),
        note.unwrap_or("").to_ascii_lowercase()
    );
    let mut tags = Vec::new();
    if combined.contains("100%")
        || combined.contains("all collectibles")
        || combined.contains("completed")
        || combined.contains("complete save")
        || combined.contains("platinum")
    {
        tags.push("100%".into());
    }
    if combined.contains("final boss")
        || combined.contains("before boss")
        || combined.contains("endgame")
        || combined.contains("point of no return")
    {
        tags.push("before-final-boss".into());
    }
    if combined.contains("new game+")
        || combined.contains("new game plus")
        || combined.contains("ng+")
    {
        tags.push("new-game-plus".into());
    }
    if combined.contains("starter")
        || combined.contains("prologue")
        || combined.contains("chapter 1")
        || combined.contains("fresh start")
    {
        tags.push("starter".into());
    }
    tags
}

pub fn extract_game_version(text: &str) -> Option<String> {
    for tok in text.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | ',')) {
        let lower = tok.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix('v')
            && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
            && rest.contains('.')
            && rest.len() <= 16
        {
            return Some(format!("v{rest}"));
        }
    }
    None
}

pub fn has_account_bound_signal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("steamid")
        || lower.contains("steam id")
        || lower.contains("account-bound")
        || lower.contains("account bound")
        || lower.contains("psn id")
        || lower.contains("encrypted save")
        || lower.contains("re-sign")
        || lower.contains("resign")
}

pub fn enrich_community_item(item: &mut CommunitySaveItem, source_kind: &str) {
    if item.platform.is_none() {
        item.platform = Some(match source_kind {
            "switch" => "Nintendo Switch".into(),
            "ps2" => "PS2 (PCSX2)".into(),
            "ps3" => "PS3 (RPCS3)".into(),
            "ps4" => "PS4".into(),
            "psp" => "PSP (PPSSPP)".into(),
            "wiiu" => "Wii U (Cemu)".into(),
            _ => "PC".into(),
        });
    }
    if item.game_version.is_none() {
        item.game_version = extract_game_version(&item.title)
            .or_else(|| item.note.as_deref().and_then(extract_game_version));
    }
    if item.tags.is_empty() {
        item.tags = classify_save_tags(&item.title, &item.category, item.note.as_deref());
    }
    let combined = format!(
        "{} {} {}",
        item.title,
        item.provider,
        item.note.as_deref().unwrap_or("")
    );
    item.account_bound_warning = has_account_bound_signal(&combined);
}

/// Download a file from an allowlisted HTTPS URL with size caps and atomic temp-file writes.
pub fn download_allowlisted_file(
    url: &str,
    dest_dir: &Path,
    file_name: &str,
    extra_headers: &[(&str, &str)],
) -> Result<PathBuf, String> {
    if !is_allowed_download_url(url) {
        return Err(format!("Blocked non-allowlisted download domain: {url}"));
    }
    fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let safe_name = format!("{}-{}", now_unix(), sanitize_download_filename(file_name));
    let dest = dest_dir.join(&safe_name);
    let tmp = slotone_core::path_safety::unique_temp_path(&dest, "slotone.part");

    let resp = call_with_redirect_allowlist(
        url,
        extra_headers,
        is_allowed_download_url,
        is_allowed_download_url,
    )?;
    let mut reader = resp.into_reader();
    let mut out = File::create(&tmp).map_err(|e| e.to_string())?;
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_DOWNLOAD_BYTES {
            let _ = fs::remove_file(&tmp);
            return Err("Download aborted: exceeded 150 MiB safety limit.".into());
        }
        out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
    }
    out.flush().map_err(|e| e.to_string())?;
    out.sync_all().map_err(|e| e.to_string())?;
    drop(out);
    fs::rename(&tmp, &dest).map_err(|e| e.to_string())?;
    slotone_core::path_safety::sync_dir_best_effort(&dest);
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_download_domains_and_filenames() {
        assert!(is_allowed_download_url(
            "https://raw.githubusercontent.com/bucanero/apollo-saves/master/PS2/SLUS20267/00000001.zip"
        ));
        assert!(is_allowed_download_url("https://gamebanana.com/dl/1572983"));
        assert!(is_allowed_download_url(
            "https://cf-files.nexus-cdn.com/foo/bar.7z"
        ));
        assert!(!is_allowed_download_url("http://gamebanana.com/dl/1"));
        assert!(!is_allowed_download_url("https://evil.example/save.zip"));
        assert_eq!(
            sanitize_download_filename("../../etc/passwd.zip"),
            "passwd.zip"
        );
    }

    #[test]
    fn parses_nx_saves_and_apollo_indexes() {
        let nx = "[Celeste [100%] [01002B30028F6000].zip](https://github.com/Viren070/NX_Saves/raw/main/nintendo/switch/savegames/Celeste.zip)\n";
        let hits = parse_nx_saves_index(nx, "Different Title", Some("01002B30028F6000"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].provider, "NX_Saves");
        assert_eq!(hits[0].note.as_deref(), Some("Exact Switch TitleID match"));

        let apollo = "| [007: Nightfire](SLUS20579/) | SLUS20579 |\n";
        let ser = parse_apollo_readme_serials(apollo, "007 Nightfire");
        assert_eq!(ser, vec![("SLUS20579".into(), "007: Nightfire".into())]);
    }

    #[test]
    fn filters_gamebanana_mods_and_archive_noise() {
        assert!(!is_likely_gamebanana_save_file(
            "Mod",
            "BetterSaves (Infinite Save Slots)",
            "UI"
        ));
        assert!(!is_likely_gamebanana_save_file(
            "Mod",
            "Save Anywhere",
            "Gameplay"
        ));
        assert!(!is_likely_gamebanana_save_file(
            "Tutorial",
            "How to make different save folders",
            "Other/Misc"
        ));
        assert!(is_likely_gamebanana_save_file(
            "Mod",
            "100% Save File / 202 Save File",
            "Other/Misc"
        ));
        assert!(is_likely_gamebanana_save_file(
            "Mod",
            "Chapter 3 Post-Boss Progress",
            "Save Files"
        ));
        assert!(is_archive_save_candidate(
            "Alan Wake II Point of No Return Save"
        ));
        assert!(!is_archive_save_candidate(
            "Silent Hill 2 Enhanced Edition Repack"
        ));
        assert!(!is_archive_save_candidate(
            "GTA V Original DVD Retail Discs PC"
        ));
        assert!(is_allowed_download_url(
            "https://archive.org/download/save-file/GTAV_100.zip"
        ));
    }

    #[test]
    fn blocks_redirect_to_disallowed_host() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::thread;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut req_buf = [0u8; 512];
                let _ = stream.read(&mut req_buf);
                let reply = "HTTP/1.1 302 Found\r\nLocation: https://evil.example/payload.zip\r\nContent-Length: 0\r\n\r\n";
                let _ = stream.write_all(reply.as_bytes());
            }
        });

        let local_url = format!("http://{addr}/start");
        let res = call_with_redirect_allowlist(
            &local_url,
            &[],
            |u| u.starts_with("http://127.0.0.1:"),
            is_allowed_download_url,
        );
        server.join().unwrap();
        let err = res.expect_err("302 redirect to evil.example must be blocked");
        assert!(err.contains("Blocked redirect"), "unexpected error: {err}");
    }

    #[test]
    fn enriches_save_finder_tags_version_platform_and_account_bound_warning() {
        let mut item = CommunitySaveItem {
            id: "test-1".into(),
            provider: "GameBanana".into(),
            title: "Elden Ring 100% NG+ Before Final Boss (v1.12.3)".into(),
            author: "Tarnished".into(),
            category: "Save".into(),
            note: Some("Requires SteamID re-sign".into()),
            ..Default::default()
        };
        enrich_community_item(&mut item, "steam");
        assert_eq!(item.platform.as_deref(), Some("PC"));
        assert_eq!(item.game_version.as_deref(), Some("v1.12.3"));
        assert!(item.tags.contains(&"100%".to_string()));
        assert!(item.tags.contains(&"new-game-plus".to_string()));
        assert!(item.tags.contains(&"before-final-boss".to_string()));
        assert!(item.account_bound_warning);

        assert_eq!(
            classify_save_tags("Starter Prologue Save", "Save", None),
            vec!["starter".to_string()]
        );
    }

    #[test]
    fn phase6_gate_10_popular_games_install_undo_or_nothing_found() {
        use slotone_core::{DiscoveredSave, Vault, apply_save_install, restore_snapshot};

        let tmp = tempfile::tempdir().unwrap();
        let vault = Vault::open(tmp.path().join("vault")).unwrap();

        // 7 games with matching saves in cached index + 3 games with nothing found
        let nx_index = "\
[The Legend of Zelda: Breath of the Wild 100%](https://github.com/Viren070/NX_Saves/raw/main/botw.zip)\n\
[Super Mario Odyssey 100%](https://github.com/Viren070/NX_Saves/raw/main/smo.zip)\n\
[Hollow Knight 112%](https://github.com/Viren070/NX_Saves/raw/main/hk.zip)\n\
[Metroid Dread Hard Mode](https://github.com/Viren070/NX_Saves/raw/main/dread.zip)\n\
[Mario Kart 8 Deluxe All Unlocked](https://github.com/Viren070/NX_Saves/raw/main/mk8.zip)\n\
[Pokemon Legends Arceus Complete](https://github.com/Viren070/NX_Saves/raw/main/pla.zip)\n\
[Xenoblade Chronicles 3 NG+](https://github.com/Viren070/NX_Saves/raw/main/xc3.zip)\n";

        let ten_games = [
            (
                "zelda-botw",
                "The Legend of Zelda: Breath of the Wild",
                true,
            ),
            ("mario-odyssey", "Super Mario Odyssey", true),
            ("hollow-knight", "Hollow Knight", true),
            ("metroid-dread", "Metroid Dread", true),
            ("mario-kart-8", "Mario Kart 8 Deluxe", true),
            ("legends-arceus", "Pokemon Legends Arceus", true),
            ("xenoblade-3", "Xenoblade Chronicles 3", true),
            ("unlisted-indie-1", "Unlisted Indie Gem Alpha", false),
            ("unlisted-indie-2", "Unlisted Indie Gem Beta", false),
            ("unlisted-indie-3", "Unlisted Indie Gem Gamma", false),
        ];

        for (gid, title, expect_found) in ten_games {
            let mut found = parse_nx_saves_index(nx_index, title, None);
            for it in &mut found {
                enrich_community_item(it, "switch");
            }
            if !expect_found {
                assert!(found.is_empty(), "{title} should report nothing found");
                continue;
            }
            assert!(!found.is_empty(), "{title} should find a save pack");

            // Create original player save + community save folder, install with safety snapshot, and undo
            let save_dir = tmp.path().join(format!("save_{gid}"));
            std::fs::create_dir_all(&save_dir).unwrap();
            std::fs::write(save_dir.join("slot1.bin"), b"original-player-progress").unwrap();

            let comm_dir = tmp.path().join(format!("comm_{gid}"));
            std::fs::create_dir_all(&comm_dir).unwrap();
            std::fs::write(comm_dir.join("slot1.bin"), b"community-100pct-progress").unwrap();

            let game = DiscoveredSave {
                game_id: gid.to_string(),
                game_name: title.to_string(),
                source_app: "Ryujinx".to_string(),
                source_kind: "switch".to_string(),
                external_id: None,
                path: save_dir.clone(),
                exists: true,
                file_count: 1,
                total_bytes: 24,
                last_modified_unix: None,
                playtime: None,
                cover_url: None,
                cover_local_path: None,
                note: None,
            };
            let report = apply_save_install(&comm_dir, &game, Some(&vault), true).unwrap();
            assert!(report.files_installed >= 1);
            let safety_id = report
                .safety_snapshot_id
                .expect("safety snapshot must be created before install");
            assert_eq!(
                std::fs::read(save_dir.join("slot1.bin")).unwrap(),
                b"community-100pct-progress"
            );

            // 1-button undo back to original player save
            restore_snapshot(&vault, gid, &safety_id, Some(&save_dir), false).unwrap();
            assert_eq!(
                std::fs::read(save_dir.join("slot1.bin")).unwrap(),
                b"original-player-progress"
            );
        }
    }
}
