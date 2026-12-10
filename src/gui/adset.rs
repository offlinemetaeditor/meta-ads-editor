//! The ad set's own parts of Properties: Targeting, Attribution and Frequency cap, shown
//! the way people read them instead of as Meta's JSON.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use eframe::egui::{self, Checkbox, DragValue, RadioButton, RichText, TextEdit, Ui};
use serde_json::{Value, json};

use super::{Act, amber, gray, json_editor, red};
use crate::conversion::{self as conv, Event};
use crate::edit;
use crate::library::{self, PixelStats, text};
use crate::model::{Entity, Workspace, humanize};
use crate::targeting::{self as tg, Chip, Found, FrequencyCap, Gender, SearchWhat, Spot};

/// The latest targeting search (one at a time).
#[derive(Default)]
pub(super) struct Search {
    /// The ad set and the kind of search the results belong to.
    pub adset: String,
    pub what: Option<SearchWhat>,
    pub query: String,
    pub place_input: String,
    pub detail_input: String,
    pub busy: bool,
    pub results: Vec<Found>,
    pub error: Option<String>,
    /// The request whose answer is shown when it comes; other answers are only kept.
    pub request: u64,
    /// Requests made so far (each gets the next number).
    pub issued: u64,
    /// The ad account the results came from (answers are remembered per account).
    pub account: String,
    /// Typed and not searched yet: the ad set, which box, when the text last changed.
    pub typed: Option<(String, SearchWhat, Instant)>,
    /// Answers already seen this session, also those the typing went past: typing back
    /// to a word searched before shows its results without asking Meta.
    pub cache: crate::targeting::SearchCache,
    /// Searches on their way, with their request: the same one is not sent twice.
    pub in_flight: HashMap<crate::targeting::SearchKey, u64>,
}

/// Typing searches by itself after this pause, as Ads Manager suggests while you type.
const TYPE_PAUSE: Duration = Duration::from_millis(350);
/// Fewer letters than this search only on Enter or 🔍 Search.
const MIN_CHARS: usize = 2;

/// `pixel_loading`: pixels whose recent activity is being read.
#[expect(clippy::too_many_arguments, reason = "the parts of Properties an ad set's sections use")]
pub(super) fn sections(
    ui: &mut Ui,
    ws: &Workspace,
    e: &Entity,
    search: &mut Search,
    pixel_loading: &HashSet<String>,
    buffers: &mut HashMap<String, String>,
    errors: &mut HashMap<String, String>,
    acts: &mut Vec<Act>,
) {
    conversion(ui, ws, e, pixel_loading, buffers, errors, acts);
    targeting(ui, ws, e, search, buffers, errors, acts);
    attribution(ui, e, acts);
    frequency(ui, e, acts);
}

/// One part of Properties, open by default, with ↺ when it differs from Meta.
fn section(ui: &mut Ui, e: &Entity, key: &'static str, title: &str, acts: &mut Vec<Act>, add: impl FnOnce(&mut Ui, &mut Vec<Act>)) {
    let changed = !e.is_new() && e.field_changed(key);
    let t = RichText::new(title).strong();
    ui.separator();
    egui::CollapsingHeader::new(if changed { t.color(amber()) } else { t }).id_salt((&e.id, key, "section")).default_open(true).show(ui, |ui| {
        if changed && ui.small_button("↺ Revert to the value on Meta").clicked() {
            acts.push(Act::RevertField(e.id.clone(), key));
        }
        add(ui, acts);
    });
}

fn note(ui: &mut Ui, s: impl Into<String>) {
    ui.add(egui::Label::new(RichText::new(s.into()).small().color(gray())).wrap());
}

fn set_targeting(acts: &mut Vec<Act>, e: &Entity, v: Value) {
    acts.push(Act::SetField(e.id.clone(), "targeting", Some(v)));
}

// ---------------------------------------------------------------------------
// Conversion: the pixel and event the ad set optimizes for
// ---------------------------------------------------------------------------

fn conversion(
    ui: &mut Ui,
    ws: &Workspace,
    e: &Entity,
    pixel_loading: &HashSet<String>,
    buffers: &mut HashMap<String, String>,
    errors: &mut HashMap<String, String>,
    acts: &mut Vec<Act>,
) {
    let Some(spec) = e.kind.field("promoted_object") else { return };
    let editable = edit::can_edit(e, spec);
    let po = e.get("promoted_object").cloned();
    let goal = e.str("optimization_goal").to_string();
    section(ui, e, "promoted_object", "Conversion", acts, |ui, acts| {
        let json_id = ui.make_persistent_id((&e.id, "conversion_as_json"));
        let mut as_json: bool = ui.data(|d| d.get_temp(json_id)).unwrap_or(false);
        if as_json {
            if editable {
                json_editor(ui, ws, e, spec, buffers, errors, acts);
            } else {
                let v = po.as_ref().map(|v| serde_json::to_string_pretty(v).unwrap_or_default()).unwrap_or_default();
                ui.label(RichText::new(v).monospace().color(gray()));
            }
            if ui.small_button("Back to the form").clicked() {
                as_json = false;
            }
        } else {
            if conv::uses_pixel(&goal, po.as_ref()) {
                conversion_form(ui, ws, e, po.as_ref(), editable, pixel_loading, acts);
            } else {
                note(ui, other_promoted(po.as_ref()));
            }
            if ui.small_button("{ } Edit as JSON").on_hover_text("The pixel and event in Meta's own words (promoted_object)").clicked() {
                buffers.remove(&format!("{}|promoted_object", e.id));
                as_json = true;
            }
        }
        ui.data_mut(|d| d.insert_temp(json_id, as_json));
    });
}

