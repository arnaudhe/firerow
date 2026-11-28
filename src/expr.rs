//! Expressions of computed fields, labels (`display`) and view filters.
//!
//! An expression is written in YAML: a node is a mapping with a single key,
//! the keyword, and its arguments (`{ div: [$attendees, $days] }`). A string
//! starting with `$` reads a value when the expression is computed (a field,
//! `$parent.name`, `$today`…); everything else is literal (`$$` for a real
//! `$`). Expressions are parsed and type-checked when the config is loaded,
//! then translated into SQL, so computed fields can be sorted and filtered
//! like stored ones.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{NaiveDate, NaiveDateTime};
use serde_yaml::Value as Yaml;

use crate::config::{App, EnumValue, Field, FieldType, MAX_DEPTH};

/// An expression, as parsed from the config.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Expr {
    #[default]
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    /// `$a.b.c`, without the `$`: a field, a path through links, or a value
    /// of the context (`today`, `now`, `me`).
    Ref(String),
    /// Only as the second argument of `in`.
    List(Vec<Expr>),
    Call(Op, Vec<Expr>),
    /// A text template: literal text and `{path}` references.
    Format(Vec<Part>),
    /// A computation over the rows linked to this one.
    Agg(Box<Aggregate>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Ref(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    pub op: AggOp,
    /// Linked table, as a path step: `event` or `event.year` (through that relation).
    pub of: String,
    /// The aggregated value, read on each linked row (not for `count`).
    pub value: Option<Expr>,
    /// Only the linked rows matching this condition.
    pub filter: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggOp {
    Count,
    Sum,
    Mean,
    Min,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Round,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Empty,
    And,
    Or,
    Not,
    If,
    Coalesce,
    Concat,
    Year,
    Month,
    Day,
    // Set by the type checker in place of `add` / `sub` on dates.
    DateAdd,
    DateSub,
    DateDiff,
    DatetimeAdd,
    DatetimeSub,
    DatetimeDiff,
}

/// Keywords written in the config (`format` and the aggregates are parsed apart).
const OPS: &[(&str, Op)] = &[
    ("add", Op::Add),
    ("sub", Op::Sub),
    ("mul", Op::Mul),
    ("div", Op::Div),
    ("mod", Op::Mod),
    ("round", Op::Round),
    ("eq", Op::Eq),
    ("ne", Op::Ne),
    ("lt", Op::Lt),
    ("le", Op::Le),
    ("gt", Op::Gt),
    ("ge", Op::Ge),
    ("in", Op::In),
    ("empty", Op::Empty),
    ("and", Op::And),
    ("or", Op::Or),
    ("not", Op::Not),
    ("if", Op::If),
    ("coalesce", Op::Coalesce),
    ("concat", Op::Concat),
    ("year", Op::Year),
    ("month", Op::Month),
    ("day", Op::Day),
];

const AGGS: &[(&str, AggOp)] =
    &[("count", AggOp::Count), ("sum", AggOp::Sum), ("mean", AggOp::Mean), ("min", AggOp::Min), ("max", AggOp::Max)];

/// Every keyword, for error messages and the filter shorthand.
pub fn is_keyword(k: &str) -> bool {
    k == "format" || OPS.iter().any(|(n, _)| *n == k) || AGGS.iter().any(|(n, _)| *n == k)
}

fn keywords() -> String {
    let mut all: Vec<&str> = OPS.iter().map(|(n, _)| *n).collect();
    all.push("format");
    all.extend(AGGS.iter().map(|(n, _)| *n));
    all.join(", ")
}

impl Op {
    pub fn name(self) -> &'static str {
        match self {
            Op::DateAdd | Op::DatetimeAdd => "add",
            Op::DateSub | Op::DateDiff | Op::DatetimeSub | Op::DatetimeDiff => "sub",
            op => OPS.iter().find(|(_, o)| *o == op).map_or("?", |(n, _)| n),
        }
    }

    /// Accepted numbers of arguments: (min, max).
    fn arity(self) -> (usize, usize) {
        match self {
            Op::Add | Op::Mul | Op::And | Op::Or | Op::Coalesce => (2, usize::MAX),
            Op::Concat => (1, usize::MAX),
            Op::Round => (1, 2),
            Op::Empty | Op::Not | Op::Year | Op::Month | Op::Day => (1, 1),
            Op::If => (3, 3),
            _ => (2, 2),
        }
    }
}

// ---------------------------------------------------------------------------
// Parsing

/// Parses an expression written in YAML.
pub fn parse(v: &Yaml) -> Result<Expr> {
    Ok(match v {
        Yaml::Null => Expr::Null,
        Yaml::Bool(b) => Expr::Bool(*b),
        Yaml::Number(n) => {
            Expr::Number(n.as_f64().filter(|x| x.is_finite()).ok_or_else(|| anyhow!("invalid number {n}"))?)
        }
        Yaml::String(s) => parse_string(s)?,
        Yaml::Sequence(items) => Expr::List(items.iter().map(parse).collect::<Result<_>>()?),
        Yaml::Mapping(m) => {
            let mut entries = m.iter();
            let (Some((k, arg)), None) = (entries.next(), entries.next()) else {
                if m.contains_key("of") {
                    bail!(
                        "{{ of: …, where: … }} is what count, sum, mean, min or max take: {{ count: {{ of: …, where: … }} }}"
                    );
                }
                bail!("an expression is a mapping with a single keyword, e.g. {{ add: [$a, $b] }}");
            };
            let Some(k) = k.as_str() else { bail!("a keyword must be text") };
            parse_call(k, arg).with_context(|| format!("in '{k}'"))?
        }
        Yaml::Tagged(_) => bail!("YAML tags are not expressions"),
    })
}

fn parse_string(s: &str) -> Result<Expr> {
    if let Some(rest) = s.strip_prefix("$$") {
        return Ok(Expr::Text(format!("${rest}")));
    }
    match s.strip_prefix('$') {
        Some(path) => {
            check_path(path)?;
            Ok(Expr::Ref(path.to_string()))
        }
        None => Ok(Expr::Text(s.to_string())),
    }
}

fn check_path(path: &str) -> Result<()> {
    let ok = path.split('.').all(|seg| {
        let mut c = seg.chars();
        matches!(c.next(), Some(f) if f.is_ascii_alphabetic() || f == '_')
            && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
    });
    if !ok {
        bail!("invalid reference '${path}': use $field or $link.field (letters, digits and '_')");
    }
    Ok(())
}

fn parse_call(k: &str, arg: &Yaml) -> Result<Expr> {
    if k == "format" {
        let Some(t) = arg.as_str() else { bail!("write format: \"text with {{field}}\"") };
        return parse_template(t);
    }
    if let Some((_, op)) = AGGS.iter().find(|(n, _)| *n == k) {
        return parse_aggregate(*op, arg);
    }
    let Some((_, op)) = OPS.iter().find(|(n, _)| *n == k) else {
        bail!("unknown keyword (one of {})", keywords());
    };
    let args = match arg {
        Yaml::Sequence(items) => items.iter().map(parse).collect::<Result<Vec<_>>>()?,
        one => vec![parse(one)?],
    };
    let (min, max) = op.arity();
    if args.len() < min || args.len() > max {
        let want = match (min, max) {
            (a, b) if a == b => format!("{a}"),
            (a, usize::MAX) => format!("at least {a}"),
            (a, b) => format!("{a} or {b}"),
        };
        bail!("takes {want} argument{}, got {}", if max == 1 { "" } else { "s" }, args.len());
    }
    if *op == Op::In && !matches!(args[1], Expr::List(_)) {
        bail!("write {{ in: [$field, [value, value]] }}");
    }
    Ok(Expr::Call(*op, args))
}

fn parse_aggregate(op: AggOp, arg: &Yaml) -> Result<Expr> {
    let agg = match arg {
        // `count: event`, `sum: event.attendees` (the last part is the field).
        Yaml::String(s) if op == AggOp::Count => Aggregate { op, of: s.trim().to_string(), value: None, filter: None },
        Yaml::String(s) => {
            let (of, field) =
                s.trim().rsplit_once('.').ok_or_else(|| anyhow!("write '<table>.<field>' or {{ of: …, value: … }}"))?;
            Aggregate { op, of: of.to_string(), value: Some(Expr::Ref(field.to_string())), filter: None }
        }
        Yaml::Mapping(m) => {
            let mut agg = Aggregate { op, of: String::new(), value: None, filter: None };
            for (k, v) in m {
                match k.as_str() {
                    Some("of") => agg.of = v.as_str().ok_or_else(|| anyhow!("'of' is a table name"))?.to_string(),
                    Some("value") if op != AggOp::Count => agg.value = Some(parse(v).context("in 'value'")?),
                    Some("where") => agg.filter = Some(parse(v).context("in 'where'")?),
                    _ => bail!(
                        "unknown key {} (use 'of', {}'where')",
                        serde_yaml::to_string(k).unwrap_or_default().trim(),
                        if op == AggOp::Count { "" } else { "'value', " }
                    ),
                }
            }
            if agg.of.is_empty() {
                bail!("missing 'of' (the linked table)");
            }
            if op != AggOp::Count && agg.value.is_none() {
                bail!("missing 'value' (what to aggregate)");
            }
            agg
        }
        _ => bail!("write '<table>' or {{ of: <table>, … }}"),
    };
    check_path(&agg.of)?;
    Ok(Expr::Agg(Box::new(agg)))
}

/// Parses a text template: literal text and `{path}` references.
pub fn parse_template(t: &str) -> Result<Expr> {
    let mut parts = vec![];
    let mut rest = t;
    while let Some(start) = rest.find('{') {
        if start > 0 {
            parts.push(Part::Text(rest[..start].to_string()));
        }
        let Some(end) = rest[start..].find('}') else { bail!("unclosed '{{' in \"{t}\"") };
        let path = rest[start + 1..start + end].trim();
        check_path(path).with_context(|| format!("in \"{t}\""))?;
        parts.push(Part::Ref(path.to_string()));
        rest = &rest[start + end + 1..];
    }
    if !rest.is_empty() {
        parts.push(Part::Text(rest.to_string()));
    }
    Ok(Expr::Format(parts))
}

/// The one-operator formulas of earlier configs: `a`, `a op b` with op in `+ - * /`.
pub fn parse_formula(f: &str) -> Result<Expr> {
    let operand = |s: &str| -> Result<Expr> {
        let s = s.trim();
        if let Ok(n) = s.parse::<f64>() {
            Ok(Expr::Number(n))
        } else if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            Ok(Expr::Ref(s.to_string()))
        } else {
            bail!("invalid operand '{s}' in \"{f}\" (or write an expression: {{ add: [$a, $b] }})")
        }
    };
    let e = f.trim();
    // The operator is the first + - * / after the first character (so that "-1 * x" keeps its sign).
    match e.char_indices().skip(1).find(|(_, c)| "+-*/".contains(*c)) {
        None => operand(e),
        Some((i, c)) => {
            let op = match c {
                '+' => Op::Add,
                '-' => Op::Sub,
                '*' => Op::Mul,
                _ => Op::Div,
            };
            Ok(Expr::Call(op, vec![operand(&e[..i])?, operand(&e[i + 1..])?]))
        }
    }
}

