# The kernel as an operating system, and where the analogy breaks

> **Status: design, not built.** This describes an architecture arrived at in
> review on 2026-07-25. It differs substantially from what is committed. Nothing
> here is implemented; several parts contradict current code, and those
> contradictions are stated explicitly below.

## The model in one paragraph

The kernel is an **operating system for jobs that act on the outside world**.
Everything an OS does — scheduling, isolation, supervision, inter-process
communication, capabilities — applies unchanged. The one thing it cannot inherit
is **reclamation**, because a market position is not memory. An OS can free
everything a dead process held; this kernel cannot. Wherever an OS would
reclaim, this kernel must instead **drain**, and where it cannot drain, it must
**contain** and **escalate** — never release silently.

| operating system | this kernel |
|---|---|
| process | a job |
| pipes | the typed DAG |
| `init` / systemd restart policies | node supervision |
| ring 0 vs ring 3 | reserved Types — only compiled nodes mint privileged Events |
| SIGTERM / SIGKILL | the in-band halt / the egress deadline |
| `/proc` | `node_health` + `node_metrics` Events |
| **reclamation on exit** | **has no equivalent — this is the whole problem** |

## The rule

> **Drain** where you can. **Contain** where you cannot. **Escalate** what you
> could not close. Never release silently.

This is testable. Every known critical defect is an instance of violating it,
and it is the reason for each of the decisions below.

---

## Decision 1 — the graph is static after startup

The topology is fixed when the process starts. No node is attached or detached
while it runs. Adding, removing, or reconfiguring anything requires a restart.

**Why.** A restart is a well-understood state transition. Hot-swapping a
component that holds money is not. The live-mutation machinery is also where a
disproportionate share of defects live: a mutation resurrects a node supervision
had detached (rebuilding the graph resets all health to `Ok`), a stop racing a
pending mutation drops it and kills the watcher, and drain-before-swap has to be
correct for every money-path node.

**What it deletes.** The mutator, the change-set diff, the reconciling watcher,
drain-before-swap, and the whole class of "state disagrees after a swap".

**The tension it creates.** Supervision currently detaches a failed node
(`Recovery::Remove`). That is dynamic topology through the back door, and it
punches a hole in the halt chain (Decision 5): everything downstream of a
detached node stops receiving anything, including the halt.

**Resolution: fail-stop.** A node failure halts the graph rather than running a
partial one. A graph with a hole is a graph making decisions on incomplete
information. Stop, report, let an operator decide. This supersedes
`Recovery::Remove` for graphs on the money path.

## Decision 2 — bots emit signals, and nothing else

A bot is a job that reads data and emits a signal. It holds no position, no
in-flight orders, and never talks to a broker.

**Why this is the load-bearing decision.** Giving bots exposure is what created
the unreclaimable-resource problem. A signal source has nothing to clean up, so
killing one is ordinary: stop it, and that is the end of it. No drain, no
orphaned position, no per-bot cleanup path that must work while the bot is
broken.

It also removes a family of defects by construction, all of which are per-bot
code enforcing an account-wide property:

- a sleeve cap that caps the order rather than the position, on a struct whose
  `bot` field nothing reads
- exposure marked at the wrong instrument's price
- fills applied to a bot looked up by name, silently dropped on a miss
- net-only concentration limits, under which offsetting bots build unbounded
  gross leverage

None of these can be written if bots have no money state.

## Decision 3 — one execution layer owns all exposure

Position, in-flight orders, broker interaction, and every account-wide limit
live in a single always-present component.

```
        operator
           │  halt
           ▼
  ┌──────────────────────────────────────────────┐
  │  EGRESS GATE   durable · dumb · outside DAG  │  nothing leaves the process
  └──────────────────────────────────────────────┘
           ▲
  ┌────────┴─────────────────────────────────────┐
  │  EXECUTION   one of it — the shared resource │
  │  position · in-flight · broker ·             │
  │  gross AND net exposure · daily loss ·       │
  │  order rate · orphaned-exposure ledger       │
  └────────┬─────────────────────────────────────┘
           │   signals
     ┌─────┴─────┬───────────┬───────────┐
     ▼           ▼           ▼           ▼
  ┌──────┐   ┌──────┐   ┌──────┐   ┌──────┐
  │ bot1 │   │ bot2 │   │ bot3 │   │ botN │   stateless w.r.t. money
  └──────┘   └──────┘   └──────┘   └──────┘
```

Limits are properties of the account, not of any job. Gross exposure must be
capped alongside net, or offsetting signals accumulate leverage invisibly.

The drain problem does not disappear — the execution layer still holds
positions — but it shrinks from a changing population of N to one component that
is always present.

