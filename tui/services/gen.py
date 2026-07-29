#!/usr/bin/env python3
"""Endless synthetic market data — 1000 instruments, every market, every currency.

Written for the console's task/service manager (`docs/planning/task-manager.md`).
The contract is a process, a pipe and a line format; this is the reference
implementation of the producing side.

    stdout  one JSON object per line (NDJSON), flushed every line
    stdin   one command per line — the service manager writes the custom
            actions declared in `gen.toml` here
    stderr  human-readable notices; the manager shows these as task-log rows

Nothing is imported that is not in the standard library, on purpose: a service
that needs `pip install` before it will start is a service that will be found
broken on the machine where it matters.

WHY THE UNIVERSE IS GENERATED, NOT LISTED
-----------------------------------------
A thousand hand-written instruments would be a thousand lines to maintain and
would still be a fiction. These are composed from real market structure — the
ISO 4217 currency codes, the ISO 10383 style venue MICs, the asset classes a
multi-market console actually has to draw — so the SHAPES are right: a JPY pair
quotes with no decimals, a JGB quotes in yield, a crypto perp has funding, an
option has a strike and an expiry. Getting those shapes right is the whole
value of fake data; the numbers themselves are noise either way.

DETERMINISM
-----------
Seeded, and the seed is printed. Two runs with the same seed produce the same
universe and the same walk, so a bug seen once can be seen again — which is the
difference between a fixture and a random number generator.
"""

from __future__ import annotations

import argparse
import json
import math
import random
import selectors
import sys
import time
from dataclasses import dataclass, field

# --- the world -------------------------------------------------------------

# ISO 4217, the active codes. Every currency on earth, which is the ask — and
# the reason the ask is interesting: the minor-unit column is what makes a
# renderer honest. JPY has no decimal places, KWD has three, and a console that
# assumes two draws ¥150.00 and KD 1.23 both wrong.
CURRENCIES: dict[str, int] = {
    "AED": 2, "AFN": 2, "ALL": 2, "AMD": 2, "ANG": 2, "AOA": 2, "ARS": 2,
    "AUD": 2, "AWG": 2, "AZN": 2, "BAM": 2, "BBD": 2, "BDT": 2, "BGN": 2,
    "BHD": 3, "BIF": 0, "BMD": 2, "BND": 2, "BOB": 2, "BRL": 2, "BSD": 2,
    "BTN": 2, "BWP": 2, "BYN": 2, "BZD": 2, "CAD": 2, "CDF": 2, "CHF": 2,
    "CLP": 0, "CNY": 2, "COP": 2, "CRC": 2, "CUP": 2, "CVE": 2, "CZK": 2,
    "DJF": 0, "DKK": 2, "DOP": 2, "DZD": 2, "EGP": 2, "ERN": 2, "ETB": 2,
    "EUR": 2, "FJD": 2, "FKP": 2, "GBP": 2, "GEL": 2, "GHS": 2, "GIP": 2,
    "GMD": 2, "GNF": 0, "GTQ": 2, "GYD": 2, "HKD": 2, "HNL": 2, "HTG": 2,
    "HUF": 2, "IDR": 2, "ILS": 2, "INR": 2, "IQD": 3, "IRR": 2, "ISK": 0,
    "JMD": 2, "JOD": 3, "JPY": 0, "KES": 2, "KGS": 2, "KHR": 2, "KMF": 0,
    "KPW": 2, "KRW": 0, "KWD": 3, "KYD": 2, "KZT": 2, "LAK": 2, "LBP": 2,
    "LKR": 2, "LRD": 2, "LSL": 2, "LYD": 3, "MAD": 2, "MDL": 2, "MGA": 2,
    "MKD": 2, "MMK": 2, "MNT": 2, "MOP": 2, "MRU": 2, "MUR": 2, "MVR": 2,
    "MWK": 2, "MXN": 2, "MYR": 2, "MZN": 2, "NAD": 2, "NGN": 2, "NIO": 2,
    "NOK": 2, "NPR": 2, "NZD": 2, "OMR": 3, "PAB": 2, "PEN": 2, "PGK": 2,
    "PHP": 2, "PKR": 2, "PLN": 2, "PYG": 0, "QAR": 2, "RON": 2, "RSD": 2,
    "RUB": 2, "RWF": 0, "SAR": 2, "SBD": 2, "SCR": 2, "SDG": 2, "SEK": 2,
    "SGD": 2, "SHP": 2, "SLE": 2, "SOS": 2, "SRD": 2, "SSP": 2, "STN": 2,
    "SVC": 2, "SYP": 2, "SZL": 2, "THB": 2, "TJS": 2, "TMT": 2, "TND": 3,
    "TOP": 2, "TRY": 2, "TTD": 2, "TWD": 2, "TZS": 2, "UAH": 2, "UGX": 0,
    "USD": 2, "UYU": 2, "UZS": 2, "VED": 2, "VES": 2, "VND": 0, "VUV": 0,
    "WST": 2, "XAF": 0, "XCD": 2, "XOF": 0, "XPF": 0, "YER": 2, "ZAR": 2,
    "ZMW": 2, "ZWG": 2,
    # The precious metals share the 4217 namespace and are quoted per ounce.
    "XAU": 2, "XAG": 2, "XPT": 2, "XPD": 2,
}

