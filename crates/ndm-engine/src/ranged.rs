//! Validated range requests for other crates (`ndm-swarm` fetches pieces with them).
//!
//! A thin public face of the engine's own HTTP driver, so that the rules on
//! TLS, redirects, secret headers and `Content-Range` exist only once.

use std::ops::Range;
use std::time::Duration;

use bytes::Bytes;
use futures::{Stream, TryStreamExt};
use ndm_types::ErrorClass;
use url::Url;

use crate::config::EngineConfig;
use crate::error::{FetchError, RestartReason};
use crate::http::{HttpDriver, Validators, build_client, from_reqwest};

/// Why a range could not be fetched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RangedError {
    /// Worth trying again.
    #[error("{message}")]
    Transient {
        /// What went wrong.
        message: String,
        /// The server's `Retry-After`, capped by the configuration.
        retry_after: Option<Duration>,
    },
    /// 401 or 403.
    #[error("the server refuses this device: {0}")]
    Refused(String),
    /// Other validators or another size than expected: a different version of the file.
    #[error("the file changed at its source")]
    Changed,
    /// Trying again will not help.
    #[error("{0}")]
    Permanent(String),
}

impl From<FetchError> for RangedError {
    fn from(e: FetchError) -> Self {
        let message = e.message();
        match e {
            FetchError::Transient { retry_after, .. } => Self::Transient {
                message,
                retry_after,
            },
            FetchError::Fatal(j) if j.class == ErrorClass::NeedsInput => Self::Refused(message),
            FetchError::Restart(RestartReason::NoRanges) => {
                Self::Permanent("the server does not serve ranges".into())
            }
            FetchError::Restart(_) => Self::Changed,
            FetchError::Fatal(_) | FetchError::Cancelled | FetchError::DiskFull(_) => {
                Self::Permanent(message)
            }
        }
    }
}

/// What [`RangedHttp::probe`] learned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangedProbe {
    /// Size in bytes, if the server says.
    pub size: Option<u64>,
    /// Whether it serves ranges.
    pub accepts_ranges: bool,
    /// `ETag`.
    pub etag: Option<String>,
    /// `Last-Modified`.
    pub last_modified: Option<String>,
    /// Suggested file name.
    pub filename: String,
}

/// The engine's HTTP driver for one file.
#[derive(Clone)]
pub struct RangedHttp {
    http: HttpDriver,
    url: Url,
}

impl RangedHttp {
    /// `headers` go along with every request; secret ones only to the origin of `url`.
    pub fn new(
        cfg: &EngineConfig,
        url: Url,
        headers: &[(String, String)],
    ) -> Result<Self, RangedError> {
        let client = build_client(cfg).map_err(|e| RangedError::Permanent(e.to_string()))?;
        let http = HttpDriver::new(client, headers, cfg.max_retry_after)?.with_origin(&url);
        Ok(Self { http, url })
    }

    /// The address given to [`Self::new`].
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// Ask for size, range support and validators.
    pub async fn probe(&self) -> Result<RangedProbe, RangedError> {
        let p = self.http.resolve(&self.url).await?;
        Ok(RangedProbe {
            size: p.size,
            accepts_ranges: p.accepts_ranges,
            etag: p.validators.etag,
            last_modified: p.validators.last_modified,
            filename: p.filename,
        })
    }

    /// Open `range` of the version of the file that has these validators and this size.
    pub async fn open(
        &self,
        etag: Option<&str>,
        last_modified: Option<&str>,
        size: u64,
        range: Range<u64>,
    ) -> Result<impl Stream<Item = Result<Bytes, RangedError>> + Send + use<>, RangedError> {
        let validators = Validators {
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
        };
        let resp = self
            .http
            .open_range(&self.url, &validators, size, range.start, range.end)
            .await?;
        Ok(resp
            .bytes_stream()
            .map_err(|e| RangedError::from(from_reqwest(e))))
    }
}
