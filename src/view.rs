//! What the tables show: the column catalog per level, cell values, sorting, the
//! filter syntax, the order/filter of the account tree, and the saved view settings.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::edit::{self, TextLayout, TextSlot};
use crate::model::{self, Entity, Kind, SOURCE_CREATIVE, Workspace, is_temp_id, money_is_zero};

// ---------------------------------------------------------------------------
// Columns
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
pub struct ColumnDef {
    pub id: &'static str,
    pub title: &'static str,
    pub width: f32,
    pub help: &'static str,
}

const fn c(id: &'static str, title: &'static str, width: f32, help: &'static str) -> ColumnDef {
    ColumnDef { id, title, width, help }
}

static CAMPAIGN_COLUMNS: &[ColumnDef] = &[
    c("name", "Name", 300.0, ""),
    c("status", "Status", 100.0, "Your on/off setting"),
    c("delivery", "Delivery", 130.0, "Effective status on Meta"),
    c("objective", "Objective", 160.0, ""),
    c("budget", "Budget", 110.0, "Daily or lifetime budget"),
    c("budget_level", "Budget level", 110.0, "Campaign budget (Advantage+/CBO) or ad set budgets"),
    c("bid_strategy", "Bid strategy", 170.0, ""),
    c("spend_cap", "Spend cap", 100.0, ""),
    c("buying_type", "Buying type", 90.0, ""),
    c("special_ad_categories", "Special categories", 140.0, ""),
    c("start", "Start", 140.0, ""),
    c("stop", "End", 140.0, ""),
    c("adsets", "Ad sets", 70.0, "Number of ad sets downloaded"),
    c("ads", "Ads", 60.0, "Number of ads downloaded"),
    c("created", "Created", 140.0, ""),
    c("updated", "Updated", 140.0, ""),
    c("changes", "Pending changes", 170.0, "Fields you changed that are not uploaded yet"),
    c("error", "Last error", 220.0, "Error from the last check or push"),
    c("id", "ID", 160.0, ""),
];

static ADSET_COLUMNS: &[ColumnDef] = &[
    c("name", "Name", 300.0, ""),
    c("status", "Status", 100.0, "Your on/off setting"),
    c("delivery", "Delivery", 130.0, "Effective status on Meta"),
    c("campaign", "Campaign", 220.0, ""),
    c("budget", "Budget", 110.0, "Daily or lifetime budget"),
    c("bid_strategy", "Bid strategy", 170.0, ""),
    c("bid_amount", "Bid / cost cap", 100.0, ""),
    c("optimization_goal", "Optimization", 170.0, ""),
    c("event", "Conversion event", 140.0, "What the ad set optimizes for: a standard event, a custom event or a custom conversion"),
    c("pixel", "Pixel / page", 150.0, "The pixel (by name) or the page the ad set promotes"),
    c("billing_event", "Billing", 110.0, ""),
    c("destination", "Destination", 120.0, ""),
    c("locations", "Locations", 170.0, "Countries, regions and cities in the targeting"),
    c("age", "Age", 70.0, ""),
    c("gender", "Gender", 80.0, ""),
    c("advantage", "Advantage+ audience", 100.0, ""),
    c("placements", "Placements", 170.0, "Automatic, or the platforms chosen"),
    c("audiences", "Custom audiences", 120.0, "Included / excluded"),
    c("attribution", "Attribution", 150.0, ""),
    c("dynamic", "Dynamic creative", 80.0, ""),
    c("start", "Start", 140.0, ""),
    c("end", "End", 140.0, ""),
    c("ads", "Ads", 60.0, "Number of ads downloaded"),
    c("created", "Created", 140.0, ""),
    c("updated", "Updated", 140.0, ""),
    c("changes", "Pending changes", 170.0, "Fields you changed that are not uploaded yet"),
    c("error", "Last error", 220.0, "Error from the last check or push"),
    c("id", "ID", 160.0, ""),
];

static AD_COLUMNS: &[ColumnDef] = &[
    c("name", "Name", 300.0, ""),
    c("preview", "Preview", 48.0, "Thumbnail of the ad's creative"),
    c("status", "Status", 100.0, "Your on/off setting"),
    c("delivery", "Delivery", 130.0, "Effective status on Meta"),
    c("campaign", "Campaign", 220.0, ""),
    c("adset", "Ad set", 220.0, ""),
    c("creative", "Creative name", 240.0, "Meta's name for the ad's creative (Ads Manager does not show it)"),
    c("creative_id", "Creative ID", 150.0, ""),
    c("format", "Format", 120.0, "Single image or video, carousel, flexible…"),
    c("primary_text", "Primary text", 300.0, ""),
    c("headline", "Headline", 200.0, ""),
    c("description", "Description", 200.0, ""),
    c("link", "Website URL", 230.0, ""),
    c("cta", "Call to action", 120.0, ""),
    c("url_tags", "URL parameters", 230.0, ""),
    c("media", "Media", 60.0, "Images and videos in the ad"),
    c("enhancements", "Enhancements on", 100.0, "Advantage+ creative features turned on"),
    c("page", "Page", 150.0, "Facebook page the ad runs as"),
    c("instagram", "Instagram account", 160.0, "Instagram account the ad runs as"),
    c("conversion_domain", "Conversion domain", 150.0, ""),
    c("review", "Review feedback", 240.0, "Why Meta rejected or limited the ad"),
    c("created", "Created", 140.0, ""),
    c("updated", "Updated", 140.0, ""),
    c("changes", "Pending changes", 170.0, "Fields you changed that are not uploaded yet"),
    c("error", "Last error", 220.0, "Error from the last check or push"),
    c("id", "ID", 160.0, ""),
];

/// The numbers of Analytics mode, from Meta's insights (`insights::cell` gives their
/// values). Their ids start with "m_".
static METRIC_COLUMNS: &[ColumnDef] = &[
    c("m_spend", "Amount spent", 110.0, "What Meta charged in the period, without taxes"),
    c("m_results", "Results", 170.0, "What the ad set optimizes for, counted as Ads Manager counts it (with the ad set's attribution setting)"),
    c("m_cpr", "Cost per result", 110.0, "Amount spent ÷ results (per 1,000 people when the result is reach). — : spent with no result"),
    c("m_impressions", "Impressions", 100.0, ""),
    c("m_reach", "Reach", 90.0, "People who saw the ads at least once. Each counts once, so reach does not add up across rows"),
    c("m_frequency", "Frequency", 80.0, "Impressions per person reached"),
    c("m_cpm", "CPM", 90.0, "Cost per 1,000 impressions"),
    c("m_link_clicks", "Link clicks", 90.0, ""),
    c("m_ctr_link", "CTR (link)", 80.0, "Link clicks per impression"),
    c("m_cpc_link", "CPC (link)", 90.0, "Cost per link click"),
    c("m_clicks", "Clicks (all)", 90.0, "Every click: links, reactions, the profile, \"see more\"…"),
    c("m_ctr", "CTR (all)", 80.0, "Clicks (all) per impression"),
    c("m_cpc", "CPC (all)", 90.0, "Cost per click (all)"),
    c("m_lpv", "Landing page views", 110.0, "Link clicks after which the page loaded"),
    c("m_cost_lpv", "Cost per landing page view", 120.0, ""),
    c("m_leads", "Leads", 80.0, "Meta's count of leads (its forms and the website's)"),
    c("m_cpl", "Cost per lead", 100.0, ""),
    c("m_checkouts", "Checkouts initiated", 110.0, ""),
    c("m_purchases", "Purchases", 90.0, "Purchases Meta attributes to the ads (its `purchase`; never added to the pixel's own count of the same sales)"),
    c("m_cost_purchase", "Cost per purchase", 110.0, ""),
    c("m_revenue", "Purchase value", 110.0, "What those purchases were worth"),
    c("m_roas", "ROAS", 70.0, "Purchase value ÷ amount spent"),
    c("m_video_plays", "3-second video plays", 120.0, ""),
    c("m_hook", "Hook rate", 80.0, "3-second video plays per impression"),
    c("m_thruplays", "ThruPlays", 90.0, "Video plays to the end, or of at least 15 seconds"),
    c("m_engagement", "Post engagements", 110.0, ""),
    c("m_messages", "Conversations started", 130.0, "Messaging conversations started"),
    c("m_quality", "Quality ranking", 150.0, "The ad's quality against ads competing for the same people (from 500 impressions on)"),
    c("m_engagement_rank", "Engagement rate ranking", 150.0, "Its expected engagement against those ads"),
    c("m_conversion_rank", "Conversion rate ranking", 150.0, "Its expected conversion rate against those ads"),
];

