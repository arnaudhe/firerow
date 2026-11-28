<p align="center"><img src="docs/icon.svg" width="88" height="88" alt=""></p>

<h1 align="center">firerow</h1>

<p align="center">
A web app for SQLite data, entirely described in one YAML file:<br>
schema, relations, computed fields, views, users and look.
</p>

![Columns view](docs/screenshots/columns.png)

firerow turns a YAML description of your tables into a browsable, editable web
interface backed by SQLite. It shines with hierarchical and related data
(venues › events, people › children, sites › roles › users…), and runs as a
single Rust binary — styles, scripts and icon included.

- **Schema in YAML**: string, number, date, datetime, enum, url and relation
  fields; parent / child hierarchies, recursive tables; tables and columns are
  created at startup.
- **Computed fields**: format strings, formulas, lookups into linked rows,
  counts and sums — all computed in SQL, so you can sort, filter and group on
  them.
- **Views**: tables with sorting, filtering and grouping, Finder-like columns,
  list & details (split), trees, kanban boards with drag and drop.
- **Records**: details in a modal, create / edit / delete (with a cascade
  preview), link / unlink related rows.
- **Several apps** in one instance, each with its own tables, views, users,
  color and theme. Six themes: `default`, `geek`, `classy`, `soft`,
  `retro`, `flat`.
- **Users** with salted Argon2id password hashes and per-app read or write access.
- **JSON API** for every table, with bearer tokens.

## Quick start

```bash
cargo run -- examples/demo.yaml
```

Open <http://127.0.0.1:8080> and log in as `admin` / `admin` (both apps) or
`user` / `user` (Organisation, read-only). The demo fills itself on the first run
from `examples/demo.seed.yaml`; delete `examples/demo.db` to start over.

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
          events: { count: event }                  # computed: number of events
      event:
        parent: { table: site, label: Venue }       # each event belongs to a site
        fields:
          title: { type: string, required: true }
          starts_at: datetime
          status:
            type: enum
            values:
              - { value: planned,   label: Planned,   color: blue }
              - { value: confirmed, label: Confirmed, color: green }
    views:
      sites:  { type: columns, path: [site, event], fields: { event: [status, starts_at] } }
      events: { type: list, table: event, sort: starts_at, group: status }
```

`examples/demo.yaml` uses nearly every feature and is a good reference.

---

## Reference

- [Apps](#apps) · [Tables and fields](#tables-and-fields) · [Expressions](#expressions)
- [Computed fields](#computed-fields) · [Labels](#labels) · [Views](#views) · [Records](#records)
- [Initial data](#initial-data) · [Themes](#themes) · [Users and access](#users-and-access)
- [JSON API](#json-api) · [Storage](#storage) · [Development](#development)

### Apps

An app groups its own tables and views; parents, relations and views only
refer to tables of the same app. Apps are shown as tabs, their views in a bar
below, and each app has an **Overview** page (key figures, views, tables and
their links).

| key | |
|---|---|
| `title`, `description` | shown in the tabs and on the overview |
| `color` | accent color: `blue`, `green`, `orange`, `purple`, `red`, `teal`, `pink`, `yellow`, `gray` (each with a dark-mode variant) or `#rrggbb` |
| `theme` | overrides the global `theme` |
| `users` | accounts allowed in the app (default: all, read-write): `[alice, bob]`, or `{ alice: write, bob: read }` |
| `me` | the row of the logged-in user, for `$me`: `member.login` is the row of `member` whose `login` is the account name |

### Tables and fields

```yaml
person:
  label: People                       # defaults to the table key
  display: "{name}"                   # row label (default: first field)
  parent: { table: person, label: Parent, children: Children }
  fields:
    name: { type: string, required: true, label: Name }
    birth: date                       # short form `name: type`
```

