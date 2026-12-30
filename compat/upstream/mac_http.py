"""Check the actual Git HTTP helper's locale fallback before using it as an oracle."""
from http.server import BaseHTTPRequestHandler
from pathlib import Path
from socketserver import TCPServer
import subprocess
import sys
from tempfile import TemporaryDirectory
from threading import Thread


class Advertisement(BaseHTTPRequestHandler):
    timeout = 5

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.requests.append((self.path, self.headers.get_all('Accept-Language')))
        self.send_response(200)
        self.send_header('Content-Type', 'application/x-git-upload-pack-advertisement')
        self.end_headers()
        self.wfile.write(b'001e# service=git-upload-pack\n00000000')


def verify(helper):
    helper = helper.absolute()  # Preserve the helper name when installed as a symlink.
    # HTTPServer reverse-resolves even numeric loopback addresses before the helper starts.
    with TemporaryDirectory() as tmp, TCPServer(('127.0.0.1', 0), Advertisement) as server:
        server.requests = []
        url = f'http://127.0.0.1:{server.server_address[1]}/repo'
        thread = Thread(target=server.serve_forever, args=(0.05,))
        thread.start()
        try:
            for language, expected in [('', 'de-DE, *;q=0.9'), ('fr_CA.UTF-8', 'fr-CA, *;q=0.9')]:
                env = dict(HOME=tmp, GIT_CONFIG_NOSYSTEM='1', GIT_TEXTDOMAINDIR=tmp,
                           GIT_EXEC_PATH=str(helper.parent), LC_ALL='de_DE.UTF-8', LANGUAGE=language)
                result = subprocess.run([helper, 'origin', url], cwd=tmp, env=env, input=b'list\n\n',
                                        stdout=subprocess.PIPE, timeout=10, check=True)
                if result.stdout != b'\n' or server.requests != [('/repo/info/refs?service=git-upload-pack', [expected])]:
                    raise ValueError(f'expected one empty list and Accept-Language: {expected}; got {server.requests}')
                server.requests.clear()
        finally:
            server.shutdown()
            thread.join()
    print('Git HTTP: LC_MESSAGES fallback and LANGUAGE override verified')


if __name__ == '__main__':
    verify(Path(sys.argv[1]))
