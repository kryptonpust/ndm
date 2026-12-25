//! `ndm agent`: who may download through `ndm mcp`, what and where to.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use ndm_client::{Client, DEFAULT_AGENT, DeviceView, Paths, TokenInfo, set_agent_removed};
use ndm_types::AgentLimits;

use crate::{Cli, absolute, automation::parse_size, progress::human_bytes, remote};

#[derive(Subcommand)]
pub enum AgentCmd {
    /// List agents and their limits.
    List,
    /// Set an agent's limits, making the agent if it is new. A limit not mentioned stays
    /// as it is. Applies at once, also to an agent that is running.
    Set(SetArgs),
    /// Take an agent's access away. It is not made again by itself, `default` included:
    /// `ndm agent set` brings it back.
    Remove {
        /// Name of the agent.
        name: String,
    },
}

#[derive(Args)]
pub struct SetArgs {
    /// Name of the agent: letters, digits, `-` and `_`.
    #[arg(default_value = DEFAULT_AGENT)]
    name: String,
    /// It may save only into this folder and its subfolders. Repeatable; replaces the
    /// folders set before. A hidden or program folder of your home (~/.config, ~/bin, ...)
    /// is refused unless it, or a folder inside it, is named here.
    #[arg(long = "folder", value_name = "DIR")]
    folders: Vec<PathBuf>,
    /// Allow this folder too, keeping those set before. Repeatable.
    #[arg(long, value_name = "DIR", conflicts_with_all = ["folders", "any_folder"])]
    add_folder: Vec<PathBuf>,
    /// It may download only from this site: `example.org`, or `*.example.org` for its
    /// subdomains. Repeatable; replaces the sites set before. Rules out torrents.
    #[arg(long = "site", value_name = "HOST")]
    sites: Vec<String>,
    /// Allow this site too, keeping those set before. Repeatable.
    #[arg(long, value_name = "HOST", conflicts_with_all = ["sites", "any_site"])]
    add_site: Vec<String>,
    /// Largest single download, for example `50G`.
    #[arg(long, value_name = "SIZE")]
    max_size: Option<String>,
    /// It may start downloads on this other device of yours. Repeatable; replaces the devices
    /// set before. Without any it may use none.
    #[arg(long = "device", value_name = "NAME")]
    devices: Vec<String>,
    /// Allow this device too, keeping those set before. Repeatable.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["devices", "no_device"])]
    add_device: Vec<String>,
    /// Take all devices away.
    #[arg(long, conflicts_with = "devices")]
    no_device: bool,
    /// Lift the folder limit.
    #[arg(long, conflicts_with = "folders")]
    any_folder: bool,
    /// Lift the site limit.
    #[arg(long, conflicts_with = "sites")]
    any_site: bool,
    /// Lift the size limit.
    #[arg(long, conflicts_with = "max_size")]
    any_size: bool,
}

pub async fn run(cli: &Cli, paths: &Paths, cmd: &AgentCmd) -> Result<ExitCode> {
    let client = remote::connect(cli, paths).await?;
    let agents = client.agents().await?;
    let names = client.devices(false).await?.devices;
    match cmd {
        AgentCmd::List => {
            if agents.is_empty() {
                println!(
                    "no agents yet; `ndm mcp` makes one named {DEFAULT_AGENT}, which saves into your download folder"
                );
            }
            for a in &agents {
                print(a, &names);
            }
        }
        AgentCmd::Set(args) => {
            let old = agents.iter().rfind(|a| a.name == args.name);
            let mut limits = match old {
                Some(a) => a.limits.clone().unwrap_or_default(),
                // As `ndm mcp` would make it, so that naming a site does not open every folder.
                None if args.name == DEFAULT_AGENT => client.default_limits().await?,
                None => AgentLimits::default(),
            };
            change(&mut limits, args)?;
            change_devices(&client, &mut limits, args).await?;
            let info = if let Some(a) = old {
                let limits = client.set_agent_limits(&a.id, &limits).await?;
                TokenInfo {
                    limits: Some(limits),
                    ..a.clone()
                }
            } else {
                let file = ndm_proto::agent_token_file(&paths.token_file, &args.name)
                    .context("an agent's name is made of letters, digits, - and _")?;
                let made = client.create_agent(&args.name, limits).await?;
                ndm_proto::write_private_file(&file, made.token.as_bytes())
                    .with_context(|| format!("writing {}", file.display()))?;
                made.info
            };
            set_agent_removed(&paths.token_file, &args.name, false)?;
            print(&info, &names);
        }
        AgentCmd::Remove { name } => {
            let mut found = false;
            for a in agents.iter().filter(|a| a.name == *name) {
                client.revoke_token(&a.id).await?;
                found = true;
            }
            if let Some(f) = ndm_proto::agent_token_file(&paths.token_file, name) {
                let _ = std::fs::remove_file(f);
            }
            if !found {
                bail!("there is no agent named {name}");
            }
            if name == DEFAULT_AGENT {
                set_agent_removed(&paths.token_file, name, true)
                    .context("noting that it is removed")?;
            }
            println!("removed {name}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn change(limits: &mut AgentLimits, args: &SetArgs) -> Result<()> {
    if args.any_folder || !args.folders.is_empty() {
        limits.folders = args
            .folders
            .iter()
            .map(|f| absolute(f))
            .collect::<Result<_>>()?;
    }
    if args.any_site || !args.sites.is_empty() {
        limits.hosts.clone_from(&args.sites);
    }
    // Adding to "any" would take everything else away.
    if !args.add_folder.is_empty() && limits.folders.is_empty() {
        bail!("this agent may already save into any folder; use --folder to limit it");
    }
    if !args.add_site.is_empty() && limits.hosts.is_empty() {
        bail!("this agent may already download from any site; use --site to limit it");
    }
    for f in &args.add_folder {
        let f = absolute(f)?;
        if !limits.folders.contains(&f) {
            limits.folders.push(f);
        }
    }
    for s in &args.add_site {
        if !limits.hosts.contains(s) {
            limits.hosts.push(s.clone());
        }
    }
    if args.any_size {
        limits.max_bytes = None;
    }
    if let Some(s) = &args.max_size {
        limits.max_bytes = Some(parse_size(s)?);
    }
    Ok(())
}

/// Devices are kept by id, so a name given to another device later means nothing.
async fn change_devices(client: &Client, limits: &mut AgentLimits, args: &SetArgs) -> Result<()> {
    if args.no_device || !args.devices.is_empty() {
        limits.devices.clear();
    }
    for name in args.devices.iter().chain(&args.add_device) {
        let id = client.find_device(name).await?.id;
        if !limits.devices.contains(&id) {
            limits.devices.push(id);
        }
    }
    Ok(())
}

fn print(a: &TokenInfo, names: &[DeviceView]) {
    let l = a.limits.clone().unwrap_or_default();
    let or = |v: Vec<String>, any: &str| {
        if v.is_empty() {
            any.to_owned()
        } else {
            v.join(", ")
        }
    };
    println!("{}", a.name);
    let folders = l.folders.iter().map(|f| f.display().to_string()).collect();
    println!("  folders  {}", or(folders, "any"));
    println!("  sites    {}", or(l.hosts, "any"));
    let devices = l.devices.iter().map(|id| {
        let d = names.iter().find(|d| d.id == *id);
        d.map_or_else(|| format!("{id} (gone)"), |d| d.name.clone())
    });
    println!("  devices  {}", or(devices.collect(), "none"));
    println!(
        "  size     {}",
        l.max_bytes
            .map_or_else(|| "any".into(), |b| format!("up to {}", human_bytes(b)))
    );
}
