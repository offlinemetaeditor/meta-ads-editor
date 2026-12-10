//! Workspace model: the downloaded snapshot of an ad account plus local edits.
//!
//! Every entity keeps two copies of its fields: `base` (what the server had at the
//! last pull/push) and `local` (what the user wants). The difference between the two
//! is the set of pending changes. New entities have no `base` and a temporary id
//! (`new_<n>`) until they are created on the server.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub type Obj = Map<String, Value>;

pub const FORMAT_VERSION: u32 = 1;
pub const DEFAULT_API_VERSION: &str = "v26.0";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Campaign,
    AdSet,
    Ad,
    Creative,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Campaign, Kind::AdSet, Kind::Ad, Kind::Creative];

    pub fn label(self) -> &'static str {
        match self {
            Kind::Campaign => "Campaign",
            Kind::AdSet => "Ad set",
            Kind::Ad => "Ad",
            Kind::Creative => "Creative",
        }
    }

    pub fn plural(self) -> &'static str {
        match self {
            Kind::Campaign => "Campaigns",
            Kind::AdSet => "Ad sets",
            Kind::Ad => "Ads",
            Kind::Creative => "Creatives",
        }
    }

    /// Edge under `act_<id>/` used to list and create this kind.
    pub fn edge(self) -> &'static str {
        match self {
            Kind::Campaign => "campaigns",
            Kind::AdSet => "adsets",
            Kind::Ad => "ads",
            Kind::Creative => "adcreatives",
        }
    }

    /// Field that points at the parent entity.
    pub fn parent_key(self) -> Option<&'static str> {
        match self {
            Kind::Campaign | Kind::Creative => None,
            Kind::AdSet => Some("campaign_id"),
            Kind::Ad => Some("adset_id"),
        }
    }

    pub fn parent_kind(self) -> Option<Kind> {
        match self {
            Kind::AdSet => Some(Kind::Campaign),
            Kind::Ad => Some(Kind::AdSet),
            _ => None,
        }
    }

    pub fn child_kind(self) -> Option<Kind> {
        match self {
            Kind::Campaign => Some(Kind::AdSet),
            Kind::AdSet => Some(Kind::Ad),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s.trim().to_ascii_lowercase().as_str() {
            "campaign" | "campaigns" | "c" => Some(Kind::Campaign),
            "adset" | "adsets" | "ad_set" | "ad_sets" | "ad-set" | "ad-sets" | "s" => Some(Kind::AdSet),
            "ad" | "ads" | "a" => Some(Kind::Ad),
            "creative" | "creatives" | "adcreative" | "adcreatives" | "cr" => Some(Kind::Creative),
            _ => None,
        }
    }

    pub fn fields(self) -> &'static [FieldSpec] {
        match self {
            Kind::Campaign => CAMPAIGN_FIELDS,
            Kind::AdSet => ADSET_FIELDS,
            Kind::Ad => AD_FIELDS,
            Kind::Creative => CREATIVE_FIELDS,
        }
    }

    pub fn field(self, key: &str) -> Option<&'static FieldSpec> {
        self.fields().iter().find(|f| f.key == key)
    }

    /// `fields=` value for the Graph API when downloading this kind.
    /// Ads only carry their creative's id and name: many ads share one creative, so
    /// creative content is downloaded once per creative (see `creative_content_fields`).
    pub fn fetch_fields(self) -> String {
        match self {
            Kind::Ad => format!("{},creative{{id,name}}", plain_fetch_fields(Kind::Ad)),
            k => plain_fetch_fields(k),
        }
    }
}

/// Everything downloaded for a creative. (`instagram_permalink_url` is left out on
/// purpose: it costs Meta ~4 s per 100 creatives and is only a link.)
pub fn creative_content_fields() -> String {
    plain_fetch_fields(Kind::Creative)
}

/// Whether a creative's content has been downloaded (not just its id and name).
pub fn creative_has_content(o: &Obj) -> bool {
    ["object_type", "object_story_spec", "asset_feed_spec", "object_story_id"].iter().any(|k| o.contains_key(*k))
}

fn plain_fetch_fields(kind: Kind) -> String {
    let mut keys: Vec<&str> = kind
        .fields()
        .iter()
        .filter(|f| f.fetch && f.key != "creative")
        .map(|f| f.key)
        .collect();
    if kind == Kind::Ad {
        keys.push("ad_review_feedback");
    }
    keys.join(",")
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldType {
    Text,
    /// Known values; other values are still accepted.
    Enum(&'static [&'static str]),
    /// Integer amount in the account currency's minor unit (cents for BRL/USD).
    Money,
    Time,
    Json,
    Bool,
    /// Id of another entity.
    Ref(Kind),
    ReadOnly,
}

#[derive(Clone, Copy, Debug)]
pub struct FieldSpec {
    pub key: &'static str,
    pub label: &'static str,
    pub ty: FieldType,
    /// Can be changed on an existing entity.
    pub update: bool,
    /// Sent when creating the entity.
    pub create: bool,
    /// Requested from the API on pull.
    pub fetch: bool,
}

impl FieldSpec {
    pub fn editable_on(&self, is_new: bool) -> bool {
        if is_new { self.create } else { self.update || self.create_only_content() }
    }

    /// Creative content fields are immutable on the server. Editing them locally is
    /// allowed: on push the editor creates a new creative and repoints the ads.
    pub fn create_only_content(&self) -> bool {
        CREATIVE_CONTENT_KEYS.contains(&self.key)
    }

    pub fn is_tracked(&self) -> bool {
        self.update || self.create
    }
}

const fn f(key: &'static str, label: &'static str, ty: FieldType, update: bool, create: bool) -> FieldSpec {
    FieldSpec { key, label, ty, update, create, fetch: true }
}

const fn ro(key: &'static str, label: &'static str) -> FieldSpec {
    FieldSpec { key, label, ty: FieldType::ReadOnly, update: false, create: false, fetch: true }
}

pub const STATUSES: &[&str] = &["ACTIVE", "PAUSED", "ARCHIVED", "DELETED"];

pub const OBJECTIVES: &[&str] = &[
    "OUTCOME_AWARENESS",
    "OUTCOME_TRAFFIC",
    "OUTCOME_ENGAGEMENT",
    "OUTCOME_LEADS",
    "OUTCOME_APP_PROMOTION",
    "OUTCOME_SALES",
];

pub const BID_STRATEGIES: &[&str] = &[
    "LOWEST_COST_WITHOUT_CAP",
    "LOWEST_COST_WITH_BID_CAP",
    "COST_CAP",
    "LOWEST_COST_WITH_MIN_ROAS",
];

pub const BILLING_EVENTS: &[&str] =
    &["IMPRESSIONS", "LINK_CLICKS", "THRUPLAY", "POST_ENGAGEMENT", "PAGE_LIKES", "APP_INSTALLS"];

pub const OPTIMIZATION_GOALS: &[&str] = &[
    "OFFSITE_CONVERSIONS",
    "LINK_CLICKS",
    "LANDING_PAGE_VIEWS",
    "IMPRESSIONS",
    "REACH",
    "LEAD_GENERATION",
    "QUALITY_LEAD",
    "CONVERSATIONS",
    "THRUPLAY",
    "POST_ENGAGEMENT",
    "PAGE_LIKES",
    "PROFILE_VISIT",
    "VISIT_INSTAGRAM_PROFILE",
    "VALUE",
    "APP_INSTALLS",
    "AD_RECALL_LIFT",
    "QUALITY_CALL",
    "SUBSCRIBERS",
    "REMINDERS_SET",
    "NONE",
];

