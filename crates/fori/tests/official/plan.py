"""One script selection for the Actions matrix, runner and coverage check."""
import argparse
import json
from pathlib import Path
import re

KINDS = ('sha1-files', 'sha1-reftable', 'sha256-files', 'sha256-reftable')
SCOPES = ('focused', 'full', 'sha1-files')
# Identify tests of the formats themselves, not every incidental rev-parse,
# commit or branch used to set up an unrelated test. Include the plumbing
# families even when a shared library rather than the script does the work.
FAMILY = re.compile(r'^t(?:0001|04[01]\d|06\d\d|14\d\d|320\d|53\d\d|7004)-|'
                    r'-(?:.*-)?(?:sha1|sha256|hash|oid|oidfind|object-format|reftable|refs?|reflog|'
                    r'symref|pack|repack|unpack|midx|bitmap|commit-graph|bundle)(?:[-.])')
FORMAT = re.compile(rb'\b(?:GIT_(?:TEST_)?DEFAULT_(?:HASH|REF_(?:STORAGE_)?FORMAT)|'
                    rb'GIT_(?:OBJECT|REF)_STORAGE_FORMAT|GIT_REFERENCE_BACKEND|'
                    rb'SHA1|SHA256|REFFILES|REFTABLE|test_oid|test_oid_cache|test_oid_to_path|'
                    rb'ZERO_OID|EMPTY_TREE|EMPTY_BLOB|packed-refs|reftable|multi-pack-index|'
                    rb'pack-refs|pack-objects|unpack-objects|index-pack|verify-pack|show-index|'
                    rb'repack|update-ref|symbolic-ref|show-ref|for-each-ref|check-ref-format|'
                    rb'object-format|ref-format|ref-storage-format|object-storage-format)\b|'
                    rb'extensions\.(?:objectformat|refstorage|objectstorage)|'
                    rb'(?:\.git|\$GIT_DIR)/(?:refs/|logs/|objects/pack/)', re.I)


def scripts(build, kind, scope):
    if scope == 'sha1-files' and kind != 'sha1-files':
        return []
    paths = sorted((build / 't').glob('t[0-9][0-9][0-9][0-9]-*.sh'))
    if scope == 'focused' and kind != 'sha1-files':
        paths = [p for p in paths if FAMILY.search(p.name) or FORMAT.search(p.read_bytes())]
    return [p.name for p in paths]


def matrix(build, scope):
    jobs = []
    for kind in KINDS:
        count = len(scripts(build, kind, scope))
        if not count and scope == 'sha1-files' and kind != 'sha1-files':
            continue
        if not count:
            raise ValueError(f'empty selection for {kind}: check upstream build')
        # Amortize checkout and unpacking the build. Two former shares per
        # job still leave headroom for slow scripts under the 29-minute cap.
        parts = (count + 67) // 68
        jobs.extend(dict(kind=kind, part=i, parts=parts) for i in range(1, parts + 1))
    return {'include': jobs}


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('build', type=Path)
    parser.add_argument('scope', choices=SCOPES)
    args = parser.parse_args()
    print(json.dumps(matrix(args.build, args.scope), separators=(',', ':')))
