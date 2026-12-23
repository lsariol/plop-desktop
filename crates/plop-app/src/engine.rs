//! The engine as the windows see it: commands go in, events come out. The demo has its own.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use futures::future::BoxFuture;
use plop_core::{Command, Event, Options, Problem, ProblemKind, Reply, WindowsSecrets};
use tokio::runtime::Runtime;

use crate::profile::Profile;

/// The engine loses nothing when it's cut off, so quitting doesn't wait long for it.
const LAST_WORDS: Duration = Duration::from_secs(2);

pub type Answer = BoxFuture<'static, Result<Reply, Problem>>;
pub type Events = UnboundedReceiver<Event>;

pub trait Engine {
    /// Carries out a command, even if nobody waits for the answer.
    fn run(&self, command: Command) -> Answer;

    /// Makes the demo show something else.
    #[cfg(debug_assertions)]
    fn show(&self, _: plop_core::Snapshot) {}
}

struct Live {
    engine: Option<Arc<plop_core::Engine>>,
    runtime: Option<Runtime>,
}

pub fn start(profile: &Profile) -> Result<(Rc<dyn Engine>, Events), Problem> {
    let local = |message: String| Problem {
        kind: ProblemKind::Local,
        message,
    };
    let runtime =
        threads().map_err(|e| local(format!("Windows: Plop's threads couldn't start ({e}).")))?;
    std::fs::create_dir_all(&profile.data)
        .map_err(|e| local(format!("Disk: {}: {e}", profile.data.display())))?;

    let engine = {
        let _inside = runtime.enter();
        Arc::new(plop_core::Engine::start(options(profile))?)
    };
    let (sender, events) = unbounded();
    let mut following = engine.events();
    runtime.spawn(async move {
        while let Some(event) = following.next().await {
            if sender.unbounded_send(event).is_err() {
                break;
            }
        }
    });
    let live = Live {
        engine: Some(engine),
        runtime: Some(runtime),
    };
    Ok((Rc::new(live), events))
}

fn threads() -> std::io::Result<Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("engine")
        .enable_all()
        .build()
}

fn options(profile: &Profile) -> Options {
    Options::new(
        profile.data.clone(),
        profile.received.clone(),
        Arc::new(WindowsSecrets::new(profile.credentials)),
        env!("CARGO_PKG_VERSION"),
    )
}

/// Takes this PC out of the account and deletes its keys and sign-in.
pub fn remove_for_good(profile: &Profile) {
    // The uninstaller gives up on Plop after a minute.
    const PATIENCE: Duration = Duration::from_secs(20);
    // The uninstaller goes on whatever happens here, and the log is about to be deleted.
    if let Ok(runtime) = threads() {
        let _ = runtime.block_on(plop_core::remove_for_good(options(profile), PATIENCE));
        runtime.shutdown_timeout(LAST_WORDS);
    }
}

impl Engine for Live {
    fn run(&self, command: Command) -> Answer {
        let (Some(engine), Some(runtime)) = (self.engine.clone(), &self.runtime) else {
            return async { Err(closing()) }.boxed();
        };
        let running = runtime.spawn(async move { engine.run(command).await });
        async move { running.await.unwrap_or_else(|_| Err(closing())) }.boxed()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.engine = None;
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(LAST_WORDS);
        }
    }
}

pub fn closing() -> Problem {
    Problem {
        kind: ProblemKind::Local,
        message: "Plop is closing.".into(),
    }
}
