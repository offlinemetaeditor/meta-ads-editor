//! Analytics: what campaigns, ad sets and ads spent and got in a period (Meta's
//! insights), for the editor's Analytics mode and `mae stats`. Only reads Meta. The
//! answers are kept in `insights\act_<id>.json` in the data folder, so numbers read once
//! show offline too.
//!
//! What Meta answers (Graph v26, checked on 14/11/2026):
//! - `act_X/insights?level=campaign|adset|ad` gives one row per item, every number as a
//!   string ("109.29", "1405"), with the period's `date_start` and `date_stop` (the
//!   account's own days). Money is in the currency's units, not in its minor unit as
//!   budgets are.
//! - Without a filter, items that did not deliver come too, all zeros: the filter
//!   `impressions > 0` leaves them out.
//! - `results` and `cost_per_result` are Ads Manager's Results: the event the ad set
//!   optimizes for, `[{"indicator": "actions:offsite_conversion.fb_pixel_purchase",
//!   "values": [{"value": "59", "attribution_windows": ["default"]}]}]`. With none in the
//!   period the indicator comes without `values`. For reach the cost is per 1,000 people.
//! - `use_unified_attribution_setting=true` counts conversions with each ad set's own
//!   attribution setting, as Ads Manager does.
//! - A field Meta does not know fails the whole call (#100 "x is not valid for fields
//!   param"): the call goes again without it, and its columns stay empty.
//! - Purchases are Meta's `purchase` action only, never added to `omni_purchase` or
//!   `offsite_conversion.fb_pixel_purchase` (the same sales counted again).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{GResult, Graph, GraphError};
use crate::library::Library;
use crate::model::{self, Kind, Workspace};
use crate::view::{Cell, SortKey, SortSpec};

// ---------------------------------------------------------------------------
// Periods
// ---------------------------------------------------------------------------

/// Ads Manager's date presets, as Meta's API names them. Meta works their days out in
/// the ad account's time zone; "last N days" leave today out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Preset {
    Today,
    Yesterday,
    Last3,
    Last7,
    Last14,
    Last28,
    Last30,
    Last90,
    ThisWeek,
    LastWeek,
    ThisMonth,
    LastMonth,
    ThisYear,
    Maximum,
}

impl Preset {
    pub const ALL: [Preset; 14] = [
        Preset::Today,
        Preset::Yesterday,
        Preset::Last3,
        Preset::Last7,
        Preset::Last14,
        Preset::Last28,
        Preset::Last30,
        Preset::Last90,
        Preset::ThisWeek,
        Preset::LastWeek,
        Preset::ThisMonth,
        Preset::LastMonth,
        Preset::ThisYear,
        Preset::Maximum,
    ];

    /// Meta's `date_preset`.
    pub fn api(self) -> &'static str {
        match self {
            Preset::Today => "today",
            Preset::Yesterday => "yesterday",
            Preset::Last3 => "last_3d",
            Preset::Last7 => "last_7d",
            Preset::Last14 => "last_14d",
            Preset::Last28 => "last_28d",
            Preset::Last30 => "last_30d",
            Preset::Last90 => "last_90d",
            Preset::ThisWeek => "this_week_mon_today",
            Preset::LastWeek => "last_week_mon_sun",
            Preset::ThisMonth => "this_month",
            Preset::LastMonth => "last_month",
            Preset::ThisYear => "this_year",
            Preset::Maximum => "maximum",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Preset::Today => "Today",
            Preset::Yesterday => "Yesterday",
            Preset::Last3 => "Last 3 days",
            Preset::Last7 => "Last 7 days",
            Preset::Last14 => "Last 14 days",
            Preset::Last28 => "Last 28 days",
            Preset::Last30 => "Last 30 days",
            Preset::Last90 => "Last 90 days",
            Preset::ThisWeek => "This week",
            Preset::LastWeek => "Last week",
            Preset::ThisMonth => "This month",
            Preset::LastMonth => "Last month",
            Preset::ThisYear => "This year",
            Preset::Maximum => "Maximum",
        }
    }

    /// First and last day on the account's `today` (None: Maximum, from the first ad on).
    pub fn dates(self, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
        let back = |n: i64| Some((today - Duration::days(n), today - Duration::days(1)));
        let monday = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
        let first = today.with_day(1).unwrap_or(today);
        match self {
            Preset::Today => Some((today, today)),
            Preset::Yesterday => back(1),
            Preset::Last3 => back(3),
            Preset::Last7 => back(7),
            Preset::Last14 => back(14),
            Preset::Last28 => back(28),
            Preset::Last30 => back(30),
            Preset::Last90 => back(90),
            Preset::ThisWeek => Some((monday, today)),
            Preset::LastWeek => Some((monday - Duration::days(7), monday - Duration::days(1))),
            Preset::ThisMonth => Some((first, today)),
            Preset::LastMonth => {
                let end = first - Duration::days(1);
                Some((end.with_day(1).unwrap_or(end), end))
            }
            Preset::ThisYear => Some((NaiveDate::from_ymd_opt(today.year(), 1, 1).unwrap_or(today), today)),
            Preset::Maximum => None,
        }
    }
}

/// The days the numbers cover: a preset, or chosen days (both included).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Period {
    Preset(Preset),
    Range(NaiveDate, NaiveDate),
}

impl Default for Period {
    fn default() -> Self {
        Period::Preset(Preset::Last7)
    }
}

const DAY: &str = "%Y-%m-%d";

impl Period {
    /// How it is saved: Meta's preset name, or "2026-11-01..2026-11-13".
    pub fn key(&self) -> String {
        match self {
            Period::Preset(p) => p.api().to_string(),
            Period::Range(a, b) => format!("{}..{}", a.format(DAY), b.format(DAY)),
        }
    }

    /// A saved key, or what someone typed: a preset ("last_7d", "today") or two days
    /// ("2026-11-01..2026-11-13"; one day alone is that day).
    pub fn parse(s: &str) -> Option<Period> {
        let s = s.trim();
        if let Some(p) = Preset::ALL.iter().find(|p| p.api().eq_ignore_ascii_case(s)) {
            return Some(Period::Preset(*p));
        }
        let day = |t: &str| NaiveDate::parse_from_str(t.trim(), DAY).ok();
        match s.split_once("..") {
            Some((a, b)) => {
                let (a, b) = (day(a)?, day(b)?);
                Some(if a <= b { Period::Range(a, b) } else { Period::Range(b, a) })
            }
            None => day(s).map(|d| Period::Range(d, d)),
        }
    }

    /// A saved key, or the default when it cannot be read.
    pub fn from_key(s: &str) -> Period {
        Period::parse(s).unwrap_or_default()
    }

    pub fn dates(&self, today: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
        match self {
            Period::Preset(p) => p.dates(today),
            Period::Range(a, b) => Some((*a, *b)),
        }
    }

    /// "Last 7 days", or the chosen days ("1–13 Nov 2026").
    pub fn label(&self) -> String {
        match self {
            Period::Preset(p) => p.label().to_string(),
            Period::Range(a, b) => days_text(*a, *b),
        }
    }

    /// What Meta takes: `date_preset`, or `time_range` with both days.
    pub fn params(&self) -> Vec<(&'static str, String)> {
        match self {
            Period::Preset(p) => vec![("date_preset", p.api().to_string())],
            Period::Range(a, b) => {
                vec![("time_range", json!({"since": a.format(DAY).to_string(), "until": b.format(DAY).to_string()}).to_string())]
            }
        }
    }

    /// Ends today or later: the numbers still change.
    pub fn includes_today(&self, today: NaiveDate) -> bool {
        match self {
            Period::Preset(Preset::Maximum) => true,
            _ => self.dates(today).is_some_and(|(_, b)| b >= today),
        }
    }

    /// Ends yesterday or later: Meta still adds late conversions and adjusts spend.
    fn recent(&self, today: NaiveDate) -> bool {
        match self {
            Period::Preset(Preset::Maximum) => true,
            _ => self.dates(today).is_some_and(|(_, b)| b >= today - Duration::days(1)),
        }
    }
}