pub fn catalog(kind: Kind) -> &'static [ColumnDef] {
    match kind {
        Kind::Campaign => CAMPAIGN_COLUMNS,
        Kind::AdSet => ADSET_COLUMNS,
        Kind::Ad => AD_COLUMNS,
        // Not a level of its own: a creative is shown as part of its ad.
        Kind::Creative => &[],
    }
}

/// The numbers a level can show (rankings are only for ads).
pub fn metric_catalog(kind: Kind) -> impl Iterator<Item = &'static ColumnDef> {
    let ads = kind == Kind::Ad;
    METRIC_COLUMNS.iter().filter(move |c| ads || (!c.id.ends_with("_rank") && c.id != "m_quality")).filter(move |_| kind != Kind::Creative)
}

/// A column of the level: a setting or a number.
pub fn column(kind: Kind, id: &str) -> Option<&'static ColumnDef> {
    if crate::insights::is_metric(id) {
        return metric_catalog(kind).find(|c| c.id == id);
    }
    catalog(kind).iter().find(|c| c.id == id)
}

pub fn default_columns(kind: Kind) -> Vec<String> {
    let ids: &[&str] = match kind {
        Kind::Campaign => &["name", "status", "delivery", "objective", "budget", "bid_strategy", "adsets", "id"],
        Kind::AdSet => &["name", "status", "delivery", "budget", "optimization_goal", "locations", "age", "campaign", "id"],
        Kind::Ad => &["preview", "name", "status", "delivery", "primary_text", "headline", "adset", "id"],
        Kind::Creative => &[],
    };
    ids.iter().map(|s| s.to_string()).collect()
}

// ---------------------------------------------------------------------------
// Cells
// ---------------------------------------------------------------------------

/// Counts that several columns need, computed once per change.
#[derive(Default)]
pub struct Stats {
    pub children: HashMap<String, usize>,
    pub ads_in_campaign: HashMap<String, usize>,
    /// Pending changes inside each campaign and ad set (its ad sets and ads).
    pub inside: HashMap<String, Inside>,
}

/// Ad sets and ads with pending changes inside a campaign or an ad set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Inside {
    pub adsets: usize,
    pub ads: usize,
}

impl Inside {
    /// "Changes inside: 1 ad set, 2 ads".
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        for (n, one, many) in [(self.adsets, "ad set", "ad sets"), (self.ads, "ad", "ads")] {
            if n > 0 {
                parts.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        }
        format!("Changes inside: {}", parts.join(", "))
    }
}

