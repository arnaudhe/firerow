//! Building blocks of pages: field values, table cards, item columns and
//! the content of a record.

use super::*;
use unicode_segmentation::UnicodeSegmentation;

/// CSS color of an enum option: palette name or `#hex` (validated at load).
pub(super) fn color_css(color: &str) -> String {
    if color.starts_with('#') { color.to_string() } else { format!("var(--c-{color})") }
}

/// CSS color of an app accent (default: orange).
pub(super) fn accent_css(color: Option<&str>) -> String {
    match color {
        Some(c) if c.starts_with('#') => c.to_string(),
        Some(c) => format!("var(--a-{c})"),
        None => "var(--a-orange)".to_string(),
    }
}

pub(super) fn badge(label: &str, color: &str) -> Markup {
    html! { span.badge style={ "--c:" (color_css(color)) } { (label) } }
}

/// A field value: enums as colored badges, relations as the referenced row
/// label (a link when `link` is set), datetimes without seconds; numbers
/// with their `decimals`, and every visible text through the field's
/// `display` (`"{value} €"`).
pub(super) fn value(cfg: &Ctx, table: &str, row: &Row, i: usize, rels: &RelLabels, link: bool) -> Markup {
    use rusqlite::types::Value;
    let v = &row.values[i];
    let f = &cfg.tables[table].fields[i];
    let shown = |text: &str| f.shown(text);
    match (rels.get(&i), v) {
        (_, Value::Null) => html! {},
        (Some((target, labels)), Value::Integer(id)) => {
            let label = shown(&labels.get(id).cloned().unwrap_or_else(|| format!("#{id}")));
            if link {
                html! { a href={ (cfg.base) "/t/" (target) "/" (id) } { (label) } }
            } else {
                html! { (label) }
            }
        }
        (_, Value::Text(t)) if f.kind == FieldType::Enum => match f.option(t) {
            Some(o) => badge(&shown(o.label), o.color),
            None => badge(&shown(t), "gray"),
        },
        (_, Value::Text(t)) if f.kind == FieldType::Url => {
            // The field's `text`, or the link without the scheme and trailing
            // slash, shortened if long (in characters as seen).
            let short = match row.texts.get(i).cloned().flatten() {
                Some(text) => text,
                None => {
                    let short = t.split_once("://").map_or(t.as_str(), |(_, r)| r).trim_end_matches('/');
                    if short.graphemes(true).count() > 48 {
                        format!("{}…", db::cut(short, 47, true))
                    } else {
                        short.to_string()
                    }
                }
            };
            let short = shown(&short);
            // Only http(s) URLs are stored, so the link is safe to follow.
            let safe = t.starts_with("http://") || t.starts_with("https://");
            if link && safe {
                html! { a.ext href=(t) target="_blank" rel="noopener noreferrer" title=(t) { (short) " ↗" } }
            } else {
                html! { span.ext title=(t) { (short) } }
            }
        }
        (_, Value::Integer(b)) if f.kind == FieldType::Bool => html! { (shown(if *b != 0 { "Yes" } else { "No" })) },
        (_, Value::Text(t)) if f.kind == FieldType::Datetime => {
            html! { (shown(t.strip_suffix(":00").filter(|s| s.len() == 16).unwrap_or(t))) }
        }
        _ => html! { (shown(&db::show(v))) },
    }
}

/// What a view shows of a row besides its label (`fields`, `group`): a
/// field, or the owner link (stored apart, in `parent_id`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Shown {
    Field(usize),
    Owner,
}

impl Shown {
    pub(super) fn of(t: &crate::config::Table, name: &str) -> Option<Shown> {
        if t.owner.as_deref() == Some(name) {
            return Some(Shown::Owner);
        }
        t.fields.get_index_of(name).map(Shown::Field)
    }

    /// The known names of `names`, in their order.
    pub(super) fn list<'a>(t: &crate::config::Table, names: impl IntoIterator<Item = &'a String>) -> Vec<Shown> {
        names.into_iter().filter_map(|n| Shown::of(t, n)).collect()
    }

    /// Its name for people: the field's label, or the owner link's.
    pub(super) fn label(self, cfg: &Ctx, table: &str) -> String {
        match self {
            Shown::Field(i) => {
                let (name, f) = cfg.tables[table].fields.get_index(i).unwrap();
                f.label_or(name).to_string()
            }
            Shown::Owner => cfg.parent_label(table).to_string(),
        }
    }
}