/// "13 Nov 2026", "1–13 Nov 2026", "28 Oct – 3 Nov 2026", "28 Dec 2025 – 3 Jan 2026".
pub fn days_text(a: NaiveDate, b: NaiveDate) -> String {
    if a == b {
        a.format("%-d %b %Y").to_string()
    } else if a.year() != b.year() {
        format!("{} – {}", a.format("%-d %b %Y"), b.format("%-d %b %Y"))
    } else if a.month() != b.month() {
        format!("{} – {}", a.format("%-d %b"), b.format("%-d %b %Y"))
    } else {
        format!("{}–{}", a.format("%-d"), b.format("%-d %b %Y"))
    }
}

/// The ad account's today. Meta writes times in the account's time zone, so the newest
/// `updated_time` among its campaigns carries the account's offset; this computer's day
/// when there is none.
pub fn account_today(ws: &Workspace) -> NaiveDate {
    let newest = ws.of_kind(Kind::Campaign).filter_map(|e| crate::times::parse(e.str("updated_time"))).max();
    match newest {
        Some(t) => Utc::now().with_timezone(t.offset()).date_naive(),
        None => Local::now().date_naive(),
    }
}

/// How a chart groups the days of a period.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    #[default]
    Day,
    Week,
    Month,
}

impl Step {
    /// A bar per day up to about three months, per week up to a year, per month beyond.
    pub fn for_period(period: &Period, today: NaiveDate) -> Step {
        match period.dates(today).map(|(a, b)| (b - a).num_days() + 1) {
            Some(..=92) => Step::Day,
            Some(93..=400) => Step::Week,
            _ => Step::Month,
        }
    }

    fn api(self) -> &'static str {
        match self {
            Step::Day => "1",
            Step::Week => "7",
            Step::Month => "monthly",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Step::Day => "day",
            Step::Week => "week",
            Step::Month => "month",
        }
    }
}

// ---------------------------------------------------------------------------
// The numbers of one item
// ---------------------------------------------------------------------------

/// What one item (or the whole account) did in a period. Counts are kept as numbers
/// with decimals because Meta sends some that way (purchase values).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Metrics {
    /// Amount spent, in the currency's units ("109.29"), without taxes.
    pub spend: f64,
    pub impressions: f64,
    /// People reached. Each person counts once, so reach does not add up across rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reach: Option<f64>,
    /// Every click (links, reactions, profile, "see more"…).
    pub clicks: f64,
    pub link_clicks: f64,
    /// What Ads Manager's Results count: Meta's indicator, e.g.
    /// "actions:offsite_conversion.fb_pixel_purchase". "*" when the rows added up count
    /// different things.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub result_type: String,
    /// How many results (None: no result type, or several).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub results: Option<f64>,
    /// Meta's cost per result (per 1,000 for reach and impressions).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_per_result: Option<f64>,
    /// Every action Meta counted, by type ("link_click", "purchase", "lead"…).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub actions: BTreeMap<String, f64>,
    /// The value of those actions (what the purchases were worth).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, f64>,
    /// Video plays to the end, or of at least 15 seconds.
    pub thruplays: f64,
    /// Ads only: Meta's rankings against ads competing for the same people
    /// ("ABOVE_AVERAGE", "AVERAGE", "BELOW_AVERAGE_35"…; "UNKNOWN" under 500 impressions).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub quality: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub engagement_rank: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub conversion_rank: String,
}

