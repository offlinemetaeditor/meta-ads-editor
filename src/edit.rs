//! Local edit operations shared by the GUI, the CLI and the CSV importer.

use std::collections::HashMap;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::model::{
    CREATIVE_CONTENT_KEYS, Entity, FieldSpec, FieldType, Kind, Obj, SOURCE_CREATIVE, Workspace, is_past_time, money_is_zero,
    short_value, values_equal,
};

/// Parse user input for a field into a JSON value. `Ok(None)` clears the field.
pub fn parse_input(ws: &Workspace, spec: &FieldSpec, text: &str) -> Result<Option<Value>> {
    let t = text.trim();
    Ok(match spec.ty {
        FieldType::ReadOnly => bail!("{} is read-only", spec.label),
        FieldType::Text | FieldType::Time => {
            if t.is_empty() {
                None
            } else {
                Some(json!(if spec.key == "name" { t.to_string() } else { text.trim_end().to_string() }))
            }
        }
        FieldType::Enum(_) => {
            if t.is_empty() {
                None
            } else {
                Some(json!(t.to_ascii_uppercase()))
            }
        }
        FieldType::Money => ws.money_from_display(t)?,
        FieldType::Json => {
            if t.is_empty() {
                None
            } else {
                Some(serde_json::from_str(t).map_err(|e| anyhow::anyhow!("{}: invalid JSON: {e}", spec.label))?)
            }
        }
        FieldType::Bool => match t.to_ascii_lowercase().as_str() {
            "" => None,
            "true" | "1" | "yes" | "y" | "sim" | "s" | "on" => Some(json!(true)),
            "false" | "0" | "no" | "n" | "nao" | "não" | "off" => Some(json!(false)),
            _ => bail!("{}: expected true or false", spec.label),
        },
        FieldType::Ref(Kind::Creative) => {
            if t.is_empty() {
                None
            } else {
                Some(json!({ "id": t }))
            }
        }
        FieldType::Ref(_) => {
            if t.is_empty() {
                None
            } else {
                Some(json!(t))
            }
        }
    })
}

/// Text used to edit a value (inverse of `parse_input`).
pub fn edit_text(ws: &Workspace, spec: &FieldSpec, v: Option<&Value>) -> String {
    match spec.ty {
        FieldType::Money => ws.money_to_display(v),
        FieldType::Json => match v {
            None | Some(Value::Null) => String::new(),
            Some(v) => serde_json::to_string_pretty(v).unwrap_or_default(),
        },
        FieldType::Ref(Kind::Creative) => {
            v.and_then(|c| c.get("id")).and_then(Value::as_str).unwrap_or_default().to_string()
        }
        FieldType::Bool => match v {
            Some(Value::Bool(b)) => b.to_string(),
            Some(other) => short_value(Some(other), 10),
            None => String::new(),
        },
        _ => short_value(v, usize::MAX),
    }
}

/// One-line text for tables and diffs.
pub fn display_value(ws: &Workspace, kind: Kind, key: &str, v: Option<&Value>, max: usize) -> String {
    match kind.field(key).map(|f| f.ty) {
        Some(FieldType::Money) => {
            let s = ws.money_to_display(v);
            if s.is_empty() { s } else { format!("{s} {}", ws.account.currency) }
        }
        Some(FieldType::Ref(Kind::Creative)) => {
            let id = v.and_then(|c| c.get("id")).and_then(Value::as_str).unwrap_or_default();
            if id.is_empty() {
                String::new()
            } else {
                let n = ws.display_name(id);
                if n == id { id.to_string() } else { crate::model::truncate(&format!("{id} · {n}"), max) }
            }
        }
        Some(FieldType::Ref(_)) => {
            let id = v.and_then(Value::as_str).unwrap_or_default();
            if id.is_empty() {
                String::new()
            } else {
                crate::model::truncate(&ws.display_name(id), max)
            }
        }
        _ => short_value(v, max),
    }
}

pub fn can_edit(e: &Entity, spec: &FieldSpec) -> bool {
    spec.editable_on(e.is_new())
}

/// Set one field, checking that it can be edited.
pub fn set_value(ws: &mut Workspace, id: &str, key: &str, value: Option<Value>) -> Result<()> {
    let Some(e) = ws.get(id) else { bail!("no entity {id} in this workspace") };
    let kind = e.kind;
    let Some(spec) = kind.field(key) else { bail!("{kind} has no field {key}") };
    if !can_edit(e, spec) {
        if e.is_new() {
            bail!("{} cannot be set on a {}", spec.label, kind.label().to_lowercase());
        }
        bail!("{} cannot be changed after the {} is created", spec.label, kind.label().to_lowercase());
    }
    if let (FieldType::Ref(target), Some(v)) = (spec.ty, &value) {
        let rid = if target == Kind::Creative { v.get("id").and_then(Value::as_str) } else { v.as_str() };
        match rid.and_then(|r| ws.get(r)) {
            Some(t) if t.kind == target => {}
            _ => bail!("{} must be the id of a {} in this workspace", spec.label, target.label().to_lowercase()),
        }
    }
    if let (FieldType::Enum(_), Some(Value::String(s))) = (spec.ty, &value)
        && key == "status" && !crate::model::STATUSES.contains(&s.as_str()) {
            bail!("status must be one of {}", crate::model::STATUSES.join(", "));
        }
    let e = ws.get_mut(id).unwrap();
    match value {
        Some(v) => e.set(key, v),
        None => {
            e.remove(key);
        }
    }
    e.error = None;
    Ok(())
}

pub fn set_from_text(ws: &mut Workspace, id: &str, key: &str, text: &str) -> Result<()> {
    let Some(e) = ws.get(id) else { bail!("no entity {id} in this workspace") };
    let Some(spec) = e.kind.field(key) else { bail!("{} has no field {key}", e.kind) };
    let v = parse_input(ws, spec, text)?;
    set_value(ws, id, key, v)
}

pub fn revert_entity(ws: &mut Workspace, id: &str) {
    let is_new = ws.get(id).is_some_and(Entity::is_new);
    if is_new {
        remove_new(ws, id);
    } else if let Some(e) = ws.get_mut(id) {
        e.revert();
    }
    prune_unused_new_creatives(ws);
}

pub fn revert_field(ws: &mut Workspace, id: &str, key: &str) {
    if let Some(e) = ws.get_mut(id) {
        e.revert_field(key);
    }
    prune_unused_new_creatives(ws);
}

pub fn revert_all(ws: &mut Workspace) {
    let new_ids: Vec<String> = ws.entities.values().filter(|e| e.is_new()).map(|e| e.id.clone()).collect();
    for id in new_ids {
        ws.entities.shift_remove(&id);
    }
    for e in ws.entities.values_mut() {
        e.revert();
    }
}

/// Remove an entity that only exists locally, with its local children. Ads that
/// pointed at a removed creative go back to their previous creative.
fn remove_new(ws: &mut Workspace, id: &str) {
    let mut gone = ws.descendants(id);
    gone.push(id.to_string());
    for g in &gone {
        ws.entities.shift_remove(g);
    }
    let ads: Vec<String> = ws
        .of_kind(Kind::Ad)
        .filter(|a| a.creative_id().is_some_and(|c| gone.iter().any(|g| g == c)))
        .map(|a| a.id.clone())
        .collect();
    for a in ads {
        let e = ws.get_mut(&a).unwrap();
        if e.is_new() {
            e.remove("creative");
        } else {
            e.revert_field("creative");
        }
    }
}

/// Delete: local-only entities disappear; existing ones are marked DELETED and removed
/// on the server at push time.
pub fn delete(ws: &mut Workspace, ids: &[String]) -> usize {
    let mut n = 0;
    for id in ids {
        let Some(e) = ws.get(id) else { continue };
        if e.is_new() {
            remove_new(ws, id);
            n += 1;
        } else if e.kind != Kind::Creative {
            ws.get_mut(id).unwrap().set("status", json!("DELETED"));
            n += 1;
        }
    }
    prune_unused_new_creatives(ws);
    n
}

pub fn set_status(ws: &mut Workspace, ids: &[String], status: &str) -> usize {
    let mut n = 0;
    for id in ids {
        if ws.get(id).is_some_and(|e| e.kind != Kind::Creative) && set_value(ws, id, "status", Some(json!(status))).is_ok()
        {
            n += 1;
        }
    }
    n
}

/// Fields copied when duplicating: everything that is sent on create, minus unused
/// ("0") budgets and start/end dates that are already in the past.
fn creatable_copy(e: &Entity) -> Obj {
    let mut o = Obj::new();
    for spec in e.kind.fields() {
        if spec.create || matches!(spec.key, "thumbnail_url" | "object_type" | "title" | "body") {
            let Some(v) = e.get(spec.key) else { continue };
            if spec.ty == FieldType::Money && money_is_zero(Some(v)) {
                continue;
            }
            if spec.ty == FieldType::Time && is_past_time(Some(v)) {
                continue;
            }
            o.insert(spec.key.to_string(), v.clone());
        }
    }
    if e.kind == Kind::Ad
        && let Some(c) = e.get("campaign_id") {
            o.insert("campaign_id".into(), c.clone());
        }
    if e.kind == Kind::Creative {
        let src = e.local.get(SOURCE_CREATIVE).cloned().unwrap_or_else(|| json!(e.id));
        o.insert(SOURCE_CREATIVE.into(), src);
    }
    o
}

