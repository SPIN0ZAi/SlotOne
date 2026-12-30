#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sevenz_rust2::{ExtractLimits, decompress_with_extract_fn_and_limits};
use unrar_rs::RarArchive;
use zip::ZipArchive;

use crate::discovery::{DiscoveredSave, SAVE_EXTENSIONS};
use crate::error::{Result, SlotOneError, io_err};
use crate::launcher::normalize_match_key;
use crate::path_safety::{normalize_rel_path, safe_join};
use crate::snapshot::create_snapshot;
use crate::store::Vault;

const MAX_ARCHIVE_FILES: usize = 2_500;
const MAX_SINGLE_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TOTAL_EXTRACTED_BYTES: u64 = 1_500 * 1024 * 1024;
const MAX_7Z_MEMORY_KB: usize = 256 * 1024;

/// Executables, scripts, and Windows shell triggers blocked inside untrusted save archives.
const DANGEROUS_EXTENSIONS: &[&str] = &[
    "exe", "dll", "sys", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh",
    "scr", "msi", "msp", "com", "pif", "lnk", "hta", "reg", "jar", "cpl", "drv", "ocx",
];

/// Common documentation and OS junk files skipped automatically during save installation.
const NOISE_FILENAMES: &[&str] = &[
    "readme.txt",
    "readme.md",
    "read me.txt",
    "read me.md",
    "readme.html",
    "readme.htm",
    "howto.txt",
    "how to install.txt",
    "install.txt",
    "installation.txt",
    "instructions.txt",
    "credits.txt",
    "changelog.txt",
    "license.txt",
    "steam_autocloud.vdf",
    "desktop.ini",
    "thumbs.db",
    ".ds_store",
];

