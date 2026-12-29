"""One script selection for the Actions matrix, runner and coverage check."""
import argparse
import heapq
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


# Rounded median baseline + candidate seconds across formats in run 52591525152.
# Keep only the slow tail. Unseen scripts still run and cost one unit.
WEIGHTS = {
    script: cost
    for cost, scripts in {
        67: 't5584',
        59: 't1800',
        48: 't5510',
        41: 't1701',
        38: 't1092',
        29: 't3305',
        28: 't6423',
        26: 't9001',
        21: 't0052 t7063',
        19: 't5324',
        18: 't5500',
        17: 't0027',
        16: 't2013 t7112',
        14: 't3070 t7527',
        13: 't5326 t5516 t5526 t7406 t7519',
        12: 't2400 t3404 t5310 t5572 t6438',
        11: 't5411 t7400',
        10: 't0010 t1013 t3311 t3432 t5327 t5616',
        9: 't0610 t5702',
        8: 't1510 t7610 t9902',
        7: 't0000 t0600 t1450 t1460 t3200 t5300 t5601 t6600 t7003 t7704',
        6: ('t0301 t0410 t1300 t1400 t3303 t3426 t3903 t4202 t4255 t5319 '
            't5413 t5505 t5515 t5533 t6300 t6422 t6437'),
        5: ('t0021 t0450 t0601 t1461 t1463 t1517 t3455 t4014 t4018 t4137 t4216 '
            't5318 t5333 t5400 t5520 t5552 t5801 t6030 t6041 t6416 t7004 t7407 t7900'),
        4: ('t0303 t1006 t1016 t1017 t1423 t3301 t3421 t3433 t4013 t4150 t4200 t4218 '
            't5302 t5531 t5541 t5551 t5558 t5559 t5710 t6120 t7001 t7508 t7600 t7800 '
            't9300 t9350'),
    }.items()
    for script in scripts.split()
}
# Leave room for artifact transfer, fixture setup and timing variance under ten minutes.
TARGET = 420


def weight(script):
    return WEIGHTS.get(script[:5], 1)


def balanced(scripts, total):
    loads = [(0, index) for index in range(total)]
    parts = [[] for _ in loads]
    for script in sorted(scripts, key=weight, reverse=True):
        cost, index = loads[0]
        parts[index].append(script)
        heapq.heapreplace(loads, (cost + weight(script), index))
    # Preserve the usual relative execution order within each share.
    return [sorted(part) for part in parts]


def matrix(build, scope):
    jobs = []
    for kind in KINDS:
        selected = scripts(build, kind, scope)
        if not selected and scope == 'sha1-files' and kind != 'sha1-files':
            continue
        if not selected:
            raise ValueError(f'empty selection for {kind}: check upstream build')
        parts = (sum(map(weight, selected)) + TARGET - 1) // TARGET
        jobs.extend(dict(kind=kind, part=i, parts=parts) for i in range(1, parts + 1))
    return {'include': jobs}


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('build', type=Path)
    parser.add_argument('scope', choices=SCOPES)
    args = parser.parse_args()
    print(json.dumps(matrix(args.build, args.scope), separators=(',', ':')))
