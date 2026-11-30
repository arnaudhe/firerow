//! Pages: home, app overview, the views (list, columns, split, tree) and
//! record pages.

use super::*;

/// List of apps (or the only app directly).
pub(super) async fn home(State(st): St, Extension(viewer): Extension<Viewer>) -> Page {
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
pub(super) async fn app_home(State(st): St, Extension(viewer): Extension<Viewer>, Path(app): Path<String>) -> Page {
    let cfg = &Ctx::new(&st.cfg, app_or_404!(st, app), &viewer);
    let conn = st.db(viewer.0.as_deref())?;
    let counts: Vec<(&str, i64)> =
        cfg.tables.keys().map(|t| Ok((t.as_str(), db::count(&conn, cfg, t)?))).collect::<Result<_, AppError>>()?;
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

/// What a view shows, in a few words.
pub(super) fn view_summary(cfg: &Ctx, k: &ViewKind) -> String {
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
        if o.filter.is_some() {
            s += " · filtered";
        }
        if let Some(g) = &o.group {
            let label = Shown::of(&cfg.tables[table], g).map_or(g.clone(), |s| s.label(cfg, table));
            s += &format!(" · by {}", label.to_lowercase());
        }
        s
    };
    match k {
        ViewKind::List { table, rows: o, .. } => format!("Table of {}", rows(table, o)),
        ViewKind::Split { table, rows: o, .. } => format!("List & details of {}", rows(table, o)),
        ViewKind::Columns { path: p, .. } => format!("Columns: {}", path(p)),
        ViewKind::Tree { path: p, .. } => format!("Tree: {}", path(p)),
        ViewKind::Board { table, column, rows: o, .. } => {
            let by = cfg.tables[table].fields[column.as_str()].label_or(column).to_lowercase();
            format!("Board of {} by {by}", rows(table, o))
        }
        ViewKind::Checklist { table, field, rows: o, .. } => {
            let what = cfg.tables[table].fields[field.as_str()].label_or(field).to_lowercase();
            format!("Checklist of {}: {what}", rows(table, o))
        }
    }
}

pub(super) fn view_icon(k: &ViewKind) -> &'static str {
    match k {
        ViewKind::List { .. } => ICON_VIEW_LIST,
        ViewKind::Columns { .. } => ICON_VIEW_COLUMNS,
        ViewKind::Tree { .. } => ICON_VIEW_TREE,
        ViewKind::Split { .. } => ICON_VIEW_SPLIT,
        ViewKind::Board { .. } => ICON_VIEW_BOARD,
        ViewKind::Checklist { .. } => ICON_VIEW_CHECKLIST,
    }
}

pub(super) async fn view_page(
    State(st): St,
    Extension(viewer): Extension<Viewer>,
    Path((app, name)): Path<(String, String)>,
    Query(q): Query<PageQuery>,
    uri: Uri,
) -> Page {
    let cfg = &Ctx::new(&st.cfg, app_or_404!(st, app), &viewer);
    let Some(view) = cfg.views.get(&name) else { return not_found("view") };
    let here = return_url(&uri);
    let conn = st.db(viewer.0.as_deref())?;
    let content = match &view.kind {
        ViewKind::List { table, columns, totals, rows } => {
            let list = List { view: &name, columns: columns.as_deref(), totals, rows };
            list_view(cfg, &conn, table, Some(&list), q.g.as_deref(), &here)?
        }
        ViewKind::Columns { path, fields } => {
            let steps = cfg.resolve_path(path)?;
            columns_view(cfg, &conn, &name, &steps, fields, q.sel.as_deref())?
        }
        ViewKind::Split { table, fields, rows } => split_view(cfg, &conn, &name, table, fields, rows, &q)?,
        ViewKind::Board { table, column, fields, totals, rows } => {
            board_view(cfg, &conn, &Board { table, column, fields, totals, rows }, &here)?
        }
        ViewKind::Tree { path, fields, max_depth } => {
            let steps = cfg.resolve_path(path)?;
            tree_view(cfg, &conn, &steps, fields, *max_depth, &here)?
        }
        ViewKind::Checklist { table, field, fields, rows } => {
            let c = Checklist { view: &name, table, field, fields, rows };
            checklist_view(cfg, &conn, &c, q.g.as_deref(), &here)?
        }
    };
    let title = view.title.as_deref().unwrap_or(&name);
    let body = html! { h1 { (title) } (error_banner(&q)) (content) };
    Ok(layout(&st.cfg, &viewer, Some(cfg), Some(&name), title, body))
}

