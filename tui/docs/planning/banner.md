# The banner — an app-level interruption

**Status: design.** Nothing here is built. Everything it leans on still exists —
`Owner`/`overlay_active`/`overlay_layers`, `chrome::Progress`, `chrome::Status`'s
`say`/`note` arbitration, `middleware::Stack`, `theme::Severity` — with **one
exception, called out at §How a component raises one**: the `Request` effect
channel it was written against went with the widget layer, so step 1 has to name
its replacement before it can start.

A full-width surface any component can raise: a countdown that fires an event, a
progress bar over a blocking operation, or a message important enough to
interrupt. It may take the keyboard or leave it alone, and that choice is the
whole design.

Written to be built incrementally — every step below leaves the crate green.

## The one rule everything else follows from

**A lock must be escapable, always, by construction.**

A banner that takes input and never gives it back is the console frozen, and the
operator's only way out is `kill`. That is not a hypothetical failure mode: this
codebase has shipped it twice — the config dropdown that owned input while
neither draw site fired, and the DETAIL buffer that outlived its editor and left
only `Ctrl-C`. Both were fixed by making the state unreachable rather than by
being careful.

So a locking banner is not allowed to exist without an exit. The type enforces
it:

```rust
/// A lock always carries its own way out. There is no variant without one.
enum Lock {
    /// Ends when the deadline passes. The countdown case.
    Until(Instant),
    /// Ends when the raiser says so — and the raiser is watched: a banner whose
    /// owner has gone is released.
    While { owner: Owned },
    /// Ends on Esc.
    Escapable,
}
```

Three consequences worth stating up front, because they are what makes this safe
to hand to a plugin:

1. **`While` is tied to a live owner.** If the component that raised it is a
   task that exited, a source that failed, or a plugin that was unloaded, the
   lock is released and the banner says why. A dangling lock is treated as a
   fault, not as a state.
2. **Every lock has a ceiling.** `Until` is bounded by construction; `While`
   and `Escapable` get a configurable maximum (default: 60s) after which the
   banner degrades to non-locking and reports it. An operator who cannot reach
   their kill switch because a plugin is showing a spinner is the outcome this
   prevents.
3. **The safety alarm is never covered.** The status bar's alarm row — kill
   switch, live broker, unreachable, stale — sits below the banner and outranks
   it. A banner that could hide `⚠ KILL SWITCH TRIPPED` would be worse than no
   banner.

## Why this is not the banner that was removed

The console *had* a full-width banner, for the safety alarm, and it was taken
out. `tiling.rs` still records why:

> *"It used to own a banner across the top of the screen; it now rides in the
> status bar, where it OUTRANKS the ordinary message rather than queueing behind
> it — so it is still un-dismissable and still always on screen, just no longer
> stealing a row from the widgets."*

That reasoning holds and this plan does not undo it. The distinction:

| The old alarm banner | This |
|---|---|
| **Permanent** — up for as long as the condition holds | **Transient** — a countdown, an operation, a message |
| Stole a row from the widgets forever | Takes a row while something is happening |
| Could not lock | Can, because it ends |

A permanent condition belongs in the status bar. A *transient* one that the
operator must acknowledge or wait out is what has no home today, and is what
this adds. **The alarm stays where it is.**

## What it looks like

One row (or three, for a countdown/progress with a label), across the full width,
above the tile area and below nothing:

```
┌────────────────────────────────────────────────────────────────────┐
│ ⚠  REBALANCING — do not touch the book          ▰▰▰▰▰▰▰▱▱▱  68%    │
└────────────────────────────────────────────────────────────────────┘
   ... the tiling layer, dimmed while locked ...
 N  MONITOR                                   ▥ ◇ table  14:03
```

Dimming while locked is the affordance: a console that looks live but ignores
keys reads as broken. Non-locking banners do not dim, because the panes below
are still yours.

## The model

```rust
pub struct Banner {
    /// Who raised it — for the health board, and for `While`'s liveness check.
    pub who: String,
    pub text: String,
    pub severity: Severity,
    pub body: Body,
    pub lock: Option<Lock>,
    /// Emitted when it ends, with how it ended. This is the countdown's payload.
    pub on_end: Option<String>,
}

pub enum Body {
    /// Text only.
    Message,
    /// A bar. Shares `chrome::Progress` — NOT a second bar.
    Progress { frac: Option<f64> },
    /// Counts down and ends itself.
    Countdown { until: Instant },
}

pub enum Ended {
    Elapsed,     // the countdown ran out
    Dismissed,   // Esc
    Released,    // the raiser ended it
    Expired,     // it hit the ceiling — reported as a fault
}
```

`on_end` names an action event, published through the seam that already exists —
`middleware::Stack`, whose one shipped layer appends it to `console/actions.jsonl`
— so "start a countdown and send an event when it is up" needs no new plumbing,
and a node can subscribe to it the same way it subscribes to anything else, once
the fan-out layer of `task-manager.md` exists to deliver it.

**`Body::Progress` reuses `chrome::Progress`.** The status bar already draws a
bar, with an indeterminate case, a `+N` for other reporters, and a phase for
animation. A second bar would drift from it within a month; this codebase has
retired that class four times (windowing, chars-vs-columns, the config registry,
row identity). The banner borrows the renderer and only supplies the rect.

## How it takes input

It is an `Owner`. That is the entire mechanism, and it landed last week.

`Owner::ALL` is the console's precedence list, read by the keyboard
(`input_owner`), the painter (`overlay_layers`) and the pointer (`modal_open`)
alike. A banner adds one entry near the top — above every overlay, below `Help`
— and `overlay_active(Owner::Banner)` is `banner.is_some_and(|b| b.lock.is_some())`.