## Decision 4 — the broker is ingress *and* egress

Today the broker is filed under `plugins/egress/`, with no counterpart under
`plugins/ingress/`. The return half has no home, which is why the port is
write-only (`submit` and `cost_estimate`, nothing else) and why in-flight
exposure can only ever be released by a fill.

```
                    ┌──────── venue ────────┐
   egress   orders  │                       │  fills, acks, rejects,
   ──────▶ cancels ─┤                       ├─ cancels, expiries,      ingress
                    │                       │  positions, balances     ◀──────
                    └───────────────────────┘
                       ONE adapter, TWO streams
```

The kernel already models this: a service with both inputs and outputs receives
Events by Ports and emits back through the frontier-exempt bridge. The machinery
exists; the plugin layer never used the return direction.

### The order-update stream is a first-class feed

It needs everything the market-data feeds already have, and more:

| market data has | the order stream needs |
|---|---|
| reconnect with backoff | yes — a missed reconnect means unknown fills |
| idle timeout / half-open detection | yes — silence reads as "nothing filled" |
| sequence-gap detection and resync | **more** than market data |
| snapshot on resync | yes — reconcile against open orders and positions |

**A missed tick is a stale price. A missed fill is a position you do not know
you have.** Today the stream that matters more does not exist, while the one
that matters less has crossed-book detection, gap resync and idle bounds.

### The order lifecycle

```
  NOW      submit ──▶ Fill                    one outcome, synchronous

  NEEDED   submit ──▶ Ack ──┬──▶ PartialFill ──▶ Fill
                            ├──▶ Rejected                ┐
                            ├──▶ Cancelled               ├─ all of these must
                            ├──▶ Expired                 │  release in-flight
                            └──▶ Unknown (timeout)       ┘  exposure
```

`Unknown` is not a special case: it is what resync is for. Do not guess whether
an order landed — re-snapshot and reconcile, exactly as a book is repaired after
a sequence gap.

## Decision 5 — the halt is an ingress Event; the egress gate is its deadline

The halt is injected at ingress and flows through the graph as an ordinary
Event.

**Why in-band.** It lands in the EventLog, in a tier, at a defined position in
the stream. A replay reproduces the halt at exactly the same round. An
out-of-band control channel would break that. This is the same pattern as
Flink's checkpoint barriers: control messages injected at sources, travelling
with the data.

**The chain is the shutdown plan.** The halt travels in topological order — the
same order data does — so each node acts only after everything upstream of it
has acted:

```
  halt ──▶ source ──▶ map ──▶ strategy ──▶ execution ──▶ egress
            │                    │            │
            │                    │            └─ cancel resting, flatten, settle
            │                    └─ stop emitting signals
            └─ stop producing
```

There is no orchestrator and no ordering to get right. The wiring already
encodes it. This also removes the need for a central reaper, which mattered
because a component that died broken cannot be trusted to run its own cleanup.

**Why a deadline is still required.** The frontier withholds a tier until no
lane can still produce it — correct for data, wrong for an emergency stop. A
halt injected at ingress queues behind precisely the malfunction it is meant to
stop:

- a stalled lane delays it, possibly forever
- with N sources it arrives at the speed of the slowest
- a wedged runtime delivers nothing at all
- delivery to services is best-effort and drops under backpressure

So the egress gate is **not a competing kill switch — it is the timeout on the
good one.** It decides nothing and knows nothing about bots. It answers one
question — *has the halt been confirmed?* — and if not within the deadline, it
closes the door.

```
  halt in ──▶ … chain … ──▶ confirmation ──▶ deadline satisfied
                     ╳ no confirmation  ──▶ gate closes egress
```

**Required change.** For the halt to be deliverable it must be exempt from the
frontier's holding rule — released immediately rather than waiting for lanes to
advance past its timestamp. This is a real change to the merge, and it is the
part to think hardest about, because the frontier's guarantee is what everything
else rests on.

## Decision 6 — unknown state fails closed

A check that cannot evaluate its input **refuses**. It does not permit.

Today the opposite is written in several places, and each one is a missing-input
path choosing permissive:

- the daily-loss halt returns `Allow` when the day's starting equity is `<= 0` —
  the one day it exists for
- the concentration check does the same
- equity valuation **skips a position whose mark is zero**, so the "cannot value
  it, do not trade it" fail-safe never fires
- a broker entry with no `paper` flag is treated as paper — the safe-*looking*
  value rather than the safe one

None of these is a bug in isolation; each is a local judgement about what to do
with absent state, and they were made separately. Stating the policy once
removes the judgement: **absent, degenerate, or unvaluable input is a refusal**,
and the refusal is reported rather than silently applied.

