//! Initial data loaded from a YAML file into empty apps.
//!
//! ```yaml
//! org:                      # app
//!   site:                   # table, rows in insertion order
//!     - { _id: lyon, name: Lyon, city: Lyon }
//!   event:
//!     - { _parent: lyon, title: Kickoff, year: y2026 }
//! ```
//!
//! `_id` gives a row a key, unique within the app. `_parent` and relation
//! fields refer to rows by key; a key must be defined before it is used.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use indexmap::IndexMap;
use rusqlite::Connection;
use serde_yaml::Value;

use crate::config::{App, Config};
use crate::db::{self, Filter};

type Rows = Vec<IndexMap<String, Value>>;
type SeedFile = IndexMap<String, IndexMap<String, Rows>>;

pub fn load(conn: &Connection, cfg: &Config, path: &Path) -> Result<()> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("cannot read seed {}", path.display()))?;
    let seed: SeedFile = serde_yaml::from_str(&text)
        .with_context(|| format!("invalid seed {}", path.display()))?;
    for (app_name, tables) in &seed {
        let app = cfg
            .apps
            .get(app_name)
            .ok_or_else(|| anyhow!("seed: unknown app '{app_name}'"))?;
        if !is_empty(conn, app)? {
            continue;
        }
        let tx = conn.unchecked_transaction()?;
        let n = load_app(&tx, app, tables).with_context(|| format!("seed of app '{app_name}'"))?;
        tx.commit()?;
        println!("seed: {n} rows inserted into app '{app_name}'");
    }
    Ok(())
}

fn is_empty(conn: &Connection, app: &App) -> Result<bool> {
    for table in app.tables.keys() {
        if !db::fetch(conn, app, table, Filter::All, None)?.is_empty() {
            return Ok(false);
        }
    }
    Ok(true)
}

fn load_app(conn: &Connection, app: &App, tables: &IndexMap<String, Rows>) -> Result<usize> {
    // Seed key → (table, id)
    let mut keys: HashMap<String, (String, i64)> = HashMap::new();
    let resolve = |keys: &HashMap<String, (String, i64)>, v: &Value, target: &str| -> Result<i64> {
        let key = scalar(v)?;
        match keys.get(&key) {
            Some((t, id)) if t == target => Ok(*id),
            Some((t, _)) => bail!("'{key}' is a {t}, expected a {target}"),
            None => bail!("unknown key '{key}' (keys must be defined before use)"),
        }
    };
    let mut count = 0;
    for (table, rows) in tables {
        let t = app
            .tables
            .get(table)
            .ok_or_else(|| anyhow!("unknown table '{table}'"))?;
        for (i, row) in rows.iter().enumerate() {
            let ctx = || format!("{table} row {}", i + 1);
            let mut form = HashMap::new();
            let mut parent_id = None;
            let mut key = None;
            for (name, value) in row {
                match name.as_str() {
                    "_id" => key = Some(scalar(value).with_context(ctx)?),
                    "_parent" => {
                        let ptable = t.parent.as_deref().ok_or_else(|| anyhow!("{}: table has no parent", ctx()))?;
                        parent_id = Some(resolve(&keys, value, ptable).with_context(ctx)?);
                    }
                    _ => {
                        let def = t.fields.get(name).ok_or_else(|| anyhow!("{}: unknown field '{name}'", ctx()))?;
                        if def.field().is_computed() {
                            bail!("{}: '{name}' is computed and cannot be set", ctx());
                        }
                        let text = match def.field().table {
                            Some(target) => resolve(&keys, value, &target).with_context(ctx)?.to_string(),
                            None => scalar(value).with_context(ctx)?,
                        };
                        form.insert(name.clone(), text);
                    }
                }
            }
            let id = db::insert(conn, app, table, parent_id, &form).map_err(|e| anyhow!("{}: {e}", ctx()))?;
            if let Some(k) = key {
                if keys.insert(k.clone(), (table.clone(), id)).is_some() {
                    bail!("{}: duplicate key '{k}'", ctx());
                }
            }
            count += 1;
        }
    }
    Ok(count)
}

fn scalar(v: &Value) -> Result<String> {
    Ok(match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => bail!("expected a scalar value, got {v:?}"),
    })
}
