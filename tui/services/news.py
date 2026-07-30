#!/usr/bin/env python3
"""Endless synthetic news wire — headlines with sentiment, topics and metadata.

A sibling of `gen.py`, same contract (see `services/README.md`):

    stdout  one JSON object per line (NDJSON), flushed every line
    stdin   one command per line — the actions declared in `news.toml`
    stderr  human-readable notices for the task log

Standard library only, seeded, and it prints its seed.

THE ONE RULE THIS FILE EXISTS TO KEEP
-------------------------------------
**Sentiment, wording and topics are drawn TOGETHER.** A score is never
sprinkled onto a random headline: a story is chosen from a bullish, bearish or
neutral pool and takes its score from that pool's band, so a headline reading
"plunges after outage" can never come out tagged `+0.7`. The console's own news
widget states the reason (`src/console/widget/news.rs`): a mock whose columns
contradict each other is worse than no mock, because it teaches the operator to
distrust the column rather than the data.

The topic weights follow the same rule. `topic1..topic6` are not six random
numbers — they are a DISTRIBUTION over six named topics that sums to 1, and its
mass sits on the topics the chosen story is actually about. That is what a topic
model emits, and a console that sorts or filters on `topic3` should be sorting
something real.
"""

from __future__ import annotations

import argparse
import json
import random
import sys
import time
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone

from _wire import Commands, decode

# --- the world -------------------------------------------------------------

# Wider than the console's built-in mock, which is crypto-only: a news pane on a
# multi-market console sees equities, FX, commodities and macro too, and the
# ASSET column has to cope with `EUR/USD` beside `BTC` beside `US10Y`.
ASSETS: list[tuple[str, str]] = [
    ("BTC", "crypto"), ("ETH", "crypto"), ("SOL", "crypto"), ("XRP", "crypto"),
    ("ADA", "crypto"), ("DOGE", "crypto"), ("AVAX", "crypto"), ("LINK", "crypto"),
    ("AAPL", "equity"), ("MSFT", "equity"), ("NVDA", "equity"), ("TSLA", "equity"),
    ("AMZN", "equity"), ("META", "equity"), ("JPM", "equity"), ("XOM", "equity"),
    ("EUR/USD", "fx"), ("USD/JPY", "fx"), ("GBP/USD", "fx"), ("USD/CHF", "fx"),
    ("XAU/USD", "commodity"), ("XAG/USD", "commodity"),
    ("CL", "commodity"), ("NG", "commodity"),
    ("US10Y", "rates"), ("DE10Y", "rates"), ("JP10Y", "rates"),
    ("SPX", "index"), ("NDX", "index"), ("DAX", "index"),
]

# Real outlets. A source column full of `source-1`, `source-2` exercises none of
# the width the real names need — the console's own mock says so.
SOURCES: list[str] = [
    "Reuters", "Bloomberg", "Financial Times", "The Wall Street Journal",
    "CoinDesk", "The Block", "CoinTelegraph", "Decrypt",
    "Associated Press", "Barron's", "MarketWatch", "Nikkei Asia",
    "South China Morning Post", "Handelsblatt", "Les Echos",
]

# Bylines. Two per story sometimes, because a `authors` column that is always
# one name never gets laid out for the case that wraps.
AUTHORS: list[str] = [
    "A. Okafor", "M. Ramirez", "L. Chen", "S. Petrov", "K. Yamada",
    "D. Whitfield", "N. Adeyemi", "R. Kovač", "T. Lindqvist", "H. Nakamura",
    "J. Oyelaran", "P. Dubois", "F. Rossi", "G. Mbeki", "C. Hoffmann",
]

# The six topics the weights are OVER. Named, because `topic3` meaning nothing
# is the difference between a number a console can filter on and a decoration.
TOPICS: list[str] = [
    "monetary",     # 1 — central banks, rates, inflation
    "regulation",   # 2 — rulemaking, enforcement, legal
    "earnings",     # 3 — company results, guidance
    "technology",   # 4 — product, protocol, infrastructure
    "flows",        # 5 — positioning, ETFs, volume
    "geopolitics",  # 6 — conflict, trade, sanctions
]


