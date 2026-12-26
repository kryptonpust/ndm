//! Checking the feed, downloading the artifact, handing it to `ndm-install`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ndm_install::{InstallKind, Installed};
use ndm_publisher::PublicKeys;
use semver::Version;
use sha2::{Digest as _, Sha256};
use url::Url;

use crate::channel::Prefs;
use crate::feed::{Artifact, FeedCheck, MAX_FEED_BYTES, check_url, pick, verify_feed};
use crate::{DEFAULT_FEED_BASE, UpdateError, builtin_keys};

/// How an [`Updater`] is set up. [`Config::production`] is what the apps use; tests build
/// their own with ephemeral keys.
#[derive(Debug, Clone)]
pub struct Config {
    /// Trusted update keys (a feed must be signed by one of them, both algorithms).
    pub keys: Vec<PublicKeys>,
    /// Folder holding `stable.json` and `beta.json` (overridable in [`Prefs`]).
    pub feed_base: Url,
    /// Version of the running app.
    pub current: Version,
    /// Where downloads go (created on demand; it only ever holds update files).
    pub work_dir: PathBuf,
    /// The preferences file (`update.json`).
    pub prefs_path: PathBuf,
    /// How this copy was installed.
    pub kind: InstallKind,
    /// `std::env::consts::OS` of the running app (a field so tests can pick the artifact).
    pub os: String,
    /// `std::env::consts::ARCH`.
    pub arch: String,
}

impl Config {
    /// The built-in keys and feed location, this process's version and install kind.
    /// `config_dir` holds `update.json`, `data_dir` gets an `updates` folder.
    pub fn production(config_dir: &Path, data_dir: &Path) -> Result<Self, UpdateError> {
        let current = Version::parse(env!("CARGO_PKG_VERSION"))
            .map_err(|e| UpdateError::Malformed(e.to_string()))?;
        Ok(Self {
            keys: builtin_keys()?,
            feed_base: Url::parse(DEFAULT_FEED_BASE)
                .map_err(|e| UpdateError::Malformed(e.to_string()))?,
            current,
            work_dir: data_dir.join("updates"),
            prefs_path: config_dir.join("update.json"),
            kind: InstallKind::detect(),
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
        })
    }
}

/// What a check found out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckResult {
    /// The running version is the newest (or newer than the feed's).
    UpToDate {
        /// The feed's version.
        latest: Version,
    },
    /// A newer release exists.
    Available(Release),
}

/// A newer release, as the verified feed describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Its version.
    pub version: Version,
    /// Unix seconds.
    pub released_at: i64,
    /// Release notes page.
    pub notes_url: String,
    /// The lowest daemon API version the new app can drive.
    pub min_daemon_api: u32,
    /// What can be done about it on this install.
    pub how: HowToUpdate,
}

/// What an update means for this install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HowToUpdate {
    /// NDM downloads and installs this artifact.
    Download(Artifact),
    /// The package manager or Flathub updates it; the text names it.
    PackageManager(&'static str),
    /// A portable or developer copy: the person fetches the release themselves.
    Manual,
    /// The release has no build for this system.
    NoBuild,
}

/// Checks, downloads and installs updates. Cheap to share; holds no connection.
#[derive(Debug)]
pub struct Updater {
    cfg: Config,
    http: reqwest::Client,
}

