//! Settings.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::radio::RadioGroup;
use gpui_component::switch::Switch;
use gpui_component::{FocusableExt as _, h_flex, v_flex};
use plop_core::{Account, Command, Device, Id, Limits};
use plop_os::hotkey::Refused;
use plop_os::startup::Startup;

use super::scroll::reach;
use super::widgets::{
    self, Choice, choice, main_button, picker, plain_button, ringed, row, soft, status_line,
    strong, title,
};
use crate::app::{Asking, Plop};
use crate::outbox;
use crate::pace;
use crate::preferences::{OnClose, SHORTCUTS, is_missed_elsewhere};
use crate::present::{self, Tone};
use crate::quick::{Recording, Shortcut};
use crate::text::{keeps_words, plain};
use crate::theme::{Colors as _, color, em};
use crate::updates::Update;

/// Megabytes a second.
const LIMITS: [u64; 6] = [1, 2, 5, 10, 25, 50];

pub fn page(plop: &Entity<Plop>, handle: &ScrollHandle, cx: &App) -> AnyElement {
    widgets::page(
        "settings",
        handle,
        v_flex()
            .child(title("Settings", None).pb(px(20.)))
            .children(
                destinations(plop, cx).map(|content| reach("destinations", row(cx).child(content))),
            )
            .children(
                [
                    ("quick_send", quick_send(plop, cx)),
                    ("receive_folder", receive_folder(plop, cx)),
                    ("library", library(plop, cx)),
                    ("transfers", transfers(plop, cx)),
                    ("startup", startup(plop, cx)),
                    ("closing", closing(plop, cx)),
                    ("notifications", notifications(plop, cx)),
                    ("account", account(plop, cx)),
                    ("version", version(plop, cx)),
                ]
                .map(|(id, content)| reach(id, row(cx).child(content))),
            ),
    )
    .into_any_element()
}

