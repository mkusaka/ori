"""Difftool selects one launcher before comparing a no-index pair."""
from . import step


def pair(r):
    r.write('left', b'old\n')
    r.write('right', b'new\n')
    r.setup('config', 'diff.tool', 'default-tool')
    r.setup('config', 'difftool.default-tool.cmd', 'echo default')
    r.setup('config', 'diff.guitool', 'screen')
    r.setup('config', 'difftool.screen.cmd', 'echo graphical')
    r.setup('config', 'difftool.probe.cmd',
            'echo "$LOCAL|$REMOTE|$BASE|$MERGED|$GIT_PREFIX|$GIT_DIFF_TOOL|$GIT_DIFFTOOL_TRUST_EXIT_CODE"')


def select(r):
    pair(r)
    for flags in [('-ytprobe',), ('-y', '--tool=probe'), ('-y', '-t', 'probe', '--no-tool'),
                  ('-yg',), ('-yg', '--no-gui'), ('-y', '--extcmd=cat'), ('-yxcat', '--no-extcmd'),
                  ('--no-tool-help', '-y'), ('-dy', '--no-dir-diff', '-tprobe')]:
        yield step('difftool', '--no-index', *flags, 'left', 'right')


def order(r):
    pair(r)
    for args in [('left', 'right', '--no-index', '-ytprobe'), ('-y', 'left', '--no-index', '-tprobe', 'right'),
                 ('-ytprobe', '-R', '--no-index', 'left', 'right'), ('-ytprobe', '--no-index', 'left', 'right', '-R'),
                 ('-y', '--no-index', '--index', 'left', 'right'), ('--no-index', '--index', '--no-index', '-y', 'left', 'right')]:
        yield step('difftool', *args)


def literal(r):
    pair(r)
    r.write('--tool=other', b'unrelated\n')
    r.write('a ; touch unexpected', b'spaces\n')
    for end in ('--', '--end-of-options'):
        yield step('difftool', '-ytprobe', '--no-index', end, 'left', '--tool=other')
    yield step('difftool', '-yxcat', '--no-index', 'left', 'a ; touch unexpected')
    assert not (r.root / 'unexpected').exists()


def subdir(r):
    pair(r)
    r.write('sub/item', b'other\n')
    yield step('-C', 'sub', 'difftool', '--no-index', '-ytprobe', '../left', 'item')
    yield step('-C', 'sub', 'difftool', '-y', '--extcmd=cat', '--no-index', '../left', 'item')


def outside(r):
    pair(r)
    for args in [('-ytprobe',), ('-yxcat',), ('-y', '-t', 'probe', '--trust-exit-code')]:
        yield step('-C', '..', '-c', 'difftool.probe.cmd=echo "$LOCAL:$REMOTE:$GIT_DIFF_TOOL"',
                   'difftool', '--no-index', *args, 'repo/left', 'repo/right')
    yield step('-C', '..', 'difftool', '-y', 'repo/left', 'repo/right')


def trust(r):
    pair(r)
    for code in (1, 7, 126, 127):
        for trust in ('--trust-exit-code', '--no-trust-exit-code'):
            yield step('-c', f'difftool.probe.cmd=echo called; exit {code}', 'difftool', '-ytprobe',
                       '--no-index', trust, 'left', 'right')
    yield step('-c', 'difftool.trustExitCode=true', '-c', 'difftool.probe.cmd=exit 2',
               'difftool', '-ytprobe', '--no-index', 'left', 'right')


def prompt(r):
    pair(r)
    for tool in ('probe', 'missing-tool'):
        for answer in (b'n\n', b'y\n', b''):
            yield step('difftool', '--no-index', '--prompt', '-t', tool, 'left', 'right', data=answer)
    yield step('difftool', '--no-index', '-tprobe', '--prompt', '-y', 'left', 'right')


def equal(r):
    pair(r)
    r.write('same', b'old\n')
    for tool in ('probe', 'missing-tool'):
        yield step('difftool', '--no-index', '-t', tool, 'left', 'same')
    (r.root / 'same').chmod(0o755)
    yield step('difftool', '--no-index', '-ytprobe', 'left', 'same')


def conflicts(r):
    pair(r)
    for args in [('-g', '-tprobe'), ('-g', '-xcat'), ('-g', '-tprobe', '-xcat'), ('-tprobe', '-xcat'),
                 ('--tool=',), ('--extcmd=',), ('--tool=', '--gui')]:
        yield step('difftool', '--no-index', '-y', *args, 'left', 'right')


def tracked(r):
    pair(r)
    r.setup('add', 'left')
    r.write('left', b'changed\n')
    for flags in [('-ytmissing-tool',), ('-yg',), ('-yg', '--no-gui'), ('-yxcat', '--no-extcmd'),
                  ('-ytmissing-tool', '--no-tool'), ('-y', '--no-index', '--index')]:
        yield step('difftool', *flags, '--', 'left')


cases = {
    'tools.pair-select': select,
    'tools.pair-order': order,
    'tools.pair-literal': literal,
    'tools.pair-subdir': subdir,
    'tools.pair-outside': outside,
    'tools.pair-trust': trust,
    'tools.pair-prompt': prompt,
    'tools.pair-equal': equal,
    'tools.pair-conflicts': conflicts,
    'tools.pair-tracked': tracked,
}
