# CLI — Exit Codes

> Part of the [CLI](index.md) section. See the [docs index](../../index.md).

## Exit codes map to status namespaces

The payoff for the status-code catalogue: scripts branch on *why*.

| Exit | Meaning |
|---|---|
| `0` | Success |
| `1` | Unexpected error |
| `2` | Usage error |
| `10` | `VALIDATION.*` — rejected at submission |
| `20` | `RISK.*` — refused by the gate |
| `30` | `VENUE.*` — external (check `retryable`) |
| `40` | `LIVE.*` — a live-trading gate blocked it |
| `41` | Auth failure — *not yet mapped* |
| `50` | `COMMAND.NO_MATCH` — selector matched nothing — *not yet mapped* |

`0`, `10`, `20`, `30`, `40` are implemented in `src/core/error.rs`; everything
else currently exits `1`, except usage errors, where `2` comes from clap.

```bash
quant ctl flatten --all || case $? in
  30) sleep 5; exec "$0" ;;              # venue down — retry
  20) notify "risk refused the flatten" ;;
  *)  notify "FLATTEN FAILED"; exit 1 ;;
esac
```
