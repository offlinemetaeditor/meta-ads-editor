//! Status and delivery: a colored dot before readable words ("● Paused"), and the
//! switch that changes a row's status.

use eframe::egui::{self, Color32, Pos2, Response, RichText, Sense, Stroke, StrokeKind, Ui, pos2, vec2};

use super::Act;
use crate::model::{Entity, humanize};
use crate::theme;

const DOT_R: f32 = 4.0;
/// Space between the dot and the words.
const GAP: f32 = 6.0;
/// The tree's dot is bigger: there it is the only sign of the status (no words next to it).
const TREE_DOT_R: f32 = 5.0;
/// Room a tree entry leaves before its name for the dot (see `tree_dot`).
pub(super) const TREE_DOT_SPACE: f32 = 2.0 * TREE_DOT_R + GAP;

/// Dot color of a status (`status`) or delivery (`effective_status`): green is running,
/// gray is off, blue waits on Meta, amber needs attention, red is rejected or deleted.
pub(super) fn color(value: &str) -> Color32 {
    let p = theme::palette();
    match value {
        "ACTIVE" => p.ok,
        "IN_PROCESS" | "PENDING_REVIEW" | "PREAPPROVED" => p.accent,
        "WITH_ISSUES" | "PENDING_BILLING_INFO" => p.warn,
        "DISAPPROVED" | "DELETED" => p.bad,
        _ => p.weak,
    }
}

/// Meta's words for a status: "CAMPAIGN_PAUSED" → "Campaign paused".
pub(super) fn label(value: &str) -> String {
    match value {
        "" => "—".into(),
        "IN_PROCESS" => "Processing".into(),
        "PENDING_REVIEW" => "In review".into(),
        "DISAPPROVED" => "Rejected".into(),
        "PENDING_BILLING_INFO" => "Billing info needed".into(),
        other => humanize(other),
    }
}

/// On a dark selection (the Dark theme's) the dot gets a white ring, so gray and dark dots still
/// show; on a light one (Aero, Light) it is drawn as it is.
fn paint_dot(ui: &Ui, c: Pos2, value: &str) {
    paint_dot_r(ui, c, value, DOT_R, ui.visuals().override_text_color.is_some());
}

fn paint_dot_r(ui: &Ui, c: Pos2, value: &str, r: f32, selected: bool) {
    let p = ui.painter();
    p.circle_filled(c, r, color(value));
    if selected && dark_selection(ui) {
        p.circle_stroke(c, r + 0.5, Stroke::new(1.0, Color32::WHITE));
    }
}

fn dark_selection(ui: &Ui) -> bool {
    let sel = ui.visuals().selection.bg_fill;
    0.299 * f32::from(sel.r()) + 0.587 * f32::from(sel.g()) + 0.114 * f32::from(sel.b()) < 110.0
}

/// What a row or a tree entry shows about its pending changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mark {
    /// The last push of its changes failed.
    Error,
    /// Created on push.
    New,
    /// Deleted on push.
    Deleted,
    /// Its own settings changed.
    Changed,
    /// Only things inside it (ad sets, ads) changed.
    Inside,
}

/// A plain change dot.
const MARK_R: f32 = 4.5;
/// The dots with a sign in them (+ × !) are bigger, so the sign reads.
const BADGE_R: f32 = 6.0;
/// Room a tree entry leaves after its status dot for its change mark.
pub(super) const TREE_MARK_SPACE: f32 = 2.0 * BADGE_R + 4.0;

impl Mark {
    fn color(self) -> Color32 {
        let p = theme::palette();
        match self {
            Mark::Error | Mark::Deleted => p.bad,
            Mark::New => p.ok,
            Mark::Changed | Mark::Inside => p.warn,
        }
    }
}

/// A change mark centered on `c`, always a dot: amber for changes of its own, an amber
/// ring for changes only inside it, green with + for new, red with × for deleted and red
/// with ! for a failed push. Marks keep their color on a selected row (with a white edge
/// on a dark selection), like the status dots.
pub(super) fn paint_mark(ui: &Ui, c: Pos2, mark: Mark, selected: bool) {
    let p = ui.painter();
    let color = mark.color();
    let edge = selected && dark_selection(ui);
    match mark {
        Mark::Changed => {
            p.circle_filled(c, MARK_R, color);
            if edge {
                p.circle_stroke(c, MARK_R + 0.5, Stroke::new(1.0, Color32::WHITE));
            }
        }
        Mark::Inside => {
            p.circle_stroke(c, MARK_R - 0.75, Stroke::new(1.5, color));
        }
        Mark::New | Mark::Deleted | Mark::Error => {
            p.circle_filled(c, BADGE_R, color);
            if edge {
                p.circle_stroke(c, BADGE_R + 0.5, Stroke::new(1.0, Color32::WHITE));
            }
            let s = Stroke::new(1.6, Color32::WHITE);
            match mark {
                Mark::New => {
                    p.line_segment([c - vec2(3.2, 0.0), c + vec2(3.2, 0.0)], s);
                    p.line_segment([c - vec2(0.0, 3.2), c + vec2(0.0, 3.2)], s);
                }
                Mark::Deleted => {
                    p.line_segment([c + vec2(-2.5, -2.5), c + vec2(2.5, 2.5)], s);
                    p.line_segment([c + vec2(-2.5, 2.5), c + vec2(2.5, -2.5)], s);
                }
                _ => {
                    p.line_segment([c + vec2(0.0, -3.6), c + vec2(0.0, 0.8)], s);
                    p.circle_filled(c + vec2(0.0, 2.9), 1.0, Color32::WHITE);
                }
            }
        }
    }
}

