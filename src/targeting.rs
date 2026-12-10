//! An ad set's targeting, attribution and frequency cap as people read them (places,
//! ages, interests, placements…) and the edits the Properties panel makes to them.
//! Everything works on the JSON Meta uses, so keys the editor does not know survive
//! every edit.

use serde_json::{Map, Value, json};

use crate::model::humanize;

type Obj = Map<String, Value>;

// ---------------------------------------------------------------------------
// Chips: one place, interest or audience, and where it sits in the JSON
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Spot {
    /// A list in `geo_locations` (or `excluded_geo_locations`) and the index in it.
    Place { exclude: bool, list: String, index: usize },
    /// `flexible_spec[group]` (None: `exclusions`), the category key and the index.
    Detail { group: Option<usize>, key: String, index: usize },
    /// `custom_audiences` (or `excluded_custom_audiences`) and the index.
    Audience { exclude: bool, index: usize },
}

#[derive(Clone, Debug)]
pub struct Chip {
    pub label: String,
    /// Gray text after the label: "city · Paraná, Brazil · +10 mi".
    pub detail: String,
    pub spot: Spot,
}

fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Meta's id of a list item: `{"id": …}`, `{"key": …}`, or the string itself.
fn item_id(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => {
            let id = text(v, "id");
            if id.is_empty() { text(v, "key") } else { id }
        }
    }
}

fn obj_mut<'a>(o: &'a mut Obj, key: &str) -> &'a mut Obj {
    let slot = o.entry(key).or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = json!({});
    }
    slot.as_object_mut().expect("just made an object")
}

fn array_mut<'a>(o: &'a mut Obj, key: &str) -> &'a mut Vec<Value> {
    let slot = o.entry(key).or_insert_with(|| json!([]));
    if !slot.is_array() {
        *slot = json!([]);
    }
    slot.as_array_mut().expect("just made an array")
}

/// Edit the targeting as an object (a missing or odd targeting starts empty).
fn edit(t: &Value, f: impl FnOnce(&mut Obj)) -> Value {
    let mut o = t.as_object().cloned().unwrap_or_default();
    f(&mut o);
    Value::Object(o)
}

// ---------------------------------------------------------------------------
// Places
// ---------------------------------------------------------------------------

/// Lists of `geo_locations` that hold places, and what one of their places is called.
const GEO_LISTS: &[(&str, &str)] = &[
    ("countries", "country"),
    ("country_groups", "group of countries"),
    ("regions", "region"),
    ("cities", "city"),
    ("subcities", "district"),
    ("neighborhoods", "neighborhood"),
    ("zips", "postcode"),
    ("geo_markets", "market"),
    ("metro_areas", "metro area"),
    ("electoral_districts", "electoral district"),
    ("large_geo_areas", "area"),
    ("medium_geo_areas", "area"),
    ("small_geo_areas", "area"),
    ("places", "place"),
    ("custom_locations", "pin"),
];

fn geo_key(exclude: bool) -> &'static str {
    if exclude { "excluded_geo_locations" } else { "geo_locations" }
}

fn distance(v: &Value) -> Option<String> {
    let r = v.get("radius").and_then(Value::as_f64).filter(|r| *r > 0.0)?;
    let unit = match text(v, "distance_unit").as_str() {
        "kilometer" => "km",
        _ => "mi",
    };
    Some(format!("+{r} {unit}"))
}

/// The places targeted (or excluded), in the order Meta lists them.
pub fn places(t: &Value, exclude: bool) -> Vec<Chip> {
    let Some(geo) = t.get(geo_key(exclude)).and_then(Value::as_object) else { return Vec::new() };
    let mut out = Vec::new();
    for (list, kind) in GEO_LISTS {
        let Some(items) = geo.get(*list).and_then(Value::as_array) else { continue };
        for (index, v) in items.iter().enumerate() {
            let spot = Spot::Place { exclude, list: list.to_string(), index };
            let (label, mut detail) = match *list {
                "countries" => (country_name(&item_id(v)).to_string(), vec![kind.to_string()]),
                "country_groups" => (humanize(&item_id(v)), vec![kind.to_string()]),
                "custom_locations" => {
                    let name = [text(v, "name"), text(v, "address_string")].into_iter().find(|s| !s.is_empty());
                    let label = name.unwrap_or_else(|| format!("{}, {}", text(v, "latitude"), text(v, "longitude")));
                    (label, vec![kind.to_string()])
                }
                _ => {
                    let name = text(v, "name");
                    let mut detail = vec![kind.to_string()];
                    let region = text(v, "region");
                    let country = text(v, "country");
                    let where_ = [region, if country.is_empty() { String::new() } else { country_name(&country).to_string() }]
                        .into_iter()
                        .filter(|s| !s.is_empty() && *s != name)
                        .collect::<Vec<_>>()
                        .join(", ");
                    if !where_.is_empty() {
                        detail.push(where_);
                    }
                    (if name.is_empty() { item_id(v) } else { name }, detail)
                }
            };
            if let Some(d) = distance(v) {
                detail.push(d);
            }
            out.push(Chip { label, detail: detail.join(" · "), spot });
        }
    }
    out
}

/// Places that take a radius: cities and pins.
pub fn takes_radius(spot: &Spot) -> bool {
    matches!(spot, Spot::Place { list, .. } if list == "cities" || list == "custom_locations" || list == "places")
}

fn place_item<'a>(t: &'a Value, spot: &Spot) -> Option<&'a Value> {
    let Spot::Place { exclude, list, index } = spot else { return None };
    t.get(geo_key(*exclude))?.get(list.as_str())?.get(*index)
}

/// Radius around a city or pin and its unit ("kilometer" or "mile").
pub fn radius(t: &Value, spot: &Spot) -> Option<(f64, String)> {
    let v = place_item(t, spot)?;
    let r = v.get("radius").and_then(Value::as_f64)?;
    let unit = if text(v, "distance_unit") == "kilometer" { "kilometer" } else { "mile" };
    Some((r, unit.to_string()))
}

/// Meta's range for a radius: cities 17–80 km (10–50 mi), pins from 1.
pub fn radius_range(spot: &Spot, unit: &str) -> (f64, f64) {
    let city = matches!(spot, Spot::Place { list, .. } if list == "cities");
    match (city, unit) {
        (true, "kilometer") => (17.0, 80.0),
        (true, _) => (10.0, 50.0),
        (false, "kilometer") => (1.0, 80.0),
        (false, _) => (1.0, 50.0),
    }
}

pub fn set_radius(t: &Value, spot: &Spot, r: f64, unit: &str) -> Value {
    let Spot::Place { exclude, list, index } = spot else { return t.clone() };
    edit(t, |o| {
        let geo = obj_mut(o, geo_key(*exclude));
        if let Some(item) = array_mut(geo, list).get_mut(*index).and_then(Value::as_object_mut) {
            item.insert("radius".into(), json!(r));
            item.insert("distance_unit".into(), json!(unit));
        }
    })
}