pub(super) async fn table_page(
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
    let conn = st.db(viewer.0.as_deref())?;
    let content = list_view(cfg, &conn, &table, None, None, &return_url(&uri))?;
    let title = cfg.table_label(&table);
    let body = html! { h1 { (title) } (error_banner(&q)) (content) };
    Ok(layout(&st.cfg, &viewer, Some(cfg), None, title, body))
}

/// A `list` view: its name, columns, totals and rows.
pub(super) struct List<'a> {
    view: &'a str,
    columns: Option<&'a [String]>,
    totals: &'a IndexMap<String, Totals>,
    rows: &'a RowOptions,
}

/// Flat table of rows: a `list` view, or every row of a table.
pub(super) fn list_view(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    list: Option<&List>,
    group: Option<&str>,
    here: &str,
) -> Result<Markup, AppError> {
    let default = RowOptions::default();
    let opts = list.map_or(&default, |l| l.rows);
    let rows = db::fetch_where(conn, cfg, table, Filter::All, opts.expr.as_ref(), opts.sort())?;
    let base = match list {
        Some(l) => format!("{}/v/{}", cfg.base, l.view),
        None => format!("{}/t/{table}", cfg.base),
    };
    let columns = list.and_then(|l| l.columns);
    let totals = list.map(|l| l.totals).filter(|t| !t.is_empty());
    let grouped = Grouped::new(cfg, conn, table, opts.group.as_deref(), &rows, group)?;
    let bar = grouped.bar(&|g| view_url(&base, g, None));
    let rows = grouped.rows;
    let form = create_form(cfg, conn, table, &vec![], here)?;
    let title = html! { (cfg.table_label(table)) };
    Ok(html! {
        (bar)
        (table_card(cfg, conn, table, Some(title), &rows, columns, None, opts.sort(), totals, form, None)?)
    })
}

