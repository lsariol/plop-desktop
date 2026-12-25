//! Plop's direct route: one attempt at a connection between the two devices of a transfer, which
//! carries its sealed chunks without the server.
//!
//! The sender calls [`offer`], the destination [`answer`]. Both get an [`Opening`], to wait on, and
//! the [`Signals`] to pass to the other device through the server; the ones that arrive go into the
//! [`Inbox`]. Every [`Error`] means the same to a transfer: the rest goes through the server.

mod addresses;
mod driver;
mod message;
mod receiver;
mod sender;
mod signal;
mod stun;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use plop_protocol::{Attempt, Id, Identity, PublicKey, SEAL_OVERHEAD};
use tokio::sync::{Notify, mpsc, watch};

pub use addresses::Addresses;
pub use message::Range;
pub use receiver::{Arrived, Chunk, Incoming, Stored};
pub use sender::{Gots, Outgoing, Parts};
pub use signal::{Signal, SignalKind};

/// The channel's name, which has the version of what's said on it.
const CHANNEL: &str = "plop/1";
/// The longest message on the channel.
const LONGEST_MESSAGE: usize = 64 << 10;
/// What may wait in the channel without having arrived.
const UNSENT: usize = 8 << 20;
/// Chunks sent without a `got`, and the bytes in them.
const UNCONFIRMED: usize = 16;
const UNCONFIRMED_BYTES: usize = 64 << 20;
/// What a sealed chunk has more than its piece: the seal, and the byte that names the compression.
const OVERHEAD: usize = SEAL_OVERHEAD + 1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Direct route: {0}")]
    Setup(String),
    #[error("Direct route: the devices found no way to each other in time")]
    NotOpened,
    #[error("Direct route: the other device takes no direct connection now")]
    Declined,
    #[error("Direct route: the connection broke")]
    Broken,
    #[error("Direct route: it was ended")]
    Ended,
    #[error("Direct route: the other device stopped taking or confirming chunks")]
    Stalled,
    #[error("Direct route: this offer was used before; the sender has to make a new one")]
    UsedBefore,
    #[error("Direct route: the other device couldn't be proven to be the right one: {0}")]
    Refused(plop_protocol::Error),
    #[error("Direct route: the other device sent {0}")]
    Violation(&'static str),
}

#[derive(Clone, Debug)]
pub struct Config {
    pub addresses: Addresses,
    /// STUN servers as `GET /server` lists them. Others, such as TURN, are left out.
    pub stun: Vec<String>,
    pub open_within: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            addresses: Addresses::Adapters,
            stun: Vec::new(),
            open_within: Duration::from_secs(5),
        }
    }
}

/// The signals to send to the other device, in this order. It ends when there are no more.
pub struct Signals(mpsc::UnboundedReceiver<Signal>);

impl Signals {
    pub async fn next(&mut self) -> Option<Signal> {
        self.0.recv().await
    }
}

/// Where the signals of the other device go.
#[derive(Clone)]
pub struct Inbox(mpsc::Sender<Signal>);

impl Inbox {
    /// Signals of other sessions are ignored, and so are more than a connection can need.
    pub fn put(&self, signal: Signal) {
        if self.0.try_send(signal).is_err() {
            tracing::debug!("a signal came too late or was one too many");
        }
    }
}

/// A connection that isn't open yet. Dropping it gives up.
pub struct Opening<End> {
    end: End,
    inbox: Inbox,
    line: Line,
}

impl<End> Opening<End> {
    pub fn inbox(&self) -> Inbox {
        self.inbox.clone()
    }

    /// Waits until chunks can be sent, for as long as the settings allow.
    pub async fn opened(mut self) -> Result<End, Error> {
        let state = self.line.state.wait_for(|s| !matches!(s, State::Opening));
        match state.await.as_deref() {
            Ok(State::Open { .. }) => {}
            Ok(State::Over(why)) => return Err(why.clone()),
            _ => return Err(Error::Broken),
        }
        Ok(self.end)
    }
}

#[derive(Clone, Debug)]
enum State {
    Opening,
    /// Messages can have this many bytes.
    Open {
        longest: usize,
    },
    Over(Error),
}

/// What every handle has of its connection. When the last one is gone, the connection ends.
#[derive(Clone)]
struct Line {
    state: watch::Receiver<State>,
    end: Arc<Notify>,
}

impl Line {
    /// Why nothing can be sent or received anymore.
    fn why(&self) -> Error {
        match &*self.state.borrow() {
            State::Over(why) => why.clone(),
            _ => Error::Broken,
        }
    }

    /// Tells the other device that the rest goes another way, and waits until the connection is
    /// gone, which takes a second at most.
    async fn close(mut self) {
        self.end.notify_one();
        while self.state.changed().await.is_ok() {}
    }
}

impl fmt::Debug for Line {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.state.borrow().fmt(f)
    }
}

/// Starts a connection to a transfer's destination, which has `chunks` chunks. Call it inside a
/// Tokio runtime.
pub fn offer(
    config: &Config,
    attempt: Attempt,
    sender: &Identity,
    destination: PublicKey,
    chunks: u32,
) -> Result<(Opening<(Outgoing, Gots)>, Signals), Error> {
    let times = driver::Times::default();
    let settings = driver::Settings { config, times };
    driver::offer(settings, attempt, sender, destination, chunks)
}

/// What the destination knows of the transfer's chunks.
pub struct Chunks {
    /// Those that are stored already.
    pub have: Vec<Range>,
    /// A chunk's size before sealing, or nothing if the transfer has no such chunk.
    pub piece_size: Box<dyn Fn(u32) -> Option<u64> + Send>,
}

/// Whether an offer is the sender's own, for this attempt. Nothing in it may be used before that's
/// known.
pub fn check_offer(attempt: &Attempt, sender: &PublicKey, offer: &Signal) -> Result<(), Error> {
    driver::check_offer(attempt, sender, offer).map(|_| ())
}

/// Answers a sender's offer. An answer tells the sender this computer's addresses, so the caller
/// first makes sure that
/// - the transfer's own signature is valid and its sender is trusted, and
/// - any older attempt for this transfer is ended once this one turns out to be valid.
///
/// `first_use` records the attempt's session with the transfer, where a restart doesn't lose it, and
/// says whether it's new: the server could otherwise send an old offer again to learn the addresses.
/// It's asked once the offer's signature is checked.
///
/// Candidates that came before the offer are kept by the caller, 32 at most, and put into the
/// [`Inbox`] after this. Call it inside a Tokio runtime.
pub fn answer(
    config: &Config,
    attempt: Attempt,
    destination: &Identity,
    sender: &PublicKey,
    offer: &Signal,
    first_use: impl FnOnce(&Id) -> bool,
    chunks: Chunks,
) -> Result<(Opening<(Incoming, Stored)>, Signals), Error> {
    let times = driver::Times::default();
    let settings = driver::Settings { config, times };
    let rules = receiver::Rules::new(chunks);
    driver::answer(
        settings,
        attempt,
        destination,
        sender,
        offer,
        first_use,
        rules,
    )
}