/// The radius Ads Manager gives a new city: 40 km, or 25 mi when the other cities of
/// the targeting are in miles.
fn default_radius(geo: &Obj) -> (u32, &'static str) {
    let miles = geo.get("cities").and_then(Value::as_array).is_some_and(|c| c.iter().any(|v| text(v, "distance_unit") == "mile"));
    if miles { (25, "mile") } else { (40, "kilometer") }
}

/// "People living in or recently in these places", from `location_types`.
pub fn location_types_text(t: &Value) -> Option<String> {
    let types = t.pointer("/geo_locations/location_types")?.as_array()?;
    let has = |k: &str| types.iter().any(|v| v.as_str() == Some(k));
    let mut parts: Vec<&str> = Vec::new();
    for (k, phrase) in [("home", "living in"), ("recent", "recently in"), ("frequently_in", "often in"), ("travel_in", "traveling in")] {
        if has(k) {
            parts.push(phrase);
        }
    }
    let joined = match parts.as_slice() {
        [] => return None,
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    };
    Some(format!("People {joined} these places"))
}

// ---------------------------------------------------------------------------
// Detailed targeting
// ---------------------------------------------------------------------------

/// Categories of detailed targeting: Meta's key and how Ads Manager names it.
const DETAIL_CATEGORIES: &[(&str, &str)] = &[
    ("interests", "Interests"),
    ("behaviors", "Behaviors"),
    ("work_positions", "Job titles"),
    ("work_employers", "Employers"),
    ("industries", "Industries"),
    ("education_majors", "Fields of study"),
    ("education_schools", "Schools"),
    ("education_statuses", "Education level"),
    ("life_events", "Life events"),
    ("family_statuses", "Parents"),
    ("relationship_statuses", "Relationship status"),
    ("income", "Household income"),
    ("user_adclusters", "Interest clusters"),
];

/// Categories whose items are `{id, name}`: the ones a search result can be added to.
const ADDABLE: &[&str] = &[
    "interests",
    "behaviors",
    "work_positions",
    "work_employers",
    "industries",
    "education_majors",
    "education_schools",
    "life_events",
    "family_statuses",
    "income",
    "user_adclusters",
];

pub fn category_label(key: &str) -> String {
    DETAIL_CATEGORIES.iter().find(|(k, _)| *k == key).map(|(_, l)| l.to_string()).unwrap_or_else(|| humanize(key))
}

/// One "people who match" box: the categories in it, each with its items.
#[derive(Clone, Debug)]
pub struct Group {
    /// The group's place in `flexible_spec`; None for the exclusions.
    pub index: Option<usize>,
    pub categories: Vec<(String, Vec<Chip>)>,
}

fn group_of(g: &Value, index: Option<usize>) -> Group {
    let mut categories = Vec::new();
    let Some(o) = g.as_object() else { return Group { index, categories } };
    // Known categories in Ads Manager's order, then any other list.
    let mut keys: Vec<&String> = o.keys().collect();
    keys.sort_by_key(|k| DETAIL_CATEGORIES.iter().position(|(c, _)| c == k).unwrap_or(usize::MAX));
    for key in keys {
        let Some(items) = o.get(key).and_then(Value::as_array) else { continue };
        let chips = items
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let name = text(v, "name");
                Chip {
                    label: if name.is_empty() { format!("#{}", item_id(v)) } else { name },
                    detail: String::new(),
                    spot: Spot::Detail { group: index, key: key.clone(), index: i },
                }
            })
            .collect::<Vec<_>>();
        if !chips.is_empty() {
            categories.push((category_label(key), chips));
        }
    }
    Group { index, categories }
}

/// The `flexible_spec` groups in order (people must match each of them), then the
/// exclusions when there are any.
pub fn detailed(t: &Value) -> Vec<Group> {
    let mut out: Vec<Group> = t
        .get("flexible_spec")
        .and_then(Value::as_array)
        .map(|gs| gs.iter().enumerate().map(|(i, g)| group_of(g, Some(i))).filter(|g| !g.categories.is_empty()).collect())
        .unwrap_or_default();
    if let Some(ex) = t.get("exclusions") {
        let g = group_of(ex, None);
        if !g.categories.is_empty() {
            out.push(g);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Custom audiences
// ---------------------------------------------------------------------------

fn audience_key(exclude: bool) -> &'static str {
    if exclude { "excluded_custom_audiences" } else { "custom_audiences" }
}

pub fn audiences(t: &Value, exclude: bool) -> Vec<Chip> {
    let Some(items) = t.get(audience_key(exclude)).and_then(Value::as_array) else { return Vec::new() };
    items
        .iter()
        .enumerate()
        .map(|(index, v)| {
            let name = text(v, "name");
            Chip { label: if name.is_empty() { item_id(v) } else { name }, detail: String::new(), spot: Spot::Audience { exclude, index } }
        })
        .collect()
}

/// Include (`Some(false)`), exclude (`Some(true)`) or drop (`None`) an audience. It
/// is first taken out of both lists, so it never sits in both.
pub fn set_audience(t: &Value, id: &str, name: &str, exclude: Option<bool>) -> Value {
    edit(t, |o| {
        for key in [audience_key(false), audience_key(true)] {
            if let Some(Value::Array(list)) = o.get_mut(key) {
                list.retain(|a| item_id(a) != id);
                if list.is_empty() {
                    o.remove(key);
                }
            }
        }
        if let Some(ex) = exclude {
            array_mut(o, audience_key(ex)).push(json!({ "id": id, "name": name }));
        }
    })
}

// ---------------------------------------------------------------------------
// Removing a chip
// ---------------------------------------------------------------------------

/// Take one chip out. Lists, groups and boxes left empty go too.
pub fn remove(t: &Value, spot: &Spot) -> Value {
    edit(t, |o| match spot {
        Spot::Place { exclude, list, index } => {
            let gk = geo_key(*exclude);
            let mut drop_box = false;
            if let Some(geo) = o.get_mut(gk).and_then(Value::as_object_mut) {
                if let Some(Value::Array(a)) = geo.get_mut(list.as_str()) {
                    if *index < a.len() {
                        a.remove(*index);
                    }
                    if a.is_empty() {
                        geo.remove(list.as_str());
                    }
                }
                drop_box = *exclude && !GEO_LISTS.iter().any(|(k, _)| geo.contains_key(*k));
            }
            if drop_box {
                o.remove(gk);
            }
        }
        Spot::Detail { group: Some(g), key, index } => {
            let mut drop_spec = false;
            if let Some(Value::Array(groups)) = o.get_mut("flexible_spec") {
                if let Some(grp) = groups.get_mut(*g).and_then(Value::as_object_mut)
                    && let Some(Value::Array(a)) = grp.get_mut(key.as_str())
                {
                    if *index < a.len() {
                        a.remove(*index);
                    }
                    if a.is_empty() {
                        grp.remove(key.as_str());
                    }
                }
                groups.retain(|grp| grp.as_object().is_none_or(|g| !g.is_empty()));
                drop_spec = groups.is_empty();
            }
            if drop_spec {
                o.remove("flexible_spec");
            }
        }
        Spot::Detail { group: None, key, index } => {
            let mut drop_box = false;
            if let Some(ex) = o.get_mut("exclusions").and_then(Value::as_object_mut) {
                if let Some(Value::Array(a)) = ex.get_mut(key.as_str()) {
                    if *index < a.len() {
                        a.remove(*index);
                    }
                    if a.is_empty() {
                        ex.remove(key.as_str());
                    }
                }
                drop_box = ex.is_empty();
            }
            if drop_box {
                o.remove("exclusions");
            }
        }
        Spot::Audience { exclude, index } => {
            let key = audience_key(*exclude);
            if let Some(Value::Array(a)) = o.get_mut(key) {
                if *index < a.len() {
                    a.remove(*index);
                }
                if a.is_empty() {
                    o.remove(key);
                }
            }
        }
    })
}

/// The JSON item at a chip's place.
fn item_at<'a>(t: &'a Value, spot: &Spot) -> Option<&'a Value> {
    match spot {
        Spot::Place { exclude, list, index } => t.get(geo_key(*exclude))?.get(list.as_str())?.get(*index),
        Spot::Detail { group: Some(g), key, index } => t.get("flexible_spec")?.get(*g)?.get(key.as_str())?.get(*index),
        Spot::Detail { group: None, key, index } => t.get("exclusions")?.get(key.as_str())?.get(*index),
        Spot::Audience { exclude, index } => t.get(audience_key(*exclude))?.get(*index),
    }
}

