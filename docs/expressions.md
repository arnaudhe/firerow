# Expressions

Computed fields, row labels (`display`), view filters and default values
are **expressions**. This page explains how they are written, how they are
checked and computed, and what each keyword does.

- [Overview](#overview)
- [How expressions are computed](#how-expressions-are-computed)
- [Writing an expression](#writing-an-expression): [nodes](#nodes), [references](#references), [literals](#literals)
- [Types](#types)
- [Empty values](#empty-values)
- [Keywords](#keywords)
  - Numbers: [`add` `sub` `mul`](#add-sub-mul) · [`div`](#div) · [`mod`](#mod) · [`round`](#round)
  - Dates: [date arithmetic](#date-arithmetic) · [`year` `month` `day`](#year-month-day)
  - Comparisons: [`eq` `ne`](#eq-ne) · [`lt` `le` `gt` `ge`](#lt-le-gt-ge) · [`in`](#in) · [`empty`](#empty)
  - Logic: [`and` `or`](#and-or) · [`not`](#not) · [`if`](#if) · [`coalesce`](#coalesce)
  - Text: [`concat`](#concat) · [`format`](#format)
  - Linked rows: [`count`](#count) · [`sum` `mean`](#sum-mean) · [`min` `max`](#min-max)
- [Where expressions are used](#where-expressions-are-used): [computed fields](#computed-fields) · [labels](#labels) · [filters](#filters) · [defaults](#defaults)
- [Shorthands](#shorthands)
- [Errors](#errors)

## Overview

```yaml
issue:
  display: { format: "{project.key}-{number} {title}" }
  fields:
    title: string
    due: date
    status: { type: enum, values: [todo, doing, done], default: todo }
    late:   { compute: { and: [{ lt: [$due, $today] }, { ne: [$status, done] }] } }
    health: { compute: { if: [$late, late, { if: [{ le: [$due, { add: [$today, 7] }] }, soon, ok] }] } }
```

An expression is a tree written in YAML: each node is a mapping with one key,
the **keyword** (`and`, `lt`, `if`…), whose value holds the **arguments**. A
string starting with `$` is a **reference**, read when the expression is
computed (`$due`, `$today`); anything else is a **literal** (`done`, `7`).

## How expressions are computed

Expressions go through three steps:

1. **Parsing**, when the config is loaded: the YAML becomes a tree; unknown
   keywords and wrong numbers of arguments are reported here.
2. **Type checking**, also at load: every reference is resolved against the
   schema, every node gets a type, and literals are converted to the type
   they are compared or combined with. Computed fields that use each other
   are checked in dependency order; cycles are refused, and so are chains of
   more than **5** computed fields. A config with an error does not start.
3. **Translation into SQL**, at each query: the tree becomes one SQL
   expression, evaluated by SQLite with the rest of the query.

Since computed fields are SQL, they can be **sorted, filtered and grouped**
like stored fields, and they are never stale: they are computed when read,
from the current data. They are not stored, and not shown in forms.

Some consequences of the SQL translation:

- Each link followed (`$parent.name`) and each aggregate (`count`, `sum`…)
  is a subquery, run for each row shown. Links and parents are indexed, so
  this is fast for the tables of a typical app; aggregates over very large
  tables cost more.
- `$today` and `$now` are the server's local date and time, read by SQLite
  at query time.
- `$me` is resolved from the user of the current request: each request tells
  the database connection who it runs for before querying.
- Labels can refer to linked labels (`{parent.display}`), including in a
  recursive table; the chain stops after 10 levels.

## Writing an expression

### Nodes

A node is a mapping with a **single key**. Its arguments are a list, or a
single value when there is only one:

```yaml
{ div: [$attendees, $days] }      # two arguments
{ not: $late }                    # one argument
{ not: [$late] }                  # the same
{ if: [$late, late, ok] }         # three arguments
```

Nodes nest freely. YAML's block style works too, which helps for long
expressions:

```yaml
health:
  compute:
    if:
      - $late
      - late
      - if: [{ le: [$due, { add: [$today, 7] }] }, soon, ok]
```

### References

| reference | value |
|---|---|
| `$field` | a field of the row: stored, or computed |
| `$id` | the row's id (a number) |
| `$display` | the row's label |
| `$link.field` | a field of a linked row |
| `$link` | the linked row itself |
| `$today` | the current date (`YYYY-MM-DD`) |
| `$now` | the current date and time (`YYYY-MM-DD HH:MM:SS`) |
| `$me` | the row of the logged-in user (see [`$me`](#me)) |

**Links.** A link is a stored relation field (`$project.key`), `parent` for the
parent row (`$parent.name`), or the parent table's name (`$site.city`, unless
a field has that name). Links chain, up to 5: `$parent.parent.name` is the
grandparent's name, `$sprint.project.lead.name` follows three relations. The
last part may be a field (computed ones included), `id`, `display` (the linked
row's label) or another link.

**A link alone** (`$parent`, `$project`) is the linked row: in a comparison it
is its id (`{ eq: [$assignee, $me] }`, `{ eq: [$project, 3] }`); in a text it
shows the row's label (`{ concat: [$project, ": ", $title] }`).

<a id="me"></a>**`$me`** is the row of the logged-in user. The app says which
table holds the users and which text field holds their account name:

```yaml
apps:
  tracker:
    me: member.login        # the row of `member` whose `login` is the account name
```

Without `me:`, an expression using `$me` stops the startup with an explanation.
`$me` is empty when nobody is logged in, when the account has no matching row,
or for work not done for a user (loading the seed, saving forms). Through the
API, it is the token's user.

**Reserved names.** Fields cannot be called `parent`, `display`, `today`, `now`
or `me` (nor `id`, `parent_id`): `$parent` or `$today` would be ambiguous. The
config is refused with the reason.

### Literals

| literal | written | notes |
|---|---|---|
| number | `7`, `2.5`, `-1` | |
| text | `done`, `"in progress"`, `'it''s'` | quote it when YAML would read something else (`"true"`, `"12"`, `"a: b"`) |
| condition | `true`, `false` | also `yes`, `no` (any case) where a condition is expected |
| `$` itself | `"$$5"` | `$$` stands for a literal `$` |
| `null` | `null` | only as a value in the [filter shorthand](#filters) |
| list | `[todo, doing]` | only as the second argument of [`in`](#in) |

A literal has no fixed type: it takes the type of what it meets (see
[Types](#types)). `2026-12-01` is a text, until it is compared with a date.

## Types

| type | from | as text |
|---|---|---|
| number | `number` fields, counts, arithmetic, `$id` | `12`, `2.5` |
| text | `string` fields, `concat`, `format`, labels | itself |
| url | `url` fields, `type: url` computed texts | itself (shown as a link) |
| date | `date` fields, `$today`, date arithmetic | `2026-12-01` |
| datetime | `datetime` fields, `$now` | `2026-12-01 14:30:00` |
| condition | comparisons, `and` `or` `not` `empty`, `bool` fields | `yes` / `no` (for `bool` fields) |
| choice | `enum` fields | the value (`in_progress`) |
| link | relation fields, `$parent`, `$me` | the linked row's label |

Types are **checked when the config is loaded**, with these rules:

1. **Fields are never converted.** A text field does not compare with a number
   field (`{ eq: [$title, $points] }` is refused).
2. **Literals take the type of the other side**, and are checked against it:
   - against a number: `5` or `"5"` (not `"five"`);
   - against a date: `2026-12-01` (a real date: `2026-02-30` is refused);
   - against a datetime: `2026-12-01 14:30`, `2026-12-01T14:30` or a date
     (midnight);
   - against a choice: one of its values (`{ eq: [$status, dnoe] }` is refused,
     with the list of values);
   - against a link: a row id (`{ eq: [$project, 3] }`);
   - against a condition: `true` / `false`, `yes` / `no` (any case), `1` / `0`;
   - against a text: anything (`7` becomes `"7"`).
3. **A text and a url combine** (the result is a text), and a link compares
   with a number (its id).
4. **Two choices combine** only when they have the same values (a lookup of a
   choice keeps its values).
5. `concat` and `format` are the only implicit conversion: everything becomes
   text.

## Empty values

A field can be empty (nothing entered, no linked row, a lookup through an
empty link). Expressions follow SQL's rules, with a few choices:

- **Empty propagates**: `{ add: [$a, 1] }` is empty when `$a` is;
  `{ div: [$a, 0] }` is empty too (no error).
- **A comparison with an empty value is empty**, and **an empty condition
  counts as false**: in a filter, `{ ne: [$status, done] }` leaves out rows
  without a status; `if` takes its *else* branch; `and`, `or` and `not` treat
  it as false (`{ not: { lt: [$due, $today] } }` keeps rows without a due
  date).
- **Texts skip empty parts**: `{ format: "{name} ({city})" }` gives
  `Hangar ()` without a city; a text whose parts are all empty is empty.
- **Aggregates**: over no rows, `count` and `sum` give `0`; `mean`, `min` and
  `max` are empty. Empty values are skipped by `sum`, `mean`, `min` and `max`.
- To test emptiness, use [`empty`](#empty); to replace an empty value, use
  [`coalesce`](#coalesce).

## Keywords

Each keyword below gives its arguments, its result and its behavior.

### Numbers

#### `add` `sub` `mul`

```yaml
{ add: [$price, $tax, 2] }        # 2 arguments or more
{ sub: [$total, $paid] }          # exactly 2
{ mul: [$price, $quantity] }      # 2 arguments or more
```

Addition, subtraction and multiplication of numbers. Every argument must be a
number (or a literal that is one). `add` and `sub` also work on dates, see
[date arithmetic](#date-arithmetic).

#### `div`

```yaml
{ div: [$attendees, $days] }
```

Division, always decimal (`7 / 2` is `3.5`). Dividing by zero, or by an empty
value, gives an empty result. Use [`round`](#round), or `decimals` on a
computed field, to limit the decimals.

#### `mod`

```yaml
{ mod: [$number, 2] }             # 0 for even numbers, 1 for odd ones
```

Remainder of a whole division. Both numbers are taken as whole numbers
(`{ mod: [7, 2.9] }` is `1`), and the result has the sign of the first one.
`mod` by zero is empty.

#### `round`

```yaml
{ round: $ratio }                 # to a whole number
{ round: [$ratio, 2] }            # to 2 decimals
```

Rounds a number. The number of decimals, when given, must be a whole literal
number (not a field).

### Dates

#### Date arithmetic

```yaml
{ add: [$due, 7] }                # a date: one week after the due date
{ add: [$today, 7, $delay] }      # several numbers of days add up
{ sub: [$due, 7] }                # a date: one week before
{ sub: [$due, $today] }           # a number: days until the due date (negative when past)
{ sub: [$end_at, $start_at] }     # datetimes: a number of days, with decimals
```

`add` and `sub` take a date (or a datetime) as their **first** argument:

- date + numbers, date − number: a **date** (the numbers are days; datetimes
  keep their time);
- date − date: a **number** of days. For dates it is a whole number; for
  datetimes it has decimals (`0.5` is twelve hours).

The literal in `{ sub: [$due, 2026-01-01] }` is read as a date, so the result
is a number of days.

#### `year` `month` `day`

```yaml
{ year: $birth }                                  # 1988
{ eq: [{ month: $due }, { month: $today }] }      # due this month (any year)
{ sub: [{ year: $today }, { year: $birth }] }     # an age, in calendar years
```

The year, month (1 to 12) or day of the month (1 to 31) of a date or a
datetime, as a number. Empty for an empty date.

### Comparisons

All comparisons give a **condition** (true / false), or empty when a side is
empty, which counts as false.

#### `eq` `ne`

```yaml
{ eq: [$status, done] }           # equal
{ ne: [$status, done] }           # different
{ eq: [$assignee, $me] }          # a link and the logged-in user's row
{ eq: [$project, 3] }             # a link and a row id
{ eq: [$late, true] }             # a condition
```

Equal and not equal. Both sides must have the same type (a literal adapts to
the other side). They work with every type. With an empty side, the result
is empty: `{ ne: [$status, done] }` does not keep rows without a status; write
`{ or: [{ empty: $status }, { ne: [$status, done] }] }` for that (the filter
shorthand `{ status: { not: done } }` does it for you).

#### `lt` `le` `gt` `ge`

```yaml
{ lt: [$due, $today] }            # less than: before today
{ le: [$points, 3] }              # less than or equal
{ gt: [$attendees, 1000] }        # greater than
{ ge: [$name, M] }                # greater than or equal: from "M" on
```

Order comparisons, for numbers, dates, datetimes and texts. Texts compare
character by character, upper case before lower case (`B` comes before `a`).
Choices, links and conditions have no order: comparing them is refused.

#### `in`

```yaml
{ in: [$status, [todo, doing]] }
{ in: [$priority, [1, 2]] }
```

Whether a value is one of a list. The first argument is the tested value (a
field, an expression); the second is a list of **literals**, each checked
against the type of the first (`{ in: [$status, [todo, dnoe]] }` is refused).

#### `empty`

```yaml
{ empty: $assignee }              # no assignee
{ not: { empty: $birth } }        # born: a birth date is known
```

Whether a value is empty (nothing, or an empty text). `empty` itself is never
empty: it is true or false. Its argument cannot be a literal.

### Logic

#### `and` `or`

```yaml
{ and: [{ lt: [$due, $today] }, { ne: [$status, done] }] }
{ or: [{ empty: $assignee }, { empty: $priority }, $blocked] }
```

`and` is true when all its conditions are; `or` when at least one is. They take
two conditions or more. An empty condition counts as false.

#### `not`

```yaml
{ not: $late }
{ not: { in: [$status, [done, cancelled]] } }
```

The opposite of a condition. An empty condition counts as false, so its `not`
is true.

#### `if`

```yaml
{ if: [$late, late, ok] }                                # a text
{ if: [{ gt: [$stock, 0] }, $price, 0] }                  # a number
{ if: [{ empty: $nick }, $name, { format: "{name} ({nick})" }] }
```

`if: [condition, then, else]`: *then* when the condition is true, *else*
otherwise (also when the condition is empty). Both branches must have the
same type; a literal branch takes the type of the other. Nest `if`s for more
than two cases. With two literal branches, the result is a text (or a
number): `{ if: [$late, late, ok] }` is not a choice, even when a choice field
has the values `late` and `ok`.

#### `coalesce`

```yaml
{ coalesce: [$days, 1] }                          # 1 when no number of days is given
{ coalesce: [$nick, $first_name, $email] }        # the first one that is filled
```

The first argument that is not empty (empty when they all are). Two arguments
or more, of the same type: the type of the first argument that is not a
literal; the other arguments must match it (literals adapt).

### Text

#### `concat`

```yaml
{ concat: [$project.key, "-", $number] }          # "SHOP-12"
{ concat: [$assignee, " (", $status, ")"] }       # a link shows the row's label
```

Joins its arguments (one or more) into a text. Every argument is converted:
numbers as written (`2.5`; decimal results may show `.0`), dates as
`YYYY-MM-DD`, choices as their value, links as the linked row's label, `bool`
fields as `yes` / `no`. Empty arguments are skipped; when everything is empty,
the result is empty.

#### `format`

```yaml
{ format: "{first_name} {last_name}" }
{ format: "{project.key}-{number} · {parent.display}" }
```

A text template: literal text with `{reference}` parts, where a reference is
written like after a `$` (`{parent.name}`, `{id}`, `{display}`). Parts are
converted like in [`concat`](#concat), and empty parts are left empty. It is
the same as a `concat`, easier to read for texts.

In a computed field of `type: url`, the parts are URL-encoded and the spaces
of the literal text become `%20`, so the result is a valid link:

```yaml
map: { type: url, compute: "https://www.openstreetmap.org/search?query={name} {city}" }
```

### Linked rows

The aggregates compute over the rows **linked to this one**: its children, or
the rows of another table whose relation points to it.

The linked table is named like a step of a view path: `event` when `event`
is a child table or has a single relation to this table, `event.year` to name
the relation when there are several. In `value` and `where`, `$` refers to
the **linked row** (the current row cannot be read there).

#### `count`

```yaml
{ count: event }                                                # number of events
{ count: issue.assignee }                                       # issues assigned to this member
{ count: { of: enfant, where: { empty: $naissance } } }         # children not born yet
```

The number of linked rows, optionally only those matching `where`. Never empty
(`0` when there are none).

#### `sum` `mean`

```yaml
{ sum: event.attendees }                                        # short form: <table>.<field>
{ sum: event.year.attendees }                                   # through the `year` relation
{ sum: { of: issue.assignee, value: $points, where: { eq: [$status, done] } } }
{ mean: { of: review, value: $stars } }
```

The sum or the average of a number over the linked rows. The short form names
the table (and relation) then the field; the long form takes `of`, `value`
(any number expression on the linked row) and an optional `where`. Empty
values are skipped. Over no rows, `sum` is `0` and `mean` is empty.

#### `min` `max`

```yaml
{ max: issue.assignee.due }                                     # the latest due date
{ min: { of: bid, value: $amount, where: { eq: [$valid, true] } } }
```

The smallest or largest value over the linked rows: numbers, dates,
datetimes or texts (alphabetical). Empty values are skipped; empty when there
are no values.

## Where expressions are used

### Computed fields

```yaml
fields:
  per_day: { compute: { div: [$attendees, $days] }, decimals: 0 }
  late:    { compute: { lt: [$due, $today] } }
  map:     { type: url, compute: "https://maps.example/?q={city}" }
```

`compute` takes any expression whose type is not a link (show a linked row's
label with `$link.display`). The field's type is the expression's type:

- a condition makes a **`bool`** field, shown `Yes` / `No` (`true` / `false`
  in the API);
- a choice keeps its values and badges (a lookup of an `enum`);
- `type:` is optional; when given, it must match the expression, except that
  `type: url` turns a text into a link and `type: string` a url into a text;
- `decimals` rounds a number.

Computed fields can use each other (`$per_day` in another field), as long as
there is no cycle and no chain of more than 5.

### Labels

```yaml
display: "{title} | {parent.display}"
display: { if: [{ empty: $nick }, $name, { format: "{name} ({nick})" }] }
```

`display` takes a template (a text: the same as `format`) or any expression,
converted to text. It cannot use `$display` itself. Without `display`, the
label is the first field.

### Filters

```yaml
views:
  late:    { type: list, table: issue, filter: $late }
  mine:    { type: board, table: issue, column: status, filter: { eq: [$assignee, $me] } }
  triage:  { type: list, table: issue, filter: { or: [{ empty: $assignee }, { empty: $priority }] } }
```

A view `filter` is a **condition** on the rows of its table (rows where it is
empty are left out). It is checked at load and computed at each display, so
`$today` and `$me` follow the day and the user.

**The shorthand** is a mapping of field names; all its conditions must hold:

```yaml
filter:
  status: done                    # equal          → { eq: [$status, done] }
  category: [fair, concert]       # one of         → { in: [$category, [fair, concert]] }
  assignee: null                  # empty          → { empty: $assignee }
  priority: [1, null]             # one of, or empty
  kind: { not: draft }            # different, or empty
  due: { lt: $today }             # a comparison: eq, ne, lt, le, gt, ge
  count(event): 0                 # number of linked rows (like { count: event })
```

A single key that is a keyword (`or`, `and`, `eq`…) makes the whole filter an
expression, unless the table has a field with that name: `{ year: 2026 }`
filters on a field `year` when there is one. The two forms mix: a shorthand
value may be any expression (`due: { lt: { add: [$today, 7] } }`).

The API's `?field=value` parameters are checked the same way.

### Defaults

```yaml
status:   { type: enum, values: [todo, doing, done], default: todo }
due:      { type: date, default: { add: [$today, 14] } }
reporter: { type: relation, table: member, default: $me }
```

A `default` is computed when a create form opens (it prefills the form) and
when a row is created without that field (API, seed). The row does not exist
yet, so a default reads **no field**: only literals, `$today`, `$now`, `$me`,
and keywords on them. Its type must match the field, and a literal default is
also checked like a value typed in a form (a valid URL, an existing choice…).

## Shorthands

Earlier forms are still accepted; they are read into the same expressions:

| shorthand | same as |
|---|---|
| `compute: "{name} ({city})"` (a text) | `compute: { format: "{name} ({city})" }` |
| `type: number`, `compute: "attendees / days"` | `compute: { div: [$attendees, $days] }` (one operator: `+ - * /`) |
| `compute: $parent.city` (starts with `$`) | a reference |
| `lookup: parent.city` | `compute: $parent.city` |
| `count: event` | `compute: { count: event }` |
| `sum: event.attendees` | `compute: { sum: event.attendees }` |
| `display: "{title}"` | `display: { format: "{title}" }` |
| filter mappings (see [Filters](#filters)) | `eq`, `in`, `empty`, `not`, `and` |

## Errors

Every mistake is reported at startup, with the path to it:

```
Error: app 'tracker'

Caused by:
    0: view 'overdue': filter
    1: in 'and'
    2: in 'eq'
    3: 'dnoe' is not one of the values (todo, doing, done)
```

Some messages and what they mean:

| message | meaning |
|---|---|
| `unknown keyword (one of add, sub, …)` | a misspelled keyword |
| `takes 3 arguments, got 2` | wrong number of arguments |
| `an expression is a mapping with a single keyword` | two keys in one node |
| `{ of: …, where: … } is what count, sum, mean, min or max take` | an aggregate without its keyword |
| `unknown field 'x' in table 't' (in '$x')` | a reference to nothing |
| `'title' is not a link of 'issue'` | a path through a field that is not a relation or the parent |
| `cannot combine a date ($due) with a number ($points)` | two sides of different types |
| `'x' is not a date (YYYY-MM-DD)`, `'x' is not one of the values (…)` | a literal that does not fit |
| `expected a condition (true / false), got a number` | a filter, `where`, `if`, `and`… given something else |
| `cannot order a choice (…)` | `lt` `le` `gt` `ge` on a choice, a link or a condition |
| `'$me' needs 'me: <table>.<field>' on the app` | `$me` without `me:` |
| `a default cannot read $x: the row does not exist yet` | a field in a default |
| `computed fields form a cycle: t.a → t.b → t.a` | fields computed from each other |
| `computed fields are nested too deeply (6 levels, at most 5)` | a chain too long |
