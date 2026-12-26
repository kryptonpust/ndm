//! `ndm native-host install|uninstall`: the browsers' native messaging
//! manifests (per user, never system wide) and the launcher they point to.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use ndm_install::start::{self, LAUNCHER_DIR, LAUNCHER_NAME, Start, sh_quote};
use serde_json::json;

use super::{InstallArgs, UninstallArgs, extension, system};
use crate::{Cli, absolute};

/// The host's name; the extension passes it to `connectNative`.
pub const HOST_NAME: &str = "dev.ndm.native_host";

/// Id of the development build of the extension. It follows from the public
/// key in `apps/browser-ext/src/manifest.base.json` (`key`), so an unpacked
/// copy keeps this id on every machine. The store build gets its own key and
/// id: add it to [`CHROME_IDS`] (and replace `key` in the manifest) when it exists.
pub const CHROME_DEV_ID: &str = "kkmpcpgonjhbkbhmjaeeebllklbjbned";
/// Chrome-family extension ids this host serves.
pub const CHROME_IDS: &[&str] = &[CHROME_DEV_ID];
/// Add-on id of the Firefox build (`browser_specific_settings.gecko.id`).
pub const FIREFOX_ID: &str = "capture@ndm.dev";

/// Browsers the host can be installed for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Browser {
    /// Google Chrome.
    Chrome,
    /// Chromium.
    Chromium,
    /// Microsoft Edge.
    Edge,
    /// Brave.
    Brave,
    /// Mozilla Firefox.
    Firefox,
}

const ALL: [Browser; 5] = [
    Browser::Chrome,
    Browser::Chromium,
    Browser::Edge,
    Browser::Brave,
    Browser::Firefox,
];

impl Browser {
    fn is_firefox(self) -> bool {
        self == Browser::Firefox
    }

    /// How it is called on the command line and by the extension.
    fn key(self) -> &'static str {
        match self {
            Browser::Chrome => "chrome",
            Browser::Chromium => "chromium",
            Browser::Edge => "edge",
            Browser::Brave => "brave",
            Browser::Firefox => "firefox",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Browser::Chrome => "Chrome",
            Browser::Chromium => "Chromium",
            Browser::Edge => "Edge",
            Browser::Brave => "Brave",
            Browser::Firefox => "Firefox",
        }
    }
}

/// Operating systems with their own manifest locations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Mac,
    Windows,
}

impl Os {
    fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Mac
        } else {
            Os::Linux
        }
    }
}

/// The browser's own directory above its `NativeMessagingHosts` folder; when
/// it exists the browser has been used by this person.
fn profile_root(os: Os, b: Browser, home: &Path) -> Option<PathBuf> {
    let rel: &str = match (os, b) {
        (Os::Windows, _) => return None,
        (Os::Linux, Browser::Chrome) => ".config/google-chrome",
        (Os::Linux, Browser::Chromium) => ".config/chromium",
        (Os::Linux, Browser::Edge) => ".config/microsoft-edge",
        (Os::Linux, Browser::Brave) => ".config/BraveSoftware/Brave-Browser",
        (Os::Linux, Browser::Firefox) => ".mozilla",
        (Os::Mac, Browser::Chrome) => "Library/Application Support/Google/Chrome",
        (Os::Mac, Browser::Chromium) => "Library/Application Support/Chromium",
        (Os::Mac, Browser::Edge) => "Library/Application Support/Microsoft Edge",
        (Os::Mac, Browser::Brave) => "Library/Application Support/BraveSoftware/Brave-Browser",
        (Os::Mac, Browser::Firefox) => "Library/Application Support/Mozilla",
    };
    Some(home.join(rel))
}

/// Where the browser looks for per-user native messaging manifests (not on Windows: the registry points to a file).
pub fn manifest_dir(os: Os, b: Browser, home: &Path) -> Option<PathBuf> {
    let root = profile_root(os, b, home)?;
    Some(match (os, b) {
        (Os::Linux, Browser::Firefox) => root.join("native-messaging-hosts"),
        _ => root.join("NativeMessagingHosts"),
    })
}

/// Registry key (under `HKEY_CURRENT_USER`) whose default value is the manifest's path.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn registry_key(b: Browser) -> String {
    let vendor = match b {
        Browser::Chrome => r"Google\Chrome",
        Browser::Chromium => "Chromium",
        Browser::Edge => r"Microsoft\Edge",
        Browser::Brave => r"BraveSoftware\Brave-Browser",
        Browser::Firefox => "Mozilla",
    };
    format!(r"Software\{vendor}\NativeMessagingHosts\{HOST_NAME}")
}