/// Goals without a pixel: what Meta promotes (a page, an app…), in words.
fn other_promoted(po: Option<&Value>) -> String {
    let Some(o) = po.and_then(Value::as_object).filter(|o| !o.is_empty()) else {
        return "Nothing to choose for this performance goal.".into();
    };
    o.iter()
        .filter(|(k, _)| k.as_str() != "smart_pse_enabled")
        .map(|(k, v)| format!("{}: {}", humanize(k), v.as_str().map_or_else(|| v.to_string(), str::to_string)))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn set_promoted(acts: &mut Vec<Act>, e: &Entity, v: Value) {
    acts.push(Act::SetField(e.id.clone(), "promoted_object", Some(v)));
}

fn conversion_form(
    ui: &mut Ui,
    ws: &Workspace,
    e: &Entity,
    po: Option<&Value>,
    editable: bool,
    pixel_loading: &HashSet<String>,
    acts: &mut Vec<Act>,
) {
    let lib = &ws.library;
    let objective = ws.campaign_of(e).and_then(|c| ws.get(c)).map(|c| c.str("objective").to_string()).unwrap_or_default();
    let pixel = conv::pixel(po);
    let ev = conv::event(po);
    let stats = pixel.as_deref().and_then(|p| lib.stats.get(p));
    let current = conv::event_text(po, lib);
    egui::Grid::new((&e.id, "conversion")).num_columns(2).min_col_width(NAME_W).spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label("Pixel");
        let shown = pixel.as_deref().map(|p| format!("{} · {p}", lib.pixel_name(p))).unwrap_or_else(|| "— choose —".into());
        if editable {
            egui::ComboBox::from_id_salt((&e.id, "pixel")).selected_text(shown).width(ui.available_width().min(260.0)).show_ui(ui, |ui| {
                for p in &lib.pixels {
                    let (id, name) = (text(p, "id"), text(p, "name"));
                    let on = pixel.as_deref() == Some(id.as_str());
                    if ui.selectable_label(on, format!("{name} · {id}")).clicked() && !on {
                        set_promoted(acts, e, conv::set_pixel(po, &id));
                    }
                }
                if lib.pixels.is_empty() {
                    note(ui, "No pixels downloaded: open Events Manager and refresh.");
                }
            });
        } else {
            ui.label(shown);
        }
        ui.end_row();

        ui.label("Event");
        if editable {
            let shown = if current.is_empty() { "— choose —".to_string() } else { current.clone() };
            egui::ComboBox::from_id_salt((&e.id, "event")).selected_text(shown).width(ui.available_width().min(260.0)).height(440.0).show_ui(ui, |ui| {
                event_menu(ui, lib, &objective, pixel.as_deref(), stats, po, &ev, e, acts);
            });
        } else {
            ui.label(if current.is_empty() { "—".to_string() } else { current.clone() });
        }
        ui.end_row();

        if let Event::Custom(name) = &ev {
            ui.label("Event name");
            if editable {
                let mut s = name.clone();
                let r = ui.add(TextEdit::singleline(&mut s).hint_text("as your site sends it").desired_width(ui.available_width().min(260.0)));
                if r.on_hover_text("Exactly as the site or server sends it: the name is case-sensitive").changed() {
                    set_promoted(acts, e, conv::set_custom(po, &s));
                }
            } else {
                ui.label(name);
            }
            ui.end_row();
        }
    });

    // A custom conversion: when Meta last saw it.
    if let Event::CustomConversion(id) = &ev
        && let Some(c) = lib.conversions.iter().find(|c| text(c, "id") == *id)
    {
        let last = text(c, "last_fired_time");
        if last.is_empty() {
            ui.label(RichText::new("Meta has no record of this conversion firing.").small().color(amber()));
        } else {
            note(ui, format!("Last received {}.", library::ago_text(&last)));
        }
    }
    // Is the event coming in?
    match (conv::recent_count(stats, &ev), stats) {
        (Some(0), _) => {
            let what = if current.is_empty() { "this event".to_string() } else { current.clone() };
            ui.add(
                egui::Label::new(
                    RichText::new(format!("The pixel received no {what} in its last 7 days: check that your site sends it.")).small().color(amber()),
                )
                .wrap(),
            );
        }
        (Some(n), Some(s)) => note(ui, format!("Received {n} times in the last 7 days (read {}).", library::ago_text(&s.fetched_at))),
        _ => {
            if let Some(p) = pixel.as_ref().filter(|_| !matches!(ev, Event::None | Event::CustomConversion(_))) {
                if pixel_loading.contains(p) {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        note(ui, "Reading the pixel's last 7 days…");
                    });
                } else if ui.small_button("How often does the pixel receive it?").on_hover_text("Reads the pixel's last 7 days from Meta").clicked() {
                    acts.push(Act::PixelStats(p.clone()));
                }
            }
        }
    }
    if !editable {
        note(ui, "Meta does not let a published ad set change its pixel or event. Duplicate the ad set and pick another event in the copy.");
    }
}