fn insert_after(ws: &mut Workspace, after: &str, e: Entity) {
    let idx = ws.entities.get_index_of(after).map(|i| i + 1).unwrap_or(ws.entities.len());
    let idx = idx.min(ws.entities.len());
    ws.entities.shift_insert(idx, e.id.clone(), e);
}

/// Duplicate an entity. `deep` also copies its ad sets / ads. Copies start PAUSED.
/// Returns the new top-level id.
pub fn duplicate(ws: &mut Workspace, id: &str, deep: bool, new_parent: Option<&str>) -> Result<String> {
    let Some(src) = ws.get(id).cloned() else { bail!("no entity {id}") };
    let new_id = ws.temp_id();
    let mut local = creatable_copy(&src);
    if src.kind != Kind::Creative {
        local.insert("status".into(), json!("PAUSED"));
    }
    if new_parent.is_none() {
        let name = src.name();
        local.insert("name".into(), json!(format!("{name} - Copy")));
    }
    if let (Some(pk), Some(p)) = (src.kind.parent_key(), new_parent) {
        local.insert(pk.to_string(), json!(p));
        if src.kind == Kind::Ad
            && let Some(c) = ws.get(p).and_then(|s| s.parent_id()).map(str::to_string) {
                local.insert("campaign_id".into(), json!(c));
            }
    }
    // Ad sets copied into a campaign with its own budget cannot keep their budgets.
    insert_after(ws, id, Entity::new_local(src.kind, new_id.clone(), local));
    if deep {
        let children: Vec<String> = ws.children(id).filter(|c| !c.is_deleted()).map(|c| c.id.clone()).collect();
        for c in children {
            duplicate(ws, &c, true, Some(&new_id))?;
        }
    }
    Ok(new_id)
}

/// Ctrl+V of copied campaigns, ad sets or ads: a copy of each in every target (ad sets
/// go into campaigns, ads into ad sets), with what is inside it. No targets, or a
/// target that is where the item already is: a copy next to it ("… - Copy").
/// `cut` moves instead: copies go only where the item is not, and the item is deleted
/// (on push) unless it is also a target. Returns (new ids, errors).
pub fn paste(ws: &mut Workspace, ids: &[String], targets: &[String], cut: bool) -> (Vec<String>, Vec<String>) {
    let mut made = Vec::new();
    let mut errors = Vec::new();
    let mut moved = Vec::new();
    for id in ids {
        let Some(e) = ws.get(id).filter(|e| !e.is_deleted()) else { continue };
        let (kind, parent) = (e.kind, e.parent_id().map(str::to_string));
        let deep = kind != Kind::Ad;
        let places: Vec<Option<&str>> = if targets.is_empty() || kind == Kind::Campaign {
            vec![None]
        } else {
            targets.iter().map(|t| (Some(t) != parent.as_ref()).then_some(t.as_str())).collect()
        };
        let stays = places.contains(&None);
        let mut copied = false;
        for place in places {
            if cut && place.is_none() {
                continue; // already there
            }
            match duplicate(ws, id, deep, place) {
                Ok(n) => {
                    made.push(n);
                    copied = true;
                }
                Err(err) => errors.push(format!("{}: {err:#}", ws.display_name(id))),
            }
        }
        if cut && copied && !stays {
            moved.push(id.clone());
        }
    }
    delete(ws, &moved);
    (made, errors)
}

pub fn new_campaign(ws: &mut Workspace) -> String {
    let id = ws.temp_id();
    let local = json!({
        "name": "New campaign",
        "status": "PAUSED",
        "objective": "OUTCOME_TRAFFIC",
        "buying_type": "AUCTION",
        "special_ad_categories": [],
        "is_adset_budget_sharing_enabled": false,
    });
    let local = local.as_object().unwrap().clone();
    ws.entities.insert(id.clone(), Entity::new_local(Kind::Campaign, id.clone(), local));
    id
}

/// New ad set under a campaign. Copies settings from a sibling when there is one.
pub fn new_adset(ws: &mut Workspace, campaign_id: &str) -> Result<String> {
    let Some(c) = ws.get(campaign_id) else { bail!("no campaign {campaign_id}") };
    if c.kind != Kind::Campaign {
        bail!("{campaign_id} is not a campaign");
    }
    let cbo = !money_is_zero(c.get("daily_budget")) || !money_is_zero(c.get("lifetime_budget"));
    let sibling = ws.children(campaign_id).find(|s| !s.is_deleted()).cloned();
    let id = ws.temp_id();
    let mut local = match &sibling {
        Some(s) => creatable_copy(s),
        None => {
            let country = if ws.account.currency == "BRL" { "BR" } else { "US" };
            json!({
                "optimization_goal": "LINK_CLICKS",
                "billing_event": "IMPRESSIONS",
                "bid_strategy": "LOWEST_COST_WITHOUT_CAP",
                "destination_type": "WEBSITE",
                "targeting": {
                    "geo_locations": { "countries": [country] },
                    "age_min": 18,
                    "age_max": 65,
                    "targeting_automation": { "advantage_audience": 1 }
                }
            })
            .as_object()
            .unwrap()
            .clone()
        }
    };
    local.insert("name".into(), json!("New ad set"));
    local.insert("status".into(), json!("PAUSED"));
    local.insert("campaign_id".into(), json!(campaign_id));
    local.remove("start_time");
    local.remove("end_time");
    if cbo {
        local.remove("daily_budget");
        local.remove("lifetime_budget");
    } else if money_is_zero(local.get("daily_budget")) && money_is_zero(local.get("lifetime_budget")) {
        local.insert("daily_budget".into(), json!((20 * ws.currency_offset()).to_string()));
    }
    let after = sibling.map(|s| s.id).unwrap_or_else(|| campaign_id.to_string());
    let after = ws.descendants(campaign_id).last().cloned().unwrap_or(after);
    insert_after(ws, &after, Entity::new_local(Kind::AdSet, id.clone(), local));
    Ok(id)
}

/// New ad under an ad set. Its content starts empty, to fill in: texts, link, and the
/// image or video of each placement (Stories & Reels, everything else). It runs as the
/// ad set's other ads do: same page and Instagram account, URL parameters, creative
/// enhancements and tracking; with no other ad, as the account's most used page.
pub fn new_ad(ws: &mut Workspace, adset_id: &str) -> Result<String> {
    let Some(s) = ws.get(adset_id) else { bail!("no ad set {adset_id}") };
    if s.kind != Kind::AdSet {
        bail!("{adset_id} is not an ad set");
    }
    let campaign = s.parent_id().map(str::to_string);
    let sibling = ws.children(adset_id).find(|a| !a.is_deleted()).cloned();
    let template: Option<Obj> = sibling.as_ref().and_then(|a| a.creative_id()).and_then(|c| ws.get(c)).map(|c| (*c.local).clone());
    let (page, instagram) = match &template {
        Some(t) => (crate::model::creative_page_id(t), crate::model::creative_instagram_id(t)),
        None => most_used_identity(ws),
    };
    let mut story = Obj::new();
    if let Some(p) = page {
        story.insert("page_id".into(), json!(p));
    }
    if let Some(i) = instagram {
        story.insert("instagram_user_id".into(), json!(i));
    }
    let mut cr = Obj::new();
    cr.insert("name".into(), json!("New ad"));
    cr.insert("object_story_spec".into(), Value::Object(story));
    cr.insert("asset_feed_spec".into(), crate::media::blank_feed());
    for k in ["url_tags", "degrees_of_freedom_spec"] {
        if let Some(v) = template.as_ref().and_then(|t| t.get(k)) {
            cr.insert(k.into(), v.clone());
        }
    }
    let cid = ws.temp_id();
    ws.entities.insert(cid.clone(), Entity::new_local(Kind::Creative, cid.clone(), cr));
    let id = ws.temp_id();
    let mut local = Obj::new();
    local.insert("name".into(), json!("New ad"));
    local.insert("status".into(), json!("PAUSED"));
    local.insert("adset_id".into(), json!(adset_id));
    if let Some(c) = campaign {
        local.insert("campaign_id".into(), json!(c));
    }
    local.insert("creative".into(), json!({ "id": cid }));
    if let Some(sib) = &sibling {
        for k in ["tracking_specs", "conversion_domain"] {
            if let Some(v) = sib.get(k) {
                local.insert(k.into(), v.clone());
            }
        }
    }
    let after = ws.descendants(adset_id).last().cloned().unwrap_or_else(|| adset_id.to_string());
    insert_after(ws, &after, Entity::new_local(Kind::Ad, id.clone(), local));
    Ok(id)
}

