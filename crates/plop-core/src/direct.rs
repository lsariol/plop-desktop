//! Opening direct connections: what the two devices of a transfer tell each other through the
//! server for one, and whether there may be one at all.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use plop_direct::{
    Addresses, Chunks, Config, Gots, Inbox, Incoming, Opening, Outgoing, Signal, SignalKind,
    Signals, Stored,
};
use plop_protocol::{Attempt, Id, PublicKey};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{Notify, watch};
use tokio::time::Instant;

use crate::account::Session;
use crate::engine::{Backoff, Core, Timing, blocking, lock};
use crate::error::Result;
use crate::view::{Direction, LOWEST_DIRECT_LIMIT};

/// Signals that came before their transfer's task asked for them are kept for so many transfers.
/// Whoever sent an offer stops waiting for the answer about when it's too old here.
const MOST_WAITING: usize = 16;
const MOST_CANDIDATES: usize = 32;
/// After a connection couldn't be opened, or broke soon, the next try waits so many times longer
/// than one to reach the server: up to ten minutes. Most likely it isn't possible at all.
const PATIENCE: u32 = 10;
/// Something that can't go any other way waits no longer than this for its next try.
const LONGEST_REST: Duration = Duration::from_secs(120);
/// One that lasted this long shows that it's possible.
const LASTING: Duration = Duration::from_secs(60);
/// How long the server is used after it turned out to be faster.
const SLOW: Duration = Duration::from_secs(600);
/// After so many failures in a row the server isn't told any more that a transfer may go directly.
const TRIES: u32 = 3;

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
pub(crate) struct Direct {
    state: Mutex<State>,
    /// Changes when a connection may be possible that wasn't before, or the other way round.
    chances: watch::Sender<()>,
    /// How long an attempt may take.
    open_within: Duration,
}

#[derive(Default)]
struct State {
    /// What goes to the server over the event connection.
    out: Option<UnboundedSender<String>>,
    /// The servers that tell this device its own address. None if the server passes no signals on.
    stun: Option<Vec<String>>,
    talks: HashMap<Id, Talk>,
    /// Devices that aren't tried again for now.
    rests: HashMap<Id, Rest>,
    /// Devices the server is the faster way to, and until when that's believed.
    slow: HashMap<Id, Instant>,
}

struct Rest {
    tries: u32,
    since: Instant,
    until: Instant,
    backoff: Backoff,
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
    until: Instant,
    offer: Option<Signal>,
    candidates: Vec<Signal>,
}

