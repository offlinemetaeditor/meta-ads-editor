//! The upload window's list: the pending changes as a tree (campaign → ad set → ad),
//! each with a box, so some of them can wait for a later push. The discard window shows
//! the same tree, where a ticked box is a change to throw away.

use std::collections::{HashMap, HashSet};

use eframe::egui::{self, RichText, Ui};

use super::{amber, gray, green, red};
use crate::edit;
use crate::model::{self, Kind, Workspace};
use crate::sync::{Action, Op};

/// A row: a campaign, ad set or ad, with its own change (if any) and the rows inside it
/// that have changes.
pub(super) struct Node {
    pub(super) id: String,
    pub(super) kind: Kind,
    pub(super) name: String,
    /// Its own operation, by index in the plan.
    pub(super) op: Option<usize>,
    /// The new creatives its operation needs. They are part of the ad and go with it.
    pub(super) creatives: Vec<usize>,
    pub(super) children: Vec<Node>,
    /// The operations in this branch, its own included: what its box ticks.
    pub(super) branch: Vec<String>,
}

struct Draft {
    kind: Kind,
    id: String,
    op: Option<usize>,
    creatives: Vec<usize>,
    children: Vec<Draft>,
    at: HashMap<String, usize>,
}

fn child<'a>(children: &'a mut Vec<Draft>, at: &mut HashMap<String, usize>, kind: Kind, id: &str) -> &'a mut Draft {
    let i = *at.entry(id.to_string()).or_insert_with(|| {
        children.push(Draft { kind, id: id.to_string(), op: None, creatives: Vec::new(), children: Vec::new(), at: HashMap::new() });
        children.len() - 1
    });
    &mut children[i]
}

fn insert(children: &mut Vec<Draft>, at: &mut HashMap<String, usize>, path: &[(Kind, String)], op: usize, creatives: Vec<usize>) {
    let Some(((kind, id), rest)) = path.split_first() else { return };
    let d = child(children, at, *kind, id);
    if rest.is_empty() {
        d.op = Some(op);
        d.creatives = creatives;
    } else {
        insert(&mut d.children, &mut d.at, rest, op, creatives);
    }
}

/// Where an operation's item sits: its campaign, its ad set, itself.
fn path_of(ws: &Workspace, op: &Op) -> Vec<(Kind, String)> {
    let mut path = Vec::new();
    if let Some(e) = ws.get(&op.id) {
        match op.kind {
            Kind::AdSet => {
                if let Some(c) = e.parent_id() {
                    path.push((Kind::Campaign, c.to_string()));
                }
            }
            Kind::Ad => {
                if let Some(c) = ws.campaign_of(e) {
                    path.push((Kind::Campaign, c.to_string()));
                }
                if let Some(s) = e.parent_id() {
                    path.push((Kind::AdSet, s.to_string()));
                }
            }
            Kind::Campaign | Kind::Creative => {}
        }
    }
    path.push((op.kind, op.id.clone()));
    path
}

fn rank(kind: Kind) -> u8 {
    match kind {
        Kind::Campaign => 0,
        Kind::AdSet => 1,
        Kind::Ad => 2,
        Kind::Creative => 3,
    }
}

fn finish(ws: &Workspace, ops: &[Op], d: Draft) -> Node {
    let mut children: Vec<Node> = d.children.into_iter().map(|c| finish(ws, ops, c)).collect();
    children.sort_by_cached_key(|n| (rank(n.kind), n.name.to_lowercase(), n.id.clone()));
    let mut branch: Vec<String> = d.op.map(|i| ops[i].id.clone()).into_iter().collect();
    for c in &children {
        branch.extend(c.branch.iter().cloned());
    }
    Node { name: ws.display_name(&d.id), id: d.id, kind: d.kind, op: d.op, creatives: d.creatives, children, branch }
}