/// The page most of the account's creatives run as, with its most used Instagram account.
fn most_used_identity(ws: &Workspace) -> (Option<String>, Option<String>) {
    let mut pages: HashMap<String, usize> = HashMap::new();
    let mut igs: HashMap<(String, String), usize> = HashMap::new();
    for c in ws.of_kind(Kind::Creative) {
        if let Some(p) = crate::model::creative_page_id(&c.local) {
            *pages.entry(p.clone()).or_default() += 1;
            if let Some(i) = crate::model::creative_instagram_id(&c.local) {
                *igs.entry((p, i)).or_default() += 1;
            }
        }
    }
    let page = pages.into_iter().max_by_key(|(id, n)| (*n, id.clone())).map(|(p, _)| p);
    let ig = page.as_ref().and_then(|p| {
        igs.into_iter().filter(|((pg, _), _)| pg == p).max_by_key(|((_, i), n)| (*n, i.clone())).map(|((_, i), _)| i)
    });
    (page, ig)
}

/// Put an image or video on one line of an ad's media (`rule`; None: every placement).
pub fn set_ad_media(ws: &mut Workspace, ad_id: &str, rule: Option<usize>, m: &crate::media::MediaRef) -> Result<()> {
    change_ad_media(ws, ad_id, |cr| crate::media::set_slot_media(cr, rule, m))
}

/// "Different media for Stories & Reels" on an ad with one image or video for all.
pub fn split_ad_media(ws: &mut Workspace, ad_id: &str) -> Result<()> {
    change_ad_media(ws, ad_id, crate::media::split_for_stories)
}

/// Change the media of an ad's own copy of its creative (as for its texts).
fn change_ad_media(ws: &mut Workspace, ad_id: &str, f: impl FnOnce(&mut Obj) -> Result<()>) -> Result<()> {
    let cid = own_creative(ws, ad_id)?;
    let r = write_media(ws, &cid, f);
    settle_creative(ws, ad_id);
    r
}

fn write_media(ws: &mut Workspace, cid: &str, f: impl FnOnce(&mut Obj) -> Result<()>) -> Result<()> {
    let Some(cr) = ws.get(cid) else { bail!("no creative {cid}") };
    let mut local = (*cr.local).clone();
    f(&mut local)?;
    for k in ["object_story_spec", "asset_feed_spec"] {
        let v = local.get(k).cloned();
        if !values_equal(v.as_ref(), ws.get(cid).and_then(|c| c.get(k))) {
            set_value(ws, cid, k, v)?;
        }
    }
    Ok(())
}

/// Give one ad its own editable copy of its creative (so edits don't touch the other
/// ads that share the original). The copy is created on Meta at push.
fn fork_creative_for_ad(ws: &mut Workspace, ad_id: &str) -> Result<String> {
    let Some(ad) = ws.get(ad_id) else { bail!("no ad {ad_id}") };
    let Some(cid) = ad.creative_id().map(str::to_string) else { bail!("ad has no creative") };
    let Some(cr) = ws.get(&cid).cloned() else { bail!("creative {cid} is not in the workspace") };
    let new_id = ws.temp_id();
    let local = creatable_copy(&cr);
    insert_after(ws, &cid, Entity::new_local(Kind::Creative, new_id.clone(), local));
    ws.get_mut(ad_id).unwrap().set("creative", json!({ "id": new_id }));
    Ok(new_id)
}

/// Number of ads in the workspace using a creative.
pub fn creative_usage(ws: &Workspace, creative_id: &str) -> usize {
    ws.of_kind(Kind::Ad).filter(|a| a.creative_id() == Some(creative_id) && !a.is_deleted()).count()
}

// ---------------------------------------------------------------------------
// An ad's creative
// ---------------------------------------------------------------------------
//
// In Ads Manager the creative is part of the ad: you change an ad's text, image or link
// and only that ad changes. The API keeps creatives apart: several ads can share one,
// and one that exists cannot be edited. So an edit to an ad's content gives the ad its
// own new creative (created on push), and when the content is back to what it was the
// ad uses its old creative again.

/// The creative an ad on Meta has there (before local edits), if it was downloaded.
pub fn creative_on_meta<'a>(ws: &'a Workspace, ad: &Entity) -> Option<&'a Entity> {
    ad.base_get("creative").and_then(|c| c.get("id")).and_then(Value::as_str).and_then(|id| ws.get(id))
}

/// Ads, deleted ones too, that use a creative.
fn ads_using(ws: &Workspace, creative_id: &str) -> usize {
    ws.of_kind(Kind::Ad).filter(|a| a.creative_id() == Some(creative_id)).count()
}

/// A creative this ad can change without touching anything else: its own new copy if
/// it has one, otherwise a new copy of its creative (one on Meta cannot be edited, and
/// one shared with other ads would change them too).
pub fn own_creative(ws: &mut Workspace, ad_id: &str) -> Result<String> {
    let Some(ad) = ws.get(ad_id) else { bail!("no ad {ad_id}") };
    let Some(cid) = ad.creative_id() else { bail!("this ad has no creative") };
    let Some(cr) = ws.get(cid) else { bail!("creative {cid} is not in the workspace") };
    if cr.is_new() && ads_using(ws, cid) == 1 {
        return Ok(cid.to_string());
    }
    fork_creative_for_ad(ws, ad_id)
}

/// After an edit: an ad whose own copy is back to the content it was copied from uses
/// that creative again, so nothing is uploaded and the ad does not go back to review.
pub fn settle_creative(ws: &mut Workspace, ad_id: &str) {
    let Some(ad) = ws.get(ad_id) else { return };
    let Some(cr) = ad.creative_id().and_then(|c| ws.get(c)).filter(|c| c.is_new()) else { return };
    let Some(src) = cr.local.get(SOURCE_CREATIVE).and_then(Value::as_str).and_then(|s| ws.get(s)) else { return };
    if creatable_copy(cr) != creatable_copy(src) {
        return;
    }
    let src_id = src.id.clone();
    let on_meta = ad.base_get("creative").and_then(|c| c.get("id")).and_then(Value::as_str) == Some(src_id.as_str());
    let ad = ws.get_mut(ad_id).unwrap();
    if on_meta {
        ad.revert_field("creative");
    } else {
        ad.set("creative", json!({ "id": src_id }));
    }
    prune_unused_new_creatives(ws);
}

/// Remove creatives that exist only here (not on Meta yet) and that no ad uses.
pub fn prune_unused_new_creatives(ws: &mut Workspace) -> usize {
    let used: std::collections::HashSet<&str> = ws.of_kind(Kind::Ad).filter_map(Entity::creative_id).collect();
    let unused: Vec<String> =
        ws.of_kind(Kind::Creative).filter(|c| c.is_new() && !used.contains(c.id.as_str())).map(|c| c.id.clone()).collect();
    for id in &unused {
        ws.entities.shift_remove(id);
    }
    unused.len()
}

/// Change an ad's texts (they are kept in its creative).
pub fn set_ad_texts(ws: &mut Workspace, ad_id: &str, slot: TextSlot, values: &[String]) -> Result<()> {
    let cid = own_creative(ws, ad_id)?;
    let r = set_creative_texts(ws, &cid, slot, values);
    settle_creative(ws, ad_id);
    r
}

/// Change a field of an ad's creative: URL parameters, the specs, enhancements.
pub fn set_ad_creative_value(ws: &mut Workspace, ad_id: &str, key: &str, value: Option<Value>) -> Result<()> {
    let cid = own_creative(ws, ad_id)?;
    let r = set_value(ws, &cid, key, value);
    settle_creative(ws, ad_id);
    r
}

/// Put a field of an ad's creative back to what the ad has on Meta.
pub fn revert_ad_creative_value(ws: &mut Workspace, ad_id: &str, key: &str) -> Result<()> {
    let Some(ad) = ws.get(ad_id) else { bail!("no ad {ad_id}") };
    let Some(on_meta) = creative_on_meta(ws, ad) else { bail!("this ad's creative on Meta is not in the workspace") };
    let v = on_meta.base_get(key).cloned();
    set_ad_creative_value(ws, ad_id, key, v)
}

/// Give an ad the content of another ad: it uses that ad's creative until edited.
pub fn copy_content(ws: &mut Workspace, ad_id: &str, from_ad: &str) -> Result<()> {
    let Some(cid) = ws.get(from_ad).and_then(Entity::creative_id).map(str::to_string) else {
        bail!("that ad has no creative")
    };
    let Some(ad) = ws.get(ad_id).filter(|a| a.kind == Kind::Ad) else { bail!("no ad {ad_id}") };
    if ad.creative_id() == Some(cid.as_str()) {
        return Ok(());
    }
    let on_meta = ad.base_get("creative").and_then(|c| c.get("id")).and_then(Value::as_str) == Some(cid.as_str());
    let ad = ws.get_mut(ad_id).unwrap();
    if on_meta {
        ad.revert_field("creative");
    } else {
        ad.set("creative", json!({ "id": cid }));
    }
    prune_unused_new_creatives(ws);
    Ok(())
}

