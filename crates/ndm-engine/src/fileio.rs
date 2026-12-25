//! Positional file I/O helpers (portable across Unix and Windows).

use std::fs::File;
use std::io;

/// Write all of `buf` at `offset` without touching the file cursor.
pub fn write_all_at(file: &File, buf: &[u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::write_all_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut written = 0;
        while written < buf.len() {
            let n = file.seek_write(&buf[written..], offset + written as u64)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            written += n;
        }
        Ok(())
    }
}

/// Fill `buf` from `offset` without touching the file cursor.
pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut read = 0;
        while read < buf.len() {
            let n = file.seek_read(&mut buf[read..], offset + read as u64)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            read += n;
        }
        Ok(())
    }
}

/// Reserve `len` bytes for the file. Uses real allocation where the
/// filesystem supports it (so a full disk fails now, not at 99%) and falls
/// back to a sparse `set_len`.
pub fn preallocate(file: &File, len: u64) -> io::Result<()> {
    match fs4::FileExt::allocate(file, len) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::StorageFull => Err(e),
        Err(_) => file.set_len(len),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positional_write_read_roundtrip() {
        let dir = tempfile::tempdir().expect("tmp");
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(dir.path().join("f"))
            .expect("open");
        preallocate(&f, 10).expect("alloc");
        assert_eq!(f.metadata().expect("meta").len(), 10);
        write_all_at(&f, b"world", 5).expect("w");
        write_all_at(&f, b"hello", 0).expect("w");
        let mut buf = [0u8; 10];
        read_exact_at(&f, &mut buf, 0).expect("r");
        assert_eq!(&buf, b"helloworld");
    }
}
