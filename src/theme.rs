//! Themes: egui's light and dark, and one hand-painted skin, **Frutiger Aero
//! (Windows 7)**: sky backdrop with light waves and bubbles behind translucent glass
//! panels, glossy bars and buttons, the system's font (Segoe UI on Windows).
//!
//! egui widgets cannot have gradients, so the skin gives the standard widgets matching
//! colors and paints the pieces that carry the look itself: backdrop, bars, the main
//! buttons and table headers. Tabs and dialog title bars are drawn here for every theme.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame, Margin, Painter, Pos2,
    Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, Style, TextureHandle, TextureOptions, Ui, Vec2, Visuals,
    pos2, vec2,
};
use egui::epaint::{Mesh, RectShape, Shadow};

use crate::settings::{AppSettings, Theme};

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

fn rgba(hex: u32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied((hex >> 16) as u8, (hex >> 8) as u8, hex as u8, a)
}

// ---------------------------------------------------------------------------
// Text colors that stay readable
// ---------------------------------------------------------------------------

/// Colors for secondary and status text. Each theme has its own set, chosen for a
/// contrast of at least 4.5:1 (WCAG AA) on that theme's panels, tables and windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Secondary text: hints, ids, counts.
    pub weak: Color32,
    /// Good: active, ready.
    pub ok: Color32,
    /// Attention: pending changes, warnings.
    pub warn: Color32,
    /// Errors and deletions.
    pub bad: Color32,
    /// Charts and highlights.
    pub accent: Color32,
}

impl Palette {
    pub const LIGHT: Palette =
        Palette { weak: rgb(0x5F6368), ok: rgb(0x1E7B34), warn: rgb(0x935400), bad: rgb(0xB3261E), accent: rgb(0x1A5FB4) };
    pub const DARK: Palette =
        Palette { weak: rgb(0xA6A6A6), ok: rgb(0x5DC27A), warn: rgb(0xE8A33D), bad: rgb(0xF07167), accent: rgb(0x73A9F5) };
    /// Darker than LIGHT: Aero text also sits on blue glass.
    pub const AERO: Palette =
        Palette { weak: rgb(0x34495F), ok: rgb(0x11622F), warn: rgb(0x7A4600), bad: rgb(0x9E1F18), accent: rgb(0x114C99) };

    fn for_theme(theme: Theme, dark: bool) -> Palette {
        match theme {
            Theme::FrutigerAero => Palette::AERO,
            _ if dark => Palette::DARK,
            _ => Palette::LIGHT,
        }
    }
}

thread_local! {
    static PALETTE: Cell<Palette> = const { Cell::new(Palette::LIGHT) };
}

/// Colors for secondary and status text in the current theme.
pub fn palette() -> Palette {
    PALETTE.with(Cell::get)
}

/// Pick this frame's palette. The System theme follows the system between light and dark.
pub fn update_palette(ctx: &egui::Context, theme: Theme) {
    let p = Palette::for_theme(theme, ctx.theme() == egui::Theme::Dark);
    PALETTE.with(|c| c.set(p));
}

/// Small text at a size people can read (egui's default is 9), and hints in the
/// palette's secondary color.
fn legible(mut st: Style, p: Palette) -> Style {
    st.text_styles.insert(egui::TextStyle::Small, FontId::proportional(10.5));
    st.visuals.weak_text_color = Some(p.weak);
    // egui's own buttons and menu items show the hand; the editor's drawn ones call `hand`.
    st.visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    st
}

