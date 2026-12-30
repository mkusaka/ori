"""Check per-URL dry-run hook feeds, receipts and fatal ordering."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory

from run import Repo
from scenarios.transfer import demand_dry_last


def trial(git, candidate, kind, case):
    with TemporaryDirectory() as directory:
        r = Repo(Path(directory), git, kind)
        for args, data in demand_dry_last(r, case):
            code, out, err = r.call(candidate, args, data)
            expected = {'last-veto': 1, 'success': 0}.get(case, 128)
            assert code == expected, (case, code, out, err)
            assert out.count(b'To ../parent.git\n') == int(case != 'first-veto')
            assert out.count(b'To ../last.git\n') == int(case == 'success')
            assert out.count(b'Done\n') == int(case != 'first-veto')+int(case == 'success')
            assert err.count(b'Pushing submodule') == (1 if case in ('first-veto', 'last-veto') else 2)
            assert (b'failed to push all needed submodules' in err) == (case == 'child-veto')
            assert (b'does not support --atomic push' in err) == (case in ('normal', 'first-veto', 'skip'))
        r.setup('fsck', '--strict')
        assert not list(r.base.rglob('*.lock'))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--upstream', required=True, type=Path)
    parser.add_argument('--fori', required=True, type=Path)
    parser.add_argument('--kind', default='sha1-files')
    args = parser.parse_args()
    for action in ('normal', 'skip', 'first-veto', 'last-veto', 'child-veto', 'success'):
        trial(args.upstream.resolve(), args.fori.resolve(), args.kind, action)
        print(args.kind, action, 'verified recursive dry-run feeds without publication')
