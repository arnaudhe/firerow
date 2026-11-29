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
            println!();
            println!("environment: FIREROW_HOST, FIREROW_PORT override `server` in the config");
            println!("             (e.g. FIREROW_HOST=0.0.0.0 in a container)");
            return Ok(());
        }
        _ => {}
    }
    let path: PathBuf = arg.map(PathBuf::from).unwrap_or_else(|| "firerow.yaml".into());
    let (state, router) = firerow::open(&path)?;
    let cfg = &state.cfg;

    // The environment wins over the config (containers listen on 0.0.0.0).
    let host = std::env::var("FIREROW_HOST").unwrap_or_else(|_| cfg.server.host.clone());
    let port = match std::env::var("FIREROW_PORT") {
        Ok(p) => p.parse::<u16>().with_context(|| format!("FIREROW_PORT: '{p}' is not a port number"))?,
        Err(_) => cfg.server.port,
    };
    let addr = format!("{host}:{port}");
    println!("firerow: {} → http://{addr}", cfg.database);
    if !cfg.auth_enabled() {
        println!("warning: no users defined, authentication is disabled");
    }
    let listener = tokio::net::TcpListener::bind(&addr).await.with_context(|| format!("cannot listen on {addr}"))?;
    axum::serve(listener, router).await?;
    Ok(())
}