/// The pointing hand over something clickable (the editor's own drawn widgets; egui's
/// buttons get it from `interact_cursor`).
pub fn hand(r: &Response) {
    if r.hovered() && r.enabled() {
        r.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// Text color of the Aero theme (Windows 7 Explorer's dark blue-gray).
pub const AERO_TEXT: Color32 = rgb(0x1B2A3A);

const UV: Rect = Rect { min: Pos2 { x: 0.0, y: 0.0 }, max: Pos2 { x: 1.0, y: 1.0 } };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtnKind {
    Normal,
    /// The main action (blue in Aero, the accent color otherwise).
    Primary,
    Danger,
    /// Secondary actions: flat until hovered, like the toolbar buttons of Windows'
    /// own Explorer, so that the framed buttons stand out.
    Quiet,
}

#[derive(Clone, Copy)]
pub enum PanelKind {
    Bar,
    Side,
    Central,
}

/// A 1×64 vertical gradient through the given stops (position 0..1, color).
fn gradient(ctx: &egui::Context, name: &str, stops: &[(f32, Color32)]) -> TextureHandle {
    const H: usize = 64;
    let mut px = Vec::with_capacity(H * 4);
    for y in 0..H {
        let t = y as f32 / (H - 1) as f32;
        let i = stops.windows(2).position(|w| t <= w[1].0).unwrap_or(stops.len().saturating_sub(2));
        let (t0, c0) = stops[i];
        let (t1, c1) = stops[(i + 1).min(stops.len() - 1)];
        let f = if t1 > t0 { ((t - t0) / (t1 - t0)).clamp(0.0, 1.0) } else { 0.0 };
        let mix = |p: u8, q: u8| (p as f32 + (q as f32 - p as f32) * f).round() as u8;
        let [r1, g1, b1, a1] = c0.to_srgba_unmultiplied();
        let [r2, g2, b2, a2] = c1.to_srgba_unmultiplied();
        px.extend_from_slice(&[mix(r1, r2), mix(g1, g2), mix(b1, b2), mix(a1, a2)]);
    }
    ctx.load_texture(name, ColorImage::from_rgba_unmultiplied([1, H], &px), TextureOptions::LINEAR)
}

/// Stops for the glossy split: top half `a → b`, bottom half `c → d`.
fn gloss(a: Color32, b: Color32, c: Color32, d: Color32) -> [(f32, Color32); 4] {
    [(0.0, a), (0.49, b), (0.5, c), (1.0, d)]
}

/// A rounded rectangle filled with a gradient texture.
pub fn gradient_rect(rect: Rect, radius: impl Into<CornerRadius>, tex: &TextureHandle) -> Shape {
    Shape::Rect(RectShape::filled(rect, radius, Color32::WHITE).with_texture(tex.id(), UV))
}

fn cross(p: &Painter, c: Pos2, r: f32, stroke: Stroke) {
    p.line_segment([c + vec2(-r, -r), c + vec2(r, r)], stroke);
    p.line_segment([c + vec2(-r, r), c + vec2(r, -r)], stroke);
}

/// Textures and painting of the Aero skin. Cheap to clone.
#[derive(Clone)]
pub struct Skin {
    tex: Arc<HashMap<&'static str, TextureHandle>>,
}

impl Skin {
    /// The Aero skin, or `None` for egui's own light and dark.
    pub fn new(ctx: &egui::Context, theme: Theme) -> Option<Skin> {
        if theme != Theme::FrutigerAero {
            return None;
        }
        let mut t = HashMap::new();
        let mut add = |name: &'static str, stops: &[(f32, Color32)]| {
            t.insert(name, gradient(ctx, &format!("skin-{name}"), stops));
        };
        // See-through glass: the sky shows through the menu and toolbar.
        add("bar", &gloss(rgba(0xFFFFFF, 165), rgba(0xF2F8FE, 125), rgba(0xDCEBFA, 100), rgba(0xC9DFF5, 120)));
        add("header", &gloss(rgb(0xFFFFFF), rgb(0xF4F8FC), rgb(0xEAF1F9), rgb(0xDCE7F4)));
        add("btn", &gloss(rgb(0xF2F2F2), rgb(0xEBEBEB), rgb(0xDDDDDD), rgb(0xCFCFCF)));
        add("btn_h", &gloss(rgb(0xEAF6FD), rgb(0xD9F0FC), rgb(0xBEE6FD), rgb(0xA7D9F5)));
        add("btn_d", &gloss(rgb(0xE5F4FC), rgb(0xC4E5F6), rgb(0x98D1EF), rgb(0x68B3DB)));
        add("btn_x", &gloss(rgb(0xF4F4F4), rgb(0xF4F4F4), rgb(0xEFEFEF), rgb(0xEFEFEF)));
        add("pri", &gloss(rgb(0x8FD0FF), rgb(0x5BB4F5), rgb(0x2E8FE0), rgb(0x1C6DC0)));
        add("pri_h", &gloss(rgb(0xA8DBFF), rgb(0x74C2F8), rgb(0x3FA0EA), rgb(0x2A80D2)));
        add("pri_d", &gloss(rgb(0x5BA7E0), rgb(0x3C8CD3), rgb(0x1E6FBF), rgb(0x155AA3)));
        Some(Skin { tex: Arc::new(t) })
    }

    fn tex(&self, name: &str) -> &TextureHandle {
        &self.tex[name]
    }

    pub fn paint_backdrop(&self, ctx: &egui::Context) {
        aero_backdrop(ctx);
    }

    /// Background of the menu bar, tab strip, toolbar and favorites bar: glass.
    pub fn bar_shape(&self, rect: Rect) -> Shape {
        let h = |y: f32, c: Color32| Shape::hline(rect.x_range(), y, Stroke::new(1.0, c));
        Shape::Vec(vec![gradient_rect(rect, 0, self.tex("bar")), h(rect.bottom() - 0.5, rgb(0x8BB0D9)), h(rect.top() + 0.5, rgba(0xFFFFFF, 200))])
    }

    /// Frame of a panel: bars are bare; the others are rounded glass cards with gaps,
    /// so the sky frames them like Aero window borders.
    pub fn panel_frame(&self, style: &Style, kind: PanelKind) -> Frame {
        let (f, fill) = match kind {
            PanelKind::Bar => return Frame::NONE.inner_margin(Margin::symmetric(8, 4)),
            PanelKind::Central => (Frame::central_panel(style), rgba(0xFCFEFF, 238)),
            PanelKind::Side => (Frame::side_top_panel(style), rgba(0xF3F9FF, 222)),
        };
        f.fill(fill)
            .corner_radius(CornerRadius::same(8))
            .outer_margin(Margin::same(5))
            .stroke(Stroke::new(1.0, rgba(0xFFFFFF, 210)))
            .shadow(Shadow { offset: [0, 2], blur: 10, spread: 0, color: rgba(0x0B3A6E, 70) })
    }

    /// Frame of a tool in its own window (Events Manager, Audiences): a glass card on
    /// the sky.
    pub fn tool_frame(&self, style: &Style) -> Frame {
        self.panel_frame(style, PanelKind::Central)
    }

    /// Color of the line next to the account name in the toolbar (gray is unreadable
    /// on the glass).
    pub fn toolbar_text(&self) -> Color32 {
        rgb(0x102A43)
    }

    /// One table header cell (call first thing inside the cell).
    pub fn header_cell(&self, ui: &Ui) {
        let r = ui.max_rect().expand2(vec2(ui.spacing().item_spacing.x / 2.0, 2.0));
        let p = ui.painter();
        p.add(gradient_rect(r, 0, self.tex("header")));
        p.vline(r.right() - 0.5, r.y_range(), Stroke::new(1.0, rgb(0xC9D7E6)));
    }

    fn draw_button(&self, ui: &mut Ui, label: &str, kind: BtnKind, enabled: bool) -> Response {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let probe = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::BLACK);
        let size = vec2(probe.size().x + padding(true, kind), (probe.size().y + 8.0).max(25.0));
        let (rect, resp) = allocate_button(ui, size, enabled);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
        if !ui.is_rect_visible(rect) {
            return resp;
        }
        let down = enabled && resp.is_pointer_button_down_on();
        let hover = enabled && resp.hovered();
        hand(&resp);
        let primary = kind == BtnKind::Primary;
        let p = ui.painter();
        let text = |color: Color32| p.layout_no_wrap(label.to_string(), font.clone(), color);
        let centered = |g: &Arc<egui::Galley>, off: Vec2| rect.center() - g.size() / 2.0 + off;
        if kind == BtnKind::Quiet && !hover && !down {
            // At rest only the label; hovered or pressed it is drawn as a normal button.
            let color = aero_label(enabled, kind);
            let g = text(color);
            p.galley(centered(&g, Vec2::ZERO), g, color);
            return resp;
        }
        let (tex, border) = aero_look(enabled, primary, down, hover);
        p.add(gradient_rect(rect, 3, self.tex(tex)));
        p.rect_stroke(rect, 3.0, Stroke::new(1.0, border), StrokeKind::Inside);
        let inner = if primary { rgba(0xFFFFFF, 70) } else { rgba(0xFFFFFF, 160) };
        p.rect_stroke(rect.shrink(1.0), 2.0, Stroke::new(1.0, inner), StrokeKind::Inside);
        let color = aero_label(enabled, kind);
        let g = text(color);
        p.galley(centered(&g, if down { vec2(0.0, 1.0) } else { Vec2::ZERO }), g, color);
        resp
    }

    /// `split_button` in Aero: one glossy button, a line between its two parts, each part
    /// lit on its own. The ▾ part stays pressed while its menu is open.
    fn draw_split(&self, ui: &mut Ui, label: &str, kind: BtnKind, enabled: bool, menu_name: &str) -> (Response, Response) {
        let font = egui::TextStyle::Button.resolve(ui.style());
        let probe = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::BLACK);
        let main_w = probe.size().x + padding(true, kind);
        let size = vec2(main_w + SPLIT_ARROW_W, (probe.size().y + 8.0).max(25.0));
        let (rect, main_rect, arrow_rect, main, arrow) = split_parts(ui, size, main_w, 0.0, enabled, label, menu_name);
        if !ui.is_rect_visible(rect) {
            return (main, arrow);
        }
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&arrow));
        let primary = kind == BtnKind::Primary;
        let (main_down, main_hover) = (enabled && main.is_pointer_button_down_on(), enabled && main.hovered());
        let (arrow_down, arrow_hover) = (enabled && (open || arrow.is_pointer_button_down_on()), enabled && arrow.hovered());
        let (main_tex, main_border) = aero_look(enabled, primary, main_down, main_hover);
        let (arrow_tex, arrow_border) = aero_look(enabled, primary, arrow_down, arrow_hover);
        let left = |r: u8| CornerRadius { nw: r, sw: r, ne: 0, se: 0 };
        let right = |r: u8| CornerRadius { nw: 0, sw: 0, ne: r, se: r };
        let p = ui.painter();
        p.add(gradient_rect(main_rect, left(3), self.tex(main_tex)));
        p.add(gradient_rect(arrow_rect, right(3), self.tex(arrow_tex)));
        let inner = Stroke::new(1.0, if primary { rgba(0xFFFFFF, 70) } else { rgba(0xFFFFFF, 160) });
        p.rect_stroke(main_rect.shrink(1.0), left(2), inner, StrokeKind::Inside);
        p.rect_stroke(arrow_rect.shrink(1.0), right(2), inner, StrokeKind::Inside);
        // One frame around both, in the color of the part pointed at, and the line between.
        let border = Stroke::new(1.0, if arrow_hover || arrow_down { arrow_border } else { main_border });
        p.rect_stroke(rect, 3.0, border, StrokeKind::Inside);
        p.vline(p.round_to_pixel_center(arrow_rect.left()), rect.shrink(1.0).y_range(), border);
        let color = aero_label(enabled, kind);
        for (part, text, down) in [(main_rect, label, main_down), (arrow_rect, "▾", arrow_down)] {
            let g = p.layout_no_wrap(text.to_string(), font.clone(), color);
            let off = if down { vec2(0.0, 1.0) } else { Vec2::ZERO };
            p.galley(part.center() - g.size() / 2.0 + off, g, color);
        }
        (main, arrow)
    }
}

