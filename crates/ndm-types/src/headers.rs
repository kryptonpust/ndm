//! Which request headers carry credentials, and how much of a `Referer` goes where.

use url::Url;

/// Headers that say nothing about who is asking. Every other header of a job is taken
/// for a secret: a site can name its login header anything.
const HARMLESS: [&str; 18] = [
    "accept",
    "accept-encoding",
    "accept-language",
    "cache-control",
    "dnt",
    "if-range",
    "origin",
    "pragma",
    "priority",
    "range",
    "referer",
    "sec-ch-ua",
    "sec-ch-ua-mobile",
    "sec-ch-ua-platform",
    "sec-fetch-dest",
    "sec-fetch-mode",
    "sec-fetch-site",
    "user-agent",
];

/// True if the value of `name` is a secret: never shown outside the daemon, not kept
/// after the download, and sent only to the origin of the job's own URL
/// (architecture §4.3). Names are case-insensitive.
pub fn is_secret_header(name: &str) -> bool {
    !HARMLESS.iter().any(|s| name.eq_ignore_ascii_case(s))
}

/// What a request for `target` says it came from: the whole `referer` to its own origin,
/// only its origin to another one, and nothing from https to http.
pub fn referer_for(referer: &str, target: &Url) -> Option<String> {
    let Ok(from) = Url::parse(referer) else {
        // Not an address: nothing to cut from it.
        return Some(referer.to_owned());
    };
    if from.scheme() == "https" && target.scheme() == "http" {
        return None;
    }
    Some(if from.origin() == target.origin() {
        referer.to_owned()
    } else {
        format!("{}/", from.origin().ascii_serialization())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_header_is_a_secret() {
        for name in [
            "Authorization",
            "Cookie",
            "PRIVATE-TOKEN",
            "X-Auth-Token",
            "X-JFrog-Art-Api",
            "x-anything",
        ] {
            assert!(is_secret_header(name), "{name}");
        }
        for name in ["User-Agent", "REFERER", "Accept", "Range", "Sec-Fetch-Mode"] {
            assert!(!is_secret_header(name), "{name}");
        }
    }

    #[test]
    fn another_site_learns_only_the_origin() {
        let page = "https://a.example/private/list?key=1";
        let to = |t: &str| referer_for(page, &Url::parse(t).expect("url"));
        assert_eq!(to("https://a.example/f").as_deref(), Some(page));
        assert_eq!(
            to("https://cdn.example/f").as_deref(),
            Some("https://a.example/")
        );
        assert_eq!(to("http://a.example/f"), None);
    }
}
