//! Opening an address in the person's media player.
//!
//! The system's "open this link" would start the browser, which cannot play most video
//! files. So the program that opens such *files* is asked to open the link.

use std::process::{Command, Stdio};

/// Players that can open a link, tried when the usual program cannot.
#[cfg(target_os = "linux")]
const KNOWN: &[&str] = &[
    "mpv",
    "vlc",
    "celluloid",
    "haruna",
    "smplayer",
    "totem",
    "showtime",
];

/// Open `url` (a file of type `media_type`) in a media player. The error is for the person.
pub fn play(url: &str, media_type: &str) -> Result<(), String> {
    // Only what NDM itself serves: this starts a program with the text.
    if !url.starts_with("http://127.0.0.1:") {
        return Err("not a link NDM made".into());
    }
    if start(url, media_type) {
        Ok(())
    } else {
        Err("Couldn't find a video player. Install VLC or mpv, then try again.".into())
    }
}

#[cfg(any(target_os = "linux", windows))]
fn spawn(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok_and(|mut child| {
            // Reap it whenever it ends.
            std::thread::spawn(move || child.wait());
            true
        })
}

#[cfg(target_os = "linux")]
fn start(url: &str, media_type: &str) -> bool {
    if let Some(id) = default_app(media_type)
        && opens_links(&id)
        && spawn("gtk-launch", &[&id, url])
    {
        return true;
    }
    KNOWN.iter().any(|p| spawn(p, &[url]))
}

#[cfg(target_os = "linux")]
fn default_app(media_type: &str) -> Option<String> {
    let out = Command::new("xdg-mime")
        .args(["query", "default", media_type])
        .output()
        .ok()?;
    let id = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

/// Whether the program's desktop entry takes links (`%u`, `%U`) and not only files.
#[cfg(target_os = "linux")]
fn opens_links(id: &str) -> bool {
    let var = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
    let mut dirs: Vec<String> = var("XDG_DATA_HOME")
        .or_else(|| var("HOME").map(|h| format!("{h}/.local/share")))
        .into_iter()
        .collect();
    let system = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(system.split(':').map(str::to_owned));
    dirs.iter()
        .find_map(|d| std::fs::read_to_string(format!("{d}/applications/{id}")).ok())
        .is_some_and(|entry| takes_links(&entry))
}

#[cfg(any(target_os = "linux", test))]
fn takes_links(entry: &str) -> bool {
    entry
        .lines()
        .take_while(|l| !l.starts_with("[Desktop Action"))
        .filter_map(|l| l.strip_prefix("Exec="))
        .any(|e| e.contains("%u") || e.contains("%U"))
}

#[cfg(target_os = "macos")]
fn start(url: &str, _media_type: &str) -> bool {
    ["IINA", "VLC", "QuickTime Player"].iter().any(|app| {
        Command::new("open")
            .args(["-a", app, url])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

#[cfg(windows)]
fn start(url: &str, _media_type: &str) -> bool {
    let vlc = ["ProgramFiles", "ProgramFiles(x86)"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .map(|d| format!("{d}\\VideoLAN\\VLC\\vlc.exe"))
        .find(|p| std::path::Path::new(p).exists());
    vlc.is_some_and(|p| spawn(&p, &[url]))
        || spawn("mpv.exe", &[url])
        || spawn("wmplayer.exe", &[url])
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn start(_url: &str, _media_type: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_links_and_programs_that_take_links() {
        assert!(play("--version", "video/mp4").is_err());
        assert!(play("http://example.org/a.mp4", "video/mp4").is_err());
        assert!(takes_links(
            "[Desktop Entry]\nExec=/usr/bin/vlc --started-from-file %U\n"
        ));
        assert!(!takes_links(
            "[Desktop Entry]\nExec=player %F\n[Desktop Action x]\nExec=player %u\n"
        ));
    }
}
