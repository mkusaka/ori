"""Compare helper clones that interpolate a capture inside a private destination."""
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile

from import_namespaces import BRANCHES, HEADS, LABELS, PRIVATE, TAGS
from import_pattern import BASE, FEATURE, ROWS, check, serve

BRANCH = HEADS+b'*:'+PRIVATE+b'branch-*-tip'
LABEL = TAGS+b'*:'+PRIVATE+b'label-*/value'
TOPIC = HEADS+b'topic/pre*-ready:'+PRIVATE+b'team-*/tip'
VERSION = TAGS+b'v*:'+PRIVATE+b'other/v*'
PIN = FEATURE+b':'+PRIVATE+b'pin'
SPECS = {
    'whole': [BRANCH, LABEL],
    'adjacent': [FEATURE+b':'+PRIVATE+b'branch', BRANCH, LABEL],
    'partial': [TOPIC, PIN, VERSION, BRANCH, LABEL],
    'literal': [PIN, TOPIC, VERSION, BRANCH, LABEL],
    'empty': [HEADS+b'ma*in:'+PRIVATE+b'kept-*-tip', BRANCHES, LABELS],
    'suffix': [HEADS+b'*:'+PRIVATE+b'heads/*/current', TAGS+b'*:'+PRIVATE+b'tags/*.new'],
    'budget': [HEADS+b'*:'+PRIVATE+b'part/'*105+b'id-*', LABELS],
    'lock': [HEADS+b'*:'+PRIVATE+b'heads/*ock', LABELS],
    'at': [HEADS+b'*:'+PRIVATE+b'heads/link@*', LABELS],
    'slash': [HEADS+b'ma*in:'+PRIVATE+b'heads/*/tip', BRANCH, LABEL],
}
BAD = {
    'same': [BRANCH, TAGS+b'*:'+PRIVATE+b'branch-*-label'],
    'nested': [BRANCH, TAGS+b'*:'+PRIVATE+b'branch-old/*'],
    'parent': [BRANCH, TAGS+b'*:'+PRIVATE+b'b*'],
    'exact': [BRANCH, BASE+b':'+PRIVATE+b'branch-old'],
    'directory': [TOPIC, TAGS+b'*:'+PRIVATE+b'team-*/nested'],
    'shadow': [BRANCH, TOPIC, FEATURE+b':'+PRIVATE+b'team-hidden'],
    'public': [BRANCH, TAGS+b'*:refs/heads/tag-*'],
    'foreign': [HEADS+b'*:refs/private-other/branch-*-tip', LABEL],
}
INVALID = {'nested': [HEADS+b'a', HEADS+b'a-tip-alt', HEADS+b'a-tip/b'],
           'lock': [HEADS+b'file.l'], 'at': [HEADS+b'{name']}
WHOLE = [b'branch-topic/preteam/one-ready-tip', b'branch-topic/prealias-ready-tip', b'branch-topic/other-tip',
         b'branch-main-tip', b'label-v2/stable/value', b'label-base/value']
CAPTURES = {
    'whole': WHOLE,
    'adjacent': [b'branch', *WHOLE[1:]],
    'partial': [b'team-team/one/tip', b'team-alias/tip', *WHOLE[2:4], b'other/v2/stable', WHOLE[5]],
    'empty': [b'heads/topic/preteam/one-ready', b'heads/topic/prealias-ready', b'heads/topic/other',
              b'kept--tip', b'tags/v2/stable', b'tags/base'],
    'suffix': [b'heads/topic/preteam/one-ready/current', b'heads/topic/prealias-ready/current',
               b'heads/topic/other/current', b'heads/main/current', b'tags/v2/stable.new', b'tags/base.new'],
}
CAPTURES['literal'] = [b'pin', *CAPTURES['partial'][1:]]


def invalid_destinations(root, client, fmt, env, setup, invoke):
    copy = root/'copy'
    for case in BAD:
        (root/'calls').write_bytes(b'')
        result = sp.run([client, '-c', 'protocol.directhead.allow=always', 'clone', '-q',
                         'directhead::'+case+'-bad', 'copy'], cwd=root, env=env, capture_output=True, timeout=15)
        assert result.returncode == 128 and not copy.exists(), (case, result.stderr[:180])
        assert (root/'calls').read_bytes() == b'capabilities\n', case
    print(fmt, 'eight conflicting or non-private sets refused at capabilities', flush=True)
    for kind, case in [('whole', 'nested'), ('lock', 'lock'), ('at', 'at'), ('slash', 'plain'),
                       ('partial', 'overflow'), ('budget', 'limit')]:
        for name in INVALID.get(case, []):
            setup('check-ref-format', name)
        result, calls = invoke(client, kind+'-'+case, [])
        assert result.returncode == 128 and not calls and not copy.exists(), (case, calls, result.stderr[:180])
        if case == 'nested':
            assert b'conflicting private helper destinations' in result.stderr, result.stderr
        if case == 'overflow':
            assert b'large partial helper mapping' in result.stderr, result.stderr
        if kind == 'budget':
            assert b'large private helper mapping' in result.stderr, result.stderr
    print(fmt, 'six invalid destination plans refused before import', flush=True)

    # A cleaned-up destination alone cannot prove that publication never began.
    hooks = root/'hooks'
    hooks.mkdir()
    witness = hooks/'reference-transaction'
    witness.write_text('''#!/bin/sh
[ "$1" = preparing ] || exit 0
while read -r old new name; do
    case "$name" in
        refs/private/*|refs/remotes/*) echo "$name" >>"$HOME/prepared" ;;
    esac
done
''')
    witness.chmod(0o700)
    prepared = root/'prepared'
    for case in ('shadow', 'wrong', 'missing', 'late'):
        result, calls = invoke(client, 'whole-'+case, ['--ref-format=files'], peer=True)
        assert result.returncode == 128 and calls == ROWS, (case, calls)
        assert not prepared.exists() and not copy.exists(), case
    result, calls = invoke(client, 'whole-plain', ['--ref-format=files'], peer=True)
    assert result.returncode == 0 and calls == ROWS, result.stderr[:180]
    rows = prepared.read_bytes().splitlines()
    # Initial files transactions prepare before and under the packed-refs lock.
    expected = [PRIVATE+c for c in WHOLE]
    assert sorted(n for n in rows if n.startswith(PRIVATE)) == sorted(expected*2), rows
    assert rows.count(b'refs/remotes/origin/main') == 2, rows
    setup('-C', 'copy', 'fsck', '--strict')
    shutil.rmtree(copy)
    shutil.rmtree(hooks)
    print(fmt, 'four failures before ref preparation and witnessed retry', flush=True)


if __name__ == '__main__':
    if sys.argv[1] == '--serve':
        serve(sys.argv[2], {**SPECS, **BAD}, INVALID)
    else:
        for algorithm in ('sha1', 'sha256'):
            with tempfile.TemporaryDirectory() as tmp:
                check(Path(tmp).resolve(), Path(sys.argv[1]).resolve(), algorithm, __file__, CAPTURES, invalid_destinations)
