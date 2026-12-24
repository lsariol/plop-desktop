//! A month with how much each day has, to jump to one of its days.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, FocusHandle, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    Window, div, px,
};
use gpui_component::{h_flex, v_flex};
use jiff::ToSpan as _;
use jiff::civil::Date;

use super::head::panel_card;
use super::{Items, today};
use crate::dates;
use crate::library::filter::{Dates, Part};
use crate::text::count;
use crate::theme::{Colors as _, color, em};
use crate::ui::scroll::scroll;
use crate::ui::widgets::{big, plain_button, soft, symbol_button};

const DAY: (f32, f32) = (44., 40.);
/// With less room, the list of months is left out.
const ROOMY: f32 = 560.;

pub(super) struct Calendar {
    focus: FocusHandle,
    /// Where the keyboard is, whose month is shown. None until someone moved.
    day: Option<Date>,
}

impl Calendar {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            focus: cx.focus_handle().tab_stop(true),
            day: None,
        }
    }
}

/// Where a key leads in a calendar.
fn step(day: Date, key: &str) -> Option<Date> {
    let there = match key {
        "left" => day.yesterday(),
        "right" => day.tomorrow(),
        "up" => day.checked_sub(7.days()),
        "down" => day.checked_add(7.days()),
        "pageup" => day.checked_sub(1.month()),
        "pagedown" => day.checked_add(1.month()),
        "home" => Ok(day.first_of_month()),
        "end" => Ok(day.last_of_month()),
        _ => return None,
    };
    there.ok()
}

/// The days of a month in weeks, with the ends of the months around it.
fn weeks(day: Date) -> Vec<[Date; 7]> {
    let first = day.first_of_month();
    let before = i64::from(first.weekday().since(dates::first_day_of_week()));
    let days_in_month = i64::from(day.days_in_month());
    let weeks = (before + days_in_month + 6) / 7;
    let at = |week: i64, column: i64| first.saturating_add((week * 7 + column - before).days());
    (0..weeks)
        .map(|week| std::array::from_fn(|column| at(week, column as i64)))
        .collect()
}

impl Items {
    /// The day the calendar shows: where the keyboard is, or the newest day with anything.
    fn calendar_day(&self) -> Date {
        let newest = self.catalog.sections.first().map(|section| section.date);
        self.calendar.day.or(newest).unwrap_or_else(today)
    }

    fn count_of(&self, day: Date) -> usize {
        let mut sections = self.catalog.sections.iter();
        let section = sections.find(|section| section.date == day);
        section.map_or(0, |section| section.count)
    }

    /// Each month that has anything, the newest first.
    fn months(&self) -> Vec<(Date, usize)> {
        let mut months: Vec<(Date, usize)> = Vec::new();
        for section in &self.catalog.sections {
            let first = section.date.first_of_month();
            match months.last_mut().filter(|(month, _)| *month == first) {
                Some((_, count)) => *count += section.count,
                None => months.push((first, section.count)),
            }
        }
        months
    }

    fn turn_to(&mut self, day: Date, cx: &mut Context<Self>) {
        self.calendar.day = Some(day);
        cx.notify();
    }

    fn press_in_calendar(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let day = self.calendar_day();
        let key = event.keystroke.key.as_str();
        if let Some(there) = step(day, key) {
            self.turn_to(there, cx);
        } else if matches!(key, "enter" | "space") {
            self.jump_to(day, window, cx);
        } else {
            return;
        }
        cx.stop_propagation();
    }

