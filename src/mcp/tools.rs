//! The tools of `mae mcp`: names, descriptions and argument schemas, and what each one
//! does, on top of the functions the editor window and `mae` use. Results are JSON.
//! Money is shown and taken in the currency's normal units ("50.00 BRL"), as in the editor.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::Server;
use crate::api;
use crate::csv_io;
use crate::edit::{self, Case, TextSlot};
use crate::library::{self, AudienceUse, AudienceUsage, text};
use crate::media::{self, MediaRef};
use crate::model::{self, Entity, FieldSpec, FieldType, Kind, OnDisk, PullOptions, Workspace};
use crate::settings::AppSettings;
use crate::sync::{self, Action, Op, Outcome, RunReport};
use crate::targeting::{self, Found, Gender, SearchWhat};

type Obj = Map<String, Value>;

// ---------------------------------------------------------------------------
// Definitions
// ---------------------------------------------------------------------------

struct Tool {
    name: &'static str,
    title: &'static str,
    description: String,
    /// JSON schema of the arguments (`account` is added for the tools that take one).
    properties: Value,
    required: &'static [&'static str],
    account: bool,
    read_only: bool,
    /// Can undo or overwrite something that is not only local (push).
    destructive: bool,
    idempotent: bool,
    /// Talks to Meta.
    online: bool,
}

const ACCOUNT_DOC: &str =
    "Ad account id (act_123 or 123). Optional when only one account is downloaded, or when the server was started with --account.";

fn level_schema(doc: &str) -> Value {
    json!({ "type": "string", "enum": ["campaign", "adset", "ad", "creative"], "description": doc })
}

fn ids_schema(doc: &str) -> Value {
    json!({ "type": "array", "items": { "type": "string" }, "description": doc })
}

fn tools(allow_push: bool) -> Vec<Tool> {
    let after_review = if allow_push {
        "check_changes validates them with Meta; push_changes sends them, with this plan_id, after the user approved this list."
    } else {
        "check_changes validates them with Meta; the user pushes them in the editor window."
    };
    type Required = &'static [&'static str];
    let read = |name: &'static str, title: &'static str, description: &str, properties: Value, required: Required, online: bool| Tool {
        name,
        title,
        description: description.to_string(),
        properties,
        required,
        account: true,
        read_only: true,
        destructive: false,
        idempotent: true,
        online,
    };
    let change = |name: &'static str, title: &'static str, description: &str, properties: Value, required: Required, idempotent: bool| Tool {
        name,
        title,
        description: description.to_string(),
        properties,
        required,
        account: true,
        read_only: false,
        destructive: false,
        idempotent,
        online: false,
    };
    let mut v = vec![
        Tool {
            account: false,
            ..read(
                "list_accounts",
                "Ad accounts",
                "Ad accounts downloaded to this computer, with their pending (not pushed) changes and the business portfolio \
                 (Business Manager) that owns each. With online=true, also every ad account the Meta token can reach.",
                json!({ "online": { "type": "boolean", "description": "Also list the accounts on Meta: 2 calls plus 2 per business the user is in, kept for 10 minutes within this session." } }),
                &[],
                true,
            )
        },
        read(
            "account_summary",
            "Account summary",
            "A downloaded account: currency, time zone, when it was downloaded, how many campaigns, ad sets, ads and \
             creatives it has, and how many have pending changes or errors from the last push.",
            json!({}),
            &[],
            false,
        ),
        read(
            "list_items",
            "List items",
            "Campaigns, ad sets, ads or creatives of the local copy (no call to Meta), with status, delivery, budget and \
             pending changes. Filter by parent, name, status, ids or pending changes; page with limit and offset. Budgets \
             are in the currency's normal units. Items not pushed yet have ids starting with new_.",
            json!({
                "level": level_schema("What to list."),
                "parent_id": { "type": "string", "description": "Only items inside this campaign or ad set." },
                "search": { "type": "string", "description": "Only names containing this text (any case)." },
                "status": ids_schema("Only these statuses or delivery statuses, e.g. [\"ACTIVE\"] or [\"PAUSED\", \"CAMPAIGN_PAUSED\"]."),
                "pending_only": { "type": "boolean", "description": "Only items with changes not pushed yet." },
                "ids": ids_schema("Only these ids."),
                "fields": ids_schema("Extra fields to include as stored, e.g. [\"targeting\", \"bid_amount\"]."),
                "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Default 100." },
                "offset": { "type": "integer", "minimum": 0, "description": "Skip this many (from next_offset)." }
            }),
            &["level"],
            false,
        ),
        read(
            "get_item",
            "Item details",
            "Everything about up to 20 items: each field, and for fields changed locally the value on Meta too. Ads also \
             show their content: texts (primary_text, headline, description, link, call_to_action), URL parameters, the \
             image or video of each placement line, the Facebook page and the Instagram account.",
            json!({ "ids": ids_schema("Ids of campaigns, ad sets, ads or creatives.") }),
            &["ids"],
            false,
        ),
        read(
            "pending_changes",
            "Pending changes",
            &format!(
                "What a push would send to Meta, field by field (from, to), with notes and each item's last error. \
                 Optionally only some items (with what they need created first). {after_review}"
            ),
            json!({ "ids": ids_schema("Only the changes of these items.") }),
            &[],
            false,
        ),
        Tool {
            account: false,
            ..read(
                "field_guide",
                "Field guide",
                "Which fields can be changed at each level, their types and accepted values, which can only be set on \
                 new items, and how values are written (money, dates, JSON, ad content). Read it before set_fields when \
                 unsure.",
                json!({ "level": level_schema("Only this level.") }),
                &[],
                false,
            )
        },
        Tool {
            read_only: false,
            ..read(
                "library",
                "Pixels and audiences",
                "The account's pixels, custom conversions and audiences (downloaded with the account), with how many ad \
                 sets use each. refresh=true downloads them again from Meta first.",
                json!({ "refresh": { "type": "boolean", "description": "Download them again from Meta first." } }),
                &[],
                true,
            )
        },
        read(
            "audience",
            "Audience",
            "One audience: type, size, status, its rule or lookalike source (read from Meta the first time), and the ad \
             sets that include or exclude it.",
            json!({ "audience_id": { "type": "string" } }),
            &["audience_id"],
            true,
        ),
        read(
            "pixel_events",
            "Pixel events",
            "Event counts of a pixel per day, read from Meta (a few hours behind). Counts read in the last 30 minutes \
             are answered from the account's copy, without a call.",
            json!({
                "pixel_id": { "type": "string", "description": "Default: the account's first pixel." },
                "days": { "type": "integer", "minimum": 1, "maximum": 90, "description": "Default 7." },
                "refresh": { "type": "boolean", "description": "Read Meta again even when the counts were read a moment ago." }
            }),
            &[],
            true,
        ),
        read(
            "search_targeting",
            "Search targeting",
            "Search Meta's targeting options (read only): places (countries, regions, cities, postcodes) or detailed \
             targeting (interests, behaviors, demographics, job titles). Pass the results, as they are, to \
             edit_targeting.",
            json!({
                "kind": { "type": "string", "enum": ["places", "interests"], "description": "interests covers all detailed targeting." },
                "query": { "type": "string" }
            }),
            &["kind", "query"],
            true,
        ),
        change(
            "set_fields",
            "Set fields",
            "Change fields of campaigns, ad sets or ads in the local copy (pending until pushed). fields maps field to \
             value, written as in the editor: money in normal units (\"50.00\"), choices by name (\"PAUSED\", \
             \"LOWEST_COST_WITHOUT_CAP\"), dates in ISO 8601 with the offset, JSON fields (targeting, promoted_object, \
             frequency_control_specs) as objects in Meta's format, null to clear. On an ad you can also set its content: \
             primary_text, headline, description, link, call_to_action (a string, or a list on ads with several \
             options), url_tags, page_id, instagram_user_id; that ad gets its own copy of the creative and no other ad \
             changes. field_guide lists every field.",
            json!({
                "ids": ids_schema("Items to change; the same fields go to each."),
                "fields": { "type": "object", "description": "{\"field\": value}" }
            }),
            &["ids", "fields"],
            true,
        ),
        change(
            "set_status",
            "Set status",
            "Activate, pause, archive or delete campaigns, ad sets or ads. Deleting an item that was never pushed removes \
             it at once; the others are deleted on Meta at the next push.",
            json!({
                "ids": ids_schema("Items to change."),
                "status": { "type": "string", "enum": ["ACTIVE", "PAUSED", "ARCHIVED", "DELETED"] }
            }),
            &["ids", "status"],
            true,
        ),
        change(
            "change_budget",
            "Change budgets",
            "Raise, lower or set the budgets of campaigns or ad sets (the daily or lifetime budget they have). change: \
             \"+20%\", \"-15%\" or \"=50.00\" (normal currency units). Items without a budget of their own are left \
             alone.",
            json!({
                "ids": ids_schema("Campaigns or ad sets."),
                "change": { "type": "string", "description": "\"+20%\", \"-15%\" or \"=50.00\"" }
            }),
            &["ids", "change"],
            false,
        ),
        change(
            "rename",
            "Rename",
            "Rename items: find and replace in their names, add a prefix or a suffix, and/or change the capitalization.",
            json!({
                "ids": ids_schema("Items to rename."),
                "find": { "type": "string" },
                "replace": { "type": "string" },
                "prefix": { "type": "string" },
                "suffix": { "type": "string" },
                "case": { "type": "string", "enum": ["words", "first", "upper", "lower"], "description": "words: Each Word; first: first letter only." }
            }),
            &["ids"],
            false,
        ),
        change(
            "set_ad_media",
            "Set ad image or video",
            "Put an image or a video on one placement line of an ad (lines as get_item lists them in content.media), or \
             on all of them. media: an image hash or a video id already in the account (other ads' media show them). The \
             ad gets its own copy of its creative.",
            json!({
                "ad_id": { "type": "string" },
                "media": { "type": "string", "description": "Image hash, or video id." },
                "line": { "type": "integer", "minimum": 1, "description": "Line number; omit for every line." }
            }),
            &["ad_id", "media"],
            true,
        ),
        change(
            "edit_targeting",
            "Edit targeting",
            "Change the targeting of ad sets: add or exclude places and interests found with search_targeting, remove \
             items by id, set ages and gender, turn Advantage+ audience on or off, include or exclude custom audiences \
             from the library. Anything else: set the targeting JSON with set_fields.",
            json!({
                "adset_ids": ids_schema("Ad sets to change."),
                "add": { "type": "array", "items": { "type": "object" }, "description": "Results of search_targeting to include." },
                "exclude": { "type": "array", "items": { "type": "object" }, "description": "Results of search_targeting to exclude." },
                "remove": ids_schema("Ids or keys of places, interests or audiences to take out."),
                "age_min": { "type": "integer", "minimum": 13, "maximum": 65 },
                "age_max": { "type": "integer", "minimum": 13, "maximum": 65 },
                "gender": { "type": "string", "enum": ["all", "men", "women"] },
                "advantage_audience": { "type": "boolean" },
                "include_audiences": ids_schema("Custom audience ids to include."),
                "exclude_audiences": ids_schema("Custom audience ids to exclude.")
            }),
            &["adset_ids"],
            true,
        ),
        change(
            "duplicate",
            "Duplicate",
            "Copy a campaign, ad set or ad; copies start paused. deep=true also copies what is inside. into puts the copy \
             in another parent (a campaign for ad sets, an ad set for ads). count makes several copies.",
            json!({
                "id": { "type": "string" },
                "deep": { "type": "boolean" },
                "into": { "type": "string" },
                "count": { "type": "integer", "minimum": 1, "maximum": 50 }
            }),
            &["id"],
            false,
        ),
        change(
            "create_item",
            "Create",
            "Create a campaign, an ad set (in a campaign) or an ad (in an ad set) in the local copy, paused. New ad sets \
             and ads start from their siblings' settings where there are any; fields sets more (as set_fields). For an \
             ad, copy_content_from takes the texts, media and page of another ad.",
            json!({
                "level": { "type": "string", "enum": ["campaign", "adset", "ad"] },
                "parent_id": { "type": "string", "description": "The campaign of a new ad set, the ad set of a new ad." },
                "name": { "type": "string" },
                "fields": { "type": "object", "description": "{\"field\": value}, as in set_fields." },
                "copy_content_from": { "type": "string", "description": "Ad id." }
            }),
            &["level"],
            false,
        ),
        change(
            "revert",
            "Discard changes",
            "Discard local changes: those of some items (items never pushed are removed), of some fields of them, or \
             all=true for the whole account. On ads, the field \"content\" puts the ad's content back as on Meta.",
            json!({
                "ids": ids_schema("Items to put back as on Meta."),
                "fields": ids_schema("Only these fields of those items."),
                "all": { "type": "boolean" }
            }),
            &[],
            true,
        ),
        change(
            "import_table",
            "Import a table",
            "Apply a table of changes as the editor's spreadsheet import does: CSV or TSV text with a header row of field \
             names and an id column (an empty id creates an item); empty cells leave fields as they are. export_table \
             shows the columns.",
            json!({
                "text": { "type": "string", "description": "The table, header row first." },
                "level": { "type": "string", "enum": ["campaign", "adset", "ad", "creative"], "description": "Default: told by the columns." }
            }),
            &["text"],
            false,
        ),
        Tool {
            read_only: true,
            ..change(
                "export_table",
                "Export a table",
                "The items of one level as a CSV or TSV table with the columns import_table takes: returned as text, or \
                 saved to a file (for big accounts, or for the user to open in a spreadsheet).",
                json!({
                    "level": level_schema("What to export."),
                    "ids": ids_schema("Only these items."),
                    "file": { "type": "string", "description": "Save to this path instead of returning the text." },
                    "delimiter": { "type": "string", "enum": ["comma", "semicolon", "tab"] }
                }),
                &["level"],
                true,
            )
        },
        Tool {
            online: true,
            ..change(
                "download_account",
                "Download an account",
                "Download an ad account from Meta into the local copy, or refresh it. Changes not pushed yet are kept; \
                 where Meta changed the same field, the local value stays and it is reported as a conflict. Big accounts \
                 take tens of seconds, and each download spends several of the account's API calls (the result says how \
                 many): the local copy answers every reading tool, so download again only to get what changed on Meta \
                 since `downloaded_at` (account_summary).",
                json!({
                    "include_archived": { "type": "boolean", "description": "Also archived campaigns, ad sets and ads." },
                    "campaign_ids": ids_schema("Only these campaigns (default: as the last download, or all).")
                }),
                &[],
                true,
            )
        },
        read(
            "check_changes",
            "Check with Meta",
            "Ask Meta to validate every pending change without applying anything (validate only). Answers ok or Meta's \
             error for each change. Changes that need a new item created first cannot be checked before it exists.",
            json!({}),
            &[],
            true,
        ),
        read(
            "preview_link",
            "Ad preview",
            "A link to Meta's preview of an ad as in the local copy (edits included), for a placement format.",
            json!({
                "ad_id": { "type": "string" },
                "format": {
                    "type": "string",
                    "description": "MOBILE_FEED_STANDARD (default), INSTAGRAM_STANDARD, INSTAGRAM_STORY, INSTAGRAM_REELS, or another of Meta's ad_format values."
                }
            }),
            &["ad_id"],
            true,
        ),
        read(
            "api_usage",
            "API limits",
            "How much of Meta's API limits the account is using now, and whether Meta is blocking it (one light call; \
             none when this session read the account's usage in the last minute).",
            json!({}),
            &[],
            true,
        ),
    ];
    if allow_push {
        v.push(Tool {
            name: "push_changes",
            title: "Push to Meta",
            description: "Send the pending changes to Meta, exactly as reviewed: plan_id must be the one pending_changes \
                          gave for the same ids, after the user approved that list. Ads that become active start \
                          spending money. Changes Meta refuses stay pending, with its error."
                .into(),
            properties: json!({
                "plan_id": { "type": "string", "description": "From pending_changes." },
                "ids": ids_schema("Only these items (with what they need created first), as given to pending_changes."),
                "force": { "type": "boolean", "description": "Push even where Meta changed the same fields since the download." }
            }),
            required: &["plan_id"],
            account: true,
            read_only: false,
            destructive: true,
            idempotent: false,
            online: true,
        });
    }
    v
}