impl Waiting {
    fn is_fresh(&self) -> bool {
        self.until > Instant::now()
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
    pub fn new(open_within: Duration) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            chances: watch::Sender::default(),
            open_within,
        })
    }

    /// Hears when a connection may be possible that wasn't before, or the other way round.
    pub fn chances(&self) -> watch::Receiver<()> {
        self.chances.subscribe()
    }

    pub fn may_have_changed(&self) {
        self.chances.send_replace(());
    }

    /// What to send to the server, for as long as an event connection lasts.
    pub fn connected(&self) -> UnboundedReceiver<String> {
        let (out, messages) = unbounded_channel();
        let mut state = lock(&self.state);
        state.out = Some(out);
        // This may be another network.
        state.rests.clear();
        state.slow.clear();
        messages
    }

    /// Records what the server said about direct connections.
    pub fn is_offered(&self, stun: Option<Vec<String>>) {
        lock(&self.state).stun = stun;
        self.may_have_changed();
    }

    /// Until when a device isn't tried again, because it failed so lately. That's sooner for what can
    /// `only` go directly.
    pub fn rests_until(&self, device: &Id, only: bool) -> Option<Instant> {
        let state = lock(&self.state);
        let rest = state.rests.get(device)?;
        let until = match only {
            true => rest.until.min(rest.since + LONGEST_REST),
            false => rest.until,
        };
        (until > Instant::now()).then_some(until)
    }

    /// Whether the server was faster lately.
    pub fn is_slow(&self, device: &Id) -> bool {
        let until = lock(&self.state).slow.get(device).copied();
        until.is_some_and(|until| until > Instant::now())
    }

    /// A connection to this device couldn't be opened, or broke after it lasted for a while.
    pub fn failed(&self, timing: &Timing, device: Id, lasted: Duration) {
        if lasted >= LASTING {
            lock(&self.state).rests.remove(&device);
        }
        self.rest(timing, device, 1);
    }

    /// It wants no connection now, but may later.
    pub fn declined(&self, timing: &Timing, device: Id) {
        self.rest(timing, device, 0);
    }

    fn rest(&self, timing: &Timing, device: Id, tries: u32) {
        let mut state = lock(&self.state);
        let rest = state.rests.entry(device).or_insert_with(|| Rest {
            tries: 0,
            since: Instant::now(),
            until: Instant::now(),
            backoff: Backoff::new(timing),
        });
        rest.tries += tries;
        rest.since = Instant::now();
        rest.until = rest.since + rest.backoff.next() * PATIENCE;
    }

    /// The server was faster.
    pub fn was_slow(&self, device: Id) {
        let until = Instant::now() + SLOW;
        lock(&self.state).slow.insert(device, until);
    }

    /// Lets a device be tried at once: it connected anew, perhaps from another network.
    pub fn try_again(&self, device: &Id) {
        {
            let mut state = lock(&self.state);
            state.rests.remove(device);
            state.slow.remove(device);
        }
        self.may_have_changed();
    }

    /// Takes in a signal from a trusted device.
    pub fn hear(&self, envelope: Envelope) {
        let Envelope {
            from,
            transfer_id,
            signal,
            ..
        } = envelope;
        let mut state = lock(&self.state);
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
                        until: Instant::now() + self.open_within,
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
            Some(waiting) if talk.current.is_none() && talk.news.is_none() => Some(waiting.until),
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
        let mut state = lock(&self.state);
        state.talks.entry(transfer).or_default().news = Some(news.clone());
        Offers {
            direct: self.clone(),
            transfer,
            news,
        }
    }

    /// Takes the offer that waits.
    fn take_offer(&self, transfer: &Id) -> Option<Offer> {
        let mut state = lock(&self.state);
        let talk = state.talks.get_mut(transfer)?;
        let waiting = talk.waiting.as_mut().filter(|w| w.is_fresh())?;
        let signal = waiting.offer.take()?;
        Some(Offer {
            from: waiting.from,
            signal,
        })
    }

    /// Passes this session's signals on from now on, those that came early first, and no longer those
    /// of an attempt before.
    fn begin(self: &Arc<Self>, transfer: Id, session: Id, inbox: Inbox) -> Talking {
        let mut state = lock(&self.state);
        let talk = state.talks.entry(transfer).or_default();
        if let Some(waiting) = talk.waiting.take_if(|w| w.session == session) {
            waiting.candidates.into_iter().for_each(|c| inbox.put(c));
        }
        talk.current = Some((session, inbox));
        Talking {
            direct: self.clone(),
            transfer,
            session,
        }
    }

    /// Sends signals to the other device. None are kept: without an event connection there's no use
    /// in them.
    fn pass_on(self: &Arc<Self>, from: Id, to: Id, transfer: Id, mut signals: Signals) {
        let direct = self.clone();
        tokio::spawn(async move {
            while let Some(signal) = signals.next().await {
                direct.say(from, to, transfer, signal);
            }
        });
    }

    fn say(&self, from: Id, to: Id, transfer_id: Id, signal: Signal) {
        #[derive(Serialize)]
        struct Event {
            r#type: &'static str,
            #[serde(flatten)]
            envelope: Envelope,
        }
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
        if let Some(out) = &lock(&self.state).out {
            // It isn't kept for the next event connection either.
            let _ = out.send(event);
        }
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
        let mut state = lock(&self.direct.state);
        if let Some(talk) = state.talks.get_mut(&self.transfer) {
            talk.news = None;
            if talk.is_over() {
                state.talks.remove(&self.transfer);
            }
        }
    }
}

/// Signals of a transfer's attempt are passed on to it for as long as this is kept.
pub(crate) struct Talking {
    direct: Arc<Direct>,
    transfer: Id,
    session: Id,
}