/// Take out every place, interest, behavior… or custom audience with this id (or key),
/// included or excluded, wherever it sits.
pub fn remove_id(t: &Value, id: &str) -> Value {
    let mut t = t.clone();
    loop {
        let spots: Vec<Spot> = [false, true]
            .into_iter()
            .flat_map(|ex| places(&t, ex).into_iter().chain(audiences(&t, ex)))
            .chain(detailed(&t).into_iter().flat_map(|g| g.categories.into_iter().flat_map(|(_, chips)| chips)))
            .map(|c| c.spot)
            .collect();
        match spots.into_iter().find(|s| item_at(&t, s).is_some_and(|v| item_id(v) == id)) {
            Some(s) => t = remove(&t, &s),
            None => return t,
        }
    }
}

// ---------------------------------------------------------------------------
// Search results and adding them
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SearchWhat {
    /// Countries, regions, cities, postcodes…
    Places,
    /// Interests, behaviors, job titles…
    Detailed,
}

/// Which search an answer is for: (kind, ad account, query in lowercase).
pub type SearchKey = (SearchWhat, String, String);

pub fn search_key(what: SearchWhat, account: &str, q: &str) -> SearchKey {
    (what, account.to_string(), q.trim().to_lowercase())
}

/// Meta's answers to searches already made this session (the editor's window and `mae
/// mcp` each keep theirs): the same search again is answered from here, without a call.
#[derive(Debug, Default)]
pub struct SearchCache(std::collections::HashMap<SearchKey, Vec<Found>>);

impl SearchCache {
    pub fn get(&self, key: &SearchKey) -> Option<&Vec<Found>> {
        self.0.get(key)
    }

    pub fn put(&mut self, key: SearchKey, found: Vec<Found>) {
        self.0.insert(key, found);
    }
}

/// One search result.
#[derive(Clone, Debug)]
pub struct Found {
    pub what: SearchWhat,
    /// Meta's id ("key" for places).
    pub id: String,
    pub name: String,
    /// Places: country, region, city…; detailed targeting: interests, behaviors…
    pub category: String,
    /// "Paraná, Brazil" or "Interests › Business and industry".
    pub detail: String,
    /// Audience size Meta estimates (lower, upper).
    pub size: Option<(u64, u64)>,
    /// The result as Meta sent it (what adding needs: country, region…).
    pub raw: Value,
}

impl Found {
    /// Whether the editor knows where this result goes in the targeting.
    pub fn can_add(&self) -> bool {
        match self.what {
            SearchWhat::Places => place_list(&self.category).is_some(),
            SearchWhat::Detailed => ADDABLE.contains(&self.category.as_str()),
        }
    }
}

/// `geo_locations` list for a search result's type.
fn place_list(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "country" => "countries",
        "region" => "regions",
        "city" => "cities",
        "subcity" => "subcities",
        "neighborhood" => "neighborhoods",
        "zip" => "zips",
        "geo_market" => "geo_markets",
        "metro_area" => "metro_areas",
        "electoral_district" => "electoral_districts",
        "large_geo_area" => "large_geo_areas",
        "medium_geo_area" => "medium_geo_areas",
        "small_geo_area" => "small_geo_areas",
        _ => return None,
    })
}

/// Results of `GET /search?type=adgeolocation`.
pub fn found_places(resp: &Value) -> Vec<Found> {
    let Some(data) = resp.get("data").and_then(Value::as_array) else { return Vec::new() };
    data.iter()
        .map(|v| {
            let kind = text(v, "type");
            let country = text(v, "country_name");
            let region = text(v, "region");
            let name = text(v, "name");
            let detail = [region, country].into_iter().filter(|s| !s.is_empty() && *s != name).collect::<Vec<_>>().join(", ");
            Found { what: SearchWhat::Places, id: text(v, "key"), name, category: kind, detail, size: None, raw: v.clone() }
        })
        .filter(|f| !f.id.is_empty())
        .collect()
}

/// Results of `GET /act_<id>/targetingsearch`.
pub fn found_details(resp: &Value) -> Vec<Found> {
    let Some(data) = resp.get("data").and_then(Value::as_array) else { return Vec::new() };
    data.iter()
        .map(|v| {
            let path: Vec<String> = v
                .get("path")
                .and_then(Value::as_array)
                .map(|p| p.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            // The path ends with the item itself.
            let detail = path.iter().take(path.len().saturating_sub(1)).cloned().collect::<Vec<_>>().join(" › ");
            let size = match (v.get("audience_size_lower_bound").and_then(Value::as_u64), v.get("audience_size_upper_bound").and_then(Value::as_u64)) {
                (Some(a), Some(b)) => Some((a, b)),
                _ => None,
            };
            Found { what: SearchWhat::Detailed, id: text(v, "id"), name: text(v, "name"), category: text(v, "type"), detail, size, raw: v.clone() }
        })
        .filter(|f| !f.id.is_empty())
        .collect()
}

/// Whether a search result is already in the targeting: Some(true) excluded,
/// Some(false) included.
pub fn has(t: &Value, f: &Found) -> Option<bool> {
    let in_list = |v: Option<&Value>| v.and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| item_id(x) == f.id));
    match f.what {
        SearchWhat::Places => {
            let list = place_list(&f.category)?;
            [false, true].into_iter().find(|ex| in_list(t.get(geo_key(*ex)).and_then(|g| g.get(list))))
        }
        SearchWhat::Detailed => {
            let key = f.category.as_str();
            let included = t.get("flexible_spec").and_then(Value::as_array).is_some_and(|gs| gs.iter().any(|g| in_list(g.get(key))));
            if included {
                Some(false)
            } else if in_list(t.get("exclusions").and_then(|x| x.get(key))) {
                Some(true)
            } else {
                None
            }
        }
    }
}

