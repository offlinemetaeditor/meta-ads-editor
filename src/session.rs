//! Tabs and favorites of the editor window.
//!
//! A tab shows one account with its own view: level, the campaign or ad set picked in
//! the tree, selection, search, quick filter, column filters and sort. Several tabs can
//! show the same account (they share its data) or different accounts. A favorite is a
//! saved view: either picked items (the table then shows only them and what is inside
//! them) or a set of filters. Tabs are saved in `session.json` and favorites in
//! `favorites.json`, both in the data folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{self, Entity, Kind, Workspace};
use crate::view::{self, RowShow, SortSpec};

/// What a tab shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabView {
    pub account: String,
    pub level: Kind,
    /// Campaign or ad set picked in the tree.
    pub scope: Option<String>,
    pub search: String,
    pub tree_search: String,
    /// (level, column, filter typed under the column title)
    pub col_filters: Vec<(Kind, String, String)>,
    pub show: RowShow,
    pub hide_deleted: bool,
    pub sort: HashMap<Kind, SortSpec>,
    pub selected: Vec<String>,
    pub focus: Option<String>,
    /// Favorite items the tab is limited to (with everything inside them).
    pub only: Vec<String>,
    /// Name of the favorite that set `only`.
    pub only_name: String,
    /// Analytics mode: numbers for `period` instead of settings (see `view::ViewSettings`).
    pub analytics: bool,
    /// `insights::Period::key`.
    pub period: String,
    /// Analytics mode's own sort per level.
    pub stats_sort: HashMap<Kind, SortSpec>,
    /// Analytics mode leaves out what did not deliver in the period.
    pub only_delivered: bool,
}

impl Default for TabView {
    fn default() -> Self {
        TabView {
            account: String::new(),
            level: Kind::Campaign,
            scope: None,
            search: String::new(),
            tree_search: String::new(),
            col_filters: Vec::new(),
            show: RowShow::All,
            hide_deleted: false,
            sort: HashMap::new(),
            selected: Vec::new(),
            focus: None,
            only: Vec::new(),
            only_name: String::new(),
            analytics: false,
            period: crate::insights::Period::default().key(),
            stats_sort: crate::insights::default_sorts(),
            only_delivered: true,
        }
    }
}

impl TabView {
    pub fn for_account(account: &str) -> Self {
        TabView { account: account.to_string(), ..Default::default() }
    }

    /// The view a favorite of picked items opens: their level, only them, selected.
    pub fn for_items(account: &str, level: Kind, ids: &[String], name: &str) -> Self {
        TabView {
            account: account.to_string(),
            level,
            only: ids.to_vec(),
            only_name: name.to_string(),
            selected: ids.to_vec(),
            ..Default::default()
        }
    }

