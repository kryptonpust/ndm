//! What a token of scope `agent` may do. Everything here is checked in the daemon, so
//! it holds whatever program presents the token.
//!
//! - It may use the few endpoints in [`need`]; any other is refused, new ones included.
//! - It sees only downloads it asked for, and controls only those it started. A job a
//!   person started, and the agent merely asked for again, stays the person's.
//! - Its [`AgentLimits`] apply to every download it starts or resumes.
//! - Whatever the limits, it may not save into a hidden or program folder of the home
//!   folder unless its limits name a folder there.

use std::path::{Path, PathBuf};

use axum::http::Method;
use ndm_engine::filename::real_path;
use ndm_store::ClientToken;
use ndm_types::{AgentLimits, Destination, JobRequest, Source};

/// What an endpoint asks of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Open; the handler limits what is shown or accepted.
    Nothing,
    /// The job in the path is one it asked for.
    Seen,
    /// The job in the path is one it started.
    Started,
    /// The device in the path is one its limits name.
    Device,
    /// And the job there is one it asked for.
    DeviceSeen,
    /// And the job there is one it started.
    DeviceStarted,
}

/// The endpoints open to agents (`route` is the router's pattern). `None`: refused.
pub fn need(method: &Method, route: &str) -> Option<Need> {
    let get = method == Method::GET;
    let post = method == Method::POST;
    match route {
        "/me" if get => Some(Need::Nothing),
        "/jobs" if get || post => Some(Need::Nothing),
        // Checked against the limits like the download itself.
        "/videos/inspect" if post => Some(Need::Nothing),
        "/jobs/{id}" if get => Some(Need::Seen),
        "/jobs/{id}/verify" if post => Some(Need::Seen),
        "/jobs/{id}/pause" | "/jobs/{id}/resume" | "/jobs/{id}/cancel" if post => {
            Some(Need::Started)
        }
        "/devices" if get => Some(Need::Nothing),
        "/devices/{id}/jobs" if get || post => Some(Need::Device),
        "/devices/{id}/jobs/{job}" if get => Some(Need::DeviceSeen),
        "/devices/{id}/jobs/{job}/{action}" if post => Some(Need::DeviceStarted),
        _ => None,
    }
}

/// Whether the limits name this device; `Err` says how to allow it.
pub fn check_device(name: &str, limits: &AgentLimits, id: &str, asked: &str) -> Result<(), String> {
    if limits.devices.iter().any(|d| d == id) {
        return Ok(());
    }
    // The same words whether or not there is such a device.
    Err(format!(
        "this agent may not use the device {asked}. {} --add-device {}`",
        how(name),
        quoted(asked)
    ))
}

/// Which devices may help with a download the agent starts: those it named, or all that its
/// limits name. `Err` says how to allow it.
pub fn check_helpers(
    name: &str,
    limits: &AgentLimits,
    chosen: Option<Vec<String>>,
) -> Result<Vec<String>, String> {
    let Some(chosen) = chosen else {
        if limits.devices.is_empty() {
            return Err(format!(
                "this agent may not use the user's other devices. {} --device NAME`",
                how(name)
            ));
        }
        return Ok(limits.devices.clone());
    };
    for id in &chosen {
        check_device(name, limits, id, id)?;
    }
    Ok(chosen)
}

/// Check where a download comes from; `Err` says what is allowed instead.
pub fn check_source(name: &str, limits: &AgentLimits, req: &JobRequest) -> Result<(), String> {
    match &req.source {
        Source::Http { url } => {
            for u in std::iter::once(url).chain(&req.mirrors) {
                if !limits.allows_host(u) {
                    return Err(format!(
                        "this agent may not download from {0}; allowed: {1}. {2} --add-site {0}`",
                        u.host_str().unwrap_or("there"),
                        limits.hosts.join(", "),
                        how(name),
                    ));
                }
            }
        }
        // The pieces of a video may be anywhere: a list of sites cannot be held to.
        Source::Hls { .. } if !limits.hosts.is_empty() => {
            return Err(format!(
                "this agent may not download videos in pieces, only files from {}",
                limits.hosts.join(", ")
            ));
        }
        Source::Hls { .. } => {}
        Source::Torrent { .. } if !limits.hosts.is_empty() => {
            return Err(format!(
                "this agent may not download torrents, only from {}",
                limits.hosts.join(", ")
            ));
        }
        Source::Torrent { .. } => {}
    }
    Ok(())
}

/// Check a request against the limits; `Err` says what is allowed instead.
pub fn check(name: &str, limits: &AgentLimits, req: &JobRequest) -> Result<(), String> {
    let home = directories::BaseDirs::new().map(|d| d.home_dir().to_owned());
    check_in(home.as_deref(), name, limits, req)
}

