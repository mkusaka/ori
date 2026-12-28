"""Invoked as a hook or clean filter by the tested client."""
import os
from pathlib import Path
import sys

from state import index


def record():
    base = Path.home()
    git = base/'repo/.git'
    name,algo,action,implicit,*args = sys.argv[1:]
    data = sys.stdin.buffer.read()
    path = Path(os.getenv('GIT_INDEX_FILE',git/'index'))
    payload = index(path.read_bytes(),Path.cwd(),algo) if path.exists() else None
    env = {k:v.replace(str(base),'<ROOT>') for k,v in sorted(os.environ.items())}
    # Only upstream prepends its own built-in helper directory by default.
    # An explicitly configured exec path and the remaining PATH are exact.
    if implicit:
        if env.get('GIT_EXEC_PATH') == implicit:
            del env['GIT_EXEC_PATH']
        if 'PATH' in env:
            env['PATH'] = env['PATH'].removeprefix(implicit+os.pathsep)
    entry = (name,[a.replace(str(base),'<ROOT>') for a in args],env,data,
             (git/'index.lock').exists(),payload)
    with (base/'events').open('ab') as log:
        log.write(repr(entry).encode()+b'\n')
    # A framed witness separates child output from free-form client diagnostics.
    sys.stderr.buffer.write(b'[[compat-child:'+name.encode()+b']]\n')
    sys.stderr.buffer.flush()
    if action=='clean':
        sys.stdout.buffer.write(data.upper())
    elif action=='reject' or (action=='veto' and args==['prepared']):
        sys.exit(1)
    elif action=='edit':
        Path('extra').write_bytes(b'from hook')
        os.execvp('git',['git','add','--','extra'])


if __name__=='__main__':
    record()
