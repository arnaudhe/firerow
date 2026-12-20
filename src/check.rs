//! Checks a database against the config, before the schema is synchronised.
//!
//! Starting only adds what is missing (tables, columns): it never renames,
//! converts or drops anything. This module finds what that leaves wrong or
//! hidden, so that firerow can refuse to start rather than show wrong data:
//!
//! - errors: a column whose storage does not fit its field's type (numbers
//!   in a text column), a link whose ids are those of another table, a
//!   column or a table that looks renamed (its data would stay apart while
//!   a new, empty one is created);
//! - warnings: hidden data (columns and tables no longer in the config),
//!   values that are invalid for their field (a removed enum value, a date
//!   in another format), required fields left empty, rows without their
//!   owner, links to rows that no longer exist;
//! - notes: tables and columns that will be created.

use std::collections::{HashMap, HashSet};
use std::fmt;

use anyhow::Result;
use rusqlite::{Connection, types::Value};

use crate::config::{App, Config, Field, FieldType};
use crate::db;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warning,
    Note,
}

#[derive(Debug)]
pub struct Finding {
    pub level: Level,
    /// `app`, `app.table` or `app.table.column`.
    pub place: String,
    pub message: String,
    /// What to do about it.
    pub hint: Option<String>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn count(&self, level: Level) -> usize {
        self.findings.iter().filter(|f| f.level == level).count()
    }

    pub fn has_errors(&self) -> bool {
        self.count(Level::Error) > 0
    }

    fn add(&mut self, level: Level, place: impl Into<String>, message: impl Into<String>, hint: Option<String>) {
        self.findings.push(Finding { level, place: place.into(), message: message.into(), hint });
    }

    /// The findings of `levels`, one per line (and its hint on the next).
    pub fn lines(&self, levels: &[Level]) -> String {
        let mut out = String::new();
        for f in self.findings.iter().filter(|f| levels.contains(&f.level)) {
            out.push_str(&format!("{f}\n"));
        }
        out
    }
}

impl Finding {
    /// On one line, without the level (for the log): `place: message (hint: …)`.
    pub fn text(&self) -> String {
        match &self.hint {
            Some(h) => format!("{}: {} (hint: {h})", self.place, self.message),
            None => format!("{}: {}", self.place, self.message),
        }
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let level = match self.level {
            Level::Error => "error",
            Level::Warning => "warning",
            Level::Note => "note",
        };
        write!(f, "{level}: {}: {}", self.place, self.message)?;
        if let Some(h) = &self.hint {
            write!(f, "\n  hint: {h}")?;
        }
        Ok(())
    }
}

/// `n` and `word`, in the plural unless `n` is 1 ("2 errors", "1 row").
pub fn plural(n: impl Into<i64>, word: &str) -> String {
    let n = n.into();
    if n == 1 { format!("{n} {word}") } else { format!("{n} {word}s") }
}

/// How SQLite stores a column: as text or as a number (its affinity).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Storage {
    Text,
    Number,
}

impl Storage {
    fn of_type(kind: FieldType) -> Storage {
        match kind {
            FieldType::Number | FieldType::Bool | FieldType::Relation => Storage::Number,
            _ => Storage::Text,
        }
    }

    /// The affinity of a declared column type (SQLite's rules, simplified).
    fn of_decl(decl: &str) -> Storage {
        let d = decl.to_ascii_uppercase();
        if d.contains("CHAR") || d.contains("CLOB") || d.contains("TEXT") { Storage::Text } else { Storage::Number }
    }

    fn name(self) -> &'static str {
        match self {
            Storage::Text => "text",
            Storage::Number => "numbers",
        }
    }
}

/// A column as found in the database.
struct Column {
    storage: Storage,
    /// Default value (`0` for bools), not counted as data.
    default: Option<String>,
}

/// A column the config expects: a stored field, or the owner link.
struct Expected<'a> {
    name: &'a str,
    /// Stored field (None for `parent_id`).
    field: Option<&'a Field>,
    storage: Storage,
    /// Table the ids point to, for links.
    target: Option<&'a str>,
}