/// The events to pick from: the standard ones the campaign's objective takes, the
/// custom events the pixel received, another custom event by name, and the custom
/// conversions. With the pixel's activity, each shows how often it came in.
#[expect(clippy::too_many_arguments, reason = "what the list needs to show and change")]
fn event_menu(
    ui: &mut Ui,
    lib: &library::Library,
    objective: &str,
    pixel: Option<&str>,
    stats: Option<&PixelStats>,
    po: Option<&Value>,
    ev: &Event,
    e: &Entity,
    acts: &mut Vec<Act>,
) {
    let head = |ui: &mut Ui, s: &str| {
        ui.add_space(2.0);
        ui.label(RichText::new(s).small().color(gray()));
    };
    let row = |ui: &mut Ui, selected: bool, label: &str, n: Option<u64>| -> bool {
        ui.horizontal(|ui| {
            let r = ui.selectable_label(selected, label);
            if let Some(n) = n {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(n.to_string()).small().color(gray())).on_hover_text("Received in the last 7 days");
                });
            }
            r.clicked()
        })
        .inner
    };
    // Counts only when the pixel received something: a column of zeros says nothing.
    let active = stats.filter(|s| !s.daily.is_empty());
    let count = |name: &str| active.map(|s| s.total(name));

    head(ui, if objective == "OUTCOME_LEADS" { "Standard events (lead campaigns)" } else { "Standard events" });
    for t in conv::events_for(objective) {
        let on = *ev == Event::Standard(t.to_string());
        if row(ui, on, &conv::label(t), conv::pixel_event(t).and_then(count)) && !on {
            set_promoted(acts, e, conv::set_standard(po, t));
        }
    }

    let mut seen: Vec<(String, Option<u64>)> = active.map(conv::custom_events_seen).unwrap_or_default().into_iter().map(|(n, c)| (n, Some(c))).collect();
    if let Event::Custom(name) = ev
        && !name.is_empty()
        && !seen.iter().any(|(n, _)| n == name)
    {
        seen.insert(0, (name.clone(), count(name)));
    }
    head(ui, "Custom events");
    for (name, n) in &seen {
        let on = *ev == Event::Custom(name.clone());
        if row(ui, on, name, *n) && !on {
            set_promoted(acts, e, conv::set_custom(po, name));
        }
    }
    let typed = match ev {
        Event::Custom(n) => n.clone(),
        _ => String::new(),
    };
    if row(ui, false, "Another custom event (type its name)…", None) {
        set_promoted(acts, e, conv::set_custom(po, &typed));
    }

    let pixel_of = |c: &crate::model::Obj| c.get("pixel").and_then(|p| p.get("id")).and_then(Value::as_str).map(str::to_string);
    let usable = |c: &crate::model::Obj| !["is_archived", "is_unavailable"].iter().any(|k| c.get(*k).and_then(Value::as_bool) == Some(true));
    let ccs: Vec<&crate::model::Obj> = lib
        .conversions
        .iter()
        .filter(|c| usable(c))
        .filter(|c| pixel.is_none() || pixel_of(c).as_deref() == pixel)
        .filter(|c| conv::fits(objective, &text(c, "custom_event_type")))
        .collect();
    if !ccs.is_empty() {
        head(ui, "Custom conversions");
        for c in ccs {
            let id = text(c, "id");
            let on = *ev == Event::CustomConversion(id.clone());
            if row(ui, on, &text(c, "name"), None) && !on {
                let rule = c.get("rule").and_then(Value::as_str);
                set_promoted(acts, e, conv::set_custom_conversion(po, &id, pixel_of(c).as_deref(), &text(c, "custom_event_type"), rule));
            }
        }
    }
    match stats {
        None => head(ui, "Counts show after reading the pixel's last 7 days (under the field)."),
        Some(_) if active.is_none() => head(ui, "This pixel received nothing in its last 7 days."),
        Some(_) => {}
    }
}

// ---------------------------------------------------------------------------
// Targeting
// ---------------------------------------------------------------------------

