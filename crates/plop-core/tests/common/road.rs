//! The network that direct connections of tests go over. It can be slow, or break without a word.

use std::collections::HashSet;
use std::net::{SocketAddr, UdpSocket as StdSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use plop_fake::FakeServer;
use serde_json::Value;
use tokio::net::UdpSocket;
use tokio::time::Instant;

/// So slow that nothing large arrives before a test does something, in bytes a second.
const SLOW: u64 = 200_000;

#[derive(Clone, Default)]
pub struct Road(Arc<State>);

#[derive(Default)]
struct State {
    is_cut: AtomicBool,
    speed: Mutex<Speed>,
    moved: AtomicU64,
    /// Attempts whose packets don't come through, however good the road is by then.
    lost: Mutex<HashSet<String>>,
}

#[derive(Clone, Copy, Default)]
struct Speed {
    /// As fast as it can if it's zero.
    bytes_a_second: u64,
    /// Bytes after which it becomes slow by itself.
    slow_after: Option<u64>,
}

impl Road {
    /// Every direct connection between devices of this server goes over it from now on.
    pub fn of(server: &FakeServer) -> Self {
        let road = Self::default();
        let all = road.clone();
        server.judge_signals(move |signal| {
            all.lead(signal);
            true
        });
        road
    }

    /// Puts a hop in front of the address a device tells the other one.
    pub fn lead(&self, signal: &mut Value) {
        if signal["kind"] != "candidate" {
            return;
        }
        let session = signal["session"].as_str().unwrap().to_owned();
        let line = signal["data"]["candidate"].as_str().unwrap_or_default();
        let mut words: Vec<String> = line.split(' ').map(str::to_owned).collect();
        if words.len() < 6 {
            return;
        }
        let target: SocketAddr = format!("{}:{}", words[4], words[5]).parse().unwrap();
        assert!(target.ip().is_loopback(), "{target} isn't on this PC");
        let front = socket();
        words[5] = front.local_addr().unwrap().port().to_string();
        signal["data"]["candidate"] = words.join(" ").into();
        tokio::spawn(self.clone().carry(session, front, target));
    }

    async fn carry(self, session: String, front: UdpSocket, target: SocketAddr) {
        let back = socket();
        let mut client = None;
        let (mut there, mut here) = (vec![0; 2048], vec![0; 2048]);
        let mut free_at = Instant::now();
        loop {
            // Windows says so here when nobody has the port a packet was sent to anymore.
            let (size, is_answer) = tokio::select! {
                Ok((size, from)) = front.recv_from(&mut there) => {
                    client = Some(from);
                    (size, false)
                }
                Ok((size, _)) = back.recv_from(&mut here) => (size, true),
                else => continue,
            };
            let state = &self.0;
            if state.is_cut.load(Ordering::Relaxed) {
                state.lost.lock().unwrap().insert(session.clone());
            }
            if state.lost.lock().unwrap().contains(&session) {
                continue;
            }
            let moved = state.moved.fetch_add(size as u64, Ordering::Relaxed);
            let speed = {
                let mut speed = state.speed.lock().unwrap();
                if speed.slow_after.is_some_and(|after| moved >= after) {
                    *speed = Speed {
                        bytes_a_second: SLOW,
                        slow_after: None,
                    };
                }
                speed.bytes_a_second
            };
            if speed > 0 {
                let from = free_at.max(Instant::now() - Duration::from_millis(50));
                free_at = from + Duration::from_secs_f64(size as f64 / speed as f64);
                tokio::time::sleep_until(free_at).await;
            }
            let sent = match (is_answer, client) {
                (true, Some(client)) => front.send_to(&here[..size], client).await,
                _ => back.send_to(&there[..size], target).await,
            };
            // Whoever isn't there anymore doesn't get it.
            let _ = sent;
        }
    }

    /// Lets nothing through. Connections that notice are lost, also once it's whole again.
    pub fn cut(&self) {
        self.0.is_cut.store(true, Ordering::Relaxed);
    }

    pub fn mend(&self) {
        self.0.is_cut.store(false, Ordering::Relaxed);
    }

    pub fn set_speed(&self, bytes_a_second: u64) {
        *self.0.speed.lock().unwrap() = Speed {
            bytes_a_second,
            slow_after: None,
        };
    }

    /// Makes it slow by itself after so many bytes, unless its speed is set before.
    pub fn slow_after(&self, bytes: u64) {
        self.0.speed.lock().unwrap().slow_after = Some(bytes);
    }

    /// Bytes that went over it so far.
    pub fn moved(&self) -> u64 {
        self.0.moved.load(Ordering::Relaxed)
    }

    /// Waits until nothing goes over it anymore. An open connection never is so still.
    pub async fn until_still(&self) {
        const STILL: Duration = Duration::from_secs(4);
        for _ in 0..30 {
            let before = self.moved();
            tokio::time::sleep(STILL).await;
            if self.moved() == before {
                return;
            }
        }
        panic!("a direct connection is still open");
    }
}

fn socket() -> UdpSocket {
    let socket = StdSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    UdpSocket::from_std(socket).unwrap()
}