/// The plan as a tree: campaigns by name, their ad sets, their ads. A new creative goes
/// inside the ad that switches to it; any other creative change is a row of its own.
pub(super) fn tree(ws: &Workspace, ops: &[Op]) -> Vec<Node> {
    let index: HashMap<&str, usize> = ops.iter().enumerate().map(|(i, o)| (o.id.as_str(), i)).collect();
    let mut needs: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut attached: HashSet<usize> = HashSet::new();
    for (i, op) in ops.iter().enumerate().filter(|(_, o)| o.kind == Kind::Ad) {
        for r in op.temp_refs() {
            if let Some(&j) = index.get(r.as_str())
                && ops[j].kind == Kind::Creative
            {
                needs.entry(i).or_default().push(j);
                attached.insert(j);
            }
        }
    }
    let mut top: Vec<Draft> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for (i, op) in ops.iter().enumerate() {
        if !attached.contains(&i) {
            insert(&mut top, &mut at, &path_of(ws, op), i, needs.remove(&i).unwrap_or_default());
        }
    }
    let mut nodes: Vec<Node> = top.into_iter().map(|d| finish(ws, ops, d)).collect();
    nodes.sort_by_cached_key(|n| (rank(n.kind), n.name.to_lowercase(), n.id.clone()));
    nodes
}

/// What a ticked box means, and so what the set of rows holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tick {
    /// The upload window: a ticked row goes up now. The set holds the unticked rows.
    Push,
    /// The discard window: a ticked row is thrown away. The set holds the ticked rows.
    Discard,
}

impl Tick {
    fn on(self, set: &HashSet<String>, id: &str) -> bool {
        set.contains(id) == (self == Tick::Discard)
    }

    /// Tick (`on`) or untick `ids`, with the rows that go with them. A new item cannot be
    /// pushed without the new parent it needs, nor kept once that parent is discarded.
    pub(super) fn set(self, ops: &[Op], set: &mut HashSet<String>, ids: &[String], on: bool) {
        if on == (self == Tick::Push) {
            include(ops, set, ids);
        } else {
            exclude(ops, set, ids);
        }
    }
}

