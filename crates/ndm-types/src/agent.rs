//! What an agent may download, and where to (architecture §6.1).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use url::Url;

/// Limits of one agent. The default has none. Kept with the agent's token and enforced
/// by the daemon, whatever program uses the token.
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentLimits {
    /// Folders it may save into, subfolders included. Empty: anywhere.
    #[cfg_attr(feature = "openapi", schema(value_type = Vec<String>))]
    pub folders: Vec<PathBuf>,
    /// Sites it may download from: `example.org`, or `*.example.org` for every
    /// subdomain. Empty: any site. With a list, torrents are refused: they have no site.
    pub hosts: Vec<String>,
    /// Largest download in bytes.
    pub max_bytes: Option<u64>,
    /// The person's other devices it may start downloads on (device ids). Unlike the lists
    /// above, empty means none.
    pub devices: Vec<String>,
}

impl AgentLimits {
    /// Bring hosts to lower case and refuse what could never match or is not absolute.
    pub fn validate(&mut self) -> Result<(), String> {
        if let Some(f) = self.folders.iter().find(|f| !f.is_absolute()) {
            return Err(format!(
                "the folder {} must be an absolute path",
                f.display()
            ));
        }
        if self.max_bytes == Some(0) {
            return Err("the largest size cannot be 0".into());
        }
        for h in &mut self.hosts {
            *h = h.trim().trim_end_matches('.').to_ascii_lowercase();
            let name = h.strip_prefix("*.").unwrap_or(h);
            // Written the way URLs carry it (international names become xn--...).
            let parsed = Url::parse(&format!("http://{name}/"));
            if name.is_empty()
                || name.contains('*')
                || parsed.ok().and_then(|u| u.host_str().map(|p| p != name)) != Some(false)
            {
                return Err(format!(
                    "{h:?} is not a site; write a host name like example.org or *.example.org"
                ));
            }
        }
        Ok(())
    }

    /// Whether `url`'s site is allowed.
    pub fn allows_host(&self, url: &Url) -> bool {
        let host = url
            .host_str()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        self.hosts.is_empty()
            || self.hosts.iter().any(|h| match h.strip_prefix("*.") {
                Some(domain) => host
                    .strip_suffix(domain)
                    .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
                None => host == *h,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(h: &[&str]) -> AgentLimits {
        let mut l = AgentLimits {
            hosts: h.iter().map(ToString::to_string).collect(),
            ..AgentLimits::default()
        };
        l.validate().expect("valid");
        l
    }

    #[test]
    fn host_patterns() {
        let l = hosts(&["HuggingFace.co", "*.example.org"]);
        let ok = |u: &str| l.allows_host(&Url::parse(u).expect("url"));
        assert!(ok("https://huggingface.co/x") && ok("https://huggingface.co:8443/x"));
        assert!(ok("https://HUGGINGFACE.CO./x"));
        assert!(ok("https://a.example.org") && ok("https://a.b.example.org"));
        for no in [
            "https://evil-huggingface.co",
            "https://huggingface.co.evil.com",
            "https://huggingface.co@evil.com/",
            "https://evil.com/huggingface.co",
            "https://example.org",
            "https://notexample.org",
            "https://cdn.huggingface.co",
        ] {
            assert!(!ok(no), "{no}");
        }
        assert!(AgentLimits::default().allows_host(&Url::parse("http://x").expect("url")));
    }

    #[test]
    fn bad_limits_are_refused() {
        for h in [
            "",
            "*",
            "*.",
            "https://x.org",
            "x.org/path",
            "x.org:80",
            "a b",
            "u@x.org",
            "*.*.org",
        ] {
            let mut l = AgentLimits {
                hosts: vec![h.into()],
                ..AgentLimits::default()
            };
            assert!(l.validate().is_err(), "{h:?}");
        }
        let mut l = AgentLimits {
            folders: vec!["models".into()],
            ..AgentLimits::default()
        };
        assert!(l.validate().is_err());
    }
}
