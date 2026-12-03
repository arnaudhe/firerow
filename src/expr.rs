//! Expressions of computed fields, labels, view filters, defaults and
//! variables, written in YAML.
//!
//! Three kinds of things, each with its place, so that a name and a literal
//! text can never be confused:
//!
//! - **conditions** (`filter`, `when`, `where`): mappings `name: test`, the
//!   key is a name, the test holds values (`{ status: done }`,
//!   `{ due: { lt: "{today}" } }`);
//! - **calculations** (a computed field's definition): a keyword and its
//!   operands, which are names or numbers (`{ div: [attendees, days] }`);
//! - **values** (after a test, `then` / `else`, `value`, `default`,
//!   `display`): literal, and `"{name}"` reads a name (`"{first} {last}"`).
//!
//! A name is a field, a link (followed with dots: `assignee.team`) or a
//! variable (`today`, `now`, `user`, `me`, or declared in `variables`).
//! Expressions are parsed and type-checked when the config is loaded, then
//! translated into SQL, so computed fields can be sorted and filtered like
//! stored ones.

use std::collections::HashMap;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{NaiveDate, NaiveDateTime};
use serde_yaml::{Mapping, Value as Yaml};

use crate::config::{App, EnumValue, Field, FieldType, MAX_DEPTH, MAX_LINKS};

