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
    /// How long login sessions last.
    #[serde(default)]
    pub sessions: SessionConfig,
    /// Variables of every app (`name: value`), read with `{name}`.
    #[serde(default)]
    pub variables: IndexMap<String, serde_yaml::Value>,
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
    /// The row of the logged-in user, for `{me}`: `<table>.<field>`, the
    /// row of `table` whose `field` holds the account name.
    pub me: Option<String>,
    /// `me`, resolved: (table, field).
    #[serde(skip)]
    pub me_link: Option<(String, String)>,
    /// Variables of this app (added to, or replacing, the project's).
    #[serde(default)]
    pub variables: IndexMap<String, serde_yaml::Value>,
    /// Every variable of the app, parsed and checked (filled at load).
    #[serde(skip)]
    pub vars: IndexMap<String, Expr>,
    /// (table, reverse link name) → (table holding the link, its column)
    /// (filled at load).
    #[serde(skip)]
    pub reverses: std::collections::HashMap<(String, String), (String, String)>,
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

/// Login sessions end after `idle` without a page opened (each page starts
/// it again), and at the latest `max` after the login.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConfig {
    #[serde(default = "default_idle")]
    pub idle: Span,
    #[serde(default = "default_max")]
    pub max: Span,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self { idle: default_idle(), max: default_max() }
    }
}

fn default_idle() -> Span {
    Span(std::time::Duration::from_secs(48 * 3600))
}
fn default_max() -> Span {
    Span(std::time::Duration::from_secs(30 * 24 * 3600))
}

/// A duration written with its unit: `90m`, `48h`, `30d` (or seconds, `s`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span(pub std::time::Duration);

impl std::str::FromStr for Span {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let err = || format!("invalid duration '{s}': write a whole number and a unit, e.g. 90m, 48h or 30d");
        let s = s.trim();
        let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
        let n: u64 = n.parse().map_err(|_| err())?;
        let secs = match unit.trim() {
            "s" => 1,
            "m" => 60,
            "h" => 3600,
            "d" => 24 * 3600,
            _ => return Err(err()),
        };
        n.checked_mul(secs).filter(|&t| t > 0).map(|t| Span(std::time::Duration::from_secs(t))).ok_or_else(err)
    }
}

impl<'de> Deserialize<'de> for Span {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(serde::de::Error::custom)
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
    /// Links to rows of other tables (or this one): `name: { to: table, … }`.
    #[serde(default)]
    pub links: IndexMap<String, Link>,
    /// The table of the owner link, if any (filled at load).
    #[serde(skip)]
    pub parent: Option<String>,
    /// The owner link's name (filled at load); it is stored in `parent_id`.
    #[serde(skip)]
    pub owner: Option<String>,
    /// Name of the owner link, seen from a row (e.g. "Parent").
    #[serde(skip)]
    pub parent_label: Option<String>,
    /// Name of the rows of this table under their owner (e.g. "Children").
    #[serde(skip)]
    pub children_label: Option<String>,
    /// The fields (and links) that identify a row, unique together: `key:
    /// name` or `key: [project, number]`. Imports find rows by it, and
    /// imported files refer to rows by it. Empty when not set.
    #[serde(default, deserialize_with = "one_or_many")]
    pub key: Vec<String>,
    /// Label of a row: a text ("{first_name} {last_name}") or a calculation.
    /// Defaults to the key's fields, or the first field.
    pub display: Option<serde_yaml::Value>,
    /// `display`, parsed and checked (filled at load).
    #[serde(skip)]
    pub label_expr: Expr,
    #[serde(default, deserialize_with = "deserialize_fields")]
    pub fields: IndexMap<String, Field>,
}

/// A link: each row of the table points to (at most) one row of `to`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub to: String,
    /// Name of the link seen from `to` (its rows lead to several of ours):
    /// for `count`, `sum`… and view paths. Defaults to this table's name.
    pub reverse: Option<String>,
    pub label: Option<String>,
    /// Name of our rows on a record of `to` (e.g. "Assigned issues").
    pub reverse_label: Option<String>,
    #[serde(default)]
    pub required: bool,
    /// Composition: our rows belong to their `to` row (required unless `to`
    /// is this table, deleted with it, created from it, shown under it).
    #[serde(default)]
    pub owner: bool,
    /// Linked row of a new row: `"{me}"`, or an id.
    pub default: Option<serde_yaml::Value>,
}

impl Table {
    pub fn is_recursive(&self, name: &str) -> bool {
        self.parent.as_deref() == Some(name)
    }

    /// The SQL column of a key part: the owner link is stored in `parent_id`.
    pub fn key_column(&self, part: &str) -> String {
        if self.owner.as_deref() == Some(part) { "parent_id".into() } else { format!("\"{part}\"") }
    }

    /// The table a key part leads to, if it is a link (or the owner link).
    pub fn key_target(&self, part: &str) -> Option<&str> {
        if self.owner.as_deref() == Some(part) {
            self.parent.as_deref()
        } else {
            self.fields.get(part).and_then(|f| f.table.as_deref())
        }
    }

    /// A field, or the owner link: what views can show, sort and group on.
    pub fn has_name(&self, name: &str) -> bool {
        self.fields.contains_key(name) || self.owner.as_deref() == Some(name)
    }
}