/// The change mark of a tree entry, in the room `TREE_MARK_SPACE` leaves after its
/// status dot.
pub(super) fn tree_mark(ui: &Ui, entry: &Response, mark: Mark, selected: bool) {
    let c = pos2(entry.rect.left() + ui.spacing().button_padding.x + TREE_DOT_SPACE + BADGE_R, entry.rect.center().y);
    paint_mark(ui, c, mark, selected);
}

/// The status dot of a tree entry, in the room `TREE_DOT_SPACE` leaves before its name.
/// It keeps its color when the entry is selected (the text takes the selection's).
pub(super) fn tree_dot(ui: &Ui, entry: &Response, value: &str, selected: bool) {
    let c = pos2(entry.rect.left() + ui.spacing().button_padding.x + TREE_DOT_R, entry.rect.center().y);
    paint_dot_r(ui, c, value, TREE_DOT_R, selected);
}

/// "● Paused", read-only.
pub(super) fn show(ui: &mut Ui, value: &str, text_color: Option<Color32>) -> Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = GAP;
        let h = ui.text_style_height(&egui::TextStyle::Body);
        let (rect, _) = ui.allocate_exact_size(vec2(DOT_R * 2.0, h), Sense::hover());
        paint_dot(ui, rect.center(), value);
        let mut t = RichText::new(label(value));
        if let Some(c) = text_color {
            t = t.color(c);
        }
        ui.add(egui::Label::new(t).truncate().selectable(false))
    })
    .inner
}

/// The statuses a person picks. DELETED goes through Delete: marked now, removed on push.
const CHOICES: [&str; 4] = ["ACTIVE", "PAUSED", "ARCHIVED", "DELETED"];

fn paint_arrow(ui: &Ui, center: Pos2, color: Color32) {
    let s = 3.5;
    let pts = vec![pos2(center.x - s, center.y - s * 0.5), pos2(center.x + s, center.y - s * 0.5), pos2(center.x, center.y + s * 0.6)];
    ui.painter().add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

/// "● Paused ▾", which opens the list of statuses. `framed`: drawn as a dropdown box,
/// like the other fields of Properties. Otherwise flat until pointed at and no taller
/// than its row, so in a table it never spills over the row's lines.
pub(super) fn switch(ui: &mut Ui, e: &Entity, framed: bool, acts: &mut Vec<Act>) -> Response {
    let cur = e.status().to_string();
    let changed = e.field_changed("status") && !e.is_new();
    let words = label(&cur);
    let font = egui::TextStyle::Button.resolve(ui.style());
    let words_w = ui.painter().layout_no_wrap(words.clone(), font.clone(), Color32::BLACK).size().x;
    let pad = ui.spacing().button_padding.x.max(4.0);
    let arrow_w = 10.0;
    let natural = pad + DOT_R * 2.0 + GAP + words_w + GAP + arrow_w + pad;
    let size = if framed {
        vec2(ui.available_width().min(260.0).max(natural), ui.spacing().interact_size.y)
    } else {
        vec2(natural, (ui.available_height() - 2.0).clamp(14.0, ui.spacing().interact_size.y))
    };
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Status: {words}")));
    theme::hand(&resp);
    let popup_id = egui::Popup::default_response_id(&resp);
    let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
    if ui.is_rect_visible(rect) {
        let v = ui.style().interact_selectable(&resp, open);
        if framed || resp.hovered() || open {
            ui.painter().rect(rect.expand(v.expansion), v.corner_radius, v.weak_bg_fill, v.bg_stroke, StrokeKind::Inside);
        }
        let selection = ui.visuals().override_text_color;
        // Framed it reads like the other dropdowns; flat, like the other cells of its row.
        let plain = if framed { v.text_color() } else { ui.visuals().text_color() };
        let tc = selection.or(changed.then(|| theme::palette().warn)).unwrap_or(plain);
        let dot = pos2(rect.left() + pad + DOT_R, rect.center().y);
        paint_dot(ui, dot, &cur);
        let g = ui.painter().layout_no_wrap(words, font, tc);
        let top = rect.center().y - g.size().y / 2.0;
        ui.painter().galley(pos2(dot.x + DOT_R + GAP, top), g, tc);
        paint_arrow(ui, pos2(rect.right() - pad - arrow_w / 2.0, rect.center().y), tc);
    }
    egui::Popup::menu(&resp).show(|ui| {
        ui.set_min_width(rect.width().max(150.0));
        for s in CHOICES {
            if choice(ui, s, s == cur).clicked() && s != cur {
                let ids = vec![e.id.clone()];
                acts.push(if s == "DELETED" { Act::Delete(ids) } else { Act::Status(ids, s) });
            }
        }
    });
    resp
}

/// One line of the status list: dot and words, highlighted when it is the current one.
fn choice(ui: &mut Ui, value: &str, selected: bool) -> Response {
    let words = label(value);
    let font = egui::TextStyle::Button.resolve(ui.style());
    let h = ui.spacing().interact_size.y;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, &words));
    theme::hand(&resp);
    if ui.is_rect_visible(rect) {
        let v = ui.style().interact_selectable(&resp, selected);
        if selected || resp.hovered() || resp.has_focus() {
            ui.painter().rect(rect, v.corner_radius, v.weak_bg_fill, v.bg_stroke, StrokeKind::Inside);
        }
        let pad = ui.spacing().button_padding.x.max(4.0);
        let dot = pos2(rect.left() + pad + DOT_R, rect.center().y);
        let p = ui.painter();
        p.circle_filled(dot, DOT_R, color(value));
        if selected {
            p.circle_stroke(dot, DOT_R + 0.5, Stroke::new(1.0, v.text_color()));
        }
        let g = p.layout_no_wrap(words, font, v.text_color());
        let top = rect.center().y - g.size().y / 2.0;
        p.galley(pos2(dot.x + DOT_R + GAP, top), g, v.text_color());
    }
    resp
}
