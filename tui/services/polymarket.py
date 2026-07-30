#!/usr/bin/env python3
"""Live Polymarket order books, over the public CLOB websocket.

Real prediction-market data, pushed — not polled. Polymarket's market websocket
is PUBLIC: no key, no signing, no account. A client subscribes by `token_id` and
receives a full `book` snapshot per token followed by incremental `price_change`
updates, and this folds those into a book and emits a point per update.

    stdout  a `schema` line, then one `quote` envelope per book update
    stdin   JSON envelope or plain text — see `_wire.decode`
    stderr  human-readable notices; the manager shows these as task-log rows

    python3 services/polymarket.py                  # top markets by volume
    python3 services/polymarket.py --markets 12
    python3 services/polymarket.py --slug will-x-happen
    python3 services/polymarket.py --once           # one book each, then exit

PROBABILITY SPACE
-----------------
Polymarket quotes each outcome directly as a probability: `"0.52"` is 52%, and
the YES and NO tokens of a binary market sum to about 1. There is no cents
conversion to do and none is done — the numbers on the wire are the numbers a
pane draws, carried as exact decimal STRINGS so a price never goes through a
float.

WHY TWO ENDPOINTS
-----------------
The websocket subscribes by `token_id` and knows nothing else — not the
question, not the outcome name. Those come from the Gamma REST API once, at
startup, and are attached as TAGS. A feed of anonymous 78-digit token ids is
data nobody can read.

Gamma is also the only way to find out what is worth watching: it can order by
volume and filter to markets that are actually open, which the CLOB market list
cannot. `--slug` pins one market instead.

THE CONTRACT
------------
Standard library only, via `_net` (HTTP + a small RFC 6455 client) and `_wire`
(the stdio envelope). Seeded determinism does not apply here and is not claimed:
this is a real venue, and two runs see whatever the market did.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
from dataclasses import dataclass, field

from _net import WebSocket, WebSocketError, get_json
from _wire import Commands, decode, note

# --- the venue ---------------------------------------------------------------

WS_URL = "wss://ws-subscriptions-clob.polymarket.com/ws/market"

# How long a connection must last to count as HEALTHY, in seconds. A socket that
# streamed for this long and then dropped is a routine disconnect, not a venue
# refusing us, so the next attempt starts from the bottom of the backoff again.
HEALTHY_AFTER = 60.0
GAMMA = "https://gamma-api.polymarket.com/markets"

MEASUREMENT = "polymarket"

# The IDENTITY of a row: one outcome of one market.
#
# `token` alone is unique — it is the ERC-1155 asset id — but a console filtering
# to one market or one side should not have to parse a 78-digit integer to do it,
# and a tag is what a filter is cheap on. The other three are functions of the
# token, so they cost no cardinality.
TAGS = ("token", "outcome", "slug", "condition")

SCHEMA = {
    "version": 1,
    "measurement": MEASUREMENT,
    "tags": [{"id": t} for t in TAGS],
    "fields": [
        {"id": "question", "type": "text"},
        # The book, in probability. Exact strings: a price that has been through
        # a float cannot be made exact again, and these are the numbers a
        # threshold rule compares against.
        {"id": "bid", "type": "decimal"},
        {"id": "ask", "type": "decimal"},
        {"id": "mid", "type": "decimal"},
        {"id": "spread", "type": "decimal"},
        {"id": "last", "type": "decimal"},
        # Resting size at the touch, and how deep the book goes. Sizes are
        # share counts and can be fractional, so decimal rather than integer.
        {"id": "bid_size", "type": "decimal"},
        {"id": "ask_size", "type": "decimal"},
        {"id": "bid_levels", "type": "integer"},
        {"id": "ask_levels", "type": "integer"},
        # What moved: a full snapshot or an incremental change. An enum, so a
        # filter on it is a picker.
        {"id": "event", "type": "enum", "of": ["book", "price_change"]},
        {"id": "tick_size", "type": "decimal"},
    ],
    # A BLOTTER: one row per outcome, last value wins. A window would keep every
    # tick of every level to draw a grid that shows only the newest.
    "retain": {"mode": "last", "series_max": 2000},
    "actions": [
        {"id": "pause", "label": "Pause"},
        {"id": "resume", "label": "Resume"},
        {"id": "status", "label": "Status"},
        {
            "id": "watch",
            "label": "Watch",
            # Re-subscribe to the top N markets by volume. The one control that
            # changes what the feed is about, so it asks first.
            "params": [{"id": "markets", "type": "integer", "default": 8}],
        },
    ],
}


def envelope(event: str, data: dict) -> str:
    return json.dumps({"event": event, "data": data}, separators=(",", ":"))


def dec(v) -> str:
    """A number as an exact decimal string, fixed-point and never an exponent.

    Values arrive from the venue already as strings (`"0.52"`); those are passed
    through UNTOUCHED, because re-formatting a decimal is how digits get lost.
    Only computed values — a mid, a spread — are formatted here, and at four
    places, which is finer than Polymarket's smallest tick.
    """
    if isinstance(v, str):
        return v.strip() or "0"
    return f"{float(v):.4f}"


# --- what is being watched ---------------------------------------------------


@dataclass
class Token:
    """One outcome of one market: what the websocket calls it, and what it is."""

    token_id: str
    outcome: str
    slug: str
    condition: str
    question: str


def _num(v: object) -> float | None:
    """`v` as a float, or `None` when it is not one.

    The venue's numbers arrive as strings and occasionally not at all. Every
    level in a book goes through here on the way in, so nothing that cannot be
    sorted or sent as a decimal is ever stored — `best()` sorts with
    `key=float` and a single junk key takes the whole connection down.
    """
    try:
        return float(v)  # type: ignore[arg-type]
    except (TypeError, ValueError):
        return None


def _levels(raw: object) -> dict[str, str]:
    """A snapshot's side, keeping only the levels that are numbers."""
    out: dict[str, str] = {}
    for lv in raw or []:
        if not isinstance(lv, dict):
            continue
        price, size = lv.get("price"), lv.get("size")
        if _num(price) is None or _num(size) is None:
            continue
        out[str(price)] = str(size)
    return out


