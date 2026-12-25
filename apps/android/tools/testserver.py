#!/usr/bin/env python3
"""A local server for trying the app on an emulator (which reaches this machine as 10.0.2.2).

    python3 testserver.py [port] [folder]

    /r/<KiB per second>/<MiB>/<name>   a made-up file, with ranges
    /n/<KiB per second>/<MiB>/<name>   the same without ranges (cannot be continued)
    /f/<KiB per second>/<name>         a real file of `folder`, with ranges
    /sum/<MiB>/<name>                  SHA-256 of the made-up file
    /t/<name>.torrent                  a private torrent with a few made-up files, seeded from
                                       here (tracker and peer are part of this program)
    /sum/t/<name>                      SHA-256 of each file of it

The speed is per connection; 0 is unlimited. Only the standard library.
"""
import hashlib
import mimetypes
import os
import random
import re
import socket
import struct
import sys
import threading
import time
from functools import lru_cache
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, unquote, unquote_to_bytes, urlparse

HOST = "10.0.2.2"
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8899
FOLDER = sys.argv[2] if len(sys.argv) > 2 else "."
MIB = 1 << 20


@lru_cache(maxsize=256)
def block(name, i):
    return random.Random(f"{name}/{i}").randbytes(MIB)


def made_up(name, start, end):
    """Bytes [start, end) of the endless file `name`."""
    out = []
    while start < end:
        i, at = divmod(start, MIB)
        n = min(end - start, MIB - at)
        out.append(block(name, i)[at : at + n])
        start += n
    return b"".join(out)


def digest(name, size):
    h = hashlib.sha256()
    for at in range(0, size, MIB):
        h.update(made_up(name, at, min(size, at + MIB)))
    return h.hexdigest()


# ---- a torrent -------------------------------------------------------------

PIECE = 256 * 1024


def bencode(v):
    if isinstance(v, int):
        return b"i%de" % v
    if isinstance(v, str):
        v = v.encode()
    if isinstance(v, bytes):
        return b"%d:%s" % (len(v), v)
    if isinstance(v, list):
        return b"l" + b"".join(map(bencode, v)) + b"e"
    return b"d" + b"".join(bencode(k) + bencode(v[k]) for k in sorted(v)) + b"e"


class Torrent:
    FILES = [
        (["Season 1", "Show S01E01.mkv"], 12 * MIB + 77),
        (["Season 1", "Show S01E02.mkv"], 9 * MIB),
        (["Season 1", "Show S01E10.mkv"], 7 * MIB + 5),
        (["Extras", "cover.jpg"], 300_000),
        (["notes.txt"], 1234),
    ]

    def __init__(self, name):
        self.name = name
        self.size = sum(n for _, n in self.FILES)
        pieces = b"".join(
            hashlib.sha1(self.read(at, min(PIECE, self.size - at))).digest() for at in range(0, self.size, PIECE)
        )
        self.count = len(pieces) // 20
        info = {
            "name": name,
            "piece length": PIECE,
            "pieces": pieces,
            # No DHT, no peer exchange: nothing leaves this machine.
            "private": 1,
            "files": [{"path": p, "length": n} for p, n in self.FILES],
        }
        self.hash = hashlib.sha1(bencode(info)).digest()
        self.file = bencode({"announce": f"http://{HOST}:{PORT}/announce", "info": info})

    def key(self, path):
        return self.name + "/" + "/".join(path)

    def read(self, at, n):
        out, start = b"", 0
        for path, size in self.FILES:
            a, b = max(at, start), min(at + n, start + size)
            if a < b:
                out += made_up(self.key(path), a - start, b - start)
            start += size
        return out


torrents = {}


def torrent(name):
    t = Torrent(name)
    return torrents.setdefault(t.hash, t)


def exactly(s, n):
    data = b""
    while len(data) < n:
        part = s.recv(n - len(data))
        if not part:
            raise ConnectionError
        data += part
    return data