/// What changed in an ad's content compared with what the ad has on Meta: the text
/// slots (by key) and the creative's other fields. Empty for a new ad.
pub fn content_changes(ws: &Workspace, ad: &Entity) -> Vec<&'static str> {
    let (Some(cr), Some(on_meta)) = (ad.creative_id().and_then(|c| ws.get(c)), creative_on_meta(ws, ad)) else {
        return Vec::new();
    };
    if cr.id == on_meta.id && !cr.is_modified() {
        return Vec::new();
    }
    let Some(was) = on_meta.base.as_deref() else { return Vec::new() };
    let mut out: Vec<&'static str> =
        TextSlot::ALL.into_iter().filter(|s| get_texts(&cr.local, *s) != get_texts(was, *s)).map(TextSlot::key).collect();
    if crate::model::creative_page_id(&cr.local) != crate::model::creative_page_id(was) {
        out.push("page");
    }
    if crate::model::creative_instagram_id(&cr.local) != crate::model::creative_instagram_id(was) {
        out.push("instagram");
    }
    if crate::media::media_summary(&cr.local) != crate::media::media_summary(was) {
        out.push("media");
    }
    let explained = !out.is_empty();
    for &k in CREATIVE_CONTENT_KEYS {
        // The texts, the page and the Instagram account live in these: list them only
        // for other changes.
        let holds_them = matches!(k, "object_story_spec" | "asset_feed_spec" | "instagram_user_id");
        if !(holds_them && explained) && !values_equal(cr.local.get(k), was.get(k)) {
            out.push(k);
        }
    }
    out
}

/// A changed field's name for people: "Daily budget", "Headline", "Facebook page". Takes
/// the keys `change_list` gives (an ad's include its content's).
pub fn change_label(kind: Kind, key: &str) -> &str {
    if let Some(s) = TextSlot::ALL.into_iter().find(|s| s.key() == key) {
        return s.label();
    }
    match key {
        "page" => return "Facebook page",
        "instagram" => return "Instagram account",
        "media" => return "Media",
        _ => {}
    }
    let spec = kind.field(key).or_else(|| if kind == Kind::Ad { Kind::Creative.field(key) } else { None });
    spec.map_or(key, |f| f.label)
}

/// An ad's content as the upload window lists it, one line each: what differs from what
/// the ad has on Meta (`Headline: “Old” → “New”`, the page, the Instagram account, the
/// media, the URL parameters), or, for a new ad, what it will have.
pub fn content_lines(ws: &Workspace, ad: &Entity) -> Vec<String> {
    let Some(cr) = ad.creative_id().and_then(|c| ws.get(c)) else { return Vec::new() };
    let now: &Obj = &cr.local;
    let was: Option<&Obj> = if ad.is_new() { None } else { creative_on_meta(ws, ad).and_then(|c| c.base.as_deref()) };
    let keys: Vec<&str> = match was {
        Some(_) => content_changes(ws, ad),
        None => TextSlot::ALL.into_iter().map(TextSlot::key).chain(["page", "instagram", "media", "url_tags"]).collect(),
    };
    let page = |o: &Obj| match crate::model::creative_page_id(o) {
        Some(id) => ws.pages.get(&id).filter(|n| !n.is_empty()).cloned().unwrap_or(id),
        None => String::new(),
    };
    let instagram = |o: &Obj| match crate::model::creative_instagram_id(o) {
        Some(id) => match ws.instagram.get(&id) {
            Some(u) if !u.is_empty() => format!("@{u}"),
            _ => id,
        },
        None => String::new(),
    };
    // Each placement group's media: what it is ("video (Stories & Reels)") and which one.
    let media = |o: &Obj| -> Vec<(String, Option<String>)> {
        crate::media::slots(o)
            .iter()
            .map(|s| {
                let what = match &s.media {
                    Some(crate::media::MediaRef::Video { .. }) => "video",
                    Some(crate::media::MediaRef::Image { .. }) => "image",
                    None => "no media",
                };
                (format!("{what} ({})", s.title), s.media.as_ref().map(crate::media::MediaRef::key))
            })
            .collect()
    };
    let value = |o: &Obj, key: &str| -> Option<String> {
        if let Some(slot) = TextSlot::ALL.into_iter().find(|s| s.key() == key) {
            let texts = get_texts(o, slot);
            let shown: Vec<String> = texts
                .iter()
                .map(|t| {
                    let t = if slot == TextSlot::CallToAction { crate::model::humanize(t) } else { t.replace('\n', " ") };
                    format!("“{}”", crate::model::truncate(&t, 60))
                })
                .collect();
            return Some(shown.join(" | "));
        }
        match key {
            "page" => Some(page(o)),
            "instagram" => Some(instagram(o)),
            "media" => Some(media(o).into_iter().filter(|(_, key)| key.is_some()).map(|(what, _)| what).collect::<Vec<_>>().join(", ")),
            "url_tags" => Some(o.get("url_tags").and_then(Value::as_str).map(|s| format!("“{s}”")).unwrap_or_default()),
            _ => None,
        }
    };
    let or_empty = |s: String| if s.is_empty() { "(empty)".to_string() } else { s };
    let mut out = Vec::new();
    for key in keys {
        let label = change_label(Kind::Ad, key);
        match (value(now, key), was) {
            (Some(new), None) => {
                if !new.is_empty() {
                    out.push(format!("{label}: {new}"));
                }
            }
            (Some(_), Some(w)) if key == "media" => {
                // Which placements get another image or video.
                let old = media(w);
                let changed: Vec<String> = media(now).into_iter().filter(|m| !old.contains(m)).map(|(what, _)| format!("new {what}")).collect();
                if changed.is_empty() {
                    out.push(format!("{label}: changed"));
                } else {
                    out.push(format!("{label}: {}", changed.join(", ")));
                }
            }
            (Some(new), Some(w)) => {
                out.push(format!("{label}: {} → {}", or_empty(value(w, key).unwrap_or_default()), or_empty(new)));
            }
            (None, _) => out.push(format!("{label}: changed")),
        }
    }
    out
}

/// Whether the page and Instagram account of this creative can be changed: not when it
/// uses an existing post, which keeps the page and account it was posted with.
pub fn identity_editable(cr: &Entity) -> bool {
    cr.get("object_story_spec").is_some_and(Value::is_object)
        && ["object_story_id", "source_instagram_media_id"].iter().all(|k| cr.get(k).is_none())
}

/// Run an ad as another Facebook page, with `instagram` as its Instagram account (that
/// page's account, or None: Instagram shows the page).
pub fn set_ad_page(ws: &mut Workspace, ad_id: &str, page: &str, instagram: Option<&str>) -> Result<()> {
    let cid = own_creative(ws, ad_id)?;
    let r = set_identity(ws, &cid, Some(page), Some(instagram));
    settle_creative(ws, ad_id);
    r
}

/// The Instagram account an ad runs with (None: Instagram shows the Facebook page).
pub fn set_ad_instagram(ws: &mut Workspace, ad_id: &str, instagram: Option<&str>) -> Result<()> {
    let cid = own_creative(ws, ad_id)?;
    let r = set_identity(ws, &cid, None, Some(instagram));
    settle_creative(ws, ad_id);
    r
}

/// Put an ad's page and Instagram account back to what it has on Meta.
pub fn revert_ad_identity(ws: &mut Workspace, ad_id: &str) -> Result<()> {
    let Some(ad) = ws.get(ad_id) else { bail!("no ad {ad_id}") };
    let Some(was) = creative_on_meta(ws, ad).and_then(|c| c.base.clone()) else {
        bail!("this ad's creative on Meta is not in the workspace")
    };
    let Some(page) = crate::model::creative_page_id(&was) else { bail!("the creative on Meta has no page") };
    set_ad_page(ws, ad_id, &page, crate::model::creative_instagram_id(&was).as_deref())
}

