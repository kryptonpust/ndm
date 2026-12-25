//! Finished files say that they came from the internet, as those of a browser do: Windows and
//! macOS then warn before such a program is started for the first time. Linux has no such mark.
//! It holds no address. A disk that cannot keep it (FAT, a network folder) is no reason to fail.

use std::path::Path;

/// Mark `files`. On Windows this changes the time a file was last written, so a file that is
/// remembered by that time is marked before.
pub(crate) fn mark(files: &[&Path]) {
    #[cfg(windows)]
    for file in files {
        // Zone 3: the internet. The mark is a second stream of the file.
        let mut stream = file.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        if let Err(e) = std::fs::write(&stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
            tracing::debug!("{} is not marked as downloaded: {e}", file.display());
        }
    }
    #[cfg(target_os = "macos")]
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        // Many at once: a torrent may have thousands of files.
        for some in files.chunks(200) {
            let done = std::process::Command::new("/usr/bin/xattr")
                .args(["-w", "com.apple.quarantine"])
                .arg(format!("0081;{now:08x};NDM;"))
                // An absolute path never looks like an option.
                .args(some.iter().filter_map(|f| std::path::absolute(f).ok()))
                .stdin(std::process::Stdio::null())
                .output();
            if !done.as_ref().is_ok_and(|o| o.status.success()) {
                tracing::debug!("some files are not marked as downloaded: {done:?}");
            }
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = files;
}

#[cfg(all(test, any(windows, target_os = "macos")))]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn a_marked_file_keeps_its_content_and_its_mark_when_it_moves() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a b.part"), dir.path().join("a b.exe"));
        std::fs::write(&a, "content").unwrap();
        super::mark(&[a.as_path()]);
        std::fs::rename(&a, &b).unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"content");
        #[cfg(windows)]
        {
            let mut stream = b.into_os_string();
            stream.push(":Zone.Identifier");
            assert!(
                std::fs::read_to_string(stream)
                    .unwrap()
                    .contains("ZoneId=3")
            );
        }
        #[cfg(target_os = "macos")]
        {
            let out = std::process::Command::new("/usr/bin/xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(&b)
                .output()
                .unwrap();
            assert!(String::from_utf8_lossy(&out.stdout).contains(";NDM;"));
        }
    }
}
