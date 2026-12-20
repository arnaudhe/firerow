<p align="center"><img src="docs/icon.svg" width="88" height="88" alt=""></p>

<h1 align="center">firerow</h1>

<p align="center">
A <b>self-hosted web app for SQLite data</b>, entirely <b>described in one YAML file</b>:<br>
schema, relations, computed fields, views, users and look.
</p>

<p align="center">
<a href="https://github.com/arnaudhe/firerow/actions/workflows/ci.yml"><img src="https://github.com/arnaudhe/firerow/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
<a href="https://github.com/arnaudhe/firerow/releases"><img src="https://img.shields.io/github/v/release/arnaudhe/firerow" alt="Release"></a>
</p>

![Columns view](docs/screenshots/columns.png)

firerow turns a YAML description of your tables into a browsable, editable web
interface backed by SQLite. It shines with hierarchical and related data
(venues › events, people › children, sites › roles › users…), and runs as a
single Rust binary — styles, scripts and icon included.

- **Schema in YAML**: string, number, date, datetime, enum, url and bool
  fields, default values; links named on both sides, compositions (owned
  rows), recursive tables, many-to-many through link tables; tables and
  columns are created at startup.
- **Expressions**: computed fields, labels and filters in plain YAML
  (calculations, conditions, values, variables, aggregates over linked rows)
  checked at startup and computed in SQL, so you can sort, filter and group on
  them.
- **Views**: tables with sorting, filtering and grouping, Finder-like columns,
  list & details (split), trees, kanban boards with drag and drop, checklists.
- **Records**: details in a modal, create / edit / delete (with a cascade
  preview), link / unlink related rows.
- **Several apps** in one instance, each with its own tables, views, users,
  color and theme. Six themes: `default`, `geek`, `classy`, `soft`,
  `retro`, `flat`.
- **Users** with salted Argon2id password hashes and per-app read or write access.
- **JSON API** for every table, with bearer tokens.

## Install

