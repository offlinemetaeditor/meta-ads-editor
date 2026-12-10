//! Download (pull), change planning, validation (check) and upload (push).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::Instant;

use anyhow::{Result, anyhow};
use indexmap::IndexMap;
use serde_json::{Value, json};

use crate::api::{Graph, GraphError};
use crate::model::{
    CREATIVE_CONTENT_KEYS, Entity, FieldType, ImageInfo, Kind, Obj, PullOptions, SOURCE_CREATIVE, Workspace,
    cdn_link_lasts, collect_thumbnails, creative_image_hashes, creative_instagram_id, creative_page_id,
    creative_content_fields, creative_has_content, field_equal, is_temp_id, money_is_zero, now_string,
    patch_thumbnails, short_value, values_equal,
};


// ---------------------------------------------------------------------------
// Pull
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
pub struct PullReport {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    /// Fields changed both on the server and locally (local value kept).
    pub conflicts: Vec<String>,
    /// Entities that vanished from the server but have local changes (kept).
    pub orphans: Vec<String>,
    /// Creatives whose content was downloaded now / was already in the workspace.
    pub creatives_downloaded: usize,
    pub creatives_reused: usize,
    /// Creatives that could not be downloaded; the next download retries them.
    pub creatives_missing: Vec<String>,
    pub seconds: f64,
    /// Calls sent to Meta (each counts against the account's limits).
    pub calls: u64,
}

impl PullReport {
    pub fn summary(&self) -> String {
        let mut s = format!(
            "{} new, {} updated, {} removed, {} conflicts, {} orphaned; creatives: {} downloaded, {} already here",
            self.added,
            self.updated,
            self.removed,
            self.conflicts.len(),
            self.orphans.len(),
            self.creatives_downloaded,
            self.creatives_reused
        );
        if !self.creatives_missing.is_empty() {
            s.push_str(&format!(", {} missing (download again)", self.creatives_missing.len()));
        }
        s.push_str(&format!("; {:.1} s, {}", self.seconds, calls_text(self.calls)));
        s
    }
}

/// "1 call to Meta", "12 calls to Meta".
pub fn calls_text(n: u64) -> String {
    format!("{n} call{} to Meta", if n == 1 { "" } else { "s" })
}

fn effective_status_filter(kind: Kind) -> Value {
    let mut v = vec!["ACTIVE", "PAUSED", "ARCHIVED", "IN_PROCESS", "WITH_ISSUES"];
    if matches!(kind, Kind::AdSet | Kind::Ad) {
        v.push("CAMPAIGN_PAUSED");
    }
    if kind == Kind::Ad {
        v.extend(["ADSET_PAUSED", "PENDING_REVIEW", "DISAPPROVED", "PREAPPROVED", "PENDING_BILLING_INFO"]);
    }
    json!(v)
}

/// Fields for a light refetch (no nested creative content).
fn light_fields(kind: Kind) -> String {
    match kind {
        Kind::Ad => {
            let plain: Vec<&str> =
                Kind::Ad.fields().iter().filter(|f| f.fetch && f.key != "creative").map(|f| f.key).collect();
            format!("{},creative{{id}}", plain.join(","))
        }
        k => k.fetch_fields(),
    }
}

/// Ads come back with the full creative nested; keep only `{id}` on the ad and return
/// the creative separately.
fn split_ad(mut ad: Obj) -> (Obj, Option<Obj>) {
    let creative = ad.remove("creative");
    let mut out_creative = None;
    if let Some(Value::Object(c)) = creative
        && let Some(id) = c.get("id").cloned() {
            ad.insert("creative".into(), json!({ "id": id }));
            if c.len() > 1 {
                out_creative = Some(c);
            }
        }
    (ad, out_creative)
}

fn obj_id(o: &Obj) -> Option<String> {
    o.get("id").and_then(Value::as_str).map(str::to_string)
}

fn chunks<T: Clone>(v: &[T], n: usize) -> Vec<Vec<T>> {
    v.chunks(n).map(|c| c.to_vec()).collect()
}

fn filter_param(field: &str, ids: &[String]) -> (&'static str, String) {
    ("filtering", json!([{ "field": field, "operator": "IN", "value": ids }]).to_string())
}

/// Download one edge of the account, optionally limited to some campaigns.
fn fetch_edge(g: &Graph, act: &str, kind: Kind, opts: &PullOptions, limit: usize, tx: &Sender<String>) -> Result<Vec<Value>> {
    let mut p: Vec<(&str, String)> = vec![("fields", kind.fetch_fields())];
    if opts.include_archived {
        p.push(("effective_status", effective_status_filter(kind).to_string()));
    }
    let path = format!("{act}/{}", kind.edge());
    let label = kind.plural().to_lowercase();
    let mut out = Vec::new();
    if opts.campaigns.is_empty() || kind == Kind::Campaign {
        let _ = tx.send(format!("Downloading {label}…"));
        out = g
            .get_all(&path, &p, limit, &mut |n| {
                if n >= limit {
                    let _ = tx.send(format!("  … {n} {label}"));
                }
            })
            .map_err(|e| anyhow!("{label}: {e}"))?;
    } else {
        for ch in chunks(&opts.campaigns, 50) {
            let _ = tx.send(format!("Downloading {label} of {} campaign(s)…", ch.len()));
            let mut q = p.clone();
            q.push(filter_param("campaign.id", &ch));
            let mut part = g.get_all(&path, &q, limit, &mut |_| {}).map_err(|e| anyhow!("{label}: {e}"))?;
            out.append(&mut part);
        }
    }
    let _ = tx.send(format!("  {} {label}", out.len()));
    Ok(out)
}

/// The account's campaigns, or the picked ones: those through the account's edge, 50 per
/// call, and directly only what the edge does not return (an archived one, say).
fn fetch_campaigns(g: &Graph, act: &str, opts: &PullOptions, tx: &Sender<String>) -> Result<Vec<Value>> {
    if opts.campaigns.is_empty() {
        return fetch_edge(g, act, Kind::Campaign, opts, 200, tx);
    }
    let fields = Kind::Campaign.fetch_fields();
    let mut out = Vec::new();
    let mut got: HashSet<String> = HashSet::new();
    for ch in chunks(&opts.campaigns, 50) {
        let mut p = vec![("fields", fields.clone()), filter_param("id", &ch)];
        if opts.include_archived {
            p.push(("effective_status", effective_status_filter(Kind::Campaign).to_string()));
        }
        for v in g.get_all(&format!("{act}/campaigns"), &p, 50, &mut |_| {}).map_err(|e| anyhow!("campaigns: {e}"))? {
            got.extend(v.get("id").and_then(Value::as_str).map(str::to_string));
            out.push(v);
        }
    }
    for id in opts.campaigns.iter().filter(|id| !got.contains(id.as_str())) {
        let c = g.get(id, &[("fields", fields.clone())]).map_err(|e| anyhow!("campaign {id}: {e}"))?;
        out.push(c);
    }
    let _ = tx.send(format!("  {} campaigns", out.len()));
    Ok(out)
}

/// Run `work` on a helper thread while its log lines reach `log` as they happen.
fn with_live_log<T: Send>(log: &mut dyn FnMut(String), work: impl FnOnce(&Sender<String>) -> T + Send) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|s| {
        let h = s.spawn(move || work(&tx));
        for m in rx.iter() {
            log(m);
        }
        h.join().expect("download thread panicked")
    })
}

const CREATIVE_BATCH: usize = 50;
const CREATIVE_THREADS: usize = 4;

struct CreativeFetch {
    found: Vec<Obj>,
    missing: Vec<String>,
    /// Rate limit, bad token or cancel: the rest was not attempted.
    stopped: Option<GraphError>,
}

