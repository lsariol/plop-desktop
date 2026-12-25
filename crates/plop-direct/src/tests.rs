//! Both ends in one process, over loopback only: nothing here may reach a real network adapter.

mod link;

use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Waker};
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use plop_protocol::{Attempt, Fixed, Id, Identity, random, sign_answer, sign_offer};
use serde_json::{Value, json};

use self::link::{Link, Weather};
use crate::driver::{Settings, Times};
use crate::sender::Command;
use crate::*;

type SenderEnd = (Outgoing, Gots);
type DestinationEnd = (Incoming, Stored);

const PIECE: u64 = 4 << 20;
const CHUNKS: u32 = 40;

fn id() -> Id {
    Fixed(random())
}

/// Long enough for the slowest computer. What's tested never waits for it.
const TIMES: Times = Times {
    silence: Duration::from_secs(120),
    last_words: Duration::from_secs(120),
    patience: Duration::from_secs(120),
};

fn chunks(have: Vec<Range>) -> Chunks {
    Chunks {
        have,
        piece_size: Box::new(|chunk| (chunk < CHUNKS).then_some(PIECE)),
    }
}

struct Pair {
    times: Times,
    attempt: Attempt,
    sender: Identity,
    destination: Identity,
}

impl Pair {
    fn new() -> Self {
        let (sender, destination) = (Identity::generate(), Identity::generate());
        let attempt = Attempt {
            account: id(),
            transfer: id(),
            session: id(),
            sender: sender.device_id(),
            destination: destination.device_id(),
        };
        Self {
            times: TIMES,
            attempt,
            sender,
            destination,
        }
    }

    fn offer(&self) -> (Opening<SenderEnd>, Signals) {
        self.offer_with(&config())
    }

    fn offer_with(&self, config: &Config) -> (Opening<SenderEnd>, Signals) {
        let key = self.destination.sign_pub();
        let settings = Settings {
            config,
            times: self.times,
        };
        driver::offer(settings, self.attempt, &self.sender, key, CHUNKS).unwrap()
    }

    fn answer(&self, offer: &Signal) -> Result<(Opening<DestinationEnd>, Signals), Error> {
        self.answer_with(&config(), offer, vec![])
    }

    fn answer_with(
        &self,
        config: &Config,
        offer: &Signal,
        have: Vec<Range>,
    ) -> Result<(Opening<DestinationEnd>, Signals), Error> {
        let settings = Settings {
            config,
            times: self.times,
        };
        let (me, key) = (&self.destination, self.sender.sign_pub());
        let rules = receiver::Rules::new(chunks(have));
        driver::answer(settings, self.attempt, me, &key, offer, |_| true, rules)
    }
}

fn at(ip: impl Into<IpAddr>) -> Config {
    Config {
        addresses: Addresses::These(vec![ip.into()]),
        // Long enough for the slowest computer. What's tested never waits for it.
        open_within: Duration::from_secs(120),
        ..Config::default()
    }
}

fn config() -> Config {
    at(Ipv4Addr::LOCALHOST)
}

/// Passes signals on as the server does, with the addresses behind the link if there's one.
fn pass_on(mut signals: Signals, inbox: Inbox, link: Option<(Arc<Link>, usize)>) {
    tokio::spawn(async move {
        while let Some(mut signal) = signals.next().await {
            if let (Some((link, end)), SignalKind::Candidate) = (&link, signal.kind) {
                let line = signal.data["candidate"].as_str().unwrap().to_owned();
                let words: Vec<&str> = line.split(' ').collect();
                let real = SocketAddr::new(words[4].parse().unwrap(), words[5].parse().unwrap());
                let hidden = link.hide(*end, real).port();
                signal.data["candidate"] =
                    json!(line.replace(&format!(" {} ", real.port()), &format!(" {hidden} ")));
            }
            inbox.put(signal);
        }
    });
}

async fn connect_with(
    config: &Config,
    have: Vec<Range>,
    link: Option<Arc<Link>>,
) -> (Result<SenderEnd, Error>, Result<DestinationEnd, Error>) {
    connect_pair(Pair::new(), config, have, link).await
}

async fn connect_pair(
    pair: Pair,
    config: &Config,
    have: Vec<Range>,
    link: Option<Arc<Link>>,
) -> (Result<SenderEnd, Error>, Result<DestinationEnd, Error>) {
    let (sender, mut from_sender) = pair.offer_with(config);
    let offer = from_sender.next().await.unwrap();
    let (destination, from_destination) = pair.answer_with(config, &offer, have).unwrap();
    let ends = |end| link.clone().map(|link| (link, end));
    pass_on(from_sender, destination.inbox(), ends(0));
    pass_on(from_destination, sender.inbox(), ends(1));
    tokio::join!(sender.opened(), destination.opened())
}