/// Checks the database `conn` against every app of `cfg`. Reads only.
pub fn database(conn: &Connection, cfg: &Config) -> Result<Report> {
    let mut report = Report::default();
    let existing = sql_tables(conn)?;
    let configured: HashSet<String> = cfg.apps.values().flat_map(|a| a.tables.keys().map(|t| a.sql(t))).collect();
    if existing.is_empty() {
        report.add(Level::Note, "database", "new database: every table will be created", None);
        return Ok(report);
    }

    // Tables no longer in the config, by app (longest prefix wins).
    let mut orphans: HashMap<&str, Vec<(String, i64)>> = HashMap::new();
    for t in existing.iter().filter(|t| !configured.contains(*t)) {
        let rows = conn.query_row(&format!("SELECT count(*) FROM \"{t}\""), [], |r| r.get::<_, i64>(0))?;
        let app = cfg.apps.keys().filter(|a| t.starts_with(&format!("{a}_"))).max_by_key(|a| a.len());
        match app {
            Some(app) => orphans.entry(app.as_str()).or_default().push((t.clone(), rows)),
            None if rows > 0 => report.add(
                Level::Warning,
                t.as_str(),
                format!("table of no configured app ({}, hidden)", plural(rows, "row")),
                Some(format!("if it is not needed any more: DROP TABLE \"{t}\"")),
            ),
            None => {}
        }
    }

    for app in cfg.apps.values() {
        let new: Vec<&String> = app.tables.keys().filter(|t| !existing.contains(&app.sql(t))).collect();
        for (t, rows) in orphans.remove(app.name.as_str()).unwrap_or_default() {
            if rows == 0 {
                continue;
            }
            let short = &t[app.name.len() + 1..];
            if new.is_empty() {
                report.add(
                    Level::Warning,
                    format!("{}.{short}", app.name),
                    format!("table no longer in the config: {} hidden", plural(rows, "row")),
                    Some(format!("if it is not needed any more: DROP TABLE \"{t}\"")),
                );
            } else {
                let names = new.iter().map(|n| format!("'{n}'")).collect::<Vec<_>>().join(" or ");
                let to = app.sql(new[0]);
                report.add(
                    Level::Error,
                    format!("{}.{short}", app.name),
                    format!("table no longer in the config ({}), and {names} is new: renamed?", plural(rows, "row")),
                    Some(format!(
                        "give the table its old name back in the config, or rename it in the database: \
                         ALTER TABLE \"{t}\" RENAME TO \"{to}\"; if it was removed on purpose: DROP TABLE \"{t}\""
                    )),
                );
            }
        }
        for t in &new {
            report.add(Level::Note, format!("{}.{t}", app.name), "new table, will be created", None);
        }
        for table in app.tables.keys().filter(|t| existing.contains(&app.sql(t))) {
            check_table(conn, app, table, &mut report)?;
        }
    }
    report.findings.sort_by_key(|f| f.level);
    Ok(report)
}

fn sql_tables(conn: &Connection) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")?;
    let names = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<_, _>>()?;
    Ok(names)
}

