//! Data files: the rows of apps in YAML, read by the seed and `firerow
//! import`, written by `firerow export`.
//!
//! ```yaml
//! org:                                  # app
//!   site:                               # table
//!     - { name: Lyon, city: Lyon }
//!   event:
//!     - { site: Lyon, year: 2026, title: Kickoff }
//! ```
//!
//! A row is found by its table's `key` (its fields, and links given by the
//! key of the row they lead to: a value, or a list for a key of several
//! parts). An import updates the rows it finds (or leaves them, with
//! [`Existing::Skip`]) and adds the others. `_id` names a row inside a file,
//! for links to a table without a key.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use rusqlite::{Connection, OptionalExtension, params_from_iter, types::Value};
use serde_yaml::Value as Yaml;

use crate::config::{App, Config, FieldType};
use crate::db;

pub type Rows = Vec<IndexMap<String, Yaml>>;
/// app → table → rows, in order.
pub type DataFile = IndexMap<String, IndexMap<String, Rows>>;

/// What an import does with a row that is already there (same key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    /// Its fields written in the file are changed, the others kept.
    Update,
    /// It is left as it is.
    Skip,
}

/// What an import did, by table.
#[derive(Debug, Default)]
pub struct Report {
    /// (app, table) → counts, in the order of the file.
    pub tables: IndexMap<(String, String), Counts>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub skipped: usize,
}

impl Report {
    /// Rows added, over every table.
    pub fn inserted(&self) -> usize {
        self.tables.values().map(|c| c.inserted).sum()
    }

    /// One line per table: `events.site: 2 added, 1 updated, 3 unchanged`.
    pub fn lines(&self) -> String {
        let mut out = String::new();
        for ((app, table), c) in &self.tables {
            let parts: Vec<String> = [
                (c.inserted, "added"),
                (c.updated, "updated"),
                (c.unchanged, "unchanged"),
                (c.skipped, "skipped (already there)"),
            ]
            .iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, w)| format!("{n} {w}"))
            .collect();
            let parts = if parts.is_empty() { "nothing".to_string() } else { parts.join(", ") };
            let _ = writeln!(out, "{app}.{table}: {parts}");
        }
        for w in &self.warnings {
            let _ = writeln!(out, "warning: {w}");
        }
        out
    }
}

/// Reads a data file.
pub fn read(path: &Path) -> Result<DataFile> {
    let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_yaml::from_str(&text).with_context(|| format!("invalid data file {}", path.display()))
}

/// Imports `file` (every app it names). Run it in a transaction: on an
/// error, some rows may have been written.
pub fn import(conn: &Connection, cfg: &Config, file: &DataFile, existing: Existing) -> Result<Report> {
    let mut report = Report::default();
    for (app_name, tables) in file {
        let app = cfg.apps.get(app_name).ok_or_else(|| anyhow!("unknown app '{app_name}'"))?;
        Import { conn, app, existing, ids: HashMap::new(), later: vec![] }
            .run(tables, &mut report)
            .with_context(|| format!("app '{app_name}'"))?;
    }
    Ok(report)
}

/// A link left for the end of the import: it leads to a row further in
/// the file.
struct Later {
    table: String,
    id: i64,
    /// `parent_id`, or a relation field.
    col: String,
    target: String,
    value: Yaml,
    place: String,
    /// The row was counted unchanged (setting the link changes it).
    unchanged: bool,
}

struct Import<'a> {
    conn: &'a Connection,
    app: &'a App,
    existing: Existing,
    /// `_id` of the file → (table, id).
    ids: HashMap<String, (String, i64)>,
    later: Vec<Later>,
}

