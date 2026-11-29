//! YAML configuration: database location and applications, each with its
//! own table schemas and views.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use serde::Deserialize;

use crate::expr::Expr;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_title")]
    pub title: String,
    pub database: String,
    /// YAML file of initial data, loaded into the apps whose tables are empty.
    pub seed: Option<String>,
    /// Look of the pages: `default`, `geek`, `classy`, `soft`, `retro` or `flat` (apps may override it).
    pub theme: Option<String>,
    #[serde(default)]
    pub server: ServerConfig,
    /// Accounts allowed to log in. When empty, authentication is disabled.
    #[serde(default)]
    pub users: IndexMap<String, User>,
    pub apps: IndexMap<String, App>,
    /// Token digest → user (filled at load).
    #[serde(skip)]
    pub token_users: std::collections::HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    /// Argon2 PHC hash, as printed by `firerow hash-password`. Without one,
    /// the user cannot log in to the web pages (an API-only account).
    pub password: Option<String>,
    /// API tokens, as `sha256:<hex>` digests printed by `firerow new-token`.
    #[serde(default)]
    pub tokens: Vec<String>,
}

/// An application: an isolated set of tables and views, shown as a tab.
/// Its tables are stored in SQLite as `<app>_<table>`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    /// Key of the app in the config (filled at load).
    #[serde(skip)]
    pub name: String,
    /// URL prefix of the app pages, `/a/<name>` (filled at load).
    #[serde(skip)]
    pub base: String,
    pub title: Option<String>,
    /// Short text shown on the overview page.
    pub description: Option<String>,
    /// Accent color of the app: a palette name or `#hex` (default: the theme's).
    pub color: Option<String>,
    /// Theme of the app's pages (default: the global `theme`).
    pub theme: Option<String>,
    /// Users allowed to use this app (all logged-in users when omitted):
    /// `[alice, bob]` (read and write) or `{ alice: write, bob: read }`.
    pub users: Option<AppUsers>,
    /// The row of the logged-in user, for `$me`: `<table>.<field>`, the
    /// row of `table` whose `field` holds the user name.
    pub me: Option<String>,
    /// `me`, resolved: (table, field).
    #[serde(skip)]
    pub me_link: Option<(String, String)>,
    pub tables: IndexMap<String, Table>,
    #[serde(default)]
    pub views: IndexMap<String, View>,
}

fn default_title() -> String {
    "Firerow".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { host: default_host(), port: default_port() }
    }
}

fn default_host() -> String {
    "127.0.0.1".into()
}
fn default_port() -> u16 {
    8080
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Table {
    /// Human readable name (defaults to the table key).
    pub label: Option<String>,
    /// Parent table: each row of this table belongs to one row of the parent.
    /// A table may be its own parent (e.g. person / child).
    #[serde(rename = "parent")]
    parent_def: Option<ParentDef>,
    /// Parent table name (from `parent`, filled at load).
    #[serde(skip)]
    pub parent: Option<String>,
    /// Name of the parent link, seen from a row (e.g. "Parent").
    #[serde(skip)]
    pub parent_label: Option<String>,
    /// Name of the rows of this table under a parent row (e.g. "Children").
    #[serde(skip)]
    pub children_label: Option<String>,
    /// Label of a row: a template ("{first_name} {last_name}") or an
    /// expression. Defaults to the first field.
    pub display: Option<serde_yaml::Value>,
    /// `display`, parsed and checked (filled at load).
    #[serde(skip)]
    pub label_expr: Expr,
    #[serde(deserialize_with = "deserialize_fields")]
    pub fields: IndexMap<String, Field>,
}

/// `parent: person` or `parent: { table: person, label: Parent, children: Children }`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ParentDef {
    Table(String),
    Full { table: String, label: Option<String>, children: Option<String> },
}

impl Table {
    fn resolve_parent(&mut self) {
        (self.parent, self.parent_label, self.children_label) = match self.parent_def.take() {
            None => (None, None, None),
            Some(ParentDef::Table(t)) => (Some(t), None, None),
            Some(ParentDef::Full { table, label, children }) => (Some(table), label, children),
        };
    }

    pub fn is_recursive(&self, name: &str) -> bool {
        self.parent.as_deref() == Some(name)
    }
}

