//! Plop's desktop engine: one account, its devices, and the transfers between them.
//!
//! An interface sends it [`Command`]s and follows its [`Event`]s, the first of which holds the
//! whole [`Snapshot`].

mod view;

pub use plop_protocol::Id;
pub use view::*;