/// Parses a view filter: an expression, or the shorthand mapping
/// `{ field: value, … }` (all conditions must hold):
/// a value, a list of values, `null` (empty), `{ not: … }`, or
/// `{ lt: … }` and the other comparisons; `count(<table>)` as a field
/// counts linked rows. A single key that is a keyword, and not a field
/// (`is_field`), is an expression.
pub fn parse_filter(v: &Yaml, is_field: impl Fn(&str) -> bool) -> Result<Expr> {
    let Yaml::Mapping(m) = v else { return parse(v) };
    if m.len() == 1
        && let Some(k) = m.keys().next().and_then(Yaml::as_str)
        && is_keyword(k)
        && !is_field(k)
    {
        return parse(v);
    }
    let mut all = vec![];
    for (k, cond) in m {
        let Some(k) = k.as_str() else { bail!("filter keys are field names") };
        let subject = match k.strip_prefix("count(").and_then(|r| r.strip_suffix(')')) {
            Some(of) => {
                check_path(of.trim())?;
                Expr::Agg(Box::new(Aggregate {
                    op: AggOp::Count,
                    of: of.trim().to_string(),
                    value: None,
                    filter: None,
                }))
            }
            None => {
                check_path(k).with_context(|| format!("filter key '{k}'"))?;
                Expr::Ref(k.to_string())
            }
        };
        all.push(shorthand(subject, cond).with_context(|| format!("filter on '{k}'"))?);
    }
    Ok(match all.len() {
        0 => Expr::Bool(true),
        1 => all.pop().unwrap(),
        _ => Expr::Call(Op::And, all),
    })
}

fn shorthand(subject: Expr, cond: &Yaml) -> Result<Expr> {
    let empty = |e: Expr| Expr::Call(Op::Empty, vec![e]);
    let is = |values: &Yaml| -> Result<Expr> {
        let values = match values {
            Yaml::Sequence(v) => v.iter().map(parse).collect::<Result<Vec<_>>>()?,
            v => vec![parse(v)?],
        };
        let has_null = values.contains(&Expr::Null);
        let values: Vec<Expr> = values.into_iter().filter(|v| *v != Expr::Null).collect();
        let test = match values.len() {
            0 => None,
            1 => Some(Expr::Call(Op::Eq, vec![subject.clone(), values[0].clone()])),
            _ => Some(Expr::Call(Op::In, vec![subject.clone(), Expr::List(values)])),
        };
        Ok(match (test, has_null) {
            (Some(t), false) => t,
            (Some(t), true) => Expr::Call(Op::Or, vec![t, empty(subject.clone())]),
            (None, _) => empty(subject.clone()),
        })
    };
    if let Yaml::Mapping(m) = cond
        && m.len() == 1
        && let Some((Some(k), v)) = m.iter().next().map(|(k, v)| (k.as_str(), v))
    {
        return match k {
            // `{ not: x }` keeps the empty values too (they are not x).
            "not" => {
                let not = Expr::Call(Op::Not, vec![is(v)?]);
                Ok(match v {
                    Yaml::Null => not,
                    Yaml::Sequence(s) if s.contains(&Yaml::Null) => not,
                    _ => Expr::Call(Op::Or, vec![empty(subject), not]),
                })
            }
            "eq" | "ne" | "lt" | "le" | "gt" | "ge" => {
                let op = OPS.iter().find(|(n, _)| *n == k).unwrap().1;
                Ok(Expr::Call(op, vec![subject, parse(v)?]))
            }
            _ => bail!("write a value, a list, null, {{ not: … }} or {{ lt: … }} (and le, gt, ge, eq, ne)"),
        };
    }
    is(cond)
}

// ---------------------------------------------------------------------------
// Types

/// Type of an expression. `Url` behaves like `Text`, but is shown as a link.
#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    Number,
    Text,
    Url,
    Date,
    Datetime,
    Bool,
    Enum(Vec<EnumValue>),
    Relation(String),
}

impl Type {
    fn of_field(f: &Field) -> Type {
        match f.kind {
            FieldType::Number => Type::Number,
            FieldType::String => Type::Text,
            FieldType::Url => Type::Url,
            FieldType::Date => Type::Date,
            FieldType::Datetime => Type::Datetime,
            FieldType::Bool => Type::Bool,
            FieldType::Enum => Type::Enum(f.values.clone().unwrap_or_default()),
            FieldType::Relation => Type::Relation(f.table.clone().unwrap_or_default()),
        }
    }

    /// The field type a computed value of this type gets.
    pub fn field_type(&self) -> FieldType {
        match self {
            Type::Number => FieldType::Number,
            Type::Text => FieldType::String,
            Type::Url => FieldType::Url,
            Type::Date => FieldType::Date,
            Type::Datetime => FieldType::Datetime,
            Type::Bool => FieldType::Bool,
            Type::Enum(_) => FieldType::Enum,
            Type::Relation(_) => FieldType::Relation,
        }
    }

    fn is_text(&self) -> bool {
        matches!(self, Type::Text | Type::Url)
    }

    fn describe(&self) -> String {
        match self {
            Type::Number => "a number".into(),
            Type::Text | Type::Url => "text".into(),
            Type::Date => "a date".into(),
            Type::Datetime => "a datetime".into(),
            Type::Bool => "a condition (true / false)".into(),
            Type::Enum(v) => format!("a choice ({})", enum_values(v).join(", ")),
            Type::Relation(t) => format!("a link to '{t}'"),
        }
    }
}

fn enum_values(v: &[EnumValue]) -> Vec<&str> {
    v.iter()
        .map(|e| match e {
            EnumValue::Short(s) => s.as_str(),
            EnumValue::Full { value, .. } => value.as_str(),
        })
        .collect()
}

