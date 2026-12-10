//! Spreadsheet round trip: export a level to CSV/TSV, edit it in Excel or Sheets,
//! import it back as local edits. Empty cell = leave unchanged. Empty `id` = create.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::edit::{self, TextSlot};
use crate::model::{Entity, FieldType, Kind, Obj, Workspace, values_equal};

/// Columns that are computed for reading only.
const DERIVED: &[&str] = &["campaign_name", "adset_name", "creative_name", "ads_using", "pending_changes"];

pub fn columns(kind: Kind) -> Vec<&'static str> {
    match kind {
        Kind::Campaign => vec![
            "id",
            "name",
            "status",
            "effective_status",
            "objective",
            "buying_type",
            "bid_strategy",
            "daily_budget",
            "lifetime_budget",
            "spend_cap",
            "start_time",
            "stop_time",
            "special_ad_categories",
            "pending_changes",
        ],
        Kind::AdSet => vec![
            "id",
            "campaign_id",
            "campaign_name",
            "name",
            "status",
            "effective_status",
            "daily_budget",
            "lifetime_budget",
            "bid_strategy",
            "bid_amount",
            "optimization_goal",
            "billing_event",
            "destination_type",
            "start_time",
            "end_time",
            "targeting",
            "promoted_object",
            "attribution_spec",
            "pending_changes",
        ],
        Kind::Ad => vec![
            "id",
            "campaign_name",
            "adset_id",
            "adset_name",
            "name",
            "status",
            "effective_status",
            "creative_id",
            "creative_name",
            "primary_text",
            "headline",
            "description",
            "link",
            "call_to_action",
            "url_tags",
            "conversion_domain",
            "tracking_specs",
            "pending_changes",
        ],
        Kind::Creative => vec![
            "id",
            "name",
            "ads_using",
            "object_type",
            "primary_text",
            "headline",
            "description",
            "link",
            "call_to_action",
            "url_tags",
            "object_story_spec",
            "asset_feed_spec",
            "pending_changes",
        ],
    }
}

fn slot_for(col: &str) -> Option<TextSlot> {
    TextSlot::ALL.into_iter().find(|s| s.key() == col)
}

fn field_key(col: &str) -> &str {
    if col == "creative_id" { "creative" } else { col }
}

/// Where an entity's texts are: an ad's are in its creative.
fn content_of<'a>(ws: &'a Workspace, e: &'a Entity) -> Option<&'a Entity> {
    match e.kind {
        Kind::Ad => e.creative_id().and_then(|c| ws.get(c)),
        _ => Some(e),
    }
}

fn cell(ws: &Workspace, e: &Entity, col: &str) -> String {
    if let Some(slot) = slot_for(col) {
        let v = content_of(ws, e).map(|c| edit::get_texts(&c.local, slot)).unwrap_or_default();
        return match v.len() {
            0 => String::new(),
            1 => v[0].clone(),
            _ => serde_json::to_string(&v).unwrap_or_default(),
        };
    }
    match col {
        "campaign_name" => ws.campaign_of(e).map(|c| ws.display_name(c)).unwrap_or_default(),
        "adset_name" => e.get("adset_id").and_then(Value::as_str).map(|s| ws.display_name(s)).unwrap_or_default(),
        "creative_name" => e.creative_id().map(|c| ws.display_name(c)).unwrap_or_default(),
        "ads_using" => edit::creative_usage(ws, &e.id).to_string(),
        "pending_changes" => {
            if e.is_new() {
                "new".into()
            } else {
                edit::change_list(ws, e).join(" ")
            }
        }
        "url_tags" if e.kind == Kind::Ad => {
            content_of(ws, e).and_then(|c| c.get("url_tags")).and_then(Value::as_str).unwrap_or_default().to_string()
        }
        "id" => e.id.clone(),
        "creative_id" => e.creative_id().unwrap_or_default().to_string(),
        _ => {
            let v = e.get(col);
            match e.kind.field(col).map(|f| f.ty) {
                Some(FieldType::Money) => ws.money_to_display(v),
                Some(FieldType::Json) => v.map(|v| serde_json::to_string(v).unwrap_or_default()).unwrap_or_default(),
                _ => match v {
                    None => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => other.to_string(),
                },
            }
        }
    }
}

pub fn default_delimiter(path: &Path) -> u8 {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("tsv") | Some("txt") => b'\t',
        _ => b',',
    }
}

