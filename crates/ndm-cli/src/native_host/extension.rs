//! The browser extension itself: carried inside `ndm`, and written where a browser can load it.
//!
//! Chrome and its relatives load it unpacked, from a folder the person picks once and NDM keeps
//! up to date. Chrome on Linux can also take it packed (see [`super::system`]).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use aws_lc_rs::digest;
use serde_json::{Value, json};

/// Folder of the unpacked extension, under NDM's data directory.
const FOLDER: &str = "browser-extension";
/// On Linux it is in the person's home instead, where every file window shows it: Chrome's own
/// there does not take a pasted path, and data directories are hidden.
const VISIBLE_FOLDER: &str = "NDM browser extension";

/// Where the unpacked extension goes.
pub fn folder(data: &Path) -> PathBuf {
    if cfg!(target_os = "linux")
        && let Some(d) = directories::BaseDirs::new()
    {
        return d.home_dir().join(VISIBLE_FOLDER);
    }
    data.join(FOLDER)
}

const BASE_MANIFEST: &str = include_str!("../../../../apps/browser-ext/src/manifest.base.json");

macro_rules! files {
    ($($name:literal),* $(,)?) => {
        &[
            $(($name, include_bytes!(concat!("../../../../apps/browser-ext/src/", $name)).as_slice()),)*
            ("LICENSE", include_bytes!("../../../../LICENSE").as_slice()),
        ]
    };
}

/// Every file but the manifest. A test compares this with `apps/browser-ext/src`.
const FILES: &[(&str, &[u8])] = files![
    "background.js",
    "fonts/Geist-Medium.ttf",
    "fonts/Geist-Regular.ttf",
    "fonts/GeistMono-Regular.ttf",
    "fonts/OFL.txt",
    "icons/ndm-128.png",
    "icons/ndm-16.png",
    "icons/ndm-32.png",
    "icons/ndm-48.png",
    "lib/finder.js",
    "lib/host.js",
    "lib/logic.js",
    "lib/store.js",
    "lib/videos.js",
    "options/options.css",
    "options/options.html",
    "options/options.js",
    "popup/popup.css",
    "popup/popup.html",
    "popup/popup.js",
    "ui.css",
];

/// The extension's version: NDM's, so that it rises with every release. Browsers take numbers only.
pub fn version() -> &'static str {
    let v = env!("CARGO_PKG_VERSION");
    v.split(['-', '+']).next().unwrap_or(v)
}

/// The manifest for Chrome and its relatives, as `build.mjs` makes it. `keyed`: with the
/// development key, which gives an unpacked copy the same id everywhere; a packed one has its own.
fn manifest(keyed: bool) -> Result<Value> {
    let mut m: Value =
        serde_json::from_str(BASE_MANIFEST).context("the extension's manifest is not valid")?;
    m["version"] = json!(version());
    m["minimum_chrome_version"] = json!("116");
    if !keyed && let Some(o) = m.as_object_mut() {
        o.remove("key");
    }
    Ok(m)
}

/// All files with their paths inside the extension.
pub fn files(keyed: bool) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let mut all = vec![(
        "manifest.json",
        serde_json::to_vec_pretty(&manifest(keyed)?)?,
    )];
    all.extend(FILES.iter().map(|(n, b)| (*n, b.to_vec())));
    Ok(all)
}

