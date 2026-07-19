#!/usr/bin/env bash
#
# End-to-end scenarios, run INSIDE the container against the real binary.
#
# Everything here is hermetic: no scenario reaches an external venue, so the
# suite is deterministic and can run in CI with no network. The CLI paths check
# argument handling and exit codes; the server paths start the control plane on
# loopback and drive it over HTTP exactly as an operator or the CLI would.
#
# Exits 0 iff every scenario passed.

set -uo pipefail

QUANT=/usr/local/bin/quant
DATA=/tmp/quant-data
TOKEN=e2e-token
BASE=http://127.0.0.1:8088
SERVER_PID=""

pass=0
fail=0
ok()  { echo "  ✓ $1"; pass=$((pass + 1)); }
bad() { echo "  ✗ $1"; fail=$((fail + 1)); }

# Run a command, asserting its exit code. Usage: expect_exit <desc> <code> <cmd...>
expect_exit() {
    local desc=$1 want=$2
    shift 2
    "$@" >/tmp/out 2>&1
    local got=$?
    if [ "$got" = "$want" ]; then
        ok "$desc (exit $got)"
    else
        bad "$desc (wanted exit $want, got $got)"
        sed 's/^/      /' /tmp/out
    fi
}

# Assert an HTTP status code. Usage: expect_status <desc> <code> <curl-args...>
expect_status() {
    local desc=$1 want=$2
    shift 2
    local got
    got=$(curl -s -o /dev/null -w '%{http_code}' "$@")
    if [ "$got" = "$want" ]; then
        ok "$desc (HTTP $got)"
    else
        bad "$desc (wanted HTTP $want, got $got)"
    fi
}

cleanup() {
    [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null
    wait "$SERVER_PID" 2>/dev/null
}
trap cleanup EXIT

echo "quant e2e — $($QUANT --version 2>/dev/null || echo 'version unavailable')"
mkdir -p "$DATA"

# ---------------------------------------------------------------------------
echo
echo "== CLI =="
# ---------------------------------------------------------------------------

expect_exit "help exits cleanly" 0 "$QUANT" --help
expect_exit "version exits cleanly" 0 "$QUANT" --version
expect_exit "bash completions generate" 0 "$QUANT" completions bash
# A bare command shows help rather than a bare error (clap exits 2).
expect_exit "a bare invocation shows help" 2 "$QUANT"
expect_exit "the fetch alias resolves" 0 "$QUANT" backfill fetch --help
expect_exit "backfill status on an empty catalogue" 0 \
    env QUANT_DATA_DIR="$DATA" "$QUANT" backfill status

# An instrument with no '-' is not a valid symbol: VALIDATION (exit 10).
expect_exit "an invalid instrument is refused" 10 \
    env QUANT_DATA_DIR="$DATA" "$QUANT" backfill run NOTPAIR --from 2024-01-01 --to 2024-01-02
# A timeframe the venue never offers: VALIDATION (exit 10).
expect_exit "an unknown timeframe is refused" 10 \
    env QUANT_DATA_DIR="$DATA" "$QUANT" backfill run BTC-USD --tf 3h --from 2024-01-01 --to 2024-01-02
# An unknown venue: VALIDATION (exit 10).
expect_exit "an unknown venue is refused" 10 \
    env QUANT_DATA_DIR="$DATA" "$QUANT" backfill run BTC-USD --venue nasdaq --from 2024-01-01 --to 2024-01-02

# ---------------------------------------------------------------------------
echo
echo "== control plane =="
# ---------------------------------------------------------------------------

# No bots and no signal sources: the live feed never starts, so the HTTP surface
# is fully exercisable without touching a venue. Loopback bind, so the no-TLS
# guard permits it.
QUANT_TOKEN="$TOKEN" QUANT_DATA_DIR="$DATA" "$QUANT" serve --bind 127.0.0.1:8088 \
    >/tmp/serve.log 2>&1 &
SERVER_PID=$!

# Wait for readiness.
up=""
for _ in $(seq 1 50); do
    if curl -sf "$BASE/health" >/dev/null 2>&1; then
        up=1
        break
    fi
    sleep 0.2
done
if [ -n "$up" ]; then
    ok "server is reachable on loopback"
else
    bad "server never became ready"
    sed 's/^/      /' /tmp/serve.log
    echo "e2e: $pass passed, $fail failed"
    exit 1
fi

# Auth is mandatory — an unauthenticated read is refused.
expect_status "an unauthenticated request is 401" 401 "$BASE/jobs"

# Submit a verify job and poll it to completion.
submit=$(curl -s -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
    -d '{"type":"verify","symbol":"BTC-USD","timeframe":"1h"}' "$BASE/jobs")
id=$(echo "$submit" | jq -r '.id // empty')
if [ -n "$id" ]; then
    ok "verify job accepted ($id)"
else
    bad "verify job was not accepted: $submit"
fi

state=""
rec=""
for _ in $(seq 1 50); do
    rec=$(curl -s -H "Authorization: Bearer $TOKEN" "$BASE/jobs/$id")
    state=$(echo "$rec" | jq -r '.state // empty')
    case "$state" in
        SUCCEEDED | PARTIAL | FAILED) break ;;
    esac
    sleep 0.2
done
if [ "$state" = "SUCCEEDED" ]; then
    ok "verify job reached SUCCEEDED"
else
    bad "verify job ended in state '$state': $rec"
fi

# An empty catalogue is clean and holds zero bars.
bars=$(echo "$rec" | jq -r '.result.bars // empty')
clean=$(echo "$rec" | jq -r '.result.clean // empty')
if [ "$bars" = "0" ] && [ "$clean" = "true" ]; then
    ok "empty catalogue verifies clean with 0 bars"
else
    bad "unexpected verify result (bars=$bars clean=$clean)"
fi

# It is listed.
listed=$(curl -s -H "Authorization: Bearer $TOKEN" "$BASE/jobs" | jq -r '.jobs | length')
if [ "$listed" -ge 1 ] 2>/dev/null; then
    ok "the job is listed ($listed total)"
else
    bad "job listing was empty"
fi

# Error paths.
expect_status "an unknown job type is 400" 400 \
    -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
    -d '{"type":"teleport"}' "$BASE/jobs"
expect_status "an unknown job id is 404" 404 \
    -H "Authorization: Bearer $TOKEN" "$BASE/jobs/job_does_not_exist"

# ---------------------------------------------------------------------------
echo
echo "e2e: $pass passed, $fail failed"
[ "$fail" -eq 0 ]