/// Folder names that represent real save hierarchy anchors (do not peel as random wrappers).
const SAVE_ANCHOR_NAMES: &[&str] = &[
    "users",
    "profiles",
    "profile",
    "remote",
    "save",
    "saves",
    "savedata",
    "savegame",
    "savegames",
    "saved games",
    "my games",
    "sstates",
    "memcards",
    "win64_save",
    "win64",
    "slot",
    "slot0",
    "slot1",
    "slot2",
    "slot3",
    "autosave",
    "quicksave",
    "manualsave",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveFileMapping {
    pub archive_rel: String,
    pub dest_rel: String,
    pub dest_abs: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveInstallCandidate {
    pub game_id: String,
    pub game_name: String,
    pub source_app: String,
    pub source_kind: String,
    pub target_path: String,
    pub is_file_target: bool,
    pub confidence: u8,
    pub reasons: Vec<String>,
    pub stripped_wrappers: Vec<String>,
    pub remapped_ids: Vec<(String, String)>,
    pub file_mappings: Vec<SaveFileMapping>,
    pub will_create_dir: bool,
    pub has_existing_files: bool,
    pub lock_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveInstallPreview {
    pub source_path: String,
    pub source_kind: String,
    pub total_staged_files: usize,
    pub total_bytes: u64,
    pub skipped_noise: Vec<String>,
    pub blocked_dangerous: Vec<String>,
    pub lock_warning: Option<String>,
    pub candidates: Vec<SaveInstallCandidate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveInstallReport {
    pub game_id: String,
    pub game_name: String,
    pub target_path: String,
    pub files_installed: usize,
    pub bytes_installed: u64,
    pub dirs_created: usize,
    pub safety_snapshot_id: Option<String>,
    pub skipped_noise: Vec<String>,
    pub blocked_dangerous: Vec<String>,
    pub remapped_ids: Vec<(String, String)>,
    pub lock_warning: Option<String>,
}

#[derive(Debug, Clone)]
struct StagedFile {
    raw_rel: String,
    abs_path: PathBuf,
    size_bytes: u64,
}

struct StagedArchive {
    _temp_dir: tempfile::TempDir,
    source_kind: String,
    files: Vec<StagedFile>,
    skipped_noise: Vec<String>,
    blocked_dangerous: Vec<String>,
}

/// Returns `true` if a file path carries an executable/script extension blocked for safety.
pub fn is_dangerous_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let Some(dot) = lower.rfind('.') else {
        return false;
    };
    let ext = &lower[dot + 1..];
    DANGEROUS_EXTENSIONS.contains(&ext)
}

/// Returns `true` if a file entry is harmless README / OS clutter that should be skipped.
pub fn is_noise_file(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    if norm.contains("__MACOSX/") || norm.starts_with("__MACOSX/") {
        return true;
    }
    let name = norm
        .rsplit('/')
        .next()
        .unwrap_or(&norm)
        .to_ascii_lowercase();
    if NOISE_FILENAMES.contains(&name.as_str()) {
        return true;
    }
    name.ends_with(".url") || name.ends_with(".nfo") || name.ends_with(".website")
}

/// Warn honestly when a game or file format is known to bind saves to an account ID or checksum.
pub fn detect_save_lock_warning(game_name: &str, files: &[String]) -> Option<String> {
    let lower_name = game_name.to_ascii_lowercase();
    let lower_files: Vec<String> = files.iter().map(|f| f.to_ascii_lowercase()).collect();

    let is_fromsoft = lower_files
        .iter()
        .any(|f| f.ends_with(".sl2") || f.ends_with(".sl3"))
        || lower_name.contains("elden ring")
        || lower_name.contains("dark souls")
        || lower_name.contains("armored core vi")
        || lower_name.contains("sekiro");
    if is_fromsoft {
        return Some(
            "FromSoftware saves embed your SteamID64 + MD5 checksum. A foreign save will show \"Failed to load save data\" unless resigned first. Your original save will be backed up automatically."
                .into(),
        );
    }

    let is_re_engine = lower_files.iter().any(|f| f.contains("win64_save"))
        || (lower_name.contains("resident evil")
            && (lower_name.contains("2")
                || lower_name.contains("3")
                || lower_name.contains("4")
                || lower_name.contains("village")
                || lower_name.contains("7")));
    if is_re_engine {
        return Some(
            "Some RE Engine titles tie saves to your Steam account ID. Keep the automatic backup enabled in case the game rejects this file."
                .into(),
        );
    }

    let is_sony_or_rockstar = lower_name.contains("last of us")
        || lower_name.contains("god of war")
        || lower_name.contains("spider-man")
        || lower_name.contains("red dead redemption 2")
        || lower_name.contains("grand theft auto v");
    if is_sony_or_rockstar {
        return Some(
            "This title uses account/profile folders or signed containers on some builds. SlotOne remaps matching profile folder IDs automatically and keeps a pre-apply backup."
                .into(),
        );
    }

    None
}

fn is_account_id_segment(seg: &str) -> bool {
    let len = seg.len();
    if (3..=20).contains(&len) && seg.chars().all(|c| c.is_ascii_digit()) {
        // Avoid treating tiny slot numbers ("0", "1", "2") or years ("2024") as account IDs unless longer
        if len == 4 && (seg.starts_with("19") || seg.starts_with("20")) {
            return false;
        }
        return true;
    }
    // 8..=32 hex chars (e.g. Rockstar profile IDs like `A1B2C3D4` or Switch user UUIDs)
    if (8..=32).contains(&len)
        && seg.chars().all(|c| c.is_ascii_hexdigit())
        && seg.chars().any(|c| c.is_ascii_digit())
    {
        return true;
    }
    false
}

fn safe_ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

fn file_ext_lower(rel: &str) -> Option<String> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let dot = name.rfind('.')?;
    Some(name[dot + 1..].to_ascii_lowercase())
}

fn write_bounded_to_file<R: Read + ?Sized>(
    reader: &mut R,
    dest: &Path,
    total_written: &mut u64,
) -> Result<u64> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    let mut out = File::create(dest).map_err(|e| io_err(dest, e))?;
    let mut buf = [0u8; 64 * 1024];
    let mut file_bytes = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(|e| io_err(dest, e))?;
        if n == 0 {
            break;
        }
        file_bytes = file_bytes.saturating_add(n as u64);
        *total_written = total_written.saturating_add(n as u64);
        if file_bytes > MAX_SINGLE_FILE_BYTES {
            let _ = fs::remove_file(dest);
            return Err(SlotOneError::UnsafePath(format!(
                "Archive member exceeds {} MiB safety cap",
                MAX_SINGLE_FILE_BYTES / (1024 * 1024)
            )));
        }
        if *total_written > MAX_TOTAL_EXTRACTED_BYTES {
            let _ = fs::remove_file(dest);
            return Err(SlotOneError::UnsafePath(format!(
                "Archive exceeds {} MiB total extraction safety cap",
                MAX_TOTAL_EXTRACTED_BYTES / (1024 * 1024)
            )));
        }
        out.write_all(&buf[..n]).map_err(|e| io_err(dest, e))?;
    }
    out.flush().map_err(|e| io_err(dest, e))?;
    Ok(file_bytes)
}

fn extract_zip_to_staging(
    src: &Path,
    staging_root: &Path,
    staged: &mut StagedArchive,
) -> Result<()> {
    let f = File::open(src).map_err(|e| io_err(src, e))?;
    let mut zip = ZipArchive::new(f)
        .map_err(|e| SlotOneError::ManifestParse(format!("Invalid ZIP archive: {e}")))?;
    if zip.len() > MAX_ARCHIVE_FILES {
        return Err(SlotOneError::UnsafePath(format!(
            "Archive contains too many entries ({} > {MAX_ARCHIVE_FILES})",
            zip.len()
        )));
    }
    let mut total_written = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| SlotOneError::ManifestParse(format!("Corrupt ZIP entry: {e}")))?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let Ok(rel) = normalize_rel_path(entry.name()) else {
            continue;
        };
        if is_dangerous_extension(&rel) {
            staged.blocked_dangerous.push(rel);
            continue;
        }
        if is_noise_file(&rel) {
            staged.skipped_noise.push(rel);
            continue;
        }
        if entry.size() > MAX_SINGLE_FILE_BYTES {
            return Err(SlotOneError::UnsafePath(format!(
                "ZIP member '{rel}' exceeds size limit"
            )));
        }
        let dest = safe_join(staging_root, &rel)?;
        let written = write_bounded_to_file(&mut entry, &dest, &mut total_written)?;
        staged.files.push(StagedFile {
            raw_rel: rel,
            abs_path: dest,
            size_bytes: written,
        });
    }
    Ok(())
}

