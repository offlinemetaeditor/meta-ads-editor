//! An ad set's conversion: the pixel and the event Meta optimizes for (its
//! `promoted_object`), the way Ads Manager shows them. Keys the editor does not know
//! (`smart_pse_enabled`…) survive every edit.

use serde_json::{Map, Value, json};

use crate::library::{Library, PixelStats};
use crate::model::humanize;

fn text(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Standard events: the name in `promoted_object.custom_event_type`, the name the pixel
/// reports, and the words Ads Manager uses.
pub const STANDARD: &[(&str, &str, &str)] = &[
    ("PURCHASE", "Purchase", "Purchase"),
    ("LEAD", "Lead", "Lead"),
    ("COMPLETE_REGISTRATION", "CompleteRegistration", "Complete registration"),
    ("INITIATED_CHECKOUT", "InitiateCheckout", "Initiate checkout"),
    ("ADD_PAYMENT_INFO", "AddPaymentInfo", "Add payment info"),
    ("ADD_TO_CART", "AddToCart", "Add to cart"),
    ("ADD_TO_WISHLIST", "AddToWishlist", "Add to wishlist"),
    ("CONTENT_VIEW", "ViewContent", "View content"),
    ("SEARCH", "Search", "Search"),
    ("CONTACT", "Contact", "Contact"),
    ("SCHEDULE", "Schedule", "Schedule"),
    ("SUBMIT_APPLICATION", "SubmitApplication", "Submit application"),
    ("SUBSCRIBE", "Subscribe", "Subscribe"),
    ("START_TRIAL", "StartTrial", "Start trial"),
    ("FIND_LOCATION", "FindLocation", "Find location"),
    ("CUSTOMIZE_PRODUCT", "CustomizeProduct", "Customize product"),
    ("DONATE", "Donate", "Donate"),
];

/// The standard events a campaign objective takes, most used first. A Leads campaign
/// refuses the others (Purchase: #100/2446814); the other objectives list them all.
pub fn events_for(objective: &str) -> Vec<&'static str> {
    const LEADS: &[&str] =
        &["LEAD", "COMPLETE_REGISTRATION", "CONTACT", "SCHEDULE", "SUBMIT_APPLICATION", "SUBSCRIBE", "START_TRIAL", "FIND_LOCATION"];
    const SALES_FIRST: &[&str] = &["PURCHASE", "INITIATED_CHECKOUT", "ADD_PAYMENT_INFO", "ADD_TO_CART", "ADD_TO_WISHLIST"];
    match objective {
        "OUTCOME_LEADS" => LEADS.to_vec(),
        _ => {
            let first: &[&str] = if objective == "OUTCOME_SALES" { SALES_FIRST } else { &[] };
            let mut all: Vec<&str> = first.to_vec();
            all.extend(STANDARD.iter().map(|(k, _, _)| *k).filter(|k| !first.contains(k)));
            all
        }
    }
}

/// Whether a custom conversion (by its event) fits the objective: custom events
/// (OTHER) always do.
pub fn fits(objective: &str, event_type: &str) -> bool {
    event_type == "OTHER" || events_for(objective).contains(&event_type)
}

/// Words for a standard event ("LEAD" → "Lead").
pub fn label(event_type: &str) -> String {
    STANDARD.iter().find(|(k, _, _)| *k == event_type).map(|(_, _, l)| l.to_string()).unwrap_or_else(|| humanize(event_type))
}

/// The name the pixel reports for a standard event ("LEAD" → "Lead").
pub fn pixel_event(event_type: &str) -> Option<&'static str> {
    STANDARD.iter().find(|(k, _, _)| *k == event_type).map(|(_, p, _)| *p)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    None,
    /// A standard event: its `custom_event_type` ("LEAD").
    Standard(String),
    /// A custom event: `custom_event_type` OTHER and this `custom_event_str`.
    Custom(String),
    /// A custom conversion: its id.
    CustomConversion(String),
}

pub fn pixel(po: Option<&Value>) -> Option<String> {
    po.map(|v| text(v, "pixel_id")).filter(|s| !s.is_empty())
}

