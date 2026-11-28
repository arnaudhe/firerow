//! HTTP handlers and HTML rendering.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::{
    Extension, Form, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use maud::{DOCTYPE, Markup, PreEscaped, html};
use indexmap::IndexMap;
use rusqlite::Connection;

use crate::auth::{self, Sessions};
use crate::config::{App, Config, FieldType, RowOptions, Step, ViewKind};
use crate::db::{self, Filter, RelLabels, Row};

pub struct AppState {
    pub cfg: Config,
    pub conn: Mutex<Connection>,
    pub sessions: Sessions,
}

impl AppState {
    /// The database connection. A panic while it was held (a bug) does not
    /// make every later request fail: the connection itself is still usable.
    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
    Router::new()
        .route("/", get(home))
        .route("/a/{app}", get(app_home))
        .route("/a/{app}/v/{view}", get(view_page))
        .route("/a/{app}/t/{table}", get(table_page))
        .route("/a/{app}/t/{table}/{id}", get(record_page))
        .route("/a/{app}/create/{table}", post(create))
        .route("/a/{app}/update/{table}/{id}", post(update))
        .route("/a/{app}/delete/{table}/{id}", post(delete))
        .route("/a/{app}/link/{table}", post(link))
        .route("/a/{app}/unlink/{table}/{id}", post(unlink))
        .route("/assets/{file}", get(asset))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .layer(middleware::from_fn_with_state(state.clone(), require_auth))
        .with_state(state)
}

// ---------------------------------------------------------------------------
// Authentication

/// Resolves the session user, sends anonymous visitors to the login page and
/// refuses access to apps the user is not allowed to use.
async fn require_auth(State(st): St, mut req: Request, next: Next) -> Response {
    // Cross-site request forgery: changes only from our own pages.
    if req.method() == axum::http::Method::POST && !same_origin(req.headers()) {
        return (StatusCode::FORBIDDEN, "Cross-site request refused.").into_response();
    }
    let user = auth::cookie_token(req.headers()).and_then(|t| st.sessions.user(&t));
    let path = req.uri().path().to_string();
    if st.cfg.auth_enabled() && user.is_none() && path != "/login" && !path.starts_with("/assets/") {
        let target = req.uri().path_and_query().map_or("/", |p| p.as_str());
        let next = if target == "/" || req.method() != axum::http::Method::GET { String::new() } else { format!("?next={}", urlencoding::encode(target)) };
        return Redirect::to(&format!("/login{next}")).into_response();
    }
    if let Some(app) = path.strip_prefix("/a/").and_then(|r| r.split('/').next()) {
        if let Some(app) = st.cfg.apps.get(app) {
            // Read-only users may look, not change (every change is a POST under /a/<app>/).
            if req.method() == axum::http::Method::POST && st.cfg.can_access(app, user.as_deref())
                && !st.cfg.can_write(app, user.as_deref())
            {
                return (StatusCode::FORBIDDEN, "Read-only access: changes are not allowed.").into_response();
            }
            if !st.cfg.can_access(app, user.as_deref()) {
                let body = html! {
                    h1 { "Access denied" }
                    p { "You are not allowed to use " strong { (app.title()) } "." }
                };
                let mut res = layout(&st.cfg, &Viewer(user), None, None, "Access denied", body);
                *res.status_mut() = StatusCode::FORBIDDEN;
                return res;
            }
        }
    }
    req.extensions_mut().insert(Viewer(user));
    next.run(req).await
}

#[derive(serde::Deserialize, Default)]
struct LoginQuery {
    next: Option<String>,
}

#[derive(serde::Deserialize)]
struct LoginForm {
    username: String,
    password: String,
    next: Option<String>,
}

/// Only local paths are accepted as redirect targets.
fn safe_next(next: Option<&str>) -> &str {
    next.and_then(local_path).unwrap_or("/")
}

/// `url` if it is a path of this site, safe to redirect to: a single leading
/// `/`, no backslash (browsers read `/\host` as `//host`), no control
/// characters. Every redirect target taken from a request goes through it.
fn local_path(url: &str) -> Option<&str> {
    let ok = url.starts_with('/')
        && !url.starts_with("//")
        && !url.contains('\\')
        && !url.chars().any(char::is_control);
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

fn login_form(st: &AppState, next: &str, error: Option<&str>) -> Response {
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

async fn login_page(State(st): St, Query(q): Query<LoginQuery>) -> Response {
    if !st.cfg.auth_enabled() {
        return Redirect::to("/").into_response();
    }
    login_form(&st, safe_next(q.next.as_deref()), None)
}

async fn login(State(st): St, Form(f): Form<LoginForm>) -> Page {
    let next = safe_next(f.next.as_deref()).to_string();
    let hash = st.cfg.users.get(&f.username).map(|u| u.password.clone());
    let password = f.password;
    // Argon2 is deliberately slow: keep it off the async workers.
    let ok = tokio::task::spawn_blocking(move || auth::verify(hash.as_deref(), &password)).await?;
    if !st.cfg.auth_enabled() || !ok {
        let mut res = login_form(&st, &next, Some("Invalid user or password."));
        *res.status_mut() = StatusCode::UNAUTHORIZED;
        return Ok(res);
    }
    let token = st.sessions.create(&f.username)?;
    let cookie = format!(
        "{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}",
        auth::COOKIE,
        auth::SESSION_TTL.as_secs()
    );
    let mut res = Redirect::to(&next).into_response();
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie)?);
    Ok(res)
}

async fn logout(State(st): St, req: Request) -> Response {
    if let Some(token) = auth::cookie_token(req.headers()) {
        st.sessions.remove(&token);
    }
    let mut res = Redirect::to("/login").into_response();
    let cookie = format!("{}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0", auth::COOKIE);
    res.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).unwrap());
    res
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
        eprintln!("error: {:#}", self.0);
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
    let query: Vec<_> = uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty() && !p.starts_with("error="))
        .collect();
    if query.is_empty() {
        uri.path().to_string()
    } else {
        format!("{}?{}", uri.path(), query.join("&"))
    }
}

// ---------------------------------------------------------------------------
// Layout

/// Styles: the base, then every theme (each scoped to `[data-theme=...]`).
const CSS: &str = concat!(
    include_str!("assets/app.css"),
    include_str!("assets/themes/geek.css"),
    include_str!("assets/themes/classy.css"),
    include_str!("assets/themes/soft.css"),
);

const ICON_EDIT: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z"/></svg>"#;
const ICON_TRASH: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 6h18M8 6V4h8v2M19 6l-1 14H6L5 6M10 11v6M14 11v6"/></svg>"#;
const ICON_LINK: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7"/><path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7"/></svg>"#;
const ICON_UNLINK: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6 6 18"/></svg>"#;

const ICON_SEARCH: &str = r#"<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true"><circle cx="11" cy="11" r="6.5"/><path d="m16 16 4.5 4.5"/></svg>"#;

const ICON_PLUS: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>"#;

/// Two diagonal arrows pointing out (expand to full page).
const ICON_EXPAND: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7"/></svg>"#;

const ICON_OPEN: &str = r#"<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M7 17 17 7M9 7h8v8"/></svg>"#;


/// Columns and split lists: the filter box.
const JS: &str = include_str!("assets/app.js");
/// The application icon (a flame cut into table rows).
const ICON: &str = include_str!("assets/icon.svg");

/// Short content hash, used as a version in asset URLs so they can be cached for good.
fn content_hash(content: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut h);
    format!("{:08x}", h.finish() as u32)
}

fn css_version() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| content_hash(CSS))
}

fn icon_version() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| content_hash(ICON))
}

fn js_version() -> &'static str {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| content_hash(JS))
}

/// `/assets/app.css` and `/assets/app.js`, compiled into the binary.
async fn asset(Path(file): Path<String>) -> Response {
    let (body, mime) = match file.as_str() {
        "app.css" => (CSS, "text/css; charset=utf-8"),
        "app.js" => (JS, "text/javascript; charset=utf-8"),
        "icon.svg" => (ICON, "image/svg+xml"),
        _ => return (StatusCode::NOT_FOUND, "not found").into_response(),
    };
    (
        [(header::CONTENT_TYPE, mime), (header::CACHE_CONTROL, "public, max-age=31536000, immutable")],
        body,
    )
        .into_response()
}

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

