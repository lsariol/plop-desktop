//! Opening direct connections: what the two devices of a transfer tell each other through the
//! server for one, and whether there may be one at all.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};

use plop_direct::{
    Addresses, Chunks, Config, Gots, Inbox, Incoming, Opening, Outgoing, Signal, SignalKind,
    Signals, Stored,
};
use plop_protocol::{Attempt, Id};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::Instant;

use crate::account::Session;
use crate::engine::{Core, blocking, lock};
use crate::error::Result;
use crate::view::Direction;

/// With a lower limit one chunk could take longer than the other device waits for a sign of life.
const LOWEST_LIMIT: u64 = 1_000_000;
/// Signals that came before their transfer's task asked for them are kept for so many transfers.
/// Whoever sent an offer stops waiting for the answer about when it's too old here.
const MOST_WAITING: usize = 16;
const MOST_CANDIDATES: usize = 32;

/// A signal as it goes through the server.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Envelope {
    pub to: Id,
    pub from: Id,
    pub transfer_id: Id,
    #[serde(flatten)]
    pub signal: Signal,
}

/// What a session knows of direct connections.
#[derive(Default)]
pub(crate) struct Direct(Mutex<State>);

#[derive(Default)]
struct State {
    /// What goes to the server over the event connection.
    out: Option<UnboundedSender<String>>,
    /// The servers that tell this device its own address. None if the server passes no signals on.
    stun: Option<Vec<String>>,
    talks: HashMap<Id, Talk>,
}

/// What's said about one transfer.
#[derive(Default)]
struct Talk {
    /// The connection there is, or that's being opened: its session, and where its signals go.
    current: Option<(Id, Inbox)>,
    waiting: Option<Waiting>,
    /// Tells the transfer's task that something waits.
    news: Option<Arc<Notify>>,
}

/// Signals nobody took yet.
struct Waiting {
    session: Id,
    from: Id,
    since: Instant,
    offer: Option<Signal>,
    candidates: Vec<Signal>,
}

impl Waiting {
    fn is_fresh(&self) -> bool {
        self.since.elapsed() < Config::default().open_within
    }
}

impl Talk {
    fn is_over(&self) -> bool {
        self.current.is_none()
            && self.news.is_none()
            && !self.waiting.as_ref().is_some_and(Waiting::is_fresh)
    }

    fn tell(&self) {
        if let Some(news) = &self.news {
            news.notify_one();
        }
    }
}

impl Direct {
    /// What to send to the server, for as long as an event connection lasts.
    pub fn connected(&self) -> UnboundedReceiver<String> {
        let (out, messages) = unbounded_channel();
        lock(&self.0).out = Some(out);
        messages
    }

    /// Records what the server said about direct connections.
    pub fn is_offered(&self, stun: Option<Vec<String>>) {
        lock(&self.0).stun = stun;
    }

    /// Takes in a signal from a trusted device.
    pub fn hear(&self, envelope: Envelope) {
        let Envelope {
            from,
            transfer_id,
            signal,
            ..
        } = envelope;
        let mut state = lock(&self.0);
        state.talks.retain(|_, talk| !talk.is_over());
        let talk = state.talks.entry(transfer_id).or_default();
        if let Some((session, inbox)) = &talk.current
            && *session == signal.session
        {
            return inbox.put(signal);
        }
        let session = signal.session;
        let is_known = |waiting: &Waiting| (waiting.session, waiting.from) == (session, from);
        match signal.kind {
            SignalKind::Offer | SignalKind::Candidate => {
                if !talk.waiting.as_ref().is_some_and(is_known) {
                    talk.waiting = Some(Waiting {
                        session,
                        from,
                        since: Instant::now(),
                        offer: None,
                        candidates: vec![],
                    });
                }
                let waiting = talk.waiting.as_mut().expect("it was just made");
                if signal.kind == SignalKind::Offer {
                    waiting.offer.get_or_insert(signal);
                } else if waiting.candidates.len() < MOST_CANDIDATES {
                    waiting.candidates.push(signal);
                }
                talk.tell();
            }
            SignalKind::End => drop(talk.waiting.take_if(|waiting| is_known(waiting))),
            // Only a connection there is could use it.
            SignalKind::Answer => {}
        }
        let waits = |talk: &Talk| match &talk.waiting {
            Some(waiting) if talk.current.is_none() && talk.news.is_none() => Some(waiting.since),
            _ => None,
        };
        let waiting = state
            .talks
            .iter()
            .filter_map(|(id, t)| Some((waits(t)?, *id)));
        let mut waiting: Vec<_> = waiting.collect();
        if waiting.len() > MOST_WAITING {
            waiting.sort_unstable();
            state.talks.remove(&waiting[0].1);
        }
    }

