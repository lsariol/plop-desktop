//! Where a message, files and tags are put together. The Send page and Quick Send share it.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Div, DragMoveEvent, Entity,
    ExternalPaths, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, KeyBinding,
    ParentElement as _, Pixels, PlatformInput, Render, ScrollHandle, SharedString, Styled as _,
    Subscription, Window, actions, div, px,
};
use gpui_component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_component::{FocusableExt as _, h_flex, v_flex};
use plop_core::{Command, Device, Snapshot};

use super::scroll::{reach, scroll};
use super::widgets::{
    self, Choice, big, icon, logo, main_button, picker, plain_button, removable_pill, ringed, soft,
    status_line, symbol_button, symbol_switch, text_button, title,
};
use crate::app::{Page, Plop};
use crate::drafts::{Attached, Found, Place};
use crate::outbox;
use crate::present::{self, Tone};
use crate::text::{self, count};
use crate::theme::{Colors as _, color, em};

actions!(composer, [SendNow, PasteHere, NextField, FieldBefore]);

/// Files listed at first, and how many more each time.
const FILES_SHOWN: usize = 5;
const MORE_FILES: usize = 50;

pub fn bind_keys(cx: &mut App) {
    // The text box has keys of its own, so some are bound inside it too.
    cx.bind_keys([
        KeyBinding::new("ctrl-enter", SendNow, Some("Composer")),
        KeyBinding::new("ctrl-enter", SendNow, Some("Composer > Input")),
        KeyBinding::new("ctrl-v", PasteHere, Some("Composer")),
        KeyBinding::new("tab", NextField, Some("Composer > Input")),
        KeyBinding::new("shift-tab", FieldBefore, Some("Composer > Input")),
    ]);
}

