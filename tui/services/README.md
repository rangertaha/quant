# `services/` — one TOML per service

The task/service manager reads this directory: **one file per service, and the
name is the file stem**, not a field. `gen.toml` is `gen`. Duplicate names are
impossible because filenames are, and a service cannot be renamed into
disagreeing with its own identity.

See [docs/planning/task-manager.md](../docs/planning/task-manager.md) for the
schema and the model. **The manager itself is not built yet** — these files are
the reference shape it will read, and `gen.py` runs perfectly well on its own in
the meantime:

```sh
python3 services/gen.py --count 1000 --seed 7 --rate 50 | head
python3 services/gen.py --once > /tmp/universe.ndjson   # one tick each, then exit
```

## `gen` — endless synthetic market data

A thousand instruments across ten asset classes, forty venues and every ISO 4217
currency, ticking forever. It exists so the console can be developed and
demonstrated against a busy tape with no engine, no exchange and no network.

The universe is **composed from real market structure rather than listed**: the
currency codes and their minor units, venue MICs, the symbol shapes each class
actually uses. That is where the value is — a JPY quote has no decimal places, a
KWD has three, a bond's yield moves against its price, an option's symbol is
structured data, a perp has funding and spot does not. Fake numbers are fine;
fake *shapes* teach a renderer the wrong lesson.

It is **seeded and prints its seed**, so a bug seen once can be seen again.

### Controlling it while it runs

Every action in `gen.toml` writes one line to the process's stdin. Until the
manager exists you can do the same by hand:

```sh
printf 'rate 200\nonly fx\nshock -8\nstatus\n' | python3 services/gen.py --count 1000
```

| Action | Line | What it does |
|---|---|---|
| Pause / Resume | `pause`, `resume` | stop and start the tape |
| Ticks per second | `rate 200` | floored at 0.1, capped at 5000 |
| Shock every price | `shock -8` | a market-wide move, for testing alerts |
| Emit one class | `only fx`, `only all` | narrow the tape |
| New universe | `reseed [n]` | a fresh seed without restarting |
| Status | `status` | count, rate, seed, class — to stderr |

An unrecognised command is **reported on stderr**, never ignored: a control
channel that silently drops what it does not understand is worse than none,
because the operator sees the action fire and nothing happen.

### The contract

- **stdout** is data, one JSON object per line, flushed per line. Nothing else
  is ever written there — a stray sentence in stdout corrupts a row.
- **stderr** is for humans; the manager shows it as task-log rows.
- **stdin** is the control channel, watched and never blocked on. A service that
  stops producing while it waits for a command it may never get looks hung.
- **Standard library only.** A service that needs `pip install` before it starts
  is one that will be found broken on the machine where it matters.