/// Link columns whose value is imposed by the context of a create form:
/// `("parent_id", Some(3))`, `("year", Some(7))`, `("parent_id", None)` (root)…
type Fixed = Vec<(String, Option<i64>)>;

fn fixed_value(fixed: &Fixed, col: &str) -> Option<Option<i64>> {
    fixed.iter().find(|(c, _)| c == col).map(|(_, v)| *v)
}

fn input_type(kind: FieldType) -> &'static str {
    match kind {
        FieldType::String | FieldType::Relation | FieldType::Enum => "text",
        FieldType::Url => "url",
        FieldType::Number => "number",
        FieldType::Date => "date",
        FieldType::Datetime => "datetime-local",
    }
}

/// Drop-down listing every row of `target`.
fn row_select(
    cfg: &Ctx,
    conn: &Connection,
    name: &str,
    target: &str,
    required: bool,
    empty_label: &str,
    autofocus: bool,
    selected: Option<i64>,
    exclude: &dyn Fn(i64) -> bool,
) -> Result<Markup, AppError> {
    let rows: Vec<(i64, String)> = db::labels(conn, cfg, target)?.into_iter().filter(|(id, _)| !exclude(*id)).collect();
    Ok(html! {
        select name=(name) required[required] autofocus[autofocus] {
            @if !required { option value="" { (empty_label) } }
            @if required && rows.is_empty() { option value="" disabled selected { "(no " (cfg.table_label(target)) ")" } }
            @for (id, label) in &rows { option value=(id) selected[selected == Some(*id)] { (label) } }
        }
    })
}

/// Unique id for a dialog of the page.
fn dialog_id(prefix: &str) -> String {
    static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    format!("{prefix}-{}", NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// A button opening a form in a modal dialog (invoker commands, with a JS
/// fallback for browsers without them).
struct ModalForm<'a> {
    id: String,
    button: Markup,
    button_class: &'a str,
    eyebrow: &'a str,
    title: &'a str,
    action: String,
    body: Markup,
    submit: &'a str,
    danger: bool,
}

fn modal_form(m: ModalForm) -> Markup {
    let id = &m.id;
    html! {
        button class=(m.button_class) type="button" commandfor=(id) command="show-modal" { (m.button) }
        dialog.form-modal id=(id) aria-labelledby={ (id) "-title" } {
            form.create method="post" action=(m.action) {
                div.fm-head {
                    div {
                        div.fm-eyebrow.danger[m.danger] { (m.eyebrow) }
                        h2 id={ (id) "-title" } { (m.title) }
                    }
                    button.modal-close type="button" commandfor=(id) command="close" aria-label="Close" { "×" }
                }
                div.fm-body { (m.body) }
                div.fm-foot {
                    button.secondary type="button" commandfor=(id) command="close" { "Cancel" }
                    button.danger[m.danger] type="submit" { (m.submit) }
                }
            }
        }
    }
}

fn create_form(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    fixed: &Fixed,
    return_to: &str,
) -> Result<Markup, AppError> {
    record_form(cfg, conn, table, fixed, return_to, None)
}

/// Value of a field as an input value.
fn input_value(kind: FieldType, v: &rusqlite::types::Value) -> String {
    let s = db::show(v);
    match kind {
        // `datetime-local` wants `YYYY-MM-DDTHH:MM[:SS]`.
        FieldType::Datetime => s.replacen(' ', "T", 1),
        _ => s,
    }
}

/// Create form (`edit = None`) or edit form of `edit`, behind a button.
fn record_form(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    fixed: &Fixed,
    return_to: &str,
    edit: Option<&Row>,
) -> Result<Markup, AppError> {
    use rusqlite::types::Value;
    if !cfg.write {
        return Ok(html! {}); // read-only user
    }
    let t = &cfg.tables[table];
    let hidden_value = |v: Option<i64>| v.map(|v| v.to_string()).unwrap_or_default();
    let recursive = t.is_recursive(table);

    // In a recursive table, a record cannot move under itself (or below it:
    // checked when saving).
    let not_self = |id: i64| edit.is_some_and(|e| recursive && e.id == id);
    let parent = match (&t.parent, fixed_value(fixed, "parent_id")) {
        (None, _) => html! {},
        (Some(_), Some(v)) => html! { input type="hidden" name="_parent" value=(hidden_value(v)); },
        (Some(ptable), None) => html! {
            label {
                (cfg.parent_label(table))
                (row_select(cfg, conn, "_parent", ptable, !recursive, "— none —", true,
                    edit.and_then(|e| e.parent_id), &not_self)?)
            }
        },
    };
    // The first visible control gets the focus when the form opens.
    let mut first = !matches!((&t.parent, fixed_value(fixed, "parent_id")), (Some(_), None));
    let mut inputs = vec![];
    for (i, (name, def)) in t.fields.iter().enumerate() {
        let f = def;
        if f.is_computed() {
            continue;
        }
        if let Some(v) = fixed_value(fixed, name) {
            inputs.push(html! { input type="hidden" name=(name) value=(hidden_value(v)); });
            continue;
        }
        let current = edit.map(|e| &e.values[i]).filter(|v| **v != Value::Null);
        let focus = std::mem::replace(&mut first, false);
        let control = match (&f.table, f.kind) {
            (Some(target), _) => {
                let sel = match current { Some(Value::Integer(id)) => Some(*id), _ => None };
                row_select(cfg, conn, name, target, f.required, "—", focus, sel, &|_| false)?
            }
            (None, FieldType::Enum) => {
                let sel = current.map(db::show);
                html! {
                    select name=(name) required[f.required] autofocus[focus] {
                        @if !f.required { option value="" { "—" } }
                        @for o in f.options() {
                            option value=(o.value) selected[sel.as_deref() == Some(o.value)] { (o.label) }
                        }
                    }
                }
            }
            (None, _) => html! {
                input type=(input_type(f.kind)) name=(name) required[f.required] autofocus[focus]
                    step=[(f.kind == FieldType::Number).then_some("any")]
                    value=[current.map(|v| input_value(f.kind, v))];
            },
        };
        inputs.push(html! {
            label { (f.label_or(name)) @if f.required { " *" } (control) }
        });
    }
    let body = html! {
        input type="hidden" name="_return" value=(return_to);
        (parent)
        @for i in inputs { (i) }
    };
    Ok(match edit {
        None => modal_form(ModalForm {
            id: dialog_id("create"),
            button: html! { (PreEscaped(ICON_PLUS)) "Create" },
            button_class: "create-btn",
            eyebrow: "New record",
            title: cfg.table_label(table),
            action: format!("{}/create/{table}", cfg.base),
            body,
            submit: "Create",
            danger: false,
        }),
        Some(row) => {
            let label = row.display();
            modal_form(ModalForm {
                id: dialog_id("edit"),
                button: html! { (PreEscaped(ICON_EDIT)) "Edit" },
                button_class: "tool-btn",
                eyebrow: "Edit record",
                title: &label,
                action: format!("{}/update/{table}/{}", cfg.base, row.id),
                body,
                submit: "Save",
                danger: false,
            })
        }
    })
}

/// Delete button and confirmation, listing what goes with the record.
fn delete_form(cfg: &Ctx, conn: &Connection, table: &str, row: &Row, after: &str) -> Result<Markup, AppError> {
    if !cfg.write {
        return Ok(html! {});
    }
    let plan = db::delete_plan(conn, cfg, table, row.id)?;
    let label = row.display();
    let also: Vec<(String, usize)> = plan
        .deleted
        .iter()
        .skip(1)
        .map(|(t, ids)| (cfg.table_label(t).to_string(), ids.len()))
        .chain(plan.deleted.first().filter(|(_, ids)| ids.len() > 1).map(|(t, ids)| (cfg.table_label(t).to_string(), ids.len() - 1)))
        .collect();
    let body = html! {
        input type="hidden" name="_return" value=(after);
        p { "Delete " strong { (label) } " ?" }
        @if !also.is_empty() {
            div.impact {
                div.impact-title { "Also deleted" }
                ul { @for (t, n) in &also { li { strong { (n) } " " (t) } } }
            }
        }
        @if !plan.unlinked.is_empty() {
            div.impact.soft {
                div.impact-title { "Kept, without their link" }
                ul {
                    @for (t, f, n) in &plan.unlinked {
                        @let fl = cfg.tables[t].fields[f.as_str()].label_or(f);
                        li { strong { (n) } " " (cfg.table_label(t)) " lose their " (fl) }
                    }
                }
            }
        }
        p.muted { "This cannot be undone." }
    };
    Ok(modal_form(ModalForm {
        id: dialog_id("delete"),
        button: html! { (PreEscaped(ICON_TRASH)) "Delete" },
        button_class: "tool-btn danger-text",
        eyebrow: "Delete record",
        title: &label,
        action: format!("{}/delete/{table}/{}", cfg.base, row.id),
        body,
        submit: "Delete",
        danger: true,
    }))
}

/// Link button: attach an existing row of `table` to the record `to` through `col`.
fn link_form(cfg: &Ctx, conn: &Connection, table: &str, col: &str, to: i64, here: &str) -> Result<Markup, AppError> {
    if !cfg.write {
        return Ok(html! {});
    }
    // Rows already linked to `to`, and (recursive parent) `to` and its ancestors, are left out.
    let mut excluded: std::collections::HashSet<i64> = db::ids_where(conn, cfg, table, col, to)?.into_iter().collect();
    if col == "parent_id" {
        let mut cur = Some(to);
        while let Some(id) = cur {
            if !excluded.insert(id) {
                break;
            }
            cur = db::parent_of(conn, cfg, table, id)?.flatten();
        }
    }
    let candidates: Vec<(i64, String)> =
        db::labels(conn, cfg, table)?.into_iter().filter(|(id, _)| !excluded.contains(id)).collect();
    let (name, _) = cfg.link_label(table, col);
    let body = html! {
        input type="hidden" name="_return" value=(here);
        input type="hidden" name="_col" value=(col);
        input type="hidden" name="_to" value=(to);
        label {
            (cfg.table_label(table))
            select name="_row" required autofocus {
                @if candidates.is_empty() { option value="" disabled selected { "(nothing to link)" } }
                @for (id, label) in &candidates { option value=(id) { (label) } }
            }
        }
    };
    Ok(modal_form(ModalForm {
        id: dialog_id("link"),
        button: html! { (PreEscaped(ICON_LINK)) "Link" },
        button_class: "tool-btn",
        eyebrow: "Link existing",
        title: &name,
        action: format!("{}/link/{table}", cfg.base),
        body,
        submit: "Link",
        danger: false,
    }))
}

async fn create(
    State(st): St,
    Path((app, table)): Path<(String, String)>,
    Form(form): Form<Vec<(String, String)>>,
) -> Page {
    let cfg = app_or_404!(st, app);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let form: HashMap<String, String> = form.into_iter().collect();
    let back = form_back(&form, format!("{}/t/{table}", cfg.base));
    let Ok(parent_id) = form_id(&form, "_parent") else { return Ok(redirect_error(&back, "invalid parent")) };
    let conn = st.db();
    Ok(done(&back, db::insert(&conn, cfg, &table, parent_id, &form).map(|_| ())))
}

/// Local `_return` of a submitted form, or `default`.
fn form_back(form: &HashMap<String, String>, default: String) -> String {
    form.get("_return").and_then(|r| local_path(r)).map(String::from).unwrap_or(default)
}

fn form_id(form: &HashMap<String, String>, key: &str) -> Result<Option<i64>, ()> {
    match form.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => s.parse().map(Some).map_err(|_| ()),
    }
}