/// How a reference ends, once its links are followed.
#[derive(Debug, Clone, PartialEq)]
enum Leaf {
    Field(String),
    Id,
    Display,
    /// A link itself (`$parent`, `$project`): the id of the linked row.
    Link {
        col: String,
        target: String,
    },
    Today,
    Now,
    Me,
}

/// A resolved reference: the links to follow (column, target table), then the leaf.
struct Resolved {
    hops: Vec<(String, String)>,
    table: String,
    leaf: Leaf,
}

/// Follows a reference from `table`.
fn resolve(app: &App, table: &str, path: &str) -> Result<Resolved> {
    let segs: Vec<&str> = path.split('.').collect();
    if segs.len() == 1 {
        match segs[0] {
            "today" => return Ok(Resolved { hops: vec![], table: table.into(), leaf: Leaf::Today }),
            "now" => return Ok(Resolved { hops: vec![], table: table.into(), leaf: Leaf::Now }),
            "me" => return Ok(Resolved { hops: vec![], table: table.into(), leaf: Leaf::Me }),
            _ => {}
        }
    }
    if segs.len() > MAX_DEPTH + 1 {
        bail!("'${path}' follows too many links (at most {MAX_DEPTH})");
    }
    let mut hops = vec![];
    let mut cur = table.to_string();
    for (i, seg) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        let t = &app.tables[&cur];
        let is_field = t.fields.contains_key(*seg);
        let link = link_of(app, &cur, seg);
        if !last {
            let Some((col, target)) = link else {
                if *seg == "parent" && t.parent.is_none() {
                    bail!("'{cur}' has no parent (in '${path}')");
                }
                bail!("'{seg}' is not a link of '{cur}' (in '${path}'): {}", link_hint(app, &cur));
            };
            hops.push((col, target.clone()));
            cur = target;
            continue;
        }
        let leaf = match *seg {
            "id" => Leaf::Id,
            "display" => Leaf::Display,
            _ if is_field && t.fields[*seg].table.is_none() => Leaf::Field(seg.to_string()),
            _ => match link {
                Some((col, target)) => Leaf::Link { col, target },
                None => bail!("unknown field '{seg}' in table '{cur}' (in '${path}')"),
            },
        };
        return Ok(Resolved { hops, table: cur, leaf });
    }
    unreachable!()
}

/// `(column, target)` when `seg` is a link of `table`: a stored relation
/// field, `parent`, or the parent table's name (unless a field has that name).
fn link_of(app: &App, table: &str, seg: &str) -> Option<(String, String)> {
    let t = &app.tables[table];
    match t.fields.get(seg) {
        Some(f) if !f.is_computed() && f.table.is_some() => Some((seg.to_string(), f.table.clone().unwrap())),
        Some(_) => None,
        None => match &t.parent {
            Some(p) if seg == "parent" || seg == p => Some(("parent_id".into(), p.clone())),
            _ => None,
        },
    }
}

fn link_hint(app: &App, table: &str) -> String {
    let t = &app.tables[table];
    let mut links: Vec<String> = vec![];
    if t.parent.is_some() {
        links.push("parent".into());
    }
    links.extend(t.fields.iter().filter(|(_, f)| f.table.is_some() && !f.is_computed()).map(|(n, _)| n.clone()));
    if links.is_empty() {
        format!("'{table}' has no links")
    } else {
        format!("links of '{table}': {}", links.join(", "))
    }
}

/// Type-checks the expressions of an app. Computed fields may use each
/// other: their types are found on demand, in dependency order, without
/// cycles and through at most `MAX_DEPTH` computed fields.
pub struct Checker<'a> {
    app: &'a App,
    /// (table, field) → (type, checked expression, longest chain of computed
    /// fields it starts).
    done: HashMap<(String, String), (Type, Expr, Vec<String>)>,
    /// Fields being checked (to detect cycles), each with the longest chain
    /// of computed fields found under it so far.
    stack: Vec<(String, Vec<String>)>,
}

impl<'a> Checker<'a> {
    pub fn new(app: &'a App) -> Self {
        Checker { app, done: HashMap::new(), stack: vec![] }
    }

    /// Type and checked expression of a computed field.
    pub fn computed(&mut self, table: &str, field: &str) -> Result<(Type, Expr)> {
        let key = (table.to_string(), field.to_string());
        if let Some((t, e, chain)) = self.done.get(&key).cloned() {
            self.used(chain);
            return Ok((t, e));
        }
        let name = format!("{table}.{field}");
        if let Some(i) = self.stack.iter().position(|(p, _)| *p == name) {
            let cycle: Vec<&str> = self.stack[i..].iter().map(|(p, _)| p.as_str()).collect();
            bail!("computed fields form a cycle: {} → {name}", cycle.join(" → "));
        }
        self.stack.push((name.clone(), vec![]));
        let f = &self.app.tables[table].fields[field];
        let mut e = f.expr.clone().unwrap_or_default();
        let result = self.check(&mut e, table);
        let (_, below) = self.stack.pop().unwrap();
        let ty = self.declared(f, result?)?;
        // Each computed field is an inlined expression or a nested subquery.
        let chain: Vec<String> = std::iter::once(name).chain(below).collect();
        if chain.len() > MAX_DEPTH {
            bail!(
                "computed fields are nested too deeply ({} levels, at most {MAX_DEPTH}): {}",
                chain.len(),
                chain.join(" → ")
            );
        }
        self.done.insert(key, (ty.clone(), e.clone(), chain.clone()));
        self.used(chain);
        Ok((ty, e))
    }

    /// The field being checked uses a computed field starting `chain`.
    fn used(&mut self, chain: Vec<String>) {
        if let Some((_, longest)) = self.stack.last_mut()
            && chain.len() > longest.len()
        {
            *longest = chain;
        }
    }

    /// A computed field's declared `type`, if any, must match its expression.
    fn declared(&self, f: &Field, ty: Type) -> Result<Type> {
        Ok(match (f.declared, &ty) {
            (None, Type::Relation(_)) | (Some(FieldType::Relation), _) => {
                bail!("a computed field cannot be a link (use '$<link>.display' for the label of a linked row)")
            }
            (None, _) => ty,
            (Some(FieldType::Url), t) if t.is_text() => Type::Url,
            (Some(FieldType::String), t) if t.is_text() => Type::Text,
            (Some(k), t) if t.field_type() == k => ty,
            (Some(k), t) => bail!(
                "declared as {}, but the expression gives {}",
                serde_yaml::to_string(&k).unwrap_or_default().trim(),
                t.describe()
            ),
        })
    }

    fn field_type(&mut self, table: &str, field: &str) -> Result<Type> {
        let f = &self.app.tables[table].fields[field];
        if !f.is_computed() {
            return Ok(Type::of_field(f));
        }
        self.computed(table, field).map(|(t, _)| t).with_context(|| format!("through '{table}.{field}'"))
    }

    fn ref_type(&mut self, table: &str, path: &str) -> Result<Type> {
        let r = resolve(self.app, table, path)?;
        Ok(match r.leaf {
            Leaf::Field(f) => self.field_type(&r.table, &f)?,
            Leaf::Id => Type::Number,
            Leaf::Display => Type::Text,
            Leaf::Link { target, .. } => Type::Relation(target),
            Leaf::Today => Type::Date,
            Leaf::Now => Type::Datetime,
            Leaf::Me => match &self.app.me_link {
                Some((t, _)) => Type::Relation(t.clone()),
                None => bail!("'$me' needs 'me: <table>.<field>' on the app (the row of the logged-in user)"),
            },
        })
    }

    /// Checks the default value of the stored field `f` of `table`: an
    /// expression without fields (the row does not exist yet) of the
    /// field's type; a literal is also checked like a submitted value.
    pub fn default_value(&mut self, e: &mut Expr, table: &str, f: &Field) -> Result<()> {
        if let Some(r) = row_reference(e) {
            bail!("a default cannot read {r}: the row does not exist yet (use values, $today, $now or $me)");
        }
        let ty = Type::of_field(f);
        if is_literal(e) {
            literal_as(e, &ty)?;
            let text = match &*e {
                Expr::Text(t) => t.clone(),
                Expr::Number(n) => number_text(*n),
                _ => String::new(),
            };
            crate::db::parse_value(f.kind, &text).map_err(|m| anyhow!("'{text}': {m}"))?;
            return Ok(());
        }
        self.expect(e, &ty, table)
    }

