//! JSON API under `/api/`.
//!
//! Authentication: `Authorization: Bearer <token>` (tokens are listed, as
//! SHA-256 digests, under a user in the config), or the session cookie of a
//! logged-in browser. A token acts as its user, with the same per-app read /
//! write access. Without users in the config, the API is open, like the pages.
//!
//! Rows are `{"id", "label", "fields": {...}}`: fields and links (as ids,
//! the owner link first); computed fields are included (read-only). Writes
//! take `{"fields": {...}}`.

use axum::Json;
use serde_json::{Map, Value as JsonValue, json};

use super::*;
use crate::config::{Access, Field};
use crate::expr::{Expr, Op};

/// An API error: a status and a message, sent as `{"error": "..."}`.
pub(super) struct ApiError(StatusCode, String);

impl ApiError {
    fn new(status: StatusCode, msg: impl Into<String>) -> Self {
        ApiError(status, msg.into())
    }
    fn bad(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, msg)
    }
    fn not_found(what: &str) -> Self {
        Self::new(StatusCode::NOT_FOUND, format!("{what} not found"))
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        eprintln!("api error: {e:#}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal error (details in the server log)")
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        anyhow::Error::from(e).into()
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

type ApiResult = Result<Response, ApiError>;

/// The user of an API request: a bearer token, else the session cookie.
/// `None` only when authentication is disabled.
fn api_user(st: &AppState, headers: &axum::http::HeaderMap) -> Result<Option<String>, ApiError> {
    if let Some(token) = auth::bearer_token(headers) {
        let user = st.cfg.token_users.get(&auth::token_digest(token)).cloned();
        return user.map(Some).ok_or_else(|| ApiError::new(StatusCode::UNAUTHORIZED, "invalid token"));
    }
    let user = auth::cookie_token(headers).and_then(|t| st.sessions.user(&t));
    if user.is_none() && st.cfg.auth_enabled() {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "authentication required (Authorization: Bearer <token>)"));
    }
    Ok(user)
}

/// The app and table of a request, checked against the user's access.
fn target<'a>(
    st: &'a AppState,
    headers: &axum::http::HeaderMap,
    app: &str,
    table: Option<&str>,
    write: bool,
) -> Result<(&'a App, Access, Option<String>), ApiError> {
    let user = api_user(st, headers)?;
    let cfg = st.cfg.apps.get(app).ok_or_else(|| ApiError::not_found("app"))?;
    let access = st
        .cfg
        .access(cfg, user.as_deref())
        .ok_or_else(|| ApiError::new(StatusCode::FORBIDDEN, "no access to this app"))?;
    if write && access != Access::Write {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "read-only access"));
    }
    if let Some(t) = table
        && !cfg.tables.contains_key(t)
    {
        return Err(ApiError::not_found("table"));
    }
    Ok((cfg, access, user))
}

fn access_name(a: Access) -> &'static str {
    match a {
        Access::Read => "read",
        Access::Write => "write",
    }
}

fn json_value(v: &rusqlite::types::Value) -> JsonValue {
    use rusqlite::types::Value;
    match v {
        Value::Integer(i) => json!(i),
        Value::Real(x) => json!(x),
        Value::Text(s) => json!(s),
        Value::Null | Value::Blob(_) => JsonValue::Null,
    }
}

fn row_json(cfg: &App, table: &str, r: &Row) -> JsonValue {
    let t = &cfg.tables[table];
    let mut fields: Map<String, JsonValue> = Map::new();
    if let Some(owner) = &t.owner {
        fields.insert(owner.clone(), json!(r.parent_id));
    }
    fields.extend(t.fields.iter().zip(&r.values).map(|((name, f), v)| (name.clone(), field_value_json(f, v))));
    let mut out = Map::new();
    out.insert("id".into(), json!(r.id));
    out.insert("label".into(), json!(r.display()));
    out.insert("fields".into(), JsonValue::Object(fields));
    JsonValue::Object(out)
}

/// A field value in JSON: conditions as `true` / `false`.
fn field_value_json(f: &Field, v: &rusqlite::types::Value) -> JsonValue {
    match (f.kind, v) {
        (FieldType::Bool, rusqlite::types::Value::Integer(b)) => json!(*b != 0),
        _ => json_value(v),
    }
}

fn field_json(f: &Field) -> JsonValue {
    let kind = serde_json::to_value(f.kind).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    let mut out = json!({ "type": kind, "label": f.label, "required": f.required, "computed": f.is_computed() });
    if let Some(t) = &f.table {
        out["table"] = json!(t);
    }
    if f.kind == FieldType::Enum {
        out["values"] = f.options().iter().map(|o| json!({ "value": o.value, "label": o.label })).collect();
    }
    out
}

/// `GET /api`: the apps the caller may use.
pub(super) async fn api_apps(State(st): St, headers: axum::http::HeaderMap) -> ApiResult {
    let user = api_user(&st, &headers)?;
    let apps: Vec<JsonValue> = st
        .cfg
        .apps
        .values()
        .filter_map(|a| {
            let access = st.cfg.access(a, user.as_deref())?;
            Some(json!({ "name": a.name, "title": a.title(), "access": access_name(access) }))
        })
        .collect();
    Ok(Json(json!({ "apps": apps })).into_response())
}

