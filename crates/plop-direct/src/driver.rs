//! Runs one connection in a task of its own: its sockets, its timers and the WebRTC peer, which
//! does no input or output itself.

use std::collections::HashSet;
use std::future::poll_fn;
use std::net::{IpAddr, SocketAddr, UdpSocket as StdSocket};
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use bytes::BytesMut;
use plop_protocol::{
    Attempt, Id, Identity, PublicKey, device_id, sign_answer, sign_offer, verify_answer,
    verify_offer,
};
use rtc::data_channel::RTCDataChannelId;
use rtc::ice::mdns::MulticastDnsMode;
use rtc::peer_connection::configuration::RTCConfigurationBuilder;
use rtc::peer_connection::configuration::setting_engine::SettingEngineBuilder;
use rtc::peer_connection::event::{RTCDataChannelEvent, RTCPeerConnectionEvent};
use rtc::peer_connection::message::RTCMessage;
use rtc::peer_connection::sdp::RTCSessionDescription;
use rtc::peer_connection::state::RTCPeerConnectionState;
use rtc::peer_connection::transport::RTCIceCandidateInit;
use rtc::peer_connection::{RTCPeerConnection, RTCPeerConnectionBuilder};
use rtc::sansio::Protocol;
use rtc::shared::{TaggedBytesMut, TransportContext, TransportProtocol};
use serde_json::{Value, json};
use tokio::net::{UdpSocket, lookup_host};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::sleep_until;

use crate::addresses::{Candidate, Host, priority, split_description, write_candidate};
use crate::message::{Message, PART_HEADER};
use crate::receiver::{self, Part};
use crate::sender::{self, Command};
use crate::stun::{Stun, server_addresses};
use crate::{
    CHANNEL, Config, Error, Gots, Inbox, Incoming, LONGEST_MESSAGE, Line, Opening, Outgoing,
    Signal, SignalKind, Signals, State, Stored, UNSENT,
};

/// What the other side may send before this one has taken it.
const WINDOW: u32 = 4 << 20;
const SOCKET_BUFFER: usize = 4 << 20;
/// Messages waiting between a handle and the task.
const QUEUED: usize = 8;
/// Packets read before anything is sent again, so neither direction waits for the other.
const PACKETS_AT_ONCE: usize = 64;
const MOST_CANDIDATES: usize = 32;
const MOST_NAMES: usize = 4;
/// Packets alone don't prove for longer than this that the other device is still there.
const UNCHECKED: Duration = Duration::from_secs(25);
/// A task that runs this much later than it wanted to was held up by the computer.
const HELD_UP: Duration = Duration::from_secs(1);
/// Too little room for a message to be worth it.
const SHORTEST_MESSAGE: usize = 1 << 10;

/// How long to wait for the other side.
#[derive(Clone, Copy)]
pub(crate) struct Times {
    /// Without a sign of life for this long, a connection is broken.
    pub silence: Duration,
    /// The last messages may take this long to arrive when a connection ends.
    pub last_words: Duration,
    /// A destination that neither takes nor confirms anything for this long gets no more.
    pub patience: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            silence: Duration::from_secs(5),
            last_words: Duration::from_secs(1),
            patience: Duration::from_secs(30),
        }
    }
}

/// What a connection is started with.
#[derive(Clone, Copy)]
pub(crate) struct Settings<'a> {
    pub config: &'a Config,
    pub times: Times,
}

enum Side {
    Sender {
        rules: sender::Rules,
        attempt: Attempt,
        destination: PublicKey,
        offer_sdp: String,
    },
    Destination {
        rules: receiver::Rules,
        parts: mpsc::Sender<Part>,
    },
}

/// What was looked up for a connection that's still opening.
enum Found {
    Device(Candidate, Vec<SocketAddr>),
    StunServer(Vec<SocketAddr>),
}

