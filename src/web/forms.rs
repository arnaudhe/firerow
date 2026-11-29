//! Forms (create, edit, delete, link) shown in modal dialogs, and the POST
//! handlers that apply them.

use super::*;

/// Link columns whose value is imposed by the context of a create form:
/// `("parent_id", Some(3))`, `("year", Some(7))`, `("parent_id", None)` (root)…
pub(super) type Fixed = Vec<(String, Option<String>)>;

pub(super) fn fixed_value<'a>(fixed: &'a Fixed, col: &str) -> Option<Option<&'a str>> {
    fixed.iter().find(|(c, _)| c == col).map(|(_, v)| v.as_deref())
}

pub(super) fn input_type(kind: FieldType) -> &'static str {
    match kind {
        FieldType::String | FieldType::Relation | FieldType::Enum | FieldType::Bool => "text",
        FieldType::Url => "url",
        FieldType::Number => "number",
        FieldType::Date => "date",
        FieldType::Datetime => "datetime-local",
    }
}

/// Drop-down listing every row of `target`.
pub(super) struct RowSelect<'a> {
    /// Form field name.
    name: &'a str,
    /// Table whose rows are offered.
    target: &'a str,
    required: bool,
    /// Label of the empty choice (when not required).
    empty: &'a str,
    autofocus: bool,
    selected: Option<i64>,
    /// Rows left out (a record cannot be its own parent).
    exclude: &'a dyn Fn(i64) -> bool,
}

impl RowSelect<'_> {
    fn render(&self, cfg: &Ctx, conn: &Connection) -> Result<Markup, AppError> {
        let rows: Vec<(i64, String)> =
            db::labels(conn, cfg, self.target)?.into_iter().filter(|(id, _)| !(self.exclude)(*id)).collect();
        Ok(html! {
            select name=(self.name) required[self.required] autofocus[self.autofocus] {
                @if !self.required { option value="" { (self.empty) } }
                @if self.required && rows.is_empty() {
                    option value="" disabled selected { "(no " (cfg.table_label(self.target)) ")" }
                }
                @for (id, label) in &rows { option value=(id) selected[self.selected == Some(*id)] { (label) } }
            }
        })
    }
}

