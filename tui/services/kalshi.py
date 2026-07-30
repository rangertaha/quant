#!/usr/bin/env python3
"""Live Kalshi markets, from the public trade API.

Real prediction-market data from the CFTC-regulated exchange: the top markets by
volume, their quotes, sizes, volume and open interest, refreshed on a clock.

    stdout  a `schema` line, then one `quote` envelope per market per poll
    stdin   JSON envelope or plain text — see `_wire.decode`
    stderr  human-readable notices; the manager shows these as task-log rows

    python3 services/kalshi.py                    # top 20 by volume, every 2s
    python3 services/kalshi.py --markets 40 --rate 1
    python3 services/kalshi.py --series KXBTC     # one series only
    python3 services/kalshi.py --once             # one poll, then exit

WHY THIS POLLS AND `polymarket.py` DOES NOT
-------------------------------------------
**Kalshi's websocket requires credentials.** `wss://api.elections.kalshi.com/
trade-api/ws/v2` answers an unauthenticated handshake with `401 Unauthorized`;
it wants an API key id and a request signed with an RSA private key, which is
neither keyless nor standard-library. Polymarket's market socket is public, so
that service streams and this one polls.

That is a property of the venue, not a shortcut. It is written down because the
two services sit side by side in this directory and the difference would
otherwise read as one of them being unfinished. If an operator supplies keys,
the signed websocket is the upgrade — and the shape here does not have to
change, because a poll and a push produce the same points.

The poll is ONE request per tick regardless of how many markets are watched:
`/markets?tickers=a,b,c` takes them all at once. A service that issued a request
per market would be rate-limited into uselessness at any interesting width.

DOLLARS, NOT CENTS
------------------
Kalshi contracts settle at $1, so a price in dollars IS the probability:
`"0.0090"` is 0.9%. The `_dollars` fields are used directly and carried as exact
decimal STRINGS, the same as Polymarket's, so the two venues are directly
comparable in a pane without either being converted.

The API renamed these fields — `yes_bid` became `yes_bid_dollars`, `volume`
became `volume_fp`. Reading the old names returns `None` for every market, which
looks exactly like an exchange with no quotes on it; the names here are the ones
the live API actually serves.
"""

from __future__ import annotations

import argparse
import json
import selectors
import sys
import time
from dataclasses import dataclass, field

from _net import get_json
from _wire import decode, note

# --- the venue ---------------------------------------------------------------

BASE = "https://api.elections.kalshi.com/trade-api/v2"

MEASUREMENT = "kalshi"

# The IDENTITY of a row: one market. `event` and `status` are functions of the
# ticker, so tagging them costs no cardinality and buys a cheap filter.
TAGS = ("ticker", "event", "status")

SCHEMA = {
    "version": 1,
    "measurement": MEASUREMENT,
    "tags": [{"id": t} for t in TAGS],
    "fields": [
        {"id": "title", "type": "text"},
        {"id": "subtitle", "type": "text"},
        # The book, in probability. Exact strings — these are the numbers a
        # threshold rule compares against, and a float cannot be made exact
        # again once it has been one.
        {"id": "yes_bid", "type": "decimal"},
        {"id": "yes_ask", "type": "decimal"},
        {"id": "no_bid", "type": "decimal"},
        {"id": "no_ask", "type": "decimal"},
        {"id": "mid", "type": "decimal"},
        {"id": "spread", "type": "decimal"},
        {"id": "last", "type": "decimal"},
        {"id": "previous", "type": "decimal"},
        # Both, deliberately: a console should be able to sort by the number and
        # show the sign, and deriving one from the other at the far end is how a
        # change comes to disagree with the price it was made from.
        {"id": "change", "type": "decimal"},
        {"id": "yes_bid_size", "type": "decimal"},
        {"id": "yes_ask_size", "type": "decimal"},
        {"id": "volume", "type": "decimal"},
        {"id": "volume_24h", "type": "decimal"},
        {"id": "open_interest", "type": "decimal"},
        {"id": "liquidity", "type": "decimal"},
        {"id": "market_type", "type": "text"},
        # Epoch nanoseconds, so no consumer parses a date on the hot path and
        # no timezone can be lost on the way.
        {"id": "close_time", "type": "timestamp"},
    ],
    # A BLOTTER: one row per market, last value wins.
    "retain": {"mode": "last", "series_max": 2000},
    "actions": [
        {"id": "pause", "label": "Pause"},
        {"id": "resume", "label": "Resume"},
        {"id": "status", "label": "Status"},
        {
            "id": "rate",
            "label": "Rate",
            "params": [{"id": "seconds", "type": "float", "default": 2.0}],
        },
        {
            "id": "watch",
            "label": "Watch",
            "params": [{"id": "markets", "type": "integer", "default": 20}],
        },
    ],
}


def envelope(event: str, data: dict) -> str:
    return json.dumps({"event": event, "data": data}, separators=(",", ":"))


def num(v) -> float:
    """A venue string as a float, for arithmetic and ordering only."""
    try:
        return float(v)
    except (TypeError, ValueError):
        return 0.0