fn num(v: &Value) -> f64 {
    match v {
        Value::String(s) => s.trim().parse().unwrap_or(0.0),
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn field(row: &Value, k: &str) -> f64 {
    row.get(k).map_or(0.0, num)
}

fn text_of(row: &Value, k: &str) -> String {
    match row.get(k) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// `[{"action_type": "link_click", "value": "31"}, …]` by type.
fn by_type(row: &Value, k: &str) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for a in row.get(k).and_then(Value::as_array).into_iter().flatten() {
        if let Some(t) = a.get("action_type").and_then(Value::as_str) {
            *out.entry(t.to_string()).or_insert(0.0) += a.get("value").map_or(0.0, num);
        }
    }
    out
}

/// `results` / `cost_per_result`: the indicators, and the value of the first one (its
/// default attribution window). No `values` means none in the period.
fn indicator(row: &Value, k: &str) -> (Vec<String>, Option<f64>) {
    let list = row.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let names: Vec<String> = list.iter().filter_map(|r| r.get("indicator").and_then(Value::as_str)).map(str::to_string).collect();
    let value = list.first().map(|r| {
        let values = r.get("values").and_then(Value::as_array).cloned().unwrap_or_default();
        let pick = values
            .iter()
            .find(|v| v.get("attribution_windows").and_then(Value::as_array).is_some_and(|w| w.iter().any(|x| x == "default")))
            .or_else(|| values.first());
        pick.and_then(|v| v.get("value")).map_or(0.0, num)
    });
    (names, value)
}

impl Metrics {
    /// One row of Meta's answer.
    pub fn from_row(row: &Value) -> Metrics {
        let (types, results) = indicator(row, "results");
        let (_, cost) = indicator(row, "cost_per_result");
        let several = types.len() > 1;
        let reach = row.get("reach").map(num);
        let thru = by_type(row, "video_thruplay_watched_actions");
        Metrics {
            spend: field(row, "spend"),
            impressions: field(row, "impressions"),
            reach,
            clicks: field(row, "clicks"),
            link_clicks: field(row, "inline_link_clicks"),
            result_type: if several { "*".into() } else { types.first().cloned().unwrap_or_default() },
            results: if several || types.is_empty() { None } else { results },
            // Without results Meta sends no cost; one is worked out when shown.
            cost_per_result: if several { None } else { cost.filter(|_| results.is_some_and(|r| r > 0.0)) },
            actions: by_type(row, "actions"),
            values: by_type(row, "action_values"),
            thruplays: thru.values().sum(),
            quality: text_of(row, "quality_ranking"),
            engagement_rank: text_of(row, "engagement_rate_ranking"),
            conversion_rank: text_of(row, "conversion_rate_ranking"),
        }
    }

    pub fn delivered(&self) -> bool {
        self.impressions > 0.0 || self.spend > 0.0
    }

    pub fn action(&self, t: &str) -> f64 {
        self.actions.get(t).copied().unwrap_or(0.0)
    }

    /// Meta's `lead` counts every lead (its forms and the website's); without it, the two
    /// parts.
    pub fn leads(&self) -> f64 {
        match self.actions.get("lead") {
            Some(v) => *v,
            None => self.action("onsite_conversion.lead_grouped") + self.action("offsite_conversion.fb_pixel_lead"),
        }
    }

    /// Meta's `purchase` only: `omni_purchase` and the pixel's purchases are the same sales.
    pub fn purchases(&self) -> f64 {
        self.action("purchase")
    }

    pub fn revenue(&self) -> f64 {
        self.values.get("purchase").copied().unwrap_or(0.0)
    }

    pub fn frequency(&self) -> Option<f64> {
        self.reach.filter(|r| *r > 0.0).map(|r| self.impressions / r)
    }

    /// Clicks per impression, in %.
    pub fn ctr(&self) -> Option<f64> {
        share(self.clicks, self.impressions)
    }

    pub fn link_ctr(&self) -> Option<f64> {
        share(self.link_clicks, self.impressions)
    }

    /// 3-second video plays per impression, in % (the hook rate).
    pub fn hook_rate(&self) -> Option<f64> {
        let plays = self.action("video_view");
        (plays > 0.0).then(|| share(plays, self.impressions)).flatten()
    }

    pub fn cpm(&self) -> Option<f64> {
        (self.impressions > 0.0).then(|| self.spend / self.impressions * 1000.0)
    }

    /// What each of `n` cost. Spent with none of them: infinite (shown as "—", sorted as
    /// the most expensive).
    pub fn cost_of(&self, n: f64) -> Option<f64> {
        if self.spend <= 0.0 {
            None
        } else if n <= 0.0 {
            Some(f64::INFINITY)
        } else {
            Some(self.spend / n)
        }
    }

    /// Meta's cost per result, or worked out from the results (per 1,000 for reach and
    /// impressions, as Meta does).
    pub fn cpr(&self) -> Option<f64> {
        if let Some(c) = self.cost_per_result {
            return Some(c);
        }
        let r = self.results?;
        let per = if matches!(result_key(&self.result_type), "reach" | "impressions") { 1000.0 } else { 1.0 };
        self.cost_of(r / per)
    }

    pub fn roas(&self) -> Option<f64> {
        (self.spend > 0.0).then(|| self.revenue() / self.spend)
    }

    /// Several rows added up. Reach only for a single row (people seen by two rows would
    /// count twice); Results only when every row counts the same thing.
    pub fn total<'a>(rows: impl IntoIterator<Item = &'a Metrics>) -> Metrics {
        let mut t = Metrics::default();
        let mut n = 0;
        let mut types: Vec<&str> = Vec::new();
        for m in rows {
            n += 1;
            t.spend += m.spend;
            t.impressions += m.impressions;
            t.clicks += m.clicks;
            t.link_clicks += m.link_clicks;
            t.thruplays += m.thruplays;
            for (k, v) in &m.actions {
                *t.actions.entry(k.clone()).or_insert(0.0) += v;
            }
            for (k, v) in &m.values {
                *t.values.entry(k.clone()).or_insert(0.0) += v;
            }
            if let Some(r) = m.results {
                t.results = Some(t.results.unwrap_or(0.0) + r);
            }
            if !m.result_type.is_empty() && !types.contains(&m.result_type.as_str()) {
                types.push(&m.result_type);
            }
            t.reach = if n == 1 { m.reach } else { None };
            if n == 1 {
                t.cost_per_result = m.cost_per_result;
                t.quality = m.quality.clone();
                t.engagement_rank = m.engagement_rank.clone();
                t.conversion_rank = m.conversion_rank.clone();
            }
        }
        if n > 1 {
            t.cost_per_result = None;
            t.quality.clear();
            t.engagement_rank.clear();
            t.conversion_rank.clear();
        }
        match types.as_slice() {
            [] => t.results = None,
            [one] if *one != "*" => t.result_type = one.to_string(),
            _ => {
                t.result_type = "*".into();
                t.results = None;
            }
        }
        t
    }
}

fn share(part: f64, of: f64) -> Option<f64> {
    (of > 0.0).then(|| part / of * 100.0)
}

/// The action type of an indicator: "actions:offsite_conversion.fb_pixel_lead" →
/// "offsite_conversion.fb_pixel_lead".
pub fn result_key(indicator: &str) -> &str {
    indicator.rsplit_once(':').map_or(indicator, |(_, t)| t)
}

/// What a result is, in Ads Manager's words: "Purchases", "Website leads", a custom
/// event's own name ("leadQuiz"), a custom conversion's name.
pub fn result_label(indicator: &str, lib: &Library) -> String {
    if indicator == "*" {
        return "Different results".into();
    }
    let t = result_key(indicator);
    if let Some(event) = t.strip_prefix("offsite_conversion.fb_pixel_custom.") {
        return event.to_string();
    }
    if let Some(id) = t.strip_prefix("offsite_conversion.custom.") {
        return lib
            .conversions
            .iter()
            .find(|c| crate::library::text(c, "id") == id)
            .map(|c| crate::library::text(c, "name"))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Custom conversion {id}"));
    }
    let words = match t {
        "" => "",
        "purchase" | "omni_purchase" | "offsite_conversion.fb_pixel_purchase" | "onsite_web_purchase" => "Purchases",
        "lead" => "Leads",
        "offsite_conversion.fb_pixel_lead" => "Website leads",
        "onsite_conversion.lead_grouped" | "leadgen_grouped" | "leadgen.other" => "On-Facebook leads",
        "complete_registration" | "offsite_conversion.fb_pixel_complete_registration" | "omni_complete_registration" => "Registrations",
        "initiate_checkout" | "offsite_conversion.fb_pixel_initiate_checkout" | "omni_initiated_checkout" => "Checkouts initiated",
        "add_to_cart" | "offsite_conversion.fb_pixel_add_to_cart" | "omni_add_to_cart" => "Adds to cart",
        "add_payment_info" | "offsite_conversion.fb_pixel_add_payment_info" => "Payment info added",
        "view_content" | "offsite_conversion.fb_pixel_view_content" | "omni_view_content" => "Content views",
        "offsite_conversion.fb_pixel_search" | "search" => "Searches",
        "contact" | "offsite_conversion.fb_pixel_contact" => "Contacts",
        "schedule" | "offsite_conversion.fb_pixel_schedule" => "Schedules",
        "subscribe" | "offsite_conversion.fb_pixel_subscribe" => "Subscriptions",
        "start_trial" | "offsite_conversion.fb_pixel_start_trial" => "Trials started",
        "landing_page_view" | "omni_landing_page_view" => "Landing page views",
        "link_click" => "Link clicks",
        "post_engagement" => "Post engagements",
        "page_engagement" => "Page engagements",
        "like" | "onsite_conversion.post_net_like" => "Follows or likes",
        "video_view" => "3-second video plays",
        "video_thruplay_watched_actions" | "thruplay" => "ThruPlays",
        "reach" => "Reach",
        "impressions" => "Impressions",
        "onsite_conversion.messaging_conversation_started_7d" => "Messaging conversations started",
        "onsite_conversion.messaging_first_reply" => "New messaging contacts",
        "onsite_conversion.post_save" => "Post saves",
        "omni_app_install" | "mobile_app_install" | "app_install" => "App installs",
        other => return model::humanize(other.rsplit('.').next().unwrap_or(other)),
    };
    words.to_string()
}

/// Meta's ranking in words: "Above average", "Below average (bottom 35%)".
pub fn ranking_text(r: &str) -> String {
    match r {
        "" | "UNKNOWN" => String::new(),
        "ABOVE_AVERAGE" => "Above average".into(),
        "AVERAGE" => "Average".into(),
        other => match other.strip_prefix("BELOW_AVERAGE_") {
            Some(n) => format!("Below average (bottom {n}%)"),
            None => model::humanize(other),
        },
    }
}

/// A ranking as a number to sort by (higher is better).
fn ranking_sort(r: &str) -> SortKey {
    match r {
        "ABOVE_AVERAGE" => SortKey::Num(3.0),
        "AVERAGE" => SortKey::Num(2.0),
        other => match other.strip_prefix("BELOW_AVERAGE_").and_then(|n| n.parse::<f64>().ok()) {
            Some(n) => SortKey::Num(1.0 + n / 100.0),
            None => SortKey::Empty,
        },
    }
}

// ---------------------------------------------------------------------------
// Text
// ---------------------------------------------------------------------------

/// "1234567" → "1,234,567".
fn grouped(int: u64) -> String {
    let s = int.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A number with thousands separators and `decimals` decimals: "1,234.56".
pub fn number_text(v: f64, decimals: usize) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    let sign = if v < 0.0 { "-" } else { "" };
    let factor = 10f64.powi(decimals as i32);
    let scaled = (v.abs() * factor).round();
    let int = (scaled / factor).trunc() as u64;
    let frac = (scaled - int as f64 * factor).round() as u64;
    if decimals == 0 {
        format!("{sign}{}", grouped(int))
    } else {
        format!("{sign}{}.{:0width$}", grouped(int), frac, width = decimals)
    }
}

pub fn count_text(v: f64) -> String {
    number_text(v, 0)
}

/// "2.21%".
pub fn pct_text(v: f64) -> String {
    format!("{}%", number_text(v, 2))
}

fn currency_symbol(currency: &str) -> String {
    match currency {
        "BRL" => "R$".into(),
        "USD" => "$".into(),
        "EUR" => "€".into(),
        "GBP" => "£".into(),
        "" => String::new(),
        other => format!("{other} "),
    }
}

/// "R$1,234.56"; currencies without cents (JPY, CLP…) show none.
pub fn money_text(v: f64, currency: &str) -> String {
    if !v.is_finite() {
        return "—".into();
    }
    let decimals = if model::currency_offset(currency) == 1 { 0 } else { 2 };
    let sign = if v < 0.0 { "-" } else { "" };
    format!("{sign}{}{}", currency_symbol(currency), number_text(v.abs(), decimals))
}

// ---------------------------------------------------------------------------
// Columns
// ---------------------------------------------------------------------------

/// Columns that hold numbers from Meta (the others are the items' settings).
pub fn is_metric(col: &str) -> bool {
    col.starts_with("m_")
}

/// Numbers that read best biggest first when their column is clicked.
pub fn sorts_descending(col: &str) -> bool {
    is_metric(col) && !matches!(col, "m_cpr" | "m_cpc" | "m_cpc_link" | "m_cpm" | "m_cost_lpv" | "m_cpl" | "m_cost_purchase")
}

/// The columns Analytics mode starts with: the numbers right after the name and the
/// on/off switch (they are what the mode is for), the settings that explain them after.
pub fn default_columns(kind: Kind) -> Vec<String> {
    let ids: &[&str] = match kind {
        Kind::Campaign => &[
            "name", "status", "m_spend", "m_results", "m_cpr", "m_impressions", "m_reach", "m_frequency", "m_cpm", "m_link_clicks",
            "m_ctr_link", "m_cpc_link", "delivery", "budget",
        ],
        Kind::AdSet => &[
            "name", "status", "m_spend", "m_results", "m_cpr", "m_impressions", "m_reach", "m_frequency", "m_cpm", "m_link_clicks",
            "m_ctr_link", "m_cpc_link", "delivery", "budget", "campaign",
        ],
        Kind::Ad => &[
            "preview", "name", "status", "m_spend", "m_results", "m_cpr", "m_impressions", "m_reach", "m_cpm", "m_link_clicks", "m_ctr_link",
            "m_cpc_link", "m_quality", "delivery", "adset",
        ],
        Kind::Creative => &[],
    };
    ids.iter().map(|s| s.to_string()).collect()
}

/// Analytics mode sorts by amount spent, biggest first, until a column is clicked.
pub fn default_sorts() -> HashMap<Kind, SortSpec> {
    [Kind::Campaign, Kind::AdSet, Kind::Ad].into_iter().map(|k| (k, SortSpec { column: "m_spend".into(), ascending: false })).collect()
}

fn money_cell(v: Option<f64>, currency: &str) -> Cell {
    match v {
        None => Cell { text: String::new(), sort: SortKey::Empty, changed: false },
        Some(x) => Cell { text: money_text(x, currency), sort: SortKey::Num(x), changed: false },
    }
}

fn count_cell(v: f64) -> Cell {
    Cell { text: count_text(v), sort: SortKey::Num(v), changed: false }
}

fn ratio_cell(v: Option<f64>, text: impl Fn(f64) -> String) -> Cell {
    match v {
        None => Cell { text: String::new(), sort: SortKey::Empty, changed: false },
        Some(x) => Cell { text: text(x), sort: SortKey::Num(x), changed: false },
    }
}

/// The Results column: how many and of what ("59", "Purchases"). None: nothing to show.
pub fn results_parts(m: &Metrics, lib: &Library) -> Option<(String, String)> {
    if m.result_type == "*" {
        return Some(("—".into(), result_label("*", lib)));
    }
    let r = m.results?;
    Some((count_text(r), result_label(&m.result_type, lib)))
}

/// The value of a numbers column for one item. `m` None: the item did not deliver in
/// the period (or its numbers are not read yet): an empty cell, sorted last.
pub fn cell(m: Option<&Metrics>, col: &str, currency: &str, lib: &Library) -> Cell {
    let Some(m) = m else { return Cell { text: String::new(), sort: SortKey::Empty, changed: false } };
    let money = |v: Option<f64>| money_cell(v, currency);
    match col {
        "m_spend" => money(Some(m.spend)),
        "m_results" => match results_parts(m, lib) {
            Some((n, what)) => Cell { text: format!("{n} {what}"), sort: m.results.map_or(SortKey::Empty, SortKey::Num), changed: false },
            None => Cell { text: String::new(), sort: SortKey::Empty, changed: false },
        },
        "m_cpr" => money(m.cpr()),
        "m_impressions" => count_cell(m.impressions),
        "m_reach" => match m.reach {
            Some(r) => count_cell(r),
            None => ratio_cell(None, count_text),
        },
        "m_frequency" => ratio_cell(m.frequency(), |v| number_text(v, 2)),
        "m_cpm" => money(m.cpm()),
        "m_link_clicks" => count_cell(m.link_clicks),
        "m_ctr_link" => ratio_cell(m.link_ctr(), pct_text),
        "m_cpc_link" => money(m.cost_of(m.link_clicks)),
        "m_clicks" => count_cell(m.clicks),
        "m_ctr" => ratio_cell(m.ctr(), pct_text),
        "m_cpc" => money(m.cost_of(m.clicks)),
        "m_lpv" => count_cell(m.action("landing_page_view")),
        "m_cost_lpv" => money(m.cost_of(m.action("landing_page_view"))),
        "m_leads" => count_cell(m.leads()),
        "m_cpl" => money(m.cost_of(m.leads())),
        "m_checkouts" => count_cell(m.action("initiate_checkout")),
        "m_purchases" => count_cell(m.purchases()),
        "m_cost_purchase" => money(m.cost_of(m.purchases())),
        "m_revenue" => money(Some(m.revenue())),
        "m_roas" => ratio_cell(m.roas(), |v| number_text(v, 2)),
        "m_video_plays" => count_cell(m.action("video_view")),
        "m_hook" => ratio_cell(m.hook_rate(), pct_text),
        "m_thruplays" => count_cell(m.thruplays),
        "m_engagement" => count_cell(m.action("post_engagement")),
        "m_messages" => count_cell(m.action("onsite_conversion.messaging_conversation_started_7d")),
        "m_quality" => Cell { text: ranking_text(&m.quality), sort: ranking_sort(&m.quality), changed: false },
        "m_engagement_rank" => Cell { text: ranking_text(&m.engagement_rank), sort: ranking_sort(&m.engagement_rank), changed: false },
        "m_conversion_rank" => Cell { text: ranking_text(&m.conversion_rank), sort: ranking_sort(&m.conversion_rank), changed: false },
        _ => Cell { text: String::new(), sort: SortKey::Empty, changed: false },
    }
}

/// What the day-by-day chart can show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChartMetric {
    #[default]
    Spend,
    Results,
    CostPerResult,
    Impressions,
    Reach,
    LinkClicks,
    LinkCtr,
    LinkCpc,
    Cpm,
    Leads,
    Purchases,
    Revenue,
}

