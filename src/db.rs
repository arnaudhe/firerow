//! SQLite access: schema synchronisation, queries and inserts.

use std::collections::HashMap;

use anyhow::{Context, Result};
use chrono::{NaiveDate, NaiveDateTime};
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value};

use crate::config::{App, Condition, Field, FieldType};

/// One row of a configured table. `values` follow the order of the table fields.
#[derive(Debug, Clone)]
pub struct Row {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub values: Vec<Value>,
    /// Display label (`display` template), computed by SQL.
    pub label: String,
}

impl Row {
    /// The label to show: the computed label, or `#id` when it is empty.
    pub fn display(&self) -> String {
        if self.label.trim().is_empty() { format!("#{}", self.id) } else { self.label.clone() }
    }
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

/// SQL functions used by computed fields.
pub fn register_functions(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    use rusqlite::types::ValueRef;
    conn.create_scalar_function(
        "firerow_urlencode",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let s = match ctx.get_raw(0) {
                ValueRef::Null => return Ok(None),
                ValueRef::Integer(i) => i.to_string(),
                ValueRef::Real(f) => f.to_string(),
                ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned(),
            };
            Ok(Some(urlencoding::encode(&s).into_owned()))
        },
    )?;
    Ok(())
}

/// Alias of the table at nesting level `depth` in generated SQL (`a0` is the
/// queried table, `a1`, `a2`… the subqueries of lookups and sums).
fn alias(depth: usize) -> String {
    format!("a{depth}")
}

/// SQL expression of the field `name` of `table`, for the row available under
/// the alias of `depth`. Stored fields are columns; computed ones are
/// expanded (recursively: a lookup of a computed field, a formula using a
/// lookup…). Any empty input gives an empty result (`||` and arithmetic
/// propagate NULL). Cycles and depth are checked at load (`MAX_DEPTH`).
fn field_sql(cfg: &App, table: &str, name: &str, depth: usize) -> String {
    use crate::config::{Computed, Derived, Operand, Part};
    let me = alias(depth);
    if name == "id" {
        return format!("{me}.id");
    }
    let Some(f) = cfg.tables[table].fields.get(name) else { return "NULL".into() };
    if !f.is_computed() {
        return format!("{me}.\"{name}\"");
    }
    if depth > 4 * crate::config::MAX_DEPTH {
        return "NULL".into(); // unreachable after the load checks; never loop
    }
    let round = |expr: String| match f.decimals {
        Some(d) => format!("ROUND({expr}, {d})"),
        None => expr,
    };
    let sub = alias(depth + 1);
    match &f.derived {
        Some(Derived::Lookup { link, table: target, field }) => {
            return format!(
                "(SELECT {} FROM \"{}\" AS {sub} WHERE {sub}.id = {me}.\"{link}\")",
                field_sql(cfg, target, field, depth + 1),
                cfg.sql(target)
            );
        }
        Some(Derived::Count { table: other, link }) => {
            return format!("(SELECT COUNT(*) FROM \"{}\" AS {sub} WHERE {sub}.\"{link}\" = {me}.id)", cfg.sql(other));
        }
        Some(Derived::Sum { table: other, link, field }) => {
            return round(format!(
                "(SELECT COALESCE(SUM({}), 0) FROM \"{}\" AS {sub} WHERE {sub}.\"{link}\" = {me}.id)",
                field_sql(cfg, other, field, depth + 1),
                cfg.sql(other)
            ));
        }
        None => {}
    }
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let col = |n: &str| field_sql(cfg, table, n, depth);
    match f.computed() {
        Some(Computed::Format(parts)) => {
            let items: Vec<String> = parts
                .iter()
                .map(|p| match p {
                    // In a URL, literal spaces are encoded too (the rest is the author's URL).
                    Part::Text(t) if f.kind == FieldType::Url => quote(&t.replace(' ', "%20")),
                    Part::Text(t) => quote(t),
                    Part::Field(n) if f.kind == FieldType::Url => {
                        format!("firerow_urlencode({})", placeholder_sql(cfg, table, n, depth))
                    }
                    Part::Field(n) => placeholder_sql(cfg, table, n, depth),
                })
                .collect();
            format!("({})", items.join(" || "))
        }
        Some(Computed::Formula(a, rest)) => {
            let operand = |o: &Operand| match o {
                Operand::Field(n) => col(n),
                Operand::Number(n) => n.clone(),
            };
            round(match rest {
                None => operand(&a),
                // Division in floating point; x / 0 gives NULL in SQLite.
                Some(('/', b)) => format!("(CAST({} AS REAL) / {})", operand(&a), operand(&b)),
                Some((op, b)) => format!("({} {op} {})", operand(&a), operand(&b)),
            })
        }
        None => "NULL".into(),
    }
}

