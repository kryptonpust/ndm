//! Making NDM the program that opens `magnet:` links, `ndm:` links and
//! `.torrent` files, for this user only.
//!
//! Nothing here runs on its own: the desktop app calls [`make_default`] when
//! the person clicks the button in Settings and [`status`] to show what is set.
//!
//! * **Linux:** `xdg-mime default ndm-desktop.desktop ...` (the entry in the
//!   package; if none is installed, a per-user one pointing at the running
//!   program is written to `$XDG_DATA_HOME/applications`). All paths go through
//!   [`Env`] so tests use throwaway directories and never touch the real ones.
//! * **Windows:** per-user keys under `HKEY_CURRENT_USER\Software\Classes`.
//!   Windows 10/11 keep their own "user choice" for file types and links, which
//!   no program may overwrite; the keys make NDM *available* and the system's
//!   own "Default apps" page makes it the default. `status` reports the keys.
//! * **macOS:** the bundle's `Info.plist` declares the types (see
//!   `docs/ndm-scheme.md`); macOS has no per-user registration call for them,
//!   so this module has nothing to do there.

use std::path::{Path, PathBuf};

/// File name of the desktop entry (Linux).
pub const DESKTOP_ID: &str = "ndm-desktop.desktop";

/// What the system currently opens these with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Defaults {
    /// This system lets the app change or show them (false on macOS).
    pub supported: bool,
    /// The program for `magnet:` links, as the system names it.
    pub magnet: Option<String>,
    /// The program for `ndm:` links.
    pub ndm: Option<String>,
    /// The program for `.torrent` files.
    pub torrent: Option<String>,
    /// All three are NDM.
    pub ours: bool,
}

/// Why registering failed. The text names the step and is shown as is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RegisterError(pub String);

/// Where the Linux tools look; tests point all of it at a throwaway directory.
#[derive(Debug, Clone, Default)]
pub struct Env {
    /// `XDG_DATA_HOME` for the tools (None: leave the process's own).
    pub data_home: Option<PathBuf>,
    /// `XDG_CONFIG_HOME` for the tools (None: leave the process's own).
    pub config_home: Option<PathBuf>,
    /// `XDG_DATA_DIRS` for the tools (None: leave the process's own).
    pub data_dirs: Option<String>,
    /// Hide the desktop session from the tools (`XDG_CURRENT_DESKTOP`, ...), so
    /// they use the plain files above instead of a desktop's own settings.
    pub isolated: bool,
}

impl Env {
    /// The real per-user directories (what the person's own session uses).
    pub fn real() -> Env {
        Env::default()
    }

    /// Everything under `root`: nothing of the real session is read or written.
    pub fn throwaway(root: &Path) -> Env {
        Env {
            data_home: Some(root.join("data")),
            config_home: Some(root.join("config")),
            data_dirs: Some(root.join("data").display().to_string()),
            isolated: true,
        }
    }

    #[cfg(unix)]
    fn data_home(&self) -> Option<PathBuf> {
        if let Some(d) = &self.data_home {
            return Some(d.clone());
        }
        if let Some(d) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(d));
        }
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))
    }

    #[cfg(unix)]
    fn all_data_dirs(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.data_home().into_iter().collect();
        let dirs = self
            .data_dirs
            .clone()
            .or_else(|| std::env::var("XDG_DATA_DIRS").ok())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
        v.extend(dirs.split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
        v
    }
}

/// What the system opens these with now.
pub fn status(env: &Env) -> Defaults {
    imp::status(env)
}

/// Make NDM the default for the three, for this user. `exe` is the running
/// `ndm-desktop` (used when no installed desktop entry exists).
pub fn make_default(env: &Env, exe: &Path) -> Result<(), RegisterError> {
    imp::make_default(env, exe)
}

/// Writes the entry that puts NDM among the system's programs, if there is none yet. It names
/// no links or files, so it does not make NDM open any. Says whether it wrote one. (Linux)
#[cfg(unix)]
pub fn add_entry(env: &Env, exe: &Path) -> Result<bool, RegisterError> {
    imp::add_entry(env, exe)
}

/// Puts the icon that [`desktop_entry`] names beside a per-user entry, in each of the sizes
/// given (pixels, PNG). Without it docks and menus show a stand-in. An installed package brings
/// its own entry and icons, so nothing is done where there is no per-user entry. (Linux)
#[cfg(unix)]
pub fn write_icons(env: &Env, icons: &[(u32, &[u8])]) -> std::io::Result<()> {
    let Some(data) = env.data_home() else {
        return Ok(());
    };
    let ours = std::fs::read_to_string(data.join("applications").join(DESKTOP_ID))
        .is_ok_and(|t| t.lines().any(|l| l == "Icon=ndm-desktop"));
    if !ours {
        return Ok(());
    }
    let theme = data.join("icons/hicolor");
    let mut changed = false;
    for (size, png) in icons {
        let dir = theme.join(format!("{size}x{size}/apps"));
        let file = dir.join("ndm-desktop.png");
        if std::fs::read(&file).is_ok_and(|old| old == *png) {
            continue;
        }
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&file, png)?;
        changed = true;
    }
    if changed {
        // Desktops look at this folder's time to see that there is something new.
        std::fs::File::open(&theme)?.set_modified(std::time::SystemTime::now())?;
    }
    Ok(())
}

/// The text of a per-user desktop entry that starts `exe`.
pub fn desktop_entry(exe: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=NDM\nGenericName=Download manager\n\
         Comment=Downloads that people and agents can trust\nExec={} -- %U\nIcon=ndm-desktop\n\
         Terminal=false\nCategories=Network;FileTransfer;\nStartupWMClass=ndm-desktop\n\
         MimeType=x-scheme-handler/magnet;x-scheme-handler/ndm;application/x-bittorrent;\n",
        exec_quote(exe)
    )
}

/// The entry before the person has asked NDM to open links. One that listed them would be used
/// for them at once wherever no other program is set.
pub fn menu_entry(exe: &Path) -> String {
    let full = desktop_entry(exe);
    let kept = full.lines().filter(|l| !l.starts_with("MimeType="));
    kept.map(|l| format!("{l}\n")).collect()
}

