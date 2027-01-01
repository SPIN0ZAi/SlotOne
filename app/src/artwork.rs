use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use slotone_core::path_safety::slugify_id;

const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024;
const MISS_TTL_SECS: u64 = 14 * 24 * 3600;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub steamgriddb_api_key: Option<String>,
    #[serde(default)]
    pub nexus_api_key: Option<String>,
    #[serde(default)]
    pub ignored_game_ids: Vec<String>,
    #[serde(default)]
    pub game_install_dirs: Vec<String>,
    #[serde(default)]
    pub custom_game_exes: HashMap<String, String>,
    #[serde(default)]
    pub sidebar_collapsed: bool,
    #[serde(default)]
    pub auto_backup_enabled: bool,
    #[serde(default)]
    pub minimize_to_tray: bool,
    #[serde(default)]
    pub drive_client_id: Option<String>,
    #[serde(default)]
    pub drive_account_email: Option<String>,
    #[serde(default)]
    pub drive_paused: bool,
    #[serde(default)]
    pub drive_last_sync_unix: Option<u64>,
    #[serde(default)]
    pub drive_used_bytes: Option<u64>,
    #[serde(default)]
    pub drive_limit_bytes: Option<u64>,
    #[serde(default)]
    pub drive_encrypt_enabled: bool,
}

impl AppSettings {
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
        fs::write(path, body).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CachedArtEntry {
    pub poster_file: Option<String>,
    pub hero_file: Option<String>,
    pub resolved_title: Option<String>,
    pub source: Option<String>,
    pub checked_unix: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArtworkIndex {
    pub entries: HashMap<String, CachedArtEntry>,
}

#[derive(Debug, Clone)]
pub struct ArtworkRequest {
    pub game_id: String,
    pub game_name: String,
    pub source_kind: String,
    pub external_id: Option<String>,
    pub local_cover_path: Option<PathBuf>,
}

#[derive(Clone)]
pub struct ArtworkCache {
    covers_dir: PathBuf,
    index_path: PathBuf,
    index: Arc<Mutex<ArtworkIndex>>,
    local_map: Arc<Mutex<HashMap<String, PathBuf>>>,
    agent: ureq::Agent,
}

pub fn art_protocol_url(kind: &str, game_id: &str, version: u64) -> String {
    let safe = slugify_id(game_id);
    if cfg!(windows) {
        format!("http://slotoneart.localhost/{kind}/{safe}?v={version}")
    } else {
        format!("slotoneart://localhost/{kind}/{safe}?v={version}")
    }
}

impl ArtworkCache {
    pub fn open(data_root: &Path) -> Self {
        let covers_dir = data_root.join("covers");
        let _ = fs::create_dir_all(&covers_dir);
        let index_path = covers_dir.join("index.json");
        let index = fs::read_to_string(&index_path)
            .ok()
            .and_then(|s| serde_json::from_str::<ArtworkIndex>(&s).ok())
            .unwrap_or_default();

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(4))
            .timeout_read(Duration::from_secs(7))
            .user_agent("SlotOne/0.4 (+https://github.com/SPIN0ZAi/SlotOne)")
            .build();

        Self {
            covers_dir,
            index_path,
            index: Arc::new(Mutex::new(index)),
            local_map: Arc::new(Mutex::new(HashMap::new())),
            agent,
        }
    }

    pub fn register_local_cover(&self, game_id: &str, path: &Path) {
        if path.is_file()
            && let Ok(mut map) = self.local_map.lock()
        {
            map.insert(slugify_id(game_id), path.to_path_buf());
        }
    }

    /// Resolve a custom protocol request `(kind, safe_game_id)` into raw bytes + MIME type.
    pub fn serve_bytes(&self, kind: &str, safe_id: &str) -> Option<(Vec<u8>, &'static str)> {
        let mut candidate: Option<PathBuf> = None;
        if let Ok(guard) = self.index.lock() {
            for (gid, entry) in &guard.entries {
                if slugify_id(gid) == safe_id {
                    let fname = if kind == "hero" {
                        entry.hero_file.as_deref()
                    } else {
                        entry.poster_file.as_deref()
                    };
                    if let Some(f) = fname {
                        let p = self.covers_dir.join(f);
                        if p.is_file() {
                            candidate = Some(p);
                            break;
                        }
                    }
                }
            }
        }
        if candidate.is_none()
            && kind != "hero"
            && let Ok(map) = self.local_map.lock()
            && let Some(p) = map.get(safe_id)
            && p.is_file()
        {
            candidate = Some(p.clone());
        }

        let path = candidate?;
        let md = fs::metadata(&path).ok()?;
        if md.len() > MAX_IMAGE_BYTES {
            return None;
        }
        let mime = match path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "ico" => "image/x-icon",
            "webp" => "image/webp",
            _ => return None,
        };
        let bytes = fs::read(&path).ok()?;
        Some((bytes, mime))
    }