impl Drop for Talking {
    fn drop(&mut self) {
        let mut state = lock(&self.direct.state);
        if let Some(talk) = state.talks.get_mut(&self.transfer) {
            // A newer attempt may have taken its place.
            talk.current
                .take_if(|(session, _)| *session == self.session);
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
/// it, their limit allows it, and the other one is trusted.
pub(crate) fn may_go_on(core: &Core, session: &Session, other: &Id, way: Direction) -> bool {
    let settings = core.settings();
    let limit = match way {
        Direction::Outgoing => settings.limits.up,
        Direction::Incoming => settings.limits.down,
    };
    settings.direct
        && limit.is_none_or(|limit| limit >= LOWEST_DIRECT_LIMIT)
        && session.trusts(other)
}

/// Whether the other device takes direct connections, as far as this one knows.
pub(crate) fn takes_direct(session: &Session, other: &Id) -> bool {
    let device = session.device(other);
    device.is_some_and(|device| device.capabilities.direct)
}

/// Whether a connection may be opened now: both are connected to the server, and everyone knows how.
pub(crate) fn may_connect(core: &Core, session: &Session, other: &Id, way: Direction) -> bool {
    may_go_on(core, session, other, way)
        && core.is_online()
        && lock(&session.direct.state).stun.is_some()
        && (way == Direction::Incoming || can_answer(session, other))
}

/// Whether a device that's there now could be reached so far.
pub(crate) fn has_hope(core: &Core, session: &Session, other: &Id) -> bool {
    let tries = {
        let state = lock(&session.direct.state);
        state.rests.get(other).map_or(0, |rest| rest.tries)
    };
    tries < TRIES && may_connect(core, session, other, Direction::Outgoing)
}

fn can_answer(session: &Session, other: &Id) -> bool {
    let known = session.known();
    let device = known.devices.iter().find(|d| d.id == *other);
    known.online.contains(other) && device.is_some_and(|d| d.capabilities.direct)
}

fn config(session: &Session) -> Config {
    let open_within = session.direct.open_within;
    if session.api.is_on_this_pc() {
        // Whoever else uses such a server is on this PC too. Nothing leaves it then.
        return Config {
            addresses: Addresses::These(vec![Ipv4Addr::LOCALHOST.into()]),
            open_within,
            ..Config::default()
        };
    }
    Config {
        open_within,
        stun: lock(&session.direct.state).stun.clone().unwrap_or_default(),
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
    let (key, attempt) = offered(session, transfer, sender, &offer)?;
    let session2 = session.clone();
    let answered = blocking(core, move |core| {
        let first_use = |session: &Id| is_first_use(core, &transfer, session);
        let (config, identity) = (config(&session2), session2.identity());
        let signal = &offer.signal;
        Ok(plop_direct::answer(
            &config, attempt, &identity, &key, signal, first_use, chunks,
        ))
    });
    let answered = answered.await;
    // The sender needn't wait for this device's own failure. Any other is no good offer's.
    if let Ok(Err(plop_direct::Error::Setup(_))) = &answered {
        let end = Signal::end(attempt.session);
        session.direct.say(session.me, sender, transfer, end);
    }
    attempted(session, attempt, sender, answered)
}

/// Tells the sender that it needn't wait for an answer. Only a good offer from a trusted device hears
/// anything at all.
pub(crate) async fn decline(
    core: &Arc<Core>,
    session: &Arc<Session>,
    transfer: Id,
    sender: Id,
    offer: Offer,
) {
    if offer.from != sender || !session.trusts(&sender) {
        return;
    }
    let Some((key, attempt)) = offered(session, transfer, sender, &offer) else {
        return;
    };
    let is_good = blocking(core, move |core| {
        let checked = plop_direct::check_offer(&attempt, &key, &offer.signal);
        Ok(checked.is_ok() && is_first_use(core, &transfer, &attempt.session))
    });
    if is_good.await.is_ok_and(|is_good| is_good) {
        let end = Signal::end(attempt.session);
        session.direct.say(session.me, sender, transfer, end);
    }
}

/// The key an offer must be signed with, and the attempt it must be for.
fn offered(
    session: &Session,
    transfer: Id,
    sender: Id,
    offer: &Offer,
) -> Option<(PublicKey, Attempt)> {
    let attempt = Attempt {
        account: session.account,
        transfer,
        session: offer.signal.session,
        sender,
        destination: session.me,
    };
    Some((session.device(&sender)?.keys.sign_pub, attempt))
}

/// Records that a transfer has used a session, and says whether it's the first time.
fn is_first_use(core: &Core, transfer: &Id, session: &Id) -> bool {
    let used = core.store.use_session(transfer, session);
    used.unwrap_or_else(|error| {
        tracing::warn!(err = %error.for_log(), "an offer couldn't be recorded");
        false
    })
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
    let talking = direct.begin(transfer, attempt.session, opening.inbox());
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

    #[test]
    fn what_can_only_go_directly_rests_less() {
        let direct = Direct::new(Duration::from_secs(5));
        let device = Id::random();
        let begun = Instant::now();
        assert_eq!(direct.rests_until(&device, true), None);
        for _ in 0..8 {
            direct.failed(&Timing::default(), device, Duration::ZERO);
        }
        let rests = |only| direct.rests_until(&device, only).unwrap() - begun;
        assert!(rests(false) >= Duration::from_secs(600));
        assert!(rests(true) < Duration::from_secs(150));
        direct.try_again(&device);
        assert_eq!(direct.rests_until(&device, false), None);
    }

    struct Sender {
        direct: Arc<Direct>,
        me: Id,
    }

    impl Sender {
        fn new() -> Self {
            Self {
                direct: Direct::new(Duration::from_secs(5)),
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
        assert_eq!(lock(&sender.direct.state).talks.len(), MOST_WAITING + 1);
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
        let waiting = &lock(&sender.direct.state).talks[&transfer].waiting;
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
    async fn a_newer_attempt_takes_the_place_of_the_one_before() {
        let sender = Sender::new();
        let transfer = Id::random();
        let offers = sender.direct.listen(transfer);
        let session = sender.offers(transfer, "first");
        assert_eq!(next(&offers).as_deref(), Some("first"));
        let (opening, _signals) = unanswered();
        let begin = |session| sender.direct.begin(transfer, session, opening.inbox());
        let first = begin(session);

        let session = sender.offers(transfer, "second");
        assert_eq!(next(&offers).as_deref(), Some("second"));
        let second = begin(session);
        drop(first);
        let current = |direct: &Direct| {
            let current = &lock(&direct.state).talks[&transfer].current;
            current.as_ref().map(|(session, _)| *session)
        };
        assert_eq!(current(&sender.direct), Some(session));
        drop(second);
        assert_eq!(current(&sender.direct), None);
    }
}
