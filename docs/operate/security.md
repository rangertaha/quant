# Credentials & safety

> **Status: mixed.** The secret store, `Secret` redaction, HMAC signing, the
> arming gates, and the risk gate are implemented. Config-file-driven gates,
> the instance lock, reconciliation-on-startup, and encryption at rest are not.
> See [index.md](../index.md).

Two separate concerns: protecting API keys, and preventing the system from
losing money through its own bugs. The second is the larger risk.

## API keys and credentials

`SecretStore` is a concrete store over an in-memory map, with a `load_file`
reader (mode 0600). Additional backends — keyring, age, Vault — are not
implemented.

> **Not yet wired (roadmap M9).** `quant serve` today constructs an **empty**
> `SecretStore` and never calls `load_file`, and there is no save path — so
> `secrets.toml` is NOT read on startup, and secrets set via `POST /secrets`
> live in process memory only and are **lost on restart**. Until file/keyring
> persistence lands, provide broker credentials via **environment variables** —
> what the adapters actually read: `KALSHI_API_KEY_ID` + `KALSHI_PRIVATE_KEY`;
> `MASSIVE_API_KEY`; and for Polymarket **all four** of `POLYMARKET_API_KEY`,
> `POLYMARKET_API_SECRET`, `POLYMARKET_API_PASSPHRASE`, `POLYMARKET_WALLET_ADDRESS`
> (any missing → the broker stays disarmed), plus `POLYMARKET_WALLET_PRIVATE_KEY`
> and the EIP-712 domain (`POLYMARKET_CHAIN_ID`, `POLYMARKET_EXCHANGE_ADDRESS`,
> `POLYMARKET_SIGNATURE_TYPE`) to SIGN orders — sending is still gated on operator
> sandbox validation (see `polymarket.env.example`). The
> `secrets.toml`/deployment examples below describe the intended end state, not
> current behavior.

```rust
pub struct Secret(String);   // redacts on Debug, Display, Serialize

impl Secret {
    pub fn expose(&self) -> &str;    // deliberately awkward, so it greps
    pub fn fingerprint(&self) -> String;  // sha256:<10 hex>, identifies without revealing
}

pub struct SecretStore { /* BTreeMap<String, Secret> */ }
// set (also the rotation path) | get | remove | list -> Vec<SecretInfo>
// load_file(path): `name = value` lines; a missing file is an empty store, not an error
```

`list` returns `SecretInfo { name, set, fingerprint }` — never a value. The
fingerprint is what lets you confirm *which* key is loaded without revealing it.

### The unattended-restart constraint

A trading bot must restart without a human. If secrets require an interactive
passphrase, a 3am auto-restart fails while positions are open. That rules out
interactive unlock, which means the key must be available to the process —
which caps what encryption-at-rest actually buys on a single box, since an
attacker with the file usually also has the key.

Encrypt at rest if the threat model is a stolen disk or a backup leak. Do not
mistake it for protection against host compromise.

### Controls that actually matter, in order

1. **Scope the key at the venue.** Coinbase keys can be created trade-only with
   no withdrawal permission, plus an IP allowlist. A leaked trade-only key
   cannot drain the account. **Worth more than every other measure combined.**
2. **Scripts never see secrets.** Rhai gets no filesystem, no env, no
   `SecretStore` binding — enforced by never registering one, so no path
   exists. A submitted bot cannot reach a credential.
3. **`Secret` newtype redacting on `Debug`/`Display`/`Serialize`.** Most
   credential leaks are a stray log line, not an attacker.
4. **Separate keys for paper and live.** Different keys, different files.
5. **Never log request bodies** for signed venue calls.

### Deployment

```
/etc/quant/secrets.toml      0600, owned by the service user
```

`systemd` `LoadCredential=` or `EnvironmentFile=` are reasonable alternatives
on Linux and keep the key material out of the unit file.

## Managing secrets over the API

Credentials are managed through the control plane so keys can be **rotated
without a restart** while bots keep running.

```
POST   /secrets            {name, value}    set or rotate — write-only
GET    /secrets                             names + metadata, NEVER values
DELETE /secrets/:name
POST   /secrets/:name/test                  verify against the venue; returns ok/error only
```

Naming is scoped by venue and environment:

```
coinbase.live.key      coinbase.live.secret
coinbase.paper.key     coinbase.paper.secret
telegram.bot_token
```

### Write-only, always

Values can be set, listed by name, and deleted. **They can never be read back.**
`GET /secrets` returns names, creation time, last-used time, and a fingerprint —
never the secret itself. A read endpoint turns any authentication weakness into
total compromise; this is why AWS Secrets Manager, Vault, and GitHub Actions
all behave the same way.

### This forces API authentication

Before secrets management, the control plane could plausibly ship bound to
`127.0.0.1` with no auth — worst case, someone already on the box can trade.
Managing credentials makes an unauthenticated API a credential endpoint.
**Authentication is an M5 blocker, not a deferred nicety.**

| Requirement | Rule |
|---|---|
| Bootstrap | The API's own auth token comes from file or env — never from the API. A circular dependency locks you out. |
| Transport | Refuse to bind `0.0.0.0` without TLS configured. Localhost or Unix socket otherwise. |
| Request logging | `/secrets` bodies are never logged. Blanket request logging is how this leaks. |
| Audit | Log *that* `coinbase.live.key` was rotated, when, and by which token. Never the value. |
| Serialization | The API serializer must never emit a `Secret`; the newtype's redaction is the backstop, not the plan. |

### `test` before arming

