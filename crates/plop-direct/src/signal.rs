use std::fmt;

use plop_protocol::{Id, Signature};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SignalKind {
    Offer,
    Answer,
    Candidate,
    End,
}

/// What a `signal` event carries between the two devices, without whom it's from and to.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signal {
    pub session: Id,
    pub kind: SignalKind,
    /// The session description as text, or a candidate as browsers write it.
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<Signature>,
}

impl Signal {
    /// Ends an attempt that isn't open, or declines a connection.
    pub fn end(session: Id) -> Self {
        Self {
            session,
            kind: SignalKind::End,
            data: Value::Null,
            sig: None,
        }
    }
}

/// Session descriptions and candidates have a device's addresses, which don't belong in a log.
impl fmt::Debug for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Signal({:?})", self.kind)
    }
}
