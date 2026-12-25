//! Parsing what a launch carries: one argument per thing to open.

use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use url::Url;

/// The longest argument we look at (a magnet link with many trackers is a few KiB).
pub const MAX_ARG_BYTES: usize = 8 * 1024;

/// What a link or file asks the app to do. Every variant ends in the add
/// dialog (or just the window); none starts a download by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Open the add dialog with this `http(s)` or `magnet:` link filled in.
    Url(String),
    /// Open the add dialog with this `.torrent` file chosen.
    TorrentFile(PathBuf),
    /// Just bring the window up (`ndm:open`).
    Show,
}

impl Target {
    /// The text that stands for this target when it is sent to the running
    /// instance. [`parse_arg`] turns it back into the same target.
    pub fn to_arg(&self) -> String {
        match self {
            Target::Url(u) => u.clone(),
            Target::TorrentFile(p) => p.display().to_string(),
            Target::Show => "ndm:open".to_owned(),
        }
    }
}

/// Why an argument was not accepted. The text is for logs, not for people:
/// a refused link simply does nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    /// Longer than [`MAX_ARG_BYTES`].
    #[error("argument is too long")]
    TooLong,
    /// Contains a control character or white space where none is allowed.
    #[error("argument contains a control character or space")]
    Control,
    /// `ndm:` followed by something that is not `add` or `open`.
    #[error("unknown ndm: action")]
    UnknownAction,
    /// `ndm:add` without exactly one `url`, or with other parameters.
    #[error("ndm:add needs exactly one url parameter")]
    BadParams,
    /// The inner link is not `http(s)` or `magnet:`.
    #[error("only http, https and magnet links can be added")]
    BadInnerScheme,
    /// Not a link or a `.torrent` file we know.
    #[error("not a link or .torrent file")]
    Unknown,
}

/// What a whole launch asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
    /// Accepted targets, in order.
    pub targets: Vec<Target>,
    /// How many arguments were refused.
    pub refused: usize,
}

impl Launch {
    /// Everything on the command line that is not an option. Options are the
    /// app's own flags (`--theme`, ...) and are never read from here; after a
    /// bare `--` every argument is a target, even one that starts with `-`
    /// (registered handlers are `ndm-desktop -- "<link>"`).
    ///
    /// The value of an option that takes one (`--theme dark`) is not a target
    /// either: list those in `takes_value`.
    pub fn from_args(args: &[String], takes_value: &[&str], cwd: Option<&Path>) -> Launch {
        let mut out = Launch::default();
        let mut after_dashes = false;
        let mut skip = false;
        for a in args {
            if skip {
                skip = false;
                continue;
            }
            if !after_dashes {
                if a == "--" {
                    after_dashes = true;
                    continue;
                }
                if a.starts_with('-') {
                    skip = takes_value.contains(&a.as_str());
                    continue;
                }
            }
            match parse_arg(a, cwd) {
                Ok(t) => out.targets.push(t),
                Err(_) => out.refused += 1,
            }
        }
        out
    }
}

fn check_text(s: &str) -> Result<(), LinkError> {
    if s.len() > MAX_ARG_BYTES {
        return Err(LinkError::TooLong);
    }
    if s.chars().any(char::is_control) {
        return Err(LinkError::Control);
    }
    Ok(())
}

/// Parse one argument: a `magnet:` link, an `http(s)` link, an `ndm:` link, a
/// `file://` URL or a path to a `.torrent` file (relative paths are made
/// absolute against `cwd`).
pub fn parse_arg(arg: &str, cwd: Option<&Path>) -> Result<Target, LinkError> {
    let arg = arg.trim();
    check_text(arg)?;
    let lower = arg.to_ascii_lowercase();
    if lower.starts_with("ndm:") {
        return parse_ndm_scheme(arg);
    }
    if lower.starts_with("magnet:") || lower.starts_with("http://") || lower.starts_with("https://")
    {
        return inner_link(arg).map(Target::Url);
    }
    if lower.starts_with("file://") {
        let url = Url::parse(arg).map_err(|_| LinkError::Unknown)?;
        let path = url.to_file_path().map_err(|()| LinkError::Unknown)?;
        return torrent_path(&path, cwd);
    }
    // Any other `scheme:thing` is refused rather than treated as a relative path
    // (a Windows drive letter is one letter and has a slash after it: a path).
    if let Some((scheme, _)) = arg.split_once(':')
        && scheme.len() > 1
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        && !arg.contains(['/', '\\'])
    {
        return Err(LinkError::BadInnerScheme);
    }
    torrent_path(Path::new(arg), cwd)
}

