//! firerow: a web app for SQLite data described in one YAML file.
//!
//! The binary (`src/main.rs`) is a thin wrapper around [`open`]; the
//! integration tests (`tests/`) use the same entry point, in memory.

pub mod auth;
pub mod check;
pub mod config;
pub mod db;
pub mod expr;
pub mod seed;
pub mod web;

use std::path::Path;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};

/// Loads the config at `path`, checks its database against it (see
/// [`check`]), opens (and creates, then seeds) the database, and returns the
/// configuration with the application's router.
pub fn open(path: &Path) -> Result<(Arc<web::AppState>, axum::Router)> {
    let cfg = config::Config::load(path)?;
    if let Some(conn) = check::open_existing(&cfg.database)? {
        let report = check::database(&conn, &cfg)?;
        eprint!("{}", report.lines(&[check::Level::Error, check::Level::Warning, check::Level::Note]));
        if report.has_errors() {
            bail!(
                "the database {} does not fit the config ({} above), nothing was changed",
                cfg.database,
                check::plural(report.count(check::Level::Error) as i64, "error")
            );
        }
    }
    let conn =
        rusqlite::Connection::open(&cfg.database).with_context(|| format!("cannot open database {}", cfg.database))?;
    for app in cfg.apps.values() {
        db::sync_schema(&conn, app).with_context(|| format!("app '{}'", app.name))?;
    }
    if let Some(seed) = &cfg.seed {
        for (app, n) in seed::load(&conn, &cfg, Path::new(seed))? {
            println!("seed: {n} rows inserted into app '{app}'");
        }
    }
    let state = Arc::new(web::AppState { cfg, conn: Mutex::new(conn), sessions: Default::default() });
    Ok((state.clone(), web::router(state)))
}