/// Fields of a table: each is either `name: type` or
/// `name: { type: ..., label: ..., required: ... }`. Hand-written so that a
/// mistake in the long form reports the real problem (e.g. "unknown field
/// `summ`") with the field's name.
fn deserialize_fields<'de, D: serde::Deserializer<'de>>(d: D) -> Result<IndexMap<String, Field>, D::Error> {
    use serde::de::Error;
    let raw = IndexMap::<String, serde_yaml::Value>::deserialize(d)?;
    raw.into_iter()
        .map(|(name, v)| {
            let field = match v {
                serde_yaml::Value::String(_) => {
                    FieldType::deserialize(v).map(|kind| Field { declared: Some(kind), kind, ..Field::default() })
                }
                v => Field::deserialize(v),
            };
            field.map(|f| (name.clone(), f)).map_err(|e| D::Error::custom(format!("field '{name}': {e}")))
        })
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    /// The `type` written in the config.
    #[serde(rename = "type")]
    pub declared: Option<FieldType>,
    /// The field's type: `declared` (default `string`), or the type of a
    /// computed field's expression (filled at load).
    #[serde(skip)]
    pub kind: FieldType,
    pub label: Option<String>,
    #[serde(default)]
    pub required: bool,
    /// Target table of a `relation` field.
    pub table: Option<String>,
    /// Name of the rows pointing to a record through this relation, shown on
    /// that record (defaults to "<table> via <field>").
    pub reverse: Option<String>,
    /// Allowed values of an `enum` field.
    pub values: Option<Vec<EnumValue>>,
    /// Computed field: an expression (`{ div: [$a, $b] }`), a template
    /// ("{first} {last}") or a one-operator formula (`type: number`, "a * b").
    pub compute: Option<serde_yaml::Value>,
    /// Decimals of a computed number.
    pub decimals: Option<u32>,
    /// Lookup: `<link>.<field>`, short for `compute: $<link>.<field>`.
    pub lookup: Option<String>,
    /// Count: short for `compute: { count: <table> }`.
    pub count: Option<String>,
    /// Sum: short for `compute: { sum: <table>.<field> }`.
    pub sum: Option<String>,
    /// Value proposed for a new row (stored fields): a value or an
    /// expression without fields (`$today`, `{ add: [$today, 14] }`, `$me`).
    pub default: Option<serde_yaml::Value>,
    /// `default`, parsed and checked (filled at load).
    #[serde(skip)]
    pub default_expr: Option<Expr>,
    /// The expression of a computed field, parsed and checked (filled at load).
    #[serde(skip)]
    pub expr: Option<Expr>,
}

impl Field {
    /// The field's label, or its name.
    pub fn label_or<'a>(&'a self, name: &'a str) -> &'a str {
        self.label.as_deref().unwrap_or(name)
    }

    /// Computed, lookup or count: not stored, not in forms.
    pub fn is_computed(&self) -> bool {
        self.compute.is_some() || self.lookup.is_some() || self.count.is_some() || self.sum.is_some()
    }
}

/// An enum value: `draft` or `{ value: draft, label: Draft, color: gray }`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum EnumValue {
    Short(String),
    Full { value: String, label: Option<String>, color: Option<String> },
}

/// Colors usable for enum values (any other value must be `#rgb` / `#rrggbb`).
pub const PALETTE: &[&str] = &["blue", "green", "orange", "purple", "red", "teal", "pink", "yellow", "gray"];

/// A palette color name, or `#rgb` / `#rrggbb`.
pub fn valid_color(c: &str) -> bool {
    let hex = matches!(c.len(), 4 | 7) && c.starts_with('#') && c[1..].chars().all(|c| c.is_ascii_hexdigit());
    hex || PALETTE.contains(&c)
}

/// A resolved enum option.
pub struct EnumOption<'a> {
    pub value: &'a str,
    pub label: &'a str,
    pub color: &'a str,
}

impl Field {
    /// Options of an enum field, with default labels and colors.
    pub fn options(&self) -> Vec<EnumOption<'_>> {
        self.values
            .iter()
            .flatten()
            .enumerate()
            .map(|(i, v)| {
                let auto = PALETTE[i % (PALETTE.len() - 1)];
                match v {
                    EnumValue::Short(s) => EnumOption { value: s, label: s, color: auto },
                    EnumValue::Full { value, label, color } => EnumOption {
                        value,
                        label: label.as_deref().unwrap_or(value),
                        color: color.as_deref().unwrap_or(auto),
                    },
                }
            })
            .collect()
    }

    pub fn option(&self, value: &str) -> Option<EnumOption<'_>> {
        self.options().into_iter().find(|o| o.value == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    #[default]
    String,
    Number,
    Date,
    Datetime,
    /// Reference to a row of another (or the same) table.
    Relation,
    /// One value among a list defined in the config.
    #[serde(alias = "select", alias = "category")]
    Enum,
    /// Web address (http or https), shown as a clickable link.
    Url,
    /// Yes or no: never empty (no unless `default: true`).
    Bool,
}