fn targeting(
    ui: &mut Ui,
    ws: &Workspace,
    e: &Entity,
    search: &mut Search,
    buffers: &mut HashMap<String, String>,
    errors: &mut HashMap<String, String>,
    acts: &mut Vec<Act>,
) {
    let Some(spec) = e.kind.field("targeting") else { return };
    let editable = edit::can_edit(e, spec);
    let t = e.get("targeting").cloned().unwrap_or_else(|| json!({}));
    section(ui, e, "targeting", "Targeting", acts, |ui, acts| {
        let json_id = ui.make_persistent_id((&e.id, "targeting_as_json"));
        let mut as_json: bool = ui.data(|d| d.get_temp(json_id)).unwrap_or(false);
        if as_json {
            if editable {
                json_editor(ui, ws, e, spec, buffers, errors, acts);
            } else {
                ui.label(RichText::new(serde_json::to_string_pretty(&t).unwrap_or_default()).monospace().color(gray()));
            }
            if ui.small_button("Back to the form").clicked() {
                as_json = false;
            }
        } else {
            form(ui, ws, e, &t, editable, search, acts);
            if ui.small_button("{ } Edit as JSON").on_hover_text("Everything in Meta's own words, including what the form does not show").clicked() {
                // Start from what the form left, not from an older text.
                buffers.remove(&format!("{}|targeting", e.id));
                as_json = true;
            }
        }
        ui.data_mut(|d| d.insert_temp(json_id, as_json));
    });
}

/// Width of the names on the left of the short settings, so all their controls line up.
const NAME_W: f32 = 130.0;

/// Name of a tall part, on its own line above it.
fn part(ui: &mut Ui, name: &str) {
    ui.add_space(4.0);
    ui.label(name);
}

fn form(ui: &mut Ui, ws: &Workspace, e: &Entity, t: &Value, editable: bool, search: &mut Search, acts: &mut Vec<Act>) {
    egui::Grid::new((&e.id, "targeting_top")).num_columns(2).min_col_width(NAME_W).spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label("Advantage+ audience");
        let mut on = tg::advantage_audience(t).unwrap_or(false);
        let words = if on { "On: Meta may reach people beyond these suggestions" } else { "Off: only the people described here" };
        if ui.add_enabled(editable, Checkbox::new(&mut on, words)).changed() {
            set_targeting(acts, e, tg::set_advantage_audience(t, on));
        }
        ui.end_row();
    });

    part(ui, "Places");
    let places = tg::places(t, false);
    place_chips(ui, e, t, &places, editable, acts);
    if places.is_empty() {
        ui.label(RichText::new("Add at least one place: Meta needs it.").small().color(red()));
    } else if let Some(s) = tg::location_types_text(t) {
        note(ui, s);
    }
    let excluded = tg::places(t, true);
    if !excluded.is_empty() {
        note(ui, "Excluding");
        place_chips(ui, e, t, &excluded, editable, acts);
    }
    if editable {
        search_box(ui, e, t, search, SearchWhat::Places, "Country, region, city or postcode", acts);
    }

    ui.add_space(4.0);
    egui::Grid::new((&e.id, "targeting_people")).num_columns(2).min_col_width(NAME_W).spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label("Age");
        ui.horizontal(|ui| {
            let (mut a, mut b) = tg::ages(t);
            let r1 = ui.add_enabled(editable, age_value(&mut a));
            ui.label("to");
            let r2 = ui.add_enabled(editable, age_value(&mut b));
            if r1.changed() || r2.changed() {
                set_targeting(acts, e, tg::set_ages(t, a.min(b), a.max(b)));
            }
        });
        ui.end_row();
        if let Some((mut a, mut b)) = tg::age_suggestion(t) {
            ui.label("Suggested age");
            ui.horizontal(|ui| {
                let r1 = ui.add_enabled(editable, age_value(&mut a));
                ui.label("to");
                let r2 = ui.add_enabled(editable, age_value(&mut b));
                if r1.changed() || r2.changed() {
                    set_targeting(acts, e, tg::set_age_suggestion(t, Some((a.min(b), a.max(b)))));
                }
            });
            ui.end_row();
        }
        ui.label("Gender");
        ui.horizontal(|ui| {
            let g = tg::gender(t);
            for (opt, label) in [(Gender::All, "All"), (Gender::Men, "Men"), (Gender::Women, "Women")] {
                if ui.add_enabled(editable, RadioButton::new(g == opt, label)).clicked() && g != opt {
                    set_targeting(acts, e, tg::set_gender(t, opt));
                }
            }
        });
        ui.end_row();
        ui.label("Languages");
        match tg::language_count(t) {
            0 => ui.label("All"),
            n => ui.label(format!("{n} chosen")).on_hover_text("Change them with Edit as JSON"),
        };
        ui.end_row();
    });

    part(ui, "Custom audiences");
    let inc = tg::audiences(t, false);
    let exc = tg::audiences(t, true);
    if inc.is_empty() && exc.is_empty() {
        note(ui, "None");
    }
    for (title, list) in [("Including", &inc), ("Excluding", &exc)] {
        if list.is_empty() {
            continue;
        }
        note(ui, title);
        if let Some(spot) = chips(ui, list, editable, false) {
            set_targeting(acts, e, tg::remove(t, &spot));
        }
    }
    if editable {
        audience_menu(ui, ws, e, t, acts);
    }

    part(ui, "Detailed targeting");
    let groups = tg::detailed(t);
    if groups.is_empty() {
        note(ui, "None: everyone in these places and ages");
    }
    let mut first = true;
    for g in &groups {
        let head = match g.index {
            None => "Excluding people who match",
            Some(_) if first => "People who match any of",
            Some(_) => "and also any of",
        };
        if g.index.is_some() {
            first = false;
        }
        note(ui, head);
        for (category, list) in &g.categories {
            ui.label(RichText::new(category).small());
            if let Some(spot) = chips(ui, list, editable, false) {
                set_targeting(acts, e, tg::remove(t, &spot));
            }
        }
    }
    if editable {
        search_box(ui, e, t, search, SearchWhat::Detailed, "Interests, behaviors, job titles…", acts);
    }

    part(ui, "Placements");
    placements(ui, e, t, editable, acts);

    ui.add_space(4.0);
    egui::Grid::new((&e.id, "targeting_devices")).num_columns(2).min_col_width(NAME_W).spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label("Devices");
        ui.horizontal(|ui| {
            let (m, d) = tg::devices(t);
            let (mut m2, mut d2) = (m, d);
            // One of them stays on.
            let r1 = ui.add_enabled(editable && !(m && !d), Checkbox::new(&mut m2, "Mobile"));
            let r2 = ui.add_enabled(editable && !(d && !m), Checkbox::new(&mut d2, "Desktop"));
            if r1.changed() || r2.changed() {
                set_targeting(acts, e, tg::set_devices(t, m2, d2));
            }
        });
        ui.end_row();
    });

    let others = tg::other_settings(t);
    if !others.is_empty() {
        ui.add_space(4.0);
        note(ui, format!("Also set: {}. Kept as they are; Edit as JSON changes them.", others.join(", ")));
    }
}

