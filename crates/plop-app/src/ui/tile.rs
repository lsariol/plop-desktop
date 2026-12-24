//! How one thing in the library is drawn: as a tile with a picture, or as a line in the list.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ObjectFit, ParentElement as _, Styled as _,
    StyledImage as _, div, img, px, relative,
};
use gpui_component::{h_flex, v_flex};

use super::shelf::picture_height;
use super::widgets::{icon, soft, tone_look};
use crate::library::{Face, Kind, Shot, Thing, split_ending};
use crate::present::Tone;
use crate::theme::{Colors as _, color, faint};
use crate::thumbnails::Look;

/// How round a tile is, and the pictures inside its line.
const ROUND: f32 = 16.;
const ROUND_INSIDE: f32 = ROUND - 1.;
const SMALL_PICTURE: f32 = 48.;
/// Between the pictures on one tile.
const SEAM: f32 = 2.;

#[derive(Clone, Copy, Default)]
pub struct Marks {
    /// The keyboard is here.
    pub has_focus: bool,
    pub is_selected: bool,
    /// It was copied a moment ago.
    pub is_copied: bool,
}

/// A place for a picture on a tile.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Cell {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl Cell {
    fn longer_side(self) -> f32 {
        self.width.max(self.height)
    }
}

/// Where up to four pictures go in a rectangle, from its top left.
fn cells(count: usize, width: f32, height: f32) -> Vec<Cell> {
    let (wide, high) = ((width - SEAM) / 2., (height - SEAM) / 2.);
    let (right, below) = (wide + SEAM, high + SEAM);
    let cell = |left, top, width, height| Cell {
        left,
        top,
        width,
        height,
    };
    match count {
        0 => vec![],
        1 => vec![cell(0., 0., width, height)],
        2 => vec![cell(0., 0., wide, height), cell(right, 0., wide, height)],
        3 => vec![
            cell(0., 0., wide, height),
            cell(right, 0., wide, high),
            cell(right, below, wide, high),
        ],
        _ => vec![
            cell(0., 0., wide, high),
            cell(right, 0., wide, high),
            cell(0., below, wide, high),
            cell(right, below, wide, high),
        ],
    }
}

/// The files whose pictures a tile needs, and the longer side of each one's place.
pub fn wanted_by_tile(thing: &Thing, width: f32) -> Vec<(&Shot, f32)> {
    let Face::Files { shots, .. } = &thing.face else {
        return vec![];
    };
    let cells = cells(shots.len(), width, picture_height(width));
    let sides = cells.into_iter().map(Cell::longer_side);
    shots.iter().zip(sides).collect()
}

/// The same for a line, which shows only the best one.
pub fn wanted_by_line(thing: &Thing) -> Vec<(&Shot, f32)> {
    match &thing.face {
        Face::Files { shots, .. } => shots.iter().take(1).map(|s| (s, SMALL_PICTURE)).collect(),
        _ => vec![],
    }
}

/// `looks` are what's known of the files from [`wanted_by_tile`].
pub fn tile(thing: &Thing, width: f32, looks: &[Option<Look>], marks: Marks, cx: &App) -> Div {
    let p = cx.colors();
    let height = picture_height(width);
    let (words, detail) = match marks.is_selected {
        true => (p.on_selected, p.on_selected),
        false => (p.text, p.muted),
    };
    let delivered = matches!(thing.state, Some((Tone::Good, _)));
    let caption = v_flex()
        .px(px(12.))
        .pt(px(9.))
        .gap(px(1.))
        .child(
            h_flex()
                .justify_between()
                .gap(px(6.))
                .child(name(&thing.title).min_w_0().text_color(color(words)))
                .when(marks.is_selected, |s| {
                    let check = icon("check", p.background, 14.);
                    s.child(
                        div()
                            .flex_none()
                            .size(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(color(p.accent))
                            .child(check),
                    )
                }),
        )
        .child(
            h_flex()
                .gap(px(6.))
                .text_size(px(13.))
                .line_height(px(18.))
                .text_color(color(detail))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(thing.peer.clone()),
                )
                .when(delivered, |s| {
                    let tint = if marks.is_selected { detail } else { p.success };
                    s.child(icon("check", tint, 14.))
                })
                .child(div().flex_none().child(thing.time.clone())),
        );
    div()
        .relative()
        .size_full()
        .rounded(px(ROUND))
        .border_1()
        .border_color(color(p.border))
        .bg(color(match marks.is_selected {
            true => p.selected,
            false => p.surface,
        }))
        .child(
            div()
                .relative()
                .w_full()
                .h(px(height))
                .child(face(thing, width - 2., height, looks, marks, cx))
                .children(marking(thing, marks, cx)),
        )
        .child(caption)
        .when(marks.is_selected, |s| {
            s.child(outline(0., 2., ROUND, p.accent))
        })
        .when(marks.has_focus, |s| {
            s.child(outline(-5., 2., ROUND + 4., p.accent))
        })
}

