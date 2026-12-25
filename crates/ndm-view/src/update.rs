//! View-model of the updater: what the Updates section (and the "Restart to update"
//! banner) say. Plain data in, words out; `ndm-update` is mapped onto it by the apps.

use crate::row::Tone;
use crate::strings::Strings;

/// What an available update means on this install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateHow {
    /// NDM downloads and installs it.
    Install,
    /// A package manager or Flathub does; the text names it ("Flathub").
    PackageManager(String),
    /// The person downloads it from the website.
    Manual,
    /// No build for this computer yet.
    NoBuild,
}

/// Where the updater is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    /// Never checked.
    #[default]
    Idle,
    /// A check is running.
    Checking,
    /// Nothing newer.
    UpToDate,
    /// A newer version exists.
    Available {
        /// Its version.
        version: String,
        /// What can be done about it.
        how: UpdateHow,
    },
    /// Downloading.
    Downloading {
        /// Its version.
        version: String,
        /// 0..=100.
        percent: u8,
    },
    /// Installed; a restart starts it.
    Ready {
        /// Its version.
        version: String,
    },
    /// The installer is running and will start NDM again.
    InstallerStarted {
        /// Its version.
        version: String,
    },
    /// It failed; `kind` is `ndm_update::ErrorKind::key()`.
    Failed {
        /// `signature`, `hash`, `network`, ...
        kind: String,
    },
}

/// The button next to the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateAction {
    /// Check now.
    CheckNow,
    /// Download and install.
    Install,
    /// Restart NDM into the new version.
    Restart,
    /// Open the release notes.
    Notes,
}

/// What to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateVm {
    /// The sentence.
    pub text: String,
    /// Its colour.
    pub tone: Tone,
    /// The main button, with its label.
    pub action: Option<(UpdateAction, String)>,
    /// Show the small "Update available / Restart to update" banner in the window.
    pub banner: bool,
}

impl UpdateState {
    /// Words and buttons for this state.
    pub fn view(&self, s: &Strings) -> UpdateVm {
        let v = |version: &str| [("version", version.into())];
        let vm = |text: String, tone, action: Option<(UpdateAction, &str)>, banner| UpdateVm {
            text,
            tone,
            action: action.map(|(a, id)| (a, s.t(id))),
            banner,
        };
        match self {
            Self::Idle => vm(
                s.t("update-never-checked"),
                Tone::Muted,
                Some((UpdateAction::CheckNow, "update-check-now")),
                false,
            ),
            Self::Checking => vm(s.t("update-checking"), Tone::Muted, None, false),
            Self::UpToDate => vm(
                s.t("update-up-to-date"),
                Tone::Muted,
                Some((UpdateAction::CheckNow, "update-check-now")),
                false,
            ),
            Self::Available { version, how } => match how {
                UpdateHow::Install => vm(
                    s.f("update-available", &v(version)),
                    Tone::Normal,
                    Some((UpdateAction::Install, "update-install")),
                    true,
                ),
                UpdateHow::PackageManager(who) => vm(
                    s.f(
                        "update-available-package",
                        &[("version", version.into()), ("who", who.into())],
                    ),
                    Tone::Normal,
                    Some((UpdateAction::Notes, "update-notes")),
                    false,
                ),
                UpdateHow::Manual => vm(
                    s.f("update-available-manual", &v(version)),
                    Tone::Normal,
                    Some((UpdateAction::Notes, "update-notes")),
                    false,
                ),
                UpdateHow::NoBuild => vm(
                    s.f("update-available-nobuild", &v(version)),
                    Tone::Muted,
                    Some((UpdateAction::Notes, "update-notes")),
                    false,
                ),
            },
            Self::Downloading { version, percent } => vm(
                s.f(
                    "update-downloading",
                    &[
                        ("version", version.into()),
                        ("percent", u64::from(*percent).into()),
                    ],
                ),
                Tone::Muted,
                None,
                true,
            ),
            Self::Ready { version } => vm(
                s.f("update-ready", &v(version)),
                Tone::Ok,
                Some((UpdateAction::Restart, "update-restart")),
                true,
            ),
            Self::InstallerStarted { version } => vm(
                s.f("update-installer-started", &v(version)),
                Tone::Normal,
                None,
                false,
            ),
            Self::Failed { kind } => {
                let id = format!("update-failed-{kind}");
                let text = s
                    .try_f(&id, &[])
                    .unwrap_or_else(|| s.t("update-failed-other"));
                vm(
                    text,
                    Tone::Danger,
                    Some((UpdateAction::CheckNow, "update-check-now")),
                    false,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::needless_pass_by_value)]
    fn text(st: UpdateState) -> String {
        st.view(&Strings::en_us()).text
    }

    #[test]
    fn states_read_in_words() {
        assert_eq!(text(UpdateState::UpToDate), "You're up to date.");
        assert_eq!(
            text(UpdateState::Ready {
                version: "0.2.0".into()
            }),
            "NDM 0.2.0 is ready. Restart to update."
        );
        assert_eq!(
            text(UpdateState::Failed {
                kind: "signature".into()
            }),
            "The update didn't pass its signature check, so it wasn't installed."
        );
        assert_eq!(
            text(UpdateState::Failed { kind: "???".into() }),
            "Something went wrong with the update. Your current version still works."
        );
        assert_eq!(
            text(UpdateState::Available {
                version: "0.2.0".into(),
                how: UpdateHow::PackageManager("Flathub".into())
            }),
            "NDM 0.2.0 is available. Flathub will install it."
        );
        assert_eq!(
            text(UpdateState::Downloading {
                version: "0.2.0".into(),
                percent: 42
            }),
            "Downloading NDM 0.2.0… 42%"
        );
    }

    #[test]
    fn only_actionable_states_show_the_banner() {
        let s = Strings::en_us();
        let banner = |st: UpdateState| st.view(&s).banner;
        assert!(banner(UpdateState::Ready {
            version: "1".into()
        }));
        assert!(banner(UpdateState::Available {
            version: "1".into(),
            how: UpdateHow::Install
        }));
        assert!(!banner(UpdateState::UpToDate));
        assert!(!banner(UpdateState::Failed {
            kind: "hash".into()
        }));
        let ready = UpdateState::Ready {
            version: "1".into(),
        }
        .view(&s);
        assert_eq!(
            ready.action,
            Some((UpdateAction::Restart, "Restart to update".to_owned()))
        );
    }

    #[test]
    fn every_error_kind_has_its_sentence() {
        let s = Strings::en_us();
        for k in [
            "not-configured",
            "network",
            "signature",
            "expired",
            "downgrade",
            "malformed",
            "hash",
            "install",
        ] {
            assert!(s.try_f(&format!("update-failed-{k}"), &[]).is_some(), "{k}");
        }
    }
}
