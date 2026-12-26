//! Google Chrome on Linux takes an extension from a folder of the system, without the store and
//! without a question (<https://developer.chrome.com/docs/extensions/how-to/distribute/install-extensions>).
//! Only root may write there, so the system asks for the password, once.
//!
//! What runs as root is a short fixed script, never NDM itself. The packed extension goes into
//! that folder too: a file elsewhere could be changed by one person for all who use Chrome here.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use super::crx::Key;
use super::extension;

/// Where Chrome's own package lives, and where it looks for extensions.
const CHROME: &str = "/opt/google/chrome";
const PKEXEC: &str = "/usr/bin/pkexec";

/// Arguments: folder, id, content id, version, size. The packed extension comes in on standard
/// input. Files of an extension NDM put there before go first.
const ADD: &str = r#"set -eu
umask 022
[ -d "${1%/*}" ]
mkdir -p "$1"
t=$(mktemp "$1/.ndm.XXXXXX")
trap 'rm -f "$t"' EXIT
cat > "$t"
[ "$(wc -c < "$t")" -eq "$5" ]
chmod 644 "$t"
for f in "$1"/ndm-*.crx; do
  [ -f "$f" ] || continue
  n=${f##*/ndm-}
  rm -f "$1/${n%%-*}.json" "$f"
done
mv "$t" "$1/ndm-$2-$3.crx"
printf '{"external_crx":"%s","external_version":"%s"}\n' "$1/ndm-$2-$3.crx" "$4" > "$1/$2.json"
"#;

const REMOVE: &str = r#"set -eu
for f in "$1"/ndm-*.crx; do
  [ -f "$f" ] || continue
  n=${f##*/ndm-}
  rm -f "$1/${n%%-*}.json" "$f"
done
"#;

/// Why nothing was changed.
#[derive(Debug)]
pub enum Refused {
    /// The person closed the password question.
    Cancelled,
    /// It could not be done.
    Failed(anyhow::Error),
}

/// The extension as it is in Chrome's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// Its id.
    pub id: String,
    content: String,
    version: Vec<u32>,
}

impl Installed {
    /// This NDM carries a newer one with other contents.
    pub fn outdated(&self) -> bool {
        self.content != extension::content_id() && self.version < numbers(extension::version())
    }
}

fn numbers(v: &str) -> Vec<u32> {
    v.split('.').map(|n| n.parse().unwrap_or(0)).collect()
}

fn folder() -> PathBuf {
    Path::new(CHROME).join("extensions")
}

/// Can NDM add the extension to Chrome by itself here?
pub fn possible() -> bool {
    cfg!(target_os = "linux")
        && Path::new(CHROME).join("chrome").is_file()
        && Path::new(PKEXEC).is_file()
}

/// What NDM put into Chrome's folder.
pub fn installed() -> Option<Installed> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    installed_in(&folder())
}

fn installed_in(dir: &Path) -> Option<Installed> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let name = e.file_name().into_string().ok()?;
        let (id, content) = name
            .strip_prefix("ndm-")?
            .strip_suffix(".crx")?
            .split_once('-')?;
        if !super::install::valid_chrome_id(id) {
            return None;
        }
        let entry = std::fs::read_to_string(dir.join(format!("{id}.json"))).ok()?;
        let entry: serde_json::Value = serde_json::from_str(&entry).ok()?;
        Some(Installed {
            id: id.to_owned(),
            content: content.to_owned(),
            version: numbers(entry["external_version"].as_str()?),
        })
    })
}

/// Put the extension into Chrome's folder. `key_file` keeps this computer's key: an update must
/// have the same one, or Chrome sees another extension and forgets the settings.
pub fn add(key_file: &Path) -> Result<(), Refused> {
    let now = installed();
    if now.as_ref().is_some_and(|i| !i.outdated()) {
        return Ok(());
    }
    let (bytes, id, new_key) = pack(key_file, now.as_ref()).map_err(Refused::Failed)?;
    // Before the system is touched: without the key the next update would be another extension.
    if let Some(private) = new_key {
        super::host::write_private(key_file, &private)
            .with_context(|| format!("writing {}", key_file.display()))
            .map_err(Refused::Failed)?;
    }
    let size = bytes.len().to_string();
    let content = extension::content_id();
    as_root(ADD, &[&id, &content, extension::version(), &size], &bytes)
}

type Packed = (Vec<u8>, String, Option<Vec<u8>>);

fn pack(key_file: &Path, now: Option<&Installed>) -> Result<Packed> {
    // Only an update keeps the key. Chrome never takes back an id the person removed in Chrome,
    // so an extension added afresh gets a new one.
    let kept = now.and_then(|i| {
        let key = Key::load(&std::fs::read(key_file).ok()?).ok()?;
        (key.id() == i.id).then_some(key)
    });
    let (key, new) = match kept {
        Some(k) => (k, None),
        None => {
            let (k, private) = Key::generate()?;
            (k, Some(private))
        }
    };
    Ok((key.pack(&extension::files(false)?)?, key.id(), new))
}