struct Driver {
    session: Id,
    peer: RTCPeerConnection,
    side: Side,
    channel: Option<RTCDataChannelId>,
    channel_open: bool,
    /// The connection is gone, but what arrived before is still taken.
    lost: bool,
    /// The other side didn't prove lately that it's still there.
    unchecked: bool,
    /// When a packet last came.
    heard: Instant,
    /// When the task wanted to go on at the latest.
    wake: Instant,
    /// The other side's description was checked and set.
    described: bool,
    sockets: Vec<(SocketAddr, UdpSocket)>,
    packet: Box<[u8]>,
    /// Candidates that came before the description they belong to was checked.
    held: Vec<Candidate>,
    candidates: HashSet<SocketAddr>,
    names: usize,
    loopback: bool,
    stun: Stun,
    lookups: JoinSet<Found>,
    times: Times,
    deadline: Instant,
    /// Until when the last messages may arrive, and why it's leaving.
    leaving: Option<(Instant, Error)>,
    end: Arc<Notify>,
    /// Where to look first for packets, so every socket has its turn.
    turn: usize,
    commands: mpsc::Receiver<Command>,
    inbox: mpsc::Receiver<Signal>,
    signals: mpsc::UnboundedSender<Signal>,
    /// The last field, so it's dropped last: whoever waited for the end finds everything closed.
    state: watch::Sender<State>,
}

/// What a connection begins with, on either side.
struct Start {
    peer: RTCPeerConnection,
    sockets: Vec<(SocketAddr, UdpSocket)>,
}

/// What both handles of a connection are made of.
struct Handles {
    line: Line,
    inbox: Inbox,
    signals: Signals,
    commands: mpsc::Sender<Command>,
}

fn setup(what: &str) -> impl Fn(rtc::shared::error::Error) -> Error {
    move |e| Error::Setup(format!("{what}: {e}"))
}

fn unreadable(what: &'static str) -> impl Fn(rtc::shared::error::Error) -> Error {
    move |e| {
        tracing::debug!(error = %e, what, "a session description was refused");
        Error::Violation(what)
    }
}

pub(crate) fn offer(
    settings: Settings<'_>,
    attempt: Attempt,
    sender: &Identity,
    destination: PublicKey,
    chunks: u32,
) -> Result<(Opening<(Outgoing, Gots)>, Signals), Error> {
    if sender.device_id() != attempt.sender || device_id(&destination) != attempt.destination {
        return Err(Error::Refused(plop_protocol::Error::WrongDevice));
    }
    let mut start = Start::new(settings)?;
    let failed = setup("an offer can't be made");
    let channel = start.peer.create_data_channel(CHANNEL, None);
    let channel = channel.map_err(&failed)?.id();
    let description = start.peer.create_offer(None).map_err(&failed)?;
    let sdp = description.sdp.clone();
    let set = start
        .peer
        .set_local_description(Instant::now(), description);
    set.map_err(&failed)?;

    let signal = Signal {
        session: attempt.session,
        kind: SignalKind::Offer,
        sig: Some(sign_offer(sender, &attempt, &sdp)),
        data: Value::String(sdp.clone()),
    };
    let (rules, have, room, gots) = sender::Rules::new(chunks);
    let side = Side::Sender {
        rules,
        attempt,
        destination,
        offer_sdp: sdp,
    };
    let handles = Driver::start(
        settings,
        start,
        attempt.session,
        side,
        Some(channel),
        signal,
    )?;
    let line = handles.line;
    let outgoing = Outgoing {
        commands: handles.commands,
        have,
        room,
        line: line.clone(),
        torn: false,
    };
    let gots = Gots {
        gots,
        line: line.clone(),
    };
    let opening = Opening {
        end: (outgoing, gots),
        inbox: handles.inbox,
        line,
    };
    Ok((opening, handles.signals))
}

/// Returns the session description of a sender's offer.
pub(crate) fn check_offer<'a>(
    attempt: &Attempt,
    sender: &PublicKey,
    offer: &'a Signal,
) -> Result<&'a str, Error> {
    let (SignalKind::Offer, Value::String(sdp), Some(sig)) = (offer.kind, &offer.data, &offer.sig)
    else {
        return Err(Error::Refused(plop_protocol::Error::Signature));
    };
    if offer.session != attempt.session {
        return Err(Error::Refused(plop_protocol::Error::Signature));
    }
    verify_offer(attempt, sender, sdp, sig).map_err(Error::Refused)?;
    Ok(sdp)
}