/// `base?g=…&sel=…`
pub(super) fn view_url(base: &str, group: Option<&str>, sel: Option<i64>) -> String {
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
pub(super) const NULL_GROUP: &str = "__null__";

/// Rows of a view split by the value of its `group` field.
pub(super) struct Grouped {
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
        let Some(by) = field.and_then(|f| Shown::of(t, f)) else {
            return Ok(Grouped { groups: vec![], selected: None, total: rows.len(), rows: rows.to_vec() });
        };
        let key = |r: &Row| match by {
            Shown::Field(i) => match &r.values[i] {
                Value::Null => NULL_GROUP.to_string(),
                v => db::show(v),
            },
            Shown::Owner => r.parent_id.map_or(NULL_GROUP.to_string(), |id| id.to_string()),
        };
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
        // Enum values in their configured order; numbers numerically; owners
        // by label; empty last.
        let rank = |k: &str, r: &Row| -> (u8, f64, String) {
            if k == NULL_GROUP {
                return (2, 0.0, String::new());
            }
            let idx = match by {
                Shown::Field(i) => i,
                Shown::Owner => {
                    let label = r.parent_id.and_then(|id| rels.get(&db::OWNER)?.1.get(&id).cloned());
                    return (1, 0.0, label.unwrap_or_default().to_lowercase());
                }
            };
            let f = &t.fields[idx];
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
                let label = match shown_value(cfg, table, r, by, &rels, false) {
                    Some(v) if k != NULL_GROUP => v,
                    _ => html! { span.muted { "None" } },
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
pub(super) fn plain_text(m: &Markup) -> String {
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
pub(super) fn step_at(cfg: &Ctx, steps: &[Step], i: usize) -> Option<Step> {
    if let Some(s) = steps.get(i) {
        return Some(s.clone());
    }
    let col = cfg.recursion(steps)?;
    Some(Step { table: steps.last()?.table.clone(), link: Some(col) })
}

/// Rows shown at the root of a path view, and the values imposed on new root rows:
/// for a single recursive table, only rows without a parent.
pub(super) fn root_of<'a>(steps: &'a [Step], rec: &'a Option<String>) -> (Filter<'a>, Fixed) {
    match rec {
        Some(col) if steps.len() == 1 => (Filter::Link(col, None), vec![(col.clone(), None)]),
        _ => (Filter::All, vec![]),
    }
}

/// Filter and fixed values for the rows of `step` under the row `id` of the previous step.
pub(super) fn under(step: &Step, id: i64) -> (Filter<'_>, Fixed) {
    let col = step.link.as_deref().unwrap_or("parent_id");
    (Filter::Link(col, Some(id)), vec![(col.to_string(), Some(id.to_string()))])
}

/// Name of the rows of a step: the table label for the first step, else the
/// name of the link it follows (children / reverse relation name), with a
/// "via <field>" note for relations without a name.
pub(super) fn step_label(cfg: &Ctx, step: &Step) -> (String, Option<String>) {
    match step.link.as_deref() {
        None => (cfg.table_label(&step.table).to_string(), None),
        Some(col) => cfg.link_label(&step.table, col),
    }
}

/// Miller columns.
pub(super) fn columns_view(
    cfg: &Ctx,
    conn: &Connection,
    view: &str,
    steps: &[Step],
    fields: &IndexMap<String, Vec<String>>,
    sel: Option<&str>,
) -> Result<Markup, AppError> {
    let sel: Vec<i64> = sel.unwrap_or("").split(',').filter_map(|s| s.trim().parse().ok()).collect();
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
        let here = if joined.is_empty() {
            format!("{}/v/{view}", cfg.base)
        } else {
            format!("{}/v/{view}?sel={joined}", cfg.base)
        };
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
        rendered.push(item_column(
            cfg,
            conn,
            ItemColumn {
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
            },
        )?);
    }
    Ok(html! {
        div.columns {
            @for c in rendered { (c) }
        }
    })
}

/// Master / detail: every row of a table on the left, the selected record on the right.
pub(super) fn split_view(
    cfg: &Ctx,
    conn: &Connection,
    view: &str,
    table: &str,
    fields: &[String],
    opts: &RowOptions,
    q: &PageQuery,
) -> Result<Markup, AppError> {
    let (group, sel) = (q.g.as_deref(), q.sel.as_deref());
    // A form error belongs to the modal when one is open.
    let error = q.error.as_deref().filter(|_| q.open.is_none());
    let all = db::fetch_where(conn, cfg, table, Filter::All, opts.expr.as_ref(), opts.sort())?;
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
    let list = item_column(
        cfg,
        conn,
        ItemColumn {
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
        },
    )?;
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
pub(super) fn tree_view(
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
        div.tree { (Tree { steps, fields, max_depth }.level(cfg, conn, 0, root, &rows)?) }
        div.tree-foot { (create_form(cfg, conn, &root.table, &fixed, here)?) }
    })
}

/// A tree view being rendered: its path, the fields shown and its depth limit.
pub(super) struct Tree<'a> {
    steps: &'a [Step],
    fields: &'a IndexMap<String, Vec<String>>,
    max_depth: usize,
}

impl Tree<'_> {
    /// The rows of one level, with their children (recursively).
    fn level(&self, cfg: &Ctx, conn: &Connection, depth: usize, step: &Step, rows: &[Row]) -> Result<Markup, AppError> {
        let (steps, fields, max_depth) = (self.steps, self.fields, self.max_depth);
        let t = &cfg.tables[&step.table];
        let next = step_at(cfg, steps, depth + 1);
        let rels = db::relation_labels(conn, cfg, &step.table)?;
        let shown = fields.get(&step.table).map(|f| Shown::list(t, f)).unwrap_or_default();
        let mut items = vec![];
        for r in rows {
            let children = match (&next, depth + 1 < max_depth) {
                (Some(ns), true) => {
                    let kids = db::fetch(conn, cfg, &ns.table, under(ns, r.id).0, None)?;
                    if kids.is_empty() { None } else { Some(self.level(cfg, conn, depth + 1, ns, &kids)?) }
                }
                _ => None,
            };
            items.push(html! {
                li {
                    a href={ (cfg.base) "/t/" (step.table) "/" (r.id) } { (r.display()) }
                    @let (kind, via) = step_label(cfg, step);
                    span.kind { (kind) }
                    @if let Some(v) = via { span.via { "via " (v) } }
                    @for s in &shown {
                        @if let Some(v) = shown_value(cfg, &step.table, r, *s, &rels, true) {
                            span.tmeta { (v) }
                        }
                    }
                    @if let Some(c) = children { (c) }
                }
            });
        }
        Ok(html! { ul { @for i in items { (i) } } })
    }
}