fn torrent_path(p: &Path, cwd: Option<&Path>) -> Result<Target, LinkError> {
    let is_torrent = p
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("torrent"));
    if !is_torrent {
        return Err(LinkError::Unknown);
    }
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.ok_or(LinkError::Unknown)?.join(p)
    };
    Ok(Target::TorrentFile(abs))
}

/// An `http(s)` or `magnet:` link as the add dialog may receive it.
fn inner_link(s: &str) -> Result<String, LinkError> {
    check_text(s)?;
    if s.chars().any(char::is_whitespace) {
        return Err(LinkError::Control);
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        // `magnet:?xt=urn:btih:...` is not a hierarchical URL; check the query shape.
        let q = s[7..].strip_prefix('?').ok_or(LinkError::BadInnerScheme)?;
        if !q
            .split('&')
            .any(|kv| kv.to_ascii_lowercase().starts_with("xt="))
        {
            return Err(LinkError::BadInnerScheme);
        }
        return Ok(s.to_owned());
    }
    let url = Url::parse(s).map_err(|_| LinkError::BadInnerScheme)?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(LinkError::BadInnerScheme);
    }
    Ok(s.to_owned())
}

/// Whether `link` is an address of this computer or of a network it is on, as far as the
/// address itself tells (a public name that leads to such an address is not seen). A link
/// from outside to one is not asked anything until the person acts.
pub fn is_local(link: &str) -> bool {
    fn v4(ip: std::net::Ipv4Addr) -> bool {
        let [a, b, ..] = ip.octets();
        ip.is_loopback()
            || ip.is_private()
            || ip.is_link_local()
            || ip.is_broadcast()
            || ip.is_multicast()
            || a == 0
            // Shared address space (RFC 6598).
            || (a == 100 && (64..128).contains(&b))
    }
    let Ok(url) = Url::parse(link.trim()) else {
        return false;
    };
    match url.host() {
        Some(url::Host::Ipv4(ip)) => v4(ip),
        Some(url::Host::Ipv6(ip)) => {
            let first = ip.segments()[0];
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || first & 0xfe00 == 0xfc00
                || first & 0xff80 == 0xfe80
                || ip.to_ipv4().is_some_and(v4)
        }
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            // A name without a dot is one of the local network.
            !name.contains('.')
                || [".localhost", ".local", ".lan", ".home.arpa", ".internal"]
                    .iter()
                    .any(|end| name.ends_with(end))
        }
        // A magnet link names no host.
        None => false,
    }
}

