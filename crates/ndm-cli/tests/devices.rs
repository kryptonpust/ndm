//! Two real `ndm` daemons with a home each, on loopback, driven by the command line (and by
//! `ndm mcp`): pair, download over there, copy the file here, take a device out.
#![allow(missing_docs, clippy::unwrap_used)]
#![cfg(unix)]

#[path = "../../ndm-engine/tests/common/mod.rs"]
mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use common::{Behavior, Fixture, pattern};
use serde_json::{Value, json};

struct Pc {
    home: tempfile::TempDir,
}

/// Exit code, stdout, stderr.
type Ran = (i32, String, String);

impl Pc {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().expect("tmp"),
        }
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn cmd(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_ndm"));
        c.env_remove("NDM_HOME").env("NO_PROXY", "*");
        c.env("RUST_LOG", "ndm_mesh=debug");
        c.args(["--mesh-net", "loopback", "--torrent-net", "off", "--home"]);
        c.arg(self.home.path()).args(args);
        c.current_dir(self.home.path());
        c
    }

    fn run(&self, args: &[&str]) -> Ran {
        let o = self.cmd(args).output().expect("run");
        (
            o.status.code().unwrap_or(-1),
            String::from_utf8(o.stdout).unwrap(),
            String::from_utf8(o.stderr).unwrap(),
        )
    }

    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "ndm {args:?}\n{out}\n{err}");
        out
    }

    fn fails(&self, args: &[&str], says: &str) {
        let (code, out, err) = self.run(args);
        assert!(
            code != 0 && err.contains(says),
            "{args:?}: {code}\n{out}{err}"
        );
    }

    fn start(&self, args: &[&str]) -> (Child, BufReader<std::process::ChildStdout>) {
        let mut child = self
            .cmd(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn");
        let out = BufReader::new(child.stdout.take().expect("stdout"));
        (child, out)
    }
}

impl Drop for Pc {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for f in std::fs::read_dir(self.dir("logs"))
                .into_iter()
                .flatten()
                .flatten()
            {
                eprintln!("{}", std::fs::read_to_string(f.path()).unwrap_or_default());
            }
        }
        let _ = self.cmd(&["daemon", "stop"]).output();
    }
}

/// Read lines until one contains `what`.
fn line_with(from: &mut impl BufRead, what: &str) -> String {
    let mut line = String::new();
    loop {
        line.clear();
        assert!(from.read_line(&mut line).expect("read") > 0, "no {what:?}");
        if line.contains(what) {
            return line.trim().to_owned();
        }
    }
}

fn digits(line: &str) -> String {
    let d: String = line.chars().filter(char::is_ascii_digit).collect();
    d[d.len() - 6..].to_owned()
}

