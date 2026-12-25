//! `ndm mcp` as an agent uses it: JSON-RPC over the real binary's stdin/stdout, a real
//! daemon behind it, and a made-up Hugging Face.
#![allow(missing_docs, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use axum::Router;
use axum::extract::Path as UrlPath;
use axum::response::Redirect;
use axum::routing::get;
use common::{Behavior, Fixture, pattern, sha256_hex};
use serde_json::{Value, json};

struct Agent {
    home: tempfile::TempDir,
    child: Child,
    to: Option<ChildStdin>,
    from: BufReader<ChildStdout>,
    id: u64,
}

fn ndm(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
    c.env_remove("NDM_HOME").env_remove("HF_TOKEN");
    c.env("NO_PROXY", "*").arg("--home").arg(home);
    c.args(["--torrent-net", "off"]);
    c
}

impl Agent {
    /// An agent that may save anywhere under its test folder.
    fn start(hf: &str) -> Self {
        let home = tempfile::tempdir().expect("tmp");
        let o = ndm(home.path())
            .args(["agent", "set", "--folder"])
            .arg(home.path())
            .output()
            .expect("run");
        assert!(o.status.success(), "{o:?}");
        Self::serve(home, hf, &[])
    }

    fn start_as(hf: &str, args: &[&str]) -> Self {
        Self::serve(tempfile::tempdir().expect("tmp"), hf, args)
    }

    fn serve(home: tempfile::TempDir, hf: &str, args: &[&str]) -> Self {
        let mut command = ndm(home.path());
        command.arg("mcp").args(args).env("HF_ENDPOINT", hf);
        Self::over(home, command)
    }