| type | stored as | input / display |
|---|---|---|
| `string` | text | text |
| `number` | numeric | number, right-aligned |
| `date` | `YYYY-MM-DD` | date picker |
| `datetime` | `YYYY-MM-DD HH:MM:SS` | date-time picker, shown without seconds |
| `enum` (`select`, `category`) | the value | drop-down, colored badge |
| `url` | text | clickable link (new tab); only `http(s)`, `https://` added if missing |
| `relation` | id of a row of `table:` | drop-down, link to the row |
| `bool` | — (computed fields only) | Yes / No |

**Enums** take `values`, each `draft` or `{ value: draft, label: Draft, color: gray }`
(same colors as apps; automatic when omitted).

**Parent / children.** `parent: site` makes each row belong to one row of
`site` (a table can be its own parent: person › children). In the long form,
`label` names the parent seen from a row and `children` names the rows under a
parent; both default to the table labels.

**Relations** are foreign keys to any table, as many as you like. `reverse`
names the rows pointing to a record through the relation, shown on that record
(default: "Events via year"):

```yaml
year: { type: relation, table: year, reverse: Events of the year }
```

**Defaults.** `default` gives a new row its first value: the create form
starts with it (the user can change it), and a row created through the API or
the seed without that field gets it. A field submitted empty stays empty. The
value is a literal or an [expression](#expressions) that reads no field (the
row does not exist yet), computed when the form opens or the row is created:

```yaml
status:   { type: enum, values: [todo, doing, done], default: todo }
due:      { type: date, default: { add: [$today, 14] } }   # in two weeks
created:  { type: datetime, default: $now }
reporter: { type: relation, table: member, default: $me } # the logged-in user's row
```

A default must fit its field (an enum value, a date…): it is checked at
startup like a submitted value.

### Expressions

Computed fields, labels and view filters are **expressions**, written in YAML
and checked when the config is loaded (a mistake stops the startup with the
exact place). They become SQL, so computed values can be sorted, filtered and
grouped like stored ones.

**References.** A string starting with `$` is read when the expression is
computed; everything else is literal (`done`, `7`, `2026-12-01`; `$$` for a
real `$`):

