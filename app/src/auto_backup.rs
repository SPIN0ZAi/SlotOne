use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use notify_debouncer_full::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{DebounceEventResult, Debouncer, RecommendedCache, new_debouncer};
use slotone_core::{RetentionPolicy, Vault, create_snapshot};
use sysinfo::{ProcessesToUpdate, System};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchedSaveTarget {
    pub game_id: String,
    pub game_name: String,
    pub source_kind: String,
    pub save_root: PathBuf,
    pub exe_name: Option<String>,
}

/// Captures a snapshot for `target` and enforces tiered retention (`RetentionPolicy::default()`).
pub fn backup_target_once(
    vault: &Vault,
    target: &WatchedSaveTarget,
    reason: &str,
) -> Result<Option<String>, String> {
    if !target.save_root.exists() {
        return Ok(None);
    }
    let (snap, created) = create_snapshot(
        vault,
        &target.game_id,
        &target.game_name,
        &target.source_kind,
        &target.save_root,
        Some(reason.to_string()),
        false,
    )
    .map_err(|e| e.to_string())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = vault.clean_tiered(&RetentionPolicy::default(), now);
    Ok(if created { Some(snap.id) } else { None })
}

/// Returns targets whose executable transitioned from running (`prev_running`) to exited
/// (absent from `current_procs`).
pub fn detect_exited_targets(
    prev_running: &mut HashSet<String>,
    current_procs: &HashSet<String>,
    targets: &[WatchedSaveTarget],
) -> Vec<WatchedSaveTarget> {
    let mut exited = Vec::new();
    let mut next_running = HashSet::new();
    for t in targets {
        let Some(ref exe) = t.exe_name else {
            continue;
        };
        let key = exe.to_ascii_lowercase();
        if current_procs.contains(&key) {
            next_running.insert(key);
        } else if prev_running.contains(&key) {
            exited.push(t.clone());
        }
    }
    *prev_running = next_running;
    exited
}

fn match_target_for_path<'a>(
    path: &Path,
    targets: &'a [WatchedSaveTarget],
) -> Option<&'a WatchedSaveTarget> {
    targets.iter().find(|t| path.starts_with(&t.save_root))
}

pub struct AutoBackupService {
    enabled: Arc<AtomicBool>,
    targets: Arc<Mutex<Vec<WatchedSaveTarget>>>,
    debouncer: Mutex<Option<Debouncer<RecommendedWatcher, RecommendedCache>>>,
}

