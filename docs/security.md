# Credentials & safety

> Status: design. See [index.md](index.md).

Two separate concerns: protecting API keys, and preventing the system from
losing money through its own bugs. The second is the larger risk.

## API keys and credentials

`SecretStore` is a plugin port. Default is `File` (mode 0600) or `Env`.

```rust
pub struct Secret(String);   // redacts on Debug, Display, Serialize

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<Secret>>;
}
// Env | File | Keyring | Age | Vault
```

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
unchanged.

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
