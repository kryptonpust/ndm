//! Which kind of install is running.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::start::own_appimage;

/// How this copy of NDM was installed; decides how (and whether) it updates itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// Running from an AppImage; `path` is the `.AppImage` file.
    AppImage {
        /// The file the runtime was started from (`$APPIMAGE`).
        path: PathBuf,
    },
    /// Flatpak sandbox: Flathub updates it.
    Flatpak,
    /// Installed by a Linux package manager (`.deb`, `.rpm`): it updates it.
    SystemPackage,
    /// Windows: the NSIS installer replaces the installed files.
    Windows,
    /// macOS `.app` bundle at `app`.
    MacBundle {
        /// The `.app` directory.
        app: PathBuf,
    },
    /// A copy that is none of these (tarball, `cargo run`, a developer build).
    Portable,
}

impl InstallKind {
    /// The kind of the running process.
    pub fn detect() -> Self {
        Self::detect_from(
            std::env::consts::OS,
            &|k| std::env::var_os(k),
            std::env::current_exe().ok().as_deref(),
            Path::new("/.flatpak-info").exists(),
        )
    }

    /// [`InstallKind::detect`] with the facts passed in (for tests).
    pub fn detect_from(
        os: &str,
        env: &dyn Fn(&str) -> Option<OsString>,
        exe: Option<&Path>,
        flatpak_info: bool,
    ) -> Self {
        match os {
            "windows" => Self::Windows,
            "macos" => exe
                .and_then(|e| {
                    e.ancestors()
                        .find(|a| a.extension().is_some_and(|x| x == "app"))
                })
                .map_or(Self::Portable, |app| Self::MacBundle {
                    app: app.to_path_buf(),
                }),
            "linux" => {
                // Never another program's AppImage: an update replaces this file.
                if let Some(path) = exe.and_then(|e| own_appimage(env, e)) {
                    return Self::AppImage { path };
                }
                if flatpak_info || env("FLATPAK_ID").is_some() {
                    return Self::Flatpak;
                }
                match exe {
                    Some(e) if e.starts_with("/usr/") || e.starts_with("/opt/") => {
                        Self::SystemPackage
                    }
                    _ => Self::Portable,
                }
            }
            _ => Self::Portable,
        }
    }

    /// The `format` of the feed artifact this kind installs; `None` if it does not
    /// install artifacts itself.
    pub fn artifact_format(&self) -> Option<&'static str> {
        match self {
            Self::AppImage { .. } => Some("appimage"),
            Self::Windows => Some("nsis"),
            Self::MacBundle { .. } => Some("dmg"),
            Self::Flatpak | Self::SystemPackage | Self::Portable => None,
        }
    }

    /// Who updates it when NDM does not: shown to the person.
    pub fn updated_by(&self) -> Option<&'static str> {
        match self {
            Self::Flatpak => Some("Flathub"),
            Self::SystemPackage => Some("Your package manager"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn none(_: &str) -> Option<OsString> {
        None
    }

    #[cfg(unix)]
    #[test]
    fn linux_kinds() {
        let d = tempfile::tempdir().expect("tmp");
        let img = d.path().join("NDM.AppImage");
        std::fs::write(&img, b"x").expect("write");
        let env = |k: &str| match k {
            "APPIMAGE" => Some(img.clone().into_os_string()),
            "APPDIR" => Some("/tmp/.mount_x".into()),
            _ => None,
        };
        let exe = Path::new("/tmp/.mount_x/usr/bin/ndm-desktop");
        assert_eq!(
            InstallKind::detect_from("linux", &env, Some(exe), false),
            InstallKind::AppImage { path: img.clone() }
        );
        // An installed NDM started from another AppImage's terminal is not that AppImage.
        let usr = Path::new("/usr/bin/ndm-desktop");
        assert_eq!(
            InstallKind::detect_from("linux", &env, Some(usr), false),
            InstallKind::SystemPackage
        );
        // An APPIMAGE variable pointing nowhere is not an AppImage.
        let gone = |k: &str| match k {
            "APPIMAGE" => Some("/nonexistent/NDM.AppImage".into()),
            _ => env(k),
        };
        assert_eq!(
            InstallKind::detect_from("linux", &gone, Some(exe), false),
            InstallKind::Portable
        );
        assert_eq!(
            InstallKind::detect_from("linux", &none, Some(usr), false),
            InstallKind::SystemPackage
        );
        let app = Path::new("/app/bin/ndm-desktop");
        assert_eq!(
            InstallKind::detect_from("linux", &none, Some(app), true),
            InstallKind::Flatpak
        );
        let dev = Path::new("/home/u/ndm/target/debug/ndm");
        assert_eq!(
            InstallKind::detect_from("linux", &none, Some(dev), false),
            InstallKind::Portable
        );
    }

    #[test]
    fn mac_and_windows() {
        let exe = Path::new("/Applications/NDM.app/Contents/MacOS/ndm-desktop");
        assert_eq!(
            InstallKind::detect_from("macos", &none, Some(exe), false),
            InstallKind::MacBundle {
                app: "/Applications/NDM.app".into()
            }
        );
        assert_eq!(
            InstallKind::detect_from("macos", &none, Some(Path::new("/tmp/ndm")), false),
            InstallKind::Portable
        );
        assert_eq!(
            InstallKind::detect_from("windows", &none, None, false),
            InstallKind::Windows
        );
    }

    #[test]
    fn formats() {
        assert_eq!(InstallKind::Windows.artifact_format(), Some("nsis"));
        assert_eq!(InstallKind::Flatpak.artifact_format(), None);
        assert_eq!(InstallKind::Flatpak.updated_by(), Some("Flathub"));
    }
}
