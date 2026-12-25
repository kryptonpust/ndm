//! The source over HTTP(S), with the engine's own HTTP driver: strict TLS, no redirect
//! from https to http, strict `Content-Range` and validator checks.

use std::ops::Range;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use ndm_engine::EngineConfig;
use ndm_engine::ranged::{RangedError, RangedHttp};
use url::Url;

use crate::link::{SeedError, SeedStream, WebSeed};
use crate::manifest::{ManifestError, Source, shareable};

/// A [`WebSeed`] over HTTP.
#[derive(Clone)]
pub struct HttpSeed {
    http: RangedHttp,
}

impl From<RangedError> for SeedError {
    fn from(e: RangedError) -> Self {
        match e {
            RangedError::Transient {
                message,
                retry_after,
            } => Self::Transient {
                message,
                retry_after,
            },
            RangedError::Changed => Self::Changed,
            RangedError::Refused(m) | RangedError::Permanent(m) => Self::Refused(m),
        }
    }
}

impl HttpSeed {
    /// `headers` are this device's own (cookies, authorisation). They are never part of
    /// the manifest, and secret ones go only to the origin of `url`.
    pub fn new(
        cfg: &EngineConfig,
        url: Url,
        headers: &[(String, String)],
    ) -> Result<Self, SeedError> {
        Ok(Self {
            http: RangedHttp::new(cfg, url, headers)?,
        })
    }

    /// Ask the server for what a manifest must say about the file. An inner error
    /// means: not a file for several devices, download it on one.
    pub async fn describe(&self) -> Result<Result<Source, ManifestError>, SeedError> {
        let p = self.http.probe().await?;
        if !p.accepts_ranges {
            return Ok(Err(ManifestError::NoRanges));
        }
        Ok(Source::new(
            self.http.url().clone(),
            p.size.unwrap_or(0),
            p.etag,
            p.last_modified,
        ))
    }
}

#[async_trait]
impl WebSeed for HttpSeed {
    async fn fetch(&self, source: &Source, range: Range<u64>) -> Result<SeedStream, SeedError> {
        if shareable(self.http.url().clone()) != *source.url() {
            return Err(SeedError::Refused(
                "the client was made for another address".into(),
            ));
        }
        let body = self
            .http
            .open(source.etag(), source.last_modified(), source.size(), range)
            .await?;
        Ok(body.map_err(SeedError::from).boxed())
    }
}