pub const DESTINATION_TYPES: &[&str] = &[
    "WEBSITE",
    "ON_AD",
    "WHATSAPP",
    "MESSENGER",
    "INSTAGRAM_DIRECT",
    "INSTAGRAM_PROFILE",
    "ON_POST",
    "ON_VIDEO",
    "ON_PAGE",
    "APP",
    "MESSAGING_MESSENGER_WHATSAPP",
    "MESSAGING_INSTAGRAM_DIRECT_MESSENGER",
    "MESSAGING_INSTAGRAM_DIRECT_WHATSAPP",
    "MESSAGING_INSTAGRAM_DIRECT_MESSENGER_WHATSAPP",
];

pub const BUYING_TYPES: &[&str] = &["AUCTION", "RESERVED"];

use FieldType::*;

pub static CAMPAIGN_FIELDS: &[FieldSpec] = &[
    ro("id", "ID"),
    f("name", "Name", Text, true, true),
    f("status", "Status", Enum(STATUSES), true, true),
    ro("effective_status", "Delivery"),
    f("objective", "Objective", Enum(OBJECTIVES), false, true),
    f("buying_type", "Buying type", Enum(BUYING_TYPES), false, true),
    f("daily_budget", "Daily budget", Money, true, true),
    f("lifetime_budget", "Lifetime budget", Money, true, true),
    f("spend_cap", "Spend cap", Money, true, true),
    f("bid_strategy", "Bid strategy", Enum(BID_STRATEGIES), true, true),
    f("is_adset_budget_sharing_enabled", "Ad set budget sharing", Bool, true, true),
    f("special_ad_categories", "Special ad categories", Json, true, true),
    f("special_ad_category_country", "Special ad category countries", Json, true, true),
    f("start_time", "Start", Time, true, true),
    f("stop_time", "Stop", Time, true, true),
    ro("created_time", "Created"),
    ro("updated_time", "Updated"),
];

pub static ADSET_FIELDS: &[FieldSpec] = &[
    ro("id", "ID"),
    f("campaign_id", "Campaign", Ref(Kind::Campaign), false, true),
    f("name", "Name", Text, true, true),
    f("status", "Status", Enum(STATUSES), true, true),
    ro("effective_status", "Delivery"),
    f("daily_budget", "Daily budget", Money, true, true),
    f("lifetime_budget", "Lifetime budget", Money, true, true),
    f("bid_strategy", "Bid strategy", Enum(BID_STRATEGIES), true, true),
    f("bid_amount", "Bid amount", Money, true, true),
    f("optimization_goal", "Optimization goal", Enum(OPTIMIZATION_GOALS), true, true),
    f("billing_event", "Billing event", Enum(BILLING_EVENTS), true, true),
    f("destination_type", "Destination", Enum(DESTINATION_TYPES), false, true),
    f("is_dynamic_creative", "Dynamic creative", Bool, false, true),
    f("start_time", "Start", Time, true, true),
    f("end_time", "End", Time, true, true),
    // The pixel and conversion event: Meta locks them once the ad set is published
    // ("You can't edit your pixel, conversion event, custom conversion or
    // optimization…", #100/3260011).
    f("promoted_object", "Promoted object", Json, false, true),
    f("targeting", "Targeting", Json, true, true),
    // Meta refuses a new window once the ad set exists (code 1, subcode 1504040).
    f("attribution_spec", "Attribution", Json, false, true),
    f("frequency_control_specs", "Frequency cap", Json, true, true),
    ro("created_time", "Created"),
    ro("updated_time", "Updated"),
];

pub static AD_FIELDS: &[FieldSpec] = &[
    ro("id", "ID"),
    f("campaign_id", "Campaign", Ref(Kind::Campaign), false, false),
    f("adset_id", "Ad set", Ref(Kind::AdSet), false, true),
    f("name", "Name", Text, true, true),
    f("status", "Status", Enum(STATUSES), true, true),
    ro("effective_status", "Delivery"),
    f("creative", "Creative", Ref(Kind::Creative), true, true),
    f("tracking_specs", "Tracking specs", Json, true, true),
    f("conversion_domain", "Conversion domain", Text, true, true),
    ro("created_time", "Created"),
    ro("updated_time", "Updated"),
];

/// Creative fields that cannot change on an existing creative.
pub const CREATIVE_CONTENT_KEYS: &[&str] = &[
    "object_story_spec",
    "asset_feed_spec",
    "degrees_of_freedom_spec",
    "url_tags",
    "object_story_id",
    "object_id",
    "instagram_user_id",
    "source_instagram_media_id",
];

pub static CREATIVE_FIELDS: &[FieldSpec] = &[
    ro("id", "ID"),
    f("name", "Name", Text, true, true),
    ro("status", "Status"),
    ro("object_type", "Type"),
    ro("title", "Title"),
    ro("body", "Body"),
    ro("call_to_action_type", "Call to action"),
    f("url_tags", "URL parameters", Text, false, true),
    f("object_story_spec", "Story spec", Json, false, true),
    f("asset_feed_spec", "Asset feed spec", Json, false, true),
    f("degrees_of_freedom_spec", "Creative enhancements", Json, false, true),
    f("object_story_id", "Existing post", Text, false, true),
    f("object_id", "Page (existing IG post)", Text, false, true),
    f("instagram_user_id", "Instagram account", Text, false, true),
    f("source_instagram_media_id", "Instagram media", Text, false, true),
    ro("effective_object_story_id", "Facebook post"),
    ro("thumbnail_url", "Thumbnail"),
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub currency: String,
    #[serde(default)]
    pub timezone_name: String,
    /// The business portfolio (Business Manager) that owns the account, from the last
    /// download. Empty when none does, or before a download read it.
    #[serde(default)]
    pub business: String,
}

/// Copy-on-write: while an entity is unedited, `local` and `base` are the same
/// allocation, so "is it changed?" is a pointer comparison and copying a workspace
/// copies pointers. `local_mut` makes a private copy on the first edit.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "StoredEntity", into = "StoredEntity")]
pub struct Entity {
    pub kind: Kind,
    pub id: String,
    /// Server state at the last sync. `None` = created locally, not on the server yet.
    pub base: Option<Arc<Obj>>,
    pub local: Arc<Obj>,
    /// Last error the server returned for this entity's changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// On disk, `local` is only written when it differs from `base` (most entities have
/// no edits, so this halves the file).
#[derive(Serialize, Deserialize)]
struct StoredEntity {
    kind: Kind,
    id: String,
    base: Option<Arc<Obj>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local: Option<Arc<Obj>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl From<StoredEntity> for Entity {
    fn from(s: StoredEntity) -> Self {
        // Files from older versions store both copies; share them when identical.
        let local = match (s.local, &s.base) {
            (Some(l), Some(b)) if **b == *l => b.clone(),
            (Some(l), _) => l,
            (None, Some(b)) => b.clone(),
            (None, None) => Default::default(),
        };
        Entity { kind: s.kind, id: s.id, base: s.base, local, error: s.error }
    }
}

impl From<Entity> for StoredEntity {
    fn from(e: Entity) -> Self {
        let unchanged = e.same_as_base() || e.base.as_deref().is_some_and(|b| *b == *e.local);
        let local = if unchanged { None } else { Some(e.local) };
        StoredEntity { kind: e.kind, id: e.id, base: e.base, local, error: e.error }
    }
}

impl Entity {
    /// An entity as the server has it (nothing edited).
    pub fn from_server(kind: Kind, id: impl Into<String>, obj: Obj) -> Entity {
        let b = Arc::new(obj);
        Entity { kind, id: id.into(), base: Some(b.clone()), local: b, error: None }
    }