/// Unique id for a dialog of the page.
pub(super) fn dialog_id(prefix: &str) -> String {
    static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    format!("{prefix}-{}", NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// A button opening a form in a modal dialog (invoker commands, with a JS
/// fallback for browsers without them).
pub(super) struct ModalForm<'a> {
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

pub(super) fn modal_form(m: ModalForm) -> Markup {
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

pub(super) fn create_form(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    fixed: &Fixed,
    return_to: &str,
) -> Result<Markup, AppError> {
    record_form(cfg, conn, table, fixed, return_to, None)
}

/// Value of a field as an input value.
pub(super) fn input_value(kind: FieldType, v: &rusqlite::types::Value) -> String {
    let s = db::show(v);
    match kind {
        // `datetime-local` wants `YYYY-MM-DDTHH:MM[:SS]`.
        FieldType::Datetime => s.replacen(' ', "T", 1),
        _ => s,
    }
}

/// Create form (`edit = None`) or edit form of `edit`, behind a button.
pub(super) fn record_form(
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
    let hidden_value = |v: Option<&str>| v.unwrap_or_default().to_string();
    let recursive = t.is_recursive(table);
    // A new record starts with the default values (`default:`).
    let defaults = match edit {
        None => db::defaults(conn, cfg, table)?,
        Some(_) => Default::default(),
    };

    // In a recursive table, a record cannot move under itself (or below it:
    // checked when saving).
    let not_self = |id: i64| edit.is_some_and(|e| recursive && e.id == id);
    let parent = match (&t.parent, fixed_value(fixed, "parent_id")) {
        (None, _) => html! {},
        (Some(_), Some(v)) => html! { input type="hidden" name="_parent" value=(hidden_value(v)); },
        (Some(ptable), None) => html! {
            label {
                (cfg.parent_label(table))
                (RowSelect {
                    name: "_parent",
                    target: ptable,
                    required: !recursive,
                    empty: "— none —",
                    autofocus: true,
                    selected: edit.and_then(|e| e.parent_id),
                    exclude: &not_self,
                }
                .render(cfg, conn)?)
            }
        },
    };
    // The first visible control gets the focus when the form opens.
    let mut first = !matches!((&t.parent, fixed_value(fixed, "parent_id")), (Some(_), None));
    let mut inputs = vec![];
    for (i, (name, f)) in t.fields.iter().enumerate() {
        if f.is_computed() {
            continue;
        }
        if let Some(v) = fixed_value(fixed, name) {
            inputs.push(html! { input type="hidden" name=(name) value=(hidden_value(v)); });
            continue;
        }
        let current = edit.map(|e| &e.values[i]).or_else(|| defaults.get(name)).filter(|v| **v != Value::Null);
        let focus = std::mem::replace(&mut first, false);
        let control = match (&f.table, f.kind) {
            (Some(target), _) => {
                let sel = match current {
                    Some(Value::Integer(id)) => Some(*id),
                    _ => None,
                };
                RowSelect {
                    name,
                    target,
                    required: f.required,
                    empty: "—",
                    autofocus: focus,
                    selected: sel,
                    exclude: &|_| false,
                }
                .render(cfg, conn)?
            }
            // A bool is never empty: No or Yes.
            (None, FieldType::Bool) => {
                let yes = matches!(current, Some(Value::Integer(1)));
                html! {
                    select name=(name) autofocus[focus] {
                        option value="0" selected[!yes] { "No" }
                        option value="1" selected[yes] { "Yes" }
                    }
                }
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
pub(super) fn delete_form(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    row: &Row,
    after: &str,
) -> Result<Markup, AppError> {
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
        .chain(
            plan.deleted
                .first()
                .filter(|(_, ids)| ids.len() > 1)
                .map(|(t, ids)| (cfg.table_label(t).to_string(), ids.len() - 1)),
        )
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
pub(super) fn link_form(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    col: &str,
    to: i64,
    here: &str,
) -> Result<Markup, AppError> {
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

pub(super) async fn create(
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
    let conn = st.db(None)?;
    Ok(done(&back, db::insert(&conn, cfg, &table, parent_id, &form).map(|_| ())))
}

/// Local `_return` of a submitted form, or `default`.
pub(super) fn form_back(form: &HashMap<String, String>, default: String) -> String {
    form.get("_return").and_then(|r| local_path(r)).map(String::from).unwrap_or(default)
}

pub(super) fn form_id(form: &HashMap<String, String>, key: &str) -> Result<Option<i64>, ()> {
    match form.get(key).map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => s.parse().map(Some).map_err(|_| ()),
    }
}

pub(super) fn done(back: &str, res: Result<(), String>) -> Response {
    match res {
        Ok(()) => Redirect::to(back).into_response(),
        Err(e) => redirect_error(back, &e),
    }
}

pub(super) async fn update(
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
    let conn = st.db(None)?;
    Ok(done(&back, db::update(&conn, cfg, &table, id, parent_id, &form)))
}

pub(super) async fn delete(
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
    let conn = st.db(None)?;
    Ok(done(&back, db::delete(&conn, cfg, &table, id).map_err(|e| e.to_string())))
}

/// Attach the row `_row` of `table` to `_to` through the link column `_col`.
pub(super) async fn link(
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
    let conn = st.db(None)?;
    Ok(done(&back, db::set_link(&conn, cfg, &table, row, col, Some(to))))
}

/// Set one field `_field` of a row to `_value` (a board card dropped in
/// another column). Called by fetch: answers 204, or 400 with the reason.
pub(super) async fn set(
    State(st): St,
    Path((app, table, id)): Path<(String, String, i64)>,
    Form(form): Form<Vec<(String, String)>>,
) -> Response {
    let Some(cfg) = st.cfg.apps.get(&app).filter(|a| a.tables.contains_key(&table)) else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let form: HashMap<String, String> = form.into_iter().collect();
    let field = form.get("_field").map(String::as_str).unwrap_or("");
    let value = form.get("_value").map(String::as_str).unwrap_or("");
    let res = match st.db(None) {
        Ok(conn) => db::set_field(&conn, cfg, &table, id, field, value),
        Err(e) => Err(e.to_string()),
    };
    match res {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

/// Clear the link column `_col` of a row.
pub(super) async fn unlink(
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
    let conn = st.db(None)?;
    Ok(done(&back, db::set_link(&conn, cfg, &table, id, col, None)))
}

pub(super) fn redirect_error(back: &str, msg: &str) -> Response {
    let sep = if back.contains('?') { '&' } else { '?' };
    Redirect::to(&format!("{back}{sep}error={}", urlencoding::encode(msg))).into_response()
}