    pub fn cached_info(
        &self,
        game_id: &str,
        has_local_cover: bool,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let (poster_ok, hero_ok, title, ver) = if let Ok(guard) = self.index.lock() {
            if let Some(entry) = guard.entries.get(game_id) {
                let p_ok = entry
                    .poster_file
                    .as_deref()
                    .is_some_and(|f| self.covers_dir.join(f).is_file());
                let h_ok = entry
                    .hero_file
                    .as_deref()
                    .is_some_and(|f| self.covers_dir.join(f).is_file());
                (p_ok, h_ok, entry.resolved_title.clone(), entry.checked_unix)
            } else {
                (false, false, None, 1)
            }
        } else {
            (false, false, None, 1)
        };

        let poster_url = if poster_ok || has_local_cover {
            Some(art_protocol_url("poster", game_id, ver))
        } else {
            None
        };
        let hero_url = if hero_ok {
            Some(art_protocol_url("hero", game_id, ver))
        } else {
            None
        };
        (poster_url, hero_url, title)
    }

    pub fn needs_fetch(&self, req: &ArtworkRequest, force: bool) -> bool {
        if force {
            return true;
        }
        let now = now_unix();
        let needs_title_resolve = req.game_name.starts_with("Game App ")
            && req
                .external_id
                .as_deref()
                .is_some_and(|id| id.chars().all(|c| c.is_ascii_digit()));
        let Ok(guard) = self.index.lock() else {
            return true;
        };
        match guard.entries.get(&req.game_id) {
            None => true,
            Some(entry) => {
                if needs_title_resolve && entry.resolved_title.is_none() {
                    return true;
                }
                let poster_ok = req.local_cover_path.as_ref().is_some_and(|p| p.is_file())
                    || entry
                        .poster_file
                        .as_deref()
                        .is_some_and(|f| self.covers_dir.join(f).is_file());
                let hero_ok = entry
                    .hero_file
                    .as_deref()
                    .is_some_and(|f| self.covers_dir.join(f).is_file());
                if poster_ok && hero_ok {
                    false
                } else {
                    now.saturating_sub(entry.checked_unix) >= MISS_TTL_SECS
                }
            }
        }
    }

    pub fn clear(&self) -> Result<(), String> {
        if let Ok(mut guard) = self.index.lock() {
            guard.entries.clear();
        }
        if self.covers_dir.is_dir() {
            for entry in fs::read_dir(&self.covers_dir)
                .map_err(|e| e.to_string())?
                .flatten()
            {
                let p = entry.path();
                if p.is_file() {
                    let _ = fs::remove_file(p);
                }
            }
        }
        Ok(())
    }

    pub fn save_index(&self) {
        if let Ok(guard) = self.index.lock()
            && let Ok(raw) = serde_json::to_string_pretty(&*guard)
        {
            let _ = slotone_core::path_safety::atomic_write_bytes(
                &self.index_path,
                "json.tmp",
                raw.as_bytes(),
            );
        }
    }