impl Stats {
    pub fn compute(ws: &Workspace) -> Self {
        let mut st = Stats::default();
        for e in ws.entities.values() {
            // Creatives are part of their ads: an ad whose content changed is changed.
            if e.kind != Kind::Creative && e.is_modified() {
                match e.kind {
                    Kind::AdSet => {
                        if let Some(c) = e.parent_id() {
                            st.inside.entry(c.to_string()).or_default().adsets += 1;
                        }
                    }
                    Kind::Ad => {
                        if let Some(s) = e.parent_id() {
                            st.inside.entry(s.to_string()).or_default().ads += 1;
                        }
                        if let Some(c) = ws.campaign_of(e) {
                            st.inside.entry(c.to_string()).or_default().ads += 1;
                        }
                    }
                    _ => {}
                }
            }
            if e.is_deleted() {
                continue;
            }
            if let Some(p) = e.parent_id() {
                *st.children.entry(p.to_string()).or_default() += 1;
            }
            if e.kind == Kind::Ad
                && let Some(c) = ws.campaign_of(e)
            {
                *st.ads_in_campaign.entry(c.to_string()).or_default() += 1;
            }
        }
        st
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SortKey {
    Empty,
    Num(f64),
    Text(String),
}

#[derive(Clone, Debug)]
pub struct Cell {
    pub text: String,
    pub sort: SortKey,
    /// The value differs from what is on Meta.
    pub changed: bool,
}

impl Cell {
    fn text(text: impl Into<String>, changed: bool) -> Cell {
        let text: String = text.into();
        let sort = if text.is_empty() { SortKey::Empty } else { SortKey::Text(text.to_lowercase()) };
        Cell { text, sort, changed }
    }

    fn num(text: impl Into<String>, n: Option<f64>, changed: bool) -> Cell {
        let text: String = text.into();
        Cell { text, sort: n.map(SortKey::Num).unwrap_or(SortKey::Empty), changed }
    }
}

fn changed(e: &Entity, key: &str) -> bool {
    !e.is_new() && e.field_changed(key)
}

fn plain(ws: &Workspace, e: &Entity, key: &str) -> Cell {
    Cell::text(edit::display_value(ws, e.kind, key, e.get(key), 500), changed(e, key))
}

fn money_cell(ws: &Workspace, e: &Entity, key: &str) -> Cell {
    let v = e.get(key);
    if money_is_zero(v) {
        return Cell::num("", None, changed(e, key));
    }
    let minor = match v {
        Some(Value::String(s)) => s.parse::<f64>().ok(),
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    };
    let units = minor.map(|m| m / ws.currency_offset() as f64);
    Cell::num(ws.money_to_display(v), units, changed(e, key))
}

fn time_cell(e: &Entity, key: &str) -> Cell {
    let raw = e.str(key);
    // "2026-10-21T18:11:04-0300" -> "2026-10-21 18:11" on this computer's clock.
    let (text, sort) = match crate::times::parse(raw) {
        Some(t) => (crate::times::short_text(raw), SortKey::Num(t.timestamp() as f64)),
        None if raw.is_empty() => (String::new(), SortKey::Empty),
        None => (raw.to_string(), SortKey::Text(raw.to_string())),
    };
    Cell { text, sort, changed: changed(e, key) }
}

fn count_cell(n: usize) -> Cell {
    Cell::num(n.to_string(), Some(n as f64), false)
}

fn name_of(ws: &Workspace, id: Option<&str>) -> String {
    id.map(|i| ws.display_name(i)).unwrap_or_default()
}

fn pointer_str(e: &Entity, key: &str, ptr: &str) -> String {
    match e.get(key).and_then(|v| v.pointer(ptr)) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn locations(e: &Entity) -> String {
    let Some(geo) = e.get("targeting").and_then(|t| t.get("geo_locations")) else { return String::new() };
    let mut parts: Vec<String> = Vec::new();
    if let Some(cs) = geo.get("countries").and_then(Value::as_array) {
        parts.extend(cs.iter().filter_map(Value::as_str).map(str::to_string));
    }
    for (key, label) in [("regions", "region"), ("cities", "city"), ("zips", "ZIP"), ("custom_locations", "pin"), ("geo_markets", "market")] {
        if let Some(list) = geo.get(key).and_then(Value::as_array) {
            if list.len() == 1 {
                let n = list[0].get("name").and_then(Value::as_str).unwrap_or(label);
                parts.push(n.to_string());
            } else if !list.is_empty() {
                parts.push(format!("{} {label}s", list.len()));
            }
        }
    }
    parts.join(", ")
}

fn creative_source<'a>(ws: &'a Workspace, e: &'a Entity) -> Option<&'a Entity> {
    match e.kind {
        Kind::Creative => Some(e),
        Kind::Ad => e.creative_id().and_then(|c| ws.get(c)),
        _ => None,
    }
}

/// An ad's content as it is on Meta, to mark changed cells: an edited ad has its own new
/// copy of the creative, so the comparison is with the creative it has there.
fn content_on_meta<'a>(ws: &'a Workspace, e: &Entity, cr: &'a Entity) -> Option<&'a model::Obj> {
    match e.kind {
        Kind::Ad if e.is_new() => None,
        Kind::Ad => edit::creative_on_meta(ws, e).and_then(|c| c.base.as_deref()),
        _ => cr.base.as_deref(),
    }
}

/// Whether a field of an ad's creative differs from what the ad has on Meta.
fn content_changed(ws: &Workspace, e: &Entity, cr: &Entity, key: &str) -> bool {
    content_on_meta(ws, e, cr).is_some_and(|was| !model::values_equal(cr.get(key), was.get(key)))
}

fn slot_cell(ws: &Workspace, e: &Entity, slot: TextSlot) -> Cell {
    let Some(cr) = creative_source(ws, e) else { return Cell::text("", false) };
    let values = edit::get_texts(&cr.local, slot);
    let was = content_on_meta(ws, e, cr).map(|b| edit::get_texts(b, slot));
    let mut text = values.first().cloned().unwrap_or_default().replace(['\n', '\r'], " ");
    if values.len() > 1 {
        text = format!("{text}  (+{} more)", values.len() - 1);
    }
    Cell::text(text, was.is_some_and(|w| values != w))
}

fn format_label(cr: &Entity) -> &'static str {
    match edit::text_layout(&cr.local) {
        TextLayout::AssetFeed => "Flexible",
        TextLayout::LinkData => "Single image/link",
        TextLayout::VideoData => "Single video",
        TextLayout::None => {
            if cr.get("object_story_id").is_some() || cr.get("source_instagram_media_id").is_some() {
                "Existing post"
            } else {
                ""
            }
        }
    }
}

/// The value of one column for one entity.
pub fn cell(ws: &Workspace, st: &Stats, e: &Entity, col: &str) -> Cell {
    match col {
        "name" => Cell::text(e.name(), changed(e, "name")),
        "id" => Cell::text(e.id.clone(), false),
        "status" => Cell::text(e.status(), changed(e, "status")),
        "delivery" => Cell::text(e.str("effective_status"), false),
        "objective" | "bid_strategy" | "buying_type" | "optimization_goal" | "billing_event" | "conversion_domain"
        | "object_type" => plain(ws, e, col),
        "url_tags" => match e.kind {
            Kind::Ad => match creative_source(ws, e) {
                Some(cr) => Cell { changed: content_changed(ws, e, cr, "url_tags"), ..plain(ws, cr, "url_tags") },
                None => Cell::text("", false),
            },
            _ => plain(ws, e, "url_tags"),
        },
        "destination" => plain(ws, e, "destination_type"),
        "special_ad_categories" => {
            let v = e.get("special_ad_categories").and_then(Value::as_array).map(|a| {
                a.iter().filter_map(Value::as_str).filter(|s| *s != "NONE").collect::<Vec<_>>().join(", ")
            });
            Cell::text(v.unwrap_or_default(), changed(e, "special_ad_categories"))
        }
        "budget" => match edit::budget_key(e) {
            Some(k) => {
                let mut cl = money_cell(ws, e, k);
                cl.text = format!("{}{}", cl.text, if k == "lifetime_budget" { " total" } else { "/day" });
                cl
            }
            None => Cell { changed: changed(e, "daily_budget") || changed(e, "lifetime_budget"), ..Cell::num("", None, false) },
        },
        "budget_level" => {
            let cbo = edit::budget_key(e).is_some();
            Cell::text(if cbo { "Campaign" } else { "Ad set" }, false)
        }
        "spend_cap" | "bid_amount" => money_cell(ws, e, col),
        "start" => time_cell(e, "start_time"),
        "stop" => time_cell(e, "stop_time"),
        "end" => time_cell(e, "end_time"),
        "created" => time_cell(e, "created_time"),
        "updated" => time_cell(e, "updated_time"),
        "adsets" => count_cell(st.children.get(&e.id).copied().unwrap_or(0)),
        "ads" => count_cell(match e.kind {
            Kind::Campaign => st.ads_in_campaign.get(&e.id).copied().unwrap_or(0),
            Kind::AdSet => st.children.get(&e.id).copied().unwrap_or(0),
            Kind::Ad | Kind::Creative => 0,
        }),
        "campaign" => Cell::text(name_of(ws, ws.campaign_of(e)), false),
        "adset" => Cell::text(name_of(ws, e.get("adset_id").and_then(Value::as_str)), false),
        "creative" => Cell::text(name_of(ws, e.creative_id()), changed(e, "creative")),
        "creative_id" => Cell::text(e.creative_id().unwrap_or_default(), changed(e, "creative")),
        "event" => Cell::text(crate::conversion::event_text(e.get("promoted_object"), &ws.library), changed(e, "promoted_object")),
        "pixel" => {
            let v = match crate::conversion::pixel(e.get("promoted_object")) {
                Some(p) => ws.library.pixel_name(&p),
                None => pointer_str(e, "promoted_object", "/page_id"),
            };
            Cell::text(v, changed(e, "promoted_object"))
        }
        "locations" => Cell::text(locations(e), changed(e, "targeting")),
        "age" => {
            let t = e.get("targeting");
            let min = t.and_then(|t| t.get("age_min")).and_then(Value::as_i64);
            let max = t.and_then(|t| t.get("age_max")).and_then(Value::as_i64);
            let text = match (min, max) {
                (Some(a), Some(b)) => format!("{a}-{b}"),
                (Some(a), None) => format!("{a}+"),
                (None, Some(b)) => format!("-{b}"),
                _ => String::new(),
            };
            Cell::num(text, min.map(|m| m as f64), changed(e, "targeting"))
        }
        "gender" => {
            let g: Vec<i64> = e
                .get("targeting")
                .and_then(|t| t.get("genders"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_i64).collect())
                .unwrap_or_default();
            let text = match g.as_slice() {
                [1] => "Men",
                [2] => "Women",
                _ if e.get("targeting").is_some() => "All",
                _ => "",
            };
            Cell::text(text, changed(e, "targeting"))
        }
        "advantage" => {
            let v = e.get("targeting").and_then(|t| t.pointer("/targeting_automation/advantage_audience")).and_then(Value::as_i64);
            Cell::text(
                match v {
                    Some(1) => "On",
                    Some(_) => "Off",
                    None if e.get("targeting").is_some() => "Off",
                    None => "",
                },
                changed(e, "targeting"),
            )
        }
        "placements" => {
            let t = e.get("targeting");
            let text = match t.and_then(|t| t.get("publisher_platforms")).and_then(Value::as_array) {
                Some(p) => p.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
                None if t.is_some() => "Automatic".to_string(),
                None => String::new(),
            };
            Cell::text(text, changed(e, "targeting"))
        }
        "audiences" => {
            let n = |k: &str| e.get("targeting").and_then(|t| t.get(k)).and_then(Value::as_array).map_or(0, Vec::len);
            let (inc, exc) = (n("custom_audiences"), n("excluded_custom_audiences"));
            let text = if inc + exc == 0 { String::new() } else { format!("{inc} / {exc}") };
            Cell::num(text, Some(inc as f64), changed(e, "targeting"))
        }
        "attribution" => {
            let text = e
                .get("attribution_spec")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .map(|s| {
                            let kind = match s.get("event_type").and_then(Value::as_str) {
                                Some("CLICK_THROUGH") => "click",
                                Some("VIEW_THROUGH") => "view",
                                Some("ENGAGED_VIDEO_VIEW") => "engaged view",
                                Some(o) => o,
                                None => "?",
                            };
                            format!("{}d {kind}", s.get("window_days").and_then(Value::as_i64).unwrap_or(0))
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            Cell::text(text, changed(e, "attribution_spec"))
        }
        "dynamic" => Cell::text(
            match e.get("is_dynamic_creative").and_then(Value::as_bool) {
                Some(true) => "Yes",
                Some(false) => "No",
                None => "",
            },
            false,
        ),
        "primary_text" => slot_cell(ws, e, TextSlot::PrimaryText),
        "headline" => slot_cell(ws, e, TextSlot::Headline),
        "description" => slot_cell(ws, e, TextSlot::Description),
        "link" => slot_cell(ws, e, TextSlot::Link),
        "cta" => slot_cell(ws, e, TextSlot::CallToAction),
        "format" => Cell::text(creative_source(ws, e).map(format_label).unwrap_or(""), false),
        "media" => {
            let n = creative_source(ws, e).map_or(0, |cr| {
                cr.get("asset_feed_spec")
                    .map(|a| {
                        ["images", "videos"].iter().map(|k| a.get(*k).and_then(Value::as_array).map_or(0, Vec::len)).sum::<usize>()
                    })
                    .unwrap_or_else(|| if cr.get("object_story_spec").is_some() { 1 } else { 0 })
            });
            count_cell(n)
        }
        "enhancements" => {
            let cr = creative_source(ws, e);
            let n = cr
                .and_then(|cr| cr.get("degrees_of_freedom_spec"))
                .and_then(|d| d.get("creative_features_spec"))
                .and_then(Value::as_object)
                .map(|m| m.values().filter(|v| v.get("enroll_status").and_then(Value::as_str) == Some("OPT_IN")).count());
            let changed = cr.is_some_and(|cr| content_changed(ws, e, cr, "degrees_of_freedom_spec"));
            Cell::num(n.map(|n| n.to_string()).unwrap_or_default(), n.map(|n| n as f64), changed)
        }
        "page" => {
            let id = creative_source(ws, e).map(|cr| pointer_str(cr, "object_story_spec", "/page_id")).unwrap_or_default();
            Cell::text(ws.pages.get(&id).filter(|n| !n.is_empty()).cloned().unwrap_or(id), false)
        }
        "instagram" => {
            let v = creative_source(ws, e).and_then(|cr| model::creative_instagram_id(&cr.local)).unwrap_or_default();
            let shown = match ws.instagram.get(&v).filter(|n| !n.is_empty()) {
                Some(name) => format!("@{name}"),
                None => v,
            };
            Cell::text(shown, false)
        }
        "review" => Cell::text(model::short_value(e.get("ad_review_feedback"), 300), false),
        "changes" => {
            let keys = edit::change_list(ws, e);
            let text = if e.is_new() { "new".to_string() } else { keys.join(", ") };
            Cell::num(text, Some(if e.is_new() { 1000.0 } else { keys.len() as f64 }), false)
        }
        "error" => Cell::text(e.error.clone().unwrap_or_default(), false),
        _ => Cell::text("", false),
    }
}

// ---------------------------------------------------------------------------
// Preview media
// ---------------------------------------------------------------------------

/// How to get a fresh link when a stored one has expired.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refresh {
    None,
    /// Creative thumbnail at a given size.
    Creative(String, u32),
    Video(String),
    /// (ad account, image hash)
    ImageHash(String, String),
    /// A Facebook page's profile picture.
    Page(String),
    /// An Instagram account's profile picture.
    Instagram(String),
}

/// One image or video thumbnail to show.
#[derive(Clone, Debug)]
pub struct Media {
    /// Stable cache key (does not change when Meta re-signs the link).
    pub key: String,
    pub urls: Vec<String>,
    pub refresh: Refresh,
    pub video: bool,
}

/// The creative a local copy was made from (its thumbnail is the same).
fn server_creative_id(cr: &Entity) -> Option<String> {
    if !is_temp_id(&cr.id) {
        return Some(cr.id.clone());
    }
    cr.local.get(SOURCE_CREATIVE).and_then(Value::as_str).filter(|s| !is_temp_id(s)).map(str::to_string)
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str().map(str::to_string).or_else(|| x.as_i64().map(|n| n.to_string())))
}

/// Small thumbnail for table rows: Meta's creative thumbnail.
pub fn table_thumb(cr: &Entity) -> Option<Media> {
    let id = server_creative_id(cr)?;
    let urls: Vec<String> = cr.get("thumbnail_url").and_then(Value::as_str).map(|u| vec![u.to_string()]).unwrap_or_default();
    Some(Media { key: format!("cr-{id}"), urls, refresh: Refresh::Creative(id, 128), video: false })
}

/// Every image and video of a creative, in the order an ad shows them.
/// The thumbnail of an image or video picked for an ad.
pub fn media_of(ws: &Workspace, m: &crate::media::MediaRef) -> Media {
    match m {
        crate::media::MediaRef::Image { hash } => {
            let urls = ws
                .images
                .get(hash)
                .map(|i| [i.url.clone(), i.permalink_url.clone()].into_iter().filter(|u| !u.is_empty()).collect())
                .unwrap_or_default();
            Media { key: format!("img-{hash}"), urls, refresh: Refresh::ImageHash(ws.account.id.clone(), hash.clone()), video: false }
        }
        crate::media::MediaRef::Video { id, thumbnail } => Media {
            key: format!("vid-{id}"),
            urls: [thumbnail.clone()].into_iter().filter(|u| !u.is_empty()).collect(),
            refresh: Refresh::Video(id.clone()),
            video: true,
        },
    }
}

pub fn creative_media(ws: &Workspace, cr: &Entity) -> Vec<Media> {
    let act = ws.account.id.clone();
    let mut out: Vec<Media> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push = |m: Media| {
        if seen.insert(m.key.clone()) {
            out.push(m);
        }
    };
    let image = |hash: &str| -> Media {
        let urls = ws
            .images
            .get(hash)
            .map(|i| [i.url.clone(), i.permalink_url.clone()].into_iter().filter(|u| !u.is_empty()).collect())
            .unwrap_or_default();
        Media { key: format!("img-{hash}"), urls, refresh: Refresh::ImageHash(act.clone(), hash.to_string()), video: false }
    };
    let video = |vid: &str, thumb: Option<String>| -> Media {
        Media { key: format!("vid-{vid}"), urls: thumb.into_iter().collect(), refresh: Refresh::Video(vid.to_string()), video: true }
    };
    let picture = |url: &str| -> Media {
        let stable = url.split('?').next().unwrap_or(url);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(stable, &mut h);
        Media { key: format!("pic-{:x}", std::hash::Hasher::finish(&h)), urls: vec![url.to_string()], refresh: Refresh::None, video: false }
    };
    let card = |v: &Value, push: &mut dyn FnMut(Media)| {
        if let Some(vid) = str_of(v, "video_id") {
            push(video(&vid, str_of(v, "image_url").or_else(|| str_of(v, "thumbnail_url"))));
        } else if let Some(h) = str_of(v, "image_hash") {
            push(image(&h));
        } else if let Some(u) = str_of(v, "picture") {
            push(picture(&u));
        }
    };

    if let Some(afs) = cr.get("asset_feed_spec") {
        for v in afs.get("videos").and_then(Value::as_array).into_iter().flatten() {
            if let Some(vid) = str_of(v, "video_id") {
                push(video(&vid, str_of(v, "thumbnail_url")));
            }
        }
        for i in afs.get("images").and_then(Value::as_array).into_iter().flatten() {
            if let Some(h) = str_of(i, "hash") {
                push(image(&h));
            } else if let Some(u) = str_of(i, "url") {
                push(picture(&u));
            }
        }
    }
    if let Some(oss) = cr.get("object_story_spec") {
        if let Some(ld) = oss.get("link_data") {
            let cards = ld.get("child_attachments").and_then(Value::as_array);
            match cards {
                Some(cards) if !cards.is_empty() => cards.iter().for_each(|c| card(c, &mut push)),
                _ => card(ld, &mut push),
            }
        }
        if let Some(vd) = oss.get("video_data") {
            card(vd, &mut push);
        }
        if let Some(pd) = oss.get("photo_data") {
            if let Some(h) = str_of(pd, "image_hash") {
                push(image(&h));
            } else if let Some(u) = str_of(pd, "url") {
                push(picture(&u));
            }
        }
    }
    if out.is_empty() {
        // Existing posts, catalogs…: Meta's thumbnail of the creative.
        if let Some(id) = server_creative_id(cr) {
            let urls = cr.get("thumbnail_url").and_then(Value::as_str).map(|u| vec![u.to_string()]).unwrap_or_default();
            out.push(Media { key: format!("crbig-{id}"), urls, refresh: Refresh::Creative(id, 600), video: false });
        }
    }
    out
}

/// Page name for the preview header.
/// Who an ad runs as, on Facebook (its page) or on Instagram (its Instagram account, or
/// the page when it has none, as Meta does): the name to show and the profile picture.
pub fn identity(ws: &Workspace, cr: &Entity, instagram: bool) -> (String, Option<Media>) {
    // The link Meta gave with the names is tried first: no Graph call while it works.
    let picture = |id: &str, key: String, refresh: Refresh| Media {
        key,
        urls: ws.avatars.get(id).cloned().into_iter().collect(),
        refresh,
        video: false,
    };
    if instagram && let Some(ig) = model::creative_instagram_id(&cr.local) {
        let name = ws.instagram.get(&ig).filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| ig.clone());
        return (name, Some(picture(&ig, format!("ig-{ig}"), Refresh::Instagram(ig.clone()))));
    }
    match model::creative_page_id(&cr.local) {
        Some(p) => {
            let name = ws.pages.get(&p).filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| format!("Page {p}"));
            (name, Some(picture(&p, format!("page-{p}"), Refresh::Page(p.clone()))))
        }
        None => ("No page".into(), None),
    }
}