    /// Type of an expression on a row of `table`. Literals take the type of
    /// what they are compared or combined with, and are checked against it.
    pub fn check(&mut self, e: &mut Expr, table: &str) -> Result<Type> {
        match e {
            Expr::Null => bail!("'null' is only a filter value: test emptiness with {{ empty: $field }}"),
            Expr::Bool(_) => Ok(Type::Bool),
            Expr::Number(_) => Ok(Type::Number),
            Expr::Text(_) => Ok(Type::Text),
            Expr::List(_) => bail!("a list is only allowed in {{ in: [$field, [a, b]] }}"),
            Expr::Ref(p) => {
                let p = p.clone();
                self.ref_type(table, &p)
            }
            Expr::Format(parts) => {
                for p in parts.iter() {
                    if let Part::Ref(r) = p {
                        self.ref_type(table, r)?;
                    }
                }
                Ok(Type::Text)
            }
            Expr::Agg(agg) => self.aggregate(agg, table),
            Expr::Call(op, args) => {
                let name = op.name();
                self.call(op, args, table).with_context(|| format!("in '{name}'"))
            }
        }
    }

    fn aggregate(&mut self, agg: &mut Aggregate, table: &str) -> Result<Type> {
        let steps = self.app.resolve_path(&[table.to_string(), agg.of.clone()])?;
        let child = steps[1].table.clone();
        if let Some(w) = &mut agg.filter {
            self.condition(w, &child).context("in 'where'")?;
        }
        let Some(v) = &mut agg.value else { return Ok(Type::Number) };
        let ty = self.check(v, &child).context("in 'value'")?;
        match (agg.op, &ty) {
            (AggOp::Sum | AggOp::Mean, Type::Number) => Ok(Type::Number),
            (AggOp::Sum | AggOp::Mean, t) => bail!("only numbers can be summed or averaged, not {}", t.describe()),
            (_, Type::Number | Type::Text | Type::Url | Type::Date | Type::Datetime) => Ok(ty),
            (_, t) => bail!("min and max take numbers, texts or dates, not {}", t.describe()),
        }
    }

    /// Checks a condition (a boolean expression).
    pub fn condition(&mut self, e: &mut Expr, table: &str) -> Result<()> {
        match self.check(e, table)? {
            Type::Bool => Ok(()),
            t => bail!("expected a condition (true / false), got {}", t.describe()),
        }
    }

    /// Type of an operand: literals keep their own type here.
    fn infer(&mut self, e: &mut Expr, table: &str) -> Result<Type> {
        self.check(e, table)
    }

    /// Checks `e` against `ty`; a literal is converted to it (e.g. a text
    /// to a date) or refused.
    fn expect(&mut self, e: &mut Expr, ty: &Type, table: &str) -> Result<()> {
        if is_literal(e) {
            return literal_as(e, ty);
        }
        let got = self.check(e, table)?;
        if compatible(&got, ty) {
            Ok(())
        } else {
            bail!("expected {}, got {} ({})", ty.describe(), got.describe(), short(e))
        }
    }

    /// Two operands of the same type (a comparison, the branches of `if`):
    /// a literal takes the type of the other operand.
    fn same(&mut self, a: &mut Expr, b: &mut Expr, table: &str) -> Result<Type> {
        match (is_literal(a), is_literal(b)) {
            (false, true) => {
                let ta = self.check(a, table)?;
                literal_as(b, &ta)?;
                Ok(ta)
            }
            (true, false) => {
                let tb = self.check(b, table)?;
                literal_as(a, &tb)?;
                Ok(tb)
            }
            _ => {
                let ta = self.infer(a, table)?;
                if is_literal(b) {
                    literal_as(b, &ta)?;
                    return Ok(ta);
                }
                let tb = self.check(b, table)?;
                match (&ta, &tb) {
                    _ if compatible(&ta, &tb) => Ok(if ta == Type::Url { tb } else { ta }),
                    _ => bail!("cannot combine {} ({}) with {} ({})", ta.describe(), short(a), tb.describe(), short(b)),
                }
            }
        }
    }

    fn call(&mut self, op: &mut Op, args: &mut [Expr], table: &str) -> Result<Type> {
        match op {
            Op::Add | Op::Sub => {
                let ta = self.infer(&mut args[0], table)?;
                let date = matches!(ta, Type::Date | Type::Datetime);
                if *op == Op::Sub && date {
                    // date - number: a date; date - date: a number of days.
                    let diff = match &args[1] {
                        e if is_literal(e) => !matches!(e, Expr::Number(_)),
                        _ => true,
                    };
                    if diff {
                        self.expect(&mut args[1], &ta, table)?;
                    } else {
                        self.expect(&mut args[1], &Type::Number, table)?;
                    }
                    let datetime = ta == Type::Datetime;
                    *op = match (diff, datetime) {
                        (true, false) => Op::DateDiff,
                        (true, true) => Op::DatetimeDiff,
                        (false, false) => Op::DateSub,
                        (false, true) => Op::DatetimeSub,
                    };
                    return Ok(if diff { Type::Number } else { ta });
                }
                if date {
                    for a in &mut args[1..] {
                        self.expect(a, &Type::Number, table).context("add a number of days to a date")?;
                    }
                    *op = if ta == Type::Date { Op::DateAdd } else { Op::DatetimeAdd };
                    return Ok(ta);
                }
                if ta != Type::Number {
                    bail!("takes numbers, or a date and a number of days; got {} ({})", ta.describe(), short(&args[0]));
                }
                for a in &mut args[1..] {
                    self.expect(a, &Type::Number, table)?;
                }
                Ok(Type::Number)
            }
            Op::Mul | Op::Div | Op::Mod => {
                for a in args.iter_mut() {
                    self.expect(a, &Type::Number, table)?;
                }
                Ok(Type::Number)
            }
            Op::Round => {
                self.expect(&mut args[0], &Type::Number, table)?;
                if let Some(d) = args.get(1)
                    && !matches!(d, Expr::Number(n) if n.fract() == 0.0 && *n >= 0.0)
                {
                    bail!("the number of decimals must be a whole number, e.g. {{ round: [$x, 2] }}");
                }
                Ok(Type::Number)
            }
            Op::Eq | Op::Ne => {
                let (a, b) = args.split_at_mut(1);
                self.same(&mut a[0], &mut b[0], table)?;
                Ok(Type::Bool)
            }
            Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                let (a, b) = args.split_at_mut(1);
                let t = self.same(&mut a[0], &mut b[0], table)?;
                if !matches!(t, Type::Number | Type::Text | Type::Url | Type::Date | Type::Datetime) {
                    bail!("cannot order {}", t.describe());
                }
                Ok(Type::Bool)
            }
            Op::In => {
                let (a, b) = args.split_at_mut(1);
                if is_literal(&a[0]) {
                    bail!("the first argument of 'in' is the tested value, e.g. $status");
                }
                let t = self.check(&mut a[0], table)?;
                let Expr::List(items) = &mut b[0] else { unreachable!("checked when parsed") };
                for item in items {
                    if !is_literal(item) {
                        bail!("the list of 'in' holds values, not expressions");
                    }
                    literal_as(item, &t)?;
                }
                Ok(Type::Bool)
            }
            Op::Empty => {
                if is_literal(&args[0]) {
                    bail!("'empty' tests a value such as $field");
                }
                self.check(&mut args[0], table)?;
                Ok(Type::Bool)
            }
            Op::And | Op::Or | Op::Not => {
                for a in args.iter_mut() {
                    self.condition(a, table)?;
                }
                Ok(Type::Bool)
            }
            Op::If => {
                self.condition(&mut args[0], table).context("the first argument is the condition")?;
                let (a, b) = args[1..].split_at_mut(1);
                self.same(&mut a[0], &mut b[0], table)
            }
            Op::Coalesce => {
                // The type of the first operand that is not a literal.
                let i = args.iter().position(|a| !is_literal(a)).unwrap_or(0);
                let t = self.infer(&mut args[i], table)?;
                for (j, a) in args.iter_mut().enumerate() {
                    if j != i {
                        self.expect(a, &t, table)?;
                    }
                }
                Ok(t)
            }
            Op::Concat => {
                for a in args.iter_mut() {
                    self.infer(a, table)?;
                }
                Ok(Type::Text)
            }
            Op::Year | Op::Month | Op::Day => {
                if is_literal(&args[0]) {
                    literal_as(&mut args[0], &Type::Date)?;
                } else {
                    let t = self.check(&mut args[0], table)?;
                    if !matches!(t, Type::Date | Type::Datetime) {
                        bail!("takes a date or a datetime, got {} ({})", t.describe(), short(&args[0]));
                    }
                }
                Ok(Type::Number)
            }
            // Already checked (a computed field checked again, e.g. from a filter).
            Op::DateAdd | Op::DateSub | Op::DateDiff | Op::DatetimeAdd | Op::DatetimeSub | Op::DatetimeDiff => {
                let date =
                    if matches!(op, Op::DateAdd | Op::DateSub | Op::DateDiff) { Type::Date } else { Type::Datetime };
                self.expect(&mut args[0], &date, table)?;
                let other = if matches!(op, Op::DateDiff | Op::DatetimeDiff) { date.clone() } else { Type::Number };
                for a in &mut args[1..] {
                    self.expect(a, &other, table)?;
                }
                Ok(if matches!(op, Op::DateDiff | Op::DatetimeDiff) { Type::Number } else { date })
            }
        }
    }
}

