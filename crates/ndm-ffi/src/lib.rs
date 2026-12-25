//! # ndm-ffi
//!
//! The Android app's view of NDM (architecture §5.3, §5.5). One object, [`Core`], owns the
//! engine, the job service and `ndm-view`'s presenter in this process; Kotlin gets plain
//! records through a [`Listener`] and answers questions about the phone through a [`Host`].
//!
//! - `app`: open, stop, resume; the event loop; commands;
//! - `add`: the add sheet and the file picker of a torrent in the list;
//! - `publish`: finished files leave the app's own storage (MediaStore or a chosen folder);
//! - `close`: when NDM may close itself, and when to ask about background limits;
//! - `devices`: the mesh in this process and the Devices screen; `copies`: files copied from
//!   another device;
//! - `overlay`: the tab over other apps that shows progress;
//! - `records`: what crosses the border.

#![cfg_attr(test, allow(clippy::unwrap_used))]

uniffi::setup_scaffolding!();

mod add;
mod app;
mod close;
mod copies;
mod devices;
mod overlay;
mod page;
mod publish;
mod records;
mod video;

use std::collections::HashMap;
use std::sync::OnceLock;

pub use add::{AddSheet, JobPicker, PickOp};
pub use app::{Core, CoreConfig, Listener};
pub use close::{AskFacts, PhoneState, WhenIdle, ask_about_background, ended_by_closing};
pub use devices::{is_pairing_code, others_in_list};
pub use overlay::{
    OverlayBar, OverlayItem, OverlaySetting, OverlaySight, overlay_run_over, overlay_setting,
    overlay_shows,
};
pub use publish::{Host, HostError};
pub use records::*;

const ANDROID_FTL: &str = include_str!("../i18n/android.ftl");

pub(crate) fn strings() -> ndm_view::Strings {
    ndm_view::Strings::en_us_with(ANDROID_FTL)
}

fn shared_strings() -> &'static ndm_view::Strings {
    static S: OnceLock<ndm_view::Strings> = OnceLock::new();
    S.get_or_init(strings)
}

/// A message without arguments, by id (`ndm-view`'s strings plus `i18n/android.ftl`).
#[uniffi::export]
pub fn text(id: &str) -> String {
    shared_strings().t(id)
}

/// A message with text arguments.
#[uniffi::export]
pub fn text_with(id: &str, args: HashMap<String, String>) -> String {
    let args: Vec<(&str, ndm_view::Arg)> = args
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str().into()))
        .collect();
    shared_strings().f(id, &args)
}

/// The link in shared text: the first word that is a full http(s) or magnet link.
#[uniffi::export]
pub fn link_in(shared: &str) -> Option<String> {
    shared
        .split_whitespace()
        .find_map(|w| ndm_view::clipboard_link(w.trim_matches(['<', '>', '"', '(', ')', ','])))
}

/// `dev.ndm.android.Native.init(Context)`: gives the TLS verifier access to Android's
/// trust store. Must run before [`Core::open`].
#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_ndm_android_Native_init<'l>(
    mut env: jni::EnvUnowned<'l>,
    _class: jni::objects::JClass<'l>,
    context: jni::objects::JObject<'l>,
) {
    env.with_env(|env| rustls_platform_verifier::android::init_with_env(env, context))
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_words_replace_the_shared_ones() {
        assert_eq!(text("details-part-this"), "This phone");
        assert_eq!(text("action-pause"), "Pause");
        let ids = ndm_view::Strings::ids(ANDROID_FTL);
        assert!(ids.len() > 30);
        for id in ids {
            assert!(!ANDROID_FTL.contains(&format!("{id} = \n")), "{id}");
        }
    }

    #[test]
    fn links_in_shared_text() {
        assert_eq!(
            link_in("Look at this: https://example.org/a.iso (big)").as_deref(),
            Some("https://example.org/a.iso")
        );
        assert_eq!(link_in("no link here, ftp://x/y neither"), None);
    }
}
