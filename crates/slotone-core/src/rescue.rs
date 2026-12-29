#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::discovery::{DiscoveredSave, system_template_vars};
use crate::error::{Result, SlotOneError, io_err};
use crate::path_safety::{format_unix_utc, normalize_rel_path, safe_join, slugify_id};
use crate::snapshot::create_snapshot;
use crate::store::Vault;

pub const RESCUE_FORMAT_VERSION: u32 = 1;
const MANIFEST_ENTRY: &str = "slotone_rescue_manifest.json";
const EXTRA_TELEMETRY_ENTRY: &str = "meta/telemetry.json";
const EXTRA_CUSTOM_ENTRY: &str = "meta/custom_games.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescueFileRecord {
    pub archive_path: String,
    pub rel_path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescueGameEntry {
    pub game_id: String,
    pub game_name: String,
    pub source_kind: String,
    pub source_app: String,
    pub is_file: bool,
    pub original_path: String,
    pub portable_template: String,
    pub files: Vec<RescueFileRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescueManifest {
    pub format_version: u32,
    pub created_utc: String,
    pub source_host: String,
    pub source_user: String,
    pub total_games: usize,
    pub total_files: usize,
    pub total_raw_bytes: u64,
    pub has_telemetry: bool,
    pub has_custom_games: bool,
    pub games: Vec<RescueGameEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescueExportReport {
    pub archive_path: String,
    pub games_packed: usize,
    pub files_packed: usize,
    pub raw_bytes: u64,
    pub archive_bytes: u64,
    pub created_utc: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescuePreviewGame {
    pub game_id: String,
    pub game_name: String,
    pub source_app: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub destination_path: String,
    pub will_create_dir: bool,
    pub has_existing_files: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescuePreviewReport {
    pub source_host: String,
    pub source_user: String,
    pub created_utc: String,
    pub total_games: usize,
    pub total_files: usize,
    pub total_raw_bytes: u64,
    pub has_telemetry: bool,
    pub has_custom_games: bool,
    pub games: Vec<RescuePreviewGame>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescueRestoreReport {
    pub games_restored: usize,
    pub files_restored: usize,
    pub dirs_created: usize,
    pub safety_snapshots: usize,
    pub checksum_errors: Vec<String>,
    pub skipped_entries: Vec<String>,
    pub telemetry_restored: bool,
    pub custom_games_restored: bool,
}

/// Replace machine-specific root prefixes (e.g. `C:\Users\OldUser\Saved Games\...`)
/// with portable tokens (`{winSavedGames}/...`) so packs restore cleanly on a brand-new Windows install.
pub fn to_portable_template(abs_path: &Path, vars: &HashMap<String, String>) -> String {
    let raw = abs_path.to_string_lossy().replace('\\', "/");
    // Longest prefix first so `winDocuments` wins over `home`
    let mut keys: Vec<(&str, &str)> = vars
        .iter()
        .filter_map(|(k, v)| {
            if v.trim().is_empty() {
                None
            } else {
                Some((k.as_str(), v.as_str()))
            }
        })
        .collect();
    keys.sort_by_key(|a| std::cmp::Reverse(a.1.len()));

    let raw_low = raw.to_ascii_lowercase();
    for (k, v) in keys {
        let vp = v.replace('\\', "/");
        let vp_trim = vp.trim_end_matches('/');
        let vp_low = vp_trim.to_ascii_lowercase();
        if raw_low.starts_with(&vp_low) {
            let rest = &raw[vp_trim.len()..];
            if rest.is_empty() || rest.starts_with('/') {
                return format!("{{{k}}}{rest}");
            }
        }
    }
    raw
}

/// Resolve a portable template back onto the CURRENT machine's directories.
pub fn expand_portable_template(
    template: &str,
    original_fallback: &str,
    vars: &HashMap<String, String>,
) -> PathBuf {
    for (k, v) in vars {
        let token = format!("{{{k}}}");
        if let Some(rest) = template.strip_prefix(&token) {
            let mut out = PathBuf::from(v);
            let rel = rest.trim_start_matches('/');
            if !rel.is_empty() {
                for seg in rel.split('/') {
                    if !seg.is_empty() && seg != "." && seg != ".." {
                        out.push(seg);
                    }
                }
            }
            return out;
        }
    }
    // If no token matched, use the stored original path
    PathBuf::from(original_fallback)
}

/// Export every discovered save folder + optional telemetry & custom game config into a single
/// ZIP64-capable `.zip` rescue pack with per-file SHA-256 verification.
pub fn export_rescue_pack(
    saves: &[DiscoveredSave],
    output_zip: &Path,
    telemetry_path: Option<&Path>,
    custom_games_path: Option<&Path>,
    mut on_progress: impl FnMut(usize, usize, &str),
) -> Result<RescueExportReport> {
    let vars = system_template_vars();
    let total_games_input = saves.len();
    if let Some(parent) = output_zip.parent() {
        fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
    }
    let tmp_path = output_zip.with_extension("slotone.tmp");
    let file = File::create(&tmp_path).map_err(|e| io_err(&tmp_path, e))?;
    let mut zip = ZipWriter::new(file);

    let mut game_entries: Vec<RescueGameEntry> = Vec::new();
    let mut total_files = 0usize;
    let mut total_raw_bytes = 0u64;

    for (idx, save) in saves.iter().enumerate() {
        on_progress(idx + 1, total_games_input, &save.game_name);
        if !save.exists || !save.path.exists() {
            continue;
        }
        let safe_gid = slugify_id(&save.game_id);
        let is_file = save.path.is_file();
        let mut file_records = Vec::new();

        if is_file {
            if let Ok(raw) = fs::read(&save.path) {
                let fname = save
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "save.bin".into());
                let rel = normalize_rel_path(&fname)?;
                let archive_path = format!("saves/{safe_gid}/{rel}");
                let hash = sha256_hex(&raw);
                let opts = SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Deflated)
                    .large_file(raw.len() as u64 >= 500 * 1024 * 1024);
                zip.start_file(&archive_path, opts)
                    .map_err(|e| SlotOneError::ManifestParse(format!("ZIP write error: {e}")))?;
                zip.write_all(&raw).map_err(|e| io_err(&tmp_path, e))?;
                total_files += 1;
                total_raw_bytes = total_raw_bytes.saturating_add(raw.len() as u64);
                file_records.push(RescueFileRecord {
                    archive_path,
                    rel_path: rel,
                    size_bytes: raw.len() as u64,
                    sha256: hash,
                });
            }
        } else {
            let mut stack = vec![save.path.clone()];
            while let Some(dir) = stack.pop() {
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
                        let Ok(rel_os) = p.strip_prefix(&save.path) else {
                            continue;
                        };
                        let Ok(rel) = normalize_rel_path(&rel_os.to_string_lossy()) else {
                            continue;
                        };
                        let Ok(mut f) = File::open(&p) else {
                            continue;
                        };
                        let mut buf = Vec::new();
                        if f.read_to_end(&mut buf).is_err() {
                            continue;
                        }
                        let archive_path = format!("saves/{safe_gid}/{rel}");
                        let hash = sha256_hex(&buf);
                        let opts = SimpleFileOptions::default()
                            .compression_method(CompressionMethod::Deflated)
                            .large_file(buf.len() as u64 >= 500 * 1024 * 1024);
                        zip.start_file(&archive_path, opts).map_err(|e| {
                            SlotOneError::ManifestParse(format!("ZIP write error: {e}"))
                        })?;
                        zip.write_all(&buf).map_err(|e| io_err(&tmp_path, e))?;
                        total_files += 1;
                        total_raw_bytes = total_raw_bytes.saturating_add(buf.len() as u64);
                        file_records.push(RescueFileRecord {
                            archive_path,
                            rel_path: rel,
                            size_bytes: buf.len() as u64,
                            sha256: hash,
                        });
                    }
                }
            }
        }

        if !file_records.is_empty() {
            game_entries.push(RescueGameEntry {
                game_id: save.game_id.clone(),
                game_name: save.game_name.clone(),
                source_kind: save.source_kind.clone(),
                source_app: save.source_app.clone(),
                is_file,
                original_path: save.path.display().to_string(),
                portable_template: to_portable_template(&save.path, &vars),
                files: file_records,
            });
        }
    }

    let mut has_telemetry = false;
    if let Some(tp) = telemetry_path
        && tp.is_file()
        && let Ok(bytes) = fs::read(tp)
    {
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file(EXTRA_TELEMETRY_ENTRY, opts)
            .map_err(|e| SlotOneError::ManifestParse(format!("ZIP write error: {e}")))?;
        zip.write_all(&bytes).map_err(|e| io_err(&tmp_path, e))?;
        has_telemetry = true;
    }

    let mut has_custom_games = false;
    if let Some(cp) = custom_games_path
        && cp.is_file()
        && let Ok(bytes) = fs::read(cp)
    {
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file(EXTRA_CUSTOM_ENTRY, opts)
            .map_err(|e| SlotOneError::ManifestParse(format!("ZIP write error: {e}")))?;
        zip.write_all(&bytes).map_err(|e| io_err(&tmp_path, e))?;
        has_custom_games = true;
    }

    let created_utc = format_unix_utc(now_secs());
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "PC".into());
    let user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "Player".into());

    let manifest = RescueManifest {
        format_version: RESCUE_FORMAT_VERSION,
        created_utc: created_utc.clone(),
        source_host: host,
        source_user: user,
        total_games: game_entries.len(),
        total_files,
        total_raw_bytes,
        has_telemetry,
        has_custom_games,
        games: game_entries,
    };

    let manifest_json = serde_json::to_vec_pretty(&manifest)?;
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file(MANIFEST_ENTRY, opts)
        .map_err(|e| SlotOneError::ManifestParse(format!("ZIP write error: {e}")))?;
    zip.write_all(&manifest_json)
        .map_err(|e| io_err(&tmp_path, e))?;
    zip.finish()
        .map_err(|e| SlotOneError::ManifestParse(format!("ZIP finish error: {e}")))?;

    fs::rename(&tmp_path, output_zip).map_err(|e| io_err(output_zip, e))?;
    let archive_bytes = fs::metadata(output_zip).map(|m| m.len()).unwrap_or(0);

    Ok(RescueExportReport {
        archive_path: output_zip.display().to_string(),
        games_packed: manifest.total_games,
        files_packed: manifest.total_files,
        raw_bytes: total_raw_bytes,
        archive_bytes,
        created_utc,
    })
}

