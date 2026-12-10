//! An ad's images and videos per placement, as Ads Manager sets them: an asset feed whose
//! labeled images and videos are matched to placements by `asset_customization_rules`
//! (the 9:16 video in Stories & Reels, the 4:5 one everywhere else). Pure functions over
//! Meta's JSON, with tests.

use std::collections::HashSet;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::model::{Kind, Obj, Workspace};

/// An image (by hash) or a video (by id, with the thumbnail Meta needs to show it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MediaRef {
    Image { hash: String },
    Video { id: String, thumbnail: String },
}

impl MediaRef {
    /// Stable key, the same the thumbnail cache uses.
    pub fn key(&self) -> String {
        match self {
            MediaRef::Image { hash } => format!("img-{hash}"),
            MediaRef::Video { id, .. } => format!("vid-{id}"),
        }
    }

    pub fn is_video(&self) -> bool {
        matches!(self, MediaRef::Video { .. })
    }
}

/// One line of an ad's media: some placements and what they show.
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    /// Index in `asset_customization_rules`; None when one image or video serves every
    /// placement.
    pub rule: Option<usize>,
    /// "Stories & Reels", "Right column & search", "Everything else", "All placements"…
    pub title: String,
    /// The placements in full, for a tooltip.
    pub places: String,
    pub media: Option<MediaRef>,
    /// The name of the image or video (its label in the creative), when it has one.
    pub name: String,
    /// False for creatives where Meta picks among several media (dynamic creative): those
    /// are left to Edit as JSON.
    pub editable: bool,
}

/// An image or video that can be put in an ad.
#[derive(Clone, Debug, PartialEq)]
pub struct LibItem {
    pub media: MediaRef,
    pub name: String,
    /// Pixels, when known (images; 0 otherwise).
    pub width: u32,
    pub height: u32,
}

/// The placements of Stories and Reels, as Ads Manager groups them.
pub fn stories_spec() -> Value {
    json!({
        "publisher_platforms": ["facebook", "instagram"],
        "facebook_positions": ["story", "facebook_reels"],
        "instagram_positions": ["story", "reels"],
    })
}

/// The rule for every placement no earlier rule takes (Meta writes it with ages only).
fn rest_spec() -> Value {
    json!({ "age_min": 13, "age_max": 65 })
}

/// The asset feed of a new ad: one text of each kind, empty, to fill in, and two media
/// lines with nothing chosen yet: Stories & Reels, and everything else.
pub fn blank_feed() -> Value {
    json!({
        "bodies": [{ "text": "" }],
        "titles": [{ "text": "" }],
        "link_urls": [{ "website_url": "" }],
        "call_to_action_types": ["LEARN_MORE"],
        "ad_formats": ["AUTOMATIC_FORMAT"],
        "optimization_type": "PLACEMENT",
        "asset_customization_rules": [
            { "priority": 1, "customization_spec": stories_spec() },
            { "priority": 2, "customization_spec": rest_spec() },
        ],
    })
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string)
}

fn position_name(platform: &str, position: &str) -> String {
    let known = match (platform, position) {
        ("facebook", "feed") => "Facebook Feed",
        ("facebook", "story") => "Facebook Stories",
        ("facebook", "facebook_reels") => "Facebook Reels",
        ("facebook", "facebook_reels_overlay") => "Facebook Reels overlays",
        ("facebook", "right_hand_column") => "Facebook right column",
        ("facebook", "search") => "Facebook search results",
        ("facebook", "marketplace") => "Marketplace",
        ("facebook", "video_feeds") => "Facebook video feeds",
        ("facebook", "instream_video") => "Facebook in-stream videos",
        ("facebook", "profile_feed") => "Facebook profile feed",
        ("facebook", "notification") => "Facebook notifications",
        ("instagram", "stream") => "Instagram Feed",
        ("instagram", "story") => "Instagram Stories",
        ("instagram", "reels") => "Instagram Reels",
        ("instagram", "explore") => "Instagram Explore",
        ("instagram", "explore_home") => "Instagram Explore home",
        ("instagram", "ig_search") => "Instagram search results",
        ("instagram", "profile_feed") => "Instagram profile feed",
        ("instagram", "profile_reels") => "Instagram profile reels",
        ("messenger", "story") => "Messenger Stories",
        ("messenger", "messenger_home") => "Messenger inbox",
        ("audience_network", "classic") => "Audience Network",
        ("audience_network", "rewarded_video") => "Audience Network rewarded videos",
        ("threads", "threads_stream") => "Threads feed",
        _ => "",
    };
    if known.is_empty() { format!("{} {}", crate::model::humanize(platform), position.replace('_', " ")) } else { known.to_string() }
}