/// Write the page and/or the Instagram account into a creative (the story spec holds
/// both; Meta also returns the account at the top). A value that goes back to the one of
/// the creative this copy was made from is written exactly as that creative has it, so
/// the copy can match it again and be dropped (`settle_creative`).
fn set_identity(ws: &mut Workspace, cid: &str, page: Option<&str>, instagram: Option<Option<&str>>) -> Result<()> {
    let Some(cr) = ws.get(cid) else { bail!("no creative {cid}") };
    if !identity_editable(cr) {
        bail!("this ad uses an existing post, which keeps the page and Instagram account it was posted with");
    }
    let Some(Value::Object(mut spec)) = cr.get("object_story_spec").cloned() else { bail!("no story spec") };
    let src: Option<Obj> =
        cr.local.get(SOURCE_CREATIVE).and_then(Value::as_str).and_then(|s| ws.get(s)).map(|s| (*s.local).clone());
    let src_spec = src.as_ref().and_then(|o| o.get("object_story_spec")).and_then(Value::as_object);
    let mut top = cr.get("instagram_user_id").cloned();
    if let Some(p) = page {
        let id_of = |v: &Value| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string()));
        let same = src_spec.and_then(|s| s.get("page_id")).filter(|v| id_of(v).as_deref() == Some(p));
        spec.insert("page_id".into(), same.cloned().unwrap_or_else(|| json!(p)));
    }
    if let Some(ig) = instagram {
        let keys = ["instagram_user_id", "instagram_actor_id"];
        for k in keys {
            spec.remove(k);
        }
        top = None;
        let src_ig = src.as_ref().and_then(crate::model::creative_instagram_id);
        match ig {
            None => {}
            Some(i) if src_ig.as_deref() == Some(i) => {
                for k in keys {
                    if let Some(v) = src_spec.and_then(|s| s.get(k)) {
                        spec.insert(k.into(), v.clone());
                    }
                }
                top = src.as_ref().and_then(|o| o.get("instagram_user_id")).cloned();
            }
            Some(i) => {
                spec.insert("instagram_user_id".into(), json!(i));
            }
        }
    }
    set_value(ws, cid, "object_story_spec", Some(Value::Object(spec)))?;
    if instagram.is_some() {
        set_value(ws, cid, "instagram_user_id", top)?;
    }
    Ok(())
}

/// The pending changes of an entity, by field key. An ad lists what changed in its
/// content instead of "creative".
pub fn change_list(ws: &Workspace, e: &Entity) -> Vec<&'static str> {
    let mut keys = e.changed_keys();
    if e.kind == Kind::Ad && !e.is_new() {
        let content = content_changes(ws, e);
        if !content.is_empty() {
            keys.retain(|k| *k != "creative");
            keys.extend(content);
        }
    }
    keys
}

/// The editor shows a creative as part of its ad. This brings a workspace to that
/// shape: edits made to a creative itself (older versions of the editor, `mae text`, a
/// creative CSV) become a new creative that its ads switch to, as a push would do, and
/// new creatives that no ad uses are removed. Returns notes for the log.
pub fn creatives_into_ads(ws: &mut Workspace) -> Vec<String> {
    let mut notes = crate::sync::normalize_creative_forks(ws);
    let n = prune_unused_new_creatives(ws);
    if n > 0 {
        notes.push(format!("Removed {n} new creative(s) that no ad used"));
    }
    notes
}

/// Which budget field an entity uses.
pub fn budget_key(e: &Entity) -> Option<&'static str> {
    if !money_is_zero(e.get("daily_budget")) {
        Some("daily_budget")
    } else if !money_is_zero(e.get("lifetime_budget")) {
        Some("lifetime_budget")
    } else {
        None
    }
}

/// Multiply budgets by `factor` (1.2 = +20%). Returns how many changed.
pub fn scale_budgets(ws: &mut Workspace, ids: &[String], factor: f64) -> usize {
    let mut n = 0;
    for id in ids {
        let Some(e) = ws.get(id) else { continue };
        let Some(k) = budget_key(e) else { continue };
        let cur: f64 = match e.get(k) {
            Some(Value::String(s)) => s.parse().unwrap_or(0.0),
            Some(Value::Number(x)) => x.as_f64().unwrap_or(0.0),
            _ => continue,
        };
        let off = ws.currency_offset() as f64;
        // Round to whole currency units' cents (or units for zero-decimal currencies).
        let new = ((cur * factor) / off * 100.0).round() / 100.0 * off;
        let new = new.round().max(0.0) as i64;
        if set_value(ws, id, k, Some(json!(new.to_string()))).is_ok() {
            n += 1;
        }
    }
    n
}

/// Set the budget (in display units, e.g. "50,00") on entities that have one.
pub fn set_budgets(ws: &mut Workspace, ids: &[String], amount: &str) -> Result<usize> {
    let v = ws.money_from_display(amount)?;
    let mut n = 0;
    for id in ids {
        let Some(e) = ws.get(id) else { continue };
        let k = budget_key(e).unwrap_or("daily_budget");
        if e.kind == Kind::Ad || e.kind == Kind::Creative {
            continue;
        }
        if set_value(ws, id, k, v.clone()).is_ok() {
            n += 1;
        }
    }
    Ok(n)
}

pub fn rename(ws: &mut Workspace, ids: &[String], find: &str, replace: &str, prefix: &str, suffix: &str) -> usize {
    let mut n = 0;
    for id in ids {
        let Some(e) = ws.get(id) else { continue };
        let old = e.name().to_string();
        let mut name = if find.is_empty() { old.clone() } else { old.replace(find, replace) };
        name = format!("{prefix}{name}{suffix}");
        if name != old && set_value(ws, id, "name", Some(json!(name))).is_ok() {
            n += 1;
        }
    }
    n
}

/// Capitalization of names (Ctrl+Alt+H). Only the letters it names change: "CBO" and
/// "LAL" stay as they are under `Words` and `First`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Case {
    #[default]
    Keep,
    /// The first letter of each word in uppercase.
    Words,
    /// The first letter of the name in uppercase.
    First,
    Upper,
    Lower,
}

impl Case {
    pub const ALL: [Case; 5] = [Case::Keep, Case::Words, Case::First, Case::Upper, Case::Lower];

    pub fn label(self) -> &'static str {
        match self {
            Case::Keep => "As it is",
            Case::Words => "Each Word",
            Case::First => "First letter",
            Case::Upper => "UPPERCASE",
            Case::Lower => "lowercase",
        }
    }

    pub fn apply(self, s: &str) -> String {
        // Uppercase the first letter or digit after the start (or after a space, for Words).
        let raise = |each_word: bool| {
            let mut out = String::with_capacity(s.len());
            let mut pending = true;
            for c in s.chars() {
                if pending && c.is_alphanumeric() {
                    out.extend(c.to_uppercase());
                    pending = false;
                } else {
                    out.push(c);
                }
                if each_word && c.is_whitespace() {
                    pending = true;
                }
            }
            out
        };
        match self {
            Case::Keep => s.to_string(),
            Case::Words => raise(true),
            Case::First => raise(false),
            Case::Upper => s.to_uppercase(),
            Case::Lower => s.to_lowercase(),
        }
    }
}

/// Change the capitalization of the names. Returns how many changed.
pub fn recase(ws: &mut Workspace, ids: &[String], case: Case) -> usize {
    let mut n = 0;
    for id in ids {
        let Some(e) = ws.get(id) else { continue };
        let name = case.apply(e.name());
        if name != e.name() && set_value(ws, id, "name", Some(json!(name))).is_ok() {
            n += 1;
        }
    }
    n
}

// ---------------------------------------------------------------------------
// Creative text shortcuts
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextSlot {
    PrimaryText,
    Headline,
    Description,
    Link,
    CallToAction,
}

impl TextSlot {
    pub const ALL: [TextSlot; 5] =
        [TextSlot::PrimaryText, TextSlot::Headline, TextSlot::Description, TextSlot::Link, TextSlot::CallToAction];

    pub fn label(self) -> &'static str {
        match self {
            TextSlot::PrimaryText => "Primary text",
            TextSlot::Headline => "Headline",
            TextSlot::Description => "Description",
            TextSlot::Link => "Website URL",
            TextSlot::CallToAction => "Call to action",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            TextSlot::PrimaryText => "primary_text",
            TextSlot::Headline => "headline",
            TextSlot::Description => "description",
            TextSlot::Link => "link",
            TextSlot::CallToAction => "call_to_action",
        }
    }

    pub fn multiline(self) -> bool {
        matches!(self, TextSlot::PrimaryText | TextSlot::Description)
    }
}

/// Where a creative keeps its texts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextLayout {
    AssetFeed,
    LinkData,
    VideoData,
    None,
}

pub fn text_layout(local: &Obj) -> TextLayout {
    if local.get("asset_feed_spec").is_some_and(Value::is_object) {
        return TextLayout::AssetFeed;
    }
    match local.get("object_story_spec") {
        Some(o) if o.get("link_data").is_some_and(Value::is_object) => TextLayout::LinkData,
        Some(o) if o.get("video_data").is_some_and(Value::is_object) => TextLayout::VideoData,
        _ => TextLayout::None,
    }
}

fn s(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).map(str::to_string)
}