/// Short name for what the extension contains, whatever its version: twelve hex digits.
pub fn content_id() -> String {
    let mut h = digest::Context::new(&digest::SHA256);
    for (name, bytes) in FILES
        .iter()
        .copied()
        .chain([("manifest.json", BASE_MANIFEST.as_bytes())])
    {
        h.update(name.as_bytes());
        h.update(&(bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    h.finish().as_ref()[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Write the unpacked extension into `dir`: only files that differ, each in one step, since a
/// browser may be reading them. Nothing is deleted.
pub fn write_folder(dir: &Path) -> Result<()> {
    for (name, bytes) in files(true)? {
        let file = dir.join(name);
        if std::fs::read(&file).is_ok_and(|old| old == bytes) {
            continue;
        }
        let parent = file.parent().unwrap_or(dir);
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        let mut tmp = file.clone().into_os_string();
        tmp.push(".new");
        std::fs::write(&tmp, &bytes)
            .and_then(|()| std::fs::rename(&tmp, &file))
            .with_context(|| format!("writing {}", file.display()))?;
    }
    Ok(())
}

/// Delete what [`write_folder`] wrote, and the folders that are empty then.
pub fn remove_folder(dir: &Path) {
    if !dir.join("manifest.json").is_file() {
        return;
    }
    let mut folders = std::collections::BTreeSet::from([dir.to_path_buf()]);
    for name in FILES.iter().map(|(n, _)| *n).chain(["manifest.json"]) {
        let file = dir.join(name);
        let _ = std::fs::remove_file(&file);
        folders.extend(file.parent().map(Path::to_path_buf));
    }
    // The inner ones first.
    for f in folders.iter().rev() {
        let _ = std::fs::remove_dir(f);
    }
}

/// Bring a folder written earlier up to date; one that isn't there stays away.
pub fn refresh_folder(dir: &Path) {
    if dir.join("manifest.json").is_file()
        && let Err(e) = write_folder(dir)
    {
        tracing::warn!("couldn't update the browser extension: {e:#}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn walk(dir: &Path, root: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).expect("dir") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                let rel = p.strip_prefix(root).expect("inside");
                let parts: Vec<_> = rel.iter().map(|c| c.to_string_lossy()).collect();
                out.push(parts.join("/"));
            }
        }
    }

    #[test]
    fn every_file_of_the_extension_is_carried() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/browser-ext/src");
        let mut there = Vec::new();
        walk(&src, &src, &mut there);
        there.retain(|n| n != "manifest.base.json");
        there.extend(["LICENSE".to_owned(), "manifest.json".to_owned()]);
        there.sort();
        let mut ours: Vec<_> = files(true)
            .expect("files")
            .into_iter()
            .map(|(n, _)| n.to_owned())
            .collect();
        ours.sort();
        assert_eq!(ours, there);
    }

    #[test]
    fn the_manifest_is_the_one_build_mjs_makes_but_for_the_version() {
        let m = manifest(true).expect("manifest");
        let mut want: Value = serde_json::from_str(BASE_MANIFEST).expect("json");
        want["minimum_chrome_version"] = json!("116");
        want["version"] = json!(version());
        assert_eq!(m, want);
        let build = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/browser-ext/build.mjs"),
        )
        .expect("build.mjs");
        assert!(build.contains(r#"m.minimum_chrome_version = "116";"#));
        assert!(manifest(false).expect("manifest").get("key").is_none());
        assert!(
            version()
                .split('.')
                .all(|n| n.parse::<u16>().is_ok_and(|n| n.to_string().len() <= 5))
        );
    }

    #[test]
    fn a_folder_is_written_and_only_an_existing_one_is_refreshed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join(FOLDER);
        refresh_folder(&dir);
        assert!(!dir.exists());
        write_folder(&dir).expect("write");
        let popup = dir.join("popup/popup.js");
        std::fs::write(&popup, "old").expect("write");
        std::fs::write(dir.join("mine.txt"), "x").expect("write");
        refresh_folder(&dir);
        assert!(std::fs::read(&popup).expect("read").len() > 1000);
        assert!(dir.join("mine.txt").exists());
        assert!(!dir.join("popup/popup.js.new").exists());
        remove_folder(&dir);
        let left: Vec<_> = std::fs::read_dir(&dir).expect("dir").collect();
        assert_eq!(left.len(), 1, "only what isn't ours stays");
        std::fs::remove_file(dir.join("mine.txt")).expect("remove");
        write_folder(&dir).expect("write");
        remove_folder(&dir);
        assert!(!dir.exists());
    }
}
