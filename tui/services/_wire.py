"""The stdio contract, shared by every service in this directory.

**One rule, every producer.** Each script here is otherwise standalone — that is
the point of the directory, and `services/README.md` is the contract — but the
way an inbound line is READ is not a per-script decision. When it was, `gen.py`
learnt to decode the console's envelope and `news.py` did not, so every run of
`news.py` under the manager reported the console's own startup `config.set` as
an unknown command. One script was right and the other was wrong about a rule
neither of them owns.

This mirrors `node::wire::classify` on the Rust side, which exists for the same
reason: the validator and the manager must not disagree about what a line means.

Importable with no packaging: Python puts a script's own directory on `sys.path`,
so `from _wire import decode` works wherever the script is run from and whatever
the working directory is. Still standard library only — nothing here needs
installing, which is the property that keeps a service from being found broken
on the machine where it matters.
"""

from __future__ import annotations

import json
import os
import select
import sys


def note(msg: str) -> None:
    """A line for humans. stderr, flushed — the manager shows these as log rows."""
    print(msg, file=sys.stderr, flush=True)


def decode(line: str) -> list[str]:
    """One inbound line, as a command and its arguments.

    TWO forms, on purpose. The console sends the JSON envelope of
    `console-plugins.md` §3 — an object with an `id`, an `event` and its `data` —
    because the id is what lets an error coming back be attached to the action
    that caused it rather than left floating in a log. A human at a pipe sends
    `rate 200`, because typing an envelope by hand to pause a feed is a reason
    not to have a control channel at all:

        printf 'pause\\n' | python3 services/gen.py
        {"id":"rate-1","event":"rate","data":{"params":{"rate":200}}}

    Both reduce to the same `[command, *args]`, so each script's `handle` has one
    form to answer and neither caller is second class.

    A `config.set` is ANSWERED BY BEING IGNORED. It is the stored configuration,
    sent on start to every node; a script that takes its settings from argv has
    nothing to do with it, and falling through would report the console's own
    startup line as an unrecognised command on every single run.

    An envelope whose event names no command still reaches the caller, which
    reports it — a control channel that silently drops what it does not
    understand is worse than none, because the operator sees the action fire and
    nothing happen.
    """
    line = line.strip()
    if not line:
        return []
    if not line.startswith("{"):
        return line.split()
    try:
        env = json.loads(line)
    except json.JSONDecodeError:
        note(f"not JSON: {line[:70]}")
        return []
    event = env.get("event", "")
    if event in ("config.set", ""):
        return []
    # The form's fields, in the order the manifest declared them — which is the
    # order a script's positional arguments are in, because both come from the
    # same action declaration.
    params = (env.get("data") or {}).get("params") or {}
    return [event] + [str(v) for v in params.values()]


# The most a peer may leave un-newlined before it is cut loose. One inbound line
# is a command envelope; a megabyte is far past that and far short of what a
# wedged writer can cost.
MAX_LINE = 1 << 20


class Commands:
    """Every command waiting on stdin, without ever blocking on it.

    **Four scripts had this loop and all four had the same defect.** They
    registered `sys.stdin` with `selectors` and called `readline()` when it went
    readable — but `select` reports on the FILE DESCRIPTOR, while `readline()`
    pulls a whole chunk into Python's own buffer and returns the first line of
    it. The rest sits in that buffer, where the fd looks idle and `select` never
    fires again. Two commands delivered in one write — which is exactly what the
    console does, sending the stored config on start and an operator's action
    immediately after — left the second stranded until something unrelated
    happened to arrive.

    So the fd is read directly and the line splitting is done here. `poll`
    returns every COMPLETE line it has and never blocks; `closed` goes true at
    EOF, which is how a script knows its control channel has gone.

    Lives in `_wire` for the reason the module exists: how an inbound line is
    read is not a per-script decision.
    """

    def __init__(self, fd: int = 0) -> None:
        self.fd = fd
        self.buf = ""
        self.closed = False
        try:
            os.fstat(fd)
        except OSError:
            self.closed = True
            note("no stdin — running without a control channel")

    def poll(self) -> list[str]:
        """Every whole line waiting right now."""
        if self.closed:
            return []
        while True:
            try:
                ready, _, _ = select.select([self.fd], [], [], 0)
            except (OSError, ValueError):
                self.closed = True
                break
            if not ready:
                break
            try:
                chunk = os.read(self.fd, 65536)
            except (BlockingIOError, InterruptedError):
                break
            except OSError:
                self.closed = True
                break
            if not chunk:  # EOF — the manager closed the pipe
                self.closed = True
                break
            self.buf += chunk.decode("utf-8", "replace")
            if len(self.buf) > MAX_LINE:
                # A writer that never sends a newline is not a control channel.
                # Dropped with a reason rather than grown until the process is
                # killed for it.
                note(f"dropped {len(self.buf)} bytes with no newline in them")
                self.buf = ""
        out = []
        while "\n" in self.buf:
            line, self.buf = self.buf.split("\n", 1)
            out.append(line)
        return out