/// A name and what it means, with a control at the right.
fn setting(
    name: &'static str,
    meaning: impl Into<gpui::SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> gpui::Div {
    h_flex()
        .flex_wrap()
        .gap(px(16.))
        .child(
            v_flex()
                .flex_1()
                .min_w(em(190.))
                .gap(px(3.))
                .child(strong(name))
                .child(soft(meaning, cx).line_height(em(20.))),
        )
        .child(div().flex_none().child(control))
}

/// Where new sends go. None when the server doesn't know such a choice, or there's none to make.
fn destinations(plop: &Entity<Plop>, cx: &App) -> Option<gpui::Div> {
    let snapshot = plop.read(cx).snapshot.as_ref()?;
    let this = snapshot.devices.iter().find(|d| d.this_device)?;
    let has_others = snapshot.devices.iter().any(Device::is_destination);
    if !snapshot.sending.has_defaults || !has_others {
        return None;
    }
    let name = |id: &Id| match *id == this.id {
        true => "This PC".to_owned(),
        false => present::short_device_name(snapshot, id),
    };
    let choices = |none: String, chosen: Option<Id>, can_be: fn(&&Device) -> bool| {
        let devices = snapshot.devices.iter().filter(can_be);
        let mut choices = vec![Choice {
            value: None,
            words: none,
            is_chosen: chosen.is_none(),
        }];
        choices.extend(devices.map(|d| Choice {
            value: Some(d.id),
            words: name(&d.id),
            is_chosen: chosen == Some(d.id),
        }));
        choices
    };
    let shown = |choices: &[Choice<Option<Id>>]| {
        let chosen = choices.iter().find(|choice| choice.is_chosen);
        chosen.map_or("Choose a device".to_owned(), |choice| choice.words.clone())
    };
    let run = |command: fn(Id, Option<Id>) -> Command| {
        let (plop, this) = (plop.clone(), this.id);
        move |to, cx: &mut App| {
            plop.update(cx, |plop, cx| plop.run_and_tell(command(this, to), cx));
        }
    };

    let own = choices(
        "The same as all devices".into(),
        this.default_destination,
        |d| d.is_destination(),
    );
    let own = picker(
        "own-default",
        "This PC sends to",
        shown(&own),
        own,
        run(|device, to| Command::SetDeviceDefault { device, to }),
        cx,
    );
    let all = choices(
        "No device".into(),
        snapshot.sending.default_destination,
        |d| d.trusted && d.can_receive,
    );
    let all = picker(
        "account-default",
        "All devices send to",
        shown(&all),
        all,
        run(|_, to| Command::SetAccountDefault { to }),
        cx,
    );
    let default = snapshot.default_destination();
    let default = default.and_then(|id| snapshot.devices.iter().find(|d| d.id == id));
    let now = default.and_then(|device| outbox::offline_words(device, snapshot));
    Some(
        v_flex()
            .gap(px(16.))
            .child(setting(
                "This PC sends to",
                "You can choose another device each time.",
                own,
                cx,
            ))
            .child(setting(
                "All devices send to",
                "Unless a device has its own choice.",
                all,
                cx,
            ))
            .children(now.map(|words| status_line(Tone::Calm, words, cx))),
    )
}

fn quick_send(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let this = plop.read(cx);
    let on = this.preferences.use_shortcut;
    let chosen = this.preferences.shortcut.as_deref();
    let shortcut = match &this.shortcut {
        Shortcut::Works(shortcut) => shortcut,
        _ => chosen.unwrap_or(SHORTCUTS[0]),
    };
    let control = Switch::new("shortcut")
        .focus_ring(false)
        .checked(on)
        .color(color(cx.colors().accent))
        .accessibility_label("Open Quick Send with a shortcut")
        .on_change({
            let plop = plop.clone();
            move |on, _, cx| plop.update(cx, |plop, cx| plop.use_shortcut(*on, cx))
        });
    let fails = matches!(this.shortcut, Shortcut::Refused(_) | Shortcut::NoneFree);
    let works = on && !fails;
    let meaning = if works {
        format!("{shortcut} opens a small window for sending, whatever you're doing.")
    } else {
        "A small window for sending. Open it from the menu of Plop's icon beside the clock.".into()
    };
    let refused = match &this.shortcut {
        Shortcut::Refused(Refused::Taken) => Some(format!(
            "Another program uses {shortcut}, so it can't open Quick Send. Choose another one."
        )),
        Shortcut::Refused(Refused::Types) => Some(format!(
            "Your keyboard types a character with {shortcut}, so it can't open Quick Send. Choose another one."
        )),
        Shortcut::Refused(Refused::Other(_)) => Some(format!(
            "Windows didn't let Plop use {shortcut}. Choose another one."
        )),
        Shortcut::NoneFree => Some(
            "Plop's own shortcuts are taken on this PC, so none opens Quick Send. Choose another one."
                .into(),
        ),
        Shortcut::Off | Shortcut::Works(_) => None,
    };
    let missed = (works && is_missed_elsewhere(shortcut))
        .then(|| format!("Other programs don't get {shortcut} while Plop runs."));
    let change = match &this.recording {
        Some(recording) => record(plop, recording, cx).into_any_element(),
        None => h_flex()
            .child(
                plain_button("change-shortcut", "Change shortcut", cx).on_click({
                    let plop = plop.clone();
                    move |_, window, cx| {
                        plop.update(cx, |plop, cx| plop.record_shortcut(window, cx));
                    }
                }),
            )
            .into_any_element(),
    };
    v_flex()
        .gap(px(12.))
        .child(setting(
            "Quick Send",
            meaning,
            ringed("shortcut", 10., control),
            cx,
        ))
        .children(refused.map(|words| status_line(Tone::Warning, words, cx)))
        .children(missed.map(|words| status_line(Tone::Calm, words, cx)))
        .when(on, |s| s.child(change))
}

/// Listens to the keys of a new shortcut.
fn record(plop: &Entity<Plop>, recording: &Recording, cx: &App) -> gpui::Div {
    let p = cx.colors();
    let plop = plop.clone();
    let words = "Press the new shortcut. Esc keeps the old one.";
    let listener = div()
        .id("new-shortcut")
        .role(gpui::Role::Button)
        .aria_label(words)
        .track_focus(&recording.focus)
        .key_context("Shortcut")
        .px(px(16.))
        .py(px(10.))
        .rounded(px(12.))
        .border_2()
        .border_color(color(p.accent))
        .bg(color(p.surface))
        .child(words)
        .on_key_down(move |event, _, cx| {
            cx.stop_propagation();
            plop.update(cx, |plop, cx| match event.keystroke.key.as_str() {
                "escape" => plop.stop_recording(cx),
                _ => plop.record(&event.keystroke, cx),
            });
        });
    let problem = recording.problem.map(str::to_owned);
    v_flex()
        .gap(px(10.))
        .child(h_flex().child(listener))
        .children(problem.map(|words| status_line(Tone::Warning, words, cx)))
}

pub fn receive_folder(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let snapshot = plop.read(cx).snapshot.as_ref();
    let folder = snapshot.map_or(String::new(), |s| {
        s.settings.receive_folder.display().to_string()
    });
    let button = plain_button("choose-folder", "Change", cx)
        .accessibility_label("Change where files are saved")
        .on_click({
            let plop = plop.clone();
            move |_, _, cx| plop.update(cx, Plop::choose_receive_folder)
        });
    setting("Files are saved in", folder, button, cx)
}

/// How long the library is kept, and a copy of it.
fn library(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let snapshot = plop.read(cx).snapshot.as_ref();
    let keeps = snapshot.and_then(|s| s.settings.library_keeps);
    let words = |days: Option<u32>| days.map_or("Forever".to_owned(), keeps_words);
    let mut periods = vec![None, Some(30), Some(90), Some(365), Some(1095)];
    if !periods.contains(&keeps) {
        periods.push(keeps);
    }
    let choices = periods
        .into_iter()
        .map(|days| Choice {
            value: days,
            words: words(days),
            is_chosen: days == keeps,
        })
        .collect();
    let choose = {
        let plop = plop.clone();
        move |days: Option<u32>, cx: &mut App| {
            plop.update(cx, |plop, cx| match days {
                Some(days) if Some(days) != keeps => plop.ask(Some(Asking::Keeps(days)), cx),
                Some(_) => {}
                None => plop.run_and_tell(Command::SetLibraryKeeps { days: None }, cx),
            });
        }
    };
    let picker = picker(
        "keeps",
        "Keep the list of what you received and sent",
        words(keeps),
        choices,
        choose,
        cx,
    );
    let meaning = match keeps {
        None => "Plop forgets nothing unless you remove it.",
        Some(_) => {
            "Older things leave the list as time passes. Favorites stay. Received files and messages stay in the folder."
        }
    };
    let export = plain_button("export", "Save as a file", cx)
        .accessibility_label("Save the list as a file")
        .on_click({
            let plop = plop.clone();
            move |_, _, cx| plop.update(cx, Plop::export_library)
        });
    v_flex()
        .gap(px(16.))
        .child(setting("Keep the list for", meaning, picker, cx))
        .child(setting(
            "A copy of the list",
            "Everything you received and sent, as a JSON file. Your files aren't in it.",
            export,
            cx,
        ))
}

/// How fast transfers may go, and which way.
fn transfers(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let settings = plop.read(cx).snapshot.as_ref().map(|s| &s.settings);
    let limits = settings.map(|s| s.limits).unwrap_or_default();
    let is_direct = settings.is_some_and(|s| s.direct);
    let limit = |id, label, chosen: Option<u64>, change: fn(&mut Limits, Option<u64>)| {
        let words = |limit: Option<u64>| limit.map_or("No limit".to_owned(), pace::limit);
        let mut speeds = vec![None];
        speeds.extend(LIMITS.map(|megabytes| Some(megabytes << 20)));
        if !speeds.contains(&chosen) {
            speeds.push(chosen);
        }
        let choices = speeds.into_iter().map(|speed| Choice {
            value: speed,
            words: words(speed),
            is_chosen: speed == chosen,
        });
        let plop = plop.clone();
        let choose = move |speed, cx: &mut App| {
            plop.update(cx, |plop, cx| {
                let now = plop.snapshot.as_ref().map(|s| s.settings.limits);
                let mut limits = now.unwrap_or_default();
                change(&mut limits, speed);
                let Limits { up, down } = limits;
                plop.run_and_tell(Command::SetLimits { up, down }, cx);
            });
        };
        picker(id, label, words(chosen), choices.collect(), choose, cx)
    };
    let up = limit("limit-up", "Speed limit for sending", limits.up, |l, up| {
        l.up = up;
    });
    let down = limit(
        "limit-down",
        "Speed limit for receiving",
        limits.down,
        |l, down| l.down = down,
    );
    let direct = Switch::new("direct")
        .focus_ring(false)
        .checked(is_direct)
        .color(color(cx.colors().accent))
        .accessibility_label("Allow direct connections")
        .on_change({
            let plop = plop.clone();
            move |on, _, cx| {
                let command = Command::SetDirect { on: *on };
                plop.update(cx, |plop, cx| plop.run_and_tell(command, cx));
            }
        });
    v_flex()
        .gap(px(16.))
        .child(setting(
            "Speed limit for sending",
            "For everything this PC sends, all together.",
            up,
            cx,
        ))
        .child(setting(
            "Speed limit for receiving",
            "For everything that arrives here, all together.",
            down,
            cx,
        ))
        .child(setting(
            "Allow direct connections",
            "Files go straight between your devices when they can, not through your server.",
            ringed("direct", 10., direct),
            cx,
        ))
}

pub fn startup(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let state = plop.read(cx).startup;
    let plop = plop.clone();
    let control = Switch::new("startup")
        .focus_ring(false)
        .checked(state == Startup::On)
        .color(color(cx.colors().accent))
        .accessibility_label("Start Plop with Windows")
        .on_change(move |on, _, cx| plop.update(cx, |plop, cx| plop.set_startup(*on, cx)));
    let meaning = match state {
        Startup::On | Startup::Off => "Plop starts quietly, so nothing you send has to wait.",
        Startup::TurnedOffInWindows => {
            "This was turned off in Windows' own settings. Turn it on here to use it again."
        }
    };
    setting(
        "Start with Windows",
        meaning,
        ringed("startup", 10., control),
        cx,
    )
}

fn closing(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let on_close = plop.read(cx).preferences.on_close;
    let plop = plop.clone();
    v_flex()
        .gap(px(12.))
        .child(strong("When you close the window"))
        .child(
            RadioGroup::vertical("on-close")
                .child(choice(
                    "keep",
                    "Keep receiving, with an icon beside the clock",
                ))
                .child(choice("quit", "Quit Plop"))
                .selected_index(Some(usize::from(on_close == OnClose::Quit)))
                .on_change(move |chosen, _, cx| {
                    let on_close = match chosen {
                        0 => OnClose::KeepRunning,
                        _ => OnClose::Quit,
                    };
                    plop.update(cx, |plop, cx| plop.change(cx, |p| p.on_close = on_close));
                }),
        )
}

fn notifications(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let this = plop.read(cx);
    let on = this.preferences.notifications;
    let blocked = on && !this.is_demo && this.profile.sender.is_turned_off_in_windows();
    let plop = plop.clone();
    let control = Switch::new("notifications")
        .focus_ring(false)
        .checked(on)
        .color(color(cx.colors().accent))
        .accessibility_label("Show notifications")
        .on_change(move |on, _, cx| {
            plop.update(cx, |plop, cx| plop.change(cx, |p| p.notifications = *on));
        });
    v_flex()
        .gap(px(12.))
        .child(setting(
            "Notifications",
            "Tells you when something arrives, couldn't be sent, or a device wants to join.",
            ringed("notifications", 10., control),
            cx,
        ))
        .when(blocked, |s| {
            s.child(status_line(
                Tone::Warning,
                "Windows is set not to show them. Turn them on for Plop in Windows' notification settings.".into(),
                cx,
            ))
        })
}

fn account(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let Some(Account::Ready(signed_in)) = plop.read(cx).snapshot.as_ref().map(|s| &s.account)
    else {
        return div();
    };
    let ask = |question: fn() -> Asking| {
        let plop = plop.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            plop.update(cx, |plop, cx| plop.ask(Some(question()), cx));
        }
    };
    let server = signed_in.server.trim_end_matches('/');
    let server = server.strip_prefix("https://").unwrap_or(server);
    v_flex()
        .gap(px(14.))
        .child(v_flex().gap(px(3.)).child(strong("Account")).child(soft(
            format!(
                "Signed in to {} as {}",
                plain(server),
                plain(&signed_in.username)
            ),
            cx,
        )))
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(10.))
                .child(
                    plain_button("password", "Change password", cx)
                        .on_click(ask(|| Asking::ChangePassword)),
                )
                .child(plain_button("sign-out", "Sign out", cx).on_click(ask(|| Asking::SignOut))),
        )
}

fn version(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let update = &plop.read(cx).update;
    let act = |action: fn(&mut Plop, &mut gpui::Context<Plop>)| {
        let plop = plop.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| plop.update(cx, action)
    };
    let button = match update {
        Update::Ready(_) => {
            Some(main_button("install", "Install now").on_click(act(Plop::ask_to_install)))
        }
        Update::NotInstalled | Update::Checking => None,
        _ => Some(plain_button("check", "Check now", cx).on_click(act(Plop::check_for_update))),
    };
    h_flex()
        .gap(px(16.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(strong(concat!("Version ", env!("CARGO_PKG_VERSION"))))
                .child(soft(update.words(), cx).line_height(em(20.))),
        )
        .children(button)
}