impl ChartMetric {
    pub const ALL: [ChartMetric; 12] = [
        ChartMetric::Spend,
        ChartMetric::Results,
        ChartMetric::CostPerResult,
        ChartMetric::Impressions,
        ChartMetric::Reach,
        ChartMetric::LinkClicks,
        ChartMetric::LinkCtr,
        ChartMetric::LinkCpc,
        ChartMetric::Cpm,
        ChartMetric::Leads,
        ChartMetric::Purchases,
        ChartMetric::Revenue,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ChartMetric::Spend => "Amount spent",
            ChartMetric::Results => "Results",
            ChartMetric::CostPerResult => "Cost per result",
            ChartMetric::Impressions => "Impressions",
            ChartMetric::Reach => "Reach",
            ChartMetric::LinkClicks => "Link clicks",
            ChartMetric::LinkCtr => "CTR (link)",
            ChartMetric::LinkCpc => "CPC (link)",
            ChartMetric::Cpm => "CPM",
            ChartMetric::Leads => "Leads",
            ChartMetric::Purchases => "Purchases",
            ChartMetric::Revenue => "Purchase value",
        }
    }

    /// The value for one day (None: nothing to show that day, e.g. a cost with no spend).
    pub fn value(self, m: &Metrics) -> Option<f64> {
        let v = match self {
            ChartMetric::Spend => Some(m.spend),
            ChartMetric::Results => Some(m.results.unwrap_or(0.0)),
            ChartMetric::CostPerResult => m.cpr(),
            ChartMetric::Impressions => Some(m.impressions),
            ChartMetric::Reach => Some(m.reach.unwrap_or(0.0)),
            ChartMetric::LinkClicks => Some(m.link_clicks),
            ChartMetric::LinkCtr => m.link_ctr(),
            ChartMetric::LinkCpc => m.cost_of(m.link_clicks),
            ChartMetric::Cpm => m.cpm(),
            ChartMetric::Leads => Some(m.leads()),
            ChartMetric::Purchases => Some(m.purchases()),
            ChartMetric::Revenue => Some(m.revenue()),
        };
        v.filter(|x| x.is_finite())
    }

    pub fn text(self, v: f64, currency: &str) -> String {
        match self {
            ChartMetric::Spend | ChartMetric::CostPerResult | ChartMetric::LinkCpc | ChartMetric::Cpm | ChartMetric::Revenue => {
                money_text(v, currency)
            }
            ChartMetric::LinkCtr => pct_text(v),
            _ => count_text(v),
        }
    }
}

