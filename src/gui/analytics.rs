//! Analytics mode's own widgets: the switch between the modes, the period picker, and
//! what Properties shows of an item's numbers (tiles, a chart and a table day by day).

use chrono::{Datelike, Duration, NaiveDate};
use eframe::egui::{self, Color32, CornerRadius, RichText, Sense, Stroke, Ui, pos2, vec2};

use super::datetime::{add_months, first_of_month};
use super::{Act, amber, blue, gray, green};
use crate::insights::{self, ChartMetric, Daily, Metrics, Period, Preset, Step};
use crate::library::Library;
use crate::model::Kind;
use crate::theme::{self, BtnKind, Skin};

/// "✎ Edit" and "📊 Analytics", before the level tabs. The mode picked, when it changed.
pub(super) fn mode_switch(ui: &mut Ui, analytics: bool) -> Option<bool> {
    let keys = super::keys::shortcut(super::keys::Cmd::Analytics).map(|s| ui.ctx().format_shortcut(&s)).unwrap_or_default();
    let mut picked = None;
    let edit = theme::tab(ui, "✎ Edit", !analytics)
        .on_hover_text(format!("Edit mode: the settings of the campaigns, ad sets and ads ({keys} switches)"));
    if edit.clicked() && analytics {
        picked = Some(false);
    }
    let stats = theme::tab(ui, "📊 Analytics", analytics)
        .on_hover_text(format!("Analytics mode: what they spent and got in a period, read from Meta ({keys} switches)"));
    if stats.clicked() && !analytics {
        picked = Some(true);
    }
    picked
}

/// The period button: "📅 Last 7 days: 7–13 Nov 2026 ▾". `days`: the days Meta counted
/// for it, once read. Its menu lists the presets as rows, then a calendar for chosen days.
pub(super) fn period_menu(
    ui: &mut Ui,
    skin: Option<&Skin>,
    period: &Period,
    days: Option<(NaiveDate, NaiveDate)>,
    today: NaiveDate,
    tz: &str,
    acts: &mut Vec<Act>,
) -> egui::Response {
    let label = match (period, days.or_else(|| period.dates(today))) {
        (Period::Range(a, b), _) => format!("📅 {}", insights::days_text(*a, *b)),
        (Period::Preset(p), Some((a, b))) => format!("📅 {}: {}", p.label(), insights::days_text(a, b)),
        (Period::Preset(p), None) => format!("📅 {}", p.label()),
    };
    theme::menu_button(ui, skin, &label, BtnKind::Normal, true, |ui| {
        ui.set_min_width(330.0);
        egui::Grid::new("period_presets").num_columns(3).spacing([6.0, 2.0]).show(ui, |ui| {
            for p in Preset::ALL {
                let on = *period == Period::Preset(p);
                ui.label(if on { RichText::new("✔").strong() } else { RichText::new("") });
                if ui.selectable_label(on, p.label()).clicked() {
                    acts.push(Act::SetPeriod(Period::Preset(p)));
                    ui.close();
                }
                let d = p.dates(today).map_or_else(|| "since the first ad".to_string(), |(a, b)| insights::days_text(a, b));
                ui.label(RichText::new(d).small().color(gray()));
                ui.end_row();
            }
        });
        ui.separator();
        ui.label(RichText::new("Custom").strong());
        range_calendar(ui, period, today, acts);
        ui.add_space(4.0);
        let tz = if tz.is_empty() { String::new() } else { format!(" ({tz})") };
        ui.label(
            RichText::new(format!("Days are the ad account's{tz}. “Last N days” leave today out, as in Ads Manager."))
                .small()
                .color(gray()),
        );
    })
    .on_hover_text("The period the numbers cover")
}

/// What the calendar of chosen days remembers while its menu is open.
#[derive(Clone)]
struct Pick {
    /// The period it was opened for (another period starts it over).
    period: String,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
    month: NaiveDate,
}