fn age_value(v: &mut u8) -> DragValue<'_> {
    DragValue::new(v)
        .range(13..=65)
        .speed(0.2)
        .custom_formatter(|n, _| if n >= 65.0 { "65+".to_string() } else { format!("{n}") })
        .custom_parser(|s| s.trim().trim_end_matches('+').parse().ok())
}

fn placements(ui: &mut Ui, e: &Entity, t: &Value, editable: bool, acts: &mut Vec<Act>) {
    let auto = tg::automatic_placements(t);
    ui.horizontal(|ui| {
        if ui.add_enabled(editable, RadioButton::new(auto, "Advantage+ placements")).clicked() && !auto {
            set_targeting(acts, e, tg::set_automatic_placements(t, true));
        }
        if ui.add_enabled(editable, RadioButton::new(!auto, "Manual")).clicked() && auto {
            set_targeting(acts, e, tg::set_automatic_placements(t, false));
        }
    });
    if auto {
        note(ui, "Meta puts the ads where they are likely to do best.");
        return;
    }
    let on: Vec<&tg::Platform> = tg::PLATFORMS.iter().filter(|p| tg::platform_on(t, p.key)).collect();
    for p in tg::PLATFORMS {
        let is_on = tg::platform_on(t, p.key);
        let positions_on = p.positions.iter().filter(|(k, _)| tg::position_on(t, p.key, k)).count();
        // The last platform, and its last placement, stay on.
        let last = is_on && on.len() == 1;
        let mut c = is_on;
        if ui.add_enabled(editable && !last, Checkbox::new(&mut c, RichText::new(p.label).strong())).changed() {
            set_targeting(acts, e, tg::set_platform(t, p.key, c));
        }
        if is_on {
            ui.indent((p.key, "positions"), |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (pos, label) in p.positions {
                        let mut pc = tg::position_on(t, p.key, pos);
                        let lone = last && pc && positions_on == 1;
                        if ui.add_enabled(editable && !lone, Checkbox::new(&mut pc, *label)).changed() {
                            set_targeting(acts, e, tg::set_position(t, p.key, pos, pc));
                        }
                    }
                });
            });
        }
    }
}

/// Chips in a wrapping row; returns the one whose × was clicked.
fn chips(ui: &mut Ui, list: &[Chip], editable: bool, show_detail: bool) -> Option<Spot> {
    let mut removed = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        for c in list {
            if chip(ui, c, editable, show_detail, None) {
                removed = Some(c.spot.clone());
            }
        }
    });
    removed
}

/// Places: like `chips`, and a click on a city or pin opens its radius.
fn place_chips(ui: &mut Ui, e: &Entity, t: &Value, list: &[Chip], editable: bool, acts: &mut Vec<Act>) {
    let mut removed = None;
    let mut changed = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
        for c in list {
            let mut menu = |ui: &mut Ui| radius_menu(ui, t, &c.spot, &mut changed);
            let menu: Option<&mut dyn FnMut(&mut Ui)> = if editable && tg::takes_radius(&c.spot) { Some(&mut menu) } else { None };
            if chip(ui, c, editable, true, menu) {
                removed = Some(c.spot.clone());
            }
        }
    });
    if let Some(spot) = removed {
        set_targeting(acts, e, tg::remove(t, &spot));
    } else if let Some(v) = changed {
        set_targeting(acts, e, v);
    }
}