pub(crate) fn answer(
    settings: Settings<'_>,
    attempt: Attempt,
    destination: &Identity,
    sender: &PublicKey,
    offer: &Signal,
    first_use: impl FnOnce(&Id) -> bool,
    rules: receiver::Rules,
) -> Result<(Opening<(Incoming, Stored)>, Signals), Error> {
    if destination.device_id() != attempt.destination {
        return Err(Error::Refused(plop_protocol::Error::WrongDevice));
    }
    let offer_sdp = check_offer(&attempt, sender, offer)?;

    // The offer is the sender's from here on.
    if !first_use(&attempt.session) {
        return Err(Error::UsedBefore);
    }
    let (description, ways) = split_description(offer_sdp)?;
    let mut start = Start::new(settings)?;
    let unusable = unreadable("an offer that can't be read");
    let description = RTCSessionDescription::offer(description).map_err(&unusable)?;
    let set = start
        .peer
        .set_remote_description(Instant::now(), description);
    set.map_err(unusable)?;
    let failed = setup("an answer can't be made");
    let description = start.peer.create_answer(None).map_err(&failed)?;
    let sdp = description.sdp.clone();
    let set = start
        .peer
        .set_local_description(Instant::now(), description);
    set.map_err(&failed)?;

    let signal = Signal {
        session: attempt.session,
        kind: SignalKind::Answer,
        sig: Some(sign_answer(destination, &attempt, offer_sdp, &sdp)),
        data: Value::String(sdp),
    };
    let (parts, arriving) = mpsc::channel(QUEUED);
    let side = Side::Destination { rules, parts };
    let handles = Driver::start(settings, start, attempt.session, side, None, signal)?;
    for way in ways {
        handles.inbox.put(Signal {
            session: attempt.session,
            kind: SignalKind::Candidate,
            data: json!({ "candidate": way }),
            sig: None,
        });
    }
    let line = handles.line;
    let incoming = Incoming {
        parts: arriving,
        line: line.clone(),
        sealed: Vec::new(),
    };
    let stored = Stored {
        commands: handles.commands,
        line: line.clone(),
    };
    let opening = Opening {
        end: (incoming, stored),
        inbox: handles.inbox,
        line,
    };
    Ok((opening, handles.signals))
}

impl Start {
    fn new(settings: Settings<'_>) -> Result<Self, Error> {
        let Settings { config, times } = settings;
        let sockets = bind(&config.addresses.list()?)?;
        let ms = Duration::from_millis;
        // The peer's own search for `.local` names would open port 5353, which makes Windows ask
        // the person about its firewall. Windows itself looks them up instead.
        let settings = SettingEngineBuilder::default()
            .with_multicast_dns_mode(MulticastDnsMode::Disabled)
            .with_include_loopback_candidate(true)
            .with_ice_timeouts(Some(times.silence), Some(UNCHECKED), Some(ms(2000)))
            .with_srflx_acceptance_min_wait(Some(ms(300)))
            .with_prflx_acceptance_min_wait(Some(ms(200)))
            .with_sctp_max_receive_buffer_size(WINDOW)
            // Without it, a lost packet at the end of a burst costs a second.
            .with_sctp_rack_tlp(true)
            .build();
        let peer = RTCPeerConnectionBuilder::new()
            .with_configuration(RTCConfigurationBuilder::new().build())
            .with_setting_engine(settings)
            .build(Instant::now())
            .map_err(setup("the connection can't be prepared"))?;
        Ok(Self { peer, sockets })
    }
}

/// A socket for each address that lets itself be used, on a port of the system's choice: a fixed
/// one would make Windows ask the person about its firewall.
fn bind(addresses: &[IpAddr]) -> Result<Vec<(SocketAddr, UdpSocket)>, Error> {
    let open = |ip: &IpAddr| {
        let socket = StdSocket::bind((*ip, 0))?;
        socket.set_nonblocking(true)?;
        let options = socket2::SockRef::from(&socket);
        options.set_recv_buffer_size(SOCKET_BUFFER)?;
        options.set_send_buffer_size(SOCKET_BUFFER)?;
        Ok((socket.local_addr()?, UdpSocket::from_std(socket)?))
    };
    let mut problem = std::io::Error::other("no network adapter is connected");
    let mut sockets = Vec::new();
    for ip in addresses {
        match open(ip) {
            Ok(socket) => sockets.push(socket),
            Err(e) => problem = e,
        }
    }
    if sockets.is_empty() {
        return Err(Error::Setup(format!("no address can be used: {problem}")));
    }
    Ok(sockets)
}

