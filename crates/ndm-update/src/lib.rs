//! The NDM updater (M1 item 8; design and library choice in `docs/updater.md`).
//!
//! - [`feed`]: the signed feed, Ed25519 + ML-DSA-65, both required, under a key that is
//!   not the publisher root key. Its public half is in [`UPDATE_KEYS`]. A build with no
//!   key there has an updater that refuses to start and never opens a connection (fail
//!   closed), the same pattern as the publisher root key.
//! - [`Updater`]: at most one check a day (plus jitter) or on demand, the artifact
//!   downloaded and verified (size, SHA-256, BLAKE3) before anything is installed.
//! - Installing is `ndm-install`: AppImage replace-and-relaunch, Windows installer,
//!   macOS bundle swap; `.deb`/Flatpak installs are updated by their package manager.
//!
//! No telemetry: a check is one `GET <feed>/<channel>.json` carrying only
//! `User-Agent: ndm/<version>`; no identifiers, no cookies, no body.

mod channel;
mod error;
pub mod feed;
mod hybrid;
mod updater;

pub use channel::{CHECK_INTERVAL_SECS, Channel, JITTER_SECS, Prefs, RETRY_SECS};
pub use error::{ErrorKind, UpdateError};
pub use feed::{Artifact, FeedBody, FeedCheck, SCHEMA_FEED, VerifiedFeed, sign_feed, verify_feed};
pub use ndm_install::{InstallError, InstallKind, Installed, Relaunch};
pub use semver::Version;
pub use updater::{CheckResult, Config, HowToUpdate, Release, Updater};

use ndm_publisher::PublicKeys;