// ---------------------------------------------------------------------------
// Sorting and filtering
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortSpec {
    pub column: String,
    pub ascending: bool,
}

/// Compare two keys; empty values always go last.
fn cmp_keys(a: &SortKey, b: &SortKey, ascending: bool) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match (a, b) {
        (SortKey::Empty, SortKey::Empty) => Equal,
        (SortKey::Empty, _) => Greater,
        (_, SortKey::Empty) => Less,
        _ => {
            let o = match (a, b) {
                (SortKey::Num(x), SortKey::Num(y)) => x.partial_cmp(y).unwrap_or(Equal),
                (SortKey::Text(x), SortKey::Text(y)) => x.cmp(y),
                (SortKey::Num(_), SortKey::Text(_)) => Less,
                (SortKey::Text(_), SortKey::Num(_)) => Greater,
                _ => Equal,
            };
            if ascending { o } else { o.reverse() }
        }
    }
}

/// Stable sort of entity ids by a column (ties keep Meta's order).
pub fn sort_ids(ws: &Workspace, st: &Stats, ids: &mut Vec<String>, sort: &SortSpec) {
    sort_ids_by(ids, sort.ascending, |id| ws.get(id).map(|e| cell(ws, st, e, &sort.column).sort).unwrap_or(SortKey::Empty));
}