fn done(back: &str, res: Result<(), String>) -> Response {
    match res {
        Ok(()) => Redirect::to(back).into_response(),
        Err(e) => redirect_error(back, &e),
    }
}

async fn update(
    State(st): St,
    Path((app, table, id)): Path<(String, String, i64)>,
    Form(form): Form<Vec<(String, String)>>,
) -> Page {
    let cfg = app_or_404!(st, app);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let form: HashMap<String, String> = form.into_iter().collect();
    let back = form_back(&form, format!("{}/t/{table}/{id}", cfg.base));
    let Ok(parent_id) = form_id(&form, "_parent") else { return Ok(redirect_error(&back, "invalid parent")) };
    let conn = st.db();
    Ok(done(&back, db::update(&conn, cfg, &table, id, parent_id, &form)))
}

async fn delete(
    State(st): St,
    Path((app, table, id)): Path<(String, String, i64)>,
    Form(form): Form<Vec<(String, String)>>,
) -> Page {
    let cfg = app_or_404!(st, app);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let form: HashMap<String, String> = form.into_iter().collect();
    let back = form_back(&form, format!("{}/t/{table}", cfg.base));
    let conn = st.db();
    Ok(done(&back, db::delete(&conn, cfg, &table, id).map_err(|e| e.to_string())))
}

/// Attach the row `_row` of `table` to `_to` through the link column `_col`.
async fn link(
    State(st): St,
    Path((app, table)): Path<(String, String)>,
    Form(form): Form<Vec<(String, String)>>,
) -> Page {
    let cfg = app_or_404!(st, app);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let form: HashMap<String, String> = form.into_iter().collect();
    let back = form_back(&form, format!("{}/t/{table}", cfg.base));
    let (Ok(Some(row)), Ok(Some(to))) = (form_id(&form, "_row"), form_id(&form, "_to")) else {
        return Ok(redirect_error(&back, "nothing to link"));
    };
    let col = form.get("_col").map(String::as_str).unwrap_or("");
    let conn = st.db();
    Ok(done(&back, db::set_link(&conn, cfg, &table, row, col, Some(to))))
}

/// Clear the link column `_col` of a row.
async fn unlink(
    State(st): St,
    Path((app, table, id)): Path<(String, String, i64)>,
    Form(form): Form<Vec<(String, String)>>,
) -> Page {
    let cfg = app_or_404!(st, app);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let form: HashMap<String, String> = form.into_iter().collect();
    let back = form_back(&form, format!("{}/t/{table}/{id}", cfg.base));
    let col = form.get("_col").map(String::as_str).unwrap_or("");
    let conn = st.db();
    Ok(done(&back, db::set_link(&conn, cfg, &table, id, col, None)))
}

fn redirect_error(back: &str, msg: &str) -> Response {
    let sep = if back.contains('?') { '&' } else { '?' };
    Redirect::to(&format!("{back}{sep}error={}", urlencoding::encode(msg))).into_response()
}

// ---------------------------------------------------------------------------
// Values

/// CSS color of an enum option: palette name or `#hex` (validated at load).
fn color_css(color: &str) -> String {
    if color.starts_with('#') { color.to_string() } else { format!("var(--c-{color})") }
}

/// CSS color of an app accent (default: orange).
fn accent_css(color: Option<&str>) -> String {
    match color {
        Some(c) if c.starts_with('#') => c.to_string(),
        Some(c) => format!("var(--a-{c})"),
        None => "var(--a-orange)".to_string(),
    }
}

fn badge(label: &str, color: &str) -> Markup {
    html! { span.badge style={ "--c:" (color_css(color)) } { (label) } }
}

/// A field value: enums as colored badges, relations as the referenced row
/// label (a link when `link` is set), datetimes without seconds.
fn value(cfg: &Ctx, table: &str, row: &Row, i: usize, rels: &RelLabels, link: bool) -> Markup {
    use rusqlite::types::Value;
    let v = &row.values[i];
    let f = &cfg.tables[table].fields[i];
    match (rels.get(&i), v) {
        (Some((target, labels)), Value::Integer(id)) => {
            let label = labels.get(id).cloned().unwrap_or_else(|| format!("#{id}"));
            if link {
                html! { a href={ (cfg.base) "/t/" (target) "/" (id) } { (label) } }
            } else {
                html! { (label) }
            }
        }
        (_, Value::Text(t)) if f.kind == FieldType::Enum => match f.option(t) {
            Some(o) => badge(o.label, o.color),
            None => badge(t, "gray"),
        },
        (_, Value::Text(t)) if f.kind == FieldType::Url => {
            // Shown without the scheme and trailing slash, shortened if long.
            let short = t.split_once("://").map_or(t.as_str(), |(_, r)| r).trim_end_matches('/');
            let short = if short.chars().count() > 48 {
                format!("{}…", short.chars().take(47).collect::<String>())
            } else {
                short.to_string()
            };
            // Only http(s) URLs are stored, so the link is safe to follow.
            let safe = t.starts_with("http://") || t.starts_with("https://");
            if link && safe {
                html! { a.ext href=(t) target="_blank" rel="noopener noreferrer" title=(t) { (short) " ↗" } }
            } else {
                html! { span.ext title=(t) { (short) } }
            }
        }
        (_, Value::Text(t)) if f.kind == FieldType::Datetime => {
            html! { (t.strip_suffix(":00").filter(|s| s.len() == 16).unwrap_or(t)) }
        }
        _ => html! { (db::show(v)) },
    }
}