    /// Hears the offers for a transfer that's being received, until this is dropped.
    pub fn listen(self: &Arc<Self>, transfer: Id) -> Offers {
        let news = Arc::new(Notify::new());
        let mut state = lock(&self.0);
        state.talks.entry(transfer).or_default().news = Some(news.clone());
        Offers {
            direct: self.clone(),
            transfer,
            news,
        }
    }

    /// Takes the offer that waits. There's none while a connection lasts: a transfer has one at
    /// most.
    fn take_offer(&self, transfer: &Id) -> Option<Offer> {
        let mut state = lock(&self.0);
        let talk = state.talks.get_mut(transfer)?;
        if talk.current.is_some() {
            return None;
        }
        let waiting = talk.waiting.as_mut().filter(|w| w.is_fresh())?;
        let signal = waiting.offer.take()?;
        Some(Offer {
            from: waiting.from,
            signal,
        })
    }

    /// Passes this session's signals on from now on, those that came early first. None if the
    /// transfer has a connection already.
    fn begin(self: &Arc<Self>, transfer: Id, session: Id, inbox: Inbox) -> Option<Talking> {
        let mut state = lock(&self.0);
        let talk = state.talks.entry(transfer).or_default();
        if talk.current.is_some() {
            return None;
        }
        if let Some(waiting) = talk.waiting.take_if(|w| w.session == session) {
            waiting.candidates.into_iter().for_each(|c| inbox.put(c));
        }
        talk.current = Some((session, inbox));
        Some(Talking {
            direct: self.clone(),
            transfer,
        })
    }

    /// Sends signals to the other device. None are kept: without an event connection there's no use
    /// in them.
    fn pass_on(self: &Arc<Self>, from: Id, to: Id, transfer_id: Id, mut signals: Signals) {
        #[derive(Serialize)]
        struct Event {
            r#type: &'static str,
            #[serde(flatten)]
            envelope: Envelope,
        }
        let direct = self.clone();
        tokio::spawn(async move {
            while let Some(signal) = signals.next().await {
                let event = Event {
                    r#type: "signal",
                    envelope: Envelope {
                        to,
                        from,
                        transfer_id,
                        signal,
                    },
                };
                let event = serde_json::to_string(&event).expect("a signal can be written");
                if let Some(out) = &lock(&direct.0).out {
                    // It isn't kept for the next event connection either.
                    let _ = out.send(event);
                }
            }
        });
    }
}

/// The offers for one transfer.
pub(crate) struct Offers {
    direct: Arc<Direct>,
    transfer: Id,
    news: Arc<Notify>,
}

/// A sender's offer, not checked yet.
pub(crate) struct Offer {
    pub from: Id,
    signal: Signal,
}

impl Offers {
    /// The next one. Giving up waiting loses none.
    pub async fn next(&self) -> Offer {
        loop {
            if let Some(offer) = self.direct.take_offer(&self.transfer) {
                return offer;
            }
            self.news.notified().await;
        }
    }
}

impl Drop for Offers {
    fn drop(&mut self) {
        let mut state = lock(&self.direct.0);
        if let Some(talk) = state.talks.get_mut(&self.transfer) {
            talk.news = None;
            if talk.is_over() {
                state.talks.remove(&self.transfer);
            }
        }
    }
}

/// Keeps a transfer from having a second connection.
pub(crate) struct Talking {
    direct: Arc<Direct>,
    transfer: Id,
}

impl Drop for Talking {
    fn drop(&mut self) {
        let mut state = lock(&self.direct.0);
        if let Some(talk) = state.talks.get_mut(&self.transfer) {
            talk.current = None;
            // An offer may have come meanwhile.
            talk.tell();
            if talk.is_over() {
                state.talks.remove(&self.transfer);
            }
        }
    }
}

/// A connection that's being opened. Dropping it gives up.
pub(crate) struct Attempted<End> {
    opening: Opening<End>,
    talking: Talking,
}

impl<End> Attempted<End> {
    /// Waits until it's open, a few seconds at most. It's the transfer's only one until the
    /// [`Talking`] is dropped.
    pub async fn opened(self) -> Result<(End, Talking), plop_direct::Error> {
        Ok((self.opening.opened().await?, self.talking))
    }
}