impl Updater {
    /// Fails closed: with no update key nothing can ever verify, so no client is built
    /// and no request will be made.
    pub fn new(cfg: Config) -> Result<Self, UpdateError> {
        if cfg.keys.is_empty() {
            return Err(UpdateError::NotConfigured);
        }
        let policy = reqwest::redirect::Policy::custom(|attempt| {
            let https = attempt.url().scheme() == "https" || cfg!(test);
            if attempt.previous().len() >= 5 {
                attempt.error("too many redirects")
            } else if !https {
                attempt.error("refusing a redirect to plain http")
            } else {
                attempt.follow()
            }
        });
        // Only a User-Agent with the version goes out; no cookie jar is enabled.
        let http = reqwest::Client::builder()
            .user_agent(format!("ndm/{}", cfg.current))
            .redirect(policy)
            .connect_timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| UpdateError::Network(e.to_string()))?;
        Ok(Self { cfg, http })
    }

    /// The running app's version.
    pub fn current(&self) -> &Version {
        &self.cfg.current
    }

    /// How this copy is installed.
    pub fn kind(&self) -> &InstallKind {
        &self.cfg.kind
    }

    /// The saved preferences.
    pub fn prefs(&self) -> Prefs {
        Prefs::load(&self.cfg.prefs_path)
    }

    /// Change and save the preferences.
    pub fn update_prefs(&self, f: impl FnOnce(&mut Prefs)) -> Result<Prefs, UpdateError> {
        let mut p = self.prefs();
        f(&mut p);
        p.save(&self.cfg.prefs_path)
            .map_err(|e| UpdateError::Io(format!("couldn't save the update settings: {e}")))?;
        Ok(p)
    }

    /// Is an automatic check due now?
    pub fn due(&self, now: i64) -> bool {
        self.prefs().due(now)
    }

    fn feed_url(&self, prefs: &Prefs) -> Result<Url, UpdateError> {
        let base = match &prefs.feed_base {
            Some(s) => {
                check_url(s).map_err(|m| UpdateError::Malformed(format!("feed address: {m}")))?;
                Url::parse(s).map_err(|e| UpdateError::Malformed(e.to_string()))?
            }
            None => self.cfg.feed_base.clone(),
        };
        let mut dir = base.as_str().trim_end_matches('/').to_owned();
        dir.push('/');
        Url::parse(&dir)
            .and_then(|u| u.join(&format!("{}.json", prefs.channel.as_str())))
            .map_err(|e| UpdateError::Malformed(e.to_string()))
    }

    /// Check now (a person asked, or an automatic check is due).
    pub async fn check(&self) -> Result<CheckResult, UpdateError> {
        self.check_at(crate::now()).await
    }

    /// [`Updater::check`] with the clock passed in. Records the attempt in the
    /// preferences: when the next automatic check is due, and the highest verified
    /// version (the rollback guard).
    pub async fn check_at(&self, now: i64) -> Result<CheckResult, UpdateError> {
        let mut prefs = self.prefs();
        let result = self.fetch_and_judge(&prefs, now).await;
        let seen = match &result {
            Ok((v, _)) => Some(v.clone()),
            Err(_) => None,
        };
        prefs.record(now, result.is_ok(), seen.as_ref());
        if let Err(e) = prefs.save(&self.cfg.prefs_path) {
            tracing::warn!("couldn't save the update settings: {e}");
        }
        result.map(|(_, r)| r)
    }

    async fn fetch_and_judge(
        &self,
        prefs: &Prefs,
        now: i64,
    ) -> Result<(Version, CheckResult), UpdateError> {
        let url = self.feed_url(prefs)?;
        let bytes = self.fetch_feed(url).await?;
        let highest = prefs.highest();
        let verified = verify_feed(
            &bytes,
            &self.cfg.keys,
            &FeedCheck {
                channel: prefs.channel,
                current: &self.cfg.current,
                highest_seen: highest.as_ref(),
                now,
            },
        )?;
        let version = verified.version.clone();
        if !verified.is_newer_than(&self.cfg.current) {
            return Ok((version.clone(), CheckResult::UpToDate { latest: version }));
        }
        let how = match self.cfg.kind.artifact_format() {
            Some(format) => match pick(&verified.body, &self.cfg.os, &self.cfg.arch, format) {
                Some(a) => HowToUpdate::Download(a.clone()),
                None => HowToUpdate::NoBuild,
            },
            None => match self.cfg.kind.updated_by() {
                Some(who) => HowToUpdate::PackageManager(who),
                None => HowToUpdate::Manual,
            },
        };
        let release = Release {
            version: version.clone(),
            released_at: verified.body.released_at,
            notes_url: verified.body.notes_url.clone(),
            min_daemon_api: verified.body.min_daemon_api,
            how,
        };
        Ok((version, CheckResult::Available(release)))
    }

    async fn fetch_feed(&self, url: Url) -> Result<Vec<u8>, UpdateError> {
        let mut resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| UpdateError::Network(e.without_url().to_string()))?;
        if !resp.status().is_success() {
            return Err(UpdateError::Network(format!(
                "the server answered HTTP {}",
                resp.status().as_u16()
            )));
        }
        let mut out = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| UpdateError::Network(e.without_url().to_string()))?
        {
            out.extend_from_slice(&chunk);
            if out.len() > MAX_FEED_BYTES {
                return Err(UpdateError::Malformed("the feed is too large".into()));
            }
        }
        Ok(out)
    }

    /// Download the release's artifact into the work folder and verify its size,
    /// SHA-256 and BLAKE3 against the signed feed. `progress(done, total)` is called
    /// after every chunk. The partial file is removed on any failure.
    pub async fn download(
        &self,
        release: &Release,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<PathBuf, UpdateError> {
        let HowToUpdate::Download(art) = &release.how else {
            return Err(UpdateError::Malformed(
                "this release is not installed by NDM itself".into(),
            ));
        };
        let io = |what: &str, e: std::io::Error| UpdateError::Io(format!("{what}: {e}"));
        tokio::fs::create_dir_all(&self.cfg.work_dir)
            .await
            .map_err(|e| io("couldn't make the update folder", e))?;
        // Windows keeps the file of an installer that runs, so the last one may still be here.
        if let Ok(old) = std::fs::read_dir(&self.cfg.work_dir) {
            for f in old.flatten() {
                if f.file_name().to_string_lossy().starts_with("ndm-") {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
        let final_path = self.cfg.work_dir.join(artifact_file_name(release, art));
        let part = final_path.with_extension("part");
        let result = self.download_to(art, &part, &mut progress).await;
        match result {
            Ok(()) => {
                tokio::fs::rename(&part, &final_path)
                    .await
                    .map_err(|e| io("couldn't finish the download", e))?;
                Ok(final_path)
            }
            Err(e) => {
                let _ = tokio::fs::remove_file(&part).await;
                Err(e)
            }
        }
    }

    async fn download_to(
        &self,
        art: &Artifact,
        part: &Path,
        progress: &mut impl FnMut(u64, u64),
    ) -> Result<(), UpdateError> {
        use tokio::io::AsyncWriteExt as _;
        let net = |e: reqwest::Error| UpdateError::Network(e.without_url().to_string());
        let url = Url::parse(&art.url).map_err(|e| UpdateError::Malformed(e.to_string()))?;
        check_url(url.as_str()).map_err(UpdateError::Malformed)?;
        let mut resp = self.http.get(url).send().await.map_err(net)?;
        if !resp.status().is_success() {
            return Err(UpdateError::Network(format!(
                "the server answered HTTP {}",
                resp.status().as_u16()
            )));
        }
        let mut opts = tokio::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let mut file = opts
            .open(part)
            .await
            .map_err(|e| UpdateError::Io(format!("couldn't write the update: {e}")))?;
        let (mut sha, mut b3) = (Sha256::new(), blake3::Hasher::new());
        let mut done = 0u64;
        while let Some(chunk) = resp.chunk().await.map_err(net)? {
            done += chunk.len() as u64;
            if done > art.size {
                return Err(UpdateError::Hash(
                    "the file is larger than the signed size".into(),
                ));
            }
            sha.update(&chunk);
            b3.update(&chunk);
            file.write_all(&chunk)
                .await
                .map_err(|e| UpdateError::Io(format!("couldn't write the update: {e}")))?;
            progress(done, art.size);
        }
        file.flush()
            .await
            .map_err(|e| UpdateError::Io(format!("couldn't write the update: {e}")))?;
        check_digests(
            art,
            done,
            &hex::encode(sha.finalize()),
            &b3.finalize().to_hex(),
        )
    }

    /// Verify `file` once more (it may have been downloaded earlier) and install it.
    /// `args` are what the running app was started with; a relaunch gets them again.
    pub async fn install(
        &self,
        release: &Release,
        file: &Path,
        args: Vec<OsString>,
    ) -> Result<Installed, UpdateError> {
        let HowToUpdate::Download(art) = &release.how else {
            return Err(UpdateError::Malformed(
                "this release is not installed by NDM itself".into(),
            ));
        };
        let (art, path) = (art.clone(), file.to_owned());
        tokio::task::spawn_blocking(move || verify_file(&art, &path))
            .await
            .map_err(|e| UpdateError::Io(e.to_string()))??;
        let kind = self.cfg.kind.clone();
        let path = file.to_owned();
        tokio::task::spawn_blocking(move || ndm_install::install(&kind, &path, args))
            .await
            .map_err(|e| UpdateError::Io(e.to_string()))?
            .map_err(UpdateError::from)
    }
}

fn artifact_file_name(release: &Release, a: &Artifact) -> String {
    let ext = match a.format.as_str() {
        "appimage" => "AppImage",
        "nsis" => "exe",
        "msi" => "msi",
        "dmg" => "dmg",
        "deb" => "deb",
        _ => "bin",
    };
    format!("ndm-{}-{}-{}.{ext}", release.version, a.os, a.arch)
}

fn check_digests(a: &Artifact, size: u64, sha256: &str, blake3: &str) -> Result<(), UpdateError> {
    if size != a.size {
        return Err(UpdateError::Hash(format!(
            "it is {size} bytes, the feed says {}",
            a.size
        )));
    }
    if sha256 != a.sha256 {
        return Err(UpdateError::Hash("its SHA-256 differs".into()));
    }
    if blake3 != a.blake3 {
        return Err(UpdateError::Hash("its BLAKE3 differs".into()));
    }
    Ok(())
}

fn verify_file(a: &Artifact, path: &Path) -> Result<(), UpdateError> {
    use std::io::Read as _;
    let mut f = std::fs::File::open(path)
        .map_err(|e| UpdateError::Io(format!("couldn't open the downloaded update: {e}")))?;
    let (mut sha, mut b3) = (Sha256::new(), blake3::Hasher::new());
    let (mut buf, mut size) = (vec![0u8; 1 << 16], 0u64);
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| UpdateError::Io(format!("couldn't read the downloaded update: {e}")))?;
        if n == 0 {
            break;
        }
        size += n as u64;
        sha.update(&buf[..n]);
        b3.update(&buf[..n]);
    }
    check_digests(
        a,
        size,
        &hex::encode(sha.finalize()),
        &b3.finalize().to_hex(),
    )
}

#[cfg(test)]
mod tests;
