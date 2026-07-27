#!/usr/bin/env python3
"""Stream fake bars over a websocket.

    ./websocket.py --port 8787            # ws://127.0.0.1:8787
    ./websocket.py --port 8787 --rate 20  # 20 messages/second

Every connected client gets its OWN feed seeded identically, so two clients see
the same series from their own moment of connection — which is what makes a
reconnect test meaningful.

**This is for the ENGINE, not the console.** The console has three source kinds
— `http`, `sse`, `sqlite` — and websocket is not among them; its venue feeds
live in the `quant` crate. If you are pointing the console at a live stream you
want `sse.py`, which speaks the protocol the console's `sse` driver actually
implements. This script exists for exercising the engine's venue adapters and
because a raw WS endpoint is the quickest way to test any other client.

Binds to LOOPBACK by default. This serves unauthenticated data and accepts any
origin; `--host 0.0.0.0` puts that on the network, so it asks for the choice
explicitly rather than defaulting to it.

Requires `websockets` (see requirements.txt); everything else here is stdlib.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import sys
from dataclasses import asdict

from fakedata import Feed, add_common_args

try:
    import websockets
except ImportError:  # pragma: no cover - a setup problem, not a runtime one
    print(
        "error: this script needs the `websockets` package\n"
        "  pip install -r e2e/requirements.txt",
        file=sys.stderr,
    )
    raise SystemExit(2)


async def serve_client(conn, args) -> None:
    peer = getattr(conn, "remote_address", None)
    print(f"client connected: {peer}")
    feed = Feed(seed=args.seed)
    delay = 1.0 / args.rate if args.rate > 0 else 0.0
    sent = 0
    try:
        while args.count == 0 or sent < args.count:
            bar = feed.bar(step_ms=args.step_ms)
            await conn.send(json.dumps({"type": "bar", **asdict(bar)}))
            sent += 1
            if delay:
                await asyncio.sleep(delay)
    except Exception as e:  # the client went away mid-send
        # Reported, not swallowed: a stream that dies silently is the failure
        # this whole harness exists to make visible.
        print(f"client {peer} dropped after {sent} messages: {type(e).__name__}: {e}")
        return
    print(f"client {peer} served {sent} messages; closing")


async def run(args) -> None:
    async with websockets.serve(
        lambda c: serve_client(c, args), args.host, args.port
    ):
        where = f"ws://{args.host}:{args.port}"
        print(f"streaming fake bars on {where} (seed {args.seed:#x}, {args.rate}/s)")
        if args.host not in ("127.0.0.1", "localhost", "::1"):
            print(f"  note: bound to {args.host} — this is unauthenticated data")
        print("  ctrl-c to stop")
        await asyncio.Future()  # serve until interrupted


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    add_common_args(p)
    p.set_defaults(count=0)  # streaming scripts default to "forever"
    p.add_argument("--host", default="127.0.0.1", help="bind address (default: loopback)")
    p.add_argument("--port", type=int, default=8787)
    p.add_argument("--rate", type=float, default=5.0, help="messages per second")
    args = p.parse_args()
    try:
        asyncio.run(run(args))
    except KeyboardInterrupt:
        print("\nstopped")
    return 0


if __name__ == "__main__":
    sys.exit(main())