/// The first reference to the row (a field, a link, an aggregate), if any.
fn row_reference(e: &Expr) -> Option<String> {
    match e {
        Expr::Ref(p) if !matches!(p.as_str(), "today" | "now" | "me") => Some(format!("${p}")),
        Expr::Format(parts) => parts.iter().find_map(|p| match p {
            Part::Ref(r) => Some(format!("{{{r}}}")),
            Part::Text(_) => None,
        }),
        Expr::Agg(a) => Some(format!("the rows of '{}'", a.of)),
        Expr::Call(_, args) | Expr::List(args) => args.iter().find_map(row_reference),
        _ => None,
    }
}

fn is_literal(e: &Expr) -> bool {
    matches!(e, Expr::Null | Expr::Bool(_) | Expr::Number(_) | Expr::Text(_))
}

fn compatible(a: &Type, b: &Type) -> bool {
    match (a, b) {
        _ if a.is_text() && b.is_text() => true,
        // A link compares with an id.
        (Type::Relation(_), Type::Number) | (Type::Number, Type::Relation(_)) => true,
        (Type::Enum(x), Type::Enum(y)) => enum_values(x) == enum_values(y),
        _ => a == b,
    }
}

/// Short text of an expression, for error messages.
fn short(e: &Expr) -> String {
    match e {
        Expr::Ref(p) => format!("${p}"),
        Expr::Text(t) => format!("'{t}'"),
        Expr::Number(n) => number_text(*n),
        Expr::Bool(b) => b.to_string(),
        Expr::Null => "null".into(),
        Expr::Call(op, _) => format!("{{ {}: … }}", op.name()),
        Expr::Format(_) => "{ format: … }".into(),
        Expr::List(_) => "[…]".into(),
        Expr::Agg(a) => format!("{{ {:?}: {} }}", a.op, a.of).to_lowercase(),
    }
}

fn number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 { format!("{}", n as i64) } else { format!("{n}") }
}

/// Converts a literal to `ty`, or explains why it does not fit.
fn literal_as(e: &mut Expr, ty: &Type) -> Result<()> {
    let text = match &*e {
        Expr::Text(t) => t.clone(),
        Expr::Number(n) => number_text(*n),
        Expr::Bool(b) => b.to_string(),
        Expr::Null => bail!("'null' is only a filter value: test emptiness with {{ empty: $field }}"),
        _ => unreachable!("only literals"),
    };
    let fail = || anyhow!("'{text}' is not {}", ty.describe());
    *e = match ty {
        Type::Number => Expr::Number(text.parse::<f64>().ok().filter(|x| x.is_finite()).ok_or_else(fail)?),
        Type::Text | Type::Url => Expr::Text(text),
        // As shown (Yes / No), or as in YAML and JSON (true / false), in any case.
        Type::Bool => match text.to_lowercase().as_str() {
            "true" | "yes" | "1" => Expr::Bool(true),
            "false" | "no" | "0" => Expr::Bool(false),
            _ => bail!("'{text}' is not a condition: write true or false (or yes, no)"),
        },
        Type::Date => {
            let d = NaiveDate::parse_from_str(&text, "%Y-%m-%d")
                .map_err(|_| anyhow!("'{text}' is not a date (YYYY-MM-DD)"))?;
            Expr::Text(d.format("%Y-%m-%d").to_string())
        }
        Type::Datetime => {
            let d = ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"]
                .iter()
                .find_map(|f| NaiveDateTime::parse_from_str(&text, f).ok())
                .or_else(|| NaiveDate::parse_from_str(&text, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)))
                .ok_or_else(|| anyhow!("'{text}' is not a datetime (YYYY-MM-DD HH:MM)"))?;
            Expr::Text(d.format("%Y-%m-%d %H:%M:%S").to_string())
        }
        Type::Enum(values) => {
            let all = enum_values(values);
            if !all.contains(&text.as_str()) {
                bail!("'{text}' is not one of the values ({})", all.join(", "));
            }
            Expr::Text(text)
        }
        Type::Relation(t) => match text.parse::<i64>() {
            Ok(id) => Expr::Number(id as f64),
            Err(_) => bail!("'{text}' is not an id of '{t}'"),
        },
    };
    Ok(())
}

// ---------------------------------------------------------------------------
// SQL

/// Alias of the table at nesting level `depth` in generated SQL (`a0` is the
/// queried table, `a1`, `a2`… the subqueries of links and aggregates).
pub fn alias(depth: usize) -> String {
    format!("a{depth}")
}

/// Generated SQL goes no deeper (labels of recursive tables, e.g.
/// `{parent.display}`, stop there; computed fields are bounded at load).
const SQL_DEPTH: usize = 2 * MAX_DEPTH;

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// SQL of a checked expression for the row of `table` under the alias of `depth`.
pub fn sql(app: &App, e: &Expr, table: &str, depth: usize) -> String {
    let sub = |e: &Expr| sql(app, e, table, depth);
    let cond = |e: &Expr| format!("COALESCE({}, 0)", sql(app, e, table, depth));
    let join = |args: &[Expr], sep: &str| args.iter().map(sub).collect::<Vec<_>>().join(sep);
    match e {
        Expr::Null => "NULL".into(),
        Expr::Bool(b) => (if *b { "1" } else { "0" }).into(),
        Expr::Number(n) => number_text(*n),
        Expr::Text(t) => quote(t),
        Expr::List(items) => join(items, ", "),
        Expr::Ref(p) => ref_sql(app, table, p, depth),
        Expr::Format(parts) => format_sql(app, parts, table, depth, false),
        Expr::Agg(agg) => aggregate_sql(app, agg, table, depth),
        Expr::Call(op, a) => match op {
            Op::Add => format!("({})", join(a, " + ")),
            Op::Sub => format!("({})", join(a, " - ")),
            Op::Mul => format!("({})", join(a, " * ")),
            // In floating point; x / 0 gives NULL in SQLite (and x % 0 too).
            Op::Div => format!("(CAST({} AS REAL) / {})", sub(&a[0]), sub(&a[1])),
            Op::Mod => format!("({} % {})", sub(&a[0]), sub(&a[1])),
            Op::Round => format!("ROUND({}, {})", sub(&a[0]), a.get(1).map_or("0".into(), sub)),
            Op::Eq => format!("({} = {})", sub(&a[0]), sub(&a[1])),
            Op::Ne => format!("({} <> {})", sub(&a[0]), sub(&a[1])),
            Op::Lt => format!("({} < {})", sub(&a[0]), sub(&a[1])),
            Op::Le => format!("({} <= {})", sub(&a[0]), sub(&a[1])),
            Op::Gt => format!("({} > {})", sub(&a[0]), sub(&a[1])),
            Op::Ge => format!("({} >= {})", sub(&a[0]), sub(&a[1])),
            Op::In => format!("({} IN ({}))", sub(&a[0]), sub(&a[1])),
            Op::Empty => {
                let v = sub(&a[0]);
                format!("({v} IS NULL OR {v} = '')")
            }
            // In conditions, an empty value counts as false.
            Op::And => format!("({})", a.iter().map(cond).collect::<Vec<_>>().join(" AND ")),
            Op::Or => format!("({})", a.iter().map(cond).collect::<Vec<_>>().join(" OR ")),
            Op::Not => format!("(NOT {})", cond(&a[0])),
            Op::If => format!("(CASE WHEN {} THEN {} ELSE {} END)", cond(&a[0]), sub(&a[1]), sub(&a[2])),
            Op::Coalesce => format!("COALESCE({})", join(a, ", ")),
            Op::Concat => {
                let items: Vec<String> =
                    a.iter().map(|e| format!("COALESCE({}, '')", text_sql(app, e, table, depth))).collect();
                format!("NULLIF(({}), '')", items.join(" || "))
            }
            Op::DateAdd | Op::DatetimeAdd => {
                let f = if *op == Op::DateAdd { "date" } else { "datetime" };
                let days = a[1..].iter().map(sub).collect::<Vec<_>>().join(" + ");
                format!("{f}({}, CAST(({days}) AS TEXT) || ' days')", sub(&a[0]))
            }
            Op::DateSub | Op::DatetimeSub => {
                let f = if *op == Op::DateSub { "date" } else { "datetime" };
                format!("{f}({}, CAST(-({}) AS TEXT) || ' days')", sub(&a[0]), sub(&a[1]))
            }
            Op::Year => format!("CAST(strftime('%Y', {}) AS INTEGER)", sub(&a[0])),
            Op::Month => format!("CAST(strftime('%m', {}) AS INTEGER)", sub(&a[0])),
            Op::Day => format!("CAST(strftime('%d', {}) AS INTEGER)", sub(&a[0])),
            Op::DateDiff => format!("CAST(julianday({}) - julianday({}) AS INTEGER)", sub(&a[0]), sub(&a[1])),
            Op::DatetimeDiff => format!("(julianday({}) - julianday({}))", sub(&a[0]), sub(&a[1])),
        },
    }
}

