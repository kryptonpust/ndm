//! The messages of a swarm and their wire form.
//!
//! A frame is `[version u8][kind u8][body]`, integers little-endian. Every length is
//! checked against its limit before anything is allocated, unknown kinds and trailing
//! bytes are errors, and decoding never panics (property tests feed it anything).
//!
//! Each side starts with [`Message::Status`], which names the swarm, followed by
//! [`Message::Bitfield`] and the signed hashes ([`Message::Have`]) for it. The device
//! that invites another one sends [`Message::Manifest`] before that.

use bytes::{BufMut, Bytes, BytesMut};

use crate::id::{DeviceId, Identity, LaneId, SwarmId};
use crate::manifest::MAX_MANIFEST;
use crate::piece::{MAX_PIECES, PieceHash};

/// Protocol version.
pub const VERSION: u8 = 1;
/// Most file data in one [`Message::Piece`].
pub const MAX_DATA: usize = 1 << 20;
/// Longest frame.
pub const MAX_FRAME: usize = MAX_DATA + 64;
/// Most hashes in one [`Message::Have`].
pub const MAX_HAVE: usize = 256;
/// Most devices in [`Status::linked`].
pub const MAX_LINKED: usize = 64;

const HAVE_CONTEXT: &str = "NDM-SWARM-PIECE-V1";

/// Why a frame was not understood.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    /// Ends too early.
    #[error("message too short")]
    TooShort,
    /// Longer than allowed, or bytes left over.
    #[error("message too long")]
    TooLong,
    /// Another protocol version.
    #[error("unknown protocol version")]
    Version,
    /// A field has a value it must not have.
    #[error("invalid {0}")]
    Invalid(&'static str),
    /// The signature does not fit.
    #[error("invalid signature")]
    Signature,
}

/// Whether a device can fetch from the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebState {
    /// Yes.
    Ready,
    /// Not now: its user does not allow it (metered connection, low battery).
    Off,
    /// The source refuses it.
    Refused,
}

/// How a device takes part. Sent first on a link, then regularly as a sign of life.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The swarm this link is for.
    pub swarm: SwarmId,
    /// Whether it can fetch from the source.
    pub web: WebState,
    /// Whether it sends pieces to others.
    pub serve: bool,
    /// Its internet connection. Unknown counts as one of its own.
    pub lane: Option<LaneId>,
    /// Bytes per second it gets from the source now; 0 = not known.
    pub speed: u64,
    /// Bytes per second it is expected to reach; 0 = not known. Decides which device
    /// of a lane fetches, so it must not change during the download.
    pub capacity: u64,
    /// The devices it exchanges pieces with.
    pub linked: Vec<DeviceId>,
}

/// The hash of a piece, signed by the device that fetched it from the source. Others
/// that got the piece from there pass it on unchanged, so everyone knows its origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignedPiece {
    /// Piece index.
    pub piece: u32,
    /// Its hash.
    pub hash: PieceHash,
    /// Who fetched it from the source.
    pub origin: DeviceId,
    /// Ed25519 over swarm, index and hash.
    pub signature: [u8; 64],
}

impl SignedPiece {
    fn signed_bytes(swarm: &SwarmId, piece: u32, hash: &PieceHash) -> Vec<u8> {
        [&swarm.0[..], &piece.to_le_bytes(), &hash.0].concat()
    }

    /// Vouch for a piece this device fetched itself. `None` if it is in no group.
    pub fn sign(me: &dyn Identity, swarm: &SwarmId, piece: u32, hash: PieceHash) -> Option<Self> {
        Some(Self {
            piece,
            hash,
            origin: me.id(),
            signature: me.sign(HAVE_CONTEXT, &Self::signed_bytes(swarm, piece, &hash))?,
        })
    }

    /// Whether `origin` is a member and signed this for `swarm`.
    pub fn verify(&self, me: &dyn Identity, swarm: &SwarmId) -> bool {
        me.verify(
            self.origin,
            HAVE_CONTEXT,
            &Self::signed_bytes(swarm, self.piece, &self.hash),
            &self.signature,
        )
    }

    /// Encoded size.
    pub(crate) const LEN: usize = 4 + 32 + 16 + 64;

