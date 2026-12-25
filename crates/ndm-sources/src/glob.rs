//! The small pattern language of `--include` / `--exclude`.

/// `*` matches any run of characters (also `/`), `?` exactly one; the rest is literal.
pub fn matches(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut i, mut j) = (0, 0);
    // Where to go back to: after the last `*`, and the text it has swallowed so far.
    let mut star: Option<(usize, usize)> = None;
    while j < t.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i + 1, j));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == t[j]) {
            i += 1;
            j += 1;
        } else if let Some((after, from)) = star {
            star = Some((after, from + 1));
            i = after;
            j = from + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn patterns() {
        for (p, t) in [
            ("*", ""),
            ("*.bin", "a/b.bin"),
            ("a*c?e", "abbcde"),
            ("**x", "x"),
            ("model-0000?-of-*", "model-00001-of-00004.safetensors"),
        ] {
            assert!(matches(p, t), "{p} {t}");
        }
        for (p, t) in [("", "a"), ("*.bin", "a.bin2"), ("a?", "a"), ("[ab]", "a")] {
            assert!(!matches(p, t), "{p} {t}");
        }
        // No exponential blow-up.
        assert!(!matches(&"*a".repeat(50), &"b".repeat(5000)));
    }
}