/// Download the content of the creatives in `wanted` (creative id, an ad that uses
/// it). The ads edge with `filtering id IN` returns 50 creatives per request; several
/// requests run at once. A batch Meta refuses is split in two and tried again, and only
/// what a batch of one misses is asked for directly.
fn fetch_creatives(g: &Graph, act: &str, opts: &PullOptions, wanted: &[(String, String)], tx: &Sender<String>) -> CreativeFetch {
    let batches: Vec<Vec<(String, String)>> = wanted.chunks(CREATIVE_BATCH).rev().map(|c| c.to_vec()).collect();
    let queue: Mutex<Vec<Vec<(String, String)>>> = Mutex::new(batches);
    let found: Mutex<Vec<Obj>> = Mutex::new(Vec::new());
    let stopped: Mutex<Option<GraphError>> = Mutex::new(None);
    let done = AtomicUsize::new(0);
    let total = wanted.len();
    let fields = format!("id,creative{{{}}}", creative_content_fields());
    let path = format!("{act}/ads");
    std::thread::scope(|s| {
        for _ in 0..CREATIVE_THREADS {
            s.spawn(|| {
                loop {
                    if stopped.lock().unwrap().is_some() {
                        break;
                    }
                    let Some(batch) = queue.lock().unwrap().pop() else { break };
                    let ad_ids: Vec<String> = batch.iter().map(|(_, a)| a.clone()).collect();
                    let mut params = vec![("fields", fields.clone()), filter_param("id", &ad_ids)];
                    if opts.include_archived {
                        params.push(("effective_status", effective_status_filter(Kind::Ad).to_string()));
                    }
                    let mut got: HashMap<String, Obj> = HashMap::new();
                    match g.get_all(&path, &params, CREATIVE_BATCH, &mut |_| {}) {
                        Ok(items) => {
                            for v in items {
                                if let Some(Value::Object(c)) = v.get("creative")
                                    && creative_has_content(c)
                                    && let Some(id) = obj_id(c)
                                {
                                    got.insert(id, c.clone());
                                }
                            }
                        }
                        Err(e) if e.is_fatal() => {
                            *stopped.lock().unwrap() = Some(e);
                            break;
                        }
                        // Halves rather than 50 calls of one: one bad item spoils a batch.
                        Err(_) if batch.len() > 1 => {
                            let (a, b) = batch.split_at(batch.len() / 2);
                            let mut q = queue.lock().unwrap();
                            q.push(b.to_vec());
                            q.push(a.to_vec());
                            continue;
                        }
                        Err(_) => {}
                    }
                    for (cid, _) in &batch {
                        if got.contains_key(cid) {
                            continue;
                        }
                        match g.get(cid, &[("fields", creative_content_fields())]) {
                            Ok(Value::Object(o)) => {
                                got.insert(cid.clone(), o);
                            }
                            Err(e) if e.is_fatal() => {
                                *stopped.lock().unwrap() = Some(e);
                                break;
                            }
                            _ => {}
                        }
                    }
                    let n = done.fetch_add(batch.len(), Ordering::SeqCst) + batch.len();
                    let _ = tx.send(format!("  … creatives {n}/{total}"));
                    found.lock().unwrap().extend(got.into_values());
                }
            });
        }
    });
    let found = found.into_inner().unwrap();
    let got: HashSet<String> = found.iter().filter_map(obj_id).collect();
    let missing = wanted.iter().filter(|(c, _)| !got.contains(c)).map(|(c, _)| c.clone()).collect();
    CreativeFetch { found, missing, stopped: stopped.into_inner().unwrap() }
}

pub fn pull(g: &Graph, ws: &mut Workspace, opts: &PullOptions, log: &mut dyn FnMut(String)) -> Result<PullReport> {
    let g = &g.counting();
    let started = Instant::now();
    let act = ws.account.id.clone();
    log(format!("Reading account {act}…"));
    // The business portfolio that owns it comes in the same call; should Meta refuse that
    // to this token, the download goes on without it (keeping the name stored before).
    let acc = match g.get(&act, &[("fields", "name,currency,timezone_name,business{name}".into())]) {
        Ok(acc) => {
            ws.account.business = crate::api::business_name(&acc);
            acc
        }
        Err(e) if crate::api::refused_fields(&e) => g.get(&act, &[("fields", "name,currency,timezone_name".into())]).map_err(|e| anyhow!("{e}"))?,
        Err(e) => return Err(anyhow!("{e}")),
    };
    ws.account.name = acc.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    ws.account.currency = acc.get("currency").and_then(Value::as_str).unwrap_or("").to_string();
    ws.account.timezone_name = acc.get("timezone_name").and_then(Value::as_str).unwrap_or("").to_string();
    ws.api_version = g.version.clone();

    // 1. Campaigns, ad sets and ads (light) at the same time.
    let (campaigns, adsets, ads) = with_live_log(log, |tx| {
        std::thread::scope(|s| {
            let c = s.spawn(|| fetch_campaigns(g, &act, opts, tx));
            let a = s.spawn(|| fetch_edge(g, &act, Kind::AdSet, opts, 200, tx));
            let d = s.spawn(|| fetch_edge(g, &act, Kind::Ad, opts, 500, tx));
            (c.join().unwrap(), a.join().unwrap(), d.join().unwrap())
        })
    });
    let (campaigns, adsets, ads) = (campaigns?, adsets?, ads?);

    // 2. Ads carry {id, name} of their creative; note one ad per creative.
    let mut ad_objs: Vec<Obj> = Vec::with_capacity(ads.len());
    let mut creative_refs: IndexMap<String, (String, Option<Value>)> = IndexMap::new();
    for v in ads {
        let Value::Object(mut o) = v else { continue };
        if let Some(Value::Object(c)) = o.remove("creative")
            && let Some(cid) = obj_id(&c)
        {
            o.insert("creative".into(), json!({ "id": cid }));
            let aid = obj_id(&o).unwrap_or_default();
            creative_refs.entry(cid).or_insert((aid, c.get("name").cloned()));
        }
        ad_objs.push(o);
    }

    // 3. Creative content, only for creatives not downloaded before (Meta never
    //    changes a creative's content, only its name).
    let wanted: Vec<(String, String)> = creative_refs
        .iter()
        .filter(|(cid, _)| {
            !ws.get(cid).is_some_and(|e| e.kind == Kind::Creative && e.base.as_ref().is_some_and(|b| creative_has_content(b)))
        })
        .map(|(cid, (aid, _))| (cid.clone(), aid.clone()))
        .collect();
    let mut rep = PullReport { creatives_reused: creative_refs.len() - wanted.len(), ..Default::default() };
    let fetched = if wanted.is_empty() {
        CreativeFetch { found: Vec::new(), missing: Vec::new(), stopped: None }
    } else {
        let already = if rep.creatives_reused > 0 { format!(" ({} already downloaded)", rep.creatives_reused) } else { String::new() };
        log(format!("Downloading {} creatives{already}…", wanted.len()));
        with_live_log(log, |tx| fetch_creatives(g, &act, opts, &wanted, tx))
    };
    rep.creatives_downloaded = fetched.found.len();
    rep.creatives_missing = fetched.missing.clone();
    if let Some(e) = &fetched.stopped {
        log(format!(
            "Stopped while downloading creatives ({e}). Everything else is saved; download again to fetch the {} missing creatives.",
            fetched.missing.len()
        ));
    }

    // 4. Merge.
    let mut seen: HashSet<String> = HashSet::new();
    for v in campaigns {
        if let Value::Object(o) = v {
            merge_remote(ws, Kind::Campaign, o, &mut rep, &mut seen);
        }
    }
    for v in adsets {
        if let Value::Object(o) = v {
            merge_remote(ws, Kind::AdSet, o, &mut rep, &mut seen);
        }
    }
    for o in ad_objs {
        merge_remote(ws, Kind::Ad, o, &mut rep, &mut seen);
    }
    for cr in fetched.found {
        merge_remote(ws, Kind::Creative, cr, &mut rep, &mut seen);
    }
    // Creatives already here: only the name can have changed.
    for (cid, (_, name)) in &creative_refs {
        seen.insert(cid.clone());
        let Some(name) = name else { continue };
        let Some(e) = ws.entities.get_mut(cid) else { continue };
        let Some(base) = e.base.as_ref() else { continue };
        if !values_equal(base.get("name"), Some(name)) {
            let local_untouched = values_equal(e.local.get("name"), base.get("name"));
            let shared = e.same_as_base();
            Arc::make_mut(e.base.as_mut().unwrap()).insert("name".into(), name.clone());
            if shared {
                e.local = e.base.clone().unwrap();
            } else if local_untouched {
                e.set("name", name.clone());
            }
            rep.updated += 1;
        }
    }

    // Entities in scope that the server no longer returned.
    let scope: Option<HashSet<String>> =
        if opts.campaigns.is_empty() { None } else { Some(opts.campaigns.iter().cloned().collect()) };
    let mut stale: Vec<String> = Vec::new();
    for e in ws.entities.values() {
        if e.is_new() || seen.contains(&e.id) || e.kind == Kind::Creative {
            continue;
        }
        let in_scope = match &scope {
            None => true,
            Some(s) => ws.campaign_of(e).is_some_and(|c| s.contains(c)),
        };
        if in_scope {
            stale.push(e.id.clone());
        }
    }
    for id in stale {
        let e = &ws.entities[&id];
        if e.is_modified() {
            rep.orphans.push(format!(
                "{} {} \"{}\" is no longer on the server (deleted or archived?); kept because it has local changes",
                e.kind,
                e.id,
                e.name()
            ));
        } else {
            ws.entities.shift_remove(&id);
            rep.removed += 1;
        }
    }
    // Creatives nobody references any more.
    let referenced: HashSet<String> = ws
        .of_kind(Kind::Ad)
        .flat_map(|a| {
            let mut v = Vec::new();
            if let Some(c) = a.creative_id() {
                v.push(c.to_string());
            }
            if let Some(c) = a.base_get("creative").and_then(|c| c.get("id")).and_then(Value::as_str) {
                v.push(c.to_string());
            }
            v
        })
        .collect();
    let unused: Vec<String> = ws
        .of_kind(Kind::Creative)
        .filter(|c| !c.is_modified() && !referenced.contains(&c.id) && !seen.contains(&c.id))
        .map(|c| c.id.clone())
        .collect();
    for id in unused {
        ws.entities.shift_remove(&id);
        rep.removed += 1;
    }

    // 5. Image URLs and page names for previews (only the ones not known yet).
    if fetched.stopped.is_none() {
        resolve_preview_assets(g, ws, log);
        // 6. Pixels, custom conversions and audiences (event activity is kept).
        log("Downloading pixels, conversions and audiences…".into());
        let old = std::mem::take(&mut ws.library);
        ws.library = crate::library::fetch_library(g, &act, log);
        ws.library.carry_over(old);
        for e in &ws.library.errors {
            log(format!("  could not read {e}"));
        }
    }

    ws.pulled_at = Some(now_string());
    ws.pull_options = opts.clone();
    rep.seconds = started.elapsed().as_secs_f64();
    rep.calls = g.op_calls();
    if let Some(u) = g.usage_of(&ws.account.id).or_else(|| g.last_usage()).filter(|u| u.pct >= 50) {
        log(format!("Meta reports this account at {}% of its API limit, on {}; it recovers over the next hour.", u.pct, u.counter));
    }
    Ok(rep)
}