impl Import<'_> {
    fn run(mut self, tables: &IndexMap<String, Rows>, report: &mut Report) -> Result<()> {
        for (table, rows) in tables {
            let t = self.app.tables.get(table).ok_or_else(|| anyhow!("unknown table '{table}'"))?;
            if t.key.is_empty() && !rows.is_empty() && db::count(self.conn, self.app, table)? > 0 {
                report
                    .warnings
                    .push(format!("{}.{table} has no key: its rows are added again by each import", self.app.name));
            }
            let counts = report.tables.entry((self.app.name.clone(), table.clone())).or_default();
            for (i, row) in rows.iter().enumerate() {
                let place = format!("{table} row {}", i + 1);
                self.row(table, row, &place, counts).with_context(|| place.clone())?;
            }
        }
        for l in std::mem::take(&mut self.later) {
            let to = self
                .resolve(&l.target, &l.value)
                .with_context(|| l.place.clone())?
                .ok_or_else(|| anyhow!("{}: {}", l.place, unknown(self.app, &l.target, &l.value)))?;
            let before = link_value(self.conn, self.app, &l.table, l.id, &l.col)?;
            if before != Some(to) {
                db::set_link(self.conn, self.app, &l.table, l.id, &l.col, Some(to))
                    .map_err(|e| anyhow!("{}: {e}", l.place))?;
                if l.unchanged {
                    let c = report.tables.get_mut(&(self.app.name.clone(), l.table.clone())).unwrap();
                    c.unchanged -= 1;
                    c.updated += 1;
                }
            }
        }
        Ok(())
    }

    fn row(&mut self, table: &str, row: &IndexMap<String, Yaml>, place: &str, counts: &mut Counts) -> Result<()> {
        let app = self.app;
        let t = &app.tables[table];
        let mut form: HashMap<String, String> = HashMap::new();
        let mut parent: Option<Option<i64>> = None;
        let mut name = None;
        let mut later = vec![];
        for (field, value) in row {
            if field == "_id" {
                name = Some(scalar(value)?);
                continue;
            }
            let is_owner = t.owner.as_deref() == Some(field);
            let def = t.fields.get(field);
            if !is_owner {
                match def {
                    None => bail!("unknown field '{field}'"),
                    Some(d) if d.is_computed() => bail!("'{field}' is computed and cannot be set"),
                    _ => {}
                }
            }
            let Some(target) = t.key_target(field) else {
                form.insert(field.clone(), scalar(value).with_context(|| format!("'{field}'"))?);
                continue;
            };
            let id = match value {
                Yaml::Null => None,
                v => match self.resolve(target, v).with_context(|| format!("'{field}'"))? {
                    Some(id) => Some(id),
                    // Optional: set once the whole file is read.
                    None if !t.key.contains(field) && link_optional(app, table, field) => {
                        later.push((field.clone(), target.to_string(), v.clone()));
                        None
                    }
                    None => bail!("'{field}': {}", unknown(app, target, v)),
                },
            };
            if is_owner {
                parent = Some(id);
            } else {
                form.insert(field.clone(), id.map(|i| i.to_string()).unwrap_or_default());
            }
        }

        let found = if t.key.is_empty() {
            None
        } else {
            let mut parts = vec![];
            for k in &t.key {
                // The top rows of a recursive table have no owner.
                let top = t.owner.as_deref() == Some(k) && t.is_recursive(table);
                match row.get(k) {
                    Some(v) => parts.push(v.clone()),
                    None if top => parts.push(Yaml::Null),
                    None => bail!("'{k}' is missing: it is part of the key"),
                }
            }
            let key = if parts.len() == 1 { parts.pop().unwrap() } else { Yaml::Sequence(parts) };
            self.find(table, &key)?
        };
        let (id, unchanged) = match found {
            Some(id) if self.existing == Existing::Skip => {
                counts.skipped += 1;
                self.name(name, table, id, place)?;
                return Ok(());
            }
            Some(id) => {
                let before = db::get(self.conn, app, table, id)?.ok_or_else(|| anyhow!("row #{id} vanished"))?;
                let mut full: HashMap<String, String> = HashMap::new();
                for ((n, f), v) in t.fields.iter().zip(&before.values) {
                    if !f.is_computed() {
                        full.insert(n.clone(), db::show(v));
                    }
                }
                full.extend(form);
                let parent = parent.unwrap_or(before.parent_id);
                db::update(self.conn, app, table, id, parent, &full).map_err(|e| anyhow!(e))?;
                let after = db::get(self.conn, app, table, id)?.ok_or_else(|| anyhow!("row #{id} vanished"))?;
                let stored = |r: &db::Row| -> Vec<Value> {
                    t.fields.values().zip(&r.values).filter(|(f, _)| !f.is_computed()).map(|(_, v)| v.clone()).collect()
                };
                let same = stored(&before) == stored(&after) && before.parent_id == after.parent_id;
                if same {
                    counts.unchanged += 1;
                } else {
                    counts.updated += 1;
                }
                (id, same)
            }
            None => {
                let id = db::insert(self.conn, app, table, parent.flatten(), &form).map_err(|e| anyhow!(e))?;
                counts.inserted += 1;
                (id, false)
            }
        };
        self.name(name, table, id, place)?;
        for (field, target, value) in later {
            let col = if t.owner.as_deref() == Some(&field) { "parent_id".to_string() } else { field };
            self.later.push(Later { table: table.into(), id, col, target, value, place: place.into(), unchanged });
        }
        Ok(())
    }

    /// Records the `_id` of a row.
    fn name(&mut self, name: Option<String>, table: &str, id: i64, place: &str) -> Result<()> {
        if let Some(n) = name
            && self.ids.insert(n.clone(), (table.to_string(), id)).is_some()
        {
            bail!("{place}: '_id: {n}' is used twice");
        }
        Ok(())
    }

    /// The row of `target` a link value designates: by the key of `target`,
    /// or by an `_id` of the file; `None` when there is none (yet).
    fn resolve(&self, target: &str, v: &Yaml) -> Result<Option<i64>> {
        if !self.app.tables[target].key.is_empty()
            && let Some(id) = self.find(target, v)?
        {
            return Ok(Some(id));
        }
        if let Ok(name) = scalar(v)
            && let Some((t, id)) = self.ids.get(&name)
        {
            if t != target {
                bail!("'{name}' is a row of '{t}', not of '{target}'");
            }
            return Ok(Some(*id));
        }
        if self.app.tables[target].key.is_empty() && !matches!(v, Yaml::String(_) | Yaml::Number(_)) {
            bail!("'{target}' has no key: name the row with `_id` and write that name here");
        }
        Ok(None)
    }

    /// The row of `table` whose key is `key` (a value, or a list for a key
    /// of several parts; links in it by their own key).
    fn find(&self, table: &str, key: &Yaml) -> Result<Option<i64>> {
        let app = self.app;
        let t = &app.tables[table];
        let values: Vec<&Yaml> = match key {
            Yaml::Sequence(items) => items.iter().collect(),
            Yaml::Mapping(m) => t.key.iter().map(|k| m.get(k).unwrap_or(&Yaml::Null)).collect(),
            v if t.key.len() == 1 => vec![v],
            _ => vec![],
        };
        // Not written as this key: no such row (it may be an `_id`).
        if values.len() != t.key.len() {
            return Ok(None);
        }
        let mut args = vec![];
        for (part, v) in t.key.iter().zip(values) {
            let value = match (t.key_target(part), v) {
                (_, Yaml::Null) => Value::Null,
                (Some(target), v) => match self.resolve(target, v)? {
                    Some(id) => Value::Integer(id),
                    None => return Ok(None),
                },
                // A value the field would not hold: no such row (it may be an `_id`).
                (None, v) => match db::parse_value(t.fields[part].kind, &scalar(v)?) {
                    Ok(value) => value,
                    Err(_) => return Ok(None),
                },
            };
            args.push(value);
        }
        let wheres: Vec<String> = t.key.iter().map(|k| format!("{} IS ?", t.key_column(k))).collect();
        let sql = format!("SELECT id FROM \"{}\" WHERE {} LIMIT 1", app.sql(table), wheres.join(" AND "));
        Ok(self.conn.query_row(&sql, params_from_iter(args), |r| r.get(0)).optional()?)
    }
}