/// [`check`] for the home folder `home`.
fn check_in(
    home: Option<&Path>,
    name: &str,
    limits: &AgentLimits,
    req: &JobRequest,
) -> Result<(), String> {
    check_source(name, limits, req)?;
    let path = match &req.dest {
        Destination::CacheOnly => return Ok(()),
        Destination::Dir { path } => path,
        // The one destination that replaces what is there, also a file made after this
        // check by someone else.
        Destination::File { path } => {
            return Err(format!(
                "an agent names a folder to save into, not the file {}",
                path.display()
            ));
        }
    };
    let allowed: Vec<_> = limits.folders.iter().filter_map(|f| real_path(f)).collect();
    let real = real_path(path);
    let inside = |f: &PathBuf| real.as_ref().is_some_and(|p| p.starts_with(f));
    if !limits.folders.is_empty() && !allowed.iter().any(inside) {
        let names: Vec<_> = limits
            .folders
            .iter()
            .map(|f| f.display().to_string())
            .collect();
        return Err(format!(
            "this agent may not save into {}; allowed: {}. {} --add-folder {}`",
            path.display(),
            names.join(", "),
            how(name),
            quoted(&path.display().to_string())
        ));
    }
    let Some(real) = real.as_ref() else {
        return Err(format!("{} cannot be used as a folder", path.display()));
    };
    let Some(home) = home.and_then(real_path) else {
        return Ok(());
    };
    // A torrent brings its own folders, which may be `bin` or `Library`.
    if req.source.is_torrent() && home.starts_with(real) {
        return Err(format!(
            "this agent may not save a torrent into {}; choose a folder inside it",
            path.display()
        ));
    }
    let Some(place) = guarded(&home, real) else {
        return Ok(());
    };
    if allowed.iter().any(|f| f.starts_with(&place) && inside(f)) {
        return Ok(());
    }
    // With no list yet, the list starts with everything, so that nothing is taken away.
    let option = match path.ancestors().last() {
        Some(root) if limits.folders.is_empty() => {
            format!("--folder {} --folder", quoted(&root.display().to_string()))
        }
        _ => "--add-folder".into(),
    };
    Err(format!(
        "this agent may not save into {}, a hidden or program folder. {} {option} {}`",
        path.display(),
        how(name),
        quoted(&path.display().to_string())
    ))
}

/// The hidden, autostart or program folder that `path` is in or is, the innermost one.
/// Both paths are real ones.
fn guarded(home: &Path, path: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    // Python runs what is in these, wherever they are.
    let mut at = PathBuf::new();
    for part in path.components() {
        at.push(part);
        let part = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        if part == "site-packages" || part == "dist-packages" {
            found.push(at.clone());
        }
    }
    if let Ok(rest) = path.strip_prefix(home) {
        let mut at = home.to_owned();
        for (depth, part) in rest.components().enumerate() {
            at.push(part);
            let part = part.as_os_str().to_string_lossy().to_ascii_lowercase();
            let top = depth == 0
                && (part == "bin"
                    || (cfg!(target_os = "macos") && part == "library")
                    || (cfg!(windows) && part == "appdata"));
            if part.starts_with('.') || top {
                found.push(at.clone());
            }
        }
    }
    // By name as well, in case one of them is a link to somewhere else.
    let known = [
        ".config",
        ".local/bin",
        "bin",
        "Library/LaunchAgents",
        "AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup",
        "Documents/PowerShell",
        "Documents/WindowsPowerShell",
    ];
    let set = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    found.extend(
        known
            .iter()
            .map(|k| home.join(k))
            .chain(set.filter(|d| d.is_absolute()))
            .filter_map(|k| real_path(&k))
            .filter(|k| path.starts_with(k)),
    );
    found.into_iter().max_by_key(|p| p.components().count())
}

/// Whether an agent may carry on with a download of `size` bytes (when known); `Err`
/// says how to allow it.
pub fn check_size(name: &str, limits: &AgentLimits, size: Option<u64>) -> Result<(), String> {
    match (limits.max_bytes, size) {
        (Some(max), Some(size)) if size > max => Err(format!(
            "the download has {size} bytes, more than the {max} this agent may fetch. {} --max-size {size}`",
            how(name)
        )),
        _ => Ok(()),
    }
}

/// [`check_size`] for a download on another device. A lower limit cannot be stored there, so
/// what it may carry on with is what is known to fit, or was started with no higher limit.
pub fn check_remote_size(
    name: &str,
    limits: &AgentLimits,
    started_with: Option<u64>,
    size: Option<u64>,
) -> Result<(), String> {
    check_size(name, limits, size)?;
    match limits.max_bytes {
        Some(max) if size.is_none() && started_with.is_none_or(|m| m > max) => Err(format!(
            "the size of this download is not known there, and it was started with a higher limit than the {max} bytes this agent may fetch now"
        )),
        _ => Ok(()),
    }
}