    /// An entity that only exists locally (created on push).
    pub fn new_local(kind: Kind, id: impl Into<String>, local: Obj) -> Entity {
        Entity { kind, id: id.into(), base: None, local: Arc::new(local), error: None }
    }

    /// Mutable access to the local copy (copies it away from `base` on first use).
    pub fn local_mut(&mut self) -> &mut Obj {
        Arc::make_mut(&mut self.local)
    }

    /// Unedited for sure (shares the server copy).
    pub fn same_as_base(&self) -> bool {
        self.base.as_ref().is_some_and(|b| Arc::ptr_eq(b, &self.local))
    }

    /// After an edit that may have undone itself: share the server copy again if equal.
    pub fn reshare(&mut self) {
        if let Some(b) = &self.base
            && !Arc::ptr_eq(b, &self.local)
            && **b == *self.local
        {
            self.local = b.clone();
        }
    }

    pub fn is_new(&self) -> bool {
        self.base.is_none()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.local.get(key).filter(|v| !v.is_null())
    }

    pub fn base_get(&self, key: &str) -> Option<&Value> {
        self.base.as_ref().and_then(|b| b.get(key)).filter(|v| !v.is_null())
    }

    pub fn str(&self, key: &str) -> &str {
        self.get(key).and_then(Value::as_str).unwrap_or("")
    }

    pub fn name(&self) -> &str {
        self.str("name")
    }

    pub fn status(&self) -> &str {
        self.str("status")
    }

    /// Delivery status shown in the UI: the server's effective status, or the local
    /// status for pending entities.
    pub fn delivery(&self) -> &str {
        let eff = self.str("effective_status");
        if eff.is_empty() { self.status() } else { eff }
    }

    pub fn parent_id(&self) -> Option<&str> {
        self.kind.parent_key().and_then(|k| self.get(k)).and_then(Value::as_str)
    }

    pub fn creative_id(&self) -> Option<&str> {
        self.get("creative").and_then(|c| c.get("id")).and_then(Value::as_str)
    }

    /// Fields whose local value differs from the server value.
    pub fn changed_keys(&self) -> Vec<&'static str> {
        if self.same_as_base() {
            return Vec::new();
        }
        let is_new = self.is_new();
        self.kind
            .fields()
            .iter()
            .filter(|f| f.is_tracked())
            .filter(|f| {
                if is_new {
                    f.create && self.get(f.key).is_some()
                } else {
                    !field_equal(f, self.get(f.key), self.base_get(f.key))
                }
            })
            .map(|f| f.key)
            .collect()
    }

    pub fn field_changed(&self, key: &str) -> bool {
        if self.is_new() {
            return self.get(key).is_some();
        }
        if self.same_as_base() {
            return false;
        }
        match self.kind.field(key) {
            Some(spec) => !field_equal(spec, self.get(key), self.base_get(key)),
            None => !values_equal(self.get(key), self.base_get(key)),
        }
    }

    pub fn is_modified(&self) -> bool {
        self.is_new() || (!self.same_as_base() && !self.changed_keys().is_empty())
    }

    pub fn is_deleted(&self) -> bool {
        self.status() == "DELETED"
    }

    pub fn set(&mut self, key: &str, value: Value) {
        if self.local.get(key) == Some(&value) {
            return;
        }
        self.local_mut().insert(key.to_string(), value);
        self.reshare();
    }

    pub fn remove(&mut self, key: &str) {
        if self.local.contains_key(key) {
            self.local_mut().remove(key);
            self.reshare();
        }
    }

    pub fn revert_field(&mut self, key: &str) {
        match self.base.as_ref().and_then(|b| b.get(key)).cloned() {
            Some(v) => self.set(key, v),
            None => self.remove(key),
        }
    }

    pub fn revert(&mut self) {
        if let Some(b) = &self.base {
            self.local = b.clone();
        }
        self.error = None;
    }
}

/// Like `values_equal`, plus: for money fields "0" means "not set".
pub fn field_equal(spec: &FieldSpec, a: Option<&Value>, b: Option<&Value>) -> bool {
    if spec.ty == FieldType::Money && money_is_zero(a) && money_is_zero(b) {
        return true;
    }
    values_equal(a, b)
}

/// Missing and null are the same thing; numbers and numeric strings compare by value
/// (the API returns budgets as strings).
pub fn values_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    let a = a.filter(|v| !v.is_null());
    let b = b.filter(|v| !v.is_null());
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            if loose_eq(x, y) {
                return true;
            }
            match (as_number_str(x), as_number_str(y)) {
                (Some(p), Some(q)) => p == q,
                _ => false,
            }
        }
        _ => false,
    }
}

/// Deep equality that ignores the signature of Meta CDN links: thumbnail URLs come
/// back with a new `oh=`/`oe=` query string on every request.
fn loose_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::String(x), Value::String(y)) => x == y || (is_cdn_url(x) && is_cdn_url(y) && strip_query(x) == strip_query(y)),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| loose_eq(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| loose_eq(v, w)))
        }
        _ => a == b,
    }
}

pub fn is_cdn_url(s: &str) -> bool {
    s.starts_with("https://")
        && (s.contains(".fbcdn.net/")
            || s.contains("//scontent")
            || s.contains("//external")
            || s.contains(".cdninstagram.com/")
            || s.contains("facebook.com/ads/image/"))
}

fn strip_query(s: &str) -> &str {
    s.split('?').next().unwrap_or(s)
}

/// When a Meta CDN link stops working (Unix seconds): its `oe` parameter, in hex.
/// `None` for other links and for links without one.
pub fn cdn_expiry(url: &str) -> Option<i64> {
    if !is_cdn_url(url) {
        return None;
    }
    let query = url.split_once('?')?.1;
    let oe = query.split('&').find_map(|kv| kv.strip_prefix("oe="))?;
    i64::from_str_radix(oe, 16).ok()
}

/// Whether a Meta CDN link still works for at least `secs` more seconds.
pub fn cdn_link_lasts(url: &str, secs: i64) -> bool {
    cdn_expiry(url).is_some_and(|t| t > chrono::Utc::now().timestamp() + secs)
}

/// Video id -> thumbnail URL for every video in a creative spec.
pub fn collect_thumbnails(v: &Value, out: &mut std::collections::HashMap<String, String>) {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(vid)) = o.get("video_id") {
                for k in ["thumbnail_url", "image_url"] {
                    if let Some(Value::String(u)) = o.get(k) {
                        out.insert(format!("{vid}|{k}"), u.clone());
                    }
                }
            }
            o.values().for_each(|x| collect_thumbnails(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| collect_thumbnails(x, out)),
        _ => {}
    }
}

/// Replace (possibly expired) thumbnail URLs with fresh ones from `collect_thumbnails`.
pub fn patch_thumbnails(v: &mut Value, fresh: &std::collections::HashMap<String, String>) {
    match v {
        Value::Object(o) => {
            if let Some(vid) = o.get("video_id").and_then(Value::as_str).map(str::to_string) {
                for k in ["thumbnail_url", "image_url"] {
                    if o.contains_key(k)
                        && let Some(u) = fresh.get(&format!("{vid}|{k}")) {
                            o.insert(k.to_string(), Value::String(u.clone()));
                        }
                }
            }
            o.values_mut().for_each(|x| patch_thumbnails(x, fresh));
        }
        Value::Array(a) => a.iter_mut().for_each(|x| patch_thumbnails(x, fresh)),
        _ => {}
    }
}

