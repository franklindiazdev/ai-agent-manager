"""Serves one page on port 8000 of the sandbox, and then goes on until the end."""

import http.server


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"<!doctype html><title>Page</title><p id=text></p><script>" \
               b"document.getElementById('text').textContent = 6 * 7</script>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *arguments):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 8000), Handler)
open("listening", "w").close()
server.serve_forever()