impl Driver {
    /// Sends the first signals and starts the connection's task.
    fn start(
        settings: Settings<'_>,
        start: Start,
        session: Id,
        side: Side,
        channel: Option<RTCDataChannelId>,
        description: Signal,
    ) -> Result<Handles, Error> {
        let Settings { config, times } = settings;
        let (commands, commanded) = mpsc::channel(QUEUED);
        let (inbox, received) = mpsc::channel(2 * MOST_CANDIDATES);
        let (signals, sent) = mpsc::unbounded_channel();
        let (state, states) = watch::channel(State::Opening);
        let end = Arc::new(Notify::new());
        let mut driver = Self {
            session,
            peer: start.peer,
            side,
            channel,
            channel_open: false,
            lost: false,
            unchecked: false,
            heard: Instant::now(),
            wake: Instant::now(),
            described: channel.is_none(),
            loopback: start.sockets.iter().any(|(at, _)| at.ip().is_loopback()),
            sockets: start.sockets,
            packet: vec![0; 64 << 10].into(),
            held: Vec::new(),
            candidates: HashSet::new(),
            names: 0,
            stun: Stun::default(),
            lookups: JoinSet::new(),
            times,
            deadline: Instant::now() + config.open_within,
            leaving: None,
            end: end.clone(),
            turn: 0,
            commands: commanded,
            inbox: received,
            signals,
            state,
        };
        driver.signal(description);
        for place in 0..driver.sockets.len() {
            let address = driver.sockets[place].0;
            let line = write_candidate(address, priority("host", place), "host");
            let added = driver
                .peer
                .add_local_candidate(candidate_init(line.clone()));
            added.map_err(setup("an address can't be used"))?;
            driver.tell_candidate(line);
        }
        for server in server_addresses(&config.stun) {
            driver
                .lookups
                .spawn(async move { Found::StunServer(look_up(server).await) });
        }
        tokio::spawn(driver.run());
        Ok(Handles {
            line: Line { state: states, end },
            inbox: Inbox(inbox),
            signals: Signals(sent),
            commands,
        })
    }

    fn signal(&self, signal: Signal) {
        // Nobody listens anymore when the attempt was given up.
        let _ = self.signals.send(signal);
    }

    fn tell_candidate(&self, line: String) {
        self.signal(Signal {
            session: self.session,
            kind: SignalKind::Candidate,
            data: json!({ "candidate": line, "sdpMid": "0", "sdpMLineIndex": 0 }),
            sig: None,
        });
    }

    async fn run(mut self) {
        let why = loop {
            match self.step().await {
                Ok(()) => {}
                // The other side may hang up as soon as it hears the goodbye.
                Err(why) => break self.leaving.take().map_or(why, |(_, why)| why),
            }
        };
        let opened = matches!(*self.state.borrow(), State::Open { .. });
        tracing::debug!(%why, opened, "a direct connection is over");
        self.state.send_replace(State::Over(why));
        self.commands.close();
        if !opened {
            self.signal(Signal::end(self.session));
        }
        // Tells the other side at once, which would otherwise wait for a sign of life.
        if let Err(e) = self.peer.close() {
            tracing::debug!(error = %e, "a direct connection didn't close cleanly");
        }
        self.send_packets().await;
    }

    fn is_open(&self) -> bool {
        matches!(*self.state.borrow(), State::Open { .. })
    }

