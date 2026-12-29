"""Init defaults, process overrides and alternate object storage."""

from . import step


def defaults(r):
    yield step('-c', 'init.defaultObjectFormat=bad', '-c', 'init.defaultRefStorageFormat=bad',
               '-c', 'init.defaultObjectStorageFormat=bad', 'init', '-q', '-b', 'main', '--template=', '../defaults')
    yield step('init', '-q', '-b', 'ignored', '--template=', '../defaults')


def external(r):
    r.env['GIT_OBJECT_DIRECTORY'] = 'custom-objects'
    yield step('init', '-q', '-b', 'main', '--template=', '../external')
    del r.env['GIT_OBJECT_DIRECTORY']
    assert (r.base / 'external/custom-objects/pack').is_dir()
    assert not (r.base / 'external/.git/objects/pack').exists()


def payload(r):
    (r.root / '.git/other').mkdir()
    r.setup('config', 'core.repositoryformatversion', '1')
    r.setup('config', 'extensions.objectStorage', 'files://other')
    blob = r.setup('hash-object', '-w', '--stdin', data=b'base\n').strip().decode()
    assert (r.root / '.git/other' / blob[:2] / blob[2:]).is_file()
    r.env['GIT_OBJECT_STORAGE_FORMAT'] = 'files://objects'
    yield step('cat-file', '-e', blob)
    yield step('hash-object', '-w', '--stdin', data=b'base\n')
    assert (r.root / '.git/objects' / blob[:2] / blob[2:]).is_file()
    yield step('cat-file', 'blob', blob)
    del r.env['GIT_OBJECT_STORAGE_FORMAT']


cases = {'platform.init-defaults': defaults, 'platform.init-external': external,
         'platform.object-payload': payload}
