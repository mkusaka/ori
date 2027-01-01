#!/usr/bin/env python3
"""Fixture process filter: clean to lowercase, smudge to uppercase."""
import sys


def packets():
    messages = []
    while True:
        head = sys.stdin.buffer.read(4)
        if not head:
            return None
        size = int(head, 16)
        if not size:
            return messages
        if size < 4:
            raise ValueError('unexpected filter packet')
        messages.append(sys.stdin.buffer.read(size - 4))


def send(messages):
    for chunk in messages:
        for start in range(0, len(chunk), 65516):
            part = chunk[start:start + 65516]
            sys.stdout.buffer.write(f'{len(part) + 4:04x}'.encode() + part)
    sys.stdout.buffer.write(b'0000')
    sys.stdout.buffer.flush()


def main():
    assert packets() == [b'git-filter-client\n', b'version=2\n']
    send([b'git-filter-server\n', b'version=2\n'])
    allowed = {b'capability=clean\n', b'capability=smudge\n'}
    send([packet for packet in packets() if packet in allowed])
    while (headers := packets()) is not None:
        data = b''.join(packets())
        convert = bytes.lower if b'command=clean\n' in headers else bytes.upper
        send([b'status=success\n'])
        send([convert(data)])
        send([])


if __name__ == '__main__':
    main()