pub struct Composer {
    plop: Entity<Plop>,
    place: Place,
    message: Entity<TextareaState>,
    tag: Entity<InputState>,
    files_shown: usize,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl Composer {
    pub fn new(
        plop: Entity<Plop>,
        place: Place,
        scroll: ScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = plop.read(cx).outbox.at(place).draft.text.clone();
        let hint = match place {
            Place::Page => "Write something",
            Place::Quick => "Type, paste or drop something",
        };
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(hint)
                .default_value(text)
        });
        let tag = cx.new(|cx| InputState::new(window, cx).placeholder("Add a tag"));
        let subscriptions = vec![
            cx.subscribe(&message, |this, message, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = message.read(cx).value().to_string();
                    let place = this.place;
                    this.plop.update(cx, |plop, cx| {
                        if plop.outbox.at(place).draft.text != text {
                            plop.draft(place, cx, |draft| draft.text = text);
                        }
                    });
                }
            }),
            cx.subscribe_in(&tag, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_tags(window, cx);
                }
            }),
            cx.observe_in(&plop, window, |this, _, window, cx| this.follow(window, cx)),
        ];
        Self {
            plop,
            place,
            message,
            tag,
            files_shown: FILES_SHOWN,
            scroll,
            _subscriptions: subscriptions,
        }
    }

    pub fn message_focus(&self, cx: &App) -> FocusHandle {
        self.message.focus_handle(cx)
    }

    /// Shows the draft after it changed elsewhere, such as when it was sent.
    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = &self.plop.read(cx).outbox.at(self.place).draft;
        if draft.files.len() < FILES_SHOWN {
            self.files_shown = FILES_SHOWN;
        }
        if *self.message.read(cx).value() != *draft.text {
            let text = draft.text.clone();
            self.message
                .update(cx, |message, cx| message.set_value(text, window, cx));
        }
        cx.notify();
    }

    fn add_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let typed = self.tag.read(cx).value().to_string();
        if typed.trim().is_empty() {
            return true;
        }
        let place = self.place;
        let problem = self.plop.update(cx, |plop, cx| {
            let mut problem = None;
            plop.draft(place, cx, |draft| problem = draft.add_tags(&typed));
            plop.outbox.at_mut(place).problem.clone_from(&problem);
            problem
        });
        if problem.is_none() {
            self.tag.update(cx, |tag, cx| tag.set_value("", window, cx));
        }
        problem.is_none()
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A tag that was typed but not entered is meant to go along.
        if self.add_tags(window, cx) {
            let place = self.place;
            self.plop.update(cx, |plop, cx| plop.send_draft(place, cx));
        }
    }

    fn paste(&self, item: &ClipboardItem, cx: &mut App) -> bool {
        let place = self.place;
        self.plop.update(cx, |plop, cx| plop.paste(place, item, cx))
    }

    fn paste_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if self.paste(&item, cx) {
            return;
        }
        if let Some(text) = item.text() {
            self.message.update(cx, |message, cx| {
                message.insert(text, window, cx);
            });
            self.message_focus(cx).focus(window, cx);
        }
    }

    fn to(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let draft = &self.plop.read(cx).outbox.at(self.place).draft;
        let destination = outbox::destination(draft, snapshot);
        let choices = snapshot
            .devices
            .iter()
            .filter(|d| d.is_destination())
            .map(|d| Choice {
                value: d.id,
                words: format!(
                    "{} ({})",
                    present::short_device_name(snapshot, &d.id),
                    present::presence(d).1.to_lowercase()
                ),
                is_chosen: destination.is_some_and(|chosen| chosen.id == d.id),
            })
            .collect();
        let shown = match destination {
            Some(device) => present::device_name(snapshot, &device.id),
            None => "Choose a device".to_owned(),
        };
        let (plop, place) = (self.plop.clone(), self.place);
        let picker = picker(
            "to",
            "To",
            shown,
            choices,
            move |id, cx| {
                plop.update(cx, |plop, cx| {
                    plop.draft(place, cx, |draft| draft.to = Some(id));
                });
            },
            cx,
        );
        h_flex()
            .min_w_0()
            .gap(px(12.))
            .child(soft("To", cx).flex_none())
            .child(div().min_w_0().flex_shrink(1.).child(picker))
            .children(destination.map(|device| presence(device, cx)))
            .into_any_element()
    }

    fn message(&self, cx: &mut Context<Self>) -> Textarea {
        let is_sending = self.plop.read(cx).outbox.at(self.place).is_sending;
        let this = cx.entity().downgrade();
        Textarea::new(&self.message)
            .aria_label("Message")
            .disabled(is_sending)
            .bg(color(cx.colors().surface))
            .rounded(px(12.))
            .on_paste(move |item, _, cx| {
                let Some(this) = this.upgrade() else {
                    return false;
                };
                this.update(cx, |this, cx| this.paste(item, cx))
            })
    }

    fn file(&self, n: usize, file: &Attached, cx: &mut Context<Self>) -> AnyElement {
        let name = present::file_name(&file.path);
        let detail = match file.found {
            Found::File { size } => soft(text::size(size), cx),
            Found::NotLooked => soft("", cx),
            Found::Forbidden | Found::Unreadable => {
                soft("Can't be read", cx).text_color(color(cx.colors().error))
            }
            Found::Gone | Found::Folder => {
                soft("Not there any more", cx).text_color(color(cx.colors().error))
            }
        };
        let place = self.place;
        let path = file.path.clone();
        let remove = symbol_button(("remove-file", n), "x", format!("Remove {name}"), cx).on_click(
            cx.listener(move |this, _, _, cx| {
                this.plop.update(cx, |plop, cx| {
                    plop.draft(place, cx, |draft| draft.files.retain(|f| f.path != path));
                });
            }),
        );
        let row = h_flex()
            .gap(px(12.))
            .py(px(2.))
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(detail.flex_none())
            .child(remove);
        reach(("file", n), row).into_any_element()
    }

    /// The files, how much they are together, and the buttons for more or none. The list scrolls
    /// when it's taller than `room`.
    fn files(&self, room: Option<Pixels>, cx: &mut Context<Self>) -> Div {
        let composing = self.plop.read(cx).outbox.at(self.place);
        let files = composing.draft.files.clone();
        let is_adding = composing.adding > 0;
        let total = text::size(composing.draft.sizes().sum());
        let hidden = files.len().saturating_sub(self.files_shown);
        let place = self.place;
        let add = plain_button("add-files", "Add files", cx).on_click(cx.listener(
            move |this, _, _, cx| {
                this.plop
                    .update(cx, |plop, cx| plop.choose_files(place, cx));
            },
        ));
        let shown = files.iter().take(self.files_shown).enumerate();
        let list = v_flex()
            .children(shown.map(|(n, file)| self.file(n, file, cx)))
            .when(hidden > 0, |s| {
                let more = hidden.min(MORE_FILES);
                s.child(
                    h_flex()
                        .gap(px(12.))
                        .child(soft(format!("and {hidden} more"), cx))
                        .child(
                            text_button("more-files", format!("Show {more} more")).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.files_shown += MORE_FILES;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
            });
        let sum = format!("{}, {total}", count(files.len(), "file", "files"));
        let buttons = h_flex()
            .flex_wrap()
            .gap(px(12.))
            .child(add)
            .when(is_adding, |s| s.child(soft("Adding…", cx)))
            .when(!files.is_empty() && !is_adding, |s| s.child(soft(sum, cx)))
            .when(files.len() > 1, |s| {
                s.child(
                    text_button("remove-files", "Remove all").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.plop.update(cx, |plop, cx| {
                                plop.draft(place, cx, |draft| draft.files.clear());
                            });
                        },
                    )),
                )
            });
        let list = (!files.is_empty()).then_some(list);
        let list = list.map(|list| match room {
            Some(room) => scroll("files", list).max_height(room).into_any_element(),
            None => list.into_any_element(),
        });
        v_flex().gap(px(8.)).children(list).child(buttons)
    }

    fn tags(&self, cx: &mut Context<Self>) -> Div {
        let composing = self.plop.read(cx).outbox.at(self.place);
        let place = self.place;
        let pills = composing.draft.tags.iter().enumerate().map(|(n, tag)| {
            removable_pill(("tag", n), text::plain(tag), cx).on_click(cx.listener({
                let tag = tag.clone();
                move |this, _, _, cx| {
                    this.plop.update(cx, |plop, cx| {
                        plop.draft(place, cx, |draft| draft.tags.retain(|t| *t != tag));
                    });
                }
            }))
        });
        let pills: Vec<_> = pills.collect();
        v_flex()
            .gap(px(10.))
            .child(ringed(
                "new-tag",
                12.,
                Input::new(&self.tag)
                    .aria_label("Add a tag")
                    .disabled(composing.is_sending)
                    .min_h(em(42.))
                    .bg(color(cx.colors().surface))
                    .rounded(px(12.))
                    .focus_ring(false),
            ))
            .when(!pills.is_empty(), |s| {
                s.child(h_flex().flex_wrap().gap(px(8.)).children(pills))
            })
    }

    /// What's in the way of sending, or what will happen to it.
    fn outlook(&self, snapshot: &Snapshot, cx: &App) -> Option<Div> {
        let composing = self.plop.read(cx).outbox.at(self.place);
        let draft = &composing.draft;
        let (tone, words) = if let Some(problem) = &composing.problem {
            (Tone::Bad, problem.clone())
        } else if let Some(why) = outbox::obstacle(draft, snapshot) {
            (Tone::Warning, why)
        } else {
            let destination = outbox::destination(draft, snapshot)?;
            (Tone::Calm, outbox::delay(draft, destination, snapshot)?)
        };
        Some(status_line(tone, words, cx))
    }

    fn send_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_sending = self.plop.read(cx).outbox.at(self.place).is_sending;
        let button = main_button("send", "Send")
            .loading(is_sending)
            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)));
        div()
            .debug_selector(|| "send".into())
            .flex_none()
            .child(button)
    }

    fn page(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.colors();
        let has_files = !self
            .plop
            .read(cx)
            .outbox
            .at(self.place)
            .draft
            .files
            .is_empty();
        let label = |words, cx: &App| soft(words, cx).font_weight(gpui::FontWeight::SEMIBOLD);
        let files = v_flex()
            .p(px(16.))
            .gap(px(10.))
            .rounded(px(16.))
            .border_2()
            .border_dashed()
            .border_color(color(p.border))
            .when(!has_files, |s| {
                s.child(
                    h_flex()
                        .gap(px(10.))
                        .child(icon("paperclip", p.muted, 18.))
                        .child(soft("Drop files here, or paste them with Ctrl+V.", cx)),
                )
            })
            .child(self.files(None, cx));
        let form = widgets::page(
            "send",
            &self.scroll,
            v_flex()
                .gap(px(18.))
                .child(title("Send", None))
                .child(reach("to-part", self.to(snapshot, cx)))
                .child(reach(
                    "message-part",
                    v_flex()
                        .gap(px(6.))
                        .child(label("Message", cx))
                        .child(ringed("message", 12., self.message(cx).h(em(150.)))),
                ))
                .child(
                    v_flex()
                        .gap(px(6.))
                        .child(label("Files", cx))
                        .child(reach("files-part", files)),
                )
                .child(reach(
                    "tags-part",
                    v_flex()
                        .gap(px(6.))
                        .child(label("Tags", cx))
                        .child(self.tags(cx)),
                )),
        );
        // The button stays in sight however long the draft is.
        let bottom = v_flex()
            .flex_none()
            .px(px(32.))
            .py(px(16.))
            .gap(px(12.))
            .border_t_1()
            .border_color(color(p.border))
            .children(self.outlook(snapshot, cx))
            .child(
                h_flex()
                    .gap(px(12.))
                    .child(self.send_button(cx))
                    .child(soft("or Ctrl+Enter", cx)),
            );
        v_flex()
            .size_full()
            .child(div().flex_1().min_h_0().child(form))
            .child(bottom)
            .into_any_element()
    }

    fn small(&self, snapshot: &Snapshot, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let outlook = self.outlook(snapshot, cx).map(Div::flex_none);
        // What's left once everything else has its place, the message above all.
        let taken = if outlook.is_some() { 380. } else { 310. };
        let room = (window.viewport_size().height - px(taken)).clamp(px(36.), px(108.));
        v_flex()
            .size_full()
            .p(px(16.))
            .gap(px(12.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().child(self.to(snapshot, cx)))
                    .child(self.pin(cx)),
            )
            .child(div().flex_1().min_h(em(64.)).child(
                ringed("message", 12., self.message(cx).h(gpui::relative(1.))).full_height(),
            ))
            .child(self.files(Some(room), cx).flex_none())
            .children(outlook)
            .child(
                h_flex()
                    .flex_none()
                    .justify_between()
                    .gap(px(12.))
                    .child(soft("Ctrl+Enter sends. Esc closes and keeps this.", cx).min_w_0())
                    .child(self.send_button(cx)),
            )
            .into_any_element()
    }

    fn pin(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_on = self.plop.read(cx).preferences.quick_on_top;
        let (symbol, words) = if is_on {
            ("pin", "Stays on top. Press to let other windows cover it.")
        } else {
            (
                "pin-off",
                "Other windows can cover it. Press to keep it on top.",
            )
        };
        symbol_switch("pin", symbol, words, is_on, cx).on_click(cx.listener(
            move |this, _, window, cx| {
                this.plop.update(cx, |plop, cx| {
                    plop.keep_quick_send_on_top(!is_on, window, cx);
                });
            },
        ))
    }

    /// Shown while there's no device to send to.
    fn nobody(&self, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .p(px(24.))
            .items_center()
            .justify_center()
            .gap(px(16.))
            .child(logo(112, cx))
            .child(big("No other device yet", 20.))
            .child(
                soft(
                    "Add your phone, or sign in to Plop on another PC. Then you can send to it from here.",
                    cx,
                )
                .max_w(em(380.))
                .text_center(),
            )
            .child(main_button("add", "Add a phone").on_click(cx.listener(
                |this, _, _, cx| {
                    this.plop.update(cx, |plop, cx| {
                        plop.open(Some(Page::Devices), cx);
                        plop.run_and_tell(Command::Invite, cx);
                    });
                },
            )))
            .into_any_element()
    }
}

