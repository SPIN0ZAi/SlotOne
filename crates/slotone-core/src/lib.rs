#![forbid(unsafe_code)]

pub mod discovery;
pub mod error;
pub mod installer;
pub mod launcher;
pub mod manifest;
pub mod path_safety;
pub mod rescue;
pub mod snapshot;
pub mod store;
pub mod sync;

pub use discovery::{DiscoveredSave, humanize_game_title, make_custom_game, scan_all};
pub use error::{Result, SlotOneError};
pub use installer::{
    SaveFileMapping, SaveInstallCandidate, SaveInstallPreview, SaveInstallReport,
    apply_save_install, detect_save_lock_warning, inspect_save_install, is_dangerous_extension,
    is_noise_file,
};
pub use launcher::{
    InstalledGame, LaunchTarget, clean_installed_game_title, discover_installed_games,
    launch_game_target, link_save_to_game, normalize_match_key,
};
pub use manifest::{CustomGamesFile, DriftWarning, GameDefinition, parse_ludusavi_manifest_yaml};
pub use path_safety::{
    format_bytes, format_unix_utc, normalize_rel_path, safe_join, slugify_id, validate_sha256_hex,
    validate_vault_id,
};
pub use rescue::{
    RescueExportReport, RescueGameEntry, RescueManifest, RescuePreviewGame, RescuePreviewReport,
    RescueRestoreReport, expand_portable_template, export_rescue_pack, inspect_rescue_pack,
    restore_rescue_pack, to_portable_template,
};
pub use snapshot::{
    RestoreReport, SnapshotDiff, create_snapshot, create_snapshot_on_branch, diff_snapshots,
    map_proton_to_windows_path, map_windows_to_proton_path, resolve_cross_pc_source_root,
    restore_snapshot, restore_snapshot_with_vars,
};
pub use store::{
    CleanReport, DeletionTombstone, FileEntry, RetentionPolicy, SnapshotMeta, Vault, VaultConfig,
    VerifyReport,
};
pub use sync::{
    FolderRemote, SyncConflict, SyncRemote, SyncReport, SyncSkippedGame, sync_vault_with_remote,
    sync_vault_with_remote_cancellable, sync_vaults, sync_vaults_cancellable,
};