fn extract_7z_to_staging(
    src: &Path,
    staging_root: &Path,
    staged: &mut StagedArchive,
) -> Result<()> {
    let f = File::open(src).map_err(|e| io_err(src, e))?;
    let limits = ExtractLimits::new()
        .max_entries(MAX_ARCHIVE_FILES)
        .max_total_size(MAX_TOTAL_EXTRACTED_BYTES)
        .max_memory_kb(MAX_7Z_MEMORY_KB);
    let mut total_written = 0u64;
    let mut blocked: Vec<String> = Vec::new();
    let mut noise: Vec<String> = Vec::new();
    let mut collected: Vec<StagedFile> = Vec::new();
    let mut err_out: Option<SlotOneError> = None;

    let res = decompress_with_extract_fn_and_limits(f, staging_root, limits, |entry, reader, _| {
        if err_out.is_some() {
            return Ok(false);
        }
        if entry.is_directory() {
            return Ok(true);
        }
        let Ok(rel) = normalize_rel_path(entry.name()) else {
            return Ok(true);
        };
        if is_dangerous_extension(&rel) {
            blocked.push(rel);
            return Ok(true);
        }
        if is_noise_file(&rel) {
            noise.push(rel);
            return Ok(true);
        }
        let dest = match safe_join(staging_root, &rel) {
            Ok(d) => d,
            Err(e) => {
                err_out = Some(e);
                return Ok(false);
            }
        };
        match write_bounded_to_file(reader, &dest, &mut total_written) {
            Ok(written) => collected.push(StagedFile {
                raw_rel: rel,
                abs_path: dest,
                size_bytes: written,
            }),
            Err(e) => {
                err_out = Some(e);
                return Ok(false);
            }
        }
        Ok(true)
    });

    if let Some(e) = err_out {
        return Err(e);
    }
    res.map_err(|e| SlotOneError::ManifestParse(format!("Could not extract 7z archive: {e}")))?;
    staged.blocked_dangerous.extend(blocked);
    staged.skipped_noise.extend(noise);
    staged.files.extend(collected);
    Ok(())
}

fn extract_rar_to_staging(
    src: &Path,
    staging_root: &Path,
    staged: &mut StagedArchive,
) -> Result<()> {
    let f = File::open(src).map_err(|e| io_err(src, e))?;
    let mut archive = RarArchive::open(f)
        .map_err(|e| SlotOneError::ManifestParse(format!("Could not open RAR archive: {e}")))?;
    let members = archive.metadata().members;
    if members.len() > MAX_ARCHIVE_FILES {
        return Err(SlotOneError::UnsafePath(format!(
            "RAR contains too many entries ({} > {MAX_ARCHIVE_FILES})",
            members.len()
        )));
    }
    let mut total_written = 0u64;
    // Iterate ascending so solid RAR archives decode cleanly in a single forward pass.
    for (idx, member) in members.into_iter().enumerate() {
        if member.is_directory {
            continue;
        }
        let Ok(rel) = normalize_rel_path(&member.name) else {
            continue;
        };
        if is_dangerous_extension(&rel) {
            staged.blocked_dangerous.push(rel);
            continue;
        }
        if is_noise_file(&rel) {
            staged.skipped_noise.push(rel);
            continue;
        }
        if member
            .unpacked_size
            .is_some_and(|s| s > MAX_SINGLE_FILE_BYTES)
        {
            return Err(SlotOneError::UnsafePath(format!(
                "RAR member '{rel}' exceeds size limit"
            )));
        }
        let dest = safe_join(staging_root, &rel)?;
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        }
        let entry = archive
            .by_index(idx)
            .map_err(|e| SlotOneError::ManifestParse(format!("RAR entry error: {e}")))?;
        let mut reader = entry;
        let written = write_bounded_to_file(&mut reader, &dest, &mut total_written)?;
        staged.files.push(StagedFile {
            raw_rel: rel,
            abs_path: dest,
            size_bytes: written,
        });
    }
    Ok(())
}

fn stage_directory(src: &Path, staging_root: &Path, staged: &mut StagedArchive) -> Result<()> {
    let mut stack = vec![src.to_path_buf()];
    let mut total_written = 0u64;
    let mut count = 0usize;
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| io_err(&dir, e))?;
        for entry in entries.flatten() {
            let p = entry.path();
            let ft = entry.file_type().map_err(|e| io_err(&p, e))?;
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(p);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            count += 1;
            if count > MAX_ARCHIVE_FILES {
                return Err(SlotOneError::UnsafePath(format!(
                    "Folder exceeds {MAX_ARCHIVE_FILES} file safety limit"
                )));
            }
            let raw_rel = p
                .strip_prefix(src)
                .map_err(|_| SlotOneError::UnsafePath(p.display().to_string()))?
                .to_string_lossy()
                .replace('\\', "/");
            let rel = normalize_rel_path(&raw_rel)?;
            if is_dangerous_extension(&rel) {
                staged.blocked_dangerous.push(rel);
                continue;
            }
            if is_noise_file(&rel) {
                staged.skipped_noise.push(rel);
                continue;
            }
            let dest = safe_join(staging_root, &rel)?;
            let mut f = File::open(&p).map_err(|e| io_err(&p, e))?;
            let written = write_bounded_to_file(&mut f, &dest, &mut total_written)?;
            staged.files.push(StagedFile {
                raw_rel: rel,
                abs_path: dest,
                size_bytes: written,
            });
        }
    }
    Ok(())
}