/// Export one level. `ids` limits the rows, in that order (None = every entity of that
/// kind, in the workspace's order).
pub fn export(ws: &Workspace, kind: Kind, path: &Path, delimiter: Option<u8>, ids: Option<&[String]>) -> Result<usize> {
    let delim = delimiter.unwrap_or_else(|| default_delimiter(path));
    let (text, n) = export_text(ws, kind, delim, ids)?;
    let mut buf: Vec<u8> = "\u{FEFF}".as_bytes().to_vec(); // BOM so Excel reads UTF-8
    buf.extend(text.into_bytes());
    std::fs::write(path, &buf).with_context(|| format!("writing {}", path.display()))?;
    Ok(n)
}

/// One level as a table in text (what `export` writes, without the BOM): for the
/// clipboard, where a spreadsheet takes tab-separated rows. Returns (text, rows).
pub fn export_text(ws: &Workspace, kind: Kind, delimiter: u8, ids: Option<&[String]>) -> Result<(String, usize)> {
    let mut w = csv::WriterBuilder::new().delimiter(delimiter).from_writer(Vec::new());
    let cols = columns(kind);
    w.write_record(&cols)?;
    let rows: Vec<&Entity> = match ids {
        Some(ids) => ids.iter().filter_map(|id| ws.get(id)).filter(|e| e.kind == kind).collect(),
        None => ws.of_kind(kind).collect(),
    };
    for e in &rows {
        let row: Vec<String> = cols.iter().map(|c| cell(ws, e, c)).collect();
        w.write_record(&row)?;
    }
    let bytes = w.into_inner().map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok((String::from_utf8(bytes)?, rows.len()))
}

#[derive(Debug, Default)]
pub struct ImportReport {
    pub rows: usize,
    pub entities_changed: usize,
    pub fields_changed: usize,
    pub created: Vec<String>,
    pub errors: Vec<String>,
}

impl ImportReport {
    pub fn summary(&self) -> String {
        format!(
            "{} rows: {} entities changed ({} fields), {} created, {} errors",
            self.rows,
            self.entities_changed,
            self.fields_changed,
            self.created.len(),
            self.errors.len()
        )
    }
}

fn detect_delimiter(first_line: &str) -> u8 {
    let count = |c: char| first_line.matches(c).count();
    let (t, s, c) = (count('\t'), count(';'), count(','));
    if t >= s && t >= c && t > 0 {
        b'\t'
    } else if s > c {
        b';'
    } else {
        b','
    }
}

/// Guess the level from the header (used when the caller does not say).
pub fn detect_kind(path: &Path) -> Result<Kind> {
    detect_kind_text(&read_text(path)?)
}

/// `detect_kind` for a table given as text (pasted rows).
pub fn detect_kind_text(text: &str) -> Result<Kind> {
    let (headers, _) = parse_table(text)?;
    let has = |c: &str| headers.iter().any(|h| h == c);
    Ok(if has("adset_id") || has("creative_id") {
        Kind::Ad
    } else if has("campaign_id") || has("targeting") || has("optimization_goal") {
        Kind::AdSet
    } else if has("primary_text") || has("object_story_spec") || has("asset_feed_spec") {
        Kind::Creative
    } else if has("objective") || has("buying_type") {
        Kind::Campaign
    } else {
        bail!("cannot tell which level this file is; pass the level explicitly")
    })
}

pub(crate) fn read_table(path: &Path) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    parse_table(&read_text(path)?)
}

fn read_text(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(decode(&bytes))
}

/// Column names (lowercase) and rows of a CSV, TSV or semicolon-separated table: the
/// separator is the one the first line uses most.
pub fn parse_table(text: &str) -> Result<(Vec<String>, Vec<Vec<String>>)> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let first = text.lines().next().unwrap_or("");
    let delim = detect_delimiter(first);
    let mut r = csv::ReaderBuilder::new().delimiter(delim).flexible(true).from_reader(text.as_bytes());
    let headers: Vec<String> = r.headers()?.iter().map(|h| h.trim().to_ascii_lowercase()).collect();
    let mut rows = Vec::new();
    for rec in r.records() {
        let rec = rec?;
        rows.push(rec.iter().map(str::to_string).collect());
    }
    Ok((headers, rows))
}

/// UTF-8 (with or without BOM) or UTF-16 LE/BE with BOM (what Excel's "Unicode text" saves).
fn decode(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) {
        let le = bytes[0] == 0xFF;
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) })
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        // Excel on Windows may save "CSV" as Windows-1252.
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