@dataclass(frozen=True)
class Story:
    """A headline template, its slant, and where its topic mass sits.

    The three travel together by construction — that is the whole point of the
    type. Adding a headline without saying what it is about is not possible.
    """

    template: str
    slant: str                       # bullish / bearish / neutral
    topics: tuple[str, ...]          # where the distribution's mass goes
    body: str


STORIES: list[Story] = [
    # --- bullish ---
    Story("{a} clears resistance as spot volume builds", "bullish",
          ("flows", "technology"),
          "Buyers absorbed supply through the session, with turnover running "
          "above the twenty-day average and order books thickening on the bid."),
    Story("Institutional desks add {a} exposure, filings show", "bullish",
          ("flows",),
          "Quarterly disclosures point to a broadening of ownership beyond the "
          "handful of funds that dominated the register a year ago."),
    Story("Analysts lift {a} targets after guidance beat", "bullish",
          ("earnings",),
          "Several houses raised estimates, citing margin resilience and a "
          "faster-than-expected recovery in the core segment."),
    Story("{a} rallies as central bank signals patience", "bullish",
          ("monetary",),
          "Policymakers left the door open to holding rates steady for longer, "
          "which markets read as a lower path for real yields."),
    Story("Regulator clears the way for {a} product launch", "bullish",
          ("regulation", "flows"),
          "The approval removes an overhang that had kept several distributors "
          "on the sidelines since the original filing."),
    Story("{a} network upgrade lands without incident", "bullish",
          ("technology",),
          "The migration completed inside its maintenance window, with no "
          "reported degradation to throughput or finality."),
    # --- bearish ---
    Story("{a} slides after outage report", "bearish",
          ("technology",),
          "Service was interrupted for several hours. Operators have not yet "
          "published a root-cause analysis, and clients remain unimpressed."),
    Story("{a} sell-off deepens as leveraged longs unwind", "bearish",
          ("flows",),
          "Forced liquidations accelerated the move once the first support "
          "level gave way, with open interest falling sharply into the close."),
    Story("Regulator opens inquiry touching {a} custody", "bearish",
          ("regulation",),
          "The request for information covers segregation of client assets and "
          "the adequacy of existing attestations."),
    Story("{a} outflows accelerate for a fourth straight day", "bearish",
          ("flows",),
          "Redemptions have now reversed the whole of the previous month's "
          "inflow, according to fund-level data."),
    Story("{a} guidance cut sends shares lower", "bearish",
          ("earnings",),
          "Management pointed to softer demand and a less favourable mix, and "
          "declined to reaffirm the full-year range."),
    Story("Sanctions package clouds the outlook for {a}", "bearish",
          ("geopolitics", "regulation"),
          "The measures restrict several counterparties and raise the "
          "compliance burden on cross-border settlement."),
    Story("Rate path repricing weighs on {a}", "bearish",
          ("monetary",),
          "A firmer inflation print pushed out the expected date of the first "
          "cut, lifting the discount rate applied to long-duration assets."),
    # --- neutral ---
    Story("{a} holds range ahead of policy decision", "neutral",
          ("monetary",),
          "Positioning is light into the announcement, with implied volatility "
          "elevated relative to realised."),
    Story("{a} volumes steady into the weekly close", "neutral",
          ("flows",),
          "Turnover finished in line with the recent average and the day's "
          "range was among the narrowest of the month."),
    Story("Explainer: what the upgrade means for {a}", "neutral",
          ("technology",),
          "A summary of the proposed changes, what they alter for operators, "
          "and the timetable as it currently stands."),
    Story("Survey: desks split on {a} direction into quarter end", "neutral",
          ("flows", "monetary"),
          "Respondents were evenly divided, with the largest single group "
          "reporting no strong view either way."),
    Story("{a} listing paperwork filed, no date set", "neutral",
          ("regulation",),
          "The filing begins a review period that has historically run to "
          "several months, with no obligation to decide sooner."),
    Story("Trade talks resume with {a} on the agenda", "neutral",
          ("geopolitics",),
          "Officials described the first session as constructive without "
          "committing to a timetable for further rounds."),
    Story("{a} earnings due after the close", "neutral",
          ("earnings",),
          "Consensus looks for a modest sequential improvement; the guidance "
          "is expected to matter more than the quarter itself."),
]

