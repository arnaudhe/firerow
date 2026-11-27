//! SQLite access: schema synchronisation, queries and inserts.

use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::{NaiveDate, NaiveDateTime};
use rusqlite::{Connection, params_from_iter, types::Value};

use crate::config::{App, Condition, Field, FieldType, Table};

/// One row of a configured table. `values` follow the order of the table fields.
#[derive(Debug, Clone)]
pub struct Row {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub values: Vec<Value>,
}

pub enum Filter<'a> {
    All,
    /// Rows whose link column (`parent_id` or a relation field) equals the
    /// given id (`None` = `IS NULL`).
    Link(&'a str, Option<i64>),
    Id(i64),
}

fn column_def(cfg: &App, name: &str, f: &Field) -> String {
    match f.kind {
        FieldType::Number => format!("\"{name}\" NUMERIC"),
        FieldType::String | FieldType::Date | FieldType::Datetime | FieldType::Enum | FieldType::Url => {
            format!("\"{name}\" TEXT")
        }
        FieldType::Relation => format!(
            "\"{name}\" INTEGER REFERENCES \"{}\"(id) ON DELETE SET NULL",
            cfg.sql(f.table.as_deref().unwrap_or_default())
        ),
    }
}

/// Creates missing tables and columns of an app. Never drops anything.
pub fn sync_schema(conn: &Connection, cfg: &App) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    for (key, table) in &cfg.tables {
        let name = &cfg.sql(key);
        let mut cols = vec!["id INTEGER PRIMARY KEY AUTOINCREMENT".to_string()];
        if let Some(parent) = &table.parent {
            cols.push(format!(
                "parent_id INTEGER REFERENCES \"{}\"(id) ON DELETE CASCADE",
                cfg.sql(parent)
            ));
        }
        for (field, def) in &table.fields {
            cols.push(column_def(cfg, field, &def.field()));
        }
        conn.execute(&format!("CREATE TABLE IF NOT EXISTS \"{name}\" ({})", cols.join(", ")), [])
            .with_context(|| format!("creating table {name}"))?;

        // Add columns that appeared in the config since the table was created.
        let existing: Vec<String> = conn
            .prepare(&format!("PRAGMA table_info(\"{name}\")"))?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<Result<_, _>>()?;
        if table.parent.is_some() && !existing.iter().any(|c| c == "parent_id") {
            conn.execute(&format!("ALTER TABLE \"{name}\" ADD COLUMN parent_id INTEGER"), [])?;
        }
        for (field, def) in &table.fields {
            if !existing.contains(field) {
                conn.execute(
                    &format!("ALTER TABLE \"{name}\" ADD COLUMN {}", column_def(cfg, field, &def.field())),
                    [],
                )
                .with_context(|| format!("adding column {name}.{field}"))?;
            }
        }
        if table.parent.is_some() {
            conn.execute(
                &format!("CREATE INDEX IF NOT EXISTS \"{name}_parent\" ON \"{name}\"(parent_id)"),
                [],
            )?;
        }
        for (field, def) in &table.fields {
            if def.field().kind == FieldType::Relation {
                conn.execute(
                    &format!("CREATE INDEX IF NOT EXISTS \"{name}_{field}\" ON \"{name}\"(\"{field}\")"),
                    [],
                )?;
            }
        }
    }
    Ok(())
}

pub fn fetch(
    conn: &Connection,
    cfg: &App,
    table: &str,
    filter: Filter,
    sort: Option<(&str, bool)>,
) -> Result<Vec<Row>> {
    fetch_where(conn, cfg, table, filter, &[], sort)
}

