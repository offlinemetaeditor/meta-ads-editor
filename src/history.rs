//! Undo and redo of local edits (Ctrl+Z, Ctrl+Shift+Z / Ctrl+Y in the editor).
//!
//! Each step keeps the account's entities as they were before the change. Entities
//! share their data (`Arc`, copy on write), so a step costs a copy of the entity list,
//! not of the account: only what a change touched exists twice.
//!
//! Only edits are undone. A download or a push replaces what the steps were taken
//! from, so the editor starts a new history then.

use std::sync::Arc;
use std::time::{Duration, Instant};

use indexmap::IndexMap;

use crate::model::Entity;

pub type Entities = IndexMap<String, Entity>;

/// Steps kept per account.
const LIMIT: usize = 100;
/// Typing in one field is one step until the typing pauses this long.
const PAUSE: Duration = Duration::from_secs(2);

struct Step {
    label: String,
    /// Edits with the same key (typing in one field) join the newest step.
    key: Option<String>,
    at: Instant,
    entities: Entities,
}

#[derive(Default)]
pub struct History {
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// After an undo or a redo the next edit starts a step of its own.
    sealed: bool,
}

impl History {
    /// Does an edit with `key` join the newest step (still typing in the same field)?
    /// Then there is no need to copy the entities before it.
    pub fn continues(&self, key: Option<&str>, now: Instant) -> bool {
        !self.sealed
            && key.is_some()
            && self.undo.last().is_some_and(|s| s.key.as_deref() == key && now.saturating_duration_since(s.at) < PAUSE)
    }

    /// A change was made; `before` is how the entities were. Nothing is kept when the
    /// change left everything as it was (a failed edit, a cancelled import).
    pub fn record(&mut self, label: impl Into<String>, key: Option<String>, before: Entities, after: &Entities, now: Instant) {
        if same(&before, after) {
            return;
        }
        self.undo.push(Step { label: label.into(), key, at: now, entities: before });
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.sealed = false;
    }

    /// An edit joined the newest step (see `continues`).
    pub fn extend(&mut self, now: Instant) {
        if let Some(s) = self.undo.last_mut() {
            s.at = now;
        }
        self.redo.clear();
    }

    /// Put back the entities as they were before the newest step. Returns its label.
    pub fn undo(&mut self, entities: &mut Entities) -> Option<String> {
        let s = self.undo.pop()?;
        let now = std::mem::replace(entities, s.entities);
        self.redo.push(Step { label: s.label.clone(), key: None, at: s.at, entities: now });
        self.sealed = true;
        Some(s.label)
    }

    /// Make the newest undone step again. Returns its label.
    pub fn redo(&mut self, entities: &mut Entities) -> Option<String> {
        let s = self.redo.pop()?;
        let now = std::mem::replace(entities, s.entities);
        self.undo.push(Step { label: s.label.clone(), key: None, at: s.at, entities: now });
        self.sealed = true;
        Some(s.label)
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|s| s.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|s| s.label.as_str())
    }
}

