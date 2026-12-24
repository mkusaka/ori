#!/usr/bin/env python3
"""The other end of a connection for the cases: passes a conversation on, and changes it.

usage: wire.py pipe in|out EDIT -- COMMAND...     COMMAND with its input or output changed
       wire.py serve PORT DIR [--proxy-auth]      an HTTP server for the repositories in DIR

`pipe` stands between a client and the server COMMAND. Whatever happens, it reads
all that both say and only closes their input, so that nobody dies of SIGPIPE
sooner or later. The messages of the server go to $WIRE.err, its status to
$WIRE.status, which is written last and also says if EDIT did not apply.

EDIT is "UNIT:ACTION". The unit is a pkt-line, by its number from 0 or by the
/bytes/ that it contains; the first 200 bytes of raw data after them, such as a pack
without a side-band, are a unit, too. The actions, where
\\n, \\0 and \\xHH stand for bytes:

  cut        ends before the unit          half       ends in the middle of it
  drop       leaves it out                 dup        has it twice
  flip       changes the byte in the middle
  len=HHHH   changes the length            sub=A=B    replaces A by B, and corrects the length
  put=TEXT   a pkt-line before it          raw=TEXT   bytes before it
  big=N      a pkt-line with N bytes of data before it

With "!" at the end nothing follows. "-" changes nothing.

`serve` has these paths; it adds what was asked to DIR/web.log:
  /smart/REPO/...  git http-backend        /dumb/REPO/...  the files
  /auth/PATH       needs user:pass         /cookie/PATH    sets a cookie and shows it in the log
  /edit/EDIT/PATH  the edited response to GET, with "post" before EDIT to POST; it is
                   quoted for URLs, and the response ends as if it were whole
  /short/N/PATH    ends after N bytes, although it promises more
  /status/N/PATH   status N for POST       /type/PATH      with another content type for POST
"""
import base64, gzip, hashlib, http.server, os, re, shutil, socketserver, subprocess, sys, threading, urllib.parse

HEX = re.compile(rb"[0-9a-fA-F]{4}")


def server_git():
    """git in the role of the server: see run.py, which makes the layouts."""
    return shutil.which("srv-git") or "git"


def unescape(text):
    return re.sub(rb"\\(n|0|\\|x[0-9a-f]{2})",
                  lambda m: {b"n": b"\n", b"0": b"\0", b"\\": b"\\"}.get(m[1]) or bytes([int(m[1][1:], 16)]), text.encode())


