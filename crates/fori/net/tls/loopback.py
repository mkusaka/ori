"""HTTP fixtures bind numeric loopback addresses without consulting reverse DNS."""
import http.server
import socketserver


class HTTPServer(http.server.HTTPServer):
    def server_bind(self):
        # HTTPServer.server_bind calls getfqdn even for numeric loopback addresses.
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]


class ThreadingHTTPServer(socketserver.ThreadingMixIn, HTTPServer):
    daemon_threads = True


if __name__ == '__main__':
    import socket
    from unittest.mock import patch

    class IPv6(ThreadingHTTPServer):
        address_family = socket.AF_INET6

    with patch.object(socket, 'getfqdn', side_effect=AssertionError('reverse lookup during bind')):
        for cls, host in [(HTTPServer, '127.0.0.1'), (ThreadingHTTPServer, '127.0.0.1'), (IPv6, '::1')]:
            with cls((host, 0), http.server.BaseHTTPRequestHandler) as server:
                assert server.server_name == host
                assert server.server_port == server.socket.getsockname()[1] != 0
                assert server.allow_reuse_address
                if cls is not HTTPServer:
                    assert isinstance(server, socketserver.ThreadingMixIn) and server.daemon_threads
                print(cls.__name__, host, 'bound without reverse lookup')
