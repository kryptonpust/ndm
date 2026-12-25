//! `Content-Range` parsing must never panic, and what it accepts must be
//! internally consistent and survive a format/parse round trip.
#![no_main]

use libfuzzer_sys::fuzz_target;
use ndm_engine::fuzzing::{content_range, unsatisfied_range};

fuzz_target!(|data: &[u8]| {
    let Ok(value) = std::str::from_utf8(data) else {
        return;
    };
    if let Some((first, last, total)) = content_range(value) {
        assert!(first <= last);
        let again = match total {
            Some(t) => format!("bytes {first}-{last}/{t}"),
            None => format!("bytes {first}-{last}/*"),
        };
        assert_eq!(content_range(&again), Some((first, last, total)));
    }
    let _ = unsatisfied_range(value);
});