// ---------------------------------------------------------------------------
// Reading from Meta
// ---------------------------------------------------------------------------

/// What a numbers row is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Account,
    Campaign,
    AdSet,
    Ad,
}

impl Level {
    pub const ALL: [Level; 4] = [Level::Account, Level::Campaign, Level::AdSet, Level::Ad];

    pub fn of(kind: Kind) -> Level {
        match kind {
            Kind::Campaign => Level::Campaign,
            Kind::AdSet => Level::AdSet,
            Kind::Ad | Kind::Creative => Level::Ad,
        }
    }

    fn api(self) -> &'static str {
        match self {
            Level::Account => "account",
            Level::Campaign => "campaign",
            Level::AdSet => "adset",
            Level::Ad => "ad",
        }
    }

    fn id_field(self) -> &'static str {
        match self {
            Level::Account => "account_id",
            Level::Campaign => "campaign_id",
            Level::AdSet => "adset_id",
            Level::Ad => "ad_id",
        }
    }
}

/// The numbers asked for every row.
const FIELDS: &[&str] = &[
    "spend",
    "impressions",
    "reach",
    "clicks",
    "inline_link_clicks",
    "actions",
    "action_values",
    "results",
    "cost_per_result",
    "video_thruplay_watched_actions",
];

/// Only ads have rankings.
const AD_FIELDS: &[&str] = &["quality_ranking", "engagement_rate_ranking", "conversion_rate_ranking"];

/// The numbers of every item of one level in a period, as read at one moment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rows {
    /// When Meta answered (RFC 3339, this computer's clock).
    pub fetched_at: String,
    /// The account's day then (a preset's days move on at its midnight).
    pub day: String,
    /// The period's first and last day as Meta counted them (empty: no row came).
    pub since: String,
    pub until: String,
    /// Item id → its numbers. Items that did not deliver have none.
    pub rows: HashMap<String, Metrics>,
    /// Fields Meta refused (an older API version): their columns stay empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

impl Rows {
    pub fn fetched(&self) -> Option<DateTime<Local>> {
        DateTime::parse_from_rfc3339(&self.fetched_at).ok().map(|t| t.with_timezone(&Local))
    }

    /// The period's days as Meta counted them.
    pub fn days(&self) -> Option<(NaiveDate, NaiveDate)> {
        let d = |s: &str| NaiveDate::parse_from_str(s, DAY).ok();
        Some((d(&self.since)?, d(&self.until)?))
    }
}

/// An item's numbers step by step (day, week or month) in a period.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Daily {
    pub fetched_at: String,
    pub day: String,
    pub step: Step,
    /// (first day of the step, its numbers), oldest first. With a step of one day, days
    /// without delivery are there with zeros.
    pub days: Vec<(String, Metrics)>,
    /// Fields Meta refused (an older API version).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

impl Daily {
    pub fn fetched(&self) -> Option<DateTime<Local>> {
        DateTime::parse_from_rfc3339(&self.fetched_at).ok().map(|t| t.with_timezone(&Local))
    }
}

/// Whether numbers read at `fetched_at` (on the account's day `day`) may have changed:
/// a preset read on another day covers other days now; a period that ends today changes
/// all the time (read again after 15 minutes), one that ended yesterday still gets late
/// conversions (after an hour). Older periods stay as read.
pub fn stale(fetched_at: &str, day: &str, period: &Period, today: NaiveDate, now: DateTime<Local>) -> bool {
    let Ok(at) = DateTime::parse_from_rfc3339(fetched_at) else { return true };
    let age = now.signed_duration_since(at.with_timezone(&Local));
    if matches!(period, Period::Preset(_)) && day != today.format(DAY).to_string() {
        return true;
    }
    if period.includes_today(today) {
        return age > Duration::minutes(15);
    }
    period.recent(today) && age > Duration::minutes(60)
}

/// Whether numbers read on the account's day `day` are for the days the period means
/// today: always for chosen days; for a preset, when its days did not move since ("last
/// week" stays the same days all week, "last 7 days" moves every day). Numbers that are
/// not for these days are read again; the others only on ⟳.
pub fn covers(day: &str, period: &Period, today: NaiveDate) -> bool {
    match period {
        Period::Range(..) => true,
        Period::Preset(p) => NaiveDate::parse_from_str(day, DAY)
            .is_ok_and(|then| then == today || p.dates(then).is_some_and(|d| Some(d) == p.dates(today))),
    }
}

/// Whether numbers read on the account's day `day`, at `at`, are still the ones to show:
/// for the days the period means today (`covers`), and not from before the last ⟳ of
/// the period (`wanted`).
pub fn still_good(day: &str, at: Option<DateTime<Local>>, period: &Period, today: NaiveDate, wanted: Option<DateTime<Local>>) -> bool {
    covers(day, period, today) && wanted.is_none_or(|w| at.is_some_and(|t| t >= w))
}

/// The levels a window showing `shown` reads now: that level and the account's total,
/// unless what is kept is still good (`still_good`). The first read of a period also
/// brings the other levels when `others` (the account is far from its limit), so
/// switching to them is instant. Time passing alone reads nothing again.
pub fn levels_to_read(cache: &Cache, period: &Period, today: NaiveDate, shown: Level, others: bool, wanted: Option<DateTime<Local>>) -> Vec<Level> {
    let key = period.key();
    let first_read = !Level::ALL.into_iter().any(|l| cache.rows(&key, l).is_some_and(|r| covers(&r.day, period, today)));
    std::iter::once(shown)
        .chain(Level::ALL.into_iter().filter(|l| *l != shown && (*l == Level::Account || (others && first_read))))
        .filter(|l| !cache.rows(&key, *l).is_some_and(|r| still_good(&r.day, r.fetched(), period, today, wanted)))
        .collect()
}

/// The field a #100 "x is not valid for fields param" names.
fn refused_field(e: &GraphError) -> Option<String> {
    let a = e.api().filter(|a| a.code == 100)?;
    let m = a.message.trim();
    let m = m.strip_prefix("(#100)").unwrap_or(m).trim();
    let name = m.split_once(" is not valid for fields param")?.0.trim();
    (!name.is_empty() && !name.contains(' ')).then(|| name.to_string())
}