/// Room for a button of `size` and its response (disabled unless `enabled`). The room is
/// taken from the row itself, so the button goes to the next line of a wrapping row
/// when it does not fit. Made inside a scope (`add_enabled_ui`), it stayed on the line
/// and ran past the edge, out of sight, with everything after it.
fn allocate_button(ui: &mut Ui, size: Vec2, enabled: bool) -> (Rect, Response) {
    let (id, room) = ui.allocate_space(size);
    // A child that takes no room, only so the response can be disabled. Made either way,
    // so the ids of the widgets after it do not depend on `enabled`.
    let mut builder = egui::UiBuilder::new().max_rect(room);
    if !enabled {
        builder = builder.disabled();
    }
    let mut resp = ui.new_child(builder).interact(room, id, Sense::click());
    resp.set_intrinsic_size(size);
    // As `allocate_exact_size`: in a justified layout the room is wider than the button.
    (ui.layout().align_size_within_rect(size, room), resp)
}

/// The gradient and border of an Aero button in a state.
fn aero_look(enabled: bool, primary: bool, down: bool, hover: bool) -> (&'static str, Color32) {
    match (enabled, primary, down, hover) {
        (false, ..) => ("btn_x", rgb(0xADB2B5)),
        (true, true, true, _) => ("pri_d", rgb(0x0F3F73)),
        (true, true, false, true) => ("pri_h", rgb(0x15508F)),
        (true, true, ..) => ("pri", rgb(0x1B5A9A)),
        (true, false, true, _) => ("btn_d", rgb(0x2C628B)),
        (true, false, false, true) => ("btn_h", rgb(0x3C7FB1)),
        _ => ("btn", rgb(0x707070)),
    }
}

/// The label color of an Aero button.
fn aero_label(enabled: bool, kind: BtnKind) -> Color32 {
    match (enabled, kind) {
        (false, _) => rgb(0x8A9AAB),
        (_, BtnKind::Primary) => Color32::WHITE,
        (_, BtnKind::Danger) => rgb(0xB42318),
        _ => AERO_TEXT,
    }
}

/// Width of the close box inside a tab.
const TAB_X: f32 = 18.0;