fn check_table(conn: &Connection, app: &App, table: &str, report: &mut Report) -> Result<()> {
    let t = &app.tables[table];
    let sql = app.sql(table);
    let place = |col: &str| format!("{}.{table}.{col}", app.name);

    let mut columns: HashMap<String, Column> = HashMap::new();
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{sql}\")"))?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(4)?)))? {
        let (name, decl, default): (String, String, Option<String>) = row?;
        columns.insert(name, Column { storage: Storage::of_decl(&decl), default });
    }
    let mut refs: HashMap<String, String> = HashMap::new();
    let mut stmt = conn.prepare(&format!("PRAGMA foreign_key_list(\"{sql}\")"))?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(3)?, r.get::<_, String>(2)?)))? {
        let (from, to) = row?;
        refs.insert(from, to);
    }

    let mut expected: Vec<Expected> = vec![];
    if let Some(parent) = &t.parent {
        expected.push(Expected { name: "parent_id", field: None, storage: Storage::Number, target: Some(parent) });
    }
    for (name, f) in t.fields.iter().filter(|(_, f)| !f.is_computed()) {
        expected.push(Expected { name, field: Some(f), storage: Storage::of_type(f.kind), target: f.table.as_deref() });
    }
    // The name a column has in the config: `parent_id` is the owner link.
    let shown = |col: &str| -> String {
        match (col, &t.owner) {
            ("parent_id", Some(owner)) => owner.clone(),
            ("parent_id", None) => "parent_id (an owner link)".into(),
            _ => col.to_string(),
        }
    };

    let missing: Vec<&Expected> = expected.iter().filter(|e| !columns.contains_key(e.name)).collect();
    for e in &missing {
        report.add(Level::Note, place(&shown(e.name)), "new column, will be added", None);
    }

    // Columns no longer in the config.
    for (col, c) in &columns {
        if col == "id" || expected.iter().any(|e| e.name == col) {
            continue;
        }
        let values = count_values(conn, &sql, col, c.default.as_deref())?;
        if values == 0 {
            continue;
        }
        let candidates: Vec<&&Expected> = missing.iter().filter(|e| e.storage == c.storage).collect();
        let drop = format!("ALTER TABLE \"{sql}\" DROP COLUMN \"{col}\"");
        let what = plural(values, "value");
        if t.fields.get(col).is_some_and(Field::is_computed) {
            report.add(
                Level::Warning,
                place(col),
                format!("now computed: {what} stored before, ignored"),
                Some(format!("if they are not needed any more: {drop}")),
            );
        } else if let Some(e) = candidates.first() {
            let rename = format!("ALTER TABLE \"{sql}\" RENAME COLUMN \"{col}\" TO \"{}\"", e.name);
            let message = match (col.as_str(), e.name) {
                ("parent_id", _) => format!(
                    "the owner link is gone ({what}) and '{}' is new: did the owner link become a plain link?",
                    shown(e.name)
                ),
                (_, "parent_id") => format!(
                    "no longer in the config ({what}), and the owner link '{}' is new: did '{col}' become the \
                     owner link? (owners are stored apart)",
                    shown(e.name)
                ),
                _ => {
                    let names = candidates.iter().map(|e| format!("'{}'", shown(e.name))).collect::<Vec<_>>();
                    format!("no longer in the config ({what}), and {} is new: renamed?", names.join(" or "))
                }
            };
            report.add(
                Level::Error,
                place(&shown(col)),
                message,
                Some(format!(
                    "put the old name back in the config, or rename the column in the database: {rename}; \
                     if '{col}' was removed on purpose: {drop}"
                )),
            );
        } else {
            report.add(
                Level::Warning,
                place(&shown(col)),
                format!("no longer in the config: {what} hidden"),
                Some(format!("if they are not needed any more: {drop}")),
            );
        }
    }

    // Columns of the config: storage, link target, then the data.
    for e in expected.iter().filter(|e| columns.contains_key(e.name)) {
        let c = &columns[e.name];
        let name = shown(e.name);
        if c.storage != e.storage {
            let kind = e.field.map_or("link".into(), |f| type_name(f.kind));
            report.add(
                Level::Error,
                place(&name),
                format!("the column stores {} but the field is now a {kind}", c.storage.name()),
                Some(
                    "sorting and comparisons would be wrong (as text, '10' < '9'): put the old type back, \
                     or start from a new database"
                        .into(),
                ),
            );
            continue;
        }
        if let Some(target) = e.target {
            let to = app.sql(target);
            if let Some(was) = refs.get(e.name).filter(|was| **was != to) {
                let was_short = was.strip_prefix(&format!("{}_", app.name)).unwrap_or(was);
                report.add(
                    Level::Error,
                    place(&name),
                    format!("the link now leads to '{target}', but its ids are ids of '{was_short}'"),
                    Some(format!(
                        "every row would point to an unrelated '{target}': put back `to: {was_short}`, \
                         or start from a new database"
                    )),
                );
                continue;
            }
            let dangling = conn.query_row(
                &format!(
                    "SELECT count(*) FROM \"{sql}\" WHERE \"{0}\" IS NOT NULL \
                     AND \"{0}\" NOT IN (SELECT id FROM \"{to}\")",
                    e.name
                ),
                [],
                |r| r.get::<_, i64>(0),
            )?;
            if dangling > 0 {
                report.add(
                    Level::Warning,
                    place(&name),
                    format!("{} to '{target}' rows that do not exist", plural(dangling, "link")),
                    Some("the type or the target of the link may have changed".into()),
                );
            }
        }
        let required = match e.field {
            Some(f) => f.required && f.kind != FieldType::Bool,
            None => !t.is_recursive(table),
        };
        if required {
            let empty = conn.query_row(
                &format!("SELECT count(*) FROM \"{sql}\" WHERE \"{0}\" IS NULL OR \"{0}\" = ''", e.name),
                [],
                |r| r.get::<_, i64>(0),
            )?;
            if empty > 0 {
                let message = if e.field.is_some() {
                    format!("required, but empty in {}", plural(empty, "row"))
                } else {
                    format!("{} without an owner (it is required)", plural(empty, "row"))
                };
                report.add(
                    Level::Warning,
                    place(&name),
                    message,
                    Some("they cannot be saved until it is filled".into()),
                );
            }
        }
        if let Some(f) = e.field {
            check_values(conn, &sql, e.name, f, &place(&name), report)?;
        }
    }
    check_key(conn, app, table, &columns, report)
}