# The score band each slant reports in — the same `[-1, 1]` compound scale a
# real analyser uses, so a rule written against this feed is a rule that would
# work against a live one.
BANDS: dict[str, tuple[float, float]] = {
    "bullish": (0.35, 0.92),
    "bearish": (-0.92, -0.35),
    "neutral": (-0.15, 0.15),
}


def topic_weights(story: Story, rng: random.Random) -> list[float]:
    """A distribution over the six topics, summing to 1, weighted to the story.

    Not six independent randoms. A topic model emits a distribution, and the
    mass sits where the story actually is — so `topic2` (regulation) is high on
    a regulatory story and near zero on an earnings one, and sorting a console
    by it means something.
    """
    # A little mass everywhere, so nothing is ever exactly zero — a real model
    # never returns a hard zero and a console should not be taught that it does.
    w = [rng.uniform(0.01, 0.05) for _ in TOPICS]
    for t in story.topics:
        w[TOPICS.index(t)] += rng.uniform(0.5, 1.2)
    total = sum(w)
    return [round(x / total, 4) for x in w]


def humanise(age: timedelta) -> str:
    """`12s`, `4m`, `3h`, `2d` — the AGE column's own spelling.

    A duration, as the console's news pane writes it: one unit, largest that
    fits, no decimals. A column that says `0.0333h` is a column nobody reads.
    """
    s = int(max(0, age.total_seconds()))
    if s < 60:
        return f"{s}s"
    if s < 3600:
        return f"{s // 60}m"
    if s < 86400:
        return f"{s // 3600}h"
    return f"{s // 86400}d"


@dataclass
class Control:
    rate: float = 1.0                # headlines per second
    paused: bool = False
    slant: str | None = None         # emit one slant only
    asset: str | None = None         # or one asset only
    seed: int = 0
    published: int = 0
    backlog: list[dict] = field(default_factory=list)


def note(msg: str) -> None:
    """Humans read stderr; stdout is data and only data."""
    print(msg, file=sys.stderr, flush=True)


# --- the manifest ----------------------------------------------------------
#
# What this node emits, declared once so the console can type every value it
# sends. See `gen.py` for the same block and the reasoning behind the split
# between tags and fields.

MEASUREMENT = "news"

# The IDENTITY of a story, as far as a grid is concerned.
#
# A headline is an EVENT, not a series — no tag set makes two stories about BTC
# from the same source distinct, and none should: that is what `retain =
# window` below is for. These four are the axes an operator narrows a wire by,
# and they are what a filter is cheap on.
TAGS = ("asset", "asset_class", "source", "slant")

SCHEMA = {
    "version": 1,
    "measurement": MEASUREMENT,
    "tags": [{"id": t} for t in TAGS],
    "fields": [
        {"id": "title", "type": "text"},
        {"id": "description", "type": "text"},
        {"id": "byline", "type": "text"},
        # The list beside the joined string. A grid wants one cell; anything
        # doing real work wants the list, and deriving either from the other at
        # the far end is how the two come to disagree.
        {"id": "authors", "type": "json"},
        {"id": "sentiment", "type": "float"},
        {"id": "age", "type": "text"},
        {"id": "age_secs", "type": "integer", "unit": "s"},
        # Epoch NANOSECONDS, not the RFC 3339 strings this file used to send.
        #
        # That change keeps the property the strings were chosen for and
        # strengthens it. The worry was the naive-timestamp bug that only shows
        # up when the operator is in another timezone; an instant with no
        # timezone in it at all cannot have that bug, and the console renders it
        # in the operator's own zone. It is also what the point model stores, so
        # nothing re-parses a date on the hot path.
        {"id": "pubdate", "type": "timestamp"},
        {"id": "moddate", "type": "timestamp"},
        # A distribution over the six named topics, summing to 1.
        {"id": "topic1", "type": "float"},
        {"id": "topic2", "type": "float"},
        {"id": "topic3", "type": "float"},
        {"id": "topic4", "type": "float"},
        {"id": "topic5", "type": "float"},
        {"id": "topic6", "type": "float"},
        # What the six numbers are OVER, shipped once per row so a consumer
        # never has to hardcode the order — the thing that rots first.
        {"id": "topics", "type": "json"},
    ],
    # A WIRE, read as a feed: every story matters and none replaces another.
    # `last` would keep one row per (asset, source, slant) and throw the rest
    # away, which for a news feed is the whole content.
    "retain": {"mode": "window", "window": 500},
}