/// Record detail: ancestors, fields, children of every child table and
/// rows of every table linked to this one through a relation field.
pub(super) async fn record_page(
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
    let conn = st.db(viewer.0.as_deref())?;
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

/// A board view: the table, the enum field making the columns, the fields
/// shown on cards, and which rows.
pub(super) struct Board<'a> {
    table: &'a str,
    column: &'a str,
    fields: &'a [String],
    totals: &'a IndexMap<String, Totals>,
    rows: &'a RowOptions,
}

/// Kanban board: a column per value of an enum field (in the configured
/// order, then "None" when the field may be empty); cards move between
/// columns by drag and drop (`POST .../set/<table>/<id>`).
pub(super) fn board_view(cfg: &Ctx, conn: &Connection, b: &Board, here: &str) -> Result<Markup, AppError> {
    use rusqlite::types::Value;
    let table = b.table;
    let t = &cfg.tables[table];
    let rows = db::fetch_where(conn, cfg, table, Filter::All, b.rows.expr.as_ref(), b.rows.sort())?;
    let rels = db::relation_labels(conn, cfg, table)?;
    let (idx, _, field) = t.fields.get_full(b.column).ok_or_else(|| anyhow::anyhow!("unknown field"))?;
    let value_of = |r: &Row| match &r.values[idx] {
        Value::Text(v) => Some(v.clone()),
        _ => None,
    };
    // (value, label, color); None = no value.
    let mut columns: Vec<(Option<&str>, &str, &str)> =
        field.options().into_iter().map(|o| (Some(o.value), o.label, o.color)).collect();
    if !field.required || rows.iter().any(|r| value_of(r).is_none()) {
        columns.push((None, "None", "gray"));
    }
    let shown = Shown::list(t, b.fields);
    let set_url = format!("{}/set/{table}/{{id}}", cfg.base);
    // Totals: their column, and each card's values (in hidden `.tv`
    // elements) for the page's script to compute them again after a move.
    let totals: Vec<(Col, Option<&crate::config::Field>, &Totals)> = b
        .totals
        .iter()
        .map(|(name, list)| match t.fields.get_index_of(name) {
            Some(i) => (Col::Field(i), Some(&t.fields[i]), list),
            None => (Col::Parent, None, list),
        })
        .collect();
    let cells: HashMap<i64, Vec<Option<Cell>>> = rows
        .iter()
        .map(|r| (r.id, totals.iter().map(|(c, _, _)| total_cell(cfg, table, *c, r, &rels)).collect()))
        .collect();
    Ok(html! {
        div.board data-set=(set_url) data-field=(b.column) {
            @for (value, label, color) in &columns {
                @let cards: Vec<&Row> = rows.iter().filter(|r| value_of(r).as_deref() == *value).collect();
                div.board-col data-value=(value.unwrap_or("")) style={ "--c:" (color_css(color)) } {
                    div.board-head {
                        @if value.is_some() { (badge(label, color)) } @else { span.muted { (label) } }
                        span.pill { (cards.len()) }
                        @if !totals.is_empty() {
                            div.board-totals {
                                @for (k, (_, field, list)) in totals.iter().enumerate() {
                                    @let col: Vec<Cell> = cards.iter().filter_map(|r| cells[&r.id][k].clone()).collect();
                                    @for total in list.list() {
                                        div data-k=(k) { (total_line(*total, &col, *field)) }
                                    }
                                }
                            }
                        }
                    }
                    ul.board-cards {
                        @for r in &cards {
                            li.board-card data-id=(r.id) draggable=[cfg.write.then_some("true")] {
                                @for (k, cell) in cells[&r.id].iter().enumerate() {
                                    @if let Some(c) = cell { span.tv hidden data-k=(k) data-raw=(c.raw) { (c.shown) } }
                                }
                                a.board-link href={ (cfg.base) "/t/" (table) "/" (r.id) } draggable="false" { (r.display()) }
                                @if !shown.is_empty() {
                                    div.item-meta { (item_meta(cfg, table, r, &shown, &rels)) }
                                }
                            }
                        }
                    }
                    @let fixed = vec![(b.column.to_string(), value.map(String::from))];
                    div.col-foot { (create_form(cfg, conn, table, &fixed, here)?) }
                }
            }
        }
    })
}