/// True for money values that mean "not set" (Meta returns "0" for unused budgets).
pub fn money_is_zero(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty() || s.trim().parse::<i64>().is_ok_and(|n| n == 0),
        Some(Value::Number(n)) => n.as_i64() == Some(0),
        _ => false,
    }
}

/// Meta time strings ("2026-10-21T18:11:04-0300") that are already in the past.
pub fn is_past_time(v: Option<&Value>) -> bool {
    let Some(s) = v.and_then(Value::as_str) else { return false };
    crate::times::parse(s).is_some_and(|t| t.timestamp() < chrono::Utc::now().timestamp())
}

/// Hidden local key: the creative a local copy was made from (used to refresh
/// thumbnail URLs right before the copy is created).
pub const SOURCE_CREATIVE: &str = "_source_creative";

fn as_number_str(v: &Value) -> Option<String> {
    let s = match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let t = s.trim_start_matches('0');
    Some(if t.is_empty() { "0".to_string() } else { t.to_string() })
}

pub fn is_temp_id(id: &str) -> bool {
    id.starts_with("new_")
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PullOptions {
    #[serde(default)]
    pub include_archived: bool,
    /// Only these campaigns (empty = whole account).
    #[serde(default)]
    pub campaigns: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Workspace {
    pub format: u32,
    pub account: Account,
    pub api_version: String,
    #[serde(default)]
    pub pulled_at: Option<String>,
    #[serde(default)]
    pub pull_options: PullOptions,
    #[serde(default)]
    pub next_temp: u64,
    pub entities: IndexMap<String, Entity>,
    /// Image hash -> URLs (creatives reference images by hash), for previews.
    #[serde(default)]
    pub images: HashMap<String, ImageInfo>,
    /// Page id -> page name, for previews.
    #[serde(default)]
    pub pages: HashMap<String, String>,
    /// Instagram account id -> username ("" when the token may not read it).
    #[serde(default)]
    pub instagram: HashMap<String, String>,
    /// Page or Instagram account id -> its profile picture's link (signed: it expires),
    /// for the previews, when Meta gave it along with the names.
    #[serde(default)]
    pub avatars: HashMap<String, String>,
    /// Pixels, custom conversions and audiences of the account.
    #[serde(default)]
    pub library: crate::library::Library,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImageInfo {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub permalink_url: String,
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
}

/// Every image hash a creative uses (story spec, carousel cards, asset feed).
pub fn creative_image_hashes(o: &Obj) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if k == "image_hash" || k == "thumbnail_hash" {
                        if let Some(h) = x.as_str() {
                            out.push(h.to_string());
                        }
                    } else {
                        walk(x, out);
                    }
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(oss) = o.get("object_story_spec") {
        walk(oss, &mut out);
    }
    if let Some(afs) = o.get("asset_feed_spec") {
        walk(afs, &mut out);
        for img in afs.get("images").and_then(Value::as_array).into_iter().flatten() {
            if let Some(h) = img.get("hash").and_then(Value::as_str) {
                out.push(h.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// The Facebook page a creative runs as.
pub fn creative_page_id(o: &Obj) -> Option<String> {
    let id = |v: &Value| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string()));
    o.get("object_story_spec")
        .and_then(|s| s.get("page_id"))
        .and_then(id)
        .or_else(|| o.get("object_id").and_then(id))
        // An existing post: its id is "<page id>_<post id>".
        .or_else(|| {
            ["object_story_id", "effective_object_story_id"]
                .iter()
                .find_map(|k| o.get(*k)?.as_str()?.split_once('_').map(|(page, _)| page.to_string()))
        })
        .filter(|p| !p.is_empty())
}

/// The Instagram account a creative runs with (`instagram_user_id`, at the top or in
/// `object_story_spec`).
pub fn creative_instagram_id(o: &Obj) -> Option<String> {
    o.get("instagram_user_id")
        .or_else(|| o.get("object_story_spec").and_then(|s| s.get("instagram_user_id")))
        .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
        .filter(|s| !s.is_empty())
}

impl Workspace {
    pub fn new(account_id: &str) -> Self {
        Workspace {
            format: FORMAT_VERSION,
            account: Account { id: normalize_account(account_id), ..Default::default() },
            api_version: DEFAULT_API_VERSION.to_string(),
            pulled_at: None,
            pull_options: PullOptions::default(),
            next_temp: 1,
            entities: IndexMap::new(),
            images: HashMap::new(),
            pages: HashMap::new(),
            instagram: HashMap::new(),
            avatars: HashMap::new(),
            library: Default::default(),
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = read_file(path).with_context(|| format!("reading {}", path.display()))?;
        let ws: Workspace = serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        if ws.format > FORMAT_VERSION {
            bail!("{} was written by a newer version of the editor", path.display());
        }
        Ok(ws)
    }

    /// Atomic save: write to a file of its own, then move it over the old one, so a
    /// reader never sees half a file. Writes over whatever is there; programs that may
    /// share the file with others use `save_merging`.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.save_unless_changed(path, None).map(|_| ())
    }

    /// `save`, unless the file is no longer as `expected` (`None`: save anyway). The
    /// check comes after the new content is written and right before the move, so
    /// another program can hardly slip a save in between.
    pub fn save_unless_changed(&self, path: &Path, expected: Option<FileStamp>) -> Result<SaveOutcome> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Each writer its own temporary file: the editor's autosave and a push, or two
        // programs, may save at the same moment.
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.{}-{n}.tmp", std::process::id()));
        // Compact: big accounts produce tens of MB pretty-printed, and this runs on autosave.
        let text = serde_json::to_vec(self)?;
        std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
        if let Some(exp) = expected
            && FileStamp::of(path) != Some(exp)
        {
            let _ = std::fs::remove_file(&tmp);
            return Ok(SaveOutcome::Changed);
        }
        if let Err(e) = replace_file(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("replacing {}", path.display()));
        }
        let stamp = FileStamp::of(path).with_context(|| format!("{} is gone right after saving it", path.display()))?;
        // Small summary so the account list does not have to parse the whole file.
        let meta = WorkspaceMeta { account: self.account.clone(), pulled_at: self.pulled_at.clone(), pending: self.change_count() };
        if let Ok(text) = serde_json::to_vec(&meta) {
            let _ = std::fs::write(meta_path(path), text);
        }
        Ok(SaveOutcome::Written(stamp))
    }

    pub fn temp_id(&mut self) -> String {
        let id = format!("new_{}", self.next_temp.max(1));
        self.next_temp = self.next_temp.max(1) + 1;
        id
    }

    pub fn get(&self, id: &str) -> Option<&Entity> {
        self.entities.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Entity> {
        self.entities.get_mut(id)
    }

    pub fn of_kind(&self, kind: Kind) -> impl Iterator<Item = &Entity> {
        self.entities.values().filter(move |e| e.kind == kind)
    }

    pub fn children<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Entity> + 'a {
        self.entities.values().filter(move |e| e.parent_id() == Some(id))
    }

    /// The campaign an entity belongs to (itself for campaigns).
    pub fn campaign_of<'a>(&'a self, e: &'a Entity) -> Option<&'a str> {
        match e.kind {
            Kind::Campaign => Some(e.id.as_str()),
            Kind::AdSet => e.parent_id(),
            Kind::Ad => e
                .parent_id()
                .and_then(|s| self.get(s))
                .and_then(|s| s.parent_id())
                .or_else(|| e.get("campaign_id").and_then(Value::as_str)),
            Kind::Creative => None,
        }
    }

    /// All descendants (ad sets and ads) of a campaign or ad set.
    pub fn descendants(&self, id: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![id.to_string()];
        while let Some(p) = stack.pop() {
            for c in self.children(&p) {
                out.push(c.id.clone());
                stack.push(c.id.clone());
            }
        }
        out
    }

    pub fn modified(&self) -> impl Iterator<Item = &Entity> {
        self.entities.values().filter(|e| e.is_modified())
    }

    pub fn modified_count(&self) -> usize {
        self.modified().count()
    }

    /// Pending changes as Ads Manager counts them: an ad's new creative is part of the
    /// ad's change, not a change of its own.
    pub fn change_count(&self) -> usize {
        self.modified().filter(|e| e.kind != Kind::Creative).count()
    }

    pub fn display_name(&self, id: &str) -> String {
        match self.get(id) {
            Some(e) if !e.name().is_empty() => e.name().to_string(),
            _ => id.to_string(),
        }
    }

    /// Replace every reference to `old` (parent ids and ad creatives) with `new`.
    pub fn replace_refs(&mut self, old: &str, new: &str) {
        for e in self.entities.values_mut() {
            for key in ["campaign_id", "adset_id"] {
                if e.local.get(key).and_then(Value::as_str) == Some(old) {
                    e.local_mut().insert(key.to_string(), Value::String(new.to_string()));
                }
            }
            if e.kind == Kind::Ad && e.creative_id() == Some(old) {
                e.local_mut().insert("creative".into(), serde_json::json!({ "id": new }));
            }
        }
    }

    /// Rename an entity (temp id -> real id after creation), keeping its position.
    pub fn rename(&mut self, old: &str, new: &str) {
        if let Some(idx) = self.entities.get_index_of(old) {
            let (_, mut e) = self.entities.shift_remove_index(idx).unwrap();
            e.id = new.to_string();
            e.local_mut().insert("id".into(), Value::String(new.to_string()));
            self.entities.shift_insert(idx, new.to_string(), e);
        }
        self.replace_refs(old, new);
    }

    pub fn currency_offset(&self) -> i64 {
        currency_offset(&self.account.currency)
    }

    pub fn money_to_display(&self, v: Option<&Value>) -> String {
        money_to_display(v, &self.account.currency)
    }

    pub fn money_from_display(&self, s: &str) -> Result<Option<Value>> {
        money_from_display(s, &self.account.currency)
    }
}

// ---------------------------------------------------------------------------
// Sharing the file with other programs
// ---------------------------------------------------------------------------
//
// The editor window, `mae` and AI agents (through `mae mcp`) can have the same account
// open at once. A save first checks that the file is still the one this program last
// read or wrote. When another program saved it in between, its changes are merged in,
// item by item and field by field, instead of being written over.

/// When a file was last written, and its size: tells whether another program saved it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStamp {
    pub modified: std::time::SystemTime,
    pub len: u64,
}

impl FileStamp {
    pub fn of(path: &Path) -> Option<FileStamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(FileStamp { modified: m.modified().ok()?, len: m.len() })
    }
}

/// How `Workspace::save_unless_changed` went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Written(FileStamp),
    /// Not written: the file is not the one expected (another program saved it).
    Changed,
}