/// Stable sort of ids by a key (empty keys last, ties keep the order they had).
pub fn sort_ids_by(ids: &mut Vec<String>, ascending: bool, key: impl Fn(&str) -> SortKey) {
    let mut keyed: Vec<(SortKey, String)> = ids.drain(..).map(|id| (key(&id), id)).collect();
    keyed.sort_by(|a, b| cmp_keys(&a.0, &b.0, ascending));
    ids.extend(keyed.into_iter().map(|(_, id)| id));
}

fn parse_number(s: &str) -> Option<f64> {
    let t = s.trim().trim_start_matches("R$").trim();
    let t = if t.contains(',') && !t.contains('.') { t.replace(',', ".") } else { t.replace(',', "") };
    t.parse().ok()
}

/// Column filter syntax (case-insensitive):
/// `text` contains · `!text` does not contain · `=text` exactly · `>50` `>=50` `<10` `<=10`
/// (numbers) · `empty` / `!empty` · `a|b` either one.
pub fn cell_matches(cell: &Cell, filter: &str) -> bool {
    let f = filter.trim();
    if f.is_empty() {
        return true;
    }
    let text = cell.text.to_lowercase();
    f.split('|').map(str::trim).filter(|t| !t.is_empty()).any(|term| {
        let term = term.to_lowercase();
        if term == "empty" {
            return text.is_empty();
        }
        if term == "!empty" {
            return !text.is_empty();
        }
        for (op, f_cmp) in [
            (">=", (|a: f64, b: f64| a >= b) as fn(f64, f64) -> bool),
            ("<=", |a, b| a <= b),
            (">", |a, b| a > b),
            ("<", |a, b| a < b),
        ] {
            if let Some(rest) = term.strip_prefix(op) {
                return match (&cell.sort, parse_number(rest)) {
                    (SortKey::Num(v), Some(n)) => f_cmp(*v, n),
                    _ => false,
                };
            }
        }
        if let Some(rest) = term.strip_prefix('!') {
            return !text.contains(rest.trim());
        }
        if let Some(rest) = term.strip_prefix('=') {
            let rest = rest.trim();
            return text == rest || matches!((&cell.sort, parse_number(rest)), (SortKey::Num(v), Some(n)) if (*v - n).abs() < 1e-9);
        }
        text.contains(&term)
    })
}

/// Quick filter above the table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RowShow {
    #[default]
    All,
    Active,
    NotActive,
    Issues,
    Changed,
    Errors,
}

impl RowShow {
    pub const ALL: [RowShow; 6] =
        [RowShow::All, RowShow::Active, RowShow::NotActive, RowShow::Issues, RowShow::Changed, RowShow::Errors];

    pub fn label(self) -> &'static str {
        match self {
            RowShow::All => "All",
            RowShow::Active => "Active (delivering)",
            RowShow::NotActive => "Not active",
            RowShow::Issues => "In review / with issues",
            RowShow::Changed => "With pending changes",
            RowShow::Errors => "With push/check errors",
        }
    }

    pub fn matches(self, e: &Entity) -> bool {
        match self {
            RowShow::All => true,
            RowShow::Active => is_active(e),
            RowShow::NotActive => !is_active(e),
            RowShow::Issues => {
                matches!(
                    e.str("effective_status"),
                    "DISAPPROVED" | "WITH_ISSUES" | "PENDING_REVIEW" | "IN_PROCESS" | "PENDING_BILLING_INFO" | "PREAPPROVED"
                ) || e.get("ad_review_feedback").is_some()
            }
            RowShow::Changed => e.is_modified(),
            RowShow::Errors => e.error.is_some(),
        }
    }
}

pub fn is_active(e: &Entity) -> bool {
    e.delivery() == "ACTIVE"
}

pub fn is_archived_or_deleted(e: &Entity) -> bool {
    matches!(e.delivery(), "DELETED" | "ARCHIVED") || e.is_deleted()
}

// ---------------------------------------------------------------------------
// Account tree (left panel)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TreeSort {
    #[default]
    Meta,
    NameAsc,
    NameDesc,
    ActiveFirst,
    Newest,
    Oldest,
    BudgetDesc,
    ChangedFirst,
}

impl TreeSort {
    pub const ALL: [TreeSort; 8] = [
        TreeSort::Meta,
        TreeSort::NameAsc,
        TreeSort::NameDesc,
        TreeSort::ActiveFirst,
        TreeSort::Newest,
        TreeSort::Oldest,
        TreeSort::BudgetDesc,
        TreeSort::ChangedFirst,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TreeSort::Meta => "Meta's order",
            TreeSort::NameAsc => "Name A→Z",
            TreeSort::NameDesc => "Name Z→A",
            TreeSort::ActiveFirst => "Active first",
            TreeSort::Newest => "Newest first",
            TreeSort::Oldest => "Oldest first",
            TreeSort::BudgetDesc => "Biggest budget first",
            TreeSort::ChangedFirst => "Pending changes first",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TreeShow {
    #[default]
    All,
    Active,
    NotArchived,
    Changed,
}

impl TreeShow {
    pub const ALL: [TreeShow; 4] = [TreeShow::All, TreeShow::Active, TreeShow::NotArchived, TreeShow::Changed];

    pub fn label(self) -> &'static str {
        match self {
            TreeShow::All => "All",
            TreeShow::Active => "Active only",
            TreeShow::NotArchived => "Hide archived & deleted",
            TreeShow::Changed => "With pending changes",
        }
    }

    fn matches(self, e: &Entity) -> bool {
        match self {
            TreeShow::All => true,
            TreeShow::Active => is_active(e),
            TreeShow::NotArchived => !is_archived_or_deleted(e),
            TreeShow::Changed => e.is_modified() || e.error.is_some(),
        }
    }
}

/// Order entities for the tree.
pub fn tree_sorted<'a>(ws: &Workspace, mut items: Vec<&'a Entity>, sort: TreeSort) -> Vec<&'a Entity> {
    let budget = |e: &Entity| -> f64 {
        edit::budget_key(e)
            .and_then(|k| e.get(k))
            .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64()))
            .unwrap_or(0.0)
    };
    match sort {
        TreeSort::Meta => {}
        TreeSort::NameAsc => items.sort_by_key(|e| e.name().to_lowercase()),
        TreeSort::NameDesc => items.sort_by_key(|e| std::cmp::Reverse(e.name().to_lowercase())),
        TreeSort::ActiveFirst => items.sort_by_key(|e| match e.delivery() {
            "ACTIVE" => 0,
            "ARCHIVED" | "DELETED" => 2,
            _ => 1,
        }),
        TreeSort::Newest => items.sort_by_key(|e| std::cmp::Reverse(e.str("created_time").to_string())),
        TreeSort::Oldest => items.sort_by_key(|e| {
            let t = e.str("created_time");
            // Local-only entities (no date) go last.
            if t.is_empty() { "9".to_string() } else { t.to_string() }
        }),
        TreeSort::BudgetDesc => items.sort_by(|a, b| budget(b).partial_cmp(&budget(a)).unwrap_or(std::cmp::Ordering::Equal)),
        TreeSort::ChangedFirst => items.sort_by_key(|e| !(e.is_modified() || e.error.is_some())),
    }
    let _ = ws;
    items
}