fn extract_source_to_staging(source: &Path) -> Result<StagedArchive> {
    if !source.exists() {
        return Err(SlotOneError::GameNotFound(source.display().to_string()));
    }
    let temp_dir = tempfile::Builder::new()
        .prefix("slotone-install-")
        .tempdir()
        .map_err(|e| io_err(source, e))?;
    let staging_root = temp_dir.path().to_path_buf();

    let ext = safe_ext_lower(source);
    let source_kind = if source.is_dir() {
        "folder".to_string()
    } else {
        match ext.as_str() {
            "zip" => "zip".to_string(),
            "7z" => "7z".to_string(),
            "rar" => "rar".to_string(),
            _ => "file".to_string(),
        }
    };

    let mut staged = StagedArchive {
        _temp_dir: temp_dir,
        source_kind: source_kind.clone(),
        files: Vec::new(),
        skipped_noise: Vec::new(),
        blocked_dangerous: Vec::new(),
    };

    match source_kind.as_str() {
        "zip" => extract_zip_to_staging(source, &staging_root, &mut staged)?,
        "7z" => extract_7z_to_staging(source, &staging_root, &mut staged)?,
        "rar" => extract_rar_to_staging(source, &staging_root, &mut staged)?,
        "folder" => stage_directory(source, &staging_root, &mut staged)?,
        _ => {
            let fname = source
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "save.bin".into());
            let rel = normalize_rel_path(&fname)?;
            if is_dangerous_extension(&rel) {
                staged.blocked_dangerous.push(rel);
            } else {
                let mut total_written = 0u64;
                let dest = safe_join(&staging_root, &rel)?;
                let mut f = File::open(source).map_err(|e| io_err(source, e))?;
                let written = write_bounded_to_file(&mut f, &dest, &mut total_written)?;
                staged.files.push(StagedFile {
                    raw_rel: rel,
                    abs_path: dest,
                    size_bytes: written,
                });
            }
        }
    }

    Ok(staged)
}

struct TargetSnapshot {
    existing_filenames: HashSet<String>,
    existing_exts: HashSet<String>,
    top_subdirs: Vec<String>,
    single_id_child: Option<String>,
    /// Single unambiguous profile/account ID directory inside anchor folders like `users/`, `profiles/`, `remote/`.
    anchor_id_children: HashMap<String, String>,
    tail_name: String,
    tail_is_id: bool,
    parent_tail: Option<String>,
    has_existing_files: bool,
}

fn inspect_target_snapshot(target_path: &Path) -> TargetSnapshot {
    let mut existing_filenames = HashSet::new();
    let mut existing_exts = HashSet::new();
    let mut top_subdirs = Vec::new();
    let mut has_existing_files = false;

    if target_path.is_file() {
        has_existing_files = true;
        if let Some(n) = target_path.file_name().and_then(|s| s.to_str()) {
            existing_filenames.insert(n.to_ascii_lowercase());
            if let Some(ext) = file_ext_lower(n) {
                existing_exts.insert(ext);
            }
        }
    } else if target_path.is_dir() {
        if let Ok(entries) = fs::read_dir(target_path) {
            for e in entries.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if p.is_dir() {
                    top_subdirs.push(name);
                } else if p.is_file() {
                    has_existing_files = true;
                    existing_filenames.insert(name.to_ascii_lowercase());
                    if let Some(ext) = file_ext_lower(&name) {
                        existing_exts.insert(ext);
                    }
                }
            }
        }
        // Shallow depth-1 walk for filenames inside profile/slot subfolders
        let mut stack: Vec<(PathBuf, usize)> = top_subdirs
            .iter()
            .map(|d| (target_path.join(d), 1))
            .collect();
        let mut seen = 0usize;
        while let Some((dir, depth)) = stack.pop() {
            if depth > 2 || seen > 250 {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.flatten() {
                seen += 1;
                let p = e.path();
                let name = e.file_name().to_string_lossy().into_owned();
                if p.is_file() {
                    has_existing_files = true;
                    existing_filenames.insert(name.to_ascii_lowercase());
                    if let Some(ext) = file_ext_lower(&name) {
                        existing_exts.insert(ext);
                    }
                } else if p.is_dir() {
                    stack.push((p, depth + 1));
                }
            }
        }
    }

    let id_children: Vec<String> = top_subdirs
        .iter()
        .filter(|d| is_account_id_segment(d))
        .cloned()
        .collect();
    let single_id_child = if id_children.len() == 1 {
        Some(id_children[0].clone())
    } else {
        None
    };

    let mut anchor_id_children: HashMap<String, String> = HashMap::new();
    for d in &top_subdirs {
        let dl = d.to_ascii_lowercase();
        if matches!(dl.as_str(), "users" | "profiles" | "profile" | "remote")
            && let Ok(entries) = fs::read_dir(target_path.join(d))
        {
            let nested_ids: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| is_account_id_segment(n))
                .collect();
            if nested_ids.len() == 1 {
                anchor_id_children.insert(dl, nested_ids[0].clone());
            }
        }
    }

    let tail_name = target_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tail_is_id = is_account_id_segment(&tail_name);
    let parent_tail = target_path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().into_owned());

    TargetSnapshot {
        existing_filenames,
        existing_exts,
        top_subdirs,
        single_id_child,
        anchor_id_children,
        tail_name,
        tail_is_id,
        parent_tail,
        has_existing_files,
    }
}

