//! Plop for Windows: receives messages, photos and files from your other devices.
#![windows_subsystem = "windows"]

mod alarms;
mod app;
mod dates;
#[cfg(debug_assertions)]
mod demo;
mod drafts;
mod engine;
mod health;
mod library;
mod notices;
mod outbox;
mod pace;
mod palette;
mod preferences;
mod present;
mod profile;
mod quick;
mod removal;
mod removing;
mod text;
mod theme;
mod things;
mod thumbnails;
mod tray;
mod ui;
mod updates;

use std::os::windows::process::CommandExt as _;
use std::process::{Command, ExitCode};
use std::rc::Rc;
use std::sync::{OnceLock, mpsc};
use std::time::Duration;

use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui::{App, GraphicalEnvironment, QuitMode, WindowingRequest};
use tracing_appender::rolling;
use velopack::VelopackApp;

use app::{Ask, Plop};
use health::Crashes;
use notices::Click;
use profile::Profile;

/// Stay in the tray, without a window. Windows and updates start Plop this way.
const BACKGROUND: &str = "--background";
/// Windows starts Plop this way for a click on a notification, and hands the click over later.
const TOAST: &str = "--toast";
/// This Plop replaces one that is about to end.
const RESTARTED: &str = "--restarted";
/// It replaces one that crashed, and when that happened follows.
const CRASHES: &str = "--crashes=";
/// Only shows the notification that Plop stays closed after crashing again and again.
const STAYS_CLOSED: &str = "--stays-closed";
const LOG_DAYS: usize = 7;

static ASKS: OnceLock<UnboundedSender<Ask>> = OnceLock::new();

fn main() -> ExitCode {
    if std::env::args().nth(1).as_deref() == Some(thumbnails::helper::ARGUMENT) {
        return match thumbnails::helper::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    // Before anything draws. If Windows refuses, only memory is at stake.
    let shielded = plop_os::process::keep_overlays_out();
    let mut profile = match Profile::find() {
        Ok(profile) => profile,
        Err(e) => {
            plop_os::process::tell_plainly("Plop", &format!("Plop couldn't start. {e}"));
            return ExitCode::FAILURE;
        }
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |wanted: &str| args.iter().any(|arg| arg == wanted);
    let is_demo = cfg!(debug_assertions) && has("--demo");
    if is_demo {
        profile.instance = "Plop-demo";
    }
    install_hooks(&profile);
    if has(STAYS_CLOSED) {
        let shown = register_notifications(&profile)
            .and_then(|()| profile.sender.show(&notices::stays_closed()));
        return if shown.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let wait = if has(RESTARTED) {
        Duration::from_secs(10)
    } else {
        Duration::ZERO
    };
    let Some(_only) = plop_os::instance::claim(profile.instance, wait) else {
        if has(BACKGROUND) || has(TOAST) {
            return ExitCode::SUCCESS;
        }
        let answer = plop_os::instance::send(profile.instance, "open");
        if answer.is_ok_and(|answer| answer == "ok") {
            return ExitCode::SUCCESS;
        }
        plop_os::process::tell_plainly(
            "Plop",
            "Plop is already running, but it doesn't answer. End it in Task Manager, then open it again.",
        );
        return ExitCode::FAILURE;
    };

    start_log(&profile);
    if let Err(e) = shielded {
        tracing::warn!(err = %e, "other programs' overlays may enter Plop and keep memory");
    }
    if !is_demo {
        let earlier = args.iter().find_map(|arg| arg.strip_prefix(CRASHES));
        restart_after_crashes(Crashes::from_argument(earlier.unwrap_or_default()));
    }
    run(Rc::new(profile), &args, is_demo);
    ExitCode::SUCCESS
}

/// Velopack starts Plop with special arguments while it installs, updates and uninstalls. Then
/// this doesn't return.
fn install_hooks(profile: &Profile) {
    // A second start must not install an update over a Plop that's receiving something.
    let running = plop_os::instance::is_running(profile.instance);
    VelopackApp::build()
        .set_auto_apply_on_startup(!running)
        .set_app_user_model_id(&profile.sender.id)
        .on_after_update_fast_callback(|version| {
            if !profile.is_dev {
                let _ = plop_os::startup::show_installed_version("Plop", &version.to_string());
            }
        })
        .on_before_uninstall_fast_callback(|_| {
            profile.unregister();
            // Set by Inlay's uninstaller when the person has it delete all files and data.
            if std::env::var_os("INLAY_DELETE_DATA").is_some_and(|value| value == "1") {
                engine::remove_for_good(profile);
            }
        })
        .run();
}

fn start_log(profile: &Profile) {
    // The first start has no folder yet.
    let _ = std::fs::create_dir_all(profile.logs());
    let writer = rolling::Builder::new()
        .rotation(rolling::Rotation::DAILY)
        .filename_prefix("plop")
        .filename_suffix("log")
        .max_log_files(LOG_DAYS)
        .build(profile.logs());
    // Without a log Plop still works.
    if let Ok(writer) = writer {
        let filter = tracing_subscriber::EnvFilter::try_from_env("PLOP_LOG")
            .unwrap_or_else(|_| "warn,plop=info,plop_core=info".into());
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(writer))
            .init();
    }
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "Plop starts");
}

/// A crash on GPUI's thread or in a driver ends Plop, and nothing would arrive any more. The
/// engine's own threads survive their panics.
fn restart_after_crashes(earlier: Crashes) {
    let start_over = move || {
        match earlier.after_another(jiff::Timestamp::now()) {
            Some(crashes) => start_plop(&[
                BACKGROUND,
                RESTARTED,
                &format!("{CRASHES}{}", crashes.to_argument()),
            ]),
            // A process of its own: this one may be too broken to show anything.
            None => start_plop(&[STAYS_CLOSED]),
        };
    };
    plop_os::process::on_crash(start_over.clone());
    let main_thread = std::thread::current().id();
    std::panic::set_hook(Box::new(move |panic| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(err = %panic, %backtrace, "Plop crashed");
        if std::thread::current().id() == main_thread || health::is_fatal(panic) {
            start_over();
            plop_os::process::end_now();
        }
    }));
}