/// A month's days: a first click picks the first day, a second the last (in either
/// order); "Show these days" applies them. Days after the account's today are off.
fn range_calendar(ui: &mut Ui, period: &Period, today: NaiveDate, acts: &mut Vec<Act>) {
    let id = ui.make_persistent_id("period_range");
    let key = period.key();
    let mut st = ui.data(|d| d.get_temp::<Pick>(id)).filter(|p| p.period == key).unwrap_or_else(|| match period {
        Period::Range(a, b) => Pick { period: key.clone(), from: Some(*a), to: Some(*b), month: first_of_month(*b) },
        Period::Preset(_) => Pick { period: key.clone(), from: None, to: None, month: first_of_month(today) },
    });
    ui.horizontal(|ui| {
        if ui.small_button("◀").on_hover_text("Previous month").clicked() {
            st.month = add_months(st.month, -1);
        }
        ui.add_sized([150.0, 20.0], egui::Label::new(RichText::new(st.month.format("%B %Y").to_string()).strong()));
        let next = add_months(st.month, 1);
        if ui.add_enabled(next <= today, egui::Button::new("▶").small()).on_hover_text("Next month").clicked() {
            st.month = next;
        }
    });
    egui::Grid::new(id.with("days")).spacing([2.0, 2.0]).show(ui, |ui| {
        for w in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
            ui.add_sized([28.0, 16.0], egui::Label::new(RichText::new(w).small().color(gray())));
        }
        ui.end_row();
        let lead = i64::from(st.month.weekday().num_days_from_monday());
        let mut day = st.month - Duration::days(lead);
        loop {
            for _ in 0..7 {
                let in_month = day.month() == st.month.month();
                let picked = match (st.from, st.to) {
                    (Some(a), Some(b)) => day >= a && day <= b,
                    (Some(a), None) => day == a,
                    _ => false,
                };
                let mut t = RichText::new(day.day().to_string());
                if !in_month {
                    t = t.color(gray());
                }
                if day == today {
                    t = t.strong().underline();
                }
                let b = egui::Button::selectable(picked, t);
                let r = ui.add_enabled_ui(day <= today, |ui| ui.add_sized([28.0, 22.0], b)).inner;
                if r.clicked() {
                    match (st.from, st.to) {
                        (Some(a), None) if day >= a => st.to = Some(day),
                        (Some(a), None) => {
                            st.from = Some(day);
                            st.to = Some(a);
                        }
                        _ => {
                            st.from = Some(day);
                            st.to = None;
                        }
                    }
                }
                day += Duration::days(1);
            }
            ui.end_row();
            if day.month() != st.month.month() {
                break;
            }
        }
    });
    ui.horizontal(|ui| {
        let text = match (st.from, st.to) {
            (Some(a), Some(b)) => insights::days_text(a, b),
            (Some(a), None) => format!("{} (click the last day)", insights::days_text(a, a)),
            _ => "Click the first day, then the last".to_string(),
        };
        ui.label(RichText::new(text).color(gray()));
    });
    if let Some(a) = st.from {
        let b = st.to.unwrap_or(a);
        if ui.button("Show these days").clicked() {
            acts.push(Act::SetPeriod(Period::Range(a, b)));
            ui.close();
        }
    }
    ui.data_mut(|d| d.insert_temp(id, st));
}

/// "14:32" today, "13 Nov 14:32" before.
pub(super) fn as_of(t: chrono::DateTime<chrono::Local>) -> String {
    if t.date_naive() == chrono::Local::now().date_naive() { t.format("%H:%M").to_string() } else { t.format("%-d %b %H:%M").to_string() }
}

/// One tile: a label, the value under it, and a note under that (what a result is).
struct Tile {
    label: &'static str,
    value: String,
    note: String,
    /// A ranking's color (green above average, amber below).
    color: Option<Color32>,
}

fn tile(label: &'static str, value: String) -> Tile {
    Tile { label, value, note: String::new(), color: None }
}

/// The ranking's words and color: green above average, amber below.
fn ranking(label: &'static str, r: &str) -> Tile {
    let color = match r {
        "ABOVE_AVERAGE" => Some(green()),
        x if x.starts_with("BELOW_AVERAGE") => Some(amber()),
        _ => None,
    };
    let text = insights::ranking_text(r);
    Tile { label, value: if text.is_empty() { "—".into() } else { text }, note: String::new(), color }
}