/// The value of `s` in `row` (see [`value`]); None when it is empty.
pub(super) fn shown_value(cfg: &Ctx, table: &str, row: &Row, s: Shown, rels: &RelLabels, link: bool) -> Option<Markup> {
    match s {
        Shown::Field(i) => {
            (row.values[i] != rusqlite::types::Value::Null).then(|| value(cfg, table, row, i, rels, link))
        }
        Shown::Owner => {
            let id = row.parent_id?;
            let (target, labels) = rels.get(&db::OWNER)?;
            let label = labels.get(&id).cloned().unwrap_or_else(|| format!("#{id}"));
            Some(if link {
                html! { a href={ (cfg.base) "/t/" (target) "/" (id) } { (label) } }
            } else {
                html! { (label) }
            })
        }
    }
}

/// The `label value` pairs shown under an item (enums without their label:
/// the badge says it). Empty values are left out.
pub(super) fn item_meta(cfg: &Ctx, table: &str, row: &Row, shown: &[Shown], rels: &RelLabels) -> Markup {
    let t = &cfg.tables[table];
    html! {
        @for s in shown {
            @if let Some(v) = shown_value(cfg, table, row, *s, rels, false) {
                span.meta {
                    @if !matches!(s, Shown::Field(i) if t.fields[*i].kind == FieldType::Enum) {
                        span.k { (s.label(cfg, table)) }
                    }
                    (v)
                }
            }
        }
    }
}

pub(super) fn cell(cfg: &Ctx, table: &str, row: &Row, i: usize, rels: &RelLabels) -> Markup {
    value(cfg, table, row, i, rels, true)
}

/// Fields of one record as a grid of label / value pairs (no table, no background).
pub(super) fn record_fields(cfg: &Ctx, conn: &Connection, table: &str, row: &Row) -> Result<Markup, AppError> {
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

/// A number for people: at most `places` decimals, without trailing zeros.
fn plain_number(x: f64, places: usize) -> String {
    let s = format!("{x:.places$}");
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.') } else { &s };
    if s == "-0" { "0".to_string() } else { s.to_string() }
}

/// A value a total is computed over: its raw text (numbers as numbers,
/// dates sortable, links as the linked row's label) and how it is shown.
#[derive(Clone)]
pub(super) struct Cell {
    pub(super) raw: String,
    pub(super) shown: Markup,
}

/// The value of column `c` in `row`, for totals; None when it is empty.
pub(super) fn total_cell(cfg: &Ctx, table: &str, c: Col, row: &Row, rels: &RelLabels) -> Option<Cell> {
    use rusqlite::types::Value;
    let label = |key: usize, id: i64| rels.get(&key).and_then(|(_, l)| l.get(&id).cloned()).unwrap_or(format!("#{id}"));
    let (raw, shown) = match c {
        Col::Label => (row.display(), html! { (row.display()) }),
        Col::Parent => {
            let l = label(db::OWNER, row.parent_id?);
            (l.clone(), html! { (l) })
        }
        Col::Field(i) => {
            let raw = match &row.values[i] {
                Value::Null => return None,
                Value::Integer(id) if rels.contains_key(&i) => label(i, *id),
                v => db::show(v),
            };
            (raw, value(cfg, table, row, i, rels, false))
        }
    };
    (!raw.is_empty()).then_some(Cell { raw, shown })
}

/// One total over `cells` (see [`total_cell`]), for the field `field` if
/// the column is one. The page's script computes it again after a change
/// (a list's filter, a card moved on a board): the element says how
/// (`data-total`, and for sums and means the field's `decimals` and
/// `display`, around U+E000).
pub(super) fn total_line(total: crate::config::Total, cells: &[Cell], field: Option<&crate::config::Field>) -> Markup {
    use crate::config::Total;
    let number = |c: &Cell| c.raw.parse::<f64>().ok();
    let (places, decimals, template) = match (total, field) {
        (Total::Sum | Total::Mean, Some(f)) => {
            (Some(if total == Total::Sum { 6 } else { 2 }), f.decimals, Some(f.shown("\u{E000}")))
        }
        _ => (None, None, None),
    };
    let shown: Markup = match total {
        Total::Count => html! { (cells.len()) },
        Total::Distinct => {
            let set: std::collections::HashSet<&str> = cells.iter().map(|c| c.raw.as_str()).collect();
            html! { (set.len()) }
        }
        Total::Sum | Total::Mean => {
            let nums: Vec<f64> = cells.iter().filter_map(number).collect();
            let sum: f64 = nums.iter().sum();
            let x = if total == Total::Sum { Some(sum) } else { (!nums.is_empty()).then(|| sum / nums.len() as f64) };
            match (x, field) {
                (Some(x), Some(f)) => html! { (f.shown(&plain_number(x, places.unwrap_or(2)))) },
                _ => html! {},
            }
        }
        Total::Min | Total::Max => {
            // Numbers as numbers, dates and datetimes as their (sortable) text.
            let best = cells.iter().reduce(|a, b| {
                let a_first = match (number(a), number(b)) {
                    (Some(x), Some(y)) => x <= y,
                    _ => a.raw <= b.raw,
                };
                if a_first == (total == Total::Min) { a } else { b }
            });
            match best {
                Some(c) => c.shown.clone(),
                None => html! {},
            }
        }
    };
    html! {
        div.total data-total=(total.keyword()) data-places=[places] data-decimals=[decimals] data-tpl=[template] {
            span.k { (total.label()) } " " span.v { (shown) }
        }
    }
}

/// A column of a table card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Col {
    /// The row label (`display`), linking to the record.
    Label,
    /// The parent row.
    Parent,
    Field(usize),
}

