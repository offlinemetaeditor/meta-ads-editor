//! The account "library": pixels (datasets), custom conversions, custom audiences and
//! saved audiences.
//!
//! It is downloaded with the account, so it can be browsed offline. Using an audience
//! in ad sets is a normal offline edit of their targeting (pushed like any change).
//! Creating, renaming and deleting library objects has no draft state on Meta, so
//! those calls apply right away.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::{GResult, Graph};
use crate::edit;
use crate::model::{Kind, Obj, Workspace, now_string};

pub const PIXEL_FIELDS: &str = "id,name,last_fired_time,creation_time,is_unavailable,enable_automatic_matching,\
automatic_matching_fields,first_party_cookie_status,data_use_setting,owner_business{id,name}";
pub const CONVERSION_FIELDS: &str = "id,name,custom_event_type,rule,pixel{id,name},creation_time,first_fired_time,\
last_fired_time,is_archived,is_unavailable,event_source_type,default_conversion_value,description";
/// Without `rule` and `lookalike_spec`: in a list they make Meta slow (12 s per 25
/// audiences in a big account, then "reduce the amount of data"). They are read one
/// audience at a time instead (`AUDIENCE_DETAIL_FIELDS`, about 0.5 s).
pub const AUDIENCE_FIELDS: &str = "id,name,subtype,description,approximate_count_lower_bound,approximate_count_upper_bound,\
operation_status,delivery_status,time_created,time_updated,retention_days,data_source,\
customer_file_source,is_value_based,sharing_status";
pub const AUDIENCE_DETAIL_FIELDS: &str = "rule,lookalike_spec";
pub const SAVED_AUDIENCE_FIELDS: &str =
    "id,name,description,targeting,approximate_count_lower_bound,approximate_count_upper_bound,time_created,time_updated";

/// Standard events offered when creating audiences and conversions.
pub const STANDARD_EVENTS: &[&str] = &[
    "PageView",
    "ViewContent",
    "Lead",
    "CompleteRegistration",
    "Contact",
    "SubmitApplication",
    "Schedule",
    "Search",
    "AddToCart",
    "AddToWishlist",
    "InitiateCheckout",
    "AddPaymentInfo",
    "Purchase",
    "Subscribe",
    "StartTrial",
];