fn money_or_dash(v: Option<f64>, currency: &str) -> String {
    v.map_or_else(|| "—".to_string(), |x| insights::money_text(x, currency))
}

fn pct_or_dash(v: Option<f64>) -> String {
    v.map_or_else(|| "—".to_string(), insights::pct_text)
}

/// The three numbers that matter most: amount spent, results and cost per result.
pub(super) fn key_tiles(ui: &mut Ui, m: &Metrics, currency: &str, lib: &Library) {
    let (results, what) = insights::results_parts(m, lib).unwrap_or_else(|| ("—".into(), String::new()));
    tile_group(
        ui,
        "RESULTS",
        &[
            tile("Amount spent", money_or_dash(Some(m.spend), currency)),
            Tile { label: "Results", value: results, note: what, color: None },
            tile("Cost per result", money_or_dash(m.cpr(), currency)),
        ],
    );
}

/// The rest of the period's numbers, in groups of tiles, three to a row. Groups with
/// nothing in them (no leads, no video) are left out.
pub(super) fn more_tiles(ui: &mut Ui, m: &Metrics, kind: Option<Kind>, currency: &str) {
    let money = |v: Option<f64>| money_or_dash(v, currency);
    let count = insights::count_text;
    let pct = pct_or_dash;
    let mut groups: Vec<(&str, Vec<Tile>)> = vec![
        (
            "DELIVERY",
            vec![
                tile("Impressions", count(m.impressions)),
                tile("Reach", m.reach.map_or_else(|| "—".to_string(), count)),
                tile("Frequency", m.frequency().map_or_else(|| "—".to_string(), |f| insights::number_text(f, 2))),
                tile("CPM", money(m.cpm())),
                tile("Clicks (all)", count(m.clicks)),
                tile("CTR (all)", pct(m.ctr())),
            ],
        ),
        (
            "LINK CLICKS",
            vec![
                tile("Link clicks", count(m.link_clicks)),
                tile("CTR (link)", pct(m.link_ctr())),
                tile("CPC (link)", money(m.cost_of(m.link_clicks))),
            ],
        ),
    ];
    let mut conv = Vec::new();
    let lpv = m.action("landing_page_view");
    if lpv > 0.0 {
        conv.push(tile("Landing page views", count(lpv)));
        conv.push(tile("Cost per landing page view", money(m.cost_of(lpv))));
    }
    if m.leads() > 0.0 {
        conv.push(tile("Leads", count(m.leads())));
        conv.push(tile("Cost per lead", money(m.cost_of(m.leads()))));
    }
    let checkouts = m.action("initiate_checkout");
    if checkouts > 0.0 {
        conv.push(tile("Checkouts initiated", count(checkouts)));
    }
    if m.purchases() > 0.0 || m.revenue() > 0.0 {
        conv.push(tile("Purchases", count(m.purchases())));
        conv.push(tile("Cost per purchase", money(m.cost_of(m.purchases()))));
        conv.push(tile("Purchase value", money(Some(m.revenue()))));
        conv.push(tile("ROAS", m.roas().map_or_else(|| "—".to_string(), |r| insights::number_text(r, 2))));
    }
    let messages = m.action("onsite_conversion.messaging_conversation_started_7d");
    if messages > 0.0 {
        conv.push(tile("Conversations started", count(messages)));
    }
    if !conv.is_empty() {
        groups.push(("CONVERSIONS", conv));
    }
    let plays = m.action("video_view");
    if plays > 0.0 {
        groups.push((
            "VIDEO",
            vec![tile("3-second video plays", count(plays)), tile("Hook rate", pct(m.hook_rate())), tile("ThruPlays", count(m.thruplays))],
        ));
    }
    let known = |r: &str| !r.is_empty() && r != "UNKNOWN";
    if kind == Some(Kind::Ad) {
        let group = if [&m.quality, &m.engagement_rank, &m.conversion_rank].iter().any(|r| known(r)) {
            vec![
                ranking("Quality", &m.quality),
                ranking("Engagement rate", &m.engagement_rank),
                ranking("Conversion rate", &m.conversion_rank),
            ]
        } else {
            vec![Tile { label: "Rankings", value: "—".into(), note: "Meta ranks ads from 500 impressions on".into(), color: None }]
        };
        groups.push(("AD RANKINGS", group));
    }
    for (title, group) in groups {
        tile_group(ui, title, &group);
    }
}