/// Look up the URLs of images that creatives reference by hash, and page names.
/// Failures only mean fewer previews, so they are logged, not returned.
pub fn resolve_preview_assets(g: &Graph, ws: &mut Workspace, log: &mut dyn FnMut(String)) {
    let mut hashes: Vec<String> = ws
        .of_kind(Kind::Creative)
        .flat_map(|c| creative_image_hashes(&c.local))
        .filter(|h| !ws.images.contains_key(h))
        .collect();
    hashes.sort();
    hashes.dedup();
    if !hashes.is_empty() {
        log(format!("Looking up {} images for previews…", hashes.len()));
        let path = format!("{}/adimages", ws.account.id);
        for ch in chunks(&hashes, 50) {
            let params = vec![("hashes", json!(ch).to_string()), ("fields", "hash,url,permalink_url,width,height".into())];
            match g.get_all(&path, &params, 50, &mut |_| {}) {
                Ok(items) => {
                    for v in items {
                        let Some(h) = v.get("hash").and_then(Value::as_str) else { continue };
                        let st = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
                        let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
                        let info = ImageInfo { url: st("url"), permalink_url: st("permalink_url"), width: n("width"), height: n("height") };
                        ws.images.insert(h.to_string(), info);
                    }
                }
                Err(e) => {
                    log(format!("  image lookup failed ({e}); previews will fetch them when shown"));
                    break;
                }
            }
        }
    }
    let unknown = |ws: &Workspace| -> (Vec<String>, Vec<String>) {
        let mut pages: Vec<String> =
            ws.of_kind(Kind::Creative).filter_map(|c| creative_page_id(&c.local)).filter(|p| !ws.pages.contains_key(p)).collect();
        pages.sort();
        pages.dedup();
        let mut igs: Vec<String> =
            ws.of_kind(Kind::Creative).filter_map(|c| creative_instagram_id(&c.local)).filter(|i| !ws.instagram.contains_key(i)).collect();
        igs.sort();
        igs.dedup();
        (pages, igs)
    };
    // The pages the account advertises as bring their names, their Instagram accounts
    // and both profile pictures in one call; one by one only what is not among them.
    let (pages, igs) = unknown(ws);
    if !pages.is_empty() || !igs.is_empty() {
        match promote_pages(g, &ws.account.id) {
            Ok(list) => {
                learn_identities(ws, &list);
            }
            Err(e) if e.is_fatal() => return,
            Err(_) => {}
        }
    }
    let (pages, igs) = unknown(ws);
    for p in pages.into_iter().take(30) {
        match g.get(&p, &[("fields", "name".into())]) {
            Ok(v) => {
                let name = v.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
                ws.pages.insert(p, name);
            }
            Err(e) if e.is_fatal() => return,
            // Not readable with this token: remember that, so it is not asked again.
            Err(_) => {
                ws.pages.insert(p, String::new());
            }
        }
    }
    // The Instagram accounts the ads run with: their @username.
    for i in igs.into_iter().take(30) {
        match instagram_username(g, &i) {
            Ok(name) => {
                ws.instagram.insert(i, name);
            }
            Err(e) if e.is_fatal() => return,
            Err(_) => {
                ws.instagram.insert(i, String::new());
            }
        }
    }
}

/// A page an ad account can advertise as, with the Instagram account linked to it.
#[derive(Clone, Debug, Default)]
pub struct PromotePage {
    pub id: String,
    pub name: String,
    /// (id, @username) of the page's Instagram business account.
    pub instagram: Option<(String, String)>,
    /// Profile pictures' links (signed, they expire), "" when Meta did not give them.
    pub picture: String,
    pub instagram_picture: String,
}

/// The pages an ad account can advertise as (`act/promote_pages`), each with its
/// Instagram account and both profile pictures. If Meta refuses the pictures, the pages
/// come without them; if it refuses the Instagram field too, without that.
pub fn promote_pages(g: &Graph, account: &str) -> crate::api::GResult<Vec<PromotePage>> {
    let path = format!("{account}/promote_pages");
    let tries = [
        "id,name,picture.width(160).height(160){url},instagram_business_account{id,username,profile_picture_url}",
        "id,name,instagram_business_account{id,username}",
        "id,name",
    ];
    let mut rows = Vec::new();
    for (i, fields) in tries.iter().enumerate() {
        match g.get_all(&path, &[("fields", fields.to_string())], 100, &mut |_| {}) {
            Ok(r) => {
                rows = r;
                break;
            }
            Err(e) if e.is_fatal() || i + 1 == tries.len() => return Err(e),
            Err(_) => {}
        }
    }
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    Ok(rows
        .iter()
        .map(|r| {
            let ig = r.get("instagram_business_account");
            PromotePage {
                id: s(r, "id"),
                name: s(r, "name"),
                instagram: ig.map(|i| (s(i, "id"), s(i, "username"))).filter(|(id, _)| !id.is_empty()),
                picture: r.pointer("/picture/data/url").and_then(Value::as_str).unwrap_or_default().to_string(),
                instagram_picture: ig.map(|i| s(i, "profile_picture_url")).unwrap_or_default(),
            }
        })
        .filter(|p| !p.id.is_empty())
        .collect())
}

