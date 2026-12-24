//! The body of a chunk being uploaded, which goes out in parts, no faster than it may.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http_body::{Body, Frame, SizeHint};
use tokio::time::Instant;

use crate::engine::lock;
use crate::pace::PART;
use crate::progress::Flow;

/// Parts that were handed over may still wait in this PC's own buffers, up to about this much.
const BUFFERED: u64 = 1 << 20;
/// The slowest network that isn't given up, in bytes a second.
const SLOWEST: u64 = 8 << 10;

type Passing = Pin<Box<dyn Future<Output = ()> + Send>>;

pub(crate) struct Upload {
    left: Bytes,
    flow: Flow,
    /// Waits until the next part may go. The mutex is only there because a body has to be `Sync`.
    passing: Mutex<Option<Passing>>,
    signs: Arc<Signs>,
    size: u64,
}

/// Tells an upload that's slow on purpose from one that nobody takes.
pub(crate) struct Signs(Mutex<Sign>);

#[derive(Clone, Copy)]
struct Sign {
    at: Instant,
    /// It waits until it may go on, not for the network.
    is_held: bool,
    /// Everything was handed over, this much of it lately.
    ended: Option<u64>,
}

impl Upload {
    pub fn new(sealed: Vec<u8>, flow: Flow) -> (Self, Arc<Signs>) {
        flow.sealed(sealed.len());
        let signs = Arc::new(Signs(Mutex::new(Sign {
            at: Instant::now(),
            is_held: false,
            ended: None,
        })));
        let upload = Self {
            size: sealed.len() as u64,
            left: sealed.into(),
            flow,
            passing: Mutex::new(None),
            signs: signs.clone(),
        };
        (upload, signs)
    }
}

impl Signs {
    /// Returns once the network took nothing for `patience`.
    pub async fn stall(&self, patience: Duration) {
        loop {
            let sign = *lock(&self.0);
            let since = if sign.is_held {
                Instant::now()
            } else {
                sign.at
            };
            let answer = sign.ended.map_or(0, |bytes| bytes / SLOWEST);
            let until = since + patience + Duration::from_secs(answer);
            if until <= Instant::now() {
                return;
            }
            tokio::time::sleep_until(until).await;
        }
    }
}

impl Body for Upload {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        if self.left.is_empty() {
            return Poll::Ready(None);
        }
        let this = &mut *self;
        let size = this.left.len().min(PART);
        let passing = this.passing.get_mut().unwrap_or_else(|e| e.into_inner());
        let pass = passing.get_or_insert_with(|| {
            lock(&this.signs.0).is_held = true;
            Box::pin(this.flow.pass(size))
        });
        ready!(pass.as_mut().poll(cx));
        *passing = None;
        let part = this.left.split_to(size);
        this.flow.moved(size);
        let all = this.left.is_empty();
        *lock(&this.signs.0) = Sign {
            at: Instant::now(),
            is_held: false,
            ended: all.then_some(this.size.min(BUFFERED)),
        };
        Poll::Ready(Some(Ok(Frame::data(part))))
    }

    fn is_end_stream(&self) -> bool {
        self.left.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left.len() as u64)
    }
}
