//! Localised text via Fluent (`i18n/en-US/ndm.ftl` and `update.ftl`). Formatting numbers and
//! times happens in Rust; the .ftl only holds words and plurals.

use fluent_bundle::concurrent::FluentBundle;
use fluent_bundle::{FluentArgs, FluentResource, FluentValue};
use unic_langid::LanguageIdentifier;

/// The English source file.
pub const EN_US: &str = concat!(
    include_str!("../i18n/en-US/ndm.ftl"),
    "\n",
    include_str!("../i18n/en-US/update.ftl")
);

/// A message argument.
#[derive(Debug, Clone)]
pub enum Arg {
    /// Text, inserted as is.
    Text(String),
    /// A number; selects plural forms.
    Num(i64),
}

impl From<&str> for Arg {
    fn from(s: &str) -> Self {
        Arg::Text(s.to_owned())
    }
}
impl From<String> for Arg {
    fn from(s: String) -> Self {
        Arg::Text(s)
    }
}
impl From<&String> for Arg {
    fn from(s: &String) -> Self {
        Arg::Text(s.clone())
    }
}
impl From<u64> for Arg {
    fn from(n: u64) -> Self {
        Arg::Num(i64::try_from(n).unwrap_or(i64::MAX))
    }
}
impl From<usize> for Arg {
    fn from(n: usize) -> Self {
        Arg::Num(i64::try_from(n).unwrap_or(i64::MAX))
    }
}

/// Looks messages up by id. A missing id or a formatting error yields the id
/// itself (and fails the tests), never a panic.
pub struct Strings {
    bundle: FluentBundle<FluentResource>,
}

impl std::fmt::Debug for Strings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Strings(en-US)")
    }
}

impl Default for Strings {
    fn default() -> Self {
        Self::en_us()
    }
}

impl Strings {
    /// The built-in English strings.
    pub fn en_us() -> Self {
        Self::from_source(EN_US, "en-US").unwrap_or_else(|errs| {
            // The file is compiled in and tested; keep the app alive regardless.
            eprintln!("ndm-view: broken en-US strings: {errs:?}");
            Self {
                bundle: FluentBundle::new_concurrent(Vec::new()),
            }
        })
    }

    /// The English strings with some messages replaced or added (an app's own words).
    pub fn en_us_with(own_ftl: &str) -> Self {
        let mut s = Self::en_us();
        match FluentResource::try_new(own_ftl.to_owned()) {
            Ok(res) => s.bundle.add_resource_overriding(res),
            Err((_, errs)) => eprintln!("ndm-view: broken strings of the app: {errs:?}"),
        }
        s
    }

    /// Build from .ftl text (tests, future locales).
    pub fn from_source(ftl: &str, lang: &str) -> Result<Self, Vec<String>> {
        let id: LanguageIdentifier = lang.parse().map_err(|e| vec![format!("{e}")])?;
        let res = FluentResource::try_new(ftl.to_owned())
            .map_err(|(_, errs)| errs.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>())?;
        let mut bundle = FluentBundle::new_concurrent(vec![id]);
        // No U+2068/U+2069 isolation marks around arguments: they render as boxes in some fonts.
        bundle.set_use_isolating(false);
        bundle
            .add_resource(res)
            .map_err(|errs| errs.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>())?;
        Ok(Self { bundle })
    }

    /// A message without arguments.
    pub fn t(&self, id: &str) -> String {
        self.f(id, &[])
    }

    /// A message with arguments.
    pub fn f(&self, id: &str, args: &[(&str, Arg)]) -> String {
        self.try_f(id, args).unwrap_or_else(|| id.to_owned())
    }

    /// Like [`Strings::f`] but `None` when the id is unknown or formatting failed.
    pub fn try_f(&self, id: &str, args: &[(&str, Arg)]) -> Option<String> {
        let pattern = self.bundle.get_message(id)?.value()?;
        let mut fa = FluentArgs::new();
        for (k, v) in args {
            match v {
                Arg::Text(s) => fa.set(*k, FluentValue::from(s.clone())),
                Arg::Num(n) => fa.set(*k, FluentValue::from(*n)),
            }
        }
        let mut errors = Vec::new();
        let out = self
            .bundle
            .format_pattern(pattern, Some(&fa), &mut errors)
            .into_owned();
        errors.is_empty().then_some(out)
    }

    /// Ids of all messages (for tests).
    pub fn ids(ftl: &str) -> Vec<String> {
        ftl.lines()
            .filter(|l| !l.starts_with([' ', '#', '\t']))
            .filter_map(|l| l.split_once(" = ").map(|(k, _)| k.trim().to_owned()))
            .filter(|k| !k.is_empty())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_source_file_parses_and_has_no_isolation_marks() {
        let s = Strings::en_us();
        assert_eq!(s.t("action-add"), "Add download");
        assert_eq!(
            s.f(
                "header-summary-active",
                &[("count", 2usize.into()), ("speed", "142 MB/s".into())]
            ),
            "2 downloading · 142 MB/s in total"
        );
        assert!(!s.t("status-offline").contains(['\u{2068}', '\u{2069}']));
    }

    #[test]
    fn plurals() {
        let s = Strings::en_us();
        assert_eq!(s.f("parts-count", &[("n", 1usize.into())]), "1 part");
        assert_eq!(s.f("parts-count", &[("n", 8usize.into())]), "8 parts");
        assert_eq!(
            s.f("details-time-left-minutes", &[("n", 1usize.into())]),
            "About 1 minute"
        );
    }

    #[test]
    fn unknown_ids_come_back_as_the_id() {
        assert_eq!(Strings::en_us().t("nope"), "nope");
    }

    #[test]
    fn every_message_without_arguments_formats() {
        let s = Strings::en_us();
        for id in Strings::ids(EN_US) {
            let needs_args = EN_US
                .split(&format!("\n{id} = "))
                .nth(1)
                .and_then(|rest| rest.split("\n\n").next())
                .is_some_and(|body| body.contains('$'));
            if !needs_args {
                assert!(s.try_f(&id, &[]).is_some(), "message {id} does not format");
            }
        }
    }
}
