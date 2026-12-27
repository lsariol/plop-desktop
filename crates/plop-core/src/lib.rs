//! Plop's desktop engine: start an [`Engine`], send it [`Command`]s and follow its [`Event`]s.

mod account;
mod api;
mod carry;
mod chunks;
mod devices;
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