| | |
|---|---|
| `$field` | a field of the row (stored or computed) |
| `$id`, `$display` | the row's id, its label |
| `$parent.name`, `$project.key` | a field of a linked row, through the parent (`parent` or the parent table's name) or a relation field; chains up to 5 links (`$parent.parent.name`) |
| `$parent`, `$project` | the linked row itself: its id in a comparison, its label in a text |
| `$today`, `$now` | the current date, date and time |
| `$me` | the row of the logged-in user (`me:` on the app) |

Computed fields, labels and filters may use all of them; a field's `default`
only the last three.

**Keywords.** A node is a mapping with a single key; its arguments are a list
(or a single value):

| | keywords | example |
|---|---|---|
| numbers | `add` `sub` `mul` `div` `mod` `round` | `{ div: [$attendees, $days] }`, `{ round: [$x, 2] }` |
| comparisons | `eq` `ne` `lt` `le` `gt` `ge`, `in`, `empty` | `{ lt: [$due, $today] }`, `{ in: [$status, [todo, doing]] }`, `{ empty: $owner }` |
| logic | `and` `or` `not`, `if`, `coalesce` | `{ if: [$late, late, ok] }`, `{ coalesce: [$days, 1] }` (first non-empty) |
| dates | `year` `month` `day` (numbers) | `{ year: $birth }`, `{ eq: [{ month: $due }, { month: $today }] }` |
| text | `concat`, `format` | `{ concat: [$key, "-", $number] }`, `{ format: "{first} {last}" }` |
| linked rows | `count` `sum` `mean` `min` `max` | `{ count: event }`, `{ sum: event.attendees }`, `{ sum: { of: issue.assignee, value: $points, where: { eq: [$status, done] } } }` |

In `of`, the linked table is written like a view path step (`issue.assignee`
when several relations lead here); in `value` and `where`, `$` refers to the
linked row.

**Types** are checked: fields are never converted, and literals take the type
of what they are compared or combined with (`{ eq: [$status, dnoe] }` is refused
when `dnoe` is not a value of `status`; `2026-12-01` against a date is a date).

- A condition (`bool`) compares with `true` / `false` (or `yes` / `no`, in any
  case): `filter: { late: true }`, or simply `filter: $late`.
- Dates: `add: [$due, 7]` and `sub: [$due, 7]` give dates, `sub: [$end, $start]`
  a number of days (same for datetimes); `year`, `month` and `day` give numbers.
- `concat` and `format` turn anything into text (a link shows the linked row's
  label); empty parts are left empty.
- An empty value propagates (`$a / $b` is empty when `$b` is empty or 0); in a
  condition it counts as false. Over no rows, `count` and `sum` give 0, `mean`,
  `min` and `max` are empty.

Field names `parent`, `display`, `today`, `now` and `me` are reserved (`$`
would be ambiguous), as are `id` and `parent_id`.

### Computed fields

Computed fields are not stored and are left out of forms; their type comes from
the expression (`type:` may confirm it, `type: url` makes a text a link).

```yaml
fields:
  fullname: { compute: "{first_name} {last_name}" }                      # a template
  map:      { type: url, compute: "https://www.openstreetmap.org/search?query={name} {city}" }
  per_day:  { compute: { div: [$attendees, $days] }, decimals: 0 }
  late:     { compute: { and: [{ lt: [$due, $today] }, { ne: [$status, done] }] } }   # a condition: Yes / No
  health:   { compute: { if: [$late, late, { if: [{ le: [$due, { add: [$today, 7] }] }, soon, ok] }] } }
  city:     { lookup: parent.city }           # short for compute: $parent.city
  events:   { count: event }                  # short for compute: { count: event }
  total:    { sum: event.attendees }          # short for compute: { sum: event.attendees }
```

- A text `compute` is a template (`{...}` like `format`; in a `type: url`, the
  values are URL-encoded); with `type: number`, a one-operator formula
  (`"attendees / days"`) is accepted too.
- A computed field takes the type of its expression: a lookup of an enum shows
  badges, of a URL a link; `decimals` rounds a number.
- Computed fields can use each other. Cycles are refused at startup with their
  path, and a chain holds at most **5** computed fields.

### Labels

`display` is the label of a row: a template or any expression.

```yaml
event:
  display: "{title} | {parent.display} | {year}"           # "Salon | Halle (Lyon) | 2026"
member:
  display: { if: [{ empty: $nick }, $name, { format: "{name} ({nick})" }] }
```

A link in a template shows the linked row's label (`{year}`, like
`{year.display}`). Labels can chain (a recursive `"{name} < {parent.display}"`
walks up the lineage, with a bounded depth). Without `display`, the label is the
first field (or the linked row's label when that field is a relation).

### Views

| type | |
|---|---|
| `list` | a table of rows |
| `split` | all rows of a `table` on the left, the selected record on the right (alias `details`) |
| `columns` | Finder-like columns along a `path`; selecting a row shows its children next; the last column opens records |
| `tree` | a nested tree along a `path` (recursion up to `max_depth`) |
| `board` | kanban: a column per value of an enum `column`; drag cards to change the value |

**Paths** (`columns`, `tree`): each step follows `parent` or a relation from the
previous one — `event` (found automatically when there is a single link) or
`event.year` (explicit). A recursive last table keeps going.

**Fields shown under items** (`columns`, `tree`, `split`): `fields: { site: [city] }`
per table, or a list for `split`.

**Boards** (`board`): one column per value of the stored enum field `column`
(in the order of its `values`, then "None" when the field may be empty), with
`fields` on the cards and `filter` / `sort` like lists. Dragging a card to
another column saves its new value; each column's Create button presets it.
Read-only users get no drag and drop.

```yaml
pipeline: { type: board, table: event, column: status, fields: [category, starts_at], sort: starts_at }
```

**Rows of `list` and `split` views:**

```yaml
active:
  type: list
  table: event
  columns: [display, status, parent, year]   # list: also `display` and `parent` keywords
  filter:
    status: { not: cancelled }               # value, [values], null, { not: ... }, { lt: ... }
    count(event): 0                          # number of linked rows
  sort: starts_at
  desc: true
  group: year                                # tabs, or a drop-down beyond 7 values
```

- `filter` is a condition: either the shorthand above (`field: value`, all must
  hold; relation values are ids; `{ not: x }` keeps empty values too;
  comparisons `lt` `le` `gt` `ge` `eq` `ne`), or an expression:

  ```yaml
  mine:    { type: board, table: issue, column: status, filter: { eq: [$assignee, $me] } }
  overdue: { type: list, table: issue, filter: { due: { lt: $today }, status: { not: done } } }
  triage:  { type: list, table: issue, filter: { or: [{ empty: $assignee }, { empty: $priority }] } }
  late:    { type: list, table: issue, filter: $late }
  ```

  A single key that is a keyword (and not a field of the table) is read as an
  expression: `{ year: 2026 }` filters on a field `year` when there is one.
- `group` adds an "All" tab plus one per value, with counts (enum order and
  badges, numbers in order, "None" last). The selected group is in the URL.
- In a `list`, `columns` lists fields; the row label and the parent come first
  unless the keywords `display` / `parent` place (or, if absent, hide) them.

Every table and column has a filter behind its search icon (Escape clears it);
table headers sort on click.

### Records

Clicking a row, a link to a record or the ↗ of a column item opens the record
in a **modal** (the URL keeps `?open=…`, so a reload reopens it; **Full page**
leaves the modal). A record shows its fields, then one table per link: its
children and the rows referencing it.

- **Create** — a form in a modal, with the parent prefilled from the context.
- **Edit** — the same form, prefilled; rows of recursive tables cannot be moved
  under themselves or a descendant.
- **Delete** — confirms with the impact: children are deleted with the record
  (recursively), rows referencing it only lose the link. One transaction.
- **Link** attaches an existing row (relation, or child of a recursive table);
  **×** unlinks it when the link is optional.

Without JavaScript, record links lead to full pages.

### Initial data

The `seed` file is loaded at startup into every app whose tables are all empty,
with the same validation as forms:

```yaml
org:                                    # app
  site:                                 # table, rows in order
    - { _id: lyon, name: Halle, city: Lyon }
  event:
    - { _parent: lyon, title: Kickoff, year: y2026, starts_at: 2026-03-01 09:30 }
```

`_id` names a row; `_parent` and relation fields refer to rows by name (defined
earlier). `scripts/seed/csv2seed.py` converts a CSV file to this format:

```bash
python3 scripts/seed/csv2seed.py sites.csv --app org --table site --id-column code > seed.yaml
python3 scripts/seed/csv2seed.py years.csv --app org --table year --id-column year --keep-id | tail -n +2 >> seed.yaml
```

(`--parent-column`, `--rename OLD=NEW`, `--skip COL`; delimiter and Excel BOM
are handled.)

`scripts/seed/dir2seed.py` builds it from a directory tree, one table per depth
(the folder name fills a field); links can point to any ancestor, standalone
tables (like years) are deduplicated, and `--recursive`, `--files` and `--set`
cover family trees, files and required values:

```bash
python3 scripts/seed/dir2seed.py venues --app org --level site:name --level year:year:- \
    --level "event:title:parent=site,year=year" --set event.status=planned > seed.yaml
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
app behind HTTPS in production.

### JSON API

Every app is available as JSON under `/api/`:

| request | |
|---|---|
| `GET /api` | apps the caller may use, with its access (`read` / `write`) |
| `GET /api/<app>` | schema: tables, parents, fields (type, label, required, computed, enum values, relation target) |
| `GET /api/<app>/<table>` | rows: `?limit=` (default 100, max 1000), `offset`, `sort`, `desc=true`, `parent=<id>`, `<field>=<value>` (checked like a view filter; empty = no value; conditions as `true` / `false`); answers `{total, limit, offset, rows}` |
| `GET /api/<app>/<table>/<id>` | one row |
| `POST /api/<app>/<table>` | create (201): `{"parent_id": 1, "fields": {"title": "…", "year": 2}}` |
| `PATCH /api/<app>/<table>/<id>` | change the given fields (and `parent_id`), keep the others |
| `DELETE /api/<app>/<table>/<id>` | delete with its children; answers `{deleted: {table: n}, unlinked: [...]}` |

A row is `{"id", "parent_id" (tables with a parent), "label", "fields": {...}}`;
computed fields are included and cannot be set; relations are ids;
conditions (`bool`) are `true` / `false`; `$me` is the token's user. Writes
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
like the pages. The demo's `bot` token is
`frw_6abbcf1b20a9c9ddbf55a0b1ade3f6c507d67dff21d3d5f33dc5f50308997355`:

```bash
curl -H "Authorization: Bearer frw_6abbcf1b20a9c9ddbf55a0b1ade3f6c507d67dff21d3d5f33dc5f50308997355" \
  "http://127.0.0.1:8080/api/org/event?status=planned&sort=starts_at"
```

### Storage

- Table `site` of app `org` is stored as `org_site`, with an `id`, a
  `parent_id` when it has a parent, and one column per stored field (relations
  are `REFERENCES`).
- Missing tables and columns are created at startup; nothing is ever dropped.
- URLs: `/a/<app>` (overview), `/a/<app>/v/<view>`, `/a/<app>/t/<table>`,
  `/a/<app>/t/<table>/<id>`.

### Development

```bash
cargo test          # unit tests, then end-to-end tests of the demo (tests/demo.rs)
cargo clippy        # no warnings expected
cargo fmt           # rustfmt.toml: 120 columns
scripts/smoke.sh    # quick check of the built binary (--release for the release build)
cargo run -- --help
```

| | |
|---|---|
| `src/config.rs` | YAML model; loading in steps: structure, expressions (parsed, then type-checked), validation; paths and links |
| `src/expr.rs` | expressions: parsing from YAML, type checking, translation to SQL (one table alias per nesting level) |
| `src/db.rs` | schema sync, reads (with labels and computed fields from `expr.rs`), writes, cascading deletes |
| `src/auth.rs`, `src/seed.rs` | password hashes and sessions; initial data |
| `src/web/mod.rs` | state, routes, access and origin checks, errors, layout |
| `src/web/views.rs` | pages: home, overview, list / columns / split / tree views, record pages |
| `src/web/render.rs` | values, table cards, item columns, record content |
| `src/web/forms.rs` | create / edit / delete / link dialogs and their POST handlers |
| `src/web/api.rs` | the JSON API and its token authentication |
| `src/web/session.rs`, `src/web/assets.rs` | login / logout; assets and icons |
| `src/assets/` | `app.css`, `app.js`, `themes/*.css`, `icon.svg` — compiled into the binary, served under `/assets/` with a content hash |
| `src/lib.rs`, `src/main.rs` | `firerow::open` (config, database, router); the command line |
| `tests/demo.rs` | end-to-end tests on a fresh copy of the demo, through the router in memory: pages, forms, access rights, origin and redirect checks, board moves, API |
| `scripts/smoke.sh` | starts the built binary on the demo and checks a few pages and API calls |
| `scripts/seed/` | `csv2seed.py`, `dir2seed.py`: seed YAML from CSV files or a directory tree |

Every redirect target taken from a request goes through `local_path` (no
open redirect), and POST requests from another origin are refused.
