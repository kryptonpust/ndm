//! The local transport: a Unix domain socket (Linux/macOS) or a named pipe
//! (Windows). Both give a byte stream, which is all HTTP needs.
//!
//! Security: on Unix the socket's directory is created `0700` and the socket
//! itself is `0600` before it becomes visible (bound under a temporary name,
//! chmod, then renamed). On Windows the names of pipes are shared by everyone on
//! the computer, so each start takes a new random one and writes it to the
//! endpoint, a file in the user's own folder: another user cannot take the name
//! first and be given the token. The pipe itself has `reject_remote_clients`;
//! tokio gives no way to set a custom ACL without `unsafe`, so the per-user ACL
//! of architecture §6.1 is **not** applied and the bearer token is the access
//! control.

use std::io;
use std::path::Path;

use tokio::io::{AsyncRead, AsyncWrite};

/// A connected byte stream.
pub trait Io: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Io for T {}

/// A boxed [`Io`].
pub type BoxIo = Box<dyn Io>;

/// Connect to the daemon's endpoint.
pub async fn connect(endpoint: &Path) -> io::Result<BoxIo> {
    imp::connect(endpoint).await
}

/// Accepts client connections on the daemon's endpoint.
pub struct LocalListener {
    inner: imp::Listener,
}

impl LocalListener {
    /// Start listening. The caller must already hold the single-instance lock:
    /// an existing socket file is then known to be stale and is replaced.
    pub fn bind(endpoint: &Path) -> io::Result<Self> {
        Ok(Self {
            inner: imp::Listener::bind(endpoint)?,
        })
    }

    /// Wait for the next client.
    pub async fn accept(&mut self) -> io::Result<BoxIo> {
        self.inner.accept().await
    }
}

#[cfg(unix)]
mod imp {
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use tokio::net::{UnixListener, UnixStream};

    use super::BoxIo;

    pub async fn connect(endpoint: &Path) -> io::Result<BoxIo> {
        Ok(Box::new(UnixStream::connect(endpoint).await?))
    }

    pub struct Listener {
        inner: UnixListener,
        path: PathBuf,
    }