/// Leave `ids` out of the push. What needs one of them created first is left out too:
/// it could not be created without it. (Discarding: put `ids` in the set, with what is
/// created inside them.)
pub(super) fn exclude(ops: &[Op], skip: &mut HashSet<String>, ids: &[String]) {
    skip.extend(ids.iter().cloned());
    loop {
        let more: Vec<String> = ops
            .iter()
            .filter(|o| !skip.contains(&o.id) && o.temp_refs().iter().any(|r| skip.contains(r)))
            .map(|o| o.id.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        skip.extend(more);
    }
}

/// Put `ids` back in, with the new items they need (the new campaign of a new ad set).
/// (Discarding: take `ids` out of the set, with the new parents they need.)
pub(super) fn include(ops: &[Op], skip: &mut HashSet<String>, ids: &[String]) {
    let by_id: HashMap<&str, &Op> = ops.iter().map(|o| (o.id.as_str(), o)).collect();
    let mut todo = ids.to_vec();
    while let Some(id) = todo.pop() {
        skip.remove(&id);
        if let Some(op) = by_id.get(id.as_str()) {
            todo.extend(op.temp_refs().into_iter().filter(|r| skip.contains(r)));
        }
    }
}

/// The ticked rows: what the push sends (the new creatives their ads need come along,
/// `sync::only_with_needs`), or what is discarded.
pub(super) fn chosen(nodes: &[Node], set: &HashSet<String>, tick: Tick) -> HashSet<String> {
    nodes.iter().flat_map(|n| n.branch.iter()).filter(|id| tick.on(set, id)).cloned().collect()
}

/// Forget rows that are not in the plan any more.
pub(super) fn prune(nodes: &[Node], skip: &mut HashSet<String>) {
    let all: HashSet<&String> = nodes.iter().flat_map(|n| n.branch.iter()).collect();
    skip.retain(|id| all.contains(id));
}

/// The rows whose own change is on an item of one of `kinds`: what a group's box in the
/// discard window ticks.
pub(super) fn of_kinds(nodes: &[Node], ops: &[Op], kinds: &[Kind]) -> Vec<String> {
    fn walk(n: &Node, ops: &[Op], kinds: &[Kind], out: &mut Vec<String>) {
        if let Some(i) = n.op
            && kinds.contains(&ops[i].kind)
        {
            out.push(ops[i].id.clone());
        }
        for c in &n.children {
            walk(c, ops, kinds, out);
        }
    }
    let mut out = Vec::new();
    for n in nodes {
        walk(n, ops, kinds, &mut out);
    }
    out
}

/// How many rows are ticked, by action (create, update, delete), and how many there are.
pub(super) fn counts(nodes: &[Node], ops: &[Op], set: &HashSet<String>, tick: Tick) -> ([usize; 3], usize) {
    fn walk(n: &Node, ops: &[Op], set: &HashSet<String>, tick: Tick, by: &mut [usize; 3], total: &mut usize) {
        if let Some(i) = n.op {
            *total += 1;
            if tick.on(set, &ops[i].id) {
                by[match ops[i].action {
                    Action::Create => 0,
                    Action::Update => 1,
                    Action::Delete => 2,
                }] += 1;
            }
        }
        for c in &n.children {
            walk(c, ops, set, tick, by, total);
        }
    }
    let mut by = [0; 3];
    let mut total = 0;
    for n in nodes {
        walk(n, ops, set, tick, &mut by, &mut total);
    }
    (by, total)
}

/// The rows, with their boxes (which change `set`). `open`: branches start open.
pub(super) fn show(ui: &mut Ui, ws: &Workspace, ops: &[Op], nodes: &[Node], set: &mut HashSet<String>, open: bool, tick: Tick) {
    for n in nodes {
        node(ui, ws, ops, n, set, open, tick);
    }
}

fn node(ui: &mut Ui, ws: &Workspace, ops: &[Op], n: &Node, set: &mut HashSet<String>, open: bool, tick: Tick) {
    if n.children.is_empty() {
        leaf(ui, ws, ops, n, set, false, tick);
        return;
    }
    let total = n.branch.len();
    let on = n.branch.iter().filter(|id| tick.on(set, id)).count();
    let id = ui.make_persistent_id(("push_tree", &n.id));
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, open)
        .show_header(ui, |ui| {
            let mut all = on == total;
            let title = RichText::new(format!("{} “{}”", n.kind.label(), model::truncate(&n.name, 70))).strong();
            let title = if on == 0 { title.color(gray()) } else { title };
            let r = ui.add(egui::Checkbox::new(&mut all, title).indeterminate(on > 0 && on < total));
            let count = if on == total {
                format!("{total} change{}", if total == 1 { "" } else { "s" })
            } else {
                format!("{on} of {total} selected")
            };
            ui.label(RichText::new(count).color(gray()).small());
            if r.changed() {
                tick.set(ops, set, &n.branch, all);
            }
        })
        .body(|ui| {
            leaf(ui, ws, ops, n, set, true, tick);
            for c in &n.children {
                node(ui, ws, ops, c, set, open, tick);
            }
        });
}