/// Take it out again; Chrome drops it at its next start.
pub fn remove() -> Result<(), Refused> {
    as_root(REMOVE, &[], &[])
}

fn as_root(script: &str, args: &[&str], input: &[u8]) -> Result<(), Refused> {
    let mut c = Command::new(PKEXEC);
    c.args(["/bin/sh", "-c", script, "sh"]).arg(folder());
    c.args(args);
    match run(c, input) {
        Ok(Some(0)) => Ok(()),
        // pkexec: 126 when the question was closed, 127 when it couldn't be asked or was refused.
        Ok(Some(126)) => Err(Refused::Cancelled),
        Ok(Some(127)) => Err(Refused::Failed(anyhow::anyhow!(
            "this computer didn't allow it"
        ))),
        Ok(_) => Err(Refused::Failed(anyhow::anyhow!(
            "Chrome's folder {} couldn't be changed",
            folder().display()
        ))),
        Err(e) => Err(Refused::Failed(e)),
    }
}

fn run(mut c: Command, input: &[u8]) -> Result<Option<i32>> {
    let mut child = c
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .context("asking for the password")?;
    let Some(mut stdin) = child.stdin.take() else {
        bail!("no way to hand over the extension");
    };
    // Fails when the question is closed; the exit code says so.
    let _ = stdin.write_all(input);
    drop(stdin);
    Ok(child.wait().context("asking for the password")?.code())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str, dir: &Path, args: &[&str], input: &[u8]) -> Option<i32> {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script, "sh"]).arg(dir).args(args);
        c.stderr(Stdio::null());
        run(c, input).expect("run")
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut n: Vec<_> = std::fs::read_dir(dir)
            .expect("dir")
            .map(|e| e.expect("entry").file_name().into_string().expect("utf8"))
            .collect();
        n.sort();
        n
    }

    #[test]
    fn the_scripts_add_replace_and_remove_only_what_is_ours() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("chrome/extensions");
        let (a, b) = ("a".repeat(32), "b".repeat(32));
        let add = |id: &str, content: &str, v: &str, size: &str| {
            sh(ADD, &dir, &[id, content, v, size], b"crx")
        };
        assert_ne!(add(&a, "c1", "0.0.3", "3"), Some(0), "no Chrome there");
        assert!(!dir.exists());
        std::fs::create_dir(tmp.path().join("chrome")).expect("mkdir");
        assert_eq!(add(&a, "c1", "0.0.3", "3"), Some(0));
        std::fs::write(dir.join("other.json"), "{}").expect("write");
        let i = installed_in(&dir).expect("installed");
        assert_eq!((i.id.as_str(), i.content.as_str()), (a.as_str(), "c1"));
        assert_eq!(i.version, [0, 0, 3]);
        // Cut short on the way: the old one stays and nothing is left lying about.
        assert_ne!(add(&b, "c2", "0.0.4", "4"), Some(0));
        assert_eq!(installed_in(&dir), Some(i));
        assert_eq!(names(&dir).len(), 3);
        assert_eq!(add(&b, "c2", "0.0.4", "3"), Some(0));
        assert_eq!(
            names(&dir),
            [
                format!("{b}.json"),
                format!("ndm-{b}-c2.crx"),
                "other.json".into()
            ]
        );
        assert_eq!(sh(REMOVE, &dir, &[], b""), Some(0));
        assert_eq!(names(&dir), ["other.json"]);
        assert_eq!(sh(REMOVE, &dir, &[], b""), Some(0));
        assert_eq!(installed_in(&dir), None);
    }

    #[test]
    fn only_a_newer_one_with_other_contents_is_an_update() {
        let is = |content: &str, version: &str| Installed {
            id: "a".repeat(32),
            content: content.into(),
            version: numbers(version),
        };
        assert!(is("other", "0.0.0").outdated());
        assert!(!is("other", extension::version()).outdated());
        assert!(!is(&extension::content_id(), "0.0.0").outdated());
    }

    #[test]
    fn an_update_keeps_the_key_and_a_new_start_does_not() {
        let tmp = tempfile::tempdir().expect("tmp");
        let file = tmp.path().join("key");
        let (_, id, key) = pack(&file, None).expect("pack");
        std::fs::write(&file, key.expect("new key")).expect("write");
        let now = Installed {
            id: id.clone(),
            content: "x".into(),
            version: vec![0],
        };
        let (_, again, none) = pack(&file, Some(&now)).expect("pack");
        assert!(again == id && none.is_none());
        assert_ne!(pack(&file, None).expect("pack").1, id);
    }
}
