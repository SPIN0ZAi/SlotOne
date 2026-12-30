#![no_main]

use libfuzzer_sys::fuzz_target;
use slotone_core::{inspect_save_install, normalize_rel_path};
use std::fs;
use tempfile::tempdir;

fuzz_target!(|data: &[u8]| {
    let Ok(dir) = tempdir() else {
        return;
    };
    for ext in ["zip", "7z", "rar"] {
        let path = dir.path().join(format!("fuzz_payload.{ext}"));
        if fs::write(&path, data).is_ok()
            && let Ok(preview) = inspect_save_install(&path, &[], None)
        {
            for cand in preview.candidates {
                for m in cand.file_mappings {
                    assert!(
                        normalize_rel_path(&m.dest_rel).is_ok(),
                        "unsafe dest_rel leaked from fuzzed archive: {}",
                        m.dest_rel
                    );
                }
            }
        }
    }
});
