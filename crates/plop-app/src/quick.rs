//! Quick Send's window, and the shortcut that opens it from anywhere.

use gpui::{App, Bounds, Context, FocusHandle, Keystroke, Pixels, Size, Subscription, Window};
use gpui::{TitlebarOptions, WindowBounds, WindowOptions, px, size};
use plop_os::hotkey::{Hotkey, Refused};

use crate::app::{Ask, Plop, bring_to_front, open_window, window_number};
use crate::drafts::Place;
use crate::preferences::shortcut_of;
use crate::present::Stage;
use crate::ui::QuickSend;

pub const SIZE: Size<Pixels> = Size {
    width: px(460.),
    height: px(480.),
};
pub const SMALLEST: Size<Pixels> = Size {
    width: px(380.),
    height: px(420.),
};

/// Whether the shortcut can be used.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Shortcut {
    #[default]
    Off,
    Works,
    Refused(Refused),
}

/// The person is about to press a new shortcut.
pub struct Recording {
    pub focus: FocusHandle,
    /// Why the last keys can't be one.
    pub problem: Option<&'static str>,
    _subscription: Subscription,
}

impl Plop {
    /// Opens Quick Send, or brings it to the front. Without an account the main window opens,
    /// which says what's missing.
    pub fn open_quick_send(&mut self, cx: &mut Context<Self>) {
        if self.stage() != Stage::Main {
            return self.open(None, cx);
        }
        if let Some(window) = self.quick {
            return bring_to_front(window, cx);
        }
        if std::mem::replace(&mut self.opening_quick, true) {
            return;
        }
        self.look_at_files(Place::Quick, cx);
        let attach = self.attach.clone();
        cx.spawn(async move |this, cx| {
            let plop = this.upgrade()?;
            let opened = open_window(&plop, &attach, cx, window_options, QuickSend::new).await;
            this.update(cx, |this, cx| {
                this.opening_quick = false;
                match opened {
                    Ok((window, _)) if this.stage() != Stage::Main => {
                        this.quick = Some(window);
                        this.close_quick_send(cx);
                    }
                    Ok((window, number)) => {
                        this.quick = Some(window);
                        if number != 0 && this.preferences.quick_on_top {
                            plop_os::window::keep_on_top(number, true);
                        }
                    }
                    Err(e) => this.window_failed(&e),
                }
                cx.notify();
            })
            .ok()
        })
        .detach();
    }

    /// The shortcut opens Quick Send, and pressed there it closes it again.
    pub fn toggle_quick_send(&mut self, cx: &mut Context<Self>) {
        if self.quick.is_some() && cx.active_window() == self.quick {
            self.close_quick_send(cx);
        } else {
            self.open_quick_send(cx);
        }
    }

    /// The draft stays for the next time.
    pub fn close_quick_send(&mut self, cx: &mut Context<Self>) {
        self.save_drafts();
        if let Some(window) = self.quick {
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    pub fn keep_quick_send_on_top(
        &mut self,
        on_top: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.change(cx, |p| p.quick_on_top = on_top);
        let number = window_number(window);
        if number != 0 {
            cx.defer(move |_| plop_os::window::keep_on_top(number, on_top));
        }
    }

    /// Takes the shortcut the person wants, or gives it back.
    pub fn follow_shortcut(&mut self, cx: &mut Context<Self>) {
        if self.is_demo {
            return;
        }
        let taken = if !self.preferences.use_shortcut || self.recording.is_some() {
            self.hotkey = None;
            Shortcut::Off
        } else {
            match self.take_shortcut() {
                Ok(()) => Shortcut::Works,
                Err(why) => Shortcut::Refused(why),
            }
        };
        if self.shortcut != taken {
            if let Shortcut::Refused(why) = &taken {
                tracing::warn!(err = ?why, "Quick Send's shortcut doesn't work");
            }
            self.shortcut = taken;
            cx.notify();
        }
    }

    fn take_shortcut(&mut self) -> Result<(), Refused> {
        let hotkey = match &mut self.hotkey {
            Some(hotkey) => hotkey,
            None => self
                .hotkey
                .insert(Hotkey::new(|| crate::ask(Ask::Shortcut))?),
        };
        hotkey.take(&self.preferences.shortcut)
    }

    pub fn use_shortcut(&mut self, on: bool, cx: &mut Context<Self>) {
        self.change(cx, |p| p.use_shortcut = on);
        self.follow_shortcut(cx);
    }

    /// Waits for the keys of a new shortcut. The old one is given back, or pressing it again would
    /// open Quick Send.
    pub fn record_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        self.recording = Some(Recording {
            _subscription: cx.on_blur(&focus, window, |this, _, cx| this.stop_recording(cx)),
            focus,
            problem: None,
        });
        self.follow_shortcut(cx);
        cx.notify();
    }

    pub fn stop_recording(&mut self, cx: &mut Context<Self>) {
        if self.recording.take().is_some() {
            self.follow_shortcut(cx);
            cx.notify();
        }
    }

    /// Takes the pressed keys as the new shortcut, or says why they can't be one.
    pub fn record(&mut self, pressed: &Keystroke, cx: &mut Context<Self>) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        match shortcut_of(pressed) {
            Ok(shortcut) => {
                self.change(cx, |p| p.shortcut = shortcut);
                self.stop_recording(cx);
            }
            Err(problem) => {
                recording.problem = Some(problem);
                cx.notify();
            }
        }
    }
}

/// Near the middle of the screen the mouse is on.
fn window_options(plop: &Plop, cx: &App) -> WindowOptions {
    let with_mouse = plop_os::window::screen_with_mouse();
    let displays = cx.displays();
    let display = displays
        .iter()
        .find(|d| Some(u64::from(d.id())) == with_mouse)
        .cloned()
        .or_else(|| cx.primary_display());
    let bounds = match &display {
        Some(display) => Bounds::centered_at(display.visible_bounds().center(), SIZE),
        None => Bounds::centered(None, SIZE, cx),
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(SMALLEST.width, SMALLEST.height)),
        display_id: display.map(|d| d.id()),
        titlebar: Some(TitlebarOptions {
            title: Some("Quick Send".into()),
            ..Default::default()
        }),
        is_minimizable: false,
        focus: !plop.quiet,
        app_id: Some(plop.profile.sender.id.clone()),
        ..Default::default()
    }
}