/// What two people at two devices do.
fn pair(existing: &Pc, new: &Pc, name: &str) {
    let (mut a, mut a_out) = existing.start(&["devices", "pair", "--name", "server"]);
    let line = line_with(&mut a_out, "ndm-pair-1:");
    let code = line.split_whitespace().last().expect("code").to_owned();
    // Through the standard input, where no other user of the computer can see it.
    let (mut b, mut b_out) = new.start(&["devices", "join", "-", "--name", name]);
    writeln!(b.stdin.take().expect("stdin"), "{code}").expect("write");
    let there = digits(&line_with(&mut b_out, "Compare"));
    let here = digits(&line_with(&mut a_out, "wants to join"));
    assert_eq!(here, there, "both show the same");
    writeln!(a.stdin.take().expect("stdin"), "y").expect("write");
    assert!(line_with(&mut a_out, "paired with").contains(name));
    assert!(line_with(&mut b_out, "paired with").contains("server"));
    assert!(a.wait().expect("a").success() && b.wait().expect("b").success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_computer_downloads_and_the_other_gets_the_file() {
    let data = pattern(5_000_000, 90);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let (url, second) = (fx.url("/file?one"), fx.url("/file?two"));
    tokio::task::spawn_blocking(move || {
        let (server, laptop) = (Pc::new(), Pc::new());
        assert!(laptop.ok(&["devices"]).contains("no other device yet"));
        assert!(!laptop.dir("mesh-identity.json").exists());
        laptop.fails(&["get", &url, "--device", "server"], "no other device");
        pair(&server, &laptop, "laptop");
        #[allow(clippy::items_after_statements)]
        for pc in [&server, &laptop] {
            use std::os::unix::fs::PermissionsExt as _;
            let m = std::fs::metadata(pc.dir("mesh-identity.json")).unwrap();
            assert_eq!(m.permissions().mode() & 0o777, 0o600);
        }
        let l = laptop.ok(&["devices"]);
        assert!(
            l.contains("server") && l.contains("online") && l.contains("admin"),
            "{l}"
        );

        // The server decides where to.
        let inbox = server.dir("inbox");
        let folder = inbox.to_str().unwrap();
        server.ok(&[
            "devices",
            "settings",
            "--folder",
            folder,
            "--max-size",
            "6M",
        ]);
        laptop.fails(
            &["get", &url, "--device", "server", "-o", "/tmp"],
            "subfolder",
        );
        laptop.fails(
            &["get", &url, "--device", "server", "-o", "../up"],
            "subfolder",
        );
        laptop.fails(
            &["get", &url, "--device", "server", "--cookie", "a=b"],
            "logins",
        );
        let out = laptop.ok(&["get", &url, "--device", "SERVER", "-o", "films"]);
        let there = inbox.join("films");
        let saved = std::fs::read_dir(&there).unwrap().next().unwrap().unwrap();
        assert!(out.contains(saved.path().to_str().unwrap()), "{out}");
        assert!(std::fs::read(saved.path()).unwrap() == data);

        let list = laptop.ok(&["list", "--all-devices"]);
        let row = list.lines().find(|l| l.starts_with("server")).expect("row");
        let id = row.split_whitespace().nth(1).expect("id").to_owned();
        assert!(row.contains("done"), "{list}");
        assert_eq!(
            laptop.ok(&["list"]).trim(),
            "no jobs",
            "nothing here itself"
        );

        // Copy it here; a second time under another name.
        let here = laptop.dir("here");
        let to = here.to_str().unwrap();
        let out = laptop.ok(&["fetch", &id, "--from", "server", "-o", to]);
        assert!(out.contains("identical"), "{out}");
        let copy = PathBuf::from(out.lines().next().expect("path"));
        assert!(copy.starts_with(&here));
        assert!(std::fs::read(&copy).unwrap() == data, "identical bytes");
        laptop.ok(&["fetch", &id, "--from", "server", "-o", to]);
        assert_eq!(std::fs::read_dir(&here).unwrap().count(), 2);

        let log = server.ok(&["devices", "log"]);
        assert!(log.contains("submit") && log.contains("fetch"), "{log}");
        assert!(log.contains("laptop"), "{log}");

        // Both daemons restart: still paired.
        for pc in [&server, &laptop] {
            pc.ok(&["daemon", "stop"]);
        }
        server.ok(&["devices"]);
        laptop.ok(&["get", &second, "--device", "server"]);

        // A role that may not ask for anything, and then not even that.
        server.ok(&["devices", "role", "laptop", "receive-only"]);
        laptop.fails(&["get", &url, "--device", "server"], "receive-only");
        server.ok(&["devices", "rename", "laptop", "old laptop"]);
        server.ok(&["devices", "remove", "old laptop"]);
        assert!(server.ok(&["devices"]).contains("no other device yet"));
        laptop.fails(&["get", &url, "--device", "server"], "taken out");
        let l = laptop.ok(&["devices"]);
        assert!(l.contains("taken out"), "{l}");
        laptop.ok(&["devices", "leave"]);
        assert!(!laptop.dir("mesh-identity.json").exists());
    })
    .await
    .expect("join");
}

/// `ndm mcp` of a computer.
struct Agent {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl Agent {
    fn start(pc: &Pc) -> Self {
        let (child, out) = pc.start(&["mcp"]);
        let mut a = Self { child, out, id: 0 };
        a.rpc(
            "initialize",
            &json!({"protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "test", "version": "0"}}),
        );
        a.say(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        a
    }

    fn say(&mut self, v: &Value) {
        writeln!(self.child.stdin.as_mut().expect("open"), "{v}").expect("write");
    }

    fn rpc(&mut self, method: &str, params: &Value) -> Value {
        self.id += 1;
        self.say(&json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert!(self.out.read_line(&mut line).expect("read") > 0, "closed");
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
}

impl Drop for Agent {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_uses_another_device_only_if_allowed() {
    let data = pattern(300_000, 91);
    let fx = Fixture::start(vec![data.clone()], Behavior::default()).await;
    let (url, persons) = (fx.url("/file?agent"), fx.url("/file?person"));
    tokio::task::spawn_blocking(move || {
        let (server, laptop) = (Pc::new(), Pc::new());
        pair(&server, &laptop, "laptop");
        let inbox = server.dir("inbox");
        let folder = inbox.to_str().unwrap();
        server.ok(&["devices", "settings", "--folder", folder]);
        // A person's download over there: not the agent's business.
        laptop.ok(&["get", &persons, "--device", "server"]);

        let mut a = Agent::start(&laptop);
        let on_server = json!({"source": url, "directory": "", "device": "server"});
        assert_eq!(a.call("devices", &json!({})).unwrap()["devices"], json!([]));
        let no = a.call("download", &on_server).unwrap_err();
        assert!(no.contains("ndm agent set --device"), "{no}");
        assert_eq!(
            std::fs::read_dir(&inbox).unwrap().count(),
            1,
            "the person's"
        );

        // Nor may another device help with a download here.
        let dir = laptop.dir("mine");
        let helped = json!({"source": url, "directory": dir, "cooperative": true});
        let no = a.call("download", &helped).unwrap_err();
        assert!(no.contains("ndm agent set --device"), "{no}");

        // Allowed by name, kept by id: a new name does not take it away.
        // Without a word from the person it saves only into the download folder.
        let mine = dir.to_str().unwrap();
        let said = laptop.ok(&[
            "agent",
            "set",
            "--device",
            "server",
            "--site",
            "127.0.0.1",
            "--add-folder",
            mine,
        ]);
        assert!(said.contains("devices  server"), "{said}");
        let d = a.call("devices", &json!({})).unwrap();
        assert_eq!(d["devices"][0]["name"], "server", "{d}");
        assert_eq!(d["devices"][0]["online"], true, "{d}");
        assert_eq!(d["devices"].as_array().unwrap().len(), 1, "{d}");

        let bad = json!({"source": "http://localhost:1/x", "directory": "", "device": "server"});
        let no = a.call("download", &bad).unwrap_err();
        assert!(no.contains("--add-site localhost"), "sites count too: {no}");
        let bad = json!({"source": url, "directory": "/tmp", "device": "server"});
        assert!(a.call("download", &bad).unwrap_err().contains("subfolder"));

        let r = a.call("download", &helped).unwrap();
        let job = &r["jobs"][0];
        assert_eq!(job["state"], "done", "{r}");
        assert_eq!(job["note"], "Only this device: the file is small", "{r}");
        let bad = json!({"source": url, "directory": dir, "helpers": ["nobody"]});
        assert!(a.call("download", &bad).unwrap_err().contains("nobody"));

        let r = a.call("download", &on_server).unwrap();
        assert_eq!(
            (&r["done"], &r["jobs"][0]["device"]),
            (&json!(1), &json!("server")),
            "{r}"
        );
        let path = PathBuf::from(r["jobs"][0]["path"].as_str().expect("path"));
        assert!(path.starts_with(&inbox));
        assert!(std::fs::read(&path).unwrap() == data);
        let l = a.call("list", &json!({"device": "server"})).unwrap();
        assert_eq!(l["jobs"].as_array().unwrap().len(), 1, "its own only: {l}");
        assert_eq!(l["jobs"][0]["job_id"], r["jobs"][0]["job_id"]);
        let l = a.call("list", &json!({})).unwrap();
        assert_eq!(
            l["jobs"].as_array().unwrap().len(),
            1,
            "the one on this computer"
        );
        // The person's job, whose id it learnt somehow.
        let all = laptop.ok(&["list", "--all-devices"]);
        let id = r["jobs"][0]["job_id"].as_str().unwrap();
        let other = all
            .lines()
            .filter(|l| l.starts_with("server"))
            .filter_map(|l| l.split_whitespace().nth(1))
            .find(|p| !id.starts_with(p))
            .expect("the person's");
        let ask = json!({"job_ids": [other], "device": "server"});
        assert!(a.call("cancel", &ask).is_err());

        laptop.ok(&["agent", "set", "--no-device"]);
        assert!(a.call("download", &on_server).is_err());
        assert!(
            a.call("status", &json!({"job_ids": [id], "device": "server"}))
                .is_err()
        );
    })
    .await
    .expect("join");
}