This is the same instinct as `Recovery::Remove` being the supervision default
and as reserved Types being deny-by-default. The system already prefers to fail
closed where someone thought about it; this makes it the rule.

## Decision 7 — one limit-evaluation path

Backtest, paper and live evaluate limits through **the same code, against the
same account snapshot**.

Two defects follow from having three paths:

- **Order rate can never fire in backtest or paper.** Both construct a fresh
  provisional state per order, so the counter is always zero when the check
  reads it. Live seeds and persists it across ticks — deliberately, with a
  comment explaining that a fresh state made the limit inert. The same
  discovery, made once and applied to one of three call sites.
- **The backtest approves at the bar close and fills at the next open.** The
  approved quantity is fixed at close price; the notional that lands is
  `qty x next_open`, which the cap never saw. A gap up therefore executes an
  order the live gate would have rejected.

The parity claim — that a backtest tells you what live would do — is currently
false in at least these two checks, and it is false *quietly*.

Related, and the reason this is a class rather than two bugs: **a limit is a
property of accumulated state, not of a single event.** A cap on the order is
not a cap on the position; N individually-allowed orders stack to N times the
limit. A net exposure cap is not a gross exposure cap; offsetting signals
accumulate leverage invisibly. Limits take the account snapshot, never the order
alone.

## Decision 8 — a trust boundary at ingress

Venue responses are currently *parsed*, not *validated*. Each adapter decides
what to check, so the checks differ, and what one venue guards another does not.

Observed consequences, all from trusting a response's shape or magnitude:

- no bound on parsed price magnitude, so two `Decimal::MAX` quotes make
  `Quote::mid()` **panic inside an HTTP handler**
- two paginators walk without a page cap — a venue that always returns a full
  page advances one bar per request and exhausts memory. `sdk::MAX_PAGES` exists
  precisely for this and both hand-roll past it
- no HTTP response body size limit anywhere, so a large body is buffered whole
  before parsing and the request timeout never fires because data keeps arriving
- one order book grows without bound because only some adapters cap depth
- one REST adapter accepts an **arbitrary key** from the response envelope
  (alphabetically first, since the JSON map is ordered), so another market's
  candles can be stored under your symbol with no error and no log

The fix is a validation layer with **bounds as data** — magnitude, cardinality,
page count, body size, depth — applied at the boundary rather than re-decided
per adapter. An adapter's job is to translate a venue's shape; deciding what is
plausible is not a per-venue question.

The rule that makes this concrete: **a value that crosses the trust boundary is
bounded before it is stored, and rejected loudly if it cannot be.** Coercing a
corrupt value to a default (a NaN price to zero, a bad timestamp to 1970) is the
same class of mistake as failing open — it converts a detectable fault into a
silent one.

---

## When a drain cannot complete

Venue unreachable, market closed, position illiquid, flatten rejected — and
often for the same reason the component failed in the first place.

The rule holds: **contain and escalate, never silently release.** Exposure that
could not be closed is recorded in an orphaned-exposure ledger owned by the
execution layer, and reported loudly. Forgotten exposure is worse than
un-flattened exposure, because nobody is looking for it.

Observability's role here is to **report issues to be dealt with**, not to
self-heal. A system that quietly recovers into a state nobody chose is harder to
operate than one that stops and says so.

## Open questions

1. **Is cleanup automatic on failure, or operator-initiated?** Automatic is
   safer for exposure and riskier for surprise trading.
2. **What happens when a halt is issued during a drain?** Either the drain is
   idempotent and resumable, or the second halt escalates straight to
   fence-and-orphan. Undefined means a position in limbo.
3. **Where does halt state persist, and what happens if that store is
   unavailable at boot?** Failing closed (refuse to trade) is the safer default.
4. **Does the drain survive a process restart?** If so the inventory must be
   durable, not in memory.

## Sequencing

1. **Order-update ingress** — a real feed with the resilience the data feeds
   already have. Everything else depends on it.
2. **The egress half gains `cancel`; `submit` returns an acknowledgement**
   rather than a fill.
3. **Reconciliation** (open orders, positions) as the resync path for that feed,
   not as a separate feature.
4. **The execution layer** consolidates exposure and account-wide limits.
5. **Static graph + fail-stop**, deleting the mutation machinery.
6. **In-band halt + egress deadline.**

Decisions 6-8 are independent of that ordering and can land at any point;
Decision 8 in particular is the cheapest large risk reduction available, because
it closes two panics reachable from a hostile or merely buggy venue.

Steps 1–3 are the foundation: until an order has a lifecycle instead of a
synchronous return value, in-flight exposure cannot be released, cleanup cannot
inventory what to close, and the halt chain has nothing real to confirm against.
