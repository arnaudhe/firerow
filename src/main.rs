mod auth;
mod config;
mod db;
mod seed;
mod web;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let arg = std::env::args_os().nth(1);
    match arg.as_ref().and_then(|a| a.to_str()) {
        Some("hash-password") => return auth::hash_password_cli(),
        Some("new-token") => return auth::new_token_cli(),
        Some("-h" | "--help") => {
            println!("usage: firerow [CONFIG.yaml]     serve the app (default: firerow.yaml)");
            println!("       firerow hash-password     hash a password for the 'users' section");
            println!("       firerow new-token         create an API token (and its digest for the config)");
            return Ok(());
        }
        _ => {}
    }
    let path: PathBuf = arg.map(PathBuf::from).unwrap_or_else(|| "firerow.yaml".into());
    let cfg = config::Config::load(&path)?;

    let conn =
        rusqlite::Connection::open(&cfg.database).with_context(|| format!("cannot open database {}", cfg.database))?;
    for app in cfg.apps.values() {
        db::sync_schema(&conn, app).with_context(|| format!("app '{}'", app.name))?;
    }
    if let Some(seed) = &cfg.seed {
        seed::load(&conn, &cfg, std::path::Path::new(seed))?;
    }

    let addr = format!("{}:{}", cfg.server.host, cfg.server.port);
    println!("firerow: {} → http://{addr}", cfg.database);
    if !cfg.auth_enabled() {
        println!("warning: no users defined, authentication is disabled");
    }
    let state = Arc::new(web::AppState { cfg, conn: Mutex::new(conn), sessions: Default::default() });
    let listener = tokio::net::TcpListener::bind(&addr).await.with_context(|| format!("cannot listen on {addr}"))?;
    axum::serve(listener, web::router(state)).await?;
    Ok(())
}
