//! Start, stop and end times: a dropdown showing the time on this computer's clock,
//! which opens a calendar and the hour.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Timelike};
use eframe::egui::{self, RichText, Ui};
use serde_json::json;

use super::{Act, gray, red};
use crate::model::{Entity, FieldSpec};
use crate::times;

const LONG: &str = "%a %-d %b %Y, %H:%M";

pub(super) fn first_of_month(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap_or(d)
}

pub(super) fn add_months(d: NaiveDate, n: i32) -> NaiveDate {
    let months = d.year() * 12 + d.month0() as i32 + n;
    NaiveDate::from_ymd_opt(months.div_euclid(12), months.rem_euclid(12) as u32 + 1, 1).unwrap_or(d)
}

/// Read-only time (Created, Updated): on this computer's clock, Meta's text on hover.
pub(super) fn show(ui: &mut Ui, raw: &str) {
    if raw.is_empty() {
        ui.label("—");
        return;
    }
    ui.label(times::long_text(raw)).on_hover_text(raw);
}

/// Editable time field. Picking a day keeps the hour; an empty start means "when
/// published", an empty stop or end means "runs until stopped".
pub(super) fn field(ui: &mut Ui, e: &Entity, spec: &FieldSpec, acts: &mut Vec<Act>) {
    let raw = e.str(spec.key).to_string();
    let cur = times::local(&raw);
    let is_start = spec.key == "start_time";
    let text = match &cur {
        Some(t) => t.format(LONG).to_string(),
        None if raw.is_empty() => if is_start { "When published".into() } else { "No end date".into() },
        None => raw.clone(),
    };
    let id = ui.make_persistent_id(("time", &e.id, spec.key));
    let r = egui::ComboBox::from_id_salt(id)
        .selected_text(format!("📅 {text}"))
        .width(ui.available_width().min(260.0))
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| calendar(ui, id, e, spec, cur, acts));
    r.response.on_hover_text("On this computer's clock");

    // The account's clock, when it is not this computer's.
    if let Some(t) = times::parse(&raw)
        && *t.offset() != times::local_offset_at(&t)
    {
        let note = format!("{} on the account's clock ({})", t.format(LONG), times::offset_text(*t.offset()));
        ui.label(RichText::new(note).small().color(gray()));
    }
    if !is_start
        && let (Some(end), Some(start)) = (times::parse(&raw), times::parse(e.str("start_time")))
        && end <= start
    {
        ui.label(RichText::new("Ends before it starts").small().color(red()));
    }
    if is_start && e.is_new() && cur.is_some_and(|t| t < Local::now()) {
        ui.label(RichText::new("In the past: it starts as soon as it is published").small().color(gray()));
    }
}

fn calendar(ui: &mut Ui, id: egui::Id, e: &Entity, spec: &FieldSpec, cur: Option<DateTime<Local>>, acts: &mut Vec<Act>) {
    let today = Local::now().date_naive();
    let picked = cur.map(|t| t.date_naive());
    // A new end defaults to the end of the day, a new start to its beginning.
    let (hour, minute) = cur.map(|t| (t.hour(), t.minute())).unwrap_or(if spec.key == "start_time" { (0, 0) } else { (23, 59) });
    let month_id = id.with("month");
    let mut shown = ui.data(|d| d.get_temp::<NaiveDate>(month_id)).unwrap_or_else(|| first_of_month(picked.unwrap_or(today)));
    let mut set = |date: NaiveDate, h: u32, m: u32| {
        if let Some(t) = times::at(date, h, m) {
            acts.push(Act::SetField(e.id.clone(), spec.key, Some(json!(times::to_meta(&t)))));
        }
    };

    ui.horizontal(|ui| {
        if ui.small_button("◀").on_hover_text("Previous month").clicked() {
            shown = add_months(shown, -1);
        }
        ui.add_sized([150.0, 20.0], egui::Label::new(RichText::new(shown.format("%B %Y").to_string()).strong()));
        if ui.small_button("▶").on_hover_text("Next month").clicked() {
            shown = add_months(shown, 1);
        }
    });
    egui::Grid::new(id.with("days")).spacing([2.0, 2.0]).show(ui, |ui| {
        for w in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
            ui.add_sized([28.0, 16.0], egui::Label::new(RichText::new(w).small().color(gray())));
        }
        ui.end_row();
        let lead = i64::from(shown.weekday().num_days_from_monday());
        let mut day = shown - Duration::days(lead);
        loop {
            for _ in 0..7 {
                let in_month = day.month() == shown.month();
                let mut t = RichText::new(day.day().to_string());
                if !in_month {
                    t = t.color(gray());
                }
                if day == today {
                    t = t.strong().underline();
                }
                let r = ui.add_sized([28.0, 22.0], egui::Button::selectable(picked == Some(day), t));
                if r.clicked() {
                    set(day, hour, minute);
                    if !in_month {
                        shown = first_of_month(day);
                    }
                }
                day += Duration::days(1);
            }
            ui.end_row();
            if day.month() != shown.month() {
                break;
            }
        }
    });
    ui.data_mut(|d| d.insert_temp(month_id, shown));

    ui.separator();
    ui.horizontal(|ui| {
        ui.label("Time");
        let (mut h, mut m) = (hour, minute);
        let two = |n: f64, _| format!("{:02}", n as u32);
        let rh = ui.add(egui::DragValue::new(&mut h).range(0..=23).speed(0.1).custom_formatter(two));
        ui.label(":");
        let rm = ui.add(egui::DragValue::new(&mut m).range(0..=59).speed(0.2).custom_formatter(two));
        if rh.changed() || rm.changed() {
            set(picked.unwrap_or(today), h, m);
        }
    });
    ui.label(RichText::new(format!("This computer's clock ({})", times::offset_text(*Local::now().offset()))).small().color(gray()));
    ui.horizontal(|ui| {
        if ui.button("This month").clicked() {
            shown = first_of_month(today);
            ui.data_mut(|d| d.insert_temp(month_id, shown));
        }
        // A published item always has a start; only an end can be taken away.
        let is_start = spec.key == "start_time";
        let clear = if is_start { "When published" } else { "No end date" };
        if !e.str(spec.key).is_empty() && (!is_start || e.is_new()) && ui.button(clear).clicked() {
            acts.push(Act::SetField(e.id.clone(), spec.key, None));
            ui.close();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_roll_over_years() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        assert_eq!(add_months(d, 1), NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert_eq!(add_months(d, -12), NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
        assert_eq!(add_months(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(), -1), NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
        assert_eq!(first_of_month(NaiveDate::from_ymd_opt(2026, 2, 28).unwrap()), NaiveDate::from_ymd_opt(2026, 2, 1).unwrap());
    }
}