/// The close box inside a tab, at its right end.
fn tab_close(ui: &mut Ui, tab: Rect, id: egui::Id, label: &str, color: Color32) -> Response {
    let b = Rect::from_center_size(pos2(tab.right() - 4.0 - TAB_X / 2.0, tab.center().y), vec2(TAB_X, TAB_X));
    let r = ui.interact(b, id, Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Close {label}")));
    hand(&r);
    let p = ui.painter();
    if r.hovered() || r.is_pointer_button_down_on() {
        let a = if r.is_pointer_button_down_on() { 0.32 } else { 0.18 };
        p.rect_filled(b, 4.0, color.gamma_multiply(a));
    }
    cross(p, b.center(), 3.8, Stroke::new(1.6, color));
    r
}

/// A document tab: rounded, highlighted when chosen or pointed at.
fn plain_tab(ui: &mut Ui, label: &str, selected: bool, closable: bool) -> (Response, Option<Response>) {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let probe = ui.painter().layout_no_wrap(label.to_string(), font.clone(), Color32::BLACK);
    let pad = ui.spacing().button_padding.x.max(7.0);
    let w = pad + probe.size().x + if closable { 6.0 + TAB_X + 4.0 } else { pad };
    let h = (probe.size().y + 8.0).max(ui.spacing().interact_size.y + 2.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, selected, label));
    hand(&resp);
    // The close box sits on top of the tab: pointing at it still lights the tab.
    let lit = resp.contains_pointer();
    let v = if selected { ui.visuals().widgets.active } else if lit { ui.visuals().widgets.hovered } else { ui.visuals().widgets.inactive };
    let p = ui.painter();
    if selected {
        let sel = ui.visuals().selection;
        p.rect(rect, v.corner_radius, sel.bg_fill, sel.stroke, StrokeKind::Inside);
    } else if lit {
        p.rect(rect, v.corner_radius, v.weak_bg_fill, v.bg_stroke, StrokeKind::Inside);
    }
    let tc = if selected { ui.visuals().selection.stroke.color } else { ui.visuals().text_color() };
    let g = p.layout_no_wrap(label.to_string(), egui::FontId { size: font.size, family: font.family }, tc);
    p.galley(pos2(rect.left() + pad, rect.center().y - g.size().y / 2.0), g, tc);
    let close = closable.then(|| tab_close(ui, rect, resp.id.with("close"), label, tc));
    (resp, close)
}

/// A document tab (the strip above the toolbar): the tab, and its close box inside it.
pub fn doc_tab(ui: &mut Ui, label: &str, selected: bool) -> (Response, Response) {
    let (tab, close) = plain_tab(ui, label, selected, true);
    (tab, close.expect("asked for a close box"))
}

/// A window's close box: Windows 7's red button in Aero, red only when pointed at
/// otherwise (Windows 10/11).
fn close_box(ui: &mut Ui, aero: bool) -> Response {
    let size = if aero { vec2(43.0, 20.0) } else { vec2(34.0, 24.0) };
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Close"));
    hand(&r);
    let down = r.is_pointer_button_down_on();
    let p = ui.painter();
    if aero {
        let (top, bottom) = if down {
            (rgb(0xC0473A), rgb(0x9A1F12))
        } else if r.hovered() {
            (rgb(0xF59A8C), rgb(0xE0412C))
        } else {
            (rgb(0xE48C7E), rgb(0xC7402F))
        };
        p.rect_filled(rect, 4.0, bottom);
        p.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width(), rect.height() / 2.0)), CornerRadius { nw: 4, ne: 4, sw: 0, se: 0 }, top);
        p.rect_stroke(rect, 4.0, Stroke::new(1.0, rgb(0x6E1A10)), StrokeKind::Inside);
        cross(p, rect.center(), 4.0, Stroke::new(2.0, Color32::WHITE));
    } else {
        let hot = r.hovered() || down;
        if hot {
            p.rect_filled(rect, 4.0, if down { rgb(0xC50F1F) } else { rgb(0xE81123) });
        }
        let c = if hot { Color32::WHITE } else { ui.visuals().text_color() };
        cross(p, rect.center(), 5.0, Stroke::new(1.5, c));
    }
    r
}

/// A button: the skin's own drawing, or egui's button without a skin.
pub fn button(ui: &mut Ui, skin: Option<&Skin>, label: &str, kind: BtnKind, enabled: bool) -> Response {
    match skin {
        Some(s) => s.draw_button(ui, label, kind, enabled),
        None => {
            let p = palette();
            let dark = ui.visuals().dark_mode;
            let mut text = RichText::new(label);
            match kind {
                BtnKind::Danger => text = text.color(p.bad),
                BtnKind::Primary if enabled => text = text.color(if dark { Color32::BLACK } else { Color32::WHITE }),
                _ => {}
            }
            let mut b = egui::Button::new(text);
            match kind {
                BtnKind::Primary if enabled => b = b.fill(p.accent),
                BtnKind::Quiet => b = b.frame_when_inactive(false),
                _ => {}
            }
            ui.add_enabled(enabled, b)
        }
    }
}

/// Horizontal padding of an Aero button, both sides together. Quiet buttons are
/// tighter: at rest they are a row of words, and wide gaps would scatter them.
fn padding(skinned: bool, kind: BtnKind) -> f32 {
    match (skinned, kind) {
        (false, _) => 0.0,
        (true, BtnKind::Quiet) => 16.0,
        (true, _) => 24.0,
    }
}

/// Width `button` takes for `label`: to push a button to the right end of a row
/// that wraps.
pub fn button_width(ui: &Ui, skin: Option<&Skin>, label: &str, kind: BtnKind) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui.painter().layout_no_wrap(label.to_string(), font, Color32::BLACK).size().x;
    match skin {
        Some(_) => text + padding(true, kind),
        None => text + 2.0 * ui.spacing().button_padding.x,
    }
}

/// A themed button with "▾" that opens a menu under it. `keep_open`: the menu holds
/// text fields, so only a click outside it closes it.
pub fn menu_button(
    ui: &mut Ui,
    skin: Option<&Skin>,
    label: &str,
    kind: BtnKind,
    keep_open: bool,
    add_contents: impl FnOnce(&mut Ui),
) -> Response {
    menu_button_opening(ui, skin, label, kind, keep_open, false, add_contents)
}

/// `menu_button` that opens now when `open` (a keyboard shortcut asked for it).
pub fn menu_button_opening(
    ui: &mut Ui,
    skin: Option<&Skin>,
    label: &str,
    kind: BtnKind,
    keep_open: bool,
    open: bool,
    add_contents: impl FnOnce(&mut Ui),
) -> Response {
    let r = button(ui, skin, &format!("{label} ▾"), kind, true);
    if open {
        egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&r));
    }
    let close = if keep_open { egui::PopupCloseBehavior::CloseOnClickOutside } else { egui::PopupCloseBehavior::CloseOnClick };
    egui::Popup::menu(&r).close_behavior(close).show(add_contents);
    r
}