/// Whether a link (or the owner link) may be empty for a while.
fn link_optional(app: &App, table: &str, field: &str) -> bool {
    let t = &app.tables[table];
    if t.owner.as_deref() == Some(field) { t.is_recursive(table) } else { db::link_optional(app, table, field) }
}

fn link_value(conn: &Connection, app: &App, table: &str, id: i64, col: &str) -> Result<Option<i64>> {
    let sql = format!("SELECT \"{col}\" FROM \"{}\" WHERE id = ?", app.sql(table));
    Ok(conn.query_row(&sql, [id], |r| r.get(0))?)
}

fn unknown(app: &App, target: &str, v: &Yaml) -> String {
    let shown = serde_yaml::to_string(v).map(|s| s.trim().to_string()).unwrap_or_default();
    let t = &app.tables[target];
    if t.key.is_empty() {
        format!("no '{target}' named '{shown}' (with `_id`) in the file")
    } else {
        match t.key.as_slice() {
            [k] => format!("no '{target}' has the {k} {shown}"),
            ks => format!("no '{target}' has the key [{}] {shown}", ks.join(", ")),
        }
    }
}

fn scalar(v: &Yaml) -> Result<String> {
    Ok(match v {
        Yaml::Null => String::new(),
        Yaml::Bool(b) => b.to_string(),
        Yaml::Number(n) => n.to_string(),
        Yaml::String(s) => s.clone(),
        _ => bail!("expected a value, got {}", serde_yaml::to_string(v).unwrap_or_default().trim()),
    })
}

