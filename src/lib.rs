//! firerow: a web app for SQLite data described in one YAML file.
//!
//! The binary (`src/main.rs`) is a thin wrapper around [`open`]; the
//! integration tests (`tests/`) use the same entry point, in memory.

pub mod auth;
pub mod config;
pub mod db;
pub mod expr;
pub mod seed;
pub mod web;

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

/// Loads the config at `path`, opens (and creates, then seeds) its database,
/// and returns the configuration with the application's router.
pub fn open(path: &Path) -> Result<(Arc<web::AppState>, axum::Router)> {
    let cfg = config::Config::load(path)?;
    let conn =
        rusqlite::Connection::open(&cfg.database).with_context(|| format!("cannot open database {}", cfg.database))?;
    for app in cfg.apps.values() {
        db::sync_schema(&conn, app).with_context(|| format!("app '{}'", app.name))?;
    }
    if let Some(seed) = &cfg.seed {
        seed::load(&conn, &cfg, Path::new(seed))?;
    }
    let state = Arc::new(web::AppState { cfg, conn: Mutex::new(conn), sessions: Default::default() });
    Ok((state.clone(), web::router(state)))
}
