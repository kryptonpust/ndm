//! Scope of a local API client token (architecture §6.1, §8).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::TypesError;

/// What kind of client a token was issued to. The daemon stores it with the
/// token. Only `Ui` may mint and revoke tokens; an `Agent` may use few endpoints, sees
/// only its own downloads and has [`crate::AgentLimits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ClientScope {
    /// The desktop app.
    Ui,
    /// The `ndm` command line.
    Cli,
    /// An AI agent or other automation (see [`crate::AgentLimits`]).
    Agent,
    /// The browser extension, through `ndm native-host`. May add and follow
    /// downloads; may not mint tokens or stop the daemon.
    Browser,
}

impl ClientScope {
    /// Stable lower-case name (stored in the database).
    pub fn as_str(self) -> &'static str {
        match self {
            ClientScope::Ui => "ui",
            ClientScope::Cli => "cli",
            ClientScope::Agent => "agent",
            ClientScope::Browser => "browser",
        }
    }
}

impl fmt::Display for ClientScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ClientScope {
    type Err = TypesError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ui" => Ok(ClientScope::Ui),
            "cli" => Ok(ClientScope::Cli),
            "agent" => Ok(ClientScope::Agent),
            "browser" => Ok(ClientScope::Browser),
            other => Err(TypesError::InvalidValue(format!(
                "client scope {other:?} (expected ui, cli, agent or browser)"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        for s in [
            ClientScope::Ui,
            ClientScope::Cli,
            ClientScope::Agent,
            ClientScope::Browser,
        ] {
            assert_eq!(s.as_str().parse::<ClientScope>().expect("parse"), s);
        }
        assert!("root".parse::<ClientScope>().is_err());
    }
}
