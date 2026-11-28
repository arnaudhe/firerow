use std::path::PathBuf;

use anyhow::{Context, Result};
use firerow::auth;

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
    let (state, router) = firerow::open(&path)?;
    let cfg = &state.cfg;

    let addr = format!("{}:{}", cfg.server.host, cfg.server.port);
    println!("firerow: {} → http://{addr}", cfg.database);
    if !cfg.auth_enabled() {
        println!("warning: no users defined, authentication is disabled");
    }
    let listener = tokio::net::TcpListener::bind(&addr).await.with_context(|| format!("cannot listen on {addr}"))?;
    axum::serve(listener, router).await?;
    Ok(())
}
