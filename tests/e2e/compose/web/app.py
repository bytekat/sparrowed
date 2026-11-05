"""Tiny web service that proves the Compose network works: every request
increments a Redis counter and runs a Postgres query."""
import json
import os
from http.server import BaseHTTPRequestHandler, HTTPServer

import pg8000.native
import redis

r = redis.Redis(host=os.environ["REDIS_HOST"])


class H(BaseHTTPRequestHandler):
    def do_GET(self):
        db = pg8000.native.Connection("postgres", host=os.environ["DATABASE_HOST"], password="example")
        version = db.run("select version()")[0][0]
        db.close()
        hits = r.incr("hits")
        body = json.dumps({"hits": hits, "postgres": version.split(",")[0]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


HTTPServer(("0.0.0.0", 8080), H).serve_forever()
