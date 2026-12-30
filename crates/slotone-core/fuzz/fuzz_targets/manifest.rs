#![no_main]

use libfuzzer_sys::fuzz_target;
use slotone_core::parse_ludusavi_manifest_yaml;

fuzz_target!(|data: &[u8]| {
    if let Ok(raw) = std::str::from_utf8(data) {
        let _ = parse_ludusavi_manifest_yaml(raw, Some("windows"), None);
        let _ = parse_ludusavi_manifest_yaml(raw, Some("linux"), Some("steam"));
    }
});