    pub(super) fn calendar(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let day = self.calendar_day();
        let turn = |by: i64| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, cx| {
                let month = this.calendar_day().checked_add(by.months());
                this.turn_to(month.unwrap_or(day), cx);
            })
        };
        let name = dates::month(day);
        let title = h_flex()
            .gap(px(4.))
            .child(big(name.clone(), 18.).flex_1())
            .child(
                symbol_button("month-before", "chevron-left", "The month before", cx)
                    .on_click(turn(-1)),
            )
            .child(
                symbol_button("month-after", "chevron-right", "The month after", cx)
                    .on_click(turn(1)),
            );
        let only = Dates::Month(day.year(), day.month());
        let is_only = self.filter.dates == Some(only);
        let words = match is_only {
            true => "Show all dates".to_owned(),
            false => format!("Show only {name}"),
        };
        let only = plain_button("only-month", words, cx).on_click(
            cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_part(Part::Dates(only), cx)),
        );
        let month = v_flex()
            .w_full()
            .max_w(em(DAY.0 * 7.))
            .gap(px(10.))
            .child(title)
            .child(self.grid(day, cx))
            .child(h_flex().child(only));
        let months = (width >= ROOMY).then(|| self.month_list(day, cx));
        panel_card(cx).child(
            h_flex()
                .items_start()
                .gap(px(24.))
                .child(month)
                .children(months),
        )
    }

    fn grid(&self, day: Date, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let weeks = weeks(day);
        let names = weeks[0].map(|day| day.strftime("%a").to_string());
        let rows: Vec<Div> = weeks
            .into_iter()
            .map(|week| h_flex().children(week.map(|date| self.day(date, day, cx))))
            .collect();
        let focus = &self.calendar.focus;
        v_flex()
            .id("days")
            .role(gpui::Role::ListBox)
            .aria_label("Days. Enter goes to one.")
            .track_focus(focus)
            .on_key_down(cx.listener(Self::press_in_calendar))
            .border_2()
            .border_color(gpui::transparent_black())
            .rounded(px(12.))
            .focus_visible(|s| s.border_color(color(cx.colors().accent)))
            .child(h_flex().children(names.map(|name| {
                soft(name, cx)
                    .flex_1()
                    .min_w_0()
                    .text_center()
                    .text_size(em(12.))
            })))
            .children(rows)
    }

    fn day(&self, date: Date, chosen: Date, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.colors();
        let place = v_flex()
            .flex_1()
            .min_w_0()
            .h(em(DAY.1))
            .items_center()
            .justify_center();
        if date.first_of_month() != chosen.first_of_month() {
            return place.into_any_element();
        }
        let things = self.count_of(date);
        let is_chosen = self.calendar.day == Some(date);
        let spoken = format!(
            "{}, {}",
            dates::weekday_and_date(date),
            match things {
                0 => "nothing".to_owned(),
                things => count(things, "thing", "things"),
            }
        );
        let (words, detail) = match is_chosen {
            true => (p.on_selected, p.on_selected),
            false if things > 0 => (p.text, p.accent),
            false => (p.muted, p.muted),
        };
        place
            .id(("day", date.day_of_year() as usize))
            .role(gpui::Role::ListBoxOption)
            .aria_label(spoken)
            .aria_selected(is_chosen)
            .when(is_chosen, |s| s.aria_active_descendant())
            .rounded(px(10.))
            .border_1()
            .border_color(match date == today() {
                true => color(p.accent),
                false => gpui::transparent_black(),
            })
            .when(is_chosen, |s| s.bg(color(p.selected)))
            .line_height(em(17.))
            .text_color(color(words))
            .child(
                div()
                    .when(things > 0, |s| s.font_weight(FontWeight::BOLD))
                    .child(date.day().to_string()),
            )
            .when(things > 0, |s| {
                s.cursor_pointer()
                    .hover(|s| s.bg(color(p.pressed)))
                    .child(
                        div()
                            .text_size(em(11.))
                            .line_height(em(13.))
                            .text_color(color(detail))
                            .child(things.to_string()),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.calendar.day = Some(date);
                        this.jump_to(date, window, cx);
                    }))
            })
            .into_any_element()
    }

    /// All months with anything, to get to one that's far away.
    fn month_list(&self, day: Date, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let p = cx.colors();
        let shown = day.first_of_month();
        let rows: Vec<_> = self
            .months()
            .into_iter()
            .map(|(month, things)| {
                let is_shown = month == shown;
                let words = match is_shown {
                    true => p.on_selected,
                    false => p.text,
                };
                let name = dates::month(month);
                h_flex()
                    .id((
                        "month",
                        (month.year() as usize) * 12 + month.month() as usize,
                    ))
                    .role(gpui::Role::Button)
                    .aria_label(format!("{name}, {}", count(things, "thing", "things")))
                    .tab_index(0)
                    .cursor_pointer()
                    .justify_between()
                    .gap(px(16.))
                    .px(px(12.))
                    .py(px(5.))
                    .rounded(px(10.))
                    .border_2()
                    .border_color(gpui::transparent_black())
                    .focus_visible(|s| s.border_color(color(p.accent)))
                    .text_color(color(words))
                    .when(is_shown, |s| s.bg(color(p.selected)))
                    .child(name)
                    .child(
                        soft(things.to_string(), cx).text_color(color(match is_shown {
                            true => p.on_selected,
                            false => p.muted,
                        })),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.turn_to(month, cx);
                    }))
            })
            .collect();
        let list = v_flex().pr(px(12.)).children(rows);
        div().flex_1().min_w_0().max_w(em(300.)).child(
            scroll("months", list).max_height(em(DAY.1 * 7.).to_pixels(px(16.) * cx.text_scale())),
        )
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::Weekday;

    use super::*;

    #[test]
    fn weeks_begin_on_the_first_day_and_hold_the_whole_month() {
        let days = ["2026-02-10", "2026-03-31", "2027-02-01", "2024-02-29"];
        for day in days {
            holds_the_month(day.parse().unwrap(), Weekday::Monday);
        }
        dates::tests::like_america();
        for day in days {
            holds_the_month(day.parse().unwrap(), Weekday::Sunday);
        }
    }

    fn holds_the_month(day: Date, first_day: Weekday) {
        let weeks = weeks(day);
        let days: Vec<Date> = weeks.concat();
        assert_eq!(days[0].weekday(), first_day, "{day}");
        assert!(
            days.windows(2)
                .all(|two| two[0].tomorrow().unwrap() == two[1])
        );
        let first = days.iter().position(|d| *d == day.first_of_month());
        assert!(first.is_some_and(|at| at < 7), "{day}");
        let last = days.iter().rposition(|d| *d == day.last_of_month());
        assert!(last.is_some_and(|at| at + 7 >= days.len()), "{day}");
    }

    #[test]
    fn keys_lead_through_the_months() {
        let day: Date = "2026-03-31".parse().unwrap();
        let there = |key| step(day, key).map(|day| day.to_string());
        assert_eq!(there("right").as_deref(), Some("2026-04-01"));
        assert_eq!(there("up").as_deref(), Some("2026-03-24"));
        // A shorter month ends earlier.
        assert_eq!(there("pageup").as_deref(), Some("2026-02-28"));
        assert_eq!(there("home").as_deref(), Some("2026-03-01"));
        assert_eq!(there("x"), None);
    }
}