/// The manifest the browser reads.
pub fn manifest_json(b: Browser, launcher: &Path, extra_ids: &[String]) -> serde_json::Value {
    let mut m = json!({
        "name": HOST_NAME,
        "description": "NDM download manager: hands browser downloads to NDM",
        "path": launcher,
        "type": "stdio",
    });
    if b.is_firefox() {
        m["allowed_extensions"] = json!([FIREFOX_ID]);
    } else {
        let origins: Vec<String> = CHROME_IDS
            .iter()
            .map(|s| (*s).to_owned())
            .chain(extra_ids.iter().cloned())
            .map(|id| format!("chrome-extension://{id}/"))
            .collect();
        m["allowed_origins"] = json!(origins);
    }
    m
}

/// Whether `origin` (as Chrome passes it, `chrome-extension://<id>/`) is ours.
pub fn origin_allowed(origin: &str, extra_ids: &[String]) -> bool {
    CHROME_IDS
        .iter()
        .copied()
        .chain(extra_ids.iter().map(String::as_str))
        .any(|id| origin == format!("chrome-extension://{id}/"))
}

pub(super) fn valid_chrome_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// The launcher the manifest points at: browsers run it without arguments
/// (plus their own), so it carries ours.
pub fn launcher_script(os: Os, ndm: &Start, home: Option<&Path>, extra_ids: &[String]) -> String {
    let exe = ndm.program.display().to_string();
    let home = home.map(|h| h.display().to_string());
    if os == Os::Windows {
        let mut line = format!("\"{exe}\"");
        for a in ndm.args {
            line.push_str(&format!(" {a}"));
        }
        if let Some(h) = &home {
            line.push_str(&format!(" --home \"{h}\""));
        }
        line.push_str(" native-host run");
        for id in extra_ids {
            line.push_str(&format!(" --extension-id {id}"));
        }
        return format!("@echo off\r\n{line} %*\r\n");
    }
    let mut line = format!("exec {}", sh_quote(&exe));
    for a in ndm.args {
        line.push_str(&format!(" {a}"));
    }
    if let Some(h) = &home {
        line.push_str(&format!(" --home {}", sh_quote(h)));
    }
    line.push_str(" native-host run");
    for id in extra_ids {
        line.push_str(&format!(" --extension-id {}", sh_quote(id)));
    }
    format!("#!/bin/sh\n{line} \"$@\"\n")
}

/// Where NDM keeps its own files.
pub fn data_dir(cli: &Cli) -> Result<PathBuf> {
    if let Some(h) = &cli.home {
        return absolute(h);
    }
    directories::ProjectDirs::from("dev", "ndm", "ndm")
        .map(|d| d.data_local_dir().to_path_buf())
        .context("cannot determine the per-user data directory; pass --home")
}

fn launcher_dir(cli: &Cli) -> Result<PathBuf> {
    Ok(data_dir(cli)?.join(LAUNCHER_DIR))
}

/// The file that says the extension of this browser has reached NDM.
fn heard_file(data: &Path, b: Browser) -> PathBuf {
    data.join(LAUNCHER_DIR).join(format!("heard-{}", b.key()))
}

/// The extension of this browser has reached NDM.
pub fn note_heard(data: &Path, b: Browser) -> std::io::Result<()> {
    let file = heard_file(data, b);
    if file.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(data.join(LAUNCHER_DIR))?;
    std::fs::write(file, extension::version())
}

/// The manifest of this browser as `install` writes it for this person.
fn manifest_file(os: Os, b: Browser, home: &Path, launchers: &Path) -> PathBuf {
    match manifest_dir(os, b, home) {
        Some(d) => d.join(format!("{HOST_NAME}.json")),
        None => launchers.join(format!(
            "{HOST_NAME}.{}.json",
            if b.is_firefox() { "firefox" } else { "chrome" }
        )),
    }
}

fn launcher_name(os: Os) -> String {
    if os == Os::Windows {
        format!("{LAUNCHER_NAME}.cmd")
    } else {
        LAUNCHER_NAME.to_owned()
    }
}

fn user_home() -> Result<PathBuf> {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().to_path_buf())
        .context("cannot determine your home directory")
}

