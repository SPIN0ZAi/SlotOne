#![no_main]

use libfuzzer_sys::fuzz_target;
use slotone_core::SnapshotMeta;
use slotone_core::store::compute_tree_hash;

fuzz_target!(|data: &[u8]| {
    if let Ok(meta) = serde_json::from_slice::<SnapshotMeta>(data) {
        let _ = meta.validate();
        let _ = meta.is_healthy();
        let _ = compute_tree_hash(&meta.files);
    }
});
