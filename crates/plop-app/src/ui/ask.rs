//! Questions in front of everything else: about devices, the library, tags and the account, and
//! ending Plop while something is arriving.

use std::mem::discriminant;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, NoAction, ParentElement as _, Point, Render,
    ScrollHandle, SharedString, Styled as _, Subscription, Window, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::radio::RadioGroup;
use gpui_component::{FocusableExt as _, WindowExt as _, h_flex, v_flex};
use plop_core::{Command, Connection, Id, Private, Problem, ProblemKind, TagChange, TransferState};

use super::scroll::{reach, scroll, scroll_by_key};
use super::widgets::{
    FirstClick, big, choice as choice_button, main_button, plain_button, ringed, row, soft,
    status_line, strong,
};
use crate::app::{Asking, Plop};
use crate::present::{self, Tone};
use crate::removal::{Choice, Inboxes, Removal};
use crate::text::{keeps_words, plain, shorten};
use crate::theme::{Colors as _, color, em};

/// Enter presses the button that has the focus, instead of closing the question.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("enter", NoAction {}, Some("Ask"))]);
}

type Act = fn(&mut Ask, &mut Context<Ask>);

pub struct Ask {
    plop: Entity<Plop>,
    password: Entity<InputState>,
    again: Entity<InputState>,
    /// A device's or a tag's name.
    name: Entity<InputState>,
    /// Has the keyboard until it's moved to a button, so the words can be scrolled.
    focus: FocusHandle,
    /// For the words, where there's no room for all of them.
    scroll: ScrollHandle,
    first_click: FirstClick,
    busy: bool,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl Ask {
    pub fn open(plop: Entity<Plop>, window: &mut Window, cx: &mut App) {
        let ask = cx.new(|cx| Self::new(plop.clone(), window, cx));
        let first = match plop.read(cx).asking {
            Some(Asking::ChangePassword) => ask.read(cx).password.focus_handle(cx),
            Some(Asking::Rename(_) | Asking::NewTag | Asking::RenameTag(_)) => {
                ask.read(cx).name.focus_handle(cx)
            }
            _ => ask.read(cx).focus.clone(),
        };
        window.defer(cx, move |window, cx| first.focus(window, cx));
        window.open_dialog(cx, move |dialog, window, cx| {
            let plop = plop.clone();
            let p = cx.colors();
            let most = window.viewport_size().width - px(32.);
            dialog
                .w(px(500. * cx.text_scale()).min(most))
                .close_button(false)
                .bg(color(p.surface))
                .border_color(color(p.border))
                .rounded(px(16.))
                // Room for the ring around the control that has the focus.
                .child(
                    ask.read(cx)
                        .first_click
                        .guard(div())
                        .p(px(4.))
                        .key_context("Ask")
                        .track_focus(&ask.read(cx).focus)
                        .on_key_down({
                            let ask = ask.clone();
                            move |event, window, cx| {
                                if scroll_by_key(&ask.read(cx).scroll, &event.keystroke.key) {
                                    cx.stop_propagation();
                                    window.refresh();
                                }
                            }
                        })
                        .child(ask.clone()),
                )
                .on_ok(|_, _, _| false)
                .on_close(move |_, _, cx| plop.update(cx, |plop, cx| plop.ask(None, cx)))
        });
    }

    fn new(plop: Entity<Plop>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = match (&plop.read(cx).asking, &plop.read(cx).snapshot) {
            (Some(Asking::Rename(id)), Some(s)) => {
                let device = s.devices.iter().find(|d| d.id == *id);
                device.map(|d| plain(&d.name)).unwrap_or_default()
            }
            (Some(Asking::RenameTag(id)), _) => {
                let tag = plop.read(cx).tag(id);
                tag.map(|tag| plain(&tag.name)).unwrap_or_default()
            }
            _ => String::new(),
        };
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
        let mut secret = || cx.new(|cx| InputState::new(window, cx).masked(true));
        let (password, again) = (secret(), secret());
        let mut kind = plop.read(cx).asking.as_ref().map(discriminant);
        let follow = cx.observe_in(&plop, window, move |this, plop, window, cx| {
            let now = plop.read(cx).asking.as_ref().map(discriminant);
            if std::mem::replace(&mut kind, now) != now && now.is_some() {
                this.first_click.wait();
                this.focus.focus(window, cx);
                this.scroll.set_offset(Point::default());
            }
            cx.notify();
        });
        let mut subscriptions = vec![
            follow,
            // A button may go while it has the keyboard, once there's nothing left to do.
            cx.on_focus_lost(window, |this, window, cx| {
                if this.plop.read(cx).asking.is_some() {
                    this.focus.focus(window, cx);
                }
            }),
        ];
        for field in [&password, &again, &name] {
            subscriptions.push(cx.subscribe(field, |this, field, event: &InputEvent, cx| {
                if !matches!(event, InputEvent::PressEnter { .. }) {
                    return;
                }
                if field == this.name {
                    match this.plop.read(cx).asking {
                        Some(Asking::NewTag) => this.make_tag(cx),
                        Some(Asking::RenameTag(_)) => this.rename_tag(cx),
                        _ => this.rename(cx),
                    }
                } else {
                    this.change_password(cx);
                }
            }));
        }
        Self {
            plop,
            password,
            again,
            name,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            first_click: FirstClick::default(),
            busy: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.plop.update(cx, |plop, cx| plop.ask(None, cx));
    }

    /// Runs a command, then closes the question or says why it didn't work. If someone closed it
    /// meanwhile, that's told on the page instead.
    fn run(
        &mut self,
        command: Command,
        done: &'static str,
        failed: impl FnOnce(&mut Self, Problem, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let plop = self.plop.clone();
        let answer = plop.read(cx).run(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            cx.update(|cx| {
                // It's gone once the question is closed.
                match (answer, this.upgrade()) {
                    (Ok(_), open) => {
                        plop.update(cx, |plop, cx| plop.tell(Tone::Good, done, cx));
                        if let Some(this) = open {
                            this.update(cx, Self::close);
                        }
                    }
                    (Err(problem), Some(this)) => this.update(cx, |this, cx| {
                        this.busy = false;
                        this.error = Some(present::problem_words(&problem));
                        failed(this, problem, cx);
                        cx.notify();
                    }),
                    (Err(problem), None) => {
                        let words = present::problem_words(&problem);
                        plop.update(cx, |plop, cx| plop.tell(Tone::Bad, words, cx));
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn change_password(&mut self, cx: &mut Context<Self>) {
        let password = self.password.read(cx).value();
        if password.is_empty() || password != self.again.read(cx).value() {
            self.error = Some(if password.is_empty() {
                "Type a new password.".into()
            } else {
                "The two passwords aren't the same.".into()
            });
            cx.notify();
            return;
        }
        let password = Private(password.to_string());
        self.run(
            Command::ChangePassword { password },
            "Your password was changed.",
            |_, _, _| {},
            cx,
        );
    }

    fn rename(&mut self, cx: &mut Context<Self>) {
        let Some(Asking::Rename(device)) = self.plop.read(cx).asking else {
            return;
        };
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.error = Some("Type a name.".into());
            cx.notify();
            return;
        }
        self.run(
            Command::Rename { device, name },
            "The device has a new name.",
            |_, _, _| {},
            cx,
        );
    }

    fn typed_name(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.error = Some("Type a name.".into());
            cx.notify();
            return None;
        }
        Some(name)
    }

    fn make_tag(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.typed_name(cx) else {
            return;
        };
        let known = self.plop.read(cx).tags.iter();
        let is_known = known
            .map(|tag| tag.name.to_lowercase())
            .any(|known| known == name.to_lowercase());
        if is_known {
            self.error = Some("There's a tag with that name already.".into());
            cx.notify();
            return;
        }
        let command = Command::CreateTag { name, color: None };
        self.run(command, "The tag was made.", |_, _, _| {}, cx);
    }

    fn rename_tag(&mut self, cx: &mut Context<Self>) {
        let Some(Asking::RenameTag(tag)) = self.plop.read(cx).asking else {
            return;
        };
        let Some(name) = self.typed_name(cx) else {
            return;
        };
        let command = Command::ChangeTag {
            tag,
            change: TagChange::Name(name),
        };
        let failed = move |this: &mut Self, problem: Problem, cx: &mut Context<Self>| {
            if let ProblemKind::TagExists(into) = problem.kind {
                this.error = None;
                let merging = Asking::MergeTag { tag, into };
                this.plop.update(cx, |plop, cx| plop.ask(Some(merging), cx));
            }
        };
        self.run(command, "The tag has a new name.", failed, cx);
    }

    /// Does what was asked about, when there's nothing to correct if it fails.
    fn go_ahead(&mut self, cx: &mut Context<Self>) {
        self.plop.update(cx, |plop, cx| {
            let (command, meanwhile, done) = match plop.asking.clone() {
                Some(Asking::Forget(chosen)) => {
                    return plop.go_ahead("Removing…", |plop, _| plop.forget(chosen), cx);
                }
                Some(Asking::Delete(chosen)) => {
                    return plop.go_ahead("Deleting…", |plop, cx| plop.delete(chosen, cx), cx);
                }
                Some(Asking::Keeps(days)) => (
                    Command::SetLibraryKeeps { days: Some(days) },
                    "Removing older things…",
                    "Plop keeps the list for that long from now on.",
                ),
                Some(Asking::MergeTag { tag, into }) => (
                    Command::MergeTags { tag, into },
                    "Merging the tags…",
                    "The tags were merged.",
                ),
                Some(Asking::DeleteTag(tag)) => (
                    Command::DeleteTag { tag },
                    "Deleting the tag…",
                    "The tag was deleted.",
                ),
                _ => return,
            };
            let work = |plop: &Plop, _: &App| {
                let answer = plop.run(command);
                async move { answer.await.map(|_| (Tone::Good, done.to_owned())) }
            };
            plop.go_ahead(meanwhile, work, cx);
        });
    }

    fn redirect(&mut self, cx: &mut Context<Self>) {
        let Some(Asking::Redirect { transfer, to }) = self.plop.read(cx).asking else {
            return;
        };
        let Some(to) = to else {
            self.error = Some("Choose a device first.".into());
            return cx.notify();
        };
        self.plop
            .update(cx, |plop, cx| plop.redirect(transfer, to, cx));
    }

    /// The devices something could go to instead. Or why there's none, and false.
    fn other_devices(
        &self,
        transfer: Id,
        chosen: Option<Id>,
        cx: &mut Context<Self>,
    ) -> (Div, bool) {
        const TITLE: &str = "Send to another device";
        let plop = self.plop.read(cx);
        let Some((sent, snapshot)) = plop.on_way(&transfer) else {
            let transfers = plop.snapshot.iter().flat_map(|s| &s.transfers);
            let mut transfers = transfers.filter(|t| t.state == TransferState::Delivered);
            let words = match transfers.find(|t| t.id == transfer) {
                Some(sent) => format!("{} received it already.", present::peer_name(sent)),
                None => "This isn't on its way any more.".to_owned(),
            };
            return (question(TITLE, words), false);
        };
        let first = present::peer_name(sent);
        let words = match sent.redirect_to {
            Some(to) => {
                let name = present::short_device_name(snapshot, &to);
                format!("It's about to go to {name} instead of {first}. You can still change that.")
            }
            None => format!(
                "{first} hasn't received this yet. It's canceled there, and goes to the device you choose."
            ),
        };
        let others: Vec<(Id, String, &'static str)> = present::other_devices(sent, snapshot)
            .map(|device| {
                let name = present::short_device_name(snapshot, &device.id);
                (device.id, name, present::presence(device).1)
            })
            .collect();
        if others.is_empty() {
            let words = "There's no other device it could go to.";
            return (question(TITLE, words), false);
        }
        let ids: Vec<Id> = others.iter().map(|(id, ..)| *id).collect();
        let place = |id| ids.iter().position(|known| *known == id);
        let group = RadioGroup::vertical("other devices")
            .children(others.iter().map(|(id, name, presence)| {
                choice_button(SharedString::from(format!("to {id}")), name.clone())
                    .accessibility_label(format!("{name}, {presence}"))
                    .child(soft(*presence, cx))
            }))
            .selected_index(chosen.and_then(place))
            .on_change(cx.listener(move |this, chosen: &usize, _, cx| {
                this.error = None;
                let to = ids.get(*chosen).copied();
                this.plop.update(cx, |plop, cx| {
                    if let Some(Asking::Redirect { to: chosen, .. }) = &mut plop.asking {
                        *chosen = to;
                    }
                    cx.notify();
                });
            }));
        let content = question(TITLE, words).child(reach("other devices", group));
        (content, true)
    }

    /// The question about the library or a tag: its title, what happens, and the word to agree.
    fn about_things(&self, cx: &App) -> Option<(String, String, &'static str)> {
        let plop = self.plop.read(cx);
        let tag = |id| {
            let tag = plop.tag(id);
            let name = tag.map_or("a tag".to_owned(), |tag| {
                format!("“{}”", shorten(&plain(&tag.name), present::SHORT_NAME))
            });
            (name, tag.map_or(0, |tag| tag.count as usize))
        };
        Some(match plop.asking.as_ref()? {
            Asking::Forget(chosen) => {
                let (title, words) = chosen.forget_question();
                (title, words, "Remove")
            }
            Asking::Delete(chosen) => {
                let (title, words) = chosen.delete_question();
                (title, words, "Delete")
            }
            Asking::Keeps(days) => {
                let connection = plop.snapshot.as_ref().map(|s| &s.connection);
                (
                    format!("Keep the list for {}?", keeps_words(*days)),
                    what_keeping_does(connection == Some(&Connection::Online)),
                    "Remove older things",
                )
            }
            Asking::MergeTag { tag: old, into } => {
                let ((old, _), (into, _)) = (tag(old), tag(into));
                (
                    format!("Merge {old} into {into}?"),
                    format!(
                        "Everything tagged {old} gets the tag {into} instead, on all your devices. This can't be undone."
                    ),
                    "Merge",
                )
            }
            Asking::DeleteTag(id) => {
                let (name, things) = tag(id);
                let things = match things {
                    0 => "It isn't on anything on this PC.".to_owned(),
                    1 => "It's removed from 1 thing. The thing itself stays.".to_owned(),
                    things => {
                        format!("It's removed from {things} things. The things themselves stay.")
                    }
                };
                (
                    format!("Delete the tag {name}?"),
                    format!("{things} It's deleted on all your devices. This can't be undone."),
                    "Delete tag",
                )
            }
            _ => return None,
        })
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        let plop = self.plop.read(cx);
        let (Some(Asking::Remove(removal)), Some(snapshot)) = (&plop.asking, &plop.snapshot) else {
            return;
        };
        let device = removal.device;
        let Some(command) = removal.command(snapshot.sending.can_keep_received) else {
            self.error = Some("Choose what happens to each device first.".into());
            cx.notify();
            return;
        };
        let failed = move |this: &mut Self, problem: Problem, cx: &mut Context<Self>| {
            // Another device may have changed something meanwhile, so there's more to choose.
            if problem.kind == ProblemKind::Refused {
                this.plop
                    .update(cx, |plop, cx| plop.ask_to_remove(device, cx));
            }
        };
        self.run(command, "The device was removed.", failed, cx);
    }

    /// The buttons below a question. The first one changes nothing.
    fn buttons(
        &self,
        stay: &'static str,
        go: &'static str,
        act: Act,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.buttons_or_only_one(stay, Some((go, act)), cx)
    }

    fn buttons_or_only_one(
        &self,
        stay: &'static str,
        go: Option<(&'static str, Act)>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        // While something arrives, staying is the better answer.
        let asking = &self.plop.read(cx).asking;
        // Closing it wouldn't stop what's being done.
        let stay = if self.busy { "Close" } else { stay };
        let safest = matches!(asking, Some(Asking::Quit | Asking::Install));
        v_flex()
            .gap(px(14.))
            .children(
                self.error
                    .clone()
                    .map(|words| status_line(Tone::Bad, words, cx)),
            )
            .children(self.plop.read(cx).asks_next().map(|next| {
                soft(next, cx)
                    .debug_selector(|| "asks next".into())
                    .line_height(em(22.))
            }))
            .child(
                h_flex()
                    .debug_selector(|| "buttons".into())
                    .justify_end()
                    .gap(px(10.))
                    .child(
                        if safest {
                            main_button("stay", stay)
                        } else {
                            plain_button("stay", stay, cx)
                        }
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .children(go.map(|(go, act)| {
                        div().debug_selector(|| "go".into()).child(
                            if safest {
                                plain_button("go", go, cx)
                            } else {
                                main_button("go", go)
                            }
                            .loading(self.busy)
                            .on_click(cx.listener(move |this, _, _, cx| act(this, cx))),
                        )
                    })),
            )
    }

    fn removal(&self, removal: &Removal, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let snapshot = self.plop.read(cx).snapshot.clone();
        let Some(snapshot) = snapshot else {
            return div().into_any_element();
        };
        let name = present::device_name(&snapshot, &removal.device);
        let words = if removal.lost.is_empty() {
            "It's signed out and can't send to or receive from your devices any more."
        } else {
            "It approved the devices below, so your devices would stop trusting them too. Keep only those you know."
        };
        // Everything else in the dialog has to stay visible, the buttons above all.
        let height = window.viewport_size().height;
        let mut inboxes = Self::inboxes(removal, &name, snapshot.sending.can_keep_received, cx);
        // In a small window or below a message, it scrolls together with the list.
        let is_apart = removal.lost.is_empty() || self.error.is_none() && height >= px(600.);
        let below = if is_apart { inboxes.take() } else { None };
        let taken = if below.is_some() { px(435.) } else { px(300.) };
        let room = (height - taken).clamp(px(120.), px(400.));
        // With large text there's room for nothing that scrolls by itself.
        let is_large = cx.text_scale() > 1.2;
        let title = format!("Remove {}?", shorten(&name, present::SHORT_NAME));
        let content = question(title, words)
            .children((!removal.lost.is_empty()).then(|| {
                let lost = v_flex()
                    .children(removal.lost.iter().map(|(lost, choice)| {
                        let id = lost.id;
                        let name = plain(&lost.name);
                        let selector = format!("lost {name}");
                        let row = row(cx)
                            .debug_selector(|| selector)
                            .child(
                                v_flex().child(strong(name).truncate()).child(
                                    soft(
                                        format!(
                                            "Code {}. {}",
                                            id.short(),
                                            present::approved_by(&snapshot, &lost.approved_by)
                                                .unwrap_or_default()
                                        ),
                                        cx,
                                    )
                                    .line_clamp(2),
                                ),
                            )
                            .child(
                                RadioGroup::horizontal(gpui::SharedString::from(format!(
                                    "choice {id}"
                                )))
                                .child(choice_button("keep", "Keep"))
                                .child(choice_button("remove", "Remove too"))
                                .selected_index(choice.map(|c| usize::from(c == Choice::Remove)))
                                .on_change(cx.listener(
                                    move |this, chosen: &usize, _, cx| {
                                        let choice = match chosen {
                                            0 => Choice::Keep,
                                            _ => Choice::Remove,
                                        };
                                        this.error = None;
                                        this.plop.update(cx, |plop, cx| {
                                            if let Some(Asking::Remove(removal)) = &mut plop.asking
                                            {
                                                removal.choose(&id, choice);
                                            }
                                            cx.notify();
                                        });
                                    },
                                )),
                            );
                        reach(gpui::SharedString::from(format!("lost {id}")), row)
                    }))
                    .children(inboxes);
                match is_large {
                    true => lost.into_any_element(),
                    false => scroll("lost", lost).max_height(room).into_any_element(),
                }
            }))
            .children(below);
        let buttons = self.buttons("Cancel", "Remove", Self::remove, cx);
        if is_large || self.plop.read(cx).asks_next().is_some() {
            return self.whole(content, buttons, window, cx);
        }
        let all = v_flex().gap(px(16.)).child(content).child(buttons);
        all.into_any_element()
    }
}

impl Ask {
    /// Asks what becomes of the things a phone or browser received. Older servers don't pass the
    /// answer on, and then everything is erased.
    fn inboxes(
        removal: &Removal,
        name: &str,
        has_choice: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let is_below_others = !removal.lost.is_empty();
        let [always, erase, erased, keep, kept] = match removal.inboxes() {
            Inboxes::None => return None,
            Inboxes::Its => [
                "The Inbox is erased when Plop next opens there.",
                "Erase its Inbox",
                "What it received is erased when Plop next opens there, not before.",
                "Keep it there",
                "Whoever has the device can still open what it received.",
            ],
            Inboxes::Theirs => [
                "Each Inbox is erased when Plop next opens there.",
                "Erase their Inboxes",
                "Each is erased when Plop next opens there, not before.",
                "Keep them there",
                "Whoever has the devices can still open what they received.",
            ],
        };
        let section = v_flex()
            .debug_selector(|| "inboxes".into())
            .gap(px(8.))
            .line_height(em(22.))
            .when(is_below_others, |section| {
                // Without its name, "it" could be the device right above.
                let whose = match removal.inboxes() {
                    Inboxes::Theirs => "On every phone and browser you remove here:".to_owned(),
                    _ => format!("On {name}:"),
                };
                section
                    .pt(px(16.))
                    .border_t_1()
                    .border_color(color(cx.colors().border))
                    .child(div().truncate().child(whose))
            });
        if !has_choice {
            return Some(section.child(always).into_any_element());
        }
        let answer = |id, words: &'static str, why: &'static str| {
            choice_button(id, words)
                .accessibility_label(format!("{words}. {why}"))
                .child(soft(why, cx))
        };
        let group = RadioGroup::vertical("inboxes")
            .child(answer("erase", erase, erased))
            .child(answer("keep", keep, kept))
            .selected_index(Some(usize::from(removal.keep_received)))
            .on_change(cx.listener(|this, chosen: &usize, _, cx| {
                let keep_received = *chosen == 1;
                this.plop.update(cx, |plop, cx| {
                    if let Some(Asking::Remove(removal)) = &mut plop.asking {
                        removal.keep_received = keep_received;
                    }
                    cx.notify();
                });
            }));
        Some(reach("inboxes", section.child(group)).into_any_element())
    }
}

impl Ask {
    /// A question whose buttons stay in sight, however large the text and small the window.
    fn whole(
        &self,
        content: Div,
        buttons: impl IntoElement,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let mut lines = if self.error.is_some() { 120. } else { 60. };
        if self.plop.read(cx).asks_next().is_some() {
            lines += 60.;
        }
        let taken = px(65. + lines * cx.text_scale());
        let most = (window.viewport_size().height - taken).max(px(80.));
        // Room for the ring around the control that has the focus.
        let content = scroll("question", content.p(px(4.)).pr(px(16.)))
            .max_height(most)
            .handle(self.scroll.clone())
            .shows_bar();
        v_flex()
            .gap(px(12.))
            .child(div().m(px(-4.)).child(content))
            .child(buttons)
            .into_any_element()
    }
}

impl Render for Ask {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let removal = match &self.plop.read(cx).asking {
            Some(Asking::Remove(removal)) => Some(removal.clone()),
            _ => None,
        };
        if let Some(removal) = removal {
            return self.removal(&removal, window, cx);
        }
        if let Some((title, words, go)) = self.about_things(cx) {
            let buttons = self.buttons("Cancel", go, Self::go_ahead, cx);
            return self.whole(question(title, words), buttons, window, cx);
        }
        if let Some(Asking::Redirect { transfer, to }) = self.plop.read(cx).asking {
            let (content, can_go) = self.other_devices(transfer, to, cx);
            let (stay, go): (_, Option<(_, Act)>) = match can_go {
                true => ("Cancel", Some(("Send there", Self::redirect))),
                false => ("Close", None),
            };
            let buttons = self.buttons_or_only_one(stay, go, cx);
            return self.whole(content, buttons, window, cx);
        }
        let (content, buttons) = match &self.plop.read(cx).asking {
            Some(Asking::Quit) => (
                question(
                    "Something is still on its way",
                    "If you quit now, it stops and goes on the next time Plop runs.",
                ),
                self.buttons(
                    "Keep running",
                    "Quit anyway",
                    |this, cx| this.plop.update(cx, Plop::quit),
                    cx,
                ),
            ),
            Some(Asking::Install) => (
                question(
                    "Something is still on its way",
                    "If Plop updates now, it stops and goes on right after. Otherwise the update waits for a quiet moment.",
                ),
                self.buttons(
                    "Update later",
                    "Install now",
                    |this, cx| {
                        this.close(cx);
                        this.plop.update(cx, Plop::install_update);
                    },
                    cx,
                ),
            ),
            Some(Asking::SignOut) => (
                question(
                    "Sign out of Plop?",
                    if self.plop.read(cx).outbox.has_draft() {
                        "What you wrote but didn't send is discarded. Nothing arrives on this PC until you sign in again. Files you already received stay where they are."
                    } else {
                        "Nothing arrives on this PC until you sign in again. Files you already received stay where they are."
                    },
                ),
                self.buttons(
                    "Cancel",
                    "Sign out",
                    |this, cx| {
                        this.run(Command::SignOut, "You're signed out.", |_, _, _| {}, cx);
                    },
                    cx,
                ),
            ),
            Some(Asking::ChangePassword) => (
                question(
                    "Change your password",
                    "Your devices stay signed in. You need the new password to add another one.",
                )
                .child(field("New password", &self.password, true, cx))
                .child(field("Repeat the password", &self.again, true, cx)),
                self.buttons("Cancel", "Change password", Self::change_password, cx),
            ),
            Some(Asking::Rename(_)) => (
                question("Rename this device", "All your devices show the new name.")
                    .child(field("Name", &self.name, false, cx)),
                self.buttons("Cancel", "Rename", Self::rename, cx),
            ),
            Some(Asking::NewTag) => (
                question("New tag", "Tags are the same on all your devices.")
                    .child(field("Name", &self.name, false, cx)),
                self.buttons("Cancel", "Make tag", Self::make_tag, cx),
            ),
            Some(Asking::RenameTag(_)) => (
                question("Rename this tag", "All your devices show the new name.")
                    .child(field("Name", &self.name, false, cx)),
                self.buttons("Cancel", "Rename", Self::rename_tag, cx),
            ),
            _ => return div().into_any_element(),
        };
        self.whole(content, buttons, window, cx)
    }
}

fn what_keeping_does(is_online: bool) -> String {
    // The server's clock has to agree that they're old.
    let when = match is_online {
        true => "now",
        false => "once this PC is connected again",
    };
    format!(
        "Plop removes older things from Received and Sent, {when} and as time passes. Favorites stay. Received files and messages stay in the folder."
    )
}

fn question(title: impl Into<SharedString>, words: impl Into<SharedString>) -> Div {
    v_flex()
        .debug_selector(|| "question".into())
        .gap(px(16.))
        .child(big(title, 21.))
        .child(div().line_height(em(22.)).child(words.into()))
}

/// A text box with its name above it.
pub fn field(
    name: &'static str,
    state: &Entity<InputState>,
    secret: bool,
    cx: &App,
) -> impl IntoElement + use<> {
    let field = v_flex()
        .gap(px(6.))
        .child(soft(name, cx).font_weight(gpui::FontWeight::SEMIBOLD))
        .child(ringed(
            name,
            12.,
            Input::new(state)
                .aria_label(name)
                .min_h(em(42.))
                .bg(color(cx.colors().surface))
                .rounded(px(12.))
                .focus_ring(false)
                .when(secret, Input::mask_toggle),
        ));
    reach(name, field)
}

#[cfg(test)]
mod tests {
    #[test]
    fn nothing_is_promised_for_now_without_a_connection() {
        assert!(super::what_keeping_does(true).contains("now and as time passes"));
        assert!(!super::what_keeping_does(false).contains("now"));
    }
}
