//! The NDM local API (architecture §6.1): an axum router served over a Unix
//! socket / named pipe, bearer-token auth, an SSE event stream and the
//! [`JobService`] that owns the engine's queue.
//!
//! - [`JobService`]: dispatcher over [`ndm_engine::Engine::run_job`], pause /
//!   resume / cancel / delete, settings, event publishing (4 Hz progress cap);
//! - [`EventBus`]: sequence-numbered events with a replay buffer for resume;
//! - [`auth`]: token generation, hashing, bootstrap token file;
//! - [`router`] / [`serve`]: the HTTP side; [`openapi`] the generated spec.
//!
//! Deviation from §4.1: the job service lives here, not in `ndm-daemon`, so
//! the router and the queue it fronts are one testable unit; `ndm-daemon` is
//! only process wiring (lock, logging, signals, service install).

mod agent;
pub mod auth;
mod bus;
pub mod files;
mod play;
mod routes;
mod service;

pub use bus::{EventBus, Subscription};
pub use files::{FileOps, SystemFiles};
pub use routes::{ApiState, openapi, router, serve};
pub use service::{AutomationOptions, JobService, ServiceError, load_settings};
