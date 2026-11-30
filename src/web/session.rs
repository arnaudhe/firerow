//! Login and logout pages.

use super::*;

#[derive(serde::Deserialize, Default)]
pub(super) struct LoginQuery {
    next: Option<String>,
}

#[derive(serde::Deserialize)]
pub(super) struct LoginForm {
    username: String,
    password: String,
    next: Option<String>,
}

/// Only local paths are accepted as redirect targets.
pub(super) fn safe_next(next: Option<&str>) -> &str {
    next.and_then(local_path).unwrap_or("/")
}

pub(super) fn login_form(st: &AppState, next: &str, error: Option<&str>) -> Response {
    let body = html! {
        form.login method="post" action="/login" {
            h1 { (st.cfg.title) }
            @if let Some(e) = error { div.error { (e) } }
            input type="hidden" name="next" value=(next);
            label { "User" input name="username" autocomplete="username" required autofocus; }
            label { "Password" input type="password" name="password" autocomplete="current-password" required; }
            button type="submit" { "Log in" }
        }
    };
    layout(&st.cfg, &Viewer(None), None, None, "Log in", body)
}

pub(super) async fn login_page(State(st): St, Query(q): Query<LoginQuery>) -> Response {
    if !st.cfg.auth_enabled() {
        return Redirect::to("/").into_response();
    }
    login_form(&st, safe_next(q.next.as_deref()), None)
}

/// Behind an HTTPS proxy (`X-Forwarded-Proto: https`, or `Forwarded:
/// proto=https`), the session cookie is `Secure`: never sent over plain HTTP.
fn secure(headers: &axum::http::HeaderMap) -> &'static str {
    let get = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).unwrap_or_default().to_ascii_lowercase();
    let https = get("x-forwarded-proto").split(',').next().is_some_and(|p| p.trim() == "https")
        || get("forwarded").split([';', ',']).any(|p| p.trim() == "proto=https");
    if https { "; Secure" } else { "" }
}

pub(super) async fn login(State(st): St, headers: axum::http::HeaderMap, Form(f): Form<LoginForm>) -> Page {
    let next = safe_next(f.next.as_deref()).to_string();
    let hash = st.cfg.users.get(&f.username).and_then(|u| u.password.clone());
    let password = f.password;
    // Argon2 is deliberately slow: keep it off the async workers.
    let ok = tokio::task::spawn_blocking(move || auth::verify(hash.as_deref(), &password)).await?;
    if !st.cfg.auth_enabled() || !ok {
        log::warn!("login refused for {:?}", f.username);
        let mut res = login_form(&st, &next, Some("Invalid user or password."));
        *res.status_mut() = StatusCode::UNAUTHORIZED;
        return Ok(res);
    }
    log::info!("login: {}", f.username);
    let token = st.sessions.create(&f.username)?;
    let cookie = format!(
        "{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        auth::COOKIE,
        auth::SESSION_TTL.as_secs(),
        secure(&headers)
    );
    let mut res = Redirect::to(&next).into_response();
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie)?);
    Ok(res)
}

pub(super) async fn logout(State(st): St, req: Request) -> Response {
    if let Some(token) = auth::cookie_token(req.headers()) {
        if let Some(user) = st.sessions.user(&token) {
            log::info!("logout: {user}");
        }
        st.sessions.remove(&token);
    }
    let mut res = Redirect::to("/login").into_response();
    let cookie = format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{}", auth::COOKIE, secure(req.headers()));
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    res
}