/// Columns of a table card. `columns` lists fields; with `display` or the
/// owner link in it, exactly the listed columns are shown, in that order;
/// otherwise the label and the owner come first. `hide` is the link column
/// pointing to the record a child table belongs to.
pub(super) fn table_columns(t: &crate::config::Table, columns: Option<&[String]>, hide: Option<&str>) -> Vec<Col> {
    let owner = t.owner.as_deref().unwrap_or("parent_id");
    let keyword = |c: &str, k: &str| c == k;
    let explicit = columns.is_some_and(|cols| cols.iter().any(|c| keyword(c, "display") || keyword(c, owner)));
    let parent_ok = t.parent.is_some() && hide != Some("parent_id");
    let field = |c: &str| t.fields.get_index_of(c).filter(|_| Some(c) != hide).map(Col::Field);
    match columns {
        Some(cols) if explicit => cols
            .iter()
            .filter_map(|c| match c.as_str() {
                c if keyword(c, "display") => Some(Col::Label),
                c if keyword(c, owner) => parent_ok.then_some(Col::Parent),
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
pub(super) fn table_card(
    cfg: &Ctx,
    conn: &Connection,
    table: &str,
    title: Option<Markup>,
    rows: &[Row],
    columns: Option<&[String]>,
    hide: Option<&str>,
    sort: Option<(&str, bool)>,
    totals: Option<&IndexMap<String, Totals>>,
    form: Markup,
    // (link column, return url, label of the record the rows are linked to)
    unlink: Option<(&str, &str, &str)>,
) -> Result<Markup, AppError> {
    let t = &cfg.tables[table];
    let unlink = unlink.filter(|_| cfg.write);
    let rels = db::relation_labels(conn, cfg, table)?;
    let skip: Vec<&str> = cfg.label_field(table).into_iter().collect();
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
                                    Col::Parent => th data-col aria-sort=[t.owner.as_deref().and_then(sorted)] { (cfg.parent_label(table)) },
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
                                            Col::Field(i) => td.num[is_num(*i)] data-sort=[is_num(*i).then(|| db::show(&r.values[*i]))] {
                                                (cell(cfg, table, r, *i, &rels))
                                            },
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
                        @if let Some(totals) = totals {
                            tfoot { tr {
                                @for c in &cols {
                                    @let name = match c {
                                        Col::Label => "display",
                                        Col::Parent => t.owner.as_deref().unwrap_or_default(),
                                        Col::Field(i) => field_name(*i),
                                    };
                                    @let num = matches!(c, Col::Field(i) if is_num(*i));
                                    td.num[num] {
                                        @if let Some(list) = totals.get(name) {
                                            @let cells: Vec<Cell> = rows.iter().filter_map(|r| total_cell(cfg, table, *c, r, &rels)).collect();
                                            @let field = match c { Col::Field(i) => Some(&t.fields[*i]), _ => None };
                                            @for total in list.list() {
                                                (total_line(*total, &cells, field))
                                            }
                                        }
                                    }
                                }
                                @if unlink.is_some() { td.act {} }
                            } }
                        }
                    }
                }
            }
        }
    })
}