fn cell(cfg: &Ctx, table: &str, row: &Row, i: usize, rels: &RelLabels) -> Markup {
    value(cfg, table, row, i, rels, true)
}

/// Fields of one record as a grid of label / value pairs (no table, no background).
fn record_fields(cfg: &Ctx, conn: &Connection, table: &str, row: &Row) -> Result<Markup, AppError> {
    let t = &cfg.tables[table];
    let rels = db::relation_labels(conn, cfg, table)?;
    let parent = match (&t.parent, row.parent_id) {
        (Some(pt), Some(pid)) => db::get(conn, cfg, pt, pid)?.map(|p| (pt, pid, p.display())),
        _ => None,
    };
    Ok(html! {
        dl.record {
            @if let Some((pt, pid, plabel)) = &parent {
                div { dt { (cfg.parent_label(table)) } dd { a href={ (cfg.base) "/t/" (pt) "/" (pid) } { (plabel) } } }
            }
            @for (i, (name, def)) in t.fields.iter().enumerate() {
                div {
                    dt { (def.label_or(name)) }
                    @if row.values[i] == rusqlite::types::Value::Null {
                        dd.none { "—" }
                    } @else {
                        dd { (cell(cfg, table, row, i, &rels)) }
                    }
                }
            }
        }
    })
}

/// Fields that make up the row label (`display: "{name}"`, or the first field
/// without `display`): redundant next to the label column.
fn label_fields(t: &crate::config::Table) -> Vec<&str> {
    match &t.display {
        None => t.fields.keys().next().map(|k| vec![k.as_str()]).unwrap_or_default(),
        Some(d) => match d.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
            Some(f) if !f.contains(['{', '}']) => vec![f],
            _ => vec![],
        },
    }
}

/// A column of a table card.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Col {
    /// The row label (`display`), linking to the record.
    Label,
    /// The parent row.
    Parent,
    Field(usize),
}

/// Columns of a table card. `columns` lists fields; with the keyword
/// `display` or `parent` in it, exactly the listed columns are shown, in that
/// order; otherwise the label and the parent come first. `hide` is the link
/// column pointing to the record a child table belongs to.
fn table_columns(t: &crate::config::Table, columns: Option<&[String]>, hide: Option<&str>) -> Vec<Col> {
    let keyword = |c: &str, k: &str| c == k && !t.fields.contains_key(k);
    let explicit = columns.is_some_and(|cols| cols.iter().any(|c| keyword(c, "display") || keyword(c, "parent")));
    let parent_ok = t.parent.is_some() && hide != Some("parent_id");
    let field = |c: &str| t.fields.get_index_of(c).filter(|_| Some(c) != hide).map(Col::Field);
    match columns {
        Some(cols) if explicit => cols
            .iter()
            .filter_map(|c| match c.as_str() {
                c if keyword(c, "display") => Some(Col::Label),
                c if keyword(c, "parent") => parent_ok.then_some(Col::Parent),
                c => field(c),
            })
            .collect(),
        _ => {
            let mut out = vec![Col::Label];
            if parent_ok {
                out.push(Col::Parent);
            }
            match columns {
                Some(cols) => out.extend(cols.iter().filter_map(|c| field(c))),
                None => out.extend(t.fields.keys().filter_map(|c| field(c))),
            }
            out
        }
    }
}

