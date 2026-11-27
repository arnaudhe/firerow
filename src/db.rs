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
        let col = format!("\"{}\"", c.field);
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
        args.extend(vals.into_iter().map(|v| Value::Text(v.clone())));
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
pub fn insert(
    conn: &Connection,
    cfg: &App,
    table: &str,
    parent_id: Option<i64>,
    form: &HashMap<String, String>,
) -> Result<i64, String> {
    let t = &cfg.tables[table];
    if t.parent.is_some() && parent_id.is_none() && !t.is_recursive(table) {
        return Err(format!("a parent {} is required", cfg.table_label(t.parent.as_ref().unwrap())));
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
    let marks = vec!["?"; cols.len()].join(", ");
    conn.execute(
        &format!("INSERT INTO \"{}\" ({}) VALUES ({marks})", cfg.sql(table), cols.join(", ")),
        params_from_iter(args),
    )
    .map_err(|e| e.to_string())?;
    Ok(conn.last_insert_rowid())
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
    use super::parse_url;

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