/// One step of a `columns` / `tree` path, resolved against the schema.
#[derive(Debug, Clone)]
pub struct Step {
    pub table: String,
    /// Column of `table` pointing to the previous step's row:
    /// `parent_id` or the name of a relation field. `None` for the first step.
    pub link: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct View {
    pub title: Option<String>,
    /// Short text shown on the overview page.
    pub description: Option<String>,
    #[serde(flatten)]
    pub kind: ViewKind,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ViewKind {
    /// A flat table of all rows of one table.
    List {
        table: String,
        /// Fields to show (defaults to all).
        columns: Option<Vec<String>>,
        #[serde(flatten)]
        rows: RowOptions,
    },
    /// Miller columns: select a row in a column to see its children in the next.
    /// If the last table of the path is recursive, columns keep going.
    Columns {
        path: Vec<String>,
        /// Fields shown under each row, by table (the viewer can change them).
        #[serde(default)]
        fields: IndexMap<String, Vec<String>>,
    },
    /// Every row of a table in a list, the selected record next to it.
    #[serde(alias = "details")]
    Split {
        table: String,
        /// Fields shown under each row of the list (the viewer can change them).
        #[serde(default)]
        fields: Vec<String>,
        #[serde(flatten)]
        rows: RowOptions,
    },
    /// Kanban board: one column per value of an enum field; cards are moved
    /// between columns by drag and drop.
    Board {
        table: String,
        /// The enum field whose values make the columns.
        column: String,
        /// Fields shown on the cards.
        #[serde(default)]
        fields: Vec<String>,
        #[serde(flatten)]
        rows: RowOptions,
    },
    /// Every row of a table with a checkbox for a stored `bool` field,
    /// ticked or unticked in place.
    Checklist {
        table: String,
        /// The stored `bool` field the checkboxes show and change.
        field: String,
        /// Fields shown under each row.
        #[serde(default)]
        fields: Vec<String>,
        #[serde(flatten)]
        rows: RowOptions,
    },
    /// Nested tree following the path (and recursion of the last table).
    Tree {
        path: Vec<String>,
        /// Fields shown next to each row, by table.
        #[serde(default)]
        fields: IndexMap<String, Vec<String>>,
        #[serde(default = "default_depth")]
        max_depth: usize,
    },
}

/// Which rows of a table a `list` / `split` view shows, in which order, and
/// how they are grouped.
#[derive(Debug, Default, Deserialize)]
pub struct RowOptions {
    /// A condition, or field → accepted value(s): `status: confirmed`,
    /// `year: [1, 2]`, `category: null`, `status: { not: cancelled }`.
    pub filter: Option<serde_yaml::Value>,
    /// `filter`, parsed and checked (filled at load).
    #[serde(skip)]
    pub expr: Option<Expr>,
    pub sort: Option<String>,
    #[serde(default)]
    pub desc: bool,
    /// Field whose values split the rows into tabs (or a drop-down when many).
    pub group: Option<String>,
}

impl RowOptions {
    pub fn sort(&self) -> Option<(&str, bool)> {
        self.sort.as_deref().map(|s| (s, self.desc))
    }

    fn validate(&self, app: &App, table: &str) -> Result<()> {
        let t = &app.tables[table];
        for f in self.sort.iter().chain(self.group.iter()) {
            if !t.fields.contains_key(f) && f != "id" {
                bail!("unknown field '{f}' in table '{table}'");
            }
        }
        if self.group.as_deref() == Some("id") {
            bail!("cannot group on 'id'");
        }
        Ok(())
    }
}

fn default_depth() -> usize {
    10
}

/// Who may use an app.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum AppUsers {
    /// Read and write.
    List(Vec<String>),
    Map(IndexMap<String, Access>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    /// See everything, change nothing.
    Read,
    /// Create, edit, delete, link.
    Write,
}

impl AppUsers {
    pub fn access(&self, user: &str) -> Option<Access> {
        match self {
            AppUsers::List(l) => l.iter().any(|u| u == user).then_some(Access::Write),
            AppUsers::Map(m) => m.get(user).copied(),
        }
    }

    pub fn names(&self) -> Vec<&str> {
        match self {
            AppUsers::List(l) => l.iter().map(String::as_str).collect(),
            AppUsers::Map(m) => m.keys().map(String::as_str).collect(),
        }
    }
}

/// Available themes (`src/assets/themes/<name>.css`, `default` = base styles only).
pub const THEMES: &[&str] = &["default", "geek", "classy", "soft", "retro", "flat"];

fn check_theme(t: &Option<String>) -> Result<()> {
    match t {
        Some(t) if !THEMES.contains(&t.as_str()) => bail!("unknown theme '{t}' (one of {})", THEMES.join(", ")),
        _ => Ok(()),
    }
}

/// Maximum chain of computed fields (compute, lookup, count, sum) using each other.
pub const MAX_DEPTH: usize = 5;

/// Names a field cannot have, and why: columns used internally, form
/// fields of the web UI, and names `$` reads in expressions.
pub const RESERVED: &[(&str, &str)] = &[
    ("id", "every row has an id ($id)"),
    ("parent_id", "the link to the parent row is stored there"),
    ("_parent", "used by the forms"),
    ("_return", "used by the forms"),
    ("parent", "$parent is the parent row"),
    ("display", "$display is the label of the row"),
    ("today", "$today is the current date in expressions"),
    ("now", "$now is the current date and time in expressions"),
    ("me", "$me is the row of the logged-in user in expressions"),
];

fn check_ident(kind: &str, s: &str) -> Result<()> {
    let mut chars = s.chars();
    let ok = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        bail!("invalid {kind} name '{s}': use letters, digits and '_' only");
    }
    Ok(())
}

impl Table {
    /// Relation fields of this table pointing to `target`.
    pub fn relations_to<'a>(&'a self, target: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.fields.iter().filter(move |(_, d)| d.table.as_deref() == Some(target)).map(|(n, _)| n.as_str())
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("cannot read config {}", path.display()))?;
        let mut cfg: Config =
            serde_yaml::from_str(&text).with_context(|| format!("invalid config {}", path.display()))?;
        // Relative paths are relative to the config file.
        let dir = path.parent().unwrap_or(Path::new(""));
        for p in std::iter::once(&mut cfg.database).chain(cfg.seed.as_mut()) {
            if Path::new(p.as_str()).is_relative() {
                *p = dir.join(&*p).to_string_lossy().into_owned();
            }
        }
        cfg.finish_load()?;
        Ok(cfg)
    }

    /// Checks the parsed config and fills the derived fields (app names, parents…).
    pub fn finish_load(&mut self) -> Result<()> {
        let cfg = self;
        if cfg.apps.is_empty() {
            bail!("no apps defined");
        }
        check_theme(&cfg.theme)?;
        for (name, app) in &cfg.apps {
            check_theme(&app.theme).with_context(|| format!("app '{name}'"))?;
        }
        for (name, user) in &cfg.users {
            if name.is_empty() || name.contains(char::is_whitespace) {
                bail!("invalid user name '{name}'");
            }
            if let Some(p) = &user.password {
                crate::auth::check_hash(p).with_context(|| format!("user '{name}'"))?;
            }
            for t in &user.tokens {
                crate::auth::check_token_digest(t).with_context(|| format!("user '{name}'"))?;
                if let Some(other) = cfg.token_users.insert(t.clone(), name.clone()) {
                    bail!("users '{other}' and '{name}' share a token");
                }
            }
            if user.password.is_none() && user.tokens.is_empty() {
                bail!("user '{name}' has neither a password nor a token");
            }
        }
        let mut sql_names: std::collections::HashMap<String, String> = Default::default();
        for (name, app) in cfg.apps.iter_mut() {
            check_ident("app", name)?;
            app.name = name.clone();
            app.base = format!("/a/{name}");
            for t in app.tables.values_mut() {
                t.resolve_parent();
                for f in t.fields.values_mut() {
                    f.kind = f.declared.unwrap_or_default();
                }
            }
            app.check_structure().with_context(|| format!("app '{name}'"))?;
            app.parse_exprs().with_context(|| format!("app '{name}'"))?;
            app.check_exprs().with_context(|| format!("app '{name}'"))?;
            app.validate().with_context(|| format!("app '{name}'"))?;
            for u in app.users.iter().flat_map(AppUsers::names) {
                if !cfg.users.contains_key(u) {
                    bail!("app '{name}': unknown user '{u}' (declare it in 'users')");
                }
            }
            for t in app.tables.keys() {
                let sql = app.sql(t);
                if let Some(other) = sql_names.insert(sql.clone(), format!("{name}.{t}")) {
                    bail!("tables {other} and {name}.{t} would both be stored as '{sql}'");
                }
            }
        }
        Ok(())
    }
}