/// Width of a split button's ▾ part in Aero.
const SPLIT_ARROW_W: f32 = 22.0;

/// A split button, like Windows' own: the main action, and at its right end a ▾ part that
/// opens a menu of the actions that go with it. `menu_name` is what the ▾ part says on
/// hover and to screen readers. Returns the main part's response.
pub fn split_button(
    ui: &mut Ui,
    skin: Option<&Skin>,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    menu_name: &str,
    add_contents: impl FnOnce(&mut Ui),
) -> Response {
    let (main, arrow) = match skin {
        Some(s) => s.draw_split(ui, label, kind, enabled, menu_name),
        None => plain_split(ui, label, kind, enabled, menu_name),
    };
    let arrow = arrow.on_hover_text(menu_name);
    egui::Popup::menu(&arrow)
        .align(egui::RectAlign::BOTTOM_END)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .show(add_contents);
    main
}

/// Room for a split button of `size` (the main part `main_w` wide, `gap`, then the ▾ part)
/// and its parts: (whole, main, ▾, main's response, ▾'s response). One allocation keeps
/// the parts together and in this order in a right-to-left row too.
fn split_parts(
    ui: &mut Ui,
    size: Vec2,
    main_w: f32,
    gap: f32,
    enabled: bool,
    label: &str,
    menu_name: &str,
) -> (Rect, Rect, Rect, Response, Response) {
    // As `allocate_button`: room taken from the row, a roomless child for the disabled state.
    let (id, rect) = ui.allocate_space(size);
    let main_rect = Rect::from_min_size(rect.min, vec2(main_w, rect.height()));
    let arrow_rect = Rect::from_min_max(pos2(main_rect.right() + gap, rect.top()), rect.max);
    let mut builder = egui::UiBuilder::new().max_rect(rect);
    if !enabled {
        builder = builder.disabled();
    }
    let parts = ui.new_child(builder);
    let (main, arrow) = (parts.interact(main_rect, id.with("main"), Sense::click()), parts.interact(arrow_rect, id.with("menu"), Sense::click()));
    main.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    arrow.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, menu_name));
    hand(&main);
    hand(&arrow);
    (rect, main.rect, arrow.rect, main, arrow)
}

/// `split_button` in Light and Dark: egui's button look, the two parts a point apart.
fn plain_split(ui: &mut Ui, label: &str, kind: BtnKind, enabled: bool, menu_name: &str) -> (Response, Response) {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let pad = ui.spacing().button_padding;
    let width = |text: &str| ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::BLACK).size();
    let (text, arrow_text) = (width(label), width("▾"));
    let h = (text.y + 2.0 * pad.y).max(ui.spacing().interact_size.y);
    let main_w = text.x + 2.0 * pad.x;
    let size = vec2(main_w + 1.0 + arrow_text.x + 2.0 * pad.x, h);
    let (rect, main_rect, arrow_rect, main, arrow) = split_parts(ui, size, main_w, 1.0, enabled, label, menu_name);
    if !ui.is_rect_visible(rect) {
        return (main, arrow);
    }
    let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&arrow));
    let mut p = ui.painter().clone();
    if !enabled {
        p.multiply_opacity(ui.visuals().disabled_alpha());
    }
    let pal = palette();
    let dark = ui.visuals().dark_mode;
    let r = ui.visuals().widgets.inactive.corner_radius;
    let parts = [
        (&main, main_rect, label, CornerRadius { nw: r.nw, sw: r.sw, ne: 0, se: 0 }, false),
        (&arrow, arrow_rect, "▾", CornerRadius { nw: 0, sw: 0, ne: r.ne, se: r.se }, open),
    ];
    for (resp, part, text, radius, held) in parts {
        let v = if held { &ui.visuals().widgets.open } else { ui.style().interact(resp) };
        let fill = if kind == BtnKind::Primary && enabled { pal.accent } else { v.weak_bg_fill };
        p.rect(part.expand(v.expansion), radius, fill, v.bg_stroke, StrokeKind::Inside);
        let color = match kind {
            BtnKind::Danger => pal.bad,
            BtnKind::Primary if enabled => {
                if dark {
                    Color32::BLACK
                } else {
                    Color32::WHITE
                }
            }
            _ => v.text_color(),
        };
        let g = p.layout_no_wrap(text.to_string(), font.clone(), color);
        p.galley(part.center() - g.size() / 2.0, g, color);
    }
    (main, arrow)
}

/// A tab of the level switcher.
pub fn tab(ui: &mut Ui, label: &str, selected: bool) -> Response {
    ui.selectable_label(selected, RichText::new(label).strong())
}

/// A dialog window with its own title bar and a real close box (egui's own is two thin
/// lines with no sign it can be clicked). It is `width` wide and as tall as what it shows,
/// up to the editor's window (a laptop's screen): only what does not fit there scrolls
/// under the title bar, so nothing hides while there is room. Dragging an edge still
/// resizes it.
pub fn window(ctx: &egui::Context, skin: Option<&Skin>, title: &str, open: &mut bool, width: f32, add: impl FnOnce(&mut Ui)) {
    let aero = skin.is_some();
    let mut close = false;
    let screen = ctx.content_rect().size();
    let max = vec2((screen.x - 16.0).max(240.0), (screen.y - 16.0).max(160.0));
    egui::Window::new(title)
        // The room it may take: egui draws a window only as tall as its contents, and the
        // scroll area below shrinks to them.
        .default_size([width.min(max.x), max.y])
        .max_size(max)
        .collapsible(false)
        .title_bar(false)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(title).strong().size(15.0)).selectable(false));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = close_box(ui, aero).on_hover_text("Close").clicked();
                });
            });
            ui.separator();
            egui::ScrollArea::vertical().id_salt("window_body").auto_shrink([false, true]).show(ui, add);
        });
    if close {
        *open = false;
    }
}

