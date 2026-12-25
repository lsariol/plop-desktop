//! How one thing in the library is drawn: as a tile with a picture, or as a line in the list.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Div, FontWeight, IntoElement, ObjectFit, ParentElement as _, Styled as _,
    StyledImage as _, div, img, px, relative,
};
use gpui_component::{h_flex, v_flex};

use super::shelf::picture_height;
use super::widgets::{icon, soft, steady_digits, tag_dot, tone_look};
use plop_core::Kind;

use crate::library::{Face, Shot, TagLook, Thing, split_ending};
use crate::preferences::View;
use crate::present::Tone;
use crate::theme::{Colors as _, color, em, faint};
use crate::thumbnails::Look;

/// How round a tile is, and the pictures inside its line.
const ROUND: f32 = 16.;
const ROUND_INSIDE: f32 = ROUND - 1.;
const SMALL_PICTURE: f32 = 48.;
/// Between the pictures on one tile.
const SEAM: f32 = 2.;
/// Tags shown as dots before "and more" is meant by the last one.
const MOST_DOTS: usize = 4;
/// Room for how fast something moves and how much of it has, whatever the numbers are.
const ROOM_FOR_RATE: f32 = 76.;
/// A line with less room leaves the names of tags out.
const ROOM_FOR_TAGS: f32 = 700.;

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

