//! YAML configuration: database location, table schemas and views.

use std::path::Path;

use anyhow::{Context, Result, bail};
use indexmap::IndexMap;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_title")]
    pub title: String,
    pub database: String,
    #[serde(default)]
    pub server: ServerConfig,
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
    pub parent: Option<String>,
    /// Template used to display a row, e.g. "{first_name} {last_name}".
    /// Defaults to the first field.
    pub display: Option<String>,
    pub fields: IndexMap<String, FieldDef>,
}

impl Table {
    pub fn is_recursive(&self, name: &str) -> bool {
        self.parent.as_deref() == Some(name)
    }
}

/// A field is either `name: type` or `name: { type: ..., label: ..., required: ... }`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum FieldDef {
    Short(FieldType),
    Full(Field),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    #[serde(rename = "type")]
    pub kind: FieldType,
    pub label: Option<String>,
    #[serde(default)]
    pub required: bool,
}

impl FieldDef {
    pub fn field(&self) -> Field {
        match self {
            FieldDef::Short(kind) => Field { kind: *kind, label: None, required: false },
            FieldDef::Full(f) => f.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldType {
    String,
    Number,
    Date,
    Datetime,
}

#[derive(Debug, Deserialize)]
pub struct View {
    pub title: Option<String>,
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
        sort: Option<String>,
        #[serde(default)]
        desc: bool,
    },
    /// Miller columns: select a row in a column to see its children in the next.
    /// If the last table of the path is recursive, columns keep going.
    Columns { path: Vec<String> },
    /// Nested tree following the path (and recursion of the last table).
    Tree {
        path: Vec<String>,
        #[serde(default = "default_depth")]
        max_depth: usize,
    },
}

fn default_depth() -> usize {
    10
}

impl ViewKind {
    pub fn tables(&self) -> Vec<&str> {
        match self {
            ViewKind::List { table, .. } => vec![table.as_str()],
            ViewKind::Columns { path } | ViewKind::Tree { path, .. } => {
                path.iter().map(String::as_str).collect()
            }
        }
    }
}

/// Column names used internally (and form fields used by the web UI).
pub const RESERVED: &[&str] = &["id", "parent_id", "_parent", "_return"];

fn check_ident(kind: &str, s: &str) -> Result<()> {
    let mut chars = s.chars();
    let ok = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        bail!("invalid {kind} name '{s}': use letters, digits and '_' only");
    }
    Ok(())
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read config {}", path.display()))?;
        let mut cfg: Config = serde_yaml::from_str(&text)
            .with_context(|| format!("invalid config {}", path.display()))?;
        // Relative database paths are relative to the config file.
        let db = Path::new(&cfg.database);
        if db.is_relative() {
            if let Some(dir) = path.parent() {
                cfg.database = dir.join(db).to_string_lossy().into_owned();
            }
        }
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        if self.tables.is_empty() {
            bail!("no tables defined");
        }
        for (name, table) in &self.tables {
            check_ident("table", name)?;
            if table.fields.is_empty() {
                bail!("table '{name}' has no fields");
            }
            for field in table.fields.keys() {
                check_ident("field", field)?;
                if RESERVED.contains(&field.as_str()) {
                    bail!("table '{name}': field name '{field}' is reserved");
                }
            }
            if let Some(parent) = &table.parent {
                if !self.tables.contains_key(parent) {
                    bail!("table '{name}': unknown parent table '{parent}'");
                }
            }
        }
        for (vname, view) in &self.views {
            check_ident("view", vname)?;
            let tables = view.kind.tables();
            if tables.is_empty() {
                bail!("view '{vname}': empty path");
            }
            for t in &tables {
                if !self.tables.contains_key(*t) {
                    bail!("view '{vname}': unknown table '{t}'");
                }
            }
            for pair in tables.windows(2) {
                let child = &self.tables[pair[1]];
                if child.parent.as_deref() != Some(pair[0]) {
                    bail!(
                        "view '{vname}': table '{}' is not a child of '{}'",
                        pair[1],
                        pair[0]
                    );
                }
            }
            if let ViewKind::List { table, columns, sort, .. } = &view.kind {
                let t = &self.tables[table];
                for c in columns.iter().flatten().chain(sort.iter()) {
                    if !t.fields.contains_key(c) && c != "id" {
                        bail!("view '{vname}': unknown field '{c}' in table '{table}'");
                    }
                }
            }
        }
        Ok(())
    }

    pub fn table_label<'a>(&'a self, name: &'a str) -> &'a str {
        self.tables[name].label.as_deref().unwrap_or(name)
    }

    /// Tables whose parent is `name`.
    pub fn children_of<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.tables
            .iter()
            .filter(move |(_, t)| t.parent.as_deref() == Some(name))
            .map(|(n, _)| n.as_str())
    }
}