/// Like `fetch`, with extra conditions on field values (view filters).
pub fn fetch_where(
    conn: &Connection,
    cfg: &App,
    table: &str,
    filter: Filter,
    conditions: &[Condition],
    sort: Option<(&str, bool)>,
) -> Result<Vec<Row>> {
    let t = &cfg.tables[table];
    let has_parent = t.parent.is_some();
    let mut cols = vec!["id".to_string()];
    cols.push(if has_parent { "parent_id".into() } else { "NULL".into() });
    cols.extend(t.fields.keys().map(|f| format!("\"{f}\"")));

    let mut sql = format!("SELECT {} FROM \"{}\"", cols.join(", "), cfg.sql(table));
    let mut args: Vec<Value> = vec![];
    match filter {
        Filter::All => {}
        Filter::Id(id) => {
            sql.push_str(" WHERE id = ?");
            args.push(Value::Integer(id));
        }
        // `parent_id` on a table without parent: no filter.
        Filter::Link("parent_id", _) if !has_parent => {}
        Filter::Link(col, Some(id)) => {
            sql.push_str(&format!(" WHERE \"{col}\" = ?"));
            args.push(Value::Integer(id));
        }
        Filter::Link(col, None) => sql.push_str(&format!(" WHERE \"{col}\" IS NULL")),
    }
    for c in conditions {
        let col = match &c.count {
            Some((child, link)) => format!(
                "(SELECT COUNT(*) FROM \"{}\" AS c WHERE c.\"{link}\" = \"{}\".id)",
                cfg.sql(child),
                cfg.sql(table)
            ),
            None => format!("\"{}\"", c.field),
        };
        let vals: Vec<&String> = c.values.iter().flatten().collect();
        let has_null = c.values.iter().any(Option::is_none);
        let marks = vec!["?"; vals.len()].join(", ");
        // Values are bound as text: SQLite converts them for NUMERIC/INTEGER columns.
        let cond = match (c.negate, vals.is_empty(), has_null) {
            (false, false, false) => format!("{col} IN ({marks})"),
            (false, false, true) => format!("({col} IN ({marks}) OR {col} IS NULL)"),
            (false, true, _) => format!("{col} IS NULL"),
            (true, false, false) => format!("({col} IS NULL OR {col} NOT IN ({marks}))"),
            (true, false, true) => format!("({col} IS NOT NULL AND {col} NOT IN ({marks}))"),
            (true, true, _) => format!("{col} IS NOT NULL"),
        };
        sql.push_str(if sql.contains(" WHERE ") { " AND " } else { " WHERE " });
        sql.push_str(&cond);
        // A count has no column affinity: compare it with integers.
        args.extend(vals.into_iter().map(|v| match (&c.count, v.parse::<i64>()) {
            (Some(_), Ok(n)) => Value::Integer(n),
            _ => Value::Text(v.clone()),
        }));
    }
    let (sort_col, desc) = sort.unwrap_or(("id", false));
    sql.push_str(&format!(
        " ORDER BY \"{sort_col}\" {}, id",
        if desc { "DESC" } else { "ASC" }
    ));

    let n = t.fields.len();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(args), |r| {
            Ok(Row {
                id: r.get(0)?,
                parent_id: r.get(1)?,
                values: (0..n).map(|i| r.get(i + 2)).collect::<Result<_, _>>()?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

pub fn get(conn: &Connection, cfg: &App, table: &str, id: i64) -> Result<Option<Row>> {
    Ok(fetch(conn, cfg, table, Filter::Id(id), None)?.into_iter().next())
}

/// Validates the submitted form values and inserts a row.
/// Returns a user-facing error message on validation failure.
/// Validated column values of a row from a submitted form (parent first).
fn form_values(
    conn: &Connection,
    cfg: &App,
    table: &str,
    parent_id: Option<i64>,
    form: &HashMap<String, String>,
) -> Result<(Vec<String>, Vec<Value>), String> {
    let t = &cfg.tables[table];
    if t.parent.is_some() && parent_id.is_none() && !t.is_recursive(table) {
        return Err(format!("{} is required", cfg.parent_label(table)));
    }
    if let (Some(parent), Some(pid)) = (&t.parent, parent_id) {
        if get(conn, cfg, parent, pid).map_err(|e| e.to_string())?.is_none() {
            return Err(format!("parent #{pid} does not exist"));
        }
    }

    let mut cols = vec![];
    let mut args = vec![];
    if t.parent.is_some() {
        cols.push("parent_id".to_string());
        args.push(parent_id.map_or(Value::Null, Value::Integer));
    }
    for (name, def) in &t.fields {
        let f = def.field();
        let label = f.label.as_deref().unwrap_or(name);
        let raw = form.get(name).map(|s| s.trim()).unwrap_or("");
        let value = parse_value(f.kind, raw).map_err(|e| format!("{label}: {e}"))?;
        if let (FieldType::Enum, Value::Text(v)) = (f.kind, &value) {
            if f.option(v).is_none() {
                let allowed: Vec<_> = f.options().iter().map(|o| o.value.to_string()).collect();
                return Err(format!("{label}: '{v}' is not one of {}", allowed.join(", ")));
            }
        }
        if let (Some(target), Value::Integer(id)) = (&f.table, &value) {
            if get(conn, cfg, target, *id).map_err(|e| e.to_string())?.is_none() {
                return Err(format!("{label}: {} #{id} does not exist", cfg.table_label(target)));
            }
        }
        if f.required && value == Value::Null {
            return Err(format!("{label} is required"));
        }
        cols.push(format!("\"{name}\""));
        args.push(value);
    }
    Ok((cols, args))
}

pub fn insert(
    conn: &Connection,
    cfg: &App,
    table: &str,
    parent_id: Option<i64>,
    form: &HashMap<String, String>,
) -> Result<i64, String> {
    let (cols, args) = form_values(conn, cfg, table, parent_id, form)?;
    let marks = vec!["?"; cols.len()].join(", ");
    conn.execute(
        &format!("INSERT INTO \"{}\" ({}) VALUES ({marks})", cfg.sql(table), cols.join(", ")),
        params_from_iter(args),
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
}

/// Replaces every field (and the parent) of a row with the submitted form.
pub fn update(
    conn: &Connection,
    cfg: &App,
    table: &str,
    id: i64,
    parent_id: Option<i64>,
    form: &HashMap<String, String>,
) -> Result<(), String> {
    if get(conn, cfg, table, id).map_err(|e| e.to_string())?.is_none() {
        return Err(format!("record #{id} does not exist"));
    }
    if cfg.tables[table].is_recursive(table) {
        check_no_cycle(conn, cfg, table, id, parent_id)?;
    }
    let (cols, mut args) = form_values(conn, cfg, table, parent_id, form)?;
    let sets: Vec<String> = cols.iter().map(|c| format!("{c} = ?")).collect();
    args.push(Value::Integer(id));
    conn.execute(
        &format!("UPDATE \"{}\" SET {} WHERE id = ?", cfg.sql(table), sets.join(", ")),
        params_from_iter(args),
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// In a recursive table, `id` cannot be placed under itself or one of its descendants.
fn check_no_cycle(conn: &Connection, cfg: &App, table: &str, id: i64, parent: Option<i64>) -> Result<(), String> {
    let mut cur = parent;
    let mut steps = 0;
    while let Some(p) = cur {
        if p == id {
            return Err("a record cannot be placed under itself or one of its descendants".into());
        }
        steps += 1;
        if steps > 10_000 {
            break;
        }
        cur = get(conn, cfg, table, p).map_err(|e| e.to_string())?.and_then(|r| r.parent_id);
    }
    Ok(())
}

/// Whether the link column `col` of `table` may be empty (so it can be unlinked):
/// an optional relation field, or the parent of a recursive table.
pub fn link_optional(cfg: &App, table: &str, col: &str) -> bool {
    let t = &cfg.tables[table];
    match col {
        "parent_id" => t.is_recursive(table),
        f => t.fields.get(f).is_some_and(|d| !d.field().required && d.field().table.is_some()),
    }
}

/// Whether existing rows can be attached through `col` (Link button):
/// any relation field, or the parent of a recursive table.
pub fn link_assignable(cfg: &App, table: &str, col: &str) -> bool {
    let t = &cfg.tables[table];
    match col {
        "parent_id" => t.is_recursive(table),
        f => t.fields.get(f).is_some_and(|d| d.field().table.is_some()),
    }
}

/// Target table of a link column.
fn link_target<'a>(cfg: &'a App, table: &str, col: &str) -> Option<&'a str> {
    let t = &cfg.tables[table];
    match col {
        "parent_id" => t.parent.as_deref(),
        f => t.fields.get(f).and_then(|d| match d {
            crate::config::FieldDef::Full(f) => f.table.as_deref(),
            crate::config::FieldDef::Short(_) => None,
        }),
    }
}

/// Sets (`to = Some`) or clears (`None`) the link column `col` of a row.
pub fn set_link(conn: &Connection, cfg: &App, table: &str, id: i64, col: &str, to: Option<i64>) -> Result<(), String> {
    let allowed = match to {
        Some(_) => link_assignable(cfg, table, col),
        None => link_optional(cfg, table, col),
    };
    if !allowed {
        return Err("this link cannot be changed here".into());
    }
    if get(conn, cfg, table, id).map_err(|e| e.to_string())?.is_none() {
        return Err(format!("record #{id} does not exist"));
    }
    if let Some(target_id) = to {
        let target = link_target(cfg, table, col).ok_or("unknown link")?;
        if get(conn, cfg, target, target_id).map_err(|e| e.to_string())?.is_none() {
            return Err(format!("{} #{target_id} does not exist", cfg.table_label(target)));
        }
        if col == "parent_id" {
            check_no_cycle(conn, cfg, table, id, Some(target_id))?;
        }
    }
    conn.execute(
        &format!("UPDATE \"{}\" SET \"{col}\" = ? WHERE id = ?", cfg.sql(table)),
        rusqlite::params![to, id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// What deleting a record implies: the rows deleted with it (its children,
/// recursively) and the rows that only lose a relation to one of them.
pub struct DeletePlan {
    /// table → ids, in deletion order (descendants last).
    pub deleted: Vec<(String, Vec<i64>)>,
    /// (table, field) → number of rows whose relation is cleared.
    pub unlinked: Vec<(String, String, usize)>,
}

pub fn delete_plan(conn: &Connection, cfg: &App, table: &str, id: i64) -> Result<DeletePlan> {
    let mut deleted: Vec<(String, Vec<i64>)> = vec![(table.to_string(), vec![id])];
    let mut seen: HashMap<String, std::collections::HashSet<i64>> = HashMap::new();
    seen.entry(table.to_string()).or_default().insert(id);
    let mut queue = vec![(table.to_string(), id)];
    while let Some((t, pid)) = queue.pop() {
        for child in cfg.children_of(&t) {
            let kids = fetch(conn, cfg, child, Filter::Link("parent_id", Some(pid)), None)?;
            let new: Vec<i64> = kids
                .iter()
                .map(|k| k.id)
                .filter(|k| seen.entry(child.to_string()).or_default().insert(*k))
                .collect();
            for k in &new {
                queue.push((child.to_string(), *k));
            }
            if !new.is_empty() {
                match deleted.iter_mut().find(|(tn, _)| tn == child) {
                    Some((_, ids)) => ids.extend(new),
                    None => deleted.push((child.to_string(), new)),
                }
            }
        }
    }
    let mut unlinked = vec![];
    for (t, f) in cfg.relations_to_all() {
        let mut count = 0;
        for (target, ids) in &deleted {
            if cfg.tables[t].fields[f].field().table.as_deref() != Some(target.as_str()) {
                continue;
            }
            for id in ids {
                for r in fetch(conn, cfg, t, Filter::Link(f, Some(*id)), None)? {
                    if !seen.get(t).is_some_and(|s| s.contains(&r.id)) {
                        count += 1;
                    }
                }
            }
        }
        if count > 0 {
            unlinked.push((t.to_string(), f.to_string(), count));
        }
    }
    Ok(DeletePlan { deleted, unlinked })
}

/// Deletes a record, its children (recursively) and clears the relations
/// pointing to them, in one transaction. Done here rather than relying on
/// SQLite foreign keys, which columns added by ALTER TABLE do not have.
pub fn delete(conn: &Connection, cfg: &App, table: &str, id: i64) -> Result<()> {
    let plan = delete_plan(conn, cfg, table, id)?;
    let tx = conn.unchecked_transaction()?;
    for (target, ids) in &plan.deleted {
        for (t, f) in cfg.relations_to(target) {
            for id in ids {
                tx.execute(&format!("UPDATE \"{}\" SET \"{f}\" = NULL WHERE \"{f}\" = ?", cfg.sql(t)), [id])?;
            }
        }
    }
    for (t, ids) in plan.deleted.iter().rev() {
        for id in ids {
            tx.execute(&format!("DELETE FROM \"{}\" WHERE id = ?", cfg.sql(t)), [id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn parse_value(kind: FieldType, raw: &str) -> Result<Value, String> {
    if raw.is_empty() {
        return Ok(Value::Null);
    }
    match kind {
        FieldType::String | FieldType::Enum => Ok(Value::Text(raw.to_string())),
        FieldType::Url => parse_url(raw).map(Value::Text),
        FieldType::Relation => {
            raw.parse::<i64>().map(Value::Integer).map_err(|_| "invalid reference".into())
        }
        FieldType::Number => {
            if let Ok(i) = raw.parse::<i64>() {
                Ok(Value::Integer(i))
            } else {
                raw.parse::<f64>().map(Value::Real).map_err(|_| "not a number".into())
            }
        }
        FieldType::Date => NaiveDate::parse_from_str(raw, "%Y-%m-%d")
            .map(|d| Value::Text(d.format("%Y-%m-%d").to_string()))
            .map_err(|_| "expected a date YYYY-MM-DD".into()),
        FieldType::Datetime => ["%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"]
            .iter()
            .find_map(|fmt| NaiveDateTime::parse_from_str(raw, fmt).ok())
            .map(|d| Value::Text(d.format("%Y-%m-%d %H:%M:%S").to_string()))
            .ok_or_else(|| "expected a datetime YYYY-MM-DD HH:MM".into()),
    }
}

/// Accepts `http(s)://…` addresses; a bare `example.org/page` gets `https://`.
/// Other schemes (`javascript:`, `data:`…) are refused.
fn parse_url(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_whitespace) {
        return Err("a URL cannot contain spaces".into());
    }
    let url = match raw.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") => {
            format!("{}://{rest}", scheme.to_ascii_lowercase())
        }
        Some(_) => return Err("only http and https URLs are allowed".into()),
        None => {
            // `mailto:x`, `javascript:x`… (a scheme has no dot); `host.tld:8080` is fine.
            if raw.split_once(':').is_some_and(|(before, _)| !before.contains('.')) {
                return Err("only http and https URLs are allowed".into());
            }
            format!("https://{raw}")
        }
    };
    let host = url.split_once("://").map_or("", |(_, r)| r);
    if host.is_empty() || host.starts_with('/') {
        return Err("missing host".into());
    }
    Ok(url)
}

/// Formats a value for display.
pub fn show(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Integer(i) => i.to_string(),
        Value::Real(f) => f.to_string(),
        Value::Text(s) => s.clone(),
        Value::Blob(b) => format!("<{} bytes>", b.len()),
    }
}

/// Display label of a row, using the table `display` template.
pub fn label(t: &Table, row: &Row) -> String {
    let value_of = |name: &str| -> Option<String> {
        t.fields.get_index_of(name).map(|i| show(&row.values[i]))
    };
    let out = match &t.display {
        Some(tpl) => {
            let mut out = String::new();
            let mut rest = tpl.as_str();
            while let Some(start) = rest.find('{') {
                out.push_str(&rest[..start]);
                let after = &rest[start + 1..];
                match after.find('}') {
                    Some(end) => {
                        let key = &after[..end];
                        match key {
                            "id" => out.push_str(&row.id.to_string()),
                            _ => out.push_str(&value_of(key).unwrap_or_default()),
                        }
                        rest = &after[end + 1..];
                    }
                    None => {
                        out.push_str(&rest[start..]);
                        rest = "";
                    }
                }
            }
            out.push_str(rest);
            out
        }
        None => row.values.first().map(show).unwrap_or_default(),
    };
    if out.trim().is_empty() { format!("#{}", row.id) } else { out }
}

/// Labels of the rows referenced by the relation fields of a table:
/// field index → (target table, id → label).
pub type RelLabels = HashMap<usize, (String, HashMap<i64, String>)>;

pub fn relation_labels(conn: &Connection, cfg: &App, table: &str) -> Result<RelLabels> {
    let mut out = RelLabels::new();
    for (i, def) in cfg.tables[table].fields.values().enumerate() {
        if let Some(target) = def.field().table {
            let tt = &cfg.tables[&target];
            let labels = fetch(conn, cfg, &target, Filter::All, None)?
                .iter()
                .map(|r| (r.id, label(tt, r)))
                .collect();
            out.insert(i, (target, labels));
        }
    }
    Ok(out)
}

/// Number of rows of `table` per value of the link column `col`
/// (used to show how many children each row has).
pub fn count_by(conn: &Connection, cfg: &App, table: &str, col: &str) -> Result<HashMap<i64, i64>> {
    if col == "parent_id" && cfg.tables[table].parent.is_none() {
        return Ok(HashMap::new());
    }
    let sql = format!(
        "SELECT \"{col}\", COUNT(*) FROM \"{}\" WHERE \"{col}\" IS NOT NULL GROUP BY 1",
        cfg.sql(table)
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> (Connection, crate::config::Config) {
        let yaml = r#"
database: ":memory:"
apps:
  t:
    tables:
      site: { fields: { name: string } }
      year: { fields: { y: number } }
      event:
        parent: site
        fields: { title: string, year: { type: relation, table: year } }
      person:
        parent: person
        fields: { name: string }
"#;
        let mut cfg: crate::config::Config = serde_yaml::from_str(yaml).unwrap();
        cfg.finish_load().unwrap();
        let conn = Connection::open_in_memory().unwrap();
        sync_schema(&conn, &cfg.apps["t"]).unwrap();
        (conn, cfg)
    }

    fn form(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM t_{table}"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn delete_cascades_children_and_clears_relations() {
        let (conn, cfg) = app();
        let a = &cfg.apps["t"];
        let lyon = insert(&conn, a, "site", None, &form(&[("name", "Lyon")])).unwrap();
        let paris = insert(&conn, a, "site", None, &form(&[("name", "Paris")])).unwrap();
        let y = insert(&conn, a, "year", None, &form(&[("y", "2026")])).unwrap();
        insert(&conn, a, "event", Some(lyon), &form(&[("title", "A"), ("year", &y.to_string())])).unwrap();
        let b = insert(&conn, a, "event", Some(paris), &form(&[("title", "B"), ("year", &y.to_string())])).unwrap();

        let plan = delete_plan(&conn, a, "site", lyon).unwrap();
        assert_eq!(plan.deleted, vec![("site".to_string(), vec![lyon]), ("event".to_string(), vec![1])]);
        delete(&conn, a, "site", lyon).unwrap();
        assert_eq!((count(&conn, "site"), count(&conn, "event")), (1, 1));

        // Deleting the year keeps event B, without its year.
        let plan = delete_plan(&conn, a, "year", y).unwrap();
        assert_eq!(plan.unlinked, vec![("event".to_string(), "year".to_string(), 1)]);
        delete(&conn, a, "year", y).unwrap();
        assert_eq!(get(&conn, a, "event", b).unwrap().unwrap().values[1], Value::Null);
    }

    #[test]
    fn recursive_delete_link_and_cycles() {
        let (conn, cfg) = app();
        let a = &cfg.apps["t"];
        let jean = insert(&conn, a, "person", None, &form(&[("name", "Jean")])).unwrap();
        let pierre = insert(&conn, a, "person", Some(jean), &form(&[("name", "Pierre")])).unwrap();
        let julien = insert(&conn, a, "person", Some(pierre), &form(&[("name", "Julien")])).unwrap();
        let other = insert(&conn, a, "person", None, &form(&[("name", "Other")])).unwrap();

        // No cycles, through edit or link.
        assert!(update(&conn, a, "person", jean, Some(julien), &form(&[("name", "Jean")])).is_err());
        assert!(set_link(&conn, a, "person", jean, "parent_id", Some(jean)).is_err());
        // Unlink makes a root, link attaches elsewhere.
        set_link(&conn, a, "person", pierre, "parent_id", None).unwrap();
        set_link(&conn, a, "person", pierre, "parent_id", Some(other)).unwrap();
        // An event must keep its site: neither unlink nor link through parent_id.
        assert!(!link_optional(a, "event", "parent_id") && !link_assignable(a, "event", "parent_id"));

        delete(&conn, a, "person", other).unwrap();
        assert_eq!(count(&conn, "person"), 1); // Other, Pierre and Julien are gone
    }

    #[test]
    fn filter_on_child_count() {
        let (conn, cfg) = app();
        let a = &cfg.apps["t"];
        let jean = insert(&conn, a, "person", None, &form(&[("name", "Jean")])).unwrap();
        let pierre = insert(&conn, a, "person", Some(jean), &form(&[("name", "Pierre")])).unwrap();
        insert(&conn, a, "person", Some(pierre), &form(&[("name", "Julien")])).unwrap();
        let lyon = insert(&conn, a, "site", None, &form(&[("name", "Lyon")])).unwrap();
        insert(&conn, a, "site", None, &form(&[("name", "Paris")])).unwrap();
        insert(&conn, a, "event", Some(lyon), &form(&[("title", "A")])).unwrap();

        let names = |table: &str, yaml: &str| -> Vec<String> {
            let opts: crate::config::RowOptions = serde_yaml::from_str(yaml).unwrap();
            let conds = opts.conditions(a, table).unwrap();
            fetch_where(&conn, a, table, Filter::All, &conds, None)
                .unwrap()
                .iter()
                .map(|r| show(&r.values[0]))
                .collect()
        };
        assert_eq!(names("person", "filter: { count(person): 0 }"), ["Julien"]);
        assert_eq!(names("person", "filter: { count(person): { not: 0 } }"), ["Jean", "Pierre"]);
        assert_eq!(names("site", "filter: { count(event): 0 }"), ["Paris"]);
        let bad: crate::config::RowOptions = serde_yaml::from_str("filter: { count(year): 0 }").unwrap();
        assert!(bad.conditions(a, "site").is_err()); // year is not linked to site
    }

    #[test]
    fn urls() {
        assert_eq!(parse_url("https://example.org/a").unwrap(), "https://example.org/a");
        assert_eq!(parse_url("HTTP://Example.org").unwrap(), "http://Example.org");
        assert_eq!(parse_url("example.org/page").unwrap(), "https://example.org/page");
        assert_eq!(parse_url("example.org:8080").unwrap(), "https://example.org:8080");
        assert!(parse_url("javascript:alert(1)").is_err());
        assert!(parse_url("JavaScript://x").is_err());
        assert!(parse_url("data:text/html,x").is_err());
        assert!(parse_url("mailto:a@b.c").is_err());
        assert!(parse_url("https://").is_err());
        assert!(parse_url("a b.org").is_err());
    }
}