/// Public halves of the update keys, `(ed25519, ml_dsa_65)` base64url strings.
/// Made with `ndm-release keygen`; the maintainer keeps the private halves offline. To
/// change keys, a release first carries both the old one and the new one.
///
/// Key id k1-38971f340d0a7d1754374c62e8952485.
pub const UPDATE_KEYS: &[(&str, &str)] = &[(
    "o-icuk8eabE_nkkhMkELxQcOaaRatAW2YEo-bzBd9mE",
    "CZyp4zw4UY9aJufBCZh4Lnk95t3V4wbONO_3tgeazucAc3axcl5A3O1F-cG5oNh_0gRS7yKyV1G_2902NnL5QMmN9zGash-wOq2zdc2r26J5RaJ90UXka4WXy-KVoG89aYo8-IYRmATV2xk3KFrXkBCZb-oWW8Le34qNaAdOSaJLh3NcT2RZ5dms8Lm73yWc3g4trdzlUtdT8kvNorhlCcRf3lSXn_rbkzVgplK3iVuaSAi9k66oE3D78CvH5DW_okXP7eUQ_ZMv5EG-ZvIEbcgBKb3_4EbOO1E1r6dIwhNvHehBzz0YW6F4XuzF4CAxFCf7NuzVNMauthqkIr698GkyD4RpoZH4EhBY7S70t1F568kiJCFrgyp27tq2zGw6SSwl3un8lEeiHjjpMp70plrtDFRolpuYbd958ZDbZAHNueUjzZGtgUBC3ELwsao1DgzgsSs0Q6rCf7KstyFOYTL79ycErOm82tAYWejP8jCRuD_puv0gH1W5DKaLV4hfuAOlEF1T1AEvMa7ELbR5adMg-z_NfwzC5BMS56d7epH3yMHLPoePECcwp5oY-OTjRoiXpROwk_U9PnHpS3G6WIsv9mwP7K_HImI6vFTK5yqjA3B1pKzXzt7a_DnlM8qMgN3nJsme2MD5QW_p9-fO6F4RMiqwQ7oOYmavO3vPrzL66Ly9lc_vwWg_ly1wGSkqII4Q8XnUBRMQ4VSCcckyBFXLp0rpW6najAyxX1F2n9c7V0tCe6ao6P-8at45d3RjC_JMLuYzl56UESK3DicaBgdlbW9AXGHzb4-oRSnJkqbq8abrA5ZO1DtazvGGMZ-7OQzGerDs4gYkkuBM7L7sSJMGgg80mQ56X6dfbl06yg4gwndl8uO40Ir6IEHDvtZE5cQEH4n_gcY_X9KAYIBbP8K9ZuyYDuRhJuwkbKylqJM-TrfxM-l7CIQlDOW2vzV69K5L8kv4owFsH237wpB9uR3AQ77ycJ6ec1qwnCe8KZNLyQMz5nZBzRIOFZYt5Rsm4Flm1W-sQWWCZk3IXB96JIZAVuie9s0Dx_47xo1u2Zcbf93rQMI5KJlxlTjypvUBNivOvqfD_Q4Zz386gnLqM491IhUFVDjor2_LYGJlIpuwyjDDfthgsgx1b6EOQ4ZUvGp815ZeLGUZRpPR27ifuwEnQV_ByHFaD40YMeL8UcXduvhvPMb_3srStnq9PeNkLyeStR0Sz1ED0T3PG1yhTd0OxpxNYkChGkZq4lyCjKOSySSFUmC15y4jmoBLVxsb1FVGCP_P9E2Ci0Hj4dG70i7f_pv63y0GWGT1UHnzh89ZMjyxH52GjvXPlVLig56SOEh5sUtjQvIsWoigfYe8MVjMlSRYthmKyWIAUI6kUi4WX2m1EjyDFbwyQH-YToLsCfVyYKLHfkXgQ2X2PSvzsMQQS61YEYJ7AVfeJmT-6rvSmtwUOQDDwBaJnkaaVYsbwMYBsJvjSm_KQHdRIQQ2sGNXKpmC4tt_eEQtH7QgfL_ybUtv59xsbv1tzY3PEf-YIcIWSyg5hV_JqOxt_YEaVFBW6eBI8gVCILJ82vu11MMWjEoUTHUrbjTLp__31lURch0NRViXqJYGQPSNHzaWvd6Xg3qjYRMXIDZ7U9NqX9nDObBwmvy-R7Y1GnopbiO5u5RwXWsap6UJ3Ab2euGQ5uQ0pieWTpuEHsC57zsjDX5ru9XzHT1DYlTQSjB5OK5ZHpGLErEwE3JFOI2QcGfHf7KVxIg2Gajv6j8otaI8u6pQsctYdVswwdYM43OEyskNwmPAv84qY4JD10-EXq-UWZfA_19Q1qfpOwao0q2_f_QdzyMSdo20lY64jfDPqxNVJcfLe0qw2aI38F7DUWkRYJqajJUledamnKW9_eCReUS4xe2R98CjTMjHsuVMnSc7hf2xbjfPRBup1sDGPhbOukiAtGMVQKcdeJB2Z4J6RQTk9YWUVHM1pedV5Nx-NVOAwNxIXHhboxqC7hQRP-lduJdfBDRTo0toRQv2a-A8cnP3Z4fJcxAkofWqvIg87p0QOBLwTaqkFmujSoUKnnFeC8rzzS4bf01TdCe4Ek5A5H3zaz1XAywk1gUA_ZpStUea0nhzFKC9lkemBeYSTxFRDs_w6OpA5JtWf38un3AdzUFQwbBfCfYBAn-XssOyjQ5X0fUBhcyhs6tNBzesGvhKrbxzr-HGgdaeeGDN0XW5sUJCIjUjpklrno9hp8te7Effx-DwaQsPZxECo3uJplVOSA1IrRolnevZH-DNYaZ-q1yWmj81rW1FE8evePUa8685Lj3OoCOBwD_hmEh11krNi4pKcyuLb44qk2YqcIQHNalVl3mXpMHWD-BClniE4JsYkByj3Wo5aQIqye3NmnFbn6u3KOVrXWb2iJboFbzMDLel-IFcfMmno3VDf8tTKUWq50ZlUmVaQqRNA1IsdYeun_Q46fDzTZFTQ3z72IZk7D7A8NWucMeG15y4c7Wu_MkAqICi5YKzvu6UzJACCKSNxEy7D5ZYMqhS7IL9UAQTykZPBBZEMpj06c4AQfAKcT3zZwApc83reVwiMiT9gKSQqfLhdA1ucv46hXAEdo0n5Rk",
)];

/// Where feeds live: `<base>/stable.json`, `<base>/beta.json`. The project's website, from
/// `website/updates/`; the files a feed names are on GitHub Releases.
pub const DEFAULT_FEED_BASE: &str = "https://kryptonpust.github.io/ndm/updates";

/// The built-in update keys.
pub fn builtin_keys() -> Result<Vec<PublicKeys>, UpdateError> {
    UPDATE_KEYS
        .iter()
        .map(|(e, m)| PublicKeys::from_b64(e, m))
        .collect::<Result<_, _>>()
        .map_err(|e| UpdateError::Malformed(e.to_string()))
}

/// Now as Unix seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_key_is_whole() {
        let ids: Vec<_> = builtin_keys()
            .expect("keys")
            .iter()
            .map(PublicKeys::key_id)
            .collect();
        assert_eq!(ids, ["k1-38971f340d0a7d1754374c62e8952485"]);
        assert!(DEFAULT_FEED_BASE.starts_with("https://"));
    }
}
