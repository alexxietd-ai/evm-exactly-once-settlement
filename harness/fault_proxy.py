"""JSON-RPC fault-injection proxy (reference build test harness).

Sits between the settlement service and the node. A plan file lists faults to
inject on the k-th call of a given method:
  drop_before  close the connection without forwarding (request never reached the node)
  drop_after   forward to the node, then close without answering (request took effect,
               caller does not know)
  http_502     answer 502 without forwarding
Each injected fault is appended to a JSONL log.

usage: python fault_proxy.py <listen_port> <upstream_url> <plan.json> <log.jsonl>
"""
import json
import sys
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT, UPSTREAM, PLAN, LOG = int(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4]
plan = json.load(open(PLAN))  # [{"method":..., "nth":k, "mode":...}]
counts: dict[str, int] = {}
lock = threading.Lock()


def log(entry):
    with open(LOG, "a") as f:
        f.write(json.dumps(entry) + "\n")


def forward(body: bytes) -> bytes:
    req = urllib.request.Request(UPSTREAM, data=body, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=10) as r:
        return r.read()


class H(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *a):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        try:
            method = json.loads(body).get("method", "?")
        except Exception:
            method = "?"
        with lock:
            counts[method] = counts.get(method, 0) + 1
            n = counts[method]
            fault = next((p for p in plan if p["method"] == method and p["nth"] == n), None)
        if fault:
            log({"t": time.time(), "method": method, "nth": n, "mode": fault["mode"]})
            if fault["mode"] == "drop_before":
                self.close_connection = True
                return
            if fault["mode"] == "http_502":
                self.send_response(502)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            if fault["mode"] == "drop_after":
                try:
                    forward(body)
                finally:
                    self.close_connection = True
                return
        try:
            out = forward(body)
        except Exception as e:  # upstream down
            self.send_response(502)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)


ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