pub(super) fn definitions(allow_push: bool) -> Vec<Value> {
    tools(allow_push)
        .into_iter()
        .map(|t| {
            let mut props = t.properties.as_object().cloned().unwrap_or_default();
            if t.account {
                props.insert("account".into(), json!({ "type": "string", "description": ACCOUNT_DOC }));
            }
            let mut schema = json!({ "type": "object", "properties": props, "additionalProperties": false });
            if !t.required.is_empty() {
                schema["required"] = json!(t.required);
            }
            json!({
                "name": t.name,
                "title": t.title,
                "description": t.description,
                "inputSchema": schema,
                "annotations": {
                    "title": t.title,
                    "readOnlyHint": t.read_only,
                    "destructiveHint": t.destructive,
                    "idempotentHint": t.idempotent,
                    "openWorldHint": t.online
                }
            })
        })
        .collect()
}

pub(super) fn exists(name: &str, allow_push: bool) -> bool {
    tools(allow_push).iter().any(|t| t.name == name)
}

pub(super) fn call(s: &mut Server, name: &str, args: &Value, progress: &mut dyn FnMut(String)) -> Result<Value> {
    match name {
        "list_accounts" => list_accounts(s, args),
        "account_summary" => account_summary(s, args),
        "list_items" => list_items(s, args),
        "get_item" => get_item(s, args),
        "pending_changes" => pending_changes(s, args),
        "field_guide" => field_guide(args),
        "library" => library_tool(s, args, progress),
        "audience" => audience(s, args),
        "pixel_events" => pixel_events(s, args),
        "search_targeting" => search_targeting(s, args),
        "set_fields" => set_fields(s, args),
        "set_status" => set_status(s, args),
        "change_budget" => change_budget(s, args),
        "rename" => rename(s, args),
        "set_ad_media" => set_ad_media(s, args),
        "edit_targeting" => edit_targeting(s, args),
        "duplicate" => duplicate(s, args),
        "create_item" => create_item(s, args),
        "revert" => revert(s, args),
        "import_table" => import_table(s, args),
        "export_table" => export_table(s, args),
        "download_account" => download_account(s, args, progress),
        "check_changes" => check_changes(s, args, progress),
        "push_changes" => push_changes(s, args, progress),
        "preview_link" => preview_link(s, args),
        "api_usage" => api_usage(s, args),
        _ => bail!("unknown tool {name}"),
    }
}

// ---------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------

struct Args<'a> {
    map: &'a Obj,
}

impl<'a> Args<'a> {
    /// The arguments of a call; a name the tool does not take is an error (a typo would
    /// otherwise be ignored without a word).
    fn new(v: &'a Value, allowed: &[&str]) -> Result<Args<'a>> {
        let map = v.as_object().context("arguments must be an object")?;
        if let Some(k) = map.keys().find(|k| !allowed.contains(&k.as_str())) {
            bail!("unknown argument {k:?}; this tool takes: {}", allowed.join(", "));
        }
        Ok(Args { map })
    }

    fn get(&self, k: &str) -> Option<&'a Value> {
        self.map.get(k).filter(|v| !v.is_null())
    }

