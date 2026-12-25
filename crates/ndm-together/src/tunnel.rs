//! A TCP connection carried over a mesh channel: what lets the torrent libraries of two
//! devices talk as ordinary peers.

use std::sync::atomic::{AtomicU64, Ordering};

use ndm_mesh::{ChannelReceiver, ChannelSender};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

/// Most bytes in one message.
const CHUNK: usize = 64 << 10;

/// Takes the "unchoke" messages out of what a torrent library says to a peer. That peer then
/// never asks it for data, but still learns which pieces it has.
pub struct Mute {
    /// Bytes to let through before the next message.
    through: u64,
    /// The start of a message: its length, and its kind where that matters.
    head: Vec<u8>,
}

impl Mute {
    /// Length of the handshake, which comes first.
    const HANDSHAKE: u64 = 68;
    const UNCHOKE: u8 = 1;

    pub fn new() -> Self {
        Self {
            through: Self::HANDSHAKE,
            head: Vec::with_capacity(5),
        }
    }

    /// Append to `out` what of `data` may pass.
    fn pass(&mut self, mut data: &[u8], out: &mut Vec<u8>) {
        while !data.is_empty() {
            if self.through > 0 {
                let n = usize::try_from(self.through).map_or(data.len(), |t| t.min(data.len()));
                out.extend_from_slice(&data[..n]);
                self.through -= n as u64;
                data = &data[n..];
                continue;
            }
            self.head.push(data[0]);
            data = &data[1..];
            match *self.head.as_slice() {
                // Only a message of one byte can be an "unchoke": wait for that byte.
                [0, 0, 0, 1] => {}
                [a, b, c, d] => {
                    out.append(&mut self.head);
                    self.through = u32::from_be_bytes([a, b, c, d]).into();
                }
                [_, _, _, _, kind] => {
                    if kind != Self::UNCHOKE {
                        out.extend_from_slice(&self.head);
                    }
                    self.head.clear();
                }
                _ => {}
            }
        }
    }
}

/// Carry bytes both ways until either side ends. `arrived` counts those that came over the
/// channel; `mute` keeps the other side from asking for data.
pub async fn carry(
    tcp: TcpStream,
    mut tx: ChannelSender,
    mut rx: ChannelReceiver,
    arrived: &AtomicU64,
    mut mute: Option<Mute>,
) {
    let (mut read, mut write) = tcp.into_split();
    // Neither `send` nor `recv` may be broken off and taken up again. Each has its own
    // loop, and when one ends both are dropped for good.
    let out = async {
        let mut buf = vec![0; CHUNK];
        let mut left = Vec::new();
        loop {
            match read.read(&mut buf).await {
                Ok(n) if n > 0 => {
                    let data = match &mut mute {
                        Some(m) => {
                            left.clear();
                            m.pass(&buf[..n], &mut left);
                            &left[..]
                        }
                        None => &buf[..n],
                    };
                    if !data.is_empty() && tx.send(data).await.is_err() {
                        return;
                    }
                }
                _ => return,
            }
        }
    };
    let back = async {
        while let Ok(Some(b)) = rx.recv().await {
            arrived.fetch_add(b.len() as u64, Ordering::Relaxed);
            if write.write_all(&b).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = out => {}
        () = back => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_unchoke_is_taken_out() {
        let handshake = [1; 68];
        // Keep-alive, unchoke, a "have" with bytes that look like an unchoke, choke, unchoke,
        // interested.
        let said: [&[u8]; 6] = [
            &[0, 0, 0, 0],
            &[0, 0, 0, 1, 1],
            &[0, 0, 0, 5, 4, 0, 0, 1, 1],
            &[0, 0, 0, 1, 0],
            &[0, 0, 0, 1, 1],
            &[0, 0, 0, 1, 2],
        ];
        let all = [&handshake[..], &said.concat()].concat();
        let want = [&handshake[..], said[0], said[2], said[3], said[5]].concat();
        // However it is cut.
        for size in [1, 2, 3, 7, 70, all.len()] {
            let (mut m, mut out) = (Mute::new(), Vec::new());
            for c in all.chunks(size) {
                m.pass(c, &mut out);
            }
            assert_eq!(out, want, "{size}");
        }
    }
}