pub fn event(po: Option<&Value>) -> Event {
    let Some(v) = po else { return Event::None };
    let cc = text(v, "custom_conversion_id");
    if !cc.is_empty() {
        return Event::CustomConversion(cc);
    }
    match text(v, "custom_event_type").as_str() {
        "" => Event::None,
        "OTHER" => Event::Custom(text(v, "custom_event_str")),
        t => Event::Standard(t.to_string()),
    }
}

/// The ad set optimizes for a website conversion (a pixel and an event).
pub fn uses_pixel(goal: &str, po: Option<&Value>) -> bool {
    matches!(goal, "OFFSITE_CONVERSIONS" | "VALUE") || pixel(po).is_some()
}

fn edit(po: Option<&Value>, f: impl FnOnce(&mut Map<String, Value>)) -> Value {
    let mut o = po.and_then(Value::as_object).cloned().unwrap_or_default();
    f(&mut o);
    Value::Object(o)
}

pub fn set_pixel(po: Option<&Value>, pixel_id: &str) -> Value {
    edit(po, |o| {
        o.insert("pixel_id".into(), json!(pixel_id));
        // A custom conversion belongs to its pixel.
        if o.remove("custom_conversion_id").is_some() {
            o.remove("pixel_rule");
        }
    })
}

pub fn set_standard(po: Option<&Value>, event_type: &str) -> Value {
    edit(po, |o| {
        for k in ["custom_event_str", "custom_conversion_id", "pixel_rule"] {
            o.remove(k);
        }
        o.insert("custom_event_type".into(), json!(event_type));
    })
}

pub fn set_custom(po: Option<&Value>, name: &str) -> Value {
    edit(po, |o| {
        for k in ["custom_conversion_id", "pixel_rule"] {
            o.remove(k);
        }
        o.insert("custom_event_type".into(), json!("OTHER"));
        o.insert("custom_event_str".into(), json!(name));
    })
}

/// Optimize for a custom conversion: its id, its pixel, its event and its rule, the
/// way Meta stores it. Without `pixel_rule` Meta refuses the combination
/// (#100/1885014, checked on a real account).
pub fn set_custom_conversion(po: Option<&Value>, id: &str, pixel_id: Option<&str>, event_type: &str, rule: Option<&str>) -> Value {
    edit(po, |o| {
        o.remove("custom_event_str");
        match rule.filter(|r| !r.is_empty()) {
            Some(r) => {
                o.insert("pixel_rule".into(), json!(r));
            }
            None => {
                o.remove("pixel_rule");
            }
        }
        o.insert("custom_conversion_id".into(), json!(id));
        o.insert("custom_event_type".into(), json!(if event_type.is_empty() { "OTHER" } else { event_type }));
        if let Some(p) = pixel_id.filter(|p| !p.is_empty()) {
            o.insert("pixel_id".into(), json!(p));
        }
    })
}

/// "Lead", "leadQuiz", "Purchase - Imersão" (tables and read-only views).
pub fn event_text(po: Option<&Value>, lib: &Library) -> String {
    match event(po) {
        Event::None => String::new(),
        Event::Standard(t) => label(&t),
        Event::Custom(name) if name.is_empty() => "Custom event (no name)".into(),
        Event::Custom(name) => name,
        Event::CustomConversion(id) => lib.conversion_name(id.as_str()).filter(|n| !n.is_empty()).unwrap_or(id),
    }
}

