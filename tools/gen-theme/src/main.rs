//! `cargo run -p gen-theme [-- --check]`

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use gen_theme::{
    COLORS_XML, THEME_PATH, TOKENS_KT_PATH, TOKENS_PATH, colors_xml_path, render,
    render_colors_xml, render_kotlin,
};

fn run() -> Result<ExitCode> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tokens = std::fs::read_to_string(root.join(TOKENS_PATH)).with_context(|| TOKENS_PATH)?;
    let check = std::env::args().any(|a| a == "--check");
    let mut stale = false;
    let mut files = vec![
        (THEME_PATH.to_owned(), render(&tokens)?),
        (TOKENS_KT_PATH.to_owned(), render_kotlin(&tokens)?),
    ];
    for (folder, theme) in COLORS_XML {
        files.push((colors_xml_path(folder), render_colors_xml(&tokens, theme)?));
    }
    for (path, out) in files {
        let target = root.join(&path);
        if check {
            if std::fs::read_to_string(&target).unwrap_or_default() == out {
                println!("{path} is up to date");
            } else {
                eprintln!("{path} is stale: run `cargo run -p gen-theme`");
                stale = true;
            }
            continue;
        }
        if let Some(dir) = target.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&target, out).with_context(|| path.clone())?;
        println!("wrote {path}");
    }
    Ok(if stale {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn main() -> ExitCode {
    run().unwrap_or_else(|e| {
        eprintln!("gen-theme: {e:#}");
        ExitCode::FAILURE
    })
}