# Venue MICs by region, with the currency each quotes in. Real codes, because a
# console that groups by venue should be exercised against the ones it will see.
VENUES: list[tuple[str, str, str]] = [
    ("XNYS", "New York Stock Exchange", "USD"),
    ("XNAS", "Nasdaq", "USD"),
    ("ARCX", "NYSE Arca", "USD"),
    ("XLON", "London Stock Exchange", "GBP"),
    ("XPAR", "Euronext Paris", "EUR"),
    ("XAMS", "Euronext Amsterdam", "EUR"),
    ("XETR", "Xetra", "EUR"),
    ("XMIL", "Borsa Italiana", "EUR"),
    ("XSWX", "SIX Swiss Exchange", "CHF"),
    ("XSTO", "Nasdaq Stockholm", "SEK"),
    ("XOSL", "Oslo Bors", "NOK"),
    ("XMAD", "Bolsa de Madrid", "EUR"),
    ("XTKS", "Tokyo Stock Exchange", "JPY"),
    ("XHKG", "Hong Kong Exchanges", "HKD"),
    ("XSHG", "Shanghai Stock Exchange", "CNY"),
    ("XSHE", "Shenzhen Stock Exchange", "CNY"),
    ("XKRX", "Korea Exchange", "KRW"),
    ("XSES", "Singapore Exchange", "SGD"),
    ("XASX", "Australian Securities Exchange", "AUD"),
    ("XNSE", "National Stock Exchange of India", "INR"),
    ("XBOM", "BSE", "INR"),
    ("XTSE", "Toronto Stock Exchange", "CAD"),
    ("BVMF", "B3 Brasil", "BRL"),
    ("XMEX", "Bolsa Mexicana", "MXN"),
    ("XJSE", "Johannesburg Stock Exchange", "ZAR"),
    ("XIST", "Borsa Istanbul", "TRY"),
    ("XTAI", "Taiwan Stock Exchange", "TWD"),
    ("XBKK", "Stock Exchange of Thailand", "THB"),
    ("XIDX", "Indonesia Stock Exchange", "IDR"),
    ("XCME", "CME", "USD"),
    ("XCBT", "CBOT", "USD"),
    ("XNYM", "NYMEX", "USD"),
    ("XCEC", "COMEX", "USD"),
    ("IFEU", "ICE Futures Europe", "GBP"),
    ("XEUR", "Eurex", "EUR"),
    ("BINA", "Binance", "USDT"),
    ("CBSE", "Coinbase", "USD"),
    ("KRKN", "Kraken", "USD"),
    ("BYBT", "Bybit", "USDT"),
    ("OKEX", "OKX", "USDT"),
]

# The asset classes a multi-market console has to draw, and the share of the
# universe each takes. Weighted towards what an operator actually watches.
CLASSES: list[tuple[str, int]] = [
    ("equity", 300),
    ("fx", 150),
    ("crypto", 120),
    ("perp", 60),
    ("future", 110),
    ("option", 90),
    ("etf", 70),
    ("bond", 60),
    ("commodity", 25),
    ("index", 15),
]