/// Current values of a text slot (asset feed creatives can have several).
pub fn get_texts(local: &Obj, slot: TextSlot) -> Vec<String> {
    match text_layout(local) {
        TextLayout::AssetFeed => {
            let afs = &local["asset_feed_spec"];
            let list = |k: &str, field: &str| -> Vec<String> {
                afs.get(k)
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|x| s(x.get(field))).collect())
                    .unwrap_or_default()
            };
            match slot {
                TextSlot::PrimaryText => list("bodies", "text"),
                TextSlot::Headline => list("titles", "text"),
                TextSlot::Description => list("descriptions", "text"),
                TextSlot::Link => list("link_urls", "website_url"),
                TextSlot::CallToAction => afs
                    .get("call_to_action_types")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|x| s(Some(x))).collect())
                    .unwrap_or_default(),
            }
        }
        TextLayout::LinkData => {
            let d = &local["object_story_spec"]["link_data"];
            let v = match slot {
                TextSlot::PrimaryText => s(d.get("message")),
                TextSlot::Headline => s(d.get("name")),
                TextSlot::Description => s(d.get("description")),
                TextSlot::Link => s(d.get("link")),
                TextSlot::CallToAction => s(d.pointer("/call_to_action/type")),
            };
            v.into_iter().collect()
        }
        TextLayout::VideoData => {
            let d = &local["object_story_spec"]["video_data"];
            let v = match slot {
                TextSlot::PrimaryText => s(d.get("message")),
                TextSlot::Headline => s(d.get("title")),
                TextSlot::Description => s(d.get("link_description")),
                TextSlot::Link => s(d.pointer("/call_to_action/value/link")),
                TextSlot::CallToAction => s(d.pointer("/call_to_action/type")),
            };
            v.into_iter().collect()
        }
        TextLayout::None => Vec::new(),
    }
}

/// Replace a text slot. For asset feeds, existing items keep their labels.
pub fn set_texts(local: &mut Obj, slot: TextSlot, values: &[String]) -> Result<()> {
    let layout = text_layout(local);
    match layout {
        TextLayout::None => bail!("this creative has no editable texts (existing post or catalog)"),
        TextLayout::AssetFeed => {
            let afs = local.get_mut("asset_feed_spec").and_then(Value::as_object_mut).unwrap();
            let (key, field) = match slot {
                TextSlot::PrimaryText => ("bodies", "text"),
                TextSlot::Headline => ("titles", "text"),
                TextSlot::Description => ("descriptions", "text"),
                TextSlot::Link => ("link_urls", "website_url"),
                TextSlot::CallToAction => {
                    afs.insert("call_to_action_types".into(), json!(values));
                    return Ok(());
                }
            };
            let old: Vec<Value> = afs.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
            let new: Vec<Value> = values
                .iter()
                .enumerate()
                .map(|(i, v)| {
                    let mut item = old.get(i).cloned().unwrap_or_else(|| json!({}));
                    if !item.is_object() {
                        item = json!({});
                    }
                    item[field] = json!(v);
                    item
                })
                .collect();
            if new.is_empty() {
                afs.remove(key);
            } else {
                afs.insert(key.into(), Value::Array(new));
            }
        }
        TextLayout::LinkData | TextLayout::VideoData => {
            if values.len() > 1 {
                bail!("{} takes a single value on this creative", slot.label());
            }
            let v = values.first().cloned().unwrap_or_default();
            let data_key = if layout == TextLayout::LinkData { "link_data" } else { "video_data" };
            let d = local
                .get_mut("object_story_spec")
                .and_then(|o| o.get_mut(data_key))
                .and_then(Value::as_object_mut)
                .unwrap();
            let set_or_remove = |d: &mut Obj, k: &str| {
                if v.is_empty() {
                    d.remove(k);
                } else {
                    d.insert(k.into(), json!(v));
                }
            };
            match (layout, slot) {
                (_, TextSlot::PrimaryText) => set_or_remove(d, "message"),
                (TextLayout::LinkData, TextSlot::Headline) => set_or_remove(d, "name"),
                (TextLayout::LinkData, TextSlot::Description) => set_or_remove(d, "description"),
                (_, TextSlot::Headline) => set_or_remove(d, "title"),
                (_, TextSlot::Description) => set_or_remove(d, "link_description"),
                (TextLayout::LinkData, TextSlot::Link) => {
                    set_or_remove(d, "link");
                    if let Some(l) = d.get_mut("call_to_action").and_then(|c| c.get_mut("value")).and_then(|x| x.get_mut("link")) {
                        *l = json!(v);
                    }
                }
                (_, TextSlot::Link) => {
                    let cta = d.entry("call_to_action").or_insert_with(|| json!({ "type": "LEARN_MORE" }));
                    cta["value"]["link"] = json!(v);
                }
                (_, TextSlot::CallToAction) => {
                    let cta = d.entry("call_to_action").or_insert_with(|| json!({}));
                    cta["type"] = json!(v);
                }
            }
        }
    }
    Ok(())
}

pub const CALL_TO_ACTIONS: &[&str] = &[
    "LEARN_MORE",
    "SIGN_UP",
    "SHOP_NOW",
    "BUY_NOW",
    "SUBSCRIBE",
    "APPLY_NOW",
    "BOOK_TRAVEL",
    "CONTACT_US",
    "DOWNLOAD",
    "GET_OFFER",
    "GET_QUOTE",
    "ORDER_NOW",
    "SEND_MESSAGE",
    "WHATSAPP_MESSAGE",
    "MESSAGE_PAGE",
    "CALL_NOW",
    "WATCH_MORE",
    "REGISTER_NOW",
    "GET_STARTED",
    "INSTAGRAM_MESSAGE",
    "NO_BUTTON",
];

