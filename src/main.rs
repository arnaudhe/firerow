use std::path::PathBuf;

use anyhow::{Context, Result};
use firerow::auth;

#[tokio::main]
async fn main() -> Result<()> {
    let arg = std::env::args_os().nth(1);
    match arg.as_ref().and_then(|a| a.to_str()) {
        Some("hash-password") => return auth::hash_password_cli(),
        Some("new-token") => return auth::new_token_cli(),
        Some("check") => {
            let path = std::env::args_os().nth(2).map_or_else(|| "firerow.yaml".into(), PathBuf::from);
            let ok = check(&path)?;
            std::process::exit(if ok { 0 } else { 1 });
        }
        Some("-h" | "--help") => {
            println!("usage: firerow [CONFIG.yaml]     serve the app (default: firerow.yaml)");
            println!("       firerow check [CONFIG.yaml]  check the config, its database and its seed");
            println!("       firerow hash-password     hash a password for the 'users' section");
            println!("       firerow new-token         create an API token (and its digest for the config)");
            println!();
            println!("environment: FIREROW_HOST, FIREROW_PORT override `server` in the config");
            println!("             (e.g. FIREROW_HOST=0.0.0.0 in a container)");
            println!("             RUST_LOG sets the log level (default: info; e.g. RUST_LOG=debug)");
            return Ok(());
        }
        _ => {}
    }
    init_logging();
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
    if !cfg.auth_enabled() {
        log::warn!("no users defined: authentication is disabled");
    }
    let listener = tokio::net::TcpListener::bind(&addr).await.with_context(|| format!("cannot listen on {addr}"))?;
    log::info!("firerow {} on http://{addr} (database {})", env!("CARGO_PKG_VERSION"), cfg.database);
    axum::serve(listener, router).await?;
    Ok(())
}

/// `firerow check`: the config, then its database (read only), then its
/// seed (loaded in memory). False when firerow would refuse to start.
fn check(path: &std::path::Path) -> Result<bool> {
    use firerow::check::{self, Level};
    let cfg = firerow::config::Config::load(path)?;
    let tables: usize = cfg.apps.values().map(|a| a.tables.len()).sum();
    let (apps, tables) = (check::plural(cfg.apps.len() as i64, "app"), check::plural(tables as i64, "table"));
    println!("config: {} is valid ({apps}, {tables})", path.display());
    let mut errors = 0;
    let mut warnings = 0;
    let db = check::open_existing(&cfg.database)?;
    let new_db = db.is_none();
    match db {
        None => println!("database: {} does not exist yet, it will be created", cfg.database),
        Some(conn) => {
            let report = check::database(&conn, &cfg)?;
            errors = report.count(Level::Error);
            warnings = report.count(Level::Warning);
            if report.findings.is_empty() {
                println!("database: {} fits the config", cfg.database);
            } else {
                println!("database: {}", cfg.database);
                print!("{}", report.lines(&[Level::Error, Level::Warning, Level::Note]));
            }
        }
    }
    if let Some(seed) = &cfg.seed {
        match check::seed(&cfg) {
            Ok(loaded) => {
                let rows: usize = loaded.iter().map(|(_, n)| n).sum();
                println!("seed: {seed} is valid ({})", check::plural(rows as i64, "row"));
            }
            // Only loaded into apps whose tables are empty: an error for a new database.
            Err(e) if new_db => {
                errors += 1;
                println!("error: seed {seed}: {e:#}");
            }
            Err(e) => {
                warnings += 1;
                println!("warning: seed {seed}: {e:#}");
                println!("  hint: the seed is only loaded into apps whose tables are empty");
            }
        }
    }
    println!("{}, {}", check::plural(errors as i64, "error"), check::plural(warnings as i64, "warning"));
    if errors > 0 {
        println!("firerow would not start: fix the errors above");
    }
    Ok(errors == 0)
}

/// The server's log, on stderr: `info` and above, unless `RUST_LOG` says
/// otherwise (`warn`, `debug`, `firerow=debug`…). Under systemd, where
/// `JOURNAL_STREAM` is set, each line starts with its priority (`<3>` for
/// errors…) so that the journal records it (`journalctl -p warning`), and
/// without a time, which the journal adds.
fn init_logging() {
    use std::io::Write;
    let mut logger = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"));
    if std::env::var_os("JOURNAL_STREAM").is_some() {
        logger.format(|buf, record| {
            let priority = match record.level() {
                log::Level::Error => 3,
                log::Level::Warn => 4,
                log::Level::Info => 6,
                log::Level::Debug | log::Level::Trace => 7,
            };
            writeln!(buf, "<{priority}>{}", record.args())
        });
    }
    logger.init();
}
