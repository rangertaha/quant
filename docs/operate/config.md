# Configuration

> **Status: partly built.** A top-level **`config.toml`** now exists
> (`src/config.rs`), loaded at `quant serve` startup with the precedence chain
> below. It carries the `[account]`, `[state]`, `[data]`, and `[storage]`
> sections — the reporting currency, the **pluggable event-store backend**
> (SQLite · PostgreSQL) and **object-store backend** (local · S3 · GCS), and the
> data directory (see [`config.toml`](#configtoml)). Also built: the **conf.d signal-source
> drop-in** (M7) and the env vars `QUANT_DATA_DIR`, `QUANT_CONFIG`, `QUANT_LOG`,
> `QUANT_TOKEN`. Still design: the full precedence chain for every subsystem,
> plugin config via `config.toml` (plugins use `conf.d/` today), and multi-
> instance **cluster** config. See [index.md](../index.md) and
> [data-platform.md](../planning/data-platform.md).

Config and data locations follow each platform's conventions. Nothing is written
to the current directory, and nothing is invented that the platform already
standardizes.

> **What is wired today (all platforms).** Only the **User** column in the
> tables below is resolved, and only two of its rows: the **Config** dir and the
> **Data** dir. Both come from the `directories` crate (`ProjectDirs`), which
> picks the per-OS user path shown — so `$XDG_CONFIG_HOME` on Linux,
> `~/Library/Application Support` on macOS, `%APPDATA%` on Windows. The Data dir
> is overridable by `--data-dir` / `$QUANT_DATA_DIR`. Everything else — the
> **System (root / service)** column (`/etc/quant`, `/var/lib/quant`, …) and the
> separate **State / Logs / Runtime** dirs — is **planned, not yet resolved by
> the code**: a config placed under `/etc/quant` is silently ignored (there is no
> system-path lookup), and today **`state.db` lives in the Data dir**
> (`~/.local/share/quant/state.db`, or `[state].path`), not in a separate
> `$XDG_STATE_HOME`.
>
> **No config file is ever created.** `config.toml` and the `conf.d/` drop-ins
> are read if present and otherwise defaults stand — the app never scaffolds
> them. The Config dir itself is created lazily, only when a plugin config is
> saved via `PUT /plugins`. So a fresh install has no config files until you
> write one (or the API does).

## Locations

### Linux — XDG Base Directory spec

| | User | System (root / service) — *planned* |
|---|---|---|
| **Config** ✅ | `$XDG_CONFIG_HOME/quant` → `~/.config/quant` | `/etc/quant` |
| **Data** ✅ (bars, runs) | `$XDG_DATA_HOME/quant` → `~/.local/share/quant` | `/var/lib/quant` |
| **State** (`state.db`) — *in Data dir today* | `$XDG_STATE_HOME/quant` → `~/.local/state/quant` | `/var/lib/quant` |
| **Logs** — *planned* | `$XDG_STATE_HOME/quant/logs` | `/var/log/quant` |
| **Runtime** (socket, pid) — *planned* | `$XDG_RUNTIME_DIR/quant` | `/run/quant` |

> **Migration note.** `config.toml` (and the `conf.d/` drop-ins) load from the
> **Config** dir above. An earlier build mistakenly read them from the **Data**
> dir; if you placed `config.toml` under `~/.local/share/quant`, move it to
> `~/.config/quant` (or point `$QUANT_CONFIG` at it). A config file that isn't
> found is not an error — defaults are used — so a misplaced file is silently
> ignored rather than reported.

### macOS

On macOS, `directories` v6 returns the **same** path for `config_dir()` and
`data_dir()`, so the wired Config and Data dirs coincide — `config.toml` and the
data files (`state.db`, `runs/`, …) share one directory:

| | User (wired) | System — *planned* |
|---|---|---|
| Config ✅ | `~/Library/Application Support/quant` | `/Library/Application Support/quant` |
| Data ✅ | `~/Library/Application Support/quant` *(same dir)* | `/Library/Application Support/quant` |
| Logs — *planned* | `~/Library/Logs/quant` | `/var/log/quant` |

### Windows

The code calls `ProjectDirs::config_dir()` / `data_dir()`, which on `directories`
v6 both sit under **Roaming** AppData with a `\config` / `\data` suffix — so the
real user paths are:

| | User (wired) | System (service) — *planned* |
|---|---|---|
| Config ✅ | `%APPDATA%\quant\config` → `C:\Users\<u>\AppData\Roaming\quant\config` | `%PROGRAMDATA%\quant` |
| Data ✅ | `%APPDATA%\quant\data` → `C:\Users\<u>\AppData\Roaming\quant\data` | `%PROGRAMDATA%\quant\data` |
| Logs — *planned* | `%LOCALAPPDATA%\quant\logs` | `%PROGRAMDATA%\quant\logs` |

> Note: `data_dir()` (Roaming), not `data_local_dir()` (`%LOCALAPPDATA%`). As on
> every platform, only the **User** Config + Data paths are resolved today; the
> System column and separate Logs dir are planned (see the top-of-page note), and
> `state.db` lives in the Data dir.

Resolved via the [`directories`](https://docs.rs/directories) crate rather than
hand-rolled paths, so platform conventions are inherited rather than
approximated.

## Which set is used

Resolution order for the config **file**, first match wins (`Config::load`):

```
1.  --config <path>            explicit flag  (path to the file)
2.  $QUANT_CONFIG              environment    (path to the file)
3.  <config_dir>/config.toml   the resolved config dir (see Locations)
```

The `config_dir` follows the [`directories`](https://docs.rs/directories)
crate's user-path conventions ([Locations](#locations)); `$QUANT_DATA_DIR` roots
where data and config live when set.

> **Still design:** selecting the *system* set (`/etc/quant`) automatically. The
> intended rule is `euid == 0 → system paths`, with a dedicated non-root `quant`
> service user opting in explicitly via its systemd `Environment=` — explicit and
> auditable, rather than inferring intent from whether `/etc/quant` exists (which
> silently changes behavior the moment someone creates the directory). Not wired
> yet: today the directory comes from the `directories` crate.

`quant config path` prints every resolved location and why, which is the first
thing to run when something is not where you expect:

```
$ quant config path

  mode      user  (euid 1000)
  config    ~/.config/quant/config.toml          exists
  plugins   ~/.config/quant/conf.d/              3 files
  secrets   ~/.config/quant/secrets.toml         exists, 0600
  data      ~/.local/share/quant/                4.2 GB
  state     ~/.local/state/quant/state.db        18 MB
  logs      ~/.local/state/quant/logs/
  runtime   /run/user/1000/quant/
```

## First run creates it

Any command run without a config creates one, reports what it did, and
continues — it does not error out and make you go read documentation.

```
$ quant

  No config found. Created:
    ~/.config/quant/config.toml     defaults, commented
    ~/.config/quant/conf.d/         plugin drop-ins
    ~/.local/share/quant/           data
    ~/.local/state/quant/           state

  No venue configured yet. Next:
    quant secret set coinbase.paper.key
    quant plugin set coinbase base_url=… 
    quant plugin test coinbase
```

Rules for the generated file:

- **Every option present and commented**, with the default shown. A config you
  can read is a config you can change without searching docs.
- **Directories created with correct modes** — `0700` for config and state,
  `0600` for `secrets.toml`.
- **Nothing secret in `config.toml`.** Credentials never belong here — a plugin
  secret field takes the *name* of a `SecretStore` entry, not the material, so
  the value keeping `config.toml`/`conf.d` safe to paste into an issue is
  operator convention: the store enforces that a secret cannot be set through
  the non-secret `config` map, but it cannot tell a name from a pasted
  credential in the `secrets` map. (Note: file-based secret loading is not yet
  wired — provide broker keys via environment variables today; see
  [security.md](security.md#api-keys-and-credentials).)
- **Live trading off.** `kill_switch = true`, `live.enabled = false`,
  `dry_run = true` — a freshly generated config cannot trade.

## `config.toml`

> **Built.** `Config::load` (`src/config.rs`) reads this at `quant serve`
> startup. Every section is optional; a **missing file is not an error** — the
> defaults below stand, so the zero-config local run is unchanged. Unknown keys
> are rejected (`deny_unknown_fields`), so a typo fails fast instead of silently
> doing nothing.

These sections exist today:

```toml
# config.toml — account currency, state + storage backends, data location.

[account]
# Base / reporting currency for account equity across instruments. Multi-currency
# valuation (per-currency balances + an FX source) arrives with the Forex phase —
# see planning/multi-asset.md. Default: USD.
base_currency = "USD"

[data]
# Overrides the resolved platform data dir. Omit to use the default (below).
dir = "/var/lib/quant"

[state]
# The durable event store (the append-only log + snapshots). One backend,
# selected at runtime. Default: single-file SQLite under the data dir.
backend = "sqlite"         # "sqlite" | "postgres"
# path = "/var/lib/quant/state.db"   # sqlite only; defaults to <data_dir>/state.db

# backend = "postgres"     # requires building with --features postgres
# url = "postgres://quant@db-host/quant"   # credentials in the URL / server auth,
                           # never elsewhere in this file

[storage]
# Where the Parquet catalogue and plugin blobs live. Default: local, rooted at
# the data dir. Honored consistently everywhere: the CLI commands
# (backfill/test/paper/bars) and serve's own backfill/verify/reconcile jobs all
# read/write through this same configured backend, alongside serve's HTTP
# read/query path — no split-brain between writers and readers.
backend = "local"          # "local" | "s3" | "gcs"
# path = "/var/lib/quant"  # local only; defaults to the data dir

# backend = "s3"           # requires building with --features aws
# bucket   = "my-bars"
# region   = "us-east-1"
# prefix   = "catalog"     # optional key prefix within the bucket
# endpoint = "..."         # optional (S3-compatible stores). Credentials resolve
                           # from the environment / instance role — never here.

# backend = "gcs"          # requires building with --features gcp
# bucket = "my-bars"
# prefix = "catalog"
```

Resolution order for the file: `--config <path>` → `$QUANT_CONFIG` →
`<config_dir>/config.toml`. Environment overrides apply last (`QUANT_DATA_DIR`
overrides `[data].dir`). See [data-platform.md](../planning/data-platform.md)
for why storage is pluggable and shared.

> S3/GCS are behind the `aws`/`gcp` build features so the base binary stays
> service-free. Selecting a backend the binary wasn't built with fails at
> startup with a clear message, not a panic.

## Layout

The sections below are the ones the loader actually parses today. `config.toml`
uses `deny_unknown_fields`, so **an unknown section or key makes `quant serve`
refuse to start** (and prints `⚠ config: … — using defaults` on every other
command) — only put sections that exist here.

```toml
# ~/.config/quant/config.toml — every section is optional (defaults shown)

[account]
base_currency = "USD"          # reporting currency for account equity

[data]
# dir = "~/.local/share/quant" # PARSED BUT NOT YET CONSUMED — the data dir is
                               # resolved from --data-dir / QUANT_DATA_DIR today

[state]                        # the durable event store (state.db)
backend = "sqlite"             # or "postgres" (needs the `postgres` feature)
# path  = "~/.local/state/quant/state.db"   # sqlite only; defaults under data dir
# url   = "postgres://quant@db/quant"        # postgres only

[storage]                      # the object store the catalogue writes through
backend = "local"              # or "s3" (feature `aws`) / "gcs" (feature `gcp`)
# path   = "~/.local/share/quant"            # local only; defaults to the data dir
# bucket = "my-bars"                          # s3/gcs; credentials come from the
# region = "us-east-1"                        # environment, NEVER this file
# prefix = "quant/"

# [risk] — portfolio limits for the LIVE gate (optional; defaults shown)
# The live gate always used these built-ins with no way to change them, while a
# single-strategy BACKTEST relaxes concentration to 100%. A bot whose sleeve
# exceeds max_concentration therefore backtests fully invested and has every
# live order REJECTED (the check rejects, it does not clip) — raise the cap here
# when you deliberately run one strategy large.
# [risk]
# max_concentration    = 0.30   # max fraction of equity in ONE instrument
# max_daily_loss       = 0.05   # halt opening orders after this daily drawdown
# max_orders_per_second = 10

[observability]
# log_level = "quant=debug,info"   # a full directive, or a bare level ("debug",
#                                  # scoped to quant=). Precedence:
#                                  # --log-level > this > QUANT_LOG > quant=info
# log_file  = ""                   # central log file; default
#                                  # <data_dir>/logs/quant.log, "" disables.
#                                  # The file carries timestamps + targets (the
#                                  # terminal stays terse) — read it to
#                                  # troubleshoot after the fact.
metrics   = false                  # enable the engine metrics counters

# [influxdb] — telemetry export (optional; off by default)
# enabled = true
# url     = "http://localhost:8086"
# org     = "my-org"
# bucket  = "quant"                # token: QUANT_INFLUXDB_TOKEN env, NEVER here

# [routing] — venue load-balancing (optional; empty = each order to its own venue)
# [[routing.route]]
# symbol = "BTC-USD"
# policy = "weighted"              # round-robin (default) | weighted | lowest-cost | best-price
# venues = ["coinbase", "kraken"]  # the eligible venues the policy chooses among
# [routing.weights]                # per-venue weights for the `weighted` policy
# coinbase = 3
# kraken   = 1
```

> **`[influxdb]`.** When `enabled`, `serve` mirrors live telemetry into an
> InfluxDB v2 bucket for Grafana: an `account` measurement (equity, net target),
> an `orders` measurement (one point per fill and per risk rejection, tagged by
> bot/symbol/side/code), and a per-bar `metrics` measurement (fill/rejection/error
> counts — the same money-path counts as `/metrics`). Best-effort and off the hot
> path: a full queue or a dead InfluxDB drops points with a warning, never
> blocking trading. The write token is read from the `QUANT_INFLUXDB_TOKEN`
> environment variable, never this file; `enabled` with no token disables export
> with a warning rather than authenticating empty.

> **`[routing]`.** Each `[[routing.route]]` load-balances one symbol's orders
> across `venues` by the named `policy`, applied to the live order router at
> startup. `round-robin` spreads evenly; `weighted` follows `[routing.weights]`;
> `lowest-cost` picks the cheapest fee+slippage; `best-price` picks the best quote
> (real per-venue quotes arrive with multi-venue feeds — until then every venue
> quotes the shared reference). The policy and eligible venues come from THIS
> operator file, never strategy code, so a bot cannot pick its own venue. A route
> listing a venue with no registered broker fails over to the next eligible one;
> an unknown policy or venue name fails the session at startup. A bad
> `symbol`/`venue` or unknown `policy` is rejected loudly, never silently ignored.

> **Not config sections (yet).** Risk limits, the live/dry-run toggle, per-bot
> allocations, and the server bind/TLS are set via CLI flags and `POST /commands`
> today, **not** `config.toml`. A `[server]`/`[risk]`/`[live]`/`[bots.*]` block
> would be rejected as an unknown section — see [index.md](../index.md) for the
> config roadmap.

### Plugin config: `conf.d/` drop-ins

Plugin settings live either in `[plugins.<name>]` sections of the main file or —
preferred — as one file per plugin, the standard Unix drop-in pattern:

```
~/.config/quant/
  config.toml
  conf.d/
    coinbase.toml
    telegram.toml
    funding_rate.toml
  secrets.toml          0600
```

```toml
# conf.d/coinbase.toml
[plugin]
enabled = true

[config]
base_url             = "https://api.exchange.coinbase.com"
rate_limit_rps       = 10
ws_reconnect_backoff = "5s"

[secrets]
# names only — values live in the SecretStore, never here
api_key    = "coinbase.live.key"
api_secret = "coinbase.live.secret"
```

One file per plugin means adding a venue is adding a file, config can be
managed per-plugin by configuration management, and a broken plugin config
cannot corrupt the main file.

## Plugin config loading at startup

Every registered plugin has its config loaded, validated, and resolved before
the engine starts. This is fail-fast: a misconfigured venue must not be
discovered at the first order.

```mermaid
flowchart TB
    A["enumerate plugins<br/>inventory::iter"] --> B["load conf.d/&lt;name&gt;.toml<br/>+ [plugins.name] sections"]
    B --> C["validate against declared FieldSpec<br/>required · types · enums"]
    C --> D["resolve Secret fields<br/>from SecretStore by name"]
    D --> E["apply defaults for unset optionals"]
    E --> F{"required missing<br/>or invalid?"}
    F -->|yes| G["FAIL FAST<br/>PLUGIN.MISSING_REQUIRED<br/>PLUGIN.BAD_CONFIG"]
    F -->|no| H["construct plugin<br/>register in runtime"]
    H --> I["optional connectivity test<br/>non-blocking, sets health"]
```

Ordering rules that matter:

- **Validation is total and happens before anything constructs.** All plugins
  are validated, then all are constructed — so startup reports *every*
  configuration error at once rather than one per restart.
- **Secrets resolve by name, never by value.** `conf.d` holds the secret's
  *name*; the value comes from the `SecretStore`. A missing secret is
  `SECRET.NOT_FOUND` at startup, not a 401 at the first signed request.
- **Connectivity tests do not block startup.** A venue being unreachable sets
  `health: unreachable` and raises `VENUE.UNAVAILABLE` (retryable); it must not
  prevent the engine from starting and managing existing positions.
- **A disabled plugin is still validated.** Otherwise `enabled = true` becomes a
  discovery mechanism for config errors.
- **Unknown fields are an error** (`PLUGIN.UNKNOWN_FIELD`), not ignored. A typo'd
  `rate_limit_rp` that silently keeps the default is exactly the kind of thing
  found after it costs something.

Startup output makes the resolved state visible:

```
$ quant server start

  config    ~/.config/quant/config.toml
  plugins   coinbase      ok    DataSource+Broker   connected
            binance       ok    DataSource          connected
            telegram      ok    Notifier            —
            funding_rate  ok    SignalSource        connected
            kraken        SKIP  disabled
  secrets   4 resolved, 0 missing
  bots      btc_sma RUNNING · eth_mr RUNNING · experiment PAUSED
  risk      kill switch OFF · live DISARMED (dry_run)

  listening 127.0.0.1:8088
```

## Precedence

For any single value, first match wins:

```
1.  command-line flag
2.  environment variable        QUANT_RISK_KILL_SWITCH=false
3.  user config                 ~/.config/quant/config.toml
4.  system config               /etc/quant/config.toml
5.  compiled-in default
```

User config **overrides** system config per-key rather than replacing the file,
so an operator can adjust one setting without copying the whole thing.

**Exception: safety settings only ratchet toward safe.** A user config may set
`kill_switch = true` when the system config says `false`, never the reverse.
Same for `live.enabled`, `dry_run`, and every risk limit — a per-user override
can tighten a limit but not loosen one. Otherwise a system-wide policy is
advisory, which is not a policy.

## Commands

```bash
quant config path              # every resolved location, and why
quant config show              # effective config, with the source of each value
quant config show --defaults   # everything, including unset
quant config init              # create missing files (idempotent)
quant config edit              # $EDITOR, validate on save
quant config validate          # check without applying
quant config diff              # effective vs on-disk (unapplied live changes)
```

`quant config show` annotates provenance, which is what you actually need when a
value is not what you expect:

```
$ quant config show risk

  [risk]
  kill_switch                true    ← default
  max_order_notional       1000.0    ← ~/.config/quant/config.toml:12
  global_max_instrument_pct  0.30    ← /etc/quant/config.toml:8
  daily_loss_pct             0.03    ← QUANT_RISK_DAILY_LOSS_PCT
```

## Migration

The config carries a `version`. On startup, an older version is migrated
in-place with a timestamped backup alongside it, and the migration is logged.
An unknown *newer* version is a hard error — a newer binary's config
half-understood by an older binary is how a risk limit silently reverts to a
default.
