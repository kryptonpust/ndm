//! What the daemon and its clients agree on (architecture §6.1):
//!
//! - [`wire`]: the JSON types of the local API (also the OpenAPI schemas);
//! - [`devices`]: the same for the devices of NDM Mesh;
//! - [`paths`]: where the socket, token file, database and logs live;
//! - [`transport`]: connecting to / listening on the Unix socket or Windows
//!   named pipe.
//!
//! No HTTP framework here: the server (`ndm-api`) and the client
//! (`ndm-client`) each bring their own, and this crate is the only
//! thing they share. It deliberately has no C dependencies, so the Windows
//! pipe code can be cross-checked from Linux.

pub mod automation;
pub mod devices;
pub mod paths;
pub mod transport;
pub mod wire;

pub use automation::{AutomationStatus, AutomationView};
pub use devices::*;
pub use paths::{Paths, agent_token_file, write_private_file};
pub use wire::*;
