#!/usr/bin/env python3
"""Serve fake bars as REST JSON — the console's `http` source kind.

    ./rest.py --port 8789       # then point an `http` source at http://127.0.0.1:8789/bars

Routes:
  /bars      {"bars": [ ...newest first... ]}   the table the console renders
  /bars?n=50 the same, capped
  /health    {"ok": true}

The envelope is `{"bars": [...]}` rather than a bare array on purpose: that is
the shape every real `quant serve` route uses, and the console's JSON shaper has
a specific rule for it (an object with exactly one array-of-objects field is the
table). Serving a bare array would exercise a different branch than production
does — this harness is worth having only if it is wrong in the same ways.

The data is REGENERATED per request from the same seed, so repeated polls return
a moving board rather than a frozen one, while `--static` pins it for a test that
wants to assert an exact payload.

Binds to LOOPBACK by default. Stdlib only.

Named `rest.py`, not `http.py`: a module in this directory called `http` SHADOWS
the stdlib `http` package for every script beside it, so `http.py` broke itself
on its own `from http.server import ...` and would have broken `influxdb.py`
too, whose `urllib.request` imports `http.client`. Do not add `json.py`,
`socket.py`, `types.py` or friends here for the same reason.
"""

from __future__ import annotations

import argparse
import json
import sys
from dataclasses import asdict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

from fakedata import Feed, add_common_args

ARGS = None
STATIC: list[dict] | None = None


def rows(n: int) -> list[dict]:
    if STATIC is not None:
        return STATIC[:n]
    feed = Feed(seed=ARGS.seed)
    out = [asdict(b) for b in feed.stream(count=n, step_ms=ARGS.step_ms)]
    out.reverse()  # newest first, as the console's grids expect
    return out


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *a):
        print(f"{self.address_string()} {fmt % a}")

    def _json(self, status: int, payload: dict) -> None:
        body = json.dumps(payload).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self) -> None:  # noqa: N802
        url = urlparse(self.path)
        if url.path.startswith("/health"):
            self._json(200, {"ok": True})
            return
        if not url.path.startswith("/bars"):
            # A real 404, not a 200 with an empty list. An endpoint that answers
            # every path is one a typo'd dsn silently "works" against, and the
            # operator then debugs the widget instead of the URL.
            self._json(404, {"error": f"no such route: {url.path}"})
            return

        q = parse_qs(url.query)
        try:
            n = int(q.get("n", [ARGS.count])[0])
        except ValueError:
            self._json(400, {"error": "n must be an integer"})
            return
        n = max(0, min(n, ARGS.count))
        self._json(200, {"bars": rows(n)})


def main() -> int:
    global ARGS, STATIC
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    add_common_args(p)
    p.set_defaults(count=200)
    p.add_argument("--host", default="127.0.0.1", help="bind address (default: loopback)")
    p.add_argument("--port", type=int, default=8789)
    p.add_argument(
        "--static",
        action="store_true",
        help="freeze the payload, so repeated polls return byte-identical JSON",
    )
    ARGS = p.parse_args()
    if ARGS.static:
        feed = Feed(seed=ARGS.seed)
        STATIC = [asdict(b) for b in feed.stream(count=ARGS.count, step_ms=ARGS.step_ms)]
        STATIC.reverse()

    srv = ThreadingHTTPServer((ARGS.host, ARGS.port), Handler)
    where = f"http://{ARGS.host}:{ARGS.port}"
    print(f"REST bars on {where}/bars (seed {ARGS.seed:#x}, {ARGS.count} rows)")
    print(f"  health: {where}/health")
    print(f"console: add an `http` source with dsn {where}/bars")
    if ARGS.host not in ("127.0.0.1", "localhost", "::1"):
        print(f"  note: bound to {ARGS.host} — this is unauthenticated data")
    print("  ctrl-c to stop")
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        print("\nstopped")
        srv.shutdown()
    return 0


if __name__ == "__main__":
    sys.exit(main())