/// Fields of a table: each is either `name: type` or a mapping of options
/// (`type`, `label`…) and, for a computed field, its calculation (`sum`,
/// `if`…). Hand-written so that a mistake reports the real problem with the
/// field's name.
fn deserialize_fields<'de, D: serde::Deserializer<'de>>(d: D) -> Result<IndexMap<String, Field>, D::Error> {
    use serde::de::Error;
    use serde_yaml::Value as Y;
    let raw = IndexMap::<String, Y>::deserialize(d)?;
    raw.into_iter()
        .map(|(name, v)| {
            let field = match v {
                Y::String(_) => {
                    FieldType::deserialize(v).map(|kind| Field { declared: Some(kind), kind, ..Field::default() })
                }
                Y::Mapping(m) => {
                    // Options for serde, the calculation apart.
                    let (calc, opts): (serde_yaml::Mapping, serde_yaml::Mapping) =
                        m.into_iter().partition(|(k, _)| k.as_str().is_some_and(crate::expr::is_calc_key));
                    Field::deserialize(Y::Mapping(opts))
                        .map(|f| Field { calc: (!calc.is_empty()).then_some(calc), ..f })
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
    /// Target table of a link (links are fields inside, filled at load).
    #[serde(skip)]
    pub table: Option<String>,
    /// Name of the rows pointing to a record through this link, shown on
    /// that record (a link's `reverse_label`).
    #[serde(skip)]
    pub reverse: Option<String>,
    /// Allowed values of an `enum` field.
    pub values: Option<Vec<EnumValue>>,
    /// Decimals shown for a number (also rounds a computed one).
    pub decimals: Option<u32>,
    /// How the value is shown in the pages: a text where `{value}` is the
    /// value (`"{value} €"`); `{{` and `}}` are literal braces. Display
    /// only: sorting, filters, calculations, forms and the API use the value.
    pub display: Option<String>,
    /// The text of a `url` field's link, computed for each row (`"{name}"`,
    /// `Documentation`, a calculation); the link itself when empty.
    pub text: Option<serde_yaml::Value>,
    /// `text`, parsed and checked (filled at load).
    #[serde(skip)]
    pub text_expr: Option<Expr>,
    /// Value proposed for a new row (stored fields): a value or a
    /// calculation without fields (`{ add: [today, 14] }`, `"{me}"`).
    pub default: Option<serde_yaml::Value>,
    /// `default`, parsed and checked (filled at load).
    #[serde(skip)]
    pub default_expr: Option<Expr>,
    /// The calculation of a computed field (`sum`, `if`…), as written.
    #[serde(skip)]
    pub calc: Option<serde_yaml::Mapping>,
    /// The expression of a computed field, parsed and checked (filled at load).
    #[serde(skip)]
    pub expr: Option<Expr>,
}

impl Field {
    /// The field's label, or its name.
    pub fn label_or<'a>(&'a self, name: &'a str) -> &'a str {
        self.label.as_deref().unwrap_or(name)
    }

    /// Computed: not stored, not in forms.
    pub fn is_computed(&self) -> bool {
        self.calc.is_some()
    }

    /// The text shown for a value: numbers with their `decimals`, then the
    /// `display` template. `text` is the value as text (empty: nothing shown).
    pub fn shown(&self, text: &str) -> String {
        if text.is_empty() {
            return String::new();
        }
        let text = match (self.kind, self.decimals, text.parse::<f64>()) {
            (FieldType::Number, Some(d), Ok(x)) => format!("{x:.*}", d as usize),
            _ => text.to_string(),
        };
        match &self.display {
            Some(t) => display_template(t, &text).unwrap_or(text),
            None => text,
        }
    }
}

/// A name for people: `due_date` → "Due date", `nb-events` → "Nb events".
pub fn humanize(name: &str) -> String {
    let words = name.replace(['_', '-'], " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => words,
    }
}

/// `template` with `{value}` replaced by `value`; `{{` and `}}` are literal
/// braces. An error names anything else between braces.
pub fn display_template(template: &str, value: &str) -> Result<String> {
    let mut out = String::new();
    let mut rest = template;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("{{") {
            out.push('{');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("}}") {
            out.push('}');
            rest = r;
        } else if let Some(r) = rest.strip_prefix('{') {
            let Some(end) = r.find('}') else { bail!("unclosed '{{' (write {{{{ for a literal brace)") };
            if r[..end].trim() != "value" {
                bail!("'{{{}}}': a field's display only reads {{value}} (the field's value)", &r[..end]);
            }
            out.push_str(value);
            rest = &r[end + 1..];
        } else if rest.starts_with('}') {
            bail!("unexpected '}}' (write }}}} for a literal brace)");
        } else {
            let c = rest.chars().next().unwrap();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    Ok(out)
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
        /// A row of totals under the table: column → `sum`, `count`, `mean`,
        /// `min`, `max`, or a list of them.
        #[serde(default)]
        totals: IndexMap<String, Totals>,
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
        /// Totals in each column's head: field → `sum`… (like a list's).
        #[serde(default)]
        totals: IndexMap<String, Totals>,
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

/// A total under a column of a `list`, over the rows shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Total {
    /// Non-empty values (rows, for `display`).
    Count,
    /// Different non-empty values.
    Distinct,
    Sum,
    /// Also `average`, `avg`.
    Mean,
    Min,
    Max,
}

impl Total {
    /// Its name in the pages.
    pub fn label(self) -> &'static str {
        match self {
            Total::Count => "Count",
            Total::Distinct => "Distinct",
            Total::Sum => "Total",
            Total::Mean => "Average",
            Total::Min => "Min",
            Total::Max => "Max",
        }
    }

    /// Its name in the config.
    pub fn keyword(self) -> &'static str {
        match self {
            Total::Count => "count",
            Total::Distinct => "distinct",
            Total::Sum => "sum",
            Total::Mean => "mean",
            Total::Min => "min",
            Total::Max => "max",
        }
    }
}

/// The totals of one column: `sum`, or `[sum, mean]`.
#[derive(Debug)]
pub struct Totals(Vec<Total>);

impl Totals {
    pub fn list(&self) -> &[Total] {
        &self.0
    }
}

impl<'de> Deserialize<'de> for Totals {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let one = |v: &serde_yaml::Value| -> Result<Total, D::Error> {
            Ok(match v.as_str().unwrap_or_default() {
                "count" => Total::Count,
                "distinct" => Total::Distinct,
                "sum" => Total::Sum,
                "mean" | "average" | "avg" => Total::Mean,
                "min" => Total::Min,
                "max" => Total::Max,
                _ => {
                    let v = serde_yaml::to_string(v).unwrap_or_default();
                    return Err(D::Error::custom(format!(
                        "unknown total '{}' (count, distinct, sum, mean, min or max)",
                        v.trim()
                    )));
                }
            })
        };
        match serde_yaml::Value::deserialize(d)? {
            serde_yaml::Value::Sequence(l) => l.iter().map(one).collect::<Result<_, _>>().map(Totals),
            v => Ok(Totals(vec![one(&v)?])),
        }
    }
}

/// Totals fit the type of their column: `count` and `distinct` any,
/// `sum` and `mean` numbers, `min` and `max` numbers, dates and datetimes.
fn check_totals(t: &Table, totals: &IndexMap<String, Totals>) -> Result<()> {
    for (name, list) in totals {
        let kind = t.fields.get(name).map(|f| f.kind);
        for total in list.list() {
            let ok = match total {
                Total::Count | Total::Distinct => true,
                Total::Sum | Total::Mean => kind == Some(FieldType::Number),
                Total::Min | Total::Max => {
                    matches!(kind, Some(FieldType::Number | FieldType::Date | FieldType::Datetime))
                }
            };
            if !ok {
                let needs = match total {
                    Total::Sum | Total::Mean => "a number field",
                    _ => "a number, date or datetime field",
                };
                bail!(
                    "totals: '{}' needs {needs}, '{name}' is not one (count and distinct work on any column)",
                    total.keyword()
                );
            }
        }
    }
    Ok(())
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
            if !t.has_name(f) && f != "id" {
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

/// Maximum chain of computed fields using each other (each one is an inlined
/// expression or a nested subquery).
pub const MAX_DEPTH: usize = 10;

/// Maximum links followed by a name (`a.b.c.d.e.field`).
pub const MAX_LINKS: usize = 5;

/// Names a field or a link cannot have, and why: columns used internally,
/// form fields of the web UI, keys of conditions.
pub const RESERVED: &[(&str, &str)] = &[
    ("id", "every row has an id: {id}"),
    ("parent_id", "the owner link is stored there"),
    ("_parent", "used by the forms"),
    ("_return", "used by the forms"),
    ("display", "{display} is the label of the row"),
    ("or", "a key of conditions"),
    ("not", "a key of conditions"),
];

/// Why `name` cannot name a field or a link, if so.
/// A name or a list of names: `key: name` or `key: [a, b]`.
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(
        match OneOrMany::deserialize(d)
            .map_err(|_| serde::de::Error::custom("write key: <field> or key: [<field>, …]"))?
        {
            OneOrMany::One(s) => vec![s],
            OneOrMany::Many(v) => v,
        },
    )
}

fn reserved(name: &str) -> Option<String> {
    if let Some((_, why)) = RESERVED.iter().find(|(n, _)| *n == name) {
        return Some(why.to_string());
    }
    crate::expr::BUILTINS.iter().find(|(n, _)| *n == name).map(|(_, what)| format!("{{{name}}} is {what}"))
}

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
        if cfg.sessions.idle.0 > cfg.sessions.max.0 {
            bail!("sessions: 'idle' is longer than 'max'");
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
        let project_vars = cfg.variables.clone();
        for (name, app) in cfg.apps.iter_mut() {
            check_ident("app", name)?;
            app.name = name.clone();
            app.base = format!("/a/{name}");
            for t in app.tables.values_mut() {
                for f in t.fields.values_mut() {
                    f.kind = f.declared.unwrap_or_default();
                }
            }
            app.resolve_links().with_context(|| format!("app '{name}'"))?;
            app.check_structure().with_context(|| format!("app '{name}'"))?;
            app.resolve_keys().with_context(|| format!("app '{name}'"))?;
            app.parse_exprs(&project_vars).with_context(|| format!("app '{name}'"))?;
            app.check_exprs().with_context(|| format!("app '{name}'"))?;
            app.validate().with_context(|| format!("app '{name}'"))?;
            app.fill_labels();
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

/// Whether `e` reads one of `names` (as the first part of a name).
fn uses_any(e: &Expr, names: &IndexMap<String, Expr>) -> bool {
    use crate::expr::Part;
    match e {
        Expr::Ref(p) => names.contains_key(p.split('.').next().unwrap_or(p)),
        Expr::List(items) | Expr::Call(_, items) => items.iter().any(|i| uses_any(i, names)),
        Expr::Format(parts) => parts.iter().any(|p| matches!(p, Part::Expr(x) if uses_any(x, names))),
        Expr::Agg(a) => a.value.iter().chain(a.filter.iter()).any(|x| uses_any(x, names)),
        _ => false,
    }
}

impl App {
    /// Turns `links` into the inner model: the owner link becomes the
    /// table's parent (stored in `parent_id`), the others relation fields
    /// (stored in a column of their name); records every reverse name.
    fn resolve_links(&mut self) -> Result<()> {
        let names: Vec<String> = self.tables.keys().cloned().collect();
        for tname in &names {
            let links = std::mem::take(&mut self.tables[tname].links);
            for (lname, l) in &links {
                let ctx = || format!("table '{tname}': link '{lname}'");
                check_ident("link", lname).with_context(ctx)?;
                if let Some(why) = reserved(lname) {
                    bail!("{}: this name is reserved ({why}); rename it", ctx());
                }
                if !self.tables.contains_key(&l.to) {
                    bail!("{}: unknown table '{}'", ctx(), l.to);
                }
                let t = &mut self.tables[tname];
                if t.fields.contains_key(lname) {
                    bail!("{}: a field has the same name", ctx());
                }
                if l.owner {
                    if let Some(o) = &t.owner {
                        bail!("{}: a table has one owner link at most ('{o}' is one)", ctx());
                    }
                    if l.default.is_some() || l.required {
                        bail!(
                            "{}: an owner link is set by its context and always required (unless it leads to this table)",
                            ctx()
                        );
                    }
                    t.parent = Some(l.to.clone());
                    t.owner = Some(lname.clone());
                    t.parent_label = l.label.clone();
                    t.children_label = l.reverse_label.clone();
                } else {
                    let f = Field {
                        declared: Some(FieldType::Relation),
                        kind: FieldType::Relation,
                        label: l.label.clone(),
                        required: l.required,
                        table: Some(l.to.clone()),
                        reverse: l.reverse_label.clone(),
                        default: l.default.clone(),
                        ..Field::default()
                    };
                    t.fields.insert(lname.clone(), f);
                }
                let rname = l.reverse.clone().unwrap_or_else(|| tname.clone());
                check_ident("reverse link", &rname).with_context(ctx)?;
                let col = if l.owner { "parent_id".to_string() } else { lname.clone() };
                if let Some((other, _)) = self.reverses.insert((l.to.clone(), rname.clone()), (tname.clone(), col)) {
                    bail!(
                        "{}: seen from '{}', it would be named '{rname}', like a link from '{other}': name it with `reverse`",
                        ctx(),
                        l.to
                    );
                }
            }
            self.tables[tname].links = links;
        }
        for ((target, rname), (from, _)) in &self.reverses {
            let t = &self.tables[target];
            if t.fields.contains_key(rname) || t.owner.as_deref() == Some(rname) {
                bail!(
                    "table '{target}': '{rname}' is both one of its fields or links and the name of the link from '{from}' \
                     seen from it: rename one (`reverse` on the link)"
                );
            }
        }
        Ok(())
    }

    /// Parses the variables (the project's, then the app's), the
    /// calculations of computed fields, defaults, labels and `me`;
    /// variables are replaced by their values in every expression.
    fn parse_exprs(&mut self, project_vars: &IndexMap<String, serde_yaml::Value>) -> Result<()> {
        use crate::expr::{self, Part};
        if let Some(me) = &self.me {
            let (t, f) = me.split_once('.').ok_or_else(|| anyhow!("me: write '<table>.<field>'"))?;
            let ok = self
                .tables
                .get(t)
                .and_then(|tt| tt.fields.get(f))
                .is_some_and(|d| d.kind == FieldType::String && !d.is_computed());
            if !ok {
                bail!("me: '{me}' must be a stored text field (the account name of each row)");
            }
            self.me_link = Some((t.to_string(), f.to_string()));
        }
        // Variables: names checked, then resolved in dependency order.
        let mut raw: IndexMap<String, serde_yaml::Value> = project_vars.clone();
        raw.extend(self.variables.iter().map(|(k, v)| (k.clone(), v.clone())));
        let mut pending: IndexMap<String, Expr> = IndexMap::new();
        for (name, v) in &raw {
            let ctx = || format!("variable '{name}'");
            check_ident("variable", name).with_context(ctx)?;
            if expr::BUILTINS.iter().any(|(b, _)| b == name) {
                bail!("{}: '{name}' is a built-in variable", ctx());
            }
            for (tname, t) in &self.tables {
                let reverse = self.reverses.contains_key(&(tname.clone(), name.clone()));
                if t.fields.contains_key(name) || t.owner.as_deref() == Some(name) || reverse {
                    bail!("{}: table '{tname}' has a field or link with this name: rename one", ctx());
                }
            }
            pending.insert(name.clone(), expr::parse_value(v).with_context(ctx)?);
        }
        let mut vars: IndexMap<String, Expr> = IndexMap::new();
        while !pending.is_empty() {
            let ready: Vec<String> =
                pending.iter().filter(|(_, e)| !uses_any(e, &pending)).map(|(n, _)| n.clone()).collect();
            if ready.is_empty() {
                let names: Vec<&str> = pending.keys().map(String::as_str).collect();
                bail!("variables use each other in a cycle: {}", names.join(", "));
            }
            for n in ready {
                let mut e = pending.shift_remove(&n).unwrap();
                expr::inline_vars(&mut e, &vars).with_context(|| format!("variable '{n}'"))?;
                vars.insert(n, e);
            }
        }
        // Keep the declaration order.
        self.vars = raw.keys().filter_map(|k| vars.get(k).map(|e| (k.clone(), e.clone()))).collect();
        let vars = self.vars.clone();
        for (tname, t) in self.tables.iter_mut() {
            for (fname, f) in t.fields.iter_mut() {
                let ctx = || format!("table '{tname}': field '{fname}'");
                if let Some(d) = &f.default {
                    if f.is_computed() {
                        bail!("{}: a computed field has no default", ctx());
                    }
                    let mut e = expr::parse_value(d).with_context(|| format!("{}: default", ctx()))?;
                    expr::inline_vars(&mut e, &vars).with_context(|| format!("{}: default", ctx()))?;
                    f.default_expr = Some(e);
                } else if f.kind == FieldType::Bool && !f.is_computed() {
                    // A stored bool is never empty: no unless told otherwise.
                    f.default_expr = Some(Expr::Bool(false));
                }
                if let Some(text) = &f.text {
                    let mut e = expr::parse_value(text).with_context(|| format!("{}: text", ctx()))?;
                    expr::inline_vars(&mut e, &vars).with_context(|| format!("{}: text", ctx()))?;
                    f.text_expr = Some(e);
                }
                let Some(calc) = &f.calc else { continue };
                if f.required {
                    bail!("{}: a computed field cannot be required", ctx());
                }
                let mut e = expr::parse_calc(calc).with_context(ctx)?;
                expr::inline_vars(&mut e, &vars).with_context(ctx)?;
                f.expr = Some(e);
            }
            let mut label = match &t.display {
                Some(serde_yaml::Value::Mapping(m)) => expr::parse_calc(m),
                Some(d) => expr::parse_value(d),
                // The key's fields, or the first field (a link shows the
                // linked row's label), or the owner.
                // (Not a link to the table itself: its label would hold its own.)
                None if t.key.iter().any(|k| t.key_target(k) != Some(tname.as_str())) => {
                    let mut parts = vec![];
                    let shown = t.key.iter().filter(|k| t.key_target(k) != Some(tname.as_str()));
                    for (i, k) in shown.enumerate() {
                        if i > 0 {
                            parts.push(Part::Text(" · ".into()));
                        }
                        parts.push(Part::Expr(Expr::Ref(k.clone())));
                    }
                    Ok(Expr::Format(parts))
                }
                None => Ok(Expr::Format(
                    t.fields
                        .keys()
                        .next()
                        .or(t.owner.as_ref())
                        .map(|k| Part::Expr(Expr::Ref(k.clone())))
                        .into_iter()
                        .collect(),
                )),
            }
            .with_context(|| format!("table '{tname}': display"))?;
            expr::inline_vars(&mut label, &vars).with_context(|| format!("table '{tname}': display"))?;
            t.label_expr = label;
        }
        Ok(())
    }

    /// Type-checks every expression, then sets the type of computed fields
    /// (and the values of computed enums).
    fn check_exprs(&mut self) -> Result<()> {
        use crate::expr::{Checker, Part, Type};
        let mut fields = vec![];
        let mut defaults = vec![];
        let mut labels = vec![];
        let mut filters = vec![];
        let mut vars = vec![];
        let mut texts = vec![];
        {
            let mut checker = Checker::new(self);
            let any_table = self.tables.keys().next().cloned().unwrap_or_default();
            for (name, e) in &self.vars {
                let mut e = e.clone();
                checker.variable(&mut e, &any_table).with_context(|| format!("variable '{name}'"))?;
                vars.push((name.clone(), e));
            }
            for (tname, t) in &self.tables {
                for (fname, f) in &t.fields {
                    if let Some(d) = &f.default_expr {
                        let mut d = d.clone();
                        checker
                            .default_value(&mut d, tname, f)
                            .with_context(|| format!("table '{tname}': field '{fname}': default"))?;
                        defaults.push((tname.clone(), fname.clone(), d));
                    }
                    if let Some(e) = &f.text_expr {
                        let mut e = e.clone();
                        checker
                            .check(&mut e, tname)
                            .with_context(|| format!("table '{tname}': field '{fname}': text"))?;
                        texts.push((tname.clone(), fname.clone(), e));
                    }
                    if f.is_computed() {
                        let r = checker
                            .computed(tname, fname)
                            .with_context(|| format!("table '{tname}': field '{fname}'"))?;
                        fields.push((tname.clone(), fname.clone(), r));
                    }
                }
                let mut label = t.label_expr.clone();
                let uses_itself = matches!(&label, Expr::Format(p) if p.contains(&Part::Expr(Expr::Ref("display".into()))))
                    || label == Expr::Ref("display".into());
                if uses_itself {
                    bail!("table '{tname}': display cannot use itself ({{display}})");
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
        for (n, e) in vars {
            self.vars[&n] = e;
        }
        for (t, f, (ty, e)) in fields {
            let field = &mut self.tables[&t].fields[&f];
            field.kind = ty.field_type();
            if let Type::Enum(values) = ty {
                field.values = Some(values);
            }
            field.expr = Some(e);
        }
        for (t, f, e) in texts {
            let field = &mut self.tables[&t].fields[&f];
            if field.kind != FieldType::Url {
                bail!("table '{t}': field '{f}': 'text' is the text of a link, for a url field only");
            }
            field.text_expr = Some(e);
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

    /// The link named `name` seen from `table` (leading to several rows):
    /// (the table holding the link, its column).
    pub fn reverse_link(&self, table: &str, name: &str) -> Option<(String, String)> {
        self.reverses.get(&(table.to_string(), name.to_string())).cloned()
    }

    /// The names of the links seen from `table`, sorted.
    pub fn reverse_names(&self, table: &str) -> Vec<String> {
        let mut names: Vec<String> = self.reverses.keys().filter(|(t, _)| t == table).map(|(_, n)| n.clone()).collect();
        names.sort();
        names
    }

    /// The single field a row label is made of (`display: "{name}"`, or the
    /// first field by default), if any: redundant next to the label.
    pub fn label_field<'a>(&'a self, table: &str) -> Option<&'a str> {
        match &self.tables[table].label_expr {
            Expr::Ref(f) => self.tables[table].fields.get_key_value(f).map(|(k, _)| k.as_str()),
            Expr::Format(parts) => match parts.as_slice() {
                [crate::expr::Part::Expr(Expr::Ref(f))] => {
                    self.tables[table].fields.get_key_value(f).map(|(k, _)| k.as_str())
                }
                _ => None,
            },
            _ => None,
        }
    }

    pub fn title(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// Names for people where the config gives none: the app's title, and
    /// the labels of its tables, fields, links and views (`due_date` → "Due
    /// date"). Done last: checks and messages use the names.
    fn fill_labels(&mut self) {
        self.title.get_or_insert_with(|| humanize(&self.name));
        for (key, t) in self.tables.iter_mut() {
            t.label.get_or_insert_with(|| humanize(key));
            for (name, f) in t.fields.iter_mut() {
                f.label.get_or_insert_with(|| humanize(name));
            }
        }
        for (name, v) in self.views.iter_mut() {
            v.title.get_or_insert_with(|| humanize(name));
        }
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
            if table.fields.is_empty() && table.owner.is_none() {
                bail!("table '{name}' has no fields");
            }
            for (field, f) in &table.fields {
                let ctx = || format!("table '{name}': field '{field}'");
                check_ident("field", field)?;
                if let Some(why) = reserved(field) {
                    bail!("{}: this name is reserved ({why}); rename it", ctx());
                }
                if f.kind == FieldType::Relation && f.table.is_none() {
                    bail!("{}: links go in `links:` ({field}: {{ to: <table> }})", ctx());
                }
            }
        }
        Ok(())
    }

    /// Keys: stored fields or links of the table, each once; they become
    /// required (an empty value would escape the uniqueness).
    fn resolve_keys(&mut self) -> Result<()> {
        for (name, t) in self.tables.iter_mut() {
            let ctx = || format!("table '{name}': key");
            let mut seen = std::collections::HashSet::new();
            for part in &t.key {
                if !seen.insert(part) {
                    bail!("{}: '{part}' is named twice", ctx());
                }
                if t.owner.as_deref() == Some(part) {
                    continue;
                }
                match t.fields.get(part) {
                    None => bail!("{}: unknown field or link '{part}'", ctx()),
                    Some(f) if f.is_computed() => {
                        bail!("{}: '{part}' is computed; a key is made of stored fields and links", ctx())
                    }
                    Some(f) if f.declared == Some(FieldType::Bool) => {
                        bail!("{}: '{part}' is a yes / no field, it cannot tell rows apart", ctx())
                    }
                    Some(_) => {}
                }
            }
            let key = t.key.clone();
            for part in &key {
                if let Some(f) = t.fields.get_mut(part) {
                    f.required = true;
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
        if f.decimals.is_some() && f.kind != FieldType::Number {
            bail!("'decimals' is only for numbers");
        }
        if let Some(t) = &f.display {
            display_template(t, "").context("display")?;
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
                if !self.tables[table].has_name(f) {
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
            ViewKind::Board { table, column, fields, totals, rows } => {
                check_fields(table, fields)?;
                let t = &self.tables[table];
                if let Some(name) = totals.keys().find(|n| !t.has_name(n)) {
                    bail!("totals: unknown field '{name}' in table '{table}'");
                }
                check_totals(t, totals)?;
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
            ViewKind::List { table, columns, totals, rows } => {
                rows.validate(self, table)?;
                let t = &self.tables[table];
                for c in columns.iter().flatten() {
                    let keyword = c == "display" || t.owner.as_deref() == Some(c.as_str());
                    if !t.fields.contains_key(c) && c != "id" && !keyword {
                        bail!(
                            "unknown field '{c}' in table '{table}' (columns also take 'display' and the owner link)"
                        );
                    }
                }
                for name in totals.keys() {
                    let shown = match columns {
                        Some(cols) => cols.contains(name),
                        None => name == "display" || t.has_name(name),
                    };
                    if !shown {
                        bail!("totals: '{name}' is not a column of the list");
                    }
                }
                check_totals(t, totals)?;
            }
        }
        Ok(())
    }

    /// Resolves a view path: a table, then names of links seen from the
    /// previous step (`[site, events]`, `[person, children]`).
    pub fn resolve_path(&self, path: &[String]) -> Result<Vec<Step>> {
        let Some(first) = path.first() else { bail!("empty path") };
        if !self.tables.contains_key(first) {
            bail!("unknown table '{first}' (a path starts with a table)");
        }
        let mut steps = vec![Step { table: first.clone(), link: None }];
        for name in &path[1..] {
            let prev = steps.last().unwrap().table.clone();
            let Some((table, col)) = self.reverse_link(&prev, name) else {
                let names = self.reverse_names(&prev);
                let hint = if names.is_empty() { "none".to_string() } else { names.join(", ") };
                bail!("'{name}' is not a link to the rows of '{prev}' (the links seen from '{prev}': {hint})");
            };
            steps.push(Step { table, link: Some(col) });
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
    use super::{Config, humanize};

    /// Loads `tables` (and `views`) of a one-app config.
    fn load(tables: &str, views: &str) -> Result<Config, String> {
        let yaml = format!("database: x\napps:\n  a:\n    tables:\n{tables}\n    views:\n{views}\n");
        let mut cfg: Config = serde_yaml::from_str(&yaml).map_err(|e| e.to_string())?;
        cfg.finish_load().map(|_| cfg).map_err(|e| format!("{e:#}"))
    }

    #[test]
    fn keys() {
        let t = "      t:\n        links: { up: { to: t, owner: true }, other: { to: t, reverse: others } }\n        \
                 fields: { name: string, done: bool, n: { count: others } }\n";
        let with = |key: &str| t.replace("        links:", &format!("        key: {key}\n        links:"));
        let cfg = load(&with("[up, name]"), "").unwrap();
        let tt = &cfg.apps["a"].tables["t"];
        assert_eq!(tt.key, ["up", "name"]);
        assert!(tt.fields["name"].required, "a key part is required");
        assert!(load(&with("other"), "").unwrap().apps["a"].tables["t"].fields["other"].required);
        for (key, want) in [
            ("nope", "unknown field or link 'nope'"),
            ("n", "'n' is computed"),
            ("done", "'done' is a yes / no field"),
            ("[name, name]", "'name' is named twice"),
            ("{ a: b }", "write key: <field> or key: [<field>, …]"),
        ] {
            let e = err(&with(key), "");
            assert!(e.contains(want), "{key}: want '{want}' in {e}");
        }
    }

    fn err(tables: &str, views: &str) -> String {
        match load(tables, views) {
            Ok(_) => panic!("expected an error for:\n{tables}\n{views}"),
            Err(e) => e,
        }
    }

    const BASE: &str = "      site: { fields: { name: string, city: string } }\n      event:\n        links: { site: { to: site, owner: true, reverse: events } }\n        fields: { title: string, n: number }";

    #[test]
    fn durations() {
        let span = |s: &str| s.parse::<super::Span>().map(|d| d.0.as_secs());
        assert_eq!([span("90m"), span("48h"), span("30d"), span("45s")], [Ok(5400), Ok(172800), Ok(2592000), Ok(45)]);
        for bad in ["", "48", "h", "0h", "1.5h", "2w", "-1d"] {
            assert!(span(bad).unwrap_err().contains("e.g. 90m, 48h or 30d"), "{bad}");
        }
        let load = |sessions: &str| {
            let yaml = format!(
                "database: x.db\n{sessions}apps: {{ a: {{ tables: {{ t: {{ fields: {{ n: string }} }} }} }} }}"
            );
            let mut cfg: Config = serde_yaml::from_str(&yaml).map_err(|e| e.to_string())?;
            cfg.finish_load()
                .map(|_| (cfg.sessions.idle.0.as_secs(), cfg.sessions.max.0.as_secs()))
                .map_err(|e| e.to_string())
        };
        assert_eq!(load(""), Ok((48 * 3600, 30 * 24 * 3600)));
        assert_eq!(load("sessions: { idle: 8h }\n"), Ok((8 * 3600, 30 * 24 * 3600)));
        assert!(load("sessions: { idle: 2d, max: 1d }\n").unwrap_err().contains("'idle' is longer than 'max'"));
        assert!(load("sessions: { idle: 2 days }\n").unwrap_err().contains("invalid duration '2 days'"));
    }

    #[test]
    fn names_make_labels() {
        assert_eq!(humanize("due_date"), "Due date");
        assert_eq!(humanize("nb-events"), "Nb events");
        assert_eq!(humanize("étape"), "Étape");
        let cfg = load(
            "      to_do: { links: { owner_x: { to: to_do } }, fields: { due_date: date, n: { type: number, label: Count } } }",
            "      my_view: { type: list, table: to_do }",
        )
        .unwrap();
        let a = &cfg.apps["a"];
        assert_eq!(a.title(), "A");
        assert_eq!(a.table_label("to_do"), "To do");
        let t = &a.tables["to_do"];
        assert_eq!(t.fields["due_date"].label_or("due_date"), "Due date");
        assert_eq!(t.fields["n"].label_or("n"), "Count");
        assert_eq!(t.fields["owner_x"].label_or("owner_x"), "Owner x");
        assert_eq!(a.views["my_view"].title.as_deref(), Some("My view"));
    }

    #[test]
    fn valid_config_loads() {
        let views = "      v: { type: columns, path: [site, events], fields: { event: [title] } }\n      l: { type: list, table: event, columns: [display, site, n], sort: n, group: title, filter: { n: { not: 0 } }, totals: { display: count, site: distinct, n: [sum, average, min, max] } }";
        assert!(load(BASE, views).is_ok());
    }

    #[test]
    fn errors_name_the_problem() {
        let cases: &[(&str, &str, &str)] = &[
            ("      t: { links: { p: { to: nope } }, fields: { x: string } }", "", "unknown table 'nope'"),
            ("      t: { fields: { r: relation } }", "", "links go in `links:`"),
            ("      t: { fields: { id: string } }", "", "reserved"),
            ("      t: { fields: { today: date } }", "", "reserved ({today} is the current date"),
            ("      t: { fields: { 'a b': string } }", "", "invalid field name"),
            ("      t: { fields: { s: enum } }", "", "an enum needs 'values'"),
            ("      t: { fields: { s: { type: enum, values: [a, a] } } }", "", "duplicate value 'a'"),
            ("      t: { fields: { s: { type: enum, values: [{ value: a, color: mauve }] } } }", "", "color 'mauve'"),
            ("      t: { fields: { s: { type: string, values: [a] } } }", "", "'values' is only for enum fields"),
            ("      t: { fields: { x: { summ: 1 } } }", "", "unknown field `summ`"),
            ("      t: { fields: { x: string, c: { value: '{nope}' } } }", "", "unknown name 'nope'"),
            ("      t: { display: '{nope}', fields: { x: string } }", "", "display"),
            (
                "      t: { links: { a: { to: t, owner: true }, b: { to: t, owner: true } }, fields: { x: string } }",
                "",
                "one owner link at most",
            ),
            (
                "      m: { fields: { n: string } }\n      t: { links: { a: { to: m }, b: { to: m } }, fields: { x: string } }",
                "",
                "name it with `reverse`",
            ),
            (
                "      m: { fields: { t: string } }\n      t: { links: { a: { to: m } }, fields: { x: string } }",
                "",
                "rename one",
            ),
            (BASE, "      v: { type: columns, path: [event, site] }", "'site' is not a link to the rows of 'event'"),
            (BASE, "      v: { type: columns, path: [site, event] }", "the links seen from 'site': events"),
            (BASE, "      v: { type: list, table: event, sort: nope }", "unknown field 'nope'"),
            (BASE, "      v: { type: list, table: site, columns: [site] }", "columns also take"),
            (
                BASE,
                "      v: { type: list, table: event, totals: { title: sum } }",
                "'sum' needs a number field, 'title'",
            ),
            (
                BASE,
                "      v: { type: list, table: event, totals: { site: max } }",
                "'max' needs a number, date or datetime",
            ),
            (
                BASE,
                "      v: { type: list, table: event, columns: [title], totals: { n: sum } }",
                "'n' is not a column",
            ),
            (
                BASE,
                "      v: { type: board, table: event, column: n, totals: { nope: sum } }",
                "totals: unknown field 'nope'",
            ),
            (
                BASE,
                "      v: { type: list, table: event, totals: { n: median } }",
                "unknown total 'median' (count, distinct, sum, mean, min or max)",
            ),
            (BASE, "      v: { type: columns, path: [site], fields: { event: [title] } }", "not in the path"),
            (BASE, "      v: { type: list, table: event, filter: { n: { lt: x } } }", "'x' is not a number"),
            (BASE, "      v: { type: list, table: event, filter: { title: '{n}' } }", "cannot combine text"),
            (
                "      t: { fields: { s: { type: enum, values: [todo, done] } } }",
                "      v: { type: board, table: t, column: s, filter: { s: dnoe } }",
                "'dnoe' is not one of the values (todo, done)",
            ),
            (
                "      t: { fields: { b: string } }",
                "      v: { type: checklist, table: t, field: b }",
                "must be a stored bool field",
            ),
            ("      t: { fields: { b: { type: bool, default: maybe } } }", "", "'maybe' is not a condition"),
            ("      t: { fields: { s: { type: string, decimals: 2 } } }", "", "'decimals' is only for numbers"),
            ("      t: { fields: { p: { type: number, display: '{price} €' } } }", "", "only reads {value}"),
            ("      t: { fields: { p: { type: number, display: '{value' } } }", "", "unclosed"),
        ];
        for (tables, views, want) in cases {
            let e = err(tables, views);
            assert!(e.contains(want), "for:\n{tables}\n{views}\nwant '{want}' in: {e}");
        }
    }

    #[test]
    fn a_field_named_like_a_keyword_is_a_field() {
        // Keywords are keys of calculations; as names, these are fields.
        let tables = "      t: { fields: { count: number, year: number, value: string, d: date, y: { year: d } } }";
        let views = "      a: { type: list, table: t, filter: { count: 3 } }\n      b: { type: list, table: t, filter: { year: '{y}' } }";
        assert!(load(tables, views).is_ok(), "{:?}", load(tables, views).err());
    }

    #[test]
    fn cycles_are_refused() {
        let e = err(
            "      t:\n        links: { parent: { to: t, owner: true, reverse: kids } }\n        fields: { x: string, y: { value: '{parent.y}' } }",
            "",
        );
        assert!(e.contains("cycle"), "{e}");
    }
}