// ---------------------------------------------------------------------------
// Export

/// The rows of `apps` (every app when empty) as a data file, readable by
/// [`import`]: links are written as the key of the row they lead to (or an
/// `_id` for a table without a key), and rows come after the rows they
/// lead to, when the links allow it.
pub fn export(conn: &Connection, cfg: &Config, apps: &[String]) -> Result<String> {
    let mut out = String::new();
    for name in apps {
        if !cfg.apps.contains_key(name) {
            bail!("unknown app '{name}'");
        }
    }
    for (name, app) in cfg.apps.iter().filter(|(n, _)| apps.is_empty() || apps.contains(n)) {
        let _ = writeln!(out, "{}:", yaml_scalar(name));
        let mut keys = Keys::default();
        for table in table_order(app) {
            let t = &app.tables[&table];
            let rows = rows_in_order(conn, app, &table)?;
            if rows.is_empty() {
                continue;
            }
            // A table without a key names its rows when other rows link to them.
            let named = t.key.is_empty()
                && app.tables.values().any(|o| {
                    o.parent.as_deref() == Some(table.as_str())
                        || o.fields.values().any(|f| f.table.as_deref() == Some(table.as_str()))
                });
            let _ = writeln!(out, "  {}:", yaml_scalar(&table));
            for row in &rows {
                let mut items: Vec<String> = vec![];
                if named {
                    items.push(format!("_id: {}", yaml_scalar(&format!("{table}-{}", row.id))));
                }
                if let (Some(owner), Some(pid)) = (&t.owner, row.parent_id) {
                    let parent = t.parent.as_deref().unwrap();
                    items.push(format!("{}: {}", yaml_scalar(owner), keys.of(conn, app, parent, pid)?));
                }
                // The key first, then the links (the context of the row), then
                // the other fields.
                let mut fields: Vec<_> = t.fields.iter().zip(&row.values).collect();
                fields.sort_by_key(|((name, f), _)| match t.key.iter().position(|k| k == *name) {
                    Some(i) => i,
                    None if f.table.is_some() => usize::MAX - 1,
                    None => usize::MAX,
                });
                for ((field, f), v) in fields {
                    if f.is_computed() || *v == Value::Null {
                        continue;
                    }
                    let text = match (&f.table, v) {
                        (Some(target), Value::Integer(id)) => keys.of(conn, app, target, *id)?,
                        (_, Value::Integer(b)) if f.kind == FieldType::Bool => (*b != 0).to_string(),
                        (_, Value::Integer(n)) => n.to_string(),
                        (_, Value::Real(x)) => number(*x),
                        (_, v) => yaml_scalar(&db::show(v)),
                    };
                    items.push(format!("{}: {text}", yaml_scalar(field)));
                }
                let _ = writeln!(out, "    - {{ {} }}", items.join(", "));
            }
        }
    }
    Ok(out)
}

/// The key of rows, as written in a file (cached).
#[derive(Default)]
struct Keys(HashMap<(String, i64), String>);