    fn str(&self, k: &str) -> Result<Option<&'a str>> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => bail!("{k} must be a string"),
        }
    }

    fn need_str(&self, k: &str) -> Result<&'a str> {
        self.str(k)?.filter(|s| !s.trim().is_empty()).with_context(|| format!("{k} is required"))
    }

    fn opt_bool(&self, k: &str) -> Result<Option<bool>> {
        match self.get(k) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => bail!("{k} must be true or false"),
        }
    }

    fn bool(&self, k: &str) -> Result<bool> {
        Ok(self.opt_bool(k)?.unwrap_or(false))
    }

    fn int(&self, k: &str) -> Result<Option<i64>> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => v.as_i64().map(Some).with_context(|| format!("{k} must be a whole number")),
        }
    }

    /// A list of strings (ids may come as numbers; a string with commas is a list too).
    fn strings(&self, k: &str) -> Result<Vec<String>> {
        let one = |v: &Value| match v {
            Value::String(s) => Ok(s.trim().to_string()),
            Value::Number(n) => Ok(n.to_string()),
            _ => bail!("{k} must be a list of strings"),
        };
        let all: Vec<String> = match self.get(k) {
            None => Vec::new(),
            Some(Value::String(s)) => s.split([',', ';', ' ', '\n']).map(|x| x.trim().to_string()).collect(),
            Some(Value::Array(a)) => a.iter().map(one).collect::<Result<_>>()?,
            Some(v) => vec![one(v)?],
        };
        Ok(all.into_iter().filter(|x| !x.is_empty()).collect())
    }

    fn need_strings(&self, k: &str) -> Result<Vec<String>> {
        let v = self.strings(k)?;
        if v.is_empty() {
            bail!("{k} is required");
        }
        Ok(v)
    }

    fn objects(&self, k: &str) -> Result<Vec<&'a Value>> {
        match self.get(k) {
            None => Ok(Vec::new()),
            Some(Value::Array(a)) => Ok(a.iter().collect()),
            Some(v @ Value::Object(_)) => Ok(vec![v]),
            Some(_) => bail!("{k} must be a list of objects"),
        }
    }
}

fn level(s: &str) -> Result<Kind> {
    Kind::parse(s).with_context(|| format!("level must be campaign, adset, ad or creative, not {s:?}"))
}

fn level_key(k: Kind) -> &'static str {
    match k {
        Kind::Campaign => "campaign",
        Kind::AdSet => "adset",
        Kind::Ad => "ad",
        Kind::Creative => "creative",
    }
}

// ---------------------------------------------------------------------------
// How items look in results
// ---------------------------------------------------------------------------

fn money(ws: &Workspace, v: Option<&Value>) -> Option<String> {
    let s = ws.money_to_display(v);
    (!s.is_empty()).then(|| format!("{s} {}", ws.account.currency))
}

/// A field's value as results show it: money in normal units with the currency, the
/// rest as stored.
fn field_value(ws: &Workspace, kind: Kind, key: &str, v: Option<&Value>) -> Value {
    match (kind.field(key).map(|f| f.ty), v) {
        (_, None | Some(Value::Null)) => Value::Null,
        (Some(FieldType::Money), v) => money(ws, v).map_or(Value::Null, Value::String),
        (_, Some(v)) => v.clone(),
    }
}

fn budget(ws: &Workspace, e: &Entity) -> Option<String> {
    let k = edit::budget_key(e)?;
    let kind = if k == "daily_budget" { "daily" } else { "lifetime" };
    money(ws, e.get(k)).map(|m| format!("{m} ({kind})"))
}

/// "new", "delete" or "changed": what a push would do to the item.
fn pending(e: &Entity) -> Option<&'static str> {
    if e.is_new() {
        Some("new")
    } else if e.is_deleted() && e.field_changed("status") {
        Some("delete")
    } else if e.is_modified() {
        Some("changed")
    } else {
        None
    }
}

fn put(r: &mut Obj, k: &str, v: Option<&Value>) {
    if let Some(v) = v.filter(|v| !v.is_null()) {
        r.insert(k.into(), v.clone());
    }
}

/// One line of `list_items`.
fn row(ws: &Workspace, e: &Entity, extra: &[String]) -> Value {
    let mut r = Obj::new();
    r.insert("id".into(), json!(e.id));
    r.insert("name".into(), json!(e.name()));
    if e.kind != Kind::Creative {
        r.insert("status".into(), json!(e.status()));
        if e.delivery() != e.status() {
            r.insert("delivery".into(), json!(e.delivery()));
        }
    }
    if let Some(p) = pending(e) {
        r.insert("pending".into(), json!(p));
        if p == "changed" {
            r.insert("changed_fields".into(), json!(edit::change_list(ws, e)));
        }
    }
    match e.kind {
        Kind::Campaign => {
            put(&mut r, "objective", e.get("objective"));
            if let Some(b) = budget(ws, e) {
                r.insert("budget".into(), json!(b));
            }
            put(&mut r, "bid_strategy", e.get("bid_strategy"));
        }
        Kind::AdSet => {
            put(&mut r, "campaign_id", e.get("campaign_id"));
            if let Some(b) = budget(ws, e) {
                r.insert("budget".into(), json!(b));
            }
            put(&mut r, "optimization_goal", e.get("optimization_goal"));
        }
        Kind::Ad => {
            put(&mut r, "adset_id", e.get("adset_id"));
            if let Some(c) = ws.campaign_of(e) {
                r.insert("campaign_id".into(), json!(c));
            }
            if let Some(c) = e.creative_id() {
                r.insert("creative_id".into(), json!(c));
            }
        }
        Kind::Creative => {
            r.insert("used_by_ads".into(), json!(edit::creative_usage(ws, &e.id)));
            put(&mut r, "object_type", e.get("object_type"));
        }
    }
    if let Some(err) = &e.error {
        r.insert("last_error".into(), json!(err));
    }
    for f in extra {
        r.insert(f.clone(), field_value(ws, e.kind, f, e.get(f)));
    }
    Value::Object(r)
}

fn texts(local: &Obj) -> Value {
    let mut t = Obj::new();
    for slot in TextSlot::ALL {
        let v = edit::get_texts(local, slot);
        if !v.is_empty() {
            t.insert(slot.key().into(), json!(v));
        }
    }
    Value::Object(t)
}

fn media_json(m: Option<&MediaRef>) -> Value {
    match m {
        Some(MediaRef::Image { hash }) => json!({ "image": hash }),
        Some(MediaRef::Video { id, .. }) => json!({ "video": id }),
        None => Value::Null,
    }
}

/// An ad's content, as the editor shows it: the creative is part of the ad.
fn ad_content(ws: &Workspace, ad: &Entity) -> Option<Value> {
    let cid = ad.creative_id()?;
    let Some(cr) = ws.get(cid) else {
        return Some(json!({ "creative_id": cid, "note": "this creative's content was not downloaded" }));
    };
    let mut c = Obj::new();
    c.insert("creative_id".into(), json!(cid));
    let others = edit::creative_usage(ws, cid).saturating_sub(1);
    if others > 0 {
        c.insert("shared_with_other_ads".into(), json!(others));
    }
    c.insert("texts".into(), texts(&cr.local));
    put(&mut c, "url_tags", cr.get("url_tags"));
    if let Some(p) = model::creative_page_id(&cr.local) {
        c.insert("facebook_page".into(), json!({ "id": p, "name": ws.pages.get(&p) }));
    }
    if let Some(i) = model::creative_instagram_id(&cr.local) {
        let user = ws.instagram.get(&i).filter(|u| !u.is_empty());
        c.insert("instagram_account".into(), json!({ "id": i, "username": user }));
    }
    let lines = media::slots(&cr.local);
    if lines.is_empty() {
        if cr.get("object_story_id").is_some() || cr.get("source_instagram_media_id").is_some() {
            c.insert("uses_existing_post".into(), json!(true));
        }
    } else {
        let lines: Vec<Value> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let mut x = json!({ "line": i + 1, "placements": l.title, "where": l.places, "media": media_json(l.media.as_ref()) });
                if !l.name.is_empty() {
                    x["name"] = json!(l.name);
                }
                if !l.editable {
                    x["editable"] = json!(false);
                }
                x
            })
            .collect();
        c.insert("media".into(), json!(lines));
    }
    let changed = edit::content_changes(ws, ad);
    if !changed.is_empty() {
        c.insert("changed".into(), json!(changed));
    }
    Some(Value::Object(c))
}

/// Everything about one item (`get_item`).
fn detail(ws: &Workspace, e: &Entity) -> Value {
    let mut r = Obj::new();
    r.insert("id".into(), json!(e.id));
    r.insert("level".into(), json!(level_key(e.kind)));
    r.insert("name".into(), json!(e.name()));
    if let Some(p) = pending(e) {
        r.insert("pending".into(), json!(p));
    }
    if let Some(err) = &e.error {
        r.insert("last_error".into(), json!(err));
    }
    if let (Some(pk), Some(p)) = (e.kind.parent_kind(), e.parent_id()) {
        r.insert(level_key(pk).into(), json!({ "id": p, "name": ws.display_name(p) }));
    }
    if e.kind == Kind::Ad
        && let Some(c) = ws.campaign_of(e)
    {
        r.insert("campaign".into(), json!({ "id": c, "name": ws.display_name(c) }));
    }
    let mut fields = Obj::new();
    for spec in e.kind.fields() {
        if spec.key == "id" || (e.kind == Kind::Ad && spec.key == "creative") {
            continue;
        }
        if let Some(v) = e.get(spec.key) {
            fields.insert(spec.key.into(), field_value(ws, e.kind, spec.key, Some(v)));
        }
    }
    r.insert("fields".into(), Value::Object(fields));
    if !e.is_new() {
        let mut changes = Obj::new();
        for k in e.changed_keys() {
            if e.kind == Kind::Ad && k == "creative" {
                continue;
            }
            let now = field_value(ws, e.kind, k, e.get(k));
            changes.insert(k.into(), json!({ "now": now, "on_meta": field_value(ws, e.kind, k, e.base_get(k)) }));
        }
        if !changes.is_empty() {
            r.insert("changes".into(), Value::Object(changes));
        }
    }
    match e.kind {
        Kind::Campaign => {
            r.insert("ad_sets".into(), json!(ws.children(&e.id).filter(|c| !c.is_deleted()).count()));
        }
        Kind::AdSet => {
            r.insert("ads".into(), json!(ws.children(&e.id).filter(|c| !c.is_deleted()).count()));
        }
        Kind::Ad => {
            if let Some(c) = ad_content(ws, e) {
                r.insert("content".into(), c);
            }
            put(&mut r, "review_feedback", e.get("ad_review_feedback"));
        }
        Kind::Creative => {
            r.insert("texts".into(), texts(&e.local));
            r.insert("used_by_ads".into(), json!(edit::creative_usage(ws, &e.id)));
        }
    }
    Value::Object(r)
}