/// Strip random outer wrapper folders and align profile/account IDs to match `target`.
fn compute_mappings_for_target(
    files: &[StagedFile],
    target: &DiscoveredSave,
    snap: &TargetSnapshot,
) -> (Vec<String>, Vec<(String, String)>, Vec<SaveFileMapping>) {
    let is_file_target = target.path.is_file();
    if is_file_target && files.len() == 1 {
        let f = &files[0];
        let dest_name = target
            .path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| f.raw_rel.clone());
        return (
            Vec::new(),
            Vec::new(),
            vec![SaveFileMapping {
                archive_rel: f.raw_rel.clone(),
                dest_rel: dest_name,
                dest_abs: target.path.display().to_string(),
                size_bytes: f.size_bytes,
            }],
        );
    }

    let base_dir = if is_file_target {
        target.path.parent().unwrap_or(&target.path)
    } else {
        &target.path
    };

    let mut split_paths: Vec<Vec<String>> = files
        .iter()
        .map(|f| f.raw_rel.split('/').map(String::from).collect())
        .collect();
    let mut stripped_wrappers: Vec<String> = Vec::new();
    let mut remapped_ids: Vec<(String, String)> = Vec::new();
    let mut seen_remaps: HashSet<(String, String)> = HashSet::new();

    let target_sub_lower: HashSet<String> = snap
        .top_subdirs
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    // 1. Align directly against target folder name or parent anchor inside archive paths
    // (e.g. `Documents/Rockstar Games/GTA V/Profiles/OLD_ID/SGTA50000` -> `SGTA50000`).
    let tail_lower = snap.tail_name.to_ascii_lowercase();
    let parent_lower = snap
        .parent_tail
        .as_deref()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    let all_have_anchor = |needle: &str| -> Option<usize> {
        if needle.is_empty() {
            return None;
        }
        let idx = split_paths
            .first()?
            .iter()
            .position(|s| s.eq_ignore_ascii_case(needle))?;
        if idx + 1 >= split_paths.first()?.len() {
            return None;
        }
        if split_paths
            .iter()
            .all(|segs| segs.len() > idx + 1 && segs[idx].eq_ignore_ascii_case(needle))
        {
            Some(idx)
        } else {
            None
        }
    };

    if snap.tail_is_id && !parent_lower.is_empty() {
        if let Some(pidx) = all_have_anchor(&parent_lower) {
            let next_seg = split_paths[0][pidx + 1].clone();
            let all_same_next = split_paths
                .iter()
                .all(|s| s.len() > pidx + 2 && s[pidx + 1] == next_seg);
            if all_same_next && is_account_id_segment(&next_seg) {
                if next_seg != snap.tail_name
                    && seen_remaps.insert((next_seg.clone(), snap.tail_name.clone()))
                {
                    remapped_ids.push((next_seg.clone(), snap.tail_name.clone()));
                }
                for seg in &split_paths[0][..=pidx + 1] {
                    stripped_wrappers.push(seg.clone());
                }
                for segs in &mut split_paths {
                    segs.drain(0..=pidx + 1);
                }
            }
        }
    } else if !tail_lower.is_empty()
        && let Some(tidx) = all_have_anchor(&tail_lower)
    {
        for seg in &split_paths[0][..=tidx] {
            stripped_wrappers.push(seg.clone());
        }
        for segs in &mut split_paths {
            segs.drain(0..=tidx);
        }
    }

    // 2. Peel any remaining random single-child outer wrapper folders ("100% Save by Alex", "PC", etc.)
    loop {
        if split_paths.is_empty() || split_paths.iter().any(|s| s.len() <= 1) {
            break;
        }
        let first = &split_paths[0][0];
        if !split_paths.iter().all(|s| &s[0] == first) {
            break;
        }
        let fl = first.to_ascii_lowercase();
        let keep_as_anchor = SAVE_ANCHOR_NAMES.contains(&fl.as_str())
            || target_sub_lower.contains(&fl)
            || (is_account_id_segment(first) && snap.single_id_child.is_some());
        if keep_as_anchor {
            break;
        }
        stripped_wrappers.push(first.clone());
        for segs in &mut split_paths {
            segs.remove(0);
        }
    }

    // 3. Remap single foreign account/profile ID subfolder to local profile ID when unambiguous
    if let Some(ref local_id) = snap.single_id_child {
        for segs in &mut split_paths {
            if segs.len() >= 2 && is_account_id_segment(&segs[0]) && segs[0] != *local_id {
                let old = segs[0].clone();
                if seen_remaps.insert((old.clone(), local_id.clone())) {
                    remapped_ids.push((old, local_id.clone()));
                }
                segs[0] = local_id.clone();
            } else if segs.len() >= 3
                && (segs[0].eq_ignore_ascii_case("users")
                    || segs[0].eq_ignore_ascii_case("profiles")
                    || segs[0].eq_ignore_ascii_case("profile")
                    || segs[0].eq_ignore_ascii_case("remote"))
                && is_account_id_segment(&segs[1])
                && segs[1] != *local_id
            {
                let old = segs[1].clone();
                if seen_remaps.insert((old.clone(), local_id.clone())) {
                    remapped_ids.push((old, local_id.clone()));
                }
                segs[1] = local_id.clone();
            }
        }
    } else if !snap.anchor_id_children.is_empty() {
        for segs in &mut split_paths {
            if segs.len() >= 3 {
                let anchor_key = segs[0].to_ascii_lowercase();
                if let Some(local_id) = snap.anchor_id_children.get(&anchor_key)
                    && is_account_id_segment(&segs[1])
                    && segs[1] != *local_id
                {
                    let old = segs[1].clone();
                    if seen_remaps.insert((old.clone(), local_id.clone())) {
                        remapped_ids.push((old, local_id.clone()));
                    }
                    segs[1] = local_id.clone();
                }
            }
        }
    } else if snap.tail_is_id {
        for segs in &mut split_paths {
            if segs.len() >= 2 && is_account_id_segment(&segs[0]) && segs[0] != snap.tail_name {
                let old = segs[0].clone();
                if seen_remaps.insert((old.clone(), snap.tail_name.clone())) {
                    remapped_ids.push((old, snap.tail_name.clone()));
                }
                segs.remove(0);
            }
        }
    }

    let mut mappings = Vec::with_capacity(files.len());
    for (f, segs) in files.iter().zip(split_paths) {
        let joined = segs.join("/");
        let Ok(dest_rel) = normalize_rel_path(&joined) else {
            continue;
        };
        let Ok(dest_abs) = safe_join(base_dir, &dest_rel) else {
            continue;
        };
        mappings.push(SaveFileMapping {
            archive_rel: f.raw_rel.clone(),
            dest_rel,
            dest_abs: dest_abs.display().to_string(),
            size_bytes: f.size_bytes,
        });
    }

    (stripped_wrappers, remapped_ids, mappings)
}