def dec(v) -> str | None:
    """A venue value as an exact decimal string, or `None` if it has none.

    Venue strings pass through UNTOUCHED — re-formatting a decimal is how digits
    get lost. `None` means the field is ABSENT from the point rather than zero:
    a market with no bid is not a market where you can sell at nought, and the
    difference is one a trader reads off the screen without thinking about it.
    """
    if v is None or v == "":
        return None
    if isinstance(v, str):
        return v.strip() or None
    return f"{float(v):.4f}"


def rfc3339_nanos(s) -> int | None:
    """An RFC 3339 close time as epoch nanoseconds."""
    if not s:
        return None
    try:
        from datetime import datetime

        return int(datetime.fromisoformat(str(s).replace("Z", "+00:00")).timestamp() * 1_000_000_000)
    except (ValueError, TypeError):
        return None


@dataclass
class Control:
    paused: bool = False
    rate: float = 2.0
    markets: int = 20
    series: str | None = None
    polls: int = 0
    published: int = 0
    tickers: list = field(default_factory=list)


# --- discovery ---------------------------------------------------------------


def discover(ctl: Control) -> list[str]:
    """The tickers worth watching: open markets with volume, busiest first.

    **Volume is the filter that matters.** Kalshi lists many thousands of open
    markets and most are auto-generated combinations that have never traded —
    their quotes are `0.0000`/`1.0000` and their books are empty. A feed pointed
    at those is indistinguishable from a feed that is broken, so this ranks by
    `volume_fp` and takes the top.

    Paged, because the busiest market is not reliably on the first page.
    """
    out: list[dict] = []
    cursor = ""
    for _ in range(6):
        url = f"{BASE}/markets?limit=1000&status=open"
        if ctl.series:
            url += f"&series_ticker={ctl.series}"
        if cursor:
            url += f"&cursor={cursor}"
        page = get_json(url, timeout=30)
        out += page.get("markets") or []
        cursor = page.get("cursor") or ""
        if not cursor:
            break
    def quoted(m: dict) -> bool:
        """Is there a real two-sided book here?

        Volume alone is not enough, and assuming it was is what this function
        got wrong first. Kalshi's auto-generated multi-game combinations
        accumulate volume and still quote `0.0000` / `1.0000` with zero
        liquidity — a full-width spread, which is the API's way of saying there
        is nothing resting. A pane of those shows a wall of empty books and is
        indistinguishable from a feed that does not work.
        """
        bid, ask = num(m.get("yes_bid_dollars")), num(m.get("yes_ask_dollars"))
        return bid > 0.0 and ask < 1.0 and ask >= bid

    traded = [m for m in out if num(m.get("volume_fp")) > 0 and quoted(m)]
    # FALL BACK rather than return nothing. Every market can be one-sided at
    # 4am, and a feed that produced silence then — with no line saying why —
    # would be the failure this whole filter exists to avoid. Reported, so the
    # operator knows which of the two they are looking at.
    if not traded:
        traded = [m for m in out if num(m.get("volume_fp")) > 0]
        if traded:
            note("no two-sided books right now — falling back to volume alone")
    # A `--series` run keeps everything: the operator named it, and a quiet
    # series is still the one they asked for.
    if not traded and ctl.series:
        traded = out
    traded.sort(key=lambda m: -num(m.get("volume_fp")))
    return [m["ticker"] for m in traded[: max(1, ctl.markets)] if m.get("ticker")]


def poll(tickers: list[str]) -> list[dict]:
    """Every watched market, in ONE request."""
    if not tickers:
        return []
    url = f"{BASE}/markets?tickers={','.join(tickers)}"
    return (get_json(url, timeout=30) or {}).get("markets") or []


def point(m: dict) -> dict:
    """One market, as a point."""
    fields: dict = {}

    def put(key, value):
        if value is not None:
            fields[key] = value

    put("title", str(m.get("title") or "")[:160])
    put("subtitle", str(m.get("yes_sub_title") or "")[:80] or None)
    put("market_type", str(m.get("market_type") or "") or None)

    yb, ya = dec(m.get("yes_bid_dollars")), dec(m.get("yes_ask_dollars"))
    put("yes_bid", yb)
    put("yes_ask", ya)
    put("no_bid", dec(m.get("no_bid_dollars")))
    put("no_ask", dec(m.get("no_ask_dollars")))
    if yb and ya:
        put("mid", f"{(num(yb) + num(ya)) / 2:.4f}")
        put("spread", f"{num(ya) - num(yb):.4f}")

    last, prev = dec(m.get("last_price_dollars")), dec(m.get("previous_price_dollars"))
    put("last", last)
    put("previous", prev)
    if last and prev:
        put("change", f"{num(last) - num(prev):.4f}")

    put("yes_bid_size", dec(m.get("yes_bid_size_fp")))
    put("yes_ask_size", dec(m.get("yes_ask_size_fp")))
    put("volume", dec(m.get("volume_fp")))
    put("volume_24h", dec(m.get("volume_24h_fp")))
    put("open_interest", dec(m.get("open_interest_fp")))
    put("liquidity", dec(m.get("liquidity_dollars")))
    put("close_time", rfc3339_nanos(m.get("close_time")))

    return {
        "tags": {
            "ticker": str(m.get("ticker") or ""),
            "event": str(m.get("event_ticker") or ""),
            "status": str(m.get("status") or ""),
        },
        "fields": fields,
        "time": time.time_ns(),
    }


