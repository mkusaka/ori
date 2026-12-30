"""Benchmark listeners bind numeric loopback addresses, not DNS names."""
import http.server
from socketserver import TCPServer


class _NumericBind:
    def server_bind(self):
        # HTTPServer asks getfqdn even for 127.0.0.1. Keep the actual port
        # assigned by bind(0), without depending on a reverse lookup.
        TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


class HTTPServer(_NumericBind, http.server.HTTPServer):
    """Serial body downloads."""


class ThreadingHTTPServer(_NumericBind, http.server.ThreadingHTTPServer):
    """Smart HTTP and HTTPS, including concurrent keep-alive connections."""