fn counts(ws: &Workspace) -> Value {
    let mut levels = Obj::new();
    for kind in Kind::ALL {
        let all: Vec<&Entity> = ws.of_kind(kind).collect();
        let n = |f: &dyn Fn(&Entity) -> bool| all.iter().filter(|e| f(e)).count();
        levels.insert(
            kind.plural().to_lowercase().replace(' ', "_"),
            json!({
                "total": all.len(),
                "new": n(&|e| e.is_new()),
                "changed": n(&|e| pending(e) == Some("changed")),
                "to_delete": n(&|e| pending(e) == Some("delete")),
                "with_errors": n(&|e| e.error.is_some()),
            }),
        );
    }
    Value::Object(levels)
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// How long the list of ad accounts on Meta is kept within a session.
const ACCOUNTS_KEPT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

fn list_accounts(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["online"])?;
    let local = model::list_workspaces();
    let downloaded: Vec<Value> = local
        .iter()
        .map(|(_, acc, pulled, n)| {
            let mut v = json!({ "id": acc.id, "name": acc.name, "currency": acc.currency, "downloaded_at": pulled, "pending_changes": n });
            if !acc.business.is_empty() {
                v["business"] = json!(acc.business);
            }
            v
        })
        .collect();
    let mut out = json!({ "downloaded": downloaded });
    if let Some(d) = &s.opts.account {
        out["default_account"] = json!(model::normalize_account(d));
    }
    if a.bool("online")? {
        let have: HashSet<&str> = local.iter().map(|(_, acc, _, _)| acc.id.as_str()).collect();
        // Read a moment ago: the same list, without the calls again.
        let list = match &s.accounts {
            Some((at, list)) if at.elapsed() < ACCOUNTS_KEPT => list.clone(),
            _ => {
                let g = s.graph()?;
                let list = api::list_ad_accounts(&g).map_err(|e| s.graph_error(e))?;
                s.accounts = Some((std::time::Instant::now(), list.clone()));
                list
            }
        };
        out["on_meta"] = list
            .iter()
            .map(|x| {
                let mut v = json!({ "id": x.id, "name": x.name, "currency": x.currency, "status": x.status_label(), "downloaded": have.contains(x.id.as_str()) });
                if !x.business.is_empty() {
                    v["business"] = json!(x.business);
                }
                v
            })
            .collect();
    } else if local.is_empty() {
        out["hint"] = json!("Nothing downloaded yet: list_accounts with online=true shows the accounts the token reaches, then download_account.");
    }
    Ok(out)
}

fn account_summary(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account"])?;
    let (path, d) = s.open(a.str("account")?)?;
    let ws = &d.ws;
    Ok(json!({
        "id": ws.account.id,
        "name": ws.account.name,
        "currency": ws.account.currency,
        "timezone": ws.account.timezone_name,
        "downloaded_at": ws.pulled_at,
        "includes_archived": ws.pull_options.include_archived,
        "only_campaigns": ws.pull_options.campaigns,
        "pending_changes": ws.change_count(),
        "items": counts(ws),
        "library_downloaded_at": ws.library.fetched_at,
        "file": path.display().to_string(),
    }))
}

fn list_items(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "level", "parent_id", "search", "status", "pending_only", "ids", "fields", "limit", "offset"])?;
    let kind = level(a.need_str("level")?)?;
    let parent = a.str("parent_id")?.map(str::trim).filter(|p| !p.is_empty());
    let search = a.str("search")?.map(str::to_lowercase);
    let statuses: Vec<String> = a.strings("status")?.into_iter().map(|x| x.to_uppercase()).collect();
    let pending_only = a.bool("pending_only")?;
    let ids: HashSet<String> = a.strings("ids")?.into_iter().collect();
    let extra = a.strings("fields")?;
    let limit = usize::try_from(a.int("limit")?.unwrap_or(100).clamp(1, 500)).unwrap_or(100);
    let offset = usize::try_from(a.int("offset")?.unwrap_or(0).max(0)).unwrap_or(0);
    let (_, d) = s.open(a.str("account")?)?;
    let ws = &d.ws;
    if let Some(p) = parent
        && ws.get(p).is_none()
    {
        bail!("no item {p} in this account");
    }
    // Creatives sit under ads: "inside" a campaign or ad set means used by its ads.
    let creatives_inside: Option<HashSet<&str>> = match (kind, parent) {
        (Kind::Creative, Some(p)) => Some(
            ws.of_kind(Kind::Ad)
                .filter(|ad| ad.parent_id() == Some(p) || ws.campaign_of(ad) == Some(p))
                .filter_map(Entity::creative_id)
                .collect(),
        ),
        _ => None,
    };
    let matching: Vec<&Entity> = ws
        .of_kind(kind)
        .filter(|e| match (&creatives_inside, parent) {
            (Some(set), _) => set.contains(e.id.as_str()),
            (None, Some(p)) => e.parent_id() == Some(p) || ws.campaign_of(e) == Some(p),
            (None, None) => true,
        })
        .filter(|e| search.as_ref().is_none_or(|q| e.name().to_lowercase().contains(q)))
        .filter(|e| statuses.is_empty() || statuses.iter().any(|x| x == e.status() || x == e.delivery()))
        .filter(|e| !pending_only || e.is_modified())
        .filter(|e| ids.is_empty() || ids.contains(&e.id))
        .collect();
    let total = matching.len();
    let items: Vec<Value> = matching.iter().skip(offset).take(limit).map(|e| row(ws, e, &extra)).collect();
    let shown = items.len();
    let mut out = json!({ "level": level_key(kind), "total": total, "offset": offset, "items": items });
    if offset + shown < total {
        out["next_offset"] = json!(offset + shown);
    }
    Ok(out)
}

fn get_item(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ids"])?;
    let ids = a.need_strings("ids")?;
    if ids.len() > 20 {
        bail!("at most 20 ids at a time (list_items shows many items in short)");
    }
    let (_, d) = s.open(a.str("account")?)?;
    let items: Vec<Value> = ids
        .iter()
        .map(|id| match d.ws.get(id) {
            Some(e) => detail(&d.ws, e),
            None => json!({ "id": id, "error": "not in this account" }),
        })
        .collect();
    Ok(json!({ "items": items }))
}

/// The push plan: what `pending_changes` shows and `push_changes` sends. With ids, only
/// their operations and the ones they need first (a new creative before the ad that
/// switches to it, a new campaign before its ad sets).
fn plan(ws: &Workspace, ids: &[String]) -> (Workspace, Vec<String>, Vec<Op>) {
    let mut preview = ws.clone();
    let notes = sync::normalize_creative_forks(&mut preview);
    let mut ops = sync::plan(&preview);
    if !ids.is_empty() {
        ops = sync::only_with_needs(ops, &ids.iter().cloned().collect());
    }
    (preview, notes, ops)
}

/// Names one exact plan: any change to what would be sent gives another id.
fn plan_id(account: &str, ops: &[Op]) -> String {
    let mut text = account.to_string();
    for op in ops {
        text.push_str(&format!("\n{} {} {} {}", op.action.label(), level_key(op.kind), op.id, Value::Object(op.params.clone())));
    }
    library::sha256_hex(&text)[..16].to_string()
}

/// A new creative in a plan, in short: its texts, media and URL parameters, not its specs.
fn creative_summary(ws: &Workspace, id: &str) -> Value {
    let Some(cr) = ws.get(id) else { return Value::Null };
    let lines: Vec<Value> = media::slots(&cr.local).iter().map(|l| json!({ "placements": l.title, "media": media_json(l.media.as_ref()) })).collect();
    let mut o = json!({ "name": cr.name(), "texts": texts(&cr.local) });
    if !lines.is_empty() {
        o["media"] = json!(lines);
    }
    if let Some(u) = cr.get("url_tags") {
        o["url_tags"] = u.clone();
    }
    o
}

fn op_json(ws: &Workspace, op: &Op) -> Value {
    let mut o = json!({ "action": op.action.label(), "level": level_key(op.kind), "id": op.id, "name": op.name });
    if op.kind == Kind::Creative && op.action == Action::Create {
        o["content"] = creative_summary(ws, &op.id);
    } else if op.action != Action::Delete {
        let mut f = Obj::new();
        for d in &op.diffs {
            let new = field_value(ws, op.kind, d.key, d.new.as_ref());
            let v = if op.action == Action::Create { new } else { json!({ "from": field_value(ws, op.kind, d.key, d.old.as_ref()), "to": new }) };
            f.insert(d.key.into(), v);
        }
        o["fields"] = Value::Object(f);
    }
    let after: Vec<String> = op.temp_refs().iter().map(|r| ws.display_name(r)).collect();
    if !after.is_empty() {
        o["after_creating"] = json!(after);
    }
    o
}

fn pending_changes(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ids"])?;
    let ids = a.strings("ids")?;
    let (_, d) = s.open(a.str("account")?)?;
    let (preview, notes, ops) = plan(&d.ws, &ids);
    let errors: Vec<Value> = d
        .ws
        .entities
        .values()
        .filter(|e| e.error.is_some() && (ids.is_empty() || ids.contains(&e.id)))
        .map(|e| json!({ "id": e.id, "name": e.name(), "error": e.error }))
        .collect();
    let mut out = json!({
        "account": d.ws.account.id,
        "operations": ops.len(),
        "changes": ops.iter().map(|op| op_json(&preview, op)).collect::<Vec<_>>(),
    });
    if !ops.is_empty() {
        out["plan_id"] = json!(plan_id(&d.ws.account.id, &ops));
    }
    if !notes.is_empty() {
        out["notes"] = json!(notes);
    }
    if !errors.is_empty() {
        out["last_errors"] = json!(errors);
    }
    Ok(out)
}

fn type_name(ty: FieldType) -> String {
    match ty {
        FieldType::Text => "text".into(),
        FieldType::Enum(_) => "choice".into(),
        FieldType::Money => "money".into(),
        FieldType::Time => "date-time".into(),
        FieldType::Json => "json".into(),
        FieldType::Bool => "true/false".into(),
        FieldType::Ref(k) => format!("id of a {}", level_key(k)),
        FieldType::ReadOnly => "read-only".into(),
    }
}