/// Keep the names and profile pictures of `pages` (and their Instagram accounts) in the
/// workspace. Returns whether anything was new.
pub fn learn_identities(ws: &mut Workspace, pages: &[PromotePage]) -> bool {
    let mut learned = false;
    let mut put = |map: &mut HashMap<String, String>, k: &str, v: &str| {
        if !v.is_empty() && map.get(k).map(String::as_str) != Some(v) {
            map.insert(k.to_string(), v.to_string());
            learned = true;
        }
    };
    for p in pages {
        put(&mut ws.pages, &p.id, &p.name);
        put(&mut ws.avatars, &p.id, &p.picture);
        if let Some((i, u)) = &p.instagram {
            put(&mut ws.instagram, i, u);
            put(&mut ws.avatars, i, &p.instagram_picture);
        }
    }
    learned
}

/// The @username of an Instagram account (`GET /{id}?fields=username`).
pub fn instagram_username(g: &Graph, id: &str) -> crate::api::GResult<String> {
    let v = g.get(id, &[("fields", "username".into())])?;
    Ok(v.get("username").and_then(Value::as_str).unwrap_or_default().to_string())
}

/// Ad formats offered for Meta's own preview: (label, `ad_format`).
pub const PREVIEW_FORMATS: &[(&str, &str)] = &[
    ("Facebook feed", "MOBILE_FEED_STANDARD"),
    ("Instagram feed", "INSTAGRAM_STANDARD"),
    ("Instagram Stories", "INSTAGRAM_STORY"),
    ("Instagram Reels", "INSTAGRAM_REELS"),
];

/// The Graph GET that renders Meta's preview of an ad or creative. Creatives that
/// were edited (or are new) are previewed from the local version with
/// `generatepreviews`, so the preview shows the change before it is pushed.
pub fn preview_request(ws: &Workspace, id: &str, format: &str) -> Result<(String, Vec<(&'static str, String)>)> {
    let e = ws.get(id).ok_or_else(|| anyhow!("{id} is not in the workspace"))?;
    let cr = match e.kind {
        Kind::Creative => e,
        Kind::Ad => e.creative_id().and_then(|c| ws.get(c)).ok_or_else(|| anyhow!("this ad has no creative in the workspace"))?,
        _ => return Err(anyhow!("previews exist for ads and creatives")),
    };
    let fmt = ("ad_format", format.to_string());
    if !cr.is_new() && !cr.is_modified() {
        if e.kind == Kind::Ad && !e.is_new() && !e.field_changed("creative") {
            return Ok((format!("{}/previews", e.id), vec![fmt]));
        }
        return Ok((format!("{}/previews", cr.id), vec![fmt]));
    }
    let mut spec = create_params(ws, cr);
    spec.remove("name");
    Ok((format!("{}/generatepreviews", ws.account.id), vec![fmt, ("creative", Value::Object(spec).to_string())]))
}

/// The page address inside the `<iframe>` Meta returns for a preview.
pub fn preview_iframe_url(resp: &Value) -> Option<String> {
    let body = resp.pointer("/data/0/body")?.as_str()?;
    let start = body.find("src=\"")? + 5;
    let end = body[start..].find('"')? + start;
    Some(body[start..end].replace("&amp;", "&"))
}

/// Three-way merge of a server object into the workspace: fields the user changed
/// locally keep the local value; everything else takes the server value.
fn merge_remote(ws: &mut Workspace, kind: Kind, remote: Obj, rep: &mut PullReport, seen: &mut HashSet<String>) {
    let Some(id) = obj_id(&remote) else { return };
    seen.insert(id.clone());
    match ws.entities.get_mut(&id) {
        None => {
            ws.entities.insert(id.clone(), Entity::from_server(kind, id, remote));
            rep.added += 1;
        }
        Some(e) => {
            let old_base: Arc<Obj> = e.base.clone().unwrap_or_default();
            // Unedited entities simply take the server copy (shared, no comparisons).
            if e.same_as_base() {
                let same = kind.fields().iter().all(|f| values_equal(old_base.get(f.key), remote.get(f.key)));
                if !same {
                    rep.updated += 1;
                }
                e.kind = kind;
                let b = Arc::new(remote);
                e.base = Some(b.clone());
                e.local = b;
                return;
            }
            let mut kept_local = false;
            let mut new_local = remote.clone();
            for spec in kind.fields().iter().filter(|f| f.is_tracked()) {
                let k = spec.key;
                let lv = e.local.get(k);
                let bv = old_base.get(k);
                let rv = remote.get(k);
                if !field_equal(spec, lv, bv) {
                    kept_local = true;
                    if !field_equal(spec, rv, bv) && !field_equal(spec, rv, lv) {
                        rep.conflicts.push(format!(
                            "{} {} \"{}\": {} changed on the server ({}) and locally ({}); kept yours",
                            kind,
                            id,
                            e.name(),
                            k,
                            short_value(rv, 40),
                            short_value(lv, 40)
                        ));
                    }
                    match lv {
                        Some(v) => {
                            let mut v = v.clone();
                            // Keep the user's edit but with the server's fresh thumbnail links.
                            if let Some(rv) = rv {
                                let mut fresh = HashMap::new();
                                collect_thumbnails(rv, &mut fresh);
                                if !fresh.is_empty() {
                                    patch_thumbnails(&mut v, &fresh);
                                }
                            }
                            new_local.insert(k.to_string(), v);
                        }
                        None => {
                            new_local.remove(k);
                        }
                    }
                }
            }
            let same = kind.fields().iter().all(|f| values_equal(old_base.get(f.key), remote.get(f.key)));
            if !same {
                rep.updated += 1;
            }
            e.kind = kind;
            let b = Arc::new(remote);
            e.local = if kept_local { Arc::new(new_local) } else { b.clone() };
            e.base = Some(b);
            e.reshare();
        }
    }
}

// ---------------------------------------------------------------------------
// Plan
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Create,
    Update,
    Delete,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Create => "create",
            Action::Update => "update",
            Action::Delete => "delete",
        }
    }
}

#[derive(Clone, Debug)]
pub struct FieldDiff {
    pub key: &'static str,
    pub old: Option<Value>,
    pub new: Option<Value>,
}

#[derive(Clone, Debug)]
pub struct Op {
    pub kind: Kind,
    pub id: String,
    pub name: String,
    pub action: Action,
    pub params: Obj,
    pub diffs: Vec<FieldDiff>,
}

impl Op {
    pub fn title(&self) -> String {
        format!("{} {} \"{}\" ({})", self.action.label(), self.kind.label().to_lowercase(), self.name, self.id)
    }

    /// Temporary ids this operation needs to exist on the server first.
    pub fn temp_refs(&self) -> Vec<String> {
        let mut v = Vec::new();
        for k in ["campaign_id", "adset_id"] {
            if let Some(s) = self.params.get(k).and_then(Value::as_str)
                && is_temp_id(s) {
                    v.push(s.to_string());
                }
        }
        if let Some(s) = self.creative_ref()
            && is_temp_id(s) {
                v.push(s.to_string());
            }
        v
    }

    /// The creative an ad's operation points at.
    fn creative_ref(&self) -> Option<&str> {
        self.params.get("creative").and_then(|c| c.get("creative_id")).and_then(Value::as_str)
    }
}

/// New creatives that go inside their ad's create call instead of being created first:
/// made for exactly one ad (deleted ones count), and that ad is created in the same run.
/// Meta takes the creative's spec in the ad's `creative`, so that is one write instead
/// of two. Returns creative id → ad id.
fn inline_creatives(ws: &Workspace, ops: &[Op]) -> HashMap<String, String> {
    let new_ads: HashMap<&str, &Op> =
        ops.iter().filter(|o| o.kind == Kind::Ad && o.action == Action::Create).map(|o| (o.id.as_str(), o)).collect();
    let mut out = HashMap::new();
    for op in ops.iter().filter(|o| o.kind == Kind::Creative && o.action == Action::Create) {
        let mut users = ws.of_kind(Kind::Ad).filter(|a| a.creative_id() == Some(op.id.as_str()));
        if let (Some(ad), None) = (users.next(), users.next())
            && new_ads.get(ad.id.as_str()).is_some_and(|a| a.creative_ref() == Some(op.id.as_str()))
        {
            out.insert(op.id.clone(), ad.id.clone());
        }
    }
    out
}

