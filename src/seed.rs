//! Initial data loaded from a YAML file into empty apps, in the format of
//! [`crate::data`]:
//!
//! ```yaml
//! org:                      # app
//!   site:                   # table, rows in insertion order
//!     - { name: Lyon, city: Lyon }
//!   event:
//!     - { site: Lyon, title: Kickoff, year: 2026 }
//! ```
//!
//! Links refer to rows by their key, or by an `_id` given in the file.

use std::path::Path;

use anyhow::{Context, Result};
use indexmap::IndexMap;
use rusqlite::Connection;

use crate::config::{App, Config};
use crate::data::{self, DataFile, Existing};
use crate::db;

/// Loads the seed into the apps whose tables are all empty. Returns the
/// number of rows inserted, by app.
pub fn load(conn: &Connection, cfg: &Config, path: &Path) -> Result<Vec<(String, usize)>> {
    let seed = data::read(path).with_context(|| format!("seed {}", path.display()))?;
    let mut loaded = vec![];
    for (app_name, tables) in &seed {
        if let Some(app) = cfg.apps.get(app_name)
            && !is_empty(conn, app)?
        {
            continue;
        }
        let one: DataFile = IndexMap::from([(app_name.clone(), tables.clone())]);
        let tx = conn.unchecked_transaction()?;
        let report = data::import(&tx, cfg, &one, Existing::Update).with_context(|| "seed".to_string())?;
        tx.commit()?;
        loaded.push((app_name.clone(), report.inserted()));
    }
    Ok(loaded)
}

fn is_empty(conn: &Connection, app: &App) -> Result<bool> {
    for table in app.tables.keys() {
        if db::count(conn, app, table)? > 0 {
            return Ok(false);
        }
    }
    Ok(true)
}
