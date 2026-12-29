"""Delay connection setup and throttle the pack direction of a loopback service."""
import os
import subprocess as sp
import sys
import threading
import time


def copy(source, dest):
    last = time.monotonic()
    while data := os.read(source, 65536):
        due = last + len(data) / (16 << 20)
        time.sleep(max(0, due - time.monotonic()))
        remaining = memoryview(data)
        while remaining:
            remaining = remaining[os.write(dest, remaining):]
        last = time.monotonic()
    os.close(dest)


if __name__ == '__main__':
    time.sleep(0.02)
    push = sys.argv[-2] == 'receive-pack'
    if push:
        # The peer may wait for the service to exit without closing stdin.
        source, dest = os.pipe()
        child = sp.Popen(sys.argv[1:], stdin=source)
        os.close(source)
        threading.Thread(target=copy, args=(0, dest), daemon=True).start()
    else:
        child = sp.Popen(sys.argv[1:], stdout=sp.PIPE)
        copy(child.stdout.fileno(), 1)
    sys.exit(child.wait())
