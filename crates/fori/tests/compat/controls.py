#!/usr/bin/env python3
"""Run each mutation in a separate executable, against a real upstream."""
import argparse
from pathlib import Path
import shlex
import sys
import tempfile

from run import binary, compare, cases


PROGRAM = '''import hashlib, os, subprocess, sys
from pathlib import Path
args = sys.argv[1:]
if change == 'hook':
    args = ['-c','core.hooksPath=/dev/null'] + args
if change.startswith('unsupported'):
    if change.endswith('dirty'):
        Path('.git/index.lock').touch()
    sys.exit('not supported by fori yet: control')
p = subprocess.run([git,*args],stdout=subprocess.PIPE)
out = p.stdout
if change == 'stdout':
    out = bytes([out[0]^1])+out[1:]
elif change == 'reflog':
    log = Path('.git/logs/HEAD')
    log.write_bytes(b''.join(log.read_bytes().splitlines(True)[:-1]))
elif change == 'stat':
    index = Path('.git/index')
    body = index.read_bytes()[:-20]
    body = body[:12]+bytes(24)+body[36:]
    index.write_bytes(body+hashlib.sha1(body).digest())
elif change == 'lock':
    Path('.git/index.lock').touch()
elif change == 'object':
    oid = subprocess.check_output([git,'rev-parse',':a']).strip().decode()
    (Path('.git/objects')/oid[:2]/oid[2:]).unlink()
elif change == 'mode':
    Path('a').chmod(0o755)
sys.stdout.buffer.write(out)
sys.exit(42 if change=='exit' else p.returncode)
'''


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    git = parser.parse_args().upstream
    failed = False
    for change, wanted in [('stdout','stdout'),('exit','exit'),('reflog','logs/HEAD'),
                           ('stat','stat'),('hook','events'),('lock','index.lock'),
                           ('object','objects'),('mode','repo/a'),('unsupported-dirty','index.lock'),
                           ('unsupported','not supported')]:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory).resolve()
            wrapper = base/'client'
            script = f'git={git!r}\nchange={change!r}\n'+PROGRAM
            wrapper.write_text('#!/bin/sh\nexec '+shlex.join([sys.executable,'-c',script])+' "$@"\n')
            wrapper.chmod(0o755)
            scenario = {'mode':'status.empty','hook':'hook.pre-commit','object':'add.seed','stat':'add.seed'}.get(change,'rev-parse.seed')
            result,detail = compare(base,git,str(wrapper),'sha1-files',cases[scenario])
            ok = result == ('not supported' if change=='unsupported' else 'different') and wanted in detail
            print(change,'detected' if ok else 'FAILED',detail)
            failed |= not ok
    return int(failed)


if __name__ == '__main__':
    raise SystemExit(main())