/// Categories of a custom conversion (`custom_event_type`).
pub const CONVERSION_CATEGORIES: &[&str] = &[
    "LEAD",
    "PURCHASE",
    "COMPLETE_REGISTRATION",
    "CONTACT",
    "SUBMIT_APPLICATION",
    "SCHEDULE",
    "ADD_TO_CART",
    "INITIATED_CHECKOUT",
    "ADD_PAYMENT_INFO",
    "START_TRIAL",
    "SUBSCRIBE",
    "VIEW_CONTENT",
    "SEARCH",
    "ADD_TO_WISHLIST",
    "OTHER",
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Library {
    #[serde(default)]
    pub pixels: Vec<Obj>,
    #[serde(default)]
    pub conversions: Vec<Obj>,
    #[serde(default)]
    pub audiences: Vec<Obj>,
    #[serde(default)]
    pub saved_audiences: Vec<Obj>,
    #[serde(default)]
    pub fetched_at: Option<String>,
    /// Parts that could not be read (e.g. a missing permission).
    #[serde(default)]
    pub errors: Vec<String>,
    /// Event activity per pixel, loaded on demand.
    #[serde(default)]
    pub stats: HashMap<String, PixelStats>,
    /// Rule and lookalike source per audience, loaded on demand.
    #[serde(default)]
    pub details: HashMap<String, Obj>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PixelStats {
    pub fetched_at: String,
    /// Local dates, oldest first.
    pub days: Vec<String>,
    /// Event name -> count per day (same order as `days`).
    pub daily: BTreeMap<String, Vec<u64>>,
    /// Event name -> count in the last 24 hours.
    pub last_24h: BTreeMap<String, u64>,
}

impl PixelStats {
    pub fn total(&self, event: &str) -> u64 {
        self.daily.get(event).map(|v| v.iter().sum()).unwrap_or(0)
    }
}

/// String value of a field (ids sometimes come back as numbers).
pub fn text(o: &Obj, k: &str) -> String {
    match o.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn id_of(v: &Value) -> Option<String> {
    match v.get("id")? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

impl Library {
    /// Keep what was loaded on demand (activity, audience rules) from the previous
    /// download, for the objects that still exist.
    pub fn carry_over(&mut self, old: Library) {
        self.stats = old.stats;
        let ids: std::collections::HashSet<String> = self.audiences.iter().map(|a| text(a, "id")).collect();
        self.details = old.details.into_iter().filter(|(id, _)| ids.contains(id)).collect();
    }

    /// Whether the rule / lookalike source of an audience still has to be loaded.
    pub fn needs_details(&self, a: &Obj) -> bool {
        !a.contains_key("targeting") && !a.contains_key("rule") && !a.contains_key("lookalike_spec") && !self.details.contains_key(&text(a, "id"))
    }

    /// An audience with its on-demand fields merged in.
    pub fn audience_full(&self, id: &str) -> Option<Obj> {
        let mut a = self.audience(id)?.clone();
        if let Some(d) = self.details.get(id) {
            for (k, v) in d {
                a.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        Some(a)
    }

    pub fn audience(&self, id: &str) -> Option<&Obj> {
        self.audiences.iter().chain(&self.saved_audiences).find(|a| text(a, "id") == id)
    }

    pub fn pixel_name(&self, id: &str) -> String {
        self.pixels.iter().find(|p| text(p, "id") == id).map(|p| text(p, "name")).filter(|n| !n.is_empty()).unwrap_or_else(|| id.to_string())
    }

    pub fn conversion_name(&self, id: &str) -> Option<String> {
        self.conversions.iter().find(|c| text(c, "id") == id).map(|c| text(c, "name"))
    }
}

// ---------------------------------------------------------------------------
// Download
// ---------------------------------------------------------------------------

/// One of the lists the library is made of, each read with its own call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Pixels,
    Conversions,
    Audiences,
    SavedAudiences,
}

impl Part {
    pub const ALL: [Part; 4] = [Part::Pixels, Part::Conversions, Part::Audiences, Part::SavedAudiences];

    /// (words, edge, fields, page size)
    fn edge(self) -> (&'static str, &'static str, &'static str, usize) {
        match self {
            Part::Pixels => ("pixels", "adspixels", PIXEL_FIELDS, 100),
            Part::Conversions => ("custom conversions", "customconversions", CONVERSION_FIELDS, 100),
            Part::Audiences => ("audiences", "customaudiences", AUDIENCE_FIELDS, 100),
            Part::SavedAudiences => ("saved audiences", "saved_audiences", SAVED_AUDIENCE_FIELDS, 50),
        }
    }

    fn list(self, lib: &mut Library) -> &mut Vec<Obj> {
        match self {
            Part::Pixels => &mut lib.pixels,
            Part::Conversions => &mut lib.conversions,
            Part::Audiences => &mut lib.audiences,
            Part::SavedAudiences => &mut lib.saved_audiences,
        }
    }
}

/// Download the library. Parts that fail are recorded in `errors`; a rate limit or a
/// bad token stops the rest.
pub fn fetch_library(g: &Graph, act: &str, log: &mut dyn FnMut(String)) -> Library {
    let mut lib = Library::default();
    fetch_parts(g, act, &Part::ALL, &mut lib, log);
    lib.fetched_at = Some(now_string());
    lib
}

/// Read some of the library's lists again, into `lib`; the others stay as they are (after
/// a change only the list it touched, `LibOp::part`).
pub fn fetch_parts(g: &Graph, act: &str, parts: &[Part], lib: &mut Library, log: &mut dyn FnMut(String)) {
    for part in parts {
        let (label, edge, fields, limit) = part.edge();
        match g.get_all(&format!("{act}/{edge}"), &[("fields", fields.to_string())], limit, &mut |_| {}) {
            Ok(items) => {
                let objs: Vec<Obj> = items.into_iter().filter_map(|v| v.as_object().cloned()).collect();
                log(format!("  {} {label}", objs.len()));
                *part.list(lib) = objs;
            }
            Err(e) => {
                lib.errors.push(format!("{label}: {e}"));
                if e.is_fatal() {
                    break;
                }
            }
        }
    }
}

/// Minutes since a Meta time ("2026-11-13T10:00:00+0000") or a local
/// "2026-11-13 10:00:00"; None when empty or unreadable.
pub fn minutes_since(ts: &str) -> Option<i64> {
    let t = crate::times::parse(ts).map(|t| t.with_timezone(&chrono::Utc)).or_else(|| {
        chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%d %H:%M:%S")
            .ok()
            .and_then(|n| n.and_local_timezone(chrono::Local).earliest())
            .map(|t| t.with_timezone(&chrono::Utc))
    })?;
    Some((chrono::Utc::now() - t).num_minutes().max(0))
}

/// "5 min ago", "3 h ago", "4 days ago" or "never".
pub fn ago_text(ts: &str) -> String {
    match minutes_since(ts) {
        None => "never".into(),
        Some(m) if m < 60 => format!("{m} min ago"),
        Some(m) if m < 48 * 60 => format!("{} h ago", m / 60),
        Some(m) => format!("{} days ago", m / (24 * 60)),
    }
}

/// Rule and lookalike source of one audience.
pub fn fetch_audience_details(g: &Graph, id: &str) -> GResult<Obj> {
    let v = g.get(id, &[("fields", AUDIENCE_DETAIL_FIELDS.to_string())])?;
    let mut o = v.as_object().cloned().unwrap_or_default();
    o.remove("id");
    Ok(o)
}


/// Event counts of a pixel over the last `days` days (Meta lags a few hours).
pub fn fetch_pixel_stats(g: &Graph, pixel_id: &str, days: i64) -> GResult<PixelStats> {
    let now = chrono::Utc::now();
    // From local midnight of the first day, so every day in the list is complete.
    let first_day = chrono::Local::now().date_naive() - chrono::Duration::days(days - 1);
    let start = first_day
        .and_hms_opt(0, 0, 0)
        .and_then(|d| d.and_local_timezone(chrono::Local).earliest())
        .map(|d| d.with_timezone(&chrono::Utc))
        .unwrap_or(now - chrono::Duration::days(days));
    let v = g.get(
        &format!("{pixel_id}/stats"),
        &[("aggregation", "event".into()), ("start_time", start.timestamp().to_string()), ("end_time", now.timestamp().to_string())],
    )?;
    let local_today = chrono::Local::now().date_naive();
    let day_list: Vec<chrono::NaiveDate> = (0..days).rev().map(|d| local_today - chrono::Duration::days(d)).collect();
    let mut st = PixelStats {
        fetched_at: now_string(),
        days: day_list.iter().map(|d| d.format("%Y-%m-%d").to_string()).collect(),
        ..Default::default()
    };
    let cutoff = now - chrono::Duration::hours(24);
    for bucket in v.get("data").and_then(Value::as_array).into_iter().flatten() {
        let Some(t) = bucket.get("start_time").and_then(Value::as_str).and_then(crate::times::parse) else { continue };
        let day = t.with_timezone(&chrono::Local).date_naive();
        let idx = day_list.iter().position(|d| *d == day);
        for e in bucket.get("data").and_then(Value::as_array).into_iter().flatten() {
            let name = e.get("value").and_then(Value::as_str).unwrap_or("?").to_string();
            let count = e.get("count").and_then(|c| c.as_u64().or_else(|| c.as_str().and_then(|s| s.parse().ok()))).unwrap_or(0);
            let row = st.daily.entry(name.clone()).or_insert_with(|| vec![0; day_list.len()]);
            if let Some(i) = idx {
                row[i] += count;
            }
            if t.with_timezone(&chrono::Utc) >= cutoff {
                *st.last_24h.entry(name).or_default() += count;
            }
        }
    }
    Ok(st)
}

// ---------------------------------------------------------------------------
// Usage in the workspace
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct AudienceUsage {
    pub included: Vec<String>,
    pub excluded: Vec<String>,
}

/// Which ad sets use each audience (in their local, possibly edited, targeting).
pub fn audience_usage(ws: &Workspace) -> HashMap<String, AudienceUsage> {
    let mut out: HashMap<String, AudienceUsage> = HashMap::new();
    for s in ws.of_kind(Kind::AdSet).filter(|s| !s.is_deleted()) {
        let Some(t) = s.get("targeting") else { continue };
        for (key, inc) in [("custom_audiences", true), ("excluded_custom_audiences", false)] {
            for a in t.get(key).and_then(Value::as_array).into_iter().flatten() {
                if let Some(id) = id_of(a) {
                    let u = out.entry(id).or_default();
                    if inc { u.included.push(s.id.clone()) } else { u.excluded.push(s.id.clone()) }
                }
            }
        }
    }
    out
}

/// Ad sets optimizing on each pixel: pixel id -> (ad set id, event label).
pub fn pixel_usage(ws: &Workspace) -> HashMap<String, Vec<(String, String)>> {
    let mut out: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for s in ws.of_kind(Kind::AdSet).filter(|s| !s.is_deleted()) {
        let Some(po) = s.get("promoted_object") else { continue };
        let Some(pixel) = po.get("pixel_id").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())) else { continue };
        let event = po
            .get("custom_event_str")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                po.get("custom_conversion_id")
                    .map(|c| c.as_str().map(str::to_string).unwrap_or_else(|| c.to_string()))
                    .map(|c| ws.library.conversion_name(&c).map(|n| format!("{n} (custom conversion)")).unwrap_or(c))
            })
            .or_else(|| po.get("custom_event_type").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| "(no event)".into());
        out.entry(pixel).or_default().push((s.id.clone(), event));
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudienceUse {
    Include,
    Exclude,
    Remove,
}

/// Include, exclude or remove an audience in ad sets (a local edit of their
/// targeting). Returns how many ad sets changed.
pub fn set_audience_use(ws: &mut Workspace, audience_id: &str, audience_name: &str, adsets: &[String], mode: AudienceUse) -> Result<usize> {
    let mut changed = 0;
    for id in adsets {
        let Some(e) = ws.get(id) else { continue };
        if e.kind != Kind::AdSet {
            continue;
        }
        let before = e.get("targeting").cloned().unwrap_or_else(|| json!({}));
        let exclude = match mode {
            AudienceUse::Include => Some(false),
            AudienceUse::Exclude => Some(true),
            AudienceUse::Remove => None,
        };
        let t = crate::targeting::set_audience(&before, audience_id, audience_name, exclude);
        if t != before {
            edit::set_value(ws, id, "targeting", Some(t))?;
            changed += 1;
        }
    }
    Ok(changed)
}

// ---------------------------------------------------------------------------
// Descriptions
// ---------------------------------------------------------------------------

/// "COMPLETE_REGISTRATION" -> "Complete registration"; other names stay as they are.
pub fn pretty_event(s: &str) -> String {
    if s.is_empty() || s.chars().any(|c| c.is_lowercase()) {
        return s.to_string();
    }
    let lower = s.to_lowercase().replace('_', " ");
    let mut c = lower.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// Human type of an audience.
pub fn audience_type(a: &Obj) -> &'static str {
    if a.contains_key("targeting") && !a.contains_key("subtype") {
        return "Saved";
    }
    match text(a, "subtype").as_str() {
        "WEBSITE" => "Website",
        "CUSTOM" => "Customer list",
        "LOOKALIKE" => "Lookalike",
        "ENGAGEMENT" => "Engagement",
        "IG_BUSINESS" => "Instagram",
        "VIDEO" => "Video",
        "APP" => "App",
        "OFFLINE_CONVERSION" => "Offline",
        "DATA_SET" => "Dataset",
        "FB_EVENT" => "Event",
        "MEASUREMENT" => "Measurement",
        "PARTNER" => "Partner",
        "" => "Custom",
        _ => "Other",
    }
}

fn compact(n: i64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 10_000 => format!("{}K", n / 1000),
        n if n >= 1000 => format!("{:.1}K", n as f64 / 1e3),
        n => n.to_string(),
    }
}

/// "1.2K – 1.5K", "below 1,000" or "—".
pub fn audience_size(a: &Obj) -> String {
    let lo = a.get("approximate_count_lower_bound").and_then(Value::as_i64).unwrap_or(-1);
    let hi = a.get("approximate_count_upper_bound").and_then(Value::as_i64).unwrap_or(-1);
    match (lo, hi) {
        (l, h) if l > 1000 && h > l => format!("{} – {}", compact(l), compact(h)),
        (l, _) if (0..=1000).contains(&l) => "below 1,000".into(),
        (l, _) if l > 1000 => compact(l),
        _ => "—".into(),
    }
}

/// Lower size bound for sorting.
pub fn audience_size_key(a: &Obj) -> i64 {
    a.get("approximate_count_lower_bound").and_then(Value::as_i64).unwrap_or(-1)
}

fn status_text(v: Option<&Value>) -> (i64, String) {
    let code = v.and_then(|s| s.get("code")).and_then(Value::as_i64).unwrap_or(0);
    let desc = v.and_then(|s| s.get("description")).and_then(Value::as_str).unwrap_or("").to_string();
    (code, desc)
}

/// Short status: "Ready", "Too small", "Populating", … plus Meta's sentence.
pub fn audience_status(a: &Obj) -> (String, String) {
    let (dcode, ddesc) = status_text(a.get("delivery_status"));
    let (ocode, odesc) = status_text(a.get("operation_status"));
    let short = match (dcode, ocode) {
        (200, 441) => "Ready, filling",
        (200, _) => "Ready",
        (300, _) => "Too small",
        (400, _) | (500, _) => "Not usable",
        (0, _) => "",
        _ => "Check",
    };
    let long = [ddesc, odesc].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    (short.to_string(), long)
}

/// What an engagement audience's event means ("page_engaged" -> "engaged with the Page").
fn engagement_event(v: &str) -> Option<&'static str> {
    Some(match v {
        "page_engaged" => "engaged with the Page",
        "page_visited" => "visited the Page",
        "page_liked" => "liked or followed the Page",
        "page_messaged" => "messaged the Page",
        "page_cta_clicked" => "clicked a call-to-action button",
        "page_or_post_save" => "saved the Page or a post",
        "page_post_interaction" => "engaged with a post or ad",
        "ig_business_profile_all" => "engaged with the Instagram account",
        "ig_business_profile_engaged" => "engaged with a post or ad",
        "ig_business_profile_visit" => "visited the Instagram profile",
        "ig_user_messaged_business" => "messaged the Instagram account",
        "ig_business_profile_ad_saved" => "saved a post or ad",
        _ => return None,
    })
}

fn operator_text(op: &str) -> &str {
    match op {
        "eq" => "=",
        "neq" => "≠",
        "i_contains" | "contains" => "contains",
        "i_not_contains" | "not_contains" => "doesn't contain",
        "i_starts_with" | "starts_with" => "starts with",
        "gt" => ">",
        "gte" => "≥",
        "lt" => "<",
        "lte" => "≤",
        other => other,
    }
}

/// A filter or a group of filters ({operator, filters: [...]}, nested) as text.
/// Engagement events and "any page" go to `actions` as sentences instead.
fn describe_filter(f: &Value, actions: &mut Vec<String>, top: bool) -> Option<String> {
    if let Some(children) = f.get("filters").and_then(Value::as_array) {
        if children.len() == 1 {
            return describe_filter(&children[0], actions, top);
        }
        let joiner = if f.get("operator").and_then(Value::as_str) == Some("or") { " or " } else { " and " };
        let parts: Vec<String> = children.iter().filter_map(|c| describe_filter(c, actions, false)).collect();
        return match parts.len() {
            0 => None,
            1 => parts.into_iter().next(),
            _ if top => Some(parts.join(joiner)),
            _ => Some(format!("({})", parts.join(joiner))),
        };
    }
    let field = f.get("field").and_then(Value::as_str).unwrap_or("?");
    let op = f.get("operator").and_then(Value::as_str).unwrap_or("?");
    let val = match f.get("value") {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => String::new(),
    };
    match engagement_event(&val) {
        Some(text) if field == "event" && op == "eq" => {
            actions.push(text.to_string());
            None
        }
        _ if field == "url" && val.is_empty() => {
            actions.push("visited any page".to_string());
            None
        }
        _ => Some(format!("{field} {} {val}", operator_text(op))),
    }
}

/// One line per rule of a website/engagement audience: source, filters and days.
/// `pages` maps Facebook Page ids to names.
pub fn describe_audience_rule(a: &Obj, lib: &Library, pages: &HashMap<String, String>) -> Vec<String> {
    let rule = match a.get("rule") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok(),
        Some(v @ Value::Object(_)) => Some(v.clone()),
        _ => None,
    };
    let Some(rule) = rule else { return Vec::new() };
    let mut out = Vec::new();
    for (section, label) in [("inclusions", "Include"), ("exclusions", "Exclude")] {
        for r in rule.pointer(&format!("/{section}/rules")).and_then(Value::as_array).into_iter().flatten() {
            let sources: Vec<String> = r
                .get("event_sources")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|s| {
                    let id = id_of(s).unwrap_or_default();
                    match s.get("type").and_then(Value::as_str).unwrap_or("") {
                        "pixel" => format!("pixel {}", lib.pixel_name(&id)),
                        "page" => format!("Facebook Page {}", pages.get(&id).cloned().unwrap_or(id)),
                        "ig_business" => format!("Instagram account {id}"),
                        t => format!("{t} {id}"),
                    }
                })
                .collect();
            let mut actions = Vec::new();
            let filters = r.get("filter").and_then(|f| describe_filter(f, &mut actions, true));
            let days = r.get("retention_seconds").and_then(Value::as_i64).map(|s| format!("{} days", s / 86_400)).unwrap_or_default();
            let mut line = format!("{label}: {}", sources.join(", "));
            if !actions.is_empty() {
                line.push_str(&format!(" · {}", actions.join(" or ")));
            }
            if let Some(f) = filters {
                line.push_str(&format!(" where {f}"));
            }
            if !days.is_empty() {
                line.push_str(&format!(" · {days}"));
            }
            out.push(line);
        }
    }
    out
}