/// Rows sharing a key: the key's unique index cannot be made.
fn check_key(
    conn: &Connection,
    app: &App,
    table: &str,
    columns: &HashMap<String, Column>,
    report: &mut Report,
) -> Result<()> {
    let t = &app.tables[table];
    let cols: Vec<String> = t.key.iter().map(|k| t.key_column(k)).collect();
    if cols.is_empty() || cols.iter().any(|c| !columns.contains_key(c.trim_matches('"'))) {
        return Ok(());
    }
    let exprs: Vec<String> = cols
        .iter()
        .map(|c| if c == "parent_id" && t.is_recursive(table) { "COALESCE(parent_id, 0)".into() } else { c.clone() })
        .collect();
    let list = exprs.join(", ");
    let sql = app.sql(table);
    let mut stmt = conn.prepare(&format!(
        "SELECT {list}, count(*) FROM \"{sql}\" GROUP BY {list} HAVING count(*) > 1 ORDER BY count(*) DESC"
    ))?;
    let n = exprs.len();
    let dups: Vec<(String, i64)> = stmt
        .query_map([], |r| {
            let parts: Vec<String> = (0..n)
                .map(|i| {
                    r.get::<_, Value>(i).map(|v| match (v, t.key_target(&t.key[i])) {
                        (Value::Integer(id), Some(_)) => format!("#{id}"),
                        (v, _) => crate::db::show(&v),
                    })
                })
                .collect::<Result<_, _>>()?;
            Ok((parts.join(", "), r.get(n)?))
        })?
        .collect::<Result<_, _>>()?;
    if dups.is_empty() {
        return Ok(());
    }
    let rows: i64 = dups.iter().map(|(_, c)| c).sum();
    let examples: Vec<String> = dups.iter().take(3).map(|(k, c)| format!("'{k}' ({c} rows)")).collect();
    report.add(
        Level::Error,
        format!("{}.{table}", app.name),
        format!(
            "{} share a key ({}): {}{}",
            plural(rows, "row"),
            t.key.join(", "),
            examples.join(", "),
            if dups.len() > 3 { ", …" } else { "" }
        ),
        Some("a key must be unique: change these rows, or choose another `key`".into()),
    );
    Ok(())
}