/// Every row of `path` with `fields`; a field Meta does not know is dropped and the call
/// made again. `skip`: fields Meta already refused with this API version, left out from
/// the start (each refusal costs a call). Returns the rows and the fields left out.
fn rows_of(g: &Graph, path: &str, base: &[(&'static str, String)], fields: &[&str], skip: &[String]) -> GResult<(Vec<Value>, Vec<String>)> {
    let (mut missing, mut fields): (Vec<String>, Vec<String>) = fields.iter().map(|s| s.to_string()).partition(|f| skip.contains(f));
    let mut refused = 0;
    loop {
        let mut params: Vec<(&str, String)> = base.to_vec();
        params.push(("fields", fields.join(",")));
        match g.get_all(path, &params, 500, &mut |_| {}) {
            Ok(rows) => return Ok((rows, missing)),
            Err(e) => match refused_field(&e) {
                Some(f) if fields.contains(&f) && refused < 6 => {
                    refused += 1;
                    fields.retain(|x| *x != f);
                    missing.push(f);
                }
                _ => return Err(e),
            },
        }
    }
}

fn base_params(period: &Period) -> Vec<(&'static str, String)> {
    let mut p = period.params();
    p.push(("use_unified_attribution_setting", "true".into()));
    p
}

fn now_text() -> String {
    Local::now().to_rfc3339()
}

/// The numbers of every item of a level (or the account's total) in a period. `today`
/// is the account's day (`account_today`). Items that did not deliver are left out.
/// `skip`: fields Meta refused before (`Cache::refused`).
pub fn fetch(g: &Graph, account: &str, level: Level, period: &Period, today: NaiveDate, skip: &[String]) -> GResult<Rows> {
    let account = model::normalize_account(account);
    let mut base = base_params(period);
    base.push(("level", level.api().to_string()));
    base.push(("filtering", json!([{"field": "impressions", "operator": "GREATER_THAN", "value": 0}]).to_string()));
    let mut fields: Vec<&str> = vec![level.id_field()];
    fields.extend_from_slice(FIELDS);
    if level == Level::Ad {
        fields.extend_from_slice(AD_FIELDS);
    }
    let (rows, missing) = rows_of(g, &format!("{account}/insights"), &base, &fields, skip)?;
    let mut out = Rows { fetched_at: now_text(), day: today.format(DAY).to_string(), missing, ..Default::default() };
    for row in &rows {
        let id = match level {
            Level::Account => account.clone(),
            _ => text_of(row, level.id_field()),
        };
        if id.is_empty() {
            continue;
        }
        if out.since.is_empty() {
            out.since = text_of(row, "date_start");
            out.until = text_of(row, "date_stop");
        }
        out.rows.insert(id, Metrics::from_row(row));
    }
    if out.since.is_empty()
        && let Some((a, b)) = period.dates(today)
    {
        out.since = a.format(DAY).to_string();
        out.until = b.min(today).format(DAY).to_string();
    }
    Ok(out)
}

/// One item's numbers step by step (`node`: a campaign, ad set or ad id, or the account).
/// `days`: the period's days as Meta counted them, when known (to show days without
/// delivery as zeros).
pub fn fetch_daily(
    g: &Graph,
    node: &str,
    period: &Period,
    today: NaiveDate,
    days: Option<(NaiveDate, NaiveDate)>,
    skip: &[String],
) -> GResult<Daily> {
    let step = Step::for_period(period, today);
    let mut base = base_params(period);
    base.push(("time_increment", step.api().to_string()));
    let (rows, missing) = rows_of(g, &format!("{node}/insights"), &base, FIELDS, skip)?;
    let mut got: BTreeMap<String, Metrics> = BTreeMap::new();
    for row in &rows {
        let d = text_of(row, "date_start");
        if !d.is_empty() {
            got.insert(d, Metrics::from_row(row));
        }
    }
    let span = days.or_else(|| period.dates(today)).map(|(a, b)| (a, b.min(today)));
    let days = match (step, span) {
        (Step::Day, Some((a, b))) if a <= b => {
            let mut out = Vec::new();
            let mut d = a;
            while d <= b {
                let key = d.format(DAY).to_string();
                let m = got.remove(&key).unwrap_or_default();
                out.push((key, m));
                d += Duration::days(1);
            }
            // Days Meta named outside the expected span still count.
            out.extend(got);
            out.sort_by(|x, y| x.0.cmp(&y.0));
            out
        }
        _ => got.into_iter().collect(),
    };
    Ok(Daily { fetched_at: now_text(), day: today.format(DAY).to_string(), step, days, missing })
}

// ---------------------------------------------------------------------------
// Kept on this computer
// ---------------------------------------------------------------------------

/// What was read for one period.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PeriodData {
    /// `Period::key`.
    pub period: String,
    pub levels: BTreeMap<Level, Rows>,
    /// Item id (or the account id) → its numbers step by step.
    pub daily: BTreeMap<String, Daily>,
}

/// Periods kept per account, and items with their day by day kept per period.
const KEEP_PERIODS: usize = 10;
const KEEP_DAILY: usize = 40;

/// The numbers read for one account, most recently read period first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cache {
    pub periods: Vec<PeriodData>,
    /// API version → fields Meta refused with it: later reads leave them out from the
    /// start instead of spending a refused call each time.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub refused: BTreeMap<String, Vec<String>>,
}

pub fn cache_path(account: &str) -> PathBuf {
    model::data_dir().join("insights").join(format!("{}.json", model::normalize_account(account)))
}

impl Cache {
    /// What is kept for the account (nothing when the file is missing or unreadable: it
    /// is only a copy of what Meta has).
    pub fn load(account: &str) -> Cache {
        model::read_file(&cache_path(account)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    fn period(&self, key: &str) -> Option<&PeriodData> {
        self.periods.iter().find(|p| p.period == key)
    }

    /// The period's entry, moved to the front (most recently read).
    fn period_mut(&mut self, key: &str) -> &mut PeriodData {
        let i = match self.periods.iter().position(|p| p.period == key) {
            Some(i) => i,
            None => {
                self.periods.push(PeriodData { period: key.to_string(), ..Default::default() });
                self.periods.len() - 1
            }
        };
        let p = self.periods.remove(i);
        self.periods.insert(0, p);
        self.periods.truncate(KEEP_PERIODS);
        &mut self.periods[0]
    }

    pub fn rows(&self, period: &str, level: Level) -> Option<&Rows> {
        self.period(period).and_then(|p| p.levels.get(&level))
    }

    pub fn daily(&self, period: &str, id: &str) -> Option<&Daily> {
        self.period(period).and_then(|p| p.daily.get(id))
    }

    pub fn put_rows(&mut self, period: &str, level: Level, rows: Rows) {
        self.period_mut(period).levels.insert(level, rows);
    }

    /// Fields Meta refused with an API version (`Rows::missing`, `Daily::missing`).
    pub fn refused(&self, version: &str) -> Vec<String> {
        self.refused.get(version).cloned().unwrap_or_default()
    }

    pub fn note_refused(&mut self, version: &str, fields: &[String]) {
        if fields.is_empty() {
            return;
        }
        let list = self.refused.entry(version.to_string()).or_default();
        for f in fields {
            if !list.contains(f) {
                list.push(f.clone());
            }
        }
    }

    pub fn put_daily(&mut self, period: &str, id: &str, daily: Daily) {
        let p = self.period_mut(period);
        p.daily.insert(id.to_string(), daily);
        if p.daily.len() > KEEP_DAILY {
            // The oldest reads go first.
            let mut by_age: Vec<(String, String)> = p.daily.iter().map(|(k, d)| (d.fetched_at.clone(), k.clone())).collect();
            by_age.sort();
            for (_, k) in by_age.into_iter().take(p.daily.len() - KEEP_DAILY) {
                p.daily.remove(&k);
            }
        }
    }

    fn save(&self, account: &str) -> Result<()> {
        let path = cache_path(account);
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        std::fs::write(&tmp, serde_json::to_vec(self)?).with_context(|| format!("writing {}", tmp.display()))?;
        model::replace_file(&tmp, &path).with_context(|| format!("replacing {}", path.display()))
    }
}

/// Keep what was just read in the account's file, next to what is kept for other
/// periods. Threads of this program take turns; another program writing at the same
/// moment can make one of the two reads go missing from the file, which only means it is
/// read again some day.
pub fn store(account: &str, change: impl FnOnce(&mut Cache)) -> Result<()> {
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut c = Cache::load(account);
    change(&mut c);
    c.save(account)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, DAY).unwrap()
    }

    #[test]
    fn numbers_stay_good_while_a_presets_days_stay() {
        let (mon, tue) = (d("2026-11-16"), d("2026-11-17"));
        assert_eq!(mon.weekday(), chrono::Weekday::Mon);
        let p = |x| Period::Preset(x);
        assert!(covers("2026-11-16", &p(Preset::LastWeek), tue), "last week is the same days all week");
        assert!(!covers("2026-11-15", &p(Preset::LastWeek), mon), "but not across a Monday");
        assert!(covers("2026-11-01", &p(Preset::LastMonth), tue));
        assert!(!covers("2026-11-16", &p(Preset::Last7), tue), "last 7 days moved");
        assert!(covers("2026-11-17", &p(Preset::Last7), tue));
        assert!(!covers("2026-11-16", &p(Preset::ThisMonth), tue), "this month grows every day");
        assert!(covers("2026-11-17", &p(Preset::Maximum), tue) && !covers("2026-11-16", &p(Preset::Maximum), tue));
        assert!(covers("2026-10-01", &Period::Range(d("2026-09-01"), d("2026-09-30")), tue), "chosen days never move");
        assert!(!covers("", &p(Preset::Last7), tue));
    }