/// A row's own change: its box, what it does, and the fields it changes. `inside`: the
/// row heads a branch, so its own change is a line inside it.
fn leaf(ui: &mut Ui, ws: &Workspace, ops: &[Op], n: &Node, set: &mut HashSet<String>, inside: bool, tick: Tick) {
    let Some(i) = n.op else { return };
    let op = &ops[i];
    let mut on = tick.on(set, &op.id);
    let (verb, color) = match op.action {
        Action::Create => ("Create", green()),
        Action::Update => ("Update", amber()),
        Action::Delete => ("Delete", red()),
    };
    let kind = op.kind.label().to_lowercase();
    let title = match (inside, op.action) {
        (true, Action::Update) => format!("Changes to this {kind}"),
        (true, _) => format!("{verb} this {kind}"),
        (false, _) => format!("{verb} {kind} “{}”", model::truncate(&n.name, 70)),
    };
    let text = RichText::new(title).strong().color(if on { color } else { gray() });
    let mut tip = format!("{} {}", op.kind.label(), op.id);
    if !n.creatives.is_empty() {
        tip.push_str("\nMeta does not edit a creative: the push makes a new one with these changes for this ad.");
    }
    // Room for the arrow the branches have, so every box lines up.
    let arrow = ui.spacing().indent;
    let r = ui.horizontal(|ui| {
        ui.add_space(arrow);
        ui.checkbox(&mut on, text).on_hover_text(tip)
    })
    .inner;
    if r.changed() {
        tick.set(ops, set, std::slice::from_ref(&op.id), on);
    }
    let lines = detail_lines(ws, op);
    if !lines.is_empty() {
        let color = if on { ui.visuals().text_color() } else { gray() };
        ui.indent(("push_lines", &op.id), |ui| {
            for l in lines {
                ui.label(RichText::new(l).monospace().small().color(color));
            }
        });
    }
}