@dataclass
class Book:
    """A maintained order book for one token, in probability space.

    `bids`/`asks` map a price to the total resting size at it. Folded from a
    `book` snapshot and then `price_change` updates, exactly as the venue sends
    them: a change SETS the size at a level, and a size of zero removes it.
    """

    bids: dict = field(default_factory=dict)
    asks: dict = field(default_factory=dict)
    last: str = ""
    tick: str = ""

    def snapshot(self, msg: dict) -> None:
        self.bids = _levels(msg.get("bids"))
        self.asks = _levels(msg.get("asks"))
        self.last = msg.get("last_trade_price") or self.last
        self.tick = msg.get("tick_size") or self.tick

    def change(self, price: object, size: object, side: str) -> None:
        """One level SET to `size`, or removed when that is zero or absent.

        **A level that is not a number is not a level.** The caller used to
        hand this `str(ch.get("size"))`, so a change with no `size` in it
        arrived as the literal string `"None"` — which is not in any
        zero-sentinel, so the level was SET to `"None"`. That string then went
        out as a `decimal` field, and `best()` sorts levels with `key=float`,
        so the next update raised `ValueError` out of the read loop, the
        connection was torn down as a "stream error", and the feed reconnected
        on every malformed message the venue happened to send.
        """
        book = self.bids if side.upper() in ("BUY", "BID") else self.asks
        p = _num(price)
        if p is None:
            return
        key = str(price)
        n = _num(size)
        if n is None or n == 0.0:
            book.pop(key, None)
        else:
            book[key] = str(size)

    def best(self) -> tuple[str, str, str, str]:
        """Best bid, its size, best ask, its size — empty strings when a side is.

        Compared as FLOATS to find the best level and returned as the venue's
        own STRINGS. Sorting decimal strings lexically would put `"0.9"` above
        `"0.15"`, and re-formatting the winner would risk changing it.
        """
        b = max(self.bids, key=float, default="")
        a = min(self.asks, key=float, default="")
        return b, self.bids.get(b, ""), a, self.asks.get(a, "")


@dataclass
class Control:
    """What an operator can change while it runs."""

    paused: bool = False
    markets: int = 8
    slug: str | None = None
    published: int = 0
    tokens: dict = field(default_factory=dict)


# --- discovery ---------------------------------------------------------------


def discover(ctl: Control) -> list[Token]:
    """Which tokens to subscribe to, from Gamma.

    Ordered by volume so a default run watches something that actually trades:
    a feed pointed at four dormant markets looks identical to a feed that is
    broken. `--slug` overrides it for the case where the operator knows exactly
    which market they mean.
    """
    if ctl.slug:
        url = f"{GAMMA}?slug={ctl.slug}"
    else:
        url = (
            f"{GAMMA}?active=true&closed=false&archived=false"
            f"&limit={max(1, ctl.markets)}&order=volumeNum&ascending=false"
        )
    out: list[Token] = []
    for m in get_json(url) or []:
        # Gamma returns these two as JSON-encoded STRINGS inside the JSON, which
        # is a wart of that API rather than a mistake here.
        try:
            ids = json.loads(m.get("clobTokenIds") or "[]")
            outs = json.loads(m.get("outcomes") or "[]")
        except json.JSONDecodeError:
            continue
        for i, tid in enumerate(ids):
            out.append(
                Token(
                    token_id=str(tid),
                    outcome=str(outs[i]) if i < len(outs) else "?",
                    slug=str(m.get("slug") or "")[:80],
                    condition=str(m.get("conditionId") or "")[:20],
                    question=str(m.get("question") or "")[:120],
                )
            )
    return out


