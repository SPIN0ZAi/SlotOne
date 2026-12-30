use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::community::{download_allowlisted_file, is_allowed_download_url};

const USER_AGENT: &str = "SlotOne/0.1 (+https://github.com/SPIN0ZAi/SlotOne)";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NxmLink {
    pub game_domain: String,
    pub mod_id: u64,
    pub file_id: u64,
    pub key: Option<String>,
    pub expires: Option<String>,
    pub user_id: Option<String>,
    pub raw: String,
}

impl NxmLink {
    /// Strictly parse a Nexus Mods `nxm://` URI such as:
    /// `nxm://cyberpunk2077/mods/1234/files/5678?key=abc&expires=1700000000&user_id=99`
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let rest = trimmed
            .strip_prefix("nxm://")
            .ok_or_else(|| "URL must start with nxm://".to_string())?;
        let (path_part, query_part) = match rest.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (rest, None),
        };
        let segs: Vec<&str> = path_part.split('/').filter(|s| !s.is_empty()).collect();
        if segs.len() < 5 || segs[1] != "mods" || segs[3] != "files" {
            return Err("Invalid nxm:// path (expected nxm://<game>/mods/<id>/files/<id>).".into());
        }
        let game_domain = segs[0].to_ascii_lowercase();
        if game_domain.is_empty()
            || !game_domain
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err("Invalid game domain in nxm:// link.".into());
        }
        let mod_id: u64 = segs[2]
            .parse()
            .map_err(|_| "Invalid mod ID in nxm:// link.".to_string())?;
        let file_id: u64 = segs[4]
            .parse()
            .map_err(|_| "Invalid file ID in nxm:// link.".to_string())?;

        let mut key = None;
        let mut expires = None;
        let mut user_id = None;
        if let Some(q) = query_part {
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    let clean_v: String = v
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                        .collect();
                    match k {
                        "key" if !clean_v.is_empty() => key = Some(clean_v),
                        "expires" if !clean_v.is_empty() => expires = Some(clean_v),
                        "user_id" if !clean_v.is_empty() => user_id = Some(clean_v),
                        _ => {}
                    }
                }
            }
        }

        Ok(Self {
            game_domain,
            mod_id,
            file_id,
            key,
            expires,
            user_id,
            raw: trimmed.to_string(),
        })
    }
}

/// Exchange an `nxm://` link for a CDN URL via the official Nexus Mods API v1 and download safely.
/// Works for both Free accounts (using `key`/`expires` from the browser link) and Premium accounts.
pub fn resolve_and_download_nxm(
    link: &NxmLink,
    api_key: &str,
    dest_dir: &Path,
) -> Result<PathBuf, String> {
    let trimmed_key = api_key.trim();
    if trimmed_key.is_empty() {
        return Err(
            "Nexus Mods API key not set yet. Paste your personal key in Settings (or drop the downloaded file manually)."
                .into(),
        );
    }

    let mut api_url = format!(
        "https://api.nexusmods.com/v1/games/{}/mods/{}/files/{}/download_link.json",
        link.game_domain, link.mod_id, link.file_id
    );
    let mut query = Vec::new();
    if let Some(ref k) = link.key {
        query.push(format!("key={k}"));
    }
    if let Some(ref e) = link.expires {
        query.push(format!("expires={e}"));
    }
    if !query.is_empty() {
        api_url.push('?');
        api_url.push_str(&query.join("&"));
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(10))
        .user_agent(USER_AGENT)
        .build();
    let resp = agent
        .get(&api_url)
        .set("apikey", trimmed_key)
        .call()
        .map_err(|e| {
            format!(
                "Nexus Mods API error ({e}). Free accounts require clicking 'Mod Manager Download' on the website to generate a fresh nxm:// token."
            )
        })?;
    let val: Value = resp.into_json().map_err(|e| e.to_string())?;
    let cdn_url = val
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|obj| obj.get("URI"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Nexus Mods API returned no download URI.".to_string())?;
    if !is_allowed_download_url(cdn_url) {
        return Err(format!("Blocked unexpected download URL: {cdn_url}"));
    }
    let guessed_name = cdn_url
        .split('?')
        .next()
        .unwrap_or(cdn_url)
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("nexus-save.zip");

    download_allowlisted_file(cdn_url, dest_dir, guessed_name, &[])
}

#[cfg(windows)]
pub fn is_nxm_handler_registered() -> bool {
    std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Classes\nxm\shell\open\command"])
        .output()
        .map(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .to_ascii_lowercase()
                    .contains("slotone")
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn is_nxm_handler_registered() -> bool {
    false
}

/// Register SlotOne as the current-user `nxm://` protocol handler (no admin privileges needed).
#[cfg(windows)]
pub fn register_nxm_handler(exe_path: &Path) -> Result<(), String> {
    let exe_str = exe_path.display().to_string();
    let cmd_val = format!("\"{exe_str}\" nxm \"%1\"");
    let cmds: &[&[&str]] = &[
        &[
            "add",
            r"HKCU\Software\Classes\nxm",
            "/ve",
            "/d",
            "URL:Nexus Mod Protocol (SlotOne)",
            "/f",
        ],
        &[
            "add",
            r"HKCU\Software\Classes\nxm",
            "/v",
            "URL Protocol",
            "/d",
            "",
            "/f",
        ],
        &[
            "add",
            r"HKCU\Software\Classes\nxm\shell\open\command",
            "/ve",
            "/d",
            &cmd_val,
            "/f",
        ],
    ];
    for args in cmds {
        let out = std::process::Command::new("reg")
            .args(*args)
            .output()
            .map_err(|e| format!("Failed to invoke reg.exe: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "Registry update failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn register_nxm_handler(_exe_path: &Path) -> Result<(), String> {
    Err("Automatic nxm:// registration is currently supported on Windows only (you can still pass `slotone nxm \"<link>\"` manually).".into())
}

#[cfg(windows)]
pub fn unregister_nxm_handler() -> Result<(), String> {
    let out = std::process::Command::new("reg")
        .args(["delete", r"HKCU\Software\Classes\nxm", "/f"])
        .output()
        .map_err(|e| format!("Failed to invoke reg.exe: {e}"))?;
    if out.status.success()
        || String::from_utf8_lossy(&out.stderr)
            .to_ascii_lowercase()
            .contains("unable to find")
    {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(not(windows))]
pub fn unregister_nxm_handler() -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_and_rejects_invalid_nxm_links() {
        let ok = NxmLink::parse(
            "nxm://cyberpunk2077/mods/1234/files/5678?key=AbC_123&expires=1799999999&user_id=42",
        )
        .unwrap();
        assert_eq!(ok.game_domain, "cyberpunk2077");
        assert_eq!(ok.mod_id, 1234);
        assert_eq!(ok.file_id, 5678);
        assert_eq!(ok.key.as_deref(), Some("AbC_123"));
        assert_eq!(ok.expires.as_deref(), Some("1799999999"));

        assert!(NxmLink::parse("https://nexusmods.com/cyberpunk2077").is_err());
        assert!(NxmLink::parse("nxm://../evil/mods/1/files/2").is_err());
        assert!(NxmLink::parse("nxm://skyrim/mods/abc/files/2").is_err());
    }
}
