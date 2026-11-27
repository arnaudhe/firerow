//! HTTP handlers and HTML rendering.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::{
    Form, Router,
    extract::{Path, Query, State},
    http::{StatusCode, Uri},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use maud::{DOCTYPE, Markup, PreEscaped, html};
use rusqlite::Connection;

use crate::config::{Config, FieldType, Step, ViewKind};
use crate::db::{self, Filter, RelLabels, Row};

pub struct AppState {
    pub cfg: Config,
    pub conn: Mutex<Connection>,
}

type St = State<Arc<AppState>>;

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(home))
        .route("/v/{view}", get(view_page))
        .route("/t/{table}", get(table_page))
        .route("/t/{table}/{id}", get(record_page))
        .route("/create/{table}", post(create))
        .with_state(state)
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

fn not_found(what: &str) -> Page {
    Ok((StatusCode::NOT_FOUND, format!("{what} not found")).into_response())
}

#[derive(serde::Deserialize, Default)]
struct PageQuery {
    sel: Option<String>,
    error: Option<String>,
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
:root { --bg:#f7f7f8; --fg:#1d1d1f; --muted:#6b6b73; --line:#dcdce0; --card:#fff;
        --accent:#c2410c; --accent-bg:#fff1e8; --err:#b91c1c; }
@media (prefers-color-scheme: dark) {
  :root { --bg:#16161a; --fg:#e8e8ea; --muted:#9a9aa3; --line:#33333a; --card:#1f1f24;
          --accent:#fb923c; --accent-bg:#3a2315; --err:#f87171; }
}
* { box-sizing: border-box; }
body { margin:0; font:15px/1.45 system-ui, sans-serif; background:var(--bg); color:var(--fg); }
a { color:var(--accent); text-decoration:none; } a:hover { text-decoration:underline; }
header { display:flex; gap:1.2rem; align-items:center; flex-wrap:wrap; padding:.7rem 1.2rem;
         background:var(--card); border-bottom:1px solid var(--line); }
header .brand { font-weight:700; color:var(--fg); margin-right:1rem; }
header a.active { font-weight:600; border-bottom:2px solid var(--accent); }
main { padding:1.2rem; }
h1 { font-size:1.35rem; margin:0 0 1rem; } h2 { font-size:1.05rem; margin:1.4rem 0 .5rem; }
.muted { color:var(--muted); }
.error { background:var(--card); border:1px solid var(--err); color:var(--err);
         padding:.5rem .8rem; border-radius:6px; margin-bottom:1rem; }
table.data { border-collapse:collapse; background:var(--card); width:100%; }
table.data th, table.data td { border-bottom:1px solid var(--line); padding:.4rem .6rem; text-align:left; }
table.data th { font-size:.8rem; text-transform:uppercase; letter-spacing:.03em; color:var(--muted); }
.columns { display:flex; gap:.8rem; overflow-x:auto; align-items:flex-start; padding-bottom:1rem; }
.col { flex:0 0 260px; background:var(--card); border:1px solid var(--line); border-radius:8px; }
.col h3 { margin:0; padding:.5rem .7rem; font-size:.8rem; text-transform:uppercase;
          letter-spacing:.03em; color:var(--muted); border-bottom:1px solid var(--line); }
.col ul { list-style:none; margin:0; padding:.3rem 0; }
.col li a { display:block; padding:.3rem .7rem; color:var(--fg); }
.col li a.sel { background:var(--accent-bg); color:var(--accent); font-weight:600; }
.col .empty { padding:.4rem .7rem; color:var(--muted); font-style:italic; }
.col form { border-top:1px solid var(--line); }
.tree ul { list-style:none; padding-left:1.1rem; margin:.2rem 0; border-left:1px dashed var(--line); }
.tree > ul { padding-left:0; border:0; }
.tree li { margin:.15rem 0; }
.tree .kind { font-size:.75rem; color:var(--muted); margin-left:.3rem; }
.tree .via { font-size:.75rem; color:var(--muted); margin-left:.3rem; font-style:italic; }
h2 .via { font-weight:400; font-size:.85rem; color:var(--muted); }
details.add { margin:.3rem 0; }
details.add summary { cursor:pointer; color:var(--accent); font-size:.9rem; padding:.3rem .7rem; }
form.create { display:grid; gap:.4rem; padding:.5rem .7rem .7rem; max-width:420px; }
form.create label { display:grid; gap:.15rem; font-size:.85rem; color:var(--muted); }
input, select, button { font:inherit; padding:.35rem .45rem; border:1px solid var(--line);
         border-radius:5px; background:var(--bg); color:var(--fg); }
button { background:var(--accent); border-color:var(--accent); color:#fff; cursor:pointer; }
.crumbs { margin-bottom:.6rem; color:var(--muted); }
.cards { display:grid; grid-template-columns:repeat(auto-fill,minmax(220px,1fr)); gap:.8rem; }
.card { background:var(--card); border:1px solid var(--line); border-radius:8px; padding:.8rem; }
"#;

fn layout(cfg: &Config, active: Option<&str>, title: &str, body: Markup) -> Response {
    html! {
        (DOCTYPE)
        html {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · " (cfg.title) }
                style { (PreEscaped(CSS)) }
            }
            body {
                header {
                    a.brand href="/" { (cfg.title) }
                    @for (name, view) in &cfg.views {
                        a.active[active == Some(name.as_str())] href={ "/v/" (name) } {
                            (view.title.as_deref().unwrap_or(name))
                        }
                    }
                }
                main { (body) }
            }
        }
    }
    .into_response()
}

fn error_banner(q: &PageQuery) -> Markup {
    html! { @if let Some(e) = &q.error { div.error { (e) } } }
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
        FieldType::String | FieldType::Relation => "text",
        FieldType::Number => "number",
        FieldType::Date => "date",
        FieldType::Datetime => "datetime-local",
    }
}

/// Drop-down listing every row of `target`.
fn row_select(
    st: &AppState,
    conn: &Connection,
    name: &str,
    target: &str,
    required: bool,
    empty_label: &str,
) -> Result<Markup, AppError> {
    let rows = db::fetch(conn, &st.cfg, target, Filter::All, None)?;
    let t = &st.cfg.tables[target];
    Ok(html! {
        select name=(name) required[required] {
            @if !required { option value="" { (empty_label) } }
            @if required && rows.is_empty() { option value="" disabled selected { "(no " (st.cfg.table_label(target)) ")" } }
            @for r in &rows { option value=(r.id) { (db::label(t, r)) } }
        }
    })
}

fn create_form(
    st: &AppState,
    conn: &Connection,
    table: &str,
    fixed: &Fixed,
    return_to: &str,
) -> Result<Markup, AppError> {
    let cfg = &st.cfg;
    let t = &cfg.tables[table];
    let hidden_value = |v: Option<i64>| v.map(|v| v.to_string()).unwrap_or_default();

    let parent = match (&t.parent, fixed_value(fixed, "parent_id")) {
        (None, _) => html! {},
        (Some(_), Some(v)) => html! { input type="hidden" name="_parent" value=(hidden_value(v)); },
        (Some(ptable), None) => html! {
            label {
                (cfg.table_label(ptable))
                (row_select(st, conn, "_parent", ptable, !t.is_recursive(table), "— none —")?)
            }
        },
    };
    let mut inputs = vec![];
    for (name, def) in &t.fields {
        let f = def.field();
        if let Some(v) = fixed_value(fixed, name) {
            inputs.push(html! { input type="hidden" name=(name) value=(hidden_value(v)); });
            continue;
        }
        let control = match &f.table {
            Some(target) => row_select(st, conn, name, target, f.required, "—")?,
            None => html! {
                input type=(input_type(f.kind)) name=(name) required[f.required]
                    step=[(f.kind == FieldType::Number).then_some("any")];
            },
        };
        inputs.push(html! {
            label { (f.label.as_deref().unwrap_or(name)) @if f.required { " *" } (control) }
        });
    }
    Ok(html! {
        details.add {
            summary { "+ Add " (cfg.table_label(table)) }
            form.create method="post" action={ "/create/" (table) } {
                input type="hidden" name="_return" value=(return_to);
                (parent)
                @for i in inputs { (i) }
                button type="submit" { "Create" }
            }
        }
    })
}

async fn create(
    State(st): St,
    Path(table): Path<String>,
    Form(form): Form<Vec<(String, String)>>,
) -> Page {
    if !st.cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let form: HashMap<String, String> = form.into_iter().collect();
    let back = form
        .get("_return")
        .filter(|r| r.starts_with('/') && !r.starts_with("//"))
        .cloned()
        .unwrap_or_else(|| format!("/t/{table}"));
    let parent_id = match form.get("_parent").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => None,
        Some(s) => match s.parse::<i64>() {
            Ok(id) => Some(id),
            Err(_) => return Ok(redirect_error(&back, "invalid parent")),
        },
    };
    let res = {
        let conn = st.conn.lock().unwrap();
        db::insert(&conn, &st.cfg, &table, parent_id, &form)
    };
    Ok(match res {
        Ok(_) => Redirect::to(&back).into_response(),
        Err(e) => redirect_error(&back, &e),
    })
}

fn redirect_error(back: &str, msg: &str) -> Response {
    let sep = if back.contains('?') { '&' } else { '?' };
    Redirect::to(&format!("{back}{sep}error={}", urlencoding::encode(msg))).into_response()
}

// ---------------------------------------------------------------------------
// Values

/// A field value; relations are rendered as links to the referenced row.
fn cell(row: &Row, i: usize, rels: &RelLabels) -> Markup {
    let v = &row.values[i];
    match (rels.get(&i), v) {
        (Some((target, labels)), rusqlite::types::Value::Integer(id)) => html! {
            a href={ "/t/" (target) "/" (id) } {
                (labels.get(id).cloned().unwrap_or_else(|| format!("#{id}")))
            }
        },
        _ => html! { (db::show(v)) },
    }
}

fn fields_table(st: &AppState, conn: &Connection, table: &str, row: &Row) -> Result<Markup, AppError> {
    let t = &st.cfg.tables[table];
    let rels = db::relation_labels(conn, &st.cfg, table)?;
    Ok(html! {
        table.data {
            @for (i, (name, def)) in t.fields.iter().enumerate() {
                tr {
                    th { (def.field().label.unwrap_or_else(|| name.clone())) }
                    td { (cell(row, i, &rels)) }
                }
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Pages

async fn home(State(st): St) -> Page {
    let cfg = &st.cfg;
    let body = html! {
        h1 { (cfg.title) }
        @if !cfg.views.is_empty() {
            h2 { "Views" }
            div.cards {
                @for (name, view) in &cfg.views {
                    a.card href={ "/v/" (name) } {
                        strong { (view.title.as_deref().unwrap_or(name)) }
                        div.muted { (view_kind_name(&view.kind)) " · " (view.kind.tables().join(" › ")) }
                    }
                }
            }
        }
        h2 { "Tables" }
        div.cards {
            @for (name, t) in &cfg.tables {
                a.card href={ "/t/" (name) } {
                    strong { (cfg.table_label(name)) }
                    div.muted {
                        (t.fields.len()) " fields"
                        @if let Some(p) = &t.parent { " · parent: " (cfg.table_label(p)) }
                        @for (_, d) in t.fields.iter().filter(|(_, d)| d.field().table.is_some()) {
                            " · → " (cfg.table_label(d.field().table.as_deref().unwrap()))
                        }
                    }
                }
            }
        }
    };
    Ok(layout(cfg, None, "Home", body))
}

fn view_kind_name(k: &ViewKind) -> &'static str {
    match k {
        ViewKind::List { .. } => "list",
        ViewKind::Columns { .. } => "columns",
        ViewKind::Tree { .. } => "tree",
    }
}

async fn view_page(State(st): St, Path(name): Path<String>, Query(q): Query<PageQuery>, uri: Uri) -> Page {
    let Some(view) = st.cfg.views.get(&name) else { return not_found("view") };
    let here = return_url(&uri);
    let conn = st.conn.lock().unwrap();
    let content = match &view.kind {
        ViewKind::List { table, columns, sort, desc } => list_view(
            &st,
            &conn,
            table,
            columns.as_deref(),
            sort.as_deref().map(|s| (s, *desc)),
            &here,
        )?,
        ViewKind::Columns { path } => {
            let steps = st.cfg.resolve_path(path)?;
            columns_view(&st, &conn, &name, &steps, q.sel.as_deref())?
        }
        ViewKind::Tree { path, max_depth } => {
            let steps = st.cfg.resolve_path(path)?;
            tree_view(&st, &conn, &steps, *max_depth, &here)?
        }
    };
    let title = view.title.as_deref().unwrap_or(&name);
    let body = html! { h1 { (title) } (error_banner(&q)) (content) };
    Ok(layout(&st.cfg, Some(&name), title, body))
}

async fn table_page(State(st): St, Path(table): Path<String>, Query(q): Query<PageQuery>, uri: Uri) -> Page {
    if !st.cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let conn = st.conn.lock().unwrap();
    let content = list_view(&st, &conn, &table, None, None, &return_url(&uri))?;
    let title = st.cfg.table_label(&table);
    let body = html! { h1 { (title) } (error_banner(&q)) (content) };
    Ok(layout(&st.cfg, None, title, body))
}

/// Flat table of rows.
fn list_view(
    st: &AppState,
    conn: &Connection,
    table: &str,
    columns: Option<&[String]>,
    sort: Option<(&str, bool)>,
    here: &str,
) -> Result<Markup, AppError> {
    let cfg = &st.cfg;
    let t = &cfg.tables[table];
    let rows = db::fetch(conn, cfg, table, Filter::All, sort)?;
    let rels = db::relation_labels(conn, cfg, table)?;
    let shown: Vec<(usize, &str)> = match columns {
        Some(cols) => cols
            .iter()
            .filter_map(|c| t.fields.get_index_of(c).map(|i| (i, c.as_str())))
            .collect(),
        None => t.fields.keys().enumerate().map(|(i, k)| (i, k.as_str())).collect(),
    };
    // Parent labels, resolved once.
    let parents: HashMap<i64, String> = match &t.parent {
        Some(p) => db::fetch(conn, cfg, p, Filter::All, None)?
            .iter()
            .map(|r| (r.id, db::label(&cfg.tables[p], r)))
            .collect(),
        None => HashMap::new(),
    };
    Ok(html! {
        table.data {
            thead { tr {
                th { "" }
                @if let Some(p) = &t.parent { th { (cfg.table_label(p)) } }
                @for (i, c) in &shown {
                    th { (t.fields[*i].field().label.unwrap_or_else(|| c.to_string())) }
                }
            } }
            tbody {
                @for r in &rows {
                    tr {
                        td { a href={ "/t/" (table) "/" (r.id) } { "#" (r.id) } }
                        @if let Some(ptable) = &t.parent {
                            td { @if let Some((pid, plabel)) = r.parent_id.and_then(|p| parents.get(&p).map(|l| (p, l))) {
                                a href={ "/t/" (ptable) "/" (pid) } { (plabel) }
                            } }
                        }
                        @for (i, _) in &shown { td { (cell(r, *i, &rels)) } }
                    }
                }
                @if rows.is_empty() {
                    tr { td.muted colspan=(shown.len() + 2) { "No rows yet." } }
                }
            }
        }
        (create_form(st, conn, table, &vec![], here)?)
    })
}

/// Step at depth `i` of a path, following the recursion of the last step past its end.
fn step_at(cfg: &Config, steps: &[Step], i: usize) -> Option<Step> {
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

/// "via year" note when a step follows a relation field rather than the parent.
fn via(cfg: &Config, step: &Step) -> Option<String> {
    match step.link.as_deref() {
        None | Some("parent_id") => None,
        Some(f) => Some(
            cfg.tables[&step.table].fields[f].field().label.unwrap_or_else(|| f.to_string()),
        ),
    }
}

/// Miller columns.
fn columns_view(
    st: &AppState,
    conn: &Connection,
    view: &str,
    steps: &[Step],
    sel: Option<&str>,
) -> Result<Markup, AppError> {
    let cfg = &st.cfg;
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
        let here = if joined.is_empty() { format!("/v/{view}") } else { format!("/v/{view}?sel={joined}") };
        let link_prefix = if joined.is_empty() { String::new() } else { format!("{joined},") };
        cols.push(Column { step, rows, selected, fixed, link_prefix, here });
        match selected {
            Some(id) => prefix.push(id),
            None => break,
        }
        i += 1;
    }
    // When the path ends on a selected row, show its fields in a last column.
    let detail = match cols.last() {
        Some(Column { step, selected: Some(id), .. }) => {
            db::get(conn, cfg, &step.table, *id)?.map(|r| (step.table.clone(), r))
        }
        _ => None,
    };

    let mut rendered = vec![];
    for c in &cols {
        let t = &cfg.tables[&c.step.table];
        rendered.push(html! {
            div.col {
                h3 {
                    (cfg.table_label(&c.step.table))
                    @if let Some(v) = via(cfg, &c.step) { " · via " (v) }
                }
                @if c.rows.is_empty() { div.empty { "empty" } }
                ul {
                    @for r in &c.rows {
                        li { a.sel[c.selected == Some(r.id)] href={ "/v/" (view) "?sel=" (c.link_prefix) (r.id) } {
                            (db::label(t, r))
                        } }
                    }
                }
                (create_form(st, conn, &c.step.table, &c.fixed, &c.here)?)
            }
        });
    }
    let detail = match &detail {
        Some((table, row)) => Some(html! {
            div.col {
                h3 { (cfg.table_label(table)) " #" (row.id) }
                (fields_table(st, conn, table, row)?)
                div.empty { a href={ "/t/" (table) "/" (row.id) } { "Open record →" } }
            }
        }),
        None => None,
    };
    Ok(html! {
        div.columns {
            @for c in rendered { (c) }
            @if let Some(d) = detail { (d) }
        }
    })
}

/// Nested tree.
fn tree_view(
    st: &AppState,
    conn: &Connection,
    steps: &[Step],
    max_depth: usize,
    here: &str,
) -> Result<Markup, AppError> {
    let cfg = &st.cfg;
    let rec = cfg.recursion(steps);
    let (filter, fixed) = root_of(steps, &rec);
    let root = &steps[0];
    let rows = db::fetch(conn, cfg, &root.table, filter, None)?;
    Ok(html! {
        div.tree { (tree_level(st, conn, steps, 0, root, &rows, max_depth)?) }
        (create_form(st, conn, &root.table, &fixed, here)?)
    })
}

fn tree_level(
    st: &AppState,
    conn: &Connection,
    steps: &[Step],
    depth: usize,
    step: &Step,
    rows: &[Row],
    max_depth: usize,
) -> Result<Markup, AppError> {
    let cfg = &st.cfg;
    let t = &cfg.tables[&step.table];
    let next = step_at(cfg, steps, depth + 1);
    let mut items = vec![];
    for r in rows {
        let children = match (&next, depth + 1 < max_depth) {
            (Some(ns), true) => {
                let kids = db::fetch(conn, cfg, &ns.table, under(ns, r.id).0, None)?;
                if kids.is_empty() { None } else { Some(tree_level(st, conn, steps, depth + 1, ns, &kids, max_depth)?) }
            }
            _ => None,
        };
        items.push(html! {
            li {
                a href={ "/t/" (step.table) "/" (r.id) } { (db::label(t, r)) }
                span.kind { (cfg.table_label(&step.table)) }
                @if let Some(v) = via(cfg, step) { span.via { "via " (v) } }
                @if let Some(c) = children { (c) }
            }
        });
    }
    Ok(html! { ul { @for i in items { (i) } } })
}

/// Record detail: ancestors, fields, children of every child table and
/// rows of every table linked to this one through a relation field.
async fn record_page(
    State(st): St,
    Path((table, id)): Path<(String, i64)>,
    Query(q): Query<PageQuery>,
    uri: Uri,
) -> Page {
    let cfg = &st.cfg;
    if !cfg.tables.contains_key(&table) {
        return not_found("table");
    }
    let conn = st.conn.lock().unwrap();
    let Some(row) = db::get(&conn, cfg, &table, id)? else { return not_found("record") };
    let here = return_url(&uri);

    // Walk up the parent chain (bounded, in case of cycles).
    let mut crumbs = vec![];
    let (mut cur_table, mut cur_parent) = (table.clone(), row.parent_id);
    while let (Some(pid), Some(ptable)) = (cur_parent, cfg.tables[&cur_table].parent.clone()) {
        if crumbs.len() > 50 { break; }
        let Some(p) = db::get(&conn, cfg, &ptable, pid)? else { break };
        crumbs.push((ptable.clone(), p.id, db::label(&cfg.tables[&ptable], &p)));
        cur_parent = p.parent_id;
        cur_table = ptable;
    }
    crumbs.reverse();

    // (table, link column, "via" label)
    let mut links: Vec<(&str, &str, Option<String>)> =
        cfg.children_of(&table).map(|c| (c, "parent_id", None)).collect();
    for (t, f) in cfg.relations_to(&table) {
        let label = cfg.tables[t].fields[f].field().label.unwrap_or_else(|| f.to_string());
        links.push((t, f, Some(label)));
    }
    let mut sections = vec![];
    for (child, col, via) in links {
        let ct = &cfg.tables[child];
        let kids = db::fetch(&conn, cfg, child, Filter::Link(col, Some(id)), None)?;
        let fixed = vec![(col.to_string(), Some(id))];
        sections.push(html! {
            h2 {
                (cfg.table_label(child)) " "
                @if let Some(v) = &via { span.via { "via " (v) " " } }
                span.muted { "(" (kids.len()) ")" }
            }
            @if kids.is_empty() { p.muted { "None." } }
            ul {
                @for k in &kids { li { a href={ "/t/" (child) "/" (k.id) } { (db::label(ct, k)) } } }
            }
            (create_form(&st, &conn, child, &fixed, &here)?)
        });
    }

    let label = db::label(&cfg.tables[&table], &row);
    let body = html! {
        div.crumbs {
            a href={ "/t/" (table) } { (cfg.table_label(&table)) }
            @for (t, pid, l) in &crumbs { " › " a href={ "/t/" (t) "/" (pid) } { (l) } }
        }
        h1 { (label) }
        (error_banner(&q))
        (fields_table(&st, &conn, &table, &row)?)
        @for s in sections { (s) }
    };
    Ok(layout(cfg, None, &label, body))
}
