"""HTTP and WebSocket, in the standard library, shared by the venue services.

`services/README.md` requires standard library only: a service that needs
`pip install` before it starts is one that will be found broken on the machine
where it matters. That rules out `requests` and `websockets`, so the two things
every venue feed needs live here instead — once, beside each other, for the same
reason `_wire.py` holds the stdio contract.

**The user agent is not decoration.** Both venues sit behind a CDN that answers
Python's default `python-urllib/3.x` with `403 Forbidden`. That is the first
thing a new venue script gets wrong, it looks like the endpoint being down, and
it is fixed in one place here.

The WebSocket is RFC 6455, client side, text frames only — which is all any of
these venues speak. It is deliberately small: a handshake, masked writes,
unmasked reads, and automatic ping/pong so a connection is not dropped for
failing to answer a keepalive.
"""

from __future__ import annotations

import base64
import json
import os
import socket
import ssl
import struct
import urllib.error
import urllib.parse
import urllib.request

# A browser UA. See the module note: the default one is refused outright.
UA = {
    "User-Agent": "Mozilla/5.0 (X11; Linux x86_64) quantui-service/1",
    "Accept": "application/json",
}


def get_json(url: str, timeout: float = 20.0):
    """GET and parse JSON, or raise. Callers decide what a failure means."""
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read())


class WebSocketError(Exception):
    """The socket closed, or never opened."""


class WebSocket:
    """A minimal RFC 6455 client: connect, send text, receive text.

    Text frames only. Continuation frames ARE reassembled — a venue that splits
    a large order book across frames is not a hypothetical, and a client that
    ignored `FIN` would hand its caller half a JSON document.

    `recv_text` returns `None` on a read timeout rather than raising, so a caller
    can use the timeout as its own tick: check stdin, check the clock, come back.
    A service that blocks forever on a quiet socket cannot answer its control
    channel and looks hung.
    """

    def __init__(self, url: str, timeout: float = 30.0):
        # How long a half-read frame may stall before the connection is called
        # broken. Not the caller's read timeout — see `recv_text`.
        self.frame_timeout = timeout
        u = urllib.parse.urlparse(url)
        if u.scheme not in ("ws", "wss"):
            raise WebSocketError(f"not a websocket url: {url}")
        port = u.port or (443 if u.scheme == "wss" else 80)
        path = u.path or "/"
        if u.query:
            path += "?" + u.query

        raw = socket.create_connection((u.hostname, port), timeout=timeout)
        if u.scheme == "wss":
            raw = ssl.create_default_context().wrap_socket(raw, server_hostname=u.hostname)
        self.sock = raw

        key = base64.b64encode(os.urandom(16)).decode()
        head = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {u.hostname}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n"
            f"User-Agent: {UA['User-Agent']}\r\n\r\n"
        )
        self.sock.sendall(head.encode())

        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise WebSocketError("closed during handshake")
            buf += chunk
        status = buf.split(b"\r\n", 1)[0].decode("latin-1")
        # **101 or nothing.** A venue that wants credentials answers 401 here,
        # and reporting that as-is is the difference between "Kalshi needs an
        # API key" and a feed that mysteriously produces nothing.
        if "101" not in status:
            raise WebSocketError(f"handshake refused: {status}")
        self._buf = buf.split(b"\r\n\r\n", 1)[1]
        # Fragments of a message still being assembled. ON THE CONNECTION, not
        # in `recv_text` — see its note about timeouts.
        self._parts: list[bytes] = []

    def _read(self, n: int) -> bytes:
        while len(self._buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise WebSocketError("closed")
            self._buf += chunk
        out, self._buf = self._buf[:n], self._buf[n:]
        return out

    def send(self, text: str) -> None:
        """One text frame. Client frames are MASKED — a server must reject an
        unmasked one, so this is not optional."""
        data = text.encode()
        hdr = bytearray([0x81])
        n = len(data)
        if n < 126:
            hdr.append(0x80 | n)
        elif n < 65536:
            hdr.append(0x80 | 126)
            hdr += struct.pack(">H", n)
        else:
            hdr.append(0x80 | 127)
            hdr += struct.pack(">Q", n)
        mask = os.urandom(4)
        hdr += mask
        self.sock.sendall(bytes(hdr) + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))

    def recv_text(self, timeout: float | None = None) -> str | None:
        """The next text message, or `None` if `timeout` passed with none.

        Control frames are answered here and never returned: a `ping` gets its
        `pong`, and a `close` ends the connection. A caller that had to know
        about them would be a caller re-implementing this.

        **The timeout applies to WAITING FOR A FRAME, never to reading one.**
        Callers pass a short timeout so they can answer stdin on a quiet market,
        which means the timeout lands in the middle of a frame regularly. It
        used to guard only the two header bytes: a timeout while reading the
        PAYLOAD escaped as a bare `TimeoutError` — past every `except socket.
        timeout` a caller had written — with the header already consumed, so the
        next call read two bytes of payload as a header and every frame after it
        was garbage. Once a header is in hand the frame is read WHOLE, and a
        server that stalls mid-frame is a broken connection, reported as one.

        Fragments live on the CONNECTION. Held in a local, a timeout between two
        fragments of one message discarded what had arrived so far and the
        message was silently delivered truncated — its first half missing.
        """
        while True:
            # Waiting for the next frame: the caller's timeout. `_read` consumes
            # nothing until it has all `n` bytes, so a timeout here leaves the
            # stream exactly where it was.
            self.sock.settimeout(timeout)
            try:
                b0, b1 = self._read(2)
            except (socket.timeout, TimeoutError):
                return None
            except OSError as e:
                raise WebSocketError(str(e)) from e

            # The header is consumed — from here the frame must be read whole.
            self.sock.settimeout(self.frame_timeout)
            try:
                fin, op = b0 & 0x80, b0 & 0x0F
                n = b1 & 0x7F
                if n == 126:
                    n = struct.unpack(">H", self._read(2))[0]
                elif n == 127:
                    n = struct.unpack(">Q", self._read(8))[0]
                payload = self._read(n) if n else b""

                if op == 0x8:  # close
                    raise WebSocketError("server closed the connection")
                if op == 0x9:  # ping -> pong, same payload
                    frame = bytearray([0x8A, 0x80 | len(payload)])
                    mask = os.urandom(4)
                    frame += mask
                    self.sock.sendall(
                        bytes(frame) + bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
                    )
                    continue
                if op == 0xA:  # pong
                    continue
            except (socket.timeout, TimeoutError) as e:
                raise WebSocketError("stalled part way through a frame") from e
            except OSError as e:
                raise WebSocketError(str(e)) from e

            self._parts.append(payload)
            if fin:
                whole, self._parts = b"".join(self._parts), []
                return whole.decode("utf-8", "replace")

    def close(self) -> None:
        try:
            self.sock.sendall(b"\x88\x80" + os.urandom(4))
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass
