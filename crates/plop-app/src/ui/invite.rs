//! The QR code and short code that let a phone into the account.

use gpui::{
    App, Bounds, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, canvas, div, fill, point, px, size,
};
use gpui_component::{h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use plop_core::{Command, Invite};
use qrcodegen::{QrCode, QrCodeEcc};

use super::widgets::{plain_button, soft};
use crate::app::Plop;
use crate::dates;
use crate::theme::{color, em};

const SIDE: f32 = 232.;
/// The empty edge a camera needs, in squares.
const QUIET: i32 = 4;

/// The code, or a button for a new one after it was used or ran out.
pub fn code(plop: &Entity<Plop>, cx: &App) -> gpui::Div {
    let snapshot = plop.read(cx).snapshot.as_ref();
    let Some(invite) = snapshot.and_then(|s| s.invite.as_ref()) else {
        let plop = plop.clone();
        let again = plain_button("new-code", "Show a new code", cx).on_click(move |_, _, cx| {
            plop.update(cx, |plop, cx| plop.run_and_tell(Command::Invite, cx));
        });
        return h_flex().h(px(SIDE)).child(
            v_flex()
                .gap(px(12.))
                .child(again)
                .child(soft("Each code works once, for 10 minutes.", cx)),
        );
    };
    h_flex()
        .flex_wrap()
        .items_start()
        .gap(px(20.))
        .child(picture(invite))
        .child(
            v_flex()
                .flex_1()
                .min_w(px(170.))
                .gap(px(12.))
                .child(
                    div()
                        .line_height(em(22.))
                        .child("Point your phone's camera at this and follow the steps there."),
                )
                .child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            soft("If Plop on the phone asks for a code:", cx).line_height(em(20.)),
                        )
                        .child(
                            div()
                                .text_size(em(22.))
                                .line_height(em(30.))
                                .font_weight(FontWeight::BOLD)
                                .child(invite.code.0.clone()),
                        ),
                )
                .child(soft(until(invite), cx).line_height(em(20.))),
        )
}

fn until(invite: &Invite) -> String {
    let at = Timestamp::from_second(invite.expires_at)
        .map(|at| at.to_zoned_datetime(TimeZone::system()))
        .map(|at| dates::time(at.time()));
    match at {
        Ok(at) => format!("Works once, until {at}."),
        Err(_) => "Works once.".to_owned(),
    }
}

/// Always black on white, in every theme: not every camera reads the reverse.
fn picture(invite: &Invite) -> impl IntoElement + use<> {
    let drawing = QrCode::encode_text(&invite.link.0, QrCodeEcc::Medium).ok();
    div()
        .id("qr")
        .role(gpui::Role::Image)
        .aria_label("QR code for adding a phone")
        .flex_none()
        .size(px(SIDE))
        .rounded(px(12.))
        .bg(color(0xFFFFFF))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, (), window, _| {
                    let Some(qr) = &drawing else { return };
                    // Whole pixels, so no light lines show between the squares.
                    let scale = window.scale_factor();
                    let squares = (qr.size() + 2 * QUIET) as f32;
                    let square = (SIDE * scale / squares).floor();
                    let edge = ((SIDE * scale - square * qr.size() as f32) / 2.).floor();
                    let start = bounds
                        .origin
                        .map(|at| (f32::from(at) * scale).round() + edge);
                    for y in 0..qr.size() {
                        for (x, long) in runs(qr, y) {
                            let corner = point(
                                px((start.x + x as f32 * square) / scale),
                                px((start.y + y as f32 * square) / scale),
                            );
                            let area = size(px(long as f32 * square / scale), px(square / scale));
                            window.paint_quad(fill(Bounds::new(corner, area), color(0x000000)));
                        }
                    }
                },
            )
            .size_full(),
        )
}

/// The dark parts of a line: where each starts and how long it is.
fn runs(qr: &QrCode, y: i32) -> Vec<(i32, i32)> {
    let mut runs: Vec<(i32, i32)> = vec![];
    for x in (0..qr.size()).filter(|x| qr.get_module(*x, y)) {
        match runs.last_mut() {
            Some((start, long)) if *start + *long == x => *long += 1,
            _ => runs.push((x, 1)),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_are_the_dark_squares() {
        let link = "https://plop.example.com/phone#AAAAAAAAAAAAAAAAAAAAAA";
        let qr = QrCode::encode_text(link, QrCodeEcc::Medium).unwrap();
        for y in 0..qr.size() {
            let mut drawn = vec![false; qr.size() as usize];
            for (x, long) in runs(&qr, y) {
                drawn[x as usize..(x + long) as usize].fill(true);
            }
            let wanted: Vec<bool> = (0..qr.size()).map(|x| qr.get_module(x, y)).collect();
            assert_eq!(drawn, wanted, "line {y}");
        }
    }
}