/// A title and its tiles, three to a row.
fn tile_group(ui: &mut Ui, title: &str, tiles: &[Tile]) {
    let gap = 8.0;
    let w = ((ui.available_width() - 2.0 * gap) / 3.0).max(70.0);
    ui.add_space(4.0);
    ui.label(RichText::new(title).color(gray()).small());
    egui::Grid::new(("tiles", title)).num_columns(3).min_col_width(w).max_col_width(w).spacing([gap, 8.0]).show(ui, |ui| {
        for (i, t) in tiles.iter().enumerate() {
            ui.vertical(|ui| {
                ui.add(egui::Label::new(RichText::new(t.label).small().color(gray())).truncate());
                let mut v = RichText::new(&t.value).size(15.0).strong();
                if let Some(c) = t.color {
                    v = v.color(c);
                }
                ui.add(egui::Label::new(v).truncate());
                if !t.note.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&t.note).small().color(gray())).truncate()).on_hover_text(&t.note);
                }
            });
            if i % 3 == 2 {
                ui.end_row();
            }
        }
    });
}

/// How a chart names a step: "Sat 14 Nov", "Week of 3 Nov", "Nov 2026".
fn step_text(step: Step, day: &str, long: bool) -> String {
    let Ok(d) = NaiveDate::parse_from_str(day, "%Y-%m-%d") else { return day.to_string() };
    match (step, long) {
        (Step::Day, true) => d.format("%a %-d %b %Y").to_string(),
        (Step::Day, false) => d.format("%-d %b").to_string(),
        (Step::Week, true) => format!("Week of {}", d.format("%-d %b %Y")),
        (Step::Week, false) => d.format("%-d %b").to_string(),
        (Step::Month, true) => d.format("%B %Y").to_string(),
        (Step::Month, false) => d.format("%b %Y").to_string(),
    }
}

