//! One desktop app per person. The first instance holds a lock file and
//! listens on a per-user local endpoint (a Unix socket in the daemon's private
//! `0700` run directory with mode `0600`, or a named pipe on Windows: no
//! network at all). A second launch connects, sends what it was asked to open
//! (`show`, or `open <argument>` lines) and exits; the first instance shows its
//! window and opens the add dialog.
//!
//! What arrives is *data from another process*: it is capped in size and time
//! and every `open` argument goes through the same strict parser as the command
//! line (`ndm_link::parse_arg`). Nothing received can be a flag or a command.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use ndm_client::Paths;
use ndm_link::{Launch, Target, parse_arg};
use ndm_proto::transport::{self, LocalListener};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::UnboundedSender;

/// What a later launch asked the running app to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Forward {
    /// Just bring the window up.
    Show,
    /// Bring the window up and open the add dialog for these.
    Open(Vec<Target>),
}

/// Result of [`acquire`].
pub enum Instance {
    /// We are the first. Keep this value alive for the life of the app.
    First(Guard),
    /// Another instance was told what to do; exit.
    Second,
}

/// Holds the lock (released when dropped or when the process dies).
pub struct Guard {
    _lock: Option<std::fs::File>,
    endpoint: Option<PathBuf>,
}

/// At most this many bytes are read from one connection.
const MAX_MESSAGE: u64 = 64 * 1024;
/// At most this many `open` lines per connection.
const MAX_LINES: usize = 16;
/// A client that does not finish within this long is dropped.
const IO_TIMEOUT: Duration = Duration::from_secs(2);

fn lock_path() -> Option<PathBuf> {
    if let Some(h) = std::env::var_os("NDM_HOME") {
        return Some(PathBuf::from(h).join("ndm-desktop.lock"));
    }
    let dirs = directories::ProjectDirs::from("dev", "ndm", "ndm")?;
    Some(dirs.data_dir().join("ndm-desktop.lock"))
}