/// Values in a column, its default (`0` of bools) and empty texts apart.
fn count_values(conn: &Connection, sql: &str, col: &str, default: Option<&str>) -> Result<i64> {
    let mut query = format!("SELECT count(*) FROM \"{sql}\" WHERE \"{col}\" IS NOT NULL AND \"{col}\" <> ''");
    if let Some(d) = default {
        query.push_str(&format!(" AND \"{col}\" IS NOT {d}"));
    }
    Ok(conn.query_row(&query, [], |r| r.get(0))?)
}

fn type_name(kind: FieldType) -> String {
    serde_yaml::to_string(&kind).map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Stored values that the field would not accept now.
fn check_values(conn: &Connection, sql: &str, col: &str, f: &Field, place: &str, report: &mut Report) -> Result<()> {
    if matches!(f.kind, FieldType::String | FieldType::Relation) {
        return Ok(());
    }
    let options: Vec<&str> = f.options().iter().map(|o| o.value).collect();
    let mut stmt = conn.prepare(&format!(
        "SELECT \"{col}\", count(*) FROM \"{sql}\" WHERE \"{col}\" IS NOT NULL AND \"{col}\" <> '' GROUP BY 1"
    ))?;
    let mut bad: Vec<(String, i64)> = vec![];
    for row in stmt.query_map([], |r| Ok((r.get::<_, Value>(0)?, r.get::<_, i64>(1)?)))? {
        let (v, n) = row?;
        let text = db::show(&v);
        let ok = match (f.kind, &v) {
            (FieldType::Enum, _) => options.contains(&text.as_str()),
            (FieldType::Number, Value::Integer(_) | Value::Real(_)) => true,
            (FieldType::Number, _) => false,
            (FieldType::Bool, Value::Integer(0 | 1)) => true,
            (FieldType::Bool, _) => false,
            // Dates and URLs: stored as the forms store them (sortable).
            (kind, _) => db::parse_value(kind, &text).is_ok_and(|p| p == Value::Text(text.clone())),
        };
        if !ok {
            bad.push((text, n));
        }
    }
    if bad.is_empty() {
        return Ok(());
    }
    let rows: i64 = bad.iter().map(|(_, n)| n).sum();
    let mut examples: Vec<String> = bad.iter().take(3).map(|(v, _)| format!("'{v}'")).collect();
    if bad.len() > 3 {
        examples.push("…".into());
    }
    let hint = match f.kind {
        FieldType::Enum => format!("allowed: {}; add the old values back, or edit these rows", options.join(", ")),
        _ => format!("expected a {}: the type may have changed; edit these rows", type_name(f.kind)),
    };
    report.add(
        Level::Warning,
        place,
        format!("{} with a value the field does not accept: {}", plural(rows, "row"), examples.join(", ")),
        Some(hint),
    );
    Ok(())
}

/// Checks that the seed loads into an empty database. Returns the number
/// of rows it would insert, by app.
pub fn seed(cfg: &Config) -> Result<Vec<(String, usize)>> {
    let Some(seed) = &cfg.seed else { return Ok(vec![]) };
    let conn = Connection::open_in_memory()?;
    for app in cfg.apps.values() {
        db::sync_schema(&conn, app)?;
    }
    crate::seed::load(&conn, cfg, std::path::Path::new(seed))
}

/// The database at `path`, read-only; None when it does not exist yet.
pub fn open_existing(path: &str) -> Result<Option<Connection>> {
    use rusqlite::OpenFlags;
    if path == ":memory:" || !std::path::Path::new(path).exists() {
        return Ok(None);
    }
    Ok(Some(Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"
database: ":memory:"
apps:
  t:
    tables:
      site: { fields: { name: string, city: string } }
      year: { fields: { y: number } }
      event:
        links:
          site: { to: site, owner: true, reverse: events }
          year: { to: year, reverse: events }
        fields:
          title: string
          budget: number
          day: string
          status: { type: enum, values: [a, b] }
      task:
        links: { event: { to: event, reverse: tasks } }
        fields: { name: string }
"#;

    fn config(yaml: &str) -> Config {
        let mut cfg: Config = serde_yaml::from_str(yaml).unwrap();
        cfg.finish_load().unwrap();
        cfg
    }

    /// The findings on a database made with BASE, checked against BASE
    /// changed by `edits` (old → new), one line each without hints.
    fn check(edits: &[(&str, &str)]) -> Vec<String> {
        let conn = Connection::open_in_memory().unwrap();
        db::sync_schema(&conn, &config(BASE).apps["t"]).unwrap();
        conn.execute_batch(
            "INSERT INTO t_site (name, city) VALUES ('Lyon', 'Lyon');
             INSERT INTO t_year (y) VALUES (2026);
             INSERT INTO t_event (parent_id, year, title, budget, day, status)
                 VALUES (1, 1, 'Kickoff', 10, '2026-05-01', 'b'), (1, 1, 'Party', 20, '1/6/2026', 'b');
             INSERT INTO t_task (event, name) VALUES (1, 'Book');",
        )
        .unwrap();
        let mut yaml = BASE.to_string();
        for (old, new) in edits {
            assert!(yaml.contains(old), "{old}");
            yaml = yaml.replace(old, new);
        }
        let report = database(&conn, &config(&yaml)).unwrap();
        report.findings.iter().map(|f| format!("{:?} {}: {}", f.level, f.place, f.message)).collect()
    }

    fn has(findings: &[String], level: Level, place: &str, text: &str) -> bool {
        let start = format!("{level:?} {place}: ");
        findings.iter().any(|f| f.starts_with(&start) && f.contains(text))
    }

    #[test]
    fn nothing_to_say_when_the_config_did_not_change() {
        assert_eq!(check(&[]), Vec::<String>::new());
    }

    #[test]
    fn rows_sharing_a_key_are_errors() {
        // Both events of site 1 are in year 1: a key on (site, year) cannot hold.
        let f = check(&[("      event:\n", "      event:\n        key: [site, year]\n")]);
        assert!(has(&f, Level::Error, "t.event", "2 rows share a key (site, year): '#1, #1' (2 rows)"), "{f:?}");
        let f = check(&[("      event:\n", "      event:\n        key: [site, title]\n")]);
        assert!(!f.iter().any(|x| x.contains("share a key")), "{f:?}");
    }

    #[test]
    fn new_database() {
        let report = database(&Connection::open_in_memory().unwrap(), &config(BASE)).unwrap();
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].level, Level::Note);
    }

    #[test]
    fn additions_are_notes() {
        let f = check(&[
            ("title: string", "title: string\n          notes: string"),
            ("\n      year: {", "\n      tag: { fields: { n: string } }\n      year: {"),
        ]);
        assert!(has(&f, Level::Note, "t.event.notes", "will be added"), "{f:?}");
        assert!(has(&f, Level::Note, "t.tag", "will be created"), "{f:?}");
        assert_eq!(f.len(), 2, "{f:?}");
    }

    #[test]
    fn renamed_columns_and_tables_are_errors() {
        let f = check(&[("city: string", "town: string")]);
        assert!(has(&f, Level::Error, "t.site.city", "'town' is new: renamed?"), "{f:?}");
        let f = check(&[("year: { fields", "years: { fields"), ("to: year,", "to: years,")]);
        assert!(has(&f, Level::Error, "t.year", "'years' is new: renamed?"), "{f:?}");
    }

    #[test]
    fn removed_columns_and_tables_are_hidden_data() {
        let f = check(&[(", city: string", "")]);
        assert!(has(&f, Level::Warning, "t.site.city", "1 value hidden"), "{f:?}");
        let f = check(&[
            ("      year: { fields: { y: number } }\n", ""),
            ("          year: { to: year, reverse: events }\n", ""),
        ]);
        assert!(has(&f, Level::Warning, "t.year", "1 row hidden"), "{f:?}");
        assert!(has(&f, Level::Warning, "t.event.year", "2 values hidden"), "{f:?}");
    }

    #[test]
    fn computed_instead_of_stored() {
        let f = check(&[("city: string", "city: { value: \"{name}\" }")]);
        assert!(has(&f, Level::Warning, "t.site.city", "now computed"), "{f:?}");
    }

    #[test]
    fn storage_changes_are_errors() {
        let f = check(&[("budget: number", "budget: string")]);
        assert!(has(&f, Level::Error, "t.event.budget", "stores numbers but the field is now a string"), "{f:?}");
        let f = check(&[("title: string", "title: number")]);
        assert!(has(&f, Level::Error, "t.event.title", "stores text but the field is now a number"), "{f:?}");
    }

    #[test]
    fn invalid_values_are_warnings() {
        let f = check(&[("day: string", "day: date")]);
        assert!(
            has(&f, Level::Warning, "t.event.day", "1 row with a value the field does not accept: '1/6/2026'"),
            "{f:?}"
        );
        let f = check(&[("values: [a, b]", "values: [a, c]")]);
        assert!(
            has(&f, Level::Warning, "t.event.status", "2 rows with a value the field does not accept: 'b'"),
            "{f:?}"
        );
    }

    #[test]
    fn required_and_owners() {
        let f = check(&[(
            "site: { fields: { name: string,",
            "site: { fields: { name: { type: string, required: true }, zip: { type: string, required: true },",
        )]);
        assert!(has(&f, Level::Note, "t.site.zip", "will be added"), "{f:?}");
        assert!(!f.iter().any(|f| f.contains("t.site.name")), "{f:?}");
        // An owner link added to rows that have none: no column yet, then empty.
        let conn = Connection::open_in_memory().unwrap();
        db::sync_schema(&conn, &config(BASE).apps["t"]).unwrap();
        conn.execute("INSERT INTO t_year (y) VALUES (2026)", []).unwrap();
        let owned = config(&BASE.replace(
            "year: { fields: { y: number } }",
            "year: { links: { site: { to: site, owner: true } }, fields: { y: number } }",
        ));
        db::sync_schema(&conn, &owned.apps["t"]).unwrap();
        let report = database(&conn, &owned).unwrap();
        assert!(report.lines(&[Level::Warning]).contains("t.year.site: 1 row without an owner"), "{report:?}");
    }

    #[test]
    fn links_moved_to_another_table_are_errors() {
        let f = check(&[("year: { to: year, reverse: events", "year: { to: site, reverse: years")]);
        assert!(has(&f, Level::Error, "t.event.year", "now leads to 'site', but its ids are ids of 'year'"), "{f:?}");
        // No reference recorded (a number became a link): ids are checked.
        let f = check(&[
            ("          budget: number\n", ""),
            (
                "year: { to: year, reverse: events }",
                "year: { to: year, reverse: events }\n          budget: { to: year }",
            ),
        ]);
        assert!(has(&f, Level::Warning, "t.event.budget", "2 links to 'year' rows that do not exist"), "{f:?}");
    }

    #[test]
    fn owner_links_that_change_kind_are_errors() {
        let f = check(&[("site: { to: site, owner: true, reverse: events }", "site: { to: site, reverse: events }")]);
        assert!(
            has(&f, Level::Error, "t.event.parent_id (an owner link)", "did the owner link become a plain link?"),
            "{f:?}"
        );
        let f = check(&[("event: { to: event, reverse: tasks }", "event: { to: event, owner: true, reverse: tasks }")]);
        assert!(has(&f, Level::Error, "t.task.event", "did 'event' become the owner link?"), "{f:?}");
        // Another owner: the ids in parent_id are those of the old one.
        let f = check(&[
            ("site: { to: site, owner: true, reverse: events }", "site: { to: site, reverse: events }"),
            ("year: { to: year, reverse: events }", "year: { to: year, owner: true, reverse: events }"),
        ]);
        assert!(has(&f, Level::Error, "t.event.year", "now leads to 'year', but its ids are ids of 'site'"), "{f:?}");
    }
}
