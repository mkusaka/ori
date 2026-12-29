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
    if change.endswith('stdout'):
        print('partial answer')
    if change.endswith('dirty'):
        Path('.git/index.lock').touch()
    if change.endswith('touch'):
        os.utime('.git/HEAD',(1000000000,1000000000))
    sys.exit('not supported by fori yet: control')
if change == 'hook-env':
    os.environ['EXTRA_HOOK_VARIABLE'] = 'unexpected'
p = subprocess.run([git,*args],capture_output=True)
out,err = p.stdout,p.stderr
if change == 'diagnostic':
    err = b'changed diagnostic'
elif change == 'quiet':
    err = b''
elif change == 'child':
    err = err.replace(b'pre-commit',b'pre-commix')
elif change == 'summary':
    out = b'new summary'
elif change == 'no-summary':
    out = b''
elif change == 'tmp-extra':
    Path('.git/objects/pack/tmp_pack_ABC123').touch()
elif change == 'tmp-clean':
    for path in Path('.git/objects/pack').glob('tmp_pack_*'):
        path.unlink()
sys.stderr.buffer.write(err)
if change == 'stdout':
    out = bytes([out[0]^1])+out[1:]
elif change == 'table-log':
    subprocess.run([git,'reflog','delete','HEAD@{0}'],check=True)
elif change == 'reflog':
    log = Path('.git/logs/HEAD')
    log.write_bytes(b''.join(log.read_bytes().splitlines(True)[:-1]))
elif change == 'stat':
    index = Path('.git/index')
    body = index.read_bytes()[:-20]
    body = body[:12]+bytes(24)+body[36:]
    index.write_bytes(body+hashlib.sha1(body).digest())
elif change in ('zero-size', 'missing-smudge') and args[0] == 'mv' and '-nf' not in args:
    index = Path('.git/index')
    body = bytearray(index.read_bytes()[:-20])
    path, before, after = ((b'out/a', 2, 0) if change == 'zero-size' else (b'new/dir/sibling', 0, 7))
    # SHA-1 v2: cached size, object ID and flags immediately precede the path.
    offset = body.index(path + bytes(1)) - (4 + 20 + 2)
    assert int.from_bytes(body[offset:offset+4], 'big') == before
    body[offset:offset+4] = after.to_bytes(4, 'big')
    index.write_bytes(body + hashlib.sha1(body).digest())
elif change == 'lock':
    Path('.git/index.lock').touch()
elif change == 'object':
    oid = subprocess.check_output([git,'rev-parse',':a']).strip().decode()
    (Path('.git/objects')/oid[:2]/oid[2:]).unlink()
elif change == 'unreachable':
    subprocess.run([git,'hash-object','-w','--stdin'],input=b'unreferenced',stdout=subprocess.DEVNULL,check=True)
elif change == 'orphan':
    (Path('.git/objects/pack')/('pack-'+'a'*40+'.pack')).write_bytes(b'orphan')
elif change == 'unlink':
    alias = Path('alias')
    payload = alias.read_bytes()
    alias.unlink()
    alias.write_bytes(payload)
elif change == 'symlink':
    Path('link').symlink_to('absent')
elif change == 'mode':
    Path('a').chmod(0o755)
sys.stdout.buffer.write(out)
sys.exit(42 if change=='exit' else p.returncode)
'''


def linked_files(r):
    import os
    r.write('file',b'same content')
    os.link(r.root/'file',r.root/'alias')
    yield ('status','--porcelain=v2','-z'), b''


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--upstream',required=True,type=binary)
    git = parser.parse_args().upstream
    failed = False
    for change, wanted in [('stdout','stdout'),('exit','exit'),('reflog','logs/HEAD'),
                           ('table-log','reftable/'),('stat','stat'),('hook','events'),('lock','index.lock'),
                           ('zero-size','metadata'),
                           ('missing-smudge','metadata'),
                           ('object','objects'),('mode','repo/a'),('unsupported-dirty','index.lock'),
                           ('unreachable','objects'),('orphan','pack-'),('symlink','repo/link'),
                           ('hook-env','events'),('unsupported-touch','identity'),('unlink','hardlinks'),
                           ('diagnostic','cat-file'),('quiet','stderr'),('child','stderr'),
                           ('summary','commit'),('no-summary','stdout'),('tmp-extra','tmp_pack_'),
                           ('tmp-clean',''),('unsupported-stdout','unsupported wrote stdout'),
                           ('unsupported','not supported')]:
        with tempfile.TemporaryDirectory() as directory:
            base = Path(directory).resolve()
            wrapper = base/'client'
            script = f'git={git!r}\nchange={change!r}\n'+PROGRAM
            wrapper.write_text('#!/bin/sh\nexec '+shlex.join([sys.executable,'-c',script])+' "$@"\n')
            wrapper.chmod(0o755)
            scenario = {'mode':'status.empty','hook':'hook.pre-commit','hook-env':'hook.pre-commit',
                        'object':'add.seed','stat':'add.seed','child':'hook.pre-commit',
                        'zero-size':'ordinary.batch-options',
                        'missing-smudge':'nested.move-parent',
                        'diagnostic':'cat-file.unknown','quiet':'cat-file.unknown',
                        'summary':'commit.seed','no-summary':'commit.seed',
                        'tmp-extra':'index-pack.truncated','tmp-clean':'index-pack.truncated'
                        }.get(change,'rev-parse.seed')
            fixture = linked_files if change=='unlink' else cases[scenario]
            kind = 'sha256-reftable' if change=='table-log' else 'sha1-files'
            result,detail = compare(base,git,str(wrapper),kind,fixture)
            expected = {'unsupported':'not supported','diagnostic':'equal, other wording',
                        'summary':'equal, other wording','tmp-clean':'equal'}.get(change,'different')
            ok = result == expected and wanted in detail
            print(change,'detected' if ok else 'FAILED',detail)
            failed |= not ok
    return int(failed)


if __name__ == '__main__':
    raise SystemExit(main())
