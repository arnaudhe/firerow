#!/usr/bin/env python3
"""Build firerow seed YAML from a directory tree (stdlib only).

Each depth of folders is a table; the folder name fills one field:

    venues/
      Halle Tony Garnier/          -> site  (name)
        2026/                      -> year  (year)     one row per distinct year
          Salon du velo/           -> event (title)    child of the site, linked to the year

    python3 scripts/seed/dir2seed.py venues --app org \\
        --level site:name \\
        --level year:year:- \\
        --level "event:title:parent=site,year=year" \\
        --set event.status=planned > seed.yaml

--level TABLE:FIELD[:LINKS]   one per depth, from the top. LINKS (comma separated):
    parent           `_parent` = the row of the level just above (the default)
    parent=TABLE     `_parent` = the nearest ancestor row of TABLE
    FIELD=TABLE      relation FIELD = the nearest ancestor row of TABLE
    -                no link: a standalone table, folders with the same name
                     (anywhere) make a single row
--recursive          the last level repeats at any depth (person > children > ...)
--files TABLE:FIELD  also make a row of TABLE for each file (FIELD = file name),
                     child of its folder's row
--set TABLE.FIELD=VALUE   a value for every row of TABLE (e.g. a required field)
--hidden             include names starting with "." (skipped by default)

Rows are written as JSON objects, which is valid YAML. Several apps or trees
can be concatenated by hand (drop the first line of the next output).
"""
import argparse
import json
import os
import re
import sys
import unicodedata


def parse_level(spec):
    parts = spec.split(":")
    if len(parts) not in (2, 3) or not all(parts[:2]):
        sys.exit(f"--level {spec!r}: expected TABLE:FIELD[:LINKS]")
    table, field = parts[0], parts[1]
    links = parts[2] if len(parts) == 3 else "parent"
    if links == "-":
        return {"table": table, "field": field, "links": [], "standalone": True}
    parsed = []
    for link in links.split(","):
        name, _, target = link.strip().partition("=")
        parsed.append((name, target or None))  # target None: the level just above
    return {"table": table, "field": field, "links": parsed, "standalone": False}


def key_for(*parts):
    """A seed key (`_id`) from path parts: readable, unique, no odd characters."""
    ascii_text = unicodedata.normalize("NFKD", "_".join(parts)).encode("ascii", "ignore").decode()
    return re.sub(r"[^A-Za-z0-9_]+", "_", ascii_text).strip("_").lower() or "root"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("root")
    p.add_argument("--app", required=True)
    p.add_argument("--level", action="append", required=True, metavar="TABLE:FIELD[:LINKS]")
    p.add_argument("--recursive", action="store_true")
    p.add_argument("--files", metavar="TABLE:FIELD")
    p.add_argument("--set", action="append", default=[], metavar="TABLE.FIELD=VALUE")
    p.add_argument("--hidden", action="store_true")
    a = p.parse_args()

    levels = [parse_level(s) for s in a.level]
    defaults = {}
    for s in a.set:
        target, _, value = s.partition("=")
        table, _, field = target.partition(".")
        if not (table and field and _):
            sys.exit(f"--set {s!r}: expected TABLE.FIELD=VALUE")
        defaults.setdefault(table, {})[field] = value
    files_table = files_field = None
    if a.files:
        files_table, _, files_field = a.files.partition(":")
        if not files_field:
            sys.exit("--files: expected TABLE:FIELD")

    rows = {}  # table -> list of rows, in the order tables first appear
    seen = set()  # keys of standalone rows already written

    def add(table, row):
        rows.setdefault(table, []).append({**row, **defaults.get(table, {})})

    def visible(name):
        return a.hidden or not name.startswith(".")

    def walk(path, depth, ancestors):
        """ancestors: list of (table, key) from the top down."""
        try:
            entries = sorted(os.scandir(path), key=lambda e: e.name.lower())
        except OSError as e:
            print(f"skipped {path}: {e}", file=sys.stderr)
            return
        level = levels[depth] if depth < len(levels) else (levels[-1] if a.recursive else None)
        for entry in entries:
            if not visible(entry.name):
                continue
            if entry.is_dir(follow_symlinks=False) and level:
                name = entry.name
                if level["standalone"]:
                    key = key_for(level["table"], name)
                    if key not in seen:
                        seen.add(key)
                        add(level["table"], {"_id": key, level["field"]: name})
                else:
                    # From the whole path: unique even for same names under different folders.
                    key = key_for(level["table"], os.path.relpath(entry.path, a.root))
                    row = {"_id": key}
                    for link, target in level["links"]:
                        if target is None:
                            ref = ancestors[-1][1] if ancestors else None
                        else:
                            ref = next((k for t, k in reversed(ancestors) if t == target), None)
                        if ref is None:
                            continue  # a root: no parent
                        row["_parent" if link == "parent" else link] = ref
                    row[level["field"]] = name
                    add(level["table"], row)
                walk(entry.path, depth + 1, ancestors + [(level["table"], key)])
            elif entry.is_file(follow_symlinks=False) and files_table and ancestors:
                add(files_table, {"_parent": ancestors[-1][1], files_field: entry.name})

    walk(a.root, 0, [])
    out = sys.stdout
    out.write(f"{a.app}:\n")
    for table, table_rows in rows.items():
        out.write(f"  {table}:\n")
        for row in table_rows:
            out.write(f"    - {json.dumps(row, ensure_ascii=False)}\n")
    print(", ".join(f"{len(r)} {t}" for t, r in rows.items()) or "no rows", file=sys.stderr)


if __name__ == "__main__":
    main()