def envelope(event: str, data: dict) -> str:
    """One line of the wire, compactly encoded."""
    return json.dumps({"event": event, "data": data}, separators=(",", ":"))


def _nanos(t: datetime) -> int:
    """An aware datetime as epoch nanoseconds."""
    return int(t.timestamp() * 1_000_000_000)


def make(rng: random.Random, now: datetime) -> dict:
    """One story, with every column drawn consistently with the others."""
    story = rng.choice(STORIES)
    asset, asset_class = rng.choice(ASSETS)
    source = rng.choice(SOURCES)
    lo, hi = BANDS[story.slant]
    sentiment = round(rng.uniform(lo, hi), 3)

    # Published a little in the past, so AGE is never zero on arrival — a wire
    # item reaching a desk the instant it is written is not a thing.
    published = now - timedelta(seconds=rng.randint(3, 900))
    # Modified at or after publication, sometimes noticeably later: a corrected
    # story is exactly the case a `moddate` column exists to show.
    modified = published + timedelta(seconds=rng.choice([0, 0, 0, 30, 120, 3600]))

    w = topic_weights(story, rng)
    title = story.template.format(a=asset)
    authors = rng.sample(AUTHORS, k=rng.choice([1, 1, 1, 2]))

    return {
        # Every tag a STRING — they are the row's identity, and `1` and `"1"`
        # stringify alike.
        "tags": {
            "asset": asset,
            "asset_class": asset_class,
            "source": source,
            "slant": story.slant,
        },
        "fields": {
            "title": title,
            "description": story.body,
            "authors": authors,
            "byline": ", ".join(authors),
            "sentiment": sentiment,
            # AGE is derived and shipped, because the consumer that renders it
            # and the consumer that filters on it must agree — and `age_secs`
            # is the one a rule can compare numerically.
            "age": humanise(now - published),
            "age_secs": int((now - published).total_seconds()),
            "pubdate": _nanos(published),
            "moddate": _nanos(modified),
            "topic1": w[0],
            "topic2": w[1],
            "topic3": w[2],
            "topic4": w[3],
            "topic5": w[4],
            "topic6": w[5],
            "topics": TOPICS,
        },
        "time": _nanos(now),
    }


