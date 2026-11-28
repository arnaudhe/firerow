#!/usr/bin/env bash
# End-to-end smoke test against the demo: every page answers, every action
# works, access rights hold. Runs the demo in a temporary copy (port 8080).
#
#   scripts/smoke.sh
set -u
cd "$(dirname "$0")/.." || exit 1
cargo build --quiet || exit 1
tmp=$(mktemp -d)
trap 'kill "$pid" 2>/dev/null; rm -rf "$tmp"' EXIT
cp examples/demo.yaml examples/demo.seed.yaml "$tmp/"
./target/debug/firerow "$tmp/demo.yaml" > "$tmp/server.log" 2>&1 &
pid=$!
for _ in $(seq 50); do curl -s -o /dev/null http://127.0.0.1:8080/login && break; sleep 0.1; done

B=http://127.0.0.1:8080 A="$tmp/admin.txt" U="$tmp/user.txt" fail=0
check() { if [ "$2" != "$3" ]; then echo "FAIL $1: got '$2', want '$3'"; fail=1; fi; }
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
post() { curl -s -o /dev/null -w '%{redirect_url}' -b "$A" -X POST "$B$1" "${@:2}"; }

curl -s -c "$A" -o /dev/null -X POST $B/login -d username=admin -d password=admin
curl -s -c "$U" -o /dev/null -X POST $B/login -d username=user -d password=user

for u in / /a/org /a/family /a/org/v/sites "/a/org/v/sites?sel=1" "/a/org/v/sites?sel=1,1" /a/org/v/years \
  /a/org/v/sites_tree "/a/org/v/staff?sel=1,2" /a/org/v/venues "/a/org/v/venues?sel=2&g=x" /a/org/v/members \
  "/a/org/v/members?g=limited" /a/org/v/events "/a/org/v/events?g=planned" /a/org/v/active /a/org/t/site \
  /a/org/t/event /a/org/t/event/1 "/a/org/t/site/1?partial=1&back=/a/org/v/sites" /a/family/v/family \
  /a/family/v/people "/a/family/v/people?sel=3" /a/family/v/youngest "/a/family/v/genealogy?sel=1,3" \
  /a/family/t/person/3 /assets/app.css /assets/app.js /assets/icon.svg; do
  check "GET $u" "$(code -b "$A" "$B$u")" 200
done
check "unknown table" "$(code -b "$A" $B/a/org/t/nope)" 404
check "unknown record" "$(code -b "$A" $B/a/org/t/site/999)" 404
check "anonymous" "$(code $B/a/org)" 303
check "no access" "$(code -b "$U" $B/a/family)" 403
check "read-only reads" "$(code -b "$U" $B/a/org/v/events)" 200
check "read-only writes" "$(code -b "$U" -X POST $B/a/org/create/site -d name=X)" 403
check "cross-site POST" "$(code -b "$A" -H 'Origin: http://evil.example' -X POST $B/a/org/create/site -d name=X)" 403
check "open redirect" "$(post /a/org/create/site -d name=X --data-urlencode '_return=/\evil.example')" "$B/a/org/t/site"
check "create" "$(post /a/org/create/site -d name=Test -d city=Nantes -d _return=/a/org/t/site)" "$B/a/org/t/site"
check "invalid value" "$(post /a/org/create/event -d _parent=1 -d title=T -d year=1 -d status=bogus -d _return=/a/org/t/event | grep -c error=)" 1
check "update" "$(post /a/org/update/site/5 -d name=Test2 -d city=Nantes -d _return=/a/org/t/site/5)" "$B/a/org/t/site/5"
check "no cycle" "$(post /a/family/update/person/1 -d _parent=13 -d name=Jean -d _return=/a/family/t/person/1 | grep -c error=)" 1
check "link" "$(post /a/family/link/person -d _row=8 -d _col=parent_id -d _to=2 -d _return=/a/family/t/person/2)" "$B/a/family/t/person/2"
check "unlink" "$(post /a/family/unlink/person/8 -d _col=parent_id -d _return=/a/family/t/person/2)" "$B/a/family/t/person/2"
check "required link" "$(post /a/org/unlink/event/1 -d _col=year -d _return=/a/org/t/event/1 | grep -c error=)" 1
check "delete" "$(post /a/org/delete/site/2 -d _return=/a/org/t/site)" "$B/a/org/t/site"
check "cascade" "$(code -b "$A" $B/a/org/t/event/5)" 404
check "saved" "$(curl -s -b "$A" $B/a/org/t/site | grep -c Test2)" 1

# API (demo token of the API-only user `bot`)
T="Authorization: Bearer frw_6abbcf1b20a9c9ddbf55a0b1ade3f6c507d67dff21d3d5f33dc5f50308997355"
J="content-type: application/json"
check "api no auth" "$(code $B/api)" 401
check "api bad token" "$(code -H 'Authorization: Bearer frw_x' $B/api)" 401
check "api apps" "$(code -H "$T" $B/api)" 200
check "api schema" "$(code -H "$T" $B/api/org)" 200
check "api list" "$(curl -s -H "$T" "$B/api/org/event?status=planned&limit=1" | grep -co '"limit":1,"offset":0,"rows":\[{')" 1
check "api get" "$(code -H "$T" $B/api/org/event/1)" 200
check "api create" "$(code -H "$T" -H "$J" -X POST $B/api/org/event -d '{"parent_id":1,"fields":{"title":"API","year":1,"status":"planned"}}')" 201
check "api invalid" "$(code -H "$T" -H "$J" -X POST $B/api/org/event -d '{"parent_id":1,"fields":{"title":"x","year":1,"status":"bogus"}}')" 400
check "api bad json" "$(code -H "$T" -H "$J" -X POST $B/api/org/event -d '{"nope":1}')" 400
check "api patch" "$(curl -s -H "$T" -H "$J" -X PATCH $B/api/org/event/1 -d '{"fields":{"days":9}}' | grep -o '"days":9')" '"days":9'
check "api read-only" "$(code -H "$T" -H "$J" -X POST $B/api/family/person -d '{"fields":{"name":"X"}}')" 403
check "api delete" "$(code -H "$T" -X DELETE $B/api/org/event/1)" 200
check "api gone" "$(code -H "$T" $B/api/org/event/1)" 404

if [ $fail = 0 ]; then echo "smoke test passed"; else echo "smoke test FAILED (log: $tmp/server.log)"; exit 1; fi