/// Become the first instance, or hand `launch` to the first one.
pub fn acquire(launch: &Launch) -> Instance {
    let endpoint = Paths::resolve(None).map(|p| p.app_endpoint());
    let Some(path) = lock_path() else {
        return first_without_lock(endpoint);
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
    else {
        return first_without_lock(endpoint);
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.set_len(0);
            let _ = write!(file, "{}", std::process::id());
            let _ = file.flush();
            Instance::First(Guard {
                _lock: Some(file),
                endpoint,
            })
        }
        Err(_) => {
            if let Some(ep) = &endpoint {
                // The first instance may still be starting up (it holds the lock before it listens).
                for _ in 0..8 {
                    if forward(ep, launch) {
                        return Instance::Second;
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
            // A lock we cannot talk to: do not block the person from starting the app.
            first_without_lock(endpoint)
        }
    }
}

fn first_without_lock(endpoint: Option<PathBuf>) -> Instance {
    Instance::First(Guard {
        _lock: None,
        endpoint,
    })
}

/// The bytes a second launch sends.
fn message(launch: &Launch) -> String {
    let mut out = String::new();
    for t in launch.targets.iter().take(MAX_LINES) {
        match t {
            Target::Show => out.push_str("show\n"),
            other => {
                out.push_str("open ");
                out.push_str(&other.to_arg());
                out.push('\n');
            }
        }
    }
    if out.is_empty() {
        out.push_str("show\n");
    }
    out
}

fn forward(endpoint: &std::path::Path, launch: &Launch) -> bool {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    let msg = message(launch);
    rt.block_on(async {
        let send = async {
            let mut s = transport::connect(endpoint).await?;
            s.write_all(msg.as_bytes()).await?;
            s.flush().await?;
            s.shutdown().await
        };
        matches!(tokio::time::timeout(IO_TIMEOUT, send).await, Ok(Ok(())))
    })
}

/// Turn what a client sent into what to do. Lines that do not parse are dropped.
fn parse_message(text: &str) -> Option<Forward> {
    let mut targets = Vec::new();
    let mut show = false;
    for line in text.lines().take(MAX_LINES) {
        if line == "show" {
            show = true;
        } else if let Some(arg) = line.strip_prefix("open ")
            // No working directory: a relative `.torrent` path means nothing here.
            && let Ok(t) = parse_arg(arg, None)
        {
            if t == Target::Show {
                show = true;
            } else {
                targets.push(t);
            }
        }
    }
    if !targets.is_empty() {
        Some(Forward::Open(targets))
    } else {
        show.then_some(Forward::Show)
    }
}

impl Guard {
    /// Forward what later launches ask for to the app.
    pub fn serve(self, tx: UnboundedSender<Forward>) {
        let Some(endpoint) = self.endpoint.clone() else {
            return;
        };
        std::thread::Builder::new()
            .name("ndm-single".into())
            .spawn(move || {
                let _keep = &self._lock;
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                rt.block_on(async move {
                    let mut listener = match LocalListener::bind(&endpoint) {
                        Ok(l) => l,
                        Err(e) => {
                            tracing::warn!("second launches cannot reach this app: {e}");
                            return;
                        }
                    };
                    while let Ok(conn) = listener.accept().await {
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            let read = async {
                                let mut text = String::new();
                                let mut r = BufReader::new(conn.take(MAX_MESSAGE));
                                while r.read_line(&mut text).await? > 0 {
                                    if text.lines().count() > MAX_LINES {
                                        break;
                                    }
                                }
                                std::io::Result::Ok(text)
                            };
                            if let Ok(Ok(text)) = tokio::time::timeout(IO_TIMEOUT, read).await
                                && let Some(f) = parse_message(&text)
                            {
                                let _ = tx.send(f);
                            }
                        });
                    }
                });
            })
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAGNET: &str = "magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a";

    #[test]
    fn messages_round_trip_through_the_strict_parser() {
        let l = Launch {
            targets: vec![
                Target::Url(MAGNET.into()),
                Target::TorrentFile(
                    if cfg!(windows) {
                        "C:/a.torrent"
                    } else {
                        "/tmp/a.torrent"
                    }
                    .into(),
                ),
            ],
            refused: 0,
        };
        assert_eq!(
            parse_message(&message(&l)),
            Some(Forward::Open(l.targets.clone()))
        );
        assert_eq!(
            parse_message(&message(&Launch::default())),
            Some(Forward::Show)
        );
    }

    #[test]
    fn a_hostile_client_gets_nothing_through() {
        for text in [
            "open --trash 3\n",
            "open ndm:delete?id=1\n",
            "open relative.torrent\n",
            "open /etc/passwd\n",
            "open javascript:alert(1)\n",
            "run rm -rf /\n",
            "\0\0\0\n",
            "",
        ] {
            assert_eq!(parse_message(text), None, "{text:?}");
        }
        // Valid and invalid lines mixed: only the valid one is used.
        assert_eq!(
            parse_message(&format!("open --x\nopen {MAGNET}\nopen /etc/passwd\n")),
            Some(Forward::Open(vec![Target::Url(MAGNET.into())]))
        );
    }

    #[cfg(unix)]
    #[test]
    fn socket_is_private_and_delivers() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ep = dir.path().join("run").join("ndm-desktop.sock");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let g = Guard {
            _lock: None,
            endpoint: Some(ep.clone()),
        };
        g.serve(tx);
        for _ in 0..100 {
            if ep.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&ep), 0o600);
        assert_eq!(mode(ep.parent().unwrap()), 0o700);
        let launch = Launch {
            targets: vec![Target::Url(MAGNET.into())],
            refused: 0,
        };
        assert!(forward(&ep, &launch));
        let got = rx.blocking_recv().unwrap();
        assert_eq!(got, Forward::Open(vec![Target::Url(MAGNET.into())]));
    }
}