/// The `ndm:` scheme (`docs/ndm-scheme.md`): `ndm:open` and `ndm:add?url=<link>`,
/// nothing else. `ndm://add?...` is accepted too (some browsers insert the slashes).
pub fn parse_ndm_scheme(arg: &str) -> Result<Target, LinkError> {
    check_text(arg)?;
    let rest = match arg.get(..4) {
        Some(p) if p.eq_ignore_ascii_case("ndm:") => &arg[4..],
        _ => return Err(LinkError::Unknown),
    };
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (action, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let action = action.trim_end_matches('/');
    match action.to_ascii_lowercase().as_str() {
        "open" => {
            if query.is_some_and(|q| !q.is_empty()) {
                return Err(LinkError::BadParams);
            }
            Ok(Target::Show)
        }
        "add" => {
            let q = query.ok_or(LinkError::BadParams)?;
            let mut url = None;
            for pair in q.split('&').filter(|p| !p.is_empty()) {
                let (k, v) = pair.split_once('=').ok_or(LinkError::BadParams)?;
                if k != "url" || url.is_some() {
                    return Err(LinkError::BadParams);
                }
                // `+` is a plus here, not a space: the inner link is percent-encoded as a whole.
                url = Some(
                    percent_decode_str(v)
                        .decode_utf8()
                        .map_err(|_| LinkError::BadParams)?
                        .into_owned(),
                );
            }
            let url = url.ok_or(LinkError::BadParams)?;
            // The inner link goes through the same checks as a pasted one. It is never an `ndm:`
            // link itself (a link that adds a link that adds a link).
            inner_link(&url).map(Target::Url)
        }
        _ => Err(LinkError::UnknownAction),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAGNET: &str = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=x";

    #[test]
    fn addresses_of_the_local_network_are_told_apart() {
        for yes in [
            "http://192.168.1.1/x.m3u8",
            "http://127.0.0.1:8080/",
            "http://2130706433/",
            "http://10.0.0.1/a",
            "http://169.254.169.254/latest",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:192.168.0.1]/",
            "http://localhost./x",
            "http://router/x",
            "http://nas.local/x",
            "http://box.lan/x",
        ] {
            assert!(is_local(yes), "{yes}");
        }
        for no in [
            "https://example.org/a.m3u8",
            "http://8.8.8.8/",
            MAGNET,
            "nonsense",
        ] {
            assert!(!is_local(no), "{no}");
        }
    }

    #[test]
    fn plain_links() {
        assert_eq!(parse_arg(MAGNET, None), Ok(Target::Url(MAGNET.to_owned())));
        assert_eq!(
            parse_arg("HTTPS://example.org/a.iso", None),
            Ok(Target::Url("HTTPS://example.org/a.iso".to_owned()))
        );
        for bad in ["magnet:?dn=nothing", "javascript:alert(1)", "https://"] {
            assert_eq!(
                parse_arg(bad, None),
                Err(LinkError::BadInnerScheme),
                "{bad}"
            );
        }
    }

    #[test]
    fn other_schemes_are_unknown() {
        assert_eq!(
            parse_arg("ftp://example.org/a", None),
            Err(LinkError::Unknown)
        );
    }

    #[test]
    fn ndm_add_and_open() {
        assert_eq!(
            parse_arg(
                "ndm:add?url=https%3A%2F%2Fexample.org%2Fa.iso%3Fx%3D1%26y%3D2",
                None
            ),
            Ok(Target::Url("https://example.org/a.iso?x=1&y=2".to_owned()))
        );
        let magnet = format!(
            "ndm:add?url={}",
            percent_encoding::utf8_percent_encode(MAGNET, percent_encoding::NON_ALPHANUMERIC)
        );
        assert_eq!(parse_arg(&magnet, None), Ok(Target::Url(MAGNET.to_owned())));
        assert_eq!(parse_arg("ndm:open", None), Ok(Target::Show));
        assert_eq!(parse_arg("NDM://open/", None), Ok(Target::Show));
        assert_eq!(
            parse_arg("ndm://add?url=https%3A%2F%2Fexample.org%2Fa.iso", None),
            Ok(Target::Url("https://example.org/a.iso".to_owned()))
        );
    }

    #[test]
    fn ndm_rejects_everything_else() {
        for (arg, want) in [
            ("ndm:delete?id=1", LinkError::UnknownAction),
            ("ndm:settings?x=1", LinkError::UnknownAction),
            ("ndm:run?cmd=ls", LinkError::UnknownAction),
            ("ndm:", LinkError::UnknownAction),
            ("ndm:add", LinkError::BadParams),
            ("ndm:add?", LinkError::BadParams),
            ("ndm:add?u=https%3A%2F%2Fa.org%2Fx", LinkError::BadParams),
            (
                "ndm:add?url=https%3A%2F%2Fa.org%2Fx&start=1",
                LinkError::BadParams,
            ),
            (
                "ndm:add?url=https%3A%2F%2Fa.org%2Fx&url=https%3A%2F%2Fb.org%2Fy",
                LinkError::BadParams,
            ),
            ("ndm:open?now=1", LinkError::BadParams),
            (
                "ndm:add?url=file%3A%2F%2F%2Fetc%2Fpasswd",
                LinkError::BadInnerScheme,
            ),
            (
                "ndm:add?url=ftp%3A%2F%2Fa.org%2Fx",
                LinkError::BadInnerScheme,
            ),
            (
                "ndm:add?url=javascript%3Aalert(1)",
                LinkError::BadInnerScheme,
            ),
            ("ndm:add?url=ndm%3Aopen", LinkError::BadInnerScheme),
            (
                "ndm:add?url=ndm%3Aadd%3Furl%3Dhttps%253A%252F%252Fa.org",
                LinkError::BadInnerScheme,
            ),
            ("ndm:add?url=https%3A%2F%2Fa.org%2F%0Ax", LinkError::Control),
            ("ndm:add?url=%ff", LinkError::BadParams),
        ] {
            assert_eq!(parse_arg(arg, None), Err(want), "{arg}");
        }
    }

    #[test]
    fn oversized_and_control_characters() {
        let long = format!("https://example.org/{}", "a".repeat(MAX_ARG_BYTES));
        assert_eq!(parse_arg(&long, None), Err(LinkError::TooLong));
        let long_ndm = format!("ndm:add?url={}", "a".repeat(MAX_ARG_BYTES));
        assert_eq!(parse_arg(&long_ndm, None), Err(LinkError::TooLong));
        assert_eq!(
            parse_arg("https://a.org/\u{7}", None),
            Err(LinkError::Control)
        );
        assert_eq!(parse_arg("https://a.org/ x", None), Err(LinkError::Control));
    }

    /// A full path, as this system writes one.
    const A: &str = if cfg!(windows) {
        "C:/tmp/a.torrent"
    } else {
        "/tmp/a.torrent"
    };

    #[test]
    fn torrent_files() {
        let cwd = Path::new("/home/me");
        assert_eq!(parse_arg(A, Some(cwd)), Ok(Target::TorrentFile(A.into())));
        assert_eq!(
            parse_arg("Downloads/B.TORRENT", Some(cwd)),
            Ok(Target::TorrentFile("/home/me/Downloads/B.TORRENT".into()))
        );
        assert_eq!(
            parse_arg(
                if cfg!(windows) {
                    "file:///C:/a%20b.torrent"
                } else {
                    "file:///a%20b.torrent"
                },
                None
            ),
            Ok(Target::TorrentFile(
                if cfg!(windows) {
                    "C:/a b.torrent"
                } else {
                    "/a b.torrent"
                }
                .into()
            ))
        );
        assert_eq!(parse_arg("/tmp/a.txt", Some(cwd)), Err(LinkError::Unknown));
        assert_eq!(parse_arg("a.torrent", None), Err(LinkError::Unknown));
        assert_eq!(
            parse_arg("file:///etc/passwd", None),
            Err(LinkError::Unknown)
        );
    }

    #[test]
    fn to_arg_round_trips() {
        for t in [
            Target::Url(MAGNET.to_owned()),
            Target::Url("https://example.org/a.iso".to_owned()),
            Target::TorrentFile(A.into()),
            Target::Show,
        ] {
            assert_eq!(parse_arg(&t.to_arg(), None), Ok(t));
        }
    }

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn launch_reads_targets_not_flags() {
        let l = Launch::from_args(
            &args(&["--theme", "dark", "--background", MAGNET, A, "bogus:thing"]),
            &["--theme"],
            None,
        );
        assert_eq!(
            l.targets,
            vec![
                Target::Url(MAGNET.to_owned()),
                Target::TorrentFile(A.into())
            ]
        );
        assert_eq!(l.refused, 1);
    }

    #[test]
    fn after_double_dash_nothing_is_a_flag() {
        let l = Launch::from_args(&args(&["--", "--trash", MAGNET]), &[], None);
        assert_eq!(l.targets, vec![Target::Url(MAGNET.to_owned())]);
        assert_eq!(
            l.refused, 1,
            "`--trash` is refused as a target, never run as a flag"
        );
    }
}