    pub(crate) fn write(&self, w: &mut Writer) {
        w.u32(self.piece);
        w.raw(&self.hash.0);
        w.raw(&self.origin.0);
        w.raw(&self.signature);
    }

    pub(crate) fn read(r: &mut Reader) -> Result<Self, DecodeError> {
        Ok(Self {
            piece: r.u32()?,
            hash: PieceHash(r.array()?),
            origin: DeviceId(r.array()?),
            signature: r.array()?,
        })
    }
}

/// "I am fetching this piece from the source", repeated while it makes progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    /// Piece index.
    pub piece: u32,
    /// Counts up each time the piece is claimed anew. Of two claims the higher round
    /// wins, in the same round the smaller device id.
    pub round: u32,
    /// A deliberate second fetch of a piece someone else is still busy with.
    pub endgame: bool,
    /// Bytes fetched so far.
    pub done: u32,
}

/// What is called off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cancel {
    /// The sender no longer fetches this piece from the source.
    Claim(u32),
    /// The sender no longer wants the answer to its request with this id.
    Request(u32),
    /// The sender does not answer the receiver's request with this id.
    Refused(u32),
}

/// Why a swarm ends for everyone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    /// The source has another version of the file now.
    SourceChanged,
}

/// Everything devices say to each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// The invitation: [`crate::SignedManifest::encoded`], not checked yet.
    Manifest(Bytes),
    /// See [`Status`].
    Status(Status),
    /// The pieces the sender holds, in the form of [`crate::Bitfield::as_bytes`].
    Bitfield(Bytes),
    /// New pieces the sender holds, or the hashes for its bitfield.
    Have(Vec<SignedPiece>),
    /// See [`Claim`].
    Claim(Claim),
    /// Send me this piece.
    Request {
        /// Chosen by the asker, repeated in the answer.
        id: u32,
        /// Piece index.
        piece: u32,
    },
    /// A part of a piece, in order.
    Piece {
        /// The request it answers.
        id: u32,
        /// Offset within the piece.
        offset: u32,
        /// 1 to [`MAX_DATA`] bytes.
        data: Bytes,
    },
    /// See [`Cancel`].
    Cancel(Cancel),
    /// The swarm is over.
    Abort(AbortReason),
}

impl Message {
    /// The wire form.
    pub fn encode(&self) -> Bytes {
        let mut w = Writer::default();
        w.u8(VERSION);
        match self {
            Self::Manifest(m) => {
                w.u8(1);
                w.raw(m);
            }
            Self::Status(s) => {
                w.u8(2);
                w.raw(&s.swarm.0);
                w.u8(match s.web {
                    WebState::Ready => 0,
                    WebState::Off => 1,
                    WebState::Refused => 2,
                });
                w.u8(u8::from(s.serve));
                match s.lane {
                    None => w.u8(0),
                    Some(l) => {
                        w.u8(1);
                        w.raw(&l.0);
                    }
                }
                w.u64(s.speed);
                w.u64(s.capacity);
                let n = s.linked.len().min(MAX_LINKED);
                w.u8(u8::try_from(n).unwrap_or(0));
                for d in &s.linked[..n] {
                    w.raw(&d.0);
                }
            }
            Self::Bitfield(b) => {
                w.u8(3);
                w.raw(b);
            }
            Self::Have(list) => {
                w.u8(4);
                for h in list {
                    h.write(&mut w);
                }
            }
            Self::Claim(c) => {
                w.u8(5);
                w.u32(c.piece);
                w.u32(c.round);
                w.u8(u8::from(c.endgame));
                w.u32(c.done);
            }
            Self::Request { id, piece } => {
                w.u8(6);
                w.u32(*id);
                w.u32(*piece);
            }
            Self::Piece { id, offset, data } => {
                w.u8(7);
                w.u32(*id);
                w.u32(*offset);
                w.raw(data);
            }
            Self::Cancel(c) => {
                w.u8(8);
                let (kind, n) = match c {
                    Cancel::Claim(n) => (0, n),
                    Cancel::Request(n) => (1, n),
                    Cancel::Refused(n) => (2, n),
                };
                w.u8(kind);
                w.u32(*n);
            }
            Self::Abort(AbortReason::SourceChanged) => {
                w.u8(9);
                w.u8(0);
            }
        }
        w.finish()
    }

