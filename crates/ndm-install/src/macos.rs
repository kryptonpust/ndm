//! macOS: swap the `.app` bundle with the one inside the downloaded DMG. Not run in
//! tests (no Mac); `cargo check --target aarch64-apple-darwin -p ndm-install` compiles it.

use std::path::Path;

use crate::{InstallError, Relaunch};

pub(crate) fn relaunch(app: &Path) -> Relaunch {
    Relaunch {
        program: "/usr/bin/open".into(),
        args: vec!["-n".into(), app.into()],
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn swap_bundle(dmg: &Path, app: &Path) -> Result<(), InstallError> {
    use crate::io;
    use std::process::Command;

    let name = app
        .file_name()
        .ok_or_else(|| InstallError::Helper(format!("{} is not a bundle", app.display())))?;
    let parent = app
        .parent()
        .ok_or_else(|| InstallError::Helper(format!("{} has no folder", app.display())))?;
    let mnt = tempfile::tempdir().map_err(io("making a mount point"))?;
    let run = |cmd: &mut Command, what: &str| -> Result<(), InstallError> {
        let out = cmd.output().map_err(io(what.to_owned()))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(InstallError::Helper(format!(
                "{what}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    };
    run(
        Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noverify",
                "-mountpoint",
            ])
            .arg(mnt.path())
            .arg(dmg),
        "mounting the update",
    )?;
    let result = (|| {
        let src = mnt.path().join(name);
        let staged = parent.join(format!(".{}.ndm-new", name.to_string_lossy()));
        let old = parent.join(format!(".{}.ndm-old", name.to_string_lossy()));
        let _ = std::fs::remove_dir_all(&staged);
        let _ = std::fs::remove_dir_all(&old);
        // `ditto` keeps extended attributes and the code signature intact.
        run(
            Command::new("/usr/bin/ditto").arg(&src).arg(&staged),
            "copying the new app",
        )?;
        std::fs::rename(app, &old).map_err(io("moving the old app aside"))?;
        if let Err(e) = std::fs::rename(&staged, app) {
            let _ = std::fs::rename(&old, app); // put the old one back
            return Err(io("putting the new app in place")(e));
        }
        let _ = std::fs::remove_dir_all(&old);
        Ok(())
    })();
    let _ = Command::new("/usr/bin/hdiutil")
        .args(["detach", "-quiet"])
        .arg(mnt.path())
        .status();
    result
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn swap_bundle(_: &Path, _: &Path) -> Result<(), InstallError> {
    Err(InstallError::Helper(
        "the macOS bundle swap can only run on macOS".into(),
    ))
}