EQUITY_ROOTS = [
    "AAPL", "MSFT", "NVDA", "AMZN", "GOOGL", "META", "TSLA", "BRK", "JPM",
    "V", "UNH", "XOM", "JNJ", "WMT", "PG", "MA", "HD", "CVX", "ABBV", "KO",
    "PEP", "COST", "MRK", "ADBE", "CSCO", "ACN", "MCD", "TMO", "ABT", "CRM",
    "NFLX", "AMD", "INTC", "QCOM", "TXN", "NKE", "PM", "ORCL", "IBM", "GE",
    "CAT", "BA", "MMM", "HON", "UPS", "LMT", "RTX", "DE", "SBUX", "GS",
]
FX_MAJORS = ["USD", "EUR", "JPY", "GBP", "CHF", "AUD", "NZD", "CAD", "CNY",
             "HKD", "SGD", "SEK", "NOK", "MXN", "ZAR", "TRY", "INR", "BRL"]
CRYPTO = ["BTC", "ETH", "SOL", "XRP", "ADA", "DOGE", "AVAX", "DOT", "LINK",
          "MATIC", "TON", "TRX", "LTC", "BCH", "ATOM", "NEAR", "APT", "ARB",
          "OP", "SUI", "INJ", "SEI", "TIA", "FIL", "ICP", "ETC", "XLM", "ALGO"]
FUTURE_ROOTS = [
    ("ES", "E-mini S&P 500"), ("NQ", "E-mini Nasdaq 100"),
    ("YM", "E-mini Dow"), ("RTY", "E-mini Russell 2000"),
    ("CL", "WTI Crude"), ("BZ", "Brent Crude"), ("NG", "Natural Gas"),
    ("GC", "Gold"), ("SI", "Silver"), ("HG", "Copper"), ("PL", "Platinum"),
    ("ZC", "Corn"), ("ZW", "Wheat"), ("ZS", "Soybeans"), ("KC", "Coffee"),
    ("SB", "Sugar"), ("CT", "Cotton"), ("CC", "Cocoa"), ("LE", "Live Cattle"),
    ("ZN", "10Y T-Note"), ("ZB", "30Y T-Bond"), ("ZF", "5Y T-Note"),
    ("FGBL", "Euro-Bund"), ("FGBM", "Euro-Bobl"), ("FESX", "Euro Stoxx 50"),
]
BOND_ISSUERS = [
    ("US", "US Treasury", "USD"), ("DE", "Bundesrepublik", "EUR"),
    ("GB", "UK Gilt", "GBP"), ("JP", "JGB", "JPY"), ("FR", "OAT", "EUR"),
    ("IT", "BTP", "EUR"), ("ES", "Bonos", "EUR"), ("CA", "GoC", "CAD"),
    ("AU", "ACGB", "AUD"), ("CN", "CGB", "CNY"), ("BR", "NTN-B", "BRL"),
    ("MX", "Mbono", "MXN"), ("IN", "GSec", "INR"), ("ZA", "RSA", "ZAR"),
]
ETF_ROOTS = ["SPY", "QQQ", "IWM", "VTI", "VOO", "EFA", "EEM", "AGG", "LQD",
             "HYG", "TLT", "GLD", "SLV", "USO", "XLF", "XLE", "XLK", "XLV",
             "ARKK", "VNQ", "EWJ", "FXI", "INDA", "EWZ", "VGK"]
INDICES = [
    ("SPX", "S&P 500", "USD"), ("NDX", "Nasdaq 100", "USD"),
    ("DJI", "Dow Jones", "USD"), ("RUT", "Russell 2000", "USD"),
    ("UKX", "FTSE 100", "GBP"), ("DAX", "DAX", "EUR"),
    ("CAC", "CAC 40", "EUR"), ("SX5E", "Euro Stoxx 50", "EUR"),
    ("NKY", "Nikkei 225", "JPY"), ("HSI", "Hang Seng", "HKD"),
    ("SHCOMP", "Shanghai Composite", "CNY"), ("KOSPI", "KOSPI", "KRW"),
    ("AS51", "ASX 200", "AUD"), ("NIFTY", "Nifty 50", "INR"),
    ("IBOV", "Ibovespa", "BRL"),
]
SECTORS = ["Technology", "Financials", "Energy", "Healthcare", "Industrials",
           "Consumer", "Materials", "Utilities", "Real Estate", "Telecom"]
MONTH_CODES = "FGHJKMNQUVXZ"


