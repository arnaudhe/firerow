# Expressions

Computed fields, row labels (`display`), view filters, default values and
variables are **expressions**, written in plain YAML. This page explains how
they are written, how they are checked and computed, and what each keyword
does.

- [Overview](#overview)
- [How expressions are computed](#how-expressions-are-computed)
- [Names, values and literals](#names-values-and-literals): [names](#names) · [values](#values) · [variables](#variables) · [literals](#literals)
- [Conditions](#conditions)
- [Calculations](#calculations)
  - Numbers: [`add` `sub` `mul`](#add-sub-mul) · [`div`](#div) · [`mod`](#mod) · [`round`](#round)
  - Dates: [date arithmetic](#date-arithmetic) · [`year` `month` `day`](#year-month-day)
  - Values: [`value`](#value) · [`hash`](#hash)
  - Texts: [`left` `right`](#left-right) · [`length`](#length) · [`before` `after`](#before-after)
  - Decisions: [`when`](#when) · [`if` `then` `else`](#if-then-else) · [`cases`](#cases)
  - Linked rows: [`count`](#count) · [`sum` `mean`](#sum-mean) · [`min` `max`](#min-max)
- [Types](#types)
- [Empty values](#empty-values)
- [Where expressions are used](#where-expressions-are-used)
- [Errors](#errors)

## Overview

```yaml
variables:
  soon_days: 7

apps:
  tracker:
    me: member.login
    tables:
      issue:
        display: "{project.key}-{number} {title}"
        links:
          project:  { to: project, owner: true, reverse: issues }
          assignee: { to: member, reverse: assigned, default: "{me}" }
        fields:
          title: string
          due: { type: date, default: { add: [today, 14] } }
          status: { type: enum, values: [todo, doing, done], default: todo }
          late: { when: { due: { lt: "{today}" }, status: { not: done } } }
          health:
            type: enum
            values: [{ value: late, color: red }, { value: soon, color: orange }, { value: ok, color: green }]
            cases:
              - { when: { late: true }, then: late }
              - { when: { due: { le: { add: [today, soon_days] } } }, then: soon }
            else: ok
      member:
        fields:
          name: string
          login: string
          open: { count: assigned, where: { status: { not: done } } }
    views:
      mine: { type: board, table: issue, column: status, filter: { assignee: "{me}" } }
```

There are three kinds of expressions, each with its place:

| kind | written | where | a bare word is… |
|---|---|---|---|
| **condition** | a mapping `name: test` | `filter`, `when`, `where` | on the left (the key): a **name**; on the right: a **value** |
| **calculation** | a keyword and its operands | a computed field, a variable, inside another calculation | a **name** (a calculation holds no free text) |
| **value** | a scalar | after a test, `then` / `else`, `value`, `default`, `display` | a **literal**; `"{name}"` reads a name |

**The rule in one sentence:** a name is a key of a condition or an operand of
a calculation; everywhere else you write values, and `"{name}"` reads a name,
like in a text template. A name and a literal text are never confused.

## How expressions are computed

Expressions go through three steps:

1. **Parsing**, when the config is loaded: the YAML becomes a tree; unknown
   keywords, wrong numbers of operands and misplaced keys are reported here.
   Variables are replaced by their values.
2. **Type checking**, also at load: every name is resolved against the
   schema, every node gets a type, and literals are converted to the type
   they are compared or combined with. Computed fields that use each other
   are checked in dependency order; cycles are refused, and so are chains of
   more than **10** computed fields. A config with an error does not start.
3. **Translation into SQL**, at each query: the tree becomes one SQL
   expression, evaluated by SQLite with the rest of the query.

Since computed fields are SQL, they can be **sorted, filtered and grouped**
like stored fields, and they are never stale: they are computed when read,
from the current data. They are not stored, and not shown in forms.

Some consequences of the SQL translation:

- Each link followed (`site.name`) and each aggregate (`count`, `sum`…) is a
  subquery, run for each row shown. Links are indexed, so this is fast for
  the tables of a typical app; aggregates over very large tables cost more.
- `today` and `now` are the server's local date and time, read by SQLite at
  query time.
- `me` and `user` come from the user of the current request: each request
  tells the database connection who it runs for before querying.
- Labels can read linked labels (`{parent.display}`), even in a recursive
  table; the chain stops at a bounded depth (40 levels).

## Names, values and literals

### Names

| name | value |
|---|---|
| `field` | a field of the row: stored, or computed |
| `id`, `display` | the row's id, its label |
| `link` | a linked row: its id in a test, its label in a text |
| `link.field` | a field of the linked row; links chain, up to 5: `site.city`, `parent.parent.name` |
| `today`, `now`, `user`, `me` | built-in [variables](#variables) |
| `var` | a declared [variable](#variables) |

A **link** is one of the table's `links`, by its name, the owner link
included. The other side of a link (`reverse`) leads to *several* rows: it is
not a name you can read, it is what [aggregates](#count) work on
(`{ count: assigned }`).

Names are letters, digits and `_`, starting with a letter. Fields and links
cannot be called `id`, `display`, `or`, `not`, or like a variable.

### Values

A value is a scalar where a literal goes:

```yaml
then: late                        # the text "late"
then: 0                           # the number 0
then: "{points}"                  # the field points (a number)
value: "{first} {last}"           # a text: two fields and a space
value: "{site.city}"              # a field of the linked site (keeps its type)
default: { add: [today, 14] }     # a calculation: today plus 14 days
```

- A text that is exactly one `{…}` is that value, **with its type**: `"{points}"`
  is a number, `"{due}"` a date.
- A text with other characters is a **text**: the parts are converted (a link
  shows its label, a `bool` field `yes` / `no`), and empty parts are left
  empty.
- `{…}` reads a name, nothing else: a shifted date or any other operation is a
  [calculation](#calculations), which is allowed wherever a value goes
  (`then`, `else`, `value`, `default`, a variable, the right of a test):
  `default: { add: [today, 14] }`, `{ due: { lt: { add: [today, 7] } } }`.
- `{{` and `}}` are literal braces: `"{{draft}}"` is the text `{draft}`.
- **Quote** a value that starts with `{`: without quotes, YAML reads
  `{today}` as a mapping. firerow then refuses it with
  `write "{today}" with quotes`.

### Variables

```yaml
variables:                        # the project's (every app)
  vat: 0.2
  horizon: 90
apps:
  shop:
    variables:                    # the app's: add to, or replace, the project's
      plan_end: { add: [today, horizon] }
```

A variable is a value or a calculation on other variables (never on a field:
there is no row). It is read like any name: `"{vat}"` in a value, `vat` in a
calculation. Variables may use each other, without cycles.

Built in:

| variable | value |
|---|---|
| `today` | the current date (`YYYY-MM-DD`) |
| `now` | the current date and time (`YYYY-MM-DD HH:MM:SS`) |
| `user` | the account name of the logged-in user |
| `me` | the row of the logged-in user, a link to the table of `me:` |

`me` needs `me: <table>.<field>` on the app: the row of `table` whose `field`
holds the account name. `{me.team}` reads a field of that row. `me` is empty
when nobody is logged in, when the account has no row, or for work done for
nobody (loading the seed, saving forms); through the API, it is the token's
user. Without `me:`, a config using `me` does not start.

### Literals

| literal | written | notes |
|---|---|---|
| number | `7`, `2.5`, `-1` | |
| text | `done`, `"in progress"` | quote it when YAML would read something else (`"true"`, `"12"`, `"a: b"`) |
| condition | `true`, `false` | also `yes`, `no`, `1`, `0` (any case) where a condition is expected |
| date | `2026-12-01` | a text; it becomes a date when compared or combined with one |
| empty | `null` | only as a test: `{ name: null }` |

A literal has no fixed type: it takes the type of what it meets (see
[Types](#types)).

**A bare word that is a name** is refused where a literal text is expected:
`{ title: key }` or `value: title` are most likely a forgotten `{…}`, so the
config stops with `'key' is a literal text here; to read 'key', write "{key}"`.
A value of the compared enum is always accepted, even if a field has that name.

## Conditions

A condition is a mapping of **names** to **tests**. All the keys must hold.

```yaml
{ status: done }                          # equal
{ status: [todo, doing] }                 # one of
{ assignee: null }                        # empty
{ status: { not: done } }                 # different (empty values too)
{ status: { not: [done, cancelled] } }    # none of
{ assignee: { not: null } }               # not empty
{ due: { lt: "{today}" } }                # lt, le, gt, ge
{ due: { ge: "{today}", le: { add: [today, 7] } } }   # several tests on a name: all hold
{ due: { lt: { sub: [deadline, 2] } } }   # compared with a calculation
{ assignee: "{me}" }                      # compared with a value read
{ assignee.team: "{me.team}" }            # a name through a link
{ title: { contains: bike } }             # contains (any case); also starts, ends
{ title: { not: { contains: test } } }    # the opposite of any test
{ late: true }                            # a bool field
{ status: { not: done }, late: true }     # several names: all hold
{ or: [{ assignee: null }, { points: null }] }
{ not: { status: done } }
```

| test | meaning |
|---|---|
| a value, or a calculation (`{ add: [start, 7] }`) | equal |
| `[values]` | one of (`null` in the list: or empty) |
| `null` | empty (nothing, or an empty text) |
| `{ not: … }` | the opposite of the test (a value, a list, `null`, or any test: `{ not: { contains: x } }`), empty values included (unless the test is `null`) |
| `{ lt: v }` `{ le: v }` `{ gt: v }` `{ ge: v }` | ordered comparison, for numbers, dates, datetimes and texts (`v`: a value or a calculation) |
| `{ contains: t }` `{ starts: t }` `{ ends: t }` | the text contains, starts with, ends with `t`, ignoring case (in every alphabet: `vélo` finds `VÉLO`); for texts, urls, choices (their value) and links (the linked row's label); `t` is a text or `"{name}"` |

`or` takes a list of conditions, `not` a condition; they are reserved keys.
Several tests on one name, or several names, must all hold.

To filter on a **calculation** (a total, a count), make it a computed field and
test that field: `{ open: 0 }`, `{ total: { lt: 5000 } }`.

## Calculations

A calculation is a mapping with **one keyword**, possibly with the keys that go
with it (`then` / `else`, `where`). Its operands are **names**, numbers,
dates (a text starting with a digit), `"{…}"` values, or nested calculations.

In a computed field, the keyword sits next to the field's options:

```yaml
per_day: { div: [attendees, days], label: Per day, decimals: 0 }
```

### Numbers

#### `add` `sub` `mul`

```yaml
{ add: [price, shipping, 2.5] }   # 2 operands or more
{ sub: [total, paid] }            # exactly 2
{ mul: [price, quantity] }        # 2 operands or more
```

Addition, subtraction and multiplication of numbers. `add` and `sub` also work
on dates, see [date arithmetic](#date-arithmetic).

#### `div`

```yaml
{ div: [attendees, days] }
```

Division, always decimal (`7 / 2` is `3.5`). Dividing by zero, or by an empty
value, gives an empty result. Use [`round`](#round), or `decimals` on a
computed field, to limit the decimals.

#### `mod`

```yaml
{ mod: [number, 2] }              # 0 for even numbers, 1 for odd ones
```

Remainder of a whole division. Both numbers are taken as whole numbers
(`{ mod: [7, 2.9] }` is `1`), and the result has the sign of the first one.
`mod` by zero is empty.

#### `round`

```yaml
{ round: ratio }                  # to a whole number
{ round: [ratio, 2] }             # to 2 decimals
```

Rounds a number. The number of decimals must be a whole literal number.

### Dates

#### Date arithmetic

```yaml
{ add: [due, 7] }                 # a date: one week after the due date
{ add: [today, 7, delay] }        # several numbers of days add up
{ sub: [due, 7] }                 # a date: one week before
{ sub: [due, today] }             # a number: days until the due date (negative when past)
{ sub: [end_at, start_at] }       # datetimes: a number of days, with decimals
{ sub: [deadline, 2027-01-31] }   # a literal date
```

`add` and `sub` take a date (or a datetime) as their **first** operand:

- date + numbers, date − number: a **date** (the numbers are days; datetimes
  keep their time);
- date − date: a **number** of days, whole for dates, with decimals for
  datetimes (`0.5` is twelve hours).


#### `year` `month` `day`

```yaml
{ year: birth }                                   # 1988
{ sub: [{ year: today }, { year: birth }] }       # an age, in calendar years
```

The year, month (1 to 12) or day of the month (1 to 31) of a date or a
datetime, as a number. Empty for an empty date.

### Values

#### `value`

```yaml
fullname: { value: "{first} {last}" }             # a text
city:     { value: "{site.city}" }                # a field of the linked row, with its type
rate:     { value: "{vat}" }                      # a variable
label:    { value: Draft }                        # a constant
```

The field's value is a [value](#values): a single `"{name}"` keeps the type of
what it reads (a lookup), a text composes. In a computed field of `type: url`,
the parts read are URL-encoded and the spaces of the literal text become
`%20`, so the result is a valid link:

```yaml
map: { type: url, value: "https://www.openstreetmap.org/search?query={name} {city}", text: "Map of {city}" }
```

`text` sets the link's text (a value or a calculation, on the row), stored
and computed `url` fields alike; the link itself is shown when it is empty.

#### `hash`

```yaml
digest: { hash: "{file}" }                                # BLAKE3, 43 characters
short:  { hash: "{file}", bytes: 12 }                     # the first 12 bytes: 16 characters
token:  { hash: "{album}/{file}", context: "acme photos 2026 ids", secret: "{photo_secret}", bytes: 12 }
link:   { type: url, value: "https://photos.example.org/m/{token}" }
```

The [BLAKE3](https://github.com/BLAKE3-team/BLAKE3) hash of a value read as
text (as in a composed text: a link gives its label), as a text in URL-safe
base64 without padding (`A-Z a-z 0-9 - _`), ready to go in a URL. It gives a
stable identifier to share with another tool that computes the same hash.

- `bytes` keeps the first bytes of the hash, 1 to 32 (32 by default): 12 bytes
  make 16 characters.
- `context` makes a keyed hash: the key is BLAKE3's `derive_key(context,
  secret)`, then the value is hashed with `keyed_hash(key, value)`. The
  context is a fixed text, unique to the use (BLAKE3 recommends naming the
  application, a date and the purpose).
- `secret` is the key material, a value (often a [variable](#variables)):
  without it, the secret is the empty text, and anyone who knows the context
  and the value can compute the hash.

An empty value (or an empty secret read from a name) gives an empty hash. The
value is hashed exactly as it reads: `photos/a.jpg` and `photos//a.jpg` differ.

### Texts

Texts are counted in characters as seen (grapheme clusters, Unicode UAX
#29), never in bytes: `é` is one character whether it is typed as one code
point or as `e` and a combining accent, and so are a flag (`🇫🇷`) or an
emoji made of several (`👨‍👩‍👧`), which are never cut. The text read is the
value as shown in a composed text (a link gives its label, a bool yes / no),
and an empty result is empty.

#### `left` `right`

```yaml
initial: { left: [first_name, 1] }        # "Ann" → "A"
year:    { left: [reference, 4] }         # "2026-ABC" → "2026"
suffix:  { right: [reference, 3] }        # "2026-ABC" → "ABC"
stem:    { left: [file, -4] }             # "photo.jpg" → "photo" (all but the last 4)
rest:    { right: [reference, -5] }       # "2026-ABC" → "ABC" (all but the first 5)
```

The first or last *n* characters of a text; a negative *n* drops that many
characters from the other end instead. Past the length, the whole text (or,
negative, nothing). *n* is a whole number or a calculation; empty, the
result is empty.

#### `length`

```yaml
size: { length: comment }                 # number of characters
```

#### `before` `after`

```yaml
domain:    { before: [{ after: [website, "://"] }, "/"] }   # https://github.com/x → github.com
extension: { after: [file, "."] }                          # "photo.jpg" → "jpg"
first:     { before: [name, " "] }                         # "Ann Lee" → "Ann"
```

The text before or after the first occurrence of a separator. Without the
separator, `before` gives the whole text and `after` nothing. The separator
is a literal text (`"{name}"` reads it from a name).

### Decisions

#### `when`

```yaml
late: { when: { due: { lt: "{today}" }, status: { not: done } } }
mine: { when: { assignee: "{me}" } }
```

A [condition](#conditions) as a field: a **`bool`**, shown Yes / No (`true` /
`false` in the API), that can itself be tested: `{ late: true }`.

#### `if` `then` `else`

```yaml
size:  { if: { attendees: { ge: 100000 } }, then: big, else: small }
price: { if: { stock: { gt: 0 } }, then: "{unit_price}", else: 0 }
```

*then* when the condition holds, *else* otherwise (also when the condition is
empty). Both are [values](#values) (or calculations) of the same type; a
literal takes the type of the other. With `type: enum` and its `values` on the
field, the literals must be values of the enum, shown as badges.

#### `cases`

```yaml
health:
  type: enum
  values: [late, soon, ok]
  cases:
    - { when: { late: true }, then: late }
    - { when: { due: { le: { add: [today, 7] } } }, then: soon }
  else: ok
```

The first case whose `when` holds gives its `then`; `else` otherwise. The same
as nested `if`s, flat.

### Linked rows

The aggregates compute over the rows **linked to this one**, named by the
link's name seen from this table (its `reverse`): `events` for the events of a
site, `assigned` for the issues of a member. In `where` and in the aggregated
field, names refer to the **linked row** (the current row cannot be read
there).

#### `count`

```yaml
{ count: events }                                         # number of events
{ count: assigned, where: { status: { not: done } } }     # open issues of this member
```

The number of linked rows, only those matching `where` when given. Never
empty (`0` when there are none).

#### `sum` `mean`

```yaml
{ sum: events.attendees }
{ sum: assigned.points, where: { status: done } }
{ mean: reviews.stars }
```

The sum or the average of a number over the linked rows: the link, a dot, then
the field (a path on the linked row: `bom.part.price`). Empty values are
skipped. Over no rows, `sum` is `0` and `mean` is empty.

#### `min` `max`

```yaml
{ max: assigned.due }                                     # the latest due date
{ min: bids.amount, where: { valid: true } }
```

The smallest or largest value over the linked rows: numbers, dates,
datetimes or texts (alphabetical). Empty values are skipped; empty when there
are no values.

## Types

| type | from | as text |
|---|---|---|
| number | `number` fields, counts, arithmetic, `id` | `12`, `2.5` |
| text | `string` fields, texts, labels, `user` | itself |
| url | `url` fields, `type: url` computed texts | itself (shown as a link) |
| date | `date` fields, `today`, date arithmetic | `2026-12-01` |
| datetime | `datetime` fields, `now` | `2026-12-01 14:30:00` |
| condition | tests, `when`, `bool` fields | `yes` / `no` (for `bool` fields) |
| choice | `enum` fields, computed enums | the value (`in_progress`) |
| link | links, `me` | the linked row's label |

Types are **checked when the config is loaded**:

1. **Names are never converted.** A text field does not compare with a number
   field (`{ title: "{points}" }` is refused).
2. **Literals take the type of the other side**, and are checked against it:
   - against a number: `5` or `"5"` (not `five`);
   - against a date: `2026-12-01` (a real date: `2026-02-30` is refused);
   - against a datetime: `2026-12-01 14:30`, `2026-12-01T14:30` or a date
     (midnight);
   - against a choice: one of its values (`{ status: dnoe }` is refused, with
     the list of values);
   - against a link: a row id (`{ project: 3 }`);
   - against a condition: `true` / `false`, `yes` / `no`, `1` / `0`;
   - against a text: anything (`7` becomes `"7"`).
3. **A text and a url combine** (the result is a text), and a link compares
   with a number (its id).
4. **Two choices combine** only when they have the same values.
5. **Texts** (`"… {a} …"`) are the only implicit conversion: everything
   becomes text.
6. **A computed field's type** is its calculation's; `type:` may confirm it
   (`type: url` turns a text into a link, `type: enum` with `values` checks
   literal results). A computed field cannot be a link: read its label with
   `"{link.display}"`.

## Empty values

A field can be empty (nothing entered, no linked row, a name read through an
empty link). Expressions follow SQL's rules, with a few choices:

- **Empty propagates**: `{ add: [a, 1] }` is empty when `a` is;
  `{ div: [a, 0] }` is empty too (no error).
- **A test with an empty side is false**, and an empty condition counts as
  false: `{ status: done }` leaves out rows without a status; `if` takes its
  *else*; `{ not: { status: done } }` keeps them.
- **`{ name: { not: x } }` keeps empty values** (they are not `x`); test
  `{ name: null }` or `{ name: { not: null } }` for emptiness itself.
- **Texts skip empty parts**: `"{name} ({city})"` gives `Hangar ()` without a
  city; a text whose parts are all empty is empty.
- **`hash`** of an empty value is empty.
- **Aggregates**: over no rows, `count` and `sum` give `0`; `mean`, `min` and
  `max` are empty. Empty values are skipped by `sum`, `mean`, `min` and `max`.

## Where expressions are used

| place | expects | reads |
|---|---|---|
| a computed field (`div:`, `if:`, `sum:`…) | a calculation | the row's names, variables |
| `display` | a value or a calculation, made text | the row's names, variables |
| a url field's `text` | a value or a calculation, made text | the row's names, variables |
| a view's `filter` | a condition | the row's names, variables |
| `where` of an aggregate | a condition | the linked row's names, variables |
| a field's `default` | a value or a calculation, of the field's type | variables only (the row does not exist yet) |
| a link's `default` | `"{me}"`, or a row id | variables only |
| `variables` | a value or a calculation | other variables only |

The API's `?name=value` parameters are tested like `{ name: value }`.

## Errors

Every mistake is reported at startup, with the path to it:

```
Error: app 'tracker'

Caused by:
    0: view 'overdue': filter
    1: in the test of 'status'
    2: 'dnoe' is not one of the values (todo, doing, done)
```

Some messages and what they mean:

| message | meaning |
|---|---|
| `unknown key 'plus' (calculations: add, sub, …)` | a misspelled keyword |
| `takes 2 operands, got 3` | wrong number of operands |
| `'add' and 'sub' in the same calculation: nest one in the other` | two keywords in one node |
| `'if' needs 'else'`, `'where' does not go with 'div'` | a missing or misplaced companion key |
| `write "{today}" with quotes` | `{…}` without quotes, read by YAML as a mapping |
| `{…} reads a name; write a calculation, e.g. { add: [today, 7] }` | an operation inside `{…}` |
| `'key' is a literal text here; to read 'key', write "{key}"` | a bare word that is a name, where a value goes |
| `unknown name 'x' in table 't'` | a name that is nothing |
| `'title' is not a link of 'issue'` | a path through something that is not a link |
| `'assigned' leads to several rows: use count, sum, min, max or mean` | the other side of a link, read as a value |
| `'x' is not a link to the rows of 't'` | an aggregate over something that is not a link to the table |
| `cannot combine a date (due) with a number (points)` | two sides of different types |
| `'x' is not a date (YYYY-MM-DD)`, `'x' is not one of the values (…)` | a literal that does not fit |
| `expected a condition (true / false), got a number` | a `where`, `when` or `if` given something else |
| `cannot order a choice (…)` | `lt` `le` `gt` `ge` on a choice, a link or a condition |
| `'me' needs 'me: <table>.<field>' on the app` | `me` without `me:` |
| `a default cannot read 'due': the row does not exist yet` | a field in a default |
| `a variable cannot read 'x': there is no row` | a field in a variable |
| `computed fields form a cycle: t.a → t.b → t.a` | fields computed from each other |
| `computed fields are nested too deeply (11 levels, at most 10)` | a chain too long |