/// The value of an expression as text: a link shows the linked row's label.
fn text_sql(app: &App, e: &Expr, table: &str, depth: usize) -> String {
    match e {
        Expr::Text(t) => quote(t),
        Expr::Ref(p) => ref_text(app, table, p, depth, false),
        e => format!("CAST({} AS TEXT)", sql(app, e, table, depth)),
    }
}

fn format_sql(app: &App, parts: &[Part], table: &str, depth: usize, url: bool) -> String {
    if parts.is_empty() {
        return "NULL".into();
    }
    let items: Vec<String> = parts
        .iter()
        .map(|p| match p {
            // In a URL, literal spaces are encoded too (the rest is the author's URL).
            Part::Text(t) if url => quote(&t.replace(' ', "%20")),
            Part::Text(t) => quote(t),
            Part::Ref(r) => format!("COALESCE({}, '')", ref_text(app, table, r, depth, url)),
        })
        .collect();
    // Empty parts are left out; NULL only when the whole text is empty.
    format!("NULLIF(({}), '')", items.join(" || "))
}

/// A reference as text (`url`: encoded for a URL).
fn ref_text(app: &App, table: &str, path: &str, depth: usize, url: bool) -> String {
    let leaf = resolve(app, table, path).map(|r| r.leaf);
    // A link in a text shows the linked row's label.
    let text = if matches!(leaf, Ok(Leaf::Me)) {
        me_label(app, depth)
    } else if matches!(leaf, Ok(Leaf::Link { .. })) {
        ref_sql(app, table, &format!("{path}.display"), depth)
    } else {
        let bool_field = resolve(app, table, path).is_ok_and(|r| match &r.leaf {
            Leaf::Field(f) => app.tables[&r.table].fields[f].kind == FieldType::Bool,
            _ => false,
        });
        let v = ref_sql(app, table, path, depth);
        if bool_field {
            format!("(CASE {v} WHEN 1 THEN 'yes' WHEN 0 THEN 'no' END)")
        } else {
            format!("CAST({v} AS TEXT)")
        }
    };
    if url { format!("firerow_urlencode({text})") } else { text }
}

fn me_label(app: &App, depth: usize) -> String {
    match &app.me_link {
        Some((t, _)) => {
            let sub = alias(depth + 1);
            format!(
                "(SELECT {} FROM \"{}\" AS {sub} WHERE {sub}.id = {})",
                label_sql(app, t, depth + 1),
                app.sql(t),
                me_sql(app)
            )
        }
        None => "NULL".into(),
    }
}

/// Id of the row of the logged-in user (`me: <table>.<field>`), from the
/// user name the connection was given (`db::set_user`).
fn me_sql(app: &App) -> String {
    match &app.me_link {
        Some((t, f)) => format!(
            "(SELECT me.id FROM \"{}\" AS me WHERE me.\"{f}\" = (SELECT user FROM temp.firerow_session) LIMIT 1)",
            app.sql(t)
        ),
        None => "NULL".into(),
    }
}

fn ref_sql(app: &App, table: &str, path: &str, depth: usize) -> String {
    let Ok(r) = resolve(app, table, path) else { return "NULL".into() };
    let me = alias(depth);
    if r.hops.is_empty() {
        return match r.leaf {
            Leaf::Field(f) => field_sql(app, table, &f, depth),
            Leaf::Id => format!("{me}.id"),
            Leaf::Display => label_sql(app, table, depth),
            Leaf::Link { col, .. } => format!("{me}.\"{col}\""),
            Leaf::Today => "date('now', 'localtime')".into(),
            Leaf::Now => "datetime('now', 'localtime')".into(),
            Leaf::Me => me_sql(app),
        };
    }
    if depth >= SQL_DEPTH {
        return "NULL".into(); // e.g. {parent.display} in a recursive table: stop the chain
    }
    // Follow the first link, then the rest of the path from the linked row.
    let (_, rest) = path.split_once('.').unwrap();
    let (col, target) = &r.hops[0];
    let sub = alias(depth + 1);
    format!(
        "(SELECT {} FROM \"{}\" AS {sub} WHERE {sub}.id = {me}.\"{col}\")",
        ref_sql(app, target, rest, depth + 1),
        app.sql(target)
    )
}

fn aggregate_sql(app: &App, agg: &Aggregate, table: &str, depth: usize) -> String {
    let Ok(steps) = app.resolve_path(&[table.to_string(), agg.of.clone()]) else { return "NULL".into() };
    let (child, link) = (&steps[1].table, steps[1].link.clone().unwrap_or_default());
    let (me, sub) = (alias(depth), alias(depth + 1));
    let value = |e: &Option<Expr>| e.as_ref().map_or("NULL".into(), |e| sql(app, e, child, depth + 1));
    let what = match agg.op {
        AggOp::Count => "COUNT(*)".to_string(),
        AggOp::Sum => format!("COALESCE(SUM({}), 0)", value(&agg.value)),
        AggOp::Mean => format!("AVG({})", value(&agg.value)),
        AggOp::Min => format!("MIN({})", value(&agg.value)),
        AggOp::Max => format!("MAX({})", value(&agg.value)),
    };
    let filter = match &agg.filter {
        Some(w) => format!(" AND COALESCE({}, 0)", sql(app, w, child, depth + 1)),
        None => String::new(),
    };
    format!("(SELECT {what} FROM \"{}\" AS {sub} WHERE {sub}.\"{link}\" = {me}.id{filter})", app.sql(child))
}

/// SQL of the field `name` of `table`, for the row under the alias of
/// `depth`: a column, or the expression of a computed field.
pub fn field_sql(app: &App, table: &str, name: &str, depth: usize) -> String {
    let me = alias(depth);
    if name == "id" {
        return format!("{me}.id");
    }
    let Some(f) = app.tables[table].fields.get(name) else { return "NULL".into() };
    let Some(e) = f.expr.as_ref().filter(|_| f.is_computed()) else { return format!("{me}.\"{name}\"") };
    if depth > 2 * SQL_DEPTH {
        return "NULL".into(); // unreachable after the load checks; never loop
    }
    let value = match e {
        Expr::Format(parts) if f.kind == FieldType::Url => format_sql(app, parts, table, depth, true),
        e => sql(app, e, table, depth),
    };
    match f.decimals {
        Some(d) if f.kind == FieldType::Number => format!("ROUND({value}, {d})"),
        _ => value,
    }
}

/// Label of the row of `table` under the alias of `depth` (never NULL).
pub fn label_sql(app: &App, table: &str, depth: usize) -> String {
    let e = &app.tables[table].label_expr;
    let text = match e {
        Expr::Format(parts) => format_sql(app, parts, table, depth, false),
        e => text_sql(app, e, table, depth),
    };
    format!("COALESCE({text}, '')")
}

/// Parses and checks a view filter on `table` (also used by the API).
pub fn filter(app: &App, table: &str, v: &Yaml) -> Result<Expr> {
    let mut e = parse_filter(v, |k| app.tables[table].fields.contains_key(k))?;
    check_filter(app, table, &mut e)?;
    Ok(e)
}

