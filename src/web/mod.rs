//! HTTP handlers and HTML rendering.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::{
    Extension, Form, Router,
    extract::{Path, Query, RawPathParams, Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use indexmap::IndexMap;
use maud::{DOCTYPE, Markup, PreEscaped, html};
use rusqlite::Connection;

use crate::auth::{self, Sessions};
use crate::config::{App, Config, FieldType, RowOptions, Step, Totals, ViewKind};
use crate::db::{self, Filter, RelLabels, Row};

pub struct AppState {
    pub cfg: Config,
    pub conn: Mutex<Connection>,
    pub sessions: Sessions,
}

impl AppState {
    /// The database connection. A panic while it was held (a bug) does not
    /// make every later request fail: the connection itself is still usable.
    ///
    /// Queries then run for `user` (`$me` in expressions); `None` for none.
    fn db(&self, user: Option<&str>) -> anyhow::Result<std::sync::MutexGuard<'_, Connection>> {
        let conn = self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        db::set_user(&conn, user)?;
        Ok(conn)
    }
}

/// An app as seen by the current user: `write` is false for read-only users,
/// whose pages show no create / edit / delete / link buttons.
pub struct Ctx<'a> {
    app: &'a App,
    write: bool,
}

impl std::ops::Deref for Ctx<'_> {
    type Target = App;
    fn deref(&self) -> &App {
        self.app
    }
}

impl<'a> Ctx<'a> {
    fn new(root: &Config, app: &'a App, viewer: &Viewer) -> Self {
        Ctx { app, write: root.can_write(app, viewer.0.as_deref()) }
    }
}

/// The logged-in user of the current request (None when auth is disabled).
#[derive(Clone)]
struct Viewer(Option<String>);

type St = State<Arc<AppState>>;

pub fn router(state: Arc<AppState>) -> Router {
    // The pages of an app, behind its access rights.
    let apps = Router::new()
        .route("/a/{app}", get(app_home))
        .route("/a/{app}/v/{view}", get(view_page))
        .route("/a/{app}/t/{table}", get(table_page))
        .route("/a/{app}/t/{table}/{id}", get(record_page))
        .route("/a/{app}/create/{table}", post(create))
        .route("/a/{app}/update/{table}/{id}", post(update))
        .route("/a/{app}/delete/{table}/{id}", post(delete))
        .route("/a/{app}/link/{table}", post(link))
        .route("/a/{app}/unlink/{table}/{id}", post(unlink))
        .route("/a/{app}/set/{table}/{id}", post(set))
        .route_layer(middleware::from_fn_with_state(state.clone(), app_access));
    Router::new()
        .merge(apps)
        .route("/", get(home))
        .route("/assets/{file}", get(asset))
        .route("/api", get(api_apps))
        .route("/api/{app}", get(api_schema))
        .route("/api/{app}/{table}", get(api_list).post(api_create))
        .route("/api/{app}/{table}/{id}", get(api_get).patch(api_update).delete(api_delete))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .layer(middleware::from_fn(log_request))
        .with_state(state)
}

/// One log line per request: method, path, status, time, and the logged-in
/// user. Assets are logged at `debug`, the rest at `info` (`warn` for
/// server errors).
async fn log_request(req: Request, next: Next) -> Response {
    let start = std::time::Instant::now();
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let res = next.run(req).await;
    let status = res.status();
    let level = if status.is_server_error() {
        log::Level::Warn
    } else if path.starts_with("/assets/") {
        log::Level::Debug
    } else {
        log::Level::Info
    };
    let user = match res.extensions().get::<Viewer>() {
        Some(Viewer(Some(u))) => format!(" ({u})"),
        _ => String::new(),
    };
    log::log!(level, "{method} {path} {} {}ms{user}", status.as_u16(), start.elapsed().as_millis());
    res
}

// ---------------------------------------------------------------------------
// Authentication

/// Resolves the session user, sends anonymous visitors to the login page and
/// refuses access to apps the user is not allowed to use.
async fn require_auth(State(st): St, mut req: Request, next: Next) -> Response {
    // Cross-site request forgery: changes only from our own pages.
    let method = req.method().clone();
    let changes = !matches!(method, axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS);
    if changes && !same_origin(req.headers()) {
        return (StatusCode::FORBIDDEN, "Cross-site request refused.").into_response();
    }
    // The API authenticates its requests itself (tokens), and answers in JSON.
    if req.uri().path() == "/api" || req.uri().path().starts_with("/api/") {
        return next.run(req).await;
    }
    let user = auth::cookie_token(req.headers()).and_then(|t| st.sessions.user(&t));
    let path = req.uri().path().to_string();
    if st.cfg.auth_enabled() && user.is_none() && path != "/login" && !path.starts_with("/assets/") {
        let target = req.uri().path_and_query().map_or("/", |p| p.as_str());
        let next = if target == "/" || req.method() != axum::http::Method::GET {
            String::new()
        } else {
            format!("?next={}", urlencoding::encode(target))
        };
        return Redirect::to(&format!("/login{next}")).into_response();
    }
    req.extensions_mut().insert(Viewer(user.clone()));
    let mut res = next.run(req).await;
    res.extensions_mut().insert(Viewer(user)); // for the request log
    res
}