fn field_guide(args: &Value) -> Result<Value> {
    let a = Args::new(args, &["level"])?;
    let kinds = match a.str("level")? {
        Some(l) => vec![level(l)?],
        None => vec![Kind::Campaign, Kind::AdSet, Kind::Ad],
    };
    let mut levels = Obj::new();
    for k in kinds {
        let fields: Vec<Value> = k
            .fields()
            .iter()
            .filter(|f| f.ty != FieldType::ReadOnly)
            .map(|f| {
                let editable = if f.update || f.create_only_content() {
                    "yes"
                } else if f.create {
                    "only on new items"
                } else {
                    "no"
                };
                let mut x = json!({ "field": f.key, "label": f.label, "type": type_name(f.ty), "editable": editable });
                if let FieldType::Enum(vals) = f.ty {
                    x["values"] = json!(vals);
                }
                x
            })
            .collect();
        levels.insert(level_key(k).into(), json!(fields));
    }
    Ok(json!({
        "levels": levels,
        "ad_content": {
            "fields": ["primary_text", "headline", "description", "link", "call_to_action", "url_tags", "page_id", "instagram_user_id"],
            "call_to_action_values": edit::CALL_TO_ACTIONS,
            "how": "Set them with set_fields on the ad's id. A list of several values only on ads with several options \
                    (flexible or dynamic creative). The ad gets its own copy of its creative, so ads that shared it do not \
                    change. The image or video of each placement: set_ad_media."
        },
        "writing_values": {
            "money": "Normal units of the account currency, as text or a number: \"50.00\" or 50 is fifty. A campaign \
                      budget (on the campaign) and ad set budgets do not go together.",
            "dates": "ISO 8601 with the offset, e.g. 2026-12-01T09:00:00-0300.",
            "status": model::STATUSES,
            "json": "targeting, promoted_object, frequency_control_specs and the creative specs take objects in Meta's \
                     format, as get_item shows them.",
            "clear": "null clears a field."
        }
    }))
}

fn library_tool(s: &mut Server, args: &Value, progress: &mut dyn FnMut(String)) -> Result<Value> {
    let a = Args::new(args, &["account", "refresh"])?;
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    if a.bool("refresh")? {
        let g = s.graph()?;
        let old = std::mem::take(&mut ws.library);
        ws.library = library::fetch_library(&g, &ws.account.id, progress);
        ws.library.carry_over(old);
        s.save(&path, &mut ws, &mut d)?;
    }
    let lib = &ws.library;
    if lib.fetched_at.is_none() {
        return Ok(json!({ "downloaded": false, "hint": "Not downloaded yet: call library with refresh=true." }));
    }
    let pixel_use = library::pixel_usage(&ws);
    let aud_use = library::audience_usage(&ws);
    let aud = |x: &Obj| {
        let id = text(x, "id");
        let u = aud_use.get(&id);
        json!({
            "id": id,
            "name": text(x, "name"),
            "type": library::audience_type(x),
            "size": library::audience_size(x),
            "status": library::audience_status(x).0,
            "included_in_ad_sets": u.map_or(0, |u| u.included.len()),
            "excluded_from_ad_sets": u.map_or(0, |u| u.excluded.len()),
        })
    };
    Ok(json!({
        "downloaded_at": lib.fetched_at,
        "could_not_read": lib.errors,
        "pixels": lib.pixels.iter().map(|p| {
            let id = text(p, "id");
            json!({
                "id": id,
                "name": text(p, "name"),
                "last_event": library::ago_text(&text(p, "last_fired_time")),
                "ad_sets_optimizing_for_it": pixel_use.get(&id).map_or(0, Vec::len),
            })
        }).collect::<Vec<_>>(),
        "custom_conversions": lib.conversions.iter().map(|c| json!({
            "id": text(c, "id"),
            "name": text(c, "name"),
            "event": library::pretty_event(&text(c, "custom_event_type")),
            "rule": library::describe_conversion_rule(&text(c, "rule")),
            "last_event": library::ago_text(&text(c, "last_fired_time")),
        })).collect::<Vec<_>>(),
        "audiences": lib.audiences.iter().map(aud).collect::<Vec<_>>(),
        "saved_audiences": lib.saved_audiences.iter().map(aud).collect::<Vec<_>>(),
    }))
}

fn usage_list(ws: &Workspace, ids: &[String]) -> Vec<Value> {
    ids.iter().map(|x| json!({ "id": x, "name": ws.display_name(x) })).collect()
}

fn audience(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "audience_id"])?;
    let id = a.need_str("audience_id")?.trim();
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    let found = ws.library.audience(id).cloned().with_context(|| format!("audience {id} is not in the downloaded library (library with refresh=true)"))?;
    if ws.library.needs_details(&found) {
        let g = s.graph()?;
        let det = library::fetch_audience_details(&g, id).map_err(|e| s.graph_error(e))?;
        ws.library.details.insert(id.to_string(), det);
        s.save(&path, &mut ws, &mut d)?;
    }
    let full = ws.library.audience_full(id).unwrap_or(found);
    let (status, status_detail) = library::audience_status(&full);
    let u: AudienceUsage = library::audience_usage(&ws).remove(id).unwrap_or_default();
    Ok(json!({
        "id": id,
        "name": text(&full, "name"),
        "type": library::audience_type(&full),
        "size": library::audience_size(&full),
        "status": status,
        "status_detail": status_detail,
        "rule": library::describe_audience_rule(&full, &ws.library, &ws.pages),
        "lookalike": library::describe_lookalike(&full, &ws.library),
        "included_in": usage_list(&ws, &u.included),
        "excluded_from": usage_list(&ws, &u.excluded),
    }))
}

fn pixel_events(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "pixel_id", "days", "refresh"])?;
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    let pixel = match a.str("pixel_id")? {
        Some(p) => p.trim().to_string(),
        None => ws.library.pixels.first().map(|x| text(x, "id")).context("no pixel known: pass pixel_id, or call library with refresh=true")?,
    };
    let days = a.int("days")?.unwrap_or(7).clamp(1, 90);
    // Meta's counts lag hours behind: the same days read a moment ago are still them.
    let kept = ws.library.stats.get(&pixel).filter(|st| {
        !a.bool("refresh").unwrap_or(false)
            && i64::try_from(st.days.len()).is_ok_and(|n| n == days)
            && library::minutes_since(&st.fetched_at).is_some_and(|m| m < PIXEL_STATS_KEPT_MIN)
    });
    let from_copy = kept.is_some();
    let st = match kept {
        Some(st) => st.clone(),
        None => {
            let g = s.graph()?;
            library::fetch_pixel_stats(&g, &pixel, days).map_err(|e| s.graph_error(e))?
        }
    };
    let mut events: Vec<&String> = st.daily.keys().collect();
    events.sort_by_key(|e| std::cmp::Reverse(st.total(e)));
    let out = json!({
        "pixel": { "id": pixel, "name": ws.library.pixel_name(&pixel) },
        "read_at": st.fetched_at,
        "days": st.days,
        "events": events.iter().map(|e| json!({
            "event": e,
            "last_24h": st.last_24h.get(*e).copied().unwrap_or(0),
            "per_day": st.daily.get(*e),
            "total": st.total(e),
        })).collect::<Vec<_>>(),
    });
    if !from_copy {
        ws.library.stats.insert(pixel, st);
        s.save(&path, &mut ws, &mut d)?;
    }
    Ok(out)
}

/// Pixel counts read less than this many minutes ago are answered from the account's copy.
const PIXEL_STATS_KEPT_MIN: i64 = 30;

fn found_json(f: &Found) -> Value {
    let kind = if f.what == SearchWhat::Places { "place" } else { "detailed" };
    let mut o = json!({ "kind": kind, "id": f.id, "name": f.name, "type": f.category });
    if !f.detail.is_empty() {
        o["detail"] = json!(f.detail);
    }
    if let Some((lo, hi)) = f.size {
        o["audience_size"] = json!([lo, hi]);
    }
    if !f.can_add() {
        o["can_add"] = json!(false);
    }
    // What adding a place needs from Meta's answer.
    for k in ["country_code", "region", "region_id"] {
        if let Some(v) = f.raw.get(k) {
            o[k] = v.clone();
        }
    }
    o
}

/// A result of `search_targeting` given back to `edit_targeting`.
fn found_from(v: &Value) -> Result<Found> {
    let o = v.as_object().context("add and exclude take result objects from search_targeting")?;
    let s = |k: &str| match o.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    let what = match s("kind").as_str() {
        "place" => SearchWhat::Places,
        "detailed" => SearchWhat::Detailed,
        other => bail!("each result needs kind \"place\" or \"detailed\", as search_targeting gives it (got {other:?})"),
    };
    let (id, category) = (s("id"), s("type"));
    if id.is_empty() || category.is_empty() {
        bail!("each result needs its id and type, as search_targeting gives them");
    }
    Ok(Found { what, id, name: s("name"), category, detail: s("detail"), size: None, raw: v.clone() })
}

fn search_targeting(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "kind", "query"])?;
    let what = match a.need_str("kind")?.to_lowercase().as_str() {
        "places" | "place" | "locations" | "location" => SearchWhat::Places,
        "interests" | "interest" | "detailed" | "behaviors" | "demographics" => SearchWhat::Detailed,
        other => bail!("kind must be places or interests, not {other:?}"),
    };
    let q = a.need_str("query")?.trim().to_string();
    let (_, d) = s.open(a.str("account")?)?;
    // Asked before this session: the same answer, without a call.
    let key = targeting::search_key(what, &d.ws.account.id, &q);
    let found = match s.targeting.get(&key) {
        Some(found) => found.clone(),
        None => {
            let g = s.graph()?;
            let found = targeting::search(&g, &d.ws.account.id, what, &q).map_err(|e| s.graph_error(e))?;
            s.targeting.put(key, found.clone());
            found
        }
    };
    Ok(json!({ "results": found.iter().map(found_json).collect::<Vec<_>>() }))
}

// ---------------------------------------------------------------------------
// Changing
// ---------------------------------------------------------------------------