/// A checklist view: the table, its stored bool field, the fields shown
/// under each row, and which rows.
pub(super) struct Checklist<'a> {
    view: &'a str,
    table: &'a str,
    field: &'a str,
    fields: &'a [String],
    rows: &'a RowOptions,
}

/// Every row with a checkbox for a bool field, saved as soon as it is
/// ticked (`POST .../set/<table>/<id>`), with a count of the ticked rows.
pub(super) fn checklist_view(
    cfg: &Ctx,
    conn: &Connection,
    c: &Checklist,
    group: Option<&str>,
    here: &str,
) -> Result<Markup, AppError> {
    use rusqlite::types::Value;
    let table = c.table;
    let t = &cfg.tables[table];
    let all = db::fetch_where(conn, cfg, table, Filter::All, c.rows.expr.as_ref(), c.rows.sort())?;
    let base = format!("{}/v/{}", cfg.base, c.view);
    let grouped = Grouped::new(cfg, conn, table, c.rows.group.as_deref(), &all, group)?;
    let bar = grouped.bar(&|g| view_url(&base, g, None));
    let rows = grouped.rows;
    let rels = db::relation_labels(conn, cfg, table)?;
    let (idx, _, field) = t.fields.get_full(c.field).ok_or_else(|| anyhow::anyhow!("unknown field"))?;
    let ticked = |r: &Row| matches!(r.values[idx], Value::Integer(1));
    let done = rows.iter().filter(|r| ticked(r)).count();
    let percent = if rows.is_empty() { 0 } else { done * 100 / rows.len() };
    let shown = Shown::list(t, c.fields);
    let set_url = format!("{}/set/{table}/{{id}}", cfg.base);
    let what = field.label_or(c.field);
    Ok(html! {
        (bar)
        div.tcard.checklist data-set=(set_url) data-field=(c.field) {
            div.tcard-head {
                div.tcard-title {
                    (cfg.table_label(table))
                    span.pill title={ (what) ": ticked / all" } { span.check-done { (done) } " / " (rows.len()) }
                }
                div.tcard-actions { (create_form(cfg, conn, table, &vec![], here)?) }
            }
            div.check-progress { span style={ "width:" (percent) "%" } {} }
            @if rows.is_empty() {
                div.tempty { "No rows." }
            }
            ul.check-items {
                @for r in &rows {
                    li.check-item.done[ticked(r)] data-id=(r.id) {
                        input type="checkbox" checked[ticked(r)] disabled[!cfg.write]
                            aria-label={ (what) ": " (r.display()) };
                        div.check-body {
                            a.check-link href={ (cfg.base) "/t/" (table) "/" (r.id) } { (r.display()) }
                            @if !shown.is_empty() {
                                div.item-meta { (item_meta(cfg, table, r, &shown, &rels)) }
                            }
                        }
                    }
                }
            }
        }
    })
}
