# `services/` — one TOML per service

The task/service manager reads this directory: **one file per service, and the
name is the file stem**, not a field. `gen.toml` is `gen`. Duplicate names are
impossible because filenames are, and a service cannot be renamed into
disagreeing with its own identity.

See [docs/planning/task-manager.md](../docs/planning/task-manager.md) for the
process model and [docs/planning/console-plugins.md](../docs/planning/console-plugins.md)
for the wire these speak. **The manager and the bus are built**: a registered,
enabled node is started by the console, its points land on the bus, and a
`table` pane draws them. These `.toml` files are still the reference shape for
the manager's unbuilt DAG half — it reads `<config>/console/nodes/` today — and
every script also runs perfectly well on its own:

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

## `news` — an endless news wire

Headlines with sentiment, six topic weights and full metadata: `age`,
`age_secs`, `asset`, `asset_class`, `sentiment`, `slant`, `source`, `title`,
`description`, `authors`, `byline`, `pubdate`, `moddate`, `time`,
`topic1`..`topic6`, `topics`.

```sh
python3 services/news.py --seed 3 --count 5        # five and exit
python3 services/news.py --rate 20                 # forever
python3 services/news.py --slant bearish --asset BTC
```

**Sentiment, wording and topics are drawn together.** A score is never
sprinkled onto a random headline: a story is chosen from a bullish, bearish or
neutral pool and takes its score from that pool's band, so "sell-off deepens"
can never come out tagged `+0.7`. The console's own news widget stated the reason
before it was deleted with the rest of the data layer, and the reason outlives
it: a mock whose columns contradict each other is worse than no mock, because it
teaches the operator to distrust the column rather than the data.

The topic weights follow the same rule. `topic1..topic6` are a **distribution
over six named topics summing to 1**, with the mass on what the story is
actually about — so a regulatory headline peaks on `topic2` and sorting a
console by it means something. `topics` ships the names alongside, so no
consumer has to hardcode the order.

Two details worth knowing, both of which exist to catch a real bug:

- `pubdate`/`moddate`/`time` are RFC 3339 **with the offset spelled out**. A
  naive timestamp is the bug that only appears when the operator is in another
  timezone.
- `moddate` is sometimes noticeably later than `pubdate` — a corrected story is
  exactly the case that column exists to show.

| Action | Line | What it does |
|---|---|---|
| Pause / Resume | `pause`, `resume` | stop and start the wire |
| Headlines per second | `rate 20` | floored at 0.01, capped at 500 |
| Publish one now | `breaking` | one story regardless of rate |
| One slant only | `slant bearish`, `slant all` | for testing sentiment rules |
| Follow one asset | `asset BTC`, `asset all` | narrow the wire |
| Status | `status` | count, rate, seed, filters — to stderr |

### `polymarket` — live prediction-market books, PUSHED

Real order books from Polymarket's public CLOB websocket. No key, no signing, no
account: a client subscribes by `token_id` and receives a full `book` snapshot
per token followed by incremental `price_change` updates.

```sh
python3 services/polymarket.py                 # top markets by volume
python3 services/polymarket.py --markets 12
python3 services/polymarket.py --slug will-x-happen
python3 services/polymarket.py --once          # one book each, then exit
```

Polymarket quotes each outcome directly as a probability — `"0.52"` is 52% —
so there is no conversion to do and none is done. Prices are carried as exact
decimal strings.

The socket knows only token ids. The question, the outcome name and the slug
come from the Gamma REST API once at startup and are attached as TAGS, because a
feed of anonymous 78-digit integers is data nobody can read. Gamma is also the
only way to rank by volume, which is what stops a default run pointing at four
dormant markets — indistinguishable, on screen, from a feed that is broken.

| Action | Line | What it does |
|---|---|---|
| Pause / Resume | `pause`, `resume` | stop and start emitting |
| Watch | `watch 12` | re-subscribe to the top N markets by volume |
| Status | `status` | tokens, updates, filters — to stderr |

## `kalshi` — live prediction-market quotes, POLLED

The top markets by volume on the CFTC-regulated exchange, with quotes, sizes,
volume and open interest, refreshed on a clock.

```sh
python3 services/kalshi.py                     # top 20 by volume, every 2s
python3 services/kalshi.py --markets 40 --rate 1
python3 services/kalshi.py --series KXBTC
python3 services/kalshi.py --once
```

**It polls because Kalshi's websocket requires credentials.** An unauthenticated
handshake to `wss://api.elections.kalshi.com/trade-api/ws/v2` is answered `401
Unauthorized`; it wants an API key id and an RSA-signed request, which is neither
keyless nor standard-library. That is a property of the venue, not a shortcut,
and it is written down because the two services sit side by side and the
difference would otherwise read as one of them being unfinished. Supplying keys
is the upgrade, and the point shape does not change — a poll and a push produce
the same points.