    #[test]
    fn only_what_has_no_good_numbers_is_read() {
        let today = d("2026-11-17");
        let last7 = Period::Preset(Preset::Last7);
        let key = last7.key();
        let mut c = Cache::default();
        // Nothing kept: the level shown and the account, and far from the limit the others.
        assert_eq!(levels_to_read(&c, &last7, today, Level::Campaign, true, None), [Level::Campaign, Level::Account, Level::AdSet, Level::Ad]);
        assert_eq!(levels_to_read(&c, &last7, today, Level::Campaign, false, None), [Level::Campaign, Level::Account]);

        let read = |day: &str, at: &str| Rows { fetched_at: at.into(), day: day.into(), ..Default::default() };
        c.put_rows(&key, Level::Campaign, read("2026-11-17", "2026-11-17T08:00:00+00:00"));
        c.put_rows(&key, Level::Account, read("2026-11-17", "2026-11-17T08:00:00+00:00"));
        // Read today, hours ago: not again by itself; another level when it is shown.
        assert!(levels_to_read(&c, &last7, today, Level::Campaign, true, None).is_empty());
        assert_eq!(levels_to_read(&c, &last7, today, Level::Ad, true, None), [Level::Ad], "no more prefetch after the first read");
        // The next day the preset means other days: read again.
        assert_eq!(levels_to_read(&c, &last7, d("2026-11-18"), Level::Campaign, false, None), [Level::Campaign, Level::Account]);
        // ⟳ at 09:00: what was read before is read again, as it is shown.
        let wanted = DateTime::parse_from_rfc3339("2026-11-17T09:00:00+00:00").unwrap().with_timezone(&Local);
        assert_eq!(levels_to_read(&c, &last7, today, Level::Campaign, true, Some(wanted)), [Level::Campaign, Level::Account]);
        c.put_rows(&key, Level::Campaign, read("2026-11-17", "2026-11-17T09:00:05+00:00"));
        assert_eq!(levels_to_read(&c, &last7, today, Level::Campaign, true, Some(wanted)), [Level::Account]);
        let daily_at = |at: &str| DateTime::parse_from_rfc3339(at).ok().map(|t| t.with_timezone(&Local));
        assert!(!still_good("2026-11-17", daily_at("2026-11-17T08:30:00+00:00"), &last7, today, Some(wanted)));
        assert!(still_good("2026-11-17", daily_at("2026-11-17T08:30:00+00:00"), &last7, today, None));
    }

    #[test]
    fn refused_fields_are_kept_per_api_version() {
        let mut c = Cache::default();
        c.note_refused("v26.0", &["results".to_string()]);
        c.note_refused("v26.0", &["results".to_string(), "quality_ranking".to_string()]);
        c.note_refused("v26.0", &[]);
        assert_eq!(c.refused("v26.0"), ["results", "quality_ranking"]);
        assert!(c.refused("v27.0").is_empty());
    }

    #[test]
    fn periods_round_trip_and_name_their_days() {
        for p in Preset::ALL {
            assert_eq!(Period::parse(p.api()), Some(Period::Preset(p)));
        }
        let r = Period::Range(d("2026-11-01"), d("2026-11-13"));
        assert_eq!(r.key(), "2026-11-01..2026-11-13");
        assert_eq!(Period::parse(&r.key()), Some(r.clone()));
        assert_eq!(Period::parse("2026-11-13..2026-11-01"), Some(r.clone()), "days in either order");
        assert_eq!(Period::parse("2026-11-05"), Some(Period::Range(d("2026-11-05"), d("2026-11-05"))));
        assert_eq!(Period::parse("soon"), None);
        assert_eq!(Period::from_key(""), Period::Preset(Preset::Last7));
        assert_eq!(r.label(), "1–13 Nov 2026");
        assert_eq!(days_text(d("2026-10-28"), d("2026-11-03")), "28 Oct – 3 Nov 2026");
        assert_eq!(days_text(d("2025-12-28"), d("2026-01-03")), "28 Dec 2025 – 3 Jan 2026");

        // Saturday 14 Nov 2026.
        let today = d("2026-11-14");
        let days = |p: Preset| p.dates(today).unwrap();
        assert_eq!(days(Preset::Today), (today, today));
        assert_eq!(days(Preset::Last7), (d("2026-11-07"), d("2026-11-13")), "today left out, as Meta does");
        assert_eq!(days(Preset::ThisWeek), (d("2026-11-09"), today));
        assert_eq!(days(Preset::LastWeek), (d("2026-11-02"), d("2026-11-08")));
        assert_eq!(days(Preset::LastMonth), (d("2026-10-01"), d("2026-10-31")));
        assert_eq!(days(Preset::ThisYear), (d("2026-01-01"), today));
        assert_eq!(Preset::Maximum.dates(today), None);
        assert!(Period::Preset(Preset::Today).includes_today(today));
        assert!(!Period::Preset(Preset::Last7).includes_today(today));
        assert!(Period::Preset(Preset::Maximum).includes_today(today));
        assert_eq!(Step::for_period(&Period::Preset(Preset::Last90), today), Step::Day);
        assert_eq!(Step::for_period(&Period::Preset(Preset::ThisYear), today), Step::Week);
        assert_eq!(Step::for_period(&Period::Preset(Preset::Maximum), today), Step::Month);

        let params = r.params();
        assert_eq!(params[0].0, "time_range");
        assert_eq!(serde_json::from_str::<Value>(&params[0].1).unwrap(), json!({"since": "2026-11-01", "until": "2026-11-13"}));
        assert_eq!(Period::Preset(Preset::ThisMonth).params(), [("date_preset", "this_month".to_string())]);
    }

    /// Rows shaped as Meta answered on 14/11/2026 (numbers made up).
    fn sales_row() -> Value {
        json!({
            "campaign_id": "c1",
            "spend": "1000.50", "impressions": "50000", "reach": "40000", "clicks": "900", "inline_link_clicks": "600",
            "actions": [
                {"action_type": "link_click", "value": "600"},
                {"action_type": "landing_page_view", "value": "400"},
                {"action_type": "initiate_checkout", "value": "120"},
                {"action_type": "purchase", "value": "50"},
                {"action_type": "omni_purchase", "value": "50"},
                {"action_type": "offsite_conversion.fb_pixel_purchase", "value": "50"},
                {"action_type": "video_view", "value": "5000"}
            ],
            "action_values": [
                {"action_type": "purchase", "value": "2500.25"},
                {"action_type": "omni_purchase", "value": "2500.25"}
            ],
            "results": [{"indicator": "actions:offsite_conversion.fb_pixel_purchase", "values": [{"value": "50", "attribution_windows": ["default"]}]}],
            "cost_per_result": [{"indicator": "actions:offsite_conversion.fb_pixel_purchase", "values": [{"value": "20.01", "attribution_windows": ["default"]}]}],
            "video_thruplay_watched_actions": [{"action_type": "video_view", "value": "800"}],
            "date_start": "2026-11-07", "date_stop": "2026-11-13"
        })
    }

