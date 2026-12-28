"""Filter fixture: count starts, require a pathname, uppercase clean input."""
import sys

reader = sys.stdin.buffer
writer = sys.stdout.buffer


def receive():
    packets = []
    while True:
        prefix = reader.read(4)
        if not prefix:
            sys.exit(0)
        size = int(prefix, 16)
        if not size:
            return packets
        packets.append(reader.read(size - 4))


def send(*lines):
    for line in lines:
        writer.write(b'%04x' % (len(line) + 4) + line)
    writer.write(b'0000')
    writer.flush()


with open('starts', 'ab') as log:
    log.write(b'x')
assert receive() == [b'git-filter-client\n', b'version=2\n']
send(b'git-filter-server\n', b'version=2\n')
assert b'capability=clean\n' in receive()
send(b'capability=clean\n', b'capability=smudge\n')
if 'exit' in sys.argv:
    sys.exit(0)
while True:
    headers = receive()
    if headers[0] == b'command=smudge\n':
        assert headers[1:] == [b'pathname=smudged\n', b'ref=refs/heads/main\n', b'treeish=' + b'1'*40 + b'\n', b'blob=' + b'2'*40 + b'\n']
        data = receive()
        send(b'status=success\n')
        send(*(chunk.lower() for chunk in data))
        send()
        continue
    assert headers[0] == b'command=clean\n'
    assert headers[1].startswith(b'pathname=')
    data = receive()
    if headers[1] == b'pathname=reject\n':
        send(b'status=error\n')
        continue
    send(b'status=success\n')
    send(*(chunk.upper() for chunk in data))
    send()