/// A rule's placements: a short title and the full list.
fn describe(spec: &Value) -> (String, String) {
    let mut names = Vec::new();
    let mut positions = Vec::new();
    for platform in ["facebook", "instagram", "messenger", "audience_network", "threads"] {
        for p in spec.get(format!("{platform}_positions")).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            names.push(position_name(platform, p));
            positions.push(p.to_string());
        }
    }
    if names.is_empty() {
        return ("Everything else".into(), "Every placement the lines above do not take (feeds and the rest)".into());
    }
    let has = |ps: &[&str]| positions.iter().any(|p| ps.contains(&p.as_str()));
    let title = if has(&["story", "reels", "facebook_reels"]) {
        "Stories & Reels".to_string()
    } else if has(&["right_hand_column", "search"]) {
        "Right column & search".to_string()
    } else if names.len() <= 2 {
        names.join(", ")
    } else {
        format!("{}, {} +{}", names[0], names[1], names.len() - 2)
    };
    (title, names.join(", "))
}

fn label_names(item: &Value) -> Vec<String> {
    item.get("adlabels").and_then(Value::as_array).into_iter().flatten().filter_map(|l| str_of(l, "name")).collect()
}

fn media_of_item(item: &Value, video: bool) -> Option<MediaRef> {
    if video {
        let id = str_of(item, "video_id")?;
        Some(MediaRef::Video { id, thumbnail: str_of(item, "thumbnail_url").unwrap_or_default() })
    } else {
        Some(MediaRef::Image { hash: str_of(item, "hash")? })
    }
}

/// The image or video a rule shows, and its label.
fn rule_media(afs: &Value, rule: &Value) -> (Option<MediaRef>, String) {
    for (label_key, list_key, video) in [("image_label", "images", false), ("video_label", "videos", true)] {
        let Some(label) = rule.get(label_key).and_then(|l| str_of(l, "name")) else { continue };
        let found = afs.get(list_key).and_then(Value::as_array).into_iter().flatten().find(|i| label_names(i).contains(&label));
        return (found.and_then(|i| media_of_item(i, video)), label);
    }
    (None, String::new())
}

/// The lines of an ad's media (empty for an existing post, whose media cannot change).
pub fn slots(cr: &Obj) -> Vec<Slot> {
    if cr.get("object_story_id").is_some() || cr.get("source_instagram_media_id").is_some() {
        return Vec::new();
    }
    let all = |media: Option<MediaRef>, name: String, editable: bool| Slot {
        rule: None,
        title: "All placements".into(),
        places: "Every placement".into(),
        media,
        name,
        editable,
    };
    if let Some(afs) = cr.get("asset_feed_spec").filter(|a| a.is_object()) {
        let rules: Vec<&Value> = afs.get("asset_customization_rules").and_then(Value::as_array).into_iter().flatten().collect();
        if !rules.is_empty() {
            let mut lines: Vec<(i64, Slot)> = rules
                .iter()
                .enumerate()
                .map(|(i, r)| {
                    let (title, places) = describe(r.get("customization_spec").unwrap_or(&Value::Null));
                    let (media, name) = rule_media(afs, r);
                    let priority = r.get("priority").and_then(Value::as_i64).unwrap_or(i as i64 + 1);
                    (priority, Slot { rule: Some(i), title, places, media, name, editable: true })
                })
                .collect();
            lines.sort_by_key(|(p, _)| *p);
            return lines.into_iter().map(|(_, s)| s).collect();
        }
        let items: Vec<(MediaRef, String)> = [("images", false), ("videos", true)]
            .into_iter()
            .flat_map(|(k, video)| afs.get(k).and_then(Value::as_array).into_iter().flatten().map(move |i| (i, video)))
            .filter_map(|(i, video)| media_of_item(i, video).map(|m| (m, label_names(i).into_iter().next().unwrap_or_default())))
            .collect();
        return match items.len() {
            0 => vec![all(None, String::new(), true)],
            1 => vec![all(Some(items[0].0.clone()), items[0].1.clone(), true)],
            n => vec![Slot {
                rule: None,
                title: format!("Meta picks among {n}"),
                places: "Every placement: Meta chooses the image or video (dynamic creative)".into(),
                media: Some(items[0].0.clone()),
                name: String::new(),
                editable: false,
            }],
        };
    }
    let story = cr.get("object_story_spec").cloned().unwrap_or(Value::Null);
    if let Some(ld) = story.get("link_data") {
        return vec![all(str_of(ld, "image_hash").map(|hash| MediaRef::Image { hash }), String::new(), true)];
    }
    if let Some(vd) = story.get("video_data") {
        let m = str_of(vd, "video_id").map(|id| MediaRef::Video { id, thumbnail: str_of(vd, "image_url").unwrap_or_default() });
        return vec![all(m, String::new(), true)];
    }
    Vec::new()
}