/// An ad's parameters with the new creative made for it inside: `creative` takes the
/// creative's spec, with fresh thumbnail links, and (`read_back`) Meta is asked for the
/// creative's id in the same call.
fn with_inline_creative(g: &Graph, ws: &Workspace, op: &Op, creative: Option<&Op>, read_back: bool) -> Obj {
    let mut params = op.params.clone();
    if let Some(cop) = creative {
        let mut spec = cop.params.clone();
        refresh_creative_thumbnails(g, ws, cop, &mut spec);
        params.insert("creative".into(), Value::Object(spec));
        if read_back {
            params.insert("fields".into(), json!("id,creative{id}"));
        }
    }
    params
}

/// After an ad was created with its new creative inside: the creative takes the id Meta
/// gave it (asked back with the call, else read from the ad).
fn settle_inline_creative(
    g: &Graph,
    ws: &mut Workspace,
    cop: &Op,
    ad_id: &str,
    resp: &Value,
    idmap: &mut HashMap<String, String>,
    touched: &mut Vec<(Kind, String)>,
) -> Outcome {
    let id_in = |v: &Value| v.pointer("/creative/id").and_then(Value::as_str).map(str::to_string);
    let cid = id_in(resp).or_else(|| g.get(ad_id, &[("fields", "creative{id}".into())]).ok().as_ref().and_then(id_in));
    match cid {
        Some(cid) => {
            idmap.insert(cop.id.clone(), cid.clone());
            ws.rename(&cop.id, &cid);
            if let Some(e) = ws.get_mut(&cid) {
                e.base = Some(e.local.clone());
                e.error = None;
            }
            touched.push((Kind::Creative, cid.clone()));
            Outcome::Done(Some(cid))
        }
        None => {
            // It exists on Meta, inside the ad; the next download brings it.
            ws.entities.shift_remove(&cop.id);
            Outcome::Done(None)
        }
    }
}

/// Turn edits to an existing creative's content into a new creative: the original
/// stays as it is on the server, a copy with the edits is created, and every ad that
/// used the original switches to the copy.
pub fn normalize_creative_forks(ws: &mut Workspace) -> Vec<String> {
    let mut notes = Vec::new();
    let forks: Vec<String> = ws
        .of_kind(Kind::Creative)
        .filter(|c| !c.is_new() && c.changed_keys().iter().any(|k| CREATIVE_CONTENT_KEYS.contains(k)))
        .map(|c| c.id.clone())
        .collect();
    for orig_id in forks {
        let new_id = ws.temp_id();
        let orig = ws.entities.get_mut(&orig_id).unwrap();
        let mut local: Obj = (*orig.local).clone();
        for k in ["id", "effective_object_story_id", "status"] {
            local.remove(k);
        }
        local.insert(SOURCE_CREATIVE.into(), json!(orig_id));
        // The original keeps only a name change, if any.
        for k in CREATIVE_CONTENT_KEYS {
            orig.revert_field(k);
        }
        let name = orig.name().to_string();
        let idx = ws.entities.get_index_of(&orig_id).unwrap();
        ws.entities.shift_insert(
            idx + 1,
            new_id.clone(),
            Entity::new_local(Kind::Creative, new_id.clone(), local),
        );
        let mut n = 0;
        let ad_ids: Vec<String> =
            ws.of_kind(Kind::Ad).filter(|a| a.creative_id() == Some(orig_id.as_str())).map(|a| a.id.clone()).collect();
        for aid in ad_ids {
            ws.get_mut(&aid).unwrap().set("creative", json!({ "id": new_id }));
            n += 1;
        }
        notes.push(format!(
            "Creative {orig_id} \"{name}\" content changed: it will be created as a new creative ({new_id}) and {n} ad(s) will switch to it"
        ));
    }
    notes
}

fn sanitize_targeting(v: &Value) -> Value {
    let mut t = v.clone();
    if let Value::Object(o) = &mut t {
        // custom audiences only accept {"id"}; the name that comes back is read-only.
        for k in ["custom_audiences", "excluded_custom_audiences"] {
            if let Some(Value::Array(list)) = o.get_mut(k) {
                for item in list.iter_mut() {
                    if let Some(id) = item.get("id").cloned() {
                        *item = json!({ "id": id });
                    }
                }
            }
        }
    }
    t
}

fn sanitize_creative_params(p: &mut Obj) {
    // Labels go by name on create (Meta assigns their ids); texts left empty stay out.
    if let Some(afs) = p.get_mut("asset_feed_spec") {
        crate::media::clean_for_create(afs);
    }
    // `standard_enhancements` is still returned for old creatives but refused on create.
    if let Some(Value::Object(dof)) = p.get_mut("degrees_of_freedom_spec")
        && let Some(Value::Object(cfs)) = dof.get_mut("creative_features_spec") {
            cfs.remove("standard_enhancements");
        }
    if let Some(Value::Object(oss)) = p.get_mut("object_story_spec")
        && let Some(Value::Object(vd)) = oss.get_mut("video_data")
            && vd.contains_key("image_hash") && vd.contains_key("image_url") {
                vd.remove("image_url");
            }
}

fn encode_param(kind: Kind, key: &str, v: &Value) -> Value {
    match (kind, key) {
        (Kind::Ad, "creative") => match v.get("id") {
            Some(id) => json!({ "creative_id": id }),
            None => v.clone(),
        },
        (Kind::AdSet, "targeting") => sanitize_targeting(v),
        _ => v.clone(),
    }
}

fn create_params(ws: &Workspace, e: &Entity) -> Obj {
    let mut p = Obj::new();
    for spec in e.kind.fields().iter().filter(|f| f.create) {
        if let Some(v) = e.get(spec.key) {
            if v.as_str().is_some_and(str::is_empty) {
                continue;
            }
            // Meta returns "0" for budgets that are not in use; sending it back fails.
            if spec.ty == FieldType::Money && money_is_zero(Some(v)) {
                continue;
            }
            p.insert(spec.key.to_string(), encode_param(e.kind, spec.key, v));
        }
    }
    match e.kind {
        Kind::Campaign => {
            p.entry("special_ad_categories").or_insert(json!([]));
            let has_budget = p.contains_key("daily_budget") || p.contains_key("lifetime_budget");
            if !has_budget {
                p.entry("is_adset_budget_sharing_enabled").or_insert(json!(false));
            } else {
                p.remove("is_adset_budget_sharing_enabled");
            }
        }
        Kind::Creative => {
            sanitize_creative_params(&mut p);
            // The top-level page/Instagram ids belong to "use existing post" creatives;
            // with a story spec they are already inside it.
            if p.contains_key("object_story_spec") && !p.contains_key("source_instagram_media_id") {
                p.remove("instagram_user_id");
                p.remove("object_id");
            }
        }
        Kind::AdSet => {
            // Under a campaign budget the ad set must not carry its own budget.
            let cbo = e.parent_id().and_then(|c| ws.get(c)).is_some_and(|c| {
                !money_is_zero(c.get("daily_budget")) || !money_is_zero(c.get("lifetime_budget"))
            });
            if cbo {
                p.remove("daily_budget");
                p.remove("lifetime_budget");
            }
        }
        Kind::Ad => {}
    }
    p
}

fn descendant_set(ws: &Workspace, ids: &[String]) -> HashSet<String> {
    ids.iter().flat_map(|id| ws.descendants(id)).collect()
}

