//! Cooperative download: one file fetched by several of a user's devices at once
//! (architecture §7.3, `docs/cooperative-download.md`).
//!
//! BitTorrent's swarm model without BitTorrent's wire protocol: the file is cut into
//! pieces, its original address is a *web seed* every device can fetch ranges from,
//! and devices pass finished pieces on to each other.
//!
//! - [`sched`]: who fetches what, a pure model without I/O or clock;
//! - [`message`], [`manifest`]: what devices say to each other;
//! - [`run`]: the driver, which runs the scheduler over the two traits
//!   [`PeerLink`] (another device) and [`WebSeed`] (the source);
//! - [`mem`]: links within one process, for tests and simulations;
//! - [`FramedLink`]: a [`PeerLink`] made of two plain message channels;
//! - [`HttpSeed`]: the source over HTTP.
//!
//! The crate knows nothing about how devices find, pair with or authenticate each
//! other: that is the transport's job, see [`PeerLink`].

mod bits;
mod driver;
mod framed;
mod http;
mod id;
mod link;
pub mod manifest;
pub mod mem;
pub mod message;
mod piece;
pub mod sched;
mod store;
mod throttle;

pub use bits::Bitfield;
pub use driver::{
    Arriving, Flag, Flagged, Options, Place, Policy, Power, Progress, Report, Stats, Swarm,
    SwarmError, invitation, run,
};
pub use framed::{FrameReceiver, FrameSender, FramedLink};
pub use http::HttpSeed;
pub use id::{DeviceId, Identity, LaneId, SwarmId};
pub use link::{Channel, LinkError, PeerLink, SeedError, SeedStream, WebSeed};
pub use manifest::{ExpectedDigest, Manifest, ManifestError, SignedManifest, Source};
pub use piece::{DEFAULT_PIECE_SIZE, PieceGrid, PieceHash};
pub use store::{held, reclaim, remove_leftovers, salvage, saved_manifest};
pub use throttle::Throttle;
