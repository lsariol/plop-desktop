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

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use plop_protocol::{Piece, Place};

    use super::*;
    use crate::pace::Pace;
    use crate::progress::Meter;
    use crate::queue::Class;
    use crate::store::Tally;

    fn poll(body: &mut Upload) -> Poll<Option<usize>> {
        let mut cx = Context::from_waker(Waker::noop());
        let frame = Pin::new(body).poll_frame(&mut cx);
        frame.map(|frame| frame.map(|frame| frame.unwrap().into_data().unwrap().len()))
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_for_the_limit_is_no_stall_but_a_silent_network_is() {
        const PATIENCE: Duration = Duration::from_secs(60);
        let pace = Arc::new(Pace::new(Some(1 << 10)));
        let place = Place {
            chunk: 0,
            file: 0,
            piece: 0,
            last: true,
        };
        let (offset, size) = (0, 3 * PART as u64);
        let meter = Meter::new(vec![0], Tally::default());
        let carried = Arc::new(meter.begin(
            0,
            &Piece {
                place,
                offset,
                size,
            },
        ));
        let flow = Flow::new(&pace, Class::Large, &carried);
        let (mut body, signs) = Upload::new(vec![0; 2 * PART + 1], flow);
        assert_eq!(body.size_hint().exact(), Some(2 * PART as u64 + 1));

        assert_eq!(poll(&mut body), Poll::Ready(Some(PART)));
        assert_eq!(poll(&mut body), Poll::Pending);
        let held = tokio::time::timeout(PATIENCE * 10, signs.stall(PATIENCE)).await;
        assert!(held.is_err());

        pace.set_limit(None);
        assert_eq!(poll(&mut body), Poll::Ready(Some(PART)));
        let started = Instant::now();
        signs.stall(PATIENCE).await;
        assert_eq!(started.elapsed().as_secs(), 60);

        // The last bytes may still be on their way, so the answer gets longer.
        assert_eq!(poll(&mut body), Poll::Ready(Some(1)));
        assert_eq!(poll(&mut body), Poll::Ready(None));
        let started = Instant::now();
        signs.stall(PATIENCE).await;
        assert_eq!(started.elapsed().as_secs(), 60 + 16);
    }
}