/// Text of a `{...}` placeholder (display or computed format) for the row
/// under the alias of `depth`: a field, `id`, or `<link>.<field>` where the
/// field may be `display` (the linked row's label). NULL when empty.
fn placeholder_sql(cfg: &App, table: &str, p: &str, depth: usize) -> String {
    match p.split_once('.') {
        None => format!("CAST({} AS TEXT)", field_sql(cfg, table, p, depth)),
        Some((link, field)) => {
            let Ok((col, target)) = cfg.resolve_link(table, link, field) else { return "NULL".into() };
            if depth >= 2 * crate::config::MAX_DEPTH {
                return "NULL".into(); // e.g. {parent.display} in a recursive table: stop the chain
            }
            let (me, sub) = (alias(depth), alias(depth + 1));
            let value = match field {
                "display" if !cfg.tables[&target].fields.contains_key("display") => label_sql(cfg, &target, depth + 1),
                f => format!("CAST({} AS TEXT)", field_sql(cfg, &target, f, depth + 1)),
            };
            format!("(SELECT {value} FROM \"{}\" AS {sub} WHERE {sub}.id = {me}.\"{col}\")", cfg.sql(&target))
        }
    }
}

/// Display label of the row under the alias of `depth`: the `display`
/// template (missing parts left empty), or the first field.
fn label_sql(cfg: &App, table: &str, depth: usize) -> String {
    use crate::config::{Computed, Part};
    let t = &cfg.tables[table];
    let quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let parts = match t.display.as_deref() {
        Some(tpl) => match Computed::parse(FieldType::String, tpl) {
            Ok(Computed::Format(parts)) => parts,
            _ => vec![Part::Text(tpl.to_string())],
        },
        None => match t.fields.get_index(0) {
            // A relation as first field shows the linked row's label.
            Some((name, d)) if d.table.is_some() && !d.is_computed() => {
                vec![Part::Field(format!("{name}.display"))]
            }
            Some((name, _)) => vec![Part::Field(name.clone())],
            None => vec![],
        },
    };
    let items: Vec<String> = parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => quote(t),
            Part::Field(f) => format!("COALESCE({}, '')", placeholder_sql(cfg, table, f, depth)),
        })
        .collect();
    if items.is_empty() { "''".into() } else { format!("({})", items.join(" || ")) }
}

