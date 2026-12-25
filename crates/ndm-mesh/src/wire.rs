//! What devices say to each other: length-prefixed JSON frames on QUIC streams.

use std::collections::BTreeMap;
use std::path::Component;

use iroh::endpoint::{RecvStream, SendStream};
use ndm_proto::{EventEnvelope, JobAction};
use ndm_types::{Digest, JobId, JobRequest, Policy, Source};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::MeshError;
use crate::group::{EntryHash, SignedEntry};
use crate::identity::{DeviceId, DeviceKeys, Hybrid};

/// Version of all messages here. A device refuses any other.
pub(crate) const V: u32 = 1;
/// Largest frame before a peer has proved who it is.
pub(crate) const SMALL: usize = 64 << 10;
/// Largest request from a member (a `.torrent` file, the whole group log).
pub(crate) const REQUEST: usize = 4 << 20;
/// Largest answer, or message on a channel.
pub(crate) const LARGE: usize = 24 << 20;

/// Send one frame.
pub(crate) async fn send<T: Serialize>(to: &mut SendStream, msg: &T) -> Result<(), MeshError> {
    send_bytes(to, &serde_json::to_vec(msg)?).await
}

pub(crate) async fn send_bytes(to: &mut SendStream, body: &[u8]) -> Result<(), MeshError> {
    let len = u32::try_from(body.len())
        .ok()
        .filter(|&n| n as usize <= LARGE)
        .ok_or_else(|| MeshError::Protocol("message too large".into()))?;
    to.write_all(&len.to_be_bytes()).await?;
    to.write_all(body).await?;
    Ok(())
}

/// Receive one frame of at most `max` bytes; `None` when the stream ended properly.
pub(crate) async fn recv_bytes(
    from: &mut RecvStream,
    max: usize,
) -> Result<Option<Vec<u8>>, MeshError> {
    let mut len = [0u8; 4];
    let mut at = 0;
    while at < 4 {
        match from.read(&mut len[at..]).await? {
            Some(n) => at += n,
            None if at == 0 => return Ok(None),
            None => return Err(MeshError::Protocol("cut off".into())),
        }
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > max {
        return Err(MeshError::Protocol(format!("a message of {len} bytes")));
    }
    // Grown as bytes arrive: a length alone must not reserve memory.
    let mut body = Vec::with_capacity(len.min(SMALL));
    while body.len() < len {
        let chunk = from
            .read_chunk((len - body.len()).min(SMALL))
            .await?
            .ok_or_else(|| MeshError::Protocol("cut off".into()))?;
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// Receive one frame that must be there.
pub(crate) async fn recv<T: DeserializeOwned>(
    from: &mut RecvStream,
    max: usize,
) -> Result<T, MeshError> {
    let body = recv_bytes(from, max).await?.ok_or(MeshError::Ended)?;
    Ok(serde_json::from_slice(&body)?)
}

// ------------------------------------------------------------------ handshake

/// First message on a connection, from the device that dialled.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Hello {
    pub v: u32,
    pub group: String,
    pub device: DeviceId,
    pub nonce: String,
}

/// Answer to [`Hello`].
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum Welcome {
    /// Same group, but the device is not in my copy of the log: show me yours.
    WhoAreYou,
    /// `hello` is JSON of [`Hello`], signed as the text it is. `sig` proves the answering
    /// device's identity on this very connection.
    Hello { hello: String, sig: Hybrid },
}

/// The dialling device's log, when asked `WhoAreYou`.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Introduce {
    pub entries: Vec<SignedEntry>,
}

/// The dialling device's proof.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Proof {
    pub sig: Hybrid,
}

// -------------------------------------------------------------------- pairing

/// Either side's introduction while pairing. `mac` is keyed with the secret in the code.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct PairHello {
    pub v: u32,
    pub keys: DeviceKeys,
    pub name: String,
    pub nonce: String,
    /// Where else it can be reached (`ip:port`).
    pub addrs: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SignedPairHello {
    /// JSON of [`PairHello`], signed as the text it is.
    pub hello: String,
    pub mac: String,
    pub sig: Hybrid,
}

/// The existing device's verdict.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(crate) enum PairVerdict {
    Accepted { entries: Vec<SignedEntry> },
    Refused { reason: String },
}

// ------------------------------------------------------------------- requests

/// A download for another device. It names no path: the other device has a folder for
/// these, and `subfolder` is below it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteJob {
    /// What to download.
    pub source: Source,
    /// Other addresses of the same file.
    #[serde(default)]
    pub mirrors: Vec<Url>,
    /// Digest the file must have.
    #[serde(default)]
    pub expect: Option<Digest>,
    /// Extra request headers; none that carry credentials.
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Scheduling policy.
    #[serde(default)]
    pub policy: Policy,
    /// Caller-chosen idempotency key.
    #[serde(default)]
    pub client_key: Option<String>,
    /// Folder below the other device's download folder.
    #[serde(default)]
    pub subfolder: Option<String>,
    /// Start a new job even if an identical one exists.
    #[serde(default)]
    pub force: bool,
}

