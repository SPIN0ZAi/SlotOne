#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use crate::error::{Result, SlotOneError, io_err};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Generate a collision-free sibling temp path (preserving the given suffix such as
/// `"slotone.tmp"`, `"zst.tmp"`, or `"json.tmp"`).
pub fn unique_temp_path(target: &Path, suffix: &str) -> PathBuf {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    target.with_file_name(format!(".{name}.{pid}.{seq}.{suffix}"))
}

/// Best-effort directory metadata sync after an atomic rename on POSIX filesystems.
pub fn sync_dir_best_effort(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Ok(dir) = fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Write `bytes` to a unique sibling temp file, flush + `sync_all`, rename over `dest`,
/// and best-effort sync the parent directory.
pub fn atomic_write_bytes(dest: &Path, suffix: &str, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    let tmp = unique_temp_path(dest, suffix);
    let res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.flush()?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, dest)?;
        sync_dir_best_effort(dest);
        Ok(())
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(io_err(dest, e));
    }
    Ok(())
}

/// Normalize any Windows/Unix relative path separator to POSIX `/` and reject
/// traversal components, drive prefixes, absolute roots, or null bytes.
///
/// Directly addresses Ludusavi #250 (non-native separator `No such file` bugs).
pub fn normalize_rel_path(raw: &str) -> Result<String> {
    if raw.is_empty() || raw.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(SlotOneError::UnsafePath(raw.to_string()));
    }

    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return Err(SlotOneError::UnsafePath(raw.to_string()));
    }
    // Reject Windows drive prefixes like `C:...` or colons / ADS in any segment.
    let bytes = replaced.as_bytes();
    if (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || replaced.contains(':')
    {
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
        let mut comps = Path::new(seg).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => out.push(seg),
            _ => return Err(SlotOneError::UnsafePath(rel_posix.to_string())),
        }
    }
    if !out.starts_with(root) {
        return Err(SlotOneError::UnsafePath(rel_posix.to_string()));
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

#[derive(Debug, Clone)]
pub struct WalkedFile {
    pub abs_path: PathBuf,
    pub rel_path: String,
    pub size: u64,
    pub modified_unix: Option<u64>,
}

const MAX_SAVE_WALK_DEPTH: usize = 64;

fn metadata_mtime_unix(md: &fs::Metadata) -> Option<u64> {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

/// Safely walk a game save root (file or directory), following non-cyclic symlinks and
/// Windows NTFS junctions while skipping cyclic links, dangling symlinks, and temp files.
pub fn walk_save_tree(root: &Path, skip_unreadable_dirs: bool) -> Result<Vec<WalkedFile>> {
    let mut results = Vec::new();
    let root_meta = match fs::metadata(root) {
        Ok(m) => m,
        Err(e) => {
            if skip_unreadable_dirs {
                return Ok(results);
            }
            return Err(io_err(root, e));
        }
    };

    if root_meta.is_file() {
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| SlotOneError::UnsafePath(root.display().to_string()))?;
        let rel_path = normalize_rel_path(&name)?;
        results.push(WalkedFile {
            abs_path: root.to_path_buf(),
            rel_path,
            size: root_meta.len(),
            modified_unix: metadata_mtime_unix(&root_meta),
        });
        return Ok(results);
    }

    if !root_meta.is_dir() {
        return Ok(results);
    }

    let mut ancestors = HashSet::new();
    if let Ok(canon) = fs::canonicalize(root) {
        ancestors.insert(canon);
    }
    walk_save_dir_recursive(
        root,
        root,
        0,
        &mut ancestors,
        &mut results,
        skip_unreadable_dirs,
    )?;
    results.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(results)
}

fn walk_save_dir_recursive(
    root: &Path,
    dir: &Path,
    depth: usize,
    ancestors: &mut HashSet<PathBuf>,
    results: &mut Vec<WalkedFile>,
    skip_unreadable_dirs: bool,
) -> Result<()> {
    if depth >= MAX_SAVE_WALK_DEPTH {
        eprintln!(
            "slotone: max directory depth ({MAX_SAVE_WALK_DEPTH}) reached at '{}'",
            dir.display()
        );
        return Ok(());
    }

    let entries = match fs::read_dir(dir) {
        Ok(it) => it,
        Err(e) => {
            if skip_unreadable_dirs {
                return Ok(());
            }
            return Err(io_err(dir, e));
        }
    };

    for entry_res in entries {
        let entry = match entry_res {
            Ok(e) => e,
            Err(e) => {
                if skip_unreadable_dirs {
                    continue;
                }
                return Err(io_err(dir, e));
            }
        };
        let path = entry.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".slotone.tmp"))
        {
            continue;
        }

        // `fs::metadata` follows symlinks and Windows junctions so linked saves are discovered.
        let md = match fs::metadata(&path) {
            Ok(m) => m,
            Err(e) => {
                let is_link = entry.file_type().is_ok_and(|ft| ft.is_symlink());
                if is_link || skip_unreadable_dirs {
                    eprintln!(
                        "slotone: skipping unreadable or dangling link '{}': {e}",
                        path.display()
                    );
                    continue;
                }
                return Err(io_err(&path, e));
            }
        };

        if md.is_dir() {
            match fs::canonicalize(&path) {
                Ok(canon) => {
                    if ancestors.insert(canon.clone()) {
                        let sub = walk_save_dir_recursive(
                            root,
                            &path,
                            depth + 1,
                            ancestors,
                            results,
                            skip_unreadable_dirs,
                        );
                        ancestors.remove(&canon);
                        sub?;
                    } else {
                        eprintln!(
                            "slotone: skipping cyclic symlink/junction '{}'",
                            path.display()
                        );
                    }
                }
                Err(e) => {
                    if !skip_unreadable_dirs {
                        eprintln!(
                            "slotone: skipping non-canonical directory '{}': {e}",
                            path.display()
                        );
                    }
                }
            }
        } else if md.is_file() {
            let rel_os = path
                .strip_prefix(root)
                .map_err(|_| SlotOneError::UnsafePath(path.display().to_string()))?;
            let rel_posix = normalize_rel_path(&rel_os.to_string_lossy())?;
            results.push(WalkedFile {
                abs_path: path,
                rel_path: rel_posix,
                size: md.len(),
                modified_unix: metadata_mtime_unix(&md),
            });
        }
    }
    Ok(())
}