/// Checks a filter: a condition on rows of `table`.
pub fn check_filter(app: &App, table: &str, e: &mut Expr) -> Result<()> {
    Checker::new(app).condition(e, table)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn y(s: &str) -> Yaml {
        serde_yaml::from_str(s).unwrap()
    }

    #[test]
    fn parses_references_and_literals() {
        assert_eq!(parse(&y("$a.b")).unwrap(), Expr::Ref("a.b".into()));
        assert_eq!(parse(&y("'$$5'")).unwrap(), Expr::Text("$5".into()));
        assert_eq!(parse(&y("done")).unwrap(), Expr::Text("done".into()));
        assert_eq!(parse(&y("2")).unwrap(), Expr::Number(2.0));
        assert_eq!(
            parse(&y("{ div: [$a, 2] }")).unwrap(),
            Expr::Call(Op::Div, vec![Expr::Ref("a".into()), Expr::Number(2.0)])
        );
        assert_eq!(parse(&y("{ not: $x }")).unwrap(), Expr::Call(Op::Not, vec![Expr::Ref("x".into())]));
        assert_eq!(
            parse_template("{a} + {b.c}").unwrap(),
            Expr::Format(vec![Part::Ref("a".into()), Part::Text(" + ".into()), Part::Ref("b.c".into())])
        );
        assert_eq!(
            parse_formula("-1 * x").unwrap(),
            Expr::Call(Op::Mul, vec![Expr::Number(-1.0), Expr::Ref("x".into())])
        );
    }

    #[test]
    fn parse_errors_name_the_problem() {
        for (src, want) in [
            ("{ plus: [1, 2] }", "unknown keyword"),
            ("{ add: [1] }", "at least 2 arguments"),
            ("{ if: [$a, 1] }", "takes 3 arguments"),
            ("{ in: [$a, b] }", "in: [$field, [value"),
            ("{ add: 1, sub: 2 }", "single keyword"),
            ("$a b", "invalid reference"),
            ("{ sum: event }", "<table>.<field>"),
            ("{ sum: { of: event } }", "missing 'value'"),
            ("{ count: { of: event, value: $x } }", "unknown key"),
            ("{ empty: { of: event, where: $x } }", "{ count: { of: …, where: … } }"),
        ] {
            let e = format!("{:#}", parse(&y(src)).unwrap_err());
            assert!(e.contains(want), "{src}: want '{want}' in: {e}");
        }
        assert!(parse_template("{a").is_err());
        assert!(parse_formula("a + b + c").is_err());
    }

    #[test]
    fn filter_shorthand() {
        let f = |s: &str| parse_filter(&y(s), |k| k == "year").unwrap();
        let r = |n: &str| Expr::Ref(n.into());
        assert_eq!(f("{ a: 1 }"), Expr::Call(Op::Eq, vec![r("a"), Expr::Number(1.0)]));
        assert_eq!(f("{ a: null }"), Expr::Call(Op::Empty, vec![r("a")]));
        assert_eq!(f("{ a: { lt: $today } }"), Expr::Call(Op::Lt, vec![r("a"), r("today")]));
        assert!(matches!(f("{ a: [1, 2], b: x }"), Expr::Call(Op::And, v) if v.len() == 2));
        assert!(matches!(f("{ a: { not: x } }"), Expr::Call(Op::Or, _)));
        assert!(matches!(f("{ count(event): 0 }"), Expr::Call(Op::Eq, v) if matches!(v[0], Expr::Agg(_))));
        // A single keyword is an expression.
        assert!(matches!(f("{ or: [{ empty: $a }, { eq: [$b, 1] }] }"), Expr::Call(Op::Or, _)));
        assert_eq!(f("$late"), r("late"));
        // A field named like a keyword is a field.
        assert_eq!(f("{ year: 2 }"), Expr::Call(Op::Eq, vec![r("year"), Expr::Number(2.0)]));
        assert!(matches!(f("{ month: 2 }"), Expr::Call(Op::Month, _)));
    }
}

/// The expressions, run on a real (in-memory) database.
#[cfg(test)]
mod sql_tests {
    use std::collections::HashMap;

    use rusqlite::Connection;

    use crate::config::Config;
    use crate::db::{self, Filter};

    const YAML: &str = r#"
database: ":memory:"
apps:
  t:
    me: member.login
    tables:
      member:
        display: { if: [{ empty: $nick }, $name, { format: "{name} ({nick})" }] }
        fields:
          name: string
          nick: string
          login: string
          done_points: { compute: { sum: { of: issue.assignee, value: $points, where: { eq: [$status, done] } } } }
          open: { compute: { count: { of: issue.assignee, where: { ne: [$status, done] } } } }
          mean_points: { compute: { mean: issue.assignee.points }, decimals: 1 }
          last_due: { compute: { max: issue.assignee.due } }
      issue:
        display: { concat: [$key, " ", $title] }
        fields:
          key: string
          title: string
          status: { type: enum, values: [todo, doing, done] }
          points: number
          due: date
          assignee: { type: relation, table: member }
          late: { compute: { and: [{ lt: [$due, $today] }, { ne: [$status, done] }] } }
          health: { compute: { if: [$late, late, { if: [{ le: [$due, { add: [$today, 7] }] }, soon, ok] }] } }
          left: { compute: { sub: [$due, $today] } }
          week_before: { compute: { sub: [$due, 7] } }
          size: { compute: { coalesce: [$points, 0] } }
          parity: { compute: { mod: [{ coalesce: [$points, 0] }, 2] } }
          third: { compute: { round: [{ div: [$points, 3] }, 2] } }
          who: { compute: { concat: [$assignee, " / ", $assignee.nick] } }
          mine: { compute: { eq: [$assignee, $me] } }
          link: { type: url, compute: "https://x.example/?q={title}" }
          due_year: { compute: { year: $due } }
          due_month: { compute: { month: $due } }
          due_day: { compute: { day: [$due] } }
          today_day: { compute: { day: $now } }
      note:
        fields:
          text: { type: string, default: "(none)" }
          status: { type: enum, values: [todo, done], default: todo }
          due: { type: date, default: { add: [$today, 14] } }
          at: { type: datetime, default: $now }
          by: { type: relation, table: member, default: $me }
          size: { type: number, default: 2.5 }
"#;

    fn setup() -> (Connection, Config) {
        let mut cfg: Config = serde_yaml::from_str(YAML).unwrap();
        cfg.finish_load().unwrap();
        let conn = Connection::open_in_memory().unwrap();
        db::sync_schema(&conn, &cfg.apps["t"]).unwrap();
        (conn, cfg)
    }