fn extract_ps2_serial(text: &str) -> Option<String> {
    let up = text.to_ascii_uppercase().replace(['-', '_'], "");
    for prefix in [
        "SLUS", "SLES", "SCUS", "SCES", "SLPM", "SLPS", "SCAJ", "SCPS",
    ] {
        let mut search = up.as_str();
        while let Some(idx) = search.find(prefix) {
            let after = &search[idx + prefix.len()..];
            if after.len() >= 5 && after[..5].chars().all(|c| c.is_ascii_digit()) {
                return Some(format!("{prefix}{}", &after[..5]));
            }
            search = &search[idx + prefix.len()..];
        }
    }
    None
}

fn extract_switch_title_id(text: &str) -> Option<String> {
    let up = text.to_ascii_uppercase();
    let bytes = up.as_bytes();
    if bytes.len() < 16 {
        return None;
    }
    for i in 0..=bytes.len() - 16 {
        if &bytes[i..i + 4] == b"0100" && bytes[i..i + 16].iter().all(|b| b.is_ascii_hexdigit()) {
            return Some(up[i..i + 16].to_string());
        }
    }
    None
}

fn tokenize_words(s: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the",
        "of",
        "and",
        "save",
        "saves",
        "game",
        "file",
        "files",
        "100",
        "percent",
        "complete",
        "completed",
        "unlocked",
        "slot",
        "pc",
        "windows",
        "zip",
        "rar",
        "7z",
        "for",
        "by",
        "mod",
        "backup",
        "data",
        "esp",
        "eng",
        "usa",
        "eur",
        "jpn",
        "v1",
        "v2",
    ];
    s.to_ascii_lowercase()
        .replace(['-', '_', '.', '[', ']', '(', ')', ':', '/', '\\'], " ")
        .split_whitespace()
        .filter(|w| w.len() >= 2 && !STOP.contains(w))
        .map(String::from)
        .collect()
}

