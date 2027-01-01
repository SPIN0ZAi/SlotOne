#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Result, io_err};
use crate::path_safety::{expand_template, slugify_id};

/// Neutral, clean-room custom game definition (importable/exportable as JSON).
/// Addresses Ludusavi #217 (import/export custom games) & #716 (per-game notes).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameDefinition {
    pub id: String,
    pub name: String,
    /// Platform/source tag: e.g. "steam", "epic", "gog", "ea", "ubisoft",
    /// "ps1", "ps2", "ps3", "ps4", "switch", "psp", "gc-wii", "xbox360",
    /// "retroarch", "custom", "manifest".
    pub source_kind: String,
    /// Optional storefront ID (Steam AppID, Title ID, serial, etc.).
    #[serde(default)]
    pub external_id: Option<String>,
    /// Candidate save directories or template paths.
    pub paths: Vec<String>,
    /// Optional Windows registry key paths (e.g. `HKEY_CURRENT_USER/Software/...`).
    #[serde(default)]
    pub registry_keys: Vec<String>,
    /// Optional user notes attached to the game entry.
    #[serde(default)]
    pub note: Option<String>,
}

/// Recorded fingerprint for manifest path drift detection (Ludusavi #689).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriftWarning {
    pub game_id: String,
    pub old_paths: Vec<String>,
    pub new_paths: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CustomGamesFile {
    pub version: u32,
    pub games: Vec<GameDefinition>,
    /// Maps game_id -> last-accepted path list to flag upstream manifest changes.
    #[serde(default)]
    pub path_fingerprints: BTreeMap<String, Vec<String>>,
}

impl CustomGamesFile {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self {
                version: 1,
                games: Vec::new(),
                path_fingerprints: BTreeMap::new(),
            });
        }
        let raw = fs::read_to_string(path).map_err(|e| io_err(path, e))?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::store::atomic_write_json(path, self)
    }

    /// Detect any games whose save paths changed compared to last accepted fingerprint.
    pub fn detect_drift(&self, incoming: &[GameDefinition]) -> Vec<DriftWarning> {
        let mut warnings = Vec::new();
        for g in incoming {
            if let Some(prev) = self.path_fingerprints.get(&g.id)
                && prev != &g.paths
            {
                warnings.push(DriftWarning {
                    game_id: g.id.clone(),
                    old_paths: prev.clone(),
                    new_paths: g.paths.clone(),
                });
            }
        }
        warnings
    }
}