impl Config {
    pub fn auth_enabled(&self) -> bool {
        !self.users.is_empty()
    }

    /// Whether `user` (None = not logged in) may use `app`.
    pub fn can_access(&self, app: &App, user: Option<&str>) -> bool {
        if !self.auth_enabled() {
            return true;
        }
        self.access(app, user).is_some()
    }

    /// Access of `user` (None = not logged in) to `app`; None = no access.
    /// Without authentication, everyone may write.
    pub fn access(&self, app: &App, user: Option<&str>) -> Option<Access> {
        if !self.auth_enabled() {
            return Some(Access::Write);
        }
        match (user, &app.users) {
            (None, _) => None,
            (Some(_), None) => Some(Access::Write),
            (Some(u), Some(users)) => users.access(u),
        }
    }

    pub fn can_write(&self, app: &App, user: Option<&str>) -> bool {
        self.access(app, user) == Some(Access::Write)
    }
}

impl App {
    /// Parses the expressions of computed fields (and their shorthands
    /// `lookup`, `count`, `sum`), labels, view filters and `me`.
    fn parse_exprs(&mut self) -> Result<()> {
        use crate::expr::{self, AggOp, Aggregate};
        for (tname, t) in self.tables.iter_mut() {
            for (fname, f) in t.fields.iter_mut() {
                let ctx = || format!("table '{tname}': field '{fname}'");
                if let Some(d) = &f.default {
                    if f.is_computed() {
                        bail!("{}: a computed field has no default", ctx());
                    }
                    f.default_expr = Some(expr::parse(d).with_context(|| format!("{}: default", ctx()))?);
                } else if f.kind == FieldType::Bool && !f.is_computed() {
                    // A stored bool is never empty: no unless told otherwise.
                    f.default_expr = Some(Expr::Bool(false));
                }
                let sources = [f.compute.is_some(), f.lookup.is_some(), f.count.is_some(), f.sum.is_some()];
                match sources.iter().filter(|x| **x).count() {
                    0 => continue,
                    1 => {}
                    _ => bail!("{}: use only one of 'compute', 'lookup', 'count' and 'sum'", ctx()),
                }
                if f.required || f.table.is_some() || f.values.is_some() || f.reverse.is_some() {
                    bail!("{}: a computed field cannot be required, a relation or an enum with 'values'", ctx());
                }
                let agg = |op, of: &str, value| {
                    Expr::Agg(Box::new(Aggregate { op, of: of.trim().into(), value, filter: None }))
                };
                let e = match (&f.compute, &f.lookup, &f.count, &f.sum) {
                    // Text: a template, or a formula for numbers (`$x` is a reference).
                    (Some(serde_yaml::Value::String(c)), ..) if !c.starts_with('$') => match f.declared {
                        Some(FieldType::Number) => expr::parse_formula(c),
                        _ => expr::parse_template(c),
                    },
                    (Some(c), ..) => expr::parse(c),
                    (_, Some(l), ..) => match l.trim().split_once('.') {
                        Some(_) => Ok(Expr::Ref(l.trim().to_string())),
                        None => Err(anyhow!("write 'lookup: <link>.<field>'")),
                    },
                    (_, _, Some(c), _) => Ok(agg(AggOp::Count, c, None)),
                    (_, _, _, Some(s)) => match s.trim().rsplit_once('.') {
                        Some((of, field)) => Ok(agg(AggOp::Sum, of, Some(Expr::Ref(field.to_string())))),
                        None => Err(anyhow!("write 'sum: <table>.<field>'")),
                    },
                    _ => unreachable!(),
                };
                f.expr = Some(e.with_context(ctx)?);
            }
            t.label_expr = match &t.display {
                Some(serde_yaml::Value::String(d)) if !d.starts_with('$') => expr::parse_template(d),
                Some(d) => expr::parse(d),
                // The first field (a relation shows the linked row's label).
                None => {
                    Ok(Expr::Format(t.fields.keys().next().map(|k| expr::Part::Ref(k.clone())).into_iter().collect()))
                }
            }
            .with_context(|| format!("table '{tname}': display"))?;
        }
        if let Some(me) = &self.me {
            let (t, f) = me.split_once('.').ok_or_else(|| anyhow!("me: write '<table>.<field>'"))?;
            let ok = self
                .tables
                .get(t)
                .and_then(|tt| tt.fields.get(f))
                .is_some_and(|d| d.kind == FieldType::String && !d.is_computed());
            if !ok {
                bail!("me: '{me}' must be a stored text field (the user name of each row)");
            }
            self.me_link = Some((t.to_string(), f.to_string()));
        }
        Ok(())
    }