fn choose(args: &[Browser], os: Os, home: &Path, detect: bool) -> Vec<Browser> {
    if !args.is_empty() {
        return args.to_vec();
    }
    ALL.iter()
        .copied()
        .filter(|b| {
            !detect || os == Os::Windows || profile_root(os, *b, home).is_some_and(|r| r.exists())
        })
        .collect()
}

pub fn install(cli: &Cli, args: &InstallArgs) -> Result<ExitCode> {
    let os = Os::current();
    for id in &args.extension_id {
        if !valid_chrome_id(id) {
            bail!("{id:?} is not an extension id (32 letters, a to p)");
        }
    }
    if args.dir.is_some() && args.browser.len() != 1 {
        bail!("--dir needs exactly one --browser");
    }
    let home = user_home()?;
    let browsers = choose(&args.browser, os, &home, true);
    if browsers.is_empty() {
        println!(
            "No supported browser found. Run again with --browser chrome|chromium|edge|brave|firefox."
        );
        return Ok(ExitCode::FAILURE);
    }

    let dir = launcher_dir(cli)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let exe = std::env::current_exe().context("locating the ndm executable")?;
    let ndm = start::how_to_start(&exe);
    let ndm_home = cli.home.as_deref().map(absolute).transpose()?;
    let launcher = dir.join(launcher_name(os));
    // All browsers share the launcher, so it always knows the one in Chrome's own folder.
    let mut extra_ids = args.extension_id.clone();
    if let Some(i) = system::installed().filter(|i| !extra_ids.contains(&i.id)) {
        extra_ids.push(i.id);
    }
    std::fs::write(
        &launcher,
        launcher_script(os, &ndm, ndm_home.as_deref(), &extra_ids),
    )
    .with_context(|| format!("writing {}", launcher.display()))?;
    make_executable(&launcher)?;

    for b in browsers {
        let manifest = manifest_json(b, &launcher, &extra_ids);
        let text = serde_json::to_string_pretty(&manifest)? + "\n";
        let target = match &args.dir {
            Some(d) => d.join(format!("{HOST_NAME}.json")),
            None => manifest_file(os, b, &home, &dir),
        };
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        std::fs::write(&target, text).with_context(|| format!("writing {}", target.display()))?;
        if args.dir.is_none() {
            register(b, &target)?;
        }
        println!("{}: {}", b.name(), target.display());
    }
    println!("Done. Restart the browser if it was open.");
    Ok(ExitCode::SUCCESS)
}

pub fn uninstall(cli: &Cli, args: &UninstallArgs) -> Result<ExitCode> {
    let os = Os::current();
    if args.dir.is_some() && args.browser.len() != 1 {
        bail!("--dir needs exactly one --browser");
    }
    let home = user_home()?;
    let dir = launcher_dir(cli)?;
    let mut removed = 0;
    for b in choose(&args.browser, os, &home, false) {
        let file = match &args.dir {
            Some(d) => d.join(format!("{HOST_NAME}.json")),
            None => manifest_file(os, b, &home, &dir),
        };
        if std::fs::remove_file(&file).is_ok() {
            println!("removed {}", file.display());
            removed += 1;
        }
        if args.dir.is_none() {
            unregister(b);
            let _ = std::fs::remove_file(heard_file(&data_dir(cli)?, b));
        }
    }
    // The other browsers' manifests point to the same launcher.
    let used = ALL
        .iter()
        .any(|b| manifest_file(os, *b, &home, &dir).exists());
    if args.dir.is_none() && !used {
        let _ = std::fs::remove_file(dir.join(launcher_name(os)));
        let _ = std::fs::remove_dir(&dir);
    }
    if removed == 0 {
        println!("Nothing was installed.");
    }
    Ok(ExitCode::SUCCESS)
}

/// Exit code when the person closed the password question: nothing was changed.
pub const CANCELLED: u8 = 10;

fn helper(b: Browser) -> InstallArgs {
    InstallArgs {
        browser: vec![b],
        dir: None,
        extension_id: Vec::new(),
    }
}

