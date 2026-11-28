#!/usr/bin/env python3
"""Convert a CSV file into firerow seed YAML (stdlib only).

    python3 scripts/seed/csv2seed.py sites.csv --app org --table site --id-column code > seed.yaml

The header row gives the field names. Empty cells are left out. Options:
  --id-column COL      use COL as the seed key (`_id`), for later references
  --keep-id            also keep the --id-column as a field (e.g. `year` both as
                       `_id` and as the `year` field), renamed by --rename if given
  --parent-column COL  use COL as the parent key (`_parent`, an `_id` of the parent table)
  --rename OLD=NEW     rename a column (repeatable), e.g. --rename "Nom=name"
  --skip COL           drop a column (repeatable)
  --delimiter ';'      CSV delimiter (default: auto-detected)

Relation fields refer to other rows by their `_id`: put those keys in the CSV.
Several outputs can be concatenated per app by hand, tables in dependency order.
Each row is written as a JSON object, which is valid YAML.
"""
import argparse
import csv
import json
import sys


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("csv")
    p.add_argument("--app", required=True)
    p.add_argument("--table", required=True)
    p.add_argument("--id-column")
    p.add_argument("--keep-id", action="store_true")
    p.add_argument("--parent-column")
    p.add_argument("--rename", action="append", default=[], metavar="OLD=NEW")
    p.add_argument("--skip", action="append", default=[], metavar="COL")
    p.add_argument("--delimiter")
    p.add_argument("--encoding", default="utf-8-sig")  # strips Excel's BOM
    a = p.parse_args()

    renames = dict(r.split("=", 1) for r in a.rename)
    special = {a.id_column: "_id", a.parent_column: "_parent"}
    if a.keep_id and not a.id_column:
        p.error("--keep-id needs --id-column")

    with open(a.csv, newline="", encoding=a.encoding) as f:
        sample = f.read(4096)
        f.seek(0)
        delimiter = a.delimiter or csv.Sniffer().sniff(sample, delimiters=",;\t|").delimiter
        reader = csv.DictReader(f, delimiter=delimiter)
        out = sys.stdout
        out.write(f"{a.app}:\n  {a.table}:\n")
        count = 0
        for line, row in enumerate(reader, start=2):
            item = {}
            for col, value in row.items():
                if col is None or col in a.skip:
                    continue  # extra cells without header, or skipped column
                value = (value or "").strip()
                if not value:
                    continue
                if col in special:
                    item[special[col]] = value
                    if not (a.keep_id and col == a.id_column):
                        continue
                item[renames.get(col, col).strip()] = value
            if not item:
                continue
            # Keys first, for readability.
            ordered = {k: item.pop(k) for k in ("_id", "_parent") if k in item} | item
            out.write(f"    - {json.dumps(ordered, ensure_ascii=False)}\n")
            count += 1
    print(f"{count} rows from {a.csv} (delimiter {delimiter!r})", file=sys.stderr)


if __name__ == "__main__":
    main()
