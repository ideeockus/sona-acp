//! Types shared by all control plane components.
//!
//! Components depend on this crate and never on each other (D29).

mod alias;
mod caller;
mod error;
mod ids;
mod session;
mod timestamp;

pub mod broker;
pub mod files;
pub mod gateway;
pub mod journal;
pub mod layout;
pub mod memory;
pub mod registry;
pub mod runtime;
pub mod schedules;
pub mod skills;
pub mod status;
pub mod tasks;
pub mod web;

pub use alias::{Alias, InvalidAlias};
pub use caller::Caller;
pub use error::{Error, Result, parse_stored};
pub use ids::{CorrelationId, FileId, MemoryId, MessageId, RunId, ScheduleId, TaskId};
pub use session::SessionKey;
pub use timestamp::Timestamp;