@dataclass
class Instrument:
    """One tradeable thing, and the state its price walk needs."""

    symbol: str
    name: str
    asset_class: str
    venue: str
    currency: str
    minor: int
    px: float
    vol: float                       # daily volatility, as a fraction
    lot: int = 1
    sector: str | None = None
    expiry: str | None = None
    strike: float | None = None
    right: str | None = None         # C / P, for options
    coupon: float | None = None      # bonds quote a coupon and a yield
    funding: float | None = None     # perps have a funding rate
    # Walk state.
    day_open: float = 0.0
    high: float = 0.0
    low: float = 0.0
    volume: int = 0
    trades: int = 0

    def __post_init__(self) -> None:
        self.day_open = self.px
        self.high = self.px
        self.low = self.px


def _round(px: float, minor: int) -> float:
    """Quote at the currency's own precision.

    The point of carrying `minor` at all: a JPY quote with two decimals and a
    KWD quote with two are both wrong, and a console fed them will render them
    wrong forever without ever looking broken.
    """
    return round(px, minor)


def build_universe(n: int, rng: random.Random) -> list[Instrument]:
    """Compose `n` instruments across every class, venue and currency."""
    out: list[Instrument] = []
    total_weight = sum(w for _, w in CLASSES)
    quota = {name: max(1, n * w // total_weight) for name, w in CLASSES}

    # EQUITIES — a root, a venue, and the venue's currency. Cross-listings are
    # real and are exactly the case that catches a console keying on symbol
    # alone, so the same root appears on several venues on purpose.
    for i in range(quota["equity"]):
        root = EQUITY_ROOTS[i % len(EQUITY_ROOTS)]
        mic, _, ccy = VENUES[i % 29]
        suffix = "" if i < len(EQUITY_ROOTS) else str(i // len(EQUITY_ROOTS))
        out.append(Instrument(
            symbol=f"{root}{suffix}.{mic}", name=f"{root} {suffix}".strip(),
            asset_class="equity", venue=mic, currency=ccy,
            minor=CURRENCIES.get(ccy, 2),
            px=_round(rng.uniform(5, 900), CURRENCIES.get(ccy, 2)),
            vol=rng.uniform(0.010, 0.045), lot=rng.choice([1, 10, 100]),
            sector=SECTORS[i % len(SECTORS)],
        ))

    # FX — every currency on earth gets a pair, majors get several. A pair is
    # quoted in the TERM currency, which is what makes `minor` matter here.
    codes = list(CURRENCIES)
    for i in range(quota["fx"]):
        base = FX_MAJORS[i % len(FX_MAJORS)]
        term = codes[i % len(codes)]
        if term == base:
            term = codes[(i + 1) % len(codes)]
        minor = 0 if CURRENCIES[term] == 0 else 5
        out.append(Instrument(
            symbol=f"{base}/{term}", name=f"{base}/{term}",
            asset_class="fx", venue="FX", currency=term, minor=minor,
            px=_round(rng.uniform(0.4, 160.0), minor),
            vol=rng.uniform(0.002, 0.020),
        ))

    # CRYPTO spot and PERPS. A perp carries funding; spot does not.
    for i in range(quota["crypto"]):
        base = CRYPTO[i % len(CRYPTO)]
        mic, _, ccy = VENUES[-5 + (i % 5)]
        out.append(Instrument(
            symbol=f"{base}-{ccy}", name=f"{base}/{ccy}",
            asset_class="crypto", venue=mic, currency=ccy.replace("USDT", "USD"),
            minor=2 if base in ("BTC", "ETH") else 4,
            px=_round(rng.uniform(0.05, 90000), 4),
            vol=rng.uniform(0.03, 0.12),
        ))
    for i in range(quota["perp"]):
        base = CRYPTO[i % len(CRYPTO)]
        mic, _, _ = VENUES[-5 + (i % 5)]
        out.append(Instrument(
            symbol=f"{base}-PERP", name=f"{base} perpetual",
            asset_class="perp", venue=mic, currency="USD", minor=2,
            px=_round(rng.uniform(0.05, 90000), 2),
            vol=rng.uniform(0.04, 0.15),
            funding=round(rng.uniform(-0.0005, 0.0005), 6),
        ))

    # FUTURES — a root and a delivery month, which is where the month codes and
    # the year come from. `ESZ5` is a real shape and a console should show it.
    year = time.gmtime().tm_year % 10
    for i in range(quota["future"]):
        root, desc = FUTURE_ROOTS[i % len(FUTURE_ROOTS)]
        month = MONTH_CODES[(i // len(FUTURE_ROOTS)) % 12]
        mic = "XCME" if root in ("ES", "NQ", "YM", "RTY") else "XCBT"
        out.append(Instrument(
            symbol=f"{root}{month}{year}", name=desc,
            asset_class="future", venue=mic, currency="USD", minor=2,
            px=_round(rng.uniform(20, 6000), 2), vol=rng.uniform(0.01, 0.05),
            expiry=f"20{20 + year}-{(MONTH_CODES.index(month) + 1):02d}-15",
        ))

    # OPTIONS — a strike, an expiry and a right. The one class whose symbol is
    # structured data, and the one most likely to break a naive column layout.
    for i in range(quota["option"]):
        root = EQUITY_ROOTS[i % len(EQUITY_ROOTS)]
        right = "C" if i % 2 == 0 else "P"
        strike = float(rng.choice([50, 100, 150, 200, 250, 300, 400, 500]))
        exp = f"20{20 + year}-{((i % 12) + 1):02d}-{15:02d}"
        out.append(Instrument(
            symbol=f"{root} {exp} {strike:.0f}{right}",
            name=f"{root} {exp} {strike:.0f} {'call' if right == 'C' else 'put'}",
            asset_class="option", venue="OPRA", currency="USD", minor=2,
            px=_round(rng.uniform(0.05, 60), 2), vol=rng.uniform(0.20, 1.20),
            expiry=exp, strike=strike, right=right, lot=100,
        ))

    for i in range(quota["etf"]):
        root = ETF_ROOTS[i % len(ETF_ROOTS)]
        mic, _, ccy = VENUES[i % 25]
        out.append(Instrument(
            symbol=f"{root}.{mic}", name=f"{root} ETF",
            asset_class="etf", venue=mic, currency=ccy,
            minor=CURRENCIES.get(ccy, 2),
            px=_round(rng.uniform(10, 600), CURRENCIES.get(ccy, 2)),
            vol=rng.uniform(0.008, 0.030),
        ))

    # BONDS quote a price near par and carry a coupon; the console's number
    # columns should cope with 99.87 next to 90000.00 in the same grid.
    for i in range(quota["bond"]):
        code, issuer, ccy = BOND_ISSUERS[i % len(BOND_ISSUERS)]
        tenor = [2, 5, 10, 30][i % 4]
        out.append(Instrument(
            symbol=f"{code}{tenor}Y", name=f"{issuer} {tenor}Y",
            asset_class="bond", venue="OTC", currency=ccy,
            minor=3, px=_round(rng.uniform(88, 108), 3),
            vol=rng.uniform(0.002, 0.010),
            coupon=round(rng.uniform(0.5, 7.0), 3),
        ))

    for i in range(quota["commodity"]):
        metal = ["XAU", "XAG", "XPT", "XPD"][i % 4]
        out.append(Instrument(
            symbol=f"{metal}/USD", name=f"{metal} spot",
            asset_class="commodity", venue="OTC", currency="USD", minor=2,
            px=_round(rng.uniform(20, 3000), 2), vol=rng.uniform(0.008, 0.030),
        ))

    for i in range(quota["index"]):
        code, name, ccy = INDICES[i % len(INDICES)]
        out.append(Instrument(
            symbol=code, name=name, asset_class="index", venue="IDX",
            currency=ccy, minor=CURRENCIES.get(ccy, 2),
            px=_round(rng.uniform(1000, 40000), 2), vol=rng.uniform(0.005, 0.025),
        ))

    # Top up to exactly n with more equities, so `--count` means what it says.
    i = 0
    while len(out) < n:
        root = EQUITY_ROOTS[i % len(EQUITY_ROOTS)]
        mic, _, ccy = VENUES[i % len(VENUES)]
        out.append(Instrument(
            symbol=f"{root}.{mic}.{i}", name=f"{root} {i}",
            asset_class="equity", venue=mic, currency=ccy,
            minor=CURRENCIES.get(ccy, 2),
            px=_round(rng.uniform(5, 900), CURRENCIES.get(ccy, 2)),
            vol=rng.uniform(0.01, 0.05), sector=SECTORS[i % len(SECTORS)],
        ))
        i += 1
    return out[:n]


# --- the walk --------------------------------------------------------------


def step(inst: Instrument, rng: random.Random, dt: float) -> dict:
    """Advance one instrument and return the tick it produced.

    Geometric brownian motion, which is the standard toy and is right enough:
    prices stay positive, moves scale with the price, and volatility means what
    it says. A uniform random walk goes negative, and a console fed a negative
    price will draw it rather than argue.
    """
    # Per-tick sigma from the daily figure. 6.5h of trading, in seconds.
    sigma = inst.vol * math.sqrt(dt / (6.5 * 3600))
    drift = -0.5 * sigma * sigma
    inst.px = max(1e-9, inst.px * math.exp(drift + sigma * rng.gauss(0, 1)))
    inst.px = _round(inst.px, inst.minor)
    inst.high = max(inst.high, inst.px)
    inst.low = min(inst.low, inst.px)

    size = inst.lot * rng.randint(1, 40)
    inst.volume += size
    inst.trades += 1

    # A spread that widens with volatility, floored at one tick — a zero spread
    # is the thing that makes a fake book obviously fake.
    tick = 10.0 ** -inst.minor
    half = max(tick, inst.px * inst.vol * 0.02)
    bid = _round(inst.px - half, inst.minor)
    ask = _round(inst.px + half, inst.minor)

    row: dict = {
        "ts": time.time(),
        "symbol": inst.symbol,
        "name": inst.name,
        "class": inst.asset_class,
        "venue": inst.venue,
        "ccy": inst.currency,
        "px": inst.px,
        "bid": bid,
        "ask": ask,
        "bid_size": inst.lot * rng.randint(1, 200),
        "ask_size": inst.lot * rng.randint(1, 200),
        "last_size": size,
        "open": inst.day_open,
        "high": inst.high,
        "low": inst.low,
        "volume": inst.volume,
        "trades": inst.trades,
        # Both, deliberately: a console should be able to sort by the number
        # and show the sign, and computing one from the other at the far end is
        # how a percentage comes to disagree with the absolute it was made from.
        "change": _round(inst.px - inst.day_open, inst.minor),
        "change_pct": round((inst.px / inst.day_open - 1.0) * 100.0, 4)
        if inst.day_open
        else 0.0,
        "side": "buy" if rng.random() < 0.5 else "sell",
    }
    # The per-class extras, present only where they mean something. A null
    # `strike` on an equity is noise in every row of every grid.
    if inst.sector:
        row["sector"] = inst.sector
    if inst.expiry:
        row["expiry"] = inst.expiry
    if inst.strike is not None:
        row["strike"] = inst.strike
        row["right"] = inst.right
    if inst.coupon is not None:
        row["coupon"] = inst.coupon
        # A bond's yield moves opposite its price; showing them agreeing is the
        # one mistake a bond blotter cannot make.
        row["yield"] = round(max(0.0, inst.coupon + (100.0 - inst.px) * 0.06), 4)
    if inst.funding is not None:
        inst.funding += rng.gauss(0, 2e-5)
        row["funding"] = round(inst.funding, 6)
    return row


# --- the service contract --------------------------------------------------


@dataclass
class Control:
    """What the operator can change while it runs, via stdin."""

    rate: float = 20.0               # ticks per second
    paused: bool = False
    only: str | None = None          # emit one asset class only
    seed: int = 0
    universe: list[Instrument] = field(default_factory=list)


def note(msg: str) -> None:
    """A human-readable line for the task log. stderr, never stdout — stdout is
    the data channel and a stray sentence in it corrupts a row."""
    print(msg, file=sys.stderr, flush=True)


def handle(line: str, ctl: Control, rng: random.Random) -> None:
    """One command from stdin.

    These are the `[[action]]` entries in `gen.toml`. The manager writes the
    action's `command` plus its arguments as one line; anything it does not
    recognise is REPORTED rather than ignored, because a control channel that
    silently drops what it does not understand is worse than one that is not
    there — the operator sees the action fire and nothing happen.
    """
    parts = line.strip().split()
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
            # Floored, not trusted: `rate 0` from a fat finger is a busy loop,
            # and the ceiling is what keeps this from filling a pipe faster
            # than the console can drain it.
            ctl.rate = min(5000.0, max(0.1, float(args[0])))
            note(f"rate {ctl.rate}/s")
        except ValueError:
            note(f"rate: {args[0]!r} is not a number")
    elif cmd == "only" and args:
        want = args[0].lower()
        known = {c for c, _ in CLASSES}
        if want in known or want == "all":
            ctl.only = None if want == "all" else want
            note(f"emitting {want}")
        else:
            note(f"only: unknown class {want!r} — one of {sorted(known)} or all")
    elif cmd == "shock" and args:
        # A market-wide move, for testing alerts and highlight rules without
        # waiting for the walk to wander into one.
        try:
            pct = float(args[0]) / 100.0
        except ValueError:
            note(f"shock: {args[0]!r} is not a number")
            return
        for inst in ctl.universe:
            inst.px = _round(max(1e-9, inst.px * (1.0 + pct)), inst.minor)
        note(f"shocked every instrument by {float(args[0])}%")
    elif cmd == "reseed":
        seed = int(args[0]) if args and args[0].isdigit() else rng.randrange(1 << 30)
        ctl.seed = seed
        ctl.universe = build_universe(len(ctl.universe), random.Random(seed))
        note(f"reseeded {seed}")
    elif cmd == "status":
        note(
            f"{len(ctl.universe)} instruments · {ctl.rate}/s · "
            f"{'paused' if ctl.paused else 'running'} · seed {ctl.seed} · "
            f"class {ctl.only or 'all'}"
        )
    else:
        note(f"unknown command {line.strip()!r}")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--count", type=int, default=1000,
                    help="how many instruments to invent (default 1000)")
    ap.add_argument("--rate", type=float, default=20.0,
                    help="ticks per second (default 20)")
    ap.add_argument("--seed", type=int, default=None,
                    help="fix the universe and the walk; random if omitted")
    ap.add_argument("--only", default=None,
                    help="emit one asset class only")
    ap.add_argument("--once", action="store_true",
                    help="emit one tick per instrument and exit — for testing")
    args = ap.parse_args()

    seed = args.seed if args.seed is not None else random.randrange(1 << 30)
    rng = random.Random(seed)
    ctl = Control(rate=max(0.1, args.rate), only=args.only, seed=seed)
    ctl.universe = build_universe(max(1, args.count), rng)

    classes = sorted({i.asset_class for i in ctl.universe})
    ccys = sorted({i.currency for i in ctl.universe})
    note(f"gen: {len(ctl.universe)} instruments · seed {seed} · "
         f"{len(classes)} classes · {len(ccys)} currencies · "
         f"{len({i.venue for i in ctl.universe})} venues")

    if args.once:
        for inst in ctl.universe:
            print(json.dumps(step(inst, rng, 1.0), separators=(",", ":")),
                  flush=False)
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

    i = 0
    last = time.monotonic()
    try:
        while True:
            if stdin_open:
                for key, _ in sel.select(timeout=0):
                    line = key.fileobj.readline()
                    if not line:            # EOF: the manager closed the pipe
                        sel.unregister(sys.stdin)
                        stdin_open = False
                        break
                    handle(line, ctl, rng)

            now = time.monotonic()
            dt, last = now - last, now
            if ctl.paused:
                time.sleep(0.05)
                continue

            # One tick, round-robin, so every instrument is served rather than
            # a random subset getting all the attention. `dt` is real elapsed
            # time, so a slow consumer produces bigger moves rather than a
            # frozen tape.
            inst = ctl.universe[i % len(ctl.universe)]
            i += 1
            if ctl.only and inst.asset_class != ctl.only:
                continue
            row = step(inst, rng, max(1e-3, dt * len(ctl.universe)))
            # One line, flushed. A block-buffered pipe makes a live feed arrive
            # in bursts of four thousand rows, which reads as a stall.
            print(json.dumps(row, separators=(",", ":")), flush=True)
            time.sleep(max(0.0, 1.0 / ctl.rate))
    except (BrokenPipeError, KeyboardInterrupt):
        # The manager went away. Not an error, and not worth a traceback.
        return 0
    finally:
        sel.close()


if __name__ == "__main__":
    sys.exit(main())