def handle(line: str, ctl: Control, rng: random.Random) -> None:
    """One command from stdin — the `[[action]]` entries in `news.toml`.

    Anything unrecognised is REPORTED, never ignored: a control channel that
    silently drops what it does not understand is worse than none, because the
    operator sees the action fire and nothing happen.
    """
    parts = decode(line)
    if not parts:
        return
    cmd, args = parts[0], parts[1:]
    if cmd == "pause":
        ctl.paused = True
        note("paused")
    elif cmd == "resume":
        ctl.paused = False
        note("resumed")
    elif cmd == "rate" and args:
        try:
            ctl.rate = min(500.0, max(0.01, float(args[0])))
            note(f"rate {ctl.rate}/s")
        except ValueError:
            note(f"rate: {args[0]!r} is not a number")
    elif cmd == "slant" and args:
        want = args[0].lower()
        if want in BANDS or want == "all":
            ctl.slant = None if want == "all" else want
            note(f"emitting {want}")
        else:
            note(f"slant: unknown {want!r} — bullish, bearish, neutral or all")
    elif cmd == "asset" and args:
        want = args[0].upper()
        known = {a for a, _ in ASSETS}
        if want in known or want == "ALL":
            ctl.asset = None if want == "ALL" else want
            note(f"asset {want}")
        else:
            note(f"asset: unknown {want!r} — try one of {sorted(known)[:6]}…")
    elif cmd == "breaking":
        # One story now, whatever the rate — the reason a wire has a control
        # channel at all. Used to test the "newest on top" behaviour without
        # waiting for the cadence.
        ctl.backlog.append(make(rng, datetime.now(timezone.utc)))
        note("breaking story queued")
    elif cmd == "status":
        note(
            f"{ctl.published} published · {ctl.rate}/s · "
            f"{'paused' if ctl.paused else 'running'} · seed {ctl.seed} · "
            f"slant {ctl.slant or 'all'} · asset {ctl.asset or 'all'}"
        )
    else:
        note(f"unknown command {line.strip()!r}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--rate", type=float, default=1.0,
                    help="headlines per second (default 1)")
    ap.add_argument("--seed", type=int, default=None,
                    help="fix the wire; random if omitted")
    ap.add_argument("--slant", default=None, help="bullish / bearish / neutral")
    ap.add_argument("--asset", default=None, help="one asset only")
    ap.add_argument("--count", type=int, default=0,
                    help="emit N headlines and exit (0 = forever)")
    args = ap.parse_args()

    seed = args.seed if args.seed is not None else random.randrange(1 << 30)
    rng = random.Random(seed)
    ctl = Control(rate=max(0.01, args.rate), slant=args.slant,
                  asset=args.asset.upper() if args.asset else None, seed=seed)

    # ARGV IS VALIDATED THE WAY THE COMMANDS ARE. The `slant` and `asset`
    # commands check what they are given and say so; `--slant`/`--asset` did
    # not, so an unknown value was accepted and then matched nothing — and the
    # loop `continue`s past a filtered draw without sleeping, so the service
    # pinned a core at 100% forever and published nothing.
    if ctl.slant is not None and ctl.slant not in BANDS:
        note(f"--slant: unknown {ctl.slant!r} — {' / '.join(sorted(BANDS))}")
        return 2
    if ctl.asset is not None and ctl.asset not in {a for a, _ in ASSETS}:
        known = sorted({a for a, _ in ASSETS})
        note(f"--asset: unknown {ctl.asset!r} — try one of {known[:6]}…")
        return 2

    note(f"news: seed {seed} · {len(STORIES)} stories · {len(ASSETS)} assets · "
         f"{len(SOURCES)} sources · topics {TOPICS}")

    # THE SCHEMA FIRST, always. The console types every value against it, so a
    # story arriving ahead of it cannot be typed and is refused.
    print(envelope("schema", SCHEMA), flush=True)

    if args.count:
        for _ in range(args.count):
            print(envelope("story", make(rng, datetime.now(timezone.utc))))
        sys.stdout.flush()
        return 0

    # `Commands` is the shared reader — see `_wire.Commands`.
    cmds = Commands()

    try:
        while True:
            for line in cmds.poll():
                handle(line, ctl, rng)

            if ctl.paused and not ctl.backlog:
                time.sleep(0.05)
                continue

            row = ctl.backlog.pop(0) if ctl.backlog else make(
                rng, datetime.now(timezone.utc))
            # The filters are applied AFTER the draw so the rng stream does not
            # depend on them — the same seed gives the same wire whether or not
            # the operator narrowed it.
            if ctl.slant and row["tags"]["slant"] != ctl.slant:
                continue
            if ctl.asset and row["tags"]["asset"] != ctl.asset:
                continue
            print(envelope("story", row), flush=True)
            ctl.published += 1
            time.sleep(max(0.0, 1.0 / ctl.rate))
    except (BrokenPipeError, KeyboardInterrupt):
        return 0
    finally:
        sel.close()


if __name__ == "__main__":
    sys.exit(main())