    /// Type-checks every expression, then sets the type of computed fields
    /// (and the values of computed enums).
    fn check_exprs(&mut self) -> Result<()> {
        use crate::expr::{Checker, Type};
        let mut fields = vec![];
        let mut defaults = vec![];
        let mut labels = vec![];
        let mut filters = vec![];
        {
            let mut checker = Checker::new(self);
            for (tname, t) in &self.tables {
                for (fname, f) in &t.fields {
                    if let Some(d) = &f.default_expr {
                        let mut d = d.clone();
                        checker
                            .default_value(&mut d, tname, f)
                            .with_context(|| format!("table '{tname}': field '{fname}': default"))?;
                        defaults.push((tname.clone(), fname.clone(), d));
                    }
                    if f.is_computed() {
                        let r = checker
                            .computed(tname, fname)
                            .with_context(|| format!("table '{tname}': field '{fname}'"))?;
                        fields.push((tname.clone(), fname.clone(), r));
                    }
                }
                let mut label = t.label_expr.clone();
                let uses_itself = matches!(&label, Expr::Format(p) if p.contains(&crate::expr::Part::Ref("display".into())))
                    || label == Expr::Ref("display".into());
                if uses_itself {
                    bail!("table '{tname}': display cannot use itself ($display)");
                }
                checker.check(&mut label, tname).with_context(|| format!("table '{tname}': display"))?;
                labels.push((tname.clone(), label));
            }
            for (vname, view) in &self.views {
                let (table, rows) = match &view.kind {
                    ViewKind::List { table, rows, .. }
                    | ViewKind::Split { table, rows, .. }
                    | ViewKind::Board { table, rows, .. }
                    | ViewKind::Checklist { table, rows, .. } => (table, rows),
                    _ => continue,
                };
                if !self.tables.contains_key(table) {
                    bail!("view '{vname}': unknown table '{table}'");
                }
                if let Some(f) = &rows.filter {
                    let e = crate::expr::filter(self, table, f).with_context(|| format!("view '{vname}': filter"))?;
                    filters.push((vname.clone(), e));
                }
            }
        }
        for (t, f, (ty, e)) in fields {
            let field = &mut self.tables[&t].fields[&f];
            field.kind = ty.field_type();
            if let Type::Enum(values) = ty {
                field.values = Some(values);
            }
            field.expr = Some(e);
        }
        for (t, f, d) in defaults {
            self.tables[&t].fields[&f].default_expr = Some(d);
        }
        for (t, e) in labels {
            self.tables[&t].label_expr = e;
        }
        for (v, e) in filters {
            match &mut self.views[&v].kind {
                ViewKind::List { rows, .. }
                | ViewKind::Split { rows, .. }
                | ViewKind::Board { rows, .. }
                | ViewKind::Checklist { rows, .. } => rows.expr = Some(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// A link of `table`, as written in a reference: `parent`, the parent
    /// table's name (unless a field has that name), or a relation field.
    /// Returns (link column, target table).
    pub fn resolve_link(&self, table: &str, link: &str, field: &str) -> Result<(String, String)> {
        let t = &self.tables[table];
        let relation = t.fields.get(link).filter(|lf| !lf.is_computed()).and_then(|lf| lf.table.clone());
        match (relation, &t.parent) {
            (Some(target), _) => Ok((link.to_string(), target)),
            (None, Some(p)) if link == "parent" || link == p => Ok(("parent_id".to_string(), p.clone())),
            (None, None) if link == "parent" => bail!("'{table}' has no parent"),
            (None, _) => {
                let mut options = vec!["parent".to_string()];
                options.extend(t.parent.iter().cloned());
                options.extend(t.fields.iter().filter(|(_, d)| d.table.is_some()).map(|(n, _)| n.clone()));
                let options: Vec<String> = options.iter().map(|o| format!("'{o}.{field}'")).collect();
                bail!("'{link}' is not a link of '{table}' (use {})", options.join(", "))
            }
        }
    }

    /// The single field a row label is made of (`display: "{name}"`, or the
    /// first field by default), if any: redundant next to the label.
    pub fn label_field<'a>(&'a self, table: &str) -> Option<&'a str> {
        match &self.tables[table].label_expr {
            Expr::Format(parts) => match parts.as_slice() {
                [crate::expr::Part::Ref(f)] => self.tables[table].fields.get_key_value(f).map(|(k, _)| k.as_str()),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// Name of the SQLite table storing `table`.
    pub fn sql(&self, table: &str) -> String {
        format!("{}_{table}", self.name)
    }

    /// Names, and references between tables (parents, relation targets):
    /// checked before anything relies on them.
    fn check_structure(&self) -> Result<()> {
        if let Some(c) = &self.color
            && !valid_color(c)
        {
            bail!("color '{c}' must be #hex or one of {}", PALETTE.join(", "));
        }
        if self.tables.is_empty() {
            bail!("no tables defined");
        }
        for (name, table) in &self.tables {
            check_ident("table", name)?;
            if table.fields.is_empty() {
                bail!("table '{name}' has no fields");
            }
            if let Some(parent) = &table.parent
                && !self.tables.contains_key(parent)
            {
                bail!("table '{name}': unknown parent table '{parent}'");
            }
            for (field, f) in &table.fields {
                let ctx = || format!("table '{name}': field '{field}'");
                check_ident("field", field)?;
                if let Some((_, why)) = RESERVED.iter().find(|(n, _)| n == field) {
                    bail!("{}: this name is reserved ({why}); rename the field", ctx());
                }
                match (f.kind, &f.table) {
                    (FieldType::Relation, None) => bail!("{}: a relation needs a 'table'", ctx()),
                    (FieldType::Relation, Some(t)) if !self.tables.contains_key(t) => {
                        bail!("{}: refers to unknown table '{t}'", ctx())
                    }
                    (FieldType::Relation, _) => {}
                    (_, Some(_)) => bail!("{}: 'table' is only for relation fields", ctx()),
                    (_, None) if f.reverse.is_some() => bail!("{}: 'reverse' is only for relation fields", ctx()),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Everything else, once lookups, counts and sums are resolved.
    fn validate(&self) -> Result<()> {
        for (name, table) in &self.tables {
            for (field, f) in &table.fields {
                self.validate_field(f).with_context(|| format!("table '{name}': field '{field}'"))?;
            }
        }
        for (vname, view) in &self.views {
            check_ident("view", vname)?;
            self.validate_view(view).with_context(|| format!("view '{vname}'"))?;
        }
        Ok(())
    }

    fn validate_field(&self, f: &Field) -> Result<()> {
        if f.decimals.is_some() && !(f.is_computed() && f.kind == FieldType::Number) {
            bail!("'decimals' is only for computed numbers");
        }
        match (f.kind, &f.values) {
            (FieldType::Enum, None) => bail!("an enum needs 'values'"),
            (FieldType::Enum, Some(_)) => {
                let opts = f.options();
                if opts.is_empty() {
                    bail!("an enum needs at least one value");
                }
                for (i, o) in opts.iter().enumerate() {
                    if o.value.is_empty() || opts[..i].iter().any(|p| p.value == o.value) {
                        bail!("empty or duplicate value '{}'", o.value);
                    }
                    if !valid_color(o.color) {
                        bail!("color '{}' must be #hex or one of {}", o.color, PALETTE.join(", "));
                    }
                }
            }
            (_, Some(_)) => bail!("'values' is only for enum fields"),
            _ => {}
        }
        Ok(())
    }

    fn validate_view(&self, view: &View) -> Result<()> {
        let check_fields = |table: &str, list: &[String]| -> Result<()> {
            for f in list {
                if !self.tables[table].fields.contains_key(f) {
                    bail!("unknown field '{f}' in table '{table}'");
                }
            }
            Ok(())
        };
        match &view.kind {
            ViewKind::Columns { path, fields } | ViewKind::Tree { path, fields, .. } => {
                let steps = self.resolve_path(path)?;
                for (table, list) in fields {
                    if !steps.iter().any(|s| &s.table == table) {
                        bail!("fields given for '{table}', which is not in the path");
                    }
                    check_fields(table, list)?;
                }
            }
            ViewKind::List { table, .. }
            | ViewKind::Split { table, .. }
            | ViewKind::Board { table, .. }
            | ViewKind::Checklist { table, .. }
                if !self.tables.contains_key(table) =>
            {
                bail!("unknown table '{table}'");
            }
            ViewKind::Board { table, column, fields, rows } => {
                check_fields(table, fields)?;
                rows.validate(self, table)?;
                let f = self.tables[table].fields.get(column);
                if !f.is_some_and(|f| f.kind == FieldType::Enum && !f.is_computed()) {
                    bail!("'column' must be a stored enum field of '{table}'");
                }
                if rows.group.is_some() {
                    bail!("a board is already grouped by its 'column'");
                }
            }
            ViewKind::Split { table, fields, rows } => {
                check_fields(table, fields)?;
                rows.validate(self, table)?;
            }
            ViewKind::Checklist { table, field, fields, rows } => {
                check_fields(table, fields)?;
                rows.validate(self, table)?;
                let f = self.tables[table].fields.get(field);
                if !f.is_some_and(|f| f.kind == FieldType::Bool && !f.is_computed()) {
                    bail!("'field' must be a stored bool field of '{table}' (type: bool)");
                }
            }
            ViewKind::List { table, columns, rows } => {
                rows.validate(self, table)?;
                let t = &self.tables[table];
                for c in columns.iter().flatten() {
                    let keyword = c == "display" || (c == "parent" && t.parent.is_some());
                    if !t.fields.contains_key(c) && c != "id" && !keyword {
                        bail!("unknown field '{c}' in table '{table}' (columns also take 'display' and 'parent')");
                    }
                }
            }
        }
        Ok(())
    }

    /// Resolves a view path. Each step is `table` (linked to the previous step
    /// by `parent`, or by its only relation field to it) or `table.field`
    /// (linked by that relation field).
    pub fn resolve_path(&self, path: &[String]) -> Result<Vec<Step>> {
        if path.is_empty() {
            bail!("empty path");
        }
        let mut steps: Vec<Step> = vec![];
        for raw in path {
            let (table, field) = match raw.split_once('.') {
                Some((t, f)) => (t, Some(f)),
                None => (raw.as_str(), None),
            };
            let Some(t) = self.tables.get(table) else { bail!("unknown table '{table}'") };
            let link = match (steps.last(), field) {
                (None, None) => None,
                (None, Some(_)) => bail!("'{raw}': the first step cannot have a link field"),
                (Some(prev), Some(f)) => {
                    let ok = t.fields.get(f).and_then(|d| d.table.as_deref()) == Some(prev.table.as_str());
                    if !ok {
                        bail!("'{raw}': '{f}' is not a relation from '{table}' to '{}'", prev.table);
                    }
                    Some(f.to_string())
                }
                (Some(prev), None) => {
                    if t.parent.as_deref() == Some(prev.table.as_str()) {
                        Some("parent_id".to_string())
                    } else {
                        let rels: Vec<_> = t.relations_to(&prev.table).collect();
                        match rels.as_slice() {
                            [one] => Some(one.to_string()),
                            [] => bail!("'{table}' is neither a child of nor related to '{}'", prev.table),
                            _ => bail!("'{table}' has several relations to '{}': write '{table}.<field>'", prev.table),
                        }
                    }
                }
            };
            steps.push(Step { table: table.to_string(), link });
        }
        Ok(steps)
    }

    /// Column through which the last step of a path continues recursively, if any:
    /// the link of a step that points to its own table, or `parent_id` of a recursive table.
    pub fn recursion(&self, steps: &[Step]) -> Option<String> {
        let last = steps.last()?;
        if steps.len() >= 2 && steps[steps.len() - 2].table == last.table {
            return last.link.clone();
        }
        self.tables[&last.table].is_recursive(&last.table).then(|| "parent_id".to_string())
    }

    /// Name of the parent of `table` rows (`parent.label`, or the parent table label).
    pub fn parent_label<'a>(&'a self, table: &'a str) -> &'a str {
        let t = &self.tables[table];
        match (&t.parent_label, &t.parent) {
            (Some(l), _) => l,
            (None, Some(p)) => self.table_label(p),
            (None, None) => "",
        }
    }

    /// Name of the rows of `table` linked to a record through `col`
    /// (`parent_id` or a relation field), seen from that record:
    /// `(title, Some(via))` when no explicit name is configured for a relation.
    pub fn link_label(&self, table: &str, col: &str) -> (String, Option<String>) {
        let t = &self.tables[table];
        if col == "parent_id" {
            let l = t.children_label.as_deref().unwrap_or(self.table_label(table));
            return (l.to_string(), None);
        }
        let f = &t.fields[col];
        match &f.reverse {
            Some(r) => (r.clone(), None),
            None => (self.table_label(table).to_string(), Some(f.label_or(col).to_string())),
        }
    }

    pub fn table_label<'a>(&'a self, name: &'a str) -> &'a str {
        self.tables[name].label.as_deref().unwrap_or(name)
    }

    /// `(table, field)` pairs of relation fields pointing to `name`.
    pub fn relations_to<'a>(&'a self, name: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
        self.tables.iter().flat_map(move |(tn, t)| t.relations_to(name).map(move |f| (tn.as_str(), f)))
    }

    /// Every `(table, field)` relation of the app.
    pub fn relations_to_all(&self) -> impl Iterator<Item = (&str, &str)> + '_ {
        self.tables.iter().flat_map(|(tn, t)| {
            t.fields.iter().filter(|(_, d)| d.table.is_some()).map(move |(f, _)| (tn.as_str(), f.as_str()))
        })
    }

    /// Tables whose parent is `name`.
    pub fn children_of<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.tables.iter().filter(move |(_, t)| t.parent.as_deref() == Some(name)).map(|(n, _)| n.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    /// Loads `tables` (and `views`) of a one-app config.
    fn load(tables: &str, views: &str) -> Result<Config, String> {
        let yaml = format!("database: x\napps:\n  a:\n    tables:\n{tables}\n    views:\n{views}\n");
        let mut cfg: Config = serde_yaml::from_str(&yaml).map_err(|e| e.to_string())?;
        cfg.finish_load().map(|_| cfg).map_err(|e| format!("{e:#}"))
    }

    fn err(tables: &str, views: &str) -> String {
        match load(tables, views) {
            Ok(_) => panic!("expected an error for:\n{tables}\n{views}"),
            Err(e) => e,
        }
    }

    const BASE: &str = "      site: { fields: { name: string, city: string } }\n      event:\n        parent: site\n        fields: { title: string, n: number }";

    #[test]
    fn valid_config_loads() {
        let views = "      v: { type: columns, path: [site, event], fields: { event: [title] } }\n      l: { type: list, table: event, columns: [display, parent, n], sort: n, group: title, filter: { n: { not: 0 } } }";
        assert!(load(BASE, views).is_ok());
    }

    #[test]
    fn errors_name_the_problem() {
        let cases: &[(&str, &str, &str)] = &[
            ("      t: { parent: nope, fields: { x: string } }", "", "unknown parent table 'nope'"),
            ("      t: { fields: { r: { type: relation, table: nope } } }", "", "refers to unknown table 'nope'"),
            ("      t: { fields: { r: relation } }", "", "a relation needs a 'table'"),
            ("      t: { fields: { id: string } }", "", "reserved"),
            ("      t: { fields: { 'a b': string } }", "", "invalid field name"),
            ("      t: { fields: { s: enum } }", "", "an enum needs 'values'"),
            ("      t: { fields: { s: { type: enum, values: [a, a] } } }", "", "duplicate value 'a'"),
            ("      t: { fields: { s: { type: enum, values: [{ value: a, color: mauve }] } } }", "", "color 'mauve'"),
            ("      t: { fields: { s: { type: string, values: [a] } } }", "", "'values' is only for enum fields"),
            (
                "      t: { fields: { x: string, c: { type: number, compute: \"x * 2\" } } }",
                "",
                "in 'mul': expected a number, got text ($x)",
            ),
            ("      t: { fields: { x: string, c: { compute: { add: [$x, 1] } } } }", "", "takes numbers, or a date"),
            ("      t: { fields: { today: date } }", "", "reserved ($today is the current date"),
            ("      t: { fields: { x: string, c: { compute: { eq: [$x, $me] } } } }", "", "'$me' needs 'me:"),
            ("      t: { fields: { r: { type: relation, table: t }, c: { compute: $r } } }", "", "cannot be a link"),
            (
                "      t: { fields: { n: number, c: { type: date, compute: { add: [$n, 1] } } } }",
                "",
                "declared as date",
            ),
            (
                "      t: { fields: { b: string } }",
                "      v: { type: checklist, table: t, field: b }",
                "must be a stored bool field",
            ),
            (
                "      t: { fields: { d: date, b: { compute: { empty: $d } } } }",
                "      v: { type: checklist, table: t, field: b }",
                "must be a stored bool field",
            ),
            ("      t: { fields: { b: { type: bool, default: maybe } } }", "", "'maybe' is not a condition"),
            ("      t: { fields: { x: string, y: { type: string, default: $x } } }", "", "cannot read $x"),
            ("      t: { fields: { y: { type: string, default: { format: \"#{id}\" } } } }", "", "cannot read {id}"),
            (
                "      t: { fields: { s: { type: enum, values: [a, b], default: c } } }",
                "",
                "'c' is not one of the values",
            ),
            ("      t: { fields: { n: { type: number, default: $today } } }", "", "expected a number, got a date"),
            ("      t: { fields: { d: { type: date, default: 2026-13-01 } } }", "", "not a date"),
            ("      t: { fields: { u: { type: url, default: \"javascript:x\" } } }", "", "only http and https"),
            ("      t: { fields: { n: number, c: { compute: $n, default: 1 } } }", "", "has no default"),
            ("      t: { fields: { d: date, c: { compute: { lt: [$d, 3] } } } }", "", "'3' is not a date"),
            (BASE, "      v: { type: list, table: event, filter: $n }", "expected a condition"),
            (BASE, "      v: { type: list, table: event, filter: { n: { lt: x } } }", "'x' is not a number"),
            ("      t: { fields: { x: string, c: { compute: { year: $x } } } }", "", "takes a date or a datetime"),
            ("      t: { fields: { c: { compute: { month: 2026-02-30 } } } }", "", "not a date"),
            (
                "      t: { fields: { s: { type: enum, values: [todo, done] } } }",
                "      v: { type: board, table: t, column: s, filter: { s: dnoe } }",
                "'dnoe' is not one of the values (todo, done)",
            ),
            ("      t: { fields: { x: string, c: { compute: \"{nope}\" } } }", "", "unknown field 'nope'"),
            ("      t: { fields: { x: string, c: { lookup: parent.x } } }", "", "has no parent"),
            ("      t: { fields: { x: string, c: { count: x } } }", "", "unknown table 'x'"),
            ("      t: { fields: { x: { summ: 1 } } }", "", "unknown field `summ`"),
            ("      t: { display: \"{nope}\", fields: { x: string } }", "", "display"),
            (BASE, "      v: { type: columns, path: [event, site] }", "neither a child of nor related to"),
            (BASE, "      v: { type: list, table: event, sort: nope }", "unknown field 'nope'"),
            (BASE, "      v: { type: list, table: site, columns: [parent] }", "columns also take"),
            (BASE, "      v: { type: columns, path: [site], fields: { event: [title] } }", "not in the path"),
            (BASE, "      v: { type: split, table: event, filter: { count(nope): 0 } }", "unknown table 'nope'"),
        ];
        for (tables, views, want) in cases {
            let e = err(tables, views);
            assert!(e.contains(want), "for:\n{tables}\n{views}\nwant '{want}' in: {e}");
        }
    }

    #[test]
    fn a_field_named_like_a_keyword_is_a_field() {
        // `{ count: 3 }` filters on the field `count`; `year`, `month`, `day` too.
        let tables = "      t: { fields: { count: number, year: number, d: date } }";
        let views = "      a: { type: list, table: t, filter: { count: 3 } }\n      b: { type: list, table: t, filter: { year: 2026 } }";
        assert!(load(tables, views).is_ok());
        let views = "      c: { type: list, table: t, filter: { eq: [{ year: $d }, $year] } }";
        assert!(load(tables, views).is_ok());
    }

    #[test]
    fn cycles_are_refused() {
        let e = err("      t:\n        parent: t\n        fields: { x: string, y: { lookup: parent.y } }", "");
        assert!(e.contains("cycle"), "{e}");
    }
}