// ---------------------------------------------------------------------------
// Styles and fonts
// ---------------------------------------------------------------------------

fn aero_visuals() -> Visuals {
    let mut v = Visuals::light();
    let text = AERO_TEXT;
    v.panel_fill = Color32::TRANSPARENT;
    v.window_fill = rgb(0xF3F8FE);
    v.window_stroke = Stroke::new(1.0, rgb(0x7DA2CE));
    v.window_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(80) };
    v.popup_shadow = Shadow { offset: [2, 4], blur: 12, spread: 0, color: Color32::from_black_alpha(55) };
    v.menu_corner_radius = CornerRadius::same(4);
    v.extreme_bg_color = Color32::WHITE;
    v.faint_bg_color = rgba(0xDCEBFA, 120);
    v.code_bg_color = rgb(0xE8F1FB);
    v.hyperlink_color = rgb(0x0066CC);
    v.selection.bg_fill = rgb(0xCCE8FF);
    v.selection.stroke = Stroke::new(1.0, rgb(0x0F3D6E));
    let w = &mut v.widgets;
    let r = CornerRadius::same(3);
    w.noninteractive.bg_fill = rgba(0xF4F9FF, 220);
    w.noninteractive.weak_bg_fill = rgba(0xF4F9FF, 220);
    w.noninteractive.bg_stroke = Stroke::new(1.0, rgb(0xB9D1EA));
    w.noninteractive.fg_stroke = Stroke::new(1.0, text);
    w.noninteractive.corner_radius = r;
    w.inactive.weak_bg_fill = rgb(0xEEF3F9);
    w.inactive.bg_fill = rgb(0xE6EEF8);
    w.inactive.bg_stroke = Stroke::new(1.0, rgb(0x8EAACC));
    w.inactive.fg_stroke = Stroke::new(1.0, text);
    w.inactive.corner_radius = r;
    w.hovered.weak_bg_fill = rgb(0xDDF0FD);
    w.hovered.bg_fill = rgb(0xCDE8FC);
    w.hovered.bg_stroke = Stroke::new(1.0, rgb(0x3C7FB1));
    w.hovered.fg_stroke = Stroke::new(1.5, text);
    w.hovered.corner_radius = r;
    w.hovered.expansion = 0.0;
    w.active.weak_bg_fill = rgb(0xC4E5F6);
    w.active.bg_fill = rgb(0xA9D7F2);
    w.active.bg_stroke = Stroke::new(1.0, rgb(0x2C628B));
    w.active.fg_stroke = Stroke::new(1.5, text);
    w.active.corner_radius = r;
    w.active.expansion = 0.0;
    w.open.weak_bg_fill = rgb(0xDDF0FD);
    w.open.bg_fill = rgb(0xCDE8FC);
    w.open.bg_stroke = Stroke::new(1.0, rgb(0x3C7FB1));
    w.open.fg_stroke = Stroke::new(1.0, text);
    w.open.corner_radius = r;
    v.striped = true;
    v
}

/// Windows' font folder.
fn fonts_dir() -> std::path::PathBuf {
    std::env::var_os("WINDIR").map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into()).join("Fonts")
}

/// The system's own interface font at `weight` (400 regular, 700 bold), and its name.
/// Windows: Segoe UI from C:\Windows\Fonts.
#[cfg(windows)]
fn system_ui_font(weight: u16) -> Option<(FontData, String)> {
    let file = if weight >= 600 { "segoeuib.ttf" } else { "segoeui.ttf" };
    Some((FontData::from_static(system_font(file)?), "Segoe UI".to_string()))
}

/// The system's own interface font at `weight` (400 regular, 700 bold), and its name.
/// Mac and Linux: the font the system names for its interface (SF Pro on a Mac; on Linux
/// fontconfig's `system-ui`, e.g. Ubuntu or Cantarell, else its sans-serif). A variable
/// font, like SF Pro, gets the weight through its axes.
#[cfg(not(windows))]
fn system_ui_font(weight: u16) -> Option<(FontData, String)> {
    use fontique::{Attributes, FontStyle, FontWeight, FontWidth, GenericFamily, QueryFamily, QueryStatus};
    let mut fonts = system_fonts().lock().ok()?;
    let (collection, cache) = &mut *fonts;
    let mut query = collection.query(cache);
    query.set_families([GenericFamily::SystemUi, GenericFamily::SansSerif].map(QueryFamily::Generic));
    query.set_attributes(Attributes::new(FontWidth::NORMAL, FontStyle::Normal, FontWeight::new(f32::from(weight))));
    let mut found = None;
    query.matches_with(|font| {
        found = Some(font.clone());
        QueryStatus::Stop
    });
    drop(query);
    let font = found?;
    let name = collection.family_name(font.family.0).unwrap_or("system font").to_string();
    let mut coords = egui::epaint::text::VariationCoords::default();
    for (tag, value) in font.synthesis.variation_settings() {
        coords.push(tag.to_be_bytes(), *value);
    }
    let (blob, _) = font.blob.into_raw_parts();
    Some((FontData::from_blob(blob, font.index).tweak(egui::FontTweak { coords, ..Default::default() }), name))
}

/// Mac and Linux: the system's fonts, listed once (listing them takes a moment).
#[cfg(not(windows))]
fn system_fonts() -> &'static Mutex<(fontique::Collection, fontique::SourceCache)> {
    static FONTS: OnceLock<Mutex<(fontique::Collection, fontique::SourceCache)>> = OnceLock::new();
    FONTS.get_or_init(|| {
        let collection = fontique::Collection::new(fontique::CollectionOptions { shared: false, system_fonts: true });
        Mutex::new((collection, fontique::SourceCache::new(Default::default())))
    })
}

/// The name of the system's interface font for the "system font" option, or `None`
/// when this computer has none to offer.
pub fn system_font_name() -> Option<String> {
    static NAME: OnceLock<Option<String>> = OnceLock::new();
    NAME.get_or_init(|| {
        if cfg!(windows) {
            fonts_dir().join("segoeui.ttf").exists().then(|| "Segoe UI".to_string())
        } else {
            system_ui_font(400).map(|(_, name)| name)
        }
    })
    .clone()
}