fn score_candidate(
    source_label: &str,
    staged: &StagedArchive,
    target: &DiscoveredSave,
    snap: &TargetSnapshot,
) -> (u8, Vec<String>) {
    let mut score: i32 = 0;
    let mut reasons = Vec::new();

    let combined_hint = format!(
        "{source_label} {}",
        staged
            .files
            .iter()
            .take(12)
            .map(|f| f.raw_rel.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    );

    // 1. Exact ID matches (strongest deterministic signal)
    if let Some(ref ext_id) = target.external_id {
        let ext_norm = ext_id.to_ascii_uppercase().replace(['-', '_'], "");
        if let Some(tid) = extract_switch_title_id(&combined_hint)
            && tid == ext_norm
        {
            score += 60;
            reasons.push(format!("Exact Switch TitleID {tid}"));
        }
        if let Some(ser) = extract_ps2_serial(&combined_hint)
            && ser == ext_norm
        {
            score += 60;
            reasons.push(format!("Exact PS2 serial {ser}"));
        }
        if ext_id.chars().all(|c| c.is_ascii_digit())
            && ext_id.len() >= 4
            && combined_hint.contains(ext_id.as_str())
        {
            score += 42;
            reasons.push(format!("Matched ID {ext_id}"));
        }
    }

    // 2. Exact save filename overlap against files already inside the local save folder
    let mut file_hits = 0usize;
    let mut sample_hit: Option<String> = None;
    for f in &staged.files {
        let base = f
            .raw_rel
            .rsplit('/')
            .next()
            .unwrap_or(&f.raw_rel)
            .to_ascii_lowercase();
        if base.len() >= 4 && snap.existing_filenames.contains(&base) {
            file_hits += 1;
            if sample_hit.is_none() {
                sample_hit = Some(base);
            }
        }
    }
    if file_hits > 0 {
        let bonus = (file_hits as i32 * 22).min(65);
        score += bonus;
        if let Some(sh) = sample_hit {
            reasons.push(format!("Matches {file_hits} existing file(s) (e.g. {sh})"));
        }
    }

    // 3. Fuzzy game title match from archive filename + outer folders
    let target_key = normalize_match_key(&target.game_name);
    let hint_key = normalize_match_key(&combined_hint);
    if target_key.len() >= 4 && hint_key.contains(&target_key) {
        score += 36;
        reasons.push("Title match in archive/folder name".into());
    } else {
        let t_toks = tokenize_words(&target.game_name);
        let h_toks = tokenize_words(&combined_hint);
        if !t_toks.is_empty() && !h_toks.is_empty() {
            let shared = t_toks.intersection(&h_toks).count();
            if shared > 0 {
                let ratio = shared as f32 / t_toks.len() as f32;
                if ratio >= 0.5 {
                    let pts = (ratio * 32.0).round() as i32;
                    score += pts;
                    reasons.push(format!("Title overlap ({shared}/{} words)", t_toks.len()));
                }
            }
        }
    }

    // 4. Save extension overlap
    let staged_exts: HashSet<String> = staged
        .files
        .iter()
        .filter_map(|f| file_ext_lower(&f.raw_rel))
        .collect();
    let known_save_ext_hit = staged_exts
        .iter()
        .any(|e| SAVE_EXTENSIONS.contains(&e.as_str()));
    let shared_ext = staged_exts.iter().any(|e| snap.existing_exts.contains(e));
    if shared_ext && known_save_ext_hit {
        score += 10;
        reasons.push("Matching save extension".into());
    }

    // 5. Tie-breaker: prefer active populated save roots
    if score > 0 && target.file_count > 0 {
        score += 3;
    }

    (score.clamp(0, 100) as u8, reasons)
}

/// Inspect a dropped `.zip`, `.7z`, `.rar`, save folder, or raw save file and produce a
/// ranked dry-run installation preview without writing anything to any game folder.
pub fn inspect_save_install(
    source_path: &Path,
    discovered: &[DiscoveredSave],
    target_game_id: Option<&str>,
) -> Result<SaveInstallPreview> {
    let staged = extract_source_to_staging(source_path)?;
    let source_label = source_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let total_bytes: u64 = staged.files.iter().map(|f| f.size_bytes).sum();
    let raw_names: Vec<String> = staged.files.iter().map(|f| f.raw_rel.clone()).collect();

    let mut candidates: Vec<SaveInstallCandidate> = Vec::new();
    let mut locked_warning = detect_save_lock_warning(&source_label, &raw_names);

    if let Some(tid) = target_game_id {
        if let Some(target) = discovered.iter().find(|d| d.game_id == tid) {
            let snap = inspect_target_snapshot(&target.path);
            let (stripped, remapped, mappings) =
                compute_mappings_for_target(&staged.files, target, &snap);
            let lw = detect_save_lock_warning(&target.game_name, &raw_names);
            if lw.is_some() {
                locked_warning = lw.clone();
            }
            candidates.push(SaveInstallCandidate {
                game_id: target.game_id.clone(),
                game_name: target.game_name.clone(),
                source_app: target.source_app.clone(),
                source_kind: target.source_kind.clone(),
                target_path: target.path.display().to_string(),
                is_file_target: target.path.is_file(),
                confidence: 100,
                reasons: vec!["Selected game target".into()],
                stripped_wrappers: stripped,
                remapped_ids: remapped,
                file_mappings: mappings,
                will_create_dir: !target.path.exists(),
                has_existing_files: snap.has_existing_files,
                lock_warning: lw,
            });
        }
    } else {
        for target in discovered {
            let snap = inspect_target_snapshot(&target.path);
            let (confidence, reasons) = score_candidate(&source_label, &staged, target, &snap);
            if confidence < 18 {
                continue;
            }
            let (stripped, remapped, mappings) =
                compute_mappings_for_target(&staged.files, target, &snap);
            if mappings.is_empty() {
                continue;
            }
            let lw = detect_save_lock_warning(&target.game_name, &raw_names);
            candidates.push(SaveInstallCandidate {
                game_id: target.game_id.clone(),
                game_name: target.game_name.clone(),
                source_app: target.source_app.clone(),
                source_kind: target.source_kind.clone(),
                target_path: target.path.display().to_string(),
                is_file_target: target.path.is_file(),
                confidence,
                reasons,
                stripped_wrappers: stripped,
                remapped_ids: remapped,
                file_mappings: mappings,
                will_create_dir: !target.path.exists(),
                has_existing_files: snap.has_existing_files,
                lock_warning: lw,
            });
        }
        candidates.sort_by(|a, b| {
            b.confidence
                .cmp(&a.confidence)
                .then_with(|| a.game_name.cmp(&b.game_name))
        });
        candidates.truncate(6);
        if locked_warning.is_none() {
            locked_warning = candidates.first().and_then(|c| c.lock_warning.clone());
        }
    }

    Ok(SaveInstallPreview {
        source_path: source_path.display().to_string(),
        source_kind: staged.source_kind,
        total_staged_files: staged.files.len(),
        total_bytes,
        skipped_noise: staged.skipped_noise,
        blocked_dangerous: staged.blocked_dangerous,
        lock_warning: locked_warning,
        candidates,
    })
}

/// Safely extract, filter, remap, optionally back up the existing save into `vault`, and
/// atomically install a save archive/folder into `target`.
pub fn apply_save_install(
    source_path: &Path,
    target: &DiscoveredSave,
    vault: Option<&Vault>,
    create_safety: bool,
) -> Result<SaveInstallReport> {
    let staged = extract_source_to_staging(source_path)?;
    if staged.files.is_empty() {
        return Err(SlotOneError::ManifestParse(
            if staged.blocked_dangerous.is_empty() {
                "No safe save files found inside the archive or folder.".into()
            } else {
                format!(
                    "Blocked {} executable/script file(s); no safe save files remain.",
                    staged.blocked_dangerous.len()
                )
            },
        ));
    }

    let snap = inspect_target_snapshot(&target.path);
    let (_stripped, remapped, mappings) = compute_mappings_for_target(&staged.files, target, &snap);
    if mappings.is_empty() {
        return Err(SlotOneError::ManifestParse(
            "Could not compute any valid destination file paths.".into(),
        ));
    }

    let by_raw: HashMap<&str, &StagedFile> = staged
        .files
        .iter()
        .map(|f| (f.raw_rel.as_str(), f))
        .collect();

    // Auto pre-apply safety snapshot so one click undoes the entire install
    let safety_snapshot_id = if create_safety
        && snap.has_existing_files
        && target.path.exists()
        && let Some(v) = vault
    {
        match create_snapshot(
            v,
            &target.game_id,
            &target.game_name,
            &target.source_kind,
            &target.path,
            Some("Auto backup before Save Installer".into()),
            false,
        ) {
            Ok((meta, _)) => Some(meta.id),
            Err(_) => None,
        }
    } else {
        None
    };

    let mut dirs_created = 0usize;
    let mut files_installed = 0usize;
    let mut bytes_installed = 0u64;

    if !target.path.is_file() && !target.path.exists() {
        fs::create_dir_all(&target.path).map_err(|e| io_err(&target.path, e))?;
        dirs_created += 1;
    }

    for m in &mappings {
        if is_dangerous_extension(&m.dest_rel) {
            continue;
        }
        let Some(src_file) = by_raw.get(m.archive_rel.as_str()) else {
            continue;
        };
        let dest = PathBuf::from(&m.dest_abs);
        if let Some(parent) = dest.parent()
            && !parent.exists()
        {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
            dirs_created += 1;
        }
        let tmp = dest.with_file_name(format!(
            "{}.slotone.tmp",
            dest.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "file".into())
        ));
        {
            let mut src_f =
                File::open(&src_file.abs_path).map_err(|e| io_err(&src_file.abs_path, e))?;
            let mut dst_f = File::create(&tmp).map_err(|e| io_err(&tmp, e))?;
            io::copy(&mut src_f, &mut dst_f).map_err(|e| io_err(&tmp, e))?;
            dst_f.flush().map_err(|e| io_err(&tmp, e))?;
        }
        if dest.exists() {
            let _ = fs::remove_file(&dest);
        }
        fs::rename(&tmp, &dest).map_err(|e| io_err(&dest, e))?;
        files_installed += 1;
        bytes_installed = bytes_installed.saturating_add(m.size_bytes);
    }

    let raw_names: Vec<String> = staged.files.iter().map(|f| f.raw_rel.clone()).collect();
    let lock_warning = detect_save_lock_warning(&target.game_name, &raw_names);

    Ok(SaveInstallReport {
        game_id: target.game_id.clone(),
        game_name: target.game_name.clone(),
        target_path: target.path.display().to_string(),
        files_installed,
        bytes_installed,
        dirs_created,
        safety_snapshot_id,
        skipped_noise: staged.skipped_noise,
        blocked_dangerous: staged.blocked_dangerous,
        remapped_ids: remapped,
        lock_warning,
    })
}