/// Access rights to the app of a page (`/a/{app}/…`), checked after routing on
/// the app name as the handlers read it (percent-decoded), never on the raw
/// path.
async fn app_access(State(st): St, params: RawPathParams, req: Request, next: Next) -> Response {
    let Some((_, name)) = params.iter().find(|(k, _)| *k == "app") else {
        return (StatusCode::FORBIDDEN, "Access denied.").into_response();
    };
    // An unknown app: the handler answers 404.
    let Some(app) = st.cfg.apps.get(name) else { return next.run(req).await };
    let user = req.extensions().get::<Viewer>().and_then(|v| v.0.clone());
    if !st.cfg.can_access(app, user.as_deref()) {
        let body = html! {
            h1 { "Access denied" }
            p { "You are not allowed to use " strong { (app.title()) } "." }
        };
        let mut res = layout(&st.cfg, &Viewer(user), None, None, "Access denied", body);
        *res.status_mut() = StatusCode::FORBIDDEN;
        return res;
    }
    // Read-only users may look, not change (every change is a POST under /a/<app>/).
    if req.method() != axum::http::Method::GET
        && req.method() != axum::http::Method::HEAD
        && !st.cfg.can_write(app, user.as_deref())
    {
        return (StatusCode::FORBIDDEN, "Read-only access: changes are not allowed.").into_response();
    }
    next.run(req).await
}

/// `url` if it is a path of this site, safe to redirect to: a single leading
/// `/`, no backslash (browsers read `/\host` as `//host`), no control
/// characters. Every redirect target taken from a request goes through it.
fn local_path(url: &str) -> Option<&str> {
    let ok =
        url.starts_with('/') && !url.starts_with("//") && !url.contains('\\') && !url.chars().any(char::is_control);
    ok.then_some(url)
}

/// Whether a state-changing request comes from this site: when the browser
/// says where it comes from (`Origin`, else `Referer`), that host must be
/// ours (`Host`, or `X-Forwarded-Host` behind a proxy). Requests without
/// either header (non-browser clients) pass.
fn same_origin(headers: &axum::http::HeaderMap) -> bool {
    let get = |h: &str| headers.get(h).and_then(|v| v.to_str().ok());
    let Some(from) = get("origin").or_else(|| get("referer")) else { return true };
    let authority = from.split_once("://").map_or("", |(_, rest)| rest).split('/').next().unwrap_or("");
    [get("x-forwarded-host"), get("host")].into_iter().flatten().any(|h| h.eq_ignore_ascii_case(authority))
}

