"""The bundled services' own regression tests. `python3 services/_selftest.py`.

**Why this exists.** Everything in this directory is stdlib-only and standalone,
so there is no place to put a test — and the two hardest things here, the stdin
reader and the websocket framing, are exactly the things a reader written from
the same misunderstanding as the code would agree with. Both had a defect that
only showed up against a REAL pipe and a REAL socket:

  * `select` + `readline` returned the first line of a chunk and left the rest
    in Python's buffer, where the file descriptor looks idle. The console sends
    the stored config and an action in quick succession, so the second command
    was stranded.
  * `recv_text` held a message's fragments in a LOCAL, so a read timeout between
    two fragments discarded what had arrived and delivered the message truncated
    — and a timeout while reading a payload escaped past the header it had
    already consumed, desynchronising every frame after it.

So the tests here talk to an actual pipe and an actual loopback websocket
server. `node::manager`'s `the_services_pass_their_own_self_test` runs this file,
which is what makes it part of the gate rather than a script nobody remembers.

Exits 0 when everything passed, 1 with the failure on stderr otherwise.
"""

from __future__ import annotations

import base64
import hashlib
import os
import socket
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from _net import WebSocket, WebSocketError  # noqa: E402
from _wire import Commands, decode  # noqa: E402


def test_decode_reads_both_forms() -> None:
    assert decode("rate 200") == ["rate", "200"]
    assert decode('{"event":"rate","data":{"params":{"rate":200}}}') == ["rate", "200"]
    # The console's startup line is answered by being ignored.
    assert decode('{"event":"config.set","data":{"params":{"rate":9}}}') == []
    assert decode("") == []


def test_commands_takes_every_line_of_one_write() -> None:
    """Two commands in a single write must both arrive.

    `readline()` returned the first and left the second in Python's buffer,
    where `select` never fires again — so it sat there until something
    unrelated happened to arrive.
    """
    r, w = os.pipe()
    try:
        cmds = Commands(r)
        os.write(w, b"one\ntwo\nthr")
        assert cmds.poll() == ["one", "two"], "only the first line came back"
        assert cmds.poll() == [], "the partial line is not a line yet"
        os.write(w, b"ee\n")
        assert cmds.poll() == ["three"], "the partial line never completed"
        os.close(w)
        w = -1
        assert cmds.poll() == [] and cmds.closed, "EOF did not close it"
    finally:
        os.close(r)
        if w != -1:
            os.close(w)


def _ws_frame(op: int, payload: bytes, fin: bool = True) -> bytes:
    assert len(payload) < 126, "the test frames are small on purpose"
    return bytes([(0x80 if fin else 0) | op, len(payload)]) + payload


def test_recv_text_keeps_fragments_across_a_timeout() -> None:
    """A message split across a read timeout arrives WHOLE.

    Callers pass a short timeout so they can answer stdin on a quiet market,
    which means the timeout lands between fragments regularly.
    """
    srv = socket.socket()
    srv.bind(("127.0.0.1", 0))
    srv.listen(1)
    port = srv.getsockname()[1]

    def serve() -> None:
        conn, _ = srv.accept()
        req = b""
        while b"\r\n\r\n" not in req:
            more = conn.recv(4096)
            if not more:
                return
            req += more
        key = next(
            line.split(b": ")[1]
            for line in req.split(b"\r\n")
            if line.lower().startswith(b"sec-websocket-key")
        )
        accept = base64.b64encode(
            hashlib.sha1(key + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11").digest()
        )
        conn.sendall(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n"
            b"Connection: Upgrade\r\nSec-WebSocket-Accept: " + accept + b"\r\n\r\n"
        )
        # A message in two fragments with a gap LONGER than the read timeout
        # between them, then a whole one.
        conn.sendall(_ws_frame(0x1, b"hello ", fin=False))
        time.sleep(0.4)
        conn.sendall(_ws_frame(0x0, b"world"))
        conn.sendall(_ws_frame(0x1, b"second"))
        time.sleep(0.5)
        conn.close()

    threading.Thread(target=serve, daemon=True).start()
    ws = WebSocket(f"ws://127.0.0.1:{port}/")
    got: list[str] = []
    deadline = time.monotonic() + 10
    while len(got) < 2 and time.monotonic() < deadline:
        try:
            text = ws.recv_text(timeout=0.1)
        except WebSocketError:
            break
        if text is not None:
            got.append(text)
    ws.close()
    srv.close()
    assert got[:1] == ["hello world"], f"fragments lost across the timeout: {got!r}"
    assert got[1:] == ["second"], f"the next message did not follow: {got!r}"


def test_a_book_level_that_is_not_a_number_is_refused() -> None:
    """A `price_change` with no `size` must not become a level.

    The call site handed `str(ch.get("size"))`, so an absent size arrived as
    the literal `"None"` — past every zero-sentinel, stored as a level, sent
    out as a `decimal` field, and then fed to `max(..., key=float)`, which
    raised out of the read loop and tore the connection down. A venue sending
    one malformed change reconnected the feed.
    """
    from polymarket import Book

    b = Book()
    # BOTH SPELLINGS of the same missing value: the raw `None` the venue left
    # out, and the `"None"` the call site used to make of it. The book refuses
    # a level that is not a number whichever way it arrives, so no later change
    # to how the message is read can put junk back in.
    b.change(None, None, "BUY")
    b.change("None", "None", "BUY")
    b.change("0.51", "None", "BUY")
    b.change("0.51", None, "BUY")
    assert b.bids == {}, f"junk got into the book: {b.bids!r}"
    b.change("0.49", "120", "BUY")
    b.change("0.55", "80", "SELL")
    assert b.best() == ("0.49", "120", "0.55", "80"), b.best()
    # A zero size removes the level, as the venue means it to.
    b.change("0.49", "0", "BUY")
    assert b.bids == {}, b.bids
    # And a snapshot keeps only the levels that are numbers.
    b.snapshot({"bids": [{"price": "0.4", "size": "1"}, {"size": "3"}], "asks": []})
    assert b.bids == {"0.4": "1"}, b.bids


def main() -> int:
    tests = [v for k, v in sorted(globals().items()) if k.startswith("test_")]
    failed = 0
    for t in tests:
        try:
            t()
        except Exception as e:  # noqa: BLE001
            failed += 1
            print(f"FAIL {t.__name__}: {e}", file=sys.stderr)
        else:
            print(f"ok   {t.__name__}", file=sys.stderr)
    print(f"{len(tests) - failed}/{len(tests)} passed", file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