/// Starts a new Plop, which waits until this one is gone.
fn start_again() -> bool {
    start_plop(&[BACKGROUND, RESTARTED])
}

fn start_plop(arguments: &[&str]) -> bool {
    const DETACHED_PROCESS: u32 = 0x8;
    std::env::current_exe().is_ok_and(|exe| {
        Command::new(exe)
            .args(arguments)
            .creation_flags(DETACHED_PROCESS)
            .spawn()
            .is_ok()
    })
}

fn run(profile: Rc<Profile>, args: &[String], is_demo: bool) {
    let has = |wanted: &str| args.iter().any(|arg| arg == wanted);
    let background = has(BACKGROUND) || has(TOAST);
    let windowing = if background {
        WindowingRequest::Headless
    } else {
        WindowingRequest::Windowed(GraphicalEnvironment::detect())
    };
    let quiet = profile.is_dev && has("--quiet");
    let scene = args
        .iter()
        .position(|arg| arg == "--demo")
        .and_then(|at| args.get(at + 1))
        .filter(|scene| !scene.starts_with('-'))
        .cloned();

    gpui::Application::with_platform(gpui_platform::current_platform(false))
        .with_assets(ui::Assets)
        .with_windowing(windowing)
        // Closing the window doesn't end Plop.
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            ui::bind_keys(cx);
            theme::load_font(cx);
            theme::refresh(cx);
            dates::refresh();
            let (sender, asks) = unbounded();
            let _ = ASKS.set(sender);
            listen(&profile, is_demo);

            let plop = Plop::start(profile, asks, cx);
            plop.update(cx, |plop, cx| {
                plop.quiet = quiet;
                show_tray(plop);
                #[cfg(debug_assertions)]
                if is_demo {
                    crate::demo::start(scene.as_deref(), plop, cx);
                    return;
                }
                let _ = scene;
                if !background {
                    plop.open(None, cx);
                }
                plop.start_engine(cx);
                plop.follow_shortcut(cx);
                plop.look_after_itself(cx);
            });
        });
}

fn ask(ask: Ask) {
    if let Some(asks) = ASKS.get() {
        let _ = asks.unbounded_send(ask);
    }
}

fn show_tray(plop: &mut Plop) {
    plop.show_tray(|command| ask(Ask::Tray(command.to_owned())));
}

/// Listens to other starts of Plop and to clicks on notifications.
fn listen(profile: &Profile, is_demo: bool) {
    let served = plop_os::instance::serve(profile.instance, |line| {
        let (reply, answer) = mpsc::channel();
        ask(Ask::Line(line.to_owned(), reply));
        answer
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_default()
    });
    if let Err(e) = served {
        tracing::error!(err = %e, "a second start can't reach this one");
    }
    if is_demo {
        return;
    }
    let registered = register_notifications(profile).and_then(|()| {
        profile
            .sender
            .serve_clicks(|sent| ask(Ask::Click(Click::decode(&sent))))
    });
    if let Err(e) = registered {
        tracing::error!(err = %e, "notifications may not work");
    }
}

fn register_notifications(profile: &Profile) -> std::io::Result<()> {
    const ICON: &[u8] = include_bytes!("../assets/app/plop.png");
    let icon = profile.data.join("plop.png");
    if std::fs::read(&icon).ok().as_deref() != Some(ICON) {
        std::fs::create_dir_all(&profile.data)?;
        std::fs::write(&icon, ICON)?;
    }
    let exe = std::env::current_exe()?;
    let command = format!("\"{}\" {TOAST}", exe.display());
    profile.sender.register(profile.name, &icon, &command)
}
