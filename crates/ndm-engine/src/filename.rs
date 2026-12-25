//! File-name selection: `Content-Disposition` (RFC 6266 / RFC 5987 / RFC 8187)
//! parsing, URL fallback, and sanitising so a server can never choose a path
//! outside the destination directory.

use std::path::{Component, Path, PathBuf};

use percent_encoding::percent_decode;
use url::Url;

/// Extract the file name from a `Content-Disposition` header value.
///
/// `filename*` (RFC 5987 ext-value, UTF-8 or ISO-8859-1) wins over `filename`.
/// The result is *not* sanitised; pass it through [`sanitise`].
pub fn parse_content_disposition(value: &str) -> Option<String> {
    let mut plain = None;
    let mut ext = None;
    for (name, val) in params(value) {
        match name.to_ascii_lowercase().as_str() {
            "filename*" if ext.is_none() => ext = decode_ext_value(&val),
            "filename" if plain.is_none() => plain = Some(val),
            _ => {}
        }
    }
    ext.or(plain).filter(|n| !n.is_empty())
}

/// Split `disposition-type; name=value; ...` into parameters, honouring
/// quoted strings (with `\` escapes). The disposition type itself is skipped.
fn params(value: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut chars = value.chars().peekable();
    // Skip the disposition type.
    while let Some(&c) = chars.peek() {
        chars.next();
        if c == ';' {
            break;
        }
    }
    loop {
        // name
        let mut name = String::new();
        while let Some(&c) = chars.peek() {
            if c == '=' || c == ';' {
                break;
            }
            name.push(c);
            chars.next();
        }
        let name = name.trim().to_string();
        if chars.peek() == Some(&'=') {
            chars.next();
            while chars.peek().is_some_and(|c| c.is_whitespace()) {
                chars.next();
            }
            let mut val = String::new();
            if chars.peek() == Some(&'"') {
                chars.next();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            if let Some(n) = chars.next() {
                                val.push(n);
                            }
                        }
                        '"' => break,
                        _ => val.push(c),
                    }
                }
                // Skip junk until the next ';'.
                while let Some(&c) = chars.peek() {
                    if c == ';' {
                        break;
                    }
                    chars.next();
                }
            } else {
                // Token; real-world servers also send unquoted spaces, so
                // read up to the next ';'.
                while let Some(&c) = chars.peek() {
                    if c == ';' {
                        break;
                    }
                    val.push(c);
                    chars.next();
                }
                val = val.trim().to_string();
            }
            if !name.is_empty() {
                out.push((name, val));
            }
        }
        if chars.next().is_none() {
            break;
        }
    }
    out
}

/// Decode `charset'lang'percent-encoded`.
fn decode_ext_value(v: &str) -> Option<String> {
    let mut it = v.splitn(3, '\'');
    let charset = it.next()?.to_ascii_lowercase();
    let _lang = it.next()?;
    let encoded = it.next()?;
    let bytes: Vec<u8> = percent_decode(encoded.as_bytes()).collect();
    match charset.as_str() {
        "utf-8" | "utf8" => String::from_utf8(bytes).ok(),
        "iso-8859-1" | "latin1" => Some(bytes.iter().map(|&b| char::from(b)).collect()),
        _ => None,
    }
}

const RESERVED_WINDOWS: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Turn untrusted text into a single safe path component, or `None` if
/// nothing usable remains.
pub fn sanitise(raw: &str) -> Option<String> {
    // Keep only the last path component (either separator style).
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            // The last two ranges reorder text and can disguise an extension.
            if c.is_control()
                || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    let mut cleaned = cleaned.trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        return None;
    }
    // Limit to 199 bytes (one spare for the `_` prefix below) on a char
    // boundary, keeping a short extension. Cutting can expose trailing dots or
    // spaces, which Windows rejects, so trim again.
    if cleaned.len() > 199 {
        let ext = cleaned
            .rfind('.')
            .map(|i| cleaned[i..].to_string())
            .filter(|e| e.len() <= 20)
            .unwrap_or_default();
        let mut keep = 199 - ext.len();
        while !cleaned.is_char_boundary(keep) {
            keep -= 1;
        }
        cleaned.truncate(keep);
        let trimmed = cleaned.trim_end_matches(['.', ' ']).len();
        cleaned.truncate(trimmed);
        if cleaned.is_empty() {
            return None;
        }
        cleaned.push_str(&ext);
    }
    // Checked last: truncation can turn a long name into a reserved one.
    let stem = cleaned.split('.').next().unwrap_or("").trim_end();
    if RESERVED_WINDOWS
        .iter()
        .any(|r| r.eq_ignore_ascii_case(stem))
    {
        cleaned = format!("_{cleaned}");
    }
    Some(cleaned)
}