/// `ndm native-host add-extension`: the extension and the helper it needs.
pub fn add_extension(cli: &Cli, b: Browser) -> Result<ExitCode> {
    let data = data_dir(cli)?;
    let dir = data.join(LAUNCHER_DIR);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    if b == Browser::Chrome && system::possible() {
        // An update replaces one that is connected already: nothing to wait for.
        let fresh = system::installed().is_none();
        match system::add(&dir.join("chrome-key")) {
            Ok(()) => {
                if fresh {
                    let _ = std::fs::remove_file(heard_file(&data, b));
                }
                let _ = install(cli, &helper(b))?;
                println!("Close Chrome completely and open it again: NDM is in its toolbar.");
                return Ok(ExitCode::SUCCESS);
            }
            Err(system::Refused::Cancelled) => {
                eprintln!("Nothing was changed.");
                return Ok(ExitCode::from(CANCELLED));
            }
            Err(system::Refused::Failed(e)) => {
                eprintln!(
                    "Chrome couldn't be given the extension ({e:#}). It can be added by hand."
                );
            }
        }
    }
    let _ = std::fs::remove_file(heard_file(&data, b));
    let _ = install(cli, &helper(b))?;
    if b.is_firefox() {
        println!("Firefox keeps only extensions that Mozilla has signed, and NDM's isn't yet.");
        return Ok(ExitCode::SUCCESS);
    }
    let folder = extension::folder(&data);
    extension::write_folder(&folder)?;
    println!(
        "In {}, open {}, turn on Developer mode, click \"Load unpacked\" and choose {}",
        b.name(),
        extensions_page(b),
        folder.display()
    );
    Ok(ExitCode::SUCCESS)
}

/// `ndm native-host remove-extension`.
pub fn remove_extension(cli: &Cli, b: Browser) -> Result<ExitCode> {
    if b == Browser::Chrome && system::installed().is_some() {
        match system::remove() {
            Ok(()) => {}
            Err(system::Refused::Cancelled) => {
                eprintln!("Nothing was changed.");
                return Ok(ExitCode::from(CANCELLED));
            }
            Err(system::Refused::Failed(e)) => return Err(e),
        }
    }
    let done = uninstall(
        cli,
        &UninstallArgs {
            browser: vec![b],
            dir: None,
        },
    )?;
    let data = data_dir(cli)?;
    let (home, dir) = (user_home()?, data.join(LAUNCHER_DIR));
    let others = ALL
        .iter()
        .any(|o| !o.is_firefox() && manifest_file(Os::current(), *o, &home, &dir).exists());
    if !others {
        extension::remove_folder(&extension::folder(&data));
    }
    Ok(done)
}

fn extensions_page(b: Browser) -> &'static str {
    match b {
        Browser::Edge => "edge://extensions",
        Browser::Brave => "brave://extensions",
        Browser::Firefox => "about:addons",
        Browser::Chrome | Browser::Chromium => "chrome://extensions",
    }
}

/// How far one browser is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Standing {
    /// The helper is registered and its program is there.
    helper: bool,
    /// The extension has reached NDM since it was set up.
    heard: bool,
    /// It is in Chrome's own folder.
    in_chrome: bool,
    /// The unpacked folder is there.
    folder: bool,
}

/// `none`, `restart` (Chrome takes it at its next start), `steps` (to be loaded by hand),
/// `helper` (Firefox: nothing more can be done yet) or `connected`.
fn state(b: Browser, s: Standing) -> &'static str {
    match s {
        Standing { helper: false, .. } => "none",
        Standing { heard: true, .. } => "connected",
        _ if b.is_firefox() => "helper",
        Standing {
            in_chrome: true, ..
        } => "restart",
        Standing { folder: true, .. } => "steps",
        _ => "none",
    }
}