/// Radius of a city or pin, in km or miles, within Meta's range.
fn radius_menu(ui: &mut Ui, t: &Value, spot: &Spot, changed: &mut Option<Value>) {
    let (r, unit) = tg::radius(t, spot).unwrap_or((0.0, "kilometer".to_string()));
    let (lo, hi) = tg::radius_range(spot, &unit);
    ui.label("Radius around it");
    ui.horizontal(|ui| {
        let mut v = r.clamp(lo, hi);
        let mut u = unit.clone();
        let mut edited = ui.add(DragValue::new(&mut v).range(lo..=hi).speed(0.3).max_decimals(0)).changed();
        for (key, short, factor) in [("kilometer", "km", 1.609_344), ("mile", "mi", 1.0 / 1.609_344)] {
            if ui.radio(u == key, short).clicked() && u != key {
                u = key.to_string();
                let (lo2, hi2) = tg::radius_range(spot, key);
                v = (v * factor).round().clamp(lo2, hi2);
                edited = true;
            }
        }
        if edited {
            *changed = Some(tg::set_radius(t, spot, v, &u));
        }
    });
    let (lo, hi) = tg::radius_range(spot, &unit);
    note(ui, format!("Meta allows {lo}–{hi} {}.", if unit == "kilometer" { "km" } else { "mi" }));
}

/// One rounded chip: label, gray detail, ×. Its size is known before it is placed
/// (an egui Frame is placed first and measured after, so in a wrapping row it ran
/// past the panel's edge and the panel grew). Too long for the row: cut with "…".
/// `menu`: a click on the chip opens it (a city's radius).
fn chip(ui: &mut Ui, c: &Chip, editable: bool, show_detail: bool, menu: Option<&mut dyn FnMut(&mut Ui)>) -> bool {
    use egui::text::{LayoutJob, TextWrapping};
    const PAD: f32 = 8.0;
    const GAP: f32 = 5.0;
    const X: f32 = 16.0;
    let text_color = ui.visuals().text_color();
    let body = egui::TextStyle::Body.resolve(ui.style());
    let small = egui::TextStyle::Small.resolve(ui.style());
    let detail_text = if show_detail { c.detail.as_str() } else { "" };
    let tail = if editable { GAP + X } else { PAD };
    // In a wrapping row, available_width() is the whole row: the most a chip may take.
    let max_w = ui.available_width().max(60.0);
    let mut detail = (!detail_text.is_empty()).then(|| ui.painter().layout_no_wrap(detail_text.to_string(), small.clone(), gray()));
    let detail_w = |d: &Option<std::sync::Arc<egui::Galley>>| d.as_ref().map_or(0.0, |g| GAP + g.size().x);
    let label_room = max_w - PAD - tail - detail_w(&detail);
    if label_room < 40.0 {
        detail = None;
    }
    let full_w = ui.painter().layout_no_wrap(c.label.clone(), body.clone(), text_color).size().x;
    let mut job = LayoutJob::simple_singleline(c.label.clone(), body, text_color);
    job.wrap = TextWrapping::truncate_at_width((max_w - PAD - tail - detail_w(&detail)).max(40.0));
    let label = ui.painter().layout_job(job);
    let h = label.size().y + 4.0;
    let w = PAD + label.size().x + detail_w(&detail) + tail;
    let sense = if menu.is_some() { egui::Sense::click() } else { egui::Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, h), sense);
    let v = ui.visuals();
    let fill = if menu.is_some() && resp.hovered() { v.widgets.hovered.weak_bg_fill } else { v.widgets.inactive.weak_bg_fill };
    let p = ui.painter();
    p.rect(rect, h / 2.0, fill, v.widgets.noninteractive.bg_stroke, egui::StrokeKind::Inside);
    let mut x = rect.left() + PAD;
    let y = |g: &egui::Galley| rect.center().y - g.size().y / 2.0;
    let label_w = label.size().x;
    p.galley(egui::pos2(x, y(&label)), label, text_color);
    x += label_w;
    let detail_shown = detail.is_some();
    if let Some(d) = detail {
        x += GAP;
        p.galley(egui::pos2(x, y(&d)), d, gray());
    }
    // On hover: what the chip could not show.
    let mut tip = Vec::new();
    if full_w > label_w + 0.5 {
        tip.push(c.label.clone());
    }
    if !detail_shown && !c.detail.is_empty() {
        tip.push(c.detail.clone());
    }
    if menu.is_some() {
        tip.push("Click to change the radius".to_string());
    }
    let resp = if tip.is_empty() { resp } else { resp.on_hover_text(tip.join("\n")) };
    if let Some(m) = menu {
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Radius of {}", c.label)));
        crate::theme::hand(&resp);
        egui::Popup::menu(&resp).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| m(ui));
    }
    if !editable {
        return false;
    }
    let x_rect = egui::Rect::from_center_size(egui::pos2(rect.right() - X / 2.0 - 3.0, rect.center().y), egui::vec2(X, X));
    let xr = ui.interact(x_rect, ui.scope_id().with(("chip_x", &c.spot)), egui::Sense::click());
    xr.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Remove {}", c.label)));
    crate::theme::hand(&xr);
    let p = ui.painter();
    if xr.hovered() {
        p.circle_filled(x_rect.center(), X / 2.0 - 1.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let xg = p.layout_no_wrap("×".to_string(), egui::TextStyle::Body.resolve(ui.style()), text_color);
    p.galley(x_rect.center() - xg.size() / 2.0, xg, text_color);
    xr.on_hover_text("Remove").clicked()
}

/// "1.2B", "672M", "45K".
fn people(n: u64) -> String {
    match n {
        1_000_000_000.. => format!("{:.1}B", n as f64 / 1e9),
        1_000_000.. => format!("{}M", n / 1_000_000),
        1_000.. => format!("{}K", n / 1_000),
        _ => n.to_string(),
    }
}

fn found_text(f: &Found) -> String {
    let mut parts = vec![match f.what {
        SearchWhat::Places => f.category.replace('_', " "),
        SearchWhat::Detailed => tg::category_label(&f.category),
    }];
    // The path often repeats the category ("Interests › Online"): leave it out.
    let path: Vec<&str> = f.detail.split(" › ").filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(&parts[0])).collect();
    if !path.is_empty() {
        parts.push(path.join(" › "));
    }
    if let Some((a, b)) = f.size {
        parts.push(format!("{}–{} people", people(a), people(b)));
    }
    parts.join(" · ")
}

