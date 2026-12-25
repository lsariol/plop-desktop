//! A connection between two devices on this computer that can be slow, lossy, or cut.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::time::sleep_until;

#[derive(Clone, Copy, Default)]
pub struct Weather {
    pub delay: Duration,
    /// Of every 1000 packets.
    pub lost: u32,
    pub late: u32,
}

/// Stands between the two: each knows the other only by the address of its own end.
pub struct Link {
    ends: [Arc<UdpSocket>; 2],
    real: Arc<[OnceLock<SocketAddr>; 2]>,
    cut: Arc<AtomicBool>,
    no_checks: Arc<AtomicBool>,
}

impl Link {
    pub async fn new(weather: Weather) -> Self {
        let bind = || async { Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap()) };
        let link = Self {
            ends: [bind().await, bind().await],
            real: Arc::default(),
            cut: Arc::default(),
            no_checks: Arc::default(),
        };
        for from in 0..2 {
            let (arrives, leaves) = (link.ends[1 - from].clone(), link.ends[from].clone());
            let (real, cut) = (link.real.clone(), link.cut.clone());
            let no_checks = link.no_checks.clone();
            tokio::spawn(async move {
                let mut random = fastrand::Rng::with_seed(7 + from as u64);
                let mut waiting = BinaryHeap::<Reverse<(Instant, u64, Vec<u8>)>>::new();
                let mut packet = vec![0; 2048];
                let mut number = 0u64;
                loop {
                    let next = waiting.peek().map(|Reverse((due, ..))| *due);
                    let idle = Instant::now() + Duration::from_secs(60);
                    tokio::select! {
                        Ok((size, _)) = arrives.recv_from(&mut packet) => {
                            if random.u32(0..1000) < weather.lost { continue }
                            // STUN's first byte is always below 4.
                            if packet[0] < 4 && no_checks.load(Ordering::Relaxed) { continue }
                            let late = random.u32(0..1000) < weather.late;
                            let delay = weather.delay * if late { 2 } else { 1 };
                            number += 1;
                            let due = Instant::now() + delay;
                            waiting.push(Reverse((due, number, packet[..size].to_vec())));
                        }
                        () = sleep_until(next.unwrap_or(idle).into()) => {
                            let Some(Reverse((.., packet))) = waiting.pop() else { continue };
                            if !cut.load(Ordering::Relaxed)
                                && let Some(to) = real[1 - from].get()
                            {
                                let _ = leaves.send_to(&packet, to).await;
                            }
                        }
                    }
                }
            });
        }
        link
    }

    /// Learns the real address of one end, and gives the one the other is told.
    pub fn hide(&self, end: usize, real: SocketAddr) -> SocketAddr {
        self.real[end].get_or_init(|| real);
        self.ends[end].local_addr().unwrap()
    }

    /// From now on only the checks whether the other end is still there get lost.
    pub fn lose_checks(&self) {
        self.no_checks.store(true, Ordering::Relaxed);
    }

    pub fn cut(&self) {
        self.cut.store(true, Ordering::Relaxed);
    }
}