**Binaries.** Each [release](https://github.com/arnaudhe/firerow/releases)
has static Linux binaries for `amd64` and `arm64` (no dependency, SQLite
included), with the examples:

```bash
curl -L https://github.com/arnaudhe/firerow/releases/latest/download/firerow-linux-amd64.tar.gz | tar xz
./firerow-linux-amd64/firerow firerow-linux-amd64/examples/events/events.yaml
```

**Docker.** Images for `amd64` and `arm64` are on the GitHub registry. The
config (and the database next to it) live in `/data`:

```bash
docker run -p 8080:8080 -v "$PWD:/data" ghcr.io/arnaudhe/firerow /data/firerow.yaml
```

The container listens on `0.0.0.0:8080` (`FIREROW_HOST` and `FIREROW_PORT`
override the config's `server`, everywhere) and runs as a non-root user (uid
65532): the mounted directory must be writable by it.

**From source**, with Rust (stable): `cargo build --release`, or
`docker build -t firerow .`.

## Quick start

```bash
cargo run -- examples/events/events.yaml
```

Open <http://127.0.0.1:8080> and log in as `admin` / `admin` (read and write)
or `user` / `user` (read only). An example fills itself on the first run from
its `.seed.yaml`; delete its `.db` file to start over.
After changing a config, `firerow check <config>` says whether the database
still fits it (see [Changing the config](#changing-the-config)).

## Examples

Each example is a config and its seed, in `examples/<name>/`:

| example | what it shows |
|---|---|
| [`events`](examples/events/events.yaml) | venues, their events over the years, and their staff: an owner link and a link to a standalone table, aggregates, a computed enum, variables, and every kind of view (columns, tree, split, board, lists with filters and tabs) |
| [`family`](examples/family/family.yaml) | a family tree over four generations in one recursive table: trees, Miller columns, lookups up the tree, ages computed from dates |
| [`erp`](examples/erp/erp.yaml) | electronic components, PCBs and their bills of materials, spare parts, assemblies, forecasts: many-to-many link tables, costs rolling up and needs rolling down the BOMs, stock alerts |
| [`tracker`](examples/tracker/tracker.yaml) | an agile ticket tracker: projects, epics, sprints, issues with sub-tasks, comments; `me` (my work, the reporter by default), health of each issue, sprint boards |

`cargo test` loads every example and opens every one of its pages.

## Screenshots

| | |
|---|---|
| ![Table grouped by status](docs/screenshots/table.png) **Tables** — sortable, filterable, grouped in tabs | ![Record modal](docs/screenshots/modal.png) **Record details** in a modal, with edit and delete |
| ![Split view, classy theme](docs/screenshots/split-classy.png) **Split view** — list & details (theme `classy`) | ![Columns, geek theme](docs/screenshots/columns-geek.png) **Columns** in the `geek` theme |
| ![App overview](docs/screenshots/overview.png) **Overview** of an app: views and tables | ![Delete confirmation](docs/screenshots/delete.png) **Delete** shows what goes with the record |
| ![Board, retro theme](docs/screenshots/board-retro.png) **Board** (kanban) in the `retro` theme | ![Split view, flat theme](docs/screenshots/split-flat.png) **Split view** in the `flat` theme |

## A first configuration

```yaml
title: My data
database: data.db            # relative to this file, created if missing
seed: data.seed.yaml         # optional initial data
server: { host: 127.0.0.1, port: 8080 }

apps:
  org:
    title: Organisation
    color: blue
    tables:
      site:
        display: "{name} ({city})"
        fields:
          name: { type: string, required: true }
          city: string
          nb_events: { count: events }              # computed: number of its events
      event:
        links:
          site: { to: site, owner: true, reverse: events }   # each event belongs to a site
        fields:
          title: { type: string, required: true }
          starts_at: datetime
          status:
            type: enum
            values:
              - { value: planned,   label: Planned,   color: blue }
              - { value: confirmed, label: Confirmed, color: green }
    views:
      sites:  { type: columns, path: [site, events], fields: { event: [status, starts_at] } }
      events: { type: list, table: event, sort: starts_at, group: status }
```

The [examples](#examples) use nearly every feature and are a good reference.

---

## Reference

- [Apps](#apps) · [Tables, fields and links](#tables-fields-and-links) · [Expressions](#expressions)
- [Computed fields](#computed-fields) · [Labels](#labels) · [Variables](#variables) · [Views](#views) · [Records](#records)
- [Initial data](#initial-data) · [Themes](#themes) · [Users and access](#users-and-access)
- [JSON API](#json-api) · [Storage](#storage) · [Development](#development)

### Apps

An app groups its own tables and views; links and views only refer to tables
of the same app. Apps are shown as tabs, their views in a bar below, and each
app has an **Overview** page (key figures, views, tables and their links).

| key | |
|---|---|
| `title`, `description` | shown in the tabs and on the overview |
| `color` | accent color: `blue`, `green`, `orange`, `purple`, `red`, `teal`, `pink`, `yellow`, `gray` (each with a dark-mode variant) or `#rrggbb` |
| `theme` | overrides the global `theme` |
| `users` | accounts allowed in the app (default: all, read-write): `[alice, bob]`, or `{ alice: write, bob: read }` |
| `me` | the row of the logged-in user, read with `{me}`: `member.login` is the row of `member` whose `login` is the account name |
| `variables` | the app's [variables](#variables) (added to the project's) |

### Tables, fields and links

```yaml
issue:
  label: Issues                       # defaults to the key, readable: due_date → "Due date"
  key: [project, number]              # what identifies a row: unique (optional)
  display: "{title}"                  # row label (default: the key's fields, or the first field)
  links:
    project:  { to: project, owner: true, reverse: issues }
    assignee: { to: member, reverse: assigned, reverse_label: Assigned issues }
  fields:
    title: { type: string, required: true, label: Summary }
    due: date                         # short form `name: type`
```

Labels default to the names, made readable: `due_date` is shown "Due date",
and so are app titles, table labels and view titles.

**Keys.** `key` names the fields (and links) that identify a row: `key: name`,
or `key: [project, number]` for several, unique together. Two rows cannot
share a key: forms and the API refuse a duplicate ("Name: another row of Sites
already has this value"), and the key's fields become required. Imports find
rows by their key, and data files refer to rows by it. A key is optional: a
table of details (comments, order lines) often has none. Adding a key to a
table whose rows already repeat it is refused at startup, with examples.

| type | stored as | input / display |
|---|---|---|
| `string` | text | text |
| `number` | numeric | number, right-aligned |
| `date` | `YYYY-MM-DD` | date picker |
| `datetime` | `YYYY-MM-DD HH:MM:SS` | date-time picker, shown without seconds |
| `enum` (`select`, `category`) | the value | drop-down, colored badge |
| `url` | text | clickable link (new tab); only `http(s)`, `https://` added if missing |
| `bool` | `0` / `1`, never empty | drop-down No / Yes (No unless `default: true`); checkbox in a `checklist` |

**Enums** take `values`, each `draft` or `{ value: draft, label: Draft, color: gray }`
(same colors as apps; automatic when omitted).

**Display.** `display` sets how any field is shown in the pages: a text where
`{value}` is the value (`{{` / `}}` for literal braces); `decimals` shows a
number with that many decimals (and rounds a computed one). Only the pages
change: sorting, filters, calculations, grouping, forms and the API use the
value.

```yaml
price:  { type: number, decimals: 2, display: "{value} €" }    # 2.40 €
weight: { type: number, display: "{value} kg" }               # 12 kg
ref:    { type: string, display: "#{value}" }                 # #A-12
```

**Link texts.** A `url` field shows its link without `https://`, shortened
past 48 characters. `text` shows something else instead, computed for each
row: a fixed text, other fields, or a calculation. The full address stays in
the tooltip, in forms, the API, sorting and filters, and the list search
finds it too. An empty text falls back to the link.

```yaml
website: { type: url, text: "{name}" }                                  # the row's name
docs:    { type: url, text: Documentation }                             # a fixed text
domain:  { type: url, text: { before: [{ after: ["{domain}", "://"] }, "/"] } }   # github.com
photo:   { value: "https://photos.example.org/m/{token}", text: "Photo {number}" }
```

**Links** point each row to (at most) one row of `to` — any table, this one
included. A link has a **name on each side**: its own (`assignee`, seen from
an issue) and `reverse` (`assigned`, seen from a member, leading to several
issues). Both are used by calculations (`{ count: assigned }`), conditions
(`{ assignee.team: … }`) and view paths (`[member, assigned]`). `reverse`
defaults to the table's name, and must be given when two links lead to the
same table.

| option | |
|---|---|
| `to` | the linked table |
| `reverse` | the link's name seen from `to` |
| `label`, `reverse_label` | shown on forms and records (defaults: the table labels) |
| `required` | a row must have this link |
| `owner: true` | **composition** (one per table): the rows belong to their owner — required (unless `to` is this table), created from it, deleted with it, shown under it (breadcrumbs, trees); a link to the same table makes a tree |
| `default` | `"{me}"`, or a row id |

A table of links is a many-to-many relation: a BOM line `{ links: { pcb: { to: pcb, owner: true, reverse: bom }, part: { to: part, reverse: used_in } }, fields: { qty: number } }`.

**Defaults.** `default` gives a new row its first value: the create form
starts with it (the user can change it), and a row created through the API or
the seed without that field gets it. A field submitted empty stays empty. The
value is a literal, or reads [variables](#variables) (not fields: the row does
not exist yet), computed when the form opens or the row is created:

```yaml
status:   { type: enum, values: [todo, doing, done], default: todo }
due:      { type: date, default: { add: [today, 14] } }   # in two weeks
created:  { type: datetime, default: "{now}" }
```

A default must fit its field (an enum value, a date…): it is checked at
startup like a submitted value.

### Expressions

Calculations, conditions and values are written in YAML, type-checked when the
config is loaded and computed in SQL (so computed values sort, filter and
group like stored ones). Three kinds, each with its place, so that a name and
a literal text are never confused:

| kind | where | a bare word is… |
|---|---|---|
| **condition** | `filter`, `when`, `where` | on the left (the key): a name; on the right: a value |
| **calculation** | a computed field | a name (calculations hold no free text) |
| **value** | after a test, `then` / `else`, `value`, `default`, `display` | a literal; `"{name}"` reads a name |

A **name** is a field, a link (`assignee`, followed with dots: `assignee.team`)
or a [variable](#variables) (`today`, `now`, `user`, `me`, or declared).

```yaml
filter: { status: { not: done }, due: { lt: "{today}" } }        # a condition
late:   { when: { due: { lt: "{today}" }, status: { not: done } } }   # Yes / No
total:  { add: [price, shipping], decimals: 2 }                  # a calculation
done:   { sum: assigned.points, where: { status: done } }        # over linked rows
label:  { value: "{first} {last}" }                              # a value
```

| | keywords |
|---|---|
| tests (right of a name) | a value, `[values]`, `null`, `not`, `lt` `le` `gt` `ge`, `contains` `starts` `ends` |
| logic (in a condition) | several keys (and), `or`, `not` |
| calculations | `add` `sub` `mul` `div` `mod` `round`, `year` `month` `day`, `value`, `hash` |
| texts | `left` `right` `length`, `before` `after` |
| decisions | `when`, `if` + `then` / `else`, `cases` + `else` |
| linked rows | `count` `sum` `mean` `min` `max`, with `where` |

**[The expression reference](docs/expressions.md)** explains the engine,
the types, empty values and each keyword, with examples.

### Computed fields

A computed field holds a calculation next to its options: it is not stored,
not in forms, and its type comes from the calculation (a condition makes a
`bool` field, shown Yes / No; `type: url` makes a text a link; `type: enum`
with `values` checks the results and shows badges; `decimals` rounds a number).

```yaml
fields:
  fullname: { value: "{first_name} {last_name}" }
  city:     { value: "{site.city}" }                  # a field of a linked row
  map:      { type: url, value: "https://www.openstreetmap.org/search?query={name} {city}" }
  per_day:  { div: [attendees, days], decimals: 0 }
  age:      { sub: [today, birth] }                   # days
  events:   { count: events }                         # rows of the link `events`
  open:     { count: assigned, where: { status: { not: done } } }
  token:    { hash: "{path}", context: "acme files 2026 ids", secret: "{files_secret}", bytes: 12 }
  health:
    type: enum
    values: [{ value: late, color: red }, { value: ok, color: green }]
    if: { late: true }
    then: late
    else: ok
```

Computed fields can use each other; cycles are refused at startup with their
path, and a chain holds at most **10** computed fields. To filter on a
calculation, make it a computed field and filter on that field.

### Labels

`display` is the label of a row: a text (`"{…}"` reads names) or a calculation.

```yaml
event:
  display: "{title} | {site.display} | {year}"             # "Salon | Halle (Lyon) | 2026"
member:
  display: { if: { nick: null }, then: "{name}", else: "{name} ({nick})" }
```

A link in a text shows the linked row's label (`{year}`, like
`{year.display}`). Labels can chain (a recursive `"{name} < {parent.display}"`
walks up the lineage, with a bounded depth). Without `display`, the label is the
key's fields (`"{project} · {number}"`), or else the first field (or the linked
row's label when that field is a link).

### Variables

Variables are names for values, declared for the project (top level) or an
app (which adds to or replaces the project's), read with `"{name}"` anywhere a
value goes, or by their name in calculations:

```yaml
variables:
  vat: 0.2
  horizon: 90                         # days
apps:
  shop:
    variables:
      plan_end: { add: [today, horizon] }   # a calculation on other variables
    tables:
      item:
        fields:
          price: number
          price_vat: { mul: [price, { add: [1, vat] }], decimals: 2 }
```

Built in: `today`, `now` (the server's local date and time, at each request),
`user` (the account name), `me` (the row of the logged-in user: `me:` on the
app; `{me.team}` reads its fields). A date is shifted with a calculation:
`{ add: [today, 7] }`, `{ sub: [today, 30] }`, `{ add: [today, horizon] }`
(in a test too: `{ due: { le: { add: [today, 7] } } }`). A variable reads no
field (there is no row);
a field or link cannot have a variable's name.

### Views

| type | |
|---|---|
| `list` | a table of rows |
| `split` | all rows of a `table` on the left, the selected record on the right (alias `details`) |
| `columns` | Finder-like columns along a `path`; selecting a row shows its children next; the last column opens records |
| `tree` | a nested tree along a `path` (recursion up to `max_depth`) |
| `board` | kanban: a column per value of an enum `column`; drag cards to change the value |
| `checklist` | every row with a checkbox for a `bool` `field`, ticked in place |

**Paths** (`columns`, `tree`): a table, then names of links seen from the
previous step: `[site, events]`, `[site, roles, members]`, `[year, events]`.
A recursive table (`[person]`) keeps going.

**Fields shown under items** (`columns`, `tree`, `split`): `fields: { site: [city] }`
per table, or a list for `split`.

Wherever a view names fields (`fields`, `columns`, `sort`, `group`), it can
also name the table's links, the owner link included: `group: box` shows a
tab per box, `fields: [box]` its label under each item.

**Boards** (`board`): one column per value of the stored enum field `column`
(in the order of its `values`, then "None" when the field may be empty), with
`fields` on the cards and `filter` / `sort` like lists. Dragging a card to
another column saves its new value; each column's Create button presets it.
Read-only users get no drag and drop.

```yaml
pipeline: { type: board, table: event, column: status, fields: [category, starts_at], sort: starts_at }
```

`totals` (like a list's, on fields and links) shows totals in each
column's head, kept up to date when a card is moved: `totals: { points: sum }`.

**Checklists** (`checklist`): every row of `table` with a checkbox for the
stored `bool` field `field`; ticking or unticking saves at once. The header
counts the ticked rows (with a progress bar); `fields` are shown under each
row, and `filter` / `sort` / `group` work like lists (`filter: { done: false }`
for what is left to do). Read-only users see disabled boxes.

```yaml
shopping: { type: checklist, table: item, field: taken, fields: [aisle, quantity], group: aisle }
```

**Rows of `list` and `split` views:**

```yaml
active:
  type: list
  table: event
  columns: [display, status, site, year]     # with `display` or the owner link: exactly these
  filter:
    status: { not: cancelled }               # a condition (see Expressions)
    starts_at: { gt: "{now}" }
  sort: starts_at
  desc: true
  group: year                                # tabs, or a drop-down beyond 7 values
```

- `filter` is a [condition](docs/expressions.md#conditions): `name: test`,
  all keys must hold, with `or` and `not`. Link values are ids or `"{me}"`.
- `group` adds an "All" tab plus one per value, with counts (enum order and
  badges, numbers in order, "None" last). The selected group is in the URL.
- `totals` adds a row under the table, over the rows shown (the selected
  group, and what the table's filter leaves): `column: total` or a list.
  `count` (non-empty values; with `display`, the rows) and `distinct`
  (different values) work on any column, `sum` and `mean` (or `average`) on
  numbers, `min` and `max` on numbers, dates and datetimes. Sums and means
  use the field's `decimals` and `display`.

  ```yaml
  totals: { display: count, supplier: distinct, amount: [sum, mean], paid: [min, max] }
  ```
- In a `list`, `columns` lists fields; the row label and the owner come first
  unless `display` / the owner link's name place (or, if absent, hide) them.

Every table and column has a filter behind its search icon (Escape clears it);
table headers sort on click.

### Records

Clicking a row, a link to a record or the ↗ of a column item opens the record
in a **modal** (the URL keeps `?open=…`, so a reload reopens it; **Full page**
leaves the modal). A record shows its owner and fields, then one table per
link that leads to it: the rows it owns and the rows linked to it.

- **Create** — a form in a modal, with the owner prefilled from the context.
- **Edit** — the same form, prefilled; rows of recursive tables cannot be moved
  under themselves or a descendant.
- **Delete** — confirms with the impact: owned rows are deleted with the record
  (recursively), rows linked to it only lose the link. One transaction.
- **Link** attaches an existing row (a link, or the owner of a recursive
  table); **×** unlinks it when the link is optional.

Without JavaScript, record links lead to full pages.

### Initial data

The `seed` file is loaded at startup into every app whose tables are all empty,
with the same validation as forms. It is a data file, the format of `firerow
import` and `firerow export`:

```yaml
org:                                    # app
  site:                                 # table (key: name), rows in order
    - { name: Halle, city: Lyon }
  event:                                # key: [site, title]
    - { site: Halle, title: Kickoff, year: 2026, starts_at: 2026-03-01 09:30 }
  ticket:
    - { event: [Halle, Kickoff], price: 12 }   # a key of several parts: a list, in order
```

Links (the owner too) refer to rows by their key: a value, or a list for a
key of several parts (links in it by their own key). A link to a table
without a key uses a name given with `_id` in the file. A link may lead to a
row further down: it is set at the end (unless it is part of the key).

**Import and export.**

```bash
firerow export firerow.yaml -o backup.yaml              # every app (or --app org)
firerow import firerow.yaml data.yaml                   # adds new rows, updates the others
firerow import firerow.yaml data.yaml --existing skip   # adds new rows, leaves the others
firerow import firerow.yaml data.yaml --dry-run         # tells what it would do
```

An import finds each row by its table's key: a row already there is updated
(only the fields written in the file; the others are kept) or, with
`--existing skip`, left as it is; the others are added. Importing the same
file twice changes nothing, and no row is ever deleted. A table without a key
cannot be matched: its rows are added by each import (with a warning). The
import is one transaction: on an error (with the row it is on), nothing is
written. It prints what it did:

```
org.site: 1 added, 2 updated, 12 unchanged
org.event: 40 unchanged
```

An export writes the stored fields of every row (not the computed ones, nor
the empty values), the key first, links as the key of the rows they lead to;
importing it into an empty database gives the same rows. Accounts and
tokens are in the config, not in the data.

`scripts/seed/csv2seed.py` converts a CSV file to this format (name a column
after a link to fill it):

```bash
python3 scripts/seed/csv2seed.py sites.csv --app org --table site --id-column code > seed.yaml
python3 scripts/seed/csv2seed.py years.csv --app org --table year --id-column year --keep-id | tail -n +2 >> seed.yaml
```

(`--rename OLD=NEW`, `--skip COL`; delimiter and Excel BOM are handled.)

`scripts/seed/dir2seed.py` builds it from a directory tree, one table per depth
(the folder name fills a field); links can point to any ancestor, standalone
tables (like years) are deduplicated, and `--recursive`, `--files` and `--set`
cover family trees, files and required values:

```bash
python3 scripts/seed/dir2seed.py venues --app org --level site:name --level year:year:- \
    --level "event:title:site,year" --set event.status=planned > seed.yaml
```

### Themes

`theme:` (global, or per app):

| theme | look |
|---|---|
| `default` | clean sans-serif, light or dark following the system |
| `geek` | a terminal: always dark, monospace, square corners, neon accent |
| `classy` | print: serif, ivory paper, small capitals (navy and gold when dark) |
| `soft` | pastel, very rounded, pill buttons |
| `retro` | neobrutalism: thick ink borders, hard offset shadows, loud flat colors, heavy type |
| `flat` | flat design: no shadows or borders, solid color blocks, midnight-blue header |

An app's `color` wins over the theme's accent. A theme is a CSS file
(`src/assets/themes/`) overriding the variables of `src/assets/app.css`
(colors, fonts, radii, shadows; `--accent-text` is the accent used as text,
to darken in themes with light accents) under `[data-theme=<name>]`; to add one, create
the file and list it in `CSS` (`src/web/assets.rs`) and `THEMES` (`src/config.rs`).

### Users and access

```yaml
users:
  admin: { password: "$argon2id$v=19$m=19456,t=2,p=1$…" }
  guest: { password: "$argon2id$v=19$m=19456,t=2,p=1$…" }
apps:
  org:  { users: { admin: write, guest: read }, … }
  hr:   { users: [admin], … }      # a list means read-write
```

Passwords are salted **Argon2id** hashes (PHC strings) made with:

```bash
cargo run -- hash-password                    # asks twice, prints the hash
echo 'secret' | firerow hash-password          # or from stdin
```

Users only see the apps they may use; others answer 403. **Read-only** users
see everything but get no Create, Edit, Delete, Link or unlink buttons (a
"Read only" badge shows in the views bar), and the server refuses their
changes with 403. Without `users`,
authentication is disabled (with a warning). Sessions are kept in memory (a
restart logs everyone out) in an `HttpOnly`, `SameSite=Lax` cookie; serve the
app behind HTTPS in production. Behind an HTTPS proxy that says so
(`X-Forwarded-Proto: https`, as Caddy does; with nginx, `proxy_set_header
X-Forwarded-Proto $scheme;`), the cookie is also `Secure`.

A session ends after **48 hours** without a page opened (each page starts the
count again), and at the latest **30 days** after the login. Both are set with
`sessions` (units `m`, `h`, `d`):

```yaml
sessions:
  idle: 8h      # without a page opened (default 48h)
  max: 7d       # after the login, whatever happens (default 30d)
```

### JSON API

Every app is available as JSON under `/api/`:

| request | |
|---|---|
| `GET /api` | apps the caller may use, with its access (`read` / `write`) |
| `GET /api/<app>` | schema: tables, fields and links (type, label, required, computed, enum values, link target, owner) |
| `GET /api/<app>/<table>` | rows: `?limit=` (default 100, max 1000), `offset`, `sort`, `desc=true`, `<name>=<value>` (a field or a link) (checked like a view filter; empty = no value; conditions as `true` / `false`); answers `{total, limit, offset, rows}` |
| `GET /api/<app>/<table>/<id>` | one row |
| `POST /api/<app>/<table>` | create (201): `{"fields": {"site": 1, "title": "…", "year": 2}}` |
| `PATCH /api/<app>/<table>/<id>` | change the given fields and links, keep the others |
| `DELETE /api/<app>/<table>/<id>` | delete with its children; answers `{deleted: {table: n}, unlinked: [...]}` |

A row is `{"id", "label", "fields": {...}}`, the fields holding the links (the
owner first) as ids; computed fields are included and cannot be set;
conditions (`bool`) are `true` / `false`; `{me}` is the token's user. Writes
are validated like forms. Errors are `{"error": "…"}` with 400 (invalid),
401 (no or bad token), 403 (no access, read-only), 404.

**Authentication.** Send `Authorization: Bearer <token>`. Create a token with

```bash
cargo run -- new-token
# token:  frw_6abb…      → give it to the client (shown once)
# config: sha256:d9b1…   → put it in the user's `tokens`
```

```yaml
users:
  bot:                       # an API-only account: no password, no web login
    tokens: ["sha256:d9b1…"]
apps:
  org: { users: { admin: write, bot: write }, … }
```

Only the token's SHA-256 digest is stored, so the config holds no usable
secret. Tokens are 256 random bits, so a fast hash is safe (passwords use
Argon2id because they can be guessed). A token acts as its user, with the
same per-app access; a user may have several tokens (one per client, removed
to revoke it). A logged-in browser can also call the API with its session
cookie; cross-site changes are refused. Without `users`, the API is open,
like the pages. The examples' `bot` token is
`frw_6abbcf1b20a9c9ddbf55a0b1ade3f6c507d67dff21d3d5f33dc5f50308997355`:

```bash
curl -H "Authorization: Bearer frw_6abbcf1b20a9c9ddbf55a0b1ade3f6c507d67dff21d3d5f33dc5f50308997355" \
  "http://127.0.0.1:8080/api/events/event?status=planned&sort=starts_at"
```

### Storage

- Table `site` of app `org` is stored as `org_site`, with an `id`, a
  `parent_id` for the owner link, and one column per stored field and link
  (links are `REFERENCES`).
- Missing tables and columns are created at startup; nothing is ever
  renamed, converted or dropped (see below).
- URLs: `/a/<app>` (overview), `/a/<app>/v/<view>`, `/a/<app>/t/<table>`,
  `/a/<app>/t/<table>/<id>`.

### Logs

The server logs to stderr: startup, the database check, seeding, logins and
one line per request (method, path, status, time, user; assets only at
`debug`). `RUST_LOG` sets the level: `info` by default, `warn` for problems
only, `debug` for more (`RUST_LOG=firerow=debug` for firerow alone).

```text
[2026-11-30T22:02:49Z INFO  firerow::web::session] login: admin
[2026-11-30T22:02:49Z INFO  firerow::web] GET /a/events/v/events 200 1ms (admin)
```

Under systemd, lines go to the journal with their priority, without a time
(the journal adds it): `journalctl -u firerow -p warning` shows the problems.

### Changing the config

At startup, firerow compares the database with the config **before** it
touches anything. `firerow check` does the same without starting, and
also loads the seed into a database in memory:

```bash
firerow check firerow.yaml
```

```text
config: firerow.yaml is valid (1 app, 5 tables)
database: events.db
error: events.site.website: no longer in the config (3 values), and 'site_url' is new: renamed?
  hint: put the old name back in the config, or rename the column in the database: ALTER TABLE "events_site" RENAME COLUMN "website" TO "site_url"; if 'website' was removed on purpose: ALTER TABLE "events_site" DROP COLUMN "website"
note: events.site.site_url: new column, will be added
seed: events.seed.yaml is valid (30 rows)
1 error, 0 warnings
firerow would not start: fix the errors above
```

| Change | Effect | Reported as |
|---|---|---|
| computed fields, `display`, `default`, views, filters, variables, labels, users, themes | none on the database | — |
| new table, field or link | created at startup (empty for existing rows; a `bool` is No) | note |
| field or link removed | its column stays, hidden (put it back and the data comes back) | warning |
| table removed | it stays, hidden | warning |
| stored field made computed | its stored values are ignored | warning |
| new `required`, owner link added to existing rows | the empty rows stay empty | warning |
| enum value removed, type changed between text types (`string` → `date`…) | the old values stay, and may not fit | warning, with examples |
| link to rows that no longer exist | the rows link to nothing | warning |
| `key` added or changed | its unique index is made again | **error** if rows share the new key |
| field, link or table **renamed** | a new, empty column or table; the data stays under the old name | **error** |
| type changed between text and number (`number` ↔ `string`…) | the column keeps its storage: sorting and comparisons go wrong (`'10' < '9'`) | **error** |
| link moved to another table (`to:`) | its ids now designate unrelated rows | **error** |
| plain link made `owner`, or the reverse | owners are stored apart (`parent_id`): the link looks empty | **error** |

With an error, firerow does not start (nothing is changed). Undo the
change, or apply it to the database with the `sqlite3` command the hint
gives (stop firerow first), or start from a new database.

The seed is only loaded into apps whose tables are all empty: changing it
has no effect on an existing database (`firerow import` it to apply it).

### Development

```bash
cargo test          # unit tests, then end-to-end tests of the examples (tests/demo.rs)
cargo clippy        # no warnings expected
cargo fmt           # rustfmt.toml: 120 columns
scripts/smoke.sh    # quick check of the built binary (--release for the release build)
cargo run -- --help
```

**Releases.** Publishing a GitHub release (with a tag such as `v0.2.0`) runs
`.github/workflows/release.yml`: it builds static `amd64` and `arm64`
binaries on native runners, attaches them to the release
(`firerow-linux-<arch>.tar.gz` and its `.sha256`), and pushes the image
`ghcr.io/arnaudhe/firerow` tagged `0.2.0`, `0.2` and `latest` (not for
pre-releases). Bump `version` in `Cargo.toml` first.

| | |
|---|---|
| `src/config.rs` | YAML model; loading in steps: structure, expressions (parsed, then type-checked), validation; paths and links |
| `src/expr.rs` | expressions: parsing from YAML, type checking, translation to SQL (one table alias per nesting level); see [docs/expressions.md](docs/expressions.md) |
| `src/db.rs` | schema sync, reads (with labels and computed fields from `expr.rs`), writes, cascading deletes |
| `src/check.rs` | the database compared with the config, at startup and by `firerow check` |
| `src/auth.rs`, `src/seed.rs`, `src/data.rs` | password hashes and sessions; initial data; data files (import, export) |
| `src/web/mod.rs` | state, routes, access and origin checks, errors, layout |
| `src/web/views.rs` | pages: home, overview, list / columns / split / tree views, record pages |
| `src/web/render.rs` | values, table cards, item columns, record content |
| `src/web/forms.rs` | create / edit / delete / link dialogs and their POST handlers |
| `src/web/api.rs` | the JSON API and its token authentication |
| `src/web/session.rs`, `src/web/assets.rs` | login / logout; assets and icons |
| `src/assets/` | `app.css`, `app.js`, `themes/*.css`, `icon.svg` — compiled into the binary, served under `/assets/` with a content hash |
| `src/lib.rs`, `src/main.rs` | `firerow::open` (config, database, router); the command line and the log |
| `tests/demo.rs` | end-to-end tests on fresh copies of the examples, through the router in memory: pages, forms, access rights, origin and redirect checks, board moves, API |
| `scripts/smoke.sh` | starts the built binary on the events example and checks a few pages and API calls |
| `examples/` | the examples: `events`, `family`, `erp`, `tracker` |
| `.github/workflows/` | CI (format, clippy, tests, smoke test, Docker build) on pushes to `main` and pull requests; release builds (binaries, images) |
| `scripts/seed/` | `csv2seed.py`, `dir2seed.py`: seed YAML from CSV files or a directory tree |

Every redirect target taken from a request goes through `local_path` (no
open redirect), and POST requests from another origin are refused.
