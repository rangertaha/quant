#!/usr/bin/env python3
"""Stream fake bars as Server-Sent Events — the console's `sse` source kind.

    ./sse.py --port 8788        # then point an `sse` source at http://127.0.0.1:8788/

This is the streaming script the CONSOLE wants (`websocket.py` is for the
engine's venue adapters — the console has no websocket driver).

Each event is one JSON object in the `data:` field, which is the shape the
console's SSE driver parses into a row. Events carry an `id:` so a client that
reconnects can say where it got to; this server honours `Last-Event-ID` by
resuming the sequence number, because a reconnect that silently restarts at zero
hides exactly the bug an e2e reconnect test is looking for.

Also serves `/health` (200, no stream) so a test can wait for the port to be up
without opening a stream it then has to tear down.

Binds to LOOPBACK by default — unauthenticated data. `--host 0.0.0.0` is
explicit. Stdlib only.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
from dataclasses import asdict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from fakedata import Feed, add_common_args

ARGS = None  # set in main; read by the handler


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *a):  # quieter than the default access log
        print(f"{self.address_string()} {fmt % a}")

    def do_GET(self) -> None:  # noqa: N802 - stdlib's spelling
        if self.path.startswith("/health"):
            body = b'{"ok":true}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return

        # A reconnecting client tells us where it stopped. Resuming from it is
        # the whole point of the header: restarting at zero would make a
        # reconnect look identical to a fresh connection, which is precisely
        # what a reconnect test needs to be able to tell apart.
        resume = self.headers.get("Last-Event-ID")
        start = int(resume) + 1 if resume and resume.isdigit() else 0

        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "keep-alive")
        self.end_headers()

        feed = Feed(seed=ARGS.seed)
        # Fast-forward so the resumed stream continues the series rather than
        # replaying it.
        for _ in range(start):
            feed.bar(step_ms=ARGS.step_ms)

        delay = 1.0 / ARGS.rate if ARGS.rate > 0 else 0.0
        seq = start
        try:
            while ARGS.count == 0 or seq - start < ARGS.count:
                bar = feed.bar(step_ms=ARGS.step_ms)
                payload = json.dumps(asdict(bar))
                self.wfile.write(f"id: {seq}\ndata: {payload}\n\n".encode())
                self.wfile.flush()
                seq += 1
                if delay:
                    time.sleep(delay)
        except (BrokenPipeError, ConnectionResetError):
            # Reported, not swallowed — a stream that dies quietly is the
            # failure this harness exists to surface.
            print(f"client dropped after {seq - start} events")


def main() -> int:
    global ARGS
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    add_common_args(p)
    p.set_defaults(count=0)  # stream forever by default
    p.add_argument("--host", default="127.0.0.1", help="bind address (default: loopback)")
    p.add_argument("--port", type=int, default=8788)
    p.add_argument("--rate", type=float, default=5.0, help="events per second")
    ARGS = p.parse_args()

    srv = ThreadingHTTPServer((ARGS.host, ARGS.port), Handler)
    where = f"http://{ARGS.host}:{ARGS.port}/"
    print(f"SSE stream on {where} (seed {ARGS.seed:#x}, {ARGS.rate}/s)")
    print(f"  health: {where}health")
    print("console: add an `sse` source with that URL as its dsn")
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