/// A path as the Desktop Entry spec wants it in `Exec`: double-quoted, with
/// `"`, `` ` ``, `$` and `\` escaped (and `%` doubled).
fn exec_quote(p: &Path) -> String {
    let mut out = String::from("\"");
    for ch in p.display().to_string().chars() {
        match ch {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '%' => out.push_str("%%"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(unix)]
mod imp {
    use std::process::{Command, Stdio};

    use super::{
        DESKTOP_ID, Defaults, Env, Path, PathBuf, RegisterError, desktop_entry, menu_entry,
    };

    const MAGNET: &str = "x-scheme-handler/magnet";
    const NDM: &str = "x-scheme-handler/ndm";
    const TORRENT: &str = "application/x-bittorrent";

    fn tool(env: &Env, name: &str) -> Command {
        let mut c = Command::new(name);
        c.stdin(Stdio::null());
        if let Some(d) = &env.data_home {
            c.env("XDG_DATA_HOME", d);
        }
        if let Some(d) = &env.config_home {
            c.env("XDG_CONFIG_HOME", d);
        }
        if let Some(d) = &env.data_dirs {
            c.env("XDG_DATA_DIRS", d);
        }
        if env.isolated {
            for k in [
                "XDG_CURRENT_DESKTOP",
                "DESKTOP_SESSION",
                "KDE_FULL_SESSION",
                "GNOME_DESKTOP_SESSION_ID",
                "DBUS_SESSION_BUS_ADDRESS",
            ] {
                c.env_remove(k);
            }
        }
        c
    }

    fn query(env: &Env, mime: &str) -> Option<String> {
        let out = tool(env, "xdg-mime")
            .args(["query", "default", mime])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (!s.is_empty()).then_some(s)
    }

    pub fn status(env: &Env) -> Defaults {
        if cfg!(target_os = "macos") {
            return Defaults::default();
        }
        let magnet = query(env, MAGNET);
        let ndm = query(env, NDM);
        let torrent = query(env, TORRENT);
        let ours = [&magnet, &ndm, &torrent]
            .iter()
            .all(|d| d.as_deref() == Some(DESKTOP_ID));
        Defaults {
            supported: true,
            magnet,
            ndm,
            torrent,
            ours,
        }
    }

    fn entry_installed(env: &Env) -> bool {
        env.all_data_dirs()
            .iter()
            .any(|d| d.join("applications").join(DESKTOP_ID).is_file())
    }

    pub fn add_entry(env: &Env, exe: &Path) -> Result<bool, RegisterError> {
        if entry_installed(env) {
            return Ok(false);
        }
        write_entry(env, &menu_entry(exe))?;
        Ok(true)
    }

    fn write_entry(env: &Env, text: &str) -> Result<(), RegisterError> {
        let dir = env
            .data_home()
            .ok_or_else(|| RegisterError("Couldn't find your data folder.".into()))?
            .join("applications");
        std::fs::create_dir_all(&dir)
            .map_err(|e| RegisterError(format!("Couldn't create {}: {e}", dir.display())))?;
        let file = dir.join(DESKTOP_ID);
        std::fs::write(&file, text)
            .map_err(|e| RegisterError(format!("Couldn't write {}: {e}", file.display())))?;
        // Best effort: some desktops want their cache refreshed to see the new entry.
        let _ = tool(env, "update-desktop-database")
            .arg(&dir)
            .stderr(Stdio::null())
            .status();
        Ok(())
    }

    pub fn make_default(env: &Env, exe: &Path) -> Result<(), RegisterError> {
        if cfg!(target_os = "macos") {
            return Err(RegisterError(
                "macOS sets this from the app itself; open NDM from the Applications folder once."
                    .into(),
            ));
        }
        // The entry from `add_entry` lists no links yet.
        let bare = env.data_home().is_some_and(|d| {
            std::fs::read_to_string(d.join("applications").join(DESKTOP_ID)).is_ok_and(|t| {
                t.lines().any(|l| l == "Icon=ndm-desktop")
                    && !t.lines().any(|l| l.starts_with("MimeType="))
            })
        });
        if bare || !entry_installed(env) {
            write_entry(env, &desktop_entry(exe))?;
        }
        // xdg-mime 1.2 silently does nothing for the first type when the configuration
        // directory does not exist yet: create it, and make one call per type.
        if let Some(cfg) = env
            .config_home
            .clone()
            .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        {
            let _ = std::fs::create_dir_all(cfg);
        }
        for mime in [MAGNET, NDM, TORRENT] {
            let out = tool(env, "xdg-mime")
                .args(["default", DESKTOP_ID, mime])
                .output()
                .map_err(|e| {
                    RegisterError(format!(
                        "Couldn't run xdg-mime ({e}). Install xdg-utils, or choose NDM in your desktop's default apps."
                    ))
                })?;
            if !out.status.success() {
                let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
                return Err(RegisterError(format!(
                    "xdg-mime couldn't set the defaults{}",
                    if why.is_empty() {
                        String::new()
                    } else {
                        format!(": {why}")
                    }
                )));
            }
        }
        if status(env).ours {
            Ok(())
        } else {
            Err(RegisterError(
                "xdg-mime accepted the change but the system still names another program. Choose NDM in your desktop's default apps."
                    .into(),
            ))
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Defaults, Env, Path, RegisterError};
    use windows_registry::CURRENT_USER;

    const CLASSES: &str = r"Software\Classes";

    fn command(exe: &Path) -> String {
        // `--` so nothing in the link can become one of the app's own options.
        format!("\"{}\" -- \"%1\"", exe.display())
    }

    fn read_command(class: &str) -> Option<String> {
        let key = CURRENT_USER
            .open(format!(r"{CLASSES}\{class}\shell\open\command"))
            .ok()?;
        key.get_string("").ok()
    }

    pub fn status(_env: &Env) -> Defaults {
        let me = std::env::current_exe()
            .ok()
            .map(|p| p.display().to_string());
        let magnet = read_command("magnet");
        let ndm = read_command("ndm");
        let torrent = read_command("NDM.Torrent");
        let ours = [&magnet, &ndm, &torrent]
            .iter()
            .all(|c| matches!((c, &me), (Some(c), Some(me)) if c.contains(me.as_str())));
        Defaults {
            supported: true,
            magnet,
            ndm,
            torrent,
            ours,
        }
    }

    fn set(path: &str, name: &str, value: &str) -> Result<(), RegisterError> {
        let key = CURRENT_USER
            .create(path)
            .map_err(|e| RegisterError(format!("Couldn't write {path}: {e}")))?;
        key.set_string(name, value)
            .map_err(|e| RegisterError(format!("Couldn't write {path}: {e}")))
    }

    fn class(name: &str, label: &str, url_protocol: bool, exe: &Path) -> Result<(), RegisterError> {
        let base = format!(r"{CLASSES}\{name}");
        set(&base, "", label)?;
        if url_protocol {
            set(&base, "URL Protocol", "")?;
        }
        set(
            &format!(r"{base}\DefaultIcon"),
            "",
            &format!("\"{}\",0", exe.display()),
        )?;
        set(&format!(r"{base}\shell\open\command"), "", &command(exe))
    }

    pub fn make_default(_env: &Env, exe: &Path) -> Result<(), RegisterError> {
        class("magnet", "URL:Magnet Protocol", true, exe)?;
        class("ndm", "URL:NDM Protocol", true, exe)?;
        class("NDM.Torrent", "BitTorrent file", false, exe)?;
        set(&format!(r"{CLASSES}\.torrent"), "", "NDM.Torrent")?;
        set(
            &format!(r"{CLASSES}\.torrent"),
            "Content Type",
            "application/x-bittorrent",
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_quotes_the_program_and_declares_the_types() {
        let e = desktop_entry(Path::new("/opt/my apps/ndm-desktop"));
        assert!(
            e.contains("Exec=\"/opt/my apps/ndm-desktop\" -- %U\n"),
            "{e}"
        );
        for m in [
            "x-scheme-handler/magnet",
            "x-scheme-handler/ndm",
            "application/x-bittorrent",
        ] {
            assert!(e.contains(m), "{m}");
        }
        let odd = desktop_entry(Path::new("/tmp/a\"b$c%d"));
        assert!(odd.contains(r#"Exec="/tmp/a\"b\$c%%d" -- %U"#), "{odd}");
    }

    #[cfg(unix)]
    #[test]
    fn throwaway_env_is_closed() {
        let e = Env::throwaway(Path::new("/tmp/x"));
        assert!(e.isolated);
        assert_eq!(
            e.all_data_dirs(),
            vec![PathBuf::from("/tmp/x/data"), PathBuf::from("/tmp/x/data")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_per_user_entry_gets_its_icon() {
        let root = tempfile::tempdir().unwrap();
        let env = Env::throwaway(root.path());
        let file = root
            .path()
            .join("data/icons/hicolor/48x48/apps/ndm-desktop.png");
        // Without an entry of ours there is nothing to do.
        write_icons(&env, &[(48, b"one")]).unwrap();
        assert!(!file.exists());

        let exe = Path::new("/opt/NDM.AppImage");
        assert!(add_entry(&env, exe).unwrap());
        assert!(!add_entry(&env, exe).unwrap(), "only once");
        write_icons(&env, &[(48, b"one"), (256, b"big")]).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"one");
        // A new version brings a new picture.
        write_icons(&env, &[(48, b"two")]).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        // Being in the menu does not make it open links; asking for that does.
        let before = status(&env);
        let none = |d: &Option<String>| d.as_deref() != Some(DESKTOP_ID);
        assert!(
            none(&before.magnet) && none(&before.torrent) && !before.ours,
            "{before:?}"
        );
        if std::process::Command::new("xdg-mime")
            .arg("--version")
            .output()
            .is_ok()
        {
            make_default(&env, exe).unwrap();
            assert!(status(&env).ours);
        }
    }

    /// Registers into a throwaway XDG tree with the real `xdg-mime`; skipped
    /// where `xdg-utils` is not installed. Nothing of the real session is read or written.
    #[cfg(unix)]
    #[test]
    fn xdg_registration_in_a_throwaway_home() {
        if std::process::Command::new("xdg-mime")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("xdg-mime not installed; skipped");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let env = Env::throwaway(root.path());
        let before = status(&env);
        assert!(before.supported && !before.ours, "{before:?}");
        let exe = Path::new("/opt/ndm/ndm-desktop");
        make_default(&env, exe).expect("registers");
        let after = status(&env);
        assert!(after.ours, "{after:?}");
        assert_eq!(after.magnet.as_deref(), Some(DESKTOP_ID));
        let entry = std::fs::read_to_string(root.path().join("data/applications").join(DESKTOP_ID))
            .unwrap();
        assert!(entry.contains("Exec=\"/opt/ndm/ndm-desktop\" -- %U"));
        let mimeapps = std::fs::read_to_string(root.path().join("config/mimeapps.list")).unwrap();
        assert!(
            mimeapps.contains("x-scheme-handler/magnet=ndm-desktop.desktop"),
            "{mimeapps}"
        );
        // A second click changes nothing.
        make_default(&env, exe).expect("again");
        assert!(status(&env).ours);
    }
}