/// Whether bytes may go directly between this device and another in one direction: the person wants
/// it, their limit allows it, both are trusted and connected, and everyone knows how.
pub(crate) fn may_connect(core: &Core, session: &Session, other: &Id, way: Direction) -> bool {
    let settings = core.settings();
    let limit = match way {
        Direction::Outgoing => settings.limits.up,
        Direction::Incoming => settings.limits.down,
    };
    settings.direct
        && limit.is_none_or(|limit| limit >= LOWEST_LIMIT)
        && core.is_online()
        && session.trusts(other)
        && lock(&session.direct.0).stun.is_some()
        && (way == Direction::Incoming || can_answer(session, other))
}

fn can_answer(session: &Session, other: &Id) -> bool {
    let known = session.known();
    let device = known.devices.iter().find(|d| d.id == *other);
    known.online.contains(other) && device.is_some_and(|d| d.capabilities.direct)
}

fn config(session: &Session) -> Config {
    if session.api.is_on_this_pc() {
        // Whoever else uses such a server is on this PC too. Nothing leaves it then.
        return Config {
            addresses: Addresses::These(vec![Ipv4Addr::LOCALHOST.into()]),
            ..Config::default()
        };
    }
    Config {
        stun: lock(&session.direct.0).stun.clone().unwrap_or_default(),
        ..Config::default()
    }
}

/// Offers a connection for a transfer that's being sent. None if there can't be one now.
pub(crate) async fn offer(
    core: &Arc<Core>,
    session: &Arc<Session>,
    transfer: Id,
    to: Id,
    chunks: u64,
) -> Option<Attempted<(Outgoing, Gots)>> {
    let chunks = u32::try_from(chunks).ok()?;
    if !may_connect(core, session, &to, Direction::Outgoing) {
        return None;
    }
    let key = session.device(&to)?.keys.sign_pub;
    let attempt = Attempt {
        account: session.account,
        transfer,
        session: Id::random(),
        sender: session.me,
        destination: to,
    };
    let session2 = session.clone();
    let offered = blocking(core, move |_| {
        let identity = session2.identity();
        Ok(plop_direct::offer(
            &config(&session2),
            attempt,
            &identity,
            key,
            chunks,
        ))
    });
    attempted(session, attempt, to, offered.await)
}

/// Answers the sender of a transfer that's being received, whose own signature was checked before.
/// None if the offer isn't right, or there can't be a connection now.
pub(crate) async fn answer(
    core: &Arc<Core>,
    session: &Arc<Session>,
    transfer: Id,
    sender: Id,
    offer: Offer,
    chunks: Chunks,
) -> Option<Attempted<(Incoming, Stored)>> {
    if offer.from != sender || !may_connect(core, session, &sender, Direction::Incoming) {
        return None;
    }
    let key = session.device(&sender)?.keys.sign_pub;
    let attempt = Attempt {
        account: session.account,
        transfer,
        session: offer.signal.session,
        sender,
        destination: session.me,
    };
    let session2 = session.clone();
    let answered = blocking(core, move |core| {
        let first_use = |session: &Id| {
            let used = core.store.use_session(&transfer, session);
            used.unwrap_or_else(|error| {
                tracing::warn!(err = %error.for_log(), "an offer couldn't be recorded");
                false
            })
        };
        let (config, identity) = (config(&session2), session2.identity());
        let signal = &offer.signal;
        Ok(plop_direct::answer(
            &config, attempt, &identity, &key, signal, first_use, chunks,
        ))
    });
    attempted(session, attempt, sender, answered.await)
}

type Begun<End> = Result<(Opening<End>, Signals), plop_direct::Error>;