/// A value as the editor's fields take it: text as typed there, or JSON for JSON fields.
fn parse_value(ws: &Workspace, spec: &FieldSpec, v: &Value) -> Result<Option<Value>> {
    match v {
        Value::Null => Ok(None),
        Value::String(x) => edit::parse_input(ws, spec, x),
        Value::Number(n) => edit::parse_input(ws, spec, &n.to_string()),
        Value::Bool(b) => edit::parse_input(ws, spec, if *b { "true" } else { "false" }),
        Value::Array(_) | Value::Object(_) => match spec.ty {
            FieldType::Json => Ok(Some(v.clone())),
            FieldType::Ref(Kind::Creative) if v.get("id").is_some() => Ok(Some(v.clone())),
            _ => bail!("{} takes a single value, not a list or an object", spec.key),
        },
    }
}

fn plain(v: &Value) -> Result<Option<String>> {
    match v {
        Value::Null => Ok(None),
        Value::String(x) => Ok(Some(x.trim().to_string()).filter(|x| !x.is_empty())),
        Value::Number(n) => Ok(Some(n.to_string())),
        _ => bail!("expected text"),
    }
}

fn text_values(v: &Value) -> Result<Vec<String>> {
    match v {
        Value::Null => Ok(Vec::new()),
        Value::String(x) => Ok(vec![x.clone()]),
        Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string).context("expected a list of texts")).collect(),
        _ => bail!("expected a text, or a list of texts"),
    }
}

/// Set one field of one item, the way the editor would. `all` is every field of the call
/// (an ad's page and Instagram account go together).
fn set_one(ws: &mut Workspace, id: &str, kind: Kind, key: &str, value: &Value, all: &Obj) -> Result<()> {
    let key = if key == "creative_id" { "creative" } else { key };
    if let Some(slot) = TextSlot::ALL.into_iter().find(|x| x.key() == key) {
        let values = text_values(value)?;
        return match kind {
            Kind::Ad => edit::set_ad_texts(ws, id, slot, &values),
            Kind::Creative => edit::set_creative_texts(ws, id, slot, &values),
            _ => bail!("{key} is part of an ad's content: set it on an ad"),
        };
    }
    if kind == Kind::Ad {
        match key {
            "page_id" => {
                let page = plain(value)?.context("page_id cannot be empty")?;
                let ig = match all.get("instagram_user_id") {
                    Some(v) => plain(v)?,
                    None => None,
                };
                return edit::set_ad_page(ws, id, &page, ig.as_deref());
            }
            // With page_id, it was set together with the page.
            "instagram_user_id" if all.contains_key("page_id") => return Ok(()),
            "instagram_user_id" => return edit::set_ad_instagram(ws, id, plain(value)?.as_deref()),
            k if model::CREATIVE_CONTENT_KEYS.contains(&k) => {
                let spec = Kind::Creative.field(k).with_context(|| format!("no creative field {k}"))?;
                let v = parse_value(ws, spec, value)?;
                return edit::set_ad_creative_value(ws, id, k, v);
            }
            _ => {}
        }
    }
    if key == "status" && plain(value)?.is_some_and(|x| x.eq_ignore_ascii_case("DELETED")) {
        edit::delete(ws, &[id.to_string()]);
        return Ok(());
    }
    let spec = kind.field(key).with_context(|| format!("a {} has no field {key} (field_guide lists them)", level_key(kind)))?;
    let v = parse_value(ws, spec, value)?;
    edit::set_value(ws, id, key, v)
}

fn set_fields(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ids", "fields"])?;
    let ids = a.need_strings("ids")?;
    let fields = a.get("fields").and_then(Value::as_object).context("fields must be an object: {\"field\": value}")?;
    if fields.is_empty() {
        bail!("fields is empty");
    }
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    let mut results = Vec::new();
    let mut failures = 0;
    for id in &ids {
        let Some(kind) = ws.get(id).map(|e| e.kind) else {
            failures += 1;
            results.push(json!({ "id": id, "error": "not in this account" }));
            continue;
        };
        let mut errors = Obj::new();
        for (k, v) in fields {
            if let Err(e) = set_one(&mut ws, id, kind, k, v, fields) {
                errors.insert(k.clone(), json!(format!("{e:#}")));
            }
        }
        failures += errors.len();
        let mut r = json!({ "id": id, "name": ws.display_name(id) });
        if !errors.is_empty() {
            r["errors"] = Value::Object(errors);
        }
        results.push(r);
    }
    let merged = s.save(&path, &mut ws, &mut d)?;
    let mut out = json!({ "results": results, "pending_changes": ws.change_count() });
    if failures > 0 {
        out["note"] = json!("Fields with errors were not set; the others were.");
    }
    note_merge(&mut out, &merged);
    Ok(out)
}

/// Tell the agent when someone else's changes came in while it saved.
fn note_merge(out: &mut Value, rep: &model::MergeReport) {
    if rep.theirs > 0 || !rep.notes().is_empty() {
        let mut notes = vec![format!("{} item(s) changed by another program meanwhile (the editor window?) were kept", rep.theirs)];
        notes.extend(rep.notes());
        out["merged"] = json!(notes);
    }
}

fn check_ids(ws: &Workspace, ids: &[String], kinds: &[Kind]) -> Result<()> {
    for id in ids {
        match ws.get(id) {
            None => bail!("{id} is not in this account"),
            Some(e) if !kinds.contains(&e.kind) => {
                let ok: Vec<&str> = kinds.iter().map(|k| level_key(*k)).collect();
                bail!("{id} is a {}; this takes: {}", level_key(e.kind), ok.join(", "))
            }
            _ => {}
        }
    }
    Ok(())
}

fn set_status(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ids", "status"])?;
    let ids = a.need_strings("ids")?;
    let status = a.need_str("status")?.trim().to_uppercase();
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    check_ids(&ws, &ids, &[Kind::Campaign, Kind::AdSet, Kind::Ad])?;
    let n = match status.as_str() {
        "DELETED" => edit::delete(&mut ws, &ids),
        "ACTIVE" | "PAUSED" | "ARCHIVED" => edit::set_status(&mut ws, &ids, &status),
        other => bail!("status must be ACTIVE, PAUSED, ARCHIVED or DELETED, not {other}"),
    };
    let merged = s.save(&path, &mut ws, &mut d)?;
    let mut out = json!({ "changed": n, "pending_changes": ws.change_count() });
    note_merge(&mut out, &merged);
    Ok(out)
}

fn change_budget(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ids", "change"])?;
    let ids = a.need_strings("ids")?;
    let change = a.need_str("change")?.trim().to_string();
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    check_ids(&ws, &ids, &[Kind::Campaign, Kind::AdSet])?;
    let was: HashMap<String, Option<String>> = ids.iter().map(|id| (id.clone(), ws.get(id).and_then(|e| budget(&ws, e)))).collect();
    let n = if let Some(amount) = change.strip_prefix('=') {
        edit::set_budgets(&mut ws, &ids, amount)?
    } else if let Some(pct) = change.strip_suffix('%') {
        let pct: f64 = pct.trim().replace(',', ".").parse().context("change: \"+20%\", \"-15%\" or \"=50.00\"")?;
        if pct <= -100.0 {
            bail!("a budget cannot go down by 100% or more; pause instead");
        }
        edit::scale_budgets(&mut ws, &ids, 1.0 + pct / 100.0)
    } else {
        bail!("change: \"+20%\", \"-15%\" or \"=50.00\"");
    };
    let merged = s.save(&path, &mut ws, &mut d)?;
    let items: Vec<Value> = ids
        .iter()
        .filter_map(|id| {
            let e = ws.get(id)?;
            Some(json!({ "id": id, "name": e.name(), "budget": budget(&ws, e), "was": was.get(id).cloned().flatten() }))
        })
        .collect();
    let mut out = json!({ "changed": n, "items": items, "pending_changes": ws.change_count() });
    if n < ids.len() {
        out["note"] = json!("Items without a budget of their own (an ad set in a campaign with a campaign budget) were left alone.");
    }
    note_merge(&mut out, &merged);
    Ok(out)
}

fn rename(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ids", "find", "replace", "prefix", "suffix", "case"])?;
    let ids = a.need_strings("ids")?;
    let find = a.str("find")?.unwrap_or_default();
    let replace = a.str("replace")?.unwrap_or_default();
    let prefix = a.str("prefix")?.unwrap_or_default();
    let suffix = a.str("suffix")?.unwrap_or_default();
    let case = match a.str("case")? {
        None => None,
        Some("words") => Some(Case::Words),
        Some("first") => Some(Case::First),
        Some("upper") => Some(Case::Upper),
        Some("lower") => Some(Case::Lower),
        Some(other) => bail!("case must be words, first, upper or lower, not {other:?}"),
    };
    if find.is_empty() && prefix.is_empty() && suffix.is_empty() && case.is_none() {
        bail!("say what to change: find (and replace), prefix, suffix or case");
    }
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    check_ids(&ws, &ids, &[Kind::Campaign, Kind::AdSet, Kind::Ad])?;
    let before: Vec<String> = ids.iter().map(|id| ws.display_name(id)).collect();
    edit::rename(&mut ws, &ids, find, replace, prefix, suffix);
    if let Some(c) = case {
        edit::recase(&mut ws, &ids, c);
    }
    let merged = s.save(&path, &mut ws, &mut d)?;
    let names: Vec<Value> = ids.iter().map(|id| json!({ "id": id, "name": ws.display_name(id) })).collect();
    let changed = ids.iter().zip(&before).filter(|(id, b)| ws.display_name(id) != **b).count();
    let mut out = json!({ "renamed": changed, "names": names });
    note_merge(&mut out, &merged);
    Ok(out)
}

