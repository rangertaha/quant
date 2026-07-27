"""Fake market data, generated once and shared by every populator.

Every script in this directory feeds the same data into a different transport —
a SQLite file, a REST endpoint, an SSE stream, a websocket, InfluxDB — so the
console shows the *same* board whichever source it is pointed at. That is the
point: when a grid looks wrong you want to know whether the transport is at
fault or the console is, and you cannot tell that if each script invents its own
numbers.

**Deterministic.** The same seed replays the same series, so an e2e assertion can
name a value instead of hoping. The walk is a seeded LCG rather than `random`,
because Python's Mersenne stream is not guaranteed stable across versions and a
test that pins a number would rot on an interpreter upgrade.

**Plausible.** Prices move by a bounded step from the previous close and each
bar's open/high/low/close are consistent (`low <= open,close <= high`). A feed
that emitted impossible bars would be a poor stand-in for a venue and would not
exercise the same code paths — the console has range checks and crossed-book
flagging that only fire on data shaped like the real thing.
"""

from __future__ import annotations

import time
from dataclasses import dataclass, asdict
from typing import Iterator

# The instruments, with a plausible opening level each so the columns are not
# all the same magnitude and a formatter has real widths to align.
ASSETS: dict[str, float] = {
    "BTC-USD": 62_840.0,
    "ETH-USD": 3_440.0,
    "SOL-USD": 141.0,
    "BNB-USD": 592.0,
    "XRP-USD": 0.62,
    "ADA-USD": 0.45,
    "DOGE-USD": 0.12,
    "AVAX-USD": 34.0,
}

VENUES = ("coinbase", "kraken", "binance")


class Lcg:
    """A tiny deterministic PRNG.

    Vendored rather than using `random` for the reason in the module docstring.
    `below` and `unit` both read the HIGH bits: the low bits of a
    power-of-two-modulus LCG have very short periods, so `next() % n` cycles —
    `% 8` repeats every 8 draws — and a feed whose asset column round-robins is
    not a feed.
    """

    def __init__(self, seed: int = 0x5EED_1234) -> None:
        self.state = (seed * 6_364_136_223_846_793_005 + 1) & 0xFFFF_FFFF_FFFF_FFFF

    def next(self) -> int:
        self.state = (
            self.state * 6_364_136_223_846_793_005 + 1_442_695_040_888_963_407
        ) & 0xFFFF_FFFF_FFFF_FFFF
        return self.state

    def unit(self) -> float:
        """A float in [0, 1)."""
        return (self.next() >> 11) / float(1 << 53)

    def below(self, n: int) -> int:
        """An int in [0, n), by multiply-shift off the high bits."""
        if n <= 0:
            return 0
        return (self.next() * n) >> 64


@dataclass(frozen=True)
class Bar:
    """One OHLCV bar — the shape every transport carries."""

    ts: int  # epoch milliseconds
    symbol: str
    venue: str
    open: float
    high: float
    low: float
    close: float
    volume: float

    def as_row(self) -> dict:
        return asdict(self)


def _round(symbol: str, v: float) -> float:
    """Round to a sensible tick for the level — a sub-dollar asset needs more
    places than a five-figure one, and a feed quoting BTC to 5dp reads as fake."""
    base = ASSETS.get(symbol, 100.0)
    places = 2 if base >= 100 else (3 if base >= 1 else 5)
    return round(v, places)


class Feed:
    """A walking market. Call `bar()` for one, or `stream()` to iterate."""

    def __init__(self, seed: int = 0x5EED_1234, start_ms: int | None = None) -> None:
        self.rng = Lcg(seed)
        self.last = dict(ASSETS)
        self.seq = 0
        # Time is a parameter, not a call to the clock: two scripts started a
        # second apart should still be able to produce identical series.
        self.ts = start_ms if start_ms is not None else int(time.time() * 1000)

    def bar(self, step_ms: int = 1000) -> Bar:
        symbol = list(ASSETS)[self.rng.below(len(ASSETS))]
        venue = VENUES[self.rng.below(len(VENUES))]
        open_ = self.last[symbol]
        # +/-0.5% per step: visible movement that stays plausible over a long run.
        drift = (self.rng.unit() - 0.5) * 0.01 * open_
        close = max(open_ + drift, open_ * 0.5)
        # High/low bracket BOTH ends, so the bar is internally consistent.
        spread = (self.rng.unit() * 0.004 + 0.0005) * open_
        high = max(open_, close) + spread * self.rng.unit()
        low = max(min(open_, close) - spread * self.rng.unit(), 1e-6)
        self.last[symbol] = close
        self.seq += 1
        self.ts += step_ms
        return Bar(
            ts=self.ts,
            symbol=symbol,
            venue=venue,
            open=_round(symbol, open_),
            high=_round(symbol, high),
            low=_round(symbol, low),
            close=_round(symbol, close),
            volume=round(self.rng.unit() * 500, 4),
        )

    def stream(self, count: int | None = None, step_ms: int = 1000) -> Iterator[Bar]:
        """Yield `count` bars, or forever when `count` is None."""
        made = 0
        while count is None or made < count:
            yield self.bar(step_ms)
            made += 1


def add_common_args(parser) -> None:
    """The flags every populator shares, so they cannot drift apart."""
    parser.add_argument(
        "--seed",
        type=lambda s: int(s, 0),
        default=0x5EED_1234,
        help="PRNG seed; the same seed replays the same series (default: 0x5EED1234)",
    )
    parser.add_argument(
        "--count",
        type=int,
        default=500,
        help="how many bars to generate (streaming scripts: 0 = forever)",
    )
    parser.add_argument(
        "--step-ms",
        type=int,
        default=1000,
        help="simulated milliseconds between bars (default: 1000)",
    )