fn presence(device: &Device, cx: &App) -> Div {
    let (tone, words) = present::presence(device);
    widgets::state(tone, words, cx).text_size(em(14.))
}

/// Takes files dropped anywhere on `content`, and shows where they would go meanwhile.
pub fn drop_area(
    group: &'static str,
    content: impl IntoElement,
    take: impl Fn(Vec<std::path::PathBuf>, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Div {
    let p = cx.colors();
    let cover = v_flex()
        .absolute()
        .inset(px(12.))
        .items_center()
        .justify_center()
        .gap(px(8.))
        .rounded(px(16.))
        .border_2()
        .border_dashed()
        .border_color(color(p.on_selected))
        .bg(color(p.selected))
        .text_color(color(p.on_selected))
        .child(big("Drop it here.", 24.))
        .child(div().child("Nothing is sent until you press Send."))
        .invisible()
        // Without a style of its own, GPUI wouldn't look at the group's.
        .drag_over::<ExternalPaths>(|s, _, _, _| s)
        .group_drag_over::<ExternalPaths>(group, |s| s.visible());
    div()
        .group(SharedString::from(group))
        .relative()
        .size_full()
        .child(content.into_any_element())
        .child(cover)
        // After typing, GPUI takes no drop until the mouse moves, which it doesn't see while
        // another program drags.
        .on_drag_move(|e: &DragMoveEvent<ExternalPaths>, window, cx| {
            if window.last_input_was_keyboard() {
                let moved = e.event.clone();
                window.defer(cx, |window, cx| {
                    window.dispatch_event(PlatformInput::MouseMove(moved), cx);
                });
            }
        })
        .on_drop(move |dropped: &ExternalPaths, window, cx| {
            take(dropped.paths().to_vec(), window, cx);
        })
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.plop.read(cx).snapshot.clone();
        let content = match &snapshot {
            None => div().into_any_element(),
            Some(s) if !s.devices.iter().any(Device::is_destination) => self.nobody(cx),
            Some(s) if self.place == Place::Page => self.page(s, cx),
            Some(s) => self.small(s, window, cx),
        };
        div()
            .key_context("Composer")
            .size_full()
            .on_action(cx.listener(|this, _: &SendNow, window, cx| this.send(window, cx)))
            .on_action(cx.listener(|this, _: &PasteHere, window, cx| this.paste_here(window, cx)))
            .on_action(|_: &NextField, window, cx| window.focus_next(cx))
            .on_action(|_: &FieldBefore, window, cx| window.focus_prev(cx))
            .child(content)
    }
}