    /// Does everything there is to do, then waits for the next thing to happen.
    async fn step(&mut self) -> Result<(), Error> {
        let now = Instant::now();
        if !self.lost
            && self.peer.poll_timeout().is_some_and(|due| due <= now)
            && let Err(e) = self.peer.handle_timeout(now)
        {
            tracing::debug!(error = %e, "a direct connection can't go on");
            self.lost = true;
        }
        self.take_events()?;
        if now > self.wake + HELD_UP {
            // It couldn't hear anything itself.
            self.heard = now;
        }
        if self.unchecked && now >= self.heard + self.times.silence {
            self.lost = true;
        }
        let full = self.take_messages()?;
        if self.lost {
            if full {
                // Nothing can be said anymore, but the app still gets what arrived.
                self.commands.close();
                wait_for_place(self.parts()).await;
                return Ok(());
            }
            return Err(if self.is_open() {
                Error::Broken
            } else {
                Error::NotOpened
            });
        }
        self.send_packets().await;

        let unsent = self.outstanding();
        if let Some((until, why)) = &self.leaving
            && (unsent == 0 || now >= *until)
        {
            return Err(why.clone());
        }
        let open = self.is_open();
        if !open && now >= self.deadline {
            return Err(Error::NotOpened);
        }
        if !open {
            for (from, server, question) in self.stun.due(now) {
                send(&self.sockets, from, server, &question).await;
            }
        }

        let give_up = match &mut self.side {
            Side::Sender { rules, .. } if open && self.leaving.is_none() => rules
                .quiet_since(now, unsent)
                .map(|since| since + self.times.patience),
            _ => None,
        };
        if give_up.is_some_and(|at| now >= at) {
            return self.leave(Error::Stalled);
        }

        // A timer that's still due must not keep the task from everything else.
        let soon = now + Duration::from_millis(1);
        let peer_due = self.peer.poll_timeout().map(|due| due.max(soon));
        let own_due = if open {
            let leaving = self.leaving.as_ref().map(|(until, _)| *until);
            leaving.or(give_up)
        } else {
            [Some(self.deadline), self.stun.next()]
                .into_iter()
                .flatten()
                .min()
        };
        let silent = self.unchecked.then(|| self.heard + self.times.silence);
        let wake = [peer_due, own_due, silent].into_iter().flatten().min();
        let wake = wake.unwrap_or(now + self.times.silence);
        self.wake = wake;
        let room = open && self.leaving.is_none() && self.has_room();
        let parts = self.parts();

        tokio::select! {
            place = readable(&self.sockets, self.turn) => self.read_packets(place),
            () = sleep_until(wake.into()) => Ok(()),
            Some(command) = self.commands.recv(), if room => self.obey(command),
            // Its place is given back at once, for the next round.
            _ = wait_for_place(parts), if full => Ok(()),
            Some(signal) = self.inbox.recv(), if !open => self.take_signal(signal),
            Some(found) = self.lookups.join_next(), if !open => {
                if let Ok(found) = found { self.take_found(found); }
                Ok(())
            }
            () = self.end.notified(), if self.leaving.is_none() => self.leave(Error::Ended),
            () = self.state.closed(), if self.leaving.is_none() => self.leave(Error::Ended),
        }
    }

    fn outstanding(&mut self) -> usize {
        let channel = self.channel.and_then(|id| self.peer.data_channel(id));
        channel.map_or(0, |channel| channel.outstanding_bytes())
    }

    fn has_room(&mut self) -> bool {
        // What waits in the queue counts as unsent too.
        self.outstanding() + (QUEUED + 1) * LONGEST_MESSAGE <= UNSENT
    }

    fn parts(&self) -> Option<mpsc::Sender<Part>> {
        match &self.side {
            Side::Destination { parts, .. } => Some(parts.clone()),
            Side::Sender { .. } => None,
        }
    }

    /// Sends what was still waiting and says goodbye. The connection is over once it arrived.
    fn leave(&mut self, why: Error) -> Result<(), Error> {
        if !self.is_open() {
            return Err(why);
        }
        while let Ok(command) = self.commands.try_recv() {
            self.obey(command)?;
        }
        self.leaving = Some((Instant::now() + self.times.last_words, why));
        self.say(Message::End.write())
    }

    fn obey(&mut self, command: Command) -> Result<(), Error> {
        match (command, &mut self.side) {
            (
                Command::Part {
                    chunk,
                    total,
                    last,
                    message,
                },
                Side::Sender { rules, .. },
            ) => {
                rules.sent(chunk, total, last);
                self.say(message)
            }
            (Command::Got(chunk), Side::Destination { rules, .. }) => {
                if rules.confirm(chunk) {
                    self.say(Message::Got(chunk).write())?;
                }
                Ok(())
            }
            _ => unreachable!("each side's handles only send its own commands"),
        }
    }

    fn say(&mut self, message: BytesMut) -> Result<(), Error> {
        let channel = self.channel.and_then(|id| self.peer.data_channel(id));
        let mut channel = channel.ok_or(Error::Broken)?;
        let sent = channel.send(Instant::now(), message);
        sent.map_err(|e| {
            tracing::debug!(error = %e, "a direct connection takes no more messages");
            Error::Broken
        })
    }

    fn take_events(&mut self) -> Result<(), Error> {
        while let Some(event) = self.peer.poll_event() {
            match event {
                RTCPeerConnectionEvent::OnConnectionStateChangeEvent(state) => match state {
                    RTCPeerConnectionState::Connected => self.unchecked = false,
                    RTCPeerConnectionState::Disconnected => self.unchecked = true,
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed => {
                        self.lost = true;
                    }
                    _ => {}
                },
                RTCPeerConnectionEvent::OnDataChannel(event) => self.take_channel_event(event)?,
                _ => {}
            }
        }
        Ok(())
    }