/// Linux: follow the desktop's light or dark setting. winit can't tell it on Linux, so egui
/// would fall back to dark whatever the desktop uses. The freedesktop portal's
/// `color-scheme` (GNOME, KDE, Cinnamon…) has it: it is read now and every few seconds
/// after, so a change on the desktop shows here too, as it does on Windows and macOS.
/// Without a portal, egui's default stays. Elsewhere this does nothing.
pub fn follow_desktop_color_scheme(ctx: &egui::Context) {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let ctx = ctx.clone();
        let follow = move || {
            let Ok(bus) = zbus::blocking::Connection::session() else { return };
            let mut shown = None;
            loop {
                match desktop_prefers_dark(&bus) {
                    Some(dark) if shown != Some(dark) => {
                        shown = Some(dark);
                        ctx.options_mut(|o| o.fallback_theme = if dark { egui::Theme::Dark } else { egui::Theme::Light });
                        ctx.request_repaint();
                    }
                    None if shown.is_none() => return,
                    _ => {}
                }
                std::thread::sleep(std::time::Duration::from_secs(3));
            }
        };
        // Without the thread the editor just keeps egui's default.
        let _ = std::thread::Builder::new().name("color-scheme".into()).spawn(follow);
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = ctx;
}

/// The portal's `org.freedesktop.appearance` `color-scheme`: 1 prefers dark, 2 prefers
/// light, 0 has no preference (desktops then look light). `None` without a portal.
#[cfg(all(unix, not(target_os = "macos")))]
fn desktop_prefers_dark(bus: &zbus::blocking::Connection) -> Option<bool> {
    let args = ("org.freedesktop.appearance", "color-scheme");
    let call = |method: &str| {
        bus.call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            method,
            &args,
        )
    };
    // ReadOne (portal version 2) answers the value itself; the older Read wraps it once more.
    let reply = call("ReadOne").or_else(|_| call("Read")).ok()?;
    let value: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    color_scheme_of(&value).map(|scheme| scheme == 1)
}

/// The number inside the portal's answer, however many variants wrap it.
#[cfg(all(unix, not(target_os = "macos")))]
fn color_scheme_of(value: &zbus::zvariant::Value<'_>) -> Option<u32> {
    match value {
        zbus::zvariant::Value::U32(n) => Some(*n),
        zbus::zvariant::Value::Value(inner) => color_scheme_of(inner),
        _ => None,
    }
}

/// Apply theme, font and zoom. Call when settings change (not every frame).
pub fn apply(ctx: &egui::Context, s: &AppSettings) {
    let mut fonts = FontDefinitions::default();
    let mut title_family = fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    if s.system_font
        && let Some((font, _)) = system_ui_font(400)
    {
        fonts.font_data.insert("ui".into(), Arc::new(font));
        // egui's own fonts stay as fallbacks for the icons.
        fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "ui".into());
        title_family.insert(0, "ui".into());
    }
    // Aero's headings are bold.
    if s.theme == Theme::FrutigerAero
        && let Some((font, _)) = system_ui_font(700)
    {
        fonts.font_data.insert("title".into(), Arc::new(font));
        title_family.insert(0, "title".into());
    }
    // Icons and emoji come from Windows' own fonts. Through egui's automatic fallback
    // they sit above the text, so they are added here with a vertical correction.
    // Segoe UI Emoji keeps its colors; Segoe UI Symbol has the rest (⟳ ⧉). On a Mac and
    // on Linux these files don't exist, and eframe's fallback finds the system's own
    // (Apple Color Emoji, Noto Color Emoji, DejaVu Sans…).
    for (name, file, tweak) in [("emoji", "seguiemj.ttf", icon_tweak()), ("symbols", "seguisym.ttf", symbol_tweak())] {
        if let Some(bytes) = system_font(file) {
            fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes).tweak(tweak)));
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push(name.into());
            }
            title_family.push(name.into());
        }
    }
    // Always defined: headings use it.
    fonts.families.insert(FontFamily::Name("title".into()), title_family);
    ctx.set_fonts(fonts);

    let plain = |v: Visuals| Style { visuals: v, ..Default::default() };
    let skinned = |st: Style| {
        ctx.set_style_of(egui::Theme::Light, legible(st, Palette::for_theme(s.theme, false)));
        ctx.set_style_of(egui::Theme::Dark, legible(plain(Visuals::dark()), Palette::DARK));
        ctx.set_theme(egui::ThemePreference::Light);
    };
    match s.theme {
        Theme::FrutigerAero => {
            let mut st = plain(aero_visuals());
            st.spacing.button_padding = vec2(8.0, 3.0);
            st.spacing.item_spacing = vec2(8.0, 4.0);
            skinned(st);
        }
        other => {
            ctx.set_style_of(egui::Theme::Light, legible(plain(Visuals::light()), Palette::LIGHT));
            ctx.set_style_of(egui::Theme::Dark, legible(plain(Visuals::dark()), Palette::DARK));
            ctx.set_theme(match other {
                Theme::Light => egui::ThemePreference::Light,
                Theme::Dark => egui::ThemePreference::Dark,
                _ => egui::ThemePreference::System,
            });
        }
    }
    ctx.set_zoom_factor(s.zoom);
}

/// Font files read so far (None: not on this computer).
type FontCache = Mutex<HashMap<&'static str, Option<&'static [u8]>>>;