/// "1 table", "3 tables".
pub(super) fn plural(n: usize, word: &str) -> String {
    if n == 1 { format!("1 {word}") } else { format!("{n} {word}s") }
}

/// 1234567 → "1 234 567".
pub(super) fn format_count(n: i64) -> String {
    let s = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// A column of items (columns and split views).
pub(super) struct ItemColumn<'a> {
    pub(super) title: String,
    pub(super) via: Option<String>,
    pub(super) table: &'a str,
    pub(super) rows: &'a [Row],
    pub(super) selected: Option<i64>,
    pub(super) href: &'a dyn Fn(&Row) -> String,
    pub(super) chevron: bool,
    /// Number of child rows per item.
    pub(super) counts: HashMap<i64, i64>,
    /// Arrow button opening the record in the modal.
    pub(super) open_button: bool,
    /// Fields shown under each item by default.
    pub(super) shown: Vec<&'a String>,
    pub(super) form: Markup,
}

pub(super) fn item_column(cfg: &Ctx, conn: &Connection, c: ItemColumn) -> Result<Markup, AppError> {
    let table = c.table;
    let t = &cfg.tables[table];
    let rels = db::relation_labels(conn, cfg, table)?;
    let shown = Shown::list(t, c.shown.iter().copied());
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
                        // The configured fields, in their order.
                        div.item-meta { (item_meta(cfg, table, r, &shown, &rels)) }
                    }
                }
            }
            div.col-foot { (c.form) }
        }
    })
}

/// Content of a record (page, modal, split view): ancestors, fields and
/// one table per link (children and rows pointing to it through a relation).
/// `after_delete` is where to go once the record is deleted.
pub(super) fn record_body(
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
        if crumbs.len() > 50 {
            break;
        }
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
        let fixed = vec![(col.to_string(), Some(row.id.to_string()))];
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
        sections.push(table_card(cfg, conn, child, Some(title), &kids, None, Some(col), None, None, actions, unlink)?);
    }

    let label = row.display();
    Ok(html! {
        div.crumbs {
            a href={ (cfg.base) "/t/" (table) } { (cfg.table_label(table)) }
            @for (t, pid, l) in &crumbs { " › " a href={ (cfg.base) "/t/" (t) "/" (pid) } { (l) } }
        }
        div.record-head {
            h1 { (label) }
            span.pill { (cfg.table_label(table)) " #" (row.id) }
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

#[cfg(test)]
mod tests {
    use super::{Col, table_columns};

    #[test]
    fn list_columns() {
        let mut t: crate::config::Table = serde_yaml::from_str("fields: { title: string, status: string }").unwrap();
        // The owner link is filled at load; emulate a table owned by a site.
        t.parent = Some("site".into());
        t.owner = Some("site".into());
        let cols = |c: Option<&[&str]>, hide: Option<&str>| {
            let owned: Option<Vec<String>> = c.map(|c| c.iter().map(|s| s.to_string()).collect());
            table_columns(&t, owned.as_deref(), hide)
        };
        // Default: label, parent, fields.
        assert_eq!(cols(None, None), [Col::Label, Col::Parent, Col::Field(0), Col::Field(1)]);
        // Fields only: label and parent still first.
        assert_eq!(cols(Some(&["status"]), None), [Col::Label, Col::Parent, Col::Field(1)]);
        // With the owner link: exactly these columns, in order; no label.
        assert_eq!(cols(Some(&["status", "site", "title"]), None), [Col::Field(1), Col::Parent, Col::Field(0)]);
        assert_eq!(cols(Some(&["display", "site"]), None), [Col::Label, Col::Parent]);
        // In a child table, the owner column is hidden.
        assert_eq!(cols(Some(&["site", "title"]), Some("parent_id")), [Col::Field(0)]);
    }
}