fn set_ad_media(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ad_id", "media", "line"])?;
    let ad = a.need_str("ad_id")?.trim().to_string();
    let m = a.need_str("media")?.trim();
    let line = a.int("line")?;
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    check_ids(&ws, std::slice::from_ref(&ad), &[Kind::Ad])?;
    let cid = ws.get(&ad).and_then(Entity::creative_id).context("this ad has no creative")?.to_string();
    let lines = media::slots(&ws.get(&cid).context("this ad's creative was not downloaded")?.local);
    let rule = match line {
        None => None,
        Some(n) => {
            let i = usize::try_from(n - 1).ok().filter(|i| *i < lines.len());
            lines.get(i.with_context(|| format!("this ad has {} placement line(s) (get_item shows them)", lines.len()))?).and_then(|l| l.rule)
        }
    };
    // "image <hash>", "video <id>", or the bare value: video ids are digits, hashes are hex.
    let (word, value) = m.split_once([' ', ':']).map_or(("", m), |(w, v)| (w, v.trim()));
    let media = match word.to_lowercase().as_str() {
        "image" => MediaRef::Image { hash: value.into() },
        "video" => MediaRef::Video { id: value.into(), thumbnail: String::new() },
        _ if m.chars().all(|c| c.is_ascii_digit()) => MediaRef::Video { id: m.into(), thumbnail: String::new() },
        _ => MediaRef::Image { hash: m.into() },
    };
    edit::set_ad_media(&mut ws, &ad, rule, &media)?;
    let merged = s.save(&path, &mut ws, &mut d)?;
    let content = ws.get(&ad).and_then(|e| ad_content(&ws, e));
    let mut out = json!({ "ad": ad, "media": content.and_then(|c| c.get("media").cloned()), "pending_changes": ws.change_count() });
    note_merge(&mut out, &merged);
    Ok(out)
}

fn edit_targeting(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(
        args,
        &["account", "adset_ids", "add", "exclude", "remove", "age_min", "age_max", "gender", "advantage_audience", "include_audiences", "exclude_audiences"],
    )?;
    let adsets = a.need_strings("adset_ids")?;
    let add: Vec<Found> = a.objects("add")?.into_iter().map(found_from).collect::<Result<_>>()?;
    let exclude: Vec<Found> = a.objects("exclude")?.into_iter().map(found_from).collect::<Result<_>>()?;
    let remove = a.strings("remove")?;
    let age = |k: &str| -> Result<Option<u8>> {
        a.int(k)?.map(|n| u8::try_from(n).ok().filter(|n| (13..=65).contains(n)).with_context(|| format!("{k} must be 13 to 65"))).transpose()
    };
    let (age_min, age_max) = (age("age_min")?, age("age_max")?);
    let gender = match a.str("gender")?.map(str::to_lowercase).as_deref() {
        None => None,
        Some("all") => Some(Gender::All),
        Some("men" | "male") => Some(Gender::Men),
        Some("women" | "female") => Some(Gender::Women),
        Some(other) => bail!("gender must be all, men or women, not {other:?}"),
    };
    let advantage = a.opt_bool("advantage_audience")?;
    let include_aud = a.strings("include_audiences")?;
    let exclude_aud = a.strings("exclude_audiences")?;
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    check_ids(&ws, &adsets, &[Kind::AdSet])?;
    let mut skipped: Vec<String> = add.iter().chain(&exclude).filter(|f| !f.can_add()).map(|f| format!("{} ({})", f.name, f.category)).collect();
    skipped.dedup();
    for id in &adsets {
        let before = ws.get(id).and_then(|e| e.get("targeting")).cloned().unwrap_or_else(|| json!({}));
        let mut t = before.clone();
        for (list, out) in [(&add, false), (&exclude, true)] {
            for f in list.iter().filter(|f| f.can_add()) {
                t = match f.what {
                    SearchWhat::Places => targeting::add_place(&t, f, out),
                    SearchWhat::Detailed => targeting::add_detail(&t, f, out),
                };
            }
        }
        for r in &remove {
            t = targeting::remove_id(&t, r);
        }
        if age_min.is_some() || age_max.is_some() {
            let (lo, hi) = targeting::ages(&t);
            let (lo, hi) = (age_min.unwrap_or(lo), age_max.unwrap_or(hi));
            if lo > hi {
                bail!("age_min ({lo}) is above age_max ({hi})");
            }
            t = targeting::set_ages(&t, lo, hi);
        }
        if let Some(g) = gender {
            t = targeting::set_gender(&t, g);
        }
        if let Some(on) = advantage {
            t = targeting::set_advantage_audience(&t, on);
        }
        if t != before {
            edit::set_value(&mut ws, id, "targeting", Some(t))?;
        }
    }
    // Custom audiences, with the names the library has.
    for (list, mode) in [(&include_aud, AudienceUse::Include), (&exclude_aud, AudienceUse::Exclude)] {
        for aud in list {
            let name = ws.library.audience(aud).map(|x| text(x, "name")).unwrap_or_default();
            library::set_audience_use(&mut ws, aud, &name, &adsets, mode)?;
        }
    }
    let merged = s.save(&path, &mut ws, &mut d)?;
    let now: Vec<Value> = adsets
        .iter()
        .map(|id| json!({ "id": id, "name": ws.display_name(id), "targeting": ws.get(id).and_then(|e| e.get("targeting")) }))
        .collect();
    let mut out = json!({ "adsets": now, "pending_changes": ws.change_count() });
    if !skipped.is_empty() {
        out["not_added"] = json!(skipped);
        out["note"] = json!("The editor does not know where these go in the targeting: set the targeting JSON with set_fields.");
    }
    note_merge(&mut out, &merged);
    Ok(out)
}

fn duplicate(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "id", "deep", "into", "count"])?;
    let id = a.need_str("id")?.trim().to_string();
    let deep = a.bool("deep")?;
    let into = a.str("into")?.map(str::trim).filter(|x| !x.is_empty());
    let count = a.int("count")?.unwrap_or(1).clamp(1, 50);
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    check_ids(&ws, std::slice::from_ref(&id), &[Kind::Campaign, Kind::AdSet, Kind::Ad])?;
    if let Some(p) = into {
        let kind = ws.get(&id).map(|e| e.kind).unwrap_or(Kind::Campaign);
        let Some(pk) = kind.parent_kind() else { bail!("a campaign has no parent to copy it into") };
        check_ids(&ws, &[p.to_string()], &[pk])?;
    }
    let mut made = Vec::new();
    for _ in 0..count {
        made.push(edit::duplicate(&mut ws, &id, deep, into)?);
    }
    let merged = s.save(&path, &mut ws, &mut d)?;
    let created: Vec<Value> = made
        .iter()
        .map(|m| {
            let mut x = json!({ "id": m, "name": ws.display_name(m) });
            if deep {
                x["items_inside"] = json!(ws.descendants(m).len());
            }
            x
        })
        .collect();
    let mut out = json!({ "created": created, "pending_changes": ws.change_count(), "note": "Copies start paused; they are created on Meta at the next push." });
    note_merge(&mut out, &merged);
    Ok(out)
}

fn create_item(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "level", "parent_id", "name", "fields", "copy_content_from"])?;
    let kind = level(a.need_str("level")?)?;
    let fields = match a.get("fields") {
        None => None,
        Some(v) => Some(v.as_object().context("fields must be an object: {\"field\": value}")?),
    };
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    let id = match kind {
        Kind::Campaign => edit::new_campaign(&mut ws),
        Kind::AdSet => edit::new_adset(&mut ws, a.need_str("parent_id").context("parent_id: the campaign of the new ad set")?.trim())?,
        Kind::Ad => edit::new_ad(&mut ws, a.need_str("parent_id").context("parent_id: the ad set of the new ad")?.trim())?,
        Kind::Creative => bail!("creatives are part of ads: create an ad, then set its texts with set_fields and its image or video with set_ad_media"),
    };
    if let Some(from) = a.str("copy_content_from")? {
        if kind != Kind::Ad {
            bail!("copy_content_from is for new ads");
        }
        edit::copy_content(&mut ws, &id, from.trim())?;
    }
    if let Some(n) = a.str("name")? {
        edit::set_value(&mut ws, &id, "name", Some(json!(n.trim())))?;
    }
    let mut errors = Obj::new();
    if let Some(all) = fields {
        for (k, v) in all {
            if let Err(e) = set_one(&mut ws, &id, kind, k, v, all) {
                errors.insert(k.clone(), json!(format!("{e:#}")));
            }
        }
    }
    let merged = s.save(&path, &mut ws, &mut d)?;
    let item = ws.get(&id).map(|e| detail(&ws, e)).unwrap_or(Value::Null);
    let mut out = json!({
        "id": id,
        "item": item,
        "note": "Created in the local copy, paused; it is created on Meta at the next push. check_changes tells what Meta still needs.",
    });
    if !errors.is_empty() {
        out["errors"] = Value::Object(errors);
    }
    note_merge(&mut out, &merged);
    Ok(out)
}

fn revert(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ids", "fields", "all"])?;
    let ids = a.strings("ids")?;
    let fields = a.strings("fields")?;
    let all = a.bool("all")?;
    if all == !ids.is_empty() {
        bail!("pass ids, or all=true for the whole account (not both)");
    }
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    let before = ws.change_count();
    if all {
        edit::revert_all(&mut ws);
    } else {
        for id in &ids {
            let kind = ws.get(id).map(|e| e.kind).with_context(|| format!("{id} is not in this account"))?;
            if fields.is_empty() {
                edit::revert_entity(&mut ws, id);
                continue;
            }
            for f in &fields {
                let content = TextSlot::ALL.iter().any(|x| x.key() == f.as_str())
                    || matches!(f.as_str(), "content" | "creative" | "url_tags" | "page_id" | "instagram_user_id");
                if kind == Kind::Ad && content {
                    // An ad's content goes back as a whole, to the creative it has on Meta.
                    edit::revert_field(&mut ws, id, "creative");
                } else {
                    edit::revert_field(&mut ws, id, f);
                }
            }
        }
    }
    let merged = s.save(&path, &mut ws, &mut d)?;
    let mut out = json!({ "pending_changes_before": before, "pending_changes": ws.change_count() });
    note_merge(&mut out, &merged);
    Ok(out)
}