    /// Read a frame. No signature is checked here. Whether piece indices exist is for the receiver to
    /// check, which knows the grid; they are below the largest number allowed.
    pub fn decode(frame: Bytes) -> Result<Self, DecodeError> {
        if frame.len() > MAX_FRAME {
            return Err(DecodeError::TooLong);
        }
        let mut r = Reader::new(frame);
        if r.u8()? != VERSION {
            return Err(DecodeError::Version);
        }
        let msg = match r.u8()? {
            1 => {
                let m = r.rest();
                if m.len() > MAX_MANIFEST {
                    return Err(DecodeError::TooLong);
                }
                Self::Manifest(m)
            }
            2 => Self::Status(Status {
                swarm: SwarmId(r.array()?),
                web: match r.u8()? {
                    0 => WebState::Ready,
                    1 => WebState::Off,
                    2 => WebState::Refused,
                    _ => return Err(DecodeError::Invalid("source state")),
                },
                serve: r.bool()?,
                lane: if r.bool()? {
                    Some(LaneId(r.array()?))
                } else {
                    None
                },
                speed: r.u64()?,
                capacity: r.u64()?,
                linked: {
                    let n = usize::from(r.u8()?);
                    if n > MAX_LINKED {
                        return Err(DecodeError::TooLong);
                    }
                    (0..n)
                        .map(|_| r.array().map(DeviceId))
                        .collect::<Result<_, _>>()?
                },
            }),
            3 => {
                let b = r.rest();
                if b.len() > (MAX_PIECES / 8) as usize {
                    return Err(DecodeError::TooLong);
                }
                Self::Bitfield(b)
            }
            4 => {
                let n = r.left() / SignedPiece::LEN;
                if n > MAX_HAVE {
                    return Err(DecodeError::TooLong);
                }
                if n == 0 {
                    return Err(DecodeError::TooShort);
                }
                let list = (0..n)
                    .map(|_| SignedPiece::read(&mut r))
                    .collect::<Result<Vec<_>, _>>()?;
                for h in &list {
                    index(h.piece)?;
                }
                Self::Have(list)
            }
            5 => Self::Claim(Claim {
                piece: index(r.u32()?)?,
                round: r.u32()?,
                endgame: r.bool()?,
                done: r.u32()?,
            }),
            6 => Self::Request {
                id: r.u32()?,
                piece: index(r.u32()?)?,
            },
            7 => {
                let (id, offset, data) = (r.u32()?, r.u32()?, r.rest());
                if data.is_empty() {
                    return Err(DecodeError::TooShort);
                }
                if data.len() > MAX_DATA {
                    return Err(DecodeError::TooLong);
                }
                Self::Piece { id, offset, data }
            }
            8 => {
                let (kind, n) = (r.u8()?, r.u32()?);
                Self::Cancel(match kind {
                    0 => Cancel::Claim(index(n)?),
                    1 => Cancel::Request(n),
                    2 => Cancel::Refused(n),
                    _ => return Err(DecodeError::Invalid("cancel kind")),
                })
            }
            9 => match r.u8()? {
                0 => Self::Abort(AbortReason::SourceChanged),
                _ => return Err(DecodeError::Invalid("abort reason")),
            },
            _ => return Err(DecodeError::Invalid("message kind")),
        };
        r.end()?;
        Ok(msg)
    }
}

fn index(piece: u32) -> Result<u32, DecodeError> {
    if piece < MAX_PIECES {
        Ok(piece)
    } else {
        Err(DecodeError::Invalid("piece index"))
    }
}

/// Appends fields.
#[derive(Default)]
pub(crate) struct Writer(BytesMut);

