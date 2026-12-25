//! Native messaging framing: a 4-byte little-endian length, then that many
//! bytes of UTF-8 JSON, in both directions (Chrome and Firefox agree on this).

use std::io::{self, Read, Write};

/// Largest message the host accepts from the browser. (The browsers allow
/// more; nothing the extension sends is anywhere near this.)
pub const MAX_IN: usize = 1024 * 1024;
/// Largest message the browser accepts from the host (Chrome's own limit).
pub const MAX_OUT: usize = 1024 * 1024;

/// Why a frame could not be read or written.
#[derive(Debug)]
pub enum FrameError {
    /// The announced length is over the limit. The stream cannot be trusted
    /// any more (the body was not consumed), so the host stops after saying so.
    TooLarge {
        /// Announced (or attempted) length in bytes.
        len: u64,
        /// The limit that applied.
        max: usize,
    },
    /// The stream ended inside a frame.
    Truncated,
    /// Reading or writing failed.
    Io(io::Error),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::TooLarge { len, max } => {
                write!(f, "a message of {len} bytes is over the {max} byte limit")
            }
            FrameError::Truncated => f.write_str("the message was cut off"),
            FrameError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for FrameError {}

/// Read exactly `buf.len()` bytes. `Ok(false)` means a clean end of input
/// before the first byte.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<bool, FrameError> {
    let mut got = 0;
    while got < buf.len() {
        match r.read(&mut buf[got..]) {
            Ok(0) if got == 0 => return Ok(false),
            Ok(0) => return Err(FrameError::Truncated),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(FrameError::Io(e)),
        }
    }
    Ok(true)
}

/// Read one frame. `Ok(None)` is the browser closing the pipe between messages.
pub fn read_frame<R: Read>(r: &mut R, max: usize) -> Result<Option<Vec<u8>>, FrameError> {
    let mut head = [0u8; 4];
    if !read_full(r, &mut head)? {
        return Ok(None);
    }
    let len = u64::from(u32::from_le_bytes(head));
    if len > max as u64 {
        return Err(FrameError::TooLarge { len, max });
    }
    let mut body = vec![0u8; len as usize];
    if len > 0 && !read_full(r, &mut body)? {
        return Err(FrameError::Truncated);
    }
    Ok(Some(body))
}

/// Write one frame and flush.
pub fn write_frame<W: Write>(w: &mut W, body: &[u8], max: usize) -> Result<(), FrameError> {
    let too_large = || FrameError::TooLarge {
        len: body.len() as u64,
        max,
    };
    if body.len() > max {
        return Err(too_large());
    }
    let len = u32::try_from(body.len()).map_err(|_| too_large())?;
    w.write_all(&len.to_le_bytes())
        .and_then(|()| w.write_all(body))
        .and_then(|()| w.flush())
        .map_err(FrameError::Io)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(body: &[u8]) -> Vec<u8> {
        let mut v = (body.len() as u32).to_le_bytes().to_vec();
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn round_trip_and_clean_end() {
        let mut wire = Vec::new();
        write_frame(&mut wire, b"{\"a\":1}", MAX_OUT).expect("write");
        write_frame(&mut wire, b"", MAX_OUT).expect("write empty");
        assert_eq!(&wire[..4], &[7, 0, 0, 0], "little endian length");
        let mut r = wire.as_slice();
        assert_eq!(
            read_frame(&mut r, MAX_IN).expect("read"),
            Some(b"{\"a\":1}".to_vec())
        );
        assert_eq!(read_frame(&mut r, MAX_IN).expect("empty"), Some(vec![]));
        assert!(read_frame(&mut r, MAX_IN).expect("eof").is_none());
    }

    #[test]
    fn oversized_input_is_refused_before_reading_the_body() {
        let mut head = ((MAX_IN as u32) + 1).to_le_bytes().to_vec();
        head.extend_from_slice(b"xx");
        let err = read_frame(&mut head.as_slice(), MAX_IN).expect_err("too large");
        assert!(matches!(err, FrameError::TooLarge { len, .. } if len == MAX_IN as u64 + 1));
        // exactly at the limit is fine
        let ok = framed(&vec![b' '; MAX_IN]);
        assert_eq!(
            read_frame(&mut ok.as_slice(), MAX_IN)
                .expect("limit")
                .map(|b| b.len()),
            Some(MAX_IN)
        );
    }

    #[test]
    fn truncated_frames_are_errors_not_eof() {
        assert!(matches!(
            read_frame(&mut [1u8, 0].as_slice(), MAX_IN),
            Err(FrameError::Truncated)
        ));
        let mut cut = framed(b"hello");
        cut.truncate(6);
        assert!(matches!(
            read_frame(&mut cut.as_slice(), MAX_IN),
            Err(FrameError::Truncated)
        ));
    }

    #[test]
    fn oversized_output_is_refused_and_writes_nothing() {
        let mut out = Vec::new();
        let err = write_frame(&mut out, &vec![0u8; MAX_OUT + 1], MAX_OUT).expect_err("too large");
        assert!(matches!(err, FrameError::TooLarge { .. }));
        assert!(out.is_empty());
    }
}