/// `ip:port` addresses by device. Hints: whoever answers there still has to prove itself.
pub(crate) type Addrs = BTreeMap<DeviceId, Vec<String>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub(crate) enum Call {
    /// "These entries I have": answered with [`SyncAnswer`].
    Sync {
        have: Vec<EntryHash>,
        /// Where the asking device last reached the others.
        #[serde(default)]
        addrs: Addrs,
    },
    /// Entries the other side lacked.
    Push {
        entries: Vec<SignedEntry>,
    },
    Capabilities,
    SubmitJob {
        job: Box<RemoteJob>,
    },
    Jobs,
    Job {
        id: JobId,
    },
    Control {
        id: JobId,
        action: JobAction,
    },
    /// Followed by [`EventFrame`]s until either side ends the stream.
    JobEvents {
        since: Option<(String, u64)>,
    },
    /// Name, size and BLAKE3 of a finished file.
    BlobInfo {
        id: JobId,
    },
    /// Its bytes from `offset`, if it still is the file with this BLAKE3.
    FetchBlob {
        id: JobId,
        blake3: String,
        offset: u64,
    },
    /// The rest of the stream belongs to whoever registered `name`.
    Channel {
        name: String,
    },
}

/// First frame of every stream after the handshake.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Request {
    pub v: u32,
    /// Derived from this connection's TLS secrets: a request recorded on another
    /// connection does not fit.
    pub session: String,
    /// Never used twice on a connection.
    pub seq: u64,
    #[serde(flatten)]
    pub call: Call,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Answer {
    /// Still working (reading a large file to compute its checksum).
    Wait,
    Ok(Value),
    Err(Refusal),
}

/// Why a request was not carried out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// For programs.
    pub code: RefusalCode,
    /// For people.
    pub message: String,
}

/// Kinds of [`Refusal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// The device's role, or this device's settings, do not allow it.
    Forbidden,
    /// No such download or file.
    NotFound,
    /// Not in this state.
    Conflict,
    /// Makes no sense.
    BadRequest,
    /// Too many requests: try again later.
    Busy,
    /// A repeated or misplaced message.
    Replay,
    /// Something broke.
    Internal,
}

impl Refusal {
    /// A refusal with a message.
    pub fn new(code: RefusalCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SyncAnswer {
    /// What the asking device lacks.
    pub entries: Vec<SignedEntry>,
    /// What the answering device lacks.
    pub want: Vec<EntryHash>,
    /// Where the answering device last reached the others.
    #[serde(default)]
    pub addrs: Addrs,
}

/// A finished file, as offered to other devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BlobInfo {
    pub name: String,
    pub size: u64,
    pub blake3: String,
}

/// One message of the stream of downloads' changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum EventFrame {
    /// Where the stream starts. Always first.
    Start {
        /// The other daemon's run.
        epoch: String,
        /// Number of its last event so far.
        seq: u64,
    },
    /// The point asked for is gone: list the downloads again.
    Resync {
        /// Why.
        reason: String,
    },
    /// A change.
    Event {
        /// The change.
        event: Box<EventEnvelope>,
    },
    /// Nothing happened for a while.
    Ping,
}

impl RemoteJob {
    /// What `request` becomes for another device. Its destination must be a relative folder
    /// (empty for the other device's download folder itself).
    pub fn from_request(request: &JobRequest, force: bool) -> Result<Self, MeshError> {
        let ndm_types::Destination::Dir { path } = &request.dest else {
            return Err(MeshError::Input(
                "on another device a download goes into its download folder".into(),
            ));
        };
        // Always with `/`, whatever this computer uses.
        let parts = path.components().map(|c| match c {
            Component::Normal(n) => n.to_str(),
            _ => None,
        });
        let subfolder = parts.collect::<Option<Vec<_>>>().ok_or_else(|| {
            MeshError::Input(
                "on another device you can name a subfolder of its download folder, like `models/small`"
                    .into(),
            )
        })?;
        let subfolder = subfolder.join("/");
        if !request.cookies.is_empty()
            || request
                .headers
                .iter()
                .any(|(k, _)| ndm_types::is_secret_header(k))
        {
            return Err(MeshError::Input(
                "logins (cookies, and headers that may carry one) are not sent to other devices"
                    .into(),
            ));
        }
        if crate::policy::has_login(&request.source, &request.mirrors) {
            return Err(MeshError::Input(
                "an address with a user name or password in it (`user:password@host`) is not sent to other devices; take it out of the address"
                    .into(),
            ));
        }
        Ok(Self {
            source: request.source.clone(),
            mirrors: request.mirrors.clone(),
            expect: request.expect.clone(),
            headers: request.headers.clone(),
            policy: request.policy.clone(),
            client_key: request.client_key.clone(),
            subfolder: (!subfolder.is_empty()).then_some(subfolder),
            force,
        })
    }
}