    /// Resolve title (if numeric AppID), poster, and hero art.
    /// Returns `(poster_url, hero_url, resolved_title)`.
    pub fn fetch_for_game(
        &self,
        req: &ArtworkRequest,
        sgdb_key: Option<&str>,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let mut poster_file: Option<String> = None;
        let mut hero_file: Option<String> = None;
        let mut resolved_title: Option<String> = None;
        let mut source: Option<String> = None;
        let key_clean = sgdb_key.map(str::trim).filter(|k| !k.is_empty());

        if let Ok(guard) = self.index.lock()
            && let Some(prev) = guard.entries.get(&req.game_id)
        {
            if let Some(ref f) = prev.poster_file
                && self.covers_dir.join(f).is_file()
            {
                poster_file = Some(f.clone());
            }
            if let Some(ref f) = prev.hero_file
                && self.covers_dir.join(f).is_file()
            {
                hero_file = Some(f.clone());
            }
            resolved_title = prev.resolved_title.clone();
            source = prev.source.clone();
        }

        let safe_id = slugify_id(&req.game_id);
        let has_valid_local = req.local_cover_path.as_ref().is_some_and(|p| p.is_file());

        // 0. Resolve numeric AppID titles via Steam Store appdetails API
        if req.game_name.starts_with("Game App ")
            && resolved_title.is_none()
            && let Some(ref app_id) = req.external_id
            && app_id.chars().all(|c| c.is_ascii_digit())
            && let Some(name) = self.lookup_steam_appid_title(app_id)
        {
            resolved_title = Some(name);
        }

        let effective_name = resolved_title.as_deref().unwrap_or(&req.game_name);
        let search_title = clean_search_title(effective_name);

        // 1. Direct Steam AppID (for Steam games & numeric AppID save folders)
        if let Some(ref app_id) = req.external_id
            && app_id.chars().all(|c| c.is_ascii_digit())
            && (poster_file.is_none() || hero_file.is_none())
        {
            if poster_file.is_none() && !has_valid_local {
                for url in steam_poster_candidates(app_id) {
                    if let Some(fname) = self.download_to_cache(&url, &safe_id, "poster") {
                        poster_file = Some(fname);
                        source = Some("steam".into());
                        break;
                    }
                }
            }
            if hero_file.is_none() {
                for url in steam_hero_candidates(app_id) {
                    if let Some(fname) = self.download_to_cache(&url, &safe_id, "hero") {
                        hero_file = Some(fname);
                        if source.is_none() {
                            source = Some("steam".into());
                        }
                        break;
                    }
                }
            }
        }

        // 1b. Well-known direct Steam AppIDs for titles whose folder names differ from store names
        let fallback_appid = known_title_steam_appid(effective_name);
        if let Some(app_id) = fallback_appid
            && (poster_file.is_none() || hero_file.is_none())
        {
            if poster_file.is_none() && !has_valid_local {
                for url in steam_poster_candidates(app_id) {
                    if let Some(fname) = self.download_to_cache(&url, &safe_id, "poster") {
                        poster_file = Some(fname);
                        source = Some("steam-known".into());
                        break;
                    }
                }
            }
            if hero_file.is_none() {
                for url in steam_hero_candidates(app_id) {
                    if let Some(fname) = self.download_to_cache(&url, &safe_id, "hero") {
                        hero_file = Some(fname);
                        if source.is_none() {
                            source = Some("steam-known".into());
                        }
                        break;
                    }
                }
            }
        }

        // 2. PS2 xlenore/ps2-covers direct serial lookup
        if req.source_kind == "ps2"
            && poster_file.is_none()
            && !has_valid_local
            && let Some(ref serial) = req.external_id
        {
            let url = format!(
                "https://raw.githubusercontent.com/xlenore/ps2-covers/main/covers/default/{serial}.jpg"
            );
            if let Some(fname) = self.download_to_cache(&url, &safe_id, "poster") {
                poster_file = Some(fname);
                source = Some("ps2-covers".into());
            }
        }

        // 3. Optional SteamGridDB API v2 with strict similarity guard (prevents wrong games!)
        if let Some(api_key) = key_clean
            && ((poster_file.is_none() && !has_valid_local) || hero_file.is_none())
            && let Some(title) = search_title.as_deref()
            && let Some((p_url, h_url)) = self.lookup_steamgriddb(title, api_key)
        {
            if poster_file.is_none()
                && !has_valid_local
                && let Some(url) = p_url
                && let Some(fname) = self.download_to_cache(&url, &safe_id, "poster")
            {
                poster_file = Some(fname);
                source = Some("steamgriddb".into());
            }
            if hero_file.is_none()
                && let Some(url) = h_url
                && let Some(fname) = self.download_to_cache(&url, &safe_id, "hero")
            {
                hero_file = Some(fname);
                if source.is_none() {
                    source = Some("steamgriddb".into());
                }
            }
        }

        // 4. Keyless Steam Store Search fallback (strict token matching!)
        if ((poster_file.is_none() && !has_valid_local) || hero_file.is_none())
            && !is_non_game_container(effective_name)
            && let Some(title) = search_title.as_deref()
            && let Some((app_id, tiny_img)) = self.search_steam_appid(title)
        {
            if poster_file.is_none() && !has_valid_local {
                let mut urls = steam_poster_candidates(&app_id);
                if let Some(t) = tiny_img {
                    urls.push(t);
                }
                for url in urls {
                    if let Some(fname) = self.download_to_cache(&url, &safe_id, "poster") {
                        poster_file = Some(fname);
                        source = Some("steam-search".into());
                        break;
                    }
                }
            }
            if hero_file.is_none() {
                for url in steam_hero_candidates(&app_id) {
                    if let Some(fname) = self.download_to_cache(&url, &safe_id, "hero") {
                        hero_file = Some(fname);
                        if source.is_none() {
                            source = Some("steam-search".into());
                        }
                        break;
                    }
                }
            }
        }

        let ver = now_unix();
        if let Ok(mut guard) = self.index.lock() {
            guard.entries.insert(
                req.game_id.clone(),
                CachedArtEntry {
                    poster_file: poster_file.clone(),
                    hero_file: hero_file.clone(),
                    resolved_title: resolved_title.clone(),
                    source,
                    checked_unix: ver,
                },
            );
        }

        let poster_url = if poster_file.is_some() || has_valid_local {
            Some(art_protocol_url("poster", &req.game_id, ver))
        } else {
            None
        };
        let hero_url = hero_file
            .is_some()
            .then(|| art_protocol_url("hero", &req.game_id, ver));
        (poster_url, hero_url, resolved_title)
    }

