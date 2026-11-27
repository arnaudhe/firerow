mod config;
mod db;
mod seed;
mod web;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let path: PathBuf = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| "firerow.yaml".into());
    let cfg = config::Config::load(&path)?;

    let conn = rusqlite::Connection::open(&cfg.database)
        .with_context(|| format!("cannot open database {}", cfg.database))?;
    for app in cfg.apps.values() {
        db::sync_schema(&conn, app).with_context(|| format!("app '{}'", app.name))?;
    }
    if let Some(seed) = &cfg.seed {
        seed::load(&conn, &cfg, std::path::Path::new(seed))?;
    }

    let addr = format!("{}:{}", cfg.server.host, cfg.server.port);
    println!("firerow: {} → http://{addr}", cfg.database);
    let state = Arc::new(web::AppState { cfg, conn: Mutex::new(conn) });
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("cannot listen on {addr}"))?;
    axum::serve(listener, web::router(state)).await?;
    Ok(())
}
