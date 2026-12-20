#!/usr/bin/env bash
# Quick check of the built binary: it starts on the events example, serves pages to a
# logged-in user and answers the API. The full end-to-end tests are in
# tests/demo.rs (`cargo test`); this script checks what they cannot: the real
# executable, its listener and its startup.
#
#   scripts/smoke.sh            # debug build
#   scripts/smoke.sh --release  # release build
set -u
cd "$(dirname "$0")/.." || exit 1
profile=debug
[ "${1:-}" = --release ] && profile=release
cargo build --quiet ${1:+"$1"} || exit 1
tmp=$(mktemp -d)
trap 'kill "$pid" 2>/dev/null; rm -rf "${tmp:?}"' EXIT
cp examples/events/events.yaml examples/events/events.seed.yaml "$tmp/"
"./target/$profile/firerow" "$tmp/events.yaml" > "$tmp/server.log" 2>&1 &
pid=$!
B=http://127.0.0.1:8080
for _ in $(seq 50); do curl -s -o /dev/null $B/login && break; sleep 0.1; done

fail=0
check() { if [ "$2" != "$3" ]; then echo "FAIL $1: got '$2', want '$3'"; fail=1; fi; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
T="Authorization: Bearer frw_6abbcf1b20a9c9ddbf55a0b1ade3f6c507d67dff21d3d5f33dc5f50308997355"

curl -s -c "$tmp/admin.txt" -o /dev/null -X POST $B/login -d username=admin -d password=admin
check "login page" "$(code $B/login)" 200
check "anonymous" "$(code $B/a/org)" 303
check "page" "$(code -b "$tmp/admin.txt" $B/a/events/v/events)" 200
check "assets" "$(code $B/assets/app.css)" 200
check "api" "$(code -H "$T" $B/api/events/event/1)" 200
check "api write" "$(code -H "$T" -H 'content-type: application/json' -X PATCH $B/api/events/event/1 -d '{"fields":{"days":9}}')" 200

# `firerow check`: fine on the database just created, refused after a renaming.
bin="./target/$profile/firerow"
check "firerow check" "$("$bin" check "$tmp/events.yaml" > /dev/null; echo $?)" 0
sed -e 's/^          website:/          site_url:/' -e 's/"{website}"/"{site_url}"/' "$tmp/events.yaml" > "$tmp/renamed.yaml"
check "firerow check (renamed)" "$("$bin" check "$tmp/renamed.yaml" > "$tmp/renamed.txt"; echo $?)" 1
check "firerow check (renamed) says why" "$(grep -c "'site_url' is new: renamed?" "$tmp/renamed.txt")" 1

# Export, then import the same rows: found by their key, nothing changes.
"$bin" export "$tmp/events.yaml" -o "$tmp/export.yaml" 2> /dev/null
check "export" "$(grep -c '^    - ' "$tmp/export.yaml")" 30
check "import (again)" "$("$bin" import "$tmp/events.yaml" "$tmp/export.yaml" 2> /dev/null | grep -vc unchanged)" 0
sed 's/budget: 245000/budget: 250000/' "$tmp/export.yaml" > "$tmp/changed.yaml"
check "import --dry-run" "$("$bin" import "$tmp/events.yaml" "$tmp/changed.yaml" --dry-run 2> /dev/null | grep -c '1 updated')" 1
check "import (dry run changed nothing)" "$("$bin" export "$tmp/events.yaml" 2> /dev/null | grep -c 250000)" 0

if [ $fail = 0 ]; then echo "smoke test passed"; else echo "smoke test FAILED:"; cat "$tmp/server.log"; exit 1; fi