/// A workspace as this program last read or wrote it, with the file's stamp at that
/// moment (`None`: not on disk yet).
#[derive(Clone, Debug)]
pub struct OnDisk {
    pub stamp: Option<FileStamp>,
    pub ws: Workspace,
}

impl OnDisk {
    /// A workspace that is not on disk yet.
    pub fn new_file(ws: Workspace) -> OnDisk {
        OnDisk { stamp: None, ws }
    }

    /// Read a workspace file and remember its stamp.
    pub fn load(path: &Path) -> Result<OnDisk> {
        // A save landing during the read would pair the old content with the new
        // stamp: read again until the stamp holds still.
        for _ in 0..5 {
            let before = FileStamp::of(path);
            let ws = Workspace::load(path)?;
            if FileStamp::of(path) == before {
                return Ok(OnDisk { stamp: before, ws });
            }
        }
        bail!("{} keeps changing; try again in a moment", path.display())
    }
}

/// Move `from` over `to`, trying again for a moment when Windows refuses because a
/// reader (an antivirus, a backup tool) holds `to`.
pub fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if tries < 20 && e.kind() != std::io::ErrorKind::NotFound => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            r => return r,
        }
    }
}

/// Save `ws` where `disk` was read or last saved. If another program saved the file
/// since, its changes are merged into `ws` first (see `merge`). `disk` follows the file.
pub fn save_merging(path: &Path, ws: &mut Workspace, disk: &mut OnDisk) -> Result<MergeReport> {
    let mut rep = MergeReport::default();
    for _ in 0..5 {
        match ws.save_unless_changed(path, disk.stamp)? {
            SaveOutcome::Written(stamp) => {
                *disk = OnDisk { stamp: Some(stamp), ws: ws.clone() };
                return Ok(rep);
            }
            SaveOutcome::Changed if !path.exists() => {
                // Removed meanwhile: there is nothing to merge with.
                disk.stamp = None;
            }
            SaveOutcome::Changed => {
                let now = OnDisk::load(path)?;
                let (merged, r) = merge(&disk.ws, ws, &now.ws);
                rep.absorb(r);
                *ws = merged;
                *disk = now;
            }
        }
    }
    bail!("{} keeps changing; try again in a moment", path.display())
}

/// What `merge` did, for the log.
#[derive(Clone, Debug, Default)]
pub struct MergeReport {
    /// Items the other program changed (their changes are in now).
    pub theirs: usize,
    /// Items changed on this side (kept).
    pub ours: usize,
    /// "Item: field" that both sides changed to different values; this side's value stays.
    pub conflicts: Vec<String>,
    /// Items changed on this side that the other program pushed or removed meanwhile:
    /// this side's change was dropped.
    pub dropped: Vec<String>,
    /// New items renamed because the other program had used the same temporary id.
    pub renamed: Vec<(String, String)>,
    /// The other program downloaded or pushed (what is on Meta changed): undo steps
    /// taken before no longer apply.
    pub server_changed: bool,
}

impl MergeReport {
    pub fn absorb(&mut self, o: MergeReport) {
        self.theirs += o.theirs;
        self.ours += o.ours;
        self.conflicts.extend(o.conflicts);
        self.dropped.extend(o.dropped);
        self.renamed.extend(o.renamed);
        self.server_changed |= o.server_changed;
    }

    /// Nothing came from the other program.
    pub fn is_empty(&self) -> bool {
        self.theirs == 0 && self.conflicts.is_empty() && self.dropped.is_empty() && self.renamed.is_empty()
    }

    /// One line per thing worth telling.
    pub fn notes(&self) -> Vec<String> {
        let mut out = Vec::new();
        for c in &self.conflicts {
            out.push(format!("{c} was changed here and by another program; the value set here was kept"));
        }
        for d in &self.dropped {
            out.push(format!("{d} was pushed or removed by another program; the change made here to it was dropped"));
        }
        for (a, b) in &self.renamed {
            out.push(format!("new item {a} is now {b}: another program made one with the same temporary id"));
        }
        out
    }
}