def point(tok: Token, book: Book, event: str) -> dict:
    """One book, as a point."""
    bid, bid_sz, ask, ask_sz = book.best()
    fields = {
        "question": tok.question,
        "event": event,
        "bid_levels": len(book.bids),
        "ask_levels": len(book.asks),
    }
    # A side with no resting orders is ABSENT, not zero. An empty book is not a
    # market where you can sell at nought, and a pane draws a blank for the one
    # and a price for the other.
    if bid:
        fields["bid"] = dec(bid)
        fields["bid_size"] = dec(bid_sz)
    if ask:
        fields["ask"] = dec(ask)
        fields["ask_size"] = dec(ask_sz)
    if bid and ask:
        fields["mid"] = dec((float(bid) + float(ask)) / 2)
        fields["spread"] = dec(float(ask) - float(bid))
    if book.last:
        fields["last"] = dec(book.last)
    if book.tick:
        fields["tick_size"] = dec(book.tick)
    return {
        "tags": {
            "token": tok.token_id,
            "outcome": tok.outcome,
            "slug": tok.slug,
            "condition": tok.condition,
        },
        "fields": fields,
        "time": time.time_ns(),
    }


# --- the control channel -----------------------------------------------------


def handle(line: str, ctl: Control) -> bool:
    """One command. Returns whether the subscription needs rebuilding."""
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
    elif cmd == "watch" and args:
        try:
            # Capped: every token is a subscription and a row, and an operator
            # asking for a thousand markets would be asking the venue to push
            # more than a console can draw.
            ctl.markets = max(1, min(50, int(float(args[0]))))
            ctl.slug = None
            note(f"watching top {ctl.markets} by volume")
            return True
        except ValueError:
            note(f"watch wants a number, got {args[0]!r}")
    elif cmd == "status":
        note(
            f"{len(ctl.tokens)} token(s) · {ctl.published} update(s) · "
            f"{'paused' if ctl.paused else 'running'} · "
            f"{ctl.slug or f'top {ctl.markets} by volume'}"
        )
    else:
        # Never ignored: a control channel that silently drops what it does not
        # understand is worse than none, because the operator sees the action
        # fire and nothing happen.
        note(f"unknown command {line.strip()!r}")
    return False


# --- the loop ----------------------------------------------------------------


def run_once(ctl: Control, tokens: list[Token], cmds: Commands) -> int:
    """One websocket connection, until it drops. Returns updates published.

    `cmds` is the control channel and OUTLIVES the connection: a reader made
    per connection would drop whatever the console had already written into
    its buffer when the socket dropped.
    """
    books: dict[str, Book] = {t.token_id: Book() for t in tokens}
    ws = WebSocket(WS_URL)
    try:
        ws.send(json.dumps({"assets_ids": [t.token_id for t in tokens], "type": "market"}))
        note(f"subscribed to {len(tokens)} token(s)")

        published = 0
        while True:
            for line in cmds.poll():
                if handle(line, ctl):
                    return published  # rebuild the subscription

            # A short read timeout so stdin is answered on a quiet market. A
            # service that blocks forever waiting for a tick cannot be paused.
            text = ws.recv_text(timeout=1.0)
            if text is None:
                continue
            try:
                msg = json.loads(text)
            except json.JSONDecodeError:
                continue
            # The venue sends a bare object or an array of them, depending on
            # the event. Both are normal.
            for m in msg if isinstance(msg, list) else [msg]:
                if not isinstance(m, dict):
                    continue
                published += emit(m, ctl, books, tokens)
        return published
    finally:
        ws.close()


