//! How to start this program again later: what goes into a registration (the
//! browser helper's launcher, a desktop entry, autostart, the user service).
//!
//! Inside an AppImage the running program lives in a temporary mount that is gone
//! once NDM closes, so what lasts is the `.AppImage` file itself.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Folder of the browser helper's launcher, under NDM's data directory.
pub const LAUNCHER_DIR: &str = "native-host";
/// File name of that launcher (Windows adds `.cmd`).
pub const LAUNCHER_NAME: &str = "ndm-native-host";

/// A way to start a program that still works after this process is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    /// The file to run.
    pub program: PathBuf,
    /// Arguments that come before any of the caller's own.
    pub args: &'static [&'static str],
}

/// [`Start`] for `exe` (the running `ndm-desktop` or `ndm`, or one beside it).
pub fn how_to_start(exe: &Path) -> Start {
    how_to_start_from(&|k| std::env::var_os(k), exe)
}

/// [`how_to_start`] with the environment passed in (for tests).
pub fn how_to_start_from(env: &dyn Fn(&str) -> Option<OsString>, exe: &Path) -> Start {
    let direct = Start {
        program: exe.to_path_buf(),
        args: &[],
    };
    let Some(image) = own_appimage(env, exe) else {
        return direct;
    };
    // The AppRun starts the app unless told otherwise (or unless the file is named `ndm`).
    let cli = exe.file_stem().is_some_and(|n| n == "ndm")
        && image.file_name().is_some_and(|n| n != "ndm");
    Start {
        program: image,
        args: if cli { &["--cli"] } else { &[] },
    }
}

/// The `.AppImage` file `exe` runs from, if it does.
pub(crate) fn own_appimage(env: &dyn Fn(&str) -> Option<OsString>, exe: &Path) -> Option<PathBuf> {
    let image = env("APPIMAGE").map(PathBuf::from)?;
    let dir = env("APPDIR").map(PathBuf::from)?;
    // Another AppImage's terminal leaves both variables to everything it starts:
    // only a program inside the mount is part of that AppImage.
    let inside = dir.is_absolute()
        && (exe.starts_with(&dir) || dir.canonicalize().is_ok_and(|d| exe.starts_with(d)));
    (inside && image.is_absolute() && image.is_file()).then_some(image)
}

/// Does a registration that starts `program` need to be written again? Only when
/// it names a file that is certainly gone; a bare name is looked up when run.
pub fn needs_repair(program: &Path, exists: &dyn Fn(&Path) -> bool) -> bool {
    program.is_absolute() && !exists(program)
}

/// Whether `p` is there; "cannot tell" counts as there.
pub fn exists(p: &Path) -> bool {
    !matches!(p.try_exists(), Ok(false))
}

/// POSIX shell single-quoting.
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The shell word [`sh_quote`] wrote at the start of `s`, and what follows it.
fn sh_unquote(s: &str) -> Option<(String, &str)> {
    let mut rest = s.strip_prefix('\'')?;
    let mut word = String::new();
    loop {
        let end = rest.find('\'')?;
        word.push_str(&rest[..end]);
        rest = &rest[end + 1..];
        match rest.strip_prefix(r"\''") {
            Some(more) => {
                word.push('\'');
                rest = more;
            }
            None => return Some((word, rest)),
        }
    }
}

/// The program and the rest of the command of a shell launcher NDM wrote.
fn shell_launcher(text: &str) -> Option<(PathBuf, &str)> {
    let line = text.strip_prefix("#!/bin/sh\nexec ")?.strip_suffix('\n')?;
    let (program, rest) = sh_unquote(line)?;
    let ours =
        !line.contains('\n') && rest.contains(" native-host run") && rest.ends_with(" \"$@\"");
    ours.then(|| (PathBuf::from(program), rest))
}

/// The program a browser helper launcher starts; `None` if NDM did not write it.
pub fn launcher_program(text: &str) -> Option<PathBuf> {
    if let Some(line) = text.strip_prefix("@echo off\r\n\"") {
        let (program, rest) = line.split_once('"')?;
        return rest
            .contains(" native-host run")
            .then(|| PathBuf::from(program));
    }
    shell_launcher(text).map(|(program, _)| program)
}