def peer(s):
    """One leecher: everything is there and nobody is choked. About 1.5 MiB/s."""
    try:
        hello = exactly(s, 68)
        t = torrents[hello[28:48]]
        s.sendall(hello[:20] + bytes(8) + t.hash + b"-TS0001-" + os.urandom(12))
        bits = bytearray(b"\xff" * ((t.count + 7) // 8))
        if t.count % 8:
            bits[-1] = 0xFF << (8 - t.count % 8) & 0xFF
        s.sendall(struct.pack(">IB", len(bits) + 1, 5) + bytes(bits) + struct.pack(">IB", 1, 1))
        while True:
            (n,) = struct.unpack(">I", exactly(s, 4))
            msg = exactly(s, n)
            if n and msg[0] == 6:
                i, at, ln = struct.unpack(">III", msg[1:13])
                s.sendall(struct.pack(">IBII", ln + 9, 7, i, at) + t.read(i * PIECE + at, ln))
                time.sleep(ln / (1.5 * MIB))
    except (OSError, KeyError, struct.error):
        pass
    finally:
        s.close()


def seed(listener):
    while True:
        s, _ = listener.accept()
        threading.Thread(target=peer, args=(s,), daemon=True).start()


# ---- HTTP ------------------------------------------------------------------


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        print(time.strftime("%H:%M:%S"), self.command, self.path, self.headers.get("Range", ""), *args[1:2], flush=True)

    def text(self, body, kind="text/plain"):
        body = body.encode() if isinstance(body, str) else body
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def do_HEAD(self):
        self.do_GET()

    def do_GET(self):
        url = urlparse(self.path)
        path = [unquote(p) for p in url.path.split("/")[1:]]
        try:
            if path[0] == "announce":
                ih = re.search(r"info_hash=([^&]*)", url.query)
                known = ih and unquote_to_bytes(ih[1]) in torrents
                peers = socket.inet_aton(HOST) + struct.pack(">H", PORT + 1) if known else b""
                return self.text(bencode({"interval": 60, "peers": peers}))
            if path[0] == "t":
                return self.text(torrent(path[1].removesuffix(".torrent")).file, "application/x-bittorrent")
            if path[0] == "sum" and path[1] == "t":
                t = torrent(path[2])
                return self.text("".join(f"{digest(t.key(p), n)}  {'/'.join(p)}\n" for p, n in t.FILES))
            if path[0] == "sum":
                return self.text(digest(path[2], int(path[1]) * MIB) + "\n")
            if path[0] in "rn" and len(path) == 4:
                name, size = path[3], int(path[2]) * MIB
                return self.file(name, size, int(path[1]), path[0] == "r", lambda a, b: made_up(name, a, b))
            if path[0] == "f":
                name = os.path.basename(path[2])
                full = os.path.join(FOLDER, name)

                def read(a, b):
                    with open(full, "rb") as f:
                        f.seek(a)
                        return f.read(b - a)

                return self.file(name, os.path.getsize(full), int(path[1]), True, read)
        except (IndexError, ValueError, OSError):
            pass
        self.send_error(404)

    def file(self, name, size, kib, ranges, read):
        start, end = 0, size
        r = re.fullmatch(r"bytes=(\d+)-(\d*)", self.headers.get("Range", "")) if ranges else None
        if r:
            start = int(r[1])
            end = min(size, int(r[2]) + 1) if r[2] else size
        self.send_response(206 if r else 200)
        if r:
            self.send_header("Content-Range", f"bytes {start}-{end - 1}/{size}")
        if ranges:
            self.send_header("Accept-Ranges", "bytes")
        self.send_header("ETag", '"%s"' % hashlib.md5(f"{name}{size}".encode()).hexdigest())
        self.send_header("Content-Type", mimetypes.guess_type(name)[0] or "application/octet-stream")
        self.send_header("Content-Length", str(end - start))
        self.end_headers()
        if self.command == "HEAD":
            return
        step = max(4096, kib * 1024 // 10) if kib else MIB
        try:
            while start < end:
                n = min(step, end - start)
                self.wfile.write(read(start, start + n))
                start += n
                if kib:
                    time.sleep(n / (kib * 1024))
        except OSError:
            self.close_connection = True


if __name__ == "__main__":
    seeds = socket.create_server(("127.0.0.1", PORT + 1))
    threading.Thread(target=seed, args=(seeds,), daemon=True).start()
    print(f"http://{HOST}:{PORT}/ (this machine: http://127.0.0.1:{PORT}/)", flush=True)
    ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