pub fn import(ws: &mut Workspace, kind: Kind, path: &Path) -> Result<ImportReport> {
    import_text(ws, kind, &read_text(path)?)
}

/// `import` for a table given as text (rows pasted from a spreadsheet).
pub fn import_text(ws: &mut Workspace, kind: Kind, text: &str) -> Result<ImportReport> {
    let (headers, rows) = parse_table(text)?;
    if !headers.iter().any(|h| h == "id") {
        bail!("the file needs an \"id\" column (empty id = create a new {})", kind.label().to_lowercase());
    }
    let mut rep = ImportReport::default();
    for (i, row) in rows.iter().enumerate() {
        let line = i + 2;
        rep.rows += 1;
        let get = |col: &str| -> &str {
            headers.iter().position(|h| h == col).and_then(|p| row.get(p)).map(|s| s.as_str()).unwrap_or("")
        };
        let id = get("id").trim().to_string();
        let id = if id.is_empty() {
            match create_from_row(ws, kind, &headers, row) {
                Ok(new_id) => {
                    rep.created.push(new_id.clone());
                    new_id
                }
                Err(e) => {
                    rep.errors.push(format!("line {line}: {e}"));
                    continue;
                }
            }
        } else {
            match ws.get(&id) {
                Some(e) if e.kind == kind => id,
                Some(e) => {
                    rep.errors.push(format!("line {line}: {id} is a {}, not a {}", e.kind, kind));
                    continue;
                }
                None => {
                    rep.errors.push(format!("line {line}: {id} is not in the workspace (pull first?)"));
                    continue;
                }
            }
        };
        let mut changed = 0;
        for (ci, col) in headers.iter().enumerate() {
            let raw = row.get(ci).map(|s| s.as_str()).unwrap_or("");
            if raw.trim().is_empty() || col == "id" || DERIVED.contains(&col.as_str()) {
                continue;
            }
            match apply_cell(ws, &id, col, raw) {
                Ok(true) => changed += 1,
                Ok(false) => {}
                Err(e) => rep.errors.push(format!("line {line} ({id}), {col}: {e}")),
            }
        }
        if changed > 0 {
            rep.entities_changed += 1;
            rep.fields_changed += changed;
        }
    }
    Ok(rep)
}

/// Apply one cell. Returns whether the value changed.
fn apply_cell(ws: &mut Workspace, id: &str, col: &str, raw: &str) -> Result<bool> {
    let e = ws.get(id).unwrap();
    let is_ad = e.kind == Kind::Ad;
    if let Some(slot) = slot_for(col) {
        let values: Vec<String> = if raw.trim_start().starts_with('[') {
            serde_json::from_str(raw).context("expected a JSON list of texts")?
        } else {
            vec![raw.to_string()]
        };
        if content_of(ws, e).map(|c| edit::get_texts(&c.local, slot)).unwrap_or_default() == values {
            return Ok(false);
        }
        // An ad's texts change only that ad (it gets its own copy of the creative).
        if is_ad {
            edit::set_ad_texts(ws, id, slot, &values)?;
        } else {
            edit::set_creative_texts(ws, id, slot, &values)?;
        }
        return Ok(true);
    }
    // An ad's URL parameters are kept in its creative too.
    if is_ad && col == "url_tags" {
        let spec = Kind::Creative.field("url_tags").context("creatives have URL parameters")?;
        let v = edit::parse_input(ws, spec, raw)?;
        if values_equal(v.as_ref(), content_of(ws, e).and_then(|c| c.get("url_tags"))) {
            return Ok(false);
        }
        edit::set_ad_creative_value(ws, id, "url_tags", v)?;
        return Ok(true);
    }
    let key = field_key(col);
    let Some(spec) = e.kind.field(key) else { return Ok(false) };
    if spec.ty == FieldType::ReadOnly {
        return Ok(false);
    }
    let v = edit::parse_input(ws, spec, raw)?;
    if values_equal(v.as_ref(), e.get(key)) {
        return Ok(false);
    }
    edit::set_value(ws, id, key, v)?;
    Ok(true)
}