/// The chosen number step by step, one bar each; pointing at a bar gives its day and
/// value. `dim`: newer numbers are being read (the bars stay, faded, until they come).
pub(super) fn day_chart(ui: &mut Ui, daily: &Daily, metric: ChartMetric, currency: &str, dim: bool) {
    let values: Vec<Option<f64>> = daily.days.iter().map(|(_, m)| metric.value(m)).collect();
    let max = values.iter().flatten().copied().fold(0.0_f64, f64::max);
    let small = egui::TextStyle::Small.resolve(ui.style());
    let ink = gray();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width().max(120.0), 150.0), Sense::hover());
    // Room above the bars for the top value, below for the days.
    let plot = egui::Rect::from_min_max(pos2(rect.left(), rect.top() + 16.0), pos2(rect.right(), rect.bottom() - 18.0));
    let p = ui.painter_at(rect);
    let line = Stroke::new(1.0, ink.gamma_multiply(0.35));
    p.hline(plot.x_range(), plot.bottom(), line);
    if max <= 0.0 || values.is_empty() {
        p.text(plot.center(), egui::Align2::CENTER_CENTER, format!("No {} in this period", metric.label().to_lowercase()), small, ink);
        return;
    }
    p.hline(plot.x_range(), plot.top(), Stroke::new(1.0, ink.gamma_multiply(0.15)));
    p.text(pos2(plot.left(), plot.top() - 2.0), egui::Align2::LEFT_BOTTOM, metric.text(max, currency), small.clone(), ink);
    let n = values.len();
    let slot = plot.width() / n as f32;
    let bar_w = (slot - 2.0).clamp(1.0, 24.0);
    let hovered = resp.hover_pos().filter(|h| plot.x_range().contains(h.x)).map(|h| (((h.x - plot.left()) / slot) as usize).min(n - 1));
    let base = if dim { blue().gamma_multiply(0.45) } else { blue() };
    for (i, v) in values.iter().enumerate() {
        let x = plot.left() + i as f32 * slot + (slot - bar_w) / 2.0;
        if hovered == Some(i) {
            // A ghost wash behind the step pointed at, so even an empty day responds.
            p.rect_filled(egui::Rect::from_min_max(pos2(plot.left() + i as f32 * slot, plot.top()), pos2(plot.left() + (i + 1) as f32 * slot, plot.bottom())), 2.0, ink.gamma_multiply(0.12));
        }
        let Some(v) = v else { continue };
        if *v <= 0.0 {
            continue;
        }
        let h = ((*v / max) as f32 * plot.height()).max(2.0);
        let r = (bar_w / 2.0).min(4.0) as u8;
        let color = if hovered == Some(i) { base.gamma_multiply(0.8) } else { base };
        let bar = egui::Rect::from_min_max(pos2(x, plot.bottom() - h), pos2(x + bar_w, plot.bottom()));
        p.rect_filled(bar, CornerRadius { nw: r, ne: r, sw: 0, se: 0 }, color);
    }
    // The first and the last step under the bars, and one in the middle when there is room.
    let mut marks = vec![0, n - 1];
    if n > 6 && plot.width() > 260.0 {
        marks.insert(1, n / 2);
    }
    marks.dedup();
    for (k, i) in marks.iter().enumerate() {
        let x = plot.left() + (*i as f32 + 0.5) * slot;
        let align = if k == 0 { egui::Align2::LEFT_TOP } else if *i == n - 1 { egui::Align2::RIGHT_TOP } else { egui::Align2::CENTER_TOP };
        let x = if k == 0 { plot.left() } else if *i == n - 1 { plot.right() } else { x };
        p.text(pos2(x, plot.bottom() + 3.0), align, step_text(daily.step, &daily.days[*i].0, false), small.clone(), ink);
    }
    if let Some(i) = hovered {
        let (day, m) = &daily.days[i];
        let value = values[i].map_or_else(|| "—".to_string(), |v| metric.text(v, currency));
        let spent = (metric != ChartMetric::Spend).then(|| format!("{} spent", insights::money_text(m.spend, currency)));
        resp.on_hover_ui_at_pointer(|ui| {
            ui.label(RichText::new(value).strong());
            ui.label(RichText::new(format!("{} · {}", metric.label(), step_text(daily.step, day, true))).color(gray()));
            if let Some(s) = spent {
                ui.label(RichText::new(s).small().color(gray()));
            }
        });
    }
}

/// The chart's numbers as a table, newest first (what the bars show, readable without
/// pointing at them).
pub(super) fn day_table(ui: &mut Ui, daily: &Daily, currency: &str, lib: &Library) {
    egui::Grid::new("day_table").num_columns(6).striped(true).spacing([10.0, 3.0]).show(ui, |ui| {
        for h in ["", "Spent", "Results", "Cost/result", "Impressions", "Link clicks"] {
            ui.label(RichText::new(h).small().color(gray()));
        }
        ui.end_row();
        for (day, m) in daily.days.iter().rev() {
            ui.label(step_text(daily.step, day, false));
            ui.label(insights::money_text(m.spend, currency));
            ui.label(insights::results_parts(m, lib).map_or_else(|| "—".to_string(), |r| r.0));
            ui.label(m.cpr().map_or_else(|| "—".to_string(), |c| insights::money_text(c, currency)));
            ui.label(insights::count_text(m.impressions));
            ui.label(insights::count_text(m.link_clicks));
            ui.end_row();
        }
    });
}

/// The menu of what the chart shows.
pub(super) fn chart_metric_menu(ui: &mut Ui, skin: Option<&Skin>, metric: &mut ChartMetric) {
    theme::menu_button(ui, skin, metric.label(), BtnKind::Quiet, false, |ui| {
        for c in ChartMetric::ALL {
            if ui.selectable_label(*metric == c, c.label()).clicked() {
                *metric = c;
                ui.close();
            }
        }
    });
}
