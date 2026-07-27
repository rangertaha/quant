# e2e — end-to-end fixtures

Scripts that populate a real data source with fake-but-plausible market data, so
the console (and the engine) can be driven end to end against something that
behaves like a venue rather than against a mock inside the binary.

One script per transport. All of them carry the **same** data from the same
generator, so pointing the console at SQLite and at SSE should show the same
board — which is what lets you tell a transport bug from a console bug.

| Script | Feeds | Console source kind |
|---|---|---|
| `scripts/sqlite.py` | a SQLite `.db` file | `sqlite` |
| `scripts/rest.py` | a REST JSON endpoint | `http` |
| `scripts/sse.py` | a Server-Sent Events stream | `sse` |
| `scripts/influxdb.py` | an InfluxDB v2 bucket | `http` (Flux query endpoint) |
| `scripts/websocket.py` | a websocket stream | *none — see below* |

`scripts/fakedata.py` is the shared generator; it is imported, not run.

## Quick start

```sh
# no install needed — everything but websocket.py is stdlib
python3 scripts/sqlite.py --out /tmp/quant-e2e.db --count 2000
python3 scripts/rest.py   --port 8789     # http://127.0.0.1:8789/bars
python3 scripts/sse.py    --port 8788     # http://127.0.0.1:8788/

pip install -r requirements.txt           # only for websocket.py
python3 scripts/websocket.py --port 8787  # ws://127.0.0.1:8787
```

Then add the matching entries to `~/.config/quant/console/sources.json`:

```json
{"sources": [
  {"name": "e2e-sqlite", "kind": "sqlite", "dsn": "/tmp/quant-e2e.db",
   "query": "SELECT ts, symbol, venue, close, volume FROM bars ORDER BY ts DESC LIMIT 200",
   "refresh": "1s"},
  {"name": "e2e-rest",   "kind": "http", "dsn": "http://127.0.0.1:8789/bars", "refresh": "1s"},
  {"name": "e2e-sse",    "kind": "sse",  "dsn": "http://127.0.0.1:8788/"}
]}
```

…and pick one on a grid widget's **SOURCE** tab.

## Websocket is for the engine, not the console

The console has three source kinds — `http`, `sse`, `sqlite` — and websocket is
not among them; its venue feeds live in the `quant` crate. **If you want a live
stream in the console, use `sse.py`.** `websocket.py` is here for exercising the
engine's venue adapters and because a raw WS endpoint is the quickest way to
test any other client.

## Credentials

`influxdb.py` reads its token from the environment **by name** and never accepts
it as an argument:

```sh
export QUANT_INFLUXDB_TOKEN=...
python3 scripts/influxdb.py --url http://localhost:8086 --org quant --bucket e2e
```

A token on a command line is in your shell history and in `ps` output for every
user on the machine. Nothing here writes a token to a file, and failures name
the *variable* rather than its value. Use `--token-env` if yours is called
something else.

## Conventions worth keeping

- **Deterministic.** The same `--seed` replays the same series, so an assertion
  can name a value. The generator vendors a small LCG rather than using
  `random`, whose stream is not guaranteed stable across Python versions.
- **Plausible.** Every bar satisfies `low <= open,close <= high`. A feed that
  emitted impossible bars would not exercise the console's range checks and
  crossed-book flagging, which is most of what this harness is for.
- **Loopback by default.** These serve unauthenticated data; `--host 0.0.0.0`
  is available but never the default.
- **Do not name a script after a stdlib module.** A file called `http.py` here
  shadows the stdlib `http` package for every script beside it — it broke its
  own `from http.server import ...` and would have broken `influxdb.py`, whose
  `urllib.request` imports `http.client`. That is why the REST one is
  `rest.py`. The same trap waits for `json.py`, `socket.py`, `types.py`.
