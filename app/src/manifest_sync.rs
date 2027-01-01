use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use slotone_core::{CustomGamesFile, parse_ludusavi_manifest_yaml};

pub const LUDUSAVI_MANIFEST_URL: &str =
    "https://raw.githubusercontent.com/mtkennerly/ludusavi-manifest/master/data/manifest.yaml";
const MANIFEST_CACHE_FILE: &str = "ludusavi-manifest.yaml";
const MANIFEST_TTL_SECS: u64 = 24 * 60 * 60;

pub fn manifest_cache_path(data_root: &Path) -> PathBuf {
    data_root.join(MANIFEST_CACHE_FILE)
}

fn is_cache_fresh(path: &Path, ttl_secs: u64) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    let Ok(age) = SystemTime::now().duration_since(modified) else {
        return false;
    };
    age.as_secs() < ttl_secs && meta.len() > 1024
}

/// Fetches the upstream Ludusavi manifest (with redirects disabled and strict HTTPS URL)
/// when missing or older than 24h, falling back cleanly to the cached copy when offline.
pub fn refresh_ludusavi_manifest_cache(data_root: &Path, force: bool) -> Result<PathBuf, String> {
    let cache_path = manifest_cache_path(data_root);
    if !force && is_cache_fresh(&cache_path, MANIFEST_TTL_SECS) {
        return Ok(cache_path);
    }

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .redirects(0)
        .build();
    let resp = agent
        .get(LUDUSAVI_MANIFEST_URL)
        .set(
            "User-Agent",
            "SlotOne/0.1 (+https://github.com/SPIN0ZAi/SlotOne)",
        )
        .call()
        .map_err(|e| format!("Failed to fetch Ludusavi manifest: {e}"))?;
    if resp.status() != 200 {
        return Err(format!("Manifest server returned HTTP {}", resp.status()));
    }
    let body = resp
        .into_string()
        .map_err(|e| format!("Failed to read Ludusavi manifest body: {e}"))?;
    if body.len() < 1024 {
        return Err("Downloaded Ludusavi manifest was unexpectedly small".into());
    }

    if let Some(parent) = cache_path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = cache_path.with_extension(format!("yaml.tmp.{stamp}"));
    fs::write(&tmp, body.as_bytes()).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &cache_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })?;
    Ok(cache_path)
}

/// Parses the cached Ludusavi manifest for the current OS (if present on disk).
pub fn load_cached_ludusavi_games(data_root: &Path) -> CustomGamesFile {
    let cache_path = manifest_cache_path(data_root);
    let Ok(raw) = fs::read_to_string(&cache_path) else {
        return CustomGamesFile::default();
    };
    let os_tag = if cfg!(windows) {
        Some("windows")
    } else if cfg!(target_os = "macos") {
        Some("macos")
    } else {
        Some("linux")
    };
    CustomGamesFile {
        version: 1,
        games: parse_ludusavi_manifest_yaml(&raw, os_tag, None),
        path_fingerprints: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_cached_ludusavi_manifest_for_current_os() {
        let tmp = tempfile::tempdir().unwrap();
        let yaml = r#"
"Hollow Knight":
  files:
    "<winLocalLow>/Team Cherry/Hollow Knight":
      when:
        - os: windows
    "<xdgData>/unity3d/Team Cherry/Hollow Knight":
      when:
        - os: linux
"#;
        fs::write(manifest_cache_path(tmp.path()), yaml).unwrap();
        let loaded = load_cached_ludusavi_games(tmp.path());
        assert_eq!(loaded.games.len(), 1);
        assert_eq!(loaded.games[0].name, "Hollow Knight");
    }
}