impl Keys {
    fn of(&mut self, conn: &Connection, app: &App, table: &str, id: i64) -> Result<String> {
        if let Some(k) = self.0.get(&(table.to_string(), id)) {
            return Ok(k.clone());
        }
        let t = &app.tables[table];
        if t.key.is_empty() {
            return Ok(yaml_scalar(&format!("{table}-{id}")));
        }
        let cols: Vec<String> = t.key.iter().map(|k| t.key_column(k)).collect();
        let sql = format!("SELECT {} FROM \"{}\" WHERE id = ?", cols.join(", "), app.sql(table));
        let values: Vec<Value> =
            conn.query_row(&sql, [id], |r| (0..cols.len()).map(|i| r.get(i)).collect::<Result<_, _>>())?;
        let mut parts = vec![];
        for (part, v) in t.key.iter().zip(values) {
            parts.push(match (t.key_target(part), v) {
                (_, Value::Null) => "null".to_string(),
                (Some(target), Value::Integer(i)) => self.of(conn, app, target, i)?,
                (None, Value::Integer(n)) => n.to_string(),
                (None, Value::Real(x)) => number(x),
                (_, v) => yaml_scalar(&db::show(&v)),
            });
        }
        let key = if parts.len() == 1 { parts.pop().unwrap() } else { format!("[{}]", parts.join(", ")) };
        self.0.insert((table.to_string(), id), key.clone());
        Ok(key)
    }
}

/// Tables in an order where a table comes after the tables it links to
/// (its owner's first), as far as the links allow; the config's order
/// otherwise.
fn table_order(app: &App) -> Vec<String> {
    let deps = |name: &str| -> Vec<String> {
        let t = &app.tables[name];
        t.parent
            .iter()
            .chain(t.fields.values().filter_map(|f| f.table.as_ref()))
            .filter(|d| *d != name)
            .cloned()
            .collect()
    };
    let mut left: Vec<String> = app.tables.keys().cloned().collect();
    let mut order = vec![];
    while !left.is_empty() {
        let next = left.iter().position(|t| deps(t).iter().all(|d| order.contains(d))).unwrap_or(0);
        order.push(left.remove(next));
    }
    order
}

/// The rows of a table by id, a row after its owner in a recursive table.
fn rows_in_order(conn: &Connection, app: &App, table: &str) -> Result<Vec<db::Row>> {
    let rows = db::fetch(conn, app, table, db::Filter::All, None)?;
    if !app.tables[table].is_recursive(table) {
        return Ok(rows);
    }
    let mut children: HashMap<Option<i64>, Vec<usize>> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        children.entry(r.parent_id).or_default().push(i);
    }
    let ids: std::collections::HashSet<i64> = rows.iter().map(|r| r.id).collect();
    // Top rows, and rows whose owner is missing: then their descendants.
    let mut order: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.parent_id.is_none_or(|p| !ids.contains(&p)))
        .map(|(i, _)| i)
        .collect();
    let mut k = 0;
    while k < order.len() {
        if let Some(c) = children.get(&Some(rows[order[k]].id)) {
            order.extend(c);
        }
        k += 1;
    }
    let mut seen = vec![false; rows.len()];
    let mut out = vec![];
    for i in order.into_iter().chain(0..rows.len()) {
        if !std::mem::replace(&mut seen[i], true) {
            out.push(rows[i].clone());
        }
    }
    Ok(out)
}

fn number(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 { format!("{}", x as i64) } else { format!("{x}") }
}

