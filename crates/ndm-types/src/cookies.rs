//! Per-job cookies.
//!
//! A job may carry cookies (typically exported from a browser session). They
//! are secrets: the type redacts itself in `Debug`, is left out of the
//! `RequestKey`, and is never written to events, receipts or log output.
//! They *are* persisted with the request (so a resumed job still has them);
//! until the OS keyring arrives (M1) that means plaintext in the 0600 job
//! database.

use serde::{Deserialize, Serialize};

/// Cookies for one job: `name=value` strings, optionally followed by
/// `Set-Cookie` attributes (`; Domain=…; Path=…; Secure`). A cookie without
/// `Domain` is host-only for the job's URL.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Cookies(Vec<String>);

impl std::fmt::Debug for Cookies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cookies(<{} redacted>)", self.0.len())
    }
}

impl Cookies {
    /// No cookies.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Number of cookies.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Add one cookie string (`name=value[; attributes]`).
    pub fn push(&mut self, cookie: impl Into<String>) {
        self.0.push(cookie.into());
    }

    /// The cookie strings (secret: do not log).
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    /// Parse a `Cookie:` header value (`a=1; b=2`) into separate cookies.
    pub fn from_header(header: &str) -> Self {
        Self(
            header
                .split(';')
                .map(str::trim)
                .filter(|p| p.contains('=') && !p.starts_with('='))
                .map(str::to_owned)
                .collect(),
        )
    }

    /// Parse a Netscape/curl `cookies.txt`: seven tab-separated fields
    /// (`domain  include-subdomains  path  secure  expiry  name  value`);
    /// `#HttpOnly_` prefixed lines are cookies, other `#` lines comments.
    /// Cookies whose non-zero expiry is before `now_unix` are skipped. Every
    /// cookie is scoped with `Domain=`, so it also matches subdomains.
    pub fn from_netscape(text: &str, now_unix: i64) -> Self {
        let mut out = Vec::new();
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() != 7 {
                continue;
            }
            let expiry: i64 = f[4].parse().unwrap_or(0);
            if expiry != 0 && expiry < now_unix {
                continue;
            }
            let domain = f[0].trim_start_matches('.');
            let mut c = format!("{}={}; Domain={domain}; Path={}", f[5], f[6], f[2]);
            if f[3].eq_ignore_ascii_case("TRUE") {
                c.push_str("; Secure");
            }
            out.push(c);
        }
        Self(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_values() {
        let c = Cookies::from_header("session=hunter2; theme=dark");
        let shown = format!("{c:?}");
        assert!(
            !shown.contains("hunter2") && !shown.contains("session"),
            "{shown}"
        );
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn header_form_is_split_and_junk_is_dropped() {
        let c = Cookies::from_header(" a=1 ;b=2; ;novalue; =x; c=");
        assert_eq!(c.iter().collect::<Vec<_>>(), ["a=1", "b=2", "c="]);
    }

    #[test]
    fn netscape_file() {
        let text = "# Netscape HTTP Cookie File\n\
            .example.com\tTRUE\t/\tTRUE\t0\tsid\tabc\n\
            #HttpOnly_.example.com\tTRUE\t/dl\tFALSE\t4102444800\ttok\tdef\n\
            old.example.com\tFALSE\t/\tFALSE\t100\tstale\tx\n\
            malformed line\n";
        let c = Cookies::from_netscape(text, 1_700_000_000);
        assert_eq!(
            c.iter().collect::<Vec<_>>(),
            [
                "sid=abc; Domain=example.com; Path=/; Secure",
                "tok=def; Domain=example.com; Path=/dl"
            ]
        );
    }

    #[test]
    fn serialises_transparently_and_defaults_to_empty() {
        let mut c = Cookies::default();
        c.push("a=1");
        assert_eq!(serde_json::to_string(&c).expect("json"), r#"["a=1"]"#);
        let back: Cookies = serde_json::from_str(r#"["a=1"]"#).expect("parse");
        assert_eq!(back, c);
    }
}