`POST /secrets/:name/test` performs a signed read-only call against the venue
and returns success or the error — no credential material. Verify a key works
*before* enabling live trading, rather than discovering it at the first order.

> The venue side of this exists: `CoinbaseBroker::test_credentials()` does a
> signed `GET /accounts` and maps 401/403 to a plain `false`. **The HTTP handler
> is not wired to it yet** — the endpoint above is still design.

Rotation while positions are open is safe: adapters pick up the new credential
on the next request, and open orders are venue-side state unaffected by the
client's key.

## Risk controls

Pre-trade checks are mandated by law in US equities (SEC Rule 15c3-5). The
standard battery, all of which belong here:

| Check | Purpose |
|---|---|
| Max order size / notional | Fat finger |
| Price collar | Reject orders far from last price |
| Position limits | Per instrument and aggregate |
| Order rate throttle | Runaway-loop protection |
| Max daily loss | Auto-flatten and halt |
| Kill switch | One control that stops everything |

### Two tiers, because per-bot limits do not compose

```
bot:     max 1 order/sec
         max 50% of sleeve in one instrument

GLOBAL:  max 30% of TOTAL equity in one instrument
         max 5% daily loss -> flatten all, halt
         kill switch
```

Three bots each within a "max 30% in BTC" rule can collectively be 90% into
BTC. Every bot behaves correctly and the account is dangerously concentrated.
This is why risk must be portfolio-level and why bots share a process.

### The gate is structural

A bot emits a *target*; it cannot construct an order. Sizing, sleeve scaling,
and every check are downstream and unbypassable. Risk *checks* are a plugin
list; the risk *gate* is not pluggable — swappable would mean bypassable.

In v1, `Engine::evaluate` only ever saw LLM proposals while every
strategy-driven order went straight to a broker with sizing inlined at four
call sites. The gate existed and guarded nothing.

## Live trading gates

Live is off by default and requires all of:

```toml
[risk]
kill_switch = true        # must be explicitly disabled

[live]
enabled  = false          # must be explicitly enabled
dry_run  = true           # must be explicitly disarmed
size_multiplier = 0.1     # start small
```

Plus credentials present. v1 got this right and it is carried forward
unchanged. `size_multiplier` is not a gate — it is `ScaledBroker`, a broker
wrapper that multiplies quantity, so starting small stays inside the "clock +
broker" seam instead of becoming a live-only branch.

### Arming gates

The four conditions above are implemented as `ArmingGates` on the live broker —
a separate, testable type rather than a chain of `if`s inside the submit path,
so "did we check everything?" is answerable by reading one function.

| Gate | Default | Code when it blocks |
|---|---|---|
| `kill_switch` | `true` | `LIVE.KILL_SWITCH_ENGAGED` |
| `live_enabled` | `false` | `LIVE.NOT_ENABLED` |
| `dry_run` | `true` | `LIVE.DRY_RUN` |
| `credentials_tested` | `false` | `LIVE.NO_CREDENTIALS` |

A freshly constructed broker cannot trade — every default is the safe one, and
each must be flipped deliberately. Gates are checked in the order above and only
the first failure is reported.

The check runs **before the request is built**, so a disarmed broker cannot
reach the network by any path. The test that proves this points the broker's
base URL at `http://127.0.0.1:1` and asserts a dry-run submit still succeeds.

When a gate blocks, the order is recorded and a synthetic fill at the reference
price (zero fee) is returned, so the engine behaves identically to live. See
[status-codes](../reference/status-codes.md#live) for why that is `Ok`, not an error.

### Armed submission is unbuilt

When all four gates pass, `submit` returns `LIVE.NOT_IMPLEMENTED` carrying the
JSON body it *would* have sent. **No code path in this repository can place a
real order.** Signing, arming, and reconciliation are testable now; the last
step is deliberately absent until the roadmap closes it.

### Request signing

Coinbase Exchange, base `https://api.exchange.coinbase.com`:

```
CB-ACCESS-SIGN = base64(HMAC_SHA256(base64_decode(secret),
                                    timestamp + method + path + body))
```

Sent with `CB-ACCESS-KEY`, `CB-ACCESS-TIMESTAMP`, and `CB-ACCESS-PASSPHRASE`.
The base64 **decode** of the secret is load-bearing — Coinbase secrets are
base64-encoded bytes, and signing the literal string silently produces a valid
HMAC that the venue rejects.

Reconciliation reads (`GET /accounts`, `GET /orders?status=open`) require
credentials but are **not** gated on arming — you can inspect an account without
arming to trade. They error rather than returning an empty book, since "no
credentials" and "no positions" must never look alike. Read open orders *before*
positions: a resting stop holds base balance on spot.

## Script sandbox

Rhai is default-deny: no filesystem, no network, no env, no process access. On
top of that:

- **Operation limits and timeouts** — a runaway loop in a bot must not stall
  the event loop while positions are open. Rhai enforces this natively; Lua
  would require a manually installed debug hook.
- **Errors are values, not panics** — a failing script kills that bot only.
- **Failure policy:** flatten the bot's sleeve and mark it failed. A bot that
  cannot run cannot manage a position.

## Audit

Every event — market data, fills, commands, rejections, script submissions — is
appended to the log. Specifically:

- **Rejected commands are logged with a reason.** When debugging "why didn't my
  flatten work," the absence of a record is the worst outcome.
- **Scripts are content-addressed**, so every order traces to the exact script
  text that produced it.
- **Manual interventions replay**, because commands are events.

## Reconciliation

On startup and periodically: fetch positions from the venue and compare against
the replayed state. Never trust memory. A mismatch halts new orders and alerts
rather than silently picking one version to believe.
