//! What devices say to each other around a swarm (JSON; the swarm itself has its own
//! messages, `ndm_swarm::message`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use bytes::Bytes;
use ndm_mesh::{Channel, ChannelReceiver, ChannelSender};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::lines::LineFacts;

/// Channel on which a device asks another for help.
pub const ASK: &str = "swarm/1/ask";
/// The two channels of a link between two devices of a swarm.
pub const LINK: &str = "swarm/1/link";
/// Longest message here: a manifest and little more.
const MAX: usize = 64 << 10;

/// First message on [`ASK`].
#[derive(Debug, Serialize, Deserialize)]
pub struct Ask {
    /// The signed manifest, base64.
    pub manifest: String,
}

impl Ask {
    pub fn new(manifest: &[u8]) -> Self {
        Self {
            manifest: B64.encode(manifest),
        }
    }

    pub fn manifest(&self) -> Option<Bytes> {
        B64.decode(&self.manifest).ok().map(Into::into)
    }
}

/// Why a device does not help.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum No {
    /// Its person switched helping off.
    Off,
    /// Low on battery. Older versions say it on any battery.
    Battery,
    /// On a metered connection.
    Metered,
    /// It helps with enough already, or has no room.
    Busy,
    /// Not with this download.
    NotThis,
}

/// The answer.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Answer {
    Yes {
        /// To tell internet lines apart.
        line: LineFacts,
    },
    No {
        why: No,
    },
}

/// What the asking device says afterwards.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "say", rename_all = "snake_case")]
pub enum Say {
    /// Begin, or go on, with these devices (ids in hex, the asking one included).
    Go { devices: Vec<String> },
    /// No longer needed.
    Stop,
}

/// First message on each of the two channels of a link.
#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    /// Swarm id, hex.
    pub swarm: String,
    /// The one for file data.
    pub bulk: bool,
    /// The same random text on both.
    pub pair: String,
}

pub async fn send<T: Serialize>(to: &mut ChannelSender, v: &T) -> Result<(), String> {
    let b = serde_json::to_vec(v).map_err(|e| e.to_string())?;
    to.send(&b).await.map_err(|e| e.to_string())
}

/// `None`: the other side has closed the channel.
pub async fn recv<T: DeserializeOwned>(from: &mut ChannelReceiver) -> Result<Option<T>, String> {
    let Some(b) = from.recv().await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    if b.len() > MAX {
        return Err("message too long".into());
    }
    serde_json::from_slice(&b)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// The first message of a channel, and its two halves.
pub async fn first<T: DeserializeOwned>(
    ch: Channel,
) -> Result<(T, ChannelSender, ChannelReceiver), String> {
    let (tx, mut rx) = ch.split();
    let wait = std::time::Duration::from_secs(10);
    let m = tokio::time::timeout(wait, recv(&mut rx))
        .await
        .map_err(|_| "no message")??
        .ok_or("closed at once")?;
    Ok((m, tx, rx))
}
