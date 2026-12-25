//! Small text helpers for links and file names. No `url` crate: the view layer
//! only needs to *show* things, never to fetch them.

/// The part of a link after `scheme://`, without user info; `None` if there is no scheme.
fn after_scheme(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    Some(rest)
}

/// Host of an http(s) link (no user info, no port): `"cdimage.debian.org"`.
pub fn host(url: &str) -> Option<String> {
    let rest = after_scheme(url.trim())?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next()?;
    let host = match hostport.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => hostport.split(':').next()?,
    };
    (!host.is_empty()).then(|| host.to_owned())
}

/// The path of a link without query and fragment: `"/a/b/file.iso"`.
fn path(url: &str) -> Option<&str> {
    let rest = after_scheme(url)?;
    let slash = rest.find(['/', '?', '#'])?;
    let tail = &rest[slash..];
    let tail = tail.split(['?', '#']).next().unwrap_or("");
    Some(tail)
}

/// Decode `%XX` escapes (invalid ones are kept as they are).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// What a magnet link (or the `torrent:<hash>` form of a `.torrent` source) is called
/// until the torrent's own name is known: its `dn` parameter, else `Torrent c12fe1c0`.
pub fn magnet_name(url: &str) -> Option<String> {
    let url = url.trim();
    if let Some(query) = url.strip_prefix("magnet:?") {
        let mut hash = None;
        for pair in query.split('&') {
            match pair.split_once('=') {
                Some(("dn", v)) => {
                    let n = percent_decode(&v.replace('+', " "));
                    let n = n.trim();
                    if !n.is_empty() && !n.contains(['/', '\\', '\0']) {
                        return Some(n.to_owned());
                    }
                }
                Some(("xt", v)) => hash = v.strip_prefix("urn:btih:").map(str::to_owned),
                _ => {}
            }
        }
        return hash.map(|h| format!("Torrent {}", h.chars().take(8).collect::<String>()));
    }
    url.strip_prefix("torrent:")
        .map(|h| format!("Torrent {}", h.chars().take(8).collect::<String>()))
}

/// The last path segment of a link, decoded: `"ubuntu.iso"`. `None` for a bare host.
pub fn file_name(url: &str) -> Option<String> {
    let p = path(url.trim())?;
    let last = p.rsplit('/').next()?;
    let name = percent_decode(last);
    let name = name.trim();
    (!name.is_empty() && !name.contains(['/', '\\', '\0'])).then(|| name.to_owned())
}

/// Where a link comes from, for the details pane: host plus the first folder of the
/// path (`"huggingface.co/meta-llama"`). Never the query, user info or fragment.
pub fn source_label(url: &str) -> String {
    let Some(h) = host(url) else {
        return url.trim().to_owned();
    };
    // Only folders count: the last segment is the file name.
    let first = path(url.trim())
        .and_then(|p| p.rsplit_once('/').map(|(d, _)| d))
        .and_then(|d| d.split('/').find(|s| !s.is_empty()))
        .unwrap_or("");
    if first.is_empty() {
        h
    } else {
        format!("{h}/{}", percent_decode(first))
    }
}

/// Replace a leading home directory by `~`.
pub fn tilde(path: &str, home: Option<&str>) -> String {
    if let Some(h) = home.filter(|h| !h.is_empty()) {
        if path == h {
            return "~".into();
        }
        let sep = if h.ends_with(['/', '\\']) { "" } else { "/" };
        if let Some(rest) = path.strip_prefix(&format!("{h}{sep}")) {
            return format!("~/{rest}");
        }
    }
    path.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_never_leak_credentials() {
        assert_eq!(
            host("https://user:pw@example.com:8080/x?token=1").as_deref(),
            Some("example.com")
        );
        assert_eq!(host("http://[::1]:80/x").as_deref(), Some("::1"));
        assert_eq!(host("example.com/x"), None);
        assert_eq!(host("https:///x"), None);
    }

    #[test]
    fn names_and_sources() {
        assert_eq!(
            file_name("https://h/a/b%20c.iso?x=1#f").as_deref(),
            Some("b c.iso")
        );
        assert_eq!(file_name("https://h/").as_deref(), None);
        assert_eq!(file_name("https://h").as_deref(), None);
        assert_eq!(file_name("https://h/a/..%2Fx").as_deref(), None);
        assert_eq!(
            source_label("https://huggingface.co/meta-llama/f.gguf?download=true"),
            "huggingface.co/meta-llama"
        );
        assert_eq!(source_label("https://h.org/f.iso"), "h.org");
        assert_eq!(source_label("https://h.org/a/b/c/f.iso"), "h.org/a");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz%41"), "%zzA");
    }

    #[test]
    fn magnet_names() {
        assert_eq!(
            magnet_name(
                "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a&dn=My+Pack%21"
            )
            .as_deref(),
            Some("My Pack!")
        );
        assert_eq!(
            magnet_name("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a").as_deref(),
            Some("Torrent c12fe1c0")
        );
        assert_eq!(
            magnet_name("torrent:c12fe1c06bba").as_deref(),
            Some("Torrent c12fe1c0")
        );
        assert_eq!(magnet_name("https://h/f"), None);
    }

    #[test]
    fn tilde_paths() {
        assert_eq!(tilde("/home/a/models", Some("/home/a")), "~/models");
        assert_eq!(tilde("/home/a", Some("/home/a")), "~");
        assert_eq!(tilde("/home/ab/x", Some("/home/a")), "/home/ab/x");
        assert_eq!(tilde("/srv/x", None), "/srv/x");
    }
}