    /// The filters of a view, without the selection (what a "filters" favorite keeps).
    pub fn filters_only(&self) -> Self {
        TabView { selected: Vec::new(), focus: None, ..self.clone() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Tab {
    /// Name given by the user; otherwise the title is automatic.
    #[serde(default)]
    pub name: Option<String>,
    /// Last automatic title (shown while the tab is not the active one).
    #[serde(default)]
    pub title: String,
    pub view: TabView,
}

impl Tab {
    pub fn new(view: TabView) -> Self {
        Tab { name: None, title: String::new(), view }
    }
}

/// The open tabs, restored when the editor starts.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Session {
    #[serde(default)]
    pub active: usize,
    #[serde(default)]
    pub tabs: Vec<Tab>,
}

impl Session {
    pub fn path() -> PathBuf {
        model::data_dir().join("session.json")
    }

    /// The saved tabs (none when nothing was saved), and what went wrong when
    /// session.json exists but cannot be read.
    pub fn load() -> (Self, Option<Unreadable>) {
        load_or_set_aside(&Self::path(), "the saved tabs")
    }

    pub fn save(&self) -> Result<()> {
        write_json(&Self::path(), self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FavKind {
    /// Picked campaigns, ad sets, ads or creatives.
    Items,
    /// Level, campaign or ad set, search, quick filter, column filters and sort.
    Filters,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Favorite {
    pub name: String,
    pub kind: FavKind,
    /// Account name when saved, shown when the favorite is for another account.
    #[serde(default)]
    pub account_name: String,
    pub view: TabView,
    #[serde(default)]
    pub created: String,
}

impl Favorite {
    /// Favorite of the items `ids` (all of the same level).
    pub fn items(ws: &Workspace, ids: &[String], name: &str) -> Option<Favorite> {
        let level = ids.iter().find_map(|i| ws.get(i)).map(|e| e.kind)?;
        let ids: Vec<String> = ids.iter().filter(|i| ws.get(i).is_some_and(|e| e.kind == level)).cloned().collect();
        let name = if name.trim().is_empty() { items_name(ws, &ids) } else { name.trim().to_string() };
        Some(Favorite {
            view: TabView::for_items(&ws.account.id, level, &ids, &name),
            name,
            kind: FavKind::Items,
            account_name: ws.account.name.clone(),
            created: model::now_string(),
        })
    }

    /// Favorite of the filters of `view`.
    pub fn filters(ws: &Workspace, view: &TabView, name: &str) -> Favorite {
        let name = if name.trim().is_empty() { filters_name(ws, view) } else { name.trim().to_string() };
        Favorite {
            name,
            kind: FavKind::Filters,
            account_name: ws.account.name.clone(),
            view: view.filters_only(),
            created: model::now_string(),
        }
    }
}

pub fn favorites_path() -> PathBuf {
    model::data_dir().join("favorites.json")
}

/// The favorites, and what went wrong when favorites.json exists but cannot be read.
pub fn load_favorites() -> (Vec<Favorite>, Option<Unreadable>) {
    load_or_set_aside(&favorites_path(), "your favorites")
}

pub fn save_favorites(favorites: &[Favorite]) -> Result<()> {
    write_json(&favorites_path(), &favorites)
}

/// None when there is no such file. An error when it exists but cannot be read or
/// parsed: never to be taken for "nothing saved", or saving would write over it.
fn read_json<T: serde::de::DeserializeOwned>(p: &Path) -> Result<Option<T>> {
    let text = match model::read_file(p) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow::Error::new(e).context(format!("reading {}", p.display()))),
    };
    serde_json::from_str(&text).map(Some).with_context(|| format!("parsing {}", p.display()))
}

/// A settings file that exists but could not be read at start.
#[derive(Debug)]
pub struct Unreadable {
    /// For the log and the status bar.
    pub message: String,
    /// The file is still in place: it must not be written until the editor restarts.
    pub hold: bool,
}

/// `p`, or the default when there is none. A file that cannot be read is renamed to
/// `<name>.unreadable-<time>.json` so a fresh one can start without destroying it;
/// when it cannot be renamed either (still locked), it is left alone and `hold` set.
fn load_or_set_aside<T: serde::de::DeserializeOwned + Default>(p: &Path, what: &str) -> (T, Option<Unreadable>) {
    let e = match read_json(p) {
        Ok(v) => return (v.unwrap_or_default(), None),
        Err(e) => e,
    };
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let aside = p.with_file_name(format!("{stem}.unreadable-{}.json", chrono::Local::now().format("%Y%m%d-%H%M%S")));
    let problem = match std::fs::rename(p, &aside) {
        Ok(()) => Unreadable {
            message: format!("Could not read {what} ({e:#}). The file was kept as {} and a new one starts.", aside.display()),
            hold: false,
        },
        Err(_) => Unreadable {
            message: format!("Could not read {what} ({e:#}). {} is left as it is and not saved until the editor restarts.", p.display()),
            hold: true,
        },
    };
    (T::default(), Some(problem))
}

/// Write through a temporary file, so a crash never leaves half a file.
fn write_json<T: Serialize>(p: &Path, v: &T) -> Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v)?).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, p).with_context(|| format!("replacing {}", p.display()))?;
    Ok(())
}