/// Any internal error becomes a 500 page.
struct AppError(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for AppError {
    fn from(e: E) -> Self {
        AppError(e.into())
    }
}

impl IntoResponse for AppError {
    /// Details (SQL errors…) go to the server log, not to the browser.
    fn into_response(self) -> Response {
        log::error!("{:#}", self.0);
        (StatusCode::INTERNAL_SERVER_ERROR, "Internal error (details in the server log).").into_response()
    }
}

type Page = Result<Response, AppError>;

/// Looks up the app named in the URL, or returns a 404 page from the handler.
macro_rules! app_or_404 {
    ($st:expr, $name:expr) => {
        match $st.cfg.apps.get(&$name) {
            Some(app) => app,
            None => return not_found("app"),
        }
    };
}

fn not_found(what: &str) -> Page {
    Ok((StatusCode::NOT_FOUND, format!("{what} not found")).into_response())
}

#[derive(serde::Deserialize, Default)]
struct PageQuery {
    sel: Option<String>,
    error: Option<String>,
    /// Record shown in the modal (the error, if any, is shown there).
    open: Option<String>,
    /// Record page requested as a fragment for the modal.
    partial: Option<String>,
    /// Page behind the modal, where its forms return to.
    back: Option<String>,
    /// Selected group of a grouped view (`__null__` = rows without a value).
    g: Option<String>,
}

/// `url` with `key=value` set (replacing a previous value) and no `error`.
fn with_param(url: &str, key: &str, value: &str) -> String {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let prefix = format!("{key}=");
    let mut parts: Vec<String> = query
        .split('&')
        .filter(|p| !p.is_empty() && !p.starts_with(&prefix) && !p.starts_with("error="))
        .map(String::from)
        .collect();
    parts.push(format!("{key}={}", urlencoding::encode(value)));
    format!("{path}?{}", parts.join("&"))
}

/// Current path and query without the `error` parameter: where forms return to.
fn return_url(uri: &Uri) -> String {
    let query: Vec<_> =
        uri.query().unwrap_or("").split('&').filter(|p| !p.is_empty() && !p.starts_with("error=")).collect();
    if query.is_empty() { uri.path().to_string() } else { format!("{}?{}", uri.path(), query.join("&")) }
}

// ---------------------------------------------------------------------------
// Layout

/// Page skeleton: a top bar with the apps as tabs, then a bar with the views
/// of the current app.
fn layout(
    root: &Config,
    viewer: &Viewer,
    app: Option<&App>,
    active: Option<&str>,
    title: &str,
    body: Markup,
) -> Response {
    html! {
        (DOCTYPE)
        html data-theme=[app.and_then(|a| a.theme.as_deref()).or(root.theme.as_deref()).filter(|t| *t != "default")]
             data-accent=[app.and_then(|a| a.color.as_deref()).filter(|c| !c.starts_with('#'))]
             style=[app.and_then(|a| a.color.as_deref()).filter(|c| c.starts_with('#')).map(|c| format!("--accent:{c}"))] {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · " (root.title) }
                link rel="stylesheet" href={ "/assets/app.css?v=" (css_version()) };
                link rel="icon" type="image/svg+xml" href={ "/assets/icon.svg?v=" (icon_version()) };
            }
            body {
                header {
                    a.brand href="/" {
                        img.brand-icon src={ "/assets/icon.svg?v=" (icon_version()) } alt="" width="20" height="20";
                        (root.title)
                    }
                    nav.apps {
                        @for a in root.apps.values().filter(|a| root.can_access(a, viewer.0.as_deref())) {
                            a.active[app.is_some_and(|x| x.name == a.name)] href=(a.base) {
                                span.dot style={ "--dot:" (accent_css(a.color.as_deref())) } {}
                                (a.title())
                            }
                        }
                    }
                    @if let Some(user) = &viewer.0 {
                        form.user method="post" action="/logout" {
                            span.muted { (user) }
                            button.link type="submit" { "Log out" }
                        }
                    }
                }
                @if let Some(app) = app {
                    nav.views {
                        @if !root.can_write(app, viewer.0.as_deref()) {
                            span.readonly title="You can look at the data, not change it" { "Read only" }
                        }
                        a.active[active == Some("")] href=(app.base) { "Overview" }
                        @for (name, view) in &app.views {
                            a.active[active == Some(name.as_str())] href={ (app.base) "/v/" (name) } {
                                (view.title.as_deref().unwrap_or(name))
                            }
                        }
                    }
                }
                main { (body) }
                @if app.is_some() {
                    dialog #record-modal aria-label="Record" {
                        div.modal-inner {
                            div.modal-bar {
                                a.modal-full data-full href="#" title="Open as a full page" { (PreEscaped(ICON_EXPAND)) "Full page" }
                                button.modal-close type="button" aria-label="Close" { "×" }
                            }
                            // Initial focus on the content (not on the first link, with a ring).
                            div.modal-body tabindex="-1" autofocus {}
                        }
                    }
                }
                script src={ "/assets/app.js?v=" (js_version()) } {}
            }
        }
    }
    .into_response()
}

/// Error of the last form. When a modal is open, the error belongs to it.
fn error_banner(q: &PageQuery) -> Markup {
    html! { @if let (Some(e), None) = (&q.error, &q.open) { div.error { (e) } } }
}

// ---------------------------------------------------------------------------
// Forms

// ---------------------------------------------------------------------------
// Values

// ---------------------------------------------------------------------------
// Pages

mod api;
mod assets;
mod forms;
mod render;
mod session;
mod views;

use api::*;
use assets::*;
use forms::*;
use render::*;
use session::*;
use views::*;

#[cfg(test)]
mod tests {
    use super::{local_path, same_origin};
    use axum::http::HeaderMap;

    #[test]
    fn redirects_stay_on_the_site() {
        assert_eq!(local_path("/a/org/v/events?g=x"), Some("/a/org/v/events?g=x"));
        for bad in ["//evil.example", "/\\evil.example", "/x\\y", "https://evil.example", "evil", "/x\ny", ""] {
            assert_eq!(local_path(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn origin_check() {
        let h = |pairs: &[(&'static str, &'static str)]| {
            let mut m = HeaderMap::new();
            for (k, v) in pairs {
                m.insert(*k, v.parse().unwrap());
            }
            m
        };
        assert!(same_origin(&h(&[("host", "localhost:8080")]))); // no Origin: non-browser client
        assert!(same_origin(&h(&[("host", "localhost:8080"), ("origin", "http://localhost:8080")])));
        assert!(same_origin(&h(&[
            ("host", "x"),
            ("x-forwarded-host", "data.example.org"),
            ("origin", "https://data.example.org")
        ])));
        assert!(same_origin(&h(&[("host", "localhost:8080"), ("referer", "http://localhost:8080/a/org")])));
        assert!(!same_origin(&h(&[("host", "localhost:8080"), ("origin", "http://evil.example")])));
        assert!(!same_origin(&h(&[("host", "localhost:8080"), ("origin", "null")])));
        assert!(!same_origin(&h(&[("host", "localhost:8080"), ("referer", "http://localhost:8080.evil.example/")])));
    }
}