fn create_from_row(ws: &mut Workspace, kind: Kind, headers: &[String], row: &[String]) -> Result<String> {
    let get = |col: &str| -> String {
        headers.iter().position(|h| h == col).and_then(|p| row.get(p)).cloned().unwrap_or_default()
    };
    let name = get("name");
    if name.trim().is_empty() {
        bail!("new rows need a name");
    }
    let id = match kind {
        Kind::Campaign => edit::new_campaign(ws),
        Kind::AdSet => {
            let parent = get("campaign_id");
            if parent.trim().is_empty() {
                bail!("new ad sets need campaign_id");
            }
            edit::new_adset(ws, parent.trim())?
        }
        Kind::Ad => {
            let parent = get("adset_id");
            if parent.trim().is_empty() {
                bail!("new ads need adset_id");
            }
            edit::new_ad(ws, parent.trim())?
        }
        Kind::Creative => {
            let id = ws.temp_id();
            let mut local = Obj::new();
            local.insert("name".into(), json!(name.trim()));
            ws.entities.insert(id.clone(), Entity::new_local(kind, id.clone(), local));
            id
        }
    };
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_edit_via_csv() {
        let mut ws = Workspace::new("act_1");
        ws.account.currency = "BRL".into();
        let c = json!({"id": "11", "name": "Camp", "status": "ACTIVE", "objective": "OUTCOME_SALES", "daily_budget": "5000"});
        ws.entities.insert(
            "11".into(),
            Entity::from_server(Kind::Campaign, "11", c.as_object().unwrap().clone()),
        );
        let dir = std::env::temp_dir().join(format!("mae-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("c.csv");
        export(&ws, Kind::Campaign, &p, None, None).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("50.00"));
        // Simulate an Excel pt-BR edit: semicolons and decimal comma.
        let edited = "\u{FEFF}id;name;status;daily_budget\n11;Camp 2;PAUSED;80,00\n;Brand new;PAUSED;\n";
        std::fs::write(&p, edited).unwrap();

        let rep = import(&mut ws, Kind::Campaign, &p).unwrap();
        assert!(rep.errors.is_empty(), "{:?}", rep.errors);
        assert_eq!(rep.entities_changed, 2);
        assert_eq!(rep.created.len(), 1);
        let e = ws.get("11").unwrap();
        assert_eq!(e.local["daily_budget"], json!("8000"));
        assert_eq!(e.local["status"], json!("PAUSED"));
        assert_eq!(ws.get(&rep.created[0]).unwrap().name(), "Brand new");
        // Exporting again and re-importing must not create the new campaign twice.
        export(&ws, Kind::Campaign, &p, None, None).unwrap();
        let again = import(&mut ws, Kind::Campaign, &p).unwrap();
        assert!(again.created.is_empty() && again.errors.is_empty(), "{again:?}");
        assert_eq!(again.entities_changed, 0);
        std::fs::remove_dir_all(dir).ok();
    }

    /// Ctrl+C puts the rows on the clipboard as tab-separated text, in the table's order;
    /// pasted back (Import from text), the same text changes nothing, and an edit made
    /// in a spreadsheet comes in.
    #[test]
    fn copied_rows_paste_back() {
        let mut ws = Workspace::new("act_1");
        ws.account.currency = "BRL".into();
        for (id, name) in [("11", "Camp A"), ("12", "Camp B"), ("13", "Camp C")] {
            let c = json!({"id": id, "name": name, "status": "ACTIVE", "objective": "OUTCOME_SALES"});
            ws.entities.insert(id.into(), Entity::from_server(Kind::Campaign, id, c.as_object().unwrap().clone()));
        }
        let ids = ["13".to_string(), "11".to_string()];
        let (text, n) = export_text(&ws, Kind::Campaign, b'\t', Some(&ids)).unwrap();
        assert_eq!(n, 2);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("id\tname\t"), "{}", lines[0]);
        assert!(lines[1].starts_with("13\tCamp C\t") && lines[2].starts_with("11\tCamp A\t"), "{text}");
        assert_eq!(detect_kind_text(&text).unwrap(), Kind::Campaign);
        let same = import_text(&mut ws, Kind::Campaign, &text).unwrap();
        assert!(same.errors.is_empty(), "{:?}", same.errors);
        assert_eq!(same.entities_changed, 0);
        let edited = text.replace("Camp C", "Camp C (copy edited)");
        let rep = import_text(&mut ws, Kind::Campaign, &edited).unwrap();
        assert_eq!(rep.entities_changed, 1);
        assert_eq!(ws.get("13").unwrap().name(), "Camp C (copy edited)");
    }
}