/// `GET /api/{app}`: the schema of an app.
pub(super) async fn api_schema(State(st): St, headers: axum::http::HeaderMap, Path(app): Path<String>) -> ApiResult {
    let (cfg, access, _) = target(&st, &headers, &app, None, false)?;
    let tables: Map<String, JsonValue> = cfg
        .tables
        .iter()
        .map(|(name, t)| {
            let mut fields: Map<String, JsonValue> = Map::new();
            if let (Some(owner), Some(to)) = (&t.owner, &t.parent) {
                let label = cfg.parent_label(name);
                fields.insert(owner.clone(), json!({ "type": "relation", "label": label, "table": to, "owner": true }));
            }
            fields.extend(t.fields.iter().map(|(n, f)| (n.clone(), field_json(f))));
            (name.clone(), json!({ "label": cfg.table_label(name), "fields": fields }))
        })
        .collect();
    Ok(Json(json!({ "name": cfg.name, "title": cfg.title(), "access": access_name(access), "tables": tables }))
        .into_response())
}

/// Query parameters of a list that are not field filters.
const LIST_PARAMS: &[&str] = &["limit", "offset", "sort", "desc"];

/// `GET /api/{app}/{table}?limit=&offset=&sort=&desc=&parent=&<field>=<value>`
/// (an empty value matches empty fields).
pub(super) async fn api_list(
    State(st): St,
    headers: axum::http::HeaderMap,
    Path((app, table)): Path<(String, String)>,
    Query(q): Query<Vec<(String, String)>>,
) -> ApiResult {
    let (cfg, _, user) = target(&st, &headers, &app, Some(&table), false)?;
    let t = &cfg.tables[&table];
    let param = |k: &str| q.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let number = |k: &str, default: i64| -> Result<i64, ApiError> {
        param(k).map_or(Ok(default), |v| v.parse().map_err(|_| ApiError::bad(format!("'{k}' must be a number"))))
    };
    let limit = number("limit", 100)?.clamp(1, 1000);
    let offset = number("offset", 0)?.max(0);
    let sort = param("sort");
    if let Some(s) = sort
        && s != "id"
        && !t.fields.contains_key(s)
    {
        return Err(ApiError::bad(format!("cannot sort on unknown field '{s}'")));
    }
    let desc = matches!(param("desc"), Some("1" | "true"));
    // `field=value` (all must hold; an empty value matches empty fields).
    let mut conditions = vec![];
    for (k, v) in q.iter().filter(|(k, _)| !LIST_PARAMS.contains(&k.as_str())) {
        if !t.fields.contains_key(k) && t.owner.as_ref() != Some(k) {
            return Err(ApiError::bad(format!("unknown field '{k}'")));
        }
        let field = Expr::Ref(k.clone());
        conditions.push(match v.is_empty() {
            true => Expr::Call(Op::Empty, vec![field]),
            false => Expr::Call(Op::Eq, vec![field, Expr::Text(v.clone())]),
        });
    }
    let mut cond = match conditions.len() {
        0 => None,
        1 => conditions.pop(),
        _ => Some(Expr::Call(Op::And, conditions)),
    };
    if let Some(c) = &mut cond {
        crate::expr::check_filter(cfg, &table, c).map_err(|e| ApiError::bad(format!("{e:#}")))?;
    }
    let conn = st.db(user.as_deref())?;
    let total = db::count_where(&conn, cfg, &table, Filter::All, cond.as_ref())?;
    let filter = Filter::All;
    let page = Some(db::Page { limit, offset });
    let rows = db::fetch_page(&conn, cfg, &table, filter, cond.as_ref(), sort.map(|s| (s, desc)), page)?;
    let rows: Vec<JsonValue> = rows.iter().map(|r| row_json(cfg, &table, r)).collect();
    Ok(Json(json!({ "total": total, "limit": limit, "offset": offset, "rows": rows })).into_response())
}

/// `GET /api/{app}/{table}/{id}`
pub(super) async fn api_get(
    State(st): St,
    headers: axum::http::HeaderMap,
    Path((app, table, id)): Path<(String, String, i64)>,
) -> ApiResult {
    let (cfg, _, user) = target(&st, &headers, &app, Some(&table), false)?;
    let row = db::get(&*st.db(user.as_deref())?, cfg, &table, id)?.ok_or_else(|| ApiError::not_found("record"))?;
    Ok(Json(row_json(cfg, &table, &row)).into_response())
}

/// The body of a write: `{"fields": {...}}` (fields and links).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteBody {
    #[serde(default)]
    fields: Map<String, JsonValue>,
}

/// Parses a write body; errors are API errors (400, in JSON) rather than
/// the framework's plain-text rejections.
fn write_body(bytes: &[u8]) -> Result<WriteBody, ApiError> {
    serde_json::from_slice(bytes).map_err(|e| ApiError::bad(format!("invalid JSON body: {e}")))
}