async fn connect() -> (SenderEnd, DestinationEnd) {
    let (sender, destination) = connect_with(&config(), vec![], None).await;
    (sender.unwrap(), destination.unwrap())
}

/// A sealed chunk whose bytes tell where they belong.
fn sealed(chunk: u32, size: usize) -> Bytes {
    let mut random = fastrand::Rng::with_seed(chunk.into());
    (0..size).map(|_| random.u8(..)).collect()
}

async fn send(outgoing: &mut Outgoing, chunk: u32, size: usize) -> Result<(), Error> {
    let mut parts = outgoing.begin(chunk, sealed(chunk, size)).await?;
    while parts.next_size().is_some() {
        parts.send_next().await?;
    }
    Ok(())
}

async fn receive(incoming: &mut Incoming) -> Result<Option<Chunk>, Error> {
    loop {
        match incoming.next().await? {
            Some(Arrived { chunk: None, .. }) => {}
            Some(Arrived { chunk, .. }) => return Ok(chunk),
            None => return Ok(None),
        }
    }
}

fn is_pending(future: impl Future) -> bool {
    let mut cx = Context::from_waker(Waker::noop());
    pin!(future).poll(&mut cx).is_pending()
}

async fn deliver(sender: SenderEnd, destination: DestinationEnd, sizes: Vec<(u32, usize)>) {
    let ((mut outgoing, mut gots), (mut incoming, stored)) = (sender, destination);
    let expected = sizes.clone();
    let sending = tokio::spawn(async move {
        for (chunk, size) in &sizes {
            send(&mut outgoing, *chunk, *size).await.unwrap();
        }
        for (chunk, _) in &sizes {
            assert_eq!(gots.next().await.unwrap(), *chunk);
        }
        outgoing.close().await;
        gots.next().await
    });
    for (number, size) in expected {
        let chunk = receive(&mut incoming).await.unwrap().unwrap();
        assert!(chunk.number == number && chunk.sealed == sealed(number, size));
        stored.got(number).await.unwrap();
    }
    assert!(receive(&mut incoming).await.unwrap().is_none());
    assert_eq!(sending.await.unwrap(), Err(Error::Ended));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunks_of_every_size_arrive_whole() {
    let (sender, destination) = connect().await;
    let part = LONGEST_MESSAGE - 13;
    let mut sizes = vec![
        1,
        29,
        part - 1,
        part,
        part + 1,
        3 * part,
        PIECE as usize + 29,
    ];
    sizes.extend([1000; 20]);
    deliver(sender, destination, (0..).zip(sizes).collect()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn it_works_over_ipv6() {
    let (sender, destination) = connect_with(&at(Ipv6Addr::LOCALHOST), vec![], None).await;
    deliver(sender.unwrap(), destination.unwrap(), vec![(3, 100_000)]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_line_only_slows_it_down() {
    let weather = Weather {
        delay: Duration::from_millis(5),
        lost: 20,
        late: 20,
    };
    let link = Arc::new(Link::new(weather).await);
    let (sender, destination) = connect_with(&config(), vec![], Some(link)).await;
    let sizes = (0..10).map(|chunk| (chunk, 50_000)).collect();
    deliver(sender.unwrap(), destination.unwrap(), sizes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sender_knows_what_the_destination_has() {
    let have = vec![(0, 2), (39, 39)];
    let (sender, destination) = connect_with(&config(), have, None).await;
    let (outgoing, _gots) = sender.unwrap();
    let has: Vec<_> = (0..50).filter(|chunk| outgoing.has(*chunk)).collect();
    assert_eq!(has, [0, 1, 2, 39]);
    drop(destination);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_line_breaks_both_ends() {
    let link = Arc::new(Link::new(Weather::default()).await);
    let mut pair = Pair::new();
    pair.times.silence = Times::default().silence;
    let (sender, destination) = connect_pair(pair, &config(), vec![], Some(link.clone())).await;
    let ((mut outgoing, mut gots), (mut incoming, _stored)) =
        (sender.unwrap(), destination.unwrap());
    send(&mut outgoing, 0, 1000).await.unwrap();
    assert!(receive(&mut incoming).await.unwrap().is_some());
    let mut parts = outgoing.begin(1, sealed(1, 1 << 20)).await.unwrap();
    parts.send_next().await.unwrap();
    link.cut();
    let (sent, received) = tokio::join!(gots.next(), receive(&mut incoming));
    assert_eq!(sent, Err(Error::Broken));
    assert_eq!(received.map(|chunk| chunk.is_some()), Err(Error::Broken));
    drop(parts);
    assert!(outgoing.begin(2, Bytes::new()).await.is_err());
}

/// On a busy line the checks can all get lost while the chunks still arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunks_that_arrive_are_a_sign_of_life() {
    let link = Arc::new(Link::new(Weather::default()).await);
    let mut pair = Pair::new();
    pair.times.silence = Times::default().silence;
    // One it has is confirmed every time, so there's always something to send.
    let have = vec![(0, 0)];
    let (sender, destination) = connect_pair(pair, &config(), have, Some(link.clone())).await;
    let ((mut outgoing, mut gots), (mut incoming, _stored)) =
        (sender.unwrap(), destination.unwrap());
    link.lose_checks();
    let start = Instant::now();
    while start.elapsed() < 2 * Times::default().silence {
        send(&mut outgoing, 0, 1000).await.unwrap();
        incoming.next().await.unwrap().unwrap();
        assert_eq!(gots.next().await, Ok(0));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offer_must_be_the_senders_own() {
    let pair = Pair::new();
    let (_opening, mut signals) = pair.offer();
    let offer = signals.next().await.unwrap();
    let refused = |signal: &Signal, why: &str| {
        let answered = pair.answer(signal).map(|_| ());
        assert!(matches!(answered, Err(Error::Refused(_))), "{why}");
    };

    let mut changed = offer.clone();
    let sdp = offer.data.as_str().unwrap();
    changed.data = json!(sdp.replacen("a=fingerprint:sha-256 ", "a=fingerprint:sha-256 00:", 1));
    assert_ne!(changed.data, offer.data);
    refused(&changed, "another certificate");
    refused(
        &Signal {
            sig: None,
            ..offer.clone()
        },
        "no signature",
    );
    refused(
        &Signal {
            data: json!({ "sdp": sdp }),
            ..offer.clone()
        },
        "not text",
    );
    let session = id();
    refused(
        &Signal {
            session,
            ..offer.clone()
        },
        "another session",
    );
    let thief = Identity::generate();
    let sig = Some(sign_offer(&thief, &pair.attempt, sdp));
    refused(
        &Signal {
            sig,
            ..offer.clone()
        },
        "another device's signature",
    );
    refused(
        &Signal {
            kind: SignalKind::Answer,
            ..offer.clone()
        },
        "not an offer",
    );

    // The key itself must be the one of the device the transfer names.

    let (me, key) = (&pair.destination, thief.sign_pub());
    let answered = answer(
        &config(),
        pair.attempt,
        me,
        &key,
        &offer,
        |_| true,
        chunks(vec![]),
    );
    assert!(matches!(answered.err(), Some(Error::Refused(_))));
    // The same offer for another transfer or in another session.
    for attempt in [
        Attempt {
            transfer: id(),
            ..pair.attempt
        },
        Attempt {
            session,
            ..pair.attempt
        },
    ] {
        let mut signal = offer.clone();
        signal.session = attempt.session;
        let key = pair.sender.sign_pub();
        let answered = answer(
            &config(),
            attempt,
            me,
            &key,
            &signal,
            |_| true,
            chunks(vec![]),
        );
        assert!(matches!(answered.err(), Some(Error::Refused(_))));
    }
    assert!(pair.answer(&offer).is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_offer_can_still_be_nonsense() {
    let pair = Pair::new();
    for sdp in [
        "",
        "v=0",
        "v=0\r\nm=application x\r\n",
        "m=application 9 UDP/DTLS/SCTP x\r\n\0",
    ] {
        let signal = Signal {
            session: pair.attempt.session,
            kind: SignalKind::Offer,
            data: json!(sdp),
            sig: Some(sign_offer(&pair.sender, &pair.attempt, sdp)),
        };
        // Either it's refused at once or it can never open, but it never panics.
        let short = Config {
            open_within: Duration::from_millis(50),
            ..config()
        };
        if let Ok((opening, _signals)) = pair.answer_with(&short, &signal, vec![]) {
            assert!(opening.opened().await.is_err());
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_must_be_the_destinations_own() {
    let pair = Pair::new();
    // An answer to an earlier offer in the same session, which the destination did sign.
    let earlier = {
        let (_opening, mut signals) = pair.offer();
        let offer = signals.next().await.unwrap();
        let (_opening, mut signals) = pair.answer(&offer).unwrap();
        signals.next().await.unwrap()
    };
    let sdp = earlier.data.as_str().unwrap().to_owned();
    let unsigned = Signal {
        sig: None,
        ..earlier.clone()
    };
    for (signal, thief) in [(earlier, false), (unsigned, false)].into_iter().chain([(
        Signal {
            session: pair.attempt.session,
            kind: SignalKind::Answer,
            data: Value::Null,
            sig: None,
        },
        true,
    )]) {
        let (opening, mut signals) = pair.offer();
        let offer = signals.next().await.unwrap();
        let mut signal = signal;
        if thief {
            let offer_sdp = offer.data.as_str().unwrap();
            let thief = Identity::generate();
            signal.sig = Some(sign_answer(&thief, &pair.attempt, offer_sdp, &sdp));
            signal.data = json!(sdp);
        }
        opening.inbox().put(signal);
        assert!(matches!(
            opening.opened().await.err(),
            Some(Error::Refused(_))
        ));
        // The other device doesn't have to wait for its own limit.
        let mut last = None;
        while let Some(signal) = signals.next().await {
            last = Some(signal.kind);
        }
        assert_eq!(last, Some(SignalKind::End));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_answer_and_other_sessions_change_nothing() {
    let pair = Pair::new();
    let (sender, mut from_sender) = pair.offer();
    let offer = from_sender.next().await.unwrap();
    let (destination, mut from_destination) = pair.answer(&offer).unwrap();
    let answer = from_destination.next().await.unwrap();
    let inbox = sender.inbox();
    let session = id();
    let forged = Signal {
        sig: None,
        ..answer.clone()
    };
    inbox.put(Signal {
        session,
        ..forged.clone()
    });
    inbox.put(Signal {
        session,
        kind: SignalKind::End,
        ..forged.clone()
    });
    inbox.put(answer.clone());
    inbox.put(answer);
    inbox.put(forged);
    pass_on(from_sender, destination.inbox(), None);
    pass_on(from_destination, inbox, None);
    let (sender, destination) = tokio::join!(sender.opened(), destination.opened());
    deliver(sender.unwrap(), destination.unwrap(), vec![(0, 1000)]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_an_answer_it_gives_up() {
    let short = Config {
        open_within: Duration::from_millis(50),
        ..config()
    };
    let (opening, mut signals) = Pair::new().offer_with(&short);
    assert_eq!(opening.opened().await.err(), Some(Error::NotOpened));
    let mut kinds = Vec::new();
    while let Some(signal) = signals.next().await {
        kinds.push(signal.kind);
    }
    assert_eq!(
        kinds,
        [SignalKind::Offer, SignalKind::Candidate, SignalKind::End]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn giving_up_while_opening_tells_the_other() {
    let pair = Pair::new();
    let (sender, mut from_sender) = pair.offer();
    let offer = from_sender.next().await.unwrap();
    let (destination, _signals) = pair.answer(&offer).unwrap();
    pass_on(from_sender, destination.inbox(), None);
    drop(sender);
    assert_eq!(destination.opened().await.err(), Some(Error::NotOpened));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_destination_may_decline() {
    let pair = Pair::new();
    let (sender, _signals) = pair.offer();
    sender.inbox().put(Signal::end(pair.attempt.session));
    assert_eq!(sender.opened().await.err(), Some(Error::Declined));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transfer_canceled_halfway_ends_for_the_other() {
    let ((mut outgoing, gots), (mut incoming, _stored)) = connect().await;
    let mut parts = outgoing.begin(0, sealed(0, 1 << 20)).await.unwrap();
    parts.send_next().await.unwrap();
    drop(parts);
    assert!(outgoing.begin(1, sealed(1, 10)).await.is_err());
    assert!(receive(&mut incoming).await.unwrap().is_none());
    drop((outgoing, gots));

    let ((mut outgoing, mut gots), destination) = connect().await;
    send(&mut outgoing, 0, 10).await.unwrap();
    drop(destination);
    assert_eq!(gots.next().await, Err(Error::Ended));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_was_stored_is_still_said_when_the_destination_ends_it() {
    let ((mut outgoing, mut gots), (mut incoming, stored)) = connect().await;
    for chunk in 0..5 {
        send(&mut outgoing, chunk, 1000).await.unwrap();
        receive(&mut incoming).await.unwrap().unwrap();
        stored.got(chunk).await.unwrap();
    }
    incoming.close().await;
    for chunk in 0..5 {
        assert_eq!(gots.next().await, Ok(chunk));
    }
    assert_eq!(gots.next().await, Err(Error::Ended));
    assert_eq!(send(&mut outgoing, 5, 10).await, Err(Error::Ended));
    assert_eq!(stored.got(9).await, Err(Error::Ended));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_17th_chunk_waits_for_a_got() {
    let ((mut outgoing, _gots), (mut incoming, stored)) = connect().await;
    for chunk in 0..16 {
        send(&mut outgoing, chunk, 100).await.unwrap();
    }
    assert!(is_pending(outgoing.begin(16, sealed(16, 100))));
    for _ in 0..16 {
        receive(&mut incoming).await.unwrap().unwrap();
    }
    assert!(is_pending(outgoing.begin(16, sealed(16, 100))));
    stored.got(7).await.unwrap();
    send(&mut outgoing, 16, 100).await.unwrap();
    assert_eq!(receive(&mut incoming).await.unwrap().unwrap().number, 16);
}

#[test]
fn at_most_64_mib_wait_for_a_got_but_always_one_chunk() {
    for (piece, most) in [(1, 16), (4 << 20, 16), (5 << 20, 12), (16 << 20, 4)] {
        let (_rules, _, room, _gots) = sender::Rules::new(CHUNKS);
        let taken = |_: &u32| {
            let taken = room.try_acquire_many(sender::room_for(piece + OVERHEAD));
            taken.map(|room| room.forget()).is_ok()
        };
        assert_eq!((0..CHUNKS).take_while(taken).count(), most, "{piece}");
    }
    let (_rules, _, room, _gots) = sender::Rules::new(1);
    assert!(room.try_acquire_many(sender::room_for(100 << 20)).is_ok());
}

/// Neither side may collect more than the limits allow while the destination is slow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_destination_holds_the_sender_back() {
    let ((mut outgoing, _gots), (mut incoming, _stored)) = connect().await;
    let (counter, mut sent) = tokio::sync::watch::channel(0);
    tokio::spawn(async move {
        for chunk in 0..16 {
            let mut parts = outgoing.begin(chunk, sealed(chunk, 4 << 20)).await.unwrap();
            while let Some(size) = parts.next_size() {
                parts.send_next().await.unwrap();
                counter.send_modify(|sent| *sent += size);
            }
        }
        // Dropped only at the end of the test, or what's on its way would be lost.
        std::future::pending::<()>().await;
        drop(outgoing);
    });
    // The sender fills everything it may before anyone takes a part.
    sent.wait_for(|sent| *sent >= 24 << 20).await.unwrap();
    let mut received = 0;
    // What's in the channel, in the window, in the 256 messages `rtc` keeps, and in the queues.
    let most = UNSENT + (4 << 20) + (256 + 20) * LONGEST_MESSAGE;
    while received < 64 << 20 {
        received += incoming.next().await.unwrap().unwrap().bytes;
        assert!(*sent.borrow() <= received + most);
    }
}

async fn say(outgoing: &Outgoing, message: &[u8]) {
    let command = Command::Part {
        chunk: 0,
        total: message.len(),
        last: false,
        message: BytesMut::from(message),
    };
    // It may have been cut off already.
    let _ = outgoing.commands.send(command).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hostile_sender_is_cut_off() {
    let part = |chunk: u32, offset: u32, total: u32, size: usize| {
        let mut message = vec![1];
        for number in [chunk, offset, total] {
            message.extend(number.to_be_bytes());
        }
        message.resize(message.len() + size, 9);
        message
    };
    for (messages, why) in [
        (vec![vec![0]], "an unknown kind"),
        (vec![vec![1, 0]], "a message cut short"),
        (
            vec![b"\x02\xff\xff\xff\xff".to_vec()],
            "a count without ranges",
        ),
        (vec![b"\x03\0\0\0\0".to_vec()], "a got from the sender"),
        (vec![part(CHUNKS, 0, 10, 10)], "a chunk that doesn't exist"),
        (vec![part(0, 0, u32::MAX, 10)], "4 GiB"),
        (vec![part(0, 0, 10, 5), part(0, 6, 10, 4)], "a gap"),
        (vec![part(0, 0, 10, 0)], "a part without bytes"),
        (
            (0..17).map(|n| part(n, 0, 1, 1)).collect(),
            "17 chunks at once",
        ),
    ] {
        let ((outgoing, mut gots), (mut incoming, _stored)) = connect().await;
        for message in messages {
            say(&outgoing, &message).await;
        }
        let end = loop {
            match incoming.next().await {
                Ok(Some(_)) => {}
                end => break end.map(|_| ()),
            }
        };
        assert!(matches!(end, Err(Error::Violation(_))), "{why}: {end:?}");
        assert_eq!(gots.next().await, Err(Error::Broken), "{why}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hostile_destination_is_cut_off() {
    let (sender, _destination) = connect_with(&config(), vec![(0, CHUNKS)], None).await;
    assert!(matches!(sender.err(), Some(Error::Violation(_))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packets_of_strangers_change_nothing() {
    let pair = Pair::new();
    let (sender, mut from_sender) = pair.offer();
    let offer = from_sender.next().await.unwrap();
    let (destination, from_destination) = pair.answer(&offer).unwrap();
    let candidate = from_sender.next().await.unwrap();
    let line = candidate.data["candidate"].as_str().unwrap();
    let port: u16 = line.split(' ').nth(5).unwrap().parse().unwrap();
    destination.inbox().put(candidate.clone());
    pass_on(from_sender, destination.inbox(), None);
    pass_on(from_destination, sender.inbox(), None);
    let stranger = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut random = fastrand::Rng::with_seed(1);
    let (sender, destination) = tokio::join!(sender.opened(), destination.opened());
    for first in 0..=255u8 {
        let mut packet: Vec<u8> = (0..random.usize(0..200)).map(|_| random.u8(..)).collect();
        packet.insert(0, first);
        let _ = stranger.send_to(&packet, ("127.0.0.1", port)).await;
    }
    deliver(sender.unwrap(), destination.unwrap(), vec![(0, 100_000)]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_address_a_stun_server_sees_is_told() {
    use rtc::stun::message::{BINDING_SUCCESS, Message, TransactionId};
    use rtc::stun::xoraddr::XorMappedAddress;

    let server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let url = format!("stun:{}", server.local_addr().unwrap());
    let stun = vec!["turn:127.0.0.1:1".into(), url];
    let (_opening, mut signals) = Pair::new().offer_with(&Config { stun, ..config() });
    let mut packet = [0; 100];
    let (_, from) = server.recv_from(&mut packet).await.unwrap();
    let id = TransactionId(packet[8..20].try_into().unwrap());
    let seen = XorMappedAddress {
        ip: [203, 0, 113, 9].into(),
        port: 4242,
    };
    let mut answer = Message::new();
    let parts: [Box<dyn rtc::stun::message::Setter>; 3] =
        [Box::new(BINDING_SUCCESS), Box::new(id), Box::new(seen)];
    answer.build(&parts).unwrap();
    server.send_to(&answer.raw, from).await.unwrap();
    loop {
        let signal = signals.next().await.unwrap();
        if let Some(line) = signal.data["candidate"].as_str()
            && line.contains("srflx")
        {
            assert!(line.contains(" 203.0.113.9 4242 typ srflx"), "{line}");
            break;
        }
    }
}

/// The destination's addresses can overtake its answer. Here they're the only way: the destination
/// isn't told the sender's, as when a firewall keeps out whoever the PC didn't write to first.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_may_come_before_the_answer() {
    let pair = Pair::new();
    let (sender, mut from_sender) = pair.offer();
    let offer = from_sender.next().await.unwrap();
    let (destination, mut from_destination) = pair.answer(&offer).unwrap();
    let answer = from_destination.next().await.unwrap();
    let candidate = from_destination.next().await.unwrap();
    assert_eq!(candidate.kind, SignalKind::Candidate);
    sender.inbox().put(candidate.clone());
    sender.inbox().put(answer);
    sender.inbox().put(candidate);
    let (sender, destination) = tokio::join!(sender.opened(), destination.opened());
    deliver(sender.unwrap(), destination.unwrap(), vec![(0, 1000)]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_offer_is_answered_once() {
    let pair = Pair::new();
    let (_opening, mut signals) = pair.offer();
    let offer = signals.next().await.unwrap();
    let (config, key) = (config(), pair.sender.sign_pub());
    let mut seen = Vec::new();
    let mut answered = |signal: &Signal| {
        let first_use = |session: &Id| {
            let is_new = !seen.contains(session);
            seen.push(*session);
            is_new
        };
        let me = &pair.destination;
        answer(
            &config,
            pair.attempt,
            me,
            &key,
            signal,
            first_use,
            chunks(vec![]),
        )
        .err()
    };
    // A forged one doesn't count, or the server could use up a session before the real offer comes.
    let forged = Signal {
        sig: None,
        ..offer.clone()
    };
    assert!(matches!(answered(&forged), Some(Error::Refused(_))));
    assert_eq!(answered(&offer), None);
    assert_eq!(answered(&offer), Some(Error::UsedBefore));
    assert_eq!(seen, [pair.attempt.session; 2]);
}

fn with_fingerprints(sdp: &str, how: &str) -> String {
    let own = sdp
        .lines()
        .find(|line| line.starts_with("a=fingerprint:"))
        .unwrap();
    let wrong = |kind: &str, bytes| format!("a=fingerprint:{kind} {}", vec!["00"; bytes].join(":"));
    let (wrong_256, wrong_512) = (wrong("sha-256", 32), wrong("sha-512", 64));
    let lines = match how {
        "wrong" => vec![wrong_256.as_str()],
        "none" => vec![],
        "only sha-512" => vec![wrong_512.as_str()],
        "wrong and right" => vec![wrong_256.as_str(), own],
        "right and sha-512" => vec![own, wrong_512.as_str()],
        _ => vec![own],
    };
    let lines: String = lines.iter().map(|line| format!("{line}\r\n")).collect();
    sdp.replace(&format!("{own}\r\n"), &lines)
}

type Ends = (Result<(), Error>, Result<(), Error>);

/// Connects two ends that each sign a description with other fingerprints than they gave.
async fn connect_changed(offered: &str, answered: &str) -> Result<Ends, Error> {
    let limited = Config {
        open_within: Duration::from_secs(3),
        ..config()
    };
    // Those that must open have all the time they need.
    let must_open = [offered, answered].iter().all(|how| how.contains("right"));
    let config = if must_open { config() } else { limited };
    let pair = Pair::new();
    let (sender, mut from_sender) = pair.offer_with(&config);
    let offer = from_sender.next().await.unwrap();
    let offer_sdp = offer.data.as_str().unwrap();
    let sdp = with_fingerprints(offer_sdp, offered);
    let sig = Some(sign_offer(&pair.sender, &pair.attempt, &sdp));
    let changed = Signal {
        sig,
        data: json!(sdp),
        ..offer.clone()
    };
    let (destination, mut from_destination) = pair.answer_with(&config, &changed, vec![])?;
    let answer = from_destination.next().await.unwrap();
    let sdp = with_fingerprints(answer.data.as_str().unwrap(), answered);
    let sig = Some(sign_answer(
        &pair.destination,
        &pair.attempt,
        offer_sdp,
        &sdp,
    ));
    sender.inbox().put(Signal {
        sig,
        data: json!(sdp),
        ..answer
    });
    pass_on(from_sender, destination.inbox(), None);
    pass_on(from_destination, sender.inbox(), None);
    let (sender, destination) = tokio::join!(sender.opened(), destination.opened());
    Ok((sender.map(|_| ()), destination.map(|_| ())))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_certificate_that_was_signed_gets_in() {
    for how in ["wrong", "none", "only sha-512"] {
        let (offered, answered) =
            tokio::join!(connect_changed(how, "right"), connect_changed("right", how));
        if how == "wrong" {
            for ends in [offered, answered] {
                assert!(matches!(ends, Ok((Err(_), Err(_)))), "{ends:?}");
            }
        } else {
            // Not even tried.
            assert!(
                matches!(offered, Err(Error::Violation(_))),
                "{how}: {offered:?}"
            );
            assert!(
                matches!(answered, Ok((Err(Error::Violation(_)), Err(_)))),
                "{how}: {answered:?}"
            );
        }
    }
    let opened = Ok((Ok(()), Ok(())));
    for how in ["right", "wrong and right", "right and sha-512"] {
        assert_eq!(connect_changed(how, "right").await, opened, "{how}");
        assert_eq!(connect_changed("right", how).await, opened, "{how}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn everything_confirmed_is_heard_when_the_destination_lets_go() {
    for _ in 0..10 {
        let ((mut outgoing, mut gots), (mut incoming, stored)) = connect().await;
        for chunk in 0..6 {
            send(&mut outgoing, chunk, 1000).await.unwrap();
            receive(&mut incoming).await.unwrap().unwrap();
        }
        for chunk in 0..6 {
            stored.got(chunk).await.unwrap();
        }
        drop(incoming);
        drop(stored);
        for chunk in 0..6 {
            assert_eq!(gots.next().await, Ok(chunk));
        }
        assert_eq!(gots.next().await, Err(Error::Ended));
    }
}

/// The last chunks may still be on their way to the disk when nobody reads anymore.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn chunks_can_be_confirmed_after_the_reader_is_gone() {
    let ((mut outgoing, mut gots), (mut incoming, stored)) = connect().await;
    for chunk in 0..3 {
        send(&mut outgoing, chunk, 1000).await.unwrap();
        receive(&mut incoming).await.unwrap().unwrap();
    }
    drop(incoming);
    for chunk in 0..3 {
        stored.got(chunk).await.unwrap();
        assert_eq!(gots.next().await, Ok(chunk));
    }
    drop(stored);
    assert_eq!(gots.next().await, Err(Error::Ended));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_accepted_once_the_end_was_waited_for() {
    for _ in 0..30 {
        let ((outgoing, _gots), (incoming, stored)) = connect().await;
        incoming.close().await;
        assert_eq!(stored.got(9).await, Err(Error::Ended));
        drop(outgoing);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_arrived_can_be_read_after_the_sender_is_gone() {
    let mut pair = Pair::new();
    pair.times.silence = Times::default().silence;
    // What it has is among what it can't confirm anymore.
    let have = vec![(10, 10)];
    let (sender, destination) = connect_pair(pair, &config(), have, None).await;
    let ((mut outgoing, _gots), (mut incoming, stored)) = (sender.unwrap(), destination.unwrap());
    // Far more than the queue to the app holds, and less than the 256 messages `rtc` keeps.
    let size = 900_000;
    for chunk in 0..16 {
        send(&mut outgoing, chunk, size).await.unwrap();
    }
    outgoing.close().await;
    // Nothing can be confirmed anymore once the destination noticed.
    while stored.got(CHUNKS - 1).await.is_ok() {
        tokio::task::yield_now().await;
    }
    for number in (0..16).filter(|number| *number != 10) {
        let chunk = receive(&mut incoming).await.unwrap().unwrap();
        assert!(chunk.number == number && chunk.sealed == sealed(number, size));
    }
    assert!(receive(&mut incoming).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_destination_that_confirms_nothing_is_given_up() {
    let mut pair = Pair::new();
    pair.times.patience = Duration::from_millis(300);
    let (sender, destination) = connect_pair(pair, &config(), vec![], None).await;
    let ((mut outgoing, mut gots), (mut incoming, _stored)) =
        (sender.unwrap(), destination.unwrap());
    send(&mut outgoing, 0, 1000).await.unwrap();
    assert_eq!(gots.next().await, Err(Error::Stalled));
    assert_eq!(send(&mut outgoing, 1, 10).await, Err(Error::Stalled));
    // The other side hears that it was ended.
    while incoming.next().await.unwrap().is_some() {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chunk_it_has_is_dropped_and_confirmed_again() {
    let (sender, destination) = connect_with(&config(), vec![(5, 5)], None).await;
    let ((mut outgoing, mut gots), (mut incoming, stored)) =
        (sender.unwrap(), destination.unwrap());
    let part = LONGEST_MESSAGE;
    send(&mut outgoing, 0, 3 * part).await.unwrap();
    for part_number in 0..4 {
        let arrived = incoming.next().await.unwrap().unwrap();
        assert!(arrived.is_new && (arrived.number, arrived.total) == (0, 3 * part));
        assert_eq!(arrived.chunk.is_some(), part_number == 3);
    }
    stored.got(0).await.unwrap();
    assert_eq!(gots.next().await, Ok(0));
    for chunk in [0, 5] {
        send(&mut outgoing, chunk, 3 * part).await.unwrap();
        assert_eq!(gots.next().await, Ok(chunk));
        for _ in 0..4 {
            let arrived = incoming.next().await.unwrap().unwrap();
            let is_dropped = !arrived.is_new && arrived.chunk.is_none();
            assert!(is_dropped && (arrived.number, arrived.total) == (chunk, 3 * part));
        }
    }
    send(&mut outgoing, 1, 1000).await.unwrap();
    let chunk = receive(&mut incoming).await.unwrap().unwrap();
    assert!(chunk.number == 1 && chunk.sealed == sealed(1, 1000));
}
