//! What this device makes of a download another device wants it to do. The other device can
//! say what to download and name a subfolder; everything else is decided here.

use std::net::IpAddr;
use std::path::Path;

use ndm_engine::filename::{real_path, sanitise};
use ndm_proto::DeviceSettings;
use ndm_types::{Cookies, Destination, JobRequest, Source, is_secret_header};
use url::{Host, Url};

use crate::wire::{Refusal, RefusalCode, RemoteJob};

/// Most parallel connections a download from another device gets.
const MAX_CONNECTIONS: u32 = 16;
const MAX_RETRIES: u32 = 50;
const MAX_DEPTH: usize = 16;
/// What `/etc/hosts` calls this computer, besides `localhost`.
const OWN_NAMES: [&str; 7] = [
    "localhost",
    "localhost.localdomain",
    "localhost4",
    "localhost4.localdomain4",
    "localhost6",
    "localhost6.localdomain6",
    "ip6-localhost",
];

/// Whether an address, as it is written, means this computer itself. Another device cannot
/// have meant that. A name that only resolves to it is not found here.
pub fn is_own(url: &Url) -> bool {
    let own = |ip: IpAddr| {
        let ip = ip.to_canonical();
        ip.is_loopback() || ip.is_unspecified()
    };
    match url.host() {
        Some(Host::Ipv4(a)) => own(a.into()),
        Some(Host::Ipv6(a)) => own(a.into()),
        Some(Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            OWN_NAMES.contains(&d.as_str()) || d == "ip6-loopback" || d.ends_with(".localhost")
        }
        None => true,
    }
}

fn urls<'a>(source: &'a Source, mirrors: &'a [Url]) -> impl Iterator<Item = &'a Url> {
    let url = match source {
        Source::Http { url } | Source::Hls { url, .. } => Some(url),
        Source::Torrent { .. } => None,
    };
    url.into_iter().chain(mirrors)
}

/// Whether an address carries `user:password@`.
pub(crate) fn has_login(source: &Source, mirrors: &[Url]) -> bool {
    urls(source, mirrors).any(|u| !u.username().is_empty() || u.password().is_some())
}