impl AutoBackupService {
    pub fn start(vault: Vault, initial_enabled: bool) -> Arc<Self> {
        let enabled = Arc::new(AtomicBool::new(initial_enabled));
        let targets: Arc<Mutex<Vec<WatchedSaveTarget>>> = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = mpsc::channel::<DebounceEventResult>();

        let debouncer = new_debouncer(Duration::from_secs(4), None, tx).ok();
        let svc = Arc::new(Self {
            enabled: enabled.clone(),
            targets: targets.clone(),
            debouncer: Mutex::new(debouncer),
        });

        // 1. Debounced folder-write backup consumer
        let v_watch = vault.clone();
        let e_watch = enabled.clone();
        let t_watch = targets.clone();
        thread::spawn(move || {
            while let Ok(res) = rx.recv() {
                if !e_watch.load(Ordering::Relaxed) {
                    continue;
                }
                let Ok(events) = res else {
                    continue;
                };
                let snapshot_targets = t_watch.lock().map(|g| g.clone()).unwrap_or_default();
                let mut backed_ids = HashSet::new();
                for ev in events {
                    for path in &ev.paths {
                        if let Some(target) = match_target_for_path(path, &snapshot_targets)
                            && backed_ids.insert(target.game_id.clone())
                        {
                            let _ = backup_target_once(
                                &v_watch,
                                target,
                                "Auto backup after save write settled",
                            );
                        }
                    }
                }
            }
        });

        // 2. Game-process exit monitor (`sysinfo`)
        let v_proc = vault;
        let e_proc = enabled;
        let t_proc = targets;
        thread::spawn(move || {
            let mut sys = System::new();
            let mut prev_running = HashSet::new();
            loop {
                thread::sleep(Duration::from_secs(5));
                if !e_proc.load(Ordering::Relaxed) {
                    prev_running.clear();
                    continue;
                }
                sys.refresh_processes(ProcessesToUpdate::All, true);
                let current: HashSet<String> = sys
                    .processes()
                    .values()
                    .map(|p| p.name().to_string_lossy().to_ascii_lowercase())
                    .collect();
                let snapshot_targets = t_proc.lock().map(|g| g.clone()).unwrap_or_default();
                let exited = detect_exited_targets(&mut prev_running, &current, &snapshot_targets);
                for target in exited {
                    let _ = backup_target_once(&v_proc, &target, "Auto backup on game exit");
                }
            }
        });

        svc
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    pub fn update_targets(&self, new_targets: Vec<WatchedSaveTarget>) {
        if let Ok(mut guard) = self.targets.lock() {
            *guard = new_targets.clone();
        }
        if let Ok(mut deb_guard) = self.debouncer.lock()
            && let Some(ref mut deb) = *deb_guard
        {
            for t in &new_targets {
                if t.save_root.is_dir() {
                    let _ = deb.watch(&t.save_root, RecursiveMode::Recursive);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_game_exit_and_backups_after_write_settles() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = Vault::open(tmp.path().join("vault")).unwrap();
        let save_dir = tmp.path().join("save");
        std::fs::create_dir_all(&save_dir).unwrap();
        std::fs::write(save_dir.join("slot0.sav"), b"v1").unwrap();

        let target = WatchedSaveTarget {
            game_id: "rpg".into(),
            game_name: "RPG".into(),
            source_kind: "custom".into(),
            save_root: save_dir.clone(),
            exe_name: Some("rpg.exe".into()),
        };

        let mut prev = HashSet::new();
        let mut cur = HashSet::new();
        cur.insert("rpg.exe".to_string());
        assert!(detect_exited_targets(&mut prev, &cur, std::slice::from_ref(&target)).is_empty());
        assert!(prev.contains("rpg.exe"));

        cur.clear();
        let exited = detect_exited_targets(&mut prev, &cur, std::slice::from_ref(&target));
        assert_eq!(exited.len(), 1);
        assert_eq!(exited[0].game_id, "rpg");

        let sid = backup_target_once(&vault, &exited[0], "Auto backup on game exit")
            .unwrap()
            .expect("should create snapshot on exit");
        assert!(!sid.is_empty());
        assert_eq!(vault.list_snapshots("rpg").unwrap().len(), 1);
    }

    #[test]
    fn debounced_watcher_triggers_backup_on_settled_write() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = Vault::open(tmp.path().join("vault")).unwrap();
        let save_dir = tmp.path().join("save");
        std::fs::create_dir_all(&save_dir).unwrap();

        let (tx, rx) = mpsc::channel::<DebounceEventResult>();
        let mut debouncer = new_debouncer(Duration::from_millis(150), None, tx).unwrap();
        debouncer
            .watch(&save_dir, RecursiveMode::Recursive)
            .unwrap();

        std::fs::write(save_dir.join("auto.sav"), b"settled-save-data").unwrap();
        let events = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("debouncer should emit settled write event")
            .expect("debouncer event ok");
        assert!(!events.is_empty());

        let target = WatchedSaveTarget {
            game_id: "auto_rpg".into(),
            game_name: "Auto RPG".into(),
            source_kind: "custom".into(),
            save_root: save_dir,
            exe_name: None,
        };
        let sid = backup_target_once(&vault, &target, "Auto backup after save write settled")
            .unwrap()
            .expect("should create snapshot after write settles");
        assert!(!sid.is_empty());
    }

    #[test]
    fn phase4_gate_hour_of_play_multiple_restore_points_no_clicks() {
        let tmp = tempfile::tempdir().unwrap();
        let vault = Vault::open(tmp.path().join("vault")).unwrap();
        let save_dir = tmp.path().join("save");
        std::fs::create_dir_all(&save_dir).unwrap();

        let target = WatchedSaveTarget {
            game_id: "elden".into(),
            game_name: "Elden Ring".into(),
            source_kind: "steam".into(),
            save_root: save_dir.clone(),
            exe_name: Some("eldenring.exe".into()),
        };

        // Checkpoint 1: settled write mid-session
        std::fs::write(save_dir.join("ER0000.sl2"), b"hour-play-checkpoint-1").unwrap();
        let s1 = backup_target_once(&vault, &target, "Auto backup after save write settled")
            .unwrap()
            .expect("checkpoint 1");
        std::thread::sleep(std::time::Duration::from_millis(25));

        // Checkpoint 2: second settled write later in the hour
        std::fs::write(save_dir.join("ER0000.sl2"), b"hour-play-checkpoint-2").unwrap();
        let s2 = backup_target_once(&vault, &target, "Auto backup after save write settled")
            .unwrap()
            .expect("checkpoint 2");
        std::thread::sleep(std::time::Duration::from_millis(25));

        // Checkpoint 3: game exits cleanly
        std::fs::write(save_dir.join("ER0000.sl2"), b"hour-play-checkpoint-3").unwrap();
        let mut prev = HashSet::new();
        let mut cur = HashSet::from(["eldenring.exe".to_string()]);
        assert!(detect_exited_targets(&mut prev, &cur, std::slice::from_ref(&target)).is_empty());
        cur.clear();
        let exited = detect_exited_targets(&mut prev, &cur, std::slice::from_ref(&target));
        assert_eq!(exited.len(), 1);
        let s3 = backup_target_once(&vault, &exited[0], "Auto backup on game exit")
            .unwrap()
            .expect("checkpoint 3");

        // All 3 checkpoints exist and are individually restorable
        assert_eq!(vault.list_snapshots("elden").unwrap().len(), 3);
        for (sid, expected) in [
            (&s1, b"hour-play-checkpoint-1".as_slice()),
            (&s2, b"hour-play-checkpoint-2".as_slice()),
            (&s3, b"hour-play-checkpoint-3".as_slice()),
        ] {
            slotone_core::restore_snapshot(&vault, "elden", sid, None, false).unwrap();
            assert_eq!(
                std::fs::read(save_dir.join("ER0000.sl2")).unwrap(),
                expected
            );
        }
    }
}