/// What an operation changes, one line per field, as people read it. An ad's content
/// (texts, media, page) is listed as such, not as the new creative made for it.
fn detail_lines(ws: &Workspace, op: &Op) -> Vec<String> {
    if op.action == Action::Delete {
        return vec![match op.kind {
            Kind::Campaign | Kind::AdSet => "Deleted on Meta, with everything inside it".into(),
            _ => "Deleted on Meta".into(),
        }];
    }
    let or_empty = |s: String| if s.is_empty() { "(empty)".to_string() } else { s };
    let content = if op.kind == Kind::Ad && op.diffs.iter().any(|d| d.key == "creative") {
        ws.get(&op.id).map(|ad| edit::content_lines(ws, ad)).unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for d in &op.diffs {
        // The tree shows where a new item goes; its content replaces the creative's id.
        if (op.action == Action::Create && matches!(d.key, "campaign_id" | "adset_id")) || (d.key == "creative" && !content.is_empty()) {
            continue;
        }
        let label = edit::change_label(op.kind, d.key);
        // Meta's words ("PAUSED", "LINK_CLICKS") read as words.
        let enumerated = op.kind.field(d.key).is_some_and(|f| matches!(f.ty, model::FieldType::Enum(_)));
        let shown = |v: Option<&serde_json::Value>| {
            let s = edit::display_value(ws, op.kind, d.key, v, 110);
            or_empty(if enumerated { model::humanize(&s) } else { s })
        };
        let new = shown(d.new.as_ref());
        if op.action == Action::Create {
            out.push(format!("{label}: {new}"));
        } else {
            out.push(format!("{label}: {} → {new}", shown(d.old.as_ref())));
        }
    }
    out.extend(content);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Entity;
    use serde_json::json;

    fn add(ws: &mut Workspace, kind: Kind, v: serde_json::Value) {
        let o = v.as_object().unwrap().clone();
        let id = o["id"].as_str().unwrap().to_string();
        ws.entities.insert(id.clone(), Entity::from_server(kind, id, o));
    }

    /// Campaign "B" (budget changed) with ad set s1 {ad a1 (renamed)}; campaign "A" with a
    /// new ad set (and a new ad in it); campaign "C" untouched.
    fn plan() -> (Workspace, Vec<Op>) {
        let mut ws = Workspace::new("act_1");
        add(&mut ws, Kind::Campaign, json!({"id": "c1", "name": "B", "status": "ACTIVE", "daily_budget": "5000"}));
        add(&mut ws, Kind::Campaign, json!({"id": "c2", "name": "A", "status": "ACTIVE"}));
        add(&mut ws, Kind::Campaign, json!({"id": "c3", "name": "C", "status": "ACTIVE"}));
        add(&mut ws, Kind::AdSet, json!({"id": "s1", "name": "S1", "status": "ACTIVE", "campaign_id": "c1"}));
        add(&mut ws, Kind::Ad, json!({"id": "a1", "name": "Ad 1", "status": "ACTIVE", "adset_id": "s1", "campaign_id": "c1"}));
        ws.get_mut("c1").unwrap().set("daily_budget", json!("7000"));
        ws.get_mut("a1").unwrap().set("name", json!("Ad 1b"));
        let s = ws.temp_id();
        ws.entities.insert(
            s.clone(),
            Entity::new_local(Kind::AdSet, s.clone(), json!({"name": "New set", "status": "PAUSED", "campaign_id": "c2"}).as_object().unwrap().clone()),
        );
        let a = ws.temp_id();
        ws.entities.insert(
            a.clone(),
            Entity::new_local(
                Kind::Ad,
                a.clone(),
                json!({"name": "New ad", "status": "PAUSED", "adset_id": s, "campaign_id": "c2"}).as_object().unwrap().clone(),
            ),
        );
        let ops = crate::sync::plan(&ws);
        (ws, ops)
    }

    fn names(nodes: &[Node]) -> Vec<String> {
        nodes.iter().map(|n| n.name.clone()).collect()
    }

    #[test]
    fn changes_are_grouped_by_campaign_and_ad_set() {
        let (ws, ops) = plan();
        let t = tree(&ws, &ops);
        assert_eq!(names(&t), ["A", "B"], "by name; the untouched campaign is not listed");
        let (a, b) = (&t[0], &t[1]);
        assert!(a.op.is_none(), "campaign A itself has no change");
        assert_eq!(names(&a.children), ["New set"]);
        assert_eq!(names(&a.children[0].children), ["New ad"]);
        assert!(b.op.is_some(), "campaign B's budget");
        assert_eq!(names(&b.children), ["S1"]);
        assert_eq!(names(&b.children[0].children), ["Ad 1b"]);
        assert_eq!(b.branch, ["c1", "a1"], "its box covers its budget and the ad");
        assert_eq!(counts(&t, &ops, &HashSet::new(), Tick::Push), ([2, 2, 0], 4));
    }

    #[test]
    fn leaving_out_a_new_item_leaves_out_what_needs_it() {
        let (ws, ops) = plan();
        let t = tree(&ws, &ops);
        let new_set = t[0].children[0].id.clone();
        let new_ad = t[0].children[0].children[0].id.clone();
        let mut skip = HashSet::new();
        exclude(&ops, &mut skip, std::slice::from_ref(&new_set));
        assert!(skip.contains(&new_ad), "the new ad cannot be created without its ad set");
        assert_eq!(chosen(&t, &skip, Tick::Push), HashSet::from(["c1".to_string(), "a1".to_string()]));

        // Putting the ad back brings its ad set back.
        include(&ops, &mut skip, std::slice::from_ref(&new_ad));
        assert!(skip.is_empty());

        // An existing item goes alone.
        exclude(&ops, &mut skip, &["c1".to_string()]);
        assert_eq!(skip, HashSet::from(["c1".to_string()]));
        assert_eq!(counts(&t, &ops, &skip, Tick::Push), ([2, 1, 0], 4));
    }

    #[test]
    fn discarding_a_new_item_takes_what_is_created_inside_it() {
        let (ws, ops) = plan();
        let t = tree(&ws, &ops);
        let new_set = t[0].children[0].id.clone();
        let new_ad = t[0].children[0].children[0].id.clone();
        let mut pick = HashSet::new();
        Tick::Discard.set(&ops, &mut pick, std::slice::from_ref(&new_set), true);
        assert_eq!(pick, HashSet::from([new_set.clone(), new_ad.clone()]), "the new ad cannot stay without its ad set");
        assert_eq!(counts(&t, &ops, &pick, Tick::Discard), ([2, 0, 0], 4));
        assert_eq!(chosen(&t, &pick, Tick::Discard), pick);

        // Keeping the ad keeps its ad set.
        Tick::Discard.set(&ops, &mut pick, std::slice::from_ref(&new_ad), false);
        assert!(pick.is_empty());

        // An existing item goes alone.
        Tick::Discard.set(&ops, &mut pick, &["a1".to_string()], true);
        assert_eq!(pick, HashSet::from(["a1".to_string()]));
        assert_eq!(counts(&t, &ops, &pick, Tick::Discard), ([0, 1, 0], 4));
    }

    #[test]
    fn groups_pick_their_level_and_discarding_leaves_the_rest_pending() {
        let (mut ws, ops) = plan();
        let t = tree(&ws, &ops);
        let new_set = t[0].children[0].id.clone();
        let new_ad = t[0].children[0].children[0].id.clone();
        assert_eq!(of_kinds(&t, &ops, &[Kind::Campaign]), ["c1"]);
        assert_eq!(of_kinds(&t, &ops, &[Kind::AdSet]), std::slice::from_ref(&new_set));
        assert_eq!(of_kinds(&t, &ops, &[Kind::Ad, Kind::Creative]), [new_ad.clone(), "a1".to_string()]);
        assert_eq!(of_kinds(&t, &ops, &[Kind::Campaign, Kind::AdSet, Kind::Ad, Kind::Creative]).len(), 4);

        // "Ad sets": the new ad set, and the new ad inside it with it.
        let mut pick = HashSet::new();
        Tick::Discard.set(&ops, &mut pick, &of_kinds(&t, &ops, &[Kind::AdSet]), true);
        for id in chosen(&t, &pick, Tick::Discard) {
            edit::revert_entity(&mut ws, &id);
        }
        assert!(ws.get(&new_set).is_none() && ws.get(&new_ad).is_none(), "never pushed: removed");
        let left: Vec<String> = crate::sync::plan(&ws).into_iter().map(|o| o.id).collect();
        assert_eq!(left, ["c1", "a1"], "the budget and the rename are still pending");
    }

    #[test]
    fn a_new_creative_goes_inside_its_ad() {
        let mut ws = Workspace::new("act_1");
        add(&mut ws, Kind::Campaign, json!({"id": "c1", "name": "C", "status": "ACTIVE"}));
        add(&mut ws, Kind::AdSet, json!({"id": "s1", "name": "S", "status": "ACTIVE", "campaign_id": "c1"}));
        let cr = json!({"id": "9", "name": "Cr", "object_story_spec": {"page_id": "p", "link_data": {"message": "hi", "link": "https://a.com"}}});
        add(&mut ws, Kind::Creative, cr);
        add(&mut ws, Kind::Ad, json!({"id": "a1", "name": "A", "status": "ACTIVE", "adset_id": "s1", "campaign_id": "c1", "creative": {"id": "9"}}));
        edit::set_ad_texts(&mut ws, "a1", edit::TextSlot::PrimaryText, &["hello".into()]).unwrap();
        let ops = crate::sync::plan(&ws);
        assert_eq!(ops.len(), 2, "the new creative and the ad");
        let t = tree(&ws, &ops);
        assert_eq!(names(&t), ["C"], "no row for the creative");
        let ad = &t[0].children[0].children[0];
        assert_eq!(ad.creatives.len(), 1);
        assert_eq!(ad.branch, ["a1"]);
        let lines = detail_lines(&ws, &ops[ad.op.unwrap()]);
        assert_eq!(lines, ["Primary text: “hi” → “hello”"]);
        // Left out, the ad takes its new creative with it.
        assert!(chosen(&t, &HashSet::from(["a1".to_string()]), Tick::Push).is_empty());
    }
}