/// The download to start, below `folder`.
pub(crate) fn job_request(
    job: RemoteJob,
    settings: &DeviceSettings,
    folder: &Path,
    allow_own: bool,
) -> Result<JobRequest, Refusal> {
    let no = |code, m: &str| Err(Refusal::new(code, m));
    if !settings.accept_jobs {
        return no(
            RefusalCode::Forbidden,
            "this device does not take downloads from others",
        );
    }
    if job.headers.iter().any(|(k, _)| is_secret_header(k)) || has_login(&job.source, &job.mirrors)
    {
        return no(
            RefusalCode::BadRequest,
            "logins and unfamiliar headers are not taken from others",
        );
    }
    if urls(&job.source, &job.mirrors).any(|u| !matches!(u.scheme(), "http" | "https")) {
        return no(RefusalCode::BadRequest, "only http and https addresses");
    }
    if !allow_own && urls(&job.source, &job.mirrors).any(is_own) {
        return no(
            RefusalCode::Forbidden,
            "an address of that computer itself is not fetched for another device",
        );
    }
    let mut path = folder.to_path_buf();
    let parts = job.subfolder.as_deref().unwrap_or_default();
    let parts: Vec<_> = parts.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() > MAX_DEPTH || parts.iter().any(|p| sanitise(p).as_deref() != Some(*p)) {
        return no(
            RefusalCode::BadRequest,
            "the subfolder must be made of plain names, like `models/small`",
        );
    }
    path.extend(parts);
    // A link inside the folder may lead out of it.
    let inside = match (real_path(&path), real_path(folder)) {
        (Some(p), Some(root)) => p.starts_with(root),
        _ => false,
    };
    if !inside {
        return no(
            RefusalCode::Forbidden,
            "that subfolder is outside this device's download folder",
        );
    }
    let mut policy = job.policy;
    policy.connections = policy.connections.clamp(1, MAX_CONNECTIONS);
    // Which devices help is decided where the person who is asked for help is.
    policy.together = None;
    policy.max_retries = policy.max_retries.min(MAX_RETRIES);
    policy.max_file_bytes = match (policy.max_file_bytes, settings.max_file_bytes) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    Ok(JobRequest {
        source: job.source,
        mirrors: job.mirrors,
        dest: Destination::Dir { path },
        expect: job.expect,
        headers: job.headers,
        cookies: Cookies::default(),
        policy,
        client_key: job.client_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(sub: Option<&str>) -> RemoteJob {
        let mut r = JobRequest::http_to_dir("https://example.org/f", "").expect("req");
        r.policy.connections = 500;
        let mut j = RemoteJob::from_request(&r, false).expect("job");
        j.subfolder = sub.map(Into::into);
        j
    }

    #[test]
    fn stays_in_the_folder_and_within_the_size() {
        let tmp = tempfile::tempdir().expect("tmp");
        let root = tmp.path().join("in");
        std::fs::create_dir_all(&root).expect("dir");
        let mut s = DeviceSettings {
            max_file_bytes: Some(1000),
            ..DeviceSettings::default()
        };
        let r = job_request(job(Some("a/b")), &s, &root, false).expect("fine");
        assert_eq!(
            r.dest,
            Destination::Dir {
                path: root.join("a/b")
            }
        );
        assert_eq!(
            (r.policy.connections, r.policy.max_file_bytes),
            (16, Some(1000))
        );
        let mut more = job(None);
        more.policy.max_file_bytes = Some(u64::MAX);
        let r = job_request(more, &s, &root, false).expect("fine");
        assert_eq!(r.policy.max_file_bytes, Some(1000));

        for bad in ["..", "a/../../x", "a\\..\\x", ".hidden", "C:", "a/con"] {
            assert!(
                job_request(job(Some(bad)), &s, &root, false).is_err(),
                "{bad}"
            );
        }
        // Leading slashes do not make it absolute.
        let r = job_request(job(Some("/etc")), &s, &root, false).expect("fine");
        assert_eq!(
            r.dest,
            Destination::Dir {
                path: root.join("etc")
            }
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(tmp.path(), root.join("out")).expect("link");
            assert!(job_request(job(Some("out")), &s, &root, false).is_err());
            assert!(job_request(job(Some("out/deeper")), &s, &root, false).is_err());
        }
        s.accept_jobs = false;
        assert!(job_request(job(None), &s, &root, false).is_err());
    }

    #[test]
    fn no_logins_and_no_other_schemes() {
        let tmp = tempfile::tempdir().expect("tmp");
        let s = DeviceSettings::default();
        let mut j = job(None);
        j.headers.push(("cookie".into(), "a=1".into()));
        assert!(job_request(j, &s, tmp.path(), false).is_err());
        let mut j = job(None);
        j.source = Source::Http {
            url: "file:///etc/passwd".parse().expect("url"),
        };
        assert!(job_request(j, &s, tmp.path(), false).is_err());
        let mut j = job(None);
        j.mirrors = vec!["ftp://example.org/f".parse().expect("url")];
        assert!(job_request(j, &s, tmp.path(), false).is_err());

        let mut r = JobRequest::http_to_dir("https://example.org/f", "").expect("req");
        r.cookies.push("sid=1");
        assert!(RemoteJob::from_request(&r, false).is_err(), "not even sent");

        // A video in pieces goes like a web file, without logins.
        let mut j = job(None);
        j.source = Source::hls("https://example.org/v.m3u8", Some(720)).expect("source");
        assert!(job_request(j.clone(), &s, tmp.path(), false).is_ok());
        j.headers.push(("cookie".into(), "a=1".into()));
        assert!(job_request(j, &s, tmp.path(), false).is_err());
    }

    #[test]
    fn nothing_of_this_computer_itself() {
        let tmp = tempfile::tempdir().expect("tmp");
        let s = DeviceSettings::default();
        for own in [
            "http://127.0.0.1:8080/f",
            "http://0.0.0.0/f",
            "http://[::1]/f",
            "http://[::ffff:127.0.0.1]/f",
            "http://LocalHost./f",
            "http://ip6-localhost/f",
        ] {
            let url: Url = own.parse().expect("url");
            let mut j = job(None);
            j.source = Source::Http { url: url.clone() };
            assert!(job_request(j, &s, tmp.path(), false).is_err(), "{own}");
            let mut j = job(None);
            j.mirrors = vec![url];
            assert!(
                job_request(j.clone(), &s, tmp.path(), false).is_err(),
                "{own}"
            );
            assert!(job_request(j, &s, tmp.path(), true).is_ok(), "tests only");
        }
    }

    #[test]
    fn no_password_in_an_address() {
        let tmp = tempfile::tempdir().expect("tmp");
        let s = DeviceSettings::default();
        for with in [
            "https://me:secret@example.org/f",
            "https://me@example.org/f",
        ] {
            let mut r = JobRequest::http_to_dir("https://example.org/f", "").expect("req");
            r.mirrors = vec![with.parse().expect("url")];
            let e = RemoteJob::from_request(&r, false).expect_err("not sent");
            assert!(e.to_string().contains("password"), "{e}");
            assert!(!e.to_string().contains("secret@"), "{e}");
            let r = JobRequest::http_to_dir(with, "").expect("req");
            assert!(RemoteJob::from_request(&r, false).is_err(), "{with}");
            let mut j = job(None);
            j.source = r.source;
            assert!(
                job_request(j, &s, tmp.path(), false).is_err(),
                "not taken either"
            );
        }
    }
}