/// Entities of `level` that belong to the favorite items: the items, what is inside
/// them (ad sets and ads of a campaign, ads of an ad set, creatives of those ads) and
/// what contains them (the campaign of a favorite ad set, ...).
pub fn only_ids(ws: &Workspace, items: &[String], level: Kind) -> HashSet<String> {
    let items: HashSet<&str> = items.iter().map(String::as_str).collect();
    // Ads that use a favorite creative count as favorite items too.
    let creative_ads: Vec<&Entity> = if items.iter().any(|i| ws.get(i).is_some_and(|e| e.kind == Kind::Creative)) {
        ws.of_kind(Kind::Ad).filter(|a| a.creative_id().is_some_and(|c| items.contains(c))).collect()
    } else {
        Vec::new()
    };
    // Campaigns and ad sets (and ads, for creatives) that contain an item.
    let mut containers: HashSet<&str> = HashSet::new();
    for e in items.iter().filter_map(|i| ws.get(i)).chain(creative_ads.iter().copied()) {
        if e.kind == Kind::Ad {
            containers.insert(e.id.as_str());
            if let Some(s) = e.parent_id() {
                containers.insert(s);
            }
        }
        if matches!(e.kind, Kind::AdSet | Kind::Ad)
            && let Some(c) = ws.campaign_of(e)
        {
            containers.insert(c);
        }
    }
    let inside = |e: &Entity| {
        items.contains(e.id.as_str())
            || ws.campaign_of(e).is_some_and(|c| items.contains(c))
            || (e.kind == Kind::Ad && e.parent_id().is_some_and(|s| items.contains(s)))
    };
    match level {
        Kind::Creative => {
            let mut out: HashSet<String> =
                items.iter().filter(|i| ws.get(i).is_some_and(|e| e.kind == Kind::Creative)).map(|i| i.to_string()).collect();
            for ad in ws.of_kind(Kind::Ad).filter(|a| inside(a)) {
                if let Some(c) = ad.creative_id() {
                    out.insert(c.to_string());
                }
            }
            out
        }
        _ => ws.of_kind(level).filter(|e| inside(e) || containers.contains(e.id.as_str())).map(|e| e.id.clone()).collect(),
    }
}

/// "Name of the campaign" or "3 campaigns".
pub fn items_name(ws: &Workspace, ids: &[String]) -> String {
    match ids {
        [one] => model::truncate(&ws.display_name(one), 48),
        _ => {
            let kind = ids.iter().find_map(|i| ws.get(i)).map(|e| e.kind).unwrap_or(Kind::Campaign);
            format!("{} {}", ids.len(), kind.plural().to_lowercase())
        }
    }
}

/// What a set of filters shows: "Ad sets · in Imersão · Active · Budget >50".
pub fn filters_name(ws: &Workspace, v: &TabView) -> String {
    let mut parts = vec![v.level.plural().to_string()];
    if v.analytics {
        parts.push(format!("📊 {}", crate::insights::Period::from_key(&v.period).label()));
    }
    if let Some(s) = &v.scope {
        parts.push(format!("in {}", model::truncate(&ws.display_name(s), 28)));
    }
    if !v.only.is_empty() && !v.only_name.is_empty() {
        parts.push(format!("⭐ {}", model::truncate(&v.only_name, 28)));
    }
    if v.show != RowShow::All {
        parts.push(v.show.label().to_string());
    }
    if !v.search.trim().is_empty() {
        parts.push(format!("“{}”", v.search.trim()));
    }
    for (k, c, f) in &v.col_filters {
        if *k == v.level && !f.trim().is_empty() {
            let title = view::column(*k, c).map_or(c.as_str(), |d| d.title);
            parts.push(format!("{title} {}", f.trim()));
        }
    }
    let sort = if v.analytics { v.stats_sort.get(&v.level) } else { v.sort.get(&v.level) };
    if let Some(s) = sort {
        let title = view::column(v.level, &s.column).map_or(s.column.as_str(), |d| d.title);
        parts.push(format!("by {title} {}", if s.ascending { "↑" } else { "↓" }));
    }
    model::truncate(&parts.join(" · "), 80)
}