/// Inspect a Rescue Pack `.zip` without writing a single save file to disk (dry-run preview).
pub fn inspect_rescue_pack(zip_path: &Path) -> Result<RescuePreviewReport> {
    let vars = system_template_vars();
    let manifest = read_manifest(zip_path)?;
    let mut games = Vec::with_capacity(manifest.games.len());
    for g in &manifest.games {
        let dest = expand_portable_template(&g.portable_template, &g.original_path, &vars);
        let dir_check = if g.is_file {
            dest.parent().unwrap_or(&dest).to_path_buf()
        } else {
            dest.clone()
        };
        let total_bytes: u64 = g.files.iter().map(|f| f.size_bytes).sum();
        games.push(RescuePreviewGame {
            game_id: g.game_id.clone(),
            game_name: g.game_name.clone(),
            source_app: g.source_app.clone(),
            file_count: g.files.len(),
            total_bytes,
            destination_path: dest.display().to_string(),
            will_create_dir: !dir_check.exists(),
            has_existing_files: dest.exists(),
        });
    }
    Ok(RescuePreviewReport {
        source_host: manifest.source_host,
        source_user: manifest.source_user,
        created_utc: manifest.created_utc,
        total_games: manifest.total_games,
        total_files: manifest.total_files,
        total_raw_bytes: manifest.total_raw_bytes,
        has_telemetry: manifest.has_telemetry,
        has_custom_games: manifest.has_custom_games,
        games,
    })
}