fn import_table(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "text", "level"])?;
    let table = a.need_str("text")?;
    let kind = match a.str("level")? {
        Some(l) => level(l)?,
        None => csv_io::detect_kind_text(table)?,
    };
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    let rep = csv_io::import_text(&mut ws, kind, table)?;
    let merged = s.save(&path, &mut ws, &mut d)?;
    let mut out = json!({
        "level": level_key(kind),
        "rows": rep.rows,
        "items_changed": rep.entities_changed,
        "fields_changed": rep.fields_changed,
        "created": rep.created,
        "errors": rep.errors,
        "pending_changes": ws.change_count(),
    });
    note_merge(&mut out, &merged);
    Ok(out)
}

fn export_table(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "level", "ids", "file", "delimiter"])?;
    let kind = level(a.need_str("level")?)?;
    let ids = a.strings("ids")?;
    let delimiter = match a.str("delimiter")? {
        None => None,
        Some("comma" | ",") => Some(b','),
        Some("semicolon" | ";") => Some(b';'),
        Some("tab") => Some(b'\t'),
        Some(other) => bail!("delimiter must be comma, semicolon or tab, not {other:?}"),
    };
    let (_, d) = s.open(a.str("account")?)?;
    let only = (!ids.is_empty()).then_some(ids.as_slice());
    if let Some(f) = a.str("file")? {
        let p = PathBuf::from(f.trim());
        let n = csv_io::export(&d.ws, kind, &p, delimiter, only)?;
        return Ok(json!({ "rows": n, "file": p.display().to_string() }));
    }
    let (table, n) = csv_io::export_text(&d.ws, kind, delimiter.unwrap_or(b','), only)?;
    if table.len() > 400_000 {
        bail!("the table is {n} rows ({} KB), too big to return here: pass file to save it, or ids for fewer rows", table.len() / 1024);
    }
    Ok(json!({ "rows": n, "text": table }))
}

// ---------------------------------------------------------------------------
// Talking to Meta
// ---------------------------------------------------------------------------

fn download_account(s: &mut Server, args: &Value, progress: &mut dyn FnMut(String)) -> Result<Value> {
    let a = Args::new(args, &["account", "include_archived", "campaign_ids"])?;
    let account = a.str("account")?;
    let path = s.path_for(account)?;
    let mut d = if path.exists() {
        s.read(&path)?
    } else {
        let acc = account.or(s.opts.account.as_deref()).context("which account? list_accounts with online=true shows them")?;
        OnDisk::new_file(Workspace::new(acc))
    };
    let mut ws = d.ws.clone();
    let campaigns = a.strings("campaign_ids")?;
    let opts = PullOptions {
        include_archived: a.opt_bool("include_archived")?.unwrap_or(ws.pull_options.include_archived),
        campaigns: if campaigns.is_empty() { ws.pull_options.campaigns.clone() } else { campaigns },
    };
    let g = s.graph()?;
    let rep = match sync::pull(&g, &mut ws, &opts, progress) {
        Ok(r) => r,
        Err(e) => {
            s.note_error(&e);
            return Err(e);
        }
    };
    let merged = s.save(&path, &mut ws, &mut d)?;
    let mut out = json!({
        "account": { "id": ws.account.id, "name": ws.account.name, "currency": ws.account.currency },
        "summary": rep.summary(),
        "api_calls": rep.calls,
        "downloaded_at": ws.pulled_at,
        "new": rep.added,
        "updated": rep.updated,
        "removed": rep.removed,
        "conflicts": rep.conflicts,
        "orphans": rep.orphans,
        "items": counts(&ws),
        "pending_changes": ws.change_count(),
    });
    if !rep.creatives_missing.is_empty() {
        out["creatives_missing"] = json!(rep.creatives_missing);
    }
    note_merge(&mut out, &merged);
    Ok(out)
}

fn results_json(rep: &RunReport) -> Vec<Value> {
    rep.results
        .iter()
        .map(|(op, o)| {
            let mut v = json!({ "action": op.action.label(), "level": level_key(op.kind), "id": op.id, "name": op.name });
            match o {
                Outcome::Done(new_id) => {
                    v["result"] = json!("ok");
                    if let Some(n) = new_id {
                        v["new_id"] = json!(n);
                    }
                }
                Outcome::Failed(m) => {
                    v["result"] = json!("failed");
                    v["error"] = json!(m);
                }
                Outcome::Skipped(m) => {
                    v["result"] = json!("skipped");
                    v["why"] = json!(m);
                }
                Outcome::Conflict(m) => {
                    v["result"] = json!("conflict");
                    v["error"] = json!(m);
                }
            }
            v
        })
        .collect()
}

fn check_changes(s: &mut Server, args: &Value, progress: &mut dyn FnMut(String)) -> Result<Value> {
    let a = Args::new(args, &["account"])?;
    let (_, d) = s.open(a.str("account")?)?;
    if plan(&d.ws, &[]).2.is_empty() {
        return Ok(json!({ "summary": "nothing to check: no pending changes" }));
    }
    let g = s.graph()?;
    let rep = sync::check(&g, &d.ws, AppSettings::load().push_delay_ms, None, progress);
    let mut out = json!({ "summary": rep.summary(), "results": results_json(&rep) });
    if !rep.notes.is_empty() {
        out["notes"] = json!(rep.notes);
    }
    if let Some(why) = &rep.stopped {
        out["stopped"] = json!(why);
    }
    Ok(out)
}

fn push_changes(s: &mut Server, args: &Value, progress: &mut dyn FnMut(String)) -> Result<Value> {
    if !s.opts.allow_push {
        bail!("pushing is off: the user pushes in the editor window (or starts the server with `mae mcp --allow-push`)");
    }
    let a = Args::new(args, &["account", "plan_id", "ids", "force"])?;
    let given = a.need_str("plan_id")?.trim().to_string();
    let ids = a.strings("ids")?;
    let force = a.bool("force")?;
    let (path, mut d) = s.open(a.str("account")?)?;
    let mut ws = d.ws.clone();
    let (_, _, ops) = plan(&ws, &ids);
    if ops.is_empty() {
        return Ok(json!({ "summary": "nothing to push" }));
    }
    let now = plan_id(&ws.account.id, &ops);
    if now != given {
        bail!(
            "the pending changes are not the ones reviewed (plan {given}; now {now}): call pending_changes again and have \
             the user approve the new list"
        );
    }
    let only = (!ids.is_empty()).then(|| ops.iter().map(|o| o.id.clone()).collect::<HashSet<String>>());
    let opts = sync::PushOptions { force, delay_ms: AppSettings::load().push_delay_ms, only };
    let g = s.graph()?;
    let mut warnings = Vec::new();
    let mut merged = model::MergeReport::default();
    let pushed = {
        let mut save = |w: &mut Workspace| match model::save_merging(&path, w, &mut d) {
            Ok(r) => merged.absorb(r),
            Err(e) => warnings.push(format!("could not save the account: {e:#}")),
        };
        sync::push(&g, &mut ws, &opts, &mut save, progress)
    };
    let rep = match pushed {
        Ok(r) => r,
        Err(e) => {
            s.note_error(&e);
            return Err(e);
        }
    };
    merged.absorb(s.save(&path, &mut ws, &mut d)?);
    let mut out = json!({ "summary": rep.summary(), "results": results_json(&rep), "pending_changes": ws.change_count() });
    if !rep.notes.is_empty() {
        out["notes"] = json!(rep.notes);
    }
    if let Some(why) = &rep.stopped {
        out["stopped"] = json!(why);
    }
    if !warnings.is_empty() {
        out["warnings"] = json!(warnings);
    }
    note_merge(&mut out, &merged);
    Ok(out)
}

fn preview_link(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account", "ad_id", "format"])?;
    let id = a.need_str("ad_id")?.trim().to_string();
    let format = a.str("format")?.map_or_else(|| "MOBILE_FEED_STANDARD".to_string(), |f| f.trim().to_uppercase());
    let (_, d) = s.open(a.str("account")?)?;
    let (path, params) = sync::preview_request(&d.ws, &id, &format)?;
    let g = s.graph()?;
    let v = g.get(&path, &params).map_err(|e| s.graph_error(e))?;
    let url = sync::preview_iframe_url(&v).context("Meta returned no preview for this format")?;
    Ok(json!({ "url": url, "format": format }))
}

fn api_usage(s: &mut Server, args: &Value) -> Result<Value> {
    let a = Args::new(args, &["account"])?;
    let (_, d) = s.open(a.str("account")?)?;
    let acc = d.ws.account.id.clone();
    let g = s.graph()?;
    // Read with an answer of the last minute: that reading, without asking again. Else a
    // light call; a refusal is an answer too, its headers carry the reading.
    let recent = g.usage_of(&acc).is_some_and(|u| chrono::Local::now() - u.at < chrono::Duration::seconds(60));
    let refused = if recent {
        None
    } else {
        g.get(&format!("{acc}/campaigns"), &[("fields", "id".into()), ("limit", "1".into())]).err().map(|e| e.to_string())
    };
    let mut out = match g.usage_of(&acc).or_else(|| g.last_usage()) {
        None => json!({ "account": acc, "reading": null, "note": "Meta sent no usage reading." }),
        Some(u) => json!({
            "account": acc,
            "percent": u.pct,
            "highest": u.counter,
            "counters": u.counters.iter().map(|(c, p)| json!({ "counter": c, "percent": p })).collect::<Vec<_>>(),
            "blocked_until": u.blocked_until().map(|t| t.format("%Y-%m-%d %H:%M").to_string()),
            "access_tier": u.tier,
            "note": "The editor slows down from 75% and stops at 100%.",
        }),
    };
    if let Some(r) = refused {
        out["meta_answered"] = json!(r);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_has_a_valid_definition() {
        let defs = definitions(true);
        let mut names = HashSet::new();
        for d in &defs {
            let name = d["name"].as_str().unwrap();
            assert!(names.insert(name.to_string()), "{name} twice");
            assert!(name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "{name}");
            assert!(d["description"].as_str().unwrap().len() > 40, "{name} needs a description");
            let props = d["inputSchema"]["properties"].as_object().unwrap();
            for r in d["inputSchema"]["required"].as_array().into_iter().flatten() {
                assert!(props.contains_key(r.as_str().unwrap()), "{name}: required {r} is not a property");
            }
        }
        assert_eq!(defs.len(), definitions(false).len() + 1);
    }
}