/// Lightweight, dependency-free parser for Ludusavi-format YAML manifests
/// (`<Game Name>:\n  files:\n    "<path>":\n      when:\n        - os: windows|linux`).
///
/// Only extracts games whose resolved path exists on disk (avoiding Ludusavi #389's
/// 47,888-entry preview stall!).
pub fn parse_ludusavi_manifest_yaml(
    yaml_text: &str,
    filter_os: Option<&str>,
    filter_store: Option<&str>,
) -> Vec<GameDefinition> {
    let mut results = Vec::new();
    let mut current_game: Option<String> = None;
    let mut in_files = false;
    let mut in_registry = false;
    let mut current_path: Option<String> = None;
    let mut current_paths: Vec<String> = Vec::new();
    let mut current_registry_keys: Vec<String> = Vec::new();
    let mut path_os_ok = true;
    let mut path_store_ok = true;
    let mut in_when = false;
    let mut path_store_tag: Option<String> = None;
    let mut accepted_store_tag: Option<String> = None;

    let flush_entry = |cur_entry: &mut Option<String>,
                       ok_os: &mut bool,
                       ok_store: &mut bool,
                       cur_store: &mut Option<String>,
                       accepted_store: &mut Option<String>,
                       is_reg: bool,
                       paths: &mut Vec<String>,
                       reg_keys: &mut Vec<String>| {
        if let Some(p) = cur_entry.take()
            && *ok_os
            && *ok_store
        {
            if is_reg {
                reg_keys.push(p);
            } else {
                paths.push(p);
            }
            if accepted_store.is_none() {
                *accepted_store = cur_store.take();
            }
        }
        cur_store.take();
        *ok_os = true;
        *ok_store = true;
    };

    let flush_game = |cur_game: &mut Option<String>,
                      cur_entry: &mut Option<String>,
                      ok_os: &mut bool,
                      ok_store: &mut bool,
                      cur_store: &mut Option<String>,
                      accepted_store: &mut Option<String>,
                      is_reg: bool,
                      paths: &mut Vec<String>,
                      reg_keys: &mut Vec<String>,
                      out: &mut Vec<GameDefinition>| {
        flush_entry(
            cur_entry,
            ok_os,
            ok_store,
            cur_store,
            accepted_store,
            is_reg,
            paths,
            reg_keys,
        );
        if let Some(name) = cur_game.take()
            && (!paths.is_empty() || !reg_keys.is_empty())
        {
            out.push(GameDefinition {
                id: format!("manifest-{}", slugify_id(&name)),
                name,
                source_kind: accepted_store
                    .take()
                    .unwrap_or_else(|| "manifest".to_string()),
                external_id: None,
                paths: std::mem::take(paths),
                registry_keys: std::mem::take(reg_keys),
                note: None,
            });
        } else {
            paths.clear();
            reg_keys.clear();
            accepted_store.take();
        }
    };

    for raw_line in yaml_text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();

        if indent == 0 && trimmed.ends_with(':') {
            flush_game(
                &mut current_game,
                &mut current_path,
                &mut path_os_ok,
                &mut path_store_ok,
                &mut path_store_tag,
                &mut accepted_store_tag,
                in_registry,
                &mut current_paths,
                &mut current_registry_keys,
                &mut results,
            );
            let name = unquote_yaml(trimmed.trim_end_matches(':'));
            current_game = Some(name);
            in_files = false;
            in_registry = false;
            in_when = false;
            continue;
        }

        if indent == 2 {
            flush_entry(
                &mut current_path,
                &mut path_os_ok,
                &mut path_store_ok,
                &mut path_store_tag,
                &mut accepted_store_tag,
                in_registry,
                &mut current_paths,
                &mut current_registry_keys,
            );
            in_files = trimmed == "files:";
            in_registry = trimmed == "registry:";
            in_when = false;
            continue;
        }

        if (in_files || in_registry) && indent == 4 && trimmed.ends_with(':') {
            flush_entry(
                &mut current_path,
                &mut path_os_ok,
                &mut path_store_ok,
                &mut path_store_tag,
                &mut accepted_store_tag,
                in_registry,
                &mut current_paths,
                &mut current_registry_keys,
            );
            let p = unquote_yaml(trimmed.trim_end_matches(':'));
            current_path = Some(p);
            in_when = false;
            continue;
        }

        if (in_files || in_registry) && indent == 6 {
            in_when = trimmed == "when:";
            continue;
        }

        if (in_files || in_registry) && in_when && indent >= 8 {
            let item = trimmed.trim_start_matches("- ").trim();
            if let Some(val) = item.strip_prefix("os:") {
                let os_name = unquote_yaml(val.trim()).to_ascii_lowercase();
                if let Some(want_os) = filter_os
                    && os_name != want_os.to_ascii_lowercase()
                {
                    path_os_ok = false;
                }
            }
            if let Some(val) = item.strip_prefix("store:") {
                let st = unquote_yaml(val.trim()).to_ascii_lowercase();
                path_store_tag = Some(st.clone());
                if let Some(want_store) = filter_store
                    && st != want_store.to_ascii_lowercase()
                {
                    path_store_ok = false;
                }
            }
        }
    }

    flush_game(
        &mut current_game,
        &mut current_path,
        &mut path_os_ok,
        &mut path_store_ok,
        &mut path_store_tag,
        &mut accepted_store_tag,
        in_registry,
        &mut current_paths,
        &mut current_registry_keys,
        &mut results,
    );

    results
}

fn unquote_yaml(s: &str) -> String {
    let t = s.trim();
    if (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
    {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// Resolve template paths in a game definition, skipping unresolved/missing roots lazily.
pub fn resolve_existing_paths(
    def: &GameDefinition,
    vars: &HashMap<String, String>,
) -> Vec<PathBuf> {
    let mut existing = Vec::new();
    for raw in &def.paths {
        let candidate = if raw.contains('<') {
            match expand_template(raw, vars) {
                Ok(p) => p,
                Err(_) => continue,
            }
        } else {
            PathBuf::from(raw)
        };
        if candidate.exists() && !existing.contains(&candidate) {
            existing.push(candidate);
        }
    }
    existing
}