/// Creates missing tables and columns of an app. Never drops anything.
pub fn sync_schema(conn: &Connection, cfg: &App) -> Result<()> {
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    register_functions(conn)?;
    for (key, table) in &cfg.tables {
        let name = &cfg.sql(key);
        let mut cols = vec!["id INTEGER PRIMARY KEY AUTOINCREMENT".to_string()];
        if let Some(parent) = &table.parent {
            cols.push(format!("parent_id INTEGER REFERENCES \"{}\"(id) ON DELETE CASCADE", cfg.sql(parent)));
        }
        for (field, def) in table.fields.iter().filter(|(_, d)| !d.is_computed()) {
            cols.push(column_def(cfg, field, def));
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
        for (field, def) in table.fields.iter().filter(|(_, d)| !d.is_computed()) {
            if !existing.contains(field) {
                conn.execute(&format!("ALTER TABLE \"{name}\" ADD COLUMN {}", column_def(cfg, field, def)), [])
                    .with_context(|| format!("adding column {name}.{field}"))?;
            }
        }
        if table.parent.is_some() {
            conn.execute(&format!("CREATE INDEX IF NOT EXISTS \"{name}_parent\" ON \"{name}\"(parent_id)"), [])?;
        }
        for (field, def) in &table.fields {
            if def.kind == FieldType::Relation {
                conn.execute(&format!("CREATE INDEX IF NOT EXISTS \"{name}_{field}\" ON \"{name}\"(\"{field}\")"), [])?;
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
    fetch_page(conn, cfg, table, filter, conditions, sort, None)
}

/// A page of results: at most `limit` rows after skipping `offset`.
#[derive(Debug, Clone, Copy)]
pub struct Page {
    pub limit: i64,
    pub offset: i64,
}

/// Like `fetch_where`, optionally limited to a page.
pub fn fetch_page(
    conn: &Connection,
    cfg: &App,
    table: &str,
    filter: Filter,
    conditions: &[Condition],
    sort: Option<(&str, bool)>,
    page: Option<Page>,
) -> Result<Vec<Row>> {
    let n = cfg.tables[table].fields.len();
    let (mut sql, mut args) = select_sql(cfg, table, filter, conditions);
    let (sort_col, desc) = sort.unwrap_or(("id", false));
    sql.push_str(&format!(" ORDER BY \"{sort_col}\" {}, id", if desc { "DESC" } else { "ASC" }));
    if let Some(p) = page {
        sql.push_str(" LIMIT ? OFFSET ?");
        args.extend([Value::Integer(p.limit), Value::Integer(p.offset)]);
    }
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(args), |r| {
            Ok(Row {
                id: r.get(0)?,
                parent_id: r.get(1)?,
                values: (0..n).map(|i| r.get(i + 2)).collect::<Result<_, _>>()?,
                label: r.get::<_, Option<String>>(n + 2)?.unwrap_or_default(),
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(rows)
}

/// Number of rows matching a filter and conditions.
pub fn count_where(conn: &Connection, cfg: &App, table: &str, filter: Filter, conditions: &[Condition]) -> Result<i64> {
    // Wrapped, as conditions may refer to computed columns by their alias.
    let (sql, args) = select_sql(cfg, table, filter, conditions);
    Ok(conn.query_row(&format!("SELECT COUNT(*) FROM ({sql})"), params_from_iter(args), |r| r.get(0))?)
}

/// `SELECT id, parent_id, <fields>, __label FROM <table> AS a0 [WHERE ...]`
/// and its bound values.
fn select_sql(cfg: &App, table: &str, filter: Filter, conditions: &[Condition]) -> (String, Vec<Value>) {
    let t = &cfg.tables[table];
    let has_parent = t.parent.is_some();
    let mut cols = vec!["id".to_string()];
    cols.push(if has_parent { "parent_id".into() } else { "NULL".into() });
    cols.extend(t.fields.iter().map(|(name, def)| match def.is_computed() {
        true => format!("{} AS \"{name}\"", field_sql(cfg, table, name, 0)),
        false => format!("\"{name}\""),
    }));
    cols.push(format!("{} AS \"__label\"", label_sql(cfg, table, 0)));

    let mut sql = format!("SELECT {} FROM \"{}\" AS {}", cols.join(", "), cfg.sql(table), alias(0));
    let mut args: Vec<Value> = vec![];
    // Conditions joined with AND (the selected columns may hold subqueries
    // with their own WHERE, so the SQL text cannot tell).
    let mut wheres: Vec<String> = vec![];
    match filter {
        Filter::All => {}
        Filter::Id(id) => {
            wheres.push("id = ?".into());
            args.push(Value::Integer(id));
        }
        // `parent_id` on a table without parent: no filter.
        Filter::Link("parent_id", _) if !has_parent => {}
        Filter::Link(col, Some(id)) => {
            wheres.push(format!("\"{col}\" = ?"));
            args.push(Value::Integer(id));
        }
        Filter::Link(col, None) => wheres.push(format!("\"{col}\" IS NULL")),
    }
    for c in conditions {
        let col = match &c.count {
            Some((child, link)) => {
                format!("(SELECT COUNT(*) FROM \"{}\" AS a1 WHERE a1.\"{link}\" = a0.id)", cfg.sql(child))
            }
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
        wheres.push(cond);
        // Counts and computed numbers have no column affinity: compare them with numbers.
        let numeric =
            c.count.is_some() || t.fields.get(&c.field).is_some_and(|d| d.is_computed() && d.kind == FieldType::Number);
        args.extend(vals.into_iter().map(|v| match (numeric, v.parse::<i64>(), v.parse::<f64>()) {
            (true, Ok(n), _) => Value::Integer(n),
            (true, _, Ok(x)) => Value::Real(x),
            _ => Value::Text(v.clone()),
        }));
    }
    if !wheres.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&wheres.join(" AND "));
    }
    (sql, args)
}

/// Number of rows of a table.
pub fn count(conn: &Connection, cfg: &App, table: &str) -> Result<i64> {
    Ok(conn.query_row(&format!("SELECT COUNT(*) FROM \"{}\"", cfg.sql(table)), [], |r| r.get(0))?)
}

/// Whether a row exists.
pub fn exists(conn: &Connection, cfg: &App, table: &str, id: i64) -> Result<bool> {
    let sql = format!("SELECT 1 FROM \"{}\" WHERE id = ?", cfg.sql(table));
    Ok(conn.prepare(&sql)?.exists([id])?)
}

/// Parent of a row: `None` if the row does not exist, `Some(None)` for a root.
pub fn parent_of(conn: &Connection, cfg: &App, table: &str, id: i64) -> Result<Option<Option<i64>>> {
    if cfg.tables[table].parent.is_none() {
        return Ok(exists(conn, cfg, table, id)?.then_some(None));
    }
    let sql = format!("SELECT parent_id FROM \"{}\" WHERE id = ?", cfg.sql(table));
    Ok(conn.query_row(&sql, [id], |r| r.get(0)).optional()?)
}

/// Ids of the rows of `table` whose column `col` holds `value`.
pub fn ids_where(conn: &Connection, cfg: &App, table: &str, col: &str, value: i64) -> Result<Vec<i64>> {
    let sql = format!("SELECT id FROM \"{}\" WHERE \"{col}\" = ? ORDER BY id", cfg.sql(table));
    let mut stmt = conn.prepare(&sql)?;
    let ids = stmt.query_map([value], |r| r.get(0))?.collect::<Result<_, _>>()?;
    Ok(ids)
}

/// (id, label) of every row of a table, without computing its other fields:
/// for drop-downs and links to rows.
pub fn labels(conn: &Connection, cfg: &App, table: &str) -> Result<Vec<(i64, String)>> {
    let sql = format!("SELECT a0.id, {} FROM \"{}\" AS a0 ORDER BY a0.id", label_sql(cfg, table, 0), cfg.sql(table));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        let id: i64 = r.get(0)?;
        let label: Option<String> = r.get(1)?;
        Ok((id, label.filter(|l| !l.trim().is_empty()).unwrap_or_else(|| format!("#{id}"))))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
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
    if let (Some(parent), Some(pid)) = (&t.parent, parent_id)
        && !exists(conn, cfg, parent, pid).map_err(|e| e.to_string())?
    {
        return Err(format!("parent #{pid} does not exist"));
    }

    let mut cols = vec![];
    let mut args = vec![];
    if t.parent.is_some() {
        cols.push("parent_id".to_string());
        args.push(parent_id.map_or(Value::Null, Value::Integer));
    }
    for (name, f) in t.fields.iter().filter(|(_, d)| !d.is_computed()) {
        let raw = form.get(name).map(|s| s.trim()).unwrap_or("");
        cols.push(format!("\"{name}\""));
        args.push(field_value(conn, cfg, name, f, raw)?);
    }
    Ok((cols, args))
}

/// Validated value of a stored field from its submitted text (empty = NULL).
fn field_value(conn: &Connection, cfg: &App, name: &str, f: &Field, raw: &str) -> Result<Value, String> {
    let label = f.label_or(name);
    let value = parse_value(f.kind, raw).map_err(|e| format!("{label}: {e}"))?;
    if let (FieldType::Enum, Value::Text(v)) = (f.kind, &value)
        && f.option(v).is_none()
    {
        let allowed: Vec<_> = f.options().iter().map(|o| o.value.to_string()).collect();
        return Err(format!("{label}: '{v}' is not one of {}", allowed.join(", ")));
    }
    if let (Some(target), Value::Integer(id)) = (&f.table, &value)
        && !exists(conn, cfg, target, *id).map_err(|e| e.to_string())?
    {
        return Err(format!("{label}: {} #{id} does not exist", cfg.table_label(target)));
    }
    if f.required && value == Value::Null {
        return Err(format!("{label} is required"));
    }
    Ok(value)
}

/// Sets one stored field of a row (e.g. a board card dropped in another column).
pub fn set_field(conn: &Connection, cfg: &App, table: &str, id: i64, field: &str, raw: &str) -> Result<(), String> {
    let f = cfg.tables[table].fields.get(field).filter(|f| !f.is_computed()).ok_or("unknown field")?;
    if !exists(conn, cfg, table, id).map_err(|e| e.to_string())? {
        return Err(format!("record #{id} does not exist"));
    }
    let value = field_value(conn, cfg, field, f, raw.trim())?;
    conn.execute(
        &format!("UPDATE \"{}\" SET \"{field}\" = ? WHERE id = ?", cfg.sql(table)),
        rusqlite::params![value, id],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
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
    if !exists(conn, cfg, table, id).map_err(|e| e.to_string())? {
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
        cur = parent_of(conn, cfg, table, p).map_err(|e| e.to_string())?.flatten();
    }
    Ok(())
}

/// Whether the link column `col` of `table` may be empty (so it can be unlinked):
/// an optional relation field, or the parent of a recursive table.
pub fn link_optional(cfg: &App, table: &str, col: &str) -> bool {
    let t = &cfg.tables[table];
    match col {
        "parent_id" => t.is_recursive(table),
        f => t.fields.get(f).is_some_and(|d| !d.required && d.table.is_some()),
    }
}

/// Whether existing rows can be attached through `col` (Link button):
/// any relation field, or the parent of a recursive table.
pub fn link_assignable(cfg: &App, table: &str, col: &str) -> bool {
    let t = &cfg.tables[table];
    match col {
        "parent_id" => t.is_recursive(table),
        f => t.fields.get(f).is_some_and(|d| d.table.is_some()),
    }
}

/// Target table of a link column.
fn link_target<'a>(cfg: &'a App, table: &str, col: &str) -> Option<&'a str> {
    let t = &cfg.tables[table];
    match col {
        "parent_id" => t.parent.as_deref(),
        f => t.fields.get(f).and_then(|d| d.table.as_deref()),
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
    if !exists(conn, cfg, table, id).map_err(|e| e.to_string())? {
        return Err(format!("record #{id} does not exist"));
    }
    if let Some(target_id) = to {
        let target = link_target(cfg, table, col).ok_or("unknown link")?;
        if !exists(conn, cfg, target, target_id).map_err(|e| e.to_string())? {
            return Err(format!("{} #{target_id} does not exist", cfg.table_label(target)));
        }
        if col == "parent_id" {
            check_no_cycle(conn, cfg, table, id, Some(target_id))?;
        }
    }
    conn.execute(&format!("UPDATE \"{}\" SET \"{col}\" = ? WHERE id = ?", cfg.sql(table)), rusqlite::params![to, id])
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
            let kids = ids_where(conn, cfg, child, "parent_id", pid)?;
            let new: Vec<i64> =
                kids.into_iter().filter(|k| seen.entry(child.to_string()).or_default().insert(*k)).collect();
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
            if cfg.tables[t].fields[f].table.as_deref() != Some(target.as_str()) {
                continue;
            }
            for id in ids {
                for rid in ids_where(conn, cfg, t, f, *id)? {
                    if !seen.get(t).is_some_and(|s| s.contains(&rid)) {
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
        FieldType::Relation => raw.parse::<i64>().map(Value::Integer).map_err(|_| "invalid reference".into()),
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

/// Labels of the rows referenced by the relation fields of a table:
/// field index → (target table, id → label).
pub type RelLabels = HashMap<usize, (String, HashMap<i64, String>)>;

pub fn relation_labels(conn: &Connection, cfg: &App, table: &str) -> Result<RelLabels> {
    let mut out = RelLabels::new();
    for (i, def) in cfg.tables[table].fields.values().enumerate() {
        if let Some(target) = def.table.clone() {
            let labels = labels(conn, cfg, &target)?.into_iter().collect();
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
    let sql = format!("SELECT \"{col}\", COUNT(*) FROM \"{}\" WHERE \"{col}\" IS NOT NULL GROUP BY 1", cfg.sql(table));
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
    fn computed_fields() {
        let yaml = r#"
database: ":memory:"
apps:
  t:
    tables:
      site:
        fields:
          name: string
          city: string
          capacity: number
          used: number
          title: { type: string, compute: "{name} ({city})" }
          maps: { type: url, compute: "https://maps.example/?q={name} {city}" }
          ratio: { type: number, compute: "used / capacity", decimals: 2 }
          double: { type: number, compute: "capacity * 2" }
"#;
        let mut cfg: crate::config::Config = serde_yaml::from_str(yaml).unwrap();
        cfg.finish_load().unwrap();
        let conn = Connection::open_in_memory().unwrap();
        let a = &cfg.apps["t"];
        sync_schema(&conn, a).unwrap();
        insert(
            &conn,
            a,
            "site",
            None,
            &form(&[("name", "Le Zénith"), ("city", "Nantes"), ("capacity", "3"), ("used", "1")]),
        )
        .unwrap();
        insert(&conn, a, "site", None, &form(&[("name", "Hangar"), ("capacity", "0"), ("used", "5")])).unwrap();

        let rows = fetch(&conn, a, "site", Filter::All, Some(("ratio", true))).unwrap();
        let v = |r: &Row, i: usize| show(&r.values[i]);
        // Sorted on a computed field (desc, NULL last in SQLite's DESC order).
        assert_eq!(v(&rows[0], 4), "Le Zénith (Nantes)");
        assert_eq!(v(&rows[0], 5), "https://maps.example/?q=Le%20Z%C3%A9nith%20Nantes");
        assert_eq!(v(&rows[0], 6), "0.33");
        assert_eq!(v(&rows[0], 7), "6");
        // Missing input (no city) or division by zero: empty.
        assert_eq!((v(&rows[1], 4), v(&rows[1], 5), v(&rows[1], 6)), (String::new(), String::new(), String::new()));
        // Filter on a computed field.
        let opts: crate::config::RowOptions = serde_yaml::from_str("filter: { double: 6 }").unwrap();
        let rows = fetch_where(&conn, a, "site", Filter::All, &opts.conditions(a, "site").unwrap(), None).unwrap();
        assert_eq!(rows.len(), 1);
        // Computed columns are not stored.
        let cols: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('t_site')", [], |r| r.get(0)).unwrap();
        assert_eq!(cols, 5);
    }

    #[test]
    fn lookups_and_counts() {
        let yaml = r#"
database: ":memory:"
apps:
  t:
    tables:
      site:
        fields:
          name: string
          capacity: number
          kind: { type: enum, values: [hall, park] }
          events: { count: event }
          total: { sum: event.attendees }
      year:
        fields:
          y: number
          events: { count: event }
          total: { sum: event.year.attendees }
      event:
        parent: site
        fields:
          title: string
          attendees: number
          year: { type: relation, table: year }
          venue_kind: { lookup: parent.kind }
          venue_capacity: { lookup: parent.capacity }
          the_year: { lookup: year.y }
          fill: { type: number, compute: "attendees / venue_capacity", decimals: 2 }
"#;
        let mut cfg: crate::config::Config = serde_yaml::from_str(yaml).unwrap();
        cfg.finish_load().unwrap();
        let a = &cfg.apps["t"];
        let conn = Connection::open_in_memory().unwrap();
        sync_schema(&conn, a).unwrap();
        // A lookup takes the type (and enum values) of its target.
        let vk = &a.tables["event"].fields["venue_kind"];
        assert_eq!((vk.kind, vk.options().len()), (FieldType::Enum, 2));

        let lyon =
            insert(&conn, a, "site", None, &form(&[("name", "Lyon"), ("capacity", "200"), ("kind", "hall")])).unwrap();
        insert(&conn, a, "site", None, &form(&[("name", "Paris")])).unwrap();
        let y = insert(&conn, a, "year", None, &form(&[("y", "2026")])).unwrap();
        insert(&conn, a, "event", Some(lyon), &form(&[("title", "A"), ("attendees", "50"), ("year", &y.to_string())]))
            .unwrap();
        insert(&conn, a, "event", Some(lyon), &form(&[("title", "B")])).unwrap();

        let ev = fetch(&conn, a, "event", Filter::All, None).unwrap();
        let v = |r: &Row, i: usize| show(&r.values[i]);
        assert_eq!([v(&ev[0], 3), v(&ev[0], 4), v(&ev[0], 5), v(&ev[0], 6)], ["hall", "200", "2026", "0.25"]);
        assert_eq!(v(&ev[1], 5), ""); // no year
        let sites = fetch(&conn, a, "site", Filter::All, Some(("events", true))).unwrap();
        assert_eq!([v(&sites[0], 3), v(&sites[1], 3)], ["2", "0"]);
        // Sums: NULL attendees are skipped, no rows gives 0.
        assert_eq!([v(&sites[0], 4), v(&sites[1], 4)], ["50", "0"]);
        let years = fetch(&conn, a, "year", Filter::All, None).unwrap();
        assert_eq!(v(&years[0], 1), "1"); // count through the `year` relation
        assert_eq!(v(&years[0], 2), "50");
        // Only stored numbers can be summed.
        let bad = yaml.replace("total: { sum: event.attendees }", "total: { sum: event.title }");
        let mut bad: crate::config::Config = serde_yaml::from_str(&bad).unwrap();
        assert!(bad.finish_load().is_err());
        // A count must follow a real link.
        let bad = yaml.replacen("events: { count: event }", "events: { count: year }", 1);
        let mut bad: crate::config::Config = serde_yaml::from_str(&bad).unwrap();
        assert!(bad.finish_load().is_err());
        // Filter on a count field.
        let opts: crate::config::RowOptions = serde_yaml::from_str("filter: { events: 0 }").unwrap();
        let rows = fetch_where(&conn, a, "site", Filter::All, &opts.conditions(a, "site").unwrap(), None).unwrap();
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn chained_computed_fields() {
        let yaml = r#"
database: ":memory:"
apps:
  t:
    tables:
      site:
        fields:
          name: string
          city: string
          kind: { type: enum, values: [hall, park] }
          map: { type: url, compute: "https://maps.example/?q={city}" }
          events: { count: event }
          total: { sum: event.fill }
      event:
        parent: site
        fields:
          title: string
          attendees: number
          days: number
          per_day: { type: number, compute: "attendees / days" }
          fill: { type: number, compute: "per_day * 2" }
          venue_map: { lookup: parent.map }
          venue_events: { lookup: parent.events }
          venue_kind: { lookup: parent.kind }
          kind_again: { lookup: venue_kind_self.x }
      person:
        parent: person
        fields:
          name: string
          parent_name: { lookup: parent.name }
          grandparent: { lookup: person.parent_name }   # the parent table's name works too
          label: { compute: "{name} (child of {parent_name})" }
"#;
        // `kind_again` was only there to check the error below; drop it.
        let yaml = yaml.replace("          kind_again: { lookup: venue_kind_self.x }\n", "");
        let mut cfg: crate::config::Config = serde_yaml::from_str(&yaml).unwrap();
        cfg.finish_load().unwrap();
        let a = &cfg.apps["t"];
        let conn = Connection::open_in_memory().unwrap();
        sync_schema(&conn, a).unwrap();
        assert_eq!(a.tables["event"].fields["venue_kind"].kind, FieldType::Enum);
        assert_eq!(a.tables["event"].fields["venue_map"].kind, FieldType::Url);

        let lyon =
            insert(&conn, a, "site", None, &form(&[("name", "Lyon"), ("city", "Lyon"), ("kind", "hall")])).unwrap();
        insert(&conn, a, "event", Some(lyon), &form(&[("title", "A"), ("attendees", "300"), ("days", "3")])).unwrap();
        insert(&conn, a, "event", Some(lyon), &form(&[("title", "B"), ("attendees", "100"), ("days", "2")])).unwrap();
        let ev = fetch(&conn, a, "event", Filter::All, None).unwrap();
        let v = |r: &Row, i: usize| show(&r.values[i]);
        // per_day, fill (compute of compute), lookup of a computed url, lookup of a count, enum lookup.
        assert_eq!(
            [v(&ev[0], 3), v(&ev[0], 4), v(&ev[0], 5), v(&ev[0], 6), v(&ev[0], 7)],
            ["100", "200", "https://maps.example/?q=Lyon", "2", "hall"]
        );
        // Sum of a computed field: (100 + 50) * 2.
        let site = fetch(&conn, a, "site", Filter::All, None).unwrap();
        assert_eq!(v(&site[0], 5), "300");

        // Chain through a recursive parent: grandparent = parent.parent.name.
        let jean = insert(&conn, a, "person", None, &form(&[("name", "Jean")])).unwrap();
        let pierre = insert(&conn, a, "person", Some(jean), &form(&[("name", "Pierre")])).unwrap();
        insert(&conn, a, "person", Some(pierre), &form(&[("name", "Julien")])).unwrap();
        let people = fetch(&conn, a, "person", Filter::All, None).unwrap();
        assert_eq!(
            [v(&people[2], 1), v(&people[2], 2), v(&people[2], 3)],
            ["Pierre", "Jean", "Julien (child of Pierre)"]
        );
        assert_eq!(v(&people[1], 2), ""); // Pierre has no grandparent

        // Cycles are refused.
        let cyc = yaml.replace(
            r#"per_day: { type: number, compute: "attendees / days" }"#,
            r#"per_day: { type: number, compute: "fill / days" }"#,
        );
        let mut cyc: crate::config::Config = serde_yaml::from_str(&cyc).unwrap();
        let err = format!("{:#}", cyc.finish_load().unwrap_err());
        assert!(err.contains("cycle"), "{err}");

        // Depth: a chain of MAX_DEPTH computed fields is fine, one more is refused.
        let chain = |n: usize| -> Result<(), String> {
            let mut y = String::from(
                "database: x\napps:\n  t:\n    tables:\n      p:\n        fields:\n          f0: number\n",
            );
            for i in 1..=n {
                y += &format!("          f{i}: {{ type: number, compute: \"f{} + 1\" }}\n", i - 1);
            }
            let mut cfg: crate::config::Config = serde_yaml::from_str(&y).unwrap();
            cfg.finish_load().map_err(|e| format!("{e:#}"))
        };
        assert!(chain(crate::config::MAX_DEPTH).is_ok());
        assert!(chain(crate::config::MAX_DEPTH + 1).unwrap_err().contains("too deeply"));
    }

    #[test]
    fn labels_from_linked_rows() {
        let yaml = r#"
database: ":memory:"
apps:
  t:
    tables:
      site:
        display: "{name} ({city})"
        fields: { name: string, city: string }
      year:
        display: "{y}"
        fields: { y: number }
      event:
        parent: site
        display: "{title} | {parent.display} | {year.display}"
        fields:
          title: string
          year: { type: relation, table: year }
          where: { compute: "{title} @ {site.city}" }
          map: { type: url, compute: "https://maps.example/?q={parent.display}" }
      person:
        parent: person
        display: "{name} < {parent.display}"
        fields: { name: string }
      ticket:
        fields:
          event: { type: relation, table: event }
"#;
        let mut cfg: crate::config::Config = serde_yaml::from_str(yaml).unwrap();
        cfg.finish_load().unwrap();
        let a = &cfg.apps["t"];
        let conn = Connection::open_in_memory().unwrap();
        sync_schema(&conn, a).unwrap();
        let lyon = insert(&conn, a, "site", None, &form(&[("name", "Halle"), ("city", "Lyon")])).unwrap();
        let y = insert(&conn, a, "year", None, &form(&[("y", "2026")])).unwrap();
        let ev = insert(&conn, a, "event", Some(lyon), &form(&[("title", "Salon"), ("year", &y.to_string())])).unwrap();
        insert(&conn, a, "event", Some(lyon), &form(&[("title", "Sans année")])).unwrap();
        insert(&conn, a, "ticket", None, &form(&[("event", &ev.to_string())])).unwrap();

        let rows = fetch(&conn, a, "event", Filter::All, None).unwrap();
        assert_eq!(rows[0].label, "Salon | Halle (Lyon) | 2026");
        assert_eq!(rows[1].label, "Sans année | Halle (Lyon) | "); // missing parts stay empty
        assert_eq!(show(&rows[0].values[2]), "Salon @ Lyon");
        assert_eq!(show(&rows[0].values[3]), "https://maps.example/?q=Halle%20%28Lyon%29");
        // No display: a relation as first field shows the linked row's label.
        assert_eq!(fetch(&conn, a, "ticket", Filter::All, None).unwrap()[0].label, "Salon | Halle (Lyon) | 2026");

        // Recursive labels go up the chain (bounded).
        let jean = insert(&conn, a, "person", None, &form(&[("name", "Jean")])).unwrap();
        let pierre = insert(&conn, a, "person", Some(jean), &form(&[("name", "Pierre")])).unwrap();
        insert(&conn, a, "person", Some(pierre), &form(&[("name", "Julien")])).unwrap();
        let people = fetch(&conn, a, "person", Filter::All, None).unwrap();
        assert_eq!(people[2].label, "Julien < Pierre < Jean < ");

        // Unknown links or fields are refused at load.
        for bad in ["{title} | {nope.display}", "{title} | {parent.nope}", "{nope}"] {
            let y = yaml.replace("{title} | {parent.display} | {year.display}", bad);
            let mut c: crate::config::Config = serde_yaml::from_str(&y).unwrap();
            assert!(c.finish_load().is_err(), "{bad}");
        }
    }

    #[test]
    fn computed_parse() {
        use crate::config::{Computed, FieldType, Operand};
        assert_eq!(
            Computed::parse(FieldType::Number, "-1 * x").unwrap(),
            Computed::Formula(Operand::Number("-1".into()), Some(('*', Operand::Field("x".into()))))
        );
        assert!(Computed::parse(FieldType::Number, "a + b + c").is_err());
        assert!(Computed::parse(FieldType::String, "no field").is_err());
        assert!(Computed::parse(FieldType::Date, "{x}").is_err());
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
