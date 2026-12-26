//! At start: registrations NDM wrote that start a program which is gone (the
//! AppImage was moved or replaced, or an older NDM wrote its temporary mount) are
//! written again, and other files are left alone. An AppImage is not installed by anything, so
//! it also adds itself to the system's programs: without that, docks show a stand-in icon.

use std::path::{Path, PathBuf};

use ndm_install::start::{
    self, LAUNCHER_DIR, LAUNCHER_NAME, Start, how_to_start, needs_repair, repaired_launcher,
};
use ndm_link::register::{DESKTOP_ID, desktop_entry, menu_entry};
#[cfg(unix)]
use ndm_link::register::{Env, add_entry, write_icons};

/// Look at all three and repair what needs it; only the log hears about it.
pub fn run() {
    let (Ok(me), Some(base)) = (std::env::current_exe(), directories::BaseDirs::new()) else {
        return;
    };
    // The browser helper starts `ndm`, which sits beside this program.
    let cli = me.with_file_name(if cfg!(windows) { "ndm.exe" } else { "ndm" });
    if let Some(dir) = launcher_dir()
        && cli.is_file()
    {
        let now = how_to_start(&cli);
        rewrite(&dir.join(LAUNCHER_NAME), |text| {
            repaired_launcher(text, &now, &start::exists)
        });
    }
    if cfg!(target_os = "linux") {
        let app = how_to_start(&me);
        let entry = base.data_dir().join("applications").join(DESKTOP_ID);
        rewrite(&entry, |text| repaired_entry(text, &app, &start::exists));
        #[cfg(unix)]
        {
            let env = Env::real();
            // Only an AppImage is started by another file than its program.
            if app.program != me
                && let Err(e) = add_entry(&env, &app.program)
            {
                tracing::warn!("no entry among the programs: {e}");
            }
            icons(&env);
        }
        // Where the autostart library puts it.
        let auto = base.home_dir().join(".config/autostart/NDM.desktop");
        if std::fs::read_to_string(&auto).is_ok_and(|t| broken_autostart(&t, &start::exists)) {
            match crate::login::set(true) {
                Ok(()) => tracing::info!("repaired {}", auto.display()),
                Err(e) => tracing::warn!("couldn't repair {}: {e}", auto.display()),
            }
        }
    }
}

/// The app's icon for the entry NDM wrote.
#[cfg(unix)]
pub fn icons(env: &Env) {
    const ICONS: &[(u32, &[u8])] = &[
        (16, include_bytes!("../../../packaging/icons/ndm-16.png")),
        (32, include_bytes!("../../../packaging/icons/ndm-32.png")),
        (48, include_bytes!("../../../packaging/icons/ndm-48.png")),
        (64, include_bytes!("../../../packaging/icons/ndm-64.png")),
        (128, include_bytes!("../../../packaging/icons/ndm-128.png")),
        (256, include_bytes!("../../../packaging/icons/ndm-256.png")),
    ];
    if let Err(e) = write_icons(env, ICONS) {
        tracing::warn!("no icon for docks and menus: {e}");
    }
}

/// Where `ndm native-host install` puts its launcher.
pub fn launcher_dir() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("NDM_HOME").filter(|h| !h.is_empty()) {
        return Some(std::path::absolute(h).ok()?.join(LAUNCHER_DIR));
    }
    directories::ProjectDirs::from("dev", "ndm", "ndm")
        .map(|d| d.data_local_dir().join(LAUNCHER_DIR))
}

fn rewrite(file: &Path, repair: impl FnOnce(&str) -> Option<String>) {
    let Ok(text) = std::fs::read_to_string(file) else {
        return;
    };
    let Some(new) = repair(&text) else {
        return;
    };
    // Writing into the file keeps its permissions.
    match std::fs::write(file, new) {
        Ok(()) => tracing::info!("repaired {}", file.display()),
        Err(e) => tracing::warn!("couldn't repair {}: {e}", file.display()),
    }
}