/// Every pending change as an API operation, in an order that respects dependencies
/// (campaigns, ad sets, creatives, ads).
pub fn plan(ws: &Workspace) -> Vec<Op> {
    let deleted: Vec<String> =
        ws.entities.values().filter(|e| !e.is_new() && e.is_deleted() && e.field_changed("status")).map(|e| e.id.clone()).collect();
    let under_deleted = descendant_set(ws, &deleted);

    let mut ops = Vec::new();
    for kind in [Kind::Campaign, Kind::AdSet, Kind::Creative, Kind::Ad] {
        for e in ws.of_kind(kind) {
            if under_deleted.contains(&e.id) {
                continue;
            }
            if e.is_new() {
                if e.is_deleted() {
                    continue;
                }
                let params = create_params(ws, e);
                let diffs = params
                    .iter()
                    .filter_map(|(k, _)| {
                        let spec = kind.field(k)?;
                        Some(FieldDiff { key: spec.key, old: None, new: e.get(k).cloned() })
                    })
                    .collect();
                ops.push(Op { kind, id: e.id.clone(), name: e.name().to_string(), action: Action::Create, params, diffs });
                continue;
            }
            let keys = e.changed_keys();
            if keys.is_empty() {
                continue;
            }
            if e.is_deleted() && keys.contains(&"status") {
                let mut params = Obj::new();
                params.insert("status".into(), json!("DELETED"));
                ops.push(Op {
                    kind,
                    id: e.id.clone(),
                    name: e.name().to_string(),
                    action: Action::Delete,
                    params,
                    diffs: vec![FieldDiff { key: "status", old: e.base_get("status").cloned(), new: Some(json!("DELETED")) }],
                });
                continue;
            }
            let mut params = Obj::new();
            let mut diffs = Vec::new();
            for k in keys {
                let new = e.get(k).cloned();
                let enc = match &new {
                    Some(v) => encode_param(kind, k, v),
                    None => Value::String(String::new()),
                };
                params.insert(k.to_string(), enc);
                diffs.push(FieldDiff { key: k, old: e.base_get(k).cloned(), new });
            }
            ops.push(Op { kind, id: e.id.clone(), name: e.name().to_string(), action: Action::Update, params, diffs });
        }
    }
    ops
}

/// The operations of `ids` and the ones they need first (the new campaign of a new ad
/// set, the new creative an ad switches to), in the plan's order.
pub fn only_with_needs(mut ops: Vec<Op>, ids: &HashSet<String>) -> Vec<Op> {
    let mut keep = ids.clone();
    loop {
        let more: Vec<String> =
            ops.iter().filter(|op| keep.contains(&op.id)).flat_map(Op::temp_refs).filter(|r| !keep.contains(r)).collect();
        if more.is_empty() {
            break;
        }
        keep.extend(more);
    }
    ops.retain(|op| keep.contains(&op.id));
    ops
}

// ---------------------------------------------------------------------------
// Check and push
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Outcome {
    /// Done; carries the new id for creates.
    Done(Option<String>),
    Failed(String),
    Skipped(String),
    Conflict(String),
}

impl Outcome {
    pub fn is_ok(&self) -> bool {
        matches!(self, Outcome::Done(_))
    }

    pub fn label(&self) -> String {
        match self {
            Outcome::Done(Some(id)) => format!("ok → {id}"),
            Outcome::Done(None) => "ok".into(),
            Outcome::Failed(m) => format!("FAILED: {m}"),
            Outcome::Skipped(m) => format!("skipped: {m}"),
            Outcome::Conflict(m) => format!("CONFLICT: {m}"),
        }
    }
}

#[derive(Debug, Default)]
pub struct RunReport {
    pub results: Vec<(Op, Outcome)>,
    pub notes: Vec<String>,
    /// Set when the run stopped early (rate limit, expired token).
    pub stopped: Option<String>,
    /// Calls sent to Meta (writes count three times a read against the account's limit).
    pub calls: u64,
}

impl RunReport {
    pub fn count(&self, f: impl Fn(&Outcome) -> bool) -> usize {
        self.results.iter().filter(|(_, o)| f(o)).count()
    }

    pub fn summary(&self) -> String {
        let ok = self.count(|o| matches!(o, Outcome::Done(_)));
        let failed = self.count(|o| matches!(o, Outcome::Failed(_)));
        let skipped = self.count(|o| matches!(o, Outcome::Skipped(_)));
        let conflicts = self.count(|o| matches!(o, Outcome::Conflict(_)));
        let mut s = format!("{ok} ok, {failed} failed, {conflicts} conflicts, {skipped} skipped");
        if self.calls > 0 {
            s.push_str(&format!("; {}", calls_text(self.calls)));
        }
        if let Some(why) = &self.stopped {
            s.push_str(&format!(" — stopped early: {why}"));
        }
        s
    }
}

fn op_path(ws: &Workspace, op: &Op) -> String {
    match op.action {
        Action::Create => format!("{}/{}", ws.account.id, op.kind.edge()),
        _ => op.id.clone(),
    }
}

fn resolve_params(params: &Obj, idmap: &HashMap<String, String>) -> Result<Obj, String> {
    let mut p = params.clone();
    for k in ["campaign_id", "adset_id"] {
        if let Some(s) = p.get(k).and_then(Value::as_str).map(str::to_string)
            && is_temp_id(&s) {
                match idmap.get(&s) {
                    Some(real) => {
                        p.insert(k.into(), json!(real));
                    }
                    None => return Err(s),
                }
            }
    }
    if let Some(s) = p.get("creative").and_then(|c| c.get("creative_id")).and_then(Value::as_str).map(str::to_string)
        && is_temp_id(&s) {
            match idmap.get(&s) {
                Some(real) => {
                    p.insert("creative".into(), json!({ "creative_id": real }));
                }
                None => return Err(s),
            }
        }
    Ok(p)
}

/// A thumbnail link that works for at least this long is sent as it is.
const THUMBNAIL_MARGIN_SECS: i64 = 24 * 3600;

/// Before creating a copy of a creative, take fresh thumbnail links from the creative
/// it was copied from (the stored links are signed and expire after a few days).
fn refresh_creative_thumbnails(g: &Graph, ws: &Workspace, op: &Op, params: &mut Obj) {
    if op.kind != Kind::Creative || op.action != Action::Create {
        return;
    }
    // Only links about to expire need new ones: Meta's signed links say when they end
    // (`oe`). A creative without any (its images go by hash) needs nothing.
    let mut links = HashMap::new();
    for k in ["object_story_spec", "asset_feed_spec"] {
        if let Some(v) = params.get(k) {
            collect_thumbnails(v, &mut links);
        }
    }
    if links.values().all(|u| cdn_link_lasts(u, THUMBNAIL_MARGIN_SECS)) {
        return;
    }
    let mut fresh = HashMap::new();
    if let Some(src) = ws.get(&op.id).and_then(|e| e.local.get(SOURCE_CREATIVE)).and_then(Value::as_str) {
        let src = ws.get(src).map(|e| e.id.as_str()).unwrap_or(src);
        if !is_temp_id(src)
            && let Ok(fresh_src) = g.get(src, &[("fields", "object_story_spec,asset_feed_spec".into())])
        {
            collect_thumbnails(&fresh_src, &mut fresh);
        }
    }
    // Videos put in from elsewhere (a new ad's media): the video's own cover image.
    for vid in crate::media::video_ids(params) {
        if fresh.contains_key(&format!("{vid}|thumbnail_url")) || fresh.contains_key(&format!("{vid}|image_url")) {
            continue;
        }
        if let Some(u) = video_cover(g, &vid) {
            fresh.insert(format!("{vid}|thumbnail_url"), u.clone());
            fresh.insert(format!("{vid}|image_url"), u);
        }
    }
    if fresh.is_empty() {
        return;
    }
    for k in ["object_story_spec", "asset_feed_spec"] {
        if let Some(v) = params.get_mut(k) {
            patch_thumbnails(v, &fresh);
        }
    }
}

/// A video's cover image: Meta's preferred thumbnail, else the widest, else its picture.
fn video_cover(g: &Graph, video_id: &str) -> Option<String> {
    let v = g.get(video_id, &[("fields", "picture,thumbnails{uri,is_preferred,width}".into())]).ok()?;
    let mut thumbs: Vec<(bool, u64, String)> = v
        .pointer("/thumbnails/data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some((
                t.get("is_preferred").and_then(Value::as_bool).unwrap_or(false),
                t.get("width").and_then(Value::as_u64).unwrap_or(0),
                t.get("uri").and_then(Value::as_str)?.to_string(),
            ))
        })
        .collect();
    thumbs.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    thumbs.into_iter().next().map(|t| t.2).or_else(|| v.get("picture").and_then(Value::as_str).map(str::to_string))
}