/// "1% of BR from <source>".
pub fn describe_lookalike(a: &Obj, lib: &Library) -> Option<String> {
    let spec = a.get("lookalike_spec")?;
    let ratio = spec.get("ratio").and_then(Value::as_f64).map(|r| format!("{}%", (r * 100.0).round()));
    let country = spec.get("country").and_then(Value::as_str).map(str::to_string).or_else(|| {
        spec.pointer("/target_countries").and_then(Value::as_array).map(|c| c.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
    });
    let origin: Vec<String> = spec
        .get("origin")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|o| {
            o.get("name").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| {
                let id = id_of(o).unwrap_or_default();
                lib.audience(&id).map(|a| text(a, "name")).unwrap_or(id)
            })
        })
        .collect();
    let mut s = String::new();
    if let Some(r) = ratio {
        s.push_str(&r);
    }
    if let Some(c) = country {
        s.push_str(&format!(" of {c}"));
    }
    if !origin.is_empty() {
        s.push_str(&format!(" · from {}", origin.join(", ")));
    }
    Some(s.trim().to_string())
}

/// "Purchase where product_id contains 8355393".
pub fn describe_conversion_rule(rule: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(rule) else { return rule.to_string() };
    fn walk(v: &Value, event: &mut Option<String>, conds: &mut Vec<String>) {
        match v {
            Value::Object(o) => {
                for (k, x) in o {
                    match k.as_str() {
                        "and" | "or" => x.as_array().into_iter().flatten().for_each(|y| walk(y, event, conds)),
                        "event" => *event = x.get("eq").and_then(Value::as_str).map(str::to_string),
                        field => {
                            if let Some(ops) = x.as_object() {
                                for (op, val) in ops {
                                    let val = val.as_str().map(str::to_string).unwrap_or_else(|| val.to_string());
                                    let op = match op.as_str() {
                                        "i_contains" | "contains" => "contains",
                                        "i_not_contains" | "not_contains" => "doesn't contain",
                                        "eq" => "=",
                                        "neq" => "≠",
                                        other => other,
                                    };
                                    conds.push(format!("{} {op} {val}", field.to_lowercase()));
                                }
                            }
                        }
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|y| walk(y, event, conds)),
            _ => {}
        }
    }
    let mut event = None;
    let mut conds = Vec::new();
    walk(&v, &mut event, &mut conds);
    let mut s = event.unwrap_or_else(|| "Any event".into());
    if !conds.is_empty() {
        s.push_str(&format!(" where {}", conds.join(" or ")));
    }
    s
}

/// Rule for a custom conversion: an event, optionally limited to URLs containing text.
pub fn conversion_rule(event: &str, url_contains: &str) -> Value {
    let mut and = vec![json!({ "event": { "eq": event } })];
    if !url_contains.trim().is_empty() {
        and.push(json!({ "or": [{ "URL": { "i_contains": url_contains.trim() } }] }));
    }
    json!({ "and": and })
}

/// Rule for a website audience: people who visited (or triggered `event`), optionally
/// on URLs containing text, in the last `days` days.
pub fn website_rule(pixel_id: &str, event: &str, url_contains: &str, days: u32) -> Value {
    let mut filters = Vec::new();
    if !event.trim().is_empty() {
        filters.push(json!({ "field": "event", "operator": "eq", "value": event.trim() }));
    }
    // "URL contains nothing" is how Meta writes "all website visitors".
    if !url_contains.trim().is_empty() || filters.is_empty() {
        filters.push(json!({ "field": "url", "operator": "i_contains", "value": url_contains.trim() }));
    }
    json!({ "inclusions": { "operator": "or", "rules": [{
        "event_sources": [{ "id": pixel_id, "type": "pixel" }],
        "retention_seconds": days.clamp(1, 180) as u64 * 86_400,
        "filter": { "operator": "and", "filters": filters },
    }] } })
}

// ---------------------------------------------------------------------------
// Writes (apply on Meta right away)
// ---------------------------------------------------------------------------

/// What to create or change in the library.
#[derive(Clone, Debug)]
pub enum LibOp {
    Website { name: String, pixel: String, event: String, url_contains: String, days: u32, prefill: bool },
    Lookalike { name: String, origin: String, country: String, percent: u32 },
    CustomerList { name: String, description: String, list: CustomerList },
    Conversion { name: String, pixel: String, category: String, rule: Value, default_value: Option<String> },
    Rename { id: String, name: String },
    Delete { id: String },
}

impl LibOp {
    /// The library's list this change touches: the one read again afterwards.
    pub fn part(&self, lib: &Library) -> Part {
        match self {
            LibOp::Website { .. } | LibOp::Lookalike { .. } | LibOp::CustomerList { .. } => Part::Audiences,
            LibOp::Conversion { .. } => Part::Conversions,
            LibOp::Rename { id, .. } | LibOp::Delete { id } => {
                if lib.conversions.iter().any(|c| text(c, "id") == *id) {
                    Part::Conversions
                } else {
                    Part::Audiences
                }
            }
        }
    }
}

fn created_id(v: &Value) -> String {
    v.get("id").and_then(Value::as_str).unwrap_or_default().to_string()
}

fn obj(v: Value) -> Obj {
    v.as_object().cloned().unwrap_or_default()
}

/// Run a library operation on Meta. Returns a sentence for the log.
pub fn apply(g: &Graph, act: &str, op: &LibOp, log: &mut dyn FnMut(String)) -> GResult<String> {
    match op {
        LibOp::Website { name, pixel, event, url_contains, days, prefill } => {
            let rule = website_rule(pixel, event, url_contains, *days);
            let v = g.post(&format!("{act}/customaudiences"), &obj(json!({ "name": name, "rule": rule, "prefill": prefill })))?;
            Ok(format!("Created website audience “{name}” ({})", created_id(&v)))
        }
        LibOp::Lookalike { name, origin, country, percent } => {
            let spec = json!({ "ratio": (*percent).clamp(1, 10) as f64 / 100.0, "country": country.trim().to_uppercase() });
            let v = g.post(
                &format!("{act}/customaudiences"),
                &obj(json!({ "name": name, "subtype": "LOOKALIKE", "origin_audience_id": origin, "lookalike_spec": spec })),
            )?;
            Ok(format!("Created lookalike “{name}” ({})", created_id(&v)))
        }
        LibOp::CustomerList { name, description, list } => {
            let v = g.post(
                &format!("{act}/customaudiences"),
                &obj(json!({
                    "name": name,
                    "subtype": "CUSTOM",
                    "customer_file_source": "USER_PROVIDED_ONLY",
                    "description": description,
                })),
            )?;
            let id = created_id(&v);
            let (received, invalid) = upload_users(g, &id, list, log)?;
            Ok(format!("Created customer list “{name}” ({id}): {received} sent, {invalid} rejected by Meta"))
        }
        LibOp::Conversion { name, pixel, category, rule, default_value } => {
            let mut p = obj(json!({ "name": name, "event_source_id": pixel, "custom_event_type": category, "rule": rule.to_string() }));
            if let Some(dv) = default_value.as_ref().filter(|s| !s.trim().is_empty()) {
                p.insert("default_conversion_value".into(), json!(dv));
            }
            let v = g.post(&format!("{act}/customconversions"), &p)?;
            Ok(format!("Created custom conversion “{name}” ({})", created_id(&v)))
        }
        LibOp::Rename { id, name } => {
            g.post(id, &obj(json!({ "name": name })))?;
            Ok(format!("Renamed {id} to “{name}”"))
        }
        LibOp::Delete { id } => {
            g.delete(id)?;
            Ok(format!("Deleted {id}"))
        }
    }
}

/// Add hashed people to a customer-list audience, 10,000 per request.
fn upload_users(g: &Graph, audience_id: &str, list: &CustomerList, log: &mut dyn FnMut(String)) -> GResult<(u64, u64)> {
    let (mut received, mut invalid) = (0, 0);
    let total = list.rows.len();
    for (i, chunk) in list.rows.chunks(10_000).enumerate() {
        let payload = json!({ "schema": list.schema, "data": chunk });
        let v = g.post(&format!("{audience_id}/users"), &obj(json!({ "payload": payload })))?;
        received += v.get("num_received").and_then(Value::as_u64).unwrap_or(chunk.len() as u64);
        invalid += v.get("num_invalid_entries").and_then(Value::as_u64).unwrap_or(0);
        log(format!("  uploaded {} of {total}", ((i + 1) * 10_000).min(total)));
    }
    Ok((received, invalid))
}

// ---------------------------------------------------------------------------
// Customer lists: read, normalize and hash on this computer
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct CustomerList {
    /// Meta schema names, e.g. ["EMAIL", "PHONE", "FN", "LN"].
    pub schema: Vec<String>,
    /// SHA-256 hex hashes, one row per person (empty string = unknown).
    pub rows: Vec<Vec<String>>,
    pub read: usize,
    pub skipped: usize,
}

pub fn sha256_hex(s: &str) -> String {
    let d = Sha256::digest(s.as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn normalize_email(s: &str) -> Option<String> {
    let e = s.trim().to_lowercase();
    (e.contains('@') && e.contains('.') && !e.contains(' ')).then_some(e)
}

/// Digits only, with the country code. A number written with "+" (or "00") already
/// has it; otherwise a number no longer than a national number gets `country_code`.
pub fn normalize_phone(s: &str, country_code: &str) -> Option<String> {
    let international = s.trim_start().starts_with('+');
    let digits: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    let international = international || digits.starts_with("00");
    let digits = digits.trim_start_matches('0').to_string();
    if digits.len() < 8 {
        return None;
    }
    // Longest national number (without the country code).
    let national_max = match country_code {
        "55" => 11,
        "56" | "595" => 9,
        _ => 10,
    };
    if !international && !country_code.is_empty() && digits.len() <= national_max {
        return Some(format!("{country_code}{digits}"));
    }
    Some(digits)
}

pub fn normalize_name(s: &str) -> Option<String> {
    let n: String = s.trim().to_lowercase().chars().filter(|c| c.is_alphabetic() || *c == ' ').collect();
    let n = n.trim().to_string();
    (!n.is_empty()).then_some(n)
}

fn column(headers: &[String], names: &[&str]) -> Option<usize> {
    headers.iter().position(|h| {
        let h = h.trim().to_lowercase();
        names.iter().any(|n| h == *n)
    })
}

/// Read a CSV of customers (email, phone, name columns in Portuguese or English),
/// normalize each value as Meta requires and hash it. Nothing in clear text leaves
/// this computer.
pub fn read_customer_csv(path: &Path, country_code: &str) -> Result<CustomerList> {
    let (headers, rows) = crate::csv_io::read_table(path)?;
    let email = column(&headers, &["email", "e-mail", "mail", "emails"]);
    let phone = column(&headers, &["phone", "telefone", "celular", "whatsapp", "fone", "mobile", "tel", "phone_number"]);
    let first = column(&headers, &["first_name", "firstname", "first name", "primeiro nome", "fn"]);
    let last = column(&headers, &["last_name", "lastname", "last name", "sobrenome", "ln"]);
    let full = column(&headers, &["nome", "name", "full name", "nome completo", "full_name"]);
    if email.is_none() && phone.is_none() {
        bail!("the file needs an email or a phone column (found: {})", headers.join(", "));
    }
    let mut schema = Vec::new();
    if email.is_some() {
        schema.push("EMAIL".to_string());
    }
    if phone.is_some() {
        schema.push("PHONE".to_string());
    }
    let names = first.is_some() || full.is_some();
    if names {
        schema.push("FN".to_string());
        schema.push("LN".to_string());
    }
    let mut list = CustomerList { schema, ..Default::default() };
    for row in rows {
        list.read += 1;
        let cell = |i: Option<usize>| i.and_then(|i| row.get(i)).map(String::as_str).unwrap_or("");
        let e = email.and_then(|i| normalize_email(row.get(i).map(String::as_str).unwrap_or("")));
        let p = phone.and_then(|i| normalize_phone(row.get(i).map(String::as_str).unwrap_or(""), country_code));
        if e.is_none() && p.is_none() {
            list.skipped += 1;
            continue;
        }
        let hash = |v: Option<String>| v.map(|v| sha256_hex(&v)).unwrap_or_default();
        let mut out = Vec::new();
        if email.is_some() {
            out.push(hash(e));
        }
        if phone.is_some() {
            out.push(hash(p));
        }
        if names {
            let (f, l) = if first.is_some() {
                (normalize_name(cell(first)), normalize_name(cell(last)))
            } else {
                // A single "name" column: first and last word.
                let full_name = normalize_name(cell(full)).unwrap_or_default();
                let mut words = full_name.split_whitespace();
                let f = words.next().map(str::to_string);
                let l = words.last().map(str::to_string);
                (f, l)
            };
            out.push(hash(f));
            out.push(hash(l));
        }
        list.rows.push(out);
    }
    if list.rows.is_empty() {
        bail!("no row has a valid email or phone");
    }
    Ok(list)
}

/// Country calling code to add to local phone numbers, from the account currency.
pub fn default_country_code(currency: &str) -> &'static str {
    match currency {
        "BRL" => "55",
        "USD" => "1",
        "EUR" => "",
        "MXN" => "52",
        "ARS" => "54",
        "COP" => "57",
        "CLP" => "56",
        "PYG" => "595",
        _ => "",
    }
}

/// Read a customer CSV, for previews in the GUI (counts only).
pub fn preview_customer_csv(path: &Path, currency: &str) -> Result<CustomerList> {
    read_customer_csv(path, default_country_code(currency)).with_context(|| format!("reading {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Entity;

    #[test]
    fn hashing_and_normalizing() {
        assert_eq!(sha256_hex("test@example.com"), "973dfe463ec85785f5f95af5ba3906eedb2d931c24e69824a89ea65dba4e813b");
        assert_eq!(normalize_email("  Test@Example.COM "), Some("test@example.com".into()));
        assert_eq!(normalize_email("not an email"), None);
        assert_eq!(normalize_phone("(41) 99999-8888", "55"), Some("5541999998888".into()));
        assert_eq!(normalize_phone("+55 41 99999-8888", "55"), Some("5541999998888".into()));
        assert_eq!(normalize_phone("123", "55"), None);
        // DDD 55 (RS) is a local number, not the country code.
        assert_eq!(normalize_phone("(55) 99999-8888", "55"), Some("5555999998888".into()));
        assert_eq!(normalize_phone("041 3333-4444", "55"), Some("554133334444".into()));
        assert_eq!(normalize_phone("+1 (555) 123-4567", "55"), Some("15551234567".into()));
        assert_eq!(normalize_phone("0034 612 345 678", "55"), Some("34612345678".into()));
        assert_eq!(normalize_phone("(555) 123-4567", "1"), Some("15551234567".into()));
        assert_eq!(normalize_name(" Ána-Maria "), Some("ánamaria".into()));
    }

    #[test]
    fn customer_csv_is_hashed() {
        let dir = std::env::temp_dir().join(format!("mae-cust-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("c.csv");
        std::fs::write(&p, "Nome;E-mail;Celular\nAna Maria Souza;ANA@x.com;(41) 99999-8888\nSem contato;;\nJoão;joao@y.com;\n").unwrap();
        let list = read_customer_csv(&p, "55").unwrap();
        assert_eq!(list.schema, ["EMAIL", "PHONE", "FN", "LN"]);
        assert_eq!((list.read, list.skipped, list.rows.len()), (3, 1, 2));
        assert_eq!(list.rows[0][0], sha256_hex("ana@x.com"));
        assert_eq!(list.rows[0][1], sha256_hex("5541999998888"));
        assert_eq!(list.rows[0][2], sha256_hex("ana"));
        assert_eq!(list.rows[0][3], sha256_hex("souza"));
        assert_eq!(list.rows[1][1], "", "missing phone stays empty");
        assert!(list.rows.iter().flatten().all(|h| !h.contains('@')), "nothing in clear text");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn audience_use_edits_targeting() {
        let mut ws = Workspace::new("act_1");
        let s = json!({"id": "s1", "name": "S", "campaign_id": "c", "targeting": {"geo_locations": {"countries": ["BR"]},
            "excluded_custom_audiences": [{"id": "9", "name": "Buyers"}]}});
        ws.entities.insert("s1".into(), Entity::from_server(Kind::AdSet, "s1", s.as_object().unwrap().clone()));
        let ids = vec!["s1".to_string()];
        assert_eq!(set_audience_use(&mut ws, "9", "Buyers", &ids, AudienceUse::Include).unwrap(), 1);
        let t = ws.get("s1").unwrap().get("targeting").unwrap().clone();
        assert_eq!(t["custom_audiences"], json!([{"id": "9", "name": "Buyers"}]));
        assert!(t.get("excluded_custom_audiences").is_none(), "moved from excluded to included");
        let u = audience_usage(&ws);
        assert_eq!(u["9"].included, ["s1"]);
        assert_eq!(set_audience_use(&mut ws, "9", "Buyers", &ids, AudienceUse::Include).unwrap(), 0, "already there");
        set_audience_use(&mut ws, "9", "Buyers", &ids, AudienceUse::Exclude).unwrap();
        assert!(!ws.get("s1").unwrap().is_modified(), "excluding again is the original targeting");
        set_audience_use(&mut ws, "9", "Buyers", &ids, AudienceUse::Remove).unwrap();
        let t = ws.get("s1").unwrap().get("targeting").unwrap().clone();
        assert!(t.get("custom_audiences").is_none() && t.get("excluded_custom_audiences").is_none());
        assert!(ws.get("s1").unwrap().is_modified());
    }

    #[test]
    fn details_load_once_and_survive_a_refresh() {
        let aud = |id: &str| json!({"id": id, "name": "A", "subtype": "WEBSITE"}).as_object().unwrap().clone();
        let mut lib = Library { audiences: vec![aud("1"), aud("2")], ..Default::default() };
        assert!(lib.needs_details(&lib.audiences[0]));
        let rule = website_rule("px", "Lead", "", 30);
        lib.details.insert("1".into(), json!({"rule": rule.to_string()}).as_object().unwrap().clone());
        lib.details.insert("2".into(), Obj::new());
        assert!(!lib.needs_details(&lib.audiences[0]), "loaded");
        assert!(!lib.needs_details(&lib.audiences[1]), "loaded, even if it has no rule");
        let full = lib.audience_full("1").unwrap();
        assert_eq!(describe_audience_rule(&full, &lib, &HashMap::new()), ["Include: pixel px where event = Lead · 30 days"]);
        // A new download keeps the details of audiences that still exist.
        let mut new = Library { audiences: vec![aud("1")], ..Default::default() };
        new.carry_over(lib);
        assert!(new.details.contains_key("1") && !new.details.contains_key("2"));
        let saved = json!({"id": "9", "name": "S", "targeting": {}}).as_object().unwrap().clone();
        assert!(!new.needs_details(&saved), "saved audiences have nothing to load");
    }

    #[test]
    fn a_change_touches_one_list() {
        let o = |id: &str| json!({"id": id, "name": "N"}).as_object().unwrap().clone();
        let lib = Library { conversions: vec![o("cc1")], audiences: vec![o("77")], ..Default::default() };
        assert_eq!(LibOp::Rename { id: "cc1".into(), name: "x".into() }.part(&lib), Part::Conversions);
        assert_eq!(LibOp::Delete { id: "cc1".into() }.part(&lib), Part::Conversions);
        assert_eq!(LibOp::Rename { id: "77".into(), name: "x".into() }.part(&lib), Part::Audiences);
        let lal = LibOp::Lookalike { name: "L".into(), origin: "77".into(), country: "BR".into(), percent: 1 };
        assert_eq!(lal.part(&lib), Part::Audiences);
    }

    #[test]
    fn descriptions() {
        assert_eq!(pretty_event("COMPLETE_REGISTRATION"), "Complete registration");
        assert_eq!(pretty_event("LEAD"), "Lead");
        assert_eq!(pretty_event("cliqueCheckoutOut26"), "cliqueCheckoutOut26");
        assert_eq!(
            describe_conversion_rule(r#"{"and":[{"event":{"eq":"Purchase"}},{"or":[{"product_id":{"i_contains":"8355393"}}]}]}"#),
            "Purchase where product_id contains 8355393"
        );
        assert_eq!(describe_conversion_rule(&conversion_rule("Lead", "obrigado").to_string()), "Lead where url contains obrigado");
        let lib = Library::default();
        let a = json!({"subtype": "ENGAGEMENT", "rule": "{\"inclusions\":{\"operator\":\"or\",\"rules\":[{\"event_sources\":[{\"type\":\"page\",\"id\":100000000000002}],\"retention_seconds\":2592000,\"filter\":{\"operator\":\"and\",\"filters\":[{\"field\":\"event\",\"operator\":\"eq\",\"value\":\"page_engaged\"}]}}]}}",
            "approximate_count_lower_bound": 1200, "approximate_count_upper_bound": 1500});
        let a = a.as_object().unwrap();
        assert_eq!(audience_type(a), "Engagement");
        assert_eq!(audience_size(a), "1.2K – 1.5K");
        assert_eq!(
            describe_audience_rule(a, &lib, &HashMap::new()),
            ["Include: Facebook Page 100000000000002 · engaged with the Page · 30 days"]
        );
        let pages = HashMap::from([("100000000000002".to_string(), "Example Clinic".to_string())]);
        assert_eq!(describe_audience_rule(a, &lib, &pages), ["Include: Facebook Page Example Clinic · engaged with the Page · 30 days"]);
        let w = json!({"rule": website_rule("123", "", "obrigado", 14)});
        assert_eq!(describe_audience_rule(w.as_object().unwrap(), &lib, &pages), ["Include: pixel 123 where url contains obrigado · 14 days"]);
        let all = json!({"rule": website_rule("123", "", "", 180)});
        assert_eq!(all["rule"]["inclusions"]["rules"][0]["filter"]["filters"], json!([{"field": "url", "operator": "i_contains", "value": ""}]));
        assert_eq!(describe_audience_rule(all.as_object().unwrap(), &lib, &pages), ["Include: pixel 123 · visited any page · 180 days"]);
        // Nested groups, as Ads Manager writes them.
        let nested = json!({"rule": {"inclusions": {"operator": "or", "rules": [{"event_sources": [{"type": "pixel", "id": 1}],
            "retention_seconds": 2_592_000, "filter": {"operator": "and", "filters": [
                {"operator": "or", "filters": [{"field": "url", "operator": "i_contains", "value": "a.com/x"},
                                               {"field": "url", "operator": "i_contains", "value": "b.com/y"}]},
                {"field": "event", "operator": "eq", "value": "PageView"}]}}]},
            "exclusions": {"operator": "or", "rules": [{"event_sources": [{"type": "pixel", "id": 1}], "retention_seconds": 864_000,
                "filter": {"operator": "and", "filters": [{"operator": "or", "filters": [{"field": "event", "operator": "eq", "value": "Purchase"}]}]}}]}}});
        assert_eq!(
            describe_audience_rule(nested.as_object().unwrap(), &lib, &pages),
            [
                "Include: pixel 1 where (url contains a.com/x or url contains b.com/y) and event = PageView · 30 days",
                "Exclude: pixel 1 where event = Purchase · 10 days"
            ]
        );
        let w = website_rule("123", "Purchase", "", 30);
        assert_eq!(w["inclusions"]["rules"][0]["retention_seconds"], json!(2_592_000));
        assert_eq!(w["inclusions"]["rules"][0]["filter"]["filters"][0]["value"], json!("Purchase"));
    }
}
