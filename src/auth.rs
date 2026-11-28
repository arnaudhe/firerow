//! Authentication: Argon2id password hashes (salted, PHC strings) and
//! in-memory login sessions.

use std::collections::HashMap;
use std::io::{BufRead, IsTerminal};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use axum::http::HeaderMap;

pub const COOKIE: &str = "firerow_session";
pub const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);

/// Hashes a password with Argon2id and a random salt, as a PHC string
/// (`$argon2id$v=19$m=...,t=...,p=...$<salt>$<hash>`).
pub fn hash_password(password: &str) -> Result<String> {
    Ok(Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow!("hashing failed: {e}"))?
        .to_string())
}

pub fn check_hash(hash: &str) -> Result<()> {
    PasswordHash::new(hash).map_err(|e| anyhow!("invalid password hash: {e}"))?;
    Ok(())
}

/// Verifies a password against a PHC hash. With no hash (unknown user), a
/// dummy hash is checked anyway so that response time does not reveal
/// which user names exist.
pub fn verify(hash: Option<&str>, password: &str) -> bool {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let hash = hash.unwrap_or_else(|| DUMMY.get_or_init(|| hash_password("dummy").unwrap_or_default()));
    let Ok(parsed) = PasswordHash::new(hash) else { return false };
    Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok() && !hash.is_empty()
}

/// `firerow hash-password`: reads a password (prompted twice on a terminal,
/// or one line from stdin) and prints its hash.
pub fn hash_password_cli() -> Result<()> {
    let password = if std::io::stdin().is_terminal() {
        let p1 = rpassword::prompt_password("Password: ")?;
        let p2 = rpassword::prompt_password("Confirm:  ")?;
        if p1 != p2 {
            bail!("passwords do not match");
        }
        p1
    } else {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line.trim_end_matches(['\r', '\n']).to_string()
    };
    if password.is_empty() {
        bail!("empty password");
    }
    println!("{}", hash_password(&password)?);
    Ok(())
}

/// Logged-in sessions: token → (user, expiry). Lost on restart.
#[derive(Default)]
pub struct Sessions(Mutex<HashMap<String, (String, Instant)>>);

impl Sessions {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, (String, Instant)>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn create(&self, user: &str) -> Result<String> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| anyhow!("no randomness: {e}"))?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut map = self.map();
        let now = Instant::now();
        map.retain(|_, (_, exp)| *exp > now);
        map.insert(token.clone(), (user.to_string(), now + SESSION_TTL));
        Ok(token)
    }

    pub fn user(&self, token: &str) -> Option<String> {
        let map = self.map();
        map.get(token).filter(|(_, exp)| *exp > Instant::now()).map(|(u, _)| u.clone())
    }

    pub fn remove(&self, token: &str) {
        self.map().remove(token);
    }
}

/// Session token from the request cookies.
pub fn cookie_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_string())
}