/// Custom events the pixel received in its last days of activity (standard events and
/// page views left out), most frequent first.
pub fn custom_events_seen(stats: &PixelStats) -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = stats
        .daily
        .keys()
        .filter(|name| *name != "PageView" && !STANDARD.iter().any(|(_, p, _)| p == *name))
        .map(|name| (name.clone(), stats.total(name)))
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// How often the pixel received the event in its last days of activity; None when
/// that is unknown (a custom conversion, or the activity was never loaded).
pub fn recent_count(stats: Option<&PixelStats>, ev: &Event) -> Option<u64> {
    let s = stats?;
    match ev {
        Event::Standard(t) => Some(s.total(pixel_event(t)?)),
        Event::Custom(name) if !name.is_empty() => Some(s.total(name)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn po(v: Value) -> Option<Value> {
        Some(v)
    }

    #[test]
    fn reads_the_three_shapes() {
        let lead = po(json!({"pixel_id": "217", "custom_event_type": "LEAD", "smart_pse_enabled": false}));
        let quiz = po(json!({"pixel_id": "217", "custom_event_type": "OTHER", "custom_event_str": "leadQuiz"}));
        let cc = po(json!({"pixel_id": "462", "custom_event_type": "PURCHASE", "pixel_rule": "{}", "custom_conversion_id": "109"}));
        assert_eq!(event(lead.as_ref()), Event::Standard("LEAD".into()));
        assert_eq!(event(quiz.as_ref()), Event::Custom("leadQuiz".into()));
        assert_eq!(event(cc.as_ref()), Event::CustomConversion("109".into()));
        assert_eq!(event(None), Event::None);
        assert_eq!(pixel(lead.as_ref()).as_deref(), Some("217"));
        let lib = Library::default();
        assert_eq!(event_text(lead.as_ref(), &lib), "Lead");
        assert_eq!(event_text(quiz.as_ref(), &lib), "leadQuiz");
        assert_eq!(event_text(cc.as_ref(), &lib), "109", "without the library, the id");
        assert!(uses_pixel("OFFSITE_CONVERSIONS", None) && !uses_pixel("POST_ENGAGEMENT", None));
    }

    #[test]
    fn switching_events_keeps_the_rest() {
        let lead = json!({"pixel_id": "217", "custom_event_type": "LEAD", "smart_pse_enabled": false});
        let quiz = set_custom(Some(&lead), "leadQuiz");
        assert_eq!(quiz, json!({"pixel_id": "217", "custom_event_type": "OTHER", "custom_event_str": "leadQuiz", "smart_pse_enabled": false}));
        let back = set_standard(Some(&quiz), "LEAD");
        assert_eq!(back, lead);
        let rule = r#"{"and":[{"event":{"eq":"Purchase"}}]}"#;
        let cc = set_custom_conversion(Some(&back), "109", Some("462"), "PURCHASE", Some(rule));
        assert_eq!(cc["custom_conversion_id"], json!("109"));
        assert_eq!(cc["pixel_rule"], json!(rule), "Meta needs the rule with the id");
        assert_eq!(cc["pixel_id"], json!("462"), "a custom conversion brings its pixel");
        assert_eq!(cc["custom_event_type"], json!("PURCHASE"));
        let other_pixel = set_pixel(Some(&cc), "217");
        assert!(other_pixel.get("custom_conversion_id").is_none(), "a custom conversion belongs to its pixel");
        assert_eq!(set_pixel(None, "217"), json!({"pixel_id": "217"}));
    }

    #[test]
    fn events_by_objective() {
        let leads = events_for("OUTCOME_LEADS");
        assert_eq!(leads[0], "LEAD");
        assert!(!leads.contains(&"PURCHASE"), "Meta refuses Purchase in a Leads campaign");
        let sales = events_for("OUTCOME_SALES");
        assert_eq!(sales[0], "PURCHASE");
        assert_eq!(sales.len(), STANDARD.len(), "sales lists every event, purchase funnel first");
        assert!(fits("OUTCOME_LEADS", "OTHER") && !fits("OUTCOME_LEADS", "PURCHASE"));
        assert_eq!(label("COMPLETE_REGISTRATION"), "Complete registration");
        assert_eq!(pixel_event("CONTENT_VIEW"), Some("ViewContent"));
    }

    #[test]
    fn counts_from_the_pixel() {
        let mut s = PixelStats::default();
        s.daily.insert("Lead".into(), vec![20, 8, 11]);
        s.daily.insert("PageView".into(), vec![166, 90]);
        s.daily.insert("leadQuiz".into(), vec![1, 2]);
        s.daily.insert("EndForm".into(), vec![0, 3]);
        assert_eq!(custom_events_seen(&s), vec![("EndForm".to_string(), 3), ("leadQuiz".to_string(), 3)]);
        assert_eq!(recent_count(Some(&s), &Event::Standard("LEAD".into())), Some(39));
        assert_eq!(recent_count(Some(&s), &Event::Standard("PURCHASE".into())), Some(0));
        assert_eq!(recent_count(Some(&s), &Event::Custom("leadQuiz".into())), Some(3));
        assert_eq!(recent_count(None, &Event::Custom("leadQuiz".into())), None);
    }
}