That single predicate gives the whole "include or exclude user input" behaviour:

| `lock` | Owns input | Keys |
|---|---|---|
| `None` | no | Everything passes through. The banner is a stripe of text. |
| `Some(Escapable)` | yes | `Esc` dismisses. Everything else is swallowed. |
| `Some(Until)` / `Some(While)` | yes | All swallowed until it ends. |

And because the painter reads the same list, a banner that owns the keyboard is
painted — the class test `every_owner_that_holds_the_keyboard_is_drawn` covers
the new owner the moment it is added, with no new test needed. That property is
why this feature is small.

## How a component raises one

Through the effect channel: a component *returns* a value describing what should
happen and the app applies it. No component reaches into `App`, because a
component that can mutate the App is one whose effects cannot be tested without
running them.

**Which channel that is, is currently open.** This section was written against
`Request`, the widget effect enum, and that went with the widget layer
(`docs/architecture.md` §3). Two candidates, and they are the same idea at two
scales: `Cmd` from `architecture-elm.md` §Cmd — effects as data, returned by
`update` — or the `Vec<Event>` that `console-plugins.md` §6's `View::on_key`
returns. **Settle this before step 1**, because every variant below is a payload
on whichever it is; the payload itself does not change:

```rust
Request::Banner {
    who: String,
    text: String,
    severity: Severity,
    body: Body,
    lock: Option<Lock>,
    on_end: Option<String>,
},
Request::BannerEnd { who: String },
```

`BannerEnd` is keyed by `who`, not by a handle, so a component that crashed and
restarted can still clear its own banner — a handle it no longer holds would
leave the banner up forever.

### When two components raise one

One at a time, **louder first**, the rest in a bounded queue. Same rule the
status line just learned: `say`/`note` arbitrate by severity and the loser is
kept, not destroyed. Copying that here rather than inventing a second policy is
the point.

- A higher severity replaces the showing banner; the displaced one returns to
  the queue.
- Equal severity queues behind.
- The queue is bounded (16) and drops the **oldest low-severity** entry first,
  reporting what it dropped — a silent truncation reads as "shown" when it was
  not.
- **A locking banner is never displaced by a non-locking one.** Otherwise a
  chatty plugin could interrupt a rebalance countdown.

## The ceiling for plugins

Per the rule now stated in `console-plugins.md` §12 — *a node may notify, compute
and reshape its own view; it may not place an order, arm a broker or mint a
reserved type* — a plugin-raised banner:

- **may not exceed** the lock ceiling, and a request for a longer one is clamped
  and reported;
- **may not use** `Severity::Error` unless the console is the raiser, so a plugin
  cannot dress itself up as a safety condition;
- **is always attributed**: the banner shows `who`, so an operator can tell a
  plugin's interruption from the console's.

## Configuration

`<config>/console/banner.toml`, one more entry in `config::all` and nothing else,
seeded entirely commented out like the other overlay files there — an active line
PINS the value, so a later change to a built-in default would never reach an
operator who had started the console once:

```toml
# [banner]
# max_lock_secs = 60     # ceiling on any lock; 0 disables locking entirely
# dim_while_locked = true
# queue = 16
```

`max_lock_secs = 0` is the operator saying "nothing may take my keyboard", and
must be honoured — including for the console's own banners.

## Build order

1. **`Banner` value + non-locking `Message`.** Rendered above the tiles, `Esc`
   dismisses. No `Owner` yet, so nothing can lock. Useful immediately, and it is
   the whole third use case.
2. **`Owner::Banner` + `Lock::Escapable`.** Ownership, dimming, and the existing
   class tests start covering it.
3. **`Lock::Until` + `Body::Countdown` + `on_end`.** The event fires through the
   action seam. This is the first case with a deadline, so the ceiling and its
   `Expired` reporting land here.
4. **`Body::Progress`**, borrowing `chrome::Progress`.
5. **`Lock::While` + owner liveness.** The hardest one, last: it needs "is the
   raiser still alive", which means the health board — the App still holds the
   `Health` map that feeds it, but the pane that drew it went with the widget
   layer, and a node's liveness is `console-plugins.md` §5's three signals
   (observed, declared, probed) folding into one `Health`.
6. **The queue and its arbitration.**
7. **The plugin ceiling and `banner.toml`.**

Steps 1–3 are the useful minimum and cover two of the three cases the feature
was asked for.

## What this does not do

- **No stacking.** One banner at a time. Two rows of interruption is a dialog
  box, and this is not that.
- **No input.** A banner is not a prompt — no text field, no buttons. Something
  that asks a question is a modal and belongs with `Form`/`Confirm`.
- **Not a notification log.** Transient by definition; anything worth keeping
  goes to the health board, which exists.
- **It cannot cover the status bar.** See the one rule.
- **No money-path authority.** A banner can say a rebalance is running. It
  cannot be what stops one.

## Open questions

1. **Does a countdown survive a resize or a workspace switch?** It should — it is
   app-level, not pane-level — but that means it is app state that persists
   across a layout change, and the layout file does not record it. I would say a
   banner never persists across a restart, and the raiser re-raises if it still
   matters.
2. **Should `While` liveness reuse the health board or a lighter check?** The
   board is the honest source but is polled on the heartbeat, so a released lock
   could linger up to one beat. Probably fine; worth measuring.
3. **`Severity::Error` from the console itself** — is any transient banner really
   an Error, or is that the alarm's word and the banner should stop at `Warn`?
   Leaning toward the latter, which would make the plugin restriction above
   unnecessary rather than policed.