/// Rows of a table in a card: title, row count and filter in the header,
/// sortable columns, clickable rows and the create form in the footer.
/// `hide` is the link column not to show (the record the rows belong to).
#[allow(clippy::too_many_arguments)]
fn table_card(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    title: Option<Markup>,
    rows: &[Row],
    columns: Option<&[String]>,
    hide: Option<&str>,
    sort: Option<(&str, bool)>,
    form: Markup,
    // (link column, return url, label of the record the rows are linked to)
    unlink: Option<(&str, &str, &str)>,
) -> Result<Markup, AppError> {
    let t = &cfg.tables[table];
    let unlink = unlink.filter(|_| cfg.write);
    let rels = db::relation_labels(conn, cfg, table)?;
    let skip = label_fields(t);
    let field_name = |i: usize| t.fields.get_index(i).unwrap().0.as_str();
    let cols = table_columns(t, columns, hide);
    let has_label = cols.contains(&Col::Label);
    // Next to the label column, the fields making up the label are redundant.
    let cols: Vec<Col> = cols
        .into_iter()
        .filter(|c| !matches!(c, Col::Field(i) if has_label && skip.contains(&field_name(*i))))
        .collect();
    let parent_col = t.parent.as_ref().filter(|_| cols.contains(&Col::Parent));
    let parents: HashMap<i64, String> = match parent_col {
        Some(p) => db::labels(conn, cfg, p)?.into_iter().collect(),
        None => HashMap::new(),
    };
    let label_head = match skip.as_slice() {
        [f] => t.fields[*f].label_or(f).to_string(),
        _ => "Name".to_string(),
    };
    let sorted = |name: &str| match sort {
        Some((s, desc)) if s == name => Some(if desc { "descending" } else { "ascending" }),
        _ => None,
    };
    let is_num = |i: usize| t.fields[i].kind == FieldType::Number;
    Ok(html! {
        div.tcard {
            div.tcard-head {
                div.tcard-title {
                    @if let Some(title) = title { (title) }
                    span.pill { (rows.len()) }
                }
                div.tcard-actions {
                    input.tfilter type="search" placeholder="Filter…" aria-label="Filter rows" hidden;
                    button.search-btn type="button" title="Filter" aria-label="Filter" aria-expanded="false" {
                        (PreEscaped(ICON_SEARCH))
                    }
                    (form)
                }
            }
            @if rows.is_empty() {
                div.tempty { "No " (cfg.table_label(table).to_lowercase()) " yet." }
            } @else {
                div.tscroll {
                    table.grid {
                        thead { tr {
                            @for c in &cols {
                                @match c {
                                    Col::Label => th data-col aria-sort=[sorted(skip.first().copied().unwrap_or(""))] { (label_head) },
                                    Col::Parent => th data-col { (cfg.parent_label(table)) },
                                    Col::Field(i) => {
                                        @let (name, def) = t.fields.get_index(*i).unwrap();
                                        th.num[is_num(*i)] data-col aria-sort=[sorted(name)] {
                                            (def.label_or(name))
                                        }
                                    }
                                }
                            }
                            @if unlink.is_some() { th.act {} }
                        } }
                        tbody {
                            @for r in rows {
                                @let href = format!("{}/t/{table}/{}", cfg.base, r.id);
                                tr data-href=(href) {
                                    @for c in &cols {
                                        @match c {
                                            Col::Label => td.first { a href=(href) { (r.display()) } },
                                            Col::Parent => td {
                                                @if let (Some(ptable), Some((pid, plabel))) = (parent_col, r.parent_id.and_then(|p| parents.get(&p).map(|l| (p, l)))) {
                                                    a href={ (cfg.base) "/t/" (ptable) "/" (pid) } { (plabel) }
                                                }
                                            },
                                            Col::Field(i) => td.num[is_num(*i)] { (cell(cfg, table, r, *i, &rels)) },
                                        }
                                    }
                                    @if let Some((col, back, from)) = unlink {
                                        td.act {
                                            form.unlink method="post" action={ (cfg.base) "/unlink/" (table) "/" (r.id) } {
                                                input type="hidden" name="_col" value=(col);
                                                input type="hidden" name="_return" value=(back);
                                                @let tip = format!("Unlink from {from}");
                                                button.unlink type="submit" title=(tip) aria-label=(tip) { (PreEscaped(ICON_UNLINK)) }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Pages

/// List of apps (or the only app directly).
async fn home(State(st): St, Extension(viewer): Extension<Viewer>) -> Page {
    let root = &st.cfg;
    let apps: Vec<&App> = root.apps.values().filter(|a| root.can_access(a, viewer.0.as_deref())).collect();
    if let [only] = apps.as_slice() {
        return Ok(Redirect::to(&only.base).into_response());
    }
    let body = html! {
        section.ov-hero {
            div.ov-eyebrow { "Welcome" @if let Some(u) = &viewer.0 { ", " (u) } }
            h1 { (root.title) }
            p.ov-desc { "Choose an application." }
        }
        @if apps.is_empty() { p.muted { "No application is available to you." } }
        div.ov-grid {
            @for app in &apps {
                a.ov-app href=(app.base) style={ "--app:" (accent_css(app.color.as_deref())) } {
                    strong { span.dot {} (app.title()) }
                    @if let Some(d) = &app.description { p { (d) } }
                    div.muted { (plural(app.tables.len(), "table")) " · " (plural(app.views.len(), "view")) }
                }
            }
        }
    };
    Ok(layout(root, &viewer, None, None, "Home", body))
}

/// Overview of an app: what it holds, its views and its tables.
async fn app_home(State(st): St, Extension(viewer): Extension<Viewer>, Path(app): Path<String>) -> Page {
    let cfg = &Ctx::new(&st.cfg, app_or_404!(st, app), &viewer);
    let conn = st.db();
    let counts: Vec<(&str, i64)> = cfg
        .tables
        .keys()
        .map(|t| Ok((t.as_str(), db::count(&conn, cfg, t)?)))
        .collect::<Result<_, AppError>>()?;
    let total: i64 = counts.iter().map(|(_, n)| n).sum();
    let count_of = |t: &str| counts.iter().find(|(n, _)| *n == t).map_or(0, |(_, n)| *n);
    let n = |x: i64| format_count(x);

    let body = html! {
        section.ov-hero {
            div.ov-eyebrow { "Application" }
            h1 { (cfg.title()) }
            @if let Some(d) = &cfg.description { p.ov-desc { (d) } }
            div.ov-stats {
                div.ov-stat { strong { (n(total)) } span { (if total == 1 { "record" } else { "records" }) } }
                div.ov-stat { strong { (cfg.tables.len()) } span { (if cfg.tables.len() == 1 { "table" } else { "tables" }) } }
                div.ov-stat { strong { (cfg.views.len()) } span { (if cfg.views.len() == 1 { "view" } else { "views" }) } }
            }
        }
        @if !cfg.views.is_empty() {
            h2.ov-h { "Views" }
            div.ov-grid {
                @for (name, view) in &cfg.views {
                    a.ov-view href={ (cfg.base) "/v/" (name) } {
                        span.ov-icon { (PreEscaped(view_icon(&view.kind))) }
                        div.ov-view-text {
                            strong { (view.title.as_deref().unwrap_or(name)) }
                            div.ov-view-what { (view_summary(cfg, &view.kind)) }
                            @if let Some(d) = &view.description { div.ov-view-desc { (d) } }
                        }
                        span.ov-go { "→" }
                    }
                }
            }
        }
        h2.ov-h { "Data" }
        div.ov-grid {
            @for (name, t) in &cfg.tables {
                @let children: Vec<&str> = cfg.children_of(name).filter(|c| c != name).collect();
                @let incoming: Vec<(&str, &str)> = cfg.relations_to(name).collect();
                @let relations: Vec<(&String, &crate::config::Field)> = t.fields.iter()
                    .filter(|(_, f)| f.table.is_some() && !f.is_computed())
                    .collect();
                a.ov-table href={ (cfg.base) "/t/" (name) } {
                    div.ov-table-head {
                        strong { (cfg.table_label(name)) }
                        span.ov-count { (n(count_of(name))) }
                    }
                    div.ov-links {
                        @if t.is_recursive(name) {
                            span.ov-link { span.ov-arrow { "⟲" } "tree of " (cfg.table_label(name).to_lowercase()) }
                        } @else if let Some(p) = &t.parent {
                            span.ov-link { span.ov-arrow { "↑" } "in " (cfg.table_label(p)) }
                        }
                        @for c in &children {
                            span.ov-link { span.ov-arrow { "↓" } (cfg.link_label(c, "parent_id").0) }
                        }
                        @for (other, f) in &incoming {
                            span.ov-link { span.ov-arrow { "←" } (cfg.link_label(other, f).0)
                                @if let (_, Some(via)) = cfg.link_label(other, f) { span.muted { " · via " (via) } } }
                        }
                        @for (f, rf) in &relations {
                            span.ov-link {
                                span.ov-arrow { "→" }
                                (rf.label_or(f))
                                @if let Some(target) = &rf.table { span.muted { " · " (cfg.table_label(target)) } }
                            }
                        }
                    }
                    div.ov-fields {
                        @for (f, d) in t.fields.iter().take(6) {
                            @let fd = d;
                            span.ov-chip.computed[fd.is_computed()] title=[fd.is_computed().then_some("computed")] {
                                (fd.label_or(f))
                            }
                        }
                        @if t.fields.len() > 6 { span.ov-chip.more { "+" (t.fields.len() - 6) } }
                    }
                }
            }
        }
    };
    Ok(layout(&st.cfg, &viewer, Some(cfg), Some(""), cfg.title(), body))
}

/// "1 table", "3 tables".
fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// 1234567 → "1 234 567".
fn format_count(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// What a view shows, in a few words.
fn view_summary(cfg: &Ctx, k: &ViewKind) -> String {
    let path = |p: &[String]| match cfg.resolve_path(p) {
        Ok(steps) => {
            let mut names: Vec<String> = steps
                .iter()
                .map(|s| match &s.link {
                    None => cfg.table_label(&s.table).to_string(),
                    Some(col) => cfg.link_label(&s.table, col).0,
                })
                .collect();
            if let (Some(col), Some(last)) = (cfg.recursion(&steps), steps.last()) {
                names.push(format!("{} › …", cfg.link_label(&last.table, &col).0));
            }
            names.join(" › ")
        }
        Err(_) => p.join(" › "),
    };
    let rows = |table: &str, o: &RowOptions| {
        let mut s = cfg.table_label(table).to_string();
        if !o.filter.is_empty() {
            s += " · filtered";
        }
        if let Some(g) = &o.group {
            let label = cfg.tables[table].fields.get(g).map_or(g.as_str(), |d| d.label_or(g)).to_string();
            s += &format!(" · by {}", label.to_lowercase());
        }
        s
    };
    match k {
        ViewKind::List { table, rows: o, .. } => format!("Table of {}", rows(table, o)),
        ViewKind::Split { table, rows: o, .. } => format!("List & details of {}", rows(table, o)),
        ViewKind::Columns { path: p, .. } => format!("Columns: {}", path(p)),
        ViewKind::Tree { path: p, .. } => format!("Tree: {}", path(p)),
    }
}

fn view_icon(k: &ViewKind) -> &'static str {
    match k {
        ViewKind::List { .. } => ICON_VIEW_LIST,
        ViewKind::Columns { .. } => ICON_VIEW_COLUMNS,
        ViewKind::Tree { .. } => ICON_VIEW_TREE,
        ViewKind::Split { .. } => ICON_VIEW_SPLIT,
    }
}

const ICON_VIEW_LIST: &str = r#"<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 9h18M3 14h18M9 9v11"/></svg>"#;
const ICON_VIEW_COLUMNS: &str = r#"<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16M15 4v16"/></svg>"#;
const ICON_VIEW_TREE: &str = r#"<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="3" width="6" height="5" rx="1"/><rect x="13" y="10" width="8" height="5" rx="1"/><rect x="13" y="17" width="8" height="4" rx="1"/><path d="M6 8v11h7M6 12.5h7"/></svg>"#;
const ICON_VIEW_SPLIT: &str = r#"<svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M10 4v16M5.5 8h2M5.5 12h2M5.5 16h2"/></svg>"#;

async fn view_page(
    State(st): St,
    Extension(viewer): Extension<Viewer>,
    Path((app, name)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
    uri: Uri,
) -> Page {
    let cfg = &Ctx::new(&st.cfg, app_or_404!(st, app), &viewer);
    let Some(view) = cfg.views.get(&name) else { return not_found("view") };
    let here = return_url(&uri);
    let conn = st.db();
    let content = match &view.kind {
        ViewKind::List { table, columns, rows } => list_view(
            cfg,
            &conn,
            Some(&name),
            table,
            columns.as_deref(),
            Some(rows),
            q.g.as_deref(),
            &here,
        )?,
        ViewKind::Columns { path, fields } => {
            let steps = cfg.resolve_path(path)?;
            columns_view(cfg, &conn, &name, &steps, fields, q.sel.as_deref())?
        }
        ViewKind::Split { table, fields, rows } => {
            let error = q.error.as_deref().filter(|_| q.open.is_none());
            split_view(cfg, &conn, &name, table, fields, rows, q.g.as_deref(), q.sel.as_deref(), error)?
        }
        ViewKind::Tree { path, fields, max_depth } => {
            let steps = cfg.resolve_path(path)?;
            tree_view(cfg, &conn, &steps, fields, *max_depth, &here)?
        }
    };
    let title = view.title.as_deref().unwrap_or(&name);
    let body = html! { h1 { (title) } (error_banner(&q)) (content) };
    Ok(layout(&st.cfg, &viewer, Some(cfg), Some(&name), title, body))
}

async fn table_page(
    State(st): St,
    Extension(viewer): Extension<Viewer>,
    Path((app, table)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
    uri: Uri,
) -> Page {
    let cfg = &Ctx::new(&st.cfg, app_or_404!(st, app), &viewer);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let conn = st.db();
    let content = list_view(cfg, &conn, None, &table, None, None, None, &return_url(&uri))?;
    let title = cfg.table_label(&table);
    let body = html! { h1 { (title) } (error_banner(&q)) (content) };
    Ok(layout(&st.cfg, &viewer, Some(cfg), None, title, body))
}

/// Flat table of rows.
#[allow(clippy::too_many_arguments)]
fn list_view(
    cfg: &Ctx,
    conn: &Connection,
    view: Option<&str>,
    table: &str,
    columns: Option<&[String]>,
    opts: Option<&RowOptions>,
    group: Option<&str>,
    here: &str,
) -> Result<Markup, AppError> {
    let default = RowOptions::default();
    let opts = opts.unwrap_or(&default);
    let rows = db::fetch_where(conn, cfg, table, Filter::All, &opts.conditions(cfg, table)?, opts.sort())?;
    let base = match view {
        Some(v) => format!("{}/v/{v}", cfg.base),
        None => format!("{}/t/{table}", cfg.base),
    };
    let grouped = Grouped::new(cfg, conn, table, opts.group.as_deref(), &rows, group)?;
    let bar = grouped.bar(&|g| view_url(&base, g, None));
    let rows = grouped.rows;
    let form = create_form(cfg, conn, table, &vec![], here)?;
    let title = html! { (cfg.table_label(table)) };
    Ok(html! {
        (bar)
        (table_card(cfg, conn, table, Some(title), &rows, columns, None, opts.sort(), form, None)?)
    })
}

/// `base?g=…&sel=…`
fn view_url(base: &str, group: Option<&str>, sel: Option<i64>) -> String {
    let mut q = vec![];
    if let Some(g) = group {
        q.push(format!("g={}", urlencoding::encode(g)));
    }
    if let Some(id) = sel {
        q.push(format!("sel={id}"));
    }
    if q.is_empty() { base.to_string() } else { format!("{base}?{}", q.join("&")) }
}

/// Group key of rows without a value.
const NULL_GROUP: &str = "__null__";

/// Rows of a view split by the value of its `group` field.
struct Grouped {
    /// (key, label, row count), in display order.
    groups: Vec<(String, Markup, usize)>,
    /// Selected group (None = all rows).
    selected: Option<String>,
    total: usize,
    /// Rows of the selected group.
    rows: Vec<Row>,
}

impl Grouped {
    fn new(
        cfg: &Ctx,
        conn: &Connection,
        table: &str,
        field: Option<&str>,
        rows: &[Row],
        selected: Option<&str>,
    ) -> Result<Self, AppError> {
        use rusqlite::types::Value;
        let t = &cfg.tables[table];
        let Some(idx) = field.and_then(|f| t.fields.get_index_of(f)) else {
            return Ok(Grouped { groups: vec![], selected: None, total: rows.len(), rows: rows.to_vec() });
        };
        let key = |r: &Row| match &r.values[idx] {
            Value::Null => NULL_GROUP.to_string(),
            v => db::show(v),
        };
        let f = &t.fields[idx];
        let rels = db::relation_labels(conn, cfg, table)?;
        // One sample row per key, to render its label like any value.
        let mut firsts: Vec<(String, &Row, usize)> = vec![];
        for r in rows {
            let k = key(r);
            match firsts.iter_mut().find(|(fk, _, _)| *fk == k) {
                Some(entry) => entry.2 += 1,
                None => firsts.push((k, r, 1)),
            }
        }
        // Enum values in their configured order; numbers numerically; empty last.
        let rank = |k: &str, r: &Row| -> (u8, f64, String) {
            if k == NULL_GROUP {
                return (2, 0.0, String::new());
            }
            if f.kind == FieldType::Enum {
                let pos = f.options().iter().position(|o| o.value == k).unwrap_or(usize::MAX);
                return (0, pos as f64, String::new());
            }
            match &r.values[idx] {
                Value::Integer(i) => (0, *i as f64, String::new()),
                Value::Real(x) => (0, *x, String::new()),
                _ => (1, 0.0, k.to_lowercase()),
            }
        };
        firsts.sort_by(|(ka, ra, _), (kb, rb, _)| {
            rank(ka, ra).partial_cmp(&rank(kb, rb)).unwrap_or(std::cmp::Ordering::Equal)
        });
        let groups = firsts
            .iter()
            .map(|(k, r, n)| {
                let label = if k == NULL_GROUP {
                    html! { span.muted { "None" } }
                } else {
                    value(cfg, table, r, idx, &rels, false)
                };
                (k.clone(), label, *n)
            })
            .collect::<Vec<_>>();
        let selected = selected.filter(|g| groups.iter().any(|(k, _, _)| k == g)).map(String::from);
        let filtered = match &selected {
            Some(g) => rows.iter().filter(|r| key(r) == *g).cloned().collect(),
            None => rows.to_vec(),
        };
        Ok(Grouped { groups, selected, total: rows.len(), rows: filtered })
    }

    /// Tabs (up to 7 groups) or a drop-down, with an "All" entry and row counts.
    fn bar(&self, url: &dyn Fn(Option<&str>) -> String) -> Markup {
        if self.groups.is_empty() {
            return html! {};
        }
        let sel = self.selected.as_deref();
        if self.groups.len() < 8 {
            return html! {
                nav.group-tabs {
                    a.tab.active[sel.is_none()] href=(url(None)) { "All" span.pill { (self.total) } }
                    @for (k, label, n) in &self.groups {
                        a.tab.active[sel == Some(k.as_str())] href=(url(Some(k))) { (label) span.pill { (n) } }
                    }
                }
            };
        }
        // `label` holds markup (badges, links): option text uses plain values.
        let base = url(None);
        html! {
            form.group-select method="get" action=(base) {
                select name="g" onchange="this.form.submit()" aria-label="Group" {
                    option value="" selected[sel.is_none()] { "All (" (self.total) ")" }
                    @for (k, label, n) in &self.groups {
                        option value=(k) selected[sel == Some(k.as_str())] {
                            (plain_text(label)) " (" (n) ")"
                        }
                    }
                }
                noscript { button type="submit" { "Show" } }
            }
        }
    }
}

/// Text content of rendered markup (for `<option>` labels).
fn plain_text(m: &Markup) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in m.0.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#39;", "'")
}

/// Step at depth `i` of a path, following the recursion of the last step past its end.
fn step_at(cfg: &Ctx, steps: &[Step], i: usize) -> Option<Step> {
    if let Some(s) = steps.get(i) {
        return Some(s.clone());
    }
    let col = cfg.recursion(steps)?;
    Some(Step { table: steps.last()?.table.clone(), link: Some(col) })
}

/// Rows shown at the root of a path view, and the values imposed on new root rows:
/// for a single recursive table, only rows without a parent.
fn root_of<'a>(steps: &'a [Step], rec: &'a Option<String>) -> (Filter<'a>, Fixed) {
    match rec {
        Some(col) if steps.len() == 1 => (Filter::Link(col, None), vec![(col.clone(), None)]),
        _ => (Filter::All, vec![]),
    }
}

/// Filter and fixed values for the rows of `step` under the row `id` of the previous step.
fn under(step: &Step, id: i64) -> (Filter<'_>, Fixed) {
    let col = step.link.as_deref().unwrap_or("parent_id");
    (Filter::Link(col, Some(id)), vec![(col.to_string(), Some(id))])
}

/// Name of the rows of a step: the table label for the first step, else the
/// name of the link it follows (children / reverse relation name), with a
/// "via <field>" note for relations without a name.
fn step_label(cfg: &Ctx, step: &Step) -> (String, Option<String>) {
    match step.link.as_deref() {
        None => (cfg.table_label(&step.table).to_string(), None),
        Some(col) => cfg.link_label(&step.table, col),
    }
}

/// Miller columns.
fn columns_view(
    cfg: &Ctx,
    conn: &Connection,
    view: &str,
    steps: &[Step],
    fields: &IndexMap<String, Vec<String>>,
    sel: Option<&str>,
) -> Result<Markup, AppError> {
    let sel: Vec<i64> = sel
        .unwrap_or("")
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let rec = cfg.recursion(steps);

    struct Column {
        step: Step,
        rows: Vec<Row>,
        selected: Option<i64>,
        fixed: Fixed,
        link_prefix: String,
        here: String,
    }
    let mut cols: Vec<Column> = vec![];
    let mut prefix: Vec<i64> = vec![];
    let mut i = 0;
    while let Some(step) = step_at(cfg, steps, i) {
        let (filter, fixed) = match prefix.last() {
            None => root_of(steps, &rec),
            Some(&p) => under(&step, p),
        };
        let rows = db::fetch(conn, cfg, &step.table, filter, None)?;
        // Ignore stale selections that are not in this column.
        let selected = sel.get(i).copied().filter(|id| rows.iter().any(|r| r.id == *id));
        let joined = prefix.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let here = if joined.is_empty() { format!("{}/v/{view}", cfg.base) } else { format!("{}/v/{view}?sel={joined}", cfg.base) };
        let link_prefix = if joined.is_empty() { String::new() } else { format!("{joined},") };
        cols.push(Column { step, rows, selected, fixed, link_prefix, here });
        match selected {
            Some(id) => prefix.push(id),
            None => break,
        }
        i += 1;
    }
    let mut rendered = vec![];
    for (i, c) in cols.iter().enumerate() {
        let table = &c.step.table;
        // Number of rows each item leads to in the next column.
        let next = step_at(cfg, steps, i + 1);
        let counts = match &next {
            Some(n) => db::count_by(conn, cfg, &n.table, n.link.as_deref().unwrap_or("parent_id"))?,
            None => HashMap::new(),
        };
        let (title, via) = step_label(cfg, &c.step);
        let has_next = next.is_some();
        rendered.push(item_column(cfg, conn, ItemColumn {
            title,
            via,
            table,
            rows: &c.rows,
            selected: c.selected.filter(|_| has_next),
            // With a next column, an item selects; in the last one, it opens its details.
            href: &|r: &Row| match has_next {
                true => format!("{}/v/{view}?sel={}{}", cfg.base, c.link_prefix, r.id),
                false => format!("{}/t/{table}/{}", cfg.base, r.id),
            },
            chevron: has_next,
            counts,
            open_button: true,
            shown: fields.get(table).map(|f| f.iter().collect()).unwrap_or_default(),
            form: create_form(cfg, conn, table, &c.fixed, &c.here)?,
        })?);
    }
    Ok(html! {
        div.columns {
            @for c in rendered { (c) }
        }
    })
}

/// A column of items (columns and split views).
struct ItemColumn<'a> {
    title: String,
    via: Option<String>,
    table: &'a str,
    rows: &'a [Row],
    selected: Option<i64>,
    href: &'a dyn Fn(&Row) -> String,
    chevron: bool,
    /// Number of child rows per item.
    counts: HashMap<i64, i64>,
    /// Arrow button opening the record in the modal.
    open_button: bool,
    /// Fields shown under each item by default.
    shown: Vec<&'a String>,
    form: Markup,
}

fn item_column(cfg: &Ctx, conn: &Connection, c: ItemColumn) -> Result<Markup, AppError> {
    let table = c.table;
    let t = &cfg.tables[table];
    let rels = db::relation_labels(conn, cfg, table)?;
    let shown = &c.shown;
    Ok(html! {
        div.col {
            div.col-head {
                div {
                    span.col-title { (c.title) }
                    span.pill { (c.rows.len()) }
                    @if let Some(v) = &c.via { div.col-via { "via " (v) } }
                }
                button.search-btn type="button" title="Filter" aria-label="Filter" aria-expanded="false" {
                    (PreEscaped(ICON_SEARCH))
                }
            }
            input.filter type="search" placeholder="Filter…" aria-label="Filter" hidden;
            @if c.rows.is_empty() { div.empty { "Nothing here yet" } }
            ul.items {
                @for r in c.rows {
                    // The item link covers the whole item (stretched with CSS); the
                    // open-details button sits on top of it, right after the label,
                    // so the right side only holds the navigation (count + chevron).
                    li.item.sel[c.selected == Some(r.id)] data-id=(r.id) {
                        div.item-top {
                            // Inline, so that the icon follows the last word of a wrapped label.
                            span.label-line {
                                a.card-item href=((c.href)(r)) { span.item-label { (r.display()) } }
                                @if c.open_button {
                                    // Word joiner: no line break between the label and the icon.
                                    "\u{2060}"
                                    a.open href={ (cfg.base) "/t/" (table) "/" (r.id) } title="Open details" aria-label="Open details" {
                                        (PreEscaped(ICON_OPEN))
                                    }
                                }
                            }
                            @if let Some(n) = c.counts.get(&r.id) { span.pill { (n) } }
                            @if c.chevron { span.chev { "›" } }
                        }
                        div.item-meta {
                                // The configured fields, in their order.
                                @for (fi, name, def) in shown.iter().filter_map(|n| t.fields.get_full(n.as_str())) {
                                    @if r.values[fi] != rusqlite::types::Value::Null {
                                        @let f = def;
                                        span.meta {
                                            @if f.kind != FieldType::Enum {
                                                span.k { (f.label_or(name)) }
                                            }
                                            (value(cfg, table, r, fi, &rels, false))
                                        }
                                    }
                                }
                        }
                    }
                }
            }
            div.col-foot { (c.form) }
        }
    })
}

/// Master / detail: every row of a table on the left, the selected record on the right.
fn split_view(
    cfg: &Ctx,
    conn: &Connection,
    view: &str,
    table: &str,
    fields: &[String],
    opts: &RowOptions,
    group: Option<&str>,
    sel: Option<&str>,
    error: Option<&str>,
) -> Result<Markup, AppError> {
    let all = db::fetch_where(conn, cfg, table, Filter::All, &opts.conditions(cfg, table)?, opts.sort())?;
    let base_url = format!("{}/v/{view}", cfg.base);
    let grouped = Grouped::new(cfg, conn, table, opts.group.as_deref(), &all, group)?;
    let bar = grouped.bar(&|g| view_url(&base_url, g, None));
    let g = grouped.selected.clone();
    let rows = grouped.rows;
    let selected = sel
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|id| rows.iter().any(|r| r.id == *id))
        .or_else(|| rows.first().map(|r| r.id));
    let here = view_url(&base_url, g.as_deref(), selected);
    let list = item_column(cfg, conn, ItemColumn {
        title: cfg.table_label(table).to_string(),
        via: None,
        table,
        rows: &rows,
        selected,
        href: &|r: &Row| view_url(&base_url, g.as_deref(), Some(r.id)),
        chevron: false,
        counts: HashMap::new(),
        open_button: false,
        shown: fields.iter().collect(),
        form: create_form(cfg, conn, table, &vec![], &here)?,
    })?;
    let detail = match selected.and_then(|id| rows.iter().find(|r| r.id == id)) {
        Some(row) => record_body(cfg, conn, table, row, &here, &view_url(&base_url, g.as_deref(), None), error)?,
        None => html! { div.empty { "Nothing selected." } },
    };
    Ok(html! {
        (bar)
        div.split-view {
            div.split-list { (list) }
            section.split-pane { (detail) }
        }
    })
}

/// Nested tree.
fn tree_view(
    cfg: &Ctx,
    conn: &Connection,
    steps: &[Step],
    fields: &IndexMap<String, Vec<String>>,
    max_depth: usize,
    here: &str,
) -> Result<Markup, AppError> {
    let rec = cfg.recursion(steps);
    let (filter, fixed) = root_of(steps, &rec);
    let root = &steps[0];
    let rows = db::fetch(conn, cfg, &root.table, filter, None)?;
    Ok(html! {
        div.tree { (tree_level(cfg, conn, steps, fields, 0, root, &rows, max_depth)?) }
        div.tree-foot { (create_form(cfg, conn, &root.table, &fixed, here)?) }
    })
}

fn tree_level(
    cfg: &Ctx,
    conn: &Connection,
    steps: &[Step],
    fields: &IndexMap<String, Vec<String>>,
    depth: usize,
    step: &Step,
    rows: &[Row],
    max_depth: usize,
) -> Result<Markup, AppError> {
    let t = &cfg.tables[&step.table];
    let next = step_at(cfg, steps, depth + 1);
    let rels = db::relation_labels(conn, cfg, &step.table)?;
    let shown: Vec<usize> = fields
        .get(&step.table)
        .map(|f| f.iter().filter_map(|n| t.fields.get_index_of(n)).collect())
        .unwrap_or_default();
    let mut items = vec![];
    for r in rows {
        let children = match (&next, depth + 1 < max_depth) {
            (Some(ns), true) => {
                let kids = db::fetch(conn, cfg, &ns.table, under(ns, r.id).0, None)?;
                if kids.is_empty() { None } else { Some(tree_level(cfg, conn, steps, fields, depth + 1, ns, &kids, max_depth)?) }
            }
            _ => None,
        };
        items.push(html! {
            li {
                a href={ (cfg.base) "/t/" (step.table) "/" (r.id) } { (r.display()) }
                @let (kind, via) = step_label(cfg, step);
                span.kind { (kind) }
                @if let Some(v) = via { span.via { "via " (v) } }
                @for fi in &shown {
                    @if r.values[*fi] != rusqlite::types::Value::Null {
                        span.tmeta { (value(cfg, &step.table, r, *fi, &rels, true)) }
                    }
                }
                @if let Some(c) = children { (c) }
            }
        });
    }
    Ok(html! { ul { @for i in items { (i) } } })
}

/// Content of a record (page, modal, split view): ancestors, fields and
/// one table per link (children and rows pointing to it through a relation).
/// `after_delete` is where to go once the record is deleted.
fn record_body(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    row: &Row,
    here: &str,
    after_delete: &str,
    error: Option<&str>,
) -> Result<Markup, AppError> {
    // Walk up the parent chain (bounded, in case of cycles).
    let mut crumbs = vec![];
    let (mut cur_table, mut cur_parent) = (table.to_string(), row.parent_id);
    while let (Some(pid), Some(ptable)) = (cur_parent, cfg.tables[&cur_table].parent.clone()) {
        if crumbs.len() > 50 { break; }
        let Some(p) = db::get(conn, cfg, &ptable, pid)? else { break };
        crumbs.push((ptable.clone(), p.id, p.display()));
        cur_parent = p.parent_id;
        cur_table = ptable;
    }
    crumbs.reverse();

    // (table, link column): children, then rows pointing here through a relation.
    let record_label = row.display();
    let mut links: Vec<(&str, &str)> = cfg.children_of(table).map(|c| (c, "parent_id")).collect();
    links.extend(cfg.relations_to(table));
    let mut sections = vec![];
    for (child, col) in links {
        let (name, via) = cfg.link_label(child, col);
        let kids = db::fetch(conn, cfg, child, Filter::Link(col, Some(row.id)), None)?;
        let fixed = vec![(col.to_string(), Some(row.id))];
        let title = html! {
            a.tlink href={ (cfg.base) "/t/" (child) } { (name) }
            @if let Some(v) = &via { span.via { " via " (v) } }
        };
        let link = if db::link_assignable(cfg, child, col) {
            Some(link_form(cfg, conn, child, col, row.id, here)?)
        } else {
            None
        };
        let actions = html! {
            @if let Some(l) = link { (l) }
            (create_form(cfg, conn, child, &fixed, here)?)
        };
        let unlink = db::link_optional(cfg, child, col).then_some((col, here, record_label.as_str()));
        sections.push(table_card(cfg, conn, child, Some(title), &kids, None, Some(col), None, actions, unlink)?);
    }

    let label = row.display();
    Ok(html! {
        div.crumbs {
            a href={ (cfg.base) "/t/" (table) } { (cfg.table_label(&table)) }
            @for (t, pid, l) in &crumbs { " › " a href={ (cfg.base) "/t/" (t) "/" (pid) } { (l) } }
        }
        div.record-head {
            h1 { (label) }
            span.pill { (cfg.table_label(&table)) " #" (row.id) }
            div.record-actions {
                (record_form(cfg, conn, table, &vec![], here, Some(row))?)
                (delete_form(cfg, conn, table, row, after_delete)?)
            }
        }
        @if let Some(e) = error { div.error { (e) } }
        (record_fields(cfg, conn, table, row)?)
        @for s in sections { (s) }
    })
}

/// Record detail: ancestors, fields, children of every child table and
/// rows of every table linked to this one through a relation field.
async fn record_page(
    State(st): St,
    Extension(viewer): Extension<Viewer>,
    Path((app, table, id)): Path<(String, String, i64)>,
    Query(q): Query<PageQuery>,
    uri: Uri,
) -> Page {
    let cfg = &Ctx::new(&st.cfg, app_or_404!(st, app), &viewer);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let conn = st.db();
    let Some(row) = db::get(&conn, cfg, &table, id)? else { return not_found("record") };
    let partial = q.partial.is_some();
    // In the modal, forms return to the page behind it, with the modal reopened.
    let here = match q.back.as_deref().filter(|_| partial).and_then(local_path) {
        Some(back) => with_param(back, "open", uri.path()),
        None => return_url(&uri),
    };

    // Once deleted: the page behind the modal, else the table.
    let after_delete = match q.back.as_deref().filter(|_| partial).and_then(local_path) {
        Some(back) => back.to_string(),
        None => format!("{}/t/{table}", cfg.base),
    };
    let body = record_body(cfg, &conn, &table, &row, &here, &after_delete, q.error.as_deref())?;
    let label = row.display();
    if partial {
        return Ok(body.into_response());
    }
    Ok(layout(&st.cfg, &viewer, Some(cfg), None, &label, body))
}

#[cfg(test)]
mod tests {
    use super::{Col, table_columns};

    #[test]
    fn list_columns() {
        let mut t: crate::config::Table =
            serde_yaml::from_str("fields: { title: string, status: string, display: string }").unwrap();
        // `parent` is filled at load; emulate a table with a parent.
        t.parent = Some("site".into());
        let cols = |c: Option<&[&str]>, hide: Option<&str>| {
            let owned: Option<Vec<String>> = c.map(|c| c.iter().map(|s| s.to_string()).collect());
            table_columns(&t, owned.as_deref(), hide)
        };
        // Default: label, parent, fields.
        assert_eq!(cols(None, None), [Col::Label, Col::Parent, Col::Field(0), Col::Field(1), Col::Field(2)]);
        // Fields only: label and parent still first.
        assert_eq!(cols(Some(&["status"]), None), [Col::Label, Col::Parent, Col::Field(1)]);
        // With `parent`: exactly these columns, in order; no label.
        assert_eq!(cols(Some(&["status", "parent", "title"]), None), [Col::Field(1), Col::Parent, Col::Field(0)]);
        // A real field named `display` wins over the keyword.
        assert_eq!(cols(Some(&["display", "parent"]), None), [Col::Field(2), Col::Parent]);
        // In a child table, the parent column is hidden.
        assert_eq!(cols(Some(&["parent", "title"]), Some("parent_id")), [Col::Field(0)]);
    }
}