/// One campaign in the tree and the ad sets to show under it.
pub struct TreeNode<'a> {
    pub campaign: &'a Entity,
    pub adsets: Vec<&'a Entity>,
    /// Shown because some ad sets matched the search (open it).
    pub matched_children: bool,
}

/// Campaigns and ad sets for the left panel, filtered by `search` (name or id) and
/// `show`, sorted by `sort`. A campaign stays when one of its ad sets matches.
pub fn tree<'a>(ws: &'a Workspace, search: &str, show: TreeShow, sort: TreeSort) -> Vec<TreeNode<'a>> {
    let q = search.trim().to_lowercase();
    let hit = |e: &Entity| q.is_empty() || e.name().to_lowercase().contains(&q) || e.id.contains(&q);
    let mut children: HashMap<&str, Vec<&Entity>> = HashMap::new();
    for s in ws.of_kind(Kind::AdSet) {
        if let Some(p) = s.parent_id() {
            children.entry(p).or_default().push(s);
        }
    }
    let campaigns: Vec<&Entity> = ws.of_kind(Kind::Campaign).collect();
    let mut nodes = Vec::new();
    for c in tree_sorted(ws, campaigns, sort) {
        let all: Vec<&Entity> = children.get(c.id.as_str()).cloned().unwrap_or_default();
        let shown: Vec<&Entity> = all.iter().copied().filter(|s| show.matches(s)).collect();
        let campaign_ok = show.matches(c) || !shown.is_empty() && show != TreeShow::All;
        if !campaign_ok {
            continue;
        }
        let (adsets, matched_children) = if hit(c) {
            (shown, false)
        } else {
            let m: Vec<&Entity> = shown.into_iter().filter(|s| hit(s)).collect();
            if m.is_empty() {
                continue;
            }
            (m, true)
        };
        nodes.push(TreeNode { campaign: c, adsets: tree_sorted(ws, adsets, sort), matched_children });
    }
    nodes
}

// ---------------------------------------------------------------------------
// Selection above the level shown
// ---------------------------------------------------------------------------

/// What the selection at the levels above limits, as in Ads Manager: ad sets to the
/// selected campaigns; ads to the selected ad sets, or to the selected campaigns when no
/// ad set is selected. A selected ad set counts only inside the selected campaigns (when
/// any are), so ad sets selected before the campaigns changed do not show through.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct ParentFilter {
    pub campaigns: BTreeSet<String>,
    pub adsets: BTreeSet<String>,
}

impl ParentFilter {
    pub fn of(ws: &Workspace, selected: &HashSet<String>) -> Self {
        let picked = |k: Kind| selected.iter().filter_map(|id| ws.get(id)).filter(move |e| e.kind == k);
        let campaigns: BTreeSet<String> = picked(Kind::Campaign).map(|e| e.id.clone()).collect();
        let adsets = picked(Kind::AdSet)
            .filter(|s| campaigns.is_empty() || s.parent_id().is_some_and(|c| campaigns.contains(c)))
            .map(|e| e.id.clone())
            .collect();
        ParentFilter { campaigns, adsets }
    }

    /// Whether a row of the level shown passes.
    pub fn keeps(&self, ws: &Workspace, e: &Entity) -> bool {
        match e.kind {
            Kind::AdSet => self.campaigns.is_empty() || e.parent_id().is_some_and(|c| self.campaigns.contains(c)),
            Kind::Ad if !self.adsets.is_empty() => e.parent_id().is_some_and(|s| self.adsets.contains(s)),
            Kind::Ad => self.campaigns.is_empty() || ws.campaign_of(e).is_some_and(|c| self.campaigns.contains(c)),
            Kind::Campaign | Kind::Creative => true,
        }
    }

    /// What limits `level`: the selected ad sets (for ads) or campaigns, and their kind.
    pub fn limiting(&self, level: Kind) -> Option<(Kind, &BTreeSet<String>)> {
        match level {
            Kind::Ad if !self.adsets.is_empty() => Some((Kind::AdSet, &self.adsets)),
            Kind::AdSet | Kind::Ad if !self.campaigns.is_empty() => Some((Kind::Campaign, &self.campaigns)),
            _ => None,
        }
    }

    /// The one campaign or ad set that limits `level`, when exactly one does.
    pub fn single(&self, level: Kind) -> Option<&str> {
        self.limiting(level).filter(|(_, ids)| ids.len() == 1).and_then(|(_, ids)| ids.iter().next()).map(String::as_str)
    }

    /// The level's tab: "Ad sets for 2 campaigns", "Ads for 1 ad set", or just its name.
    pub fn level_label(&self, level: Kind) -> String {
        match self.limiting(level) {
            Some((k, ids)) => {
                let n = ids.len();
                let what = if n == 1 { k.label() } else { k.plural() }.to_lowercase();
                format!("{} for {n} {what}", level.plural())
            }
            None => level.plural().to_string(),
        }
    }
}

/// How many of the selected rows of `level` show under the selection above it.
pub fn selected_count(ws: &Workspace, selected: &HashSet<String>, parents: &ParentFilter, level: Kind) -> usize {
    selected.iter().filter_map(|id| ws.get(id)).filter(|e| e.kind == level && parents.keeps(ws, e)).count()
}

// ---------------------------------------------------------------------------
// Saved view settings
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ViewSettings {
    #[serde(default)]
    pub columns: HashMap<Kind, Vec<String>>,
    #[serde(default)]
    pub sort: HashMap<Kind, SortSpec>,
    #[serde(default)]
    pub show: RowShow,
    #[serde(default)]
    pub hide_deleted: bool,
    #[serde(default)]
    pub tree_sort: TreeSort,
    #[serde(default)]
    pub tree_show: TreeShow,
    /// Filter boxes under the column titles (they also show while a column filter is on).
    #[serde(default)]
    pub filter_row: bool,
    /// Analytics mode: the table and Properties show what the items spent and got in
    /// `period`, instead of their settings. Each tab has its own; this is the last one
    /// used, for new tabs.
    #[serde(default)]
    pub analytics: bool,
    /// `insights::Period::key`.
    #[serde(default = "default_period")]
    pub period: String,
    /// Analytics mode's columns and sort, per level (its own, apart from the settings').
    #[serde(default)]
    pub stats_columns: HashMap<Kind, Vec<String>>,
    #[serde(default = "crate::insights::default_sorts")]
    pub stats_sort: HashMap<Kind, SortSpec>,
    /// Analytics mode leaves out the rows that did not deliver in the period.
    #[serde(default = "yes")]
    pub only_delivered: bool,
    /// The panels around the table (View menu, or drag a panel's edge shut): the tree of
    /// campaigns and ad sets, and Properties.
    #[serde(default = "yes")]
    pub show_tree: bool,
    #[serde(default = "yes")]
    pub show_properties: bool,
    /// The Log / Results panel open (or only its line). None: open when the screen is tall
    /// enough, folded on a laptop's.
    #[serde(default)]
    pub log_open: Option<bool>,
}

fn default_period() -> String {
    crate::insights::Period::default().key()
}

fn yes() -> bool {
    true
}

impl Default for ViewSettings {
    fn default() -> Self {
        ViewSettings {
            columns: HashMap::new(),
            sort: HashMap::new(),
            show: RowShow::All,
            hide_deleted: false,
            tree_sort: TreeSort::Meta,
            tree_show: TreeShow::All,
            filter_row: false,
            analytics: false,
            period: default_period(),
            stats_columns: HashMap::new(),
            stats_sort: crate::insights::default_sorts(),
            only_delivered: true,
            show_tree: true,
            show_properties: true,
            log_open: None,
        }
    }
}

impl ViewSettings {
    /// Visible columns of the mode shown.
    pub fn columns_in(&self, kind: Kind, analytics: bool) -> Vec<String> {
        if analytics { self.stats_columns_for(kind) } else { self.columns_for(kind) }
    }