/// `ndm native-host status`.
pub fn status(cli: &Cli) -> Result<ExitCode> {
    let os = Os::current();
    let home = user_home()?;
    let data = data_dir(cli)?;
    let dir = data.join(LAUNCHER_DIR);
    let folder = extension::folder(&data);
    let in_chrome = system::installed();
    for b in ALL {
        let helper = works(&manifest_file(os, b, &home, &dir));
        let mine = in_chrome.as_ref().filter(|_| b == Browser::Chrome);
        let standing = Standing {
            helper,
            heard: heard_file(&data, b).exists(),
            in_chrome: mine.is_some(),
            folder: folder.join("manifest.json").is_file(),
        };
        println!(
            "{}",
            json!({
                "browser": b.key(),
                "name": b.name(),
                "detected": os == Os::Windows
                    || (b == Browser::Chrome && system::possible())
                    || profile_root(os, b, &home).is_some_and(|r| r.exists()),
                "installed": helper,
                "one_click": b == Browser::Chrome && system::possible(),
                "state": state(b, standing),
                "update": helper && mine.is_some_and(system::Installed::outdated),
                "folder": folder,
                "page": extensions_page(b),
            })
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// A manifest whose launcher, and the program that one starts, are still there.
/// The browser can reach nothing otherwise, so it does not count as installed.
fn works(manifest: &Path) -> bool {
    let launcher = std::fs::read_to_string(manifest)
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|m| m["path"].as_str().map(PathBuf::from));
    let Some(text) = launcher.and_then(|l| std::fs::read_to_string(l).ok()) else {
        return false;
    };
    start::launcher_program(&text).is_none_or(|p| !start::needs_repair(&p, &start::exists))
}

#[cfg(unix)]
fn make_executable(p: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("making {} executable", p.display()))
}

#[cfg(not(unix))]
fn make_executable(_p: &Path) -> Result<()> {
    Ok(())
}

/// Windows: point the browser's registry key at the manifest. Elsewhere the
/// manifest's location is the registration.
#[cfg(windows)]
fn register(b: Browser, manifest: &Path) -> Result<()> {
    let key = format!(r"HKCU\{}", registry_key(b));
    let status = std::process::Command::new("reg")
        .args(["add", &key, "/ve", "/t", "REG_SZ", "/d"])
        .arg(manifest)
        .arg("/f")
        .stdout(std::process::Stdio::null())
        .status()
        .context("running reg.exe")?;
    if !status.success() {
        bail!("reg.exe could not write {key}");
    }
    Ok(())
}

#[cfg(not(windows))]
fn register(_b: Browser, _manifest: &Path) -> Result<()> {
    Ok(())
}

#[cfg(windows)]
fn unregister(b: Browser) {
    let _ = std::process::Command::new("reg")
        .args(["delete", &format!(r"HKCU\{}", registry_key(b)), "/f"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

#[cfg(not(windows))]
fn unregister(_b: Browser) {}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use sha2::{Digest, Sha256};

    use super::*;

    fn unbase64(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let (mut acc, mut bits) = (0u32, 0);
        for c in s.bytes().filter(|c| *c != b'=') {
            let v = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => panic!("not base64"),
            };
            acc = (acc << 6) | u32::from(v);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
                acc &= (1 << bits) - 1;
            }
        }
        out
    }

    /// Chrome derives an extension's id from its public key: SHA-256, first 16
    /// bytes, each hex digit mapped to a..p.
    fn chrome_id(key_b64: &str) -> String {
        let digest = Sha256::digest(unbase64(key_b64));
        digest[..16]
            .iter()
            .flat_map(|b| [b >> 4, b & 15])
            .map(|n| char::from(b'a' + n))
            .collect()
    }

    #[test]
    fn the_dev_id_follows_from_the_key_in_the_extension_manifest() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../apps/browser-ext/src/manifest.base.json");
        let text = std::fs::read_to_string(&path).expect("extension manifest");
        let v: serde_json::Value = serde_json::from_str(&text).expect("json");
        let key = v["key"].as_str().expect("a key in the manifest");
        assert_eq!(chrome_id(key), CHROME_DEV_ID);
        assert!(valid_chrome_id(CHROME_DEV_ID));
        // a known pair from Chrome's documentation of the algorithm is not available
        // offline; the derivation above is the documented one.
    }

    #[test]
    fn manifests_name_only_our_extensions() {
        let l = Path::new("/x/ndm-native-host");
        let c = manifest_json(Browser::Chrome, l, &["a".repeat(32)]);
        assert_eq!(c["name"], HOST_NAME);
        assert_eq!(c["path"], "/x/ndm-native-host");
        assert_eq!(c["type"], "stdio");
        assert_eq!(
            c["allowed_origins"],
            json!([
                format!("chrome-extension://{CHROME_DEV_ID}/"),
                format!("chrome-extension://{}/", "a".repeat(32))
            ])
        );
        assert!(c.get("allowed_extensions").is_none());
        let f = manifest_json(Browser::Firefox, l, &[]);
        assert_eq!(f["allowed_extensions"], json!([FIREFOX_ID]));
        assert!(f.get("allowed_origins").is_none());
        assert!(origin_allowed(
            &format!("chrome-extension://{CHROME_DEV_ID}/"),
            &[]
        ));
        assert!(!origin_allowed(
            "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/",
            &[]
        ));
    }

    #[test]
    fn per_user_locations_on_each_system() {
        let h = Path::new("/home/u");
        let d = |os, b| manifest_dir(os, b, h).expect("dir");
        assert_eq!(
            d(Os::Linux, Browser::Chrome),
            Path::new("/home/u/.config/google-chrome/NativeMessagingHosts")
        );
        assert_eq!(
            d(Os::Linux, Browser::Firefox),
            Path::new("/home/u/.mozilla/native-messaging-hosts")
        );
        assert_eq!(
            d(Os::Mac, Browser::Edge),
            Path::new("/home/u/Library/Application Support/Microsoft Edge/NativeMessagingHosts")
        );
        assert_eq!(
            d(Os::Mac, Browser::Firefox),
            Path::new("/home/u/Library/Application Support/Mozilla/NativeMessagingHosts")
        );
        assert!(manifest_dir(Os::Windows, Browser::Chrome, h).is_none());
        assert_eq!(
            registry_key(Browser::Chrome),
            r"Software\Google\Chrome\NativeMessagingHosts\dev.ndm.native_host"
        );
        assert_eq!(
            registry_key(Browser::Firefox),
            r"Software\Mozilla\NativeMessagingHosts\dev.ndm.native_host"
        );
    }

    #[test]
    fn the_launcher_quotes_its_paths() {
        let at = |p: &str, args| Start {
            program: p.into(),
            args,
        };
        let s = launcher_script(
            Os::Linux,
            &at("/opt/it's/ndm", &[]),
            Some(Path::new("/tmp/h h")),
            &[],
        );
        assert_eq!(
            s,
            "#!/bin/sh\nexec '/opt/it'\\''s/ndm' --home '/tmp/h h' native-host run \"$@\"\n"
        );
        // In an AppImage `--cli` comes first, and healing reads what we write.
        let image = at("/a b/NDM.AppImage", &["--cli"]);
        let a = launcher_script(Os::Linux, &image, Some(Path::new("/h")), &[]);
        assert_eq!(
            a,
            "#!/bin/sh\nexec '/a b/NDM.AppImage' --cli --home '/h' native-host run \"$@\"\n"
        );
        assert_eq!(start::launcher_program(&a), Some(image.program.clone()));
        let w = launcher_script(Os::Windows, &at(r"C:\ndm.exe", &[]), None, &[]);
        assert_eq!(w, "@echo off\r\n\"C:\\ndm.exe\" native-host run %*\r\n");
    }

    #[test]
    fn what_settings_says_about_a_browser() {
        let new = Standing {
            helper: true,
            heard: false,
            in_chrome: false,
            folder: false,
        };
        let c = Browser::Chrome;
        assert_eq!(state(c, new), "none", "a helper alone does nothing");
        let steps = Standing {
            folder: true,
            ..new
        };
        assert_eq!(state(c, steps), "steps");
        let system = Standing {
            in_chrome: true,
            ..steps
        };
        assert_eq!(state(c, system), "restart");
        let heard = Standing {
            heard: true,
            ..system
        };
        assert_eq!(state(c, heard), "connected");
        let broken = Standing {
            helper: false,
            ..heard
        };
        assert_eq!(state(c, broken), "none");
        assert_eq!(state(Browser::Firefox, steps), "helper");
    }

    #[test]
    fn install_and_uninstall_into_a_throwaway_directory() {
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("ndmhome");
        let profile = tmp.path().join("profile/NativeMessagingHosts");
        let run = |args: &[&str]| {
            let mut v = vec!["ndm", "--home", home.to_str().expect("utf8"), "native-host"];
            v.extend_from_slice(args);
            let cli = Cli::parse_from(v);
            match &cli.command {
                crate::Command::NativeHost { cmd } => match cmd {
                    super::super::NativeHostCmd::Install(a) => install(&cli, a),
                    super::super::NativeHostCmd::Uninstall(a) => uninstall(&cli, a),
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            }
            .expect("command")
        };
        let dir = profile.to_str().expect("utf8");
        let _ = run(&["install", "--browser", "chromium", "--dir", dir]);
        let manifest = profile.join(format!("{HOST_NAME}.json"));
        let m: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest).expect("manifest"))
                .expect("json");
        let launcher = PathBuf::from(m["path"].as_str().expect("path"));
        assert!(
            launcher.starts_with(home.join("native-host")),
            "{launcher:?}"
        );
        let script = std::fs::read_to_string(&launcher).expect("launcher");
        assert!(script.contains("native-host run"), "{script}");
        assert!(script.contains("--home"), "{script}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&launcher)
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "launcher is executable");
        }
        let _ = run(&["uninstall", "--browser", "chromium", "--dir", dir]);
        assert!(!manifest.exists());
    }
}