/// One read of an account's media library.
pub struct MediaLibrary {
    /// Videos, then images, newest first.
    pub items: Vec<crate::media::LibItem>,
    /// Links and sizes of the images, by hash, for the previews.
    pub images: Vec<(String, ImageInfo)>,
}

/// The account's newest images and videos (`act/adimages`, `act/advideos`, 100 of each),
/// for the media picker, and what the previews need to know about the images.
pub fn media_library(g: &Graph, account: &str) -> crate::api::GResult<MediaLibrary> {
    let page = |edge: &str, fields: &str| -> crate::api::GResult<Vec<Value>> {
        let v = g.get(&format!("{account}/{edge}"), &[("fields", fields.into()), ("limit", "100".into())])?;
        Ok(v.get("data").and_then(Value::as_array).cloned().unwrap_or_default())
    };
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let n = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0) as u32;
    let mut items = Vec::new();
    let mut infos = Vec::new();
    for v in page("advideos", "id,title,picture")? {
        let id = s(&v, "id");
        if !id.is_empty() {
            let name = s(&v, "title");
            items.push(crate::media::LibItem {
                media: crate::media::MediaRef::Video { id: id.clone(), thumbnail: s(&v, "picture") },
                name: if name.is_empty() { format!("Video {id}") } else { name },
                width: 0,
                height: 0,
            });
        }
    }
    for v in page("adimages", "hash,name,width,height,url,permalink_url")? {
        let hash = s(&v, "hash");
        if hash.is_empty() {
            continue;
        }
        let (width, height) = (n(&v, "width"), n(&v, "height"));
        infos.push((hash.clone(), ImageInfo { url: s(&v, "url"), permalink_url: s(&v, "permalink_url"), width, height }));
        let name = s(&v, "name");
        items.push(crate::media::LibItem {
            media: crate::media::MediaRef::Image { hash },
            name: if name.is_empty() { "Image".into() } else { name },
            width,
            height,
        });
    }
    Ok(MediaLibrary { items, images: infos })
}

fn pause(delay_ms: u64) {
    if delay_ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
    }
}

/// Validate every change (with `only`: those items' changes and what they need) with
/// `execution_options=["validate_only"]`: Meta runs all its checks and applies nothing.
/// Changes that depend on entities not created yet cannot be validated.
pub fn check(g: &Graph, ws: &Workspace, delay_ms: u64, only: Option<&HashSet<String>>, log: &mut dyn FnMut(String)) -> RunReport {
    let g = &g.counting();
    let mut ws = ws.clone();
    let mut rep = RunReport { notes: normalize_creative_forks(&mut ws), ..Default::default() };
    let mut ops = plan(&ws);
    if let Some(only) = only {
        ops = only_with_needs(ops, only);
    }
    // A new ad and the creative made for it are checked in one call, as they are pushed.
    // Validating creates nothing, so an ad that also needs a new ad set is skipped: its
    // creative is then checked by itself.
    let mut inline = inline_creatives(&ws, &ops);
    inline.retain(|cid, aid| ops.iter().find(|o| &o.id == aid).is_some_and(|o| o.temp_refs().iter().all(|r| r == cid)));
    let mut deferred: HashMap<String, Op> = HashMap::new();
    let total = ops.len();
    for (i, op) in ops.into_iter().enumerate() {
        if inline.contains_key(&op.id) {
            deferred.insert(op.id.clone(), op);
            continue;
        }
        let carried = op.creative_ref().and_then(|t| deferred.remove(t));
        if rep.stopped.is_some() {
            if let Some(cop) = carried {
                rep.results.push((cop, Outcome::Skipped("run stopped".into())));
            }
            rep.results.push((op, Outcome::Skipped("run stopped".into())));
            continue;
        }
        let params = with_inline_creative(g, &ws, &op, carried.as_ref(), false);
        let outcome = match resolve_params(&params, &HashMap::new()) {
            Err(dep) => Outcome::Skipped(format!("needs {} to be created first", ws.display_name(&dep))),
            Ok(mut p) => {
                refresh_creative_thumbnails(g, &ws, &op, &mut p);
                p.insert("execution_options".into(), json!(["validate_only"]));
                let r = g.post(&op_path(&ws, &op), &p);
                pause(delay_ms);
                match r {
                    Ok(_) => Outcome::Done(None),
                    Err(e) => {
                        if e.is_fatal() {
                            rep.stopped = Some(e.to_string());
                        }
                        Outcome::Failed(e.to_string())
                    }
                }
            }
        };
        if let Some(cop) = carried {
            log(format!("[{}/{}] check {} (with its ad): {}", i + 1, total, cop.title(), outcome.label()));
            rep.results.push((cop, outcome.clone()));
        }
        log(format!("[{}/{}] check {}: {}", i + 1, total, op.title(), outcome.label()));
        rep.results.push((op, outcome));
    }
    rep.calls = g.op_calls();
    rep
}

/// Fetch current server values for existing entities (conflict check and refresh).
fn fetch_remote(g: &Graph, ws: &Workspace, kind: Kind, ids: &[String]) -> Result<HashMap<String, Obj>, GraphError> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let fields = light_fields(kind);
    if kind == Kind::Creative {
        // Through an ad that uses each one, 50 per call, as a download does
        // (`creative_content_fields` are the light fields of a creative); a creative no
        // ad on Meta uses is asked for directly.
        // The ads edge answers with the creative an ad has on Meta (its base), so that
        // ad is the one to ask through; one that only points at it here is the next best.
        let on_meta = |a: &Entity, id: &str| a.base_get("creative").and_then(|c| c.get("id")).and_then(Value::as_str) == Some(id);
        let mut wanted = Vec::new();
        let mut alone = Vec::new();
        for id in ids {
            let ads = || ws.of_kind(Kind::Ad).filter(|a| !a.is_new());
            match ads().find(|a| on_meta(a, id)).or_else(|| ads().find(|a| a.creative_id() == Some(id.as_str()))) {
                Some(ad) => wanted.push((id.clone(), ad.id.clone())),
                None => alone.push(id.clone()),
            }
        }
        if !wanted.is_empty() {
            let (tx, _ignored) = mpsc::channel();
            let opts = PullOptions { include_archived: true, ..Default::default() };
            let got = fetch_creatives(g, &ws.account.id, &opts, &wanted, &tx);
            if let Some(e) = got.stopped {
                return Err(e);
            }
            out.extend(got.found.into_iter().filter_map(|o| Some((obj_id(&o)?, o))));
        }
        for id in alone {
            if let Value::Object(o) = g.get(&id, &[("fields", fields.clone())])? {
                out.insert(id, o);
            }
        }
        return Ok(out);
    }
    for ch in chunks(ids, 50) {
        let params = vec![
            ("fields", fields.clone()),
            filter_param("id", &ch),
            ("effective_status", effective_status_filter(kind).to_string()),
        ];
        let items = g.get_all(&format!("{}/{}", ws.account.id, kind.edge()), &params, 100, &mut |_| {})?;
        for v in items {
            if let Value::Object(o) = v {
                let o = if kind == Kind::Ad { split_ad(o).0 } else { o };
                if let Some(id) = obj_id(&o) {
                    out.insert(id, o);
                }
            }
        }
    }
    // Anything the edge did not return (e.g. archived): ask the node directly.
    for id in ids {
        if !out.contains_key(id) {
            match g.get(id, &[("fields", fields.clone())]) {
                Ok(Value::Object(o)) => {
                    let o = if kind == Kind::Ad { split_ad(o).0 } else { o };
                    out.insert(id.clone(), o);
                }
                Ok(_) => {}
                Err(e) if e.is_fatal() => return Err(e),
                Err(_) => {}
            }
        }
    }
    Ok(out)
}

#[derive(Clone, Debug, Default)]
pub struct PushOptions {
    /// Push even when the server changed the same fields since the last pull.
    pub force: bool,
    /// Pause between writes, in milliseconds.
    pub delay_ms: u64,
    /// Only push changes to these entity ids, and what they need created first (see
    /// `only_with_needs`).
    pub only: Option<HashSet<String>>,
}