impl Writer {
    pub(crate) fn u8(&mut self, v: u8) {
        self.0.put_u8(v);
    }
    pub(crate) fn u32(&mut self, v: u32) {
        self.0.put_u32_le(v);
    }
    pub(crate) fn u64(&mut self, v: u64) {
        self.0.put_u64_le(v);
    }
    pub(crate) fn raw(&mut self, v: &[u8]) {
        self.0.put_slice(v);
    }
    /// With a length in front.
    pub(crate) fn bytes32(&mut self, v: &[u8]) {
        self.u32(u32::try_from(v.len()).unwrap_or(u32::MAX));
        self.raw(v);
    }
    pub(crate) fn opt_str(&mut self, v: Option<&str>) {
        self.u8(u8::from(v.is_some()));
        if let Some(v) = v {
            self.bytes32(v.as_bytes());
        }
    }
    pub(crate) fn finish(self) -> Bytes {
        self.0.freeze()
    }
}

/// Takes fields off the front.
pub(crate) struct Reader(Bytes);

impl Reader {
    pub(crate) fn new(b: Bytes) -> Self {
        Self(b)
    }
    fn take(&mut self, n: usize) -> Result<Bytes, DecodeError> {
        if n > self.0.len() {
            return Err(DecodeError::TooShort);
        }
        Ok(self.0.split_to(n))
    }
    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut out = [0; N];
        out.copy_from_slice(&self.take(N)?);
        Ok(out)
    }
    pub(crate) fn u8(&mut self) -> Result<u8, DecodeError> {
        self.array::<1>().map(|b| b[0])
    }
    pub(crate) fn u32(&mut self) -> Result<u32, DecodeError> {
        self.array().map(u32::from_le_bytes)
    }
    pub(crate) fn u64(&mut self) -> Result<u64, DecodeError> {
        self.array().map(u64::from_le_bytes)
    }
    pub(crate) fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Invalid("flag")),
        }
    }
    pub(crate) fn bytes32(&mut self, max: usize) -> Result<Bytes, DecodeError> {
        let n = usize::try_from(self.u32()?).map_err(|_| DecodeError::TooLong)?;
        if n > max {
            return Err(DecodeError::TooLong);
        }
        self.take(n)
    }
    pub(crate) fn string32(&mut self, max: usize) -> Result<String, DecodeError> {
        String::from_utf8(self.bytes32(max)?.to_vec()).map_err(|_| DecodeError::Invalid("text"))
    }
    pub(crate) fn opt_str(&mut self, max: usize) -> Result<Option<String>, DecodeError> {
        Ok(if self.bool()? {
            Some(self.string32(max)?)
        } else {
            None
        })
    }
    pub(crate) fn left(&self) -> usize {
        self.0.len()
    }
    pub(crate) fn rest(&mut self) -> Bytes {
        std::mem::take(&mut self.0)
    }
    pub(crate) fn end(&self) -> Result<(), DecodeError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(DecodeError::TooLong)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::SignedManifest;
    use crate::mem::Keys;
    use proptest::prelude::*;

    fn message() -> impl Strategy<Value = Message> {
        let bytes = |max: usize| proptest::collection::vec(any::<u8>(), 1..max);
        let status = (
            any::<[u8; 32]>(),
            0..3u8,
            any::<(bool, u64, u64)>(),
            proptest::option::of(any::<[u8; 16]>()),
            proptest::collection::vec(any::<[u8; 16]>(), 0..MAX_LINKED + 1),
        )
            .prop_map(|(swarm, web, (serve, speed, capacity), lane, linked)| {
                Message::Status(Status {
                    swarm: SwarmId(swarm),
                    web: [WebState::Ready, WebState::Off, WebState::Refused][usize::from(web)],
                    serve,
                    lane: lane.map(LaneId),
                    speed,
                    capacity,
                    linked: linked.into_iter().map(DeviceId).collect(),
                })
            });
        let have = (0..MAX_PIECES, any::<([u8; 32], [u8; 16])>(), 1..5usize).prop_map(
            |(piece, (hash, origin), n)| {
                let h = SignedPiece {
                    piece,
                    hash: PieceHash(hash),
                    origin: DeviceId(origin),
                    signature: [7; 64],
                };
                Message::Have(vec![h; n])
            },
        );
        prop_oneof![
            bytes(300).prop_map(|b| Message::Manifest(b.into())),
            status,
            bytes(300).prop_map(|b| Message::Bitfield(b.into())),
            have,
            (0..MAX_PIECES, any::<(u32, bool, u32)>()).prop_map(
                |(piece, (round, endgame, done))| Message::Claim(Claim {
                    piece,
                    round,
                    endgame,
                    done
                })
            ),
            (any::<u32>(), 0..MAX_PIECES).prop_map(|(id, piece)| Message::Request { id, piece }),
            (any::<(u32, u32)>(), bytes(300)).prop_map(|((id, offset), b)| Message::Piece {
                id,
                offset,
                data: b.into()
            }),
            (0..MAX_PIECES).prop_map(|p| Message::Cancel(Cancel::Claim(p))),
            any::<u32>().prop_map(|p| Message::Cancel(Cancel::Request(p))),
            any::<u32>().prop_map(|p| Message::Cancel(Cancel::Refused(p))),
            Just(Message::Abort(AbortReason::SourceChanged)),
        ]
    }

    fn keys() -> Keys {
        Keys::group(&[[1; 32]]).remove(0)
    }

    proptest! {
        #[test]
        fn roundtrip(m in message()) {
            let frame = m.encode();
            prop_assert!(frame.len() <= MAX_FRAME);
            prop_assert_eq!(Message::decode(frame), Ok(m));
        }

        #[test]
        fn anything_is_survived(b in proptest::collection::vec(any::<u8>(), 0..400), kind in 0..12u8) {
            let _ = Message::decode(b.clone().into());
            let _ = Message::decode([&[VERSION, kind], &b[..]].concat().into());
            let _ = SignedManifest::decode(b.into(), &keys());
        }

        /// Bent, shortened and lengthened messages: no panic, and what is accepted has
        /// one spelling only.
        #[test]
        fn mutations_are_survived(
            m in message(), at in any::<prop::sample::Index>(), x in 1..=255u8, cut in any::<prop::sample::Index>(),
        ) {
            let good = m.encode().to_vec();
            let mut bent = good.clone();
            bent[at.index(good.len())] ^= x;
            let bent = Bytes::from(bent);
            if let Ok(m) = Message::decode(bent.clone()) {
                prop_assert_eq!(m.encode(), bent);
            }
            let _ = Message::decode(good[..cut.index(good.len())].to_vec().into());
            let mut longer = good;
            longer.push(x);
            let _ = Message::decode(longer.into());
        }
    }

    #[test]
    fn limits() {
        let piece = |n| Message::Piece {
            id: 1,
            offset: 0,
            data: vec![0; n].into(),
        };
        assert!(Message::decode(piece(MAX_DATA).encode()).is_ok());
        assert_eq!(
            Message::decode(piece(MAX_DATA + 1).encode()),
            Err(DecodeError::TooLong)
        );
        assert_eq!(
            Message::decode(piece(0).encode()),
            Err(DecodeError::TooShort)
        );
        assert_eq!(
            Message::decode(vec![0; MAX_FRAME + 1].into()),
            Err(DecodeError::TooLong)
        );
        let far = Message::Request {
            id: 0,
            piece: MAX_PIECES,
        };
        assert!(Message::decode(far.encode()).is_err());
        let mut other = Message::Abort(AbortReason::SourceChanged).encode().to_vec();
        other[0] = 2;
        assert_eq!(Message::decode(other.into()), Err(DecodeError::Version));
    }

    #[test]
    fn piece_signatures_are_bound_to_swarm_piece_and_hash() {
        let g = Keys::group(&[[1; 32], [2; 32]]);
        let (key, me) = (&g[0], &g[1]);
        let swarm = SwarmId([5; 32]);
        let good = SignedPiece::sign(key, &swarm, 3, PieceHash([6; 32])).expect("sign");
        assert!(good.verify(me, &swarm));
        assert!(!good.verify(me, &SwarmId([4; 32])));
        assert!(!SignedPiece { piece: 4, ..good }.verify(me, &swarm));
        let hash = PieceHash([0; 32]);
        assert!(!SignedPiece { hash, ..good }.verify(me, &swarm));
        let origin = me.id();
        assert!(!SignedPiece { origin, ..good }.verify(me, &swarm));
    }
}