fn same_obj(a: &Arc<Obj>, b: &Arc<Obj>) -> bool {
    Arc::ptr_eq(a, b) || **a == **b
}

fn same_base(a: Option<&Arc<Obj>>, b: Option<&Arc<Obj>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same_obj(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn same_entity(a: &Entity, b: &Entity) -> bool {
    a.kind == b.kind && same_obj(&a.local, &b.local) && same_base(a.base.as_ref(), b.base.as_ref()) && a.error == b.error
}

fn same_opt(a: Option<&Entity>, b: Option<&Entity>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => same_entity(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// Both sides changed the same item: field by field, each side's changes are kept, and
/// where both changed a field this side's value wins (noted in `conflicts`).
fn merge_entity(b: Option<&Entity>, o: &Entity, t: &Entity, name: &str, conflicts: &mut Vec<String>) -> Entity {
    let empty = Obj::new();
    let bl: &Obj = b.map_or(&empty, |b| &b.local);
    let mut local: Obj = (*t.local).clone();
    let keys: Vec<&String> = o.local.keys().chain(bl.keys().filter(|k| !o.local.contains_key(*k))).collect();
    for k in keys {
        let (ov, bv, tv) = (o.local.get(k), bl.get(k), t.local.get(k));
        if values_equal(ov, bv) {
            continue;
        }
        if !values_equal(tv, bv) && !values_equal(tv, ov) {
            conflicts.push(format!("{name}: {k}"));
        }
        match ov {
            Some(v) => {
                local.insert(k.clone(), v.clone());
            }
            None => {
                local.remove(k);
            }
        }
    }
    // What is on Meta: the side that downloaded or pushed knows it better.
    let base = if same_base(b.and_then(|b| b.base.as_ref()), t.base.as_ref()) { o.base.clone() } else { t.base.clone() };
    let error = if b.map(|b| &b.error) == Some(&t.error) { o.error.clone() } else { t.error.clone() };
    let mut e = Entity { kind: o.kind, id: o.id.clone(), base, local: Arc::new(local), error };
    e.reshare();
    e
}

/// Put `e` in `out` where it is, or (an item new here) after the item it follows here.
fn put_like(out: &mut Workspace, ours: &Workspace, id: &str, e: Entity) {
    if let Some(slot) = out.entities.get_mut(id) {
        *slot = e;
        return;
    }
    let before = ours.entities.get_index_of(id).and_then(|i| {
        (0..i).rev().find_map(|j| ours.entities.get_index(j).and_then(|(k, _)| out.entities.get_index_of(k)))
    });
    let at = before.map_or(0, |p| p + 1);
    out.entities.shift_insert(at, id.to_string(), e);
}

/// Three-way merge of a workspace. `base` is the file as this side last read or wrote
/// it, `ours` this side now, `theirs` the file now (another program saved it). Both
/// sides' changes are kept; where both changed the same field of the same item, `ours`
/// wins. An item this side changed that the other side pushed or removed is dropped.
pub fn merge(base: &Workspace, ours: &Workspace, theirs: &Workspace) -> (Workspace, MergeReport) {
    let mut rep = MergeReport::default();
    let mut ours = ours.clone();
    let mut out = theirs.clone();
    out.next_temp = ours.next_temp.max(theirs.next_temp).max(1);
    // New items with the same temporary id on both sides: this side's take fresh ids.
    let clashes: Vec<String> = ours
        .entities
        .iter()
        .filter(|(id, e)| e.is_new() && !base.entities.contains_key(*id) && theirs.get(id).is_some_and(|t| !same_entity(t, e)))
        .map(|(id, _)| id.clone())
        .collect();
    for old in clashes {
        let new = out.temp_id();
        ours.rename(&old, &new);
        rep.renamed.push((old, new));
    }

    rep.theirs = theirs.entities.iter().filter(|(id, t)| !same_opt(base.get(id), Some(t))).count()
        + base.entities.keys().filter(|id| !theirs.entities.contains_key(*id)).count();
    rep.server_changed = theirs.pulled_at != base.pulled_at
        || theirs.entities.iter().any(|(id, t)| !same_base(base.get(id).and_then(|b| b.base.as_ref()), t.base.as_ref()))
        || base.entities.iter().any(|(id, b)| b.base.is_some() && !theirs.entities.contains_key(id));

    let mut seen = std::collections::HashSet::new();
    let ids: Vec<String> = ours.entities.keys().chain(base.entities.keys()).filter(|id| seen.insert(id.as_str())).cloned().collect();
    for id in ids {
        let (b, o, t) = (base.get(&id), ours.get(&id), theirs.get(&id));
        if same_opt(o, b) {
            continue;
        }
        rep.ours += 1;
        match (o, t) {
            (Some(o), Some(t)) => {
                let e = if same_opt(Some(t), b) || same_entity(o, t) {
                    o.clone()
                } else {
                    merge_entity(b, o, t, &ours.display_name(&id), &mut rep.conflicts)
                };
                put_like(&mut out, &ours, &id, e);
            }
            // New here.
            (Some(o), None) if b.is_none() => put_like(&mut out, &ours, &id, o.clone()),
            // Pushed under its new id, deleted on Meta, or reverted, over there.
            (Some(_), None) => rep.dropped.push(ours.display_name(&id)),
            // Removed here (a new item reverted or deleted).
            (None, Some(t)) => {
                if !same_opt(Some(t), b) {
                    rep.conflicts.push(format!("{}: removed here", theirs.display_name(&id)));
                }
                out.entities.shift_remove(&id);
            }
            (None, None) => {}
        }
    }

    // The rest of the account: the side that changed a part gives it; the caches join.
    fn pick<T: Clone + PartialEq>(b: &T, o: &T, t: &T) -> T {
        if o != b && t == b { o.clone() } else { t.clone() }
    }
    out.account = pick(&base.account, &ours.account, &theirs.account);
    out.api_version = pick(&base.api_version, &ours.api_version, &theirs.api_version);
    out.pulled_at = pick(&base.pulled_at, &ours.pulled_at, &theirs.pulled_at);
    out.pull_options = pick(&base.pull_options, &ours.pull_options, &theirs.pull_options);
    out.library = pick(&base.library, &ours.library, &theirs.library);
    for (k, v) in &ours.images {
        out.images.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for (k, v) in &ours.pages {
        out.pages.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for (k, v) in &ours.instagram {
        out.instagram.entry(k.clone()).or_insert_with(|| v.clone());
    }
    for (k, v) in &ours.avatars {
        out.avatars.entry(k.clone()).or_insert_with(|| v.clone());
    }
    (out, rep)
}

pub fn normalize_account(id: &str) -> String {
    let id = id.trim();
    if id.starts_with("act_") { id.to_string() } else { format!("act_{id}") }
}

/// Meta stores amounts in the currency's minor unit; these currencies have none.
pub fn currency_offset(currency: &str) -> i64 {
    match currency {
        "CLP" | "COP" | "CRC" | "HUF" | "ISK" | "IDR" | "JPY" | "KRW" | "PYG" | "TWD" | "VND" => 1,
        _ => 100,
    }
}

pub fn money_to_display(v: Option<&Value>, currency: &str) -> String {
    let raw = match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return String::new(),
    };
    let Ok(minor) = raw.parse::<i64>() else { return raw };
    if minor == 0 {
        return String::new();
    }
    let off = currency_offset(currency);
    if off == 1 {
        minor.to_string()
    } else {
        let sign = if minor < 0 { "-" } else { "" };
        let m = minor.abs();
        format!("{sign}{}.{:02}", m / 100, m % 100)
    }
}

/// Accepts "50", "50.5", "50,50", "1.234,56", "1,234.56". Empty = clear (None).
pub fn money_from_display(s: &str, currency: &str) -> Result<Option<Value>> {
    let s: String = s.trim().chars().filter(|c| !c.is_whitespace()).collect();
    let s = s.trim_start_matches("R$").trim_start_matches('$').to_string();
    if s.is_empty() {
        return Ok(None);
    }
    let off = currency_offset(currency);
    // Decide the decimal separator: the last of '.' or ',' if followed by 1-2 digits.
    let last_sep = s.rfind(['.', ',']);
    let (int_part, frac_part) = match last_sep {
        Some(i) if s.len() - i - 1 <= 2 && off != 1 => (&s[..i], &s[i + 1..]),
        _ => (s.as_str(), ""),
    };
    let int_digits: String = int_part.chars().filter(|c| c.is_ascii_digit()).collect();
    if int_digits.is_empty() && frac_part.is_empty() {
        bail!("not an amount: {s}");
    }
    if !int_part.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',')
        || !frac_part.chars().all(|c| c.is_ascii_digit())
    {
        bail!("not an amount: {s}");
    }
    let whole: i64 = if int_digits.is_empty() { 0 } else { int_digits.parse()? };
    let minor = if off == 1 {
        whole
    } else {
        let frac = match frac_part.len() {
            0 => 0,
            1 => frac_part.parse::<i64>()? * 10,
            _ => frac_part[..2].parse::<i64>()?,
        };
        whole * 100 + frac
    };
    Ok(Some(Value::String(minor.to_string())))
}

/// `MAE_DATA_DIR` when set, else the system's folder for app data: `%LOCALAPPDATA%\meta-ads-editor`
/// on Windows, `~/Library/Application Support/meta-ads-editor` on a Mac,
/// `$XDG_DATA_HOME/meta-ads-editor` (usually `~/.local/share/meta-ads-editor`) on Linux.
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("MAE_DATA_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("meta-ads-editor")
}

pub fn workspace_dir() -> PathBuf {
    data_dir().join("workspaces")
}

pub fn workspace_path(account_id: &str) -> PathBuf {
    workspace_dir().join(format!("{}.json", normalize_account(account_id)))
}

/// Workspaces already downloaded on this computer.
#[derive(Serialize, Deserialize)]
struct WorkspaceMeta {
    account: Account,
    pulled_at: Option<String>,
    pending: usize,
}

/// `act_1.json` -> `act_1.meta.json`
fn meta_path(path: &Path) -> PathBuf {
    path.with_extension("meta.json")
}

/// The summary written next to a workspace, if it is not older than the workspace.
/// Read a whole file, trying again for a moment when that fails: an antivirus or a
/// backup tool can hold a file for a split second after it is written. A missing file,
/// or one that is not text, fails at once.
pub fn read_file(path: &Path) -> std::io::Result<String> {
    let mut tries = 0;
    loop {
        match std::fs::read_to_string(path) {
            Err(e) if tries < 4 && !matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

fn read_meta(path: &Path) -> Option<WorkspaceMeta> {
    let mp = meta_path(path);
    let newer = std::fs::metadata(&mp).ok()?.modified().ok()? >= std::fs::metadata(path).ok()?.modified().ok()?;
    if !newer {
        return None;
    }
    serde_json::from_slice(&std::fs::read(mp).ok()?).ok()
}

pub fn list_workspaces() -> Vec<(PathBuf, Account, Option<String>, usize)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(workspace_dir()) else { return out };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.ends_with(".json") || name.ends_with(".meta.json") {
            continue;
        }
        if let Some(m) = read_meta(&p) {
            out.push((p, m.account, m.pulled_at, m.pending));
        } else if let Ok(ws) = Workspace::load(&p) {
            let n = ws.modified_count();
            // Write the summary so next time is instant.
            let meta = WorkspaceMeta { account: ws.account.clone(), pulled_at: ws.pulled_at.clone(), pending: n };
            if let Ok(text) = serde_json::to_vec(&meta) {
                let _ = std::fs::write(meta_path(&p), text);
            }
            out.push((p, ws.account, ws.pulled_at, n));
        }
    }
    out.sort_by_key(|a| a.1.name.to_lowercase());
    out
}

pub fn now_string() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Short human-readable form of a JSON value for tables and diffs.
pub fn short_value(v: Option<&Value>, max: usize) -> String {
    let s = match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    };
    truncate(&s.replace(['\n', '\r'], " "), max)
}

/// "CAMPAIGN_PAUSED" or "user_age_unknown" as words: "Campaign paused", "User age unknown".
pub fn humanize(key: &str) -> String {
    let words = key.replace('_', " ").to_lowercase();
    let mut c = words.chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn money_roundtrip() {
        assert_eq!(money_to_display(Some(&json!("5000")), "BRL"), "50.00");
        assert_eq!(money_to_display(Some(&json!("5")), "BRL"), "0.05");
        assert_eq!(money_to_display(Some(&json!("5000")), "PYG"), "5000");
        let m = |s| money_from_display(s, "BRL").unwrap().unwrap();
        assert_eq!(m("50"), json!("5000"));
        assert_eq!(m("50.5"), json!("5050"));
        assert_eq!(m("50,50"), json!("5050"));
        assert_eq!(m("1.234,56"), json!("123456"));
        assert_eq!(m("1,234.56"), json!("123456"));
        assert_eq!(m("R$ 42"), json!("4200"));
        assert!(money_from_display("", "BRL").unwrap().is_none());
        assert!(money_from_display("abc", "BRL").is_err());
        assert_eq!(money_from_display("150000", "PYG").unwrap().unwrap(), json!("150000"));
    }

    #[test]
    fn copy_on_write() {
        let o = json!({"id": "1", "name": "C", "status": "ACTIVE"}).as_object().unwrap().clone();
        let mut e = Entity::from_server(Kind::Campaign, "1", o);
        assert!(e.same_as_base() && !e.is_modified());
        e.set("name", json!("D"));
        assert!(!e.same_as_base() && e.is_modified());
        assert_eq!(e.base.as_ref().unwrap()["name"], json!("C"), "server copy untouched");
        e.set("name", json!("C"));
        assert!(e.same_as_base(), "undoing the edit shares the server copy again");
        let ws_clone = e.clone();
        assert!(Arc::ptr_eq(&ws_clone.local, &e.local), "copies share data");
    }

    #[test]
    fn storage_omits_unchanged_local() {
        let mut ws = Workspace::new("act_1");
        let o = json!({"id": "1", "name": "C"}).as_object().unwrap().clone();
        ws.entities.insert("1".into(), Entity::from_server(Kind::Campaign, "1", o.clone()));
        let mut changed = o.clone();
        changed.insert("name".into(), json!("C2"));
        ws.entities.insert("2".into(), {
            let mut e = Entity::from_server(Kind::Campaign, "2", o);
            e.local = Arc::new(changed);
            e
        });
        let text = serde_json::to_string(&ws).unwrap();
        assert_eq!(text.matches("\"local\"").count(), 1);
        let back: Workspace = serde_json::from_str(&text).unwrap();
        assert_eq!(back.get("1").unwrap().name(), "C");
        assert_eq!(back.get("2").unwrap().name(), "C2");
        assert!(!back.get("1").unwrap().is_modified() && back.get("2").unwrap().is_modified());
    }

    #[test]
    fn equality_ignores_number_format() {
        assert!(values_equal(Some(&json!("5000")), Some(&json!(5000))));
        assert!(values_equal(None, Some(&Value::Null)));
        assert!(!values_equal(Some(&json!("5000")), Some(&json!("5001"))));
        assert!(values_equal(Some(&json!({"a": 1, "b": 2})), Some(&json!({"b": 2, "a": 1}))));
    }

    /// A campaign with two ad sets, as downloaded.
    fn sample() -> Workspace {
        let mut ws = Workspace::new("act_1");
        ws.account.currency = "BRL".into();
        let add = |ws: &mut Workspace, kind: Kind, v: Value| {
            let o = v.as_object().unwrap().clone();
            let id = o["id"].as_str().unwrap().to_string();
            ws.entities.insert(id.clone(), Entity::from_server(kind, id, o));
        };
        add(&mut ws, Kind::Campaign, json!({"id": "1", "name": "Camp", "status": "ACTIVE"}));
        add(&mut ws, Kind::AdSet, json!({"id": "2", "name": "Set A", "status": "ACTIVE", "campaign_id": "1", "daily_budget": "5000"}));
        add(&mut ws, Kind::AdSet, json!({"id": "3", "name": "Set B", "status": "ACTIVE", "campaign_id": "1", "daily_budget": "7000"}));
        ws
    }

    fn set(ws: &mut Workspace, id: &str, key: &str, v: Value) {
        ws.get_mut(id).unwrap().set(key, v);
    }

    #[test]
    fn merge_keeps_both_sides_changes() {
        let base = sample();
        let mut ours = base.clone();
        let mut theirs = base.clone();
        set(&mut ours, "2", "name", json!("Set A (window)"));
        set(&mut theirs, "2", "daily_budget", json!("6000"));
        set(&mut theirs, "3", "status", json!("PAUSED"));
        let (m, rep) = merge(&base, &ours, &theirs);
        assert_eq!(m.get("2").unwrap().name(), "Set A (window)");
        assert_eq!(m.get("2").unwrap().get("daily_budget"), Some(&json!("6000")), "a field of the same item changed there");
        assert_eq!(m.get("3").unwrap().status(), "PAUSED");
        assert!(rep.conflicts.is_empty() && rep.dropped.is_empty());
        assert_eq!(rep.theirs, 2);
        assert!(!rep.server_changed);
    }

    #[test]
    fn merge_same_field_keeps_ours_and_says_so() {
        let base = sample();
        let mut ours = base.clone();
        let mut theirs = base.clone();
        set(&mut ours, "2", "name", json!("Mine"));
        set(&mut theirs, "2", "name", json!("Agent's"));
        let (m, rep) = merge(&base, &ours, &theirs);
        assert_eq!(m.get("2").unwrap().name(), "Mine");
        assert_eq!(rep.conflicts, vec!["Mine: name".to_string()]);
        // The same value on both sides is no conflict.
        set(&mut theirs, "2", "name", json!("Mine"));
        assert!(merge(&base, &ours, &theirs).1.conflicts.is_empty());
    }

    #[test]
    fn merge_with_nothing_changed_here_is_the_file() {
        let base = sample();
        let mut theirs = base.clone();
        set(&mut theirs, "1", "name", json!("Renamed"));
        theirs.entities.shift_remove("3");
        let (m, rep) = merge(&base, &base, &theirs);
        assert_eq!(m.get("1").unwrap().name(), "Renamed");
        assert!(m.get("3").is_none());
        assert_eq!(rep.ours, 0);
        assert!(rep.server_changed, "an item that was on Meta left the file");
    }

    #[test]
    fn merge_renames_a_clashing_new_item_with_its_children() {
        let base = sample();
        let mut ours = base.clone();
        let mut theirs = base.clone();
        // Both sides create "new_1": a campaign here (with an ad set in it), an ad set there.
        let c = ours.temp_id();
        ours.entities.insert(c.clone(), Entity::new_local(Kind::Campaign, c.clone(), json!({"name": "Mine"}).as_object().unwrap().clone()));
        let s = ours.temp_id();
        let o = json!({"name": "In mine", "campaign_id": c}).as_object().unwrap().clone();
        ours.entities.insert(s.clone(), Entity::new_local(Kind::AdSet, s.clone(), o));
        let t = theirs.temp_id();
        assert_eq!(t, c);
        let o = json!({"name": "Theirs", "campaign_id": "1"}).as_object().unwrap().clone();
        theirs.entities.insert(t.clone(), Entity::new_local(Kind::AdSet, t.clone(), o));
        let (m, rep) = merge(&base, &ours, &theirs);
        assert_eq!(m.get("new_1").unwrap().name(), "Theirs");
        let (old, new) = &rep.renamed[0];
        assert_eq!(old, "new_1");
        assert_eq!(m.get(new).unwrap().name(), "Mine");
        let child = m.entities.values().find(|e| e.name() == "In mine").unwrap();
        assert_eq!(child.parent_id(), Some(new.as_str()), "the ad set follows its campaign");
        assert!(m.next_temp > 3);
    }

    #[test]
    fn merge_drops_a_change_to_an_item_pushed_over_there() {
        let mut base = sample();
        let n = base.temp_id();
        base.entities.insert(n.clone(), Entity::new_local(Kind::Campaign, n.clone(), json!({"name": "New"}).as_object().unwrap().clone()));
        let mut ours = base.clone();
        set(&mut ours, &n, "name", json!("New, renamed here"));
        // There it was pushed: it is "900" now, as on Meta.
        let mut theirs = base.clone();
        theirs.rename(&n, "900");
        let e = theirs.get_mut("900").unwrap();
        e.base = Some(e.local.clone());
        let (m, rep) = merge(&base, &ours, &theirs);
        assert!(m.get(&n).is_none(), "no second copy to create");
        assert_eq!(m.get("900").unwrap().name(), "New");
        assert_eq!(rep.dropped, vec!["New, renamed here".to_string()]);
        assert!(rep.server_changed);
    }

    #[test]
    fn save_merging_brings_in_what_another_program_saved() {
        let dir = std::env::temp_dir().join(format!("mae-merge-test-{}", std::process::id()));
        let path = dir.join("act_1.json");
        sample().save(&path).unwrap();
        // The window opens the account; an agent opens it too and saves a change.
        let mut window = OnDisk::load(&path).unwrap();
        let mut agent = OnDisk::load(&path).unwrap();
        let mut a = agent.ws.clone();
        set(&mut a, "3", "status", json!("PAUSED"));
        save_merging(&path, &mut a, &mut agent).unwrap();
        // The window did not see it, but its save does not lose it.
        let mut w = window.ws.clone();
        assert_eq!(w.save_unless_changed(&path, window.stamp).unwrap(), SaveOutcome::Changed);
        set(&mut w, "2", "name", json!("Edited in the window"));
        let rep = save_merging(&path, &mut w, &mut window).unwrap();
        assert_eq!(rep.theirs, 1);
        let back = Workspace::load(&path).unwrap();
        assert_eq!(back.get("3").unwrap().status(), "PAUSED");
        assert_eq!(back.get("2").unwrap().name(), "Edited in the window");
        assert_eq!(window.stamp, FileStamp::of(&path), "the window knows the file it wrote");
        let leftovers = std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).count();
        assert_eq!(leftovers, 0, "no temporary files left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