    #[test]
    fn a_row_reads_as_ads_manager_shows_it() {
        let m = Metrics::from_row(&sales_row());
        assert_eq!((m.spend, m.impressions, m.reach, m.clicks, m.link_clicks), (1000.5, 50000.0, Some(40000.0), 900.0, 600.0));
        assert_eq!(m.results, Some(50.0));
        assert_eq!(m.cpr(), Some(20.01), "Meta's own cost per result");
        assert_eq!(m.purchases(), 50.0, "purchase only, not also omni_purchase and the pixel's");
        assert_eq!(m.revenue(), 2500.25);
        assert!((m.roas().unwrap() - 2.499).abs() < 0.001);
        assert_eq!(m.thruplays, 800.0);
        assert!((m.frequency().unwrap() - 1.25).abs() < 1e-9);
        assert!((m.link_ctr().unwrap() - 1.2).abs() < 1e-9);
        assert!((m.hook_rate().unwrap() - 10.0).abs() < 1e-9);
        assert_eq!(m.cpm(), Some(20.01));
        let lib = Library::default();
        assert_eq!(results_parts(&m, &lib), Some(("50".into(), "Purchases".into())));

        // No results in the period: the indicator comes without values; spent anyway, so
        // the cost per result is "—" and sorts as the most expensive.
        let none = Metrics::from_row(&json!({
            "spend": "162.29", "impressions": "7496",
            "results": [{"indicator": "conversions:offsite_conversion.fb_pixel_custom.RespondiConversion"}],
            "cost_per_result": [{"indicator": "conversions:offsite_conversion.fb_pixel_custom.RespondiConversion"}]
        }));
        assert_eq!(none.results, Some(0.0));
        assert_eq!(none.cpr(), Some(f64::INFINITY));
        assert_eq!(results_parts(&none, &lib), Some(("0".into(), "RespondiConversion".into())));
        let c = cell(Some(&none), "m_cpr", "BRL", &lib);
        assert_eq!((c.text.as_str(), c.sort), ("—", SortKey::Num(f64::INFINITY)));

        // Reach as the result: the cost is per 1,000 people.
        let reach = Metrics::from_row(&json!({"spend": "119.07", "impressions": "9423", "reach": "5397",
            "results": [{"indicator": "reach", "values": [{"value": "5397"}]}]}));
        assert_eq!(results_parts(&reach, &lib), Some(("5,397".into(), "Reach".into())));
        assert!((reach.cpr().unwrap() - 22.0623).abs() < 0.001);

        // Leads: Meta's `lead` is every lead; without it, its two parts.
        let leads = Metrics::from_row(&json!({"actions": [
            {"action_type": "onsite_conversion.lead_grouped", "value": "3"},
            {"action_type": "offsite_conversion.fb_pixel_lead", "value": "4"}]}));
        assert_eq!(leads.leads(), 7.0);
        let leads = Metrics::from_row(&json!({"actions": [{"action_type": "lead", "value": "7"},
            {"action_type": "offsite_conversion.fb_pixel_lead", "value": "7"}]}));
        assert_eq!(leads.leads(), 7.0);
    }

    #[test]
    fn cells_text_and_sort() {
        let lib = Library::default();
        let m = Metrics::from_row(&sales_row());
        let c = |col: &str| cell(Some(&m), col, "BRL", &lib);
        assert_eq!(c("m_spend").text, "R$1,000.50");
        assert_eq!(c("m_spend").sort, SortKey::Num(1000.5));
        assert_eq!(c("m_impressions").text, "50,000");
        assert_eq!(c("m_results").text, "50 Purchases");
        assert_eq!(c("m_ctr_link").text, "1.20%");
        assert_eq!(c("m_frequency").text, "1.25");
        assert_eq!(c("m_roas").text, "2.50");
        assert_eq!(c("m_cost_purchase").text, "R$20.01");
        assert_eq!(cell(None, "m_spend", "BRL", &lib).sort, SortKey::Empty, "no delivery: empty, sorted last");
        assert_eq!(cell(Some(&m), "m_spend", "JPY", &lib).text, "JPY 1,001", "no cents in yen");
        assert_eq!(number_text(1234567.891, 2), "1,234,567.89");
        assert_eq!(number_text(999.999, 2), "1,000.00");
        assert_eq!(number_text(0.0, 0), "0");
        assert_eq!(money_text(-5.5, "USD"), "-$5.50");
        assert_eq!(ranking_text("BELOW_AVERAGE_35"), "Below average (bottom 35%)");
        assert_eq!(ranking_text("UNKNOWN"), "");
        assert!(matches!(ranking_sort("ABOVE_AVERAGE"), SortKey::Num(x) if x > 2.0));
        assert!(crate::view::cell_matches(&c("m_spend"), ">1000"));
        assert!(crate::view::cell_matches(&c("m_results"), "purch"));
    }

    #[test]
    fn result_names() {
        let mut lib = Library::default();
        lib.conversions.push(json!({"id": "555", "name": "Compra Imersão"}).as_object().unwrap().clone());
        assert_eq!(result_label("actions:offsite_conversion.fb_pixel_lead", &lib), "Website leads");
        assert_eq!(result_label("conversions:offsite_conversion.fb_pixel_custom.leadQuiz", &lib), "leadQuiz");
        assert_eq!(result_label("actions:offsite_conversion.custom.555", &lib), "Compra Imersão");
        assert_eq!(result_label("actions:offsite_conversion.custom.9", &lib), "Custom conversion 9");
        assert_eq!(result_label("actions:post_engagement", &lib), "Post engagements");
        assert_eq!(result_label("actions:onsite_conversion.something_new", &lib), "Something new");
    }

    #[test]
    fn totals_add_up_what_can_be_added() {
        let a = Metrics::from_row(&sales_row());
        let mut b = a.clone();
        b.spend = 500.0;
        b.results = Some(10.0);
        b.cost_per_result = Some(50.0);
        let t = Metrics::total([&a, &b]);
        assert_eq!(t.spend, 1500.5);
        assert_eq!(t.results, Some(60.0));
        assert_eq!(t.reach, None, "people seen by both would count twice");
        assert!((t.cpr().unwrap() - 25.008).abs() < 0.001, "worked out from the sums");
        assert_eq!(t.purchases(), 100.0);
        let one = Metrics::total([&a]);
        assert_eq!(one.reach, Some(40000.0));
        assert_eq!(one.cpr(), Some(20.01));

        let mut leads = a.clone();
        leads.result_type = "actions:offsite_conversion.fb_pixel_lead".into();
        let mixed = Metrics::total([&a, &leads]);
        assert_eq!(mixed.result_type, "*");
        assert_eq!(mixed.results, None, "purchases and leads do not add up");
        assert_eq!(mixed.cpr(), None);
        assert_eq!(results_parts(&mixed, &Library::default()).unwrap().1, "Different results");
        assert_eq!(Metrics::total([]), Metrics::default());
    }

    #[test]
    fn staleness() {
        let today = d("2026-11-14");
        let now = Local::now();
        let at = |mins: i64| (now - Duration::minutes(mins)).to_rfc3339();
        let day = "2026-11-14";
        let p = |x: Preset| Period::Preset(x);
        assert!(!stale(&at(5), day, &p(Preset::Today), today, now));
        assert!(stale(&at(20), day, &p(Preset::Today), today, now), "today changes all the time");
        assert!(!stale(&at(30), day, &p(Preset::Yesterday), today, now));
        assert!(stale(&at(90), day, &p(Preset::Yesterday), today, now), "late conversions");
        assert!(stale(&at(5), "2026-11-13", &p(Preset::Last7), today, now), "a preset read yesterday covers other days now");
        let old = Period::Range(d("2026-10-01"), d("2026-10-31"));
        assert!(!stale(&at(60 * 24 * 3), "2026-11-11", &old, today, now), "October stays as read");
        assert!(stale("", day, &old, today, now), "never read");
    }

    #[test]
    fn a_refused_field_is_named() {
        let e = GraphError::Api(Box::new(crate::api::ApiError {
            http_status: 400,
            code: 100,
            subcode: 0,
            message: "(#100) results is not valid for fields param. please check https://developers.facebook.com/docs/marketing-api/reference/ads-insights/ for all valid values".into(),
            user_title: None,
            user_msg: None,
            fbtrace_id: None,
            retry_at: None,
        }));
        assert_eq!(refused_field(&e).as_deref(), Some("results"));
        assert_eq!(refused_field(&GraphError::Network("x".into())), None);
    }

    #[test]
    fn the_cache_keeps_recent_periods() {
        let mut c = Cache::default();
        for i in 0..12 {
            c.put_rows(&format!("p{i}"), Level::Campaign, Rows { fetched_at: format!("{i}"), ..Default::default() });
        }
        assert_eq!(c.periods.len(), KEEP_PERIODS);
        assert_eq!(c.periods[0].period, "p11", "most recently read first");
        assert!(c.rows("p0", Level::Campaign).is_none(), "the oldest went");
        c.put_rows("p5", Level::Ad, Rows::default());
        assert_eq!(c.periods[0].period, "p5");
        for i in 0..(KEEP_DAILY + 3) {
            c.put_daily("p5", &format!("id{i}"), Daily { fetched_at: format!("{i:03}"), ..Default::default() });
        }
        let p = c.period("p5").unwrap();
        assert_eq!(p.daily.len(), KEEP_DAILY);
        assert!(!p.daily.contains_key("id0") && p.daily.contains_key(&format!("id{}", KEEP_DAILY + 2)));
        let text = serde_json::to_string(&c).unwrap();
        let back: Cache = serde_json::from_str(&text).unwrap();
        assert_eq!(back, c);
    }
}