class Edit:
    """Changes one direction of a conversation."""

    def __init__(self, text):
        self.ended, self.raw, self.begun, self.number, self.rest = False, False, False, 0, b""
        self.stop = text.endswith("!")
        self.unit, _, action = text.rstrip("!").partition(":")
        self.action, _, self.value = action.partition("=")
        if self.unit.startswith("/"):
            self.unit = unescape(self.unit[1:-1])

    def units(self, data, last):
        self.rest += data
        while self.rest:
            if not self.raw and len(self.rest) >= 4 and not HEX.match(self.rest):
                self.raw = True
            if self.raw and not self.begun and len(self.rest) < 200 and not last:
                return
            size = len(self.rest) if self.raw or last else 4
            if self.raw and not self.begun:
                self.begun, size = True, min(size, 200)
            if not self.raw and len(self.rest) >= 4:
                size = min(max(int(self.rest[:4], 16), 4), max(size, 4) if last else 1 << 17)
            if len(self.rest) < size or not self.raw and len(self.rest) < 4 and not last:
                return
            unit, self.rest = self.rest[:size], self.rest[size:]
            yield unit

    def feed(self, data, last=False):
        """What to send for the next bytes; `ended` is set if nothing may follow."""
        out = b""
        for unit in self.units(data, last):
            here = unit in () if self.unit == "-" else self.unit in unit if isinstance(self.unit, bytes) else int(self.unit) == self.number
            self.number += 1
            if self.ended:
                continue
            if here:
                self.unit = "-"
                unit = self.change(unit)
                self.ended = self.stop or self.action in ("cut", "half")
            out += unit
        return out

    def change(self, unit):
        value = unescape(self.value)
        if self.action == "cut" or self.action == "drop":
            return b""
        if self.action == "half":
            return unit[:len(unit) // 2]
        if self.action == "dup":
            return unit + unit
        if self.action == "flip":
            at = len(unit) // 2
            return unit[:at] + bytes([unit[at] ^ 0x55]) + unit[at + 1:]
        if self.action == "len":
            return value + unit[4:]
        if self.action == "sub":
            old, new = value.split(b"=", 1) if b"==" not in value else value.split(b"==", 1)
            body = (unit if self.raw else unit[4:]).replace(old, new)
            return body if self.raw else b"%04x" % (len(body) + 4) + body
        if self.action == "put":
            return b"%04x" % (len(value) + 4) + value + unit
        if self.action == "raw":
            return value + unit
        if self.action == "big":
            return b"%04x" % (int(value) + 4) + b"x" * int(value) + unit
        raise ValueError(self.action)


def pipe(direction, edit, command):
    base = os.environ["WIRE"]
    with open(base + ".err", "wb") as err:
        # The server role may be another implementation than the one in PATH.
        if command[0] == "git":
            command[0] = server_git()
        server = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err)

    done = []

    def copy(source, target, edit):
        edit = Edit(edit)
        closed = False
        while True:
            data = os.read(source, 1 << 16)
            out = edit.feed(data, not data)
            try:
                while out and not closed:
                    out = out[os.write(target, out):]
            except OSError:
                closed = True
            if (edit.ended or not data) and not closed:
                closed = True
            if closed and target is not None:
                try:
                    os.close(target)
                except OSError:
                    pass
                target = None
            if not data:
                done.append(edit)
                return

    stdin, stdout = server.stdin.fileno(), server.stdout.fileno()
    to = threading.Thread(target=copy, args=(0, os.dup(stdin), edit if direction == "in" else "-"), daemon=True)
    server.stdin.close()
    to.start()
    copy(stdout, 1, edit if direction == "out" else "-")
    status = server.wait()
    to.join()
    with open(base + ".new", "w") as file:
        file.write(f"{status}\n")
        if any(e.unit != "-" for e in done):
            file.write("there was nothing to change\n")
    os.rename(base + ".new", base + ".status")
    return status if status >= 0 else 128 - status


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def body(self):
        if self.headers.get("Transfer-Encoding") == "chunked":
            data = b""
            while True:
                size = int(self.rfile.readline(), 16)
                data += self.rfile.read(size)
                self.rfile.readline()
                if not size:
                    return data
        return self.rfile.read(int(self.headers.get("Content-Length") or 0))

    def reply(self, status, headers, data, promise=None):
        self.send_response_only(status)
        for name, value in headers:
            self.send_header(name, value)
        self.send_header("Content-Length", str(promise or len(data)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)
        if promise:
            self.close_connection = True

    def handle_one(self):
        body = self.body()
        plain = gzip.decompress(body) if self.headers.get("Content-Encoding") == "gzip" else body
        left_out = ["Host", "Content-Length"]  # the port, and how well the body was compressed
        if "/objects/" in self.path and not self.path.endswith("/info/packs"):
            # The walker runs several requests at a time, and each handle of curl keeps what it had:
            # with upstream, too, it differs from run to run which of them have it.
            left_out.append("Accept-Encoding")
        headers = "".join(f"  {k}: {v}\n" for k, v in self.headers.items() if k not in left_out)
        with self.server.lock, open(self.server.top + "/web.log", "a") as log:
            log.write(f"{self.command} {re.sub('^http://[^/]*', 'PROXY ', self.path)}\n{headers}")
            if plain:
                log.write(f"  body {len(plain)} {hashlib.sha1(plain).hexdigest()}\n")
        path = self.path
        if path.startswith("http://"):  # a proxy
            if self.server.proxy_auth and self.headers.get("Proxy-Authorization") != "Basic " + base64.b64encode(b"proxy:secret").decode():
                return self.reply(407, [("Proxy-Authenticate", 'Basic realm="p"')], b"")
            path = "/" + path.split("/", 3)[3]
        edit, extra, short, kind = Edit("-"), [], None, None
        while True:
            _, word, rest = path.split("/", 2)
            if word == "auth":
                if self.headers.get("Authorization") != "Basic " + base64.b64encode(b"user:pass").decode():
                    return self.reply(401, [("WWW-Authenticate", 'Basic realm="wire"')], b"")
            elif word == "cookie":
                extra.append(("Set-Cookie", "wire=set; Path=/; Expires=Fri, 31 Dec 2055 23:59:59 GMT"))
            elif word == "edit":
                text, rest = rest.split("/", 1)
                text = urllib.parse.unquote(text)
                # "post" before it: for the answers to POST instead of the first one
                if text.startswith("post") == (self.command == "POST"):
                    edit = Edit(re.sub("^post", "", text))
            elif word == "short":
                count, rest = rest.split("/", 1)
                short = int(count) if self.command == "POST" else None
            elif word == "status":
                count, rest = rest.split("/", 1)
                if self.command == "POST":
                    return self.reply(int(count), [("Content-Type", "text/plain")], b"told so\n")
            elif word == "type":
                kind = "text/html" if self.command == "POST" else None
            else:
                break
            path = "/" + rest
        path, _, query = path.partition("?")
        if word == "dumb":
            try:
                with open(self.server.top + urllib.parse.unquote(path)[5:], "rb") as file:
                    data = file.read()
            except OSError:
                return self.reply(404, extra, b"")
            start = re.match(r"bytes=(\d+)-$", self.headers.get("Range") or "")
            if start:
                at = int(start[1])
                return self.reply(206, [*extra, ("Content-Range", f"bytes {at}-{len(data) - 1}/{len(data)}")], data[at:])
            return self.reply(200, extra, data)
        env = {**os.environ, "GIT_PROJECT_ROOT": self.server.top, "GIT_HTTP_EXPORT_ALL": "1", "PATH_INFO": path[6:],
               "QUERY_STRING": query, "REQUEST_METHOD": self.command, "REMOTE_USER": "user", "CONTENT_LENGTH": str(len(body)),
               "CONTENT_TYPE": self.headers.get("Content-Type") or ""}
        for name, variable in ("Content-Encoding", "HTTP_CONTENT_ENCODING"), ("Git-Protocol", "GIT_PROTOCOL"):
            if self.headers.get(name):
                env[variable] = self.headers[name]
        done = subprocess.run([server_git(), "http-backend"], input=body, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        with self.server.lock, open(self.server.top + "/web.err", "ab") as err:
            err.write(done.stderr)
        head, _, data = done.stdout.partition(b"\r\n\r\n")
        fields = [tuple(line.split(": ", 1)) for line in head.decode().split("\r\n") if line]
        status = next((int(v.split()[0]) for k, v in fields if k == "Status"), 200)
        fields = [(k, kind if kind and k == "Content-Type" else v) for k, v in fields if k != "Status"]
        data = edit.feed(data, True)
        self.reply(status, fields + extra, data if short is None else data[:short], None if short is None else len(data) + 10)

    do_GET = do_POST = do_HEAD = handle_one


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def serve(port, top, *options):
    server = Server(("127.0.0.1", int(port)), Handler)
    server.lock, server.top, server.proxy_auth = threading.Lock(), os.path.abspath(top), "--proxy-auth" in options
    open(top + "/web.ready", "w").close()
    server.serve_forever()


if __name__ == "__main__":
    if sys.argv[1] == "pipe":
        sys.exit(pipe(sys.argv[2], sys.argv[3], sys.argv[5:]))
    serve(*sys.argv[2:])