/// Search Meta (read-only) for places, or for interests, behaviors, job titles…
pub fn search(g: &crate::api::Graph, account: &str, what: SearchWhat, q: &str) -> crate::api::GResult<Vec<Found>> {
    match what {
        SearchWhat::Places => {
            let types = r#"["country","region","city","subcity","neighborhood","zip","geo_market"]"#;
            let v = g.get(
                "search",
                &[("type", "adgeolocation".into()), ("q", q.into()), ("location_types", types.into()), ("limit", "25".into())],
            )?;
            Ok(found_places(&v))
        }
        SearchWhat::Detailed => {
            let v = g.get(&format!("{account}/targetingsearch"), &[("q", q.into()), ("limit", "25".into())])?;
            Ok(found_details(&v))
        }
    }
}

/// Add a place to the targeted (or excluded) places; nothing when it is already there.
pub fn add_place(t: &Value, f: &Found, exclude: bool) -> Value {
    let Some(list) = place_list(&f.category) else { return t.clone() };
    edit(t, |o| {
        let geo = obj_mut(o, geo_key(exclude));
        let (r, unit) = default_radius(geo);
        let items = array_mut(geo, list);
        if items.iter().any(|v| item_id(v) == f.id) {
            return;
        }
        let country = text(&f.raw, "country_code");
        items.push(match list {
            "cities" => {
                let mut v = json!({ "key": f.id, "name": f.name, "radius": r, "distance_unit": unit });
                if !country.is_empty() {
                    v["country"] = json!(country);
                }
                if let Some(reg) = f.raw.get("region").filter(|x| x.is_string()) {
                    v["region"] = reg.clone();
                }
                v
            }
            "countries" => json!(f.id),
            "subcities" | "neighborhoods" | "zips" => {
                let mut v = json!({ "key": f.id, "name": f.name });
                if !country.is_empty() {
                    v["country"] = json!(country);
                }
                if let Some(r) = f.raw.get("region").filter(|r| r.is_string()) {
                    v["region"] = r.clone();
                }
                v
            }
            "regions" => {
                let mut v = json!({ "key": f.id, "name": f.name });
                if !country.is_empty() {
                    v["country"] = json!(country);
                }
                v
            }
            _ => json!({ "key": f.id, "name": f.name }),
        });
    })
}

/// Add an interest, behavior… to the first "people who match" group, or to the
/// exclusions. Nothing when it is already there.
pub fn add_detail(t: &Value, f: &Found, exclude: bool) -> Value {
    if !ADDABLE.contains(&f.category.as_str()) {
        return t.clone();
    }
    edit(t, |o| {
        let group: &mut Obj = if exclude {
            obj_mut(o, "exclusions")
        } else {
            let groups = array_mut(o, "flexible_spec");
            if groups.first().is_none_or(|g| !g.is_object()) {
                groups.insert(0, json!({}));
            }
            groups[0].as_object_mut().expect("checked above")
        };
        let items = array_mut(group, &f.category);
        if !items.iter().any(|v| item_id(v) == f.id) {
            items.push(json!({ "id": f.id, "name": f.name }));
        }
    })
}

// ---------------------------------------------------------------------------
// Age, gender, languages, Advantage+ audience
// ---------------------------------------------------------------------------

fn small_int(v: Option<&Value>) -> Option<u8> {
    v.and_then(Value::as_u64).and_then(|n| u8::try_from(n).ok())
}

/// Age limits (Meta's defaults when unset: 18 to 65+).
pub fn ages(t: &Value) -> (u8, u8) {
    (small_int(t.get("age_min")).unwrap_or(18), small_int(t.get("age_max")).unwrap_or(65))
}

pub fn set_ages(t: &Value, min: u8, max: u8) -> Value {
    edit(t, |o| {
        o.insert("age_min".into(), json!(min));
        o.insert("age_max".into(), json!(max));
    })
}

/// With Advantage+ audience, the age range given as a suggestion (`age_range`).
pub fn age_suggestion(t: &Value) -> Option<(u8, u8)> {
    let a = t.get("age_range")?.as_array()?;
    Some((small_int(a.first())?, small_int(a.get(1))?))
}

