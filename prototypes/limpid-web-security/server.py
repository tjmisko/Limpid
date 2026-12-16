#!/usr/bin/env python3
"""Two logging web servers for the prototype.

127.0.0.1:18722 is "the website": it serves pages/web and /redirect?to=URL.
localhost:18723 is "another site" and the target of every escape attempt.
Every request either one receives is appended to the log file, so an empty
log for a test means no request went out.
"""
import http.server
import pathlib
import sys
import threading
import urllib.parse

HERE = pathlib.Path(__file__).resolve().parent
WEB = HERE / "pages" / "web"
LOG = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else HERE / "server.log")
lock = threading.Lock()


def make_handler(port):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def record(self):
            with lock, LOG.open("a") as log:
                log.write(f"{port} {self.command} {self.path}\n")

        def do_POST(self):
            self.do_GET()

        def do_GET(self):
            self.record()
            url = urllib.parse.urlsplit(self.path)
            if url.path == "/redirect":
                target = urllib.parse.parse_qs(url.query).get("to", ["/"])[0]
                self.send_response(302)
                self.send_header("Location", target)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            file = (WEB / url.path.lstrip("/")).resolve()
            if port == 18722 and file.is_file() and WEB in file.parents:
                body = file.read_bytes()
                kind = "text/html" if file.suffix == ".html" else "text/javascript"
                self.send_response(200)
                self.send_header("Content-Type", kind)
            else:
                # Answer escape attempts with something harmless so the
                # control run shows they reached us.
                body = b"/* reached */"
                self.send_response(200)
                self.send_header("Content-Type", "text/plain")
                self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    return Handler


def main():
    servers = [
        http.server.ThreadingHTTPServer(("127.0.0.1", 18722), make_handler(18722)),
        http.server.ThreadingHTTPServer(("127.0.0.1", 18723), make_handler(18723)),
    ]
    for server in servers[1:]:
        threading.Thread(target=server.serve_forever, daemon=True).start()
    print("ready", flush=True)
    servers[0].serve_forever()


if __name__ == "__main__":
    main()
