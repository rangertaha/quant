#!/usr/bin/env bash
# Enforce the TIERED coverage policy from docs/operate/testing.md.
#
# `cargo llvm-cov`'s own --fail-under flags are a single workspace-wide number;
# our policy is per-module (money paths 100%, network adapters 85%, …). So we
# read the per-file report, aggregate line/region counts per top-level src/
# module, and check each against its tier. Fails listing exactly which module
# is under, which a flat gate cannot tell you.
set -euo pipefail

# Tier thresholds — "min_lines min_regions" — mirroring docs/operate/testing.md.
tier() {
  case "$1" in
    core)     echo "100 100" ;;  # domain types + status catalogue
    engine)   echo "100 100" ;;  # the money paths — nothing untested
    store)    echo "100 95"  ;;  # durability and replay
    data)     echo "95 90"   ;;  # catalogue, indicators, query
    script)   echo "95 90"   ;;  # the Rhai host API
    strategy) echo "95 90"   ;;  # plugins/strategy — hand-written strategies (script tier)
    backtest) echo "95 90"   ;;  # the backtest engine (data tier)
    data_source)   echo "85 80" ;;  # plugins/data_source — network error paths need fault injection
    signal_source) echo "85 80" ;;  # plugins/signal_source — http/ws sources, network-bound like a venue
    broker)        echo "85 80" ;;  # plugins/broker — live HMAC broker, network-bound
    server)   echo "90 85"   ;;  # handlers, supervisor, jobs
    notifier) echo "90 85"   ;;  # plugins/notifier — a control-plane plugin (server tier)
    main)     echo "90 85"   ;;  # the CLI binary
    *)        echo "90 85"   ;;  # default for any new module
  esac
}

report=$(${CARGO:-cargo} llvm-cov --workspace 2>/dev/null)

declare -A LT LM RT RM
while read -r file rtot rmiss _rcov _ftot _fmiss _fcov ltot lmiss _rest; do
  case "$file" in
    *.rs) : ;;                       # a per-file row
    *) continue ;;                    # header, separator, TOTAL
  esac
  [[ "$rtot" =~ ^[0-9]+$ && "$ltot" =~ ^[0-9]+$ ]] || continue
  dir="${file%%/*}"
  [ "$dir" = "$file" ] && dir="main"  # main.rs has no directory
  # Plugins are graded per KIND, not lumped under one `plugins/` tier — a network
  # data_source and a hand-written strategy have different coverage expectations.
  # Plugins live at plugins/<group>/<kind>/… (group = ingress|egress|process);
  # strip both the `plugins/` prefix and the direction group to reach the KIND.
  if [ "$dir" = "plugins" ]; then
    rest="${file#plugins/}"; rest="${rest#*/}"; dir="${rest%%/*}"
  fi
  LT[$dir]=$(( ${LT[$dir]:-0} + ltot ));  LM[$dir]=$(( ${LM[$dir]:-0} + lmiss ))
  RT[$dir]=$(( ${RT[$dir]:-0} + rtot ));  RM[$dir]=$(( ${RM[$dir]:-0} + rmiss ))
done <<< "$report"

fail=0
printf "%-10s %8s %8s   %-8s %s\n" MODULE LINES REGIONS TIER ""
for dir in $(printf '%s\n' "${!LT[@]}" | sort); do
  read -r min_l min_r <<< "$(tier "$dir")"
  lt=${LT[$dir]}; lm=${LM[$dir]}; rt=${RT[$dir]}; rm=${RM[$dir]}
  # coverage as an integer in hundredths of a percent (98.81% -> 9881)
  lcov=$(( lt > 0 ? (lt-lm)*10000/lt : 10000 ))
  rcov=$(( rt > 0 ? (rt-rm)*10000/rt : 10000 ))
  status="ok"
  if [ "$lcov" -lt $((min_l*100)) ] || [ "$rcov" -lt $((min_r*100)) ]; then
    status="UNDER"; fail=1
  fi
  printf "%-10s %5d.%02d%% %5d.%02d%%   >=%d/%-3d %s\n" \
    "$dir" $((lcov/100)) $((lcov%100)) $((rcov/100)) $((rcov%100)) "$min_l" "$min_r" "$status"
done

if [ "$fail" -ne 0 ]; then
  echo "coverage-check: FAIL — module(s) below their tier (see docs/operate/testing.md)"
  exit 1
fi
echo "coverage: every module meets its tier"