pub fn set_age_suggestion(t: &Value, range: Option<(u8, u8)>) -> Value {
    edit(t, |o| match range {
        Some((a, b)) => {
            o.insert("age_range".into(), json!([a, b]));
        }
        None => {
            o.remove("age_range");
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gender {
    All,
    Men,
    Women,
}

pub fn gender(t: &Value) -> Gender {
    let g: Vec<u64> = t.get("genders").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    match g.as_slice() {
        [1] => Gender::Men,
        [2] => Gender::Women,
        _ => Gender::All,
    }
}

pub fn set_gender(t: &Value, g: Gender) -> Value {
    edit(t, |o| match g {
        Gender::All => {
            o.remove("genders");
        }
        Gender::Men => {
            o.insert("genders".into(), json!([1]));
        }
        Gender::Women => {
            o.insert("genders".into(), json!([2]));
        }
    })
}

/// Languages chosen (`locales`); 0 means all.
pub fn language_count(t: &Value) -> usize {
    t.get("locales").and_then(Value::as_array).map_or(0, Vec::len)
}

/// Advantage+ audience (`targeting_automation.advantage_audience`); None when unset.
pub fn advantage_audience(t: &Value) -> Option<bool> {
    t.pointer("/targeting_automation/advantage_audience").and_then(Value::as_u64).map(|n| n == 1)
}

pub fn set_advantage_audience(t: &Value, on: bool) -> Value {
    edit(t, |o| {
        obj_mut(o, "targeting_automation").insert("advantage_audience".into(), json!(u8::from(on)));
    })
}

// ---------------------------------------------------------------------------
// Placements and devices
// ---------------------------------------------------------------------------

pub struct Platform {
    pub key: &'static str,
    pub label: &'static str,
    pub positions_key: &'static str,
    pub positions: &'static [(&'static str, &'static str)],
}

pub const PLATFORMS: &[Platform] = &[
    Platform {
        key: "facebook",
        label: "Facebook",
        positions_key: "facebook_positions",
        positions: &[
            ("feed", "Feed"),
            ("profile_feed", "Profile feed"),
            ("marketplace", "Marketplace"),
            ("video_feeds", "Video feeds"),
            ("right_hand_column", "Right column"),
            ("story", "Stories"),
            ("facebook_reels", "Reels"),
            ("facebook_reels_overlay", "Ads on reels"),
            ("instream_video", "In-stream video"),
            ("search", "Search results"),
        ],
    },
    Platform {
        key: "instagram",
        label: "Instagram",
        positions_key: "instagram_positions",
        positions: &[
            ("stream", "Feed"),
            ("profile_feed", "Profile feed"),
            ("story", "Stories"),
            ("reels", "Reels"),
            ("explore", "Explore"),
            ("explore_home", "Explore home"),
            ("ig_search", "Search results"),
        ],
    },
    Platform {
        key: "audience_network",
        label: "Audience Network",
        positions_key: "audience_network_positions",
        positions: &[("classic", "Native, banner and interstitial"), ("rewarded_video", "Rewarded video")],
    },
    Platform {
        key: "messenger",
        label: "Messenger",
        positions_key: "messenger_positions",
        // Sponsored messages (MESSENGER_THREAD) is gone: Meta refuses it (#100/3858408).
        positions: &[("messenger_home", "Inbox"), ("story", "Stories")],
    },
    Platform { key: "threads", label: "Threads", positions_key: "threads_positions", positions: &[("threads_stream", "Feed")] },
];

fn platform(key: &str) -> Option<&'static Platform> {
    PLATFORMS.iter().find(|p| p.key == key)
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

/// Advantage+ placements: Meta picks the placements (no `publisher_platforms`).
pub fn automatic_placements(t: &Value) -> bool {
    t.get("publisher_platforms").is_none_or(|v| v.as_array().is_none_or(Vec::is_empty))
}

/// Switch to Advantage+ placements, or to manual ones (then the four platforms Ads
/// Manager starts with, each on all its placements).
pub fn set_automatic_placements(t: &Value, on: bool) -> Value {
    edit(t, |o| {
        for p in PLATFORMS {
            o.remove(p.positions_key);
        }
        if on {
            o.remove("publisher_platforms");
        } else {
            o.insert("publisher_platforms".into(), json!(["facebook", "instagram", "audience_network", "messenger"]));
        }
    })
}

pub fn platform_on(t: &Value, key: &str) -> bool {
    automatic_placements(t) || strings(t.get("publisher_platforms")).iter().any(|p| p == key)
}

/// Turn a platform on (all its placements) or off. Platforms stay in Meta's order.
pub fn set_platform(t: &Value, key: &str, on: bool) -> Value {
    let mut list = strings(t.get("publisher_platforms"));
    list.retain(|p| p != key);
    if on {
        list.push(key.to_string());
    }
    list.sort_by_key(|p| PLATFORMS.iter().position(|q| q.key == p).unwrap_or(usize::MAX));
    edit(t, |o| {
        if let Some(p) = platform(key) {
            o.remove(p.positions_key);
        }
        o.insert("publisher_platforms".into(), json!(list));
    })
}

/// Whether a placement is on: no list for the platform means all of them.
pub fn position_on(t: &Value, platform_key: &str, pos: &str) -> bool {
    let Some(p) = platform(platform_key) else { return false };
    if !platform_on(t, platform_key) {
        return false;
    }
    match t.get(p.positions_key) {
        None => true,
        Some(v) => strings(Some(v)).iter().any(|x| x == pos),
    }
}

/// Turn one placement on or off. The last placement of a platform turns the platform
/// off; placements the editor does not know stay as they are.
pub fn set_position(t: &Value, platform_key: &str, pos: &str, on: bool) -> Value {
    let Some(p) = platform(platform_key) else { return t.clone() };
    let mut list = match t.get(p.positions_key) {
        None => p.positions.iter().map(|(k, _)| k.to_string()).collect(),
        Some(v) => strings(Some(v)),
    };
    list.retain(|x| x != pos);
    if on {
        list.push(pos.to_string());
        list.sort_by_key(|x| p.positions.iter().position(|(k, _)| k == x).unwrap_or(usize::MAX));
    }
    if list.is_empty() {
        return set_platform(t, platform_key, false);
    }
    edit(t, |o| {
        o.insert(p.positions_key.into(), json!(list));
    })
}

/// (mobile, desktop); no `device_platforms` means both.
pub fn devices(t: &Value) -> (bool, bool) {
    match t.get("device_platforms") {
        None => (true, true),
        Some(v) => {
            let d = strings(Some(v));
            (d.iter().any(|x| x == "mobile"), d.iter().any(|x| x == "desktop"))
        }
    }
}

pub fn set_devices(t: &Value, mobile: bool, desktop: bool) -> Value {
    edit(t, |o| {
        if mobile == desktop {
            o.remove("device_platforms");
        } else {
            o.insert("device_platforms".into(), json!([if mobile { "mobile" } else { "desktop" }]));
        }
    })
}

// ---------------------------------------------------------------------------
// The rest of the targeting
// ---------------------------------------------------------------------------

/// Keys the Targeting section shows and edits.
const SHOWN: &[&str] = &[
    "geo_locations",
    "excluded_geo_locations",
    "age_min",
    "age_max",
    "age_range",
    "genders",
    "locales",
    "custom_audiences",
    "excluded_custom_audiences",
    "flexible_spec",
    "exclusions",
    "targeting_automation",
    "publisher_platforms",
    "facebook_positions",
    "instagram_positions",
    "audience_network_positions",
    "messenger_positions",
    "threads_positions",
    "device_platforms",
];

/// What else the targeting holds, in words ("brand safety filters"…). It is kept as
/// it is; the JSON editor changes it.
pub fn other_settings(t: &Value) -> Vec<String> {
    let Some(o) = t.as_object() else { return Vec::new() };
    o.keys()
        .filter(|k| !SHOWN.contains(&k.as_str()))
        .map(|k| match k.as_str() {
            "brand_safety_content_filter_levels" => "brand safety filters".to_string(),
            "user_age_unknown" => "people of unknown age".to_string(),
            "targeting_relaxation_types" => "audience expansion".to_string(),
            "user_os" => "operating systems".to_string(),
            "user_device" => "device models".to_string(),
            "wireless_carrier" => "Wi-Fi only".to_string(),
            "targeting_optimization" => "detailed targeting expansion".to_string(),
            other => humanize(other).to_lowercase(),
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Attribution and frequency cap
// ---------------------------------------------------------------------------

/// Attribution windows in days (0 = not counted).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attribution {
    pub click: u32,
    pub view: u32,
    pub engaged: u32,
}

pub fn attribution(v: Option<&Value>) -> Attribution {
    let mut a = Attribution::default();
    for item in v.and_then(Value::as_array).into_iter().flatten() {
        let days = item.get("window_days").and_then(Value::as_u64).and_then(|d| u32::try_from(d).ok()).unwrap_or(0);
        match text(item, "event_type").as_str() {
            "CLICK_THROUGH" => a.click = days,
            "VIEW_THROUGH" => a.view = days,
            "ENGAGED_VIDEO_VIEW" => a.engaged = days,
            _ => {}
        }
    }
    a
}

pub fn attribution_value(a: Attribution) -> Value {
    let mut out = Vec::new();
    for (event, days) in [("CLICK_THROUGH", a.click), ("VIEW_THROUGH", a.view), ("ENGAGED_VIDEO_VIEW", a.engaged)] {
        if days > 0 {
            out.push(json!({ "event_type": event, "window_days": days }));
        }
    }
    Value::Array(out)
}

/// "7-day click or 1-day view", as Ads Manager says it.
pub fn attribution_text(a: Attribution) -> String {
    let parts: Vec<String> = [(a.click, "click"), (a.view, "view"), (a.engaged, "engaged view")]
        .into_iter()
        .filter(|(d, _)| *d > 0)
        .map(|(d, what)| format!("{d}-day {what}"))
        .collect();
    if parts.is_empty() { "Meta's default".to_string() } else { parts.join(" or ") }
}

/// At most `max` impressions per person every `days` days.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrequencyCap {
    pub max: u32,
    pub days: u32,
}

pub fn frequency_cap(v: Option<&Value>) -> Option<FrequencyCap> {
    let item = v?.as_array()?.iter().find(|i| text(i, "event") == "IMPRESSIONS")?;
    let n = |k: &str| item.get(k).and_then(Value::as_u64).and_then(|d| u32::try_from(d).ok());
    Some(FrequencyCap { max: n("max_frequency")?, days: n("interval_days")? })
}

/// The cap written into the current specs: Meta's other keys (`"type": "CAP"`) and
/// other entries stay as they are.
pub fn frequency_value(prev: Option<&Value>, c: FrequencyCap) -> Value {
    let mut items: Vec<Value> = prev.and_then(Value::as_array).cloned().unwrap_or_default();
    let i = match items.iter().position(|i| text(i, "event") == "IMPRESSIONS") {
        Some(i) => i,
        None => {
            items.push(json!({ "event": "IMPRESSIONS" }));
            items.len() - 1
        }
    };
    if let Some(o) = items[i].as_object_mut() {
        o.insert("interval_days".into(), json!(c.days));
        o.insert("max_frequency".into(), json!(c.max));
    }
    Value::Array(items)
}

// ---------------------------------------------------------------------------
// Country names
// ---------------------------------------------------------------------------

/// English name of an ISO country code; the code itself when unknown.
pub fn country_name(code: &str) -> &str {
    COUNTRIES.binary_search_by(|(c, _)| (*c).cmp(code)).map_or(code, |i| COUNTRIES[i].1)
}

/// ISO 3166 codes and English names, sorted by code (from Windows' region data).
const COUNTRIES: &[(&str, &str)] = &[
    ("AD", "Andorra"),
    ("AE", "United Arab Emirates"),
    ("AF", "Afghanistan"),
    ("AG", "Antigua & Barbuda"),
    ("AI", "Anguilla"),
    ("AL", "Albania"),
    ("AM", "Armenia"),
    ("AO", "Angola"),
    ("AR", "Argentina"),
    ("AS", "American Samoa"),
    ("AT", "Austria"),
    ("AU", "Australia"),
    ("AW", "Aruba"),
    ("AX", "Åland Islands"),
    ("AZ", "Azerbaijan"),
    ("BA", "Bosnia & Herzegovina"),
    ("BB", "Barbados"),
    ("BD", "Bangladesh"),
    ("BE", "Belgium"),
    ("BF", "Burkina Faso"),
    ("BG", "Bulgaria"),
    ("BH", "Bahrain"),
    ("BI", "Burundi"),
    ("BJ", "Benin"),
    ("BL", "St. Barthélemy"),
    ("BM", "Bermuda"),
    ("BN", "Brunei"),
    ("BO", "Bolivia"),
    ("BQ", "Bonaire, Sint Eustatius and Saba"),
    ("BR", "Brazil"),
    ("BS", "Bahamas"),
    ("BT", "Bhutan"),
    ("BW", "Botswana"),
    ("BY", "Belarus"),
    ("BZ", "Belize"),
    ("CA", "Canada"),
    ("CC", "Cocos (Keeling) Islands"),
    ("CD", "Congo (DRC)"),
    ("CF", "Central African Republic"),
    ("CG", "Congo"),
    ("CH", "Switzerland"),
    ("CI", "Côte d’Ivoire"),
    ("CK", "Cook Islands"),
    ("CL", "Chile"),
    ("CM", "Cameroon"),
    ("CN", "China"),
    ("CO", "Colombia"),
    ("CR", "Costa Rica"),
    ("CU", "Cuba"),
    ("CV", "Cabo Verde"),
    ("CW", "Curaçao"),
    ("CX", "Christmas Island"),
    ("CY", "Cyprus"),
    ("CZ", "Czechia"),
    ("DE", "Germany"),
    ("DJ", "Djibouti"),
    ("DK", "Denmark"),
    ("DM", "Dominica"),
    ("DO", "Dominican Republic"),
    ("DZ", "Algeria"),
    ("EC", "Ecuador"),
    ("EE", "Estonia"),
    ("EG", "Egypt"),
    ("ER", "Eritrea"),
    ("ES", "Spain"),
    ("ET", "Ethiopia"),
    ("FI", "Finland"),
    ("FJ", "Fiji"),
    ("FK", "Falkland Islands"),
    ("FM", "Micronesia"),
    ("FO", "Faroe Islands"),
    ("FR", "France"),
    ("GA", "Gabon"),
    ("GB", "United Kingdom"),
    ("GD", "Grenada"),
    ("GE", "Georgia"),
    ("GF", "French Guiana"),
    ("GG", "Guernsey"),
    ("GH", "Ghana"),
    ("GI", "Gibraltar"),
    ("GL", "Greenland"),
    ("GM", "Gambia"),
    ("GN", "Guinea"),
    ("GP", "Guadeloupe"),
    ("GQ", "Equatorial Guinea"),
    ("GR", "Greece"),
    ("GT", "Guatemala"),
    ("GU", "Guam"),
    ("GW", "Guinea-Bissau"),
    ("GY", "Guyana"),
    ("HK", "Hong Kong SAR"),
    ("HN", "Honduras"),
    ("HR", "Croatia"),
    ("HT", "Haiti"),
    ("HU", "Hungary"),
    ("ID", "Indonesia"),
    ("IE", "Ireland"),
    ("IL", "Israel"),
    ("IM", "Isle of Man"),
    ("IN", "India"),
    ("IO", "British Indian Ocean Territory"),
    ("IQ", "Iraq"),
    ("IR", "Iran"),
    ("IS", "Iceland"),
    ("IT", "Italy"),
    ("JE", "Jersey"),
    ("JM", "Jamaica"),
    ("JO", "Jordan"),
    ("JP", "Japan"),
    ("KE", "Kenya"),
    ("KG", "Kyrgyzstan"),
    ("KH", "Cambodia"),
    ("KI", "Kiribati"),
    ("KM", "Comoros"),
    ("KN", "St. Kitts & Nevis"),
    ("KP", "North Korea"),
    ("KR", "Korea"),
    ("KW", "Kuwait"),
    ("KY", "Cayman Islands"),
    ("KZ", "Kazakhstan"),
    ("LA", "Laos"),
    ("LB", "Lebanon"),
    ("LC", "St. Lucia"),
    ("LI", "Liechtenstein"),
    ("LK", "Sri Lanka"),
    ("LR", "Liberia"),
    ("LS", "Lesotho"),
    ("LT", "Lithuania"),
    ("LU", "Luxembourg"),
    ("LV", "Latvia"),
    ("LY", "Libya"),
    ("MA", "Morocco"),
    ("MC", "Monaco"),
    ("MD", "Moldova"),
    ("ME", "Montenegro"),
    ("MF", "St. Martin"),
    ("MG", "Madagascar"),
    ("MH", "Marshall Islands"),
    ("MK", "North Macedonia"),
    ("ML", "Mali"),
    ("MM", "Myanmar"),
    ("MN", "Mongolia"),
    ("MO", "Macao SAR"),
    ("MP", "Northern Mariana Islands"),
    ("MQ", "Martinique"),
    ("MR", "Mauritania"),
    ("MS", "Montserrat"),
    ("MT", "Malta"),
    ("MU", "Mauritius"),
    ("MV", "Maldives"),
    ("MW", "Malawi"),
    ("MX", "Mexico"),
    ("MY", "Malaysia"),
    ("MZ", "Mozambique"),
    ("NA", "Namibia"),
    ("NC", "New Caledonia"),
    ("NE", "Niger"),
    ("NF", "Norfolk Island"),
    ("NG", "Nigeria"),
    ("NI", "Nicaragua"),
    ("NL", "Netherlands"),
    ("NO", "Norway"),
    ("NP", "Nepal"),
    ("NR", "Nauru"),
    ("NU", "Niue"),
    ("NZ", "New Zealand"),
    ("OM", "Oman"),
    ("PA", "Panama"),
    ("PE", "Peru"),
    ("PF", "French Polynesia"),
    ("PG", "Papua New Guinea"),
    ("PH", "Philippines"),
    ("PK", "Pakistan"),
    ("PL", "Poland"),
    ("PM", "St. Pierre & Miquelon"),
    ("PN", "Pitcairn Islands"),
    ("PR", "Puerto Rico"),
    ("PS", "Palestinian Authority"),
    ("PT", "Portugal"),
    ("PW", "Palau"),
    ("PY", "Paraguay"),
    ("QA", "Qatar"),
    ("RE", "Réunion"),
    ("RO", "Romania"),
    ("RS", "Serbia"),
    ("RU", "Russia"),
    ("RW", "Rwanda"),
    ("SA", "Saudi Arabia"),
    ("SB", "Solomon Islands"),
    ("SC", "Seychelles"),
    ("SD", "Sudan"),
    ("SE", "Sweden"),
    ("SG", "Singapore"),
    ("SH", "St Helena, Ascension, Tristan da Cunha"),
    ("SI", "Slovenia"),
    ("SJ", "Svalbard & Jan Mayen"),
    ("SK", "Slovakia"),
    ("SL", "Sierra Leone"),
    ("SM", "San Marino"),
    ("SN", "Senegal"),
    ("SO", "Somalia"),
    ("SR", "Suriname"),
    ("SS", "South Sudan"),
    ("ST", "São Tomé & Príncipe"),
    ("SV", "El Salvador"),
    ("SX", "Sint Maarten"),
    ("SY", "Syria"),
    ("SZ", "Eswatini"),
    ("TC", "Turks & Caicos Islands"),
    ("TD", "Chad"),
    ("TG", "Togo"),
    ("TH", "Thailand"),
    ("TJ", "Tajikistan"),
    ("TK", "Tokelau"),
    ("TL", "Timor-Leste"),
    ("TM", "Turkmenistan"),
    ("TN", "Tunisia"),
    ("TO", "Tonga"),
    ("TR", "Türkiye"),
    ("TT", "Trinidad & Tobago"),
    ("TV", "Tuvalu"),
    ("TW", "Taiwan"),
    ("TZ", "Tanzania"),
    ("UA", "Ukraine"),
    ("UG", "Uganda"),
    ("UM", "U.S. Outlying Islands"),
    ("US", "United States"),
    ("UY", "Uruguay"),
    ("UZ", "Uzbekistan"),
    ("VA", "Vatican City"),
    ("VC", "St. Vincent & Grenadines"),
    ("VE", "Venezuela"),
    ("VG", "British Virgin Islands"),
    ("VI", "U.S. Virgin Islands"),
    ("VN", "Vietnam"),
    ("VU", "Vanuatu"),
    ("WF", "Wallis & Futuna"),
    ("WS", "Samoa"),
    ("XK", "Kosovo"),
    ("YE", "Yemen"),
    ("YT", "Mayotte"),
    ("ZA", "South Africa"),
    ("ZM", "Zambia"),
    ("ZW", "Zimbabwe"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "age_min": 20, "age_max": 32,
            "geo_locations": {
                "countries": ["BR"],
                "cities": [{"country": "BR", "distance_unit": "mile", "key": "264635", "name": "Ponta Grossa", "radius": 10, "region": "Paraná", "region_id": "452"}],
                "location_types": ["home", "recent"]
            },
            "flexible_spec": [
                {"interests": [{"id": "1", "name": "Sales"}, {"id": "2", "name": "HubSpot"}]},
                {"behaviors": [{"id": "3", "name": "Small business owners"}]}
            ],
            "custom_audiences": [{"id": "a1", "name": "Buyers"}],
            "brand_safety_content_filter_levels": ["FACEBOOK_RELAXED"],
            "targeting_automation": {"advantage_audience": 0}
        })
    }

    #[test]
    fn places_read_like_ads_manager_and_go_away() {
        let t = sample();
        let p = places(&t, false);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].label, "Brazil");
        assert_eq!(p[1].label, "Ponta Grossa");
        assert_eq!(p[1].detail, "city · Paraná, Brazil · +10 mi");
        assert_eq!(location_types_text(&t).as_deref(), Some("People living in or recently in these places"));

        let t2 = remove(&t, &p[1].spot);
        assert!(t2.pointer("/geo_locations/cities").is_none(), "an emptied list goes away");
        assert_eq!(t2.pointer("/geo_locations/countries"), Some(&json!(["BR"])));
        assert_eq!(t2["brand_safety_content_filter_levels"], t["brand_safety_content_filter_levels"], "other keys survive");
    }

    #[test]
    fn search_results_are_added_once() {
        let resp = json!({"data": [
            {"key": "250457", "name": "Curitiba", "type": "city", "country_code": "BR", "country_name": "Brazil", "region": "Paraná", "region_id": 452},
            {"key": "PT", "name": "Portugal", "type": "country", "country_code": "PT"},
            {"key": "x", "name": "Somewhere", "type": "planet"}
        ]});
        let found = found_places(&resp);
        assert_eq!(found[0].detail, "Paraná, Brazil");
        assert!(found[0].can_add() && found[1].can_add() && !found[2].can_add());

        let t = add_place(&sample(), &found[0], false);
        let t = add_place(&t, &found[0], false);
        let cities = t.pointer("/geo_locations/cities").and_then(Value::as_array).unwrap();
        assert_eq!(cities.len(), 2, "Ponta Grossa plus Curitiba, once");
        assert_eq!(
            cities[1],
            json!({"key": "250457", "name": "Curitiba", "radius": 25, "distance_unit": "mile", "country": "BR", "region": "Paraná"}),
            "a new city gets a radius, in the unit the other cities use"
        );
        let spot = places(&t, false)[2].spot.clone();
        assert!(takes_radius(&spot));
        let t = set_radius(&t, &spot, 40.0, "kilometer");
        assert_eq!(radius(&t, &spot), Some((40.0, "kilometer".to_string())));
        assert_eq!(radius_range(&spot, "kilometer"), (17.0, 80.0));
        assert!(!takes_radius(&places(&t, false)[0].spot), "a country takes no radius");

        let t = add_place(&t, &found[1], true);
        assert_eq!(t.pointer("/excluded_geo_locations/countries"), Some(&json!(["PT"])));
        let ex = places(&t, true);
        assert_eq!(ex[0].label, "Portugal");
        let t = remove(&t, &ex[0].spot);
        assert!(t.get("excluded_geo_locations").is_none(), "an empty exclusion box goes away");
    }

    #[test]
    fn detailed_targeting_groups_and_exclusions() {
        let t = sample();
        let g = detailed(&t);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].categories[0].0, "Interests");
        assert_eq!(g[1].categories[0].1[0].label, "Small business owners");

        let found = found_details(&json!({"data": [
            {"id": "9", "name": "Marketing", "type": "interests", "path": ["Interests", "Business", "Marketing"], "audience_size_lower_bound": 10, "audience_size_upper_bound": 20},
            {"id": "8", "name": "College grad", "type": "education_statuses", "path": ["Demographics", "College grad"]}
        ]}));
        assert_eq!(found[0].detail, "Interests › Business");
        assert_eq!(found[0].size, Some((10, 20)));
        assert!(!found[1].can_add(), "numeric categories go through the JSON editor");

        let t = add_detail(&t, &found[0], false);
        assert_eq!(t.pointer("/flexible_spec/0/interests/2"), Some(&json!({"id": "9", "name": "Marketing"})));
        let t = add_detail(&t, &found[0], true);
        assert_eq!(t.pointer("/exclusions/interests/0/id"), Some(&json!("9")));
        assert_eq!(detailed(&t).last().unwrap().index, None, "exclusions come last");

        // Emptying the second group removes it; emptying all removes flexible_spec.
        let behaviors = detailed(&t)[1].categories[0].1[0].spot.clone();
        let t = remove(&t, &behaviors);
        assert_eq!(t["flexible_spec"].as_array().unwrap().len(), 1);
        let mut t = t;
        while let Some(chip) = detailed(&t).first().filter(|g| g.index.is_some()).map(|g| g.categories[0].1[0].spot.clone()) {
            t = remove(&t, &chip);
        }
        assert!(t.get("flexible_spec").is_none());
    }

    #[test]
    fn audiences_never_sit_in_both_lists() {
        let t = set_audience(&sample(), "a1", "Buyers", Some(true));
        assert!(t.get("custom_audiences").is_none());
        assert_eq!(audiences(&t, true)[0].label, "Buyers");
        let t = set_audience(&t, "a1", "Buyers", None);
        assert!(t.get("excluded_custom_audiences").is_none());
    }

    #[test]
    fn remove_by_id_wherever_it_is() {
        let t = add_detail(&sample(), &found_details(&json!({"data": [{"id": "2", "name": "HubSpot", "type": "interests"}]}))[0], true);
        assert_eq!(t.pointer("/exclusions/interests/0/id"), Some(&json!("2")));
        // Interest 2 is both included and excluded: both go.
        let t2 = remove_id(&t, "2");
        assert_eq!(t2.pointer("/flexible_spec/0/interests"), Some(&json!([{"id": "1", "name": "Sales"}])));
        assert!(t2.get("exclusions").is_none());
        // A city by its key, a country by its code, an audience by its id.
        let t3 = remove_id(&remove_id(&remove_id(&t2, "264635"), "BR"), "a1");
        assert!(t3.get("geo_locations").is_some_and(|g| g.get("cities").is_none() && g.get("countries").is_none()));
        assert!(t3.get("custom_audiences").is_none());
        assert_eq!(remove_id(&t3, "nothing-here"), t3);
    }

    #[test]
    fn placements_and_devices() {
        let t = sample();
        assert!(automatic_placements(&t) && position_on(&t, "instagram", "reels"));
        let manual = set_automatic_placements(&t, false);
        assert!(!automatic_placements(&manual) && !platform_on(&manual, "threads"));
        assert!(position_on(&manual, "facebook", "marketplace"), "no list means every placement");

        let no_market = set_position(&manual, "facebook", "marketplace", false);
        let fb = no_market["facebook_positions"].as_array().unwrap();
        assert_eq!(fb.len(), PLATFORMS[0].positions.len() - 1);
        assert!(!position_on(&no_market, "facebook", "marketplace") && position_on(&no_market, "facebook", "feed"));

        // The last placement of a platform turns the platform off.
        let mut an = manual.clone();
        for (pos, _) in PLATFORMS[2].positions {
            an = set_position(&an, "audience_network", pos, false);
        }
        assert!(!platform_on(&an, "audience_network") && an.get("audience_network_positions").is_none());

        // Unknown placements stay.
        let odd = edit(&manual, |o| {
            o.insert("instagram_positions".into(), json!(["stream", "future_spot"]));
        });
        let odd = set_position(&odd, "instagram", "story", true);
        assert_eq!(odd["instagram_positions"], json!(["stream", "story", "future_spot"]));

        assert!(set_automatic_placements(&no_market, true).get("facebook_positions").is_none());

        assert_eq!(devices(&t), (true, true));
        let m = set_devices(&t, true, false);
        assert_eq!(m["device_platforms"], json!(["mobile"]));
        assert!(set_devices(&m, true, true).get("device_platforms").is_none());
    }

    #[test]
    fn people_settings() {
        let t = sample();
        assert_eq!(ages(&t), (20, 32));
        assert_eq!(ages(&json!({})), (18, 65));
        assert_eq!(gender(&t), Gender::All);
        assert_eq!(set_gender(&t, Gender::Women)["genders"], json!([2]));
        assert!(set_gender(&json!({"genders": [1]}), Gender::All).get("genders").is_none());
        assert_eq!(advantage_audience(&t), Some(false));
        assert_eq!(advantage_audience(&set_advantage_audience(&t, true)), Some(true));
        assert_eq!(age_suggestion(&json!({"age_range": [25, 65]})), Some((25, 65)));
        assert_eq!(other_settings(&t), vec!["brand safety filters".to_string()]);
    }

    #[test]
    fn attribution_and_frequency() {
        let v = json!([{"event_type": "CLICK_THROUGH", "window_days": 7}, {"event_type": "VIEW_THROUGH", "window_days": 1}]);
        let a = attribution(Some(&v));
        assert_eq!(a, Attribution { click: 7, view: 1, engaged: 0 });
        assert_eq!(attribution_text(a), "7-day click or 1-day view");
        assert_eq!(attribution_value(a), v);
        assert_eq!(attribution_text(attribution(None)), "Meta's default");

        let c = FrequencyCap { max: 2, days: 7 };
        assert_eq!(frequency_cap(Some(&frequency_value(None, c))), Some(c));
        // As a real account has it: Meta's "type" survives an edit.
        let real = json!([{"event": "IMPRESSIONS", "interval_days": 10, "max_frequency": 1, "type": "CAP"}]);
        assert_eq!(frequency_cap(Some(&real)), Some(FrequencyCap { max: 1, days: 10 }));
        assert_eq!(
            frequency_value(Some(&real), FrequencyCap { max: 2, days: 7 }),
            json!([{"event": "IMPRESSIONS", "interval_days": 7, "max_frequency": 2, "type": "CAP"}])
        );
        assert_eq!(frequency_cap(Some(&json!([]))), None);
    }

    #[test]
    fn country_names() {
        assert_eq!(country_name("BR"), "Brazil");
        assert_eq!(country_name("ES"), "Spain");
        assert_eq!(country_name("ZZ"), "ZZ");
        assert!(COUNTRIES.windows(2).all(|w| w[0].0 < w[1].0), "sorted for the binary search");
    }
}