/// A font from C:\Windows\Fonts, read once and kept for the whole run. `None` on other
/// systems.
fn system_font(file: &'static str) -> Option<&'static [u8]> {
    static FONTS: OnceLock<FontCache> = OnceLock::new();
    let mut fonts = FONTS.get_or_init(Default::default).lock().ok()?;
    *fonts.entry(file).or_insert_with(|| {
        std::fs::read(fonts_dir().join(file)).ok().map(|b| -> &'static [u8] { Box::leak(b.into_boxed_slice()) })
    })
}

/// Vertical correction of the icon fonts: measured on screen, icons sat 2-3 px above
/// the middle of the capitals at the normal text size; 0.15 of the font size centers
/// them (it scales with the text, and egui snaps it to whole pixels).
fn icon_tweak() -> egui::FontTweak {
    egui::FontTweak { y_offset_factor: 0.15, ..Default::default() }
}

/// Segoe UI Symbol's glyphs (⟳ ⧉) are math-sized: small and on the baseline. Measured
/// on screen, 1.3x with a slight lift makes them as tall as the capitals, centered.
fn symbol_tweak() -> egui::FontTweak {
    egui::FontTweak { scale: 1.3, y_offset_factor: -0.06, ..Default::default() }
}

// ---------------------------------------------------------------------------
// Backdrops
// ---------------------------------------------------------------------------

fn add_quad(mesh: &mut Mesh, tl: Pos2, tr: Pos2, br: Pos2, bl: Pos2, top: Color32, bottom: Color32) {
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(tl, top);
    mesh.colored_vertex(tr, top);
    mesh.colored_vertex(br, bottom);
    mesh.colored_vertex(bl, bottom);
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
}

/// Vertical gradient over the whole rect.
fn sky(mesh: &mut Mesh, rect: Rect, stops: &[(f32, Color32)]) {
    let at = |fx: f32, fy: f32| pos2(rect.left() + fx * rect.width(), rect.top() + fy * rect.height());
    for pair in stops.windows(2) {
        let ((y0, c0), (y1, c1)) = (pair[0], pair[1]);
        add_quad(mesh, at(0.0, y0), at(1.0, y0), at(1.0, y1), at(0.0, y1), c0, c1);
    }
}

/// Tiny deterministic random numbers (same picture every frame).
struct Lcg(u32);
impl Lcg {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.0 >> 8) as f32 / (1u32 << 24) as f32
    }
}

/// Aero: sky gradient, soft light waves, a hint of green, bubbles.
fn aero_backdrop(ctx: &egui::Context) {
    let rect = ctx.viewport_rect();
    let p = ctx.layer_painter(egui::LayerId::background());
    let (w, h) = (rect.width(), rect.height());
    let at = |fx: f32, fy: f32| pos2(rect.left() + fx * w, rect.top() + fy * h);

    let mut mesh = Mesh::default();
    sky(&mut mesh, rect, &[(0.0, rgb(0x1F6FC5)), (0.22, rgb(0x2F8BDB)), (0.55, rgb(0x6DBDF0)), (0.82, rgb(0xB9E3F8)), (1.0, rgb(0xDDF3EA))]);
    // A soft green glow along the bottom (grass), very Frutiger Aero.
    add_quad(&mut mesh, at(0.0, 0.84), at(1.0, 0.84), at(1.0, 1.0), at(0.0, 1.0), rgba(0x8FD16A, 0), rgba(0x7CC35A, 120));
    p.add(Shape::mesh(mesh));

    // Light waves: bands that fade from a bright edge to transparent.
    let waves = [(0.55, 34.0, 0.0, 70.0, 70u8), (0.63, 26.0, 1.7, 55.0, 55), (0.71, 40.0, 3.1, 80.0, 40)];
    for (y0, amp, phase, thick, alpha) in waves {
        let mut m = Mesh::default();
        let n = 64;
        let y = |fx: f32| rect.top() + y0 * h + amp * (fx * std::f32::consts::TAU * 1.15 + phase).sin();
        for i in 0..n {
            let (fa, fb) = (i as f32 / n as f32, (i + 1) as f32 / n as f32);
            let (xa, xb) = (rect.left() + fa * w, rect.left() + fb * w);
            let (ta, tb) = (y(fa), y(fb));
            let (ba, bb) = (ta + thick * (0.7 + 0.3 * (fa * 9.0).sin()), tb + thick * (0.7 + 0.3 * (fb * 9.0).sin()));
            add_quad(&mut m, pos2(xa, ta), pos2(xb, tb), pos2(xb, bb), pos2(xa, ba), rgba(0xFFFFFF, alpha), rgba(0xFFFFFF, 0));
        }
        p.add(Shape::mesh(m));
    }

    let mut rng = Lcg(0x5EED_A3E0);
    for _ in 0..18 {
        let c = at(rng.next(), 0.12 + rng.next() * 0.85);
        let r = 8.0 + rng.next() * 42.0;
        p.circle_filled(c, r, rgba(0xFFFFFF, 20));
        p.circle_stroke(c, r, Stroke::new(1.2, rgba(0xFFFFFF, 115)));
        p.circle_filled(c + vec2(-r * 0.36, -r * 0.42), r * 0.26, rgba(0xFFFFFF, 95));
        p.circle_filled(c + vec2(r * 0.42, r * 0.45), r * 0.08, rgba(0xFFFFFF, 130));
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui;

    /// How tall the window is with `rows` lines in it on a 1400×1000 screen, once egui has
    /// sized it (a new window takes a frame or two).
    fn window_height(rows: usize) -> f32 {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1400.0, 1000.0));
        let mut height = None;
        for _ in 0..4 {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut open = true;
                super::window(ui.ctx(), None, "Accounts", &mut open, 760.0, |ui| {
                    for i in 0..rows {
                        ui.label(format!("account {i}"));
                    }
                });
            });
            // No renderer here to take the font texture.
            out.textures_delta.clear();
            let tree = out.platform_output.accesskit_update.expect("accessibility is on");
            // The dialog, not the tree's root (also a window). The first frame only measures,
            // with no bounds yet.
            let dialog = tree.nodes.iter().find(|(_, n)| n.role() == egui::accesskit::Role::Window && n.label() == Some("Accounts"));
            if let Some(b) = dialog.and_then(|(_, w)| w.bounds()) {
                height = Some((b.y1 - b.y0) as f32);
            }
        }
        height.expect("the window was drawn")
    }

    /// A window is as tall as what it shows, up to the editor's window: a long list (the
    /// accounts) shows whole while it fits, a short dialog stays short, and only what is
    /// taller than the screen scrolls.
    #[test]
    fn windows_are_as_tall_as_what_they_show() {
        let few = window_height(3);
        let many = window_height(40);
        let too_many = window_height(500);
        assert!(few < 150.0, "a short window stays short: {few}");
        assert!(many > 640.0 && many < 984.0, "40 lines fit on the screen, so all show: {many}");
        assert!(too_many > 950.0 && too_many <= 984.5, "the window stops at the editor's height and scrolls: {too_many}");
    }
}