    fn form(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn day(offset: i64) -> String {
        (chrono::Local::now().date_naive() + chrono::Duration::days(offset)).format("%Y-%m-%d").to_string()
    }

    /// Field values of every row of `table`, by name.
    fn rows(conn: &Connection, cfg: &Config, table: &str, filter: Option<&str>) -> Vec<HashMap<String, String>> {
        let a = &cfg.apps["t"];
        let cond = filter.map(|f| super::filter(a, table, &serde_yaml::from_str(f).unwrap()).unwrap());
        db::fetch_where(conn, a, table, Filter::All, cond.as_ref(), None)
            .unwrap()
            .iter()
            .map(|r| {
                let mut m: HashMap<String, String> =
                    a.tables[table].fields.keys().zip(&r.values).map(|(k, v)| (k.clone(), db::show(v))).collect();
                m.insert("label".into(), r.label.clone());
                m
            })
            .collect()
    }

    #[test]
    fn expressions_compute_in_sql() {
        let (conn, cfg) = setup();
        let a = &cfg.apps["t"];
        let ann = db::insert(&conn, a, "member", None, &form(&[("name", "Ann"), ("login", "ann")])).unwrap();
        let bob =
            db::insert(&conn, a, "member", None, &form(&[("name", "Bob"), ("nick", "bb"), ("login", "bob")])).unwrap();
        let (ann, bob) = (ann.to_string(), bob.to_string());
        let issue = |key: &str, status: &str, points: &str, due: &str, who: &str| {
            let f = form(&[
                ("key", key),
                ("title", "T"),
                ("status", status),
                ("points", points),
                ("due", due),
                ("assignee", who),
            ]);
            db::insert(&conn, a, "issue", None, &f).unwrap();
        };
        issue("A-1", "doing", "3", &day(-2), &ann); // late
        issue("A-2", "todo", "5", &day(3), &ann); // soon
        issue("A-3", "done", "8", &day(-5), &bob); // done: not late
        issue("A-4", "todo", "", &day(30), &bob); // ok, no points

        let is = rows(&conn, &cfg, "issue", None);
        let col = |i: usize, f: &str| is[i][f].clone();
        assert_eq!([col(0, "late"), col(1, "late"), col(2, "late")], ["1", "0", "0"]);
        assert_eq!([col(0, "health"), col(1, "health"), col(3, "health")], ["late", "soon", "ok"]);
        assert_eq!([col(0, "left"), col(1, "left")], ["-2", "3"]); // date - date: days
        assert_eq!(col(1, "week_before"), day(-4)); // date - number: a date
        assert_eq!([col(3, "size"), col(1, "parity"), col(0, "third")], ["0", "1", "1"]);
        assert_eq!(col(1, "third"), "1.67");
        // A link in a text shows the label; a missing part stays empty.
        assert_eq!([col(0, "who"), col(2, "who")], ["Ann / ", "Bob (bb) / bb"]);
        assert_eq!(col(0, "label"), "A-1 T");
        assert_eq!(col(0, "link"), "https://x.example/?q=T");
        // year, month, day: numbers (empty for an empty date).
        let due = chrono::NaiveDate::parse_from_str(&day(-2), "%Y-%m-%d").unwrap();
        use chrono::Datelike;
        assert_eq!(
            [col(0, "due_year"), col(0, "due_month"), col(0, "due_day")],
            [due.year().to_string(), due.month().to_string(), due.day().to_string()]
        );
        assert_eq!(col(0, "today_day"), chrono::Local::now().day().to_string());

        let ms = rows(&conn, &cfg, "member", None);
        assert_eq!([ms[0]["label"].as_str(), ms[1]["label"].as_str()], ["Ann", "Bob (bb)"]); // display: an `if`
        assert_eq!([ms[0]["done_points"].as_str(), ms[1]["done_points"].as_str()], ["0", "8"]); // sum … where
        assert_eq!([ms[0]["open"].as_str(), ms[1]["open"].as_str()], ["2", "1"]); // count … where
        assert_eq!([ms[0]["mean_points"].as_str(), ms[1]["mean_points"].as_str()], ["4", "8"]); // empty skipped
        assert_eq!(ms[1]["last_due"], day(30));

        // Filters: comparisons with $today, or / in / empty, aggregates.
        let keys = |f: &str| rows(&conn, &cfg, "issue", Some(f)).iter().map(|r| r["key"].clone()).collect::<Vec<_>>();
        assert_eq!(keys("$late"), ["A-1"]);
        assert_eq!(keys("{ due: { gt: $today } }"), ["A-2", "A-4"]);
        assert_eq!(keys("{ or: [{ empty: $points }, { in: [$status, [done]] }] }"), ["A-3", "A-4"]);
        assert_eq!(keys("{ status: { not: [todo, done] } }"), ["A-1"]);
        let month = |d: &str| d[5..7].to_string();
        let want: Vec<&str> = [("A-1", -2), ("A-2", 3), ("A-3", -5), ("A-4", 30)]
            .into_iter()
            .filter(|(_, o)| month(&day(*o)) == month(&day(0)))
            .map(|(k, _)| k)
            .collect();
        assert_eq!(keys("{ eq: [{ month: $due }, { month: $today }] }"), want);
        assert_eq!(keys("{ gt: [{ year: $due }, 2000] }").len(), 4);
        assert_eq!(keys("{ health: soon }"), ["A-2", "A-3"]); // A-3 is done, so not late
        let names =
            |f: &str| rows(&conn, &cfg, "member", Some(f)).iter().map(|r| r["name"].clone()).collect::<Vec<_>>();
        assert_eq!(names("{ gt: [{ sum: issue.assignee.points }, 7] }"), ["Ann", "Bob"]);
        assert_eq!(names("{ open: 1 }"), ["Bob"]);

        // Empty values (as documented): a comparison with an empty side is
        // false, its `not` is true; texts skip empty parts.
        db::insert(&conn, a, "issue", None, &form(&[("key", "A-5")])).unwrap();
        assert!(!keys("{ ne: [$status, done] }").contains(&"A-5".to_string()));
        assert!(keys("{ not: { lt: [$due, $today] } }").contains(&"A-5".to_string()));
        assert!(keys("{ status: { not: done } }").contains(&"A-5".to_string()));
        assert_eq!(rows(&conn, &cfg, "issue", Some("{ key: A-5 }"))[0]["label"], "A-5 ");

        // $me: the row whose login is the connection's user.
        db::set_user(&conn, Some("bob")).unwrap();
        assert_eq!(keys("{ eq: [$assignee, $me] }"), ["A-3", "A-4"]);
        assert_eq!(rows(&conn, &cfg, "issue", None)[2]["mine"], "1");
        db::set_user(&conn, Some("nobody")).unwrap();
        assert!(keys("{ eq: [$assignee, $me] }").is_empty());
        db::set_user(&conn, None).unwrap();
        assert!(keys("{ eq: [$assignee, $me] }").is_empty());
    }

    #[test]
    fn defaults_fill_absent_fields() {
        let (conn, cfg) = setup();
        let a = &cfg.apps["t"];
        let ann = db::insert(&conn, a, "member", None, &form(&[("name", "Ann"), ("login", "ann")])).unwrap();
        db::set_user(&conn, Some("ann")).unwrap();
        let d = db::defaults(&conn, a, "note").unwrap();
        assert_eq!(db::show(&d["due"]), day(14));
        assert_eq!(db::show(&d["by"]), ann.to_string());
        // Absent fields take their default; a field submitted empty stays empty.
        db::insert(&conn, a, "note", None, &form(&[("status", "done")])).unwrap();
        db::insert(&conn, a, "note", None, &form(&[("text", ""), ("by", "")])).unwrap();
        let n = rows(&conn, &cfg, "note", None);
        assert_eq!(
            [&n[0]["text"], &n[0]["status"], &n[0]["due"], &n[0]["by"], &n[0]["size"]],
            ["(none)", "done", &day(14), &ann.to_string(), "2.5"]
        );
        assert!(n[0]["at"].starts_with(&day(0)), "{}", n[0]["at"]);
        assert_eq!([&n[1]["text"], &n[1]["by"], &n[1]["status"]], ["", "", "todo"]);
        // Without a logged-in user, $me is empty.
        db::set_user(&conn, None).unwrap();
        assert!(!db::defaults(&conn, a, "note").unwrap().contains_key("by"));
    }

    #[test]
    fn literals_take_the_type_of_the_other_side() {
        let (_, cfg) = setup();
        let a = &cfg.apps["t"];
        let check =
            |f: &str| super::filter(a, "issue", &serde_yaml::from_str(f).unwrap()).map_err(|e| format!("{e:#}"));
        assert!(check("{ due: { lt: 2026-12-01 } }").is_ok());
        assert!(check("{ assignee: 3 }").is_ok()); // a link compares with an id
        assert!(check("{ points: '5' }").is_ok()); // text that is a number
        assert!(check("{ points: NaN }").is_err() && check("{ points: inf }").is_err()); // never in SQL
        for yes in ["true", "True", "yes", "Yes", "YES", "1", "false", "No"] {
            assert!(check(&format!("{{ late: {yes} }}")).is_ok(), "{yes}");
        }
        assert!(check("{ late: maybe }").unwrap_err().contains("write true or false"));
        let sum =
            super::filter(a, "member", &serde_yaml::from_str("{ eq: [{ sum: issue.assignee.title }, 1] }").unwrap());
        assert!(format!("{:#}", sum.unwrap_err()).contains("only numbers can be summed"));
        for (f, want) in [
            ("{ due: { lt: 2026-13-01 } }", "not a date"),
            ("{ status: dnoe }", "not one of the values (todo, doing, done)"),
            ("{ assignee: ann }", "not an id of 'member'"),
            ("{ lt: [$status, todo] }", "cannot order"),
            ("{ eq: [$due, $points] }", "cannot combine a date ($due) with a number ($points)"),
            ("{ and: [$late, $points] }", "expected a condition"),
            ("{ nope: 1 }", "unknown field 'nope'"),
            ("{ eq: [$assignee.nope, 1] }", "unknown field 'nope' in table 'member'"),
            ("{ eq: [$title.x, 1] }", "'title' is not a link of 'issue'"),
            ("{ eq: [$key, null] }", "empty: $field"),
        ] {
            let e = check(f).unwrap_err();
            assert!(e.contains(want), "{f}: want '{want}' in: {e}");
        }
    }
}
