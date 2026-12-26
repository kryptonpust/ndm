//! The addresses of YouTube videos. Only the desktop programs take them (see
//! `ndm_engine`); everywhere else the site is closed.

use url::Url;

/// The one address of the video behind `url`, whatever form the link has
/// (`watch?v=`, `youtu.be/`, `shorts/`, `live/`, `embed/`), so that the same video is
/// the same download. `None` for anything else, such as a playlist or a channel.
pub fn youtube_page(url: &str) -> Option<Url> {
    let url = Url::parse(url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.');
    let mut path = url.path_segments()?;
    let first = path.next().unwrap_or_default();
    let id = match host {
        "youtu.be" | "www.youtu.be" => first.to_owned(),
        "youtube.com"
        | "www.youtube.com"
        | "m.youtube.com"
        | "music.youtube.com"
        | "youtube-nocookie.com"
        | "www.youtube-nocookie.com" => match first {
            "watch" => url.query_pairs().find(|(k, _)| k == "v")?.1.into_owned(),
            "shorts" | "live" | "embed" | "v" => path.next()?.to_owned(),
            _ => return None,
        },
        _ => return None,
    };
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if id.len() != 11 || !id.chars().all(plain) {
        return None;
    }
    Url::parse(&format!("https://www.youtube.com/watch?v={id}")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_of_a_link_is_one_address() {
        let one = "https://www.youtube.com/watch?v=jNQXAC9IVRw";
        for link in [
            one,
            "http://youtube.com/watch?list=PL1&v=jNQXAC9IVRw&t=5s#x",
            "https://M.YouTube.com/watch?v=jNQXAC9IVRw",
            "https://music.youtube.com/watch?v=jNQXAC9IVRw",
            "https://youtu.be/jNQXAC9IVRw?si=abc",
            "https://www.youtube.com/shorts/jNQXAC9IVRw",
            "https://www.youtube.com/live/jNQXAC9IVRw?feature=share",
            "https://www.youtube-nocookie.com/embed/jNQXAC9IVRw",
        ] {
            assert_eq!(youtube_page(link).expect(link).as_str(), one);
        }
    }

    #[test]
    fn other_addresses_are_none() {
        for link in [
            "https://www.youtube.com/",
            "https://www.youtube.com/playlist?list=PL1",
            "https://www.youtube.com/@channel",
            "https://www.youtube.com/watch?v=short",
            "https://www.youtube.com/watch?v=jNQXAC9IV%2Fw",
            "https://youtube.com.evil.example/watch?v=jNQXAC9IVRw",
            "https://youtube.com@evil.example/watch?v=jNQXAC9IVRw",
            "https://notyoutube.com/watch?v=jNQXAC9IVRw",
            "ftp://youtube.com/watch?v=jNQXAC9IVRw",
            "not a link",
        ] {
            assert_eq!(youtube_page(link), None, "{link}");
        }
    }
}
