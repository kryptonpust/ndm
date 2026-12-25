//! Replacing a running AppImage.

use std::fs;
use std::path::Path;

use crate::{InstallError, io};

/// Replace `target` (the running `.AppImage`) with the file `new`, atomically: the new
/// file is copied next to the target (same file system), given the target's permissions
/// plus the execute bits, flushed, and renamed over it. A running AppImage keeps its
/// old inode mounted, so the old process is not disturbed; a failure at any step leaves
/// the old file untouched.
pub fn replace_appimage(new: &Path, target: &Path) -> Result<(), InstallError> {
    let dir = target
        .parent()
        .ok_or_else(|| InstallError::Helper(format!("{} has no folder", target.display())))?;
    let name = target.file_name().map_or_else(
        || "NDM.AppImage".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let tmp = dir.join(format!(".{name}.ndm-update"));
    let result = (|| {
        fs::copy(new, &tmp).map_err(io(format!(
            "copying the update next to {}",
            target.display()
        )))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(target).map_or(0o755, |m| m.permissions().mode() & 0o7777);
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode | 0o111))
                .map_err(io("making the update executable"))?;
        }
        // Windows flushes only through a handle that may write.
        fs::OpenOptions::new()
            .read(true)
            .write(cfg!(windows))
            .open(&tmp)
            .and_then(|f| f.sync_all())
            .map_err(io("writing the update to disk"))?;
        fs::rename(&tmp, target).map_err(io(format!("replacing {}", target.display())))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{InstallKind, Installed, install};
    use std::os::unix::fs::PermissionsExt as _;

    fn script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[test]
    fn replaces_atomically_keeps_mode_and_relaunches_the_new_file() {
        let d = tempfile::tempdir().expect("tmp");
        let target = d.path().join("NDM.AppImage");
        script(&target, "echo old > \"$(dirname \"$0\")/ran\"");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).expect("chmod");
        let new = d.path().join("download");
        fs::write(
            &new,
            "#!/bin/sh\necho \"new $@\" > \"$(dirname \"$0\")/ran\"\n",
        )
        .expect("write");
        // The downloaded file is not executable yet.
        fs::set_permissions(&new, fs::Permissions::from_mode(0o600)).expect("chmod");

        let out = install(
            &InstallKind::AppImage {
                path: target.clone(),
            },
            &new,
            vec!["--background".into()],
        )
        .expect("install");
        let Installed::Relaunch(r) = out else {
            panic!("{out:?}")
        };
        assert_eq!(r.program, target);
        let mode = fs::metadata(&target).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o751, "old mode plus execute bits");
        // No temp file is left behind.
        let names: Vec<_> = fs::read_dir(d.path())
            .expect("dir")
            .map(|e| e.expect("e").file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|n| !n.contains("ndm-update")), "{names:?}");

        r.spawn().expect("spawn");
        let ran = d.path().join("ran");
        for _ in 0..100 {
            if fs::metadata(&ran).is_ok_and(|m| m.len() > 0) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(fs::read_to_string(&ran).expect("ran"), "new --background\n");
    }

    #[test]
    fn a_failed_copy_leaves_the_old_file_alone() {
        let d = tempfile::tempdir().expect("tmp");
        let target = d.path().join("NDM.AppImage");
        script(&target, "echo old");
        let before = fs::read(&target).expect("read");
        let err = replace_appimage(&d.path().join("missing"), &target).expect_err("no source");
        assert!(err.to_string().contains("copying the update"), "{err}");
        assert_eq!(fs::read(&target).expect("read"), before);
        assert_eq!(fs::read_dir(d.path()).expect("dir").count(), 1);
    }

    #[test]
    fn package_managed_installs_refuse() {
        let e = install(&InstallKind::Flatpak, Path::new("/x"), vec![]).expect_err("no");
        assert!(e.to_string().contains("Flathub"), "{e}");
    }
}