/// The same for the gallery, whose pictures are square.
pub fn wanted_by_picture(thing: &Thing, width: f32) -> Vec<(&Shot, f32)> {
    match &thing.face {
        Face::Files { shots, .. } => shots.iter().take(1).map(|s| (s, width)).collect(),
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
                .child(
                    h_flex()
                        .min_w_0()
                        .gap(px(6.))
                        .when(thing.is_unread, |s| s.child(new_mark(marks, cx)))
                        .child(name(&thing.title).min_w_0().text_color(color(words))),
                )
                .when(marks.is_selected, |s| s.child(check_mark(cx))),
        )
        .child(
            h_flex()
                .gap(px(6.))
                .text_size(em(13.))
                .line_height(em(18.))
                .text_color(color(detail))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(thing.peer.clone()),
                )
                .children(dots(&thing.tags, marks, cx))
                .when(thing.is_favorite, |s| s.child(star(marks, cx)))
                .when(delivered, |s| {
                    let tint = if marks.is_selected { detail } else { p.success };
                    s.child(icon("check", tint, 14.))
                })
                .child(time_or_rate(thing).flex_none()),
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

/// While something moves, how fast it does says more than when it began.
fn time_or_rate(thing: &Thing) -> Div {
    let words = thing.rate.as_ref().unwrap_or(&thing.time);
    div().font_features(steady_digits()).child(words.clone())
}

/// Says that something is selected, whatever the colors are.
fn check_mark(cx: &App) -> Div {
    let p = cx.colors();
    div()
        .flex_none()
        .size(em(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(color(p.accent))
        .child(icon("check", p.background, 14.))
}

/// Nobody has looked at it yet.
fn new_mark(marks: Marks, cx: &App) -> Div {
    let p = cx.colors();
    let tint = if marks.is_selected {
        p.on_selected
    } else {
        p.accent
    };
    div()
        .flex_none()
        .size(em(9.))
        .rounded_full()
        .bg(color(tint))
}

fn star(marks: Marks, cx: &App) -> impl IntoElement + use<> {
    let p = cx.colors();
    let tint = if marks.is_selected {
        p.on_selected
    } else {
        p.accent
    };
    icon("star-fill", tint, 14.)
}

/// Tags where there's no room for their names.
fn dots(tags: &[TagLook], marks: Marks, cx: &App) -> Option<Div> {
    let shown = tags.iter().take(MOST_DOTS);
    let dots = shown.map(|tag| tag_dot(tag.color, marks.is_selected, 9., cx));
    (!tags.is_empty()).then(|| h_flex().flex_none().gap(px(3.)).children(dots))
}

/// What's drawn until something was read.
pub fn empty(width: f32, view: View, cx: &App) -> Div {
    let p = cx.colors();
    let place = div().flex_none().w(px(width)).h_full();
    match view {
        View::Tiles => place
            .rounded(px(ROUND))
            .border_1()
            .border_color(color(p.border))
            .bg(color(p.surface)),
        View::Gallery => place.bg(color(p.surface)),
        View::List => place.px(px(8.)).flex().items_center().child(
            div()
                .size(px(SMALL_PICTURE))
                .rounded(px(10.))
                .bg(color(p.surface)),
        ),
    }
}

/// A photo or video in the gallery, without words.
pub fn only_picture(thing: &Thing, width: f32, look: Option<&Look>, marks: Marks, cx: &App) -> Div {
    let p = cx.colors();
    let (shot, count) = match &thing.face {
        Face::Files { shots, more } => (shots.first(), shots.len() + more),
        _ => (None, 0),
    };
    let cell = Cell {
        left: 0.,
        top: 0.,
        width,
        height: width,
    };
    let corner = || {
        h_flex()
            .absolute()
            .top(px(8.))
            .px(px(8.))
            .py(px(3.))
            .gap(px(5.))
            .rounded_full()
            .bg(color(p.surface))
            .border_1()
            .border_color(color(p.border))
            .text_size(em(13.))
            .line_height(em(18.))
            .font_weight(FontWeight::SEMIBOLD)
    };
    let has_marks = thing.is_unread || thing.is_favorite || marks.is_copied;
    let plain = Marks {
        is_selected: false,
        ..marks
    };
    div()
        .relative()
        .size_full()
        .children(shot.map(|shot| picture(shot, look, cell, (false, false), 0, true, cx)))
        .when(count > 1, |s| {
            s.child(
                corner()
                    .right(px(8.))
                    .child(icon("images", p.text, 14.))
                    .child(count.to_string()),
            )
        })
        .when(has_marks, |s| {
            s.child(
                corner()
                    .left(px(8.))
                    .min_h(em(26.))
                    .when(thing.is_unread, |s| s.child(new_mark(plain, cx)))
                    .when(thing.is_favorite, |s| s.child(star(plain, cx)))
                    .when(marks.is_copied, |s| {
                        s.child(icon("check", p.success, 14.)).child("Copied")
                    }),
            )
        })
        .when(marks.is_selected, |s| {
            s.child(outline(0., 4., 0., p.accent))
                .child(check_mark(cx).absolute().right(px(10.)).bottom(px(10.)))
        })
        .when(marks.has_focus, |s| {
            // Over any picture, one of the two lines can be seen.
            s.child(outline(0., 3., 0., p.accent))
                .child(outline(3., 2., 0., p.surface))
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
pub fn name(name: &str) -> Div {
    let (start, ending) = split_ending(name);
    h_flex()
        .text_size(em(15.))
        .line_height(em(21.))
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
            let symbol = if thing.is_paused { "pause" } else { symbol };
            let words = match &thing.time_left {
                Some(left) => format!("{words}, {left}"),
                None => words.clone(),
            };
            Some((symbol, tint, words))
        }
    };
    let badge = state.map(|(symbol, tint, words)| {
        h_flex()
            .absolute()
            .left(px(8.))
            .max_w(relative(0.94))
            .font_features(steady_digits())
            .bottom(px(if thing.progress.is_some() { 14. } else { 8. }))
            .px(px(9.))
            .py(px(3.))
            .gap(px(5.))
            .rounded_full()
            .bg(color(p.surface))
            .border_1()
            .border_color(color(p.border))
            .text_size(em(13.))
            .line_height(em(18.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(color(tint))
            .child(icon(symbol, tint, 14.))
            .child(div().min_w_0().truncate().child(words))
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
            let scale = cx.text_scale();
            let fits = longest.max().unwrap_or(0) as f32 * 10.5 * scale <= width - 28.;
            let (size, line, weight) = match (is_short, fits) {
                (true, true) => (20., 26., FontWeight::SEMIBOLD),
                (true, false) => (16., 22., FontWeight::SEMIBOLD),
                (false, _) => (15., 21., FontWeight::NORMAL),
            };
            let lines = ((height - 18.) / (line * scale)).floor().max(1.);
            paper()
                .child(
                    div()
                        .text_size(em(size))
                        .line_height(em(line))
                        .font_weight(weight)
                        .max_h(em(lines * line))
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
                    .text_size(em(19.))
                    .line_height(em(25.))
                    .font_weight(FontWeight::BOLD)
                    .truncate()
                    .child(site.clone()),
            )
            .child(
                soft(page.clone(), cx)
                    .text_color(color(detail))
                    .line_height(em(19.))
                    .text_ellipsis()
                    .line_clamp(((height / cx.text_scale() - 85.) / 19.).floor().max(1.) as usize),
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
                    s.child(soft("Moved or deleted", cx).text_size(em(13.)))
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
                .text_size(em(20.))
                .font_weight(FontWeight::BOLD)
                .child(format!("+{more}")),
        )
    })
}

pub fn play_mark(shorter: f32, cx: &App) -> Div {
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

/// The names of tags, as many as a line has room for.
fn tag_names(tags: &[TagLook], width: f32, marks: Marks, cx: &App) -> Option<Div> {
    let p = cx.colors();
    let detail = if marks.is_selected {
        p.on_selected
    } else {
        p.muted
    };
    if tags.is_empty() || width < ROOM_FOR_TAGS * cx.text_scale() {
        return dots(tags, marks, cx);
    }
    let names = tags.iter().take(3).map(|tag| {
        h_flex()
            .max_w(em(150.))
            .px(px(9.))
            .py(px(2.))
            .gap(px(6.))
            .rounded_full()
            .border_1()
            .border_color(color(p.border))
            .bg(color(p.surface))
            .text_color(color(p.text))
            .text_size(em(13.))
            .line_height(em(18.))
            .child(tag_dot(tag.color, false, 9., cx))
            .child(div().min_w_0().truncate().child(tag.name.clone()))
    });
    let more = tags.len().saturating_sub(3);
    Some(
        h_flex()
            .flex_none()
            .gap(px(6.))
            .children(names)
            .when(more > 0, |s| {
                s.child(div().text_color(color(detail)).child(format!("+{more}")))
            }),
    )
}

/// `look` is what's known of the file from [`wanted_by_line`].
pub fn line(thing: &Thing, width: f32, look: Option<&Look>, marks: Marks, cx: &App) -> Div {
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
    // While something moves, how long it takes matters more than how large it is.
    let about = match (&thing.why, thing.time_left.as_ref().or(thing.size.as_ref())) {
        (Some(why), _) => format!("{}. {why}", thing.peer),
        (None, Some(more)) => format!("{}, {more}", thing.peer),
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
                .child(
                    h_flex()
                        .gap(px(7.))
                        .when(thing.is_unread, |s| s.child(new_mark(marks, cx)))
                        .child(name(&thing.title_alone).min_w_0().text_color(color(words))),
                )
                .child(
                    soft(about, cx)
                        .font_features(steady_digits())
                        .line_height(em(19.))
                        .truncate()
                        .text_color(color(detail)),
                )
                .children(
                    thing
                        .progress
                        .map(|done| div().pt(px(3.)).child(bar(done, cx))),
                ),
        )
        .children(tag_names(&thing.tags, width, marks, cx))
        .when(thing.is_favorite, |s| s.child(star(marks, cx)))
        .child(
            v_flex()
                .flex_none()
                .items_end()
                .when(thing.progress.is_some(), |s| s.min_w(em(ROOM_FOR_RATE)))
                .font_features(steady_digits())
                .text_size(em(13.))
                .line_height(em(19.))
                .text_color(color(detail))
                .child(time_or_rate(thing))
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