/// Automatic tab title: "Main account · Ad sets", "Main account › Launch",
/// "Main account · ⭐ Cold", plus the search: "Main account · Ads · “cold”".
pub fn tab_title(account_name: &str, ws: Option<&Workspace>, v: &TabView) -> String {
    let account = model::truncate(if account_name.is_empty() { &v.account } else { account_name }, 20);
    let mut title = if !v.only.is_empty() && !v.only_name.is_empty() {
        format!("{account} · ⭐ {}", model::truncate(&v.only_name, 22))
    } else if let (Some(s), Some(ws)) = (&v.scope, ws) {
        format!("{account} › {}", model::truncate(&ws.display_name(s), 22))
    } else {
        format!("{account} · {}", v.level.plural())
    };
    if !v.search.trim().is_empty() {
        title.push_str(&format!(" · “{}”", model::truncate(v.search.trim(), 14)));
    }
    if v.analytics {
        title.insert_str(0, "📊 ");
    }
    title
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ws() -> Workspace {
        let mut ws = Workspace::new("act_1");
        ws.account.name = "Conta".into();
        let add = |ws: &mut Workspace, kind: Kind, v: serde_json::Value| {
            let o = v.as_object().unwrap().clone();
            let id = o["id"].as_str().unwrap().to_string();
            ws.entities.insert(id.clone(), Entity::from_server(kind, &id, o));
        };
        add(&mut ws, Kind::Campaign, json!({"id": "c1", "name": "Camp 1"}));
        add(&mut ws, Kind::Campaign, json!({"id": "c2", "name": "Camp 2"}));
        add(&mut ws, Kind::AdSet, json!({"id": "s1", "name": "Set 1", "campaign_id": "c1"}));
        add(&mut ws, Kind::AdSet, json!({"id": "s2", "name": "Set 2", "campaign_id": "c1"}));
        add(&mut ws, Kind::AdSet, json!({"id": "s3", "name": "Set 3", "campaign_id": "c2"}));
        add(&mut ws, Kind::Ad, json!({"id": "a1", "name": "Ad 1", "adset_id": "s1", "campaign_id": "c1", "creative": {"id": "k1"}}));
        add(&mut ws, Kind::Ad, json!({"id": "a2", "name": "Ad 2", "adset_id": "s2", "campaign_id": "c1", "creative": {"id": "k2"}}));
        add(&mut ws, Kind::Ad, json!({"id": "a3", "name": "Ad 3", "adset_id": "s3", "campaign_id": "c2", "creative": {"id": "k1"}}));
        add(&mut ws, Kind::Creative, json!({"id": "k1", "name": "Cr 1"}));
        add(&mut ws, Kind::Creative, json!({"id": "k2", "name": "Cr 2"}));
        ws
    }

    fn sorted(s: HashSet<String>) -> Vec<String> {
        let mut v: Vec<String> = s.into_iter().collect();
        v.sort();
        v
    }

    #[test]
    fn favorite_items_show_what_is_inside_and_what_contains_them() {
        let ws = ws();
        let camp = ["c1".to_string()];
        assert_eq!(sorted(only_ids(&ws, &camp, Kind::Campaign)), ["c1"]);
        assert_eq!(sorted(only_ids(&ws, &camp, Kind::AdSet)), ["s1", "s2"]);
        assert_eq!(sorted(only_ids(&ws, &camp, Kind::Ad)), ["a1", "a2"]);
        assert_eq!(sorted(only_ids(&ws, &camp, Kind::Creative)), ["k1", "k2"]);

        let set = ["s3".to_string()];
        assert_eq!(sorted(only_ids(&ws, &set, Kind::Campaign)), ["c2"], "the campaign that contains it");
        assert_eq!(sorted(only_ids(&ws, &set, Kind::AdSet)), ["s3"]);
        assert_eq!(sorted(only_ids(&ws, &set, Kind::Ad)), ["a3"]);

        let ad = ["a2".to_string()];
        assert_eq!(sorted(only_ids(&ws, &ad, Kind::Campaign)), ["c1"]);
        assert_eq!(sorted(only_ids(&ws, &ad, Kind::AdSet)), ["s2"]);
        assert_eq!(sorted(only_ids(&ws, &ad, Kind::Creative)), ["k2"]);

        // A creative used in two campaigns.
        let cr = ["k1".to_string()];
        assert_eq!(sorted(only_ids(&ws, &cr, Kind::Ad)), ["a1", "a3"]);
        assert_eq!(sorted(only_ids(&ws, &cr, Kind::Campaign)), ["c1", "c2"]);
        assert_eq!(sorted(only_ids(&ws, &cr, Kind::Creative)), ["k1"]);
    }

    #[test]
    fn favorites_names_and_titles() {
        let ws = ws();
        let f = Favorite::items(&ws, &["c1".into(), "c2".into(), "s1".into()], "").unwrap();
        assert_eq!(f.view.level, Kind::Campaign);
        assert_eq!(f.view.only, ["c1", "c2"], "only items of the first item's level");
        assert_eq!(f.name, "2 campaigns");
        assert_eq!(Favorite::items(&ws, &["s1".into()], "").unwrap().name, "Set 1");
        assert!(Favorite::items(&ws, &["nope".into()], "").is_none());

        let mut v = TabView::for_account("act_1");
        v.level = Kind::AdSet;
        v.scope = Some("c1".into());
        v.show = RowShow::Active;
        v.search = "frio".into();
        v.col_filters = vec![(Kind::AdSet, "name".into(), "BR".into()), (Kind::Ad, "name".into(), "x".into())];
        v.selected = vec!["s1".into()];
        let f = Favorite::filters(&ws, &v, "");
        assert_eq!(f.name, "Ad sets · in Camp 1 · Active (delivering) · “frio” · Name BR");
        assert!(f.view.selected.is_empty(), "a filters favorite does not keep the selection");
        assert_eq!(Favorite::filters(&ws, &v, "  Mine ").name, "Mine");

        assert_eq!(tab_title("Conta", Some(&ws), &v), "Conta › Camp 1 · “frio”");
        assert_eq!(tab_title("Conta", None, &TabView::for_account("act_1")), "Conta · Campaigns");
        let items = TabView::for_items("act_1", Kind::AdSet, &["s1".into()], "Frio");
        assert_eq!(tab_title("Conta", Some(&ws), &items), "Conta · ⭐ Frio");

        // Analytics mode: the tab says so, and a favorite of the view keeps the period.
        let mut a = TabView::for_account("act_1");
        a.analytics = true;
        a.period = "yesterday".into();
        assert_eq!(tab_title("Conta", Some(&ws), &a), "📊 Conta · Campaigns");
        assert_eq!(Favorite::filters(&ws, &a, "").name, "Campaigns · 📊 Yesterday · by Amount spent ↓");
        assert_eq!(Favorite::filters(&ws, &a, "").view.period, "yesterday");
    }

    #[test]
    fn session_and_favorites_round_trip() {
        let dir = std::env::temp_dir().join(format!("mae-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut v = TabView::for_account("act_1");
        v.sort.insert(Kind::AdSet, SortSpec { column: "budget".into(), ascending: false });
        v.col_filters.push((Kind::Campaign, "status".into(), "ACTIVE".into()));
        let s = Session { active: 1, tabs: vec![Tab::new(TabView::for_account("act_2")), Tab { name: Some("Mine".into()), title: "t".into(), view: v.clone() }] };
        let p = dir.join("session.json");
        write_json(&p, &s).unwrap();
        let back: Session = read_json(&p).unwrap().unwrap();
        assert_eq!(back.active, 1);
        assert_eq!(back.tabs[1].view, v);
        assert_eq!(back.tabs[1].name.as_deref(), Some("Mine"));
        // Old or partial files still load.
        std::fs::write(&p, r#"{"tabs":[{"view":{"account":"act_9"}}]}"#).unwrap();
        let old: Session = read_json(&p).unwrap().unwrap();
        assert_eq!(old.tabs[0].view.level, Kind::Campaign);
        assert_eq!(old.tabs[0].view.account, "act_9");
        assert!(!old.tabs[0].view.analytics, "tabs saved before Analytics mode open in Edit mode");
        assert_eq!(old.tabs[0].view.period, "last_7d");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_unreadable_file_is_never_taken_for_nothing_saved() {
        let dir = std::env::temp_dir().join(format!("mae-unreadable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("favorites.json");

        // Missing: nothing saved, nothing wrong.
        let (none, problem): (Vec<Favorite>, _) = load_or_set_aside(&p, "favorites");
        assert!(none.is_empty() && problem.is_none());

        // Broken: kept aside under another name, and a fresh list starts.
        std::fs::write(&p, "[{\"name\": \"half a fi").unwrap();
        let (fresh, problem): (Vec<Favorite>, _) = load_or_set_aside(&p, "favorites");
        let problem = problem.expect("a broken file is reported");
        assert!(fresh.is_empty() && !problem.hold, "{problem:?}");
        assert!(!p.exists(), "the broken file was moved out of the way");
        let kept: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert!(kept.iter().any(|n| n.starts_with("favorites.unreadable-")), "{kept:?}");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A file another program holds open without sharing can be neither read nor
    /// renamed: it is left alone, and the editor must not write it.
    #[cfg(windows)]
    #[test]
    fn a_locked_file_is_held_not_replaced() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("mae-locked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("session.json");
        std::fs::write(&p, r#"{"active":0,"tabs":[{"view":{"account":"act_1"}}]}"#).unwrap();
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
        let (s, problem): (Session, _) = load_or_set_aside(&p, "the saved tabs");
        let problem = problem.expect("a locked file is reported");
        assert!(problem.hold && s.tabs.is_empty(), "{problem:?}");
        drop(lock);
        let (s, problem): (Session, _) = load_or_set_aside(&p, "the saved tabs");
        assert!(problem.is_none() && s.tabs.len() == 1, "the file was left as it was");

        // A lock that goes away while reading is waited out.
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(lock);
        });
        assert!(model::read_file(&p).is_ok());
        t.join().unwrap();
        std::fs::remove_dir_all(dir).ok();
    }
}