/// Set a text slot on a creative entity in the workspace.
pub fn set_creative_texts(ws: &mut Workspace, creative_id: &str, slot: TextSlot, values: &[String]) -> Result<()> {
    let Some(e) = ws.get_mut(creative_id) else { bail!("no creative {creative_id}") };
    if e.kind != Kind::Creative {
        bail!("{creative_id} is not a creative");
    }
    let mut local: Obj = (*e.local).clone();
    set_texts(&mut local, slot, values)?;
    e.local = std::sync::Arc::new(local);
    e.reshare();
    e.error = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws() -> Workspace {
        let mut ws = Workspace::new("act_1");
        ws.account.currency = "BRL".into();
        let c = json!({"id": "1", "name": "C", "status": "ACTIVE", "daily_budget": "5000"});
        ws.entities.insert(
            "1".into(),
            Entity::from_server(Kind::Campaign, "1", c.as_object().unwrap().clone()),
        );
        let s = json!({"id": "2", "name": "S", "status": "ACTIVE", "campaign_id": "1", "optimization_goal": "LINK_CLICKS"});
        ws.entities.insert(
            "2".into(),
            Entity::from_server(Kind::AdSet, "2", s.as_object().unwrap().clone()),
        );
        let cr = json!({"id": "9", "name": "Cr", "object_story_spec": {"page_id": "p", "link_data": {"message": "hi", "link": "https://a.com", "call_to_action": {"type": "LEARN_MORE", "value": {"link": "https://a.com"}}}}});
        ws.entities.insert(
            "9".into(),
            Entity::from_server(Kind::Creative, "9", cr.as_object().unwrap().clone()),
        );
        let a = json!({"id": "3", "name": "A", "status": "ACTIVE", "adset_id": "2", "campaign_id": "1", "creative": {"id": "9"}});
        ws.entities.insert(
            "3".into(),
            Entity::from_server(Kind::Ad, "3", a.as_object().unwrap().clone()),
        );
        ws
    }

    #[test]
    fn edit_and_plan() {
        let mut w = ws();
        set_from_text(&mut w, "1", "daily_budget", "75,50").unwrap();
        set_from_text(&mut w, "3", "status", "paused").unwrap();
        assert!(set_from_text(&mut w, "2", "campaign_id", "1").is_err(), "parent is immutable");
        let ops = crate::sync::plan(&w);
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].params["daily_budget"], json!("7550"));
        assert_eq!(ops[1].params["status"], json!("PAUSED"));
    }

    #[test]
    fn some_items_take_the_new_items_they_need() {
        let mut w = ws();
        set_from_text(&mut w, "1", "daily_budget", "80").unwrap();
        let new_c = duplicate(&mut w, "1", true, None).unwrap();
        let new_s = w.children(&new_c).next().unwrap().id.clone();
        let new_a = w.children(&new_s).next().unwrap().id.clone();
        let ids = |ops: Vec<crate::sync::Op>| ops.into_iter().map(|o| o.id).collect::<Vec<_>>();
        let only = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<std::collections::HashSet<_>>();
        let plan = || crate::sync::plan(&w);
        assert_eq!(ids(crate::sync::only_with_needs(plan(), &only(&[new_a.as_str()]))), [new_c.clone(), new_s.clone(), new_a.clone()]);
        assert_eq!(ids(crate::sync::only_with_needs(plan(), &only(&[new_c.as_str()]))), [new_c.as_str()], "nothing below is needed");
        assert_eq!(ids(crate::sync::only_with_needs(plan(), &only(&["1"]))), ["1"]);
    }

    #[test]
    fn content_lines_say_what_changed_or_what_a_new_ad_has() {
        let mut w = ws();
        set_ad_texts(&mut w, "3", TextSlot::Headline, &["Title".into()]).unwrap();
        set_ad_texts(&mut w, "3", TextSlot::PrimaryText, &["hello\nthere".into()]).unwrap();
        let ad = w.get("3").unwrap();
        assert_eq!(content_lines(&w, ad), ["Primary text: “hi” → “hello there”", "Headline: (empty) → “Title”"]);

        let copy = duplicate(&mut w, "3", false, None).unwrap();
        let lines = content_lines(&w, w.get(&copy).unwrap());
        assert!(lines.contains(&"Primary text: “hello there”".to_string()), "{lines:?}");
        assert!(lines.contains(&"Call to action: “Learn more”".to_string()), "{lines:?}");
        assert!(lines.contains(&"Facebook page: p".to_string()), "{lines:?}");
        assert!(!lines.iter().any(|l| l.starts_with("Description")), "empty texts are left out: {lines:?}");
        assert_eq!(change_label(Kind::Campaign, "daily_budget"), "Daily budget");
        assert_eq!(change_label(Kind::Ad, "primary_text"), "Primary text");
        assert_eq!(change_label(Kind::Ad, "url_tags"), "URL parameters");
    }

    #[test]
    fn duplicate_deep_and_plan_order() {
        let mut w = ws();
        let new_c = duplicate(&mut w, "1", true, None).unwrap();
        assert_eq!(w.get(&new_c).unwrap().name(), "C - Copy");
        let ops = crate::sync::plan(&w);
        let kinds: Vec<Kind> = ops.iter().map(|o| o.kind).collect();
        assert_eq!(kinds, vec![Kind::Campaign, Kind::AdSet, Kind::Ad]);
        assert!(ops.iter().all(|o| o.action == crate::sync::Action::Create));
        // The copied ad set points at the copied campaign; the ad at the copied ad set.
        assert_eq!(ops[1].params["campaign_id"], json!(new_c));
        assert_eq!(ops[2].temp_refs(), vec![ops[1].id.clone()]);
        assert_eq!(ops[2].params["creative"], json!({"creative_id": "9"}));
    }

    #[test]
    fn creative_text_edit_forks() {
        let mut w = ws();
        set_creative_texts(&mut w, "9", TextSlot::PrimaryText, &["hello".into()]).unwrap();
        set_creative_texts(&mut w, "9", TextSlot::Link, &["https://b.com".into()]).unwrap();
        let notes = crate::sync::normalize_creative_forks(&mut w);
        assert_eq!(notes.len(), 1);
        assert!(!w.get("9").unwrap().is_modified(), "original creative is untouched");
        let ad = w.get("3").unwrap();
        let new_cr = ad.creative_id().unwrap().to_string();
        assert!(crate::model::is_temp_id(&new_cr));
        let cr = w.get(&new_cr).unwrap();
        assert_eq!(get_texts(&cr.local, TextSlot::PrimaryText), vec!["hello"]);
        assert_eq!(cr.local["object_story_spec"]["link_data"]["call_to_action"]["value"]["link"], json!("https://b.com"));
        let ops = crate::sync::plan(&w);
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0].kind, Kind::Creative);
        assert_eq!(ops[1].temp_refs(), vec![new_cr]);
    }

    /// The test workspace plus a second ad, "4", that shares creative "9" with ad "3".
    fn ws_shared() -> Workspace {
        let mut w = ws();
        let a = json!({"id": "4", "name": "B", "status": "ACTIVE", "adset_id": "2", "campaign_id": "1", "creative": {"id": "9"}});
        w.entities.insert("4".into(), Entity::from_server(Kind::Ad, "4", a.as_object().unwrap().clone()));
        w
    }

    fn new_creatives(w: &Workspace) -> usize {
        w.of_kind(Kind::Creative).filter(|c| c.is_new()).count()
    }

    #[test]
    fn editing_an_ad_text_changes_only_that_ad() {
        let mut w = ws_shared();
        set_ad_texts(&mut w, "3", TextSlot::PrimaryText, &["hello".into()]).unwrap();
        let own = w.get("3").unwrap().creative_id().unwrap().to_string();
        assert!(crate::model::is_temp_id(&own), "ad 3 got its own copy");
        assert_eq!(get_texts(&w.get(&own).unwrap().local, TextSlot::PrimaryText), vec!["hello"]);
        assert_eq!(w.get("4").unwrap().creative_id(), Some("9"), "the other ad keeps the original");
        assert!(!w.get("9").unwrap().is_modified(), "the creative on Meta is untouched");
        assert_eq!(change_list(&w, w.get("3").unwrap()), vec!["primary_text"]);
        assert!(change_list(&w, w.get("4").unwrap()).is_empty());

        // A second edit goes to the same copy.
        set_ad_texts(&mut w, "3", TextSlot::Headline, &["Title".into()]).unwrap();
        assert_eq!(w.get("3").unwrap().creative_id(), Some(own.as_str()));
        assert_eq!(new_creatives(&w), 1);

        // Back to what is on Meta: the ad uses the original again and nothing is left.
        set_ad_texts(&mut w, "3", TextSlot::Headline, &[]).unwrap();
        set_ad_texts(&mut w, "3", TextSlot::PrimaryText, &["hi".into()]).unwrap();
        assert_eq!(w.get("3").unwrap().creative_id(), Some("9"));
        assert!(!w.get("3").unwrap().is_modified());
        assert_eq!(new_creatives(&w), 0);
        assert!(crate::sync::plan(&w).is_empty());
    }

    #[test]
    fn push_of_an_ad_text_edit_creates_one_creative() {
        let mut w = ws_shared();
        set_ad_texts(&mut w, "3", TextSlot::PrimaryText, &["hello".into()]).unwrap();
        let ops = crate::sync::plan(&w);
        let kinds: Vec<Kind> = ops.iter().map(|o| o.kind).collect();
        assert_eq!(kinds, vec![Kind::Creative, Kind::Ad]);
        assert_eq!(ops[1].id, "3");
    }

    #[test]
    fn reverting_or_deleting_drops_the_ads_copy() {
        let mut w = ws_shared();
        set_ad_texts(&mut w, "3", TextSlot::PrimaryText, &["hello".into()]).unwrap();
        revert_entity(&mut w, "3");
        assert_eq!(w.get("3").unwrap().creative_id(), Some("9"));
        assert_eq!(new_creatives(&w), 0);

        // A new ad starts empty, as its siblings run (page "p"), with its own creative.
        let a = new_ad(&mut w, "2").unwrap();
        let cid = w.get(&a).unwrap().creative_id().unwrap().to_string();
        let cr = &w.get(&cid).unwrap().local;
        assert_eq!(crate::model::creative_page_id(cr).as_deref(), Some("p"));
        assert_eq!(get_texts(cr, TextSlot::PrimaryText), vec![""]);
        assert_eq!(crate::media::slots(cr).len(), 2, "Stories & Reels, everything else");
        set_ad_texts(&mut w, &a, TextSlot::PrimaryText, &["new".into()]).unwrap();
        assert_eq!(w.get(&a).unwrap().creative_id(), Some(cid.as_str()), "its own creative is edited in place");
        set_ad_media(&mut w, &a, Some(0), &crate::media::MediaRef::Image { hash: "h1".into() }).unwrap();
        assert_eq!(new_creatives(&w), 1);
        delete(&mut w, std::slice::from_ref(&a));
        assert_eq!(new_creatives(&w), 0);
    }

    #[test]
    fn media_of_an_existing_ad_change_only_that_ad() {
        let mut w = ws_shared();
        set_ad_media(&mut w, "3", None, &crate::media::MediaRef::Image { hash: "h2".into() }).unwrap();
        assert_ne!(w.get("3").unwrap().creative_id(), Some("9"));
        assert_eq!(w.get("4").unwrap().creative_id(), Some("9"));
        assert_eq!(change_list(&w, w.get("3").unwrap()), vec!["media"]);
        split_ad_media(&mut w, "4").unwrap();
        let c4 = w.get("4").unwrap().creative_id().unwrap().to_string();
        assert_eq!(crate::media::slots(&w.get(&c4).unwrap().local).len(), 2);
    }

    #[test]
    fn url_parameters_and_copied_content() {
        let mut w = ws_shared();
        set_ad_creative_value(&mut w, "4", "url_tags", Some(json!("utm_source=meta"))).unwrap();
        assert_ne!(w.get("4").unwrap().creative_id(), Some("9"));
        assert_eq!(change_list(&w, w.get("4").unwrap()), vec!["url_tags"]);
        revert_ad_creative_value(&mut w, "4", "url_tags").unwrap();
        assert_eq!(w.get("4").unwrap().creative_id(), Some("9"));
        assert_eq!(new_creatives(&w), 0);

        // Ad 3 takes ad 4's edited content, then goes back to its own.
        set_ad_texts(&mut w, "4", TextSlot::PrimaryText, &["from B".into()]).unwrap();
        let b = w.get("4").unwrap().creative_id().unwrap().to_string();
        copy_content(&mut w, "3", "4").unwrap();
        assert_eq!(w.get("3").unwrap().creative_id(), Some(b.as_str()));
        copy_content(&mut w, "3", "3").unwrap();
        set_ad_texts(&mut w, "3", TextSlot::PrimaryText, &["only A".into()]).unwrap();
        assert_ne!(w.get("3").unwrap().creative_id(), Some(b.as_str()), "a shared copy is copied again");
        assert_eq!(get_texts(&w.get(&b).unwrap().local, TextSlot::PrimaryText), vec!["from B"]);
    }

    #[test]
    fn page_and_instagram_change_only_that_ad() {
        let mut w = ws_shared();
        set_ad_instagram(&mut w, "3", Some("ig1")).unwrap();
        let own = w.get("3").unwrap().creative_id().unwrap().to_string();
        assert_ne!(own, "9");
        assert_eq!(crate::model::creative_instagram_id(&w.get(&own).unwrap().local).as_deref(), Some("ig1"));
        assert_eq!(change_list(&w, w.get("3").unwrap()), vec!["instagram"]);
        assert_eq!(w.get("4").unwrap().creative_id(), Some("9"));

        set_ad_page(&mut w, "3", "p2", None).unwrap();
        let cr = &w.get(&own).unwrap().local;
        assert_eq!(crate::model::creative_page_id(cr).as_deref(), Some("p2"));
        assert_eq!(crate::model::creative_instagram_id(cr), None);
        assert_eq!(change_list(&w, w.get("3").unwrap()), vec!["page"]);

        revert_ad_identity(&mut w, "3").unwrap();
        assert_eq!(w.get("3").unwrap().creative_id(), Some("9"), "back as on Meta: no copy left");
        assert_eq!(new_creatives(&w), 0);
    }

    #[test]
    fn instagram_back_as_the_original_had_it() {
        // As Meta returns most creatives: the account in the story spec and at the top;
        // some have it only at the top.
        for (in_spec, in_top) in [(true, true), (false, true), (true, false)] {
            let mut w = ws_shared();
            let mut cr = (*w.get("9").unwrap().local).clone();
            if in_spec {
                cr["object_story_spec"]["instagram_user_id"] = json!("ig9");
            }
            if in_top {
                cr.insert("instagram_user_id".into(), json!("ig9"));
            }
            w.entities.insert("9".into(), Entity::from_server(Kind::Creative, "9", cr));
            set_ad_instagram(&mut w, "3", None).unwrap();
            assert_eq!(change_list(&w, w.get("3").unwrap()), vec!["instagram"]);
            set_ad_instagram(&mut w, "3", Some("ig9")).unwrap();
            assert_eq!(w.get("3").unwrap().creative_id(), Some("9"), "spec {in_spec}, top {in_top}");
            set_ad_page(&mut w, "3", "p2", None).unwrap();
            revert_ad_identity(&mut w, "3").unwrap();
            assert_eq!(w.get("3").unwrap().creative_id(), Some("9"), "revert, spec {in_spec}, top {in_top}");
            assert_eq!(new_creatives(&w), 0);
        }
    }

    #[test]
    fn existing_posts_keep_their_page() {
        let mut w = ws();
        let post = json!({"id": "8", "object_story_id": "555_777"});
        w.entities.insert("8".into(), Entity::from_server(Kind::Creative, "8", post.as_object().unwrap().clone()));
        w.get_mut("3").unwrap().set("creative", json!({"id": "8"}));
        assert_eq!(crate::model::creative_page_id(&w.get("8").unwrap().local).as_deref(), Some("555"));
        assert!(set_ad_page(&mut w, "3", "p2", None).is_err());
        assert_eq!(new_creatives(&w), 0, "the failed change leaves no copy");
    }

    #[test]
    fn creative_edits_made_elsewhere_become_the_ads_content() {
        let mut w = ws_shared();
        set_creative_texts(&mut w, "9", TextSlot::PrimaryText, &["edited".into()]).unwrap();
        w.entities.insert("new_99".into(), Entity::new_local(Kind::Creative, "new_99".to_string(), Obj::new()));
        let notes = creatives_into_ads(&mut w);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(!w.get("9").unwrap().is_modified());
        let c3 = w.get("3").unwrap().creative_id().unwrap().to_string();
        assert_eq!(w.get("4").unwrap().creative_id(), Some(c3.as_str()), "both ads used it, both switch");
        assert!(w.get("new_99").is_none());
    }

    #[test]
    fn delete_new_and_existing() {
        let mut w = ws();
        let s = new_adset(&mut w, "1").unwrap();
        let a = new_ad(&mut w, &s).unwrap();
        // No other ad in the ad set: the account's most used page.
        let cid = w.get(&a).unwrap().creative_id().unwrap().to_string();
        assert_eq!(crate::model::creative_page_id(&w.get(&cid).unwrap().local).as_deref(), Some("p"));
        assert!(w.get(&s).unwrap().get("daily_budget").is_none(), "CBO campaign: no ad set budget");
        delete(&mut w, std::slice::from_ref(&s));
        assert!(w.get(&s).is_none() && w.get(&a).is_none());
        delete(&mut w, &["1".to_string()]);
        let ops = crate::sync::plan(&w);
        assert_eq!(ops.len(), 1, "children of a deleted campaign are not pushed separately");
        assert_eq!(ops[0].action, crate::sync::Action::Delete);
    }

    #[test]
    fn budget_scaling() {
        let mut w = ws();
        scale_budgets(&mut w, &["1".to_string()], 1.2);
        assert_eq!(w.get("1").unwrap().local["daily_budget"], json!("6000"));
    }

    /// A second campaign "4" with an ad set "5", to paste into.
    fn ws_two_campaigns() -> Workspace {
        let mut w = ws();
        let c = json!({"id": "4", "name": "C2", "status": "ACTIVE"});
        w.entities.insert("4".into(), Entity::from_server(Kind::Campaign, "4", c.as_object().unwrap().clone()));
        let s = json!({"id": "5", "name": "S2", "status": "ACTIVE", "campaign_id": "4", "optimization_goal": "LINK_CLICKS"});
        w.entities.insert("5".into(), Entity::from_server(Kind::AdSet, "5", s.as_object().unwrap().clone()));
        w
    }

    #[test]
    fn paste_copies_into_the_targets() {
        let mut w = ws_two_campaigns();
        // The ad into the other ad set: same name, that ad set and its campaign.
        let (made, errors) = paste(&mut w, &["3".to_string()], &["5".to_string()], false);
        assert!(errors.is_empty(), "{errors:?}");
        let ad = w.get(&made[0]).unwrap();
        assert_eq!((ad.name(), ad.str("adset_id"), ad.str("campaign_id")), ("A", "5", "4"));
        assert_eq!(ad.creative_id(), Some("9"), "the copy runs the same creative");
        assert_eq!(ad.status(), "PAUSED");
        // The ad set into the other campaign, with its ad.
        let (made, _) = paste(&mut w, &["2".to_string()], &["4".to_string()], false);
        assert_eq!(w.get(&made[0]).unwrap().str("campaign_id"), "4");
        assert_eq!(w.children(&made[0]).count(), 1);
        // No target: a copy next to the original.
        let (made, _) = paste(&mut w, &["3".to_string()], &[], false);
        assert_eq!(w.get(&made[0]).unwrap().name(), "A - Copy");
        assert_eq!(w.get(&made[0]).unwrap().str("adset_id"), "2");
        assert!(!w.get("3").unwrap().is_deleted());
    }

    #[test]
    fn cut_and_paste_moves() {
        let mut w = ws_two_campaigns();
        let (made, _) = paste(&mut w, &["3".to_string()], &["5".to_string()], true);
        assert_eq!(made.len(), 1);
        assert_eq!(w.get(&made[0]).unwrap().str("adset_id"), "5");
        assert!(w.get("3").unwrap().is_deleted(), "the original goes on push");
        // Cut and pasted where it already is: nothing happens.
        let (made, _) = paste(&mut w, &["2".to_string()], &["1".to_string()], true);
        assert!(made.is_empty());
        assert!(!w.get("2").unwrap().is_deleted());
        // Into its own campaign and another one: copied there, kept here.
        let (made, _) = paste(&mut w, &["2".to_string()], &["1".to_string(), "4".to_string()], true);
        assert_eq!(made.len(), 1);
        assert!(!w.get("2").unwrap().is_deleted());
    }

    #[test]
    fn capitalization() {
        let name = "frio [cbo] - lal 1% são paulo #97";
        assert_eq!(Case::Words.apply(name), "Frio [Cbo] - Lal 1% São Paulo #97");
        assert_eq!(Case::First.apply("[cbo] frio"), "[Cbo] frio");
        assert_eq!(Case::Upper.apply(name), "FRIO [CBO] - LAL 1% SÃO PAULO #97");
        assert_eq!(Case::Lower.apply("CBO Ação"), "cbo ação");
        // Only first letters rise: acronyms keep their capitals.
        assert_eq!(Case::Words.apply("teste CBO ASC"), "Teste CBO ASC");
        assert_eq!(Case::Keep.apply("x Y"), "x Y");
        let mut w = ws();
        assert_eq!(recase(&mut w, &["1".to_string(), "2".to_string()], Case::Lower), 2);
        assert_eq!(w.get("1").unwrap().name(), "c");
        assert_eq!(recase(&mut w, &["1".to_string()], Case::Lower), 0, "already lowercase: nothing changes");
    }
}