/// Search field, and the results of the last search when they are for this box.
fn search_box(ui: &mut Ui, e: &Entity, t: &Value, search: &mut Search, what: SearchWhat, hint: &str, acts: &mut Vec<Act>) {
    let input = match what {
        SearchWhat::Places => &mut search.place_input,
        SearchWhat::Detailed => &mut search.detail_input,
    };
    let mut go = false;
    let mut edited = false;
    ui.horizontal(|ui| {
        let w = (ui.available_width() - 90.0).max(120.0);
        let r = ui.add(TextEdit::singleline(input).hint_text(hint).desired_width(w));
        edited = r.changed();
        go = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        go |= ui.button("🔍 Search").on_hover_text("Search Meta now (it also searches by itself as you type)").clicked();
    });
    let q = input.trim().to_string();
    if edited {
        search.typed = Some((e.id.clone(), what, Instant::now()));
    }
    // Typing searches by itself once the typing pauses.
    if let Some((adset, w, at)) = &search.typed
        && *adset == e.id
        && *w == what
    {
        let waited = at.elapsed();
        if waited < TYPE_PAUSE {
            ui.ctx().request_repaint_after(TYPE_PAUSE - waited);
        } else {
            let mine = search.adset == e.id && search.what == Some(what);
            go |= q.chars().count() >= MIN_CHARS && !(mine && search.query == q);
            // Box emptied: its suggestions go too, as in an autocomplete.
            if q.is_empty() && mine && !search.busy {
                search.results.clear();
                search.what = None;
            }
            search.typed = None;
        }
    }
    if go && !q.is_empty() {
        search.typed = None;
        acts.push(Act::TargetingSearch { adset: e.id.clone(), what, query: q });
    }
    if search.adset != e.id || search.what != Some(what) {
        return;
    }
    // While a new search runs, the previous results stay (no flicker while typing).
    if search.busy {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new());
            note(ui, format!("Searching Meta for “{}”…", search.query));
        });
        if search.results.is_empty() {
            return;
        }
    } else if let Some(err) = &search.error {
        ui.add(egui::Label::new(RichText::new(err).small().color(red())).wrap());
    } else if search.results.is_empty() {
        note(ui, format!("Nothing found for “{}”", search.query));
    }
    let mut close = false;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        for f in &search.results {
            ui.horizontal(|ui| {
                match (f.can_add(), tg::has(t, f)) {
                    (false, _) => {
                        ui.label(RichText::new("JSON only").small().color(gray()))
                            .on_hover_text("This kind of item is not added from here: use Edit as JSON");
                    }
                    (true, Some(excluded)) => {
                        ui.label(RichText::new(if excluded { "✓ Excluded" } else { "✓ Added" }).small().color(gray()));
                    }
                    (true, None) => {
                        let add = |exclude| match what {
                            SearchWhat::Places => tg::add_place(t, f, exclude),
                            SearchWhat::Detailed => tg::add_detail(t, f, exclude),
                        };
                        if ui.small_button("Include").clicked() {
                            set_targeting(acts, e, add(false));
                        }
                        if ui.small_button("Exclude").clicked() {
                            set_targeting(acts, e, add(true));
                        }
                    }
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(&f.name);
                    note(ui, found_text(f));
                });
            });
        }
        if ui.small_button("Close results").clicked() {
            close = true;
        }
    });
    if close {
        search.results.clear();
        search.what = None;
    }
}

