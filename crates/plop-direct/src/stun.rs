//! Asks STUN servers what address this computer has on the internet.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use rtc::stun::attributes::ATTR_XORMAPPED_ADDRESS;
use rtc::stun::message::{BINDING_REQUEST, BINDING_SUCCESS, Message, TransactionId};
use rtc::stun::xoraddr::XorMappedAddress;

const MOST_SERVERS: usize = 4;
const AGAIN: Duration = Duration::from_millis(500);

struct Question {
    /// The socket it's asked through.
    from: SocketAddr,
    server: SocketAddr,
    id: TransactionId,
    answered: bool,
}

#[derive(Default)]
pub(crate) struct Stun {
    questions: Vec<Question>,
    next: Option<Instant>,
}

impl Stun {
    pub fn ask(&mut self, from: SocketAddr, server: SocketAddr) {
        self.questions.push(Question {
            from,
            server,
            id: TransactionId::new(),
            answered: false,
        });
        self.next = Some(Instant::now());
    }

    /// When unanswered questions are due again.
    pub fn next(&self) -> Option<Instant> {
        self.next
    }

    /// What to send now, and through which socket.
    pub fn due(&mut self, now: Instant) -> Vec<(SocketAddr, SocketAddr, Vec<u8>)> {
        if self.next.is_none_or(|next| next > now) {
            return Vec::new();
        }
        let open: Vec<_> = self.questions.iter().filter(|q| !q.answered).collect();
        self.next = (!open.is_empty()).then(|| now + AGAIN);
        let packets = open.into_iter().filter_map(|question| {
            let mut message = Message::new();
            message
                .build(&[Box::new(BINDING_REQUEST), Box::new(question.id)])
                .ok()?;
            Some((question.from, question.server, message.raw.to_vec()))
        });
        packets.collect()
    }

    /// The socket's address as the server sees it, if this packet is an answer from one.
    pub fn read(&mut self, packet: &[u8], server: SocketAddr) -> Option<(SocketAddr, SocketAddr)> {
        let waiting = |q: &&mut Question| !q.answered && q.server == server;
        let question = self
            .questions
            .iter_mut()
            .find(|q| waiting(q) && packet.len() >= 20 && packet[8..20] == q.id.0)?;
        let mut message = Message::new();
        message.raw = packet.into();
        message.decode().ok()?;
        if message.typ != BINDING_SUCCESS {
            return None;
        }
        let mut seen = XorMappedAddress::default();
        seen.get_from_as(&message, ATTR_XORMAPPED_ADDRESS).ok()?;
        question.answered = true;
        Some((question.from, SocketAddr::new(seen.ip, seen.port)))
    }
}

/// The servers to ask, of those listed.
pub(crate) fn server_addresses(urls: &[String]) -> Vec<(String, u16)> {
    let known = urls.iter().filter_map(|url| {
        let address = server_address(url);
        if address.is_none() {
            tracing::debug!(url, "not a STUN server");
        }
        address
    });
    known.take(MOST_SERVERS).collect()
}

/// `host:port` from a server as `GET /server` lists it: `stun:host` or `stun:host:port`.
fn server_address(url: &str) -> Option<(String, u16)> {
    let rest = url.strip_prefix("stun:")?;
    let rest = rest.split('?').next()?;
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) if !host.ends_with(':') => (host, port.parse().ok()?),
        _ => (rest, 3478),
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (!host.is_empty()).then(|| (host.to_owned(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_are_read_as_listed() {
        let read = |url| server_address(url);
        assert_eq!(
            read("stun:stun.example.com:3478"),
            Some(("stun.example.com".into(), 3478))
        );
        assert_eq!(
            read("stun:stun.example.com"),
            Some(("stun.example.com".into(), 3478))
        );
        for bad in ["", "stun:", "turn:example.com", "stun:example.com:port"] {
            assert_eq!(read(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_answer_counts_once_and_only_from_the_server_asked() {
        let server: SocketAddr = "192.0.2.1:3478".parse().unwrap();
        let own: SocketAddr = "192.168.1.7:5000".parse().unwrap();
        let mut stun = Stun::default();
        stun.ask(own, server);
        let now = Instant::now();
        let asked = stun.due(now);
        assert_eq!((asked[0].0, asked[0].1), (own, server));
        assert!(stun.due(now).is_empty(), "asked again at once");

        let seen = XorMappedAddress {
            ip: [203, 0, 113, 9].into(),
            port: 4242,
        };
        let mut answer = Message::new();
        let id = TransactionId(asked[0].2[8..20].try_into().unwrap());
        answer
            .build(&[Box::new(BINDING_SUCCESS), Box::new(id), Box::new(seen)])
            .unwrap();
        let other: SocketAddr = "192.0.2.2:3478".parse().unwrap();
        assert_eq!(stun.read(&answer.raw, other), None);
        assert_eq!(stun.read(&answer.raw[..24], server), None);
        let seen = Some((own, "203.0.113.9:4242".parse().unwrap()));
        assert_eq!(stun.read(&answer.raw, server), seen);
        assert_eq!(stun.read(&answer.raw, server), None);
        assert!(stun.due(now + AGAIN * 2).is_empty());
    }

    #[test]
    fn only_the_first_4_servers_are_asked() {
        let urls = ["turn:x", "stun:a", "stun:b", "stun:c", "stun:d", "stun:e"];
        let hosts = server_addresses(&urls.map(String::from));
        let hosts: Vec<_> = hosts.iter().map(|(host, _)| host.as_str()).collect();
        assert_eq!(hosts, ["a", "b", "c", "d"]);
    }
}