# --- the control channel -----------------------------------------------------


def handle(line: str, ctl: Control) -> bool:
    """One command. Returns whether the watch list needs rebuilding."""
    parts = decode(line)
    if not parts:
        return False
    cmd, args = parts[0], parts[1:]
    if cmd == "pause":
        ctl.paused = True
        note("paused")
    elif cmd == "resume":
        ctl.paused = False
        note("resumed")
    elif cmd == "rate" and args:
        try:
            # FLOORED, not trusted. A zero interval is a busy loop against a
            # real exchange, which is how an IP gets rate-limited.
            ctl.rate = max(0.5, min(3600.0, float(args[0])))
            note(f"every {ctl.rate}s")
        except ValueError:
            note(f"rate wants a number, got {args[0]!r}")
    elif cmd == "watch" and args:
        try:
            ctl.markets = max(1, min(200, int(float(args[0]))))
            note(f"watching top {ctl.markets} by volume")
            return True
        except ValueError:
            note(f"watch wants a number, got {args[0]!r}")
    elif cmd == "status":
        note(
            f"{len(ctl.tickers)} market(s) · {ctl.polls} poll(s) · "
            f"{ctl.published} point(s) · every {ctl.rate}s · "
            f"{'paused' if ctl.paused else 'running'} · {ctl.series or 'all series'}"
        )
    else:
        note(f"unknown command {line.strip()!r}")
    return False


# --- the loop ----------------------------------------------------------------


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--markets", type=int, default=20,
                    help="how many markets to watch, by volume (default 20)")
    ap.add_argument("--rate", type=float, default=2.0,
                    help="seconds between polls (default 2)")
    ap.add_argument("--series", default=None,
                    help="one series ticker only, e.g. KXBTC")
    ap.add_argument("--once", action="store_true",
                    help="poll once and exit — for testing")
    args = ap.parse_args()

    ctl = Control(rate=max(0.5, args.rate), markets=max(1, args.markets), series=args.series)

    # THE SCHEMA FIRST, before any point and before the network is touched, so a
    # feed whose venue is unreachable still tells the console what it would send.
    print(envelope("schema", SCHEMA), flush=True)

    try:
        ctl.tickers = discover(ctl)
    except Exception as e:  # noqa: BLE001 — any network failure is the same here
        note(f"cannot reach Kalshi: {e}")
        return 1
    if not ctl.tickers:
        note("no open markets matched")
        return 1
    note(f"kalshi: {len(ctl.tickers)} market(s) · every {ctl.rate}s"
         + (f" · series {ctl.series}" if ctl.series else ""))

    def tick() -> int:
        n = 0
        for m in poll(ctl.tickers):
            print(envelope("quote", point(m)), flush=True)
            n += 1
        ctl.polls += 1
        ctl.published += n
        return n

    if args.once:
        try:
            tick()
        except Exception as e:  # noqa: BLE001
            note(f"poll failed: {e}")
            return 1
        sys.stdout.flush()
        return 0

    # stdin is watched, never blocked on. A service that stops producing while
    # it waits for a command it may never get is a service that looks hung.
    sel = selectors.DefaultSelector()
    stdin_open = False
    try:
        sel.register(sys.stdin, selectors.EVENT_READ)
        stdin_open = True
    except (ValueError, OSError):
        note("no stdin — running without a control channel")

    fails = 0
    try:
        while True:
            if stdin_open:
                for key, _ in sel.select(timeout=0):
                    line = key.fileobj.readline()
                    if not line:
                        sel.unregister(sys.stdin)
                        stdin_open = False
                        break
                    if handle(line, ctl):
                        try:
                            ctl.tickers = discover(ctl)
                        except Exception as e:  # noqa: BLE001
                            note(f"rediscovery failed: {e}")

            if ctl.paused:
                time.sleep(0.1)
                continue

            try:
                tick()
                fails = 0
            except Exception as e:  # noqa: BLE001
                # A failed poll is NOT fatal. A public API rate-limits, times
                # out and returns a 5xx in the normal course of a week, and a
                # feed that exited on the first one would need a supervisor
                # restart to come back. Counted and reported; the interval backs
                # off so a struggling endpoint is not hammered.
                fails += 1
                note(f"poll failed ({fails}): {e}")
                time.sleep(min(30.0, ctl.rate * (2**min(fails, 5))))
                continue

            time.sleep(ctl.rate)
    except (BrokenPipeError, KeyboardInterrupt):
        return 0
    finally:
        sel.close()


if __name__ == "__main__":
    sys.exit(main())