/// Restore an entire Rescue Pack `.zip` onto this PC, recreating missing directories, taking
/// optional pre-restore safety snapshots in `vault`, and verifying every SHA-256 checksum.
pub fn restore_rescue_pack(
    zip_path: &Path,
    vault: Option<&Vault>,
    telemetry_dest: Option<&Path>,
    custom_games_dest: Option<&Path>,
    override_root: Option<&Path>,
    mut on_progress: impl FnMut(usize, usize, &str),
) -> Result<RescueRestoreReport> {
    let vars = system_template_vars();
    let manifest = read_manifest(zip_path)?;
    let file = File::open(zip_path).map_err(|e| io_err(zip_path, e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| SlotOneError::ManifestParse(format!("Invalid Rescue Pack ZIP: {e}")))?;

    let mut games_restored = 0usize;
    let mut files_restored = 0usize;
    let mut dirs_created = 0usize;
    let mut safety_snapshots = 0usize;
    let mut checksum_errors = Vec::new();
    let mut skipped_entries = Vec::new();
    let total_games = manifest.games.len();

    for (idx, g) in manifest.games.iter().enumerate() {
        on_progress(idx + 1, total_games, &g.game_name);
        let base_dest = if let Some(ov) = override_root {
            ov.join(slugify_id(&g.game_id))
        } else {
            expand_portable_template(&g.portable_template, &g.original_path, &vars)
        };

        // Pre-restore safety backup if target already has files on this PC
        if let Some(v) = vault
            && base_dest.exists()
            && create_snapshot(
                v,
                &g.game_id,
                &g.game_name,
                &g.source_kind,
                &base_dest,
                Some("Auto pre-rescue-restore safety backup".into()),
                true,
            )
            .is_ok()
        {
            safety_snapshots += 1;
        }

        let mut game_had_file = false;
        for rec in &g.files {
            // Strict Zip-Slip guard: normalize relative path & validate safe_join
            let Ok(norm_rel) = normalize_rel_path(&rec.rel_path) else {
                skipped_entries.push(format!("{}: unsafe path '{}'", g.game_name, rec.rel_path));
                continue;
            };
            let dest_file = if g.is_file {
                let parent = base_dest.parent().unwrap_or(&base_dest);
                if !parent.exists() {
                    fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
                    dirs_created += 1;
                }
                base_dest.clone()
            } else {
                if !base_dest.exists() {
                    fs::create_dir_all(&base_dest).map_err(|e| io_err(&base_dest, e))?;
                    dirs_created += 1;
                }
                match safe_join(&base_dest, &norm_rel) {
                    Ok(p) => p,
                    Err(_) => {
                        skipped_entries
                            .push(format!("{}: blocked traversal '{}'", g.game_name, norm_rel));
                        continue;
                    }
                }
            };

            let Ok(mut zf) = archive.by_name(&rec.archive_path) else {
                skipped_entries.push(format!("{}: missing '{}'", g.game_name, rec.archive_path));
                continue;
            };
            let mut buf = Vec::with_capacity(rec.size_bytes as usize);
            zf.read_to_end(&mut buf).map_err(|e| io_err(zip_path, e))?;

            let actual = sha256_hex(&buf);
            if actual != rec.sha256 {
                checksum_errors.push(format!("{}/{}", g.game_name, norm_rel));
                continue;
            }

            if let Some(parent) = dest_file.parent()
                && !parent.exists()
            {
                fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
                dirs_created += 1;
            }
            let tmp = dest_file.with_extension("slotone.tmp");
            fs::write(&tmp, &buf).map_err(|e| io_err(&tmp, e))?;
            fs::rename(&tmp, &dest_file).map_err(|e| io_err(&dest_file, e))?;
            files_restored += 1;
            game_had_file = true;
        }
        if game_had_file {
            games_restored += 1;
        }
    }

    let mut telemetry_restored = false;
    if manifest.has_telemetry
        && let Some(dest) = telemetry_dest
        && let Ok(mut zf) = archive.by_name(EXTRA_TELEMETRY_ENTRY)
    {
        let mut buf = Vec::new();
        if zf.read_to_end(&mut buf).is_ok() {
            if let Some(p) = dest.parent() {
                let _ = fs::create_dir_all(p);
            }
            if fs::write(dest, buf).is_ok() {
                telemetry_restored = true;
            }
        }
    }

    let mut custom_games_restored = false;
    if manifest.has_custom_games
        && let Some(dest) = custom_games_dest
        && let Ok(mut zf) = archive.by_name(EXTRA_CUSTOM_ENTRY)
    {
        let mut buf = Vec::new();
        if zf.read_to_end(&mut buf).is_ok() {
            if let Some(p) = dest.parent() {
                let _ = fs::create_dir_all(p);
            }
            if fs::write(dest, buf).is_ok() {
                custom_games_restored = true;
            }
        }
    }

    Ok(RescueRestoreReport {
        games_restored,
        files_restored,
        dirs_created,
        safety_snapshots,
        checksum_errors,
        skipped_entries,
        telemetry_restored,
        custom_games_restored,
    })
}

fn read_manifest(zip_path: &Path) -> Result<RescueManifest> {
    let file = File::open(zip_path).map_err(|e| io_err(zip_path, e))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| SlotOneError::ManifestParse(format!("Invalid Rescue Pack ZIP: {e}")))?;
    let mut entry = archive.by_name(MANIFEST_ENTRY).map_err(|_| {
        SlotOneError::ManifestParse("Not a SlotOne Rescue Pack (missing manifest)".into())
    })?;
    let mut raw = String::new();
    entry
        .read_to_string(&mut raw)
        .map_err(|e| io_err(zip_path, e))?;
    serde_json::from_str::<RescueManifest>(&raw)
        .map_err(|e| SlotOneError::ManifestParse(format!("Corrupt Rescue Pack manifest: {e}")))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