/// Every label name used in an asset feed (to make new ones unique).
fn all_labels(afs: &Value) -> HashSet<String> {
    let mut out = HashSet::new();
    for k in ["images", "videos", "bodies", "titles", "descriptions", "link_urls"] {
        for item in afs.get(k).and_then(Value::as_array).into_iter().flatten() {
            out.extend(label_names(item));
        }
    }
    out
}

fn fresh_label(afs: &Value, video: bool) -> String {
    let used = all_labels(afs);
    let stem = if video { "mae_video" } else { "mae_image" };
    (1..).map(|n| format!("{stem}_{n}")).find(|l| !used.contains(l)).expect("a free label")
}

fn asset_value(m: &MediaRef, label: &str) -> Value {
    match m {
        MediaRef::Image { hash } => json!({ "hash": hash, "adlabels": [{ "name": label }] }),
        // The cover is refreshed from the video right before the creative is created.
        MediaRef::Video { id, thumbnail } => json!({ "video_id": id, "thumbnail_url": thumbnail, "adlabels": [{ "name": label }] }),
    }
}

/// Keep only the images and videos some rule shows, and say which formats the feed has.
fn tidy_media(afs: &mut Value) {
    let used: HashSet<String> = afs
        .get("asset_customization_rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|r| ["image_label", "video_label"].into_iter().filter_map(move |k| r.get(k).and_then(|l| str_of(l, "name"))))
        .collect();
    for k in ["images", "videos"] {
        if let Some(Value::Array(list)) = afs.get_mut(k) {
            list.retain(|i| label_names(i).iter().any(|l| used.contains(l)));
            if list.is_empty() {
                afs.as_object_mut().unwrap().remove(k);
            }
        }
    }
    let has = |k: &str| afs.get(k).and_then(Value::as_array).is_some_and(|l| !l.is_empty());
    let format = match (has("images"), has("videos")) {
        (true, false) => "SINGLE_IMAGE",
        (false, true) => "SINGLE_VIDEO",
        _ => "AUTOMATIC_FORMAT",
    };
    afs["ad_formats"] = json!([format]);
}

/// The texts of a story spec's link or video data, moved into an asset feed with one
/// image or video (`label`) shown by two rules: Stories & Reels, and everything else.
fn story_to_feed(cr: &mut Obj, current: Option<&MediaRef>) -> Result<()> {
    let Some(Value::Object(mut story)) = cr.get("object_story_spec").cloned() else { bail!("this creative has no story spec") };
    let (data, video) = match (story.remove("link_data"), story.remove("video_data")) {
        (Some(d), _) => (d, false),
        (None, Some(d)) => (d, true),
        _ => bail!("this creative has no link or video data to move"),
    };
    let text = |k: &str| str_of(&data, k);
    let link = if video { data.pointer("/call_to_action/value/link").and_then(Value::as_str).map(str::to_string) } else { text("link") };
    let mut feed = json!({
        "ad_formats": ["AUTOMATIC_FORMAT"],
        "optimization_type": "PLACEMENT",
        "asset_customization_rules": [
            { "priority": 1, "customization_spec": stories_spec() },
            { "priority": 2, "customization_spec": rest_spec() },
        ],
    });
    let put = |feed: &mut Value, key: &str, field: &str, v: Option<String>| {
        if let Some(v) = v {
            feed[key] = json!([{ field: v }]);
        }
    };
    put(&mut feed, "bodies", "text", text("message"));
    put(&mut feed, "titles", "text", if video { text("title") } else { text("name") });
    put(&mut feed, "descriptions", "text", if video { text("link_description") } else { text("description") });
    put(&mut feed, "link_urls", "website_url", link);
    if let Some(cta) = data.pointer("/call_to_action/type").and_then(Value::as_str) {
        feed["call_to_action_types"] = json!([cta]);
    }
    if let Some(m) = current {
        let label = fresh_label(&feed, m.is_video());
        let (list, label_key) = if m.is_video() { ("videos", "video_label") } else { ("images", "image_label") };
        feed[list] = json!([asset_value(m, &label)]);
        for r in feed["asset_customization_rules"].as_array_mut().unwrap() {
            r[label_key] = json!({ "name": label });
        }
    }
    tidy_media(&mut feed);
    cr.insert("object_story_spec".into(), Value::Object(story));
    cr.insert("asset_feed_spec".into(), feed);
    Ok(())
}

/// Different media for Stories & Reels: a creative with one image or video for every
/// placement gets two lines (Stories & Reels, everything else), both showing it for now.
pub fn split_for_stories(cr: &mut Obj) -> Result<()> {
    let lines = slots(cr);
    let [only] = lines.as_slice() else { bail!("this ad already has its media per placement") };
    if only.rule.is_some() || !only.editable {
        bail!("this ad's media cannot be split here");
    }
    if cr.get("asset_feed_spec").is_some_and(Value::is_object) {
        let afs = cr.get_mut("asset_feed_spec").unwrap();
        let mut rules = vec![json!({ "priority": 1, "customization_spec": stories_spec() }), json!({ "priority": 2, "customization_spec": rest_spec() })];
        if let Some(m) = &only.media {
            let label = fresh_label(afs, m.is_video());
            let (list, label_key) = if m.is_video() { ("videos", "video_label") } else { ("images", "image_label") };
            afs[list] = json!([asset_value(m, &label)]);
            for r in &mut rules {
                r[label_key] = json!({ "name": label });
            }
        }
        afs["asset_customization_rules"] = Value::Array(rules);
        afs["optimization_type"] = json!("PLACEMENT");
        tidy_media(afs);
        return Ok(());
    }
    story_to_feed(cr, only.media.as_ref())
}

/// Put an image or video on the placements of rule `rule` (None: every placement).
pub fn set_slot_media(cr: &mut Obj, rule: Option<usize>, m: &MediaRef) -> Result<()> {
    let Some(rule) = rule else {
        // One image or video for every placement: in place when the creative keeps the
        // same kind of media, otherwise as a feed with both lines showing it.
        let story = cr.get_mut("object_story_spec").and_then(Value::as_object_mut);
        match (story, m) {
            (Some(s), MediaRef::Image { hash }) if s.get("link_data").is_some() => {
                let ld = s.get_mut("link_data").and_then(Value::as_object_mut).unwrap();
                ld.remove("picture");
                ld.insert("image_hash".into(), json!(hash));
                return Ok(());
            }
            (Some(s), MediaRef::Video { id, thumbnail }) if s.get("video_data").is_some() => {
                let vd = s.get_mut("video_data").and_then(Value::as_object_mut).unwrap();
                vd.insert("video_id".into(), json!(id));
                vd.remove("image_hash");
                if !thumbnail.is_empty() {
                    vd.insert("image_url".into(), json!(thumbnail));
                }
                return Ok(());
            }
            _ => {}
        }
        if cr.get("asset_feed_spec").is_some_and(Value::is_object) && slots(cr).iter().all(|s| s.rule.is_none() && s.editable) {
            let afs = cr.get_mut("asset_feed_spec").unwrap();
            let label = fresh_label(afs, m.is_video());
            let list = if m.is_video() { "videos" } else { "images" };
            let other = if m.is_video() { "images" } else { "videos" };
            afs.as_object_mut().unwrap().remove(other);
            afs[list] = json!([asset_value(m, &label)]);
            afs["ad_formats"] = json!([if m.is_video() { "SINGLE_VIDEO" } else { "SINGLE_IMAGE" }]);
            return Ok(());
        }
        story_to_feed(cr, Some(m))?;
        return set_slot_media(cr, Some(0), m);
    };
    let Some(afs) = cr.get_mut("asset_feed_spec").filter(|a| a.is_object()) else { bail!("this creative has no media per placement") };
    if afs.get("asset_customization_rules").and_then(Value::as_array).is_none_or(|r| r.len() <= rule) {
        bail!("no such line of media");
    }
    // The same image or video already in the feed keeps its label; a new one gets one.
    let list_key = if m.is_video() { "videos" } else { "images" };
    let existing = afs
        .get(list_key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|i| media_of_item(i, m.is_video()).is_some_and(|x| x.key() == m.key()))
        .and_then(|i| label_names(i).into_iter().next());
    let label = match existing {
        Some(l) => l,
        None => {
            let l = fresh_label(afs, m.is_video());
            match afs.get_mut(list_key) {
                Some(Value::Array(list)) => list.push(asset_value(m, &l)),
                _ => afs[list_key] = json!([asset_value(m, &l)]),
            }
            l
        }
    };
    let r = &mut afs["asset_customization_rules"][rule];
    let r = r.as_object_mut().expect("a rule is an object");
    r.remove("image_label");
    r.remove("video_label");
    r.insert(if m.is_video() { "video_label".into() } else { "image_label".into() }, json!({ "name": label }));
    tidy_media(afs);
    Ok(())
}

/// Meta assigns label ids and returns them; a new creative names its labels only, and
/// leaves out texts left empty. Applied to what is sent when a creative is created.
pub fn clean_for_create(afs: &mut Value) {
    let strip = |l: &mut Value| {
        if let Some(o) = l.as_object_mut() {
            o.remove("id");
        }
    };
    for k in ["images", "videos", "bodies", "titles", "descriptions", "link_urls"] {
        if let Some(Value::Array(list)) = afs.get_mut(k) {
            for item in list.iter_mut() {
                for l in item.get_mut("adlabels").and_then(Value::as_array_mut).into_iter().flatten() {
                    strip(l);
                }
            }
            let field = if k == "link_urls" { "website_url" } else { "text" };
            if k != "images" && k != "videos" {
                list.retain(|i| i.get(field).and_then(Value::as_str).is_some_and(|t| !t.trim().is_empty()));
            }
            if list.is_empty() {
                afs.as_object_mut().unwrap().remove(k);
            }
        }
    }
    for r in afs.get_mut("asset_customization_rules").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(o) = r.as_object_mut() {
            for (k, v) in o.iter_mut() {
                if k.ends_with("_label") {
                    strip(v);
                }
            }
        }
    }
}