/// Last non-empty path segment of the URL, percent-decoded.
pub fn name_from_url(url: &Url) -> Option<String> {
    let seg = url.path_segments()?.rfind(|s| !s.is_empty())?;
    let decoded = percent_decode(seg.as_bytes())
        .decode_utf8_lossy()
        .into_owned();
    sanitise(&decoded)
}

/// Choose the file name: header, then URL, then `"download"`.
pub fn choose(content_disposition: Option<&str>, url: &Url) -> String {
    content_disposition
        .and_then(parse_content_disposition)
        .and_then(|n| sanitise(&n))
        .or_else(|| name_from_url(url))
        .unwrap_or_else(|| "download".to_string())
}

/// `name`, or `name (1)`, `name (2)`, ... if it already exists.
pub fn unique_path(path: &Path) -> PathBuf {
    // A link that leads nowhere is in the way too.
    let taken = |p: &Path| p.symlink_metadata().is_ok();
    if !taken(path) {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){ext}")))
        .find(|p| !taken(p))
        .unwrap_or_else(|| path.to_path_buf())
}

/// Where `path` really is: links resolved as far as it exists, the rest as written.
/// `None` for paths that cannot be judged (`..`, a dangling link, no permission).
pub fn real_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        match std::fs::symlink_metadata(at) {
            Ok(_) => {
                let mut p = std::fs::canonicalize(at).ok()?;
                p.extend(missing.iter().rev());
                return Some(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(at.file_name()?);
                at = at.parent()?;
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cd(v: &str) -> Option<String> {
        parse_content_disposition(v)
    }

    #[test]
    fn corpus_basic_forms() {
        assert_eq!(cd("attachment; filename=\"a.zip\""), Some("a.zip".into()));
        assert_eq!(cd("attachment; filename=a.zip"), Some("a.zip".into()));
        assert_eq!(cd("inline;filename=a.zip"), Some("a.zip".into()));
        assert_eq!(cd("ATTACHMENT; FILENAME=\"A.ZIP\""), Some("A.ZIP".into()));
        assert_eq!(
            cd("attachment; filename=\"my report.pdf\""),
            Some("my report.pdf".into())
        );
        assert_eq!(
            cd("attachment; filename=my report.pdf"),
            Some("my report.pdf".into())
        );
        assert_eq!(cd("attachment"), None);
        assert_eq!(cd("attachment; filename=\"\""), None);
        assert_eq!(cd(""), None);
    }

    #[test]
    fn corpus_quoting_and_semicolons() {
        assert_eq!(
            cd(r#"attachment; filename="a;b.txt"; size=5"#),
            Some("a;b.txt".into())
        );
        assert_eq!(
            cd(r#"attachment; filename="say \"hi\".txt""#),
            Some(r#"say "hi".txt"#.into())
        );
        assert_eq!(
            cd(r#"attachment; foo=bar; filename="x.bin"; baz=1"#),
            Some("x.bin".into())
        );
    }

    #[test]
    fn corpus_rfc5987_ext_values() {
        // RFC 6266 examples.
        assert_eq!(
            cd("attachment; filename*=UTF-8''%e2%82%ac%20rates"),
            Some("€ rates".into())
        );
        assert_eq!(
            cd("attachment; filename=\"EURO rates\"; filename*=utf-8''%e2%82%ac%20rates"),
            Some("€ rates".into())
        );
        // Order does not matter; filename* wins.
        assert_eq!(
            cd("attachment; filename*=UTF-8''new.txt; filename=\"old.txt\""),
            Some("new.txt".into())
        );
        assert_eq!(
            cd("attachment; filename*=ISO-8859-1'en'%A3%20rates.txt"),
            Some("£ rates.txt".into())
        );
        // Bad encodings fall back to the plain parameter.
        assert_eq!(
            cd("attachment; filename*=UTF-8''%ff%fe; filename=\"fallback.txt\""),
            Some("fallback.txt".into())
        );
        assert_eq!(
            cd("attachment; filename*=KOI8-R''x; filename=\"fallback.txt\""),
            Some("fallback.txt".into())
        );
        assert_eq!(cd("attachment; filename*=garbage"), None);
    }

    #[test]
    fn sanitise_blocks_traversal_and_junk() {
        assert_eq!(sanitise("../../etc/passwd"), Some("passwd".into()));
        assert_eq!(sanitise("..\\..\\win.ini"), Some("win.ini".into()));
        assert_eq!(sanitise("/abs/path/file.bin"), Some("file.bin".into()));
        assert_eq!(sanitise(".."), None);
        assert_eq!(sanitise("."), None);
        assert_eq!(sanitise(""), None);
        assert_eq!(sanitise("   "), None);
        assert_eq!(sanitise(".hidden"), Some("hidden".into()));
        assert_eq!(sanitise("a\u{0}b\nc.txt"), Some("a_b_c.txt".into()));
        assert_eq!(sanitise("what?*.txt"), Some("what__.txt".into()));
        assert_eq!(sanitise("trailing. . "), Some("trailing".into()));
        assert_eq!(sanitise("CON.txt"), Some("_CON.txt".into()));
        assert_eq!(sanitise("nul"), Some("_nul".into()));
        let long = format!("{}.tar.gz", "x".repeat(400));
        let s = sanitise(&long).expect("name");
        assert!(s.len() <= 200 && s.ends_with(".gz"));
        let multibyte = "é".repeat(300);
        assert!(sanitise(&multibyte).expect("name").len() <= 200);
    }

    #[test]
    fn choose_prefers_header_then_url() {
        let url = Url::parse("https://e.com/dl/some%20file.iso?token=1").expect("url");
        assert_eq!(
            choose(Some("attachment; filename=\"h.bin\""), &url),
            "h.bin"
        );
        assert_eq!(choose(Some("attachment; filename=\"../../x\""), &url), "x");
        assert_eq!(choose(Some("inline"), &url), "some file.iso");
        assert_eq!(choose(None, &url), "some file.iso");
        let root = Url::parse("https://e.com/").expect("url");
        assert_eq!(choose(None, &root), "download");
        let dir = Url::parse("https://e.com/a/b/").expect("url");
        assert_eq!(choose(None, &dir), "b");
    }

    /// Found by the fuzzer: cutting a long name left trailing spaces.
    #[test]
    fn truncation_never_leaves_trailing_dots_or_spaces() {
        let name = format!("{}{}tail", "a".repeat(190), " ".repeat(30));
        let got = sanitise(&name).expect("name");
        assert!(!got.ends_with([' ', '.']), "{got:?}");
        assert!(got.len() <= 200);
        let dots = format!("{}{}x", "b".repeat(198), ".".repeat(40));
        let got = sanitise(&dots).expect("name");
        assert!(!got.ends_with([' ', '.']), "{got:?}");
        // The corner the fix also closes: a cut that *creates* a reserved name.
        let con = format!("CON{}x", " ".repeat(300));
        let got = sanitise(&con).expect("name");
        assert_eq!(got, "_CON");
        assert_eq!(sanitise("con .txt").as_deref(), Some("_con .txt"));
    }

    #[test]
    fn names_cannot_turn_the_text_around() {
        for c in ['\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}'] {
            assert_eq!(
                sanitise(&format!("a{c}gpj.exe")).as_deref(),
                Some("a_gpj.exe")
            );
        }
    }

    #[test]
    fn unique_path_numbers_collisions() {
        let dir = tempfile::tempdir().expect("tmp");
        let p = dir.path().join("a.bin");
        assert_eq!(unique_path(&p), p);
        std::fs::write(&p, b"x").expect("write");
        assert_eq!(unique_path(&p), dir.path().join("a (1).bin"));
        std::fs::write(dir.path().join("a (1).bin"), b"x").expect("write");
        assert_eq!(unique_path(&p), dir.path().join("a (2).bin"));
    }
}