/// The same entities in the same order, sharing the same data. An edit always makes
/// its own copy of what it changes while a step holds the old one, so a different
/// pointer means a change.
fn same(a: &Entities, b: &Entities) -> bool {
    let same_arc = |x: &Option<Arc<crate::model::Obj>>, y: &Option<Arc<crate::model::Obj>>| match (x, y) {
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    };
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|((ka, ea), (kb, eb))| {
            ka == kb && Arc::ptr_eq(&ea.local, &eb.local) && same_arc(&ea.base, &eb.base) && ea.error == eb.error
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit;
    use crate::model::{Kind, Workspace};
    use serde_json::json;

    fn ws() -> Workspace {
        let mut w = Workspace::new("act_1");
        let c = json!({"id": "1", "name": "Camp", "status": "ACTIVE", "objective": "OUTCOME_LEADS"});
        w.entities.insert("1".into(), Entity::from_server(Kind::Campaign, "1", c.as_object().unwrap().clone()));
        let s = json!({"id": "2", "name": "Set", "status": "ACTIVE", "campaign_id": "1", "optimization_goal": "LINK_CLICKS"});
        w.entities.insert("2".into(), Entity::from_server(Kind::AdSet, "2", s.as_object().unwrap().clone()));
        w
    }

    fn edit_name(h: &mut History, w: &mut Workspace, id: &str, name: &str, now: Instant) {
        let key = format!("{id}|name");
        let before = (!h.continues(Some(&key), now)).then(|| w.entities.clone());
        edit::set_value(w, id, "name", Some(json!(name))).unwrap();
        match before {
            Some(b) => h.record("Edit name", Some(key), b, &w.entities, now),
            None => h.extend(now),
        }
    }

    #[test]
    fn undo_and_redo_a_change() {
        let mut w = ws();
        let mut h = History::default();
        let t = Instant::now();
        let before = w.entities.clone();
        edit::set_status(&mut w, &["1".to_string(), "2".to_string()], "PAUSED");
        h.record("Pause", None, before, &w.entities, t);
        assert_eq!(w.get("1").unwrap().status(), "PAUSED");
        assert_eq!(h.undo(&mut w.entities).as_deref(), Some("Pause"));
        assert_eq!(w.get("1").unwrap().status(), "ACTIVE");
        assert_eq!(w.get("2").unwrap().status(), "ACTIVE");
        assert!(w.get("1").unwrap().same_as_base(), "undo shares the server copy again");
        assert_eq!(h.redo(&mut w.entities).as_deref(), Some("Pause"));
        assert_eq!(w.get("2").unwrap().status(), "PAUSED");
        assert!(h.redo(&mut w.entities).is_none());
    }

    #[test]
    fn typing_in_one_field_is_one_step() {
        let mut w = ws();
        let mut h = History::default();
        let t = Instant::now();
        edit_name(&mut h, &mut w, "1", "C", t);
        edit_name(&mut h, &mut w, "1", "Ca", t + Duration::from_millis(300));
        edit_name(&mut h, &mut w, "1", "Cam", t + Duration::from_millis(600));
        // Another field, or a pause, starts a new step.
        edit_name(&mut h, &mut w, "2", "S", t + Duration::from_millis(700));
        edit_name(&mut h, &mut w, "2", "Sx", t + Duration::from_millis(700) + PAUSE);
        assert_eq!(w.get("1").unwrap().name(), "Cam");
        h.undo(&mut w.entities);
        assert_eq!(w.get("2").unwrap().name(), "S");
        h.undo(&mut w.entities);
        assert_eq!(w.get("2").unwrap().name(), "Set");
        assert_eq!(w.get("1").unwrap().name(), "Cam");
        h.undo(&mut w.entities);
        assert_eq!(w.get("1").unwrap().name(), "Camp", "the three keystrokes undo together");
        assert!(h.undo(&mut w.entities).is_none());
    }

    #[test]
    fn a_new_edit_after_undo_drops_redo_and_does_not_join() {
        let mut w = ws();
        let mut h = History::default();
        let t = Instant::now();
        edit_name(&mut h, &mut w, "1", "A", t);
        edit_name(&mut h, &mut w, "1", "AB", t + PAUSE * 2);
        h.undo(&mut w.entities);
        assert_eq!(w.get("1").unwrap().name(), "A");
        // Right away, in the same field: a step of its own (it must not join "A").
        edit_name(&mut h, &mut w, "1", "AC", t + PAUSE * 2 + Duration::from_millis(100));
        assert!(h.redo_label().is_none(), "the undone step cannot come back over a new edit");
        h.undo(&mut w.entities);
        assert_eq!(w.get("1").unwrap().name(), "A");
        h.undo(&mut w.entities);
        assert_eq!(w.get("1").unwrap().name(), "Camp");
    }

    #[test]
    fn nothing_changed_records_nothing() {
        let mut w = ws();
        let mut h = History::default();
        let before = w.entities.clone();
        let _ = edit::set_value(&mut w, "nope", "name", Some(json!("x")));
        h.record("Edit name", None, before, &w.entities, Instant::now());
        assert!(h.undo_label().is_none());
    }

    #[test]
    fn new_and_deleted_items_come_back() {
        let mut w = ws();
        let mut h = History::default();
        let t = Instant::now();
        let before = w.entities.clone();
        let copy = edit::duplicate(&mut w, "2", true, None).unwrap();
        h.record("Duplicate", None, before, &w.entities, t);
        let before = w.entities.clone();
        edit::delete(&mut w, &["1".to_string()]);
        h.record("Delete", None, before, &w.entities, t);
        assert!(w.get("1").unwrap().is_deleted());
        h.undo(&mut w.entities);
        assert!(!w.get("1").unwrap().is_deleted());
        assert!(w.get(&copy).is_some());
        h.undo(&mut w.entities);
        assert!(w.get(&copy).is_none(), "undoing the duplicate removes the copy");
        assert_eq!(w.change_count(), 0);
    }

    #[test]
    fn keeps_at_most_the_limit() {
        let mut w = ws();
        let mut h = History::default();
        let t = Instant::now();
        for i in 0..(LIMIT + 5) {
            let before = w.entities.clone();
            edit::set_value(&mut w, "1", "name", Some(json!(format!("n{i}")))).unwrap();
            h.record("Edit name", None, before, &w.entities, t);
        }
        let mut n = 0;
        while h.undo(&mut w.entities).is_some() {
            n += 1;
        }
        assert_eq!(n, LIMIT);
        assert_eq!(w.get("1").unwrap().name(), "n4");
    }
}