/// A text as a YAML value in a flow mapping: plain when it reads back as
/// the same text, double-quoted otherwise.
pub fn yaml_scalar(s: &str) -> String {
    let plain = !s.is_empty()
        && s.trim() == s
        && !s.contains([',', '[', ']', '{', '}', '#', '"', '\'', '\n', '\t', '\r'])
        && !s.contains(": ")
        && !s.ends_with(':')
        && !s.starts_with(['-', '?', ':', '!', '&', '*', '|', '>', '%', '@', '`'])
        && serde_yaml::from_str::<Yaml>(s).ok() == Some(Yaml::String(s.to_string()));
    if plain { s.to_string() } else { serde_json::to_string(s).unwrap_or_default() }
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAML: &str = r#"
database: ":memory:"
apps:
  t:
    tables:
      team:
        key: name
        links:
          lead: { to: person, reverse: leads }
        fields:
          name: string
          city: string
      person:
        key: [team, name]
        links:
          team: { to: team, owner: true, reverse: members }
          mentor: { to: person, reverse: mentees }
        fields:
          name: string
          active: bool
          since: date
          note: string
      tag:
        links:
          person: { to: person, reverse: tags }
        fields:
          label: string
"#;

    fn setup() -> (Connection, Config) {
        let mut cfg: Config = serde_yaml::from_str(YAML).unwrap();
        cfg.finish_load().map_err(|e| format!("{e:#}")).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        db::sync_schema(&conn, &cfg.apps["t"]).unwrap();
        (conn, cfg)
    }

    fn run(conn: &Connection, cfg: &Config, data: &str, existing: Existing) -> Result<Report> {
        import(conn, cfg, &serde_yaml::from_str(data).unwrap(), existing)
    }

    fn counts(r: &Report, table: &str) -> (usize, usize, usize, usize) {
        let c = r.tables[&("t".to_string(), table.to_string())];
        (c.inserted, c.updated, c.unchanged, c.skipped)
    }

    // A team's lead is a person of the team, written further down: a link set
    // at the end. Odd texts are quoted when written back.
    const DATA: &str = r#"
t:
  team:
    - { name: Core, city: Lyon, lead: [Core, Ann] }
    - { name: "Web, mobile", city: "2026" }
  person:
    - { team: Core, name: Ann, active: true, since: 2024-01-15, note: "a: b # c" }
    - { team: Core, name: Bob, mentor: [Core, Ann] }
    - { team: "Web, mobile", name: Ann, mentor: [Core, Bob], note: "-" }
  tag:
    - { person: [Core, Bob], label: new }
"#;

    #[test]
    fn imports_find_rows_by_key() {
        let (conn, cfg) = setup();
        let r = run(&conn, &cfg, DATA, Existing::Update).unwrap();
        assert_eq!([counts(&r, "team"), counts(&r, "person")], [(2, 0, 0, 0), (3, 0, 0, 0)]);
        let out = export(&conn, &cfg, &[]).unwrap();
        assert!(out.contains("- { name: Core, lead: [Core, Ann], city: Lyon }"), "{out}");
        assert!(out.contains(r#"- { name: "Web, mobile", city: "2026" }"#), "{out}");
        assert!(out.contains(r#"note: "a: b # c""#) && out.contains(r#"note: "-""#), "{out}");
        assert!(out.contains("active: true, since: 2024-01-15"), "{out}");

        // Again: nothing changes (tags have no key: added again, with a warning).
        let r = run(&conn, &cfg, DATA, Existing::Update).unwrap();
        assert_eq!([counts(&r, "team"), counts(&r, "person")], [(0, 0, 2, 0), (0, 0, 3, 0)]);
        assert_eq!(counts(&r, "tag"), (1, 0, 0, 0));
        assert!(r.warnings[0].contains("t.tag has no key"), "{:?}", r.warnings);
        assert_eq!(export(&conn, &cfg, &[]).unwrap().matches("label: new").count(), 2);

        // Only the fields written change; skip leaves rows as they are.
        let change = "t:\n  team:\n    - { name: Core, city: Paris }\n    - { name: Data }\n";
        let r = run(&conn, &cfg, change, Existing::Skip).unwrap();
        assert_eq!(counts(&r, "team"), (1, 0, 0, 1));
        assert!(export(&conn, &cfg, &[]).unwrap().contains("city: Lyon"));
        let r = run(&conn, &cfg, change, Existing::Update).unwrap();
        assert_eq!(counts(&r, "team"), (0, 1, 1, 0));
        let out = export(&conn, &cfg, &[]).unwrap();
        assert!(out.contains("- { name: Core, lead: [Core, Ann], city: Paris }"), "{out}");

        // Export, then import into an empty database: the same rows.
        let (conn2, cfg2) = setup();
        run(&conn2, &cfg2, &out, Existing::Update).unwrap();
        assert_eq!(export(&conn2, &cfg2, &[]).unwrap(), out);
    }

    #[test]
    fn import_errors_say_where() {
        let err = |data: &str| {
            let (conn, cfg) = setup();
            format!("{:#}", run(&conn, &cfg, data, Existing::Update).unwrap_err())
        };
        assert!(
            err("t:\n  person:\n    - { team: Nope, name: A }\n")
                .contains("person row 1: 'team': no 'team' has the name Nope")
        );
        assert!(err("t:\n  team:\n    - { city: Lyon }\n").contains("'name' is missing: it is part of the key"));
        assert!(err("t:\n  team:\n    - { name: A, size: 3 }\n").contains("unknown field 'size'"));
        assert!(
            err("t:\n  team:\n    - { name: A }\n  person:\n    - { team: A, name: B, mentor: [A, C] }\n")
                .contains("person row 1: no 'person' has the key [team, name]")
        );
        assert!(err("t:\n  person:\n    - { team: [A], name: B }\n").contains("no 'team' has the name"));
        assert!(err("nope:\n  team: []\n").contains("unknown app 'nope'"));
    }

    #[test]
    fn keys_are_unique() {
        let (conn, cfg) = setup();
        let a = &cfg.apps["t"];
        let form = |n: &str| HashMap::from([("name".to_string(), n.to_string())]);
        db::insert(&conn, a, "team", None, &form("Core")).unwrap();
        assert_eq!(
            db::insert(&conn, a, "team", None, &form("Core")).unwrap_err(),
            "Name: another row of Team already has this value"
        );
        let id = db::insert(&conn, a, "team", None, &form("Web")).unwrap();
        assert!(db::set_field(&conn, a, "team", id, "name", "Core").is_err());
        assert_eq!(db::insert(&conn, a, "team", None, &form("")).unwrap_err(), "Name is required");
        let p = db::insert(&conn, a, "person", Some(1), &form("Ann")).unwrap();
        db::insert(&conn, a, "person", Some(id), &form("Ann")).unwrap(); // another team
        let err = db::insert(&conn, a, "person", Some(1), &form("Ann")).unwrap_err();
        assert_eq!(err, "Team and Name: another row of Person already has these values");
        assert!(p > 0);
    }

    #[test]
    fn top_rows_of_a_tree_share_their_empty_owner() {
        let yaml = "database: x\napps:\n  t:\n    tables:\n      node:\n        key: [up, name]\n        \
                    links: { up: { to: node, owner: true } }\n        fields: { name: string }\n";
        let mut cfg: Config = serde_yaml::from_str(yaml).unwrap();
        cfg.finish_load().unwrap();
        let (conn, a) = (Connection::open_in_memory().unwrap(), &cfg.apps["t"]);
        db::sync_schema(&conn, a).unwrap();
        let form = |n: &str| HashMap::from([("name".to_string(), n.to_string())]);
        let root = db::insert(&conn, a, "node", None, &form("A")).unwrap();
        assert!(db::insert(&conn, a, "node", None, &form("A")).is_err(), "two top rows named A");
        db::insert(&conn, a, "node", Some(root), &form("A")).unwrap();
        assert!(db::insert(&conn, a, "node", Some(root), &form("A")).is_err());
        // A data file finds top rows by an empty owner.
        let data = "t:\n  node:\n    - { name: A }\n    - { up: [null, A], name: B }\n";
        let r = import(&conn, &cfg, &serde_yaml::from_str(data).unwrap(), Existing::Update).unwrap();
        assert_eq!(counts(&r, "node"), (1, 0, 1, 0));
        assert!(export(&conn, &cfg, &[]).unwrap().contains("- { up: [null, A], name: B }"));
    }

    #[test]
    fn texts_read_back_as_written() {
        for s in ["Lyon", "a b", "2026-01-15", "x:y", "é à", "a-b", "C++"] {
            assert_eq!(yaml_scalar(s), s);
        }
        for s in ["", " a", "a, b", "true", "null", "12", "1.5", "-", "a: b", "a #b", "[x]", "'q'", "x\ny", "~"] {
            let y = yaml_scalar(s);
            assert!(y.starts_with('"'), "{s} → {y}");
            assert_eq!(serde_yaml::from_str::<Yaml>(&y).unwrap(), Yaml::String(s.into()));
        }
    }
}