/// Upload pending changes. The workspace is saved after every successful write, so an
/// interrupted push can simply be run again. `save` may bring changes another program
/// saved meanwhile into `ws` (see `model::save_merging`); the push goes on with them.
pub fn push(
    g: &Graph,
    ws: &mut Workspace,
    opts: &PushOptions,
    save: &mut dyn FnMut(&mut Workspace),
    log: &mut dyn FnMut(String),
) -> Result<RunReport> {
    let g = &g.counting();
    let mut rep = RunReport { notes: normalize_creative_forks(ws), ..Default::default() };
    for n in &rep.notes {
        log(n.clone());
    }
    if !rep.notes.is_empty() {
        save(ws);
    }
    let mut ops = plan(ws);
    if let Some(only) = &opts.only {
        ops = only_with_needs(ops, only);
    }
    if ops.is_empty() {
        log("Nothing to push.".into());
        return Ok(rep);
    }

    // 1. Conflict check: did someone change the same fields on the server since the pull?
    let mut conflicts: HashMap<String, String> = HashMap::new();
    if !opts.force {
        log("Checking the server for changes made since the last download…".into());
        for kind in [Kind::Campaign, Kind::AdSet, Kind::Ad, Kind::Creative] {
            let ids: Vec<String> = ops
                .iter()
                .filter(|o| o.kind == kind && o.action != Action::Create)
                .map(|o| o.id.clone())
                .collect();
            let remote = fetch_remote(g, ws, kind, &ids).map_err(|e| {
                anyhow!("could not check for conflicts ({e}); try again later or push with --force")
            })?;
            for op in ops.iter().filter(|o| o.kind == kind && o.action != Action::Create) {
                let e = &ws.entities[&op.id];
                match remote.get(&op.id) {
                    None => {
                        conflicts.insert(op.id.clone(), "not found on the server (deleted?)".into());
                    }
                    Some(r) => {
                        let mut what = Vec::new();
                        for d in &op.diffs {
                            if !values_equal(r.get(d.key), e.base_get(d.key)) {
                                what.push(format!(
                                    "{} is now {} on the server (was {})",
                                    d.key,
                                    short_value(r.get(d.key), 40),
                                    short_value(e.base_get(d.key), 40)
                                ));
                            }
                        }
                        if !what.is_empty() {
                            conflicts.insert(op.id.clone(), what.join("; "));
                        }
                    }
                }
            }
        }
    }

    // 2. Execute in order. A new creative made for one new ad goes inside that ad's
    //    create call (`inline_creatives`): it waits here for its ad.
    let inline = inline_creatives(ws, &ops);
    let mut deferred: HashMap<String, Op> = HashMap::new();
    let mut idmap: HashMap<String, String> = HashMap::new();
    let mut touched: Vec<(Kind, String)> = Vec::new();
    let total = ops.len();
    for (i, op) in ops.into_iter().enumerate() {
        let n = i + 1;
        if inline.contains_key(&op.id) {
            deferred.insert(op.id.clone(), op);
            continue;
        }
        let carried = op.creative_ref().and_then(|t| deferred.remove(t));
        if rep.stopped.is_some() {
            if let Some(cop) = carried {
                rep.results.push((cop, Outcome::Skipped("run stopped".into())));
            }
            rep.results.push((op, Outcome::Skipped("run stopped".into())));
            continue;
        }
        if let Some(c) = conflicts.get(&op.id) {
            let msg = format!("{c}; pull again or push with --force");
            log(format!("[{n}/{total}] {}: CONFLICT {msg}", op.title()));
            if let Some(e) = ws.get_mut(&op.id) {
                e.error = Some(format!("conflict: {c}"));
            }
            rep.results.push((op, Outcome::Conflict(msg)));
            continue;
        }
        let params = match resolve_params(&with_inline_creative(g, ws, &op, carried.as_ref(), true), &idmap) {
            Ok(p) => p,
            Err(dep) => {
                let msg = format!("{} was not created", ws.display_name(&dep));
                log(format!("[{n}/{total}] {}: skipped, {msg}", op.title()));
                if let Some(cop) = carried {
                    rep.results.push((cop, Outcome::Skipped(format!("its ad was not created ({msg})"))));
                }
                rep.results.push((op, Outcome::Skipped(msg)));
                continue;
            }
        };
        let mut params = params;
        refresh_creative_thumbnails(g, ws, &op, &mut params);
        let res = g.post(&op_path(ws, &op), &params);
        let mut creative_outcome: Option<Outcome> = None;
        let outcome = match res {
            Ok(resp) => match op.action {
                Action::Create => match resp.get("id").and_then(Value::as_str) {
                    Some(new_id) => {
                        let new_id = new_id.to_string();
                        idmap.insert(op.id.clone(), new_id.clone());
                        ws.rename(&op.id, &new_id);
                        // The creative first: its new id goes into the ad's base too.
                        if let Some(cop) = &carried {
                            creative_outcome = Some(settle_inline_creative(g, ws, cop, &new_id, &resp, &mut idmap, &mut touched));
                        }
                        if let Some(e) = ws.get_mut(&new_id) {
                            e.base = Some(e.local.clone());
                            e.error = None;
                        }
                        touched.push((op.kind, new_id.clone()));
                        Outcome::Done(Some(new_id))
                    }
                    None => Outcome::Failed(format!("unexpected response: {}", short_value(Some(&resp), 200))),
                },
                Action::Update => {
                    if let Some(e) = ws.get_mut(&op.id) {
                        let base = Arc::make_mut(e.base.get_or_insert_with(Default::default));
                        for d in &op.diffs {
                            match &d.new {
                                Some(v) => {
                                    base.insert(d.key.to_string(), v.clone());
                                }
                                None => {
                                    base.remove(d.key);
                                }
                            }
                        }
                        e.reshare();
                        e.error = None;
                    }
                    touched.push((op.kind, op.id.clone()));
                    Outcome::Done(None)
                }
                Action::Delete => {
                    let mut gone = ws.descendants(&op.id);
                    gone.push(op.id.clone());
                    for id in gone {
                        ws.entities.shift_remove(&id);
                    }
                    Outcome::Done(None)
                }
            },
            Err(e) => {
                if e.is_fatal() {
                    rep.stopped = Some(e.to_string());
                }
                if let Some(ent) = ws.get_mut(&op.id) {
                    ent.error = Some(e.to_string());
                }
                // What Meta refused may be the creative's part of the call.
                if let Some(cop) = &carried
                    && let Some(ent) = ws.get_mut(&cop.id)
                {
                    ent.error = Some(e.to_string());
                }
                Outcome::Failed(e.to_string())
            }
        };
        if let Some(cop) = carried {
            let co = creative_outcome.unwrap_or_else(|| outcome.clone());
            log(format!("[{n}/{total}] {} (inside its ad): {}", cop.title(), co.label()));
            rep.results.push((cop, co));
        }
        log(format!("[{n}/{total}] {}: {}", op.title(), outcome.label()));
        save(ws);
        rep.results.push((op, outcome));
        if n < total {
            pause(opts.delay_ms);
        }
    }

    // 3. Refresh what we touched so local copies match the server's normalized values.
    if rep.stopped.is_none() && !touched.is_empty() {
        log("Refreshing changed entities from the server…".into());
        let mut prep = PullReport::default();
        let mut seen = HashSet::new();
        for kind in [Kind::Campaign, Kind::AdSet, Kind::Ad, Kind::Creative] {
            let ids: Vec<String> = touched.iter().filter(|(k, _)| *k == kind).map(|(_, id)| id.clone()).collect();
            match fetch_remote(g, ws, kind, &ids) {
                Ok(map) => {
                    for (_, o) in map {
                        merge_remote(ws, kind, o, &mut prep, &mut seen);
                    }
                }
                Err(e) => {
                    log(format!("  refresh of {} failed: {e} (pull later to sync)", kind.plural().to_lowercase()));
                }
            }
        }
        save(ws);
    }
    rep.calls = g.op_calls();
    Ok(rep)
}