    fn lookup_steam_appid_title(&self, app_id: &str) -> Option<String> {
        let url =
            format!("https://store.steampowered.com/api/appdetails?appids={app_id}&filters=basic");
        let resp = self.agent.get(&url).call().ok()?;
        let val: serde_json::Value = resp.into_json().ok()?;
        let entry = val.get(app_id)?;
        if entry.get("success").and_then(|v| v.as_bool()) != Some(true) {
            return None;
        }
        entry
            .get("data")?
            .get("name")?
            .as_str()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn download_to_cache(&self, url: &str, safe_id: &str, kind: &str) -> Option<String> {
        let resp = self.agent.get(url).call().ok()?;
        if resp.status() != 200 {
            return None;
        }
        let ct = resp
            .header("content-type")
            .unwrap_or("")
            .to_ascii_lowercase();
        if !ct.starts_with("image/") {
            return None;
        }
        let ext = if ct.contains("png") || url.to_ascii_lowercase().ends_with(".png") {
            "png"
        } else if ct.contains("webp") || url.to_ascii_lowercase().ends_with(".webp") {
            "webp"
        } else {
            "jpg"
        };
        let mut buf = Vec::new();
        resp.into_reader()
            .take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut buf)
            .ok()?;
        if buf.len() < 1024 || buf.len() as u64 > MAX_IMAGE_BYTES {
            return None;
        }
        let filename = format!("{safe_id}.{kind}.{ext}");
        let dest = self.covers_dir.join(&filename);
        slotone_core::path_safety::atomic_write_bytes(&dest, "tmp", &buf).ok()?;
        Some(filename)
    }

    fn search_steam_appid(&self, title: &str) -> Option<(String, Option<String>)> {
        let encoded = urlencode(title);
        let url = format!(
            "https://store.steampowered.com/api/storesearch/?term={encoded}&l=english&cc=US"
        );
        let resp = self.agent.get(&url).call().ok()?;
        let val: serde_json::Value = resp.into_json().ok()?;
        let items = val.get("items")?.as_array()?;

        let target_tokens = title_tokens(title);
        if target_tokens.is_empty() {
            return None;
        }

        let mut best: Option<(f64, String, Option<String>)> = None;
        for item in items.iter().take(6) {
            let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(id_num) = item.get("id").and_then(|v| v.as_u64()) else {
                continue;
            };
            let score = similarity_score(&target_tokens, &title_tokens(name));
            if score >= 0.62 {
                let tiny = item
                    .get("tiny_image")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                if best.as_ref().is_none_or(|(prev, _, _)| score > *prev) {
                    best = Some((score, id_num.to_string(), tiny));
                }
            }
        }
        best.map(|(_, id, tiny)| (id, tiny))
    }

