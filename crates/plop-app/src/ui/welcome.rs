//! The first-run steps: signing in, waiting for approval, and what happens from then on.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window, div, px,
};
use gpui_component::input::{InputEvent, InputState};
use gpui_component::{h_flex, v_flex};
use plop_core::{Account, Command, Connection, Private, Snapshot};

use super::ask::field;
use super::compare::compare;
use super::devices::waiting_card;
use super::invite;
use super::scroll::{reach, scroll};
use super::settings;
use super::widgets::{
    banner, big, card, logo, main_button, plain_button, soft, status_line, strong, text_button,
};
use crate::app::{Page, Plop};
use crate::present::{self, Stage, Tone};
use crate::text::plain;
use crate::theme::{Colors as _, color};

/// How to get into an account.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    SignIn,
    /// A new account, with an invite.
    Create,
    /// A new password, with a reset code.
    Reset,
}

pub struct Welcome {
    plop: Entity<Plop>,
    /// None shows the greeting.
    way: Option<Way>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    /// The invite or the reset code.
    code: Entity<InputState>,
    device: Entity<InputState>,
    server: Entity<InputState>,
    shows_server: bool,
    /// The phone step made its first code by itself.
    invited: bool,
    without_phone: bool,
    busy: bool,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl Welcome {
    pub fn new(plop: Entity<Plop>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let server = plop.read(cx).server();
        let shows_server = server != plop.read(cx).profile.server;
        let device = std::env::var("COMPUTERNAME").unwrap_or_default();
        let mut field = |value: String, secret: bool| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(secret)
                    .default_value(value)
            })
        };
        let username = field(String::new(), false);
        let password = field(String::new(), true);
        let code = field(String::new(), false);
        let device = field(device, false);
        let server = field(server, false);
        let mut subscriptions = vec![cx.observe(&plop, |this, _, cx| {
            this.invite_phone(cx);
            cx.notify();
        })];
        for field in [&username, &password, &code, &device, &server] {
            subscriptions.push(cx.subscribe_in(
                field,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.submit(window, cx);
                    }
                },
            ));
        }
        Self {
            plop,
            way: None,
            username,
            password,
            code,
            device,
            server,
            shows_server,
            invited: false,
            without_phone: false,
            busy: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn choose(&mut self, way: Option<Way>, window: &mut Window, cx: &mut Context<Self>) {
        self.way = way;
        self.error = None;
        let first = match way {
            Some(Way::Create) => &self.code,
            _ => &self.username,
        };
        if way.is_some() {
            first.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Whether the phone step comes before the last one: this PC is the account's only device.
    fn wants_phone(&self, cx: &gpui::App) -> bool {
        let is_alone = |s: &Snapshot| !s.devices.iter().any(|d| d.trusted && !d.this_device);
        let plop = self.plop.read(cx);
        !self.without_phone
            && plop.stage() == Stage::Done
            && plop.snapshot.as_ref().is_some_and(is_alone)
    }

    fn invite_phone(&mut self, cx: &mut Context<Self>) {
        let is_online = |s: &Snapshot| s.connection == Connection::Online;
        let plop = self.plop.read(cx);
        if self.invited || !plop.snapshot.as_ref().is_some_and(is_online) || !self.wants_phone(cx) {
            return;
        }
        self.invited = true;
        self.plop
            .update(cx, |plop, cx| plop.run_and_tell(Command::Invite, cx));
    }

    /// The way in. Someone who was signed in before only has to sign in again.
    fn way(&self, cx: &gpui::App) -> Option<Way> {
        let again = self.plop.read(cx).preferences.set_up;
        self.way.or(again.then_some(Way::SignIn))
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(way) = self.way(cx).filter(|_| !self.busy) else {
            return;
        };
        let read = |field: &Entity<InputState>| field.read(cx).value().to_string();
        let username = read(&self.username).trim().to_owned();
        let password = Private(read(&self.password));
        let code = Private(read(&self.code).trim().to_owned());
        let device_name = read(&self.device).trim().to_owned();
        let server = read(&self.server).trim().to_owned();
        let missing = [
            (way == Way::Create && code.0.is_empty(), "Type your invite."),
            (username.is_empty(), "Type your username."),
            (
                way == Way::Reset && code.0.is_empty(),
                "Type your reset code.",
            ),
            (password.0.is_empty(), "Type a password."),
            (device_name.is_empty(), "Give this PC a name."),
        ];
        if let Some((_, words)) = missing.iter().find(|(is_missing, _)| *is_missing) {
            self.error = Some((*words).to_owned());
            cx.notify();
            return;
        }
        let command = match way {
            Way::SignIn => Command::SignIn {
                server,
                username,
                password,
                device_name,
            },
            Way::Create => Command::Register {
                server,
                invite: code,
                username,
                password,
                device_name,
            },
            Way::Reset => Command::ResetPassword {
                server,
                username,
                code,
                password,
                device_name,
            },
        };
        self.busy = true;
        self.error = None;
        let answer = self.plop.update(cx, |plop, _| {
            plop.message = None;
            plop.run(command)
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match answer {
                    Ok(_) => {
                        for secret in [&this.password, &this.code] {
                            secret.update(cx, |field, cx| field.set_value("", window, cx));
                        }
                        this.way = None;
                    }
                    Err(problem) => {
                        tracing::warn!(err = %problem, "signing in failed");
                        this.error = Some(present::problem_words(&problem));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn greeting(&self, cx: &mut Context<Self>) -> AnyElement {
        let go = |way| {
            cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                this.choose(Some(way), window, cx);
            })
        };
        v_flex()
            .gap(px(20.))
            .child(big("Welcome to Plop", 30.))
            .child(
                div()
                    .line_height(px(23.))
                    .child("Send messages, photos and files from your phone, and they land on this PC. Only your own devices can read them."),
            )
            .child(reach("ways",
                v_flex()
                    .pt(px(6.))
                    .gap(px(10.))
                    .child(main_button("sign-in", "Sign in").on_click(go(Way::SignIn)))
                    .child(plain_button("create", "I have an invite", cx).on_click(go(Way::Create))),
            ))
            .child(reach("more ways",
                h_flex().child(
                    text_button("reset", "I have a reset code").on_click(go(Way::Reset)),
                ),
            ))
            .into_any_element()
    }

    fn form(&self, way: Way, cx: &mut Context<Self>) -> AnyElement {
        let (title, act, password) = match way {
            Way::SignIn => ("Sign in", "Sign in", "Password"),
            Way::Create => ("Create your account", "Create account", "Choose a password"),
            Way::Reset => ("Set a new password", "Set password", "New password"),
        };
        let account = self.plop.read(cx).snapshot.as_ref().map(|s| &s.account);
        let why = match account {
            Some(Account::SignedOut { why }) => present::signed_out_words(*why),
            _ => None,
        };
        let again = self.plop.read(cx).preferences.set_up;
        let offers =
            |s: gpui::Div, cx: &mut Context<Self>| {
                // Without the greeting, the other ways are offered here.
                let others = [
                    (Way::SignIn, "to-sign-in", "Sign in"),
                    (Way::Create, "to-create", "I have an invite"),
                    (Way::Reset, "to-reset", "I have a reset code"),
                ];
                s.children(others.into_iter().filter(|(to, ..)| *to != way).map(
                    |(to, id, words)| {
                        text_button(id, words).on_click(cx.listener(move |this, _, window, cx| {
                            this.choose(Some(to), window, cx);
                        }))
                    },
                ))
            };
        v_flex()
            .gap(px(15.))
            .child(big(title, 26.))
            .children(why.map(|words| banner(Tone::Calm, words.to_owned(), cx)))
            .when(way == Way::Create, |s| {
                s.child(field("Invite", &self.code, false, cx))
            })
            .child(field("Username", &self.username, false, cx))
            .when(way == Way::Reset, |s| {
                s.child(field("Reset code", &self.code, false, cx))
            })
            .child(field(password, &self.password, true, cx))
            .child(field("Name of this PC", &self.device, false, cx))
            .when(self.shows_server, |s| {
                s.child(field("Server", &self.server, false, cx))
            })
            .children(
                self.error
                    .clone()
                    .map(|words| status_line(Tone::Bad, words, cx)),
            )
            .child(reach(
                "act",
                h_flex()
                    .pt(px(4.))
                    .gap(px(10.))
                    .child(
                        main_button("submit", act)
                            .loading(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    )
                    .when(!again, |s| {
                        s.child(plain_button("back", "Back", cx).on_click(
                            cx.listener(|this, _, window, cx| this.choose(None, window, cx)),
                        ))
                    }),
            ))
            .child(reach(
                "more",
                h_flex()
                    .flex_wrap()
                    .gap_x(px(18.))
                    .gap_y(px(4.))
                    .when(again, |s| offers(s, cx))
                    .when(!self.shows_server, |s| {
                        s.child(
                            text_button("server", "Use another server").on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.shows_server = true;
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            ))
            .into_any_element()
    }

    fn waiting(&self, cx: &mut Context<Self>) -> AnyElement {
        let plop = self.plop.read(cx);
        let Some(snapshot) = &plop.snapshot else {
            return div().into_any_element();
        };
        let Account::Waiting(this) = &snapshot.account else {
            return div().into_any_element();
        };
        let words = match &snapshot.comparison {
            Some(comparison) => card(cx)
                .child(compare(&self.plop, comparison, cx))
                .into_any_element(),
            None => v_flex()
                .gap(px(16.))
                .child(div().line_height(px(23.)).child(
                    "Open Plop on a device you already use and approve this PC there. Then compare a number on both.",
                ))
                .child(
                    card(cx)
                        .gap(px(4.))
                        .child(strong(plain(&this.device_name)))
                        .child(soft(
                            format!("Windows PC, code {}", this.device.short()),
                            cx,
                        )),
                )
                .child(status_line(
                    Tone::Calm,
                    "Waiting for your other device".into(),
                    cx,
                ))
                .into_any_element(),
        };
        v_flex()
            .gap(px(18.))
            .child(big("Approve this PC", 26.))
            .children(
                plop.message
                    .clone()
                    .map(|(tone, words)| banner(tone, words, cx)),
            )
            .child(reach("approving", words))
            .child(reach(
                "leave",
                h_flex().child(
                    text_button("cancel", "Use another account").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.plop
                                .update(cx, |plop, cx| plop.run_and_tell(Command::Leave, cx));
                        },
                    )),
                ),
            ))
            .into_any_element()
    }

    fn phone(&self, cx: &mut Context<Self>) -> AnyElement {
        let plop = self.plop.read(cx);
        let Some(snapshot) = &plop.snapshot else {
            return div().into_any_element();
        };
        let waiting = snapshot.devices.iter().find(|d| d.waiting);
        v_flex()
            .gap(px(18.))
            .child(big("Now your phone", 28.))
            .children(
                plop.message
                    .clone()
                    .map(|(tone, words)| banner(tone, words, cx)),
            )
            .child(match waiting {
                Some(device) => reach(
                    "waiting",
                    waiting_card(&self.plop, snapshot, device, true, cx),
                ),
                None => reach("invite", invite::code(&self.plop, cx)),
            })
            .child(reach(
                "later",
                h_flex().child(text_button("skip", "Do this later").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.without_phone = true;
                        this.plop.update(cx, |plop, cx| {
                            plop.run_and_tell(Command::CancelInvite, cx);
                        });
                        cx.notify();
                    },
                ))),
            ))
            .into_any_element()
    }

    fn done(&self, cx: &mut Context<Self>) -> AnyElement {
        let message = self.plop.read(cx).message.clone();
        v_flex()
            .gap(px(18.))
            .child(big("This PC is ready", 28.))
            .child(
                div()
                    .line_height(px(23.))
                    .child("Whatever you send to it arrives by itself, and Plop tells you."),
            )
            .children(message.map(|(tone, words)| banner(tone, words, cx)))
            .child(reach(
                "folder",
                card(cx).child(settings::receive_folder(&self.plop, cx)),
            ))
            .child(reach(
                "start",
                card(cx).child(settings::startup(&self.plop, cx)),
            ))
            .child(reach(
                "finish",
                h_flex()
                    .pt(px(4.))
                    .child(main_button("open", "Open Plop").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.plop.update(cx, |plop, cx| {
                                plop.go_to(Page::Received, cx);
                                plop.message = None;
                                plop.change(cx, |p| p.set_up = true);
                            });
                        },
                    ))),
            ))
            .into_any_element()
    }
}

impl Render for Welcome {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.colors();
        let step = match (self.plop.read(cx).stage(), self.way(cx)) {
            (Stage::Waiting, _) => self.waiting(cx),
            (Stage::Done, _) if self.wants_phone(cx) => self.phone(cx),
            (Stage::Done, _) => self.done(cx),
            (_, Some(way)) => self.form(way, cx),
            (_, None) => self.greeting(cx),
        };
        h_flex()
            .size_full()
            .items_stretch()
            .child(
                v_flex()
                    .w(px(300.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .gap(px(14.))
                    .bg(color(p.surface))
                    .border_r_1()
                    .border_color(color(p.border))
                    .child(logo(128, cx))
                    .child(big("plop", 38.)),
            )
            .child(
                div().flex_1().min_w_0().child(scroll(
                    "welcome",
                    v_flex()
                        .justify_center()
                        .px(px(44.))
                        .py(px(32.))
                        .child(v_flex().w_full().max_w(px(440.)).child(step)),
                )),
            )
    }
}
