//! `Content-Disposition` parsing and file-name sanitising must never panic,
//! and any name they produce must be one safe path component.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ndm_engine::fuzzing::content_disposition_name;

fuzz_target!(|data: &[u8]| {
    let Ok(value) = std::str::from_utf8(data) else {
        return;
    };
    if let Some(name) = content_disposition_name(value) {
        assert!(!name.is_empty());
        assert!(!name.contains(['/', '\\']), "separator in {name:?}");
        assert!(
            !name.chars().any(char::is_control),
            "control char in {name:?}"
        );
        assert!(name != "." && name != "..", "dot name {name:?}");
        assert!(!name.starts_with('.'), "hidden/relative name {name:?}");
        assert!(
            !name.ends_with(['.', ' ']),
            "trailing dot/space in {name:?}"
        );
        assert!(name.len() <= 200, "too long: {}", name.len());
    }
});
