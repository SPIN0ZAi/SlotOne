#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use crate::error::{Result, SlotOneError};

/// Normalize any Windows/Unix relative path separator to POSIX `/` and reject
/// traversal components, drive prefixes, absolute roots, or null bytes.
///
/// Directly addresses Ludusavi #250 (non-native separator `No such file` bugs).
pub fn normalize_rel_path(raw: &str) -> Result<String> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(SlotOneError::UnsafePath(raw.to_string()));
    }

    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return Err(SlotOneError::UnsafePath(raw.to_string()));
    }
    // Reject Windows drive prefixes like `C:...`
    let bytes = replaced.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(SlotOneError::UnsafePath(raw.to_string()));
    }

    let mut clean: Vec<&str> = Vec::new();
    for seg in replaced.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(SlotOneError::UnsafePath(raw.to_string()));
        }
        clean.push(seg);
    }

    if clean.is_empty() {
        return Err(SlotOneError::UnsafePath(raw.to_string()));
    }
    Ok(clean.join("/"))
}

/// Join a validated relative POSIX path onto a destination root safely.
pub fn safe_join(root: &Path, rel_posix: &str) -> Result<PathBuf> {
    let normalized = normalize_rel_path(rel_posix)?;
    let mut out = root.to_path_buf();
    for seg in normalized.split('/') {
        out.push(seg);
    }
    // Double-check against std::path traversal components
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(_) => {}
            _ => return Err(SlotOneError::UnsafePath(rel_posix.to_string())),
        }
    }
    Ok(out)
}

/// Expand manifest template variables (e.g. `<winDocuments>`, `<home>`, `<storeUserId>`).
///
/// Directly addresses Ludusavi #236: refuses to silently collapse an unresolved or empty
/// trailing `<storeUserId>` token into its parent directory!
pub fn expand_template(template: &str, vars: &HashMap<String, String>) -> Result<PathBuf> {
    let mut result = String::with_capacity(template.len() + 32);
    let mut rest = template;

    while let Some(start) = rest.find('<') {
        result.push_str(&rest[..start]);
        let after_open = &rest[start + 1..];
        let Some(end) = after_open.find('>') else {
            return Err(SlotOneError::InvalidPathTemplate(template.to_string()));
        };
        let token = &after_open[..end];
        let Some(val) = vars.get(token) else {
            return Err(SlotOneError::InvalidPathTemplate(format!(
                "unknown variable <{token}> in '{template}'"
            )));
        };
        if val.trim().is_empty() {
            return Err(SlotOneError::InvalidPathTemplate(format!(
                "empty value for <{token}> in '{template}' (refusing to widen to parent dir)"
            )));
        }
        result.push_str(val.trim_end_matches(['/', '\\']));
        rest = &after_open[end + 1..];
    }
    result.push_str(rest);

    let normalized = if cfg!(windows) {
        result.replace('/', "\\")
    } else {
        result.replace('\\', "/")
    };

    if normalized.trim().is_empty() {
        return Err(SlotOneError::InvalidPathTemplate(template.to_string()));
    }
    Ok(PathBuf::from(normalized))
}

/// Validate any vault identifier (`game_id`, `snapshot_id`, `parent_snapshot_id`) against a
/// strict single-segment character set (`[A-Za-z0-9_-]`, 1..=128 chars).
/// Rejects path traversal (`..`, `.`), separators (`/`, `\`), drive colons, whitespace, and nulls.
pub fn validate_vault_id(raw: &str) -> Result<&str> {
    if raw.is_empty()
        || raw.len() > 128
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(SlotOneError::UnsafePath(raw.to_string()));
    }
    Ok(raw)
}

/// Validate a lowercase 64-character SHA-256 hex digest loaded from disk or network metadata.
pub fn validate_sha256_hex(raw: &str) -> Result<&str> {
    if raw.len() != 64 || !raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(SlotOneError::UnsafePath(raw.to_string()));
    }
    Ok(raw)
}

/// Produce a deterministic lowercase slug suitable for filesystem IDs.
pub fn slugify_id(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "game".to_string()
    } else {
        out
    }
}

/// Format a Unix timestamp in seconds as UTC ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`)
/// using Howard Hinnant's civil-from-days algorithm (zero extra dependencies).
pub fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let tod = secs % 86_400;
    let hour = tod / 3_600;
    let min = (tod % 3_600) / 60;
    let sec = tod % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

pub fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GiB", b / GB)
    } else if b >= MB {
        format!("{:.2} MiB", b / MB)
    } else if b >= KB {
        format!("{:.1} KiB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn current_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| std::env::consts::OS.to_string())
}
