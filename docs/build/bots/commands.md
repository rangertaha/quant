# Bots — Commands

> Part of the [bots](index.md) section. See the [docs index](../../index.md).

## Commands

Operator commands enter the event loop as events, so they are logged, ordered,
and replayable.

| Level | Mechanism |
|---|---|
| Lifecycle | `pause`, `resume`, `flatten`, `stop` — supervisor, script not involved |
| Parameters | `set fast=15` — see state handling below |
| Custom | `on_command` in the script, validated against its declaration |
| Ad-hoc eval | Behind an explicit `--unsafe-eval` flag, if at all |

**Commands never bypass the risk gate — including `flatten`.** There is no
name-based exemption, because under netting `flatten` is not reliably
exposure-reducing: with `btc_sma` at +0.20 notional and `experiment` at −0.03,
the venue holds +0.17. Flattening `experiment` alone requires **buying** 0.03,
increasing real exposure — through a carve-out that would exist precisely to
prevent that during a kill-switch event.

Instead, every order carries a computed `reducing` flag —
`|position_after| < |position_before|` evaluated *after* netting — and each
check declares whether it applies to reducing orders. The kill switch and
concentration checks pass reducing orders; the spot clamp and order state
machine still run. This also fixes the converse: `set_target 0.0` on the
operator bot is genuinely reducing and now passes, where a verb-based rule
would have blocked the natural command mid-incident.

Rejected commands are logged with a reason. When debugging "why didn't my
flatten work," the absence of a record is the worst outcome.

### Parameter changes with warmed state

Changing `fast: 12 → 15` is not a variable assignment — there is a warmed EMA
behind it.

| Approach | Behavior |
|---|---|
| **Re-warm** (preferred) | Rebuild from the Parquet catalog, resume with correct state |
| Reset | Start fresh; the bot is blind until warmed |
| Carry over | Keep the current value, apply the new constant forward — slightly wrong |