/// The program at the start of an `Exec` value (quoted or not).
fn exec_program(value: &str) -> Option<PathBuf> {
    let mut out = String::new();
    let mut chars = value.chars().peekable();
    let quoted = chars.next_if_eq(&'"').is_some();
    loop {
        match chars.next() {
            Some('"') if quoted => break,
            Some(' ') | None if !quoted => break,
            Some('\\') if quoted => out.push(chars.next()?),
            Some('%') => {
                chars.next_if_eq(&'%')?;
                out.push('%');
            }
            Some(c) => out.push(c),
            None => return None,
        }
    }
    Some(PathBuf::from(out))
}

fn exec_line(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.strip_prefix("Exec="))
}

/// The entry in the menu (with or without links) written again, if it is exactly one that NDM
/// writes and its program is gone.
fn repaired_entry(text: &str, now: &Start, exists: &dyn Fn(&Path) -> bool) -> Option<String> {
    let old = exec_program(exec_line(text)?)?;
    let ours = [desktop_entry, menu_entry];
    let write = ours.into_iter().find(|write| write(&old) == text)?;
    needs_repair(&old, exists).then(|| write(&now.program))
}

/// Is this NDM's autostart entry, switched on, starting a program that is gone?
fn broken_autostart(text: &str, exists: &dyn Fn(&Path) -> bool) -> bool {
    let has = |line: &str| text.lines().any(|l| l.trim() == line);
    if !has("Name=NDM")
        || !has("Comment=NDM startup script")
        // Turned off by the desktop's own settings: writing it would turn it on.
        || has("Hidden=true")
        || has("X-GNOME-Autostart-enabled=false")
    {
        return false;
    }
    let Some(exec) = exec_line(text).and_then(|e| e.strip_suffix(" --background")) else {
        return false;
    };
    // The library escapes twice: undo the desktop file's string escaping first.
    exec_program(&exec.replace(r"\\", r"\")).is_some_and(|p| needs_repair(&p, exists))
}

// What is repaired is only there on Linux.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn now() -> Start {
        Start {
            program: "/home/u/My \"Apps\"/NDM.AppImage".into(),
            args: &[],
        }
    }

    #[test]
    fn a_link_handler_whose_program_is_gone_is_written_again() {
        let old = desktop_entry(Path::new("/tmp/.mount_x/usr/bin/ndm-desktop"));
        let new = repaired_entry(&old, &now(), &|_| false).expect("repair");
        assert!(
            new.contains("Exec=\"/home/u/My \\\"Apps\\\"/NDM.AppImage\" -- %U\n"),
            "{new}"
        );
        // Its own quoting reads back.
        assert_eq!(
            exec_line(&new).and_then(exec_program),
            Some(now().program.clone())
        );
        assert_eq!(repaired_entry(&old, &now(), &|_| true), None);
        // One without links stays without.
        let bare = menu_entry(Path::new("/tmp/.mount_x/usr/bin/ndm-desktop"));
        assert_eq!(
            repaired_entry(&bare, &now(), &|_| false),
            Some(menu_entry(&now().program))
        );
        let edited = format!("{old}NoDisplay=true\n");
        assert_eq!(repaired_entry(&edited, &now(), &|_| false), None);
        assert_eq!(repaired_entry("", &now(), &|_| false), None);
    }

    fn autostart(exec: &str) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nVersion=1.0\nName=NDM\n\
             Comment=NDM startup script\nExec={exec}\nStartupNotify=false\nTerminal=false"
        )
    }

    #[test]
    fn autostart_is_repaired_only_when_ours_on_and_broken() {
        let gone = autostart("/tmp/.mount_x/usr/bin/ndm-desktop --background");
        assert!(broken_autostart(&gone, &|_| false));
        assert!(!broken_autostart(&gone, &|_| true));
        assert!(!broken_autostart(&format!("{gone}\nHidden=true"), &|_| {
            false
        }));
        assert!(!broken_autostart(
            &gone.replace("startup script", "mine"),
            &|_| false
        ));
        assert!(!broken_autostart("", &|_| false));
        // A path with a space and a quote, as the library writes it.
        let odd = autostart(r#""/opt/a \\"b\\"/ndm-desktop" --background"#);
        let seen = std::cell::RefCell::new(PathBuf::new());
        assert!(broken_autostart(&odd, &|p| {
            *seen.borrow_mut() = p.into();
            false
        }));
        assert_eq!(*seen.borrow(), Path::new(r#"/opt/a "b"/ndm-desktop"#));
    }
}