    /// Analytics mode's visible columns: the thumbnail first when shown, then the name,
    /// then the rest (numbers and settings). Unknown ids are dropped.
    pub fn stats_columns_for(&self, kind: Kind) -> Vec<String> {
        let saved = self.stats_columns.get(&kind).cloned().unwrap_or_else(|| crate::insights::default_columns(kind));
        lead_with_name(kind, saved)
    }

    pub fn set_columns_in(&mut self, kind: Kind, analytics: bool, cols: Vec<String>) {
        if analytics {
            self.stats_columns.insert(kind, cols);
        } else {
            self.columns.insert(kind, cols);
        }
    }

    /// The sort of the mode shown.
    pub fn sort_in(&self, kind: Kind, analytics: bool) -> Option<&SortSpec> {
        if analytics { self.stats_sort.get(&kind) } else { self.sort.get(&kind) }
    }

    pub fn sorts_in(&mut self, analytics: bool) -> &mut HashMap<Kind, SortSpec> {
        if analytics { &mut self.stats_sort } else { &mut self.sort }
    }
}

/// The thumbnail first when it is among `saved`, then the name (always shown), then the
/// rest in their order. Ids the level does not have are dropped.
fn lead_with_name(kind: Kind, saved: Vec<String>) -> Vec<String> {
    let preview = saved.iter().any(|c| c == "preview") && column(kind, "preview").is_some();
    let mut cols: Vec<String> = Vec::new();
    if preview {
        cols.push("preview".into());
    }
    cols.push("name".into());
    for c in saved {
        if c != "name" && c != "preview" && column(kind, &c).is_some() && !cols.contains(&c) {
            cols.push(c);
        }
    }
    cols
}

impl ViewSettings {
    pub fn path() -> PathBuf {
        model::data_dir().join("view.json")
    }