/// A line around the element it's in, `inset` away from its edge.
fn outline(inset: f32, width: f32, radius: f32, tint: u32) -> Div {
    div()
        .absolute()
        .inset(px(inset))
        .border(px(width))
        .border_color(color(tint))
        .rounded(px(radius))
}

/// A name on one line, whose ending stays in sight.
fn name(name: &str) -> Div {
    let (start, ending) = split_ending(name);
    h_flex()
        .text_size(px(15.))
        .line_height(px(21.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(div().min_w_0().truncate().child(start.to_owned()))
        .child(div().flex_none().child(ending.to_owned()))
}

/// What's on top of the picture: how it's going, or that it was copied.
fn marking(thing: &Thing, marks: Marks, cx: &App) -> Vec<AnyElement> {
    let p = cx.colors();
    let state = match &thing.state {
        _ if marks.is_copied => Some(("check", p.success, "Copied".to_owned())),
        Some((Tone::Good, _)) | None => None,
        Some((tone, words)) => {
            let (symbol, tint) = tone_look(*tone, cx);
            let tint = if *tone == Tone::Calm { p.text } else { tint };
            Some((symbol, tint, words.clone()))
        }
    };
    let badge = state.map(|(symbol, tint, words)| {
        h_flex()
            .absolute()
            .left(px(8.))
            .bottom(px(if thing.progress.is_some() { 14. } else { 8. }))
            .px(px(9.))
            .py(px(3.))
            .gap(px(5.))
            .rounded_full()
            .bg(color(p.surface))
            .border_1()
            .border_color(color(p.border))
            .text_size(px(13.))
            .line_height(px(18.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(tint))
            .child(icon(symbol, tint, 14.))
            .child(words)
            .into_any_element()
    });
    let progress = thing.progress.map(|done| {
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .child(bar(done, cx))
            .into_any_element()
    });
    badge.into_iter().chain(progress).collect()
}

/// How much has moved, from 0 to 1.
fn bar(done: f32, cx: &App) -> Div {
    let p = cx.colors();
    div()
        .h(px(6.))
        .bg(color(p.track))
        .when(p.track == p.background, |s| {
            s.border_1().border_color(color(p.border))
        })
        .child(div().h_full().w(relative(done)).bg(color(p.primary)))
}

fn face(
    thing: &Thing,
    width: f32,
    height: f32,
    looks: &[Option<Look>],
    marks: Marks,
    cx: &App,
) -> AnyElement {
    let p = cx.colors();
    let (words, detail, sign) = match marks.is_selected {
        true => (p.on_selected, p.on_selected, p.on_selected),
        false => (p.text, p.muted, p.accent),
    };
    let paper = || {
        v_flex()
            .size_full()
            .overflow_hidden()
            .px(px(14.))
            .pt(px(13.))
            .text_color(color(words))
    };
    match &thing.face {
        Face::Words { text, is_short } => {
            let longest = text.split_whitespace().map(|word| word.chars().count());
            // Only about: a long word may still go over two lines.
            let fits = longest.max().unwrap_or(0) as f32 * 10.5 <= width - 28.;
            let (size, line, weight) = match (is_short, fits) {
                (true, true) => (20., 26., FontWeight::SEMIBOLD),
                (true, false) => (16., 22., FontWeight::SEMIBOLD),
                (false, _) => (15., 21., FontWeight::NORMAL),
            };
            let lines = ((height - 18.) / line).floor().max(1.);
            paper()
                .child(
                    div()
                        .text_size(px(size))
                        .line_height(px(line))
                        .font_weight(weight)
                        .max_h(px(lines * line))
                        .overflow_hidden()
                        .child(text.clone()),
                )
                .into_any_element()
        }
        Face::Link { site, page } => paper()
            .gap(px(8.))
            .child(icon("globe", sign, 26.))
            .child(
                div()
                    .text_size(px(19.))
                    .line_height(px(25.))
                    .font_weight(FontWeight::BOLD)
                    .truncate()
                    .child(site.clone()),
            )
            .child(
                soft(page.clone(), cx)
                    .text_color(color(detail))
                    .line_height(px(19.))
                    .line_clamp(((height - 85.) / 19.).floor().max(1.) as usize),
            )
            .into_any_element(),
        Face::Files { shots, more } => {
            let cells = cells(shots.len(), width, height);
            let last = shots.len().saturating_sub(1);
            let has_badge = matches!(&thing.state, Some((tone, _)) if *tone != Tone::Good);
            let looks = looks.iter().chain(std::iter::repeat(&None));
            let shots = shots.iter().zip(looks).zip(cells).enumerate();
            div()
                .relative()
                .size_full()
                .children(shots.map(|(at, ((shot, look), cell))| {
                    let more = if at == last { *more } else { 0 };
                    let corners = (
                        cell.left == 0. && cell.top == 0.,
                        cell.top == 0. && cell.left + cell.width >= width,
                    );
                    picture(shot, look.as_ref(), cell, corners, more, !has_badge, cx)
                        .absolute()
                        .left(px(cell.left))
                        .top(px(cell.top))
                }))
                .into_any_element()
        }
    }
}

/// One file in its place. `corners` are whether it's at the tile's top left and top right, and
/// `has_room` is whether there's nothing at the bottom that words would be under.
fn picture(
    shot: &Shot,
    look: Option<&Look>,
    cell: Cell,
    corners: (bool, bool),
    more: usize,
    has_room: bool,
    cx: &App,
) -> Div {
    let p = cx.colors();
    let shorter = cell.width.min(cell.height);
    let round = |yes: bool| px(if yes { ROUND_INSIDE } else { 0. });
    let place = div()
        .relative()
        .w(px(cell.width))
        .h(px(cell.height))
        .rounded_tl(round(corners.0))
        .rounded_tr(round(corners.1))
        .bg(color(p.background))
        .flex()
        .items_center()
        .justify_center();
    let place = match look {
        // It's on its way, which is short.
        None => place,
        Some(Look::Picture(image)) => {
            let size = image.size(0);
            let shown = size.width.0.min(size.height.0) as f32;
            // A tiny picture stays small instead of turning into a blur.
            let fit = match shown < shorter * 0.4 {
                true => ObjectFit::ScaleDown,
                false => ObjectFit::Cover,
            };
            place
                .child(
                    img(image.clone())
                        .size_full()
                        .rounded_tl(round(corners.0))
                        .rounded_tr(round(corners.1))
                        .object_fit(fit),
                )
                .when(shot.kind == Kind::Video && more == 0, |s| {
                    s.child(play_mark(shorter, cx))
                })
        }
        Some(Look::Icon { icon, is_missing }) => {
            let size = (shorter * 0.5).clamp(26., 96.);
            let sign = match icon {
                Some(icon) => img(icon.clone())
                    .size(px(size))
                    .object_fit(ObjectFit::Contain)
                    .when(*is_missing, |s| s.opacity(0.45))
                    .into_any_element(),
                None => super::widgets::icon("file", p.muted, size * 0.8).into_any_element(),
            };
            place
                .flex_col()
                .gap(px(6.))
                .child(sign)
                .when(*is_missing && has_room && shorter > 100., |s| {
                    s.child(soft("Moved or deleted", cx).text_size(px(13.)))
                })
        }
    };
    place.when(more > 0, |s| {
        s.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(faint(p.surface, 0.82))
                .text_size(px(20.))
                .font_weight(FontWeight::BOLD)
                .child(format!("+{more}")),
        )
    })
}

fn play_mark(shorter: f32, cx: &App) -> Div {
    let p = cx.colors();
    let size = (shorter * 0.32).clamp(20., 48.);
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .size(px(size))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(color(p.surface))
                // The triangle's middle is left of its picture's.
                .pl(px(size * 0.06))
                .child(icon("play", p.text, size * 0.5)),
        )
}

/// `look` is what's known of the file from [`wanted_by_line`].
pub fn line(thing: &Thing, look: Option<&Look>, marks: Marks, cx: &App) -> Div {
    let p = cx.colors();
    let (words, detail) = match marks.is_selected {
        true => (p.on_selected, p.on_selected),
        false => (p.text, p.muted),
    };
    let symbol = |symbol| {
        div()
            .size(px(SMALL_PICTURE))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(10.))
            .bg(color(p.surface))
            .border_1()
            .border_color(color(p.border))
            .child(icon(symbol, p.accent, 20.))
            .into_any_element()
    };
    let small = match &thing.face {
        Face::Words { .. } => symbol("message-square-text"),
        Face::Link { .. } => symbol("globe"),
        Face::Files { shots, .. } => match look {
            None => div().size(px(SMALL_PICTURE)).into_any_element(),
            Some(Look::Picture(image)) => div()
                .relative()
                .size(px(SMALL_PICTURE))
                // In a flexible box, the picture's own proportions don't change its size.
                .flex()
                .items_center()
                .child(
                    img(image.clone())
                        .size_full()
                        .rounded(px(10.))
                        .object_fit(ObjectFit::Cover),
                )
                .when(shots.iter().take(1).any(|s| s.kind == Kind::Video), |s| {
                    s.child(play_mark(SMALL_PICTURE, cx))
                })
                .into_any_element(),
            Some(Look::Icon { icon: None, .. }) => symbol("file"),
            Some(Look::Icon {
                icon: Some(icon),
                is_missing,
            }) => div()
                .size(px(SMALL_PICTURE))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    img(icon.clone())
                        .size(px(36.))
                        .object_fit(ObjectFit::Contain)
                        .when(*is_missing, |s| s.opacity(0.45)),
                )
                .into_any_element(),
        },
    };
    let about = match (&thing.why, &thing.size) {
        (Some(why), _) => format!("{}. {why}", thing.peer),
        (None, Some(size)) => format!("{}, {size}", thing.peer),
        (None, None) => thing.peer.clone(),
    };
    let state = match &thing.state {
        _ if marks.is_copied => Some((p.success, "Copied".to_owned())),
        Some((Tone::Calm, state)) => Some((p.text, state.clone())),
        Some((tone, state)) => Some((tone_look(*tone, cx).1, state.clone())),
        None => None,
    };
    h_flex()
        .relative()
        .size_full()
        .px(px(8.))
        .gap(px(14.))
        .rounded(px(12.))
        .when(marks.is_selected, |s| s.bg(color(p.selected)))
        .child(div().flex_none().child(small))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(name(&thing.title_alone).text_color(color(words)))
                .child(
                    soft(about, cx)
                        .line_height(px(19.))
                        .truncate()
                        .text_color(color(detail)),
                )
                .children(
                    thing
                        .progress
                        .map(|done| div().pt(px(3.)).child(bar(done, cx))),
                ),
        )
        .child(
            v_flex()
                .flex_none()
                .items_end()
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(color(detail))
                .child(thing.time.clone())
                .children(state.map(|(tint, state)| {
                    let tint = if marks.is_selected {
                        p.on_selected
                    } else {
                        tint
                    };
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(color(tint))
                        .child(state)
                })),
        )
        .when(marks.has_focus, |s| s.child(outline(1., 2., 12., p.accent)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_share_a_tile_without_overlapping() {
        for count in 1..=4 {
            let cells = cells(count, 200., 160.);
            assert_eq!(cells.len(), count);
            let area: f32 = cells.iter().map(|cell| cell.width * cell.height).sum();
            assert!(area > 200. * 160. * 0.97 && area <= 200. * 160.);
            let is_inside = |c: &Cell| c.left + c.width <= 200. && c.top + c.height <= 160.;
            assert!(cells.iter().all(is_inside), "{cells:?}");
        }
    }
}