    fn over(home: tempfile::TempDir, mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn");
        let (to, from) = (child.stdin.take(), child.stdout.take().expect("stdout"));
        let mut a = Self {
            home,
            child,
            to,
            from: BufReader::new(from),
            id: 0,
        };
        let hello = a.rpc(
            "initialize",
            &json!({"protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert_eq!(hello["result"]["serverInfo"]["name"], "ndm", "{hello}");
        a.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        a
    }

    fn send(&mut self, v: &Value) {
        writeln!(self.to.as_mut().expect("open"), "{v}").expect("write");
    }

    fn rpc(&mut self, method: &str, params: &Value) -> Value {
        self.id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert!(self.from.read_line(&mut line).expect("read") > 0, "closed");
            // Anything but JSON on stdout would break every client.
            let v: Value = serde_json::from_str(&line).expect("JSON");
            if v["id"] == self.id {
                return v;
            }
        }
    }

    fn call(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        let r = self.rpc("tools/call", &json!({"name": tool, "arguments": args}));
        let r = &r["result"];
        if r["isError"] == true {
            return Err(r["content"][0]["text"].as_str().expect("text").to_owned());
        }
        Ok(r["structuredContent"].clone())
    }

    fn dir(&self, name: &str) -> String {
        self.home.path().join(name).display().to_string()
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        drop(self.to.take());
        let _ = self.child.wait();
        let _ = ndm(self.home.path()).args(["daemon", "stop"]).output();
    }
}

async fn hugging_face(data: &[u8], behavior: Behavior) -> std::sync::Arc<Fixture> {
    let sha = sha256_hex(data);
    let size = data.len();
    let listing = json!([
        {"type": "file", "path": "w/model.bin", "size": size, "lfs": {"oid": sha, "size": size}},
        {"type": "file", "path": "readme.md", "size": size},
    ]);
    let commit = json!({"sha": "a".repeat(40), "gated": false});
    let extra = Router::new()
        .route(
            "/api/models/o/n/revision/main",
            get(move || async move { axum::Json(commit) }),
        )
        .route(
            &format!("/api/models/o/n/tree/{}", "a".repeat(40)),
            get(move || async move { axum::Json(listing) }),
        )
        .route(
            "/o/n/resolve/{commit}/{*path}",
            get(|UrlPath((_, p)): UrlPath<(String, String)>| async move {
                Redirect::temporary(&format!("/file?{}", p.replace('/', "-")))
            }),
        );
    Fixture::start_with_routes(vec![data.to_vec()], behavior, extra).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_fetches_a_model_twice() {
    let data = pattern(400_000, 1);
    let hf = hugging_face(&data, Behavior::default()).await;
    let base = hf.url("");
    tokio::task::spawn_blocking(move || {
        let mut a = Agent::start(&base);
        let tools = a.rpc("tools/list", &json!({}));
        assert_eq!(
            tools["result"]["tools"].as_array().expect("tools").len(),
            11
        );

        let files = a
            .call("list_files", &json!({"source": "hf://o/n"}))
            .unwrap();
        assert_eq!(files["total_files"], 2);

        let get =
            |dir: String| json!({"source": "hf://o/n", "directory": dir, "include": ["*.bin"]});
        let args = get(a.dir("p1"));
        let one = a.call("download", &args).unwrap();
        assert_eq!(
            (&one["all_finished"], &one["done"]),
            (&json!(true), &json!(1)),
            "{one}"
        );
        let job = &one["jobs"][0];
        assert_eq!(job["verified"], true);
        assert!(
            job["path"].as_str().expect("path").contains("/p1/w/"),
            "{job}"
        );
        assert!(std::fs::read(job["path"].as_str().unwrap()).unwrap() == data);

        // The same request is the same job; another folder costs no transfer.
        assert_eq!(
            a.call("download", &args).unwrap()["jobs"][0]["job_id"],
            job["job_id"]
        );
        let served = hf.bytes_served();
        let two = a.call("download", &get(a.dir("second-project"))).unwrap();
        assert_eq!(two["jobs"][0]["from_cache"], true, "{two}");
        assert_eq!(hf.bytes_served(), served);

        let ok = json!({"path": job["path"], "expected": job["sha256"]});
        assert_eq!(a.call("verify", &ok).unwrap()["matches"], true);
        let wrong = json!({"path": job["path"], "expected": "0".repeat(64)});
        assert_eq!(a.call("verify", &wrong).unwrap()["matches"], false);
        assert_eq!(
            a.call("list", &json!({"search": "second-project"}))
                .unwrap()["done"],
            1
        );
    })
    .await
    .expect("join");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_pausing_cancelling_and_mistakes() {
    let data = pattern(400_000, 2);
    let slow = Behavior {
        chunk_delay: std::time::Duration::from_millis(400),
        ..Behavior::default()
    };
    let hf = hugging_face(&data, slow).await;
    let url = hf.url("/file?slow");
    let base = hf.url("");
    tokio::task::spawn_blocking(move || {
        let mut a = Agent::start(&base);
        let args = json!({"source": url, "directory": a.dir("x"), "wait_seconds": 0});
        let j = a.call("download", &args).unwrap();
        assert_eq!(j["all_finished"], false, "{j}");
        let ids = json!({"job_ids": [j["jobs"][0]["job_id"]]});
        let w = json!({"job_ids": ids["job_ids"], "timeout_seconds": 1});
        assert_eq!(a.call("wait", &w).unwrap()["jobs"][0]["state"], "active");
        a.call("pause", &ids).unwrap();
        assert_eq!(a.call("wait", &ids).unwrap()["jobs"][0]["state"], "paused");
        // Asking for a paused download again carries on with it.
        hf.set(|b| b.chunk_delay = std::time::Duration::ZERO);
        let again = json!({"source": hf.url("/file?slow"), "directory": a.dir("x")});
        let done = a.call("download", &again).unwrap();
        assert_eq!(done["jobs"][0]["state"], "done", "{done}");
        assert_eq!(done["jobs"][0]["job_id"], j["jobs"][0]["job_id"]);

        let mut fails = |tool: &str, args: Value, says: &str| {
            let e = a.call(tool, &args).expect_err(says);
            assert!(e.contains(says), "{e}");
        };
        fails(
            "download",
            json!({"source": "hf://o/n", "directory": "rel"}),
            "absolute",
        );
        fails(
            "download",
            json!({"source": "ftp://x/y", "directory": "/tmp"}),
            "ftp",
        );
        fails(
            "download",
            json!({"source": "hf://o/n", "directory": "/tmp", "include": ["*.zip"]}),
            "no file matches",
        );
        fails(
            "download",
            json!({"source": "hf://o/n", "directory": "/tmp", "sha256": "0".repeat(64)}),
            "one file",
        );
        fails("wait", json!({"job_ids": []}), "at least one");
        fails("list", json!({"state": "runing"}), "unknown state");
    })
    .await
    .expect("join");
}

/// Limits set with `ndm agent set` hold for a running server, at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_apply_to_a_running_agent() {
    let data = pattern(400_000, 3);
    let hf = hugging_face(&data, Behavior::default()).await;
    let base = hf.url("");
    tokio::task::spawn_blocking(move || {
        let mut a = Agent::start(&base);
        let cli = |a: &Agent, args: &[&str]| {
            let o = ndm(a.home.path()).args(args).output().expect("run");
            let text = String::from_utf8_lossy(&o.stdout).into_owned();
            assert!(o.status.success(), "{o:?}");
            text
        };
        let get =
            |dir: String| json!({"source": "hf://o/n", "directory": dir, "include": ["*.bin"]});
        let args = get(a.dir("free"));
        assert_eq!(a.call("download", &args).unwrap()["done"], 1);
        // A person's download in the same daemon is not the agent's business.
        let theirs = a.dir("theirs");
        cli(&a, &["get", &hf.url("/file?private"), "-o", &theirs]);
        assert_eq!(a.call("list", &json!({})).unwrap()["done"], 1);

        let ok = a.dir("models");
        std::fs::create_dir_all(&ok).unwrap();
        let shown = cli(&a, &["agent", "set", "--folder", &ok, "--max-size", "300K"]);
        assert!(shown.contains(&ok), "{shown}");
        let limits = a.call("limits", &json!({})).unwrap();
        assert_eq!(limits["folders"], json!([ok]), "{limits}");

        let outside = get(a.dir("elsewhere"));
        let e = a.call("download", &outside).unwrap_err();
        assert!(e.contains("may not save") && e.contains(&ok), "{e}");
        // The command it names adds the folder and keeps the other.
        let extra = a.dir("elsewhere");
        assert!(
            e.contains(&format!("`ndm agent set --add-folder {extra}`")),
            "{e}"
        );
        let shown = cli(&a, &["agent", "set", "--add-folder", &extra]);
        assert!(shown.contains(&ok) && shown.contains(&extra), "{shown}");
        cli(&a, &["agent", "set", "--folder", &ok]);
        let any = ndm(a.home.path())
            .args(["agent", "set", "--add-site", "x.org"])
            .output()
            .unwrap();
        assert!(
            !any.status.success(),
            "adding to any site must not limit it"
        );
        let inside = get(ok.clone());
        let big = a.call("download", &inside).unwrap();
        assert_eq!(big["failed"], 1, "{big}");
        let e = big["jobs"][0]["error"].as_str().unwrap().to_owned();
        assert!(e.contains("300000"), "{e}");
        let secret = a.home.path().join("bootstrap-token");
        assert!(secret.exists());
        let e = a.call("verify", &json!({"path": secret})).unwrap_err();
        assert!(e.contains("may use"), "{e}");

        cli(&a, &["agent", "set", "--any-size", "--site", "example.org"]);
        let e = a.call("download", &inside).unwrap_err();
        assert!(e.contains("example.org"), "{e}");
        cli(&a, &["agent", "set", "--any-site"]);
        assert_eq!(a.call("download", &inside).unwrap()["done"], 1);

        // A server for an agent nobody made does not fall back to a free one.
        let o = ndm(a.home.path())
            .args(["agent", "remove", "default"])
            .output()
            .unwrap();
        assert!(o.status.success());
        let e = a.call("list", &json!({})).unwrap_err();
        assert!(e.contains("revoked"), "{e}");
    })
    .await
    .expect("join");
}

/// What `ndm mcp` makes by itself may save into the download folder only, and stays
/// removed once removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_default_agent_is_limited_to_the_download_folder() {
    let data = pattern(1000, 5);
    let fx = Fixture::start(vec![data], Behavior::default()).await;
    let url = fx.url("/file");
    tokio::task::spawn_blocking(move || {
        let home = tempfile::tempdir().expect("tmp");
        let (root, user) = (home.path().to_owned(), home.path().join("user"));
        std::fs::create_dir_all(&user).unwrap();
        // The download folder is the system's: the one under this made-up home.
        let as_user = |args: &[&str]| {
            let mut c = ndm(&root);
            c.args(args)
                .env("HOME", &user)
                .env_remove("XDG_CONFIG_HOME");
            c
        };
        let cli = |args: &[&str]| {
            let o = as_user(args).output().expect("run");
            assert!(o.status.success(), "{o:?}");
            String::from_utf8_lossy(&o.stdout).into_owned()
        };
        let downloads = user.join("Downloads").display().to_string();
        let mut a = Agent::over(home, as_user(&["mcp"]));
        let get = |dir: &Path| json!({"source": url, "directory": dir});
        let e = a
            .call("download", &get(&user.join(".config/autostart")))
            .unwrap_err();
        assert!(
            e.contains("may not save") && e.contains("--add-folder"),
            "{e}"
        );
        let limits = a.call("limits", &json!({})).unwrap();
        assert_eq!(limits["folders"], json!([downloads]), "{limits}");
        let shown = cli(&["agent", "set", "--site", "127.0.0.1"]);
        assert!(shown.contains(&downloads), "{shown}");

        cli(&["agent", "remove", "default"]);
        let mut again = Agent::over(tempfile::tempdir().expect("tmp"), as_user(&["mcp"]));
        let e = again.call("list", &json!({})).unwrap_err();
        assert!(e.contains("removed"), "{e}");
        cli(&["agent", "set"]);
        again.call("list", &json!({})).unwrap();
        drop(again);
        drop(a);
    })
    .await
    .expect("join");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unknown_agent_is_refused() {
    let hf = hugging_face(&pattern(1000, 4), Behavior::default()).await;
    let base = hf.url("");
    tokio::task::spawn_blocking(move || {
        let mut a = Agent::start_as(&base, &["--agent", "nobody"]);
        let e = a.call("list", &json!({})).unwrap_err();
        assert!(e.contains("ndm agent set nobody"), "{e}");
    })
    .await
    .expect("join");
}

/// A piece of a transport stream: packets of 188 bytes, each starting with its mark.
fn piece(seed: u64) -> Vec<u8> {
    let mut data = pattern(188 * 10, seed);
    data.iter_mut().step_by(188).for_each(|b| *b = 0x47);
    data
}

/// A video in two qualities, on this machine.
async fn video_site() -> std::sync::Arc<Fixture> {
    let master = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080\nbig.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360\nsmall.m3u8\n";
    let media = |piece: &str| {
        format!("#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\n{piece}\n#EXT-X-ENDLIST\n")
    };
    let (big, small) = (media("big.ts"), media("small.ts"));
    let site = Router::new()
        .route("/v/film.m3u8", get(move || async move { master }))
        .route("/v/big.m3u8", get(move || async move { big }))
        .route("/v/small.m3u8", get(move || async move { small }))
        .route("/v/big.ts", get(|| async { piece(1) }))
        .route("/v/small.ts", get(|| async { piece(2) }));
    Fixture::start_with_routes(vec![vec![0]], Behavior::default(), site).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_and_the_command_line_save_a_video_in_pieces() {
    let fx = video_site().await;
    let (url, other) = (fx.url("/v/film.m3u8"), fx.url("/file"));
    tokio::task::spawn_blocking(move || {
        let mut a = Agent::start(&other);
        let args = json!({"source": url, "directory": a.dir("a")});
        let got = a.call("download", &args).unwrap();
        assert_eq!(got["done"], 1, "{got}");
        let path = got["jobs"][0]["path"].as_str().unwrap();
        assert!(path.ends_with("film.ts"), "{path}");
        assert_eq!(std::fs::read(path).unwrap(), piece(1));
        let args = json!({"source": url, "directory": a.dir("b"), "height": 360});
        let got = a.call("download", &args).unwrap();
        let path = got["jobs"][0]["path"].as_str().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), piece(2));
        let args = json!({"source": other, "directory": a.dir("c"), "height": 360});
        let e = a.call("download", &args).unwrap_err();
        assert!(e.contains("pieces"), "{e}");

        let cli = |args: &[&str]| {
            let o = ndm(a.home.path()).args(args).output().expect("run");
            let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            (o.status.success(), text(&o.stdout), text(&o.stderr))
        };
        let (ok, out, err) = cli(&["get", &url, "--dry-run"]);
        assert!(ok, "{err}");
        assert!(
            out.starts_with("film  0:06\n1080p     up to 2.9 MiB\n"),
            "{out}"
        );
        assert!(out.contains("\n360p      up to "), "{out}");
        let dir = a.dir("d");
        let (ok, _, err) = cli(&["get", &url, "--height", "360", "-o", &dir]);
        assert!(ok, "{err}");
        let saved = Path::new(&dir).join("film.ts");
        assert_eq!(std::fs::read(saved).unwrap(), piece(2));
        let (ok, _, err) = cli(&["get", &other, "--height", "360"]);
        assert!(!ok && err.contains("--height is for videos"), "{err}");
        let (ok, _, err) = cli(&["get", "https://youtube.com/a.m3u8", "--dry-run"]);
        assert!(!ok && err.contains("does not allow"), "{err}");
    })
    .await
    .expect("join");
}
