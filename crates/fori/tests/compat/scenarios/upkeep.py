from . import seed, step


def count(r):
    yield step('count-objects', '-vH')
    seed(r)
    yield step('count-objects')
    yield step('count-objects', '--verbose')
    r.setup('pack-objects', '--all', '.git/objects/pack/pack')
    yield step('count-objects', '-v')
    r.setup('prune-packed')
    yield step('count-objects', '-Hv')
    r.write('.git/objects/aa/other', b'not an object')
    r.write('.git/objects/pack/stray.keep', b'kept')
    r.write('.git/objects/pack/another.idx', b'index')
    yield step('count-objects', '--human-readable', '--verbose')


def verify(r):
    seed(r)
    for i in range(4):
        r.write('a', b'file contents\n' * 400 + bytes([i]))
        r.setup('commit', '-qam', str(i))
    digest = r.setup('pack-objects', '--all', '--delta-base-offset', '../verify').strip().decode()
    stem = '../verify-' + digest
    yield step('verify-pack', stem)
    yield step('verify-pack', '-v', stem + '.idx')
    yield step('verify-pack', '--stat-only', stem + '.pack')
    yield step('verify-pack', '-vs', '--', stem)
    idx = r.root / (stem + '.idx')
    data = idx.read_bytes()
    idx.unlink()
    r.write(stem + '.idx', data[:-1] + bytes([data[-1] ^ 1]))
    yield step('verify-pack', '-v', stem)
    idx.write_bytes(data)
    pack = r.root / (stem + '.pack')
    data = pack.read_bytes()
    pack.unlink()
    r.write(stem + '.pack', data[:-8])
    yield step('verify-pack', '--stat-only', stem + '.idx')


cases = {'upkeep.count': count, 'upkeep.verify': verify}