    impl Listener {
        pub fn bind(endpoint: &Path) -> io::Result<Self> {
            if let Some(dir) = endpoint.parent().filter(|d| !d.as_os_str().is_empty())
                && !dir.exists()
            {
                // Everything we create on the way is private to the user.
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o700)
                    .create(dir)?;
            }
            match std::fs::symlink_metadata(endpoint) {
                Ok(m) if m.file_type().is_socket() => std::fs::remove_file(endpoint)?,
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("{} exists and is not a socket", endpoint.display()),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            // Bind under a private temporary name, restrict, then rename: the
            // socket is never visible under its real name with wider permissions.
            let mut tmp = endpoint.as_os_str().to_owned();
            tmp.push(format!(".{}.tmp", std::process::id()));
            let tmp = PathBuf::from(tmp);
            let _ = std::fs::remove_file(&tmp);
            let inner = UnixListener::bind(&tmp)?;
            let finish = || -> io::Result<()> {
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
                std::fs::rename(&tmp, endpoint)
            };
            if let Err(e) = finish() {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            Ok(Self {
                inner,
                path: endpoint.to_path_buf(),
            })
        }

        pub async fn accept(&mut self) -> io::Result<BoxIo> {
            let (stream, _) = self.inner.accept().await?;
            Ok(Box::new(stream))
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};

    use super::BoxIo;

    /// `ERROR_PIPE_BUSY`: all instances are in use; retry shortly.
    const PIPE_BUSY: i32 = 231;
    const PREFIX: &str = r"\\.\pipe\ndm-";

    /// The pipe that `endpoint` names. Anything else in the file is no daemon.
    fn pipe_of(endpoint: &Path) -> io::Result<String> {
        let name = std::fs::read_to_string(endpoint)?;
        let known = name.strip_prefix(PREFIX).is_some_and(|id| {
            !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
        });
        if known {
            Ok(name)
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} names no pipe of NDM", endpoint.display()),
            ))
        }
    }

    pub async fn connect(endpoint: &Path) -> io::Result<BoxIo> {
        let name = pipe_of(endpoint)?;
        let mut tries = 0;
        loop {
            match ClientOptions::new().open(&name) {
                Ok(c) => return Ok(Box::new(c)),
                Err(e) if e.raw_os_error() == Some(PIPE_BUSY) && tries < 20 => {
                    tries += 1;
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => return Err(e),
            }
        }
    }

    pub struct Listener {
        endpoint: PathBuf,
        name: String,
        next: NamedPipeServer,
    }

    impl Listener {
        pub fn bind(endpoint: &Path) -> io::Result<Self> {
            use std::fmt::Write as _;
            let mut id = [0u8; 16];
            getrandom::fill(&mut id).map_err(io::Error::other)?;
            let mut name = PREFIX.to_owned();
            for b in id {
                let _ = write!(name, "{b:02x}");
            }
            // `first_pipe_instance` fails if somebody already has the name.
            let next = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&name)?;
            crate::write_private_file(endpoint, name.as_bytes())?;
            Ok(Self {
                endpoint: endpoint.to_path_buf(),
                name,
                next,
            })
        }

        pub async fn accept(&mut self) -> io::Result<BoxIo> {
            self.next.connect().await?;
            let fresh = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.name)?;
            Ok(Box::new(std::mem::replace(&mut self.next, fresh)))
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            // Not that of a daemon which started meanwhile.
            if pipe_of(&self.endpoint).is_ok_and(|n| n == self.name) {
                let _ = std::fs::remove_file(&self.endpoint);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[tokio::test]
    async fn socket_is_private_and_replaces_a_stale_one() {
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().expect("tmp");
        let sock = dir.path().join("run").join("ndm.sock");
        // A stale socket file from a dead daemon is replaced.
        let stale_dir = dir.path().join("stale");
        std::fs::create_dir_all(&stale_dir).expect("mkdir");
        drop(std::os::unix::net::UnixListener::bind(stale_dir.join("s")).expect("stale"));
        assert!(
            super::LocalListener::bind(&stale_dir.join("s")).is_ok(),
            "a stale socket file is replaced"
        );
        let mut l = super::LocalListener::bind(&sock).expect("bind");
        let mode =
            |p: &std::path::Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode(&sock), 0o600);
        assert_eq!(mode(sock.parent().expect("parent")), 0o700);
        let server = tokio::spawn(async move {
            let mut s = l.accept().await.expect("accept");
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.expect("read");
            s.write_all(&buf).await.expect("write");
            l
        });
        let mut c = super::connect(&sock).await.expect("connect");
        c.write_all(b"ping").await.expect("w");
        let mut back = [0u8; 4];
        c.read_exact(&mut back).await.expect("r");
        assert_eq!(&back, b"ping");
        drop(server.await.expect("join"));
        assert!(!sock.exists(), "dropping the listener removes the socket");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn every_start_has_a_new_pipe_which_only_the_file_names() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().expect("tmp");
        let file = dir.path().join("run").join("ndm.sock");
        let missing = super::connect(&file).await.err().expect("nobody listens");
        assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);

        let mut l = super::LocalListener::bind(&file).expect("bind");
        let first = std::fs::read_to_string(&file).expect("name");
        let server = tokio::spawn(async move {
            let mut s = l.accept().await.expect("accept");
            let mut buf = [0u8; 4];
            s.read_exact(&mut buf).await.expect("read");
            s.write_all(&buf).await.expect("write");
            s.flush().await.expect("flush");
            (l, s)
        });
        let mut c = super::connect(&file).await.expect("connect");
        c.write_all(b"ping").await.expect("w");
        let mut back = [0u8; 4];
        c.read_exact(&mut back).await.expect("r");
        assert_eq!(&back, b"ping");
        drop(server.await.expect("join"));
        assert!(!file.exists(), "dropping the listener removes the file");

        // One that crashed leaves its file: that is nobody, and the next start replaces it.
        std::fs::write(&file, &first).expect("stale");
        let stale = super::connect(&file).await.err().expect("nobody listens");
        assert_eq!(stale.kind(), std::io::ErrorKind::NotFound);
        let again = super::LocalListener::bind(&file).expect("bind again");
        assert_ne!(first, std::fs::read_to_string(&file).expect("name"));
        drop(again);

        // The file never sends a client anywhere else.
        for other in [
            r"C:\Windows\win.ini",
            r"\\.\pipe\other",
            r"\\.\pipe\ndm-..\x",
        ] {
            std::fs::write(&file, other).expect("write");
            let e = super::connect(&file).await.err().expect("refused");
            assert_eq!(e.kind(), std::io::ErrorKind::NotFound, "{other}");
        }
    }
}
