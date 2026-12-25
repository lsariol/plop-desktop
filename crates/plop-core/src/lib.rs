//! Plop's desktop engine: one account, its devices, and the transfers between them.
//!
//! An interface starts an [`Engine`], sends it [`Command`]s and follows its [`Event`]s, the first
//! of which holds the whole [`Snapshot`]. All of these can be serialized, so the interface can
//! run in another process.

mod account;
mod api;
mod chunks;
mod devices;
#[expect(dead_code, reason = "sending and receiving use it next")]
mod direct;
mod engine;
mod error;
mod events;
mod export;
mod kinds;
mod library;
mod names;
mod pace;
mod pairing;
mod partial;
mod progress;
mod queue;
mod receive;
mod recycling;
#[allow(dead_code)]
mod routes;
mod secrets;
mod send;
mod store;
mod tags;
mod transfers;
mod upload;
mod view;

pub use engine::{Engine, Events, Options, Timing, remove_for_good};
pub use kinds::{links, may_open};
pub use plop_protocol::{Id, limits};
pub use secrets::{MemorySecrets, SecretStore, WindowsSecrets};
pub use send::check_readable;
pub use view::*;