/// What an ad's lines of media show, to tell whether its media changed.
pub fn media_summary(cr: &Obj) -> Vec<(String, Option<String>)> {
    slots(cr).into_iter().map(|s| (s.title, s.media.map(|m| m.key()))).collect()
}

/// Video ids a creative's create call carries (story spec and asset feed).
pub fn video_ids(params: &Obj) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(id) = params.get("object_story_spec").and_then(|s| s.get("video_data")).and_then(|d| str_of(d, "video_id")) {
        out.push(id);
    }
    for v in params.get("asset_feed_spec").and_then(|a| a.get("videos")).and_then(Value::as_array).into_iter().flatten() {
        if let Some(id) = str_of(v, "video_id")
            && !out.contains(&id)
        {
            out.push(id);
        }
    }
    out
}

/// The images and videos the account's downloaded ads use, newest ads first: what can be
/// put in an ad without asking Meta.
pub fn used_media(ws: &Workspace) -> Vec<LibItem> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |m: MediaRef, name: String, out: &mut Vec<LibItem>| {
        if !seen.insert(m.key()) {
            return;
        }
        let (width, height) = match &m {
            MediaRef::Image { hash } => ws.images.get(hash).map_or((0, 0), |i| (i.width, i.height)),
            MediaRef::Video { .. } => (0, 0),
        };
        out.push(LibItem { media: m, name, width, height });
    };
    for c in ws.of_kind(Kind::Creative) {
        let cr = &c.local;
        if let Some(afs) = cr.get("asset_feed_spec") {
            for (k, video) in [("images", false), ("videos", true)] {
                for item in afs.get(k).and_then(Value::as_array).into_iter().flatten() {
                    if let Some(m) = media_of_item(item, video) {
                        let name = label_names(item).into_iter().next().unwrap_or_else(|| c.name().to_string());
                        add(m, name, &mut out);
                    }
                }
            }
        }
        let story = cr.get("object_story_spec").cloned().unwrap_or(Value::Null);
        if let Some(h) = story.get("link_data").and_then(|d| str_of(d, "image_hash")) {
            add(MediaRef::Image { hash: h }, c.name().to_string(), &mut out);
        }
        if let Some(vd) = story.get("video_data")
            && let Some(id) = str_of(vd, "video_id")
        {
            add(MediaRef::Video { id, thumbnail: str_of(vd, "image_url").unwrap_or_default() }, c.name().to_string(), &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> Obj {
        v.as_object().unwrap().clone()
    }

    /// As Ads Manager builds a single-image ad with media per placement (ids shortened).
    fn pac() -> Obj {
        obj(json!({
            "object_story_spec": {"page_id": "p", "instagram_user_id": "ig"},
            "asset_feed_spec": {
                "images": [
                    {"hash": "h_story", "adlabels": [{"id": "1", "name": "img_story"}]},
                    {"hash": "h_feed", "adlabels": [{"id": "2", "name": "img_feed"}]}
                ],
                "bodies": [{"text": "Hi", "adlabels": [{"id": "3", "name": "body1"}]}],
                "link_urls": [{"website_url": "https://a.com", "adlabels": [{"id": "4", "name": "link1"}]}],
                "asset_customization_rules": [
                    {"priority": 3, "customization_spec": {"age_min": 13, "age_max": 65},
                     "image_label": {"id": "2", "name": "img_feed"}, "body_label": {"id": "3", "name": "body1"}},
                    {"priority": 1, "customization_spec": {"publisher_platforms": ["facebook", "instagram"],
                        "facebook_positions": ["story", "facebook_reels"], "instagram_positions": ["story", "reels", "ig_search"]},
                     "image_label": {"id": "1", "name": "img_story"}, "body_label": {"id": "3", "name": "body1"}},
                    {"priority": 2, "customization_spec": {"publisher_platforms": ["facebook"], "facebook_positions": ["right_hand_column", "search"]},
                     "image_label": {"id": "2", "name": "img_feed"}}
                ],
                "ad_formats": ["SINGLE_IMAGE"],
                "call_to_action_types": ["LEARN_MORE"],
                "optimization_type": "PLACEMENT"
            }
        }))
    }

    fn img(h: &str) -> MediaRef {
        MediaRef::Image { hash: h.into() }
    }

    fn vid(id: &str) -> MediaRef {
        MediaRef::Video { id: id.into(), thumbnail: format!("https://t/{id}.jpg") }
    }

    #[test]
    fn lines_follow_the_rules_by_priority() {
        let lines = slots(&pac());
        let titles: Vec<&str> = lines.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Stories & Reels", "Right column & search", "Everything else"]);
        assert_eq!(lines[0].media, Some(img("h_story")));
        assert_eq!(lines[0].rule, Some(1));
        assert_eq!(lines[2].media, Some(img("h_feed")));
        assert!(lines[0].places.contains("Instagram search results"));
    }

    #[test]
    fn a_video_for_stories_keeps_the_rest() {
        let mut cr = pac();
        set_slot_media(&mut cr, Some(1), &vid("v9")).unwrap();
        let lines = slots(&cr);
        assert_eq!(lines[0].media, Some(vid("v9")));
        assert_eq!(lines[1].media, Some(img("h_feed")));
        let afs = &cr["asset_feed_spec"];
        // The story image is no longer used by any line: gone. Image and video: automatic.
        assert_eq!(afs["images"].as_array().unwrap().len(), 1);
        assert_eq!(afs["videos"][0]["thumbnail_url"], json!("https://t/v9.jpg"));
        assert_eq!(afs["ad_formats"], json!(["AUTOMATIC_FORMAT"]));
        assert!(afs["asset_customization_rules"][1].get("image_label").is_none());
        // The same image again reuses its label.
        set_slot_media(&mut cr, Some(1), &img("h_feed")).unwrap();
        assert_eq!(cr["asset_feed_spec"]["images"].as_array().unwrap().len(), 1);
        assert!(cr["asset_feed_spec"].get("videos").is_none());
        assert_eq!(cr["asset_feed_spec"]["ad_formats"], json!(["SINGLE_IMAGE"]));
    }

    #[test]
    fn a_new_ad_starts_with_two_empty_lines() {
        let cr = obj(json!({"object_story_spec": {"page_id": "p"}, "asset_feed_spec": blank_feed()}));
        let lines = slots(&cr);
        assert_eq!(lines.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["Stories & Reels", "Everything else"]);
        assert!(lines.iter().all(|s| s.media.is_none() && s.editable));
        let mut cr = cr;
        set_slot_media(&mut cr, Some(0), &vid("v1")).unwrap();
        set_slot_media(&mut cr, Some(1), &img("h1")).unwrap();
        let lines = slots(&cr);
        assert_eq!(lines[0].media, Some(vid("v1")));
        assert_eq!(lines[1].media, Some(img("h1")));
    }

    #[test]
    fn single_image_ads_change_in_place_or_split() {
        let link = obj(json!({"object_story_spec": {"page_id": "p", "link_data": {
            "message": "Hi", "name": "Title", "link": "https://a.com", "image_hash": "h0",
            "call_to_action": {"type": "SHOP_NOW", "value": {"link": "https://a.com"}}}}}));
        assert_eq!(slots(&link)[0].title, "All placements");
        let mut cr = link.clone();
        set_slot_media(&mut cr, None, &img("h1")).unwrap();
        assert_eq!(cr["object_story_spec"]["link_data"]["image_hash"], json!("h1"));

        // A video where there was an image: a feed, both lines showing it, texts kept.
        let mut cr = link.clone();
        set_slot_media(&mut cr, None, &vid("v1")).unwrap();
        assert!(cr["object_story_spec"].get("link_data").is_none());
        let afs = &cr["asset_feed_spec"];
        assert_eq!(afs["bodies"], json!([{"text": "Hi"}]));
        assert_eq!(afs["titles"], json!([{"text": "Title"}]));
        assert_eq!(afs["call_to_action_types"], json!(["SHOP_NOW"]));
        assert!(slots(&cr).iter().all(|s| s.media == Some(vid("v1"))));

        // "Different media for Stories & Reels".
        let mut cr = link;
        split_for_stories(&mut cr).unwrap();
        let lines = slots(&cr);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|s| s.media == Some(img("h0"))));
    }

    #[test]
    fn create_sends_label_names_only_and_no_empty_texts() {
        let mut afs = pac()["asset_feed_spec"].clone();
        afs["titles"] = json!([{"text": ""}]);
        clean_for_create(&mut afs);
        assert_eq!(afs["images"][0]["adlabels"], json!([{"name": "img_story"}]));
        assert_eq!(afs["asset_customization_rules"][0]["image_label"], json!({"name": "img_feed"}));
        assert!(afs.get("titles").is_none());
    }

    #[test]
    fn dynamic_creatives_are_not_edited_here() {
        let cr = obj(json!({"asset_feed_spec": {"images": [{"hash": "a"}, {"hash": "b"}], "ad_formats": ["SINGLE_IMAGE"]}}));
        let lines = slots(&cr);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].editable);
        assert!(slots(&obj(json!({"object_story_id": "1_2"}))).is_empty());
    }
}