    fn lookup_steamgriddb(
        &self,
        title: &str,
        api_key: &str,
    ) -> Option<(Option<String>, Option<String>)> {
        let auth = format!("Bearer {api_key}");
        let encoded = urlencode(title);
        let search_url =
            format!("https://www.steamgriddb.com/api/v2/search/autocomplete/{encoded}");
        let search_val: serde_json::Value = self
            .agent
            .get(&search_url)
            .set("Authorization", &auth)
            .call()
            .ok()?
            .into_json()
            .ok()?;

        let target_tokens = title_tokens(title);
        if target_tokens.is_empty() {
            return None;
        }
        let arr = search_val.get("data")?.as_array()?;
        let mut best: Option<(f64, u64)> = None;
        for item in arr.iter().take(8) {
            let Some(id) = item.get("id").and_then(|v| v.as_u64()) else {
                continue;
            };
            let Some(nm) = item.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let score = similarity_score(&target_tokens, &title_tokens(nm));
            if score >= 0.58 && best.as_ref().is_none_or(|(prev, _)| score > *prev) {
                best = Some((score, id));
            }
        }
        let (_, gid) = best?;

        let grid_url =
            format!("https://www.steamgriddb.com/api/v2/grids/game/{gid}?dimensions=600x900");
        let poster = self
            .agent
            .get(&grid_url)
            .set("Authorization", &auth)
            .call()
            .ok()
            .and_then(|r| r.into_json::<serde_json::Value>().ok())
            .and_then(|v| {
                v.get("data")?
                    .as_array()?
                    .first()?
                    .get("url")?
                    .as_str()
                    .map(|s| s.to_string())
            });

        let hero_url = format!("https://www.steamgriddb.com/api/v2/heroes/game/{gid}");
        let hero = self
            .agent
            .get(&hero_url)
            .set("Authorization", &auth)
            .call()
            .ok()
            .and_then(|r| r.into_json::<serde_json::Value>().ok())
            .and_then(|v| {
                v.get("data")?
                    .as_array()?
                    .first()?
                    .get("url")?
                    .as_str()
                    .map(|s| s.to_string())
            });

        if poster.is_some() || hero.is_some() {
            Some((poster, hero))
        } else {
            None
        }
    }
}

fn known_title_steam_appid(title: &str) -> Option<&'static str> {
    match title.trim().to_ascii_lowercase().as_str() {
        "grand theft auto iii – the definitive edition" | "gta iii definitive edition" => {
            Some("1546970")
        }
        "grand theft auto: vice city – the definitive edition"
        | "gta vice city definitive edition" => Some("1546990"),
        "grand theft auto: san andreas – the definitive edition"
        | "gta san andreas definitive edition" => Some("1547000"),
        "grand theft auto iv" | "gta iv" => Some("12210"),
        "grand theft auto v" | "gta v" => Some("271590"),
        "grand theft auto v enhanced" | "gtav enhanced" => Some("3240220"),
        "resident evil 4" => Some("2050650"),
        "asterigos: curse of the stars" | "asterigos" => Some("1731070"),
        _ => None,
    }
}

fn steam_poster_candidates(app_id: &str) -> Vec<String> {
    vec![
        format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{app_id}/library_600x900.jpg"),
        format!(
            "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{app_id}/library_600x900.jpg"
        ),
        format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{app_id}/header.jpg"),
    ]
}

fn steam_hero_candidates(app_id: &str) -> Vec<String> {
    vec![
        format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{app_id}/library_hero.jpg"),
        format!(
            "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{app_id}/library_hero.jpg"
        ),
        format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{app_id}/header.jpg"),
    ]
}

fn is_non_game_container(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low.starts_with("ps2 memory card")
        || low.starts_with("ps2 state (")
        || low.starts_with("game app ")
        || low.contains("icon pack")
        || low.contains("trainer")
        || low == "player"
        || low == "epic"
}

pub fn clean_search_title(raw: &str) -> Option<String> {
    if is_non_game_container(raw) {
        return None;
    }
    let mut s = raw.to_string();
    while let Some(start) = s.find('(') {
        if let Some(end) = s[start..].find(')') {
            s.replace_range(start..=start + end, " ");
        } else {
            break;
        }
    }
    for noise in [
        "DIRECTOR'S CUT",
        "Director's Cut",
        "Complete Edition",
        "Definitive Edition",
        "Remastered",
        "Remaster",
        "Resynced",
        "DEMO",
        "User Files",
        "(TM)",
        "™",
        "®",
    ] {
        s = s.replace(noise, " ");
    }
    let cleaned = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.len() < 2 {
        None
    } else {
        Some(cleaned)
    }
}

fn title_tokens(s: &str) -> HashSet<String> {
    let stop: HashSet<&str> = ["the", "of", "and", "a", "an", "edition", "remastered"]
        .into_iter()
        .collect();
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty() && !stop.contains(t))
        .map(|t| t.to_string())
        .collect()
}

fn similarity_score(target: &HashSet<String>, cand: &HashSet<String>) -> f64 {
    if target.is_empty() || cand.is_empty() {
        return 0.0;
    }
    let inter = target.intersection(cand).count() as f64;
    let recall = inter / target.len() as f64;
    let precision = inter / cand.len() as f64;
    if recall == 0.0 {
        return 0.0;
    }
    (2.0 * recall * precision) / (recall + precision)
}

fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(hex_digit(b >> 4));
                out.push(hex_digit(b & 0x0F));
            }
        }
    }
    out
}

fn hex_digit(v: u8) -> char {
    const H: &[u8; 16] = b"0123456789ABCDEF";
    H[v as usize] as char
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