    fn take_channel_event(&mut self, event: RTCDataChannelEvent) -> Result<(), Error> {
        match event {
            RTCDataChannelEvent::OnOpen(id) => {
                if self.channel.is_some_and(|known| known != id) || self.channel_open {
                    return Err(Error::Violation("another channel"));
                }
                let channel = self.peer.data_channel(id).ok_or(Error::Broken)?;
                let reliable = channel.ordered()
                    && channel.max_retransmits().is_none()
                    && channel.max_packet_life_time().is_none();
                if channel.label() != CHANNEL || !reliable {
                    return Err(Error::Violation("a channel of another kind"));
                }
                self.channel = Some(id);
                self.channel_open = true;
                if let Side::Destination { rules, .. } = &mut self.side {
                    let have = rules.chunks.have.clone();
                    let longest = self.longest_message()?;
                    for message in Message::have(&have, longest) {
                        self.say(message.write())?;
                    }
                }
                self.open_if_ready()
            }
            RTCDataChannelEvent::OnClose(_) | RTCDataChannelEvent::OnClosing(_) => {
                self.lost = true;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn longest_message(&mut self) -> Result<usize, Error> {
        let theirs = self.peer.sctp().and_then(|sctp| sctp.max_message_size());
        let theirs = theirs.map_or(LONGEST_MESSAGE, |size| size as usize);
        if theirs < SHORTEST_MESSAGE {
            return Err(Error::Violation("a limit too small for any chunk"));
        }
        Ok(theirs.min(LONGEST_MESSAGE))
    }

    /// The sender first has to hear what the destination has.
    fn open_if_ready(&mut self) -> Result<(), Error> {
        let heard = match &self.side {
            Side::Sender { rules, .. } => rules.have_heard,
            Side::Destination { .. } => true,
        };
        if self.channel_open && heard && matches!(*self.state.borrow(), State::Opening) {
            let longest = self.longest_message()?;
            debug_assert!(longest > PART_HEADER);
            self.state.send_replace(State::Open { longest });
        }
        Ok(())
    }

    /// Takes the messages that arrived, as long as there's a place for them. What isn't taken keeps
    /// the sender waiting. Says whether there was no place.
    fn take_messages(&mut self) -> Result<bool, Error> {
        loop {
            let place = match &self.side {
                Side::Sender { .. } => None,
                Side::Destination { parts, .. } => match parts.clone().try_reserve_owned() {
                    Ok(place) => Some(place),
                    Err(mpsc::error::TrySendError::Full(_)) => return Ok(true),
                    // The app reads no more, but may still confirm what it has.
                    Err(mpsc::error::TrySendError::Closed(_)) => return Ok(false),
                },
            };
            let Some(message) = self.peer.poll_read() else {
                return Ok(false);
            };
            let RTCMessage::DataChannelMessage(id, message) = message.message else {
                return Err(Error::Violation("something that isn't on a channel"));
            };
            if self.channel != Some(id) || message.is_string || message.data.len() > LONGEST_MESSAGE
            {
                return Err(Error::Violation(
                    "a message that isn't one of the protocol's",
                ));
            }
            let message = Message::read(message.data.freeze())?;
            match &mut self.side {
                Side::Sender { rules, .. } => rules.hear(message)?,
                Side::Destination { rules, .. } => {
                    let part = rules.hear(message)?;
                    let again = (part.last && !part.is_new).then_some(part.chunk);
                    place.expect("reserved above for this side").send(part);
                    if let Some(chunk) = again
                        && !self.lost
                    {
                        self.say(Message::Got(chunk).write())?;
                    }
                }
            }
            self.open_if_ready()?;
        }
    }

    async fn send_packets(&mut self) {
        while let Some(packet) = self.peer.poll_write() {
            let (from, to) = (packet.transport.local_addr, packet.transport.peer_addr);
            send(&self.sockets, from, to, &packet.message).await;
        }
    }

    fn read_packets(&mut self, place: usize) -> Result<(), Error> {
        self.turn = place + 1;
        for _ in 0..PACKETS_AT_ONCE {
            let (at, socket) = &self.sockets[place];
            let (size, from) = match socket.try_recv_from(&mut self.packet) {
                Ok(read) => read,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                // About an earlier packet, which found nobody or took too long.
                Err(e) if !is_final(&e) => {
                    tracing::trace!(error = %e, "a packet didn't arrive");
                    continue;
                }
                Err(e) => {
                    tracing::debug!(error = %e, "an address can't be used anymore");
                    self.sockets.remove(place);
                    return if self.sockets.is_empty() {
                        Err(Error::Broken)
                    } else {
                        Ok(())
                    };
                }
            };
            let packet = &self.packet[..size];
            if let Some((own, seen)) = self.stun.read(packet, from) {
                self.tell_seen(own, seen);
                continue;
            }
            self.heard = Instant::now();
            let transport = TransportContext {
                local_addr: *at,
                peer_addr: from,
                ecn: None,
                transport_protocol: TransportProtocol::UDP,
            };
            let taken = self.peer.handle_read(TaggedBytesMut {
                now: Instant::now(),
                transport,
                message: BytesMut::from(packet),
            });
            // Anyone can send packets to this port, so a bad one means nothing.
            if let Err(e) = taken {
                tracing::trace!(error = %e, "a packet was ignored");
            }
        }
        Ok(())
    }

    /// Tells the other side the address a STUN server saw.
    fn tell_seen(&self, own: SocketAddr, seen: SocketAddr) {
        // Without a router in between it's the same one.
        if own != seen {
            let place = self.sockets.iter().position(|(at, _)| *at == own);
            let priority = priority("srflx", place.unwrap_or_default());
            self.tell_candidate(write_candidate(seen, priority, "srflx"));
        }
    }

    fn take_signal(&mut self, signal: Signal) -> Result<(), Error> {
        if signal.session != self.session {
            return Ok(());
        }
        match signal.kind {
            SignalKind::Answer => self.take_answer(&signal),
            SignalKind::Candidate => {
                if let Some(line) = signal.data["candidate"].as_str() {
                    self.take_candidate(line);
                }
                Ok(())
            }
            // The other device answers a good offer this way if it wants no connection now.
            SignalKind::End if !self.described => Err(Error::Declined),
            SignalKind::End => Err(Error::NotOpened),
            // The offer was taken when the connection began.
            SignalKind::Offer => Ok(()),
        }
    }

    fn take_answer(&mut self, signal: &Signal) -> Result<(), Error> {
        let Side::Sender {
            attempt,
            destination,
            offer_sdp,
            ..
        } = &self.side
        else {
            return Ok(());
        };
        // Only the first one counts.
        if self.described {
            return Ok(());
        }
        let (Value::String(sdp), Some(sig)) = (&signal.data, &signal.sig) else {
            return Err(Error::Refused(plop_protocol::Error::Signature));
        };
        verify_answer(attempt, destination, offer_sdp, sdp, sig).map_err(Error::Refused)?;
        let (description, ways) = split_description(sdp)?;
        let unusable = unreadable("an answer that can't be read");
        let description = RTCSessionDescription::answer(description).map_err(&unusable)?;
        let set = self
            .peer
            .set_remote_description(Instant::now(), description);
        set.map_err(unusable)?;
        self.described = true;
        for way in ways {
            self.take_candidate(way);
        }
        for candidate in std::mem::take(&mut self.held) {
            self.use_candidate(candidate);
        }
        Ok(())
    }

    fn take_candidate(&mut self, line: &str) {
        let Some(candidate) = Candidate::read(line, self.loopback) else {
            return;
        };
        if self.described {
            self.use_candidate(candidate);
        } else if self.held.len() < MOST_CANDIDATES {
            self.held.push(candidate);
        }
    }

    fn use_candidate(&mut self, candidate: Candidate) {
        match &candidate.host {
            Host::Ip(ip) => {
                let address = SocketAddr::new(*ip, candidate.port);
                self.try_address(&candidate, address);
            }
            Host::Local(name) if self.names < MOST_NAMES => {
                self.names += 1;
                let name = (name.clone(), candidate.port);
                self.lookups
                    .spawn(async move { Found::Device(candidate, look_up(name).await) });
            }
            Host::Local(_) => {}
        }
    }

    fn take_found(&mut self, found: Found) {
        match found {
            Found::Device(candidate, addresses) => {
                for address in addresses {
                    if crate::addresses::reachable(address.ip(), self.loopback) {
                        self.try_address(&candidate, address);
                    }
                }
            }
            Found::StunServer(addresses) => {
                for (at, _) in &self.sockets {
                    let same_kind = |to: &&SocketAddr| to.is_ipv4() == at.is_ipv4();
                    if let Some(server) = addresses.iter().find(same_kind) {
                        self.stun.ask(*at, *server);
                    }
                }
            }
        }
    }

    fn try_address(&mut self, candidate: &Candidate, address: SocketAddr) {
        if self.candidates.len() >= MOST_CANDIDATES || !self.candidates.insert(address) {
            return;
        }
        let line = write_candidate(address, candidate.priority, candidate.kind);
        if let Err(e) = self.peer.add_remote_candidate(candidate_init(line)) {
            tracing::debug!(error = %e, "an address of the other device can't be used");
        }
    }
}

/// Without an answer there's one way less to try. The name isn't logged: it can be a device's.
async fn look_up(host: (String, u16)) -> Vec<SocketAddr> {
    match lookup_host(host).await {
        Ok(found) => found.collect(),
        Err(e) => {
            tracing::debug!(error = %e, "a name can't be found");
            Vec::new()
        }
    }
}

fn candidate_init(candidate: String) -> RTCIceCandidateInit {
    RTCIceCandidateInit {
        candidate,
        sdp_mid: Some("0".into()),
        sdp_mline_index: Some(0),
        ..Default::default()
    }
}

/// A packet that can't be sent is one that got lost: the connection sends it again, or breaks.
async fn send(
    sockets: &[(SocketAddr, UdpSocket)],
    from: SocketAddr,
    to: SocketAddr,
    packet: &[u8],
) {
    let socket = sockets.iter().find(|(at, _)| *at == from);
    if let Some((_, socket)) = socket
        && from.is_ipv4() == to.is_ipv4()
        && let Err(e) = socket.send_to(packet, to).await
    {
        tracing::trace!(error = %e, "a packet wasn't sent");
    }
}

/// Whether a socket that fails this way is of no more use: it's closed or unbound, or its address or
/// network is gone. Anything else is about one packet, and a stranger can cause it.
fn is_final(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    const FINAL: [i32; 5] = [10022, 10038, 10049, 10050, 10058];
    #[cfg(not(windows))]
    const FINAL: [i32; 0] = [];
    error
        .raw_os_error()
        .is_some_and(|code| FINAL.contains(&code))
}

/// The first socket something arrived at, looking at this one first.
async fn readable(sockets: &[(SocketAddr, UdpSocket)], first: usize) -> usize {
    poll_fn(|cx| {
        let places = (0..sockets.len()).map(|step| (first + step) % sockets.len());
        for place in places {
            if sockets[place].1.poll_recv_ready(cx).is_ready() {
                return Poll::Ready(place);
            }
        }
        Poll::Pending
    })
    .await
}

async fn wait_for_place(parts: Option<mpsc::Sender<Part>>) {
    if let Some(parts) = parts {
        // An error means that nobody takes parts anymore, which the next round notices.
        let _ = parts.reserve().await;
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[cfg(windows)]
    #[test]
    fn only_a_dead_socket_is_given_up() {
        // Reset (an earlier packet found nobody or took too long), unreachable, too long, busy.
        for passing in [10054, 10052, 10051, 10065, 10040, 10055, 10060] {
            assert!(
                !is_final(&io::Error::from_raw_os_error(passing)),
                "{passing}"
            );
        }
        // Its network is gone, its address is, or it's no socket anymore.
        for last in [10050, 10049, 10038, 10022, 10058] {
            assert!(is_final(&io::Error::from_raw_os_error(last)), "{last}");
        }
    }

    #[tokio::test]
    async fn every_socket_has_its_turn() {
        let addresses = [[127, 0, 0, 1], [127, 0, 0, 2], [127, 0, 0, 3]].map(IpAddr::from);
        let sockets = bind(&addresses).unwrap();
        let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for (at, socket) in &sockets[..2] {
            stranger.send_to(b"junk", at).await.unwrap();
            socket.readable().await.unwrap();
        }
        assert_eq!(readable(&sockets, 0).await, 0);
        assert_eq!(readable(&sockets, 1).await, 1);
        assert_eq!(readable(&sockets, 2).await, 0);
    }
}
