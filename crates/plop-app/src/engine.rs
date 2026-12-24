//! The engine as the windows see it: commands go in, events come out. The demo has its own.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt as _;
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use futures::future::BoxFuture;
use plop_core::{
    Choices, Command, Cursor, Day, Event, Id, ItemDetails, MissingFile, Options, Page, Problem,
    ProblemKind, Query, Reply, Tag, WindowsSecrets,
};
use tokio::runtime::Runtime;

use crate::profile::Profile;

/// The engine loses nothing when it's cut off, so quitting doesn't wait long for it.
const LAST_WORDS: Duration = Duration::from_secs(2);

pub type Answer = Found<Reply>;
pub type Found<T> = BoxFuture<'static, Result<T, Problem>>;
pub type Events = UnboundedReceiver<Event>;

pub trait Engine {
    /// Carries out a command, even if nobody waits for the answer.
    fn run(&self, command: Command) -> Answer;

    // The library. Each reads away from the window's thread.

    fn page(&self, _: Query, _: Option<Cursor>, _most: usize) -> Found<Page> {
        nothing()
    }

    fn days(&self, _: Query) -> Found<Vec<Day>> {
        nothing()
    }

    fn choices(&self) -> Found<Choices> {
        nothing()
    }

    fn item(&self, _: Id) -> Found<Option<ItemDetails>> {
        nothing()
    }

    fn missing_files(&self, _: Vec<Id>) -> Found<Vec<MissingFile>> {
        nothing()
    }

    fn tags(&self) -> Found<Vec<Tag>> {
        nothing()
    }

    fn quick_tags(&self) -> Found<Vec<Tag>> {
        nothing()
    }

    fn suggest_tags(&self, _typed: String) -> Found<Vec<Tag>> {
        nothing()
    }

    /// Makes the demo show something else.
    #[cfg(debug_assertions)]
    fn show(&self, _: plop_core::Snapshot) {}
}

fn nothing<T: Default + Send + 'static>() -> Found<T> {
    async { Ok(T::default()) }.boxed()
}

struct Live {
    engine: Option<Arc<plop_core::Engine>>,
    runtime: Option<Runtime>,
}

pub type Started = Result<(Box<dyn Engine + Send>, Events), Problem>;

/// Starts the engine wherever it's called. The database is opened then, which can take a while
/// after an update.
pub fn starter(profile: &Profile) -> impl FnOnce() -> Started + Send + 'static {
    let options = options(profile);
    move || start(options)
}

fn start(options: Options) -> Started {
    let local = |message: String| Problem {
        kind: ProblemKind::Local,
        message,
    };
    let runtime =
        threads().map_err(|e| local(format!("Windows: Plop's threads couldn't start ({e}).")))?;
    std::fs::create_dir_all(&options.data_folder)
        .map_err(|e| local(format!("Disk: {}: {e}", options.data_folder.display())))?;

    let engine = {
        let _inside = runtime.enter();
        Arc::new(plop_core::Engine::start(options)?)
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
    Ok((Box::new(live), events))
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

impl Live {
    fn ask<T, F>(&self, ask: impl FnOnce(Arc<plop_core::Engine>) -> F) -> Found<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, Problem>> + Send + 'static,
    {
        let (Some(engine), Some(runtime)) = (self.engine.clone(), &self.runtime) else {
            return async { Err(closing()) }.boxed();
        };
        let running = runtime.spawn(ask(engine));
        async move { running.await.unwrap_or_else(|_| Err(closing())) }.boxed()
    }
}

impl Engine for Live {
    fn run(&self, command: Command) -> Answer {
        self.ask(|engine| async move { engine.run(command).await })
    }

    fn page(&self, query: Query, after: Option<Cursor>, most: usize) -> Found<Page> {
        self.ask(move |engine| async move { engine.library(query, after, most).await })
    }

    fn days(&self, query: Query) -> Found<Vec<Day>> {
        self.ask(|engine| async move { engine.library_days(query).await })
    }

    fn choices(&self) -> Found<Choices> {
        self.ask(|engine| async move { engine.library_choices().await })
    }

    fn item(&self, id: Id) -> Found<Option<ItemDetails>> {
        self.ask(move |engine| async move { engine.item(id).await })
    }

    fn missing_files(&self, items: Vec<Id>) -> Found<Vec<MissingFile>> {
        self.ask(|engine| async move { engine.look_for_files(items).await })
    }

    fn tags(&self) -> Found<Vec<Tag>> {
        self.ask(|engine| async move { engine.tags().await })
    }

    fn quick_tags(&self) -> Found<Vec<Tag>> {
        self.ask(|engine| async move { engine.quick_tags().await })
    }

    fn suggest_tags(&self, typed: String) -> Found<Vec<Tag>> {
        self.ask(|engine| async move { engine.suggest_tags(typed).await })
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

pub fn getting_ready() -> Problem {
    Problem {
        kind: ProblemKind::Local,
        message: "Plop is still getting ready. Try again in a moment.".into(),
    }
}
