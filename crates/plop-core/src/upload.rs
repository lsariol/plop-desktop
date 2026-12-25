//! The body of a chunk being uploaded, which goes out in parts, no faster than it may.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker, ready};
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
    /// None once it was cut off.
    rest: Arc<Mutex<Option<Rest>>>,
    signs: Arc<Signs>,
    size: u64,
    left: u64,
}

/// What didn't go out yet.
struct Rest {
    data: Bytes,
    flow: Flow,
    /// Waits until the next part may go.
    passing: Option<Passing>,
    /// Who sends it.
    sender: Option<Waker>,
}

/// Cuts an upload off when it's dropped: nothing more of it goes out, and its memory is free. The
/// HTTP client would go on sending what the server has refused already.
pub(crate) struct Cut(Arc<Mutex<Option<Rest>>>);

impl Drop for Cut {
    fn drop(&mut self) {
        let rest = lock(&self.0).take();
        if let Some(sender) = rest.and_then(|rest| rest.sender) {
            sender.wake();
        }
    }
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
    pub fn new(sealed: Vec<u8>, flow: Flow) -> (Self, Arc<Signs>, Cut) {
        flow.sealed(sealed.len());
        let signs = Arc::new(Signs(Mutex::new(Sign {
            at: Instant::now(),
            is_held: false,
            ended: None,
        })));
        let size = sealed.len() as u64;
        let rest = Arc::new(Mutex::new(Some(Rest {
            data: sealed.into(),
            flow,
            passing: None,
            sender: None,
        })));
        let upload = Self {
            rest: rest.clone(),
            signs: signs.clone(),
            size,
            left: size,
        };
        (upload, signs, Cut(rest))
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
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        if self.left == 0 {
            return Poll::Ready(None);
        }
        let this = &mut *self;
        let mut rest = lock(&this.rest);
        let Some(rest) = rest.as_mut() else {
            return Poll::Ready(Some(Err(io::Error::other("it was cut off"))));
        };
        let size = rest.data.len().min(PART);
        let pass = rest.passing.get_or_insert_with(|| {
            lock(&this.signs.0).is_held = true;
            Box::pin(rest.flow.pass(size))
        });
        rest.sender = Some(cx.waker().clone());
        ready!(pass.as_mut().poll(cx));
        rest.passing = None;
        let part = rest.data.split_to(size);
        rest.flow.moved(size);
        this.left -= size as u64;
        let all = this.left == 0;
        *lock(&this.signs.0) = Sign {
            at: Instant::now(),
            is_held: false,
            ended: all.then_some(this.size.min(BUFFERED)),
        };
        Poll::Ready(Some(Ok(Frame::data(part))))
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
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
        let piece = Piece {
            place,
            offset,
            size,
        };
        let carried = Arc::new(meter.begin(&piece, crate::routes::Way::Server));
        let flow = Flow::new(&pace, Class::Large, &carried);
        let (mut body, signs, cut) = Upload::new(vec![0; 2 * PART + 1], flow);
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
        drop(cut);
        assert_eq!(poll(&mut body), Poll::Ready(None), "it was all sent");
        assert_eq!(Arc::strong_count(&carried), 1);
    }
}
