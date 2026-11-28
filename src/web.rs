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
    let user = auth::cookie_token(req.headers()).and_then(|t| st.sessions.user(&t));
    let path = req.uri().path().to_string();
    if st.cfg.auth_enabled() && user.is_none() && path != "/login" {
        let target = req.uri().path_and_query().map_or("/", |p| p.as_str());
        let next = if target == "/" || req.method() != axum::http::Method::GET { String::new() } else { format!("?next={}", urlencoding::encode(target)) };
        return Redirect::to(&format!("/login{next}")).into_response();
    }
    if let Some(app) = path.strip_prefix("/a/").and_then(|r| r.split('/').next()) {
        if let Some(app) = st.cfg.apps.get(app) {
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
    next.filter(|n| n.starts_with('/') && !n.starts_with("//") && !n.starts_with("/\\")).unwrap_or("/")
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
    fn into_response(self) -> Response {
        (StatusCode::INTERNAL_SERVER_ERROR, format!("Internal error: {:#}", self.0)).into_response()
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

const CSS: &str = r#"
:root { --bg:#f7f7f8; --fg:#1d1d1f; --muted:#6b6b73; --line:#dcdce0; --card:#fff; --err:#b91c1c;
        --a-blue:#2563eb; --a-green:#15803d; --a-orange:#c2410c; --a-purple:#7c3aed; --a-red:#dc2626;
        --a-teal:#0f766e; --a-pink:#be185d; --a-yellow:#a16207; --a-gray:#4b5563;
        --accent:var(--a-orange); --on-accent:#fff;
        --accent-bg:color-mix(in srgb, var(--accent) 11%, var(--card));
        --c-blue:#2563eb; --c-green:#16a34a; --c-orange:#ea580c; --c-purple:#7c3aed; --c-red:#dc2626;
        --c-teal:#0d9488; --c-pink:#db2777; --c-yellow:#ca8a04; --c-gray:#6b7280; }
@media (prefers-color-scheme: dark) {
  :root { --bg:#16161a; --fg:#e8e8ea; --muted:#9a9aa3; --line:#33333a; --card:#1f1f24; --err:#f87171;
          --a-blue:#60a5fa; --a-green:#4ade80; --a-orange:#fb923c; --a-purple:#a78bfa; --a-red:#f87171;
          --a-teal:#2dd4bf; --a-pink:#f472b6; --a-yellow:#facc15; --a-gray:#9ca3af;
          --on-accent:#16161a; --accent-bg:color-mix(in srgb, var(--accent) 16%, var(--card));
          --c-blue:#60a5fa; --c-green:#4ade80; --c-orange:#fb923c; --c-purple:#a78bfa; --c-red:#f87171;
          --c-teal:#2dd4bf; --c-pink:#f472b6; --c-yellow:#facc15; --c-gray:#9ca3af; }
}
[data-accent=blue] { --accent:var(--a-blue); } [data-accent=green] { --accent:var(--a-green); }
[data-accent=orange] { --accent:var(--a-orange); } [data-accent=purple] { --accent:var(--a-purple); }
[data-accent=red] { --accent:var(--a-red); } [data-accent=teal] { --accent:var(--a-teal); }
[data-accent=pink] { --accent:var(--a-pink); } [data-accent=yellow] { --accent:var(--a-yellow); }
[data-accent=gray] { --accent:var(--a-gray); }
* { box-sizing: border-box; }
[hidden] { display:none !important; }
body { margin:0; font:15px/1.45 system-ui, sans-serif; background:var(--bg); color:var(--fg); }
a { color:var(--accent); text-decoration:none; } a:hover { text-decoration:underline; }
header { display:flex; gap:1.5rem; align-items:stretch; flex-wrap:wrap; padding:0 1.2rem;
         background:var(--card); border-bottom:1px solid var(--line); }
header .brand { font-weight:700; color:var(--fg); padding:.75rem 0; }
header form.user { margin-left:auto; display:flex; gap:.6rem; align-items:center; }
button.link { background:none; border:0; color:var(--accent); padding:0; }
button.link:hover { text-decoration:underline; }
form.login { max-width:320px; margin:3rem auto; display:grid; gap:.8rem; background:var(--card);
             border:1px solid var(--line); border-radius:10px; padding:1.5rem; }
form.login label { display:grid; gap:.25rem; font-size:.9rem; color:var(--muted); }
nav.apps { display:flex; gap:.2rem; flex-wrap:wrap; }
nav.apps a { padding:.75rem .9rem; color:var(--muted); font-weight:500; border-bottom:2px solid transparent; }
nav.apps a:hover { color:var(--fg); text-decoration:none; }
nav.apps a.active { color:var(--fg); border-bottom-color:var(--accent); }
nav.apps .dot { display:inline-block; width:.5rem; height:.5rem; border-radius:50%; margin-right:.45rem;
                vertical-align:1px; background:var(--dot); }
nav.views { display:flex; gap:.3rem; flex-wrap:wrap; padding:.45rem 1.2rem;
            background:var(--bg); border-bottom:1px solid var(--line); }
nav.views a { padding:.25rem .7rem; border-radius:999px; font-size:.9rem; color:var(--muted); }
nav.views a:hover { color:var(--fg); text-decoration:none; background:var(--card); }
nav.views a.active { background:var(--accent-bg); color:var(--accent); font-weight:600; }
main { padding:1.2rem; }
h1 { font-size:1.35rem; margin:0 0 1rem; } h2 { font-size:1.05rem; margin:1.4rem 0 .5rem; }
.muted { color:var(--muted); }
.error { background:var(--card); border:1px solid var(--err); color:var(--err);
         padding:.5rem .8rem; border-radius:6px; margin-bottom:1rem; }
table.data { border-collapse:collapse; background:var(--card); width:100%; }
table.data th, table.data td { border-bottom:1px solid var(--line); padding:.4rem .6rem; text-align:left; }
table.data th { font-size:.8rem; text-transform:uppercase; letter-spacing:.03em; color:var(--muted); }
.columns { display:flex; gap:1rem; overflow-x:auto; align-items:flex-start; padding:.2rem .2rem 1.2rem; }
.col { flex:0 0 290px; background:var(--card); border:1px solid var(--line); border-radius:12px;
       box-shadow:0 1px 2px rgba(0,0,0,.04), 0 4px 14px rgba(0,0,0,.04); overflow:hidden; }
.col-head { display:flex; justify-content:space-between; align-items:flex-start; gap:.5rem;
            padding:.7rem .8rem .6rem; border-bottom:1px solid var(--line); }
.col-title { font-size:.78rem; font-weight:700; text-transform:uppercase; letter-spacing:.05em; color:var(--muted); }
.col-via { font-size:.75rem; color:var(--muted); font-style:italic; margin-top:.1rem; }
.pill { display:inline-block; min-width:1.4rem; text-align:center; font-size:.72rem; font-weight:600;
        padding:.05rem .4rem; border-radius:999px; background:var(--bg); color:var(--muted);
        border:1px solid var(--line); margin-left:.4rem; vertical-align:1px; }
input.filter { width:calc(100% - 1.2rem); margin:.6rem .6rem 0; padding:.35rem .6rem; font-size:.88rem; }
ul.items { list-style:none; margin:0; padding:.4rem; display:grid; gap:2px; }
li.item { position:relative; padding:.5rem .55rem .5rem .6rem; border-radius:8px; border-left:3px solid transparent; }
li.item:hover { background:var(--bg); }
li.item.sel { background:var(--accent-bg); border-left-color:var(--accent); }
li.item.sel .item-label { color:var(--accent); }
li.item:has(a.card-item:focus-visible) { outline:2px solid var(--accent); outline-offset:-2px; }
a.card-item { color:var(--fg); min-width:0; outline:none; }
a.card-item:hover { text-decoration:none; }
a.card-item::after { content:""; position:absolute; inset:0; border-radius:8px; } /* the whole item is the link */
.item-top { display:flex; align-items:center; gap:.3rem; }
/* No break between the label and the icon (their common parent is nowrap),
   the label itself still wraps. */
.label-line { flex:1; min-width:0; white-space:nowrap; }
.label-line .item-label { white-space:normal; overflow-wrap:break-word; }
.item-label { font-weight:550; }
a.open { position:relative; z-index:1; display:inline-flex; vertical-align:-3px; padding:.15rem; margin-left:.3rem; border-radius:5px; color:var(--muted);
         opacity:0; transition:opacity .1s; }
li.item:hover a.open, li.item.sel a.open, a.open:focus-visible { opacity:1; }
a.open:hover { color:var(--accent); background:var(--card); }
a.open:focus-visible { outline:2px solid var(--accent); outline-offset:0; }
@media (hover: none) { a.open { opacity:.7; } }
.item-top .pill { margin-left:0; }
.chev { color:var(--muted); font-size:1.1rem; line-height:1; }
.item-meta { display:flex; flex-wrap:wrap; gap:.2rem .7rem; font-size:.8rem; color:var(--muted); }
.item-meta:not(:empty) { margin-top:.25rem; }
.meta .k { opacity:.75; margin-right:.25rem; }
.meta .k::after { content:":"; }
.badge { display:inline-block; font-size:.75rem; font-weight:600; padding:.05rem .5rem; border-radius:999px;
         color:var(--c); background:color-mix(in srgb, var(--c) 14%, transparent);
         border:1px solid color-mix(in srgb, var(--c) 35%, transparent); }
.col .empty { padding:.8rem; color:var(--muted); font-style:italic; text-align:center; }
.tree .tmeta { margin-left:.5rem; font-size:.85rem; color:var(--muted); }
.tree ul { list-style:none; padding-left:1.1rem; margin:.2rem 0; border-left:1px dashed var(--line); }
.tree > ul { padding-left:0; border:0; }
.tree li { margin:.15rem 0; }
.tree .kind { font-size:.75rem; color:var(--muted); margin-left:.3rem; }
.tree .via { font-size:.75rem; color:var(--muted); margin-left:.3rem; font-style:italic; }
h2 .via { font-weight:400; font-size:.85rem; color:var(--muted); }
button.create-btn { display:inline-flex; align-items:center; gap:.35rem; font-size:.88rem; font-weight:600;
       padding:.38rem .8rem; border-radius:8px; white-space:nowrap; }
button.create-btn:hover { filter:brightness(1.08); }
button.create-btn:focus-visible, .fm-foot button:focus-visible { outline:2px solid var(--accent); outline-offset:2px; }
button.secondary { background:var(--card); border-color:var(--line); color:var(--fg); }
button.secondary:hover { background:var(--bg); }
.col-foot { border-top:1px solid var(--line); padding:.6rem .8rem; }
.tree-foot { margin-top:1rem; }
.tcard-actions { display:flex; align-items:center; justify-content:flex-end; gap:.6rem; flex:1 1 300px; min-width:0; }
dialog.form-modal { width:min(520px, 94vw); max-height:90vh; padding:0; border:1px solid var(--line);
       border-radius:14px; background:var(--card); color:var(--fg); box-shadow:0 24px 60px rgba(0,0,0,.25); }
dialog.form-modal::backdrop { background:rgba(20,20,25,.45); backdrop-filter:blur(2px); }
dialog.form-modal[open] { animation:pop .14s ease-out; }
form.create { display:flex; flex-direction:column; max-height:90vh; }
.fm-head { display:flex; justify-content:space-between; align-items:flex-start; gap:1rem;
           padding:1rem 1.2rem .8rem; border-bottom:1px solid var(--line); }
.fm-head h2 { margin:.1rem 0 0; font-size:1.15rem; }
.fm-eyebrow { font-size:.72rem; font-weight:650; text-transform:uppercase; letter-spacing:.05em; color:var(--accent); }
.fm-body { display:grid; gap:.85rem; padding:1rem 1.2rem; overflow:auto; }
.fm-body label { display:grid; gap:.3rem; font-size:.85rem; font-weight:550; color:var(--muted); }
.fm-body input, .fm-body select { padding:.5rem .6rem; border-radius:8px; font-size:.95rem; }
.fm-body input:focus, .fm-body select:focus { outline:2px solid var(--accent); outline-offset:-1px; border-color:transparent; }
.fm-foot { display:flex; justify-content:flex-end; gap:.6rem; padding:.8rem 1.2rem; border-top:1px solid var(--line);
           background:var(--bg); }
.fm-foot button { padding:.45rem 1rem; border-radius:8px; font-weight:600; }
input, select, button { font:inherit; padding:.35rem .45rem; border:1px solid var(--line);
         border-radius:5px; background:var(--bg); color:var(--fg); }
button { background:var(--accent); border-color:var(--accent); color:var(--on-accent); cursor:pointer; }
.crumbs { margin-bottom:.6rem; color:var(--muted); }
.cards { display:grid; grid-template-columns:repeat(auto-fill,minmax(220px,1fr)); gap:.8rem; }
.card { background:var(--card); border:1px solid var(--line); border-radius:8px; padding:.8rem; }
/* table cards */
.tcard { background:var(--card); border:1px solid var(--line); border-radius:12px; margin:0 0 1.6rem;
         box-shadow:0 1px 2px rgba(0,0,0,.04), 0 4px 14px rgba(0,0,0,.04); overflow:hidden; }
.tcard-head { display:flex; justify-content:space-between; align-items:center; gap:1rem; flex-wrap:wrap;
              padding:.75rem 1rem; border-bottom:1px solid var(--line); }
.tcard-title { font-weight:650; font-size:1rem; display:flex; align-items:center; }
.tcard-title .pill { margin-left:.5rem; }
.tcard-title a.tlink { color:var(--fg); }
.tcard-title .via { font-weight:400; font-size:.85rem; color:var(--muted); font-style:italic; margin-left:.3rem; }
input.tfilter { flex:0 1 240px; min-width:0; width:auto; padding:.35rem .65rem; font-size:.88rem; border-radius:8px; }
@media (max-width: 600px) { input.tfilter { flex-grow:1; } }
.tscroll { overflow-x:auto; }
table.grid { width:100%; border-collapse:separate; border-spacing:0; font-size:.92rem; }
table.grid th { text-align:left; font-size:.72rem; font-weight:650; text-transform:uppercase; letter-spacing:.05em;
                color:var(--muted); padding:.6rem 1rem; border-bottom:1px solid var(--line); white-space:nowrap;
                cursor:pointer; user-select:none; background:var(--card); }
table.grid th:hover { color:var(--fg); }
table.grid th[aria-sort]::after { content:" ↑"; color:var(--accent); }
table.grid th[aria-sort=descending]::after { content:" ↓"; }
table.grid td { padding:.6rem 1rem; border-bottom:1px solid var(--line); vertical-align:middle; }
table.grid tbody tr:last-child td { border-bottom:0; }
table.grid tbody tr { cursor:pointer; transition:background .1s; }
table.grid tbody tr:hover td { background:var(--bg); }
table.grid .num { text-align:right; font-variant-numeric:tabular-nums; }
table.grid td.first a { color:var(--fg); font-weight:600; }
a.ext { white-space:nowrap; }
dl.record a.ext { white-space:normal; overflow-wrap:anywhere; }
.ext { overflow-wrap:anywhere; }
table.grid tbody tr:hover td.first a { color:var(--accent); }
.tempty { padding:1.6rem 1rem; text-align:center; color:var(--muted); font-style:italic; }
/* record fields */
.record-head { display:flex; align-items:center; gap:.8rem; flex-wrap:wrap; margin-bottom:.4rem; }
.record-head h1 { margin:0; }
dl.record { display:grid; grid-template-columns:repeat(auto-fill, minmax(210px, 1fr)); gap:1.2rem 2rem;
            margin:1.4rem 0 2.2rem; }
dl.record > div { border-left:2px solid var(--line); padding:.1rem 0 .1rem .85rem; min-width:0; }
dl.record dt { font-size:.72rem; font-weight:650; text-transform:uppercase; letter-spacing:.05em; color:var(--muted); }
dl.record dd { margin:.25rem 0 0; font-size:1.02rem; overflow-wrap:anywhere; }
dl.record dd.none { color:var(--muted); }
/* record modal */
dialog#record-modal { width:min(1320px, 96vw); max-height:92vh; padding:0; border:1px solid var(--line);
       border-radius:14px; background:var(--bg); color:var(--fg); box-shadow:0 24px 60px rgba(0,0,0,.25); }
dialog#record-modal::backdrop { background:rgba(20,20,25,.45); backdrop-filter:blur(2px); }
dialog#record-modal[open] { display:flex; animation:pop .14s ease-out; }
@keyframes pop { from { opacity:0; transform:translateY(8px) scale(.985); } }
.modal-inner { display:flex; flex-direction:column; width:100%; max-height:92vh; }
.modal-bar { display:flex; justify-content:flex-end; align-items:center; gap:1rem; padding:.5rem .7rem;
             border-bottom:1px solid var(--line); background:var(--card); }
.modal-full { font-size:.88rem; display:inline-flex; align-items:center; gap:.35rem; }
button.modal-close { background:none; border:0; color:var(--muted); font-size:1.5rem; line-height:1;
                     padding:.1rem .45rem; border-radius:6px; }
button.modal-close:hover { background:var(--bg); color:var(--fg); }
.modal-body { overflow:auto; padding:1.2rem 1.4rem .4rem; outline:none; }
.modal-full:focus-visible, button.modal-close:focus-visible { outline:2px solid var(--accent); outline-offset:2px; border-radius:4px; }
.modal-body dl.record { margin-top:1rem; }
/* split view */
.split-view { display:grid; grid-template-columns:minmax(260px, 320px) 1fr; gap:1.6rem; align-items:start; }
.split-list { position:sticky; top:1rem; }
.split-list .col { display:flex; flex-direction:column; max-height:calc(100vh - 2rem); }
.split-list ul.items { overflow-y:auto; flex:1; min-height:0; }
.split-pane { min-width:0; }
.split-pane > .crumbs { margin-top:.2rem; }
@media (max-width: 760px) {
  .split-view { grid-template-columns:1fr; }
  .split-list { position:static; }
  .split-list .col { max-height:50vh; }
}
/* groups */
nav.group-tabs { display:flex; gap:.2rem; flex-wrap:wrap; border-bottom:1px solid var(--line); margin:0 0 1.1rem; }
nav.group-tabs a.tab { display:inline-flex; align-items:center; gap:.1rem; padding:.5rem .8rem; color:var(--muted);
       border-bottom:2px solid transparent; margin-bottom:-1px; font-weight:500; }
nav.group-tabs a.tab:hover { color:var(--fg); text-decoration:none; }
nav.group-tabs a.tab.active { color:var(--fg); border-bottom-color:var(--accent); font-weight:600; }
nav.group-tabs a.tab .pill { margin-left:.4rem; }
form.group-select { margin:0 0 1.1rem; }
form.group-select select { padding:.45rem .6rem; border-radius:8px; min-width:220px; }
/* edit / delete / link */
.record-actions { margin-left:auto; display:flex; gap:.5rem; }
button.tool-btn { display:inline-flex; align-items:center; gap:.35rem; font-size:.88rem; font-weight:600;
       padding:.38rem .75rem; border-radius:8px; background:var(--card); border:1px solid var(--line); color:var(--fg); white-space:nowrap; }
button.tool-btn:hover { background:var(--bg); border-color:var(--muted); }
button.tool-btn.danger-text { color:var(--err); }
button.tool-btn.danger-text:hover { border-color:var(--err); background:color-mix(in srgb, var(--err) 8%, var(--card)); }
button.tool-btn:focus-visible { outline:2px solid var(--accent); outline-offset:2px; }
.fm-eyebrow.danger { color:var(--err); }
.fm-foot button.danger { background:var(--err); border-color:var(--err); color:#fff; }
.fm-body p { margin:0; }
.impact { border:1px solid color-mix(in srgb, var(--err) 35%, transparent); background:color-mix(in srgb, var(--err) 7%, var(--card));
          border-radius:8px; padding:.6rem .8rem; }
.impact.soft { border-color:var(--line); background:var(--bg); }
.impact-title { font-size:.72rem; font-weight:650; text-transform:uppercase; letter-spacing:.05em; color:var(--muted); margin-bottom:.3rem; }
.impact ul { margin:0; padding-left:1.1rem; }
table.grid th.act, table.grid td.act { width:1%; padding:.2rem .6rem .2rem 0; text-align:right; cursor:default; }
button.unlink { background:none; border:0; color:var(--muted); padding:.3rem; border-radius:6px; display:inline-flex; opacity:0; }
table.grid tbody tr:hover button.unlink, button.unlink:focus-visible { opacity:1; }
button.unlink:hover { color:var(--err); background:color-mix(in srgb, var(--err) 10%, var(--card)); }
@media (hover: none) { button.unlink { opacity:.7; } }
/* overview */
.ov-hero { padding:.4rem 0 1.4rem; border-bottom:1px solid var(--line); margin-bottom:1.6rem; }
.ov-eyebrow { font-size:.75rem; font-weight:650; text-transform:uppercase; letter-spacing:.06em; color:var(--accent); }
.ov-hero h1 { font-size:1.9rem; margin:.15rem 0 .3rem; letter-spacing:-.01em; }
.ov-desc { margin:0 0 .6rem; color:var(--muted); max-width:60ch; font-size:1.02rem; }
.ov-stats { display:flex; gap:2.2rem; flex-wrap:wrap; margin-top:1rem; }
.ov-stat strong { display:block; font-size:1.6rem; font-weight:700; line-height:1.1; font-variant-numeric:tabular-nums; }
.ov-stat span { font-size:.8rem; color:var(--muted); text-transform:uppercase; letter-spacing:.05em; }
h2.ov-h { font-size:.8rem; text-transform:uppercase; letter-spacing:.06em; color:var(--muted); margin:1.6rem 0 .7rem; }
.ov-grid { display:grid; grid-template-columns:repeat(auto-fill, minmax(280px, 1fr)); gap:.9rem; }
a.ov-view, a.ov-table, a.ov-app { display:flex; color:var(--fg); background:var(--card); border:1px solid var(--line);
       border-radius:12px; padding:1rem 1.1rem; box-shadow:0 1px 2px rgba(0,0,0,.04);
       transition:border-color .12s, box-shadow .12s, transform .12s; }
a.ov-view:hover, a.ov-table:hover, a.ov-app:hover { text-decoration:none; border-color:var(--accent);
       box-shadow:0 6px 18px rgba(0,0,0,.07); transform:translateY(-1px); }
a.ov-view { align-items:flex-start; gap:.9rem; }
.ov-icon { flex:none; display:grid; place-items:center; width:2.4rem; height:2.4rem; border-radius:10px;
           background:var(--accent-bg); color:var(--accent); }
.ov-view-text { flex:1; min-width:0; }
.ov-view-what { font-size:.85rem; color:var(--muted); margin-top:.15rem; }
.ov-view-desc { font-size:.88rem; margin-top:.4rem; }
.ov-go { color:var(--muted); transition:transform .12s, color .12s; }
a.ov-view:hover .ov-go { color:var(--accent); transform:translateX(3px); }
a.ov-table { flex-direction:column; gap:.7rem; }
.ov-table-head { display:flex; justify-content:space-between; align-items:baseline; gap:.5rem; }
.ov-table-head strong { font-size:1.02rem; }
.ov-count { font-size:1.35rem; font-weight:700; font-variant-numeric:tabular-nums; color:var(--accent); }
.ov-links { display:flex; flex-direction:column; gap:.2rem; font-size:.86rem; }
.ov-links:empty { display:none; }
.ov-arrow { display:inline-block; width:1.2rem; color:var(--muted); }
.ov-fields { display:flex; flex-wrap:wrap; gap:.3rem; margin-top:auto; }
.ov-chip { font-size:.74rem; padding:.08rem .5rem; border-radius:999px; background:var(--bg); border:1px solid var(--line); color:var(--muted); }
.ov-chip.computed { font-style:italic; }
.ov-chip.computed::before { content:"ƒ "; font-style:normal; }
.ov-chip.more { border-style:dashed; }
a.ov-app { flex-direction:column; gap:.3rem; border-top:3px solid var(--app); }
a.ov-app strong { font-size:1.1rem; }
a.ov-app .dot { display:inline-block; width:.6rem; height:.6rem; border-radius:50%; background:var(--app); margin-right:.5rem; }
a.ov-app p { margin:0; color:var(--muted); font-size:.9rem; }
/* links opening the record modal: a ↗ on hover, outside the text flow */
a.rec { position:relative; }
a.rec::after { content:""; position:absolute; left:100%; top:50%; width:.8em; height:.8em; margin-left:.2em;
  transform:translateY(-50%); background:currentColor; opacity:0; transition:opacity .1s; pointer-events:none;
  -webkit-mask:url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='black' stroke-width='2.4' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M7 17 17 7M9 7h8v8'/%3E%3C/svg%3E") center / contain no-repeat;
          mask:url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='black' stroke-width='2.4' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M7 17 17 7M9 7h8v8'/%3E%3C/svg%3E") center / contain no-repeat; }
a.rec:hover::after, a.rec:focus-visible::after { opacity:.85; }
"#;

const ICON_EDIT: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 20h9"/><path d="M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z"/></svg>"#;
const ICON_TRASH: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 6h18M8 6V4h8v2M19 6l-1 14H6L5 6M10 11v6M14 11v6"/></svg>"#;
const ICON_LINK: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M10 13a5 5 0 0 0 7.5.5l3-3a5 5 0 0 0-7-7l-1.7 1.7"/><path d="M14 11a5 5 0 0 0-7.5-.5l-3 3a5 5 0 0 0 7 7l1.7-1.7"/></svg>"#;
const ICON_UNLINK: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" aria-hidden="true"><path d="M6 6l12 12M18 6 6 18"/></svg>"#;

const ICON_PLUS: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" aria-hidden="true"><path d="M12 5v14M5 12h14"/></svg>"#;

/// Two diagonal arrows pointing out (expand to full page).
const ICON_EXPAND: &str = r#"<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M15 3h6v6M9 21H3v-6M21 3l-7 7M3 21l7-7"/></svg>"#;

const ICON_OPEN: &str = r#"<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M7 17 17 7M9 7h8v8"/></svg>"#;


/// Columns and split lists: the filter box.
const JS: &str = r#"
function initColumns(root) {
root.querySelectorAll('.col').forEach(col => {
  const filter = col.querySelector('input.filter');
  if (filter) filter.addEventListener('input', () => {
    const q = filter.value.trim().toLowerCase();
    col.querySelectorAll('li.item').forEach(li => { li.hidden = q !== '' && !li.textContent.toLowerCase().includes(q); });
  });
});
}

function initTables(root) {
root.querySelectorAll('.tcard').forEach(card => {
  const tbody = card.querySelector('tbody');
  if (!tbody) return;
  const rows = () => [...tbody.querySelectorAll('tr[data-href]')];
  card.querySelectorAll('th[data-col]').forEach(th => th.addEventListener('click', () => {
    const idx = [...th.parentNode.children].indexOf(th);
    const dir = th.getAttribute('aria-sort') === 'ascending' ? -1 : 1;
    card.querySelectorAll('th').forEach(h => h.removeAttribute('aria-sort'));
    th.setAttribute('aria-sort', dir === 1 ? 'ascending' : 'descending');
    const key = tr => (tr.children[idx] ? tr.children[idx].textContent : '').trim();
    rows().sort((a, b) => {
      const x = key(a), y = key(b);
      if (!x || !y) return x ? -1 : (y ? 1 : 0); // empty cells last
      const nx = Number(x), ny = Number(y);
      const c = !isNaN(nx) && !isNaN(ny) ? nx - ny : x.localeCompare(y, undefined, { numeric: true });
      return c * dir;
    }).forEach(tr => tbody.appendChild(tr));
  }));
  const filter = card.querySelector('input.tfilter');
  if (filter) filter.addEventListener('input', () => {
    const q = filter.value.trim().toLowerCase();
    rows().forEach(tr => { tr.hidden = q !== '' && !tr.textContent.toLowerCase().includes(q); });
  });
});
}

initColumns(document);
initTables(document);

// Record details open in a modal; the URL keeps `?open=<record>` so that a
// reload, or a form submitted from the modal, shows it again.
const RECORD = /^\/a\/[^/]+\/t\/[^/]+\/\d+$/;
const dlg = document.getElementById('record-modal');
if (dlg) {
  // Links that open the modal get the class `rec` (CSS shows a ↗ on hover),
  // also in content added later (modal body, split pane).
  const markRecordLinks = root => {
    const links = root.matches && root.matches('a[href]') ? [root] : [];
    root.querySelectorAll && links.push(...root.querySelectorAll('a[href]'));
    links.forEach(a => {
      if (a.matches('.card-item, .open, [data-full]')) return; // items and buttons have their own icon
      const u = new URL(a.href, location.href);
      if (u.origin === location.origin && RECORD.test(u.pathname)) a.classList.add('rec');
    });
  };
  markRecordLinks(document);
  new MutationObserver(ms => ms.forEach(m => m.addedNodes.forEach(n => { if (n.nodeType === 1) markRecordLinks(n); })))
    .observe(document.body, { childList: true, subtree: true });
  const body = dlg.querySelector('.modal-body');
  const full = dlg.querySelector('.modal-full');
  const setOpen = path => {
    const u = new URL(location.href);
    u.searchParams.delete('error');
    if (path) u.searchParams.set('open', path); else u.searchParams.delete('open');
    history.replaceState(null, '', u);
  };
  const pageUrl = () => {
    const u = new URL(location.href);
    u.searchParams.delete('open');
    u.searchParams.delete('error');
    return u.pathname + u.search;
  };
  const openRecord = async (path, error) => {
    const q = new URLSearchParams({ partial: '1', back: pageUrl() });
    if (error) q.set('error', error);
    let res;
    try { res = await fetch(path + '?' + q); } catch (e) { location.href = path; return; }
    if (!res.ok || res.redirected) { location.href = path; return; }
    body.innerHTML = await res.text();
    initColumns(body);
    initTables(body);
    full.href = path;
    if (!dlg.open) dlg.showModal();
    body.scrollTop = 0;
    setOpen(path);
  };
  dlg.addEventListener('close', () => { setOpen(null); body.innerHTML = ''; });
  dlg.addEventListener('click', e => { if (e.target === dlg) dlg.close(); });
  dlg.querySelector('.modal-close').addEventListener('click', () => dlg.close());
  document.addEventListener('click', e => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = e.target.closest('a[href]');
    if (a) {
      if (a.hasAttribute('data-full')) return;
      const u = new URL(a.href, location.href);
      if (u.origin === location.origin && RECORD.test(u.pathname)) {
        e.preventDefault();
        openRecord(u.pathname);
      }
      return;
    }
    if (e.target.closest('button, input, select, label, summary, form')) return;
    const tr = e.target.closest('tr[data-href]');
    if (tr) openRecord(tr.dataset.href);
  });
  const p = new URLSearchParams(location.search);
  const o = p.get('open');
  if (o && RECORD.test(o)) openRecord(o, p.get('error'));
} else {
  document.addEventListener('click', e => {
    if (e.target.closest('a, button, input, select, label, summary, form')) return;
    const tr = e.target.closest('tr[data-href]');
    if (tr) location.href = tr.dataset.href;
  });
}

// Create forms open in a <dialog> through invoker commands
// (`commandfor` / `command`); fallback for browsers without them.
if (!('command' in HTMLButtonElement.prototype)) {
  document.addEventListener('click', e => {
    const b = e.target.closest('button[commandfor]');
    if (!b) return;
    const d = document.getElementById(b.getAttribute('commandfor'));
    if (!d) return;
    const c = b.getAttribute('command');
    if (c === 'show-modal' && !d.open) d.showModal();
    else if (c === 'close') d.close();
  });
}

// Split views: selecting a row loads the right pane only, so the list keeps
// its scroll position and filter; the URL follows (back / forward work).
// After a real reload (a form submitted from the pane), the list scroll is
// restored and the selected row brought into view.
const split = document.querySelector('.split-view');
if (split) {
  const listBox = () => split.querySelector('.split-list ul.items');
  const key = 'firerow:split-scroll:' + location.pathname;
  const list = listBox();
  if (list) {
    try { const y = sessionStorage.getItem(key); if (y !== null) list.scrollTop = +y; } catch (e) {}
    const sel = list.querySelector('li.item.sel');
    if (sel) {
      const r = sel.getBoundingClientRect(), lr = list.getBoundingClientRect();
      if (r.top < lr.top || r.bottom > lr.bottom) sel.scrollIntoView({ block: 'nearest' });
    }
    window.addEventListener('pagehide', () => {
      try { sessionStorage.setItem(key, String(listBox().scrollTop)); } catch (e) {}
    });
  }
  const load = async (href, push) => {
    let doc;
    try {
      const res = await fetch(href);
      if (!res.ok || res.redirected) throw new Error('reload');
      doc = new DOMParser().parseFromString(await res.text(), 'text/html');
    } catch (e) { location.href = href; return; }
    const pane = doc.querySelector('.split-pane');
    if (!pane) { location.href = href; return; }
    const current = split.querySelector('.split-pane');
    current.replaceWith(document.adoptNode(pane));
    const id = new URL(href, location.href).searchParams.get('sel');
    split.querySelectorAll('.split-list li.item').forEach(li => li.classList.toggle('sel', li.dataset.id === id));
    initTables(pane);
    initColumns(pane);
    if (push) history.pushState({ split: true }, '', href);
    // On narrow screens the pane is below the list: show it.
    if (window.matchMedia('(max-width: 760px)').matches) pane.scrollIntoView({ block: 'start' });
  };
  split.querySelector('.split-list').addEventListener('click', e => {
    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    const a = e.target.closest('a.card-item');
    if (!a) return;
    e.preventDefault();
    load(a.href, true);
  });
  window.addEventListener('popstate', () => load(location.href, false));
}
"#;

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
        html data-accent=[app.and_then(|a| a.color.as_deref()).filter(|c| !c.starts_with('#'))]
             style=[app.and_then(|a| a.color.as_deref()).filter(|c| c.starts_with('#')).map(|c| format!("--accent:{c}"))] {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · " (root.title) }
                style { (PreEscaped(CSS)) }
            }
            body {
                header {
                    a.brand href="/" { (root.title) }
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
                script { (PreEscaped(JS)) }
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
    cfg: &App,
    conn: &Connection,
    name: &str,
    target: &str,
    required: bool,
    empty_label: &str,
    autofocus: bool,
    selected: Option<i64>,
    exclude: &dyn Fn(&Row) -> bool,
) -> Result<Markup, AppError> {
    let rows: Vec<Row> = db::fetch(conn, cfg, target, Filter::All, None)?.into_iter().filter(|r| !exclude(r)).collect();
    let t = &cfg.tables[target];
    Ok(html! {
        select name=(name) required[required] autofocus[autofocus] {
            @if !required { option value="" { (empty_label) } }
            @if required && rows.is_empty() { option value="" disabled selected { "(no " (cfg.table_label(target)) ")" } }
            @for r in &rows { option value=(r.id) selected[selected == Some(r.id)] { (db::label(t, r)) } }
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
    cfg: &App,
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
    cfg: &App,
    conn: &Connection,
    table: &str,
    fixed: &Fixed,
    return_to: &str,
    edit: Option<&Row>,
) -> Result<Markup, AppError> {
    use rusqlite::types::Value;
    let t = &cfg.tables[table];
    let hidden_value = |v: Option<i64>| v.map(|v| v.to_string()).unwrap_or_default();
    let recursive = t.is_recursive(table);

    // In a recursive table, a record cannot move under itself (or below it:
    // checked when saving).
    let not_self = |r: &Row| edit.is_some_and(|e| recursive && e.id == r.id);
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
        let f = def.field();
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
            label { (f.label.as_deref().unwrap_or(name)) @if f.required { " *" } (control) }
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
            let label = db::label(t, row);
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
fn delete_form(cfg: &App, conn: &Connection, table: &str, row: &Row, after: &str) -> Result<Markup, AppError> {
    let plan = db::delete_plan(conn, cfg, table, row.id)?;
    let label = db::label(&cfg.tables[table], row);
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
                        @let fl = cfg.tables[t].fields[f.as_str()].field().label.unwrap_or_else(|| f.clone());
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
fn link_form(cfg: &App, conn: &Connection, table: &str, col: &str, to: i64, here: &str) -> Result<Markup, AppError> {
    let t = &cfg.tables[table];
    let rows = db::fetch(conn, cfg, table, Filter::All, None)?;
    // Already linked rows, and (recursive parent) the record and its ancestors, are left out.
    let mut excluded = std::collections::HashSet::new();
    if col == "parent_id" {
        let mut cur = Some(to);
        while let Some(id) = cur {
            if !excluded.insert(id) { break; }
            cur = db::get(conn, cfg, table, id)?.and_then(|r| r.parent_id);
        }
    }
    let idx = t.fields.get_index_of(col);
    let candidates: Vec<&Row> = rows
        .iter()
        .filter(|r| !excluded.contains(&r.id))
        .filter(|r| match idx {
            Some(i) => r.values[i] != rusqlite::types::Value::Integer(to),
            None => r.parent_id != Some(to),
        })
        .collect();
    let (name, _) = cfg.link_label(table, col);
    let body = html! {
        input type="hidden" name="_return" value=(here);
        input type="hidden" name="_col" value=(col);
        input type="hidden" name="_to" value=(to);
        label {
            (cfg.table_label(table))
            select name="_row" required autofocus {
                @if candidates.is_empty() { option value="" disabled selected { "(nothing to link)" } }
                @for r in &candidates { option value=(r.id) { (db::label(t, r)) } }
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
    let back = form
        .get("_return")
        .filter(|r| r.starts_with('/') && !r.starts_with("//"))
        .cloned()
        .unwrap_or_else(|| format!("{}/t/{table}", cfg.base));
    let parent_id = match form.get("_parent").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => match s.parse::<i64>() {
            Ok(id) => Some(id),
            Err(_) => return Ok(redirect_error(&back, "invalid parent")),
        },
    };
    let res = {
        let conn = st.conn.lock().unwrap();
        db::insert(&conn, cfg, &table, parent_id, &form)
    };
    Ok(match res {
        Ok(_) => Redirect::to(&back).into_response(),
        Err(e) => redirect_error(&back, &e),
    })
}

/// Local `_return` of a submitted form, or `default`.
fn form_back(form: &HashMap<String, String>, default: String) -> String {
    form.get("_return").filter(|r| r.starts_with('/') && !r.starts_with("//")).cloned().unwrap_or(default)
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
    let conn = st.conn.lock().unwrap();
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
    let conn = st.conn.lock().unwrap();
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
    let conn = st.conn.lock().unwrap();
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
    let conn = st.conn.lock().unwrap();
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
fn value(cfg: &App, table: &str, row: &Row, i: usize, rels: &RelLabels, link: bool) -> Markup {
    use rusqlite::types::Value;
    let v = &row.values[i];
    let f = cfg.tables[table].fields[i].field();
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

fn cell(cfg: &App, table: &str, row: &Row, i: usize, rels: &RelLabels) -> Markup {
    value(cfg, table, row, i, rels, true)
}

/// Fields of one record as a grid of label / value pairs (no table, no background).
fn record_fields(cfg: &App, conn: &Connection, table: &str, row: &Row) -> Result<Markup, AppError> {
    let t = &cfg.tables[table];
    let rels = db::relation_labels(conn, cfg, table)?;
    let parent = match (&t.parent, row.parent_id) {
        (Some(pt), Some(pid)) => db::get(conn, cfg, pt, pid)?.map(|p| (pt, pid, db::label(&cfg.tables[pt], &p))),
        _ => None,
    };
    Ok(html! {
        dl.record {
            @if let Some((pt, pid, plabel)) = &parent {
                div { dt { (cfg.parent_label(table)) } dd { a href={ (cfg.base) "/t/" (pt) "/" (pid) } { (plabel) } } }
            }
            @for (i, (name, def)) in t.fields.iter().enumerate() {
                div {
                    dt { (def.field().label.unwrap_or_else(|| name.clone())) }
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
    cfg: &App,
    conn: &Connection,
    table: &str,
    title: Option<Markup>,
    rows: &[Row],
    columns: Option<&[String]>,
    hide: Option<&str>,
    sort: Option<(&str, bool)>,
    form: Markup,
    unlink: Option<(&str, &str)>,
) -> Result<Markup, AppError> {
    let t = &cfg.tables[table];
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
        Some(p) => db::fetch(conn, cfg, p, Filter::All, None)?
            .iter()
            .map(|r| (r.id, db::label(&cfg.tables[p], r)))
            .collect(),
        None => HashMap::new(),
    };
    let label_head = match skip.as_slice() {
        [f] => t.fields[*f].field().label.unwrap_or_else(|| f.to_string()),
        _ => "Name".to_string(),
    };
    let sorted = |name: &str| match sort {
        Some((s, desc)) if s == name => Some(if desc { "descending" } else { "ascending" }),
        _ => None,
    };
    let is_num = |i: usize| t.fields[i].field().kind == FieldType::Number;
    Ok(html! {
        div.tcard {
            div.tcard-head {
                div.tcard-title {
                    @if let Some(title) = title { (title) }
                    span.pill { (rows.len()) }
                }
                div.tcard-actions {
                    input.tfilter type="search" placeholder="Filter…" aria-label="Filter rows";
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
                                            (def.field().label.unwrap_or_else(|| name.clone()))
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
                                            Col::Label => td.first { a href=(href) { (db::label(t, r)) } },
                                            Col::Parent => td {
                                                @if let (Some(ptable), Some((pid, plabel))) = (parent_col, r.parent_id.and_then(|p| parents.get(&p).map(|l| (p, l)))) {
                                                    a href={ (cfg.base) "/t/" (ptable) "/" (pid) } { (plabel) }
                                                }
                                            },
                                            Col::Field(i) => td.num[is_num(*i)] { (cell(cfg, table, r, *i, &rels)) },
                                        }
                                    }
                                    @if let Some((col, back)) = unlink {
                                        td.act {
                                            form.unlink method="post" action={ (cfg.base) "/unlink/" (table) "/" (r.id) } {
                                                input type="hidden" name="_col" value=(col);
                                                input type="hidden" name="_return" value=(back);
                                                button.unlink type="submit" title="Unlink" aria-label="Unlink" { (PreEscaped(ICON_UNLINK)) }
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
    let cfg = app_or_404!(st, app);
    let conn = st.conn.lock().unwrap();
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
                @let relations: Vec<(&String, crate::config::Field)> = t.fields.iter()
                    .map(|(f, d)| (f, d.field()))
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
                                (rf.label.clone().unwrap_or_else(|| f.to_string()))
                                @if let Some(target) = &rf.table { span.muted { " · " (cfg.table_label(target)) } }
                            }
                        }
                    }
                    div.ov-fields {
                        @for (f, d) in t.fields.iter().take(6) {
                            @let fd = d.field();
                            span.ov-chip.computed[fd.is_computed()] title=[fd.is_computed().then_some("computed")] {
                                (fd.label.clone().unwrap_or_else(|| f.to_string()))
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
fn view_summary(cfg: &App, k: &ViewKind) -> String {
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
            let label = cfg.tables[table].fields.get(g).and_then(|d| d.field().label).unwrap_or_else(|| g.clone());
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
    let cfg = app_or_404!(st, app);
    let Some(view) = cfg.views.get(&name) else { return not_found("view") };
    let here = return_url(&uri);
    let conn = st.conn.lock().unwrap();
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
    let cfg = app_or_404!(st, app);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let conn = st.conn.lock().unwrap();
    let content = list_view(cfg, &conn, None, &table, None, None, None, &return_url(&uri))?;
    let title = cfg.table_label(&table);
    let body = html! { h1 { (title) } (error_banner(&q)) (content) };
    Ok(layout(&st.cfg, &viewer, Some(cfg), None, title, body))
}

/// Flat table of rows.
#[allow(clippy::too_many_arguments)]
fn list_view(
    cfg: &App,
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
        cfg: &App,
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
        let f = t.fields[idx].field();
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
fn step_at(cfg: &App, steps: &[Step], i: usize) -> Option<Step> {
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
fn step_label(cfg: &App, step: &Step) -> (String, Option<String>) {
    match step.link.as_deref() {
        None => (cfg.table_label(&step.table).to_string(), None),
        Some(col) => cfg.link_label(&step.table, col),
    }
}

/// Miller columns.
fn columns_view(
    cfg: &App,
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

fn item_column(cfg: &App, conn: &Connection, c: ItemColumn) -> Result<Markup, AppError> {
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
            }
            input.filter type="search" placeholder="Filter…" aria-label="Filter";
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
                                a.card-item href=((c.href)(r)) { span.item-label { (db::label(t, r)) } }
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
                                        @let f = def.field();
                                        span.meta {
                                            @if f.kind != FieldType::Enum {
                                                span.k { (f.label.unwrap_or_else(|| name.clone())) }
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
    cfg: &App,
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
    cfg: &App,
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
    cfg: &App,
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
                a href={ (cfg.base) "/t/" (step.table) "/" (r.id) } { (db::label(t, r)) }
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
    cfg: &App,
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
        crumbs.push((ptable.clone(), p.id, db::label(&cfg.tables[&ptable], &p)));
        cur_parent = p.parent_id;
        cur_table = ptable;
    }
    crumbs.reverse();

    // (table, link column): children, then rows pointing here through a relation.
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
        let unlink = db::link_optional(cfg, child, col).then_some((col, here));
        sections.push(table_card(cfg, conn, child, Some(title), &kids, None, Some(col), None, actions, unlink)?);
    }

    let label = db::label(&cfg.tables[table], row);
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
    let cfg = app_or_404!(st, app);
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let conn = st.conn.lock().unwrap();
    let Some(row) = db::get(&conn, cfg, &table, id)? else { return not_found("record") };
    let partial = q.partial.is_some();
    // In the modal, forms return to the page behind it, with the modal reopened.
    let here = match q.back.as_deref().filter(|b| partial && b.starts_with('/') && !b.starts_with("//")) {
        Some(back) => with_param(back, "open", uri.path()),
        None => return_url(&uri),
    };

    // Once deleted: the page behind the modal, else the table.
    let after_delete = match q.back.as_deref().filter(|b| partial && b.starts_with('/') && !b.starts_with("//")) {
        Some(back) => back.to_string(),
        None => format!("{}/t/{table}", cfg.base),
    };
    let body = record_body(cfg, &conn, &table, &row, &here, &after_delete, q.error.as_deref())?;
    let label = db::label(&cfg.tables[&table], &row);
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