/// The launcher written again to start NDM as `now` says, if the program it names
/// is gone. Its `--home` and extension ids stay as they are.
pub fn repaired_launcher(
    text: &str,
    now: &Start,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<String> {
    let (program, rest) = shell_launcher(text)?;
    if !needs_repair(&program, exists) {
        return None;
    }
    let rest = rest.strip_prefix(" --cli").unwrap_or(rest);
    let mut line = format!("exec {}", sh_quote(&now.program.display().to_string()));
    for a in now.args {
        line.push(' ');
        line.push_str(a);
    }
    Some(format!("#!/bin/sh\n{line}{rest}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(image: &'a Path, dir: &'a Path) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| match k {
            "APPIMAGE" => Some(image.into()),
            "APPDIR" => Some(dir.into()),
            _ => None,
        }
    }

    fn direct(exe: &Path) -> Start {
        Start {
            program: exe.into(),
            args: &[],
        }
    }

    #[cfg(unix)]
    #[test]
    fn inside_an_appimage_the_file_is_what_lasts() {
        let d = tempfile::tempdir().expect("tmp");
        let image = d.path().join("my apps/NDM's \"best\".AppImage");
        std::fs::create_dir_all(image.parent().expect("parent")).expect("mkdir");
        std::fs::write(&image, b"x").expect("write");
        let mount = d.path().join("mount");
        let env = env(&image, &mount);
        let app = how_to_start_from(&env, &mount.join("usr/bin/ndm-desktop"));
        assert_eq!(app, direct(&image));
        let cli = how_to_start_from(&env, &mount.join("usr/bin/ndm"));
        assert_eq!(
            cli,
            Start {
                program: image.clone(),
                args: &["--cli"]
            }
        );
    }

    #[test]
    fn a_foreign_or_missing_appimage_is_not_ours() {
        let d = tempfile::tempdir().expect("tmp");
        let image = d.path().join("Other.AppImage");
        std::fs::write(&image, b"x").expect("write");
        let mount = d.path().join("mount");
        // Started from another AppImage's terminal.
        let installed = Path::new("/usr/bin/ndm");
        assert_eq!(
            how_to_start_from(&env(&image, &mount), installed),
            direct(installed)
        );
        let inside = mount.join("usr/bin/ndm");
        let gone = d.path().join("gone.AppImage");
        assert_eq!(
            how_to_start_from(&env(&gone, &mount), &inside),
            direct(&inside)
        );
        let no_appdir = |k: &str| (k == "APPIMAGE").then(|| image.clone().into_os_string());
        assert_eq!(how_to_start_from(&no_appdir, &inside), direct(&inside));
    }

    const OLD: &str = "#!/bin/sh\nexec '/tmp/.mount_x/usr/bin/ndm' --home '/h o' native-host run \
                       --extension-id 'abc' \"$@\"\n";

    #[cfg(unix)]
    #[test]
    fn a_launcher_whose_program_is_gone_is_written_again() {
        let now = Start {
            program: "/opt/it's here/NDM.AppImage".into(),
            args: &["--cli"],
        };
        let new = repaired_launcher(OLD, &now, &|_| false).expect("repair");
        assert_eq!(
            new,
            "#!/bin/sh\nexec '/opt/it'\\''s here/NDM.AppImage' --cli --home '/h o' \
             native-host run --extension-id 'abc' \"$@\"\n"
        );
        assert_eq!(launcher_program(&new), Some(now.program.clone()));
        // The AppImage moved: `--cli` is not doubled.
        let moved = Start {
            program: "/new/NDM.AppImage".into(),
            args: &["--cli"],
        };
        let again = repaired_launcher(&new, &moved, &|_| false).expect("repair");
        assert_eq!(again.matches("--cli").count(), 1, "{again}");
        // ...and replaced by a normal install: no `--cli` at all.
        let plain = repaired_launcher(&again, &direct(Path::new("/usr/bin/ndm")), &|_| false);
        assert!(plain.is_some_and(|p| p.starts_with("#!/bin/sh\nexec '/usr/bin/ndm' --home ")));
    }

    #[test]
    fn a_working_or_foreign_launcher_is_left_alone() {
        let now = direct(Path::new("/usr/bin/ndm"));
        assert_eq!(repaired_launcher(OLD, &now, &|_| true), None);
        for other in [
            "",
            "#!/bin/sh\nexec '/gone/wrapper' \"$@\"\n",
            "#!/bin/sh\n# mine\nexec '/gone/ndm' native-host run \"$@\"\n",
            "#!/bin/sh\nexec '/gone/ndm' native-host run \"$@\"\necho\n",
        ] {
            assert_eq!(repaired_launcher(other, &now, &|_| false), None, "{other}");
        }
        assert!(!needs_repair(Path::new("ndm"), &|_| false));
        assert_eq!(
            launcher_program("@echo off\r\n\"C:\\ndm.exe\" native-host run %*\r\n"),
            Some(PathBuf::from("C:\\ndm.exe"))
        );
    }
}
