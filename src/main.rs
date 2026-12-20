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
        Some("export") => {
            init_logging();
            return export(std::env::args().skip(2).collect());
        }
        Some("import") => {
            init_logging();
            return import(std::env::args().skip(2).collect());
        }
        Some("-h" | "--help") => {
            println!("usage: firerow [CONFIG.yaml]     serve the app (default: firerow.yaml)");
            println!("       firerow check [CONFIG.yaml]  check the config, its database and its seed");
            println!("       firerow export [CONFIG.yaml] [--app APP]... [-o FILE]");
            println!("                                 write the data (of every app, or of APP) as YAML");
            println!("       firerow import [CONFIG.yaml] FILE [--existing update|skip] [--dry-run]");
            println!("                                 add the rows of FILE; rows already there (same key)");
            println!("                                 are updated (default) or skipped");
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

/// `firerow export [CONFIG] [--app APP]... [-o FILE]`.
fn export(args: Vec<String>) -> Result<()> {
    let mut config = None;
    let mut apps = vec![];
    let mut output = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--app" => apps.push(it.next().context("--app needs an app name")?),
            "-o" | "--output" => output = Some(it.next().context("-o needs a file name")?),
            f if f.starts_with('-') => anyhow::bail!("unknown option {f} (see firerow --help)"),
            _ if config.is_none() => config = Some(a),
            _ => anyhow::bail!("unexpected argument '{a}' (see firerow --help)"),
        }
    }
    let cfg = firerow::config::Config::load(&PathBuf::from(config.unwrap_or_else(|| "firerow.yaml".into())))?;
    let conn = firerow::open_database(&cfg)?;
    let yaml = firerow::data::export(&conn, &cfg, &apps)?;
    match output {
        Some(path) => std::fs::write(&path, yaml).with_context(|| format!("cannot write {path}"))?,
        None => print!("{yaml}"),
    }
    Ok(())
}

/// `firerow import [CONFIG] FILE [--existing update|skip] [--dry-run]`: in one
/// transaction, rolled back on an error or a dry run.
fn import(args: Vec<String>) -> Result<()> {
    use firerow::data::Existing;
    let mut paths = vec![];
    let mut existing = Existing::Update;
    let mut dry_run = false;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--existing" => {
                existing = match it.next().as_deref() {
                    Some("update") => Existing::Update,
                    Some("skip") => Existing::Skip,
                    _ => anyhow::bail!("--existing takes update or skip"),
                }
            }
            "--dry-run" => dry_run = true,
            f if f.starts_with('-') => anyhow::bail!("unknown option {f} (see firerow --help)"),
            _ => paths.push(a),
        }
    }
    let (config, file) = match paths.as_slice() {
        [file] => ("firerow.yaml".to_string(), file.clone()),
        [config, file] => (config.clone(), file.clone()),
        _ => anyhow::bail!("usage: firerow import [CONFIG.yaml] FILE (see firerow --help)"),
    };
    let cfg = firerow::config::Config::load(&PathBuf::from(config))?;
    let data = firerow::data::read(std::path::Path::new(&file))?;
    let mut conn = firerow::open_database(&cfg)?;
    let tx = conn.transaction()?;
    let report = firerow::data::import(&tx, &cfg, &data, existing).with_context(|| format!("import of {file}"))?;
    print!("{}", report.lines());
    if dry_run {
        println!("dry run: nothing was changed");
    } else {
        tx.commit()?;
    }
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