def emit(m: dict, ctl: Control, books: dict, tokens: list[Token]) -> int:
    """Fold one message into the books and print what changed."""
    by_id = {t.token_id: t for t in tokens}
    kind = m.get("event_type")
    touched: set[str] = set()

    if kind == "book":
        tid = str(m.get("asset_id") or "")
        if tid in books:
            books[tid].snapshot(m)
            touched.add(tid)
    elif kind == "price_change":
        # **`price_changes`, not `changes`.** The venue nests the asset id inside
        # each change and carries only the market id at the top level. An older
        # spelling put `changes` beside a single `asset_id`; a reader written to
        # that folds nothing and reports no error, which is the worst way for a
        # feed to be wrong. Both are accepted so neither shape goes silent.
        for ch in m.get("price_changes") or m.get("changes") or []:
            tid = str(ch.get("asset_id") or m.get("asset_id") or "")
            if tid not in books:
                continue
            books[tid].change(ch.get("price"), ch.get("size"), str(ch.get("side") or ""))
            touched.add(tid)
    else:
        return 0

    if ctl.paused:
        return 0
    n = 0
    for tid in touched:
        print(envelope("quote", point(by_id[tid], books[tid], kind)), flush=True)
        n += 1
    ctl.published += n
    return n


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--markets", type=int, default=8,
                    help="how many markets to watch, by volume (default 8)")
    ap.add_argument("--slug", default=None,
                    help="watch one market by its Polymarket slug")
    ap.add_argument("--once", action="store_true",
                    help="emit one book per token and exit — for testing")
    args = ap.parse_args()

    ctl = Control(markets=max(1, args.markets), slug=args.slug)

    # THE SCHEMA FIRST, before any point and before the network is touched. A
    # console types every value against it, so a point that arrives ahead of it
    # cannot be typed — and declaring it up front means a feed whose venue is
    # unreachable still tells the console what it WOULD send.
    print(envelope("schema", SCHEMA), flush=True)

    try:
        tokens = discover(ctl)
    except Exception as e:  # noqa: BLE001 — any network failure is the same here
        note(f"cannot reach Gamma: {e}")
        return 1
    if not tokens:
        note("no open markets matched")
        return 1
    ctl.tokens = {t.token_id: t for t in tokens}
    note(f"polymarket: {len(tokens)} token(s) across "
         f"{len({t.slug for t in tokens})} market(s)")

    if args.once:
        books = {t.token_id: Book() for t in tokens}
        ws = WebSocket(WS_URL)
        try:
            ws.send(json.dumps({"assets_ids": list(books), "type": "market"}))
            seen: set[str] = set()
            deadline = time.monotonic() + 20
            while len(seen) < len(books) and time.monotonic() < deadline:
                text = ws.recv_text(timeout=5.0)
                if text is None:
                    continue
                msg = json.loads(text)
                for m in msg if isinstance(msg, list) else [msg]:
                    if isinstance(m, dict) and m.get("event_type") == "book":
                        tid = str(m.get("asset_id") or "")
                        if tid in books and tid not in seen:
                            books[tid].snapshot(m)
                            print(envelope("quote", point(ctl.tokens[tid], books[tid], "book")))
                            seen.add(tid)
            sys.stdout.flush()
            return 0 if seen else 1
        finally:
            ws.close()

    # RECONNECT, with a capped backoff. A websocket to a public venue drops for
    # reasons that have nothing to do with this process, and a feed that gave up
    # on the first one would need a supervisor restart to come back — which
    # loses the subscription and the books with it.
    delay = 1.0
    cmds = Commands()
    while True:
        started = time.monotonic()
        try:
            run_once(ctl, tokens, cmds)
            delay = 1.0
        except WebSocketError as e:
            note(f"disconnected: {e}")
        except (BrokenPipeError, KeyboardInterrupt):
            return 0
        except Exception as e:  # noqa: BLE001
            note(f"stream error: {e}")
        # A CONNECTION THAT WORKED CLEARS THE BACKOFF. Without this the delay
        # only ever grew: an hour of clean streaming followed by a routine
        # disconnect waited as long as the tenth failure in a row, so a feed
        # that had been healthy all day came back thirty seconds late every
        # time. Reset on health, not on the exception, because a connection
        # that dies during the handshake is exactly what the backoff is for.
        if time.monotonic() - started >= HEALTHY_AFTER:
            delay = 1.0
        try:
            time.sleep(delay)
            delay = min(30.0, delay * 2)
            # Re-discover on the way back: `watch` may have changed what is
            # wanted, and a market can close while the socket is down.
            #
            # AN EMPTY RESULT IS NOT AN ANSWER. Gamma returning nothing — a
            # blip, a filter that matched nothing this minute — replaced a
            # working token list with none, and the next connection subscribed
            # to an empty set and sat there receiving nothing, for good. The
            # last known list is kept and the next attempt tries again.
            found = discover(ctl)
            if found:
                tokens = found
                ctl.tokens = {t.token_id: t for t in tokens}
            else:
                note("no open markets matched — keeping the last subscription")
        except (BrokenPipeError, KeyboardInterrupt):
            return 0
        except Exception as e:  # noqa: BLE001
            note(f"rediscovery failed: {e}")


if __name__ == "__main__":
    sys.exit(main())