One request per tick however many markets are watched: `/markets?tickers=a,b,c`
takes them all at once.

Two things worth knowing, both of which cost real time to find:

- **The field names moved.** `yes_bid` is now `yes_bid_dollars`, `volume` is
  `volume_fp`. Reading the old names returns `None` for every market, which
  looks exactly like an exchange with no quotes on it.
- **Volume alone is the wrong filter.** Kalshi lists thousands of open markets
  and most are auto-generated multi-game combinations that accumulate volume
  while quoting `0.0000`/`1.0000` with an empty book. `discover` requires a real
  two-sided quote and falls back to volume only when nothing has one — saying so
  on stderr, because "the exchange is quiet" and "this feed is broken" must not
  look the same.

Kalshi contracts settle at $1, so a price in dollars IS the probability. Both
venues therefore emit probabilities in the same units and are directly
comparable in one pane.

| Action | Line | What it does |
|---|---|---|
| Pause / Resume | `pause`, `resume` | stop and start polling |
| Rate | `rate 5` | seconds between polls, floored at 0.5 |
| Watch | `watch 40` | the top N markets by volume |
| Status | `status` | markets, polls, points, interval — to stderr |

## `_net` and `_wire` — the shared halves

`_wire.py` is the stdio contract (see below) and `_net.py` is HTTP plus a small
RFC 6455 websocket client. Both venues need those and the directory forbids
`pip install`, so they live once beside the scripts rather than being copied
into each.

`_net` also carries the browser user agent. Both venues sit behind a CDN that
answers Python's default `python-urllib/3.x` with `403 Forbidden` — the first
thing a new venue script gets wrong, and indistinguishable from the endpoint
being down.

## The contract

- **stdout** is data, one JSON object per line, flushed per line. Nothing else
  is ever written there — a stray sentence in stdout corrupts a row.
- **stderr** is for humans; the manager shows it as task-log rows.
- **stdin** is the control channel, watched and never blocked on. A service that
  stops producing while it waits for a command it may never get looks hung.
- **Standard library only.** A service that needs `pip install` before it starts
  is one that will be found broken on the machine where it matters.

## The wire these scripts speak

Both scripts speak the envelope `console-plugins.md` §3–§4 specifies, and the
service manager reads them with no adapter. **This section used to record four
divergences and a warning not to copy `gen.py` as a template; they are closed.**

    {"event":"schema","data":{measurement, tags[], fields[], retain}}   ← first
    {"event":"tick","data":{tags{}, fields{}, time}}                    ← then

What closing them changed, and why each mattered:

- **A `schema` line comes first.** It is the console's whole knowledge of the
  feed: the columns a grid draws, the types a filter compares with, and the
  identity a row keeps between ticks. Without it every point is refused as
  undeclared — a pane that is empty for a reason nothing on screen states.
- **Points, not flat records.** Which of `symbol` / `venue` / `class` is a TAG
  (identity) and which is a FIELD (measurement) is exactly what a flat record
  cannot say, and it is what the console needs in order to know what a row is.
- **Decimals are STRINGS, at the currency's own minor units.** A JSON number has
  already been through a float and cannot be made exact again. This is where the
  minor-unit work above finally pays: `_dec` formats a JPY quote with no decimals
  and a KWD with three, and the console compares them digitwise.
- **`time` is epoch nanoseconds in both scripts.** They used to disagree with
  each other — `gen.py` sent a float, `news.py` RFC 3339 — which is two clocks
  for one console. An instant with no timezone in it cannot have the
  naive-timestamp bug the RFC 3339 spelling was chosen to avoid, and the console
  renders it in the operator's own zone.

Verify either against the contract rather than by eye:

```sh
python3 services/gen.py  --once --count 200 | quantui validate -n 400
python3 services/news.py --count 5         | quantui validate
```

`quantui validate` and the manager classify a line through the same function, so
a script that validates clean behaves the same way when the console runs it.

**stdin is closed too.** `_wire.py` decodes BOTH forms: the console's JSON
envelope (an `id`, an `event`, its `data`) and the plain `rate 200` a human
types at a pipe. Typing an envelope by hand to pause a feed is a reason not to
have a control channel at all, so neither caller is second class.

A `config.set` is answered by being IGNORED — it is the stored configuration,
sent to every node on start, and a script that takes its settings from argv has
nothing to do with it.

**`_wire.py` is shared, and that is the point.** Everything else here is
standalone; how an inbound line is READ is not a per-script decision. When it
was, `gen.py` learnt the envelope and `news.py` did not, so every run of
`news.py` under the manager reported the console's own startup line as an
unknown command — one script right, one wrong, about a rule neither owns. It
mirrors `node::wire::classify` on the Rust side, which exists for the same
reason. Still standard library only: Python puts a script's own directory on
`sys.path`, so the import needs no packaging and nothing to install.
