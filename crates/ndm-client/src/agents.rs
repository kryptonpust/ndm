//! Agents: tokens of scope `agent`, each with a name, its limits and its own token file.

use std::path::{Path, PathBuf};

use ndm_proto::{CreateToken, CreatedToken, ErrorCode, TokenInfo, agent_token_file};
use ndm_types::{AgentLimits, ClientScope};

use crate::{Client, ClientConfig, ClientError, http};

/// The agent `ndm mcp` acts as unless told otherwise; made when first needed, and may save
/// only into the download folder until the person says otherwise.
pub const DEFAULT_AGENT: &str = "default";

/// The note that the person removed an agent, beside its token file.
fn removed_note(token_file: &Path) -> PathBuf {
    token_file.with_extension("removed")
}

/// Remember (`true`) that the person removed agent `name`, so that it is not made again
/// by itself; `false` forgets it.
pub fn set_agent_removed(token_file: &Path, name: &str, removed: bool) -> std::io::Result<()> {
    let Some(file) = agent_token_file(token_file, name) else {
        return Ok(());
    };
    let note = removed_note(&file);
    if removed {
        return ndm_proto::write_private_file(&note, b"");
    }
    match std::fs::remove_file(note) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// The download folder of the settings, or else the system's.
fn download_folder(set: Option<String>) -> Option<PathBuf> {
    set.map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .or_else(|| {
            directories::UserDirs::new()?
                .download_dir()
                .map(Path::to_path_buf)
        })
        .or_else(|| Some(directories::BaseDirs::new()?.home_dir().join("Downloads")))
}

impl Client {
    /// The client this connection's token belongs to.
    pub async fn me(&self) -> Result<TokenInfo, ClientError> {
        http::call(self, "GET", "/me", None::<&()>).await
    }

    /// Active agents, oldest first (UI-scope tokens only).
    pub async fn agents(&self) -> Result<Vec<TokenInfo>, ClientError> {
        let mut all = self.list_tokens().await?;
        all.retain(|t| t.scope == ClientScope::Agent);
        Ok(all)
    }

    /// What a new agent starts with when nobody said: the download folder only.
    pub async fn default_limits(&self) -> Result<AgentLimits, ClientError> {
        let folder =
            download_folder(self.settings().await?.default_download_dir).ok_or_else(|| {
                ClientError::Other(
                    "there is no download folder; set one with `ndm agent set --folder DIR`".into(),
                )
            })?;
        Ok(AgentLimits {
            folders: vec![folder],
            ..AgentLimits::default()
        })
    }

    /// Mint an agent's token, with its limits in force from the start.
    pub async fn create_agent(
        &self,
        name: &str,
        limits: AgentLimits,
    ) -> Result<CreatedToken, ClientError> {
        let body = CreateToken {
            name: name.to_owned(),
            scope: ClientScope::Agent,
            limits: Some(limits),
        };
        http::call(self, "POST", "/tokens", Some(&body)).await
    }

    /// Replace an agent's limits.
    pub async fn set_agent_limits(
        &self,
        id: &str,
        limits: &AgentLimits,
    ) -> Result<AgentLimits, ClientError> {
        http::call(self, "PUT", &format!("/tokens/{id}/limits"), Some(limits)).await
    }
}

impl ClientConfig {
    /// The same daemon, as agent `name`: with the token from its file or, when that is
    /// missing or no longer valid, a new one with the same limits. An agent nobody has
    /// set up is an error unless `create`.
    pub async fn as_agent(&self, name: &str, create: bool) -> Result<Self, ClientError> {
        let file = agent_token_file(&self.token_file, name).ok_or_else(|| {
            ClientError::Other(format!(
                "{name:?} cannot be an agent's name (use letters, digits, - and _)"
            ))
        })?;
        let admin = Client::connect(self.clone()).await?;
        // Two programs may start at once: the second must find the first one's token.
        let lock_file = file.with_extension("lock");
        let _lock = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
            if let Some(dir) = lock_file.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let f = std::fs::File::create(lock_file)?;
            f.lock()?;
            Ok(f)
        })
        .await
        .map_err(|e| ClientError::Other(e.to_string()))??;

        if let Ok(token) = ndm_proto::paths::read_token_file(&file) {
            let cfg = self.clone().with_token(token);
            match Client::connect(cfg.clone()).await?.me().await {
                // Never go on with more rights than an agent has.
                Ok(me) if me.scope == ClientScope::Agent && me.name == name => return Ok(cfg),
                Ok(_) => {}
                Err(e) if e.code() == Some(ErrorCode::Unauthorized) => {}
                Err(e) => return Err(e),
            }
        }
        let mut old = admin.agents().await?;
        old.retain(|a| a.name == name);
        let limits = match old.last() {
            Some(a) => a.limits.clone().unwrap_or_default(),
            None if !create => {
                return Err(ClientError::Other(format!(
                    "there is no agent named {name}; make it with `ndm agent set {name}`"
                )));
            }
            None if removed_note(&file).exists() => {
                return Err(ClientError::Other(format!(
                    "the user removed the agent {name}; only they may bring it back, with `ndm agent set {name}`"
                )));
            }
            None => admin.default_limits().await?,
        };
        let made = admin.create_agent(name, limits).await?;
        ndm_proto::write_private_file(&file, made.token.as_bytes())?;
        for a in old {
            admin.revoke_token(&a.id).await?;
        }
        Ok(self.clone().with_token(made.token))
    }
}
