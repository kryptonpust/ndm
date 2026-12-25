#!/usr/bin/env python3
"""Tiny test download server with Range support and a per-connection speed cap.

  rangeserver.py PORT [BYTES_PER_SEC_PER_CONNECTION]
GET /<name>.bin?size=200000000 serves that many deterministic bytes (nothing is stored).
  &gate=page  without the cookie session=ok: 200 and a small login page
  &gate=403   without that cookie: 403
  &noranges=1 no Range support and no ETag
"""
import re, sys, time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlparse, parse_qs

RATE = int(sys.argv[2]) if len(sys.argv) > 2 else 0


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def _size(self):
        q = parse_qs(urlparse(self.path).query)
        return int(q.get("size", ["1000000"])[0])

    def _serve(self, body):
        q = parse_qs(urlparse(self.path).query)
        if "status" in q:
            self.send_response(int(q["status"][0]))
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if "gate" in q and "session=ok" not in self.headers.get("Cookie", ""):
            page = b"<!doctype html><title>Sign in</title><p>Please sign in." if q["gate"][0] == "page" else b""
            self.send_response(200 if page else 403)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            if body:
                self.wfile.write(page)
            return
        size = self._size()
        ranges = "noranges" not in q
        start, end, code = 0, size - 1, 200
        m = re.match(r"bytes=(\d*)-(\d*)", self.headers.get("Range", "") if ranges else "")
        if m and (m.group(1) or m.group(2)):
            if m.group(1):
                start = int(m.group(1))
                end = int(m.group(2)) if m.group(2) else size - 1
            else:
                start = size - int(m.group(2))
            end = min(end, size - 1)
            code = 206
        self.send_response(code)
        self.send_header("Content-Type", "application/octet-stream")
        if ranges:
            self.send_header("Accept-Ranges", "bytes")
            self.send_header("ETag", '"e2e"')
        self.send_header("Content-Length", str(end - start + 1))
        if code == 206:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.end_headers()
        if not body:
            return
        pos, chunk = start, 65536
        t0 = time.time()
        sent = 0
        try:
            while pos <= end:
                n = min(chunk, end - pos + 1)
                self.wfile.write(b"\x5a" * n)
                pos += n
                sent += n
                if RATE:
                    ahead = sent / RATE - (time.time() - t0)
                    if ahead > 0:
                        time.sleep(ahead)
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_HEAD(self):
        self._serve(False)

    def do_GET(self):
        self._serve(True)


ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