/// An expression, as parsed from the config.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Expr {
    #[default]
    Null,
    Bool(bool),
    Number(f64),
    Text(String),
    /// A name: a field, a path through links (`project.key`), a variable.
    Ref(String),
    /// The values of an `in` test.
    List(Vec<Expr>),
    Call(Op, Vec<Expr>),
    /// A text made of literal parts and values.
    Format(Vec<Part>),
    /// A computation over the rows linked to this one.
    Agg(Box<Aggregate>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Expr(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Aggregate {
    pub op: AggOp,
    /// The link to the rows, by its name seen from this table (`assigned`).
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
    Year,
    Month,
    Day,
    /// BLAKE3 of a value as text: `[value, context, secret, bytes]`, the
    /// context and the secret `Null` for a plain hash.
    Hash,
    /// Texts, counted in characters as seen (grapheme clusters).
    Left,
    Right,
    Length,
    /// The text before / after the first occurrence of a separator.
    Before,
    After,
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Empty,
    /// Text tests, ignoring case.
    Contains,
    Starts,
    Ends,
    And,
    Or,
    Not,
    If,
    // Set by the type checker in place of `add` / `sub` on dates.
    DateAdd,
    DateSub,
    DateDiff,
    DatetimeAdd,
    DatetimeSub,
    DatetimeDiff,
}

impl Op {
    pub fn name(self) -> &'static str {
        match self {
            Op::Add | Op::DateAdd | Op::DatetimeAdd => "add",
            Op::Sub | Op::DateSub | Op::DateDiff | Op::DatetimeSub | Op::DatetimeDiff => "sub",
            Op::Mul => "mul",
            Op::Div => "div",
            Op::Mod => "mod",
            Op::Round => "round",
            Op::Year => "year",
            Op::Month => "month",
            Op::Day => "day",
            Op::Hash => "hash",
            Op::Left => "left",
            Op::Right => "right",
            Op::Length => "length",
            Op::Before => "before",
            Op::After => "after",
            Op::Eq => "a test",
            Op::Lt => "lt",
            Op::Le => "le",
            Op::Gt => "gt",
            Op::Ge => "ge",
            Op::In => "a list test",
            Op::Contains => "contains",
            Op::Starts => "starts",
            Op::Ends => "ends",
            Op::Empty => "null",
            Op::And => "and",
            Op::Or => "or",
            Op::Not => "not",
            Op::If => "if",
        }
    }
}

/// Keys of a calculation (in a computed field, a variable or a nested
/// calculation), with the keys that go with them.
const CALCS: &[&str] = &[
    "add", "sub", "mul", "div", "mod", "round", "year", "month", "day", "value", "when", "if", "cases", "count", "sum",
    "mean", "min", "max", "hash", "left", "right", "length", "before", "after",
];
const COMPANIONS: &[&str] = &["then", "else", "where", "context", "secret", "bytes"];

/// Whether `k` belongs to a calculation (a computed field's definition).
pub fn is_calc_key(k: &str) -> bool {
    CALCS.contains(&k) || COMPANIONS.contains(&k)
}

/// The variables every app has.
pub const BUILTINS: &[(&str, &str)] = &[
    ("today", "the current date"),
    ("now", "the current date and time"),
    ("user", "the logged-in account name"),
    ("me", "the row of the logged-in user"),
];

// ---------------------------------------------------------------------------
// Parsing

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    matches!(c.next(), Some(f) if f.is_ascii_alphabetic() || f == '_')
        && c.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A name, possibly through links: `due`, `assignee.team.name`.
fn check_path(path: &str) -> Result<()> {
    if !path.split('.').all(is_ident) {
        bail!("'{path}' is not a name (letters, digits and '_', links followed with dots)");
    }
    Ok(())
}

fn key(k: &Yaml) -> Result<&str> {
    k.as_str().ok_or_else(|| anyhow!("keys are names, not {}", serde_yaml::to_string(k).unwrap_or_default().trim()))
}

/// A value: a literal, or a text reading names with `{name}`. A mapping is a
/// calculation where those are allowed (`calc`), an error elsewhere.
fn value(v: &Yaml, calc: bool) -> Result<Expr> {
    Ok(match v {
        Yaml::Null => Expr::Null,
        Yaml::Bool(b) => Expr::Bool(*b),
        Yaml::Number(n) => {
            Expr::Number(n.as_f64().filter(|x| x.is_finite()).ok_or_else(|| anyhow!("invalid number {n}"))?)
        }
        Yaml::String(s) => parse_text(s)?,
        Yaml::Sequence(items) => {
            Expr::List(items.iter().map(|i| value(i, false)).collect::<Result<_>>().context("in a list of values")?)
        }
        Yaml::Mapping(m) => match (m.len(), m.iter().next()) {
            // `{today}` without quotes is a YAML mapping.
            (1, Some((k, Yaml::Null))) if !k.as_str().is_some_and(is_calc_key) => {
                let k = key(k)?;
                bail!("write \"{{{k}}}\" with quotes to read '{k}' (without them, YAML reads a mapping)")
            }
            _ if calc => parse_calc(m)?,
            _ => bail!("a value cannot be a mapping here (a calculation goes in a computed field or a variable)"),
        },
        Yaml::Tagged(_) => bail!("YAML tags are not values"),
    })
}

/// A value where a calculation is also allowed (`then`, `else`, `value`,
/// `default`, `display`, a variable).
pub fn parse_value(v: &Yaml) -> Result<Expr> {
    value(v, true)
}

/// A text: literal parts and `{name}`; `{{` and `}}` are literal braces. A text that is exactly one `{…}` is that
/// value, with its type.
pub fn parse_text(t: &str) -> Result<Expr> {
    let mut parts: Vec<Part> = vec![];
    let mut lit = String::new();
    let mut rest = t;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("{{") {
            lit.push('{');
            rest = r;
        } else if let Some(r) = rest.strip_prefix("}}") {
            lit.push('}');
            rest = r;
        } else if let Some(r) = rest.strip_prefix('{') {
            let Some(end) = r.find('}') else { bail!("unclosed '{{' in \"{t}\" (write {{{{ for a literal brace)") };
            if !lit.is_empty() {
                parts.push(Part::Text(std::mem::take(&mut lit)));
            }
            parts.push(Part::Expr(read(r[..end].trim()).with_context(|| format!("in \"{t}\""))?));
            rest = &r[end + 1..];
        } else if rest.starts_with('}') {
            bail!("unexpected '}}' in \"{t}\" (write }}}} for a literal brace)");
        } else {
            let c = rest.chars().next().unwrap();
            lit.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    if !lit.is_empty() {
        parts.push(Part::Text(lit));
    }
    Ok(match parts.len() {
        0 => Expr::Text(String::new()),
        1 => match parts.pop().unwrap() {
            Part::Text(t) => Expr::Text(t),
            Part::Expr(e) => e,
        },
        _ => Expr::Format(parts),
    })
}

/// The inside of `{…}`: a name (calculations are written as such).
fn read(inner: &str) -> Result<Expr> {
    if let Some(op) = inner.chars().skip(1).find(|c| "+-*/".contains(*c)) {
        let verb = match op {
            '+' => "add",
            '-' => "sub",
            '*' => "mul",
            _ => "div",
        };
        bail!("'{{{inner}}}': {{…}} reads a name; write a calculation, e.g. {{ {verb}: [today, 7] }}");
    }
    check_path(inner)?;
    Ok(Expr::Ref(inner.to_string()))
}

/// A condition: a mapping of `name: test` (all must hold), with `or` (a
/// list of conditions) and `not` (a condition) as keys.
pub fn parse_cond(v: &Yaml) -> Result<Expr> {
    let Yaml::Mapping(m) = v else {
        bail!("a condition is a mapping {{ name: test }}, e.g. {{ status: done }} or {{ late: true }}")
    };
    let mut all = vec![];
    for (k, test) in m {
        let k = key(k)?;
        all.push(match k {
            "or" => {
                let Yaml::Sequence(items) = test else { bail!("write or: [{{ … }}, {{ … }}]") };
                Expr::Call(Op::Or, items.iter().map(parse_cond).collect::<Result<_>>().context("in 'or'")?)
            }
            "not" => Expr::Call(Op::Not, vec![parse_cond(test).context("in 'not'")?]),
            name => {
                check_path(name)?;
                test_of(Expr::Ref(name.to_string()), test).with_context(|| format!("in the test of '{name}'"))?
            }
        });
    }
    Ok(match all.len() {
        0 => bail!("an empty condition"),
        1 => all.pop().unwrap(),
        _ => Expr::Call(Op::And, all),
    })
}

/// The test of a name in a condition.
fn test_of(subject: Expr, test: &Yaml) -> Result<Expr> {
    let empty = |e: Expr| Expr::Call(Op::Empty, vec![e]);
    // A value (or a calculation), a list of values, or null.
    let is = |values: &Yaml| -> Result<Expr> {
        let values = match values {
            Yaml::Sequence(v) => v.iter().map(|x| value(x, false)).collect::<Result<Vec<_>>>()?,
            v => vec![value(v, true)?],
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
    let Yaml::Mapping(m) = test else { return is(test) };
    // A calculation compared for equality: `{ due: { add: [start, 7] } }`.
    if m.keys().all(|k| k.as_str().is_some_and(is_calc_key)) {
        return is(test);
    }
    let mut all = vec![];
    for (op, v) in m {
        all.push(match key(op)? {
            // `{ not: { contains: x } }`: the opposite of other tests.
            "not" if matches!(v, Yaml::Mapping(m) if !m.keys().all(|k| k.as_str().is_some_and(is_calc_key))) => {
                Expr::Call(Op::Not, vec![test_of(subject.clone(), v)?])
            }
            // `{ not: x }` keeps the empty values too (they are not x).
            "not" => {
                let not = Expr::Call(Op::Not, vec![is(v)?]);
                match v {
                    Yaml::Null => not,
                    Yaml::Sequence(s) if s.contains(&Yaml::Null) => not,
                    _ => Expr::Call(Op::Or, vec![empty(subject.clone()), not]),
                }
            }
            o @ ("lt" | "le" | "gt" | "ge") => {
                let op = match o {
                    "lt" => Op::Lt,
                    "le" => Op::Le,
                    "gt" => Op::Gt,
                    _ => Op::Ge,
                };
                Expr::Call(op, vec![subject.clone(), value(v, true)?])
            }
            o @ ("contains" | "starts" | "ends") => {
                let op = match o {
                    "contains" => Op::Contains,
                    "starts" => Op::Starts,
                    _ => Op::Ends,
                };
                Expr::Call(op, vec![subject.clone(), value(v, false)?])
            }
            o => bail!(
                "unknown test '{o}': write a value, a list, null, {{ not: … }}, {{ lt: … }} (le, gt, ge) \
                 or {{ contains: … }} (starts, ends); for a mapping value, quote it"
            ),
        });
    }
    Ok(match all.len() {
        0 => bail!("an empty test"),
        1 => all.pop().unwrap(),
        _ => Expr::Call(Op::And, all),
    })
}

/// An operand of a calculation: a name, a number, a date (starts with a
/// digit), a `"{…}"` value or a nested calculation.
fn operand(v: &Yaml) -> Result<Expr> {
    match v {
        Yaml::String(s) if s.starts_with('{') => parse_text(s),
        Yaml::String(s) if s.starts_with(|c: char| c.is_ascii_digit()) => Ok(Expr::Text(s.clone())),
        Yaml::String(s) => {
            check_path(s)?;
            Ok(Expr::Ref(s.clone()))
        }
        Yaml::Number(_) => value(v, false),
        Yaml::Mapping(m) => parse_calc(m),
        _ => bail!("an operand is a name, a number or a calculation"),
    }
}

fn operands(v: &Yaml, min: usize, max: usize) -> Result<Vec<Expr>> {
    let items: Vec<Expr> = match v {
        Yaml::Sequence(s) => s.iter().map(operand).collect::<Result<_>>()?,
        one => vec![operand(one)?],
    };
    if items.len() < min || items.len() > max {
        let want = match (min, max) {
            (a, b) if a == b => format!("{a}"),
            (a, usize::MAX) => format!("at least {a}"),
            (a, b) => format!("{a} or {b}"),
        };
        bail!("takes {want} operand{}, got {}", if max == 1 { "" } else { "s" }, items.len());
    }
    Ok(items)
}

/// A calculation: one keyword (`add`, `if`, `sum`…) with the keys that go
/// with it (`then`, `else`, `where`).
pub fn parse_calc(m: &Mapping) -> Result<Expr> {
    let mut main: Option<(&str, &Yaml)> = None;
    let mut with: HashMap<&str, &Yaml> = HashMap::new();
    for (k, v) in m {
        let k = key(k)?;
        if CALCS.contains(&k) {
            if let Some((other, _)) = main {
                bail!("'{other}' and '{k}' in the same calculation: nest one in the other");
            }
            main = Some((k, v));
        } else if COMPANIONS.contains(&k) {
            with.insert(k, v);
        } else {
            bail!("unknown key '{k}' (calculations: {})", CALCS.join(", "));
        }
    }
    let Some((k, v)) = main else { bail!("missing the calculation ({})", CALCS.join(", ")) };
    let allowed: &[&str] = match k {
        "if" => &["then", "else"],
        "cases" => &["else"],
        "count" | "sum" | "mean" | "min" | "max" => &["where"],
        "hash" => &["context", "secret", "bytes"],
        _ => &[],
    };
    if let Some(extra) = with.keys().find(|w| !allowed.contains(w)) {
        bail!("'{extra}' does not go with '{k}'");
    }
    let need = |w: &str| with.get(w).copied().ok_or_else(|| anyhow!("'{k}' needs '{w}'"));
    let call = |op, args| Ok(Expr::Call(op, args));
    (|| -> Result<Expr> {
        match k {
            "add" => call(Op::Add, operands(v, 2, usize::MAX)?),
            "mul" => call(Op::Mul, operands(v, 2, usize::MAX)?),
            "sub" => call(Op::Sub, operands(v, 2, 2)?),
            "div" => call(Op::Div, operands(v, 2, 2)?),
            "mod" => call(Op::Mod, operands(v, 2, 2)?),
            "round" => call(Op::Round, operands(v, 1, 2)?),
            "year" => call(Op::Year, operands(v, 1, 1)?),
            "month" => call(Op::Month, operands(v, 1, 1)?),
            "day" => call(Op::Day, operands(v, 1, 1)?),
            "left" => call(Op::Left, operands(v, 2, 2)?),
            "right" => call(Op::Right, operands(v, 2, 2)?),
            "length" => call(Op::Length, operands(v, 1, 1)?),
            // The separator is a text (`"{name}"` reads a name).
            "before" | "after" => {
                let Yaml::Sequence(s) = v else { bail!("write {k}: [<text>, <separator>], e.g. {k}: [file, \".\"]") };
                let [text, sep] = &s[..] else { bail!("takes 2 operands, got {}", s.len()) };
                let op = if k == "before" { Op::Before } else { Op::After };
                call(op, vec![operand(text)?, value(sep, true).context("in the separator")?])
            }
            "value" => parse_value(v),
            "when" => parse_cond(v),
            "hash" => {
                let context = match with.get("context") {
                    None => Expr::Null,
                    Some(Yaml::String(c)) if !c.is_empty() => Expr::Text(c.clone()),
                    Some(_) => bail!("'context' is a fixed text, e.g. context: \"my app 2026 ids\""),
                };
                let secret = match with.get("secret") {
                    None if context == Expr::Null => Expr::Null,
                    None => Expr::Text(String::new()),
                    Some(_) if context == Expr::Null => bail!("'secret' needs a 'context' to derive the key"),
                    Some(s) => parse_value(s).context("in 'secret'")?,
                };
                let bytes = match with.get("bytes") {
                    None => 32.0,
                    Some(Yaml::Number(n)) if n.as_u64().is_some_and(|n| (1..=32).contains(&n)) => n.as_f64().unwrap(),
                    Some(_) => bail!("'bytes' is a whole number from 1 to 32"),
                };
                call(Op::Hash, vec![parse_value(v)?, context, secret, Expr::Number(bytes)])
            }
            "if" => call(
                Op::If,
                vec![
                    parse_cond(v)?,
                    parse_value(need("then")?).context("in 'then'")?,
                    parse_value(need("else")?).context("in 'else'")?,
                ],
            ),
            "cases" => {
                let Yaml::Sequence(cases) = v else { bail!("write cases: [{{ when: …, then: … }}, …]") };
                let mut e = parse_value(need("else")?).context("in 'else'")?;
                for (i, c) in cases.iter().enumerate().rev() {
                    let ctx = || format!("in case {}", i + 1);
                    let Yaml::Mapping(c) = c else { bail!("{}: write {{ when: …, then: … }}", ctx()) };
                    let (Some(w), Some(t), 2) = (c.get("when"), c.get("then"), c.len()) else {
                        bail!("{}: write {{ when: …, then: … }}", ctx())
                    };
                    e = Expr::Call(
                        Op::If,
                        vec![parse_cond(w).with_context(ctx)?, parse_value(t).with_context(ctx)?, e],
                    );
                }
                Ok(e)
            }
            agg => {
                let op = match agg {
                    "count" => AggOp::Count,
                    "sum" => AggOp::Sum,
                    "mean" => AggOp::Mean,
                    "min" => AggOp::Min,
                    _ => AggOp::Max,
                };
                let Some(path) = v.as_str() else { bail!("write {agg}: <link> or {agg}: <link>.<field>") };
                check_path(path)?;
                let (of, value) = match (op, path.split_once('.')) {
                    (AggOp::Count, None) => (path, None),
                    (AggOp::Count, Some(_)) => bail!("write count: <link> (the rows are counted, not a field)"),
                    (_, Some((of, field))) => (of, Some(Expr::Ref(field.to_string()))),
                    (_, None) => bail!("write {agg}: <link>.<field>, e.g. {agg}: events.attendees"),
                };
                let filter = with.get("where").map(|w| parse_cond(w).context("in 'where'")).transpose()?;
                Ok(Expr::Agg(Box::new(Aggregate { op, of: of.to_string(), value, filter })))
            }
        }
    })()
    .with_context(|| format!("in '{k}'"))
}

/// Replaces the variables of `vars` in `e` by their (already resolved)
/// expressions. Builtins (`today`, `me`…) stay references.
pub fn inline_vars(e: &mut Expr, vars: &indexmap::IndexMap<String, Expr>) -> Result<()> {
    match e {
        Expr::Ref(p) => {
            let (first, rest) = p.split_once('.').map_or((p.as_str(), None), |(f, r)| (f, Some(r)));
            if let Some(v) = vars.get(first) {
                if let Some(rest) = rest {
                    bail!("the variable '{first}' has no '{rest}'");
                }
                *e = v.clone();
            }
        }
        Expr::List(items) | Expr::Call(_, items) => {
            for i in items {
                inline_vars(i, vars)?;
            }
        }
        Expr::Format(parts) => {
            for p in parts {
                if let Part::Expr(x) = p {
                    inline_vars(x, vars)?;
                }
            }
        }
        Expr::Agg(a) => {
            for x in a.value.iter_mut().chain(a.filter.iter_mut()) {
                inline_vars(x, vars)?;
            }
        }
        _ => {}
    }
    Ok(())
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
            FieldType::Enum => Type::Enum(f.values.clone().unwrap_or_default()),
            FieldType::Relation => Type::Relation(f.table.clone().unwrap_or_default()),
            k => Type::of_kind(k),
        }
    }

    /// The type of a kind of field without values or target.
    fn of_kind(k: FieldType) -> Type {
        match k {
            FieldType::Number => Type::Number,
            FieldType::String => Type::Text,
            FieldType::Url => Type::Url,
            FieldType::Date => Type::Date,
            FieldType::Datetime => Type::Datetime,
            FieldType::Bool => Type::Bool,
            FieldType::Enum => Type::Enum(vec![]),
            FieldType::Relation => Type::Relation(String::new()),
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
    /// A link itself (`project`): the id of the linked row.
    Link {
        col: String,
        target: String,
    },
    Today,
    Now,
    User,
    Me,
}

/// A resolved reference: from the row of the logged-in user (`me.team`) or
/// not, the links to follow (column, target table), then the leaf.
struct Resolved {
    from_me: bool,
    hops: Vec<(String, String)>,
    table: String,
    leaf: Leaf,
}

/// Follows a name from `table`.
fn resolve(app: &App, table: &str, path: &str) -> Result<Resolved> {
    let segs: Vec<&str> = path.split('.').collect();
    let builtin = |leaf| Ok(Resolved { from_me: false, hops: vec![], table: table.into(), leaf });
    match segs.as_slice() {
        ["today"] => return builtin(Leaf::Today),
        ["now"] => return builtin(Leaf::Now),
        ["user"] => return builtin(Leaf::User),
        ["me"] => return builtin(Leaf::Me),
        ["today" | "now" | "user", ..] => bail!("'{}' has no '{}'", segs[0], segs[1..].join(".")),
        ["me", rest @ ..] => {
            let Some((me_table, _)) = &app.me_link else { bail!("{}", ME_NEEDED) };
            let mut r = resolve(app, me_table, &rest.join("."))?;
            r.from_me = true;
            return Ok(r);
        }
        _ => {}
    }
    if segs.len() > MAX_LINKS + 1 {
        bail!("'{path}' follows too many links (at most {MAX_LINKS})");
    }
    let mut hops = vec![];
    let mut cur = table.to_string();
    for (i, seg) in segs.iter().enumerate() {
        let last = i + 1 == segs.len();
        let t = &app.tables[&cur];
        let link = link_of(app, &cur, seg);
        if !last {
            let Some((col, target)) = link else {
                if let Some((child, _)) = app.reverse_link(&cur, seg) {
                    bail!("'{seg}' leads to several rows of '{child}' (in '{path}'): use count, sum, min, max or mean");
                }
                bail!("'{seg}' is not a link of '{cur}' (in '{path}'): {}", link_hint(app, &cur));
            };
            hops.push((col, target.clone()));
            cur = target;
            continue;
        }
        let leaf = match *seg {
            "id" => Leaf::Id,
            "display" => Leaf::Display,
            _ if t.fields.get(*seg).is_some_and(|f| f.table.is_none()) => Leaf::Field(seg.to_string()),
            _ => match link {
                Some((col, target)) => Leaf::Link { col, target },
                None if app.reverse_link(&cur, seg).is_some() => {
                    bail!("'{seg}' leads to several rows (in '{path}'): use count, sum, min, max or mean")
                }
                None => bail!("unknown name '{seg}' in table '{cur}' (in '{path}'): {}", names_hint(app, &cur)),
            },
        };
        return Ok(Resolved { from_me: false, hops, table: cur, leaf });
    }
    unreachable!()
}

const ME_NEEDED: &str = "'me' needs 'me: <table>.<field>' on the app (the row of the logged-in user)";

/// `(column, target)` when `seg` is a link of `table`: a relation (stored
/// in a column of its name) or the owner link (stored in `parent_id`).
fn link_of(app: &App, table: &str, seg: &str) -> Option<(String, String)> {
    let t = &app.tables[table];
    match t.fields.get(seg) {
        Some(f) if !f.is_computed() && f.table.is_some() => Some((seg.to_string(), f.table.clone().unwrap())),
        Some(_) => None,
        None if t.owner.as_deref() == Some(seg) => Some(("parent_id".into(), t.parent.clone().unwrap())),
        None => None,
    }
}

fn link_hint(app: &App, table: &str) -> String {
    let t = &app.tables[table];
    let mut links: Vec<String> = t.owner.iter().cloned().collect();
    links.extend(t.fields.iter().filter(|(_, f)| f.table.is_some() && !f.is_computed()).map(|(n, _)| n.clone()));
    if links.is_empty() { format!("'{table}' has no links") } else { format!("its links: {}", links.join(", ")) }
}

fn names_hint(app: &App, table: &str) -> String {
    let t = &app.tables[table];
    let mut names: Vec<String> = t.owner.iter().cloned().collect();
    names.extend(t.fields.keys().cloned());
    format!("its fields and links: {}", names.join(", "))
}

/// Whether `s` is a name `table` knows (a field, a link, a variable): a
/// literal text equal to it is most likely a forgotten `{…}`.
fn is_name(app: &App, table: &str, s: &str) -> bool {
    resolve(app, table, s).is_ok() || app.vars.contains_key(s)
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
        let result = match declared(f)? {
            // A declared type guides the literals (the values of an enum).
            Some(ty) => self.check_as(&mut e, &ty, table).map(|_| ty),
            None => self.check(&mut e, table),
        };
        let (_, below) = self.stack.pop().unwrap();
        let ty = result?;
        if let Type::Relation(_) = ty {
            bail!("a computed field cannot be a link (use \"{{<link>.display}}\" for the label of a linked row)");
        }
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
            Leaf::Display | Leaf::User => Type::Text,
            Leaf::Link { target, .. } => Type::Relation(target),
            Leaf::Today => Type::Date,
            Leaf::Now => Type::Datetime,
            Leaf::Me => match &self.app.me_link {
                Some((t, _)) => Type::Relation(t.clone()),
                None => bail!("{}", ME_NEEDED),
            },
        })
    }

    /// Checks the default value of the stored field `f` of `table`: no
    /// field of the row (it does not exist yet), the field's type; a literal
    /// is also checked like a submitted value.
    pub fn default_value(&mut self, e: &mut Expr, table: &str, f: &Field) -> Result<()> {
        if let Some(r) = row_reference(e) {
            bail!("a default cannot read {r}: the row does not exist yet (use values and variables: today, now, me…)");
        }
        let ty = Type::of_field(f);
        if is_literal(e) {
            self.lit(e, &ty, table)?;
            let text = match &*e {
                Expr::Text(t) => t.clone(),
                Expr::Number(n) => number_text(*n),
                Expr::Bool(b) => b.to_string(),
                _ => String::new(),
            };
            crate::db::parse_value(f.kind, &text).map_err(|m| anyhow!("'{text}': {m}"))?;
            return Ok(());
        }
        self.check_as(e, &ty, table)
    }

    /// Checks a variable's value (no field: there is no row).
    pub fn variable(&mut self, e: &mut Expr, table: &str) -> Result<Type> {
        if let Some(r) = row_reference(e) {
            bail!("a variable cannot read {r}: there is no row (use values and other variables)");
        }
        self.check(e, table)
    }

    /// A literal text that is also a name is most likely a forgotten `{…}`.
    fn bare_word(&self, s: &str, table: &str) -> Result<()> {
        if is_name(self.app, table, s) {
            bail!("'{s}' is a literal text here; to read '{s}', write \"{{{s}}}\"");
        }
        Ok(())
    }

    /// Converts a literal to `ty`, refusing a bare word that is a name
    /// (unless it is a value of the expected enum).
    fn lit(&self, e: &mut Expr, ty: &Type, table: &str) -> Result<()> {
        if let Expr::Text(s) = &*e {
            let enum_value = matches!(ty, Type::Enum(v) if enum_values(v).contains(&s.as_str()));
            if !enum_value {
                self.bare_word(s, table)?;
            }
        }
        literal_as(e, ty)
    }

    /// Type of an expression on a row of `table`. Literals take the type of
    /// what they are compared or combined with, and are checked against it.
    pub fn check(&mut self, e: &mut Expr, table: &str) -> Result<Type> {
        match e {
            Expr::Null => bail!("'null' is only a test, for an empty value: {{ name: null }}"),
            Expr::Bool(_) => Ok(Type::Bool),
            Expr::Number(_) => Ok(Type::Number),
            Expr::Text(s) => {
                self.bare_word(s, table)?;
                Ok(Type::Text)
            }
            Expr::List(_) => bail!("a list of values is only a test: {{ name: [a, b] }}"),
            Expr::Ref(p) => {
                let p = p.clone();
                self.ref_type(table, &p)
            }
            Expr::Format(parts) => {
                for p in parts.iter_mut() {
                    if let Part::Expr(x) = p {
                        self.check(x, table)?;
                    }
                }
                Ok(Type::Text)
            }
            Expr::Agg(agg) => self.aggregate(agg, table),
            Expr::Call(op, args) => {
                // Name the tested name (`in the test of 'status'`); `and` adds nothing.
                let ctx = match (*op, args.first()) {
                    (
                        Op::Eq
                        | Op::Lt
                        | Op::Le
                        | Op::Gt
                        | Op::Ge
                        | Op::In
                        | Op::Empty
                        | Op::Contains
                        | Op::Starts
                        | Op::Ends,
                        Some(Expr::Ref(n)),
                    ) => Some(format!("in the test of '{n}'")),
                    (Op::And, _) => None,
                    (op, _) => Some(format!("in '{}'", op.name())),
                };
                let r = self.call(op, args, table);
                match ctx {
                    Some(c) => r.context(c),
                    None => r,
                }
            }
        }
    }

    /// Checks `e` against `ty`: a literal is converted to it, the branches
    /// of `if` are checked against it (so literal values fit an enum).
    fn check_as(&mut self, e: &mut Expr, ty: &Type, table: &str) -> Result<()> {
        if let Expr::Call(Op::If, args) = e {
            self.condition(&mut args[0], table).context("in 'if'")?;
            self.check_as(&mut args[1], ty, table).context("in 'then'")?;
            return self.check_as(&mut args[2], ty, table).context("in 'else'");
        }
        self.expect(e, ty, table)
    }

    fn aggregate(&mut self, agg: &mut Aggregate, table: &str) -> Result<Type> {
        let Some((child, _)) = self.app.reverse_link(table, &agg.of) else {
            let names = self.app.reverse_names(table);
            let hint = if names.is_empty() {
                format!("no link leads to '{table}'")
            } else {
                format!("the links that lead to '{table}' are, seen from it: {}", names.join(", "))
            };
            bail!("'{}' is not a link to the rows of '{table}' ({hint})", agg.of);
        };
        if let Some(w) = &mut agg.filter {
            self.condition(w, &child).context("in 'where'")?;
        }
        let Some(v) = &mut agg.value else { return Ok(Type::Number) };
        let ty = self.check(v, &child)?;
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

    /// Checks `e` against `ty`; a literal is converted to it (e.g. a text
    /// to a date) or refused.
    fn expect(&mut self, e: &mut Expr, ty: &Type, table: &str) -> Result<()> {
        if is_literal(e) {
            return self.lit(e, ty, table);
        }
        let got = self.check(e, table)?;
        if compatible(&got, ty) {
            Ok(())
        } else {
            bail!("expected {}, got {} ({})", ty.describe(), got.describe(), short(e))
        }
    }

    /// Two operands of the same type (a test, the branches of `if`): a
    /// literal takes the type of the other operand.
    fn same(&mut self, a: &mut Expr, b: &mut Expr, table: &str) -> Result<Type> {
        match (is_literal(a), is_literal(b)) {
            (false, true) => {
                let ta = self.check(a, table)?;
                self.lit(b, &ta, table)?;
                Ok(ta)
            }
            (true, false) => {
                let tb = self.check(b, table)?;
                self.lit(a, &tb, table)?;
                Ok(tb)
            }
            _ => {
                let ta = self.check(a, table)?;
                if is_literal(b) {
                    self.lit(b, &ta, table)?;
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
                let ta = if is_literal(&args[0]) && matches!(args[0], Expr::Text(_)) {
                    // A literal date (a text starting with a digit) first.
                    self.lit(&mut args[0], &Type::Date, table)?;
                    Type::Date
                } else {
                    self.check(&mut args[0], table)?
                };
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
                    bail!("the number of decimals must be a whole number, e.g. {{ round: [ratio, 2] }}");
                }
                Ok(Type::Number)
            }
            Op::Eq => {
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
                let t = self.check(&mut a[0], table)?;
                let Expr::List(items) = &mut b[0] else { unreachable!("built so") };
                for item in items {
                    if !is_literal(item) {
                        bail!("a list of values holds values, not \"{{…}}\"");
                    }
                    self.lit(item, &t, table)?;
                }
                Ok(Type::Bool)
            }
            Op::Empty => {
                self.check(&mut args[0], table)?;
                Ok(Type::Bool)
            }
            // A text (a choice by its value, a link by its label) and a text.
            Op::Contains | Op::Starts | Op::Ends => {
                let t = self.check(&mut args[0], table)?;
                if !matches!(t, Type::Text | Type::Url | Type::Enum(_) | Type::Relation(_)) {
                    bail!("searches texts, not {}", t.describe());
                }
                self.expect(&mut args[1], &Type::Text, table)?;
                Ok(Type::Bool)
            }
            Op::And | Op::Or | Op::Not => {
                for a in args.iter_mut() {
                    self.condition(a, table)?;
                }
                Ok(Type::Bool)
            }
            Op::If => {
                self.condition(&mut args[0], table)?;
                let (a, b) = args[1..].split_at_mut(1);
                self.same(&mut a[0], &mut b[0], table).context("'then' and 'else' must have the same type")
            }
            Op::Left | Op::Right => {
                self.check(&mut args[0], table)?;
                self.expect(&mut args[1], &Type::Number, table).context("the number of characters")?;
                if let Expr::Number(n) = args[1]
                    && n.fract() != 0.0
                {
                    bail!("the number of characters must be a whole number, e.g. {{ {}: [code, 3] }}", op.name());
                }
                Ok(Type::Text)
            }
            Op::Length => {
                self.check(&mut args[0], table)?;
                Ok(Type::Number)
            }
            Op::Before | Op::After => {
                self.check(&mut args[0], table)?;
                // A literal separator is any text, even one looking like a name.
                if !matches!(args[1], Expr::Text(_)) {
                    self.expect(&mut args[1], &Type::Text, table).context("the separator")?;
                }
                Ok(Type::Text)
            }
            Op::Hash => {
                self.check(&mut args[0], table)?;
                if args[2] != Expr::Null {
                    self.check(&mut args[2], table).context("in 'secret'")?;
                }
                Ok(Type::Text)
            }
            Op::Year | Op::Month | Op::Day => {
                if is_literal(&args[0]) {
                    self.lit(&mut args[0], &Type::Date, table)?;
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

/// A computed field's declared type: `type:` (with `values` for an enum).
fn declared(f: &Field) -> Result<Option<Type>> {
    Ok(match f.declared {
        None => None,
        Some(FieldType::Relation) => bail!("a computed field cannot be a link"),
        Some(FieldType::Enum) => {
            Some(Type::Enum(f.values.clone().ok_or_else(|| anyhow!("a computed enum needs its 'values'"))?))
        }
        Some(k) => Some(Type::of_kind(k)),
    })
}

/// The first reference to the row (a field, a link, an aggregate), if any.
fn row_reference(e: &Expr) -> Option<String> {
    match e {
        Expr::Ref(p) if !BUILTINS.iter().any(|(b, _)| p == b || p.starts_with(&format!("{b}."))) => {
            Some(format!("'{p}'"))
        }
        Expr::Format(parts) => parts.iter().find_map(|p| match p {
            Part::Expr(x) => row_reference(x),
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
        Expr::Ref(p) => p.clone(),
        Expr::Text(t) => format!("'{t}'"),
        Expr::Number(n) => number_text(*n),
        Expr::Bool(b) => b.to_string(),
        Expr::Null => "null".into(),
        Expr::Call(op, _) => format!("{{ {}: … }}", op.name()),
        Expr::Format(_) => "a text".into(),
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
        Expr::Null => bail!("'null' is only a test, for an empty value: {{ name: null }}"),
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

/// Generated SQL goes no deeper: labels of recursive tables (e.g.
/// `{parent.display}`) stop there. Computed fields are bounded at load, well
/// below (each one adds at most a few levels: a link, an aggregate).
const SQL_DEPTH: usize = 4 * MAX_DEPTH;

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
            Op::Lt => format!("({} < {})", sub(&a[0]), sub(&a[1])),
            Op::Le => format!("({} <= {})", sub(&a[0]), sub(&a[1])),
            Op::Gt => format!("({} > {})", sub(&a[0]), sub(&a[1])),
            Op::Ge => format!("({} >= {})", sub(&a[0]), sub(&a[1])),
            Op::In => format!("({} IN ({}))", sub(&a[0]), sub(&a[1])),
            Op::Empty => {
                let v = sub(&a[0]);
                format!("({v} IS NULL OR {v} = '')")
            }
            // Substrings of the lower-cased texts (no LIKE: no wildcard to escape).
            Op::Contains | Op::Starts | Op::Ends => {
                let fold = |e: &Expr| format!("firerow_fold({})", text_sql(app, e, table, depth, false));
                let (text, part) = (fold(&a[0]), fold(&a[1]));
                match op {
                    Op::Contains => format!("(instr({text}, {part}) > 0)"),
                    Op::Starts => format!("(substr({text}, 1, length({part})) = {part})"),
                    _ => format!("(length({part}) = 0 OR substr({text}, -length({part})) = {part})"),
                }
            }
            // In conditions, an empty value counts as false.
            Op::And => format!("({})", a.iter().map(cond).collect::<Vec<_>>().join(" AND ")),
            Op::Or => format!("({})", a.iter().map(cond).collect::<Vec<_>>().join(" OR ")),
            Op::Not => format!("(NOT {})", cond(&a[0])),
            Op::If => format!("(CASE WHEN {} THEN {} ELSE {} END)", cond(&a[0]), sub(&a[1]), sub(&a[2])),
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
            Op::Left | Op::Right | Op::Length | Op::Before | Op::After => {
                let f = match op {
                    Op::Left => "left",
                    Op::Right => "right",
                    Op::Length => "length",
                    Op::Before => "before",
                    _ => "after",
                };
                let mut args = vec![text_sql(app, &a[0], table, depth, false)];
                args.extend(a.get(1).map(|x| match op {
                    Op::Before | Op::After => text_sql(app, x, table, depth, false),
                    _ => sub(x),
                }));
                format!("firerow_{f}({})", args.join(", "))
            }
            Op::Hash => {
                let text = |e: &Expr| match e {
                    Expr::Null => "NULL".into(),
                    e => text_sql(app, e, table, depth, false),
                };
                format!("firerow_blake3({}, {}, {}, {})", text(&a[0]), sub(&a[1]), text(&a[2]), sub(&a[3]))
            }
            Op::DateDiff => format!("CAST(julianday({}) - julianday({}) AS INTEGER)", sub(&a[0]), sub(&a[1])),
            Op::DatetimeDiff => format!("(julianday({}) - julianday({}))", sub(&a[0]), sub(&a[1])),
        },
    }
}

/// The value of an expression as text (`url`: encoded for a URL): a link
/// shows the linked row's label, a condition yes / no.
fn text_sql(app: &App, e: &Expr, table: &str, depth: usize, url: bool) -> String {
    let text = match e {
        Expr::Text(t) => return quote(t),
        Expr::Ref(p) => ref_text(app, table, p, depth),
        e => format!("CAST({} AS TEXT)", sql(app, e, table, depth)),
    };
    if url { format!("firerow_urlencode({text})") } else { text }
}

/// SQL of a checked expression as the text shown for it (a link gives the
/// linked row's label, a condition yes / no).
pub fn text_value_sql(app: &App, e: &Expr, table: &str, depth: usize) -> String {
    text_sql(app, e, table, depth, false)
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
            Part::Expr(e) => format!("COALESCE({}, '')", text_sql(app, e, table, depth, url)),
        })
        .collect();
    // Empty parts are left out; NULL only when the whole text is empty.
    format!("NULLIF(({}), '')", items.join(" || "))
}

/// A name as text.
fn ref_text(app: &App, table: &str, path: &str, depth: usize) -> String {
    let leaf = resolve(app, table, path).map(|r| r.leaf);
    match leaf {
        Ok(Leaf::Me) => me_label(app, depth),
        // A link in a text shows the linked row's label.
        Ok(Leaf::Link { .. }) => ref_sql(app, table, &format!("{path}.display"), depth),
        Ok(Leaf::Field(_))
            if resolve(app, table, path).is_ok_and(|r| match &r.leaf {
                Leaf::Field(f) => app.tables[&r.table].fields[f].kind == FieldType::Bool,
                _ => false,
            }) =>
        {
            let v = ref_sql(app, table, path, depth);
            format!("(CASE {v} WHEN 1 THEN 'yes' WHEN 0 THEN 'no' END)")
        }
        _ => format!("CAST({} AS TEXT)", ref_sql(app, table, path, depth)),
    }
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
        Some((t, f)) => format!("(SELECT me.id FROM \"{}\" AS me WHERE me.\"{f}\" = ({USER_SQL}) LIMIT 1)", app.sql(t)),
        None => "NULL".into(),
    }
}

const USER_SQL: &str = "SELECT user FROM temp.firerow_session";

fn ref_sql(app: &App, table: &str, path: &str, depth: usize) -> String {
    let Ok(r) = resolve(app, table, path) else { return "NULL".into() };
    if depth >= SQL_DEPTH {
        return "NULL".into(); // e.g. {parent.display} in a recursive table: stop the chain
    }
    if r.from_me {
        // `me.team`: the rest of the path from the row of the logged-in user.
        let (me_table, _) = app.me_link.as_ref().unwrap();
        let (_, rest) = path.split_once('.').unwrap();
        let sub = alias(depth + 1);
        return format!(
            "(SELECT {} FROM \"{}\" AS {sub} WHERE {sub}.id = {})",
            ref_sql(app, me_table, rest, depth + 1),
            app.sql(me_table),
            me_sql(app)
        );
    }
    let me = alias(depth);
    if r.hops.is_empty() {
        return match r.leaf {
            Leaf::Field(f) => field_sql(app, table, &f, depth),
            Leaf::Id => format!("{me}.id"),
            Leaf::Display => label_sql(app, table, depth),
            Leaf::Link { col, .. } => format!("{me}.\"{col}\""),
            Leaf::Today => "date('now', 'localtime')".into(),
            Leaf::Now => "datetime('now', 'localtime')".into(),
            Leaf::User => format!("({USER_SQL})"),
            Leaf::Me => me_sql(app),
        };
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
    let Some((child, link)) = app.reverse_link(table, &agg.of) else { return "NULL".into() };
    let (me, sub) = (alias(depth), alias(depth + 1));
    let value = |e: &Option<Expr>| e.as_ref().map_or("NULL".into(), |e| sql(app, e, &child, depth + 1));
    let what = match agg.op {
        AggOp::Count => "COUNT(*)".to_string(),
        AggOp::Sum => format!("COALESCE(SUM({}), 0)", value(&agg.value)),
        AggOp::Mean => format!("AVG({})", value(&agg.value)),
        AggOp::Min => format!("MIN({})", value(&agg.value)),
        AggOp::Max => format!("MAX({})", value(&agg.value)),
    };
    let filter = match &agg.filter {
        Some(w) => format!(" AND COALESCE({}, 0)", sql(app, w, &child, depth + 1)),
        None => String::new(),
    };
    format!("(SELECT {what} FROM \"{}\" AS {sub} WHERE {sub}.\"{link}\" = {me}.id{filter})", app.sql(&child))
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
    if depth > SQL_DEPTH {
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
        e => text_sql(app, e, table, depth, false),
    };
    format!("COALESCE({text}, '')")
}

/// Parses and checks a condition on `table` (a view filter; also the API).
pub fn filter(app: &App, table: &str, v: &Yaml) -> Result<Expr> {
    let mut e = parse_cond(v)?;
    inline_vars(&mut e, &app.vars)?;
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
    fn r(n: &str) -> Expr {
        Expr::Ref(n.into())
    }
    fn calc(s: &str) -> Result<Expr> {
        match y(s) {
            Yaml::Mapping(m) => parse_calc(&m),
            _ => panic!("not a mapping"),
        }
    }

    #[test]
    fn values_and_texts() {
        assert_eq!(parse_value(&y("done")).unwrap(), Expr::Text("done".into()));
        assert_eq!(parse_value(&y("'{price}'")).unwrap(), r("price"));
        assert_eq!(parse_value(&y("'{site.city}'")).unwrap(), r("site.city"));
        assert_eq!(
            parse_value(&y("'{first} {last}'")).unwrap(),
            Expr::Format(vec![Part::Expr(r("first")), Part::Text(" ".into()), Part::Expr(r("last"))])
        );
        assert_eq!(parse_value(&y("'{{literal}} braces'")).unwrap(), Expr::Text("{literal} braces".into()));
        // A date shifted: a calculation, in a value or a test.
        assert_eq!(
            parse_value(&y("{ add: [today, 7] }")).unwrap(),
            Expr::Call(Op::Add, vec![r("today"), Expr::Number(7.0)])
        );
        assert_eq!(
            parse_cond(&y("{ due: { le: { add: ['{today}', horizon] } } }")).unwrap(),
            Expr::Call(Op::Le, vec![r("due"), Expr::Call(Op::Add, vec![r("today"), r("horizon")])])
        );
        assert!(matches!(parse_cond(&y("{ due: { add: [start, 7] } }")).unwrap(), Expr::Call(Op::Eq, _)));
        let e = format!("{:#}", parse_value(&y("'{today+7}'")).unwrap_err());
        assert!(e.contains("write a calculation, e.g. { add: [today, 7] }"), "{e}");
        // `{today}` without quotes is a YAML mapping: explained.
        let e = format!("{:#}", parse_cond(&y("{ due: { lt: {today} } }")).unwrap_err());
        assert!(e.contains("write \"{today}\" with quotes"), "{e}");
        assert!(parse_text("{a").is_err() && parse_text("a}").is_err() && parse_text("{a b}").is_err());
    }

    #[test]
    fn conditions() {
        let c = |s: &str| parse_cond(&y(s)).unwrap();
        let eq = |n: &str, v: Expr| Expr::Call(Op::Eq, vec![r(n), v]);
        assert_eq!(c("{ status: done }"), eq("status", Expr::Text("done".into())));
        assert_eq!(c("{ owner: '{me}' }"), eq("owner", r("me")));
        assert_eq!(c("{ a: null }"), Expr::Call(Op::Empty, vec![r("a")]));
        assert_eq!(c("{ due: { lt: '{today}' } }"), Expr::Call(Op::Lt, vec![r("due"), r("today")]));
        assert!(matches!(c("{ a: [1, 2] }"), Expr::Call(Op::In, _)));
        assert!(matches!(c("{ a: [1, null] }"), Expr::Call(Op::Or, _)));
        assert!(matches!(c("{ a: { not: x } }"), Expr::Call(Op::Or, _))); // or empty
        assert!(matches!(c("{ a: { not: null } }"), Expr::Call(Op::Not, _)));
        assert!(matches!(c("{ a: { ge: 1, le: 5 } }"), Expr::Call(Op::And, v) if v.len() == 2));
        assert!(matches!(c("{ a: 1, b: 2 }"), Expr::Call(Op::And, v) if v.len() == 2));
        assert!(matches!(c("{ or: [{ a: 1 }, { b: 2 }] }"), Expr::Call(Op::Or, v) if v.len() == 2));
        assert!(matches!(c("{ not: { a: 1 } }"), Expr::Call(Op::Not, _)));
        assert_eq!(c("{ a: { contains: x } }"), Expr::Call(Op::Contains, vec![r("a"), Expr::Text("x".into())]));
        assert!(
            matches!(c("{ a: { not: { starts: x } } }"), Expr::Call(Op::Not, v) if matches!(v[0], Expr::Call(Op::Starts, _)))
        );
        assert_eq!(c("{ assignee.team: x }"), eq("assignee.team", Expr::Text("x".into())));
        for (src, want) in [
            ("{ a: { eq: 1 } }", "unknown test 'eq'"),
            ("{ or: { a: 1 } }", "or: [{ … }"),
            ("done", "a condition is a mapping"),
            ("{ 'a b': 1 }", "is not a name"),
        ] {
            let e = format!("{:#}", parse_cond(&y(src)).unwrap_err());
            assert!(e.contains(want), "{src}: want '{want}' in: {e}");
        }
    }

    #[test]
    fn calculations() {
        assert_eq!(calc("{ div: [attendees, days] }").unwrap(), Expr::Call(Op::Div, vec![r("attendees"), r("days")]));
        assert_eq!(calc("{ add: [price, 2.5] }").unwrap(), Expr::Call(Op::Add, vec![r("price"), Expr::Number(2.5)]));
        assert_eq!(calc("{ sub: [deadline, 2027-01-31] }").unwrap().to_owned(), {
            Expr::Call(Op::Sub, vec![r("deadline"), Expr::Text("2027-01-31".into())])
        });
        assert_eq!(calc("{ year: birth }").unwrap(), Expr::Call(Op::Year, vec![r("birth")]));
        assert!(matches!(calc("{ if: { late: true }, then: late, else: ok }").unwrap(), Expr::Call(Op::If, _)));
        let cases = calc("{ cases: [{ when: { a: 1 }, then: x }, { when: { a: 2 }, then: y }], else: z }").unwrap();
        let Expr::Call(Op::If, args) = cases else { panic!() };
        assert!(matches!(&args[2], Expr::Call(Op::If, _))); // nested in order
        let Expr::Agg(a) = calc("{ sum: assigned.points, where: { status: done } }").unwrap() else { panic!() };
        assert_eq!(
            (a.op, a.of.as_str(), a.value, a.filter.is_some()),
            (AggOp::Sum, "assigned", Some(r("points")), true)
        );
        let Expr::Agg(a) = calc("{ count: assigned }").unwrap() else { panic!() };
        assert_eq!((a.of.as_str(), a.value), ("assigned", None));
        for (src, want) in [
            ("{ plus: [1, 2] }", "unknown key 'plus'"),
            ("{ add: [1] }", "at least 2 operands"),
            ("{ add: [a, b], sub: [a, b] }", "nest one in the other"),
            ("{ if: { a: 1 }, then: x }", "'if' needs 'else'"),
            ("{ div: [a, b], where: { a: 1 } }", "'where' does not go with 'div'"),
            ("{ sum: assigned }", "<link>.<field>"),
            ("{ count: assigned.points }", "write count: <link>"),
            ("{ add: [a, true] }", "an operand is a name"),
        ] {
            let e = format!("{:#}", calc(src).unwrap_err());
            assert!(e.contains(want), "{src}: want '{want}' in: {e}");
        }
    }
}

/// The expressions, checked against a schema and run on a real (in-memory)
/// database.
#[cfg(test)]
mod sql_tests {
    use std::collections::HashMap;

    use rusqlite::Connection;

    use crate::config::Config;
    use crate::db::{self, Filter};

    const YAML: &str = r#"
database: ":memory:"
variables:
  soon_days: 7
apps:
  t:
    me: member.login
    variables:
      horizon: { add: [soon_days, 23] }
    tables:
      member:
        display:
          if: { nick: null }
          then: "{name}"
          else: "{name} ({nick})"
        fields:
          name: string
          nick: string
          login: string
          team: string
          done_points: { sum: assigned.points, where: { status: done } }
          open: { count: assigned, where: { status: { not: done } } }
          mean_points: { mean: assigned.points, decimals: 1 }
          last_due: { max: assigned.due }
      issue:
        display: "{key} {title}"
        links:
          assignee: { to: member, reverse: assigned }
        fields:
          key: string
          title: string
          status: { type: enum, values: [todo, doing, done] }
          points: number
          due: date
          late: { when: { due: { lt: "{today}" }, status: { not: done } } }
          health:
            type: enum
            values: [late, soon, ok]
            cases:
              - { when: { late: true }, then: late }
              - { when: { due: { le: { add: [today, soon_days] } } }, then: soon }
            else: ok
          left: { sub: [due, today] }
          week_before: { sub: [due, 7] }
          size: { if: { points: null }, then: 0, else: "{points}" }
          parity: { mod: [{ if: { points: null }, then: 0, else: "{points}" }, 2] }
          third: { round: [{ div: [points, 3] }, 2] }
          who: { value: "{assignee} / {assignee.nick}" }
          mine: { when: { assignee: "{me}" } }
          my_team: { when: { assignee.team: "{me.team}" } }
          by: { value: "{user}" }
          link: { type: url, value: "https://x.example/?q={title}" }
          due_year: { year: due }
          due_month: { month: due }
          due_day: { day: due }
          in_horizon: { when: { due: { le: { add: [today, horizon] } } } }
      note:
        links:
          by: { to: member, reverse: notes, default: "{me}" }
        fields:
          text: { type: string, default: "(none)" }
          status: { type: enum, values: [todo, done], default: todo }
          due: { type: date, default: { add: [today, 14] } }
          at: { type: datetime, default: "{now}" }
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
        let member = |name: &str, nick: &str, login: &str| {
            db::insert(
                &conn,
                a,
                "member",
                None,
                &form(&[("name", name), ("nick", nick), ("login", login), ("team", "core")]),
            )
            .unwrap()
            .to_string()
        };
        let (ann, bob) = (member("Ann", "", "ann"), member("Bob", "bb", "bob"));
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
        issue("A-4", "todo", "", &day(60), &bob); // ok, no points

        let is = rows(&conn, &cfg, "issue", None);
        let col = |i: usize, f: &str| is[i][f].clone();
        assert_eq!([col(0, "late"), col(1, "late"), col(2, "late")], ["1", "0", "0"]);
        assert_eq!([col(0, "health"), col(1, "health"), col(3, "health")], ["late", "soon", "ok"]);
        assert_eq!(a.tables["issue"].fields["health"].kind, crate::config::FieldType::Enum);
        assert_eq!([col(0, "left"), col(1, "left")], ["-2", "3"]); // date - date: days
        assert_eq!(col(1, "week_before"), day(-4)); // date - number: a date
        assert_eq!([col(3, "size"), col(1, "parity"), col(0, "third")], ["0", "1", "1"]);
        assert_eq!(col(1, "third"), "1.67");
        // A link in a text shows the label; a missing part stays empty.
        assert_eq!([col(0, "who"), col(2, "who")], ["Ann / ", "Bob (bb) / bb"]);
        assert_eq!(col(0, "label"), "A-1 T");
        assert_eq!(col(0, "link"), "https://x.example/?q=T");
        let due = chrono::NaiveDate::parse_from_str(&day(-2), "%Y-%m-%d").unwrap();
        use chrono::Datelike;
        assert_eq!(
            [col(0, "due_year"), col(0, "due_month"), col(0, "due_day")],
            [due.year().to_string(), due.month().to_string(), due.day().to_string()]
        );
        // A variable computed from another one: horizon = 7 + 23 days.
        assert_eq!([col(1, "in_horizon"), col(3, "in_horizon")], ["1", "0"]);

        let ms = rows(&conn, &cfg, "member", None);
        assert_eq!([ms[0]["label"].as_str(), ms[1]["label"].as_str()], ["Ann", "Bob (bb)"]); // display: an `if`
        assert_eq!([ms[0]["done_points"].as_str(), ms[1]["done_points"].as_str()], ["0", "8"]); // sum … where
        assert_eq!([ms[0]["open"].as_str(), ms[1]["open"].as_str()], ["2", "1"]); // count … where
        assert_eq!([ms[0]["mean_points"].as_str(), ms[1]["mean_points"].as_str()], ["4", "8"]); // empty skipped
        assert_eq!(ms[1]["last_due"], day(60));

        // Filters.
        let keys = |f: &str| rows(&conn, &cfg, "issue", Some(f)).iter().map(|r| r["key"].clone()).collect::<Vec<_>>();
        assert_eq!(keys("{ late: true }"), ["A-1"]);
        assert_eq!(keys("{ late: Yes }"), ["A-1"]);
        assert_eq!(keys("{ due: { gt: '{today}' } }"), ["A-2", "A-4"]);
        assert_eq!(keys("{ or: [{ points: null }, { status: done }] }"), ["A-3", "A-4"]);
        assert_eq!(keys("{ status: { not: [todo, done] } }"), ["A-1"]);
        assert_eq!(keys("{ health: soon }"), ["A-2", "A-3"]); // A-3 is done, so not late
        assert_eq!(keys("{ assignee.nick: bb }"), ["A-3", "A-4"]);
        assert_eq!(keys("{ points: { ge: 3, le: 5 } }"), ["A-1", "A-2"]);
        let names =
            |f: &str| rows(&conn, &cfg, "member", Some(f)).iter().map(|r| r["name"].clone()).collect::<Vec<_>>();
        assert_eq!(names("{ open: 1 }"), ["Bob"]);

        // Empty values: a test with an empty side is false, its `not` true.
        db::insert(&conn, a, "issue", None, &form(&[("key", "A-5")])).unwrap();
        assert!(!keys("{ status: done }").contains(&"A-5".to_string()));
        assert!(keys("{ not: { status: done } }").contains(&"A-5".to_string()));
        assert!(keys("{ status: { not: done } }").contains(&"A-5".to_string()));
        assert_eq!(rows(&conn, &cfg, "issue", Some("{ key: A-5 }"))[0]["label"], "A-5 ");

        // {me}, {me.team}, {user}: from the connection's user.
        db::set_user(&conn, Some("bob")).unwrap();
        assert_eq!(keys("{ assignee: '{me}' }"), ["A-3", "A-4"]);
        let is = rows(&conn, &cfg, "issue", None);
        assert_eq!([is[2]["mine"].as_str(), is[0]["mine"].as_str(), is[0]["my_team"].as_str()], ["1", "0", "1"]);
        assert_eq!(is[0]["by"], "bob");
        db::set_user(&conn, Some("nobody")).unwrap();
        assert!(keys("{ assignee: '{me}' }").is_empty());
        db::set_user(&conn, None).unwrap();
        assert!(keys("{ assignee: '{me}' }").is_empty());
    }

    #[test]
    fn text_tests() {
        let (conn, cfg) = setup();
        let a = &cfg.apps["t"];
        let ann = db::insert(&conn, a, "member", None, &form(&[("name", "Ann Élise"), ("login", "ann")])).unwrap();
        let ann = ann.to_string();
        for (key, title, status) in
            [("SHOP-1", "Vélo électrique", "todo"), ("SHOP-2", "Pièces VÉLO", "done"), ("MOB-3", "Login", "")]
        {
            let mut f = form(&[("key", key), ("title", title), ("assignee", &ann)]);
            if !status.is_empty() {
                f.insert("status".into(), status.into());
            }
            db::insert(&conn, a, "issue", None, &f).unwrap();
        }
        let keys = |f: &str| rows(&conn, &cfg, "issue", Some(f)).iter().map(|r| r["key"].clone()).collect::<Vec<_>>();
        // Any case, any alphabet; a substring, the start, the end.
        assert_eq!(keys("{ title: { contains: vélo } }"), ["SHOP-1", "SHOP-2"]);
        assert_eq!(keys("{ title: { contains: VÉLO } }"), ["SHOP-1", "SHOP-2"]);
        assert_eq!(keys("{ key: { starts: shop- } }"), ["SHOP-1", "SHOP-2"]);
        assert_eq!(keys("{ title: { ends: vélo } }"), ["SHOP-2"]);
        assert_eq!(keys("{ title: { contains: '%' } }"), Vec::<String>::new()); // no wildcard
        // A link by its label, a choice by its value, `not` (empty values too).
        assert_eq!(keys("{ assignee: { contains: élise } }").len(), 3);
        assert_eq!(keys("{ status: { starts: d } }"), ["SHOP-2"]);
        assert_eq!(keys("{ status: { not: { contains: do } } }"), ["MOB-3"]);
        assert_eq!(keys("{ title: { not: { contains: vélo } } }"), ["MOB-3"]);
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
    }

    /// The same config, with `table` holding `fields` (YAML lines) and the
    /// filter `filter` on issues.
    fn load(extra_issue_fields: &str, filter: &str) -> Result<Config, String> {
        let mut yaml = YAML.replace(
            "          in_horizon: { when: { due: { le: { add: [today, horizon] } } } }\n",
            &format!(
                "          in_horizon: {{ when: {{ due: {{ le: {{ add: [today, horizon] }} }} }} }}\n{extra_issue_fields}"
            ),
        );
        if !filter.is_empty() {
            yaml += &format!("    views:\n      v: {{ type: list, table: issue, filter: {filter} }}\n");
        }
        let mut cfg: Config = serde_yaml::from_str(&yaml).map_err(|e| e.to_string())?;
        cfg.finish_load().map(|_| cfg).map_err(|e| format!("{e:#}"))
    }

    #[test]
    fn mistakes_are_explained() {
        assert!(load("", "{ due: { lt: 2026-12-01 } }").is_ok());
        assert!(load("", "{ assignee: 3 }").is_ok()); // a link compares with an id
        assert!(load("", "{ points: '5' }").is_ok()); // a text that is a number
        assert!(load("", "{ status: done }").is_ok());
        for (fields, filter, want) in [
            ("", "{ due: { lt: 2026-13-01 } }", "not a date"),
            ("", "{ status: dnoe }", "not one of the values (todo, doing, done)"),
            ("          h: { hash: key, bytes: 4 }\n", "", "'key' is a literal text here"),
            ("          h: { hash: \"{key}\", bytes: 40 }\n", "", "'bytes' is a whole number from 1 to 32"),
            ("          h: { hash: \"{key}\", secret: x }\n", "", "'secret' needs a 'context'"),
            ("          h: { hash: \"{key}\", context: { add: [1, 2] } }\n", "", "'context' is a fixed text"),
            ("          h: { hash: \"{key}\", where: { status: done } }\n", "", "'where' does not go with 'hash'"),
            ("          h: { hash: \"{nope}\" }\n", "", "nope"),
            ("          h: { left: [key, 2.5] }\n", "", "must be a whole number"),
            ("          h: { left: [key] }\n", "", "takes 2 operands"),
            ("          h: { right: [key, title] }\n", "", "the number of characters"),
            ("          h: { type: url, value: \"https://x.example/{key}\", text: \"{nope}\" }\n", "", "text"),
            ("          h: { type: string, text: \"{key}\" }\n", "", "for a url field only"),
            ("          h: { value: \"{key}\", text: Key }\n", "", "for a url field only"),
            ("", "{ assignee: ann }", "not an id of 'member'"),
            ("", "{ status: { lt: todo } }", "cannot order"),
            ("", "{ due: '{points}' }", "cannot combine a date (due) with a number (points)"),
            ("", "{ nope: 1 }", "unknown name 'nope' in table 'issue'"),
            ("", "{ assignee.nope: 1 }", "unknown name 'nope' in table 'member'"),
            ("", "{ title.x: 1 }", "'title' is not a link of 'issue'"),
            ("", "{ points: NaN }", "is not a number"),
            ("", "{ late: maybe }", "write true or false"),
            ("", "{ points: { contains: 3 } }", "searches texts, not a number"),
            ("", "{ title: { contains: key } }", "write \"{key}\""),
            ("", "{ title: { has: x } }", "unknown test 'has'"),
            // A bare word that is a name: most likely a forgotten {…}.
            ("", "{ title: key }", "'key' is a literal text here; to read 'key', write \"{key}\""),
            ("          c: { value: assignee.nick }\n", "", "write \"{assignee.nick}\""),
            ("          c: { value: title }\n", "", "write \"{title}\""),
            ("          c: { add: [title, 1] }\n", "", "takes numbers, or a date"),
            ("          c: { sum: assigned.points }\n", "", "'assigned' is not a link to the rows of 'issue'"),
            ("          c: { value: '{assignee.assigned}' }\n", "", "leads to several rows"),
            ("          c: { value: '{me}' }\n", "", "cannot be a link"),
            ("          c: { type: date, add: [points, 1] }\n", "", "expected a date, got a number"),
            (
                "          c: { type: enum, values: [a, b], if: { late: true }, then: a, else: z }\n",
                "",
                "'z' is not one of",
            ),
            ("          c: { value: '{c}' }\n", "", "cycle"),
            ("          c: { default: 1, value: x }\n", "", "a computed field has no default"),
            ("          d2: { type: date, default: '{due}' }\n", "", "a default cannot read 'due'"),
        ] {
            let e = load(fields, filter).err().unwrap_or_else(|| panic!("expected an error: {fields} {filter}"));
            assert!(e.contains(want), "{fields} {filter}: want '{want}' in: {e}");
        }
    }

    #[test]
    fn chains_are_bounded() {
        let chain = |n: usize| -> Result<(), String> {
            let mut y = String::from(
                "database: x\napps:\n  t:\n    tables:\n      p:\n        fields:\n          f0: number\n",
            );
            for i in 1..=n {
                y += &format!("          f{i}: {{ add: [f{}, 1] }}\n", i - 1);
            }
            let mut cfg: Config = serde_yaml::from_str(&y).unwrap();
            cfg.finish_load().map_err(|e| format!("{e:#}"))
        };
        assert!(chain(crate::config::MAX_DEPTH).is_ok());
        assert!(chain(crate::config::MAX_DEPTH + 1).unwrap_err().contains("too deeply"));
    }

    #[test]
    fn variables() {
        let with = |vars: &str| -> Result<Config, String> {
            let yaml = format!(
                "database: x\nvariables:\n{vars}\napps:\n  a:\n    tables:\n      t: {{ fields: {{ x: number }} }}\n"
            );
            let mut cfg: Config = serde_yaml::from_str(&yaml).map_err(|e| e.to_string())?;
            cfg.finish_load().map(|_| cfg).map_err(|e| format!("{e:#}"))
        };
        let cfg = with("  a: 1\n  b: { add: [a, 2] }\n  c: { add: [today, b] }").unwrap();
        assert_eq!(
            cfg.apps["a"].vars["b"],
            super::Expr::Call(super::Op::Add, vec![super::Expr::Number(1.0), super::Expr::Number(2.0)])
        );
        for (vars, want) in [
            ("  today: 1", "'today' is a built-in variable"),
            ("  x: 1", "table 't' has a field or link with this name"),
            ("  a: '{b}'\n  b: '{a}'", "cycle"),
            ("  a: '{x}'", "a variable cannot read 'x'"),
        ] {
            let e = with(vars).err().unwrap_or_else(|| panic!("expected an error: {vars}"));
            assert!(e.contains(want), "{vars}: want '{want}' in: {e}");
        }
    }
}
