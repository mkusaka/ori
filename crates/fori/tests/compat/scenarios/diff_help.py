"""Repository and standalone usage follow different diff entry points."""
from . import step


def plumbing(r, command):
    for flag in ('-h', '--help-all'):
        yield step(command, flag)
        yield step('-C', '..', command, flag)


def porcelain(r):
    for flag in ('-h', '--help-all'):
        yield step('diff', flag)
        yield step('-C', '..', 'diff', flag)
        yield step('-C', '..', '-C', 'repo', 'diff', flag)


def tool_help(r):
    for flag in ('-h', '--help-all', '--git-completion-helper', '--git-completion-helper-all'):
        yield step('difftool', flag)
        yield step('-C', '..', 'difftool', flag)


def tool_flags(r):
    for args in (('-y', '-h'), ('-yh',), ('-dg', '--help-all'), ('--cached', '-h'), ('--no-index', '-h'),
                 ('--unknown', '--help-all'), ('--tool-help', '-h'), ('--tool=', '--help-all'), ('-g', '--help')):
        yield step('difftool', *args)


def tool_outside(r):
    for args in (('--no-index', '-h'), ('--no-index', '--help-all'), ('-ygdh',), ('--no-index', '-x'),
                 ('--no-index', '--tool'), ('--no-index', '--prompt=yes')):
        yield step('-C', '..', 'difftool', *args)


def tool_values(r):
    # These look like help switches, but they are option values. No changed files.
    for args in (('-t', '-h'), ('--tool', '--help-all'), ('-x', '-h'), ('--extcmd', '--help-all'),
                 ('--tool=-h',), ('-t-h',), ('-x--help-all',), ('--', '-h'), ('--', '--help-all')):
        yield step('difftool', *args)


def tool_missing(r):
    for args in (('-t',), ('-x',), ('--tool',), ('--extcmd',), ('-yt',), ('-dgx',), ('--no-index', '--tool'),
                 ('-t', '-h', '-x'), ('--tool', '--help-all', '--extcmd'), ('-h', '--extcmd')):
        yield step('difftool', *args)


def tool_assignments(r):
    for key in ('gui', 'no-gui', 'dir-diff', 'no-dir-diff', 'no-prompt', 'prompt', 'symlinks', 'no-symlinks',
                'tool-help', 'no-tool-help', 'trust-exit-code', 'no-trust-exit-code', 'no-index', 'index',
                'no-tool', 'no-extcmd'):
        yield step('difftool', '--' + key + '=bad', '-h')


def tool_side_effects(r):
    r.write('tracked', b'one\n')
    r.setup('add', 'tracked')
    r.write('tracked', b'two\n')
    r.setup('config', 'diff.tool', 'probe')
    r.setup('config', 'difftool.probe.cmd', 'echo invoked >seen')
    for args in (('-y', '-h'), ('-y', '--help-all'), ('--tool=probe', '-y', '-h'), ('-y', '--tool'),
                 ('--gui=bad', '-h'), ('-y', '--no-index', '--help-all', 'tracked', 'tracked')):
        yield step('difftool', *args)
        assert not (r.root / 'seen').exists()
    yield step('difftool', '-y')
    assert (r.root / 'seen').read_bytes() == b'invoked\n'


cases = {
    'tools.help-diff-tree': lambda r: plumbing(r, 'diff-tree'),
    'tools.help-diff-files': lambda r: plumbing(r, 'diff-files'),
    'tools.help-diff-index': lambda r: plumbing(r, 'diff-index'),
    'tools.help-diff-pairs': lambda r: plumbing(r, 'diff-pairs'),
    'tools.help-diff': porcelain,
    'tools.help-difftool': tool_help,
    'tools.help-difftool-flags': tool_flags,
    'tools.help-difftool-outside': tool_outside,
    'tools.help-difftool-values': tool_values,
    'tools.help-difftool-missing': tool_missing,
    'tools.help-difftool-assignments': tool_assignments,
    'tools.help-difftool-side-effects': tool_side_effects,
}
