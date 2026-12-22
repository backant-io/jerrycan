#!/usr/bin/env bash
# Nested GraphQL on the reference app: scaffold, build, links, gateway, one query.  Run: REPO=<path of jerrycan> bash ci.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); repo=${REPO:-$(cd "$here/../.." && pwd)}; work=$(mktemp -d); fx=$repo/conformance/eval/fixtures/reference
export JERRYCAN_FRAMEWORK_DEP="jerrycan = { path = \"$repo/crates/jerrycan\", default-features = false }"
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$repo/target/gateway-app}
app=${APP:-127.0.0.1:8000}; port=${PORT:-4000}

cli=${JERRYCAN:-}; [ -n "$cli" ] || { cargo build --manifest-path "$repo/Cargo.toml" -p jerrycan; cli=$CARGO_TARGET_DIR/debug/jerrycan; }
"$cli" new "$work/app" --design "$repo/conformance/designs/reference-slice.design.json"
for m in users workspaces leads api-keys billing integrations; do cp "$fx/${m}_handlers.rs" "$work/app/crates/routes/$m/src/handlers.rs"; done
for m in api-keys integrations; do cp "$fx/${m}_deps.rs" "$work/app/crates/routes/$m/src/deps.rs"; done
for j in expire_trials overdue_callbacks; do cp "$fx/jobs_$j.rs" "$work/app/crates/jobs/src/$j.rs"; done
perl -pi -e 's/"oauth", "realtime"\]/"oauth", "realtime", "mock-idp"]/' "$work/app/Cargo.toml"
(cd "$work/app" && cargo build -p app)

cd "$here"
python3 -I links.py "$work/app/design.json" "$work/app/openapi.json" > "$work/openapi.json"
npm ci --no-audit --no-fund
trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
JERRYCAN_ADDR=$app JERRYCAN_SECRET=ci-only-secret-of-32-characters-or-more JERRYCAN_DATABASE_URL="sqlite://$work/app.db?mode=rwc" "$CARGO_TARGET_DIR/debug/app" &
APP_URL=http://$app OPENAPI=$work/openapi.json PORT=$port NODE_ENV=production node gateway.mjs &
node test.mjs "http://$app" "http://127.0.0.1:$port"