/// "➕ Add an audience": the account's audiences (from Audiences), with a filter.
fn audience_menu(ui: &mut Ui, ws: &Workspace, e: &Entity, t: &Value, acts: &mut Vec<Act>) {
    let config = egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    egui::containers::menu::MenuButton::new("➕ Add an audience").config(config).ui(ui, |ui| {
        let audiences = &ws.library.audiences;
        if audiences.is_empty() {
            note(ui, "No audiences downloaded yet: open Audiences in the toolbar and refresh.");
            return;
        }
        let filter_id = ui.make_persistent_id((&e.id, "audience_filter"));
        let mut filter: String = ui.data(|d| d.get_temp(filter_id)).unwrap_or_default();
        ui.add(TextEdit::singleline(&mut filter).hint_text("Filter by name").desired_width(260.0));
        ui.data_mut(|d| d.insert_temp(filter_id, filter.clone()));
        let f = filter.to_lowercase();
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for a in audiences.iter().filter(|a| f.is_empty() || text(a, "name").to_lowercase().contains(&f)) {
                let (id, name) = (text(a, "id"), text(a, "name"));
                ui.horizontal(|ui| {
                    if ui.small_button("Include").clicked() {
                        set_targeting(acts, e, tg::set_audience(t, &id, &name, Some(false)));
                        ui.close();
                    }
                    if ui.small_button("Exclude").clicked() {
                        set_targeting(acts, e, tg::set_audience(t, &id, &name, Some(true)));
                        ui.close();
                    }
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.label(&name);
                        note(ui, format!("{} · {}", library::audience_type(a), library::audience_size(a)));
                    });
                });
            }
        });
    });
}

// ---------------------------------------------------------------------------
// Attribution and frequency cap
// ---------------------------------------------------------------------------

fn attribution(ui: &mut Ui, e: &Entity, acts: &mut Vec<Act>) {
    let Some(spec) = e.kind.field("attribution_spec") else { return };
    let a = tg::attribution(e.get("attribution_spec"));
    let editable = edit::can_edit(e, spec);
    // Only goals that count conversions use an attribution window.
    let counts_conversions = matches!(
        e.str("optimization_goal"),
        "OFFSITE_CONVERSIONS" | "VALUE" | "LEAD_GENERATION" | "QUALITY_LEAD" | "CONVERSATIONS" | "APP_INSTALLS" | "LINK_CLICKS" | "LANDING_PAGE_VIEWS"
    );
    section(ui, e, "attribution_spec", "Attribution", acts, |ui, acts| {
        if e.get("attribution_spec").is_none() && !counts_conversions {
            note(ui, "Not used with this performance goal.");
            return;
        }
        if !editable {
            ui.label(tg::attribution_text(a));
            note(ui, "Meta does not let a published ad set change it. Duplicate the ad set to use another window.");
            return;
        }
        let mut next = a;
        egui::Grid::new((&e.id, "attribution")).num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
            for (label, value, options) in [
                ("After a click", &mut next.click, &[(1, "1 day"), (7, "7 days")][..]),
                ("After a view", &mut next.view, &[(0, "No"), (1, "1 day")][..]),
                ("After an engaged view", &mut next.engaged, &[(0, "No"), (1, "1 day")][..]),
            ] {
                ui.label(label);
                ui.horizontal(|ui| {
                    for (days, text) in options {
                        if ui.radio(*value == *days, *text).clicked() {
                            *value = *days;
                        }
                    }
                });
                ui.end_row();
            }
        });
        note(ui, "Engaged view counts conversions after someone watched the video ad.");
        if next != a {
            acts.push(Act::SetField(e.id.clone(), "attribution_spec", Some(tg::attribution_value(next))));
        }
    });
}

fn frequency(ui: &mut Ui, e: &Entity, acts: &mut Vec<Act>) {
    let Some(spec) = e.kind.field("frequency_control_specs") else { return };
    let cap = tg::frequency_cap(e.get("frequency_control_specs"));
    let applies = e.str("optimization_goal") == "REACH" || cap.is_some();
    let editable = edit::can_edit(e, spec);
    section(ui, e, "frequency_control_specs", "Frequency cap", acts, |ui, acts| {
        if !applies {
            note(ui, "Meta offers a frequency cap only for ad sets optimized for Reach.");
            return;
        }
        let mut on = cap.is_some();
        let mut c = cap.unwrap_or(FrequencyCap { max: 2, days: 7 });
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            changed |= ui.add_enabled(editable, Checkbox::new(&mut on, "At most")).changed();
            changed |= ui.add_enabled(editable && on, DragValue::new(&mut c.max).range(1..=90)).changed();
            ui.label("impressions per person every");
            changed |= ui.add_enabled(editable && on, DragValue::new(&mut c.days).range(1..=90)).changed();
            ui.label("days");
        });
        if changed {
            // Turning a published cap off has to be sent as an empty list.
            let v = if on {
                Some(tg::frequency_value(e.get("frequency_control_specs"), c))
            } else if e.is_new() {
                None
            } else {
                Some(json!([]))
            };
            acts.push(Act::SetField(e.id.clone(), "frequency_control_specs", v));
        }
    });
}