/// Whose decision it is, and the start of the command that changes it.
fn how(name: &str) -> String {
    let name = if name == "default" {
        String::new()
    } else {
        format!(" {}", quoted(name))
    };
    format!("Ask the user: only they may allow it, with `ndm agent set{name}")
}

/// `s` as one shell word.
fn quoted(s: &str) -> String {
    let plain = |c: char| c.is_alphanumeric() || "/._-:\\".contains(c);
    if s.chars().all(plain) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Give a request the size limit, which only the engine can check.
pub fn apply(limits: &AgentLimits, req: &mut JobRequest) {
    let max = &mut req.policy.max_file_bytes;
    *max = match (*max, limits.max_bytes) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
}

/// The client's limits, if it is an agent.
pub fn limits_of(client: &ClientToken) -> Option<&AgentLimits> {
    (client.scope == ndm_types::ClientScope::Agent).then_some(&client.limits)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn into(dir: &Path) -> JobRequest {
        JobRequest::http_to_dir("https://example.org/f", dir).expect("request")
    }

    #[test]
    fn folders_cannot_be_escaped() {
        let tmp = tempfile::tempdir().expect("tmp");
        let ok = tmp.path().join("ok");
        let other = tmp.path().join("other");
        std::fs::create_dir_all(ok.join("sub")).expect("dir");
        std::fs::create_dir_all(&other).expect("dir");
        let l = AgentLimits {
            folders: vec![ok.clone()],
            ..AgentLimits::default()
        };
        for good in [ok.clone(), ok.join("sub"), ok.join("new/deep")] {
            assert!(check("default", &l, &into(&good)).is_ok(), "{good:?}");
        }
        for bad in [
            other.clone(),
            tmp.path().to_path_buf(),
            tmp.path().join("ok2"),
            ok.join("../other"),
            ok.join("new/../../other"),
        ] {
            let e = check("default", &l, &into(&bad)).expect_err("outside");
            assert!(e.contains("allowed"), "{e}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&other, ok.join("way-out")).expect("link");
            symlink(tmp.path().join("nowhere"), ok.join("dangling")).expect("link");
            symlink(&ok, tmp.path().join("way-in")).expect("link");
            assert!(check("default", &l, &into(&ok.join("way-out"))).is_err());
            assert!(check("default", &l, &into(&ok.join("way-out/new"))).is_err());
            assert!(check("default", &l, &into(&ok.join("dangling/x"))).is_err());
            assert!(check("default", &l, &into(&tmp.path().join("way-in/x"))).is_ok());
        }
    }

    #[test]
    fn mirrors_torrents_and_existing_files() {
        let tmp = tempfile::tempdir().expect("tmp");
        let l = AgentLimits {
            hosts: vec!["example.org".into()],
            ..AgentLimits::default()
        };
        let mut r = into(tmp.path());
        assert!(check("default", &l, &r).is_ok());
        r.mirrors = vec!["https://evil.example/f".parse().expect("url")];
        assert!(check("default", &l, &r).is_err());
        let magnet = format!("magnet:?xt=urn:btih:{}", "a".repeat(40));
        r = JobRequest::to_dir(Source::magnet(&magnet).expect("magnet"), tmp.path());
        assert!(check("default", &l, &r).is_err());
        assert!(check("default", &AgentLimits::default(), &r).is_ok());

        // Its pieces may be anywhere, so a list of sites refuses it.
        let video = Source::hls("https://example.org/v.m3u8", None).expect("source");
        r = JobRequest::to_dir(video, tmp.path());
        assert!(check("default", &l, &r).is_err());
        assert!(check("default", &AgentLimits::default(), &r).is_ok());

        // A file name may be taken by the time the download is done.
        r = into(tmp.path());
        r.dest = Destination::File {
            path: tmp.path().join("not-there-yet"),
        };
        assert!(check("default", &AgentLimits::default(), &r).is_err());
    }

    #[test]
    fn hidden_and_program_folders_need_to_be_named() {
        let tmp = tempfile::tempdir().expect("tmp");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).expect("dir");
        let say = |l: &AgentLimits, dir: &Path| check_in(Some(&home), "default", l, &into(dir));
        let limited = |f: &[&Path]| AgentLimits {
            folders: f.iter().map(|f| f.to_path_buf()).collect(),
            ..AgentLimits::default()
        };
        let any = AgentLimits::default();
        let whole = limited(&[&home]);
        for bad in [
            ".config/autostart",
            ".local/bin",
            ".ssh",
            "bin",
            "bin/sub",
            "projects/.git/hooks",
            "venv/lib/python3/site-packages/x",
            "Library/LaunchAgents",
            "AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup",
        ] {
            assert!(say(&any, &home.join(bad)).is_err(), "{bad}");
            assert!(say(&whole, &home.join(bad)).is_err(), "{bad}");
        }
        for good in ["", "Downloads", "projects/bin", "models/a.b"] {
            assert!(say(&any, &home.join(good)).is_ok(), "{good}");
        }
        // Naming the folder, or one inside it, is the person's word.
        let config = home.join(".config");
        let named = limited(&[&home, &config]);
        assert!(say(&named, &config.join("autostart")).is_ok());
        assert!(say(&named, &home.join(".ssh")).is_err());
        let inner = limited(&[&home.join(".local/share/app")]);
        assert!(say(&inner, &home.join(".local/share/app/x")).is_ok());
        // An outer hidden folder does not stand for a program folder inside it.
        let local = limited(&[&home.join(".local")]);
        assert!(say(&local, &home.join(".local/share")).is_ok());
        assert!(say(&local, &home.join(".local/bin")).is_err());

        // What the refusal says to run is enough, and takes nothing away.
        let e = say(&any, &config).expect_err("hidden");
        let root = home.ancestors().last().expect("root");
        assert!(
            e.ends_with(&format!(
                "`ndm agent set --folder {} --folder {}`",
                quoted(&root.display().to_string()),
                quoted(&config.display().to_string())
            )),
            "{e}"
        );

        let magnet = format!("magnet:?xt=urn:btih:{}", "a".repeat(40));
        let torrent = |dir: &Path| {
            let r = JobRequest::to_dir(Source::magnet(&magnet).expect("magnet"), dir);
            check_in(Some(&home), "default", &any, &r)
        };
        assert!(torrent(&home).is_err() && torrent(tmp.path()).is_err());
        assert!(torrent(&home.join("Downloads")).is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dotfiles = home.join("dotfiles");
            std::fs::create_dir_all(dotfiles.join("config")).expect("dir");
            symlink(dotfiles.join("config"), &config).expect("link");
            assert!(say(&any, &dotfiles.join("config/autostart")).is_err());
            assert!(say(&limited(&[&config]), &config.join("x")).is_ok());
            std::fs::create_dir_all(home.join(".ssh")).expect("dir");
            std::fs::create_dir_all(home.join("Downloads")).expect("dir");
            symlink(home.join(".ssh"), home.join("Downloads/keys")).expect("link");
            assert!(say(&any, &home.join("Downloads/keys")).is_err());
        }
    }

    #[test]
    fn helpers_are_devices_the_agent_may_use() {
        let l = AgentLimits {
            devices: vec!["d1-a".into(), "d1-b".into()],
            ..AgentLimits::default()
        };
        let ask = |l: &AgentLimits, c: Option<&[&str]>| {
            check_helpers(
                "default",
                l,
                c.map(|c| c.iter().map(|s| (*s).into()).collect()),
            )
        };
        assert_eq!(ask(&l, None).expect("both"), ["d1-a", "d1-b"]);
        assert_eq!(ask(&l, Some(&["d1-b"])).expect("one"), ["d1-b"]);
        assert!(ask(&l, Some(&["d1-b", "d1-c"])).is_err());
        let e = ask(&AgentLimits::default(), None).expect_err("none is not all");
        assert!(e.contains("ndm agent set --device NAME"), "{e}");
    }

    #[test]
    fn a_lower_size_limit_holds_for_what_is_carried_on() {
        let l = AgentLimits {
            max_bytes: Some(100),
            ..AgentLimits::default()
        };
        let ask = |started, size| check_remote_size("default", &l, started, size);
        assert!(ask(Some(100), None).is_ok() && ask(None, Some(100)).is_ok());
        assert!(ask(None, None).is_err() && ask(Some(101), None).is_err());
        assert!(ask(Some(100), Some(101)).is_err());
        let any = AgentLimits::default();
        assert!(check_remote_size("default", &any, None, None).is_ok());
    }

    #[test]
    fn a_refusal_says_how_to_allow_it() {
        let l = AgentLimits {
            folders: vec!["/models".into()],
            ..AgentLimits::default()
        };
        let say = |name: &str, dir: &str| check(name, &l, &into(Path::new(dir))).expect_err("no");
        assert!(
            say("default", "/exports").ends_with("`ndm agent set --add-folder /exports`"),
            "{}",
            say("default", "/exports")
        );
        // Text from the agent stays one word of the command.
        assert!(say("ci", "/a b; rm -rf ~").ends_with("set ci --add-folder '/a b; rm -rf ~'`"));
        assert!(say("ci", "/it's").ends_with(r"'/it'\''s'`"));
    }
}