/// The owner link of a write, if given: `Some(None)` to clear it.
fn owner_of(t: &crate::config::Table, fields: &Map<String, JsonValue>) -> Result<Option<Option<i64>>, ApiError> {
    let Some(v) = t.owner.as_ref().and_then(|o| fields.get(o)) else { return Ok(None) };
    match v {
        JsonValue::Null => Ok(Some(None)),
        v => v.as_i64().map(|id| Some(Some(id))).ok_or_else(|| ApiError::bad("a link takes the id of a row")),
    }
}

/// JSON field values as the text the form validation expects (the owner
/// link apart: `owner_of`).
fn form_fields(t: &crate::config::Table, fields: &Map<String, JsonValue>) -> Result<HashMap<String, String>, ApiError> {
    let mut out = HashMap::new();
    for (k, v) in fields {
        if t.owner.as_ref() == Some(k) {
            continue;
        }
        let f = t.fields.get(k).ok_or_else(|| ApiError::bad(format!("unknown field '{k}'")))?;
        if f.is_computed() {
            return Err(ApiError::bad(format!("'{k}' is computed and cannot be set")));
        }
        let text = match v {
            JsonValue::Null => String::new(),
            JsonValue::String(s) => s.clone(),
            JsonValue::Number(n) => n.to_string(),
            JsonValue::Bool(b) => b.to_string(),
            _ => return Err(ApiError::bad(format!("'{k}' must be a scalar value"))),
        };
        out.insert(k.clone(), text);
    }
    Ok(out)
}

/// `POST /api/{app}/{table}`: creates a row; answers 201 with it.
pub(super) async fn api_create(
    State(st): St,
    headers: axum::http::HeaderMap,
    Path((app, table)): Path<(String, String)>,
    bytes: axum::body::Bytes,
) -> ApiResult {
    let body = write_body(&bytes)?;
    let (cfg, _, user) = target(&st, &headers, &app, Some(&table), true)?;
    let form = form_fields(&cfg.tables[&table], &body.fields)?;
    let owner = owner_of(&cfg.tables[&table], &body.fields)?.flatten();
    let conn = st.db(user.as_deref())?;
    let id = db::insert(&conn, cfg, &table, owner, &form).map_err(ApiError::bad)?;
    let row = db::get(&conn, cfg, &table, id)?.ok_or_else(|| ApiError::not_found("record"))?;
    Ok((StatusCode::CREATED, Json(row_json(cfg, &table, &row))).into_response())
}

/// `PATCH /api/{app}/{table}/{id}`: changes the given fields and links;
/// the others keep their values.
pub(super) async fn api_update(
    State(st): St,
    headers: axum::http::HeaderMap,
    Path((app, table, id)): Path<(String, String, i64)>,
    bytes: axum::body::Bytes,
) -> ApiResult {
    let body = write_body(&bytes)?;
    let (cfg, _, user) = target(&st, &headers, &app, Some(&table), true)?;
    let t = &cfg.tables[&table];
    let conn = st.db(user.as_deref())?;
    let current = db::get(&conn, cfg, &table, id)?.ok_or_else(|| ApiError::not_found("record"))?;
    let mut form: HashMap<String, String> = t
        .fields
        .iter()
        .zip(&current.values)
        .filter(|((_, f), _)| !f.is_computed())
        .map(|((name, _), v)| (name.clone(), db::show(v)))
        .collect();
    form.extend(form_fields(t, &body.fields)?);
    let parent = owner_of(t, &body.fields)?.unwrap_or(current.parent_id);
    db::update(&conn, cfg, &table, id, parent, &form).map_err(ApiError::bad)?;
    let row = db::get(&conn, cfg, &table, id)?.ok_or_else(|| ApiError::not_found("record"))?;
    Ok(Json(row_json(cfg, &table, &row)).into_response())
}

/// `DELETE /api/{app}/{table}/{id}`: deletes the row and its children
/// (recursively); answers with the number of rows deleted per table.
pub(super) async fn api_delete(
    State(st): St,
    headers: axum::http::HeaderMap,
    Path((app, table, id)): Path<(String, String, i64)>,
) -> ApiResult {
    let (cfg, _, user) = target(&st, &headers, &app, Some(&table), true)?;
    let conn = st.db(user.as_deref())?;
    if !db::exists(&conn, cfg, &table, id)? {
        return Err(ApiError::not_found("record"));
    }
    let plan = db::delete_plan(&conn, cfg, &table, id)?;
    db::delete(&conn, cfg, &table, id)?;
    let deleted: Map<String, JsonValue> = plan.deleted.iter().map(|(t, ids)| (t.clone(), json!(ids.len()))).collect();
    let unlinked: Vec<JsonValue> =
        plan.unlinked.iter().map(|(t, f, n)| json!({ "table": t, "field": f, "rows": n })).collect();
    Ok(Json(json!({ "deleted": deleted, "unlinked": unlinked })).into_response())
}
