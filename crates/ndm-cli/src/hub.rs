//! `ndm get` for addresses that stand for several files: `hf://` and `gh://`.

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use ndm_client::Paths;
use ndm_sources::{Config, Resolver, Spec};
use ndm_types::{Digest, HashAlgo, JobState};

use crate::{Cli, GetArgs, absolute, progress};

/// Expand the address, submit every file and follow them.
pub async fn get(cli: &Cli, paths: &Paths, args: &GetArgs) -> Result<ExitCode> {
    if args.height.is_some() {
        bail!("--height is for videos in pieces (.m3u8 and .mpd addresses)");
    }
    if !args.cookies.is_empty() || args.cookie_file.is_some() || !args.mirrors.is_empty() {
        bail!("--cookie, --cookie-file and --mirror do not apply to hf:// and gh:// addresses");
    }
    let spec = Spec::parse(&args.url).context("not an hf:// or gh:// address")??;
    let mut listing = Resolver::new(Config::from_env()?)?.list(&spec).await?;
    listing.filter(&args.include, &args.exclude);
    let files = &listing.files;
    if files.is_empty() {
        bail!("no file matches --include / --exclude");
    }
    let total: u64 = files.iter().filter_map(|f| f.size).sum();
    if args.dry_run {
        for f in files {
            println!(
                "{:>10}  {}",
                f.size.map_or_else(|| "?".into(), progress::human_bytes),
                f.path
            );
        }
        println!(
            "{} files, {}, at {}",
            files.len(),
            progress::human_bytes(total),
            listing.revision
        );
        return Ok(ExitCode::SUCCESS);
    }
    let digest = match (&args.sha256, &args.blake3) {
        (Some(_), Some(_)) => bail!("give either --sha256 or --blake3, not both"),
        (Some(h), None) => Some(Digest::new(HashAlgo::Sha256, h)?),
        (None, Some(h)) => Some(Digest::new(HashAlgo::Blake3, h)?),
        (None, None) => None,
    };
    if digest.is_some() && files.len() != 1 {
        bail!(
            "--sha256 / --blake3 describe one file; this address has {}",
            files.len()
        );
    }
    let dir = match &args.device {
        Some(_) => crate::devices::subfolder(args)?,
        None => absolute(&args.output)?,
    };
    let client = crate::remote::connect(cli, paths).await?;
    let mut reqs = Vec::new();
    for f in files {
        let mut req = f.request(&dir)?;
        if args.cache_only {
            req.dest = ndm_types::Destination::CacheOnly;
        }
        if let Some(d) = &digest {
            req.expect = Some(d.clone());
        }
        req.policy.connections = args.connections;
        req.policy.hash = args.hash.then_some(true);
        req.policy.play_early = args.play_early;
        req.policy.together = args.together();
        reqs.push(req);
    }
    if let Some(device) = &args.device {
        return crate::devices::get(&client, device, args, &reqs).await;
    }
    let mut ids = Vec::new();
    for req in &reqs {
        let automation = crate::automation::from_get(args)?;
        let scheduled = automation.is_some();
        let job = client.submit_with(req, args.force, automation).await?.job;
        if !scheduled && job.state == JobState::Paused {
            client.resume(job.id).await?;
        }
        if args.no_wait {
            println!("{}", job.id);
        }
        ids.push(job.id);
    }
    if args.no_wait {
        return Ok(ExitCode::SUCCESS);
    }
    eprintln!(
        "{} file(s), {}, from {}",
        ids.len(),
        progress::human_bytes(total),
        listing.revision
    );
    crate::remote::follow(&client, &ids).await
}
