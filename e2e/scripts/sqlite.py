#!/usr/bin/env python3
"""Populate a SQLite file — the console's `sqlite` data-source kind.

    ./sqlite.py --out /tmp/quant-e2e.db --count 2000

Then in the console: SOURCE tab → pick a `sqlite` source whose `dsn` is that
path, and put a query on it, e.g.

    SELECT ts, symbol, venue, close, volume FROM bars ORDER BY ts DESC LIMIT 200

The console runs the operator's query verbatim, so the schema here is
deliberately boring and wide: every column is one a grid can render, and the
names are the ones a filter or an alert rule would be written against
(`close gt 60000`, `symbol eq BTC-USD`).

Rewrites the file from scratch each run so a repeated run with the same seed
leaves byte-identical data — an e2e fixture that accumulated would make the
second run of a test differ from the first.
"""

from __future__ import annotations

import argparse
import os
import sqlite3
import sys

from fakedata import Feed, add_common_args

SCHEMA = """
CREATE TABLE bars (
    ts      INTEGER NOT NULL,
    symbol  TEXT    NOT NULL,
    venue   TEXT    NOT NULL,
    open    REAL    NOT NULL,
    high    REAL    NOT NULL,
    low     REAL    NOT NULL,
    close   REAL    NOT NULL,
    volume  REAL    NOT NULL,
    PRIMARY KEY (ts, symbol, venue)
);
-- The console's grid holds its cursor by row IDENTITY, and orders by ts on the
-- way in; without this every poll is a full scan of the table.
CREATE INDEX bars_ts ON bars (ts DESC);
CREATE INDEX bars_symbol ON bars (symbol, ts DESC);
"""


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    add_common_args(p)
    p.add_argument(
        "--out",
        default="/tmp/quant-e2e.db",
        help="SQLite file to (re)create (default: /tmp/quant-e2e.db)",
    )
    args = p.parse_args()

    # Rewritten, not appended: a fixture that accumulates makes the second run
    # of a test differ from the first for reasons the test cannot see.
    if os.path.exists(args.out):
        os.remove(args.out)

    conn = sqlite3.connect(args.out)
    try:
        conn.executescript(SCHEMA)
        feed = Feed(seed=args.seed)
        rows = [
            (b.ts, b.symbol, b.venue, b.open, b.high, b.low, b.close, b.volume)
            for b in feed.stream(count=args.count, step_ms=args.step_ms)
        ]
        # The primary key is (ts, symbol, venue) and the walk can revisit a
        # symbol within one timestamp step, so collisions are expected rather
        # than exceptional — the newest wins, as it would from a real feed.
        conn.executemany(
            "INSERT OR REPLACE INTO bars"
            " (ts, symbol, venue, open, high, low, close, volume)"
            " VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            rows,
        )
        conn.commit()
        kept = conn.execute("SELECT COUNT(*) FROM bars").fetchone()[0]
    finally:
        conn.close()

    print(f"wrote {kept} bars to {args.out} (seed {args.seed:#x})")
    print("console: set a `sqlite` source's dsn to this path, then on SOURCE:")
    print(
        "  SELECT ts, symbol, venue, close, volume"
        " FROM bars ORDER BY ts DESC LIMIT 200"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
