//! Desktop notifications (`notify-rust`: D-Bus on Linux, Notification Center on
//! macOS, toast on Windows). Failures are logged and ignored: a machine
//! without a notification daemon must not break the app.

use ndm_view::{Notice, Strings};

/// The app icon (48 px, `assets/ndm-notification.png`): opaque, so it reads on
/// a dark GNOME bubble and on a light one alike.
const ICON_PNG: &[u8] = include_bytes!("../assets/ndm-notification.png");

/// The app's name for macOS, and for Windows, where the installer gives it to the entry in the
/// Start menu: `identifier` in `Packager.toml`.
#[cfg(any(windows, target_os = "macos", test))]
pub const BUNDLE_ID: &str = "dev.ndm.NDM";

/// Where the icon file is written for the notification server to read (it wants a path).
fn icon_path() -> Option<String> {
    let dir = directories::ProjectDirs::from("dev", "ndm", "ndm")?
        .cache_dir()
        .to_path_buf();
    let path = dir.join("notification-icon.png");
    let current = std::fs::read(&path).is_ok_and(|b| b == ICON_PNG);
    if !current {
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::write(&path, ICON_PNG).ok()?;
    }
    path.to_str().map(str::to_owned)
}

/// Raise a notification for a finished or failed download.
pub fn show(strings: &Strings, notice: &Notice) {
    let (title, body) = match notice {
        Notice::Finished { name, folder } => (
            strings.t("notify-done-title"),
            strings.f(
                "notify-body-done",
                &[("name", name.into()), ("folder", folder.into())],
            ),
        ),
        Notice::Failed { name, reason } => (
            strings.t("notify-failed-title"),
            strings.f(
                "notify-body-failed",
                &[("name", name.into()), ("reason", reason.into())],
            ),
        ),
    };
    // `show()` can block on D-Bus: keep it off the UI thread.
    std::thread::spawn(move || {
        // Otherwise the library looks for an app named "use_default", and macOS asks the user where
        // it is. Only the first call counts; it fails when NDM is not installed as an app.
        #[cfg(target_os = "macos")]
        if let Err(e) = notify_rust::set_application(BUNDLE_ID) {
            tracing::debug!("notifications are not shown as NDM's: {e}");
        }
        let mut n = notify_rust::Notification::new();
        n.appname("NDM").summary(&title).body(&body);
        if let Some(icon) = icon_path() {
            n.icon(&icon);
        }
        // Otherwise it says "Windows PowerShell".
        #[cfg(windows)]
        n.app_id(BUNDLE_ID);
        let r = n.show();
        if let Err(e) = r {
            tracing::debug!("notification not shown: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn notifications_come_from_the_packaged_app() {
        let packager = include_str!("../../../Packager.toml");
        assert!(packager.contains(&format!("identifier = \"{}\"", super::BUNDLE_ID)));
    }
}