    pub fn load() -> Self {
        std::fs::read_to_string(Self::path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = Self::path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(t) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, t);
        }
    }

    /// Visible columns, in order: the thumbnail first when shown, then the name
    /// (always shown), then the rest. Unknown ids are dropped.
    pub fn columns_for(&self, kind: Kind) -> Vec<String> {
        let saved = self.columns.get(&kind).cloned().unwrap_or_else(|| default_columns(kind));
        // Numbers belong to Analytics mode.
        lead_with_name(kind, saved.into_iter().filter(|c| !crate::insights::is_metric(c)).collect())
    }

    /// Columns that cannot be moved (they always lead).
    pub fn pinned(col: &str) -> bool {
        col == "name" || col == "preview"
    }

    pub fn set_columns(&mut self, kind: Kind, cols: Vec<String>) {
        self.columns.insert(kind, cols);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// c1 {s1 {a1, a2}, s2 {a3}}, c2 {s3 {a4}}.
    fn family() -> Workspace {
        let mut ws = Workspace::new("act_1");
        let rows = [
            (Kind::Campaign, json!({"id": "c1"})),
            (Kind::Campaign, json!({"id": "c2"})),
            (Kind::AdSet, json!({"id": "s1", "campaign_id": "c1"})),
            (Kind::AdSet, json!({"id": "s2", "campaign_id": "c1"})),
            (Kind::AdSet, json!({"id": "s3", "campaign_id": "c2"})),
            (Kind::Ad, json!({"id": "a1", "adset_id": "s1", "campaign_id": "c1"})),
            (Kind::Ad, json!({"id": "a2", "adset_id": "s1", "campaign_id": "c1"})),
            (Kind::Ad, json!({"id": "a3", "adset_id": "s2", "campaign_id": "c1"})),
            (Kind::Ad, json!({"id": "a4", "adset_id": "s3", "campaign_id": "c2"})),
        ];
        for (k, v) in rows {
            let e = ent(k, v);
            ws.entities.insert(e.id.clone(), e);
        }
        ws
    }

    fn shown(ws: &Workspace, picked: &[&str], level: Kind) -> Vec<String> {
        let sel: HashSet<String> = picked.iter().map(|s| s.to_string()).collect();
        let f = ParentFilter::of(ws, &sel);
        ws.of_kind(level).filter(|e| f.keeps(ws, e)).map(|e| e.id.clone()).collect()
    }

    #[test]
    fn changes_inside_count_up_to_the_campaign() {
        let mut ws = family();
        ws.get_mut("a1").unwrap().set("name", json!("Renamed"));
        ws.get_mut("a3").unwrap().set("status", json!("PAUSED"));
        ws.get_mut("s3").unwrap().set("name", json!("Renamed"));
        let st = Stats::compute(&ws);
        assert_eq!(st.inside["s1"], Inside { adsets: 0, ads: 1 });
        assert_eq!(st.inside["c1"], Inside { adsets: 0, ads: 2 });
        assert_eq!(st.inside["c2"], Inside { adsets: 1, ads: 0 });
        assert_eq!(st.inside["s2"], Inside { adsets: 0, ads: 1 });
        assert!(!st.inside.contains_key("s3"), "its own change is not inside it");
        assert_eq!(st.inside["c1"].describe(), "Changes inside: 2 ads");
        assert_eq!(Inside { adsets: 1, ads: 3 }.describe(), "Changes inside: 1 ad set, 3 ads");
    }

    #[test]
    fn selection_above_limits_the_levels_below() {
        let ws = family();
        assert_eq!(shown(&ws, &[], Kind::Ad), ["a1", "a2", "a3", "a4"]);
        assert_eq!(shown(&ws, &["c1"], Kind::AdSet), ["s1", "s2"]);
        assert_eq!(shown(&ws, &["c1"], Kind::Ad), ["a1", "a2", "a3"]);
        assert_eq!(shown(&ws, &["c1", "s1"], Kind::Ad), ["a1", "a2"]);
        assert_eq!(shown(&ws, &["s1", "s3"], Kind::Ad), ["a1", "a2", "a4"], "ad sets alone limit the ads");
        assert_eq!(shown(&ws, &["s1", "s3"], Kind::AdSet), ["s1", "s2", "s3"], "and not the ad sets");
        // An ad set left selected under a campaign that is not selected any more.
        assert_eq!(shown(&ws, &["c2", "s1"], Kind::Ad), ["a4"]);
        assert_eq!(shown(&ws, &["c1", "c2"], Kind::Campaign), ["c1", "c2"], "campaigns are never limited");
    }

    #[test]
    fn tab_labels_counts_and_single_pick() {
        let ws = family();
        let f = |picked: &[&str]| ParentFilter::of(&ws, &picked.iter().map(|s| s.to_string()).collect());
        assert_eq!(f(&[]).level_label(Kind::Ad), "Ads");
        assert_eq!(f(&["c1"]).level_label(Kind::AdSet), "Ad sets for 1 campaign");
        assert_eq!(f(&["c1", "c2"]).level_label(Kind::Ad), "Ads for 2 campaigns");
        assert_eq!(f(&["c1", "s1", "s2"]).level_label(Kind::Ad), "Ads for 2 ad sets");
        assert_eq!(f(&["c1", "s1"]).single(Kind::Ad), Some("s1"));
        assert_eq!(f(&["c1", "s1"]).single(Kind::AdSet), Some("c1"));
        assert_eq!(f(&["c1", "c2"]).single(Kind::AdSet), None);
        let sel: HashSet<String> = ["c1", "s1", "s3", "a1", "a4"].iter().map(|s| s.to_string()).collect();
        let pf = ParentFilter::of(&ws, &sel);
        assert_eq!(selected_count(&ws, &sel, &pf, Kind::AdSet), 1, "s3 is outside the selected campaign");
        assert_eq!(selected_count(&ws, &sel, &pf, Kind::Ad), 1);
    }

    fn ent(kind: Kind, v: serde_json::Value) -> Entity {
        let o = v.as_object().unwrap().clone();
        Entity::from_server(kind, o["id"].as_str().unwrap().to_string(), o)
    }

    fn ws() -> Workspace {
        let mut ws = Workspace::new("act_1");
        ws.account.currency = "BRL".into();
        for e in [
            ent(Kind::Campaign, json!({"id": "c1", "name": "Bravo", "effective_status": "ACTIVE", "status": "ACTIVE", "daily_budget": "5000", "created_time": "2026-01-01T00:00:00-0300"})),
            ent(Kind::Campaign, json!({"id": "c2", "name": "alpha", "effective_status": "PAUSED", "status": "PAUSED", "daily_budget": "20000", "created_time": "2026-05-01T00:00:00-0300"})),
            ent(Kind::Campaign, json!({"id": "c3", "name": "Charlie old", "effective_status": "ARCHIVED", "status": "ARCHIVED", "created_time": "2025-01-01T00:00:00-0300"})),
            ent(Kind::AdSet, json!({"id": "s1", "name": "Leads SP", "campaign_id": "c1", "effective_status": "ACTIVE", "targeting": {"geo_locations": {"countries": ["BR"]}, "age_min": 25, "age_max": 45}})),
            ent(Kind::AdSet, json!({"id": "s2", "name": "Remarketing", "campaign_id": "c2", "effective_status": "CAMPAIGN_PAUSED"})),
        ] {
            ws.entities.insert(e.id.clone(), e);
        }
        ws
    }

    #[test]
    fn filters() {
        let w = ws();
        let st = Stats::compute(&w);
        let b = |id: &str| cell(&w, &st, w.get(id).unwrap(), "budget");
        assert!(cell_matches(&b("c1"), ">40"));
        assert!(!cell_matches(&b("c1"), ">60"));
        assert!(cell_matches(&b("c2"), ">=200,00"));
        assert!(cell_matches(&b("c3"), "empty"));
        let n = |id: &str| cell(&w, &st, w.get(id).unwrap(), "name");
        assert!(cell_matches(&n("c2"), "ALPHA"));
        assert!(cell_matches(&n("c2"), "zulu|alp"));
        assert!(!cell_matches(&n("c2"), "!alp"));
        assert!(cell_matches(&n("c1"), "=bravo"));
        let age = cell(&w, &st, w.get("s1").unwrap(), "age");
        assert_eq!(age.text, "25-45");
        assert!(cell_matches(&age, ">=25"));
        assert_eq!(cell(&w, &st, w.get("s1").unwrap(), "locations").text, "BR");
        assert_eq!(cell(&w, &st, w.get("c1").unwrap(), "adsets").text, "1");
    }

    #[test]
    fn sorting_puts_empty_last() {
        let w = ws();
        let st = Stats::compute(&w);
        let mut ids = vec!["c1".to_string(), "c2".into(), "c3".into()];
        sort_ids(&w, &st, &mut ids, &SortSpec { column: "budget".into(), ascending: false });
        assert_eq!(ids, ["c2", "c1", "c3"]);
        sort_ids(&w, &st, &mut ids, &SortSpec { column: "budget".into(), ascending: true });
        assert_eq!(ids, ["c1", "c2", "c3"]);
        sort_ids(&w, &st, &mut ids, &SortSpec { column: "name".into(), ascending: true });
        assert_eq!(ids, ["c2", "c1", "c3"], "case-insensitive");
    }

    #[test]
    fn tree_filter_and_order() {
        let w = ws();
        let names = |nodes: Vec<TreeNode>| nodes.iter().map(|n| n.campaign.id.clone()).collect::<Vec<_>>();
        assert_eq!(names(tree(&w, "", TreeShow::All, TreeSort::NameAsc)), ["c2", "c1", "c3"]);
        assert_eq!(names(tree(&w, "", TreeShow::NotArchived, TreeSort::Meta)), ["c1", "c2"]);
        assert_eq!(names(tree(&w, "", TreeShow::Active, TreeSort::Meta)), ["c1"]);
        assert_eq!(names(tree(&w, "", TreeShow::All, TreeSort::Newest)), ["c2", "c1", "c3"]);
        assert_eq!(names(tree(&w, "", TreeShow::All, TreeSort::BudgetDesc)), ["c2", "c1", "c3"]);
        // Searching for an ad set keeps its campaign and opens it.
        let t = tree(&w, "remark", TreeShow::All, TreeSort::Meta);
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].campaign.id, "c2");
        assert!(t[0].matched_children);
    }

    #[test]
    fn media_of_flexible_and_link_creatives() {
        let mut w = ws();
        w.images.insert("h1".into(), model::ImageInfo { url: "https://scontent.x/h1.jpg?oe=1".into(), ..Default::default() });
        let flex = ent(Kind::Creative, json!({"id": "9", "asset_feed_spec": {
            "videos": [{"video_id": "v1", "thumbnail_url": "https://scontent.x/v1.jpg"}],
            "images": [{"hash": "h1", "adlabels": [{"name": "a"}]}, {"hash": "h1", "adlabels": [{"name": "b"}]}]}}));
        let m = creative_media(&w, &flex);
        assert_eq!(m.iter().map(|m| m.key.as_str()).collect::<Vec<_>>(), ["vid-v1", "img-h1"], "same image used twice shows once");
        assert!(m[0].video && m[1].urls[0].contains("h1.jpg"));
        assert_eq!(m[1].refresh, Refresh::ImageHash("act_1".into(), "h1".into()));
        let link = ent(Kind::Creative, json!({"id": "8", "thumbnail_url": "https://t/8.jpg",
            "object_story_spec": {"page_id": "p", "link_data": {"image_hash": "h2", "message": "hi"}}}));
        let m = creative_media(&w, &link);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].key, "img-h2");
        assert!(m[0].urls.is_empty(), "unknown hash: fetched on demand");
        let post = ent(Kind::Creative, json!({"id": "7", "object_story_id": "1_2", "thumbnail_url": "https://t/7.jpg"}));
        assert_eq!(creative_media(&w, &post)[0].key, "crbig-7");
    }

    #[test]
    fn analytics_columns_are_their_own() {
        let mut s = ViewSettings::default();
        let ads = s.stats_columns_for(Kind::Ad);
        assert_eq!(&ads[..2], ["preview", "name"]);
        assert!(ads.iter().any(|c| c == "m_spend") && ads.iter().any(|c| c == "m_quality"));
        assert!(s.stats_columns_for(Kind::Campaign).iter().all(|c| c != "m_quality"), "rankings are for ads");
        assert!(column(Kind::Campaign, "m_quality").is_none());
        assert_eq!(column(Kind::AdSet, "m_cpr").unwrap().title, "Cost per result");
        // Numbers never land among the settings' columns.
        s.set_columns(Kind::Campaign, vec!["budget".into(), "m_spend".into()]);
        assert_eq!(s.columns_for(Kind::Campaign), ["name", "budget"]);
        // Settings can sit beside the numbers.
        s.set_columns_in(Kind::Campaign, true, vec!["m_spend".into(), "objective".into(), "bogus".into()]);
        assert_eq!(s.columns_in(Kind::Campaign, true), ["name", "m_spend", "objective"]);
        assert_eq!(s.columns_in(Kind::Campaign, false), ["name", "budget"], "the other mode keeps its own");
        // A view.json from before: Edit mode, the last 7 days, sorted by amount spent.
        let old: ViewSettings = serde_json::from_str(r#"{"columns": {}, "show": "All"}"#).unwrap();
        assert!(!old.analytics && old.only_delivered);
        assert_eq!(old.period, "last_7d");
        assert_eq!(old.sort_in(Kind::Ad, true).unwrap().column, "m_spend");
        assert!(old.sort_in(Kind::Ad, false).is_none());
        // ...with the tree and Properties shown, and the Log panel left to the screen's height.
        assert!(old.show_tree && old.show_properties);
        assert_eq!(old.log_open, None);
    }

    #[test]
    fn settings_columns_keep_name_first() {
        let mut s = ViewSettings::default();
        s.set_columns(Kind::Campaign, vec!["budget".into(), "name".into(), "bogus".into(), "id".into()]);
        assert_eq!(s.columns_for(Kind::Campaign), ["name", "budget", "id"]);
        s.set_columns(Kind::Ad, vec!["status".into(), "preview".into()]);
        assert_eq!(s.columns_for(Kind::Ad), ["preview", "name", "status"]);
        s.set_columns(Kind::Campaign, vec!["preview".into(), "budget".into(), "name".into(), "bogus".into(), "id".into()]);
        let text = serde_json::to_string(&s).unwrap();
        let back: ViewSettings = serde_json::from_str(&text).unwrap();
        assert_eq!(back.columns_for(Kind::Campaign), ["name", "budget", "id"]);
    }
}
