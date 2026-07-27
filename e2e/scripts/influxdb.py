#!/usr/bin/env python3
"""Populate InfluxDB v2 — read back through the console's `http` source kind.

    export QUANT_INFLUXDB_TOKEN=...        # never passed on the command line
    ./influxdb.py --url http://localhost:8086 --org quant --bucket e2e --count 2000

The console has no `influx` driver: it reads InfluxDB over HTTP like anything
else, so point an `http` source at the Flux query endpoint and give it a query.
See the README for the source entry.

**The token is read from the environment, by name, and never printed.** A
credential on a command line is in the shell history and in `ps` output for
every user on the box; one in a config file sits at whatever mode the umask
gave it. `--token-env` names the variable if yours is called something else.
Nothing here writes a token to a file, and errors quote the variable NAME rather
than its value.

Writes line protocol over plain HTTP with stdlib only — the InfluxDB client
libraries are a large dependency for one POST.
"""

from __future__ import annotations

import argparse
import os
import sys
import urllib.error
import urllib.parse
import urllib.request

from fakedata import Feed, add_common_args

# InfluxDB rejects a batch that is too large, and a batch that is too small
# spends the run in round trips. 5k lines is comfortably inside the default
# request limits.
BATCH = 5_000


def escape_tag(v: str) -> str:
    """Line protocol tag keys/values escape comma, space and equals."""
    return v.replace("\\", "\\\\").replace(",", "\\,").replace(" ", "\\ ").replace("=", "\\=")


def line(bar) -> str:
    """One measurement in line protocol, timestamped in NANOSECONDS.

    Influx defaults to nanosecond precision. Writing millisecond values without
    saying so puts every point in 1970, where the console's time filters find
    nothing and the bucket looks empty — a failure that reads as "the write did
    not happen" when it did.
    """
    tags = f"symbol={escape_tag(bar.symbol)},venue={escape_tag(bar.venue)}"
    fields = (
        f"open={bar.open},high={bar.high},low={bar.low},"
        f"close={bar.close},volume={bar.volume}"
    )
    return f"bars,{tags} {fields} {bar.ts * 1_000_000}"


def post(url: str, token: str, body: bytes) -> None:
    req = urllib.request.Request(
        url,
        data=body,
        method="POST",
        headers={
            "Authorization": f"Token {token}",
            "Content-Type": "text/plain; charset=utf-8",
        },
    )
    with urllib.request.urlopen(req, timeout=30) as resp:
        if resp.status // 100 != 2:
            raise SystemExit(f"influx write failed: HTTP {resp.status}")


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    add_common_args(p)
    p.add_argument("--url", default="http://localhost:8086", help="InfluxDB base URL")
    p.add_argument("--org", default="quant", help="organisation")
    p.add_argument("--bucket", default="e2e", help="target bucket")
    p.add_argument(
        "--token-env",
        default="QUANT_INFLUXDB_TOKEN",
        help="NAME of the env var holding the API token (never the token itself)",
    )
    args = p.parse_args()

    token = os.environ.get(args.token_env)
    if not token:
        # Named, never echoed — and a visible failure rather than an empty
        # credential silently sent as if it were one.
        print(
            f"error: ${args.token_env} is not set.\n"
            f"  export {args.token_env}=<your influx api token>",
            file=sys.stderr,
        )
        return 2

    write_url = f"{args.url.rstrip('/')}/api/v2/write?" + urllib.parse.urlencode(
        {"org": args.org, "bucket": args.bucket, "precision": "ns"}
    )

    feed = Feed(seed=args.seed)
    sent, batch = 0, []
    try:
        for bar in feed.stream(count=args.count, step_ms=args.step_ms):
            batch.append(line(bar))
            if len(batch) >= BATCH:
                post(write_url, token, ("\n".join(batch) + "\n").encode())
                sent += len(batch)
                batch.clear()
        if batch:
            post(write_url, token, ("\n".join(batch) + "\n").encode())
            sent += len(batch)
    except urllib.error.HTTPError as e:
        # The body carries Influx's own reason; the token is in the request
        # headers, not the body, so this is safe to show.
        print(f"error: influx returned HTTP {e.code}: {e.read()[:500]!r}", file=sys.stderr)
        return 1
    except urllib.error.URLError as e:
        print(f"error: cannot reach {args.url}: {e.reason}", file=sys.stderr)
        return 1

    print(f"wrote {sent} points to {args.bucket} @ {args.url} (seed {args.seed:#x})")
    print("console: add an `http` source pointing at the Flux query endpoint —")
    print(f"  dsn:   {args.url.rstrip('/')}/api/v2/query?org={args.org}")
    print(f"  token: ${args.token_env}   (the console resolves $NAME from the env)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