fn attempted<End>(
    session: &Session,
    attempt: Attempt,
    other: Id,
    begun: Result<Begun<End>>,
) -> Option<Attempted<End>> {
    let begun = begun.expect("only its inner result can fail");
    let (opening, signals) = begun
        .inspect_err(|error| tracing::debug!(%error, "no direct connection"))
        .ok()?;
    let (direct, transfer) = (&session.direct, attempt.transfer);
    let talking = direct.begin(transfer, attempt.session, opening.inbox())?;
    direct.pass_on(session.me, other, transfer, signals);
    Some(Attempted { opening, talking })
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::task::{Context, Waker};
    use std::time::Duration;

    use serde_json::json;

    use super::*;

    fn signal(session: Id, kind: SignalKind, data: &str) -> Signal {
        let data = json!(data);
        Signal {
            session,
            kind,
            data,
            sig: None,
        }
    }

    struct Sender {
        direct: Arc<Direct>,
        me: Id,
    }

    impl Sender {
        fn new() -> Self {
            Self {
                direct: Arc::default(),
                me: Id::random(),
            }
        }

        fn says(&self, transfer: Id, session: Id, kind: SignalKind, data: &str) {
            self.direct.hear(Envelope {
                to: Id::random(),
                from: self.me,
                transfer_id: transfer,
                signal: signal(session, kind, data),
            });
        }

        fn offers(&self, transfer: Id, data: &str) -> Id {
            let session = Id::random();
            self.says(transfer, session, SignalKind::Offer, data);
            session
        }
    }

    fn now<T>(future: impl Future<Output = T>) -> Option<T> {
        let mut cx = Context::from_waker(Waker::noop());
        match pin!(future).poll(&mut cx) {
            std::task::Poll::Ready(ready) => Some(ready),
            std::task::Poll::Pending => None,
        }
    }

    fn next(offers: &Offers) -> Option<String> {
        now(offers.next()).map(|offer| offer.signal.data.as_str().unwrap().to_owned())
    }

    #[tokio::test(start_paused = true)]
    async fn an_offer_waits_for_its_transfers_task_but_not_for_long() {
        let sender = Sender::new();
        let transfer = Id::random();
        sender.offers(Id::random(), "another transfer's");
        sender.offers(transfer, "older");
        let session = sender.offers(transfer, "newer");
        sender.says(transfer, session, SignalKind::Offer, "changed");
        let offers = sender.direct.listen(transfer);
        assert_eq!(next(&offers).as_deref(), Some("newer"));
        assert_eq!(next(&offers), None, "each is given once");

        sender.offers(transfer, "too old");
        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(next(&offers), None);

        let session = sender.offers(transfer, "ended");
        sender.says(transfer, Id::random(), SignalKind::End, "");
        sender.says(transfer, session, SignalKind::End, "");
        assert_eq!(next(&offers), None);

        // It wakes who waits.
        let (offer, ()) = tokio::join!(offers.next(), async {
            sender.offers(transfer, "last");
        });
        assert_eq!(offer.signal.data, "last");
    }

    #[tokio::test]
    async fn signals_are_kept_for_a_few_transfers_only() {
        let sender = Sender::new();
        let listening = Id::random();
        let offers = sender.direct.listen(listening);
        for _ in 0..200 {
            sender.offers(Id::random(), "nobody asks for it");
        }
        assert_eq!(lock(&sender.direct.0).talks.len(), MOST_WAITING + 1);
        sender.offers(listening, "heard");
        assert_eq!(next(&offers).as_deref(), Some("heard"));
        let transfer = Id::random();
        for number in 0..200 {
            sender.says(
                transfer,
                listening,
                SignalKind::Candidate,
                &number.to_string(),
            );
        }
        let waiting = &lock(&sender.direct.0).talks[&transfer].waiting;
        let kept = &waiting.as_ref().unwrap().candidates;
        assert_eq!(kept.len(), MOST_CANDIDATES);
        assert_eq!(kept[0].data, "0");
    }

    /// A connection that never opens, with its inbox.
    fn unanswered() -> (Opening<(Outgoing, Gots)>, Signals) {
        let me = plop_protocol::Identity::generate();
        let other = plop_protocol::Identity::generate();
        let attempt = Attempt {
            account: Id::random(),
            transfer: Id::random(),
            session: Id::random(),
            sender: me.device_id(),
            destination: other.device_id(),
        };
        let config = Config {
            addresses: Addresses::These(vec![Ipv4Addr::LOCALHOST.into()]),
            ..Config::default()
        };
        plop_direct::offer(&config, attempt, &me, other.sign_pub(), 1).unwrap()
    }

    #[tokio::test]
    async fn a_transfer_has_one_connection_at_a_time() {
        let sender = Sender::new();
        let transfer = Id::random();
        let offers = sender.direct.listen(transfer);
        let session = sender.offers(transfer, "first");
        assert_eq!(next(&offers).as_deref(), Some("first"));
        let (opening, _signals) = unanswered();
        let begin = |session| sender.direct.begin(transfer, session, opening.inbox());
        let talking = begin(session).expect("it's the only one");
        assert!(begin(Id::random()).is_none());

        sender.offers(transfer, "second");
        assert_eq!(next(&offers), None);
        drop(talking);
        assert_eq!(next(&offers).as_deref(), Some("second"));
    }
}
