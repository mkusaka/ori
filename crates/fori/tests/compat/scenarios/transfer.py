from . import seed, step


def listing(r):
    seed(r)
    r.setup('branch', 'topic/side')
    r.setup('tag', 'light')
    r.setup('tag', '-am', 'annotated', 'v1')
    r.setup('remote', 'add', 'source', '.')
    yield step('ls-remote', '--symref', '--show-object-format')
    yield step('ls-remote', '--upload-pack=git-upload-pack', 'source', 'HEAD')
    yield step('ls-remote', '--exec', 'git-upload-pack', 'source', 'HEAD')
    yield step('ls-remote', '--branches', 'source', 'side')
    yield step('ls-remote', '--refs', '--tags', '.')
    yield step('ls-remote', '--sort=-refname', '.', 'v*', 'main')
    for version in ('v10', 'v2', 'v0', 'v01', 'v001'):
        r.setup('tag', version)
    yield step('ls-remote', '--sort=version:refname', '--tags', 'source')
    yield step('ls-remote', '--sort=-v:refname', '--tags', 'source')
    yield step('ls-remote', '--exit-code', 'source', 'missing')
    yield step('ls-remote', 'refs*main')
    for version in ('0', '1', '2'):
        yield step('-c', 'protocol.version='+version, 'ls-remote', '--symref', 'source')
    yield step('-c', 'protocol.file.allow=never', 'ls-remote', '.')


def listing_prefixes(r):
    seed(r)
    r.setup('branch', 'topic/main')
    r.setup('tag', '-am', 'tag', 'main')
    r.setup('update-ref', 'refs/other/main', 'HEAD')
    for args, expected in [(('--tags',), [b'tags']), (('--branches',), [b'heads']),
                           (('--heads', '--tags'), [b'tags', b'heads']), (('--refs',), []),
                           (('-bt', '--no-heads'), [b'tags']), (('--branches', '--no-branches'), [])]:
        packets = yield from fetch_packets(r, '-c', 'protocol.version=2', 'ls-remote', *args, '.', 'main*')
        sent = [line.split(b'ls-remote> ref-prefix ')[1] for line in packets.splitlines()
                if b'ls-remote> ref-prefix ' in line]
        assert sent == [b'refs/'+name+b'/' for name in expected], sent
    packets = yield from fetch_packets(r, '-c', 'protocol.version=0', 'ls-remote', '-bt', '.', 'main')
    assert b'ref-prefix ' not in packets


def listing_option_prefixes(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    r.setup('branch', 'other')
    r.setup('tag', '-am', 'one', 'annotated')
    for args in [('--ta', '--re'), ('--h', '--sy'), ('--br', '--ta', '--no-he'),
                 ('--sh', '--so=-refname'), ('--so', 'objectname', '--no-so'),
                 ('--exe=git-upload-pack', '--q'), ('--u', 'git-upload-pack', '--sym'),
                 ('--exec=missing', '--no-u'), ('--no-qui', '--no-sh', '--g')]:
        yield step('ls-remote', *args, 'origin')
    yield step('ls-remote', '--q')
    yield step('ls-remote', '--exi', 'origin', 'absent')
    yield step('ls-remote', '--exit-code', '--no-exi', 'origin', 'absent')
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    yield step('ls-remote', '--ta', 'origin')
    yield step('ls-remote', '--s', 'origin')
    yield step('ls-remote', '--tags', 'origin')


def listing_option_stop(r):
    seed(r)
    r.setup('tag', 'v1')
    r.setup('remote', 'add', 'origin', '.')
    yield step('ls-remote', '--end-of-options', 'origin', 'main')
    yield step('ls-remote', '--get-url', '--end-of-options', '--tags')
    yield step('ls-remote', '--get-url', '--', '-o')
    yield step('ls-remote', '--quiet', '--end-of-options')
    yield step('ls-remote', '--exit-code', 'origin', '--ta')
    yield step('ls-remote', '--get-url', 'origin', '--end-of-options', '--unknown')


def listing_server_clusters(r):
    seed(r)
    r.setup('tag', 'v1')
    for args, expected in [(('-btoone', '-qo', 'two'), [b'one', b'two']),
                           (('-hqo=one', '--se=two'), [b'=one', b'two']),
                           (('-tqoearlier', '--no-se', '-bo', 'last'), [b'last']),
                           (('-qo', '--tags', '--server-o', '-b'), [b'--tags', b'-b'])]:
        packets = yield from fetch_packets(r, '-c', 'protocol.version=2', 'ls-remote', *args, '.')
        sent = [line.split(b'ls-remote> server-option=')[1] for line in packets.splitlines()
                if b'ls-remote> server-option=' in line]
        assert sent == expected, sent


def listing_completion(r):
    seed(r)
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    r.setup('remote', 'add', 'origin', '.')
    r.setup('config', 'remote.origin.uploadpack', './gate')
    for flag in ('--git-completion-helper', '--git-completion-helper-all'):
        yield step('ls-remote', flag)
        yield step('ls-remote', '--get-url', '--', flag)
    for typo in ('-tags', '-branches', '-heads', '-quiet', '-no-tags', '-exi'):
        yield step('ls-remote', typo)
    assert not (r.root/'called').exists()


def listing_option_errors(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    for arg in ('--s', '--ex', '--no-s', '--unknown', '--tags=x', '--no-sort=x', '--no-exec=x',
                '--sort', '--upload-pack', '--server-option', '-bto', '-btZ'):
        yield step('ls-remote', '--upload-pack=./gate', arg)
        assert not (r.root/'called').exists()


def listing_format_atoms(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', '-am', 'marked', 'release')
    for key in ('align:1', 'align:width=4,position=middle', 'align:right,0', 'align:4,left,9',
                'if', 'if:equals=', 'if:notequals=HEAD', 'then', 'else', 'end', 'rest',
                'then:ignored', 'color:red', 'color:bold blue', '*align:3', '*if', '*color:reset'):
        yield step('ls-remote', '--sort=-refname', '--sort='+key, '.')
    yield step('ls-remote', '--sort=align:2', '.')
    r.setup('init', '-q', '--object-format='+r.algo, '../empty')
    for key in ('align:2', 'if', '*if', '*rest'):
        yield step('-C', '../empty', 'ls-remote', '--sort='+key, '../repo')


def listing_format_errors(r):
    seed(r)
    for key in ('align', 'align:left', 'align:width=-1', 'align:position=bad', '*align:1,no',
                'align:4294967295', 'if:bad', '*rest:bad', 'color', 'color:notacolor'):
        yield step('ls-remote', '--show-object-format', '--sort='+key, '.')
    yield step('ls-remote', '--sort=color:notacolor', '--no-sort', '.')
    yield step('ls-remote', '--sort=align:bad', '--get-url', '.')


def listing_reset(r):
    seed(r)
    r.setup('tag', '-am', 'version', 'v1')
    r.setup('tag', 'v10')
    r.setup('remote', 'add', 'source', '.')
    yield step('ls-remote', '--sort=unknown', '--get-url', 'source')
    yield step('ls-remote', '--sort=-refname', '--sort=unknown', '--no-sort', 'source')
    yield step('ls-remote', '--tags', '--no-tags', '--refs', '--no-refs', '--symref', '--no-symref',
               '--show-object-format', '--no-show-object-format', '--get-url', '--no-get-url', '-q', '--no-quiet')
    yield step('ls-remote', '--exit-code', '--no-exit-code', 'source', 'missing')
    packets = yield from fetch_packets(r, 'ls-remote', '--exec=does-not-exist', '--no-upload-pack',
                                       '-o', 'earlier', '--no-server-option', '-o', 'last', 'source')
    assert b'ls-remote> server-option=last' in packets and b'server-option=earlier' not in packets


def listing_sort(r):
    seed(r)
    r.setup('branch', 'topic/v10')
    r.setup('tag', 'v2')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'topic/v2')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/topic/v2')
    r.setup('tag', '-am', 'tag', 'v10')
    for keys in [('objectname',), ('-refname', 'objectname'), ('-objectname', 'refname:strip=-1'),
                 ('-refname', 'symref'), ('-symref:lstrip=2',), ('version:refname:lstrip=2',),
                 ('-v:refname:strip=-1',), ('-refname:rstrip=1',), ('refname:rstrip=-2',),
                 ('-refname:lstrip=100',), ('refname:strip=  2',), ('v:objectname',)]:
        yield step('ls-remote', '--symref', *('--sort='+key for key in keys), '.')
    r.setup('init', '-q', '--object-format='+r.algo, '../empty')
    yield step('-C', '../empty', 'ls-remote', '--sort=-objectname', '../repo')
    assert not list((r.base/'empty/.git/objects/pack').glob('*.pack'))
    r.env['GIT_CEILING_DIRECTORIES'] = str(r.base.parent)
    yield step('-C', '..', 'ls-remote', '--sort', '-refname', '--sort=symref', 'repo')
    yield step('-C', '..', 'ls-remote', '--sort=refname:lstrip=2', 'repo')


def listing_metadata(r):
    seed(r)
    for name, size in [('ten', 10), ('two', 2), ('hundred', 100)]:
        r.setup('tag', name, r.setup('hash-object', '-w', '--stdin', data=b'x'*size).strip())
    r.setup('tag', 'tree', 'HEAD:')
    r.setup('tag', '-am', 'annotated', 'annotated')
    for keys in [('objecttype',), ('-objectsize',), ('objectsize:disk',), ('v:objectsize',),
                 ('-refname', 'objecttype'), ('-objectsize', 'objecttype'), ('-deltabase', 'raw:size')]:
        yield step('ls-remote', '--symref', *('--sort='+key for key in keys), '.')
    r.setup('replace', 'two', 'hundred')
    yield step('ls-remote', '--tags', '--sort=objectsize', '.')
    r.env['GIT_NO_REPLACE_OBJECTS'] = '1'
    yield step('ls-remote', '--tags', '--sort=objectsize', '.')


def listing_signatures(r, mode):
    seed(r)
    raw = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[0]
    header = b'gpgsig' if r.algo == 'sha1' else b'gpgsig-sha256'

    armor = {'x509': b'SIGNED MESSAGE', 'ssh': b'SSH SIGNATURE'}.get(mode, b'PGP SIGNATURE')

    def signed(label, marker=b'-----BEGIN '+armor+b'-----'):
        data = (raw + b'\n' + header + b' ' + marker + b'\n fixture\n -----END '+armor+b'-----\n\n'
                + label.encode() + b'\n')
        return r.setup('hash-object', '-w', '-t', 'commit', '--stdin', data=data).strip().decode()

    for label in ('Z', 'A', 'B'):
        oid = signed(label)
        r.setup('branch', 'branch'+label, oid)
        r.setup('tag', '-am', 'signed target', 'tag'+label, oid)
    r.setup('tag', 'alias', 'branchZ')
    r.setup('tag', 'unsigned', 'HEAD')
    r.setup('tag', 'tree', 'HEAD:')
    r.setup('tag', 'blob', 'HEAD:a')
    r.setup('tag', '-am', 'nested', 'nested', 'tagA')
    calls = r.write('calls', b'')
    r.write('verify', b'''#!/bin/sh
name=$(tail -1)
echo "$name" >>calls
echo '[GNUPG:] NEWSIG'
if test "$name" = B; then echo '[GNUPG:] BADSIG 01 Bad'; exit 1; fi
echo "[GNUPG:] GOODSIG $name$name Signer $name"
echo "[GNUPG:] VALIDSIG $name$name$name 2023-11-14 1700000000 0 4 0 1 10 00 $name"
if test "$name" = A; then echo '[GNUPG:] TRUST_FULLY'; else echo '[GNUPG:] TRUST_NEVER'; fi
''').chmod(0o755)
    r.setup('config', 'gpg.program', './verify')
    args = ('ls-remote', '--sort=-refname')
    if mode == 'config':
        # Invalid settings are lazy, but validating only the winning value
        # could run a helper that Git would never start.
        for key in ('user.signingkey', 'gpg.program', 'gpg.openpgp.program', 'gpg.x509.program',
                    'gpg.ssh.program', 'gpg.ssh.allowedSignersFile', 'gpg.ssh.revocationFile',
                    'gpg.ssh.defaultKeyCommand', 'gpg.minTrustLevel', 'gpg.format', 'gpg.format=SSH'):
            yield step('-c', key, *args, '--sort=signature', '.')
        yield step('-c', 'gpg.minTrustLevel=bad', '-c', 'gpg.minTrustLevel=fully', *args, '--sort=signature:grade', '.')
        yield step('-c', 'gpg.format=bad', '-c', 'gpg.format=openpgp', *args, '--sort=*signature', '.')
        r.setup('config', 'gpg.format', 'bad')
        yield step(*args, '--sort=signature', '.', 'branchZ')
        yield step(*args, '--sort=signature', '.', 'main', 'unsigned')
        yield step(*args, '--sort=signature', '--no-sort', '.')
        yield step(*args, '--sort=signature:', '.')
        yield step(*args, '--sort=signature', '.')
        assert not calls.read_bytes()
    elif mode == 'ssh':
        r.write('verify-ssh', b'''#!/bin/sh
case "$2" in
find-principals) echo find >>calls; echo Tester;;
verify)
    name=$(tail -1)
    echo "$name" >>calls
    echo 'Good "git" signature for Tester with ED25519 key SHA256:'"$name";;
*) exit 1;;
esac
''').chmod(0o755)
        r.setup('config', 'gpg.ssh.program', './verify-ssh')
        yield step(*args, '--branches', '--sort=signature', '--sort=signature:grade', '.')
        assert not calls.read_bytes()
        r.write('allowed', b'')
        r.setup('config', 'gpg.ssh.allowedSignersFile', 'allowed')
        yield step(*args, '--branches', '--sort=signature:signer', '--sort=signature', '.')
        assert calls.read_bytes() == b'find\nA\nfind\nB\nfind\nZ\n'
        yield step(*args, '--sort=*signature:key', '--sort=-*signature', '.')
    elif mode in ('transcript', 'x509'):
        # Text sorts differently from signer and grade. It must come from
        # the same invocation as the status even for repeated atoms.
        r.write('display', br'''#!/bin/sh
name=$(tail -1)
echo "$name" >>calls
echo '[GNUPG:] NEWSIG'
echo "[GNUPG:] GOODSIG 01 Signer $name"
echo '[GNUPG:] TRUST_FULLY'
case "$name" in
A) text=10;;
B) text=2;;
Z) text=1;;
esac
if test -f nul; then printf 'same\000%s\n' "$text" >&2
else printf '\377message %s\n' "$text" >&2; fi
''').chmod(0o755)
        key = 'gpg.x509.program' if mode == 'x509' else 'gpg.openpgp.program'
        r.setup('config', key, './display')
        yield step(*args, '--sort=signature', '--sort=signature:grade', '--sort=signature', '.')
        assert calls.read_bytes() == b'A\nB\nZ\nZ\nA\nA\nB\nZ\n'
        calls.write_bytes(b'')
        yield step(*args, '--sort=*signature:signer', '--sort=-v:*signature', '.')
        assert calls.read_bytes() == b'A\nA\nB\nZ\n'
        yield step(*args, '--sort=signature', '--sort=*signature', '--sort=tree:short', '.')
        yield step(*args, '--branches', '--sort=v:signature', '.')
        r.write('nul', b'')
        yield step(*args, '--sort=signature', '.')
    elif mode == 'errors':
        for key in ('signature:bad', '*signature:signer:', 'signature:', '*signature:'):
            yield step(*args, '--sort='+key, '.')
        yield step(*args, '--sort=signature:grade', '--no-sort', '.')
        yield step(*args, '--sort=signature:key', '--get-url', '.')
        yield step(*args, '--sort=signature:grade', '.', 'branchZ')
        yield step(*args, '--sort=signature:signer', '.', 'missing')
        r.setup('init', '-q', '--object-format='+r.algo, '../fresh')
        for key in ('signature:', 'signature:grade', '*signature:key'):
            yield step('-C', '../fresh', *args, '--sort='+key, '../repo')
        r.setup('replace', 'branchA', signed('X', b'unknown\n -----BEGIN PGP SIGNATURE-----'))
        yield step(*args, '--branches', '--sort=signature:grade', '.')
        assert not calls.read_bytes()
    elif mode == 'local':
        r.setup('clone', '-q', '--bare', '.', '../peer')
        r.setup('-C', '../peer', 'remote', 'set-url', 'origin', '../repo')
        r.setup('replace', 'branchA', 'branchZ')
        yield step(*args, '--branches', '--sort=signature:grade', '../peer')
        assert calls.read_bytes() == b'Z\nB\nZ\n'
        r.env['GIT_NO_REPLACE_OBJECTS'] = '1'
        yield step(*args, '--branches', '--sort=signature:grade', '../peer')
        assert calls.read_bytes() == b'Z\nB\nZ\nA\nB\nZ\n'
    else:
        for field in ('grade', 'key', 'signer', 'fingerprint', 'primarykeyfingerprint', 'trustlevel'):
            prefix = '*' if mode == 'peeled' else ''
            yield step(*args, '--sort='+prefix+'signature:'+field, '.')
        # Each ref checks a commit once even when several fields use the result.
        calls.write_bytes(b'')
        if mode == 'peeled':
            yield step(*args, '--sort=*signature:grade', '--sort=-v:*signature:signer', '.')
            assert calls.read_bytes() == b'A\nA\nB\nZ\n'
        else:
            yield step(*args, '--sort=signature:key', '--sort=signature:grade', '.')
            assert calls.read_bytes() == b'A\nB\nZ\nZ\nA\nA\nB\nZ\n'
        yield step(*args, '--sort=*signature:grade', '--sort=signature:key', '--sort=tree:short', '.')
        yield step(*args, '--sort=signature:grade', '--sort=refname', '.')


def listing_describe(r, mode):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('tag', '-am', 'release', 'v2')
    r.setup('branch', 'second')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    r.setup('tag', 'v10')
    r.setup('branch', 'third')
    r.setup('commit', '--allow-empty', '-qm', 'fourth')
    r.setup('tag', '-am', 'release', 'z)final')
    r.setup('branch', 'fourth')
    r.setup('commit', '--allow-empty', '-qm', 'unreleased')
    r.setup('tag', '-am', 'tree', 'tree', 'HEAD:')
    r.setup('tag', 'blob', 'HEAD:a')
    r.setup('clone', '-q', '--bare', '.', '../peer')
    r.setup('-C', '../peer', 'remote', 'set-url', 'origin', '../repo')
    args = ('ls-remote', '--sort=-refname')
    if mode == 'patterns':
        for key in ('describe', 'describe:tags', 'v:describe:tags', '-describe:tags=on,abbrev=0',
                    'describe:match=*)final', 'describe:match=v*,exclude=v2', 'describe:exclude=*)final',
                    'describe:match=v2,match=z*,abbrev=+5', 'describe:tags=false,abbrev= 6'):
            yield step(*args, '--sort='+key, '../peer')
        yield step(*args, '--sort=describe:tags', '--sort=describe:match=v*', '../peer')
    elif mode == 'peeled':
        r.setup('tag', '-am', 'nested', 'outer', 'v2')
        for key in ('*describe', '-v:*describe:tags', '*describe:abbrev=0', '*describe:match=z*'):
            yield step(*args, '--refs', '--sort='+key, '.')
        yield step(*args, '--sort=describe:tags', '--sort=*describe:tags', '--sort=tree:short', '.')
        yield step(*args, '--sort=*describe:tags', '--sort=describe:tags', '--sort=subject', '.')
    else:
        # Describe the advertised commits with local tags, not the peer's tag names.
        r.setup('tag', '-d', 'v2', 'v10', 'z)final', 'tree', 'blob')
        yield step(*args, '--sort=describe:tags', '../peer')
        r.setup('tag', '-am', 'local', 'local', 'third')
        r.setup('tag', 'other', 'second')
        r.setup('pack-refs', '--all')
        for key in ('describe', 'describe:tags', '*describe:tags'):
            yield step(*args, '--sort='+key, '../peer')


def listing_comparisons(r):
    seed(r)
    r.setup('branch', 'before')
    r.setup('tag', '-am', 'release', 'v1')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('tag', 'light')
    for atom in ('ahead-behind', 'is-base'):
        for base in ('HEAD', 'HEAD^', 'v1', 'light', '@'):
            yield step('ls-remote', '--sort=-refname', '--sort='+atom+':'+base, '.')
        yield step('ls-remote', '--sort=version:*'+atom+':HEAD', '.')
    yield step('ls-remote', '--sort=-refname', '--sort=is-base:HEAD', '--sort=ahead-behind:v1', '.')


def listing_description_errors(r):
    seed(r)
    r.setup('branch', 'side')
    for key in ('describe:abbrev', '*describe:abbrev=', 'describe:abbrev=-2', 'describe:abbrev=3x,tags',
                'describe:match', 'describe:tags,exclude=', 'describe:tags=bad', 'describe:tags,,',
                'describe:unknown', 'ahead-behind:', 'is-base', 'is-base:HEAD^{tree}', 'ahead-behind:missing'):
        yield step('ls-remote', '--show-object-format', '--sort='+key, '.')
    yield step('ls-remote', '--sort=is-base:gone', '--sort=describe:bad', '.')
    yield step('ls-remote', '--sort=ahead-behind:gone', '.', 'main')
    yield step('ls-remote', '--sort=is-base:gone', '.', 'absent')
    yield step('ls-remote', '--sort=describe:bad', '--no-sort', '.')
    yield step('ls-remote', '--sort=is-base:gone', '--get-url', '.')


def listing_description_missing(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', '-am', 'remote', 'remote')
    client = ('-C', '../fresh')
    r.setup('init', '-q', '--object-format='+r.algo, '../fresh')
    r.setup(*client, 'commit', '--allow-empty', '-qm', 'different')
    before = r.setup(*client, 'cat-file', '--batch-all-objects', '--batch-check')
    for key in ('describe', '*describe:tags', 'ahead-behind:HEAD', 'is-base:HEAD', '*is-base:HEAD'):
        yield step(*client, 'ls-remote', '--sort=-refname', '--sort='+key, '../repo')
    yield step(*client, 'ls-remote', '--sort=describe', '../repo', 'main')
    assert r.setup(*client, 'cat-file', '--batch-all-objects', '--batch-check') == before
    r.env['GIT_CEILING_DIRECTORIES'] = str(r.base.parent)
    for key in ('describe', '*describe:tags', 'ahead-behind:HEAD', 'is-base:HEAD'):
        yield step('-C', '..', 'ls-remote', '--sort='+key, 'repo')


def listing_peeled(r):
    seed(r)
    r.setup('tag', 'light')
    r.setup('tag', '-am', 'commit', 'a')
    r.setup('tag', '-am', 'nested', 'outer', 'a')
    r.setup('tag', '-am', 'tree', 'tree', 'HEAD:')
    for name, data in [('a1', b''), ('blob', b'ten bytes\n'), ('blob2', b'xx')]:
        r.setup('tag', '-am', name, name, r.setup('hash-object', '-w', '--stdin', data=data).strip())
    for key in ('*objectname', '-*objecttype', '*objectsize', '*objectsize:disk', '*raw:size',
                '*deltabase', 'v:*objectsize', '-v:*objectname:short=4', '*objectname:short'):
        yield step('ls-remote', '--refs', '--sort=-refname', '--sort='+key, '.')
    yield step('ls-remote', '--sort=*objectname', '--sort=objecttype', '--sort=*objecttype', '.')
    yield step('ls-remote', '--sort=objectname:short=5', '--sort=*objectname:short=4', '.')
    r.setup('-c', 'pack.threads=1', 'repack', '-ad')
    yield step('ls-remote', '--sort=*objectsize:disk', '--sort=-*deltabase', '--tags', '.')


def listing_peeled_names(r):
    seed(r)
    r.setup('branch', 'a')
    r.setup('branch', 'a1')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/a')
    r.setup('tag', '-am', 'tag', 'a')
    r.setup('tag', 'a1')
    for key in ('*refname', '*refname:short', '-*refname:strip=2', 'v:*refname', '*symref',
                '*symref:short', '*HEAD', '*flag', '*worktreepath'):
        yield step('ls-remote', '--symref', '--sort=-refname', '--sort='+key, '.')
    for key in ('*refname:bad', '*objectname:bad', '*objectname:short=0', '*objecttype:bad'):
        yield step('ls-remote', '--show-object-format', '--sort='+key, '.')


def listing_peeled_missing(r):
    seed(r)
    r.setup('tag', '-am', 'tag', 'a')
    r.setup('tag', 'b')
    r.setup('init', '-q', '--object-format='+r.algo, '../empty')
    cmd = ('-C', '../empty', 'ls-remote', '--show-object-format', '--tags', '--refs')
    yield step(*cmd, '--sort=*objectname', '../repo', 'a')
    for key in ('*objecttype', '*objectname:short', '*refname'):
        yield step(*cmd, '--sort='+key, '../repo')
    r.setup('tag', 'c', 'HEAD:a')
    yield step(*cmd, '--sort=*objectname:short=4', '../repo')
    r.setup('tag', '-d', 'c')
    raw = r.setup('cat-file', 'tag', 'a')
    r.setup('-C', '../empty', 'hash-object', '-w', '-t', 'tag', '--stdin', data=raw)
    before = r.setup('-C', '../empty', 'cat-file', '--batch-all-objects', '--batch-check')
    yield step(*cmd, '--sort=*objectsize', '../repo')
    yield step(*cmd, '--sort=*objectname:short', '--sort=refname', '../repo')
    assert r.setup('-C', '../empty', 'cat-file', '--batch-all-objects', '--batch-check') == before


def listing_peeled_replace(r):
    seed(r)
    r.setup('tag', '-am', 'one', 'one', 'HEAD:')
    r.setup('tag', '-am', 'two', 'two', 'HEAD:a')
    r.setup('tag', '-am', 'outer', 'outer', 'one')
    r.setup('replace', 'one', 'two')
    for key in ('*objecttype', '*objectsize', '*objectname'):
        yield step('ls-remote', '--refs', '--tags', '--sort='+key, '.')
    r.env['GIT_NO_REPLACE_OBJECTS'] = '1'
    yield step('ls-remote', '--refs', '--tags', '--sort=*objecttype', '.')


def message_refs(r):
    seed(r)
    for name, message in [
            ('one', b'\n\nTitle 10\nsecond... line!\n\nZulu\n\nReviewed-by: B\nNote: two\n'),
            ('two', b'Title 2\r\nother\r\n\r\nAlpha\r\n'),
            ('three', b'!Title 2\n\nAlpha\n\nReviewed-by: A\n continuation\nNote: ten\n'),
            ('four', b'Title 2\n\nAlpha\n\n-----BEGIN SSH SIGNATURE-----\ntext\n'),
            ('five', b'Title 2\n\nAlpha\n\n-----BEGIN PGP SIGNATURE-----\ntext\n'),
            ('six', b'-----BEGIN PGP MESSAGE-----\nexample\n-----BEGIN SIGNED MESSAGE-----\nz\n'),
            ('seven', b'Subject\n\nReviewed-by: A\nNote: last\n'),
            ('eight', b'Subject\n\nReviewed-by: A\nNote: first\n')]:
        oid = r.setup('commit-tree', 'HEAD:', '-p', 'HEAD', data=message).strip()
        r.setup('branch', name, oid)
        r.setup('tag', '-a', '--cleanup=verbatim', '-F', '-', 'tag-'+name, oid, data=message)
    empty = r.setup('commit-tree', 'HEAD:', data=b'').strip()
    r.setup('branch', 'empty', empty)
    r.setup('tag', '-am', 'Nested', 'outer', 'tag-two')
    r.setup('tag', 'light')
    r.setup('tag', 'tree', 'HEAD:')
    r.setup('tag', 'blob', 'HEAD:a')


def listing_messages(r):
    message_refs(r)
    for key in ('subject', 'subject:sanitize', '-v:subject', 'body', 'body:', 'contents', 'contents:subject',
                'contents:body', 'contents:signature', '-contents:size', 'v:contents:size',
                'contents:lines=0', 'contents:lines=1', 'contents:lines=3', 'contents:lines=99'):
        yield step('ls-remote', '--sort=-refname', '--sort='+key, '.')
    yield step('ls-remote', '--sort=contents:body', '--sort=subject', '--sort=contents:size', '.')


def listing_peeled_messages(r):
    message_refs(r)
    r.setup('-c', 'pack.threads=1', 'repack', '-ad')
    r.setup('replace', 'one', 'three')
    for key in ('*subject', '*body', '*body:', '-*contents:body', '*contents:signature', '*contents:size',
                'v:*subject:sanitize', '*contents:lines=2', '*contents', '*raw'):
        yield step('ls-remote', '--refs', '--sort=tag', '--sort='+key, '.')
    r.env['GIT_NO_REPLACE_OBJECTS'] = '1'
    yield step('ls-remote', '--sort=*parent:short', '--sort=subject', '--sort=*subject', '.')
    yield step('ls-remote', '--sort=raw', '--sort=*raw', '--sort=authorname', '.')
    yield step('ls-remote', '--sort=raw', '--sort=*contents:lines=2', '--sort=*author', '--sort=*parent', '.')


def listing_raw(r):
    seed(r)
    for name, data in [('z', b'a\0first'), ('a', b'a\0last'), ('x', b'a\0'), ('b', b'a'),
                       ('zero', b''), ('two', b'v2'), ('ten', b'v10'), ('high', b'\xff\x01')]:
        oid = r.setup('hash-object', '-w', '--stdin', data=data).strip()
        r.setup('tag', name, oid)
        r.setup('tag', '-am', name, 'wrap-'+name, oid)
    r.setup('tag', 'tree', 'HEAD:')
    for key in ('raw', '-raw', 'v:raw', '*raw', '-v:*raw', 'raw:size', '*raw:size'):
        yield step('ls-remote', '--tags', '--refs', '--sort=-refname', '--sort='+key, '.')
    r.setup('replace', 'a', 'z')
    yield step('ls-remote', '--sort=raw', '--sort=*raw', '.')


def listing_trailers(r):
    message_refs(r)
    for key in ('trailers', 'contents:trailers', 'trailers:key=Reviewed-by,valueonly,unfold',
                'trailers:keyonly', 'trailers:key=Note', '*contents:trailers:key=Note,valueonly',
                'trailers:separator=%x2c,key_value_separator=%x3d', '-v:*trailers:only',
                'trailers:separator', 'trailers:key_value_separator', 'trailers:only=bad,unfold',
                'trailers:separator=%x00', 'contents:trailers:only,key=Note,separator=%x00'):
        yield step('ls-remote', '--sort=-refname', '--sort='+key, '.')


def listing_message_errors(r):
    seed(r)
    r.setup('tag', 'one')
    for key in ('subject:bad', '*body:bad', 'contents:bad', '*contents:lines=-1', 'contents:lines=',
                'contents:lines=4294967296', '*raw:bad', 'trailers:bad', 'contents:trailers:key',
                'trailers:only=bad', 'trailers:only=bad,wat', 'trailers:only,,unfold'):
        yield step('ls-remote', '--show-object-format', '--sort='+key, '.')
    yield step('ls-remote', '--sort=subject:bad', '--no-sort', '.')
    yield step('ls-remote', '--sort=contents:lines=-1', '--get-url', '.')
    r.setup('init', '-q', '--object-format='+r.algo, '../empty')
    cmd = ('-C', '../empty', 'ls-remote', '--show-object-format')
    yield step(*cmd, '--sort=subject', '../repo', 'one')
    for key in ('subject', '*contents:body', 'raw', 'trailers'):
        yield step(*cmd, '--sort='+key, '--sort=refname', '../repo')
    assert not r.setup('-C', '../empty', 'cat-file', '--batch-all-objects', '--batch-check')


def linked_refs(r):
    seed(r)
    r.setup('branch', 'root')
    for name in ('left', 'right'):
        r.setup('switch', '-qc', name, 'root')
        r.write(name, name.encode())
        r.setup('add', name)
        r.setup('commit', '-qm', name)
    r.setup('switch', '-qc', 'joined')
    r.setup('merge', '-q', '--no-ff', '-m', 'joined', 'left')
    r.setup('tag', 'light')
    for name, target in [('v10', 'left'), ('v2', 'joined'), ('outer', 'v2'), ('old', 'root'),
                         ('tree', 'HEAD:'), ('blob', 'HEAD:a')]:
        r.setup('tag', '-am', name, name, target)
    r.setup('update-ref', 'refs/tags/alias', r.setup('rev-parse', 'v10').strip())


def listing_links(r):
    linked_refs(r)
    for key in ('tree', 'parent', 'numparent', '-numparent', 'v:numparent', 'v:parent',
                'tree:short', '-parent:short=4', 'v:tree:short=5', 'parent:short=999'):
        yield step('ls-remote', '--sort=-refname', '--sort='+key, '.')
    r.setup('-c', 'pack.threads=1', 'repack', '-ad')
    yield step('ls-remote', '--sort=tree:short=4', '--sort=parent:short', '--sort=numparent', '.')


def listing_tag_links(r):
    linked_refs(r)
    for key in ('tag', '-type', 'object', 'v:tag', 'object:short', 'type:bad', 'tag:bad', 'numparent:bad',
                '*tree', '*parent:short', '*numparent', '*tag', '*type', '*object', 'v:*parent:short=4'):
        yield step('ls-remote', '--refs', '--sort=-refname', '--sort='+key, '.')
    yield step('ls-remote', '--sort=*tree:short', '--sort=*objectname:short=4', '--sort=tag', '.')
    yield step('ls-remote', '--sort=parent', '--sort=*parent', '--sort=authordate', '.')


def listing_link_overrides(r):
    linked_refs(r)
    r.setup('replace', 'joined', 'root')
    r.setup('replace', 'v10', 'tree')
    for key in ('tree', 'parent', 'numparent', 'tag', 'type', 'object', '*numparent', '*tree:short=4'):
        yield step('ls-remote', '--refs', '--sort=-refname', '--sort='+key, '.')
    r.env['GIT_NO_REPLACE_OBJECTS'] = '1'
    yield step('ls-remote', '--refs', '--sort=parent', '--sort=*numparent', '.')
    shallow = r.write('.git/shallow', r.setup('rev-parse', 'joined'))
    for key in ('parent', 'numparent', '*parent:short=4', '*numparent'):
        yield step('ls-remote', '--refs', '--sort=-refname', '--sort='+key, '.')
    shallow.unlink()


def listing_link_grafts(r):
    linked_refs(r)
    r.setup('clone', '--bare', '-q', '.', '../peer')
    r.setup('-C', '../peer', 'config', 'remote.origin.url', '../repo')
    graft = r.write('.git/info/grafts', r.setup('rev-parse', 'joined'))
    for key in ('parent', 'numparent', 'tag', 'author', '*parent', '*tag', '*author', '*objectname'):
        yield step('ls-remote', '--refs', '--branches', '--sort='+key, '../peer')
        yield step('ls-remote', '--refs', '--tags', '--sort='+key, '../peer', 'v10', 'v2')
    r.setup('config', 'advice.graftFileDeprecated', 'false')
    for data in (graft.read_bytes(), b''):
        graft.write_bytes(data)
        yield step('ls-remote', '--refs', '--branches', '--sort=parent', '../peer')
        r.env['GIT_ADVICE'] = '0'
        yield step('ls-remote', '--refs', '--branches', '--sort=parent', '../peer')
        del r.env['GIT_ADVICE']
    graft.unlink()


def listing_link_collision(r):
    # Find two distinct parents with the same four-digit abbreviation. Only
    # write the final pair, and put the larger parent under the earlier name.
    import hashlib
    seed(r)
    head = r.setup('cat-file', 'commit', 'HEAD').split(b'\n\n', 1)[0]
    seen = {}
    for n in range(4096):
        raw = head+b'\n\n'+str(n).encode()+b'\n'
        oid = hashlib.new(r.algo, b'commit '+str(len(raw)).encode()+b'\0'+raw).hexdigest()
        if oid[:4] in seen:
            break
        seen[oid[:4]] = raw
    else:
        raise AssertionError('no parent collision')
    parents = sorted(r.setup('hash-object', '-w', '-t', 'commit', '--stdin', data=body).strip()
                     for body in (raw, seen[oid[:4]]))
    assert parents[0][:4] == parents[1][:4] and parents[0] != parents[1]
    for name, parent in zip(('z', 'a'), parents):
        child = r.setup('commit-tree', 'HEAD:', '-p', parent, '-m', name).strip()
        r.setup('branch', name, child)
        r.setup('tag', '-am', name, 'tag-'+name, child)
    for packed in (False, True):
        if packed:
            r.setup('-c', 'pack.threads=1', 'repack', '-ad')
        yield step('ls-remote', '--branches', '--sort=parent:short=4', '.', 'a', 'z')
        yield step('ls-remote', '--tags', '--refs', '--sort=*parent:short=4', '.')


def listing_link_errors(r):
    linked_refs(r)
    for key in ('tree:strip=1', 'parent:bad', '*tree:short=0', '*parent:short=-1', 'tree:short=4294967296'):
        yield step('ls-remote', '--show-object-format', '--sort='+key, '.')
    r.setup('init', '-q', '--object-format='+r.algo, '../empty')
    cmd = ('-C', '../empty', 'ls-remote', '--refs', '--show-object-format')
    yield step(*cmd, '--sort=parent', '../repo', 'joined')
    for key in ('tree', 'parent:short', '*parent:short', 'type', 'object', 'numparent'):
        yield step(*cmd, '--sort='+key, '--sort=refname', '../repo', 'root', 'left', 'right')
    assert not r.setup('-C', '../empty', 'cat-file', '--batch-all-objects', '--batch-check')


def identity_refs(r):
    seed(r)
    r.setup('branch', 'old')
    r.setup('tag', 'light')
    r.setup('tag', 'blob', 'HEAD:a')
    for branch, author, committer, authored, committed in [
            ('one', 'Name10', 'Zed', '987654321 +0700', '1700012345 -0400'),
            ('two', 'Name2', 'Alex', '1700000001 -0700', '1699999999 +0900')]:
        r.env.update(GIT_AUTHOR_NAME=author, GIT_AUTHOR_EMAIL=author+'@example.org',
                     GIT_COMMITTER_NAME=committer, GIT_COMMITTER_EMAIL=committer+'@example.org',
                     GIT_AUTHOR_DATE=authored, GIT_COMMITTER_DATE=committed)
        r.setup('commit', '-qm', branch, '--allow-empty')
        r.setup('branch', branch)
        r.setup('tag', '-am', branch, 'tag-'+branch)
    r.setup('tag', '-am', 'outer', 'outer', 'tag-one')


def listing_dates(r):
    identity_refs(r)
    for key in ('authordate', '-authordate:unix', 'committerdate', 'taggerdate', '-creatordate',
                'creatordate:iso', 'authordate:short', 'authordate:raw', 'committerdate:iso-strict',
                'creatordate:format:%H', 'v:authordate', 'v:creatordate:unix'):
        yield step('ls-remote', '--sort=-refname', '--sort='+key, '.')
    yield step('ls-remote', '--sort=-authordate', '--sort=creatordate:short', '--sort=objecttype', '.')


def listing_people(r):
    identity_refs(r)
    for key in ('author', 'authorname', 'v:authorname', '-authoremail', 'authoremail:trim',
                'committer', 'committername', '-committeremail:localpart', 'tagger', 'taggername',
                'taggeremail:trim,localpart', 'creator'):
        yield step('ls-remote', '--sort=-refname', '--sort='+key, '.')
    r.write('.mailmap', b'Alpha <a@example.org> <Test@example.org>\nZulu <z@example.org> <Alex@example.org>\n')
    for key in ('authorname:mailmap', 'authoremail:trim,mailmap', 'taggername:mailmap',
                'committeremail:mailmap,localpart'):
        yield step('ls-remote', '--sort='+key, '.')


def listing_peeled_people(r):
    identity_refs(r)
    r.setup('-c', 'pack.threads=1', 'repack', '-ad')
    r.setup('replace', 'refs/heads/one', 'refs/heads/two')
    for key in ('*authordate', '*authorname', '-*committeremail', '*creatordate:iso', '*creator'):
        yield step('ls-remote', '--tags', '--sort=-refname', '--sort='+key, '.')
    r.env['GIT_NO_REPLACE_OBJECTS'] = '1'
    yield step('ls-remote', '--sort=-*authordate', '--sort=authorname', '--sort=*committerdate', '.')
    yield step('ls-remote', '--refs', '--sort=-*authorname', '--sort=*objectname:short', '.')


def listing_identity_errors(r):
    identity_refs(r)
    for key in ('authorname:bad', '*taggername:bad', 'committeremail:trim,unknown', 'authoremail:trim,',
                'creatordate:bad', 'authordate:format', 'committerdate:', '*taggerdate:bad'):
        yield step('ls-remote', '--show-object-format', '--sort='+key, '.')
    yield step('ls-remote', '--sort=authordate:bad', '.', 'one')
    yield step('ls-remote', '--sort=taggerdate:bad', '--branches', '.')
    yield step('ls-remote', '--sort=authorname:bad', '--no-sort', '.')
    yield step('ls-remote', '--sort=taggeremail:bad', '--get-url', '.')
    r.setup('init', '-q', '--object-format='+r.algo, '../empty')
    yield step('-C', '../empty', 'ls-remote', '--sort=authordate', '--sort=refname', '../repo')
    assert not r.setup('-C', '../empty', 'cat-file', '--batch-all-objects', '--batch-check')


def upload_selection(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    for name in ('first', 'last', 'override'):
        r.write(name, ('#!/bin/sh\necho '+name+' >> selected\nexec git upload-pack "$@"\n').encode()).chmod(0o755)
    key = 'remote.up.uploadpack'
    for value in ('./first', '', './last'):
        r.setup('config', '--add', key, value)
    marker = r.root/'selected'
    yield step('ls-remote', '--get-url', 'up')
    yield step('ls-remote', '.')
    assert not marker.exists()
    yield step('ls-remote', 'up')
    yield step('fetch', '-q', '--no-auto-maintenance', 'up')
    yield step('ls-remote', '--upload-pack=./override', 'up')
    yield step('fetch', '-q', '--upload-pack=./override', '--no-auto-maintenance', 'up')
    assert marker.read_bytes() == b'first\nfirst\noverride\noverride\n'
    r.setup('config', '--unset-all', key)
    r.setup('config', key, './first')
    yield step('-c', key+'=./last', 'ls-remote', 'up')
    assert marker.read_bytes().endswith(b'override\nfirst\n')
    r.setup('config', '--add', key, './last')
    yield step('fetch', '-q', '--all', '--jobs=1', '--no-auto-maintenance')
    r.setup('remote', 'add', 'other', '.')
    yield step('fetch', '-q', '--all', '--jobs=1', '--no-auto-maintenance')
    assert marker.read_bytes().endswith(b'override\nfirst\nfirst\nfirst\n')


def upload_missing(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    receipt = r.write('.git/FETCH_HEAD', b'original\n')
    for key in ('remote.other.uploadpack', 'remote.other.receivepack'):
        yield step('-c', key, 'ls-remote', '--upload-pack=./gate', 'up')
        yield step('-c', key, 'fetch', '--upload-pack=./gate', 'up')
    with (r.root/'.git/config').open('ab') as f:
        f.write(b'[remote "up"]\n uploadpack = ./gate\n uploadpack\n uploadpack = ./gate\n')
    yield step('ls-remote', '--get-url', 'up')
    yield step('ls-remote', '--upload-pack=./gate', '.')
    yield step('fetch', '--upload-pack=./gate', 'up')
    assert not (r.root/'called').exists() and receipt.read_bytes() == b'original\n'


def transport_missing(r):
    seed(r)
    for name in ('up', 'second'):
        r.setup('remote', 'add', name, '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    receipt = r.write('.git/FETCH_HEAD', b'original\n')
    for field in ('serveroption', 'negotiationinclude', 'negotiationrestrict'):
        key = 'remote.other.'+field
        yield step('-c', key, 'ls-remote', '--get-url', 'up')
        yield step('-c', key, 'ls-remote', '--upload-pack=./gate', '--server-option=x', 'up')
        yield step('-c', key, 'fetch', '--all', '--jobs=1', '--no-auto-maintenance')
        assert not (r.root/'called').exists() and receipt.read_bytes() == b'original\n'
    with (r.root/'.git/config').open('ab') as f:
        f.write(b'[remote "up"]\n serverOption = first\n serverOption\n serverOption = last\n')
    yield step('fetch', '--upload-pack=./gate', 'up')
    yield step('ls-remote', '--get-url', 'up')
    assert not (r.root/'called').exists() and receipt.read_bytes() == b'original\n'


def upload_lazy(r):
    client, ids, dot = promisor_without_default(r)
    for name in ('first', 'last'):
        helper = r.base/name
        helper.write_text('#!/bin/sh\necho '+name+' >> ../selected\nexec git upload-pack "$@"\n')
        helper.chmod(0o755)
        r.setup(*client, 'config', '--add', 'remote.origin.uploadpack', '../'+name)
    receipt = (dot/'FETCH_HEAD').read_bytes()
    yield step(*client, 'cat-file', '-p', ids[0])
    assert (r.base/'selected').read_bytes() == b'first\n'
    assert (dot/'FETCH_HEAD').read_bytes() == receipt


def listing_storage(r):
    seed(r)
    for i in range(4):
        data = b'common line\n'*100 + bytes([i])
        r.setup('tag', 'blob'+str(i), r.setup('hash-object', '-w', '--stdin', data=data).strip())
    r.setup('-c', 'pack.threads=1', 'repack', '-ad')
    bases = r.setup('for-each-ref', '--format=%(deltabase)', 'refs/tags').splitlines()
    assert len(set(bases)) > 1
    r.setup('clone', '-q', '--shared', '.', '../shared')
    for key in ('deltabase', '-v:deltabase', 'objectsize:disk', '-objectsize'):
        yield step('-C', '../shared', 'ls-remote', '--sort=-refname', '--sort='+key, '--tags', '../repo')


def listing_missing(r):
    seed(r)
    for name in ('a', 'b', 'c'):
        r.setup('tag', name, r.setup('hash-object', '-w', '--stdin', data=name.encode()).strip())
    for algo in (r.algo, 'sha256' if r.algo == 'sha1' else 'sha1'):
        client = '../'+algo
        r.setup('init', '-q', '--object-format='+algo, client)
        cmd = ('-C', client, 'ls-remote', '--show-object-format', '--exit-code')
        for patterns in [(), ('main',), ('absent',), ('a', 'b', 'c')]:
            yield step(*cmd, '--sort=objecttype', '--sort=refname', '../repo', *patterns)
        for key in ('objectsize', 'objectsize:disk', 'deltabase'):
            yield step(*cmd, '--sort='+key, '../repo')
        assert not r.setup('-C', client, 'cat-file', '--batch-all-objects', '--batch-check')
    client = '../'+r.algo
    r.setup('-C', client, 'remote', 'add', 'origin', '../repo')
    r.setup('-C', client, 'config', 'remote.origin.promisor', 'true')
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    # The first pair is b,c. Both are local, but a is missing at the final merge.
    for data in (b'b', b'c'):
        r.setup('-C', client, 'hash-object', '-w', '--stdin', data=data)
    before = r.setup('-C', client, 'cat-file', '--batch-all-objects', '--batch-check')
    yield step('-C', client, 'ls-remote', '--tags', '--sort=raw:size', 'origin')
    assert r.setup('-C', client, 'cat-file', '--batch-all-objects', '--batch-check') == before


def listing_metadata_errors(r):
    seed(r)
    for key in ('objectsize:short', 'objecttype:strip=1', 'deltabase:short', 'raw:disk'):
        yield step('ls-remote', '--show-object-format', '--sort='+key, '.')
    yield step('ls-remote', '--sort=objectsize:bad', '--no-sort', '.')
    yield step('ls-remote', '--sort=deltabase:bad', '--get-url', '.')


def listing_short_names(r):
    seed(r)
    for name in ('a', 'g', 'v10', 'v2'):
        r.setup('branch', name)
    r.setup('tag', 'a')
    r.setup('tag', '-am', 'tag', 'b')
    r.setup('symbolic-ref', 'refs/heads/alias', 'refs/heads/a')
    r.setup('symbolic-ref', 'refs/heads/other', 'refs/heads/g')
    r.setup('update-ref', 'refs/remotes/g/HEAD', 'HEAD')
    r.setup('update-ref', 'refs/tags/heads/a', 'HEAD')
    r.setup('pack-refs', '--all')
    r.setup('init', '-q', '--object-format='+r.algo, '../empty')
    for key in ('refname:short', '-v:refname:short', 'symref:short'):
        args = ('ls-remote', '--symref', '--sort='+key)
        yield step(*args, '.')
        yield step('-c', 'core.warnAmbiguousRefs=false', *args, '.')
        yield step('-C', '../empty', *args, '../repo')
    yield step('ls-remote', '--branches', '--sort=refname:short', '.')


def listing_tracking(r, field, mode):
    seed(r)
    for branch in ('alpha', 'beta', 'gone', 'side', 'topic/v2', 'topic/v10'):
        r.setup('branch', branch)
    r.setup('commit', '--allow-empty', '-qm', 'ahead')
    r.setup('branch', 'same')
    r.setup('tag', 'light')
    r.setup('clone', '-q', '--bare', '.', '../source')
    r.setup('-C', '../source', 'remote', 'set-url', 'origin', '../repo')
    for remote in ('one', 'two'):
        r.setup('remote', 'add', remote, '../source')
        r.setup('config', 'remote.'+remote+'.push', 'refs/heads/*:refs/heads/out/*')
    for branch, remote, merge in [('main', 'one', 'a'), ('alpha', 'two', 'z'), ('beta', '.', 'main'),
                                  ('same', 'two', 'a'), ('gone', 'one', 'absent'), ('side', 'one', 'other'),
                                  ('topic/v2', 'two', 'v2'), ('topic/v10', 'two', 'v10')]:
        r.setup('config', 'branch.'+branch+'.remote', remote)
        r.setup('config', 'branch.'+branch+'.merge', 'refs/heads/'+merge)
    r.setup('config', 'branch.same.pushRemote', 'one')
    diverged = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD^', '-m', 'other').decode().strip()
    r.setup('branch', '-f', 'side', 'HEAD')
    for name, target in [('one/a', 'HEAD^'), ('two/z', 'HEAD'), ('two/a', 'HEAD'), ('one/other', diverged),
                         ('one/out/main', 'HEAD^'), ('two/out/alpha', 'HEAD'), ('one/out/same', 'HEAD'),
                         ('one/out/side', diverged)]:
        r.setup('update-ref', 'refs/remotes/'+name, target)
    r.setup('tag', 'one/a')
    r.setup('tag', 'one/out/main')
    r.setup('pack-refs', '--all')
    if mode == 'names':
        keys = ['', ':short', ':strip=2', ':lstrip=-1', ':rstrip=1', ':remotename', ':remoteref']
        yield step('ls-remote', '--sort=-refname', '--sort=-v:'+field+':short', 'one')
        yield step('-c', 'core.warnAmbiguousRefs=false', 'ls-remote', '--sort='+field+':short', 'one')
        if field == 'upstream':
            yield step('ls-remote', '--sort=-refname', '--sort=*upstream:short', 'one')
    else:
        # The remote tip is absent locally. Tracking compares two local refs.
        unknown = r.setup('-C', '../source', 'commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'remote').strip()
        r.setup('-C', '../source', 'update-ref', 'refs/heads/main', unknown.decode())
        r.setup('branch', '-D', 'alpha')
        keys = [':track', ':trackshort', ':track,nobracket', ':nobracket,track', ':track,trackshort']
        yield step('ls-remote', '--sort='+field+':short', '--sort='+field+':trackshort', '--sort='+field+':track', 'one')
    for modifier in keys:
        yield step('ls-remote', '--sort=-refname', '--sort='+field+modifier, 'one')
    if mode != 'names':
        assert r.call(r.git, ['--no-lazy-fetch', 'cat-file', '-e', unknown.decode()])[0] != 0


def listing_push_policy(r):
    seed(r)
    r.setup('branch', 'other')
    r.setup('branch', 'implicit')
    r.setup('remote', 'add', 'publish', '.')
    r.setup('config', 'branch.main.remote', 'publish')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('config', 'branch.other.remote', 'publish')
    r.setup('config', 'branch.other.merge', 'refs/heads/main')
    args = ('ls-remote', '--sort=-refname', '--sort=push')
    for mode in ('current', 'nothing', 'upstream'):
        yield step('-c', 'push.default='+mode, *args, 'publish')
    yield step('-c', 'remote.publish.mirror=true', *args, 'publish')
    r.setup('config', 'remote.publish.push', 'refs/heads/*:refs/heads/topic/*')
    for source in ('publish', '.'):
        yield step(*args, source)
        yield step('ls-remote', '--sort=-refname', '--sort=push:remoteref', source)
    r.setup('remote', 'add', 'alternate', '.')
    yield step('-c', 'remote.pushDefault=alternate', *args, 'publish')


def listing_tracking_errors(r):
    seed(r)
    for key in ('upstream:bad', 'push:short,track', 'upstream:track,short', '*upstream:bad',
                'push:rstrip=x', 'upstream:strip=2x', '-v:push:track,', 'push:nobracket', 'upstream:'):
        yield step('ls-remote', '--sort='+key, '.')


def listing_local_head(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('tag', 'v1')
    r.setup('clone', '-q', '--no-local', '.', '../peer')
    r.setup('-C', '../peer', 'switch', '-qc', 'side')
    r.setup('pack-refs', '--all')
    for key in ('HEAD', '-HEAD', '-flag', 'worktreepath', 'HEAD:bad'):
        yield step('ls-remote', '--sort=-refname', '--sort='+key, '../peer')
    r.setup('switch', '--detach', '-q')
    yield step('ls-remote', '--sort=HEAD', '../peer')
    r.setup('switch', '--orphan', 'unborn')
    r.setup('-C', '../peer', 'branch', 'unborn')
    yield step('ls-remote', '--sort=-HEAD', '../peer')


def listing_short_ids(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip()
    # The server advertises two unknown IDs with a common prefix. Only local
    # object names can force an extension beyond the requested minimum.
    def advertise(n):
        lo = oid[:n]+b'0'*(len(oid)-n)
        hi = oid[:n]+b'f'*(len(oid)-n)
        lines = [hi+b' refs/tags/a\0object-format='+r.algo.encode(), lo+b' refs/tags/z']
        r.write('input', b''.join(b'%04x'%(len(line)+5)+line+b'\n' for line in lines)+b'0000')
    advertise(5)
    r.write('send', b'#!/bin/sh\ncat ../repo/input\ncat\n').chmod(0o755)
    r.setup('init', '-q', '--object-format='+r.algo, '../empty')
    for cwd in ('.', '../empty'):
        args = ('-C', cwd, 'ls-remote', '--upload-pack=../repo/send')
        for key in ('objectname:short=1', 'objectname:short=+5', '-objectname:short=6',
                    'objectname:short=100', 'v:objectname:short=4'):
            yield step(*args, '--sort='+key, '.')
        yield step(*args, '--sort=objectname:short=8', '--sort=objectname:short=4', '.')
        for width in ('4', 'auto', 'false'):
            yield step('-c', 'core.abbrev='+width, *args, '--sort=objectname:short', '.')
    assert not list((r.base/'empty/.git/objects/pack').glob('*.pack'))
    r.setup('repack', '-adq')
    yield step('ls-remote', '--sort=objectname:short=4', '--upload-pack=./send', '.')
    other = 'sha1' if r.algo == 'sha256' else 'sha256'
    r.setup('init', '-q', '--object-format='+other, '../other')
    args = ('-C', '../other', 'ls-remote', '--upload-pack=../repo/send')
    yield step(*args, '--sort=objectname:short=4', '.')
    yield step(*args, '--sort=objectname:short', '.')
    advertise(7)
    yield step('-c', 'core.abbrev=false', *args, '--sort=objectname:short', '.')
    yield step(*args, '--sort=objectname:short=2147483648', '.')


def listing_versions(r):
    seed(r)
    for name in ('v1', 'v1-pre', 'v1-rc2', 'v1-rc10', 'v1-r', 'v1-post', 'v2', 'v10', 'v01', 'v001'):
        r.setup('tag', name)
    args = ('ls-remote', '--sort=version:refname', '--tags', '.')
    yield step('-c', 'versionsort.prereleaseSuffix=-rc', *args)
    yield step('-c', 'versionsort.suffix', *args)
    for value in ('-pre', '-rc', '', '-post', '-r'):
        r.setup('config', '--add', 'versionsort.suffix', value)
    yield step(*args)
    yield step('-c', 'versionsort.prereleaseSuffix=-post', 'ls-remote', '--sort=-v:refname', '--tags', '.')
    yield step('-c', 'versionsort.prereleaseSuffix=-post', *args, 'v2')


def listing_sort_errors(r):
    seed(r)
    yield step('ls-remote')
    yield step('ls-remote', '--get-url')
    r.setup('remote', 'add', 'source', '.')
    for key in ('unknown', '', '*', ':bad', 'v:bad:arg', 'refname:bad', 'symref:wrong', 'objectname:bad',
                'objectname:short=0', 'objectname:short=oops', 'refname:strip=NaN',
                'refname:lstrip=2147483648', 'symref:rstrip='):
        yield step('ls-remote', '--show-object-format', '--sort='+key, '--sort=refname')


def legacy_listing(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').strip()
    caps = b'symref=HEAD:refs/heads/main symref=refs/remotes/up/HEAD:refs/remotes/up/main object-format='+r.algo.encode()
    lines = [oid+b' HEAD\0'+caps, oid+b' refs/heads/main', oid+b' refs/remotes/up/HEAD', oid+b' refs/remotes/up/main']
    r.write('input', b''.join(b'%04x'%(len(line)+5)+line+b'\n' for line in lines)+b'0000')
    r.write('send', b'#!/bin/sh\ncat input\ncat\n').chmod(0o755)
    yield step('ls-remote', '--symref', '--upload-pack=./send', '.')
    r.write('input', b'0000')
    yield step('ls-remote', '--exit-code', '--upload-pack=./send', '.')
    r.env['GIT_CEILING_DIRECTORIES'] = str(r.base.parent)
    for key in ('authordate', '-*taggerdate:iso', 'objectsize:disk', 'v:authorname', 'objectname', 'subject'):
        yield step('-C', '..', 'ls-remote', '--sort='+key, 'repo')


def ssh_script(r):
    script = r.write('../ssh', b'''#!/bin/sh
if test "$1" = -o; then shift 2; fi
test "$1" = fixture || exit 1
if test -n "$REQUEST_LOG"; then echo request >>"$REQUEST_LOG"; fi
exec sh -c "$2"
''')
    script.chmod(0o755)
    r.env.update(GIT_SSH='../ssh', GIT_SSH_VARIANT='ssh')


def ssh_listing(r):
    seed(r)
    ssh_script(r)
    yield step('ls-remote', '--symref', 'fixture:.')
    r.env['GIT_SSH_VARIANT'] = 'simple'
    yield step('ls-remote', '--heads', 'fixture:.')


def urls(r):
    r.setup('remote', 'add', 'z', 'alias:project')
    r.setup('remote', 'add', 'a.b', 'alias:sub/repo')
    r.setup('config', 'url.local/.insteadOf', 'alias:')
    r.setup('config', 'url.best/.insteadOf', 'alias:sub/')
    r.setup('config', 'url.write/.pushInsteadOf', 'alias:')
    r.setup('config', '--add', 'remote.z.url', 'other:repo')
    r.setup('config', 'branch.main.remote', 'a.b')
    yield step('remote')
    yield step('remote', '-v')
    yield step('remote', 'get-url', '--all', 'z')
    yield step('remote', 'get-url', '--push', '--all', 'a.b')
    yield step('remote', 'get-url', 'missing')
    yield step('ls-remote', '--get-url')
    yield step('ls-remote', '--get-url', 'alias:sub/elsewhere')
    r.setup('config', 'remote.z.pushurl', 'alias:sub/publish')
    yield step('remote', 'get-url', '--push', 'z')


def remote_url_scope(r, mode):
    name = 'foo.bar'
    opts = ['-c', 'url.read/.insteadOf=seed:']
    if mode == 'global':
        path = r.write('defaults', b'[remote "foo.bar"]\nurl = seed:a\nurl = seed:b\n')
        r.env['GIT_CONFIG_GLOBAL'] = str(path)
    elif mode == 'legacy':
        r.write('.git/remotes/'+name, b'URL: seed:c\n')
    else:
        opts += ['-c', 'remote.foo.bar.url=seed:a', '-c', 'remote.foo.bar.url=seed:b']
    if mode == 'local':
        r.setup('config', 'remote.foo.bar.url', 'seed:c')
    elif mode == 'worktree':
        r.setup('config', 'extensions.worktreeConfig', 'true')
        r.setup('config', '--worktree', 'remote.foo.bar.prune', 'true')
    elif mode == 'other':
        r.setup('config', 'remote.foo.bar.extra.url', 'seed:c')
    elif mode == 'push':
        opts += ['-c', 'remote.foo.bar.pushurl=seed:write']
    yield step(*opts, 'remote')
    yield step(*opts, 'ls-remote', '--get-url', name)
    yield step(*opts, 'remote', 'get-url', name)
    yield step(*opts, 'remote', 'get-url', '--all', name)
    yield step(*opts, 'remote', 'get-url', '--push', '--all', name)


def remote_mirror(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '--bare', '-q', '-b', 'other', '--object-format='+r.algo,
            '--ref-format='+refs, '../mirror/.git')
    yield step('-C', '../mirror/.git', 'remote', 'add', '--mirror', '-f', 'origin', '../../repo')
    assert r.setup('-C', '../mirror/.git', 'symbolic-ref', 'HEAD').strip() == b'refs/heads/main'
    yield step('remote', 'add', '--mirror=fetch', '-t', 'heads/main', 'incoming', '.')
    yield step('remote', 'add', '--mirror=push', 'outgoing', '.')


def remote_unborn(r):
    seed(r)
    r.setup('remote', 'add', 'unborn', '.')
    r.setup('symbolic-ref', 'refs/remotes/unborn/HEAD', 'refs/remotes/unborn/nonexistent')
    yield step('remote', 'rename', 'unborn', 'renamed')
    assert r.setup('symbolic-ref', 'refs/remotes/renamed/HEAD') == b'refs/remotes/renamed/nonexistent\n'
    r.setup('update-ref', 'refs/remotes/renamed/nonexistent', 'HEAD')


def remote_names(r):
    seed(r)
    for command in ('add nick url', 'rename old new', 'remove old', 'get-url old', 'set-url old new oldurl'):
        yield step('remote', *command.split(), 'extra')
    yield step('remote', 'add', 'invalid...name', '.')
    yield step('remote', 'add', 'outer', '.')
    yield step('remote', 'rename', 'outer', 'invalid...name')
    yield step('remote', 'add', 'outer/inner', '.')
    yield step('-c', 'remote.target.prune=true', 'remote', 'rename', 'outer', 'target')
    yield step('remote', 'add', 'outer/inner', '.')
    yield step('remote', 'add', 'outer', '.')


def follow_head(r, staged=False):
    seed(r)
    r.setup('branch', 'old')
    r.setup('remote', 'add', 'up', '.')
    r.setup('fetch', '-q', 'up')
    if staged:
        (r.root/'.git/modules').mkdir(exist_ok=True)
    name = 'refs/remotes/up/HEAD'
    r.setup('symbolic-ref', name, 'refs/remotes/up/old')
    r.setup('config', 'remote.up.followRemoteHEAD', 'warn')
    for options in [(), ('--quiet',), ('--porcelain',), ('--dry-run',)]:
        yield step('fetch', *options, 'up')
        assert r.setup('symbolic-ref', name) == b'refs/remotes/up/old\n'
    for setting in ('warn-if-not-main', 'warn-if-not-other', 'create', 'never'):
        yield step('-c', 'remote.up.followRemoteHEAD='+setting, 'fetch', 'up')
        assert r.setup('symbolic-ref', name) == b'refs/remotes/up/old\n'
    yield step('-c', 'remote.up.followRemoteHEAD=always', 'fetch', '--atomic', 'up')
    assert r.setup('symbolic-ref', name) == b'refs/remotes/up/main\n'
    yield step('fetch', 'up')
    r.setup('update-ref', '--no-deref', name, 'HEAD')
    yield step('fetch', 'up')
    assert r.call(r.git, ('symbolic-ref', '-q', name))[0] == 1
    yield step('-c', 'remote.up.followRemoteHEAD=always', 'fetch', 'up')
    assert r.setup('symbolic-ref', name) == b'refs/remotes/up/main\n'
    for flags in [(), ('--atomic',)]:
        r.setup('update-ref', '--no-deref', name, 'HEAD')
        yield step('-c', 'remote.up.followRemoteHEAD=always', 'fetch', '--prune', *flags, 'up')
        assert r.setup('symbolic-ref', name) == b'refs/remotes/up/main\n'


def follow_locked(r):
    seed(r)
    r.setup('branch', 'old')
    r.setup('remote', 'add', 'up', '.')
    r.setup('fetch', '-q', 'up')
    r.setup('config', 'remote.up.followRemoteHEAD', 'always')
    files = r.setup('rev-parse', '--show-ref-format').strip() == b'files'
    name = 'refs/remotes/up/HEAD'
    for flags in [(), ('-q',), ('--atomic',)]:
        r.setup('symbolic-ref', name, 'refs/remotes/up/old')
        lock = r.write('.git/'+name+'.lock', b'peer')
        yield step('fetch', *flags, 'up')
        assert lock.read_bytes() == b'peer'
        assert r.setup('symbolic-ref', name).strip() == (b'refs/remotes/up/old' if files else b'refs/remotes/up/main')
        lock.unlink()
        (r.root/'.git/modules').mkdir(exist_ok=True)
    yield step('fetch', '-q', 'up')
    assert r.setup('symbolic-ref', name).strip() == b'refs/remotes/up/main'


def follow_advice(r):
    seed(r)
    r.setup('branch', 'old')
    r.setup('remote', 'add', 'up', '.')
    r.setup('fetch', '-q', 'up')
    name = 'refs/remotes/up/HEAD'
    r.setup('config', 'fetch.followRemoteHEAD', 'warn')
    r.setup('symbolic-ref', name, 'refs/heads/old')
    yield step('fetch', 'up')
    r.setup('symbolic-ref', name, 'refs/remotes/up/old')
    for value in ('true', 'false'):
        yield step('-c', 'advice.fetchRemoteHEADWarn='+value, 'fetch', 'up')
    r.env['GIT_ADVICE'] = '0'
    yield step('fetch', 'up')
    assert r.setup('symbolic-ref', name) == b'refs/remotes/up/old\n'


def follow_defaults(r):
    seed(r)
    r.setup('branch', 'old')
    r.setup('remote', 'add', 'up', '.')
    name = 'refs/remotes/up/HEAD'
    yield step('-c', 'fetch.followRemoteHEAD=unknown', 'fetch', 'up')
    assert r.setup('symbolic-ref', name) == b'refs/remotes/up/main\n'
    r.setup('symbolic-ref', name, 'refs/remotes/up/old')
    yield step('-c', 'fetch.followRemoteHEAD=warn-if-not-other', 'fetch', 'up')
    yield step('-c', 'fetch.followRemoteHEAD=always', '-c', 'remote.up.followRemoteHEAD=unknown', 'fetch', 'up')
    assert r.setup('symbolic-ref', name) == b'refs/remotes/up/main\n'
    r.setup('config', 'remote.up.followRemoteHEAD', 'never')
    r.setup('symbolic-ref', '--delete', name)
    yield step('-c', 'remote.up.followRemoteHEAD=invalid', '-c', 'fetch.followRemoteHEAD=always', 'fetch', 'up')
    assert not r.setup('for-each-ref', name)
    yield step('-c', 'fetch.followRemoteHEAD=unknown', 'fetch', 'up', 'main')


def follow_submodule(r):
    seed(r)
    fmt = r.setup('rev-parse', '--show-ref-format').strip().decode()
    r.env.update(GIT_DEFAULT_REF_FORMAT=fmt, GIT_DEFAULT_HASH=r.algo)
    r.setup('init', '-q', '-b', 'main', 'source')
    r.setup('-C', 'source', 'commit', '-qm', 'base', '--allow-empty')
    permit = ('-c', 'protocol.file.allow=always', '-c', 'maintenance.auto=false')
    r.setup('config', 'remote.origin.url', str(r.root))
    r.setup(*permit, 'submodule', 'add', './source', 'child')
    r.setup('commit', '-qm', 'child')
    r.setup('-C', 'child', 'config', 'remote.origin.followRemoteHEAD', 'always')
    r.setup('-C', 'source', 'switch', '-qc', 'next')
    r.setup('-C', 'source', 'commit', '-qm', 'new default', '--allow-empty')
    yield step(*permit, 'submodule', 'update', '--remote', 'child')
    assert r.setup('-C', 'child', 'symbolic-ref', 'refs/remotes/origin/HEAD') == b'refs/remotes/origin/next\n'
    assert r.setup('-C', 'child', 'rev-parse', 'HEAD') == r.setup('-C', 'source', 'rev-parse', 'next')


def discover_remote_head(r):
    seed(r)
    r.setup('clone', '-q', '--bare', '.', '../up')
    up = ['-C', '../up']
    r.setup(*up, 'config', 'remote.origin.url', '../repo')
    r.setup('remote', 'add', 'up', '../up')
    r.setup('fetch', '-q', 'up')
    # A stale tracking ref is not evidence for the unborn upstream branch.
    r.setup('update-ref', 'refs/remotes/up/ghost', 'HEAD')
    r.setup(*up, 'symbolic-ref', 'HEAD', 'refs/heads/ghost')
    yield step('remote', 'show', 'up')
    yield step('remote', 'set-head', 'up', '--auto')
    yield step('-c', 'remote.up.followRemoteHEAD=always', 'fetch', '-q', 'up')
    assert r.setup('symbolic-ref', 'refs/remotes/up/HEAD') == b'refs/remotes/up/main\n'
    r.setup(*up, 'update-ref', '--no-deref', 'HEAD', 'main')
    r.setup('symbolic-ref', 'refs/remotes/up/HEAD', 'refs/remotes/up/ghost')
    yield step('remote', 'show', 'up')
    yield step('-c', 'remote.up.followRemoteHEAD=always', 'fetch', '-q', 'up')
    assert r.setup('symbolic-ref', 'refs/remotes/up/HEAD') == b'refs/remotes/up/main\n'
    r.setup(*up, 'branch', 'second', 'main')
    yield step('remote', 'show', 'up')
    yield step('remote', 'set-head', 'up', '--auto')
    yield step('-c', 'remote.up.followRemoteHEAD=always', 'fetch', '-q', 'up')
    assert r.setup('symbolic-ref', 'refs/remotes/up/HEAD') == b'refs/remotes/up/main\n'
    r.setup(*up, 'symbolic-ref', 'HEAD', 'refs/heads/second')
    yield step('remote', 'show', 'up')
    yield step('remote', 'set-head', 'up', '--auto')
    assert r.setup('symbolic-ref', 'refs/remotes/up/HEAD') == b'refs/remotes/up/second\n'


def set_remote_head(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('remote', 'add', 'peer', '.')
    r.setup('fetch', 'peer')
    yield step('remote', 'set-head', '--delete', 'peer')
    yield step('remote', 'set-head', 'peer', '-a')
    yield step('remote', 'set-head', '--auto', 'peer')
    r.setup('config', 'remote.peer.followRemoteHEAD', 'always')
    yield step('remote', 'set-head', 'peer', 'side')
    assert r.setup('config', 'remote.peer.followRemoteHEAD').strip() == b'warn'
    yield step('remote', 'set-head', '--auto', 'peer')
    r.setup('symbolic-ref', 'refs/remotes/peer/HEAD', 'refs/heads/main')
    yield step('remote', 'set-head', '--auto', 'peer')
    r.setup('update-ref', '--no-deref', 'refs/remotes/peer/HEAD', 'HEAD')
    yield step('remote', 'set-head', '--auto', 'peer')
    yield step('remote', 'set-head', 'peer', 'missing')


def rename_progress(r):
    seed(r)
    r.setup('remote', 'add', 'parent', '.')
    r.setup('update-ref', 'refs/remotes/parent/child', 'HEAD')
    r.setup('config', 'branch.main.pushRemote', 'parent')
    yield step('-c', 'remote.pushDefault=parent', 'remote', 'rename', '--progress', 'parent', 'other')
    yield step('remote', 'rename', '--no-progress', 'other', 'parent')
    yield step('remote', 'rename', 'parent', 'parent/child')
    assert r.setup('rev-parse', '--verify', 'refs/remotes/parent/child') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('for-each-ref', 'refs/remotes/parent/child/child')


def remote_remove_mirror(r):
    seed(r)
    r.setup('branch', 'local')
    r.setup('tag', 'keep')
    r.setup('remote', 'add', '--mirror=fetch', 'mirror', '.')
    r.setup('remote', 'add', 'peer', '.')
    for name in ('peer/shared', 'mirror/only', 'unclaimed/only'):
        r.setup('update-ref', 'refs/remotes/'+name, 'HEAD')
    yield step('remote', 'remove', 'mirror')
    yield step('for-each-ref', '--format=%(refname)')


def remote_prune_mirror(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../mirror')
    r.setup('-C', '../mirror', 'remote', 'add', '--mirror=fetch', 'origin', '../repo')
    r.setup('-C', '../mirror', 'fetch', '-q', 'origin')
    for name in ('heads/stale', 'tags/stale', 'custom/stale'):
        r.setup('-C', '../mirror', 'update-ref', 'refs/'+name, 'refs/heads/main')
    yield step('-C', '../mirror', 'remote', 'prune', '--dry-run', 'origin')
    yield step('-C', '../mirror', 'remote', 'prune', 'origin')
    yield step('-C', '../mirror', 'for-each-ref', '--format=%(refname)')


def remote_push_ties(r):
    seed(r)
    r.setup('remote', 'add', 'peer', '.')
    for spec in ('main:z', '+main:a', 'main:middle'):
        r.setup('config', '--add', 'remote.peer.push', spec)
    yield step('remote', 'show', '-n', 'peer')
    yield step('remote', 'show', 'peer')


def remote_push_rows(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('remote', 'add', 'peer', '.')
    for spec in ('+refs/heads/*:refs/heads/new/*', ':refs/heads/side', 'main:other'):
        r.setup('config', '--add', 'remote.peer.push', spec)
    yield step('remote', 'show', 'peer')
    yield step('remote', 'show', '-n', 'peer')
    r.setup('config', 'remote.peer.mirror', 'true')
    yield step('remote', 'show', 'peer')


def remote_query(r):
    seed(r)
    r.setup('remote', 'add', 'peer', '.')
    r.setup('fetch', '-q', 'peer')
    r.setup('update-ref', 'refs/remotes/peer/obsolete', 'HEAD')
    yield step('remote', 'show', 'peer')
    r.setup('symbolic-ref', 'refs/remotes/peer/HEAD', 'refs/remotes/peer/obsolete')
    yield step('remote', 'prune', '--dry-run', 'peer')
    yield step('remote', 'prune', 'peer')
    r.setup('symbolic-ref', '-d', 'refs/remotes/peer/HEAD')
    r.setup('config', '--add', 'remote.peer.fetch', 'refs/heads/main:refs/heads/upstream')
    r.setup('update-ref', 'refs/heads/upstream', 'HEAD')
    yield step('remote', 'show', '-n', 'peer')
    r.setup('remote', 'add', 'shared', '.')
    r.setup('config', '--add', 'remote.shared.fetch', '+refs/heads/main:refs/remotes/peer/main')
    yield step('remote', 'rename', 'peer', 'other')
    yield step('config', '--get-all', 'remote.shared.fetch')
    yield step('config', '--get-all', 'remote.other.fetch')
    yield step('remote', 'add', '-f', '--no-no-tags', 'invalid', '.')
    yield step('remote', 'other')


def set_branches(r):
    r.setup('remote', 'add', 'peer', '.')
    yield step('remote', 'set-branches', 'peer', 'main', 'topic/*')
    yield step('remote', 'set-branches', 'peer', '--add', 'next')
    yield step('config', '--get-all', 'remote.peer.fetch')
    r.setup('config', 'remote.peer.mirror', 'true')
    yield step('remote', 'set-branches', 'peer', 'heads/main')
    yield step('config', '--get-all', 'remote.peer.fetch')
    yield step('remote', 'set-branches', 'missing', 'main')


def remote_track(r):
    seed(r)
    r.setup('branch', 'side')
    yield step('remote', 'add', '-t', 'main', '-t', 'side', '-m', 'main', 'peer', '.')
    yield step('remote', '-v')
    yield step('fetch', '--porcelain', 'peer')
    yield step('ls-remote', '--symref', '.')


def edit_remote(r):
    seed(r)
    yield step('remote', 'add', '--no-tags', 'up', '.')
    yield step('-c', 'remote.up.tagOpt', 'remote')
    yield step('remote', 'add', 'up', 'duplicate')
    yield step('remote', 'set-url', 'up', 'first')
    yield step('remote', 'set-url', '--add', 'up', 'second')
    yield step('remote', 'set-url', '--push', 'up', 'publish')
    yield step('remote', 'get-url', '--all', 'up')
    yield step('remote', 'set-url', '--delete', 'up', '^second$')
    yield step('remote', 'set-url', 'up', '.', 'first')
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('config', 'remote.pushDefault', 'up')
    r.setup('fetch', 'up')
    yield step('remote', 'rename', 'up', 'peer')
    yield step('remote', '-v')
    yield step('config', '--local', '--list')
    yield step('remote', 'remove', 'peer')
    yield step('config', '--local', '--list')
    yield step('remote', 'rm', 'missing')


def remote_order(r, veto=None):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
cat >/dev/null
printf '%s\\n' "$1" >>hook-log
cat .git/config >>hook-log
if test "$1" = prepared && test -f veto; then exit 1; fi
''').chmod(0o755)
    if veto:
        r.write('veto', b'')
    if veto != 'remove':
        yield step('remote', 'rename', 'origin', 'next')
    if veto != 'rename':
        yield step('remote', 'remove', 'origin' if veto else 'next')


def fetch_graph(r):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('remote', 'add', 'peer', '../source')
    graph = r.root/'.git/objects/info/commit-graphs/commit-graph-chain'
    for i in range(2):
        r.setup('-C', '../source', 'commit', '-q', '--allow-empty', '-m', 'source'+str(i))
        r.setup('commit', '-q', '--allow-empty', '-m', 'unrelated'+str(i))
        yield step('-c', 'fetch.writeCommitGraph=true', 'fetch', '--no-auto-gc', 'peer')
        assert graph.exists()
        r.setup('commit-graph', 'verify')
    layers = graph.read_bytes()
    yield step('fetch', '--write-commit-graph', '--no-auto-gc', 'peer')
    assert graph.read_bytes() == layers
    r.setup('fsck', '--full', '--strict')


def fetch_branch(r, ssh=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('-C', '../source', 'switch', '-qc', 'topic')
    r.write('../source/b', b'new object\n')
    r.setup('-C', '../source', 'add', 'b')
    r.setup('-C', '../source', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0', 'commit', '-qm', 'topic')
    if ssh:
        ssh_script(r)
    url = 'fixture:../source' if ssh else '../source'
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
printf '%s\\n' "$1" >>hook-log
cat >>hook-log
''').chmod(0o755)
    spec = 'refs/heads/topic:refs/remotes/up/topic'
    yield step('fetch', '--porcelain', url, spec)
    yield step('fetch', '--porcelain', '-v', url, spec)
    yield step('fetch', '--no-tags', '--porcelain', url, 'main')
    yield step('fetch', '--porcelain', '--no-write-fetch-head', url, 'main')
    yield step('fetch', '--dry-run', '--porcelain', url, 'topic:other')
    yield step('fetch', '--atomic', '--porcelain', url, 'topic:other')
    r.setup('fsck', '--full', '--strict')


def filtered(r, ssh=False):
    seed(r)
    r.write('a', b'changed\n')
    r.write('sub/b', b'new\n')
    r.setup('add', 'a', 'sub/b')
    r.setup('commit', '-qm', 'two blobs')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    if ssh:
        ssh_script(r)
    url = 'fixture:../repo' if ssh else '.'
    if ssh:
        r.env['REQUEST_LOG'] = str(r.base/'requests')
    for dest, flags in (('../partial', ['--no-checkout']), ('../filled', [])):
        yield step('clone', '-q', '--no-local', '--template=', '--ref-format='+refs,
                   '--filter=blob:none', *flags, url, dest)
        if ssh:
            # One initial pack per clone; the second clone requests both
            # checkout blobs together in one additional exchange.
            assert (r.base/'requests').read_text().splitlines() == ['request'] * (1 if flags else 3)
        r.setup('-C', dest, 'fsck', '--full', '--strict')
    r.setup('init', '-q', '-b', 'main', '--template=', '--ref-format='+refs,
            '--object-format='+r.algo, '../client')
    r.setup('-C', '../client', 'remote', 'add', 'origin', 'fixture:../repo' if ssh else '../repo')
    yield step('-C', '../client', 'fetch', '--porcelain', '--filter=blob:none', 'origin')
    r.setup('-C', '../client', 'fsck', '--full', '--strict')


def promisor_without_default(r):
    seed(r)
    r.write('second', b'another blob\n')
    r.setup('add', 'second')
    r.setup('commit', '-qm', 'two blobs')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    client = ('-C', '../client')
    r.setup('init', '-q', '-b', 'main', '--ref-format='+refs, '--object-format='+r.algo, '../client')
    r.setup(*client, 'remote', 'add', 'origin', '../repo')
    r.setup(*client, 'config', 'remote.origin.promisor', 'yes')
    r.setup(*client, 'fetch', '-q', '--filter=blob:none', 'origin')
    r.setup(*client, 'config', '--unset', 'remote.origin.partialclonefilter')
    ids = r.setup('rev-parse', 'HEAD:a', 'HEAD:second').decode().splitlines()
    for oid in ids:
        assert r.setup(*client, '--no-lazy-fetch', 'cat-file', '--batch-check', data=(oid+'\n').encode()).endswith(b' missing\n')
    return client, ids, r.base/'client/.git'


def lazy_default(r):
    client, ids, dot = promisor_without_default(r)
    key = 'remote.origin.partialclonefilter'
    receipt = (dot/'FETCH_HEAD').read_bytes()
    before = (dot/'config').read_bytes()
    yield step(*client, 'cat-file', '-p', 'origin/main')
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step(*client, 'cat-file', '-e', ids[0])
    del r.env['GIT_NO_LAZY_FETCH']
    assert (dot/'config').read_bytes() == before
    yield step(*client, 'cat-file', '-p', ids[0])
    assert r.setup(*client, 'config', '--get-all', key) == b'blob:none\n'
    r.setup(*client, 'config', '--unset', key)
    assert (dot/'config').read_bytes() == before
    yield step(*client, '-c', key+'=blob:limit=42', 'cat-file', '-p', ids[1])
    assert (dot/'config').read_bytes() == before
    assert (dot/'FETCH_HEAD').read_bytes() == receipt
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def lazy_pack_default(r):
    client, ids, dot = promisor_without_default(r)
    receipt = (dot/'FETCH_HEAD').read_bytes()
    # As in t5710, the server lacks one object larger than the outgoing
    # limit. It must hydrate it to check its size, with its own blob:none default.
    assert r.setup(*client, 'hash-object', '-w', '--stdin', data=b'another blob\n').strip().decode() == ids[1]
    yield step(*client, 'pack-objects', '--stdout', '--revs', '--compression=0',
               '--filter=blob:limit=1', data=b'origin/main\n')
    assert r.setup(*client, 'config', '--get-all', 'remote.origin.partialclonefilter') == b'blob:none\n'
    for oid in ids:
        r.setup(*client, '--no-lazy-fetch', 'cat-file', '-e', oid)
    assert (dot/'FETCH_HEAD').read_bytes() == receipt
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def lazy_filter_lock(r):
    client, ids, dot = promisor_without_default(r)
    before = (dot/'config').read_bytes()
    receipt = (dot/'FETCH_HEAD').read_bytes()
    lock = dot/'config.lock'
    lock.write_bytes(b'peer\n')
    # Exercise immediate lock failure directly on the fetch that reads the ID.
    # Keep the normal lock timeout for the parent/child lazy handoff.
    def unchanged():
        assert lock.read_bytes() == b'peer\n' and (dot/'config').read_bytes() == before
        assert (dot/'FETCH_HEAD').read_bytes() == receipt
        assert r.call(r.git, [*client, '--no-lazy-fetch', 'cat-file', '-e', ids[0]])[0] == 1
        assert r.setup(*client, '--no-lazy-fetch', 'cat-file', '--batch-check',
                       data=(ids[0]+'\n').encode()) == (ids[0]+' missing\n').encode()
    yield step(*client, '-c', 'core.configLockTimeout=0', '-c', 'fetch.negotiationAlgorithm=noop',
               'fetch', 'origin', '--no-tags', '--no-write-fetch-head', '--recurse-submodules=no',
               '--filter=blob:none', '--stdin', data=(ids[0]+'\n').encode())
    unchanged()
    yield step(*client, 'cat-file', '-p', ids[0])
    unchanged()
    lock.unlink()
    yield step(*client, 'cat-file', '-p', ids[0])
    assert r.setup(*client, 'config', '--get-all', 'remote.origin.partialclonefilter') == b'blob:none\n'
    assert not lock.exists() and (dot/'FETCH_HEAD').read_bytes() == receipt


def lazy_filter_race(r):
    client, ids, dot = promisor_without_default(r)
    helper = r.base/'upload'
    helper.write_text('''#!/bin/sh
set -e
git config remote.origin.partialclonefilter blob:limit=77
exec git upload-pack "$@"
''')
    helper.chmod(0o755)
    r.setup(*client, 'config', 'remote.origin.uploadpack', '../upload')
    receipt = (dot/'FETCH_HEAD').read_bytes()
    yield step(*client, 'cat-file', '-p', ids[0])
    assert r.setup(*client, 'config', '--get-all', 'remote.origin.partialclonefilter') == b'blob:limit=77\n'
    r.setup(*client, '--no-lazy-fetch', 'cat-file', '-e', ids[0])
    assert not (dot/'config.lock').exists() and (dot/'FETCH_HEAD').read_bytes() == receipt


def register_with_child(r):
    parent, child = recursive_options_repo(r)
    r.setup(*child, 'config', 'reftable.geometricFactor', '255')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.write('sub/file', b'child')
    r.setup('-C', 'sub', 'add', 'file')
    r.setup('-C', 'sub', 'commit', '-qm', 'next')
    r.write('new', b'parent')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'update')
    old = set(r.setup(*parent, 'rev-list', '--objects', '--no-object-names', 'HEAD').splitlines())
    incoming = set(r.setup('rev-parse', 'HEAD', 'HEAD:').splitlines())
    yield step(*parent, 'fetch', '--filter=blob:none', '--recurse-submodules=on-demand', 'origin', 'main')
    for client, source in ((parent, ()), (child, ('-C', 'sub'))):
        assert r.setup(*client, 'rev-parse', 'origin/main') == r.setup(*source, 'rev-parse', 'HEAD')
        r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')
    assert r.setup(*parent, 'config', 'remote.origin.partialclonefilter') == b'blob:none\n'
    assert r.call(r.git, [*child, 'config', 'remote.origin.promisor'])[0] == 1
    r.setup(*child, '--no-lazy-fetch', 'cat-file', '-e', 'origin/main:file')
    assert r.call(r.git, [*parent, '--no-lazy-fetch', 'cat-file', '-e', 'origin/main:new'])[0] != 0
    dot = r.base/'client/.git'
    groups = []
    for marker in (dot/'objects/pack').glob('*.promisor'):
        idx = marker.with_suffix('.idx')
        r.setup(*parent, 'verify-pack', str(idx))
        groups.append({line.split()[1] for line in r.setup(*parent, 'show-index', data=idx.read_bytes()).splitlines()})
    assert sorted(groups, key=len) == [incoming, old]
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))


def register_filter(r, mode, *, staged=True):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'false' if mode == 'ignored' else 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    r.write('dir/large', b'x'*2048)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'large')
    r.setup('tag', '-am', 'recent', 'recent')
    client = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    dot = r.base/'client/.git'
    if staged:
        (dot/'modules').mkdir()
    name = 'peer.a' if mode == 'dotted' else 'origin'
    r.setup(*client, 'remote', 'add', name, '../repo')
    if mode == 'literal':
        name = '../repo'
    key = 'remote.'+name+'.'
    if mode in ('existing', 'disabled'):
        r.setup(*client, 'config', key+'promisor', 'yes' if mode == 'existing' else 'false')
    if mode in ('noop', 'refetch'):
        r.setup(*client, 'fetch', '-q', name)
    if mode == 'legacy':
        r.setup(*client, 'config', 'protocol.version', '0')
    before = r.setup(*client, 'config', 'core.repositoryformatversion')
    args = ['--recurse-submodules=on-demand' if staged else '--no-recurse-submodules']
    if mode in ('atomic', 'refetch'):
        args.append('--'+mode)
    specs = ['blob:limit=1k'] if mode == 'limit' else ['blob:none']
    if mode == 'combine':
        specs.append('blob:limit=1k')
    args.extend('--filter='+spec for spec in specs)
    command = [*client, 'fetch', '--no-auto-maintenance', *args, name]
    packets = yield from fetch_packets(r, *command, *([] if mode == 'tag' else ['main']))
    expected = {'limit': b'blob:limit=1024', 'combine': b'combine:blob:none+blob:limit=1k'}.get(mode, b'blob:none')
    assert r.setup(*client, 'config', '--get-all', key+'partialclonefilter') == expected+b'\n'
    assert r.setup(*client, 'config', '--get-all', key+'promisor') == (b'yes\n' if mode == 'existing' else b'true\n')
    assert r.setup(*client, 'config', 'core.repositoryformatversion') == (before if mode == 'existing' else b'1\n')
    tip, small, large = r.setup('rev-parse', 'HEAD', 'HEAD:a', 'HEAD:dir/large').splitlines()
    assert (dot/'FETCH_HEAD').read_bytes().startswith(tip+b'\t')
    if mode != 'literal':
        assert r.setup(*client, 'rev-parse', name+'/main').strip() == tip
    if mode == 'tag':
        assert r.setup(*client, 'rev-parse', 'recent') == r.setup('rev-parse', 'recent')
    inventory = set(r.setup(*client, '--no-lazy-fetch', 'cat-file', '--batch-all-objects',
                            '--batch-check=%(objectname)').splitlines())
    full = mode in ('ignored', 'noop', 'refetch')
    assert tip in inventory and (large in inventory) == full and (small in inventory) == (full or mode == 'limit')
    markers = list(dot.rglob('*.promisor'))
    assert len(markers) == (0 if mode == 'noop' else 2 if mode == 'refetch' else 1)
    for marker in markers:
        assert marker.read_bytes() == b''
        r.setup(*client, 'verify-pack', str(marker.with_suffix('.idx')))
    if mode not in ('noop', 'ignored'):
        assert b'> filter '+expected in packets
    assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')
    if mode == 'first':
        config = (dot/'config').read_bytes()
        r.write('next', b'next\n')
        r.setup('add', 'next')
        r.setup('commit', '-qm', 'next')
        packets = yield from fetch_packets(r, *client, 'fetch', args[0], name, 'main')
        assert b'> filter blob:none' in packets and (dot/'config').read_bytes() == config
        missing = r.setup('rev-parse', 'HEAD:next').strip().decode()
        assert r.call(r.git, [*client, '--no-lazy-fetch', 'cat-file', '-e', missing])[0] != 0
        receipt = (dot/'FETCH_HEAD').read_bytes()
        yield step(*client, 'cat-file', '-p', missing)
        r.setup(*client, '--no-lazy-fetch', 'cat-file', '-e', missing)
        assert (dot/'config').read_bytes() == config and (dot/'FETCH_HEAD').read_bytes() == receipt


def existing_promisor(r):
    client, _, dot = promisor_without_default(r)
    key = 'remote.origin.partialclonefilter'
    before = (dot/'config').read_bytes()
    yield step(*client, 'fetch', '-q', '--no-filter', 'origin')
    assert (dot/'config').read_bytes() == before
    yield step(*client, 'fetch', '-q', '--filter=blob:limit=1k', 'origin')
    assert r.setup(*client, 'config', '--get-all', key) == b'blob:limit=1024\n'
    yield step(*client, 'fetch', '-q', '--no-filter', '--filter=blob:none', 'origin')
    assert r.setup(*client, 'config', '--get-all', key) == b'blob:limit=1024\n'
    r.setup(*client, 'config', '--unset', key)
    assert (dot/'config').read_bytes() == before


def backfill_promisors(r):
    client, ids, dot = promisor_without_default(r)
    receipt = (dot/'FETCH_HEAD').read_bytes()
    r.setup(*client, 'config', 'extensions.partialclone', 'origin')
    r.setup(*client, 'config', '--unset', 'remote.origin.promisor')
    r.setup(*client, 'remote', 'add', 'second', '../repo')
    r.setup(*client, 'config', 'remote.second.promisor', 'true')
    # The primary is tried last even though it was configured first.
    yield step(*client, 'backfill', 'origin/main', '--', 'a')
    assert r.setup(*client, 'config', 'remote.second.partialclonefilter') == b'blob:none\n'
    assert r.call(r.git, [*client, 'config', 'remote.origin.partialclonefilter'])[0] == 1
    r.setup(*client, '--no-lazy-fetch', 'cat-file', '-e', ids[0])
    assert r.call(r.git, [*client, '--no-lazy-fetch', 'cat-file', '-e', ids[1]])[0] != 0
    r.setup(*client, 'config', '--remove-section', 'remote.second')
    yield step(*client, 'backfill', 'origin/main')
    assert r.setup(*client, 'config', 'remote.origin.partialclonefilter') == b'blob:none\n'
    r.setup(*client, '--no-lazy-fetch', 'cat-file', '-e', ids[1])
    assert (dot/'FETCH_HEAD').read_bytes() == receipt
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def filter_promisor(r):
    seed(r)
    r.write('second', b'another blob\n')
    r.setup('add', 'second')
    r.setup('commit', '-qm', 'two files')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    client = ['-C', '../client']
    r.setup('init', '-q', '-b', 'main', '--ref-format='+refs, '--object-format='+r.algo, '../client')
    r.setup(*client, 'remote', 'add', 'origin', '../repo')
    r.setup(*client, 'config', 'remote.origin.partialCloneFilter', 'blob:none')
    config = r.base/'client/.git/config'
    before = config.read_bytes()
    yield step(*client, 'fetch', 'origin')
    ids = r.setup('rev-parse', 'HEAD:a', 'HEAD:second').splitlines()

    def missing():
        objects = r.setup(*client, 'rev-list', '--objects', '--missing=print', 'origin/main')
        return {line[1:] for line in objects.splitlines() if line.startswith(b'?')}

    assert missing() == set(ids) and config.read_bytes() == before
    receipt = (r.base/'client/.git/FETCH_HEAD').read_bytes()
    yield step(*client, '-c', 'remote.origin.promisor=false', 'cat-file', '-p', ids[0].decode())
    assert missing() == {ids[1]}
    yield step(*client, 'backfill', 'origin/main')
    assert not missing() and config.read_bytes() == before
    assert (r.base/'client/.git/FETCH_HEAD').read_bytes() == receipt
    r.setup(*client, 'fsck', '--full', '--strict')


def partial_upgrade(r):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-q', '--no-local', '--depth=1', '--ref-format=files', '.', '../upgrade')
    r.setup('-C', '../upgrade', 'remote', 'set-url', 'origin', '../repo')
    if r.algo == 'sha1':
        r.setup('-C', '../upgrade', 'config', 'extensions.nonsense', 'true')
        yield step('-C', '../upgrade', 'fetch', '--unshallow', '--filter=blob:none')
        assert r.setup('-C', '../upgrade', 'config', 'core.repositoryformatversion').strip() == b'0'
    else:
        yield step('-C', '../upgrade', 'fetch', '-q', '--filter=blob:none')
    r.setup('-C', '../upgrade', 'fsck', '--full', '--strict')


def refetch(r, full=False, staged=False):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    dest = '../refetch'
    yield step('clone', '-q', '--no-local', '--no-checkout', '--template=', '--ref-format='+refs,
               '--filter=blob:none', '.', dest)
    def missing():
        return [line for line in r.setup('-C', dest, 'rev-list', '--objects', '--missing=print',
                                         'origin/main').splitlines() if line.startswith(b'?')]
    before = missing()
    assert before
    r.write('second', b'full fetch\n')
    r.setup('add', 'second')
    r.setup('commit', '-qm', 'next')
    if full:
        yield step('-C', dest, 'fetch', '-q', '--no-filter', 'origin')
        assert missing() == before
        r.setup('-C', dest, 'remote', 'add', 'secondary', '../repo')
        r.setup('-C', dest, 'config', 'remote.secondary.promisor', 'true')
        r.setup('-C', dest, 'config', 'extensions.partialclone', 'origin')
        yield step('-C', dest, 'fetch', '-q', 'secondary')
        assert missing() == before
    else:
        yield step('-C', dest, 'fetch', '-q', 'origin')
        assert len(missing()) > len(before)
        if staged:
            (r.root/dest/'.git/modules').mkdir()
        yield step('-C', dest, 'fetch', '-q', '--filter=blob:limit=999', '--refetch', 'origin')
        assert not missing()
    assert r.setup('-C', dest, 'config', 'remote.origin.partialclonefilter').strip() == b'blob:none'
    r.setup('-C', dest, 'fsck', '--full', '--strict')


def blob_limit(r):
    seed(r)
    r.write('a', b'latest version\n')
    r.write('tiny', b'1')
    r.setup('add', 'a', 'tiny')
    r.setup('commit', '-qm', 'mixed sizes')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    for limit in ('0', '3'):
        dest = '../limited'+limit
        spec = 'blob:limit='+limit
        yield step('clone', '-q', '--no-local', '--template=', '--ref-format='+refs,
                   '--filter='+spec, '.', dest)
        assert r.setup('-C', dest, 'config', 'remote.origin.partialclonefilter').strip() == spec.encode()
        assert (r.root/dest/'a').read_bytes() == b'latest version\n'
        assert (r.root/dest/'tiny').read_bytes() == b'1'
        r.setup('-C', dest, 'fsck', '--full', '--strict')
        yield step('-C', dest, 'fetch', '-q', 'origin')


def filtered_wants(r):
    seed(r)
    commit = r.setup('rev-parse', 'HEAD')
    blob = r.setup('rev-parse', 'HEAD:a')
    tree = r.setup('rev-parse', 'HEAD^{tree}')
    r.setup('tag', '-am', 'explicit', 'direct', 'HEAD:a')
    tag = r.setup('rev-parse', 'direct')
    for spec, wants in (('blob:none', commit), ('blob:none', blob), ('blob:none', tag),
                        ('blob:limit=6', tree), ('blob:limit=7', tree)):
        # Stored blocks make the tiny pack comparable without depending on
        # which compression choices the two zlib implementations make.
        yield step('pack-objects', '--stdout', '--revs', '--thin', '--delta-base-offset',
                   '--compression=0', '--filter='+spec, data=wants+b'\n')


def manual_wants(r):
    # upload-pack pipes raw wants followed by --not and negotiated haves.
    # A partial client may have a commit but none of its referenced blobs.
    seed(r)
    blob = r.setup('rev-parse', 'HEAD:a')
    for index, target in enumerate(('HEAD', 'HEAD^{tree}', 'HEAD:a')):
        tag = f'negative-{index}'
        r.setup('tag', '-am', 'negative', tag, target)
        # --thin implies revision input, even without --revs.
        yield step('pack-objects', '--thin', '--stdout', '--compression=0',
                   data=r.setup('rev-parse', tag)+b'--not\n'+r.setup('rev-parse', target))
        for negative in (target, tag):
            yield step('pack-objects', '--revs', '--stdout', '--delta-base-offset',
                       data=blob+b'--not\n'+r.setup('rev-parse', negative)+b'\n')


def offline_promisor(r):
    seed(r)
    r.write('a', b'next\n')
    r.setup('commit', '-qam', 'next')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-q', '--no-local', '--filter=blob:none', '.', '../lazy')
    r.setup('-C', '../lazy', 'remote', 'set-url', 'origin', '../absent')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    assert b'?' in r.setup('-C', '../lazy', 'rev-list', '--objects', '--missing=print', 'HEAD')
    yield step('-C', '../lazy', 'diff', 'HEAD^', 'HEAD')
    yield step('-C', '../lazy', 'push', '../sink', 'main')
    assert not r.setup('-C', '../sink', 'for-each-ref')
    assert not r.setup('-C', '../sink', 'cat-file', '--batch-all-objects', '--batch-check')
    yield step('-C', '../lazy', 'push', 'origin', 'main')


def lazy_diff(r):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('clone', '-q', '--no-local', '--template=', '--ref-format='+refs,
            '--filter=blob:none', '.', '../lazy')
    r.setup('-C', '../lazy', 'remote', 'set-url', 'origin', '../repo')
    r.write('a', b'another version\n')
    r.write('skip', b'not selected\n')
    r.setup('add', 'a', 'skip')
    r.setup('commit', '-qm', 'changed both')
    r.setup('-C', '../lazy', 'fetch', '-q', 'origin')
    def absent():
        return [s for s in r.setup('-C', '../lazy', 'rev-list', '--missing=print', '--objects',
                                    'origin/main').splitlines() if s.startswith(b'?')]
    assert len(absent()) == 2
    yield step('-C', '../lazy', 'diff', '--name-only', 'main..origin/main', '--', 'a')
    assert len(absent()) == 2
    yield step('-C', '../lazy', 'diff', 'main..origin/main', '--', 'a')
    assert absent() == [b'?'+r.setup('rev-parse', 'HEAD:skip').strip()]
    r.setup('-C', '../lazy', 'fsck', '--full', '--strict')


def promisor_ids(r, ssh=False, lazy=False):
    seed(r)
    r.write('b', b'second blob\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'two files')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    ids = r.setup('rev-parse', 'HEAD:a', 'HEAD:b')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    if ssh:
        ssh_script(r)
    r.setup('clone', '-q', '--no-local', '--template=', '--ref-format='+refs,
            '--filter=blob:none', '--no-checkout', 'fixture:../repo' if ssh else '.', '../lazy')
    if lazy:
        first, second = ids.decode().splitlines()
        r.env['GIT_NO_LAZY_FETCH'] = 'TRUE'
        yield step('-C', '../lazy', 'cat-file', '-e', first)
        del r.env['GIT_NO_LAZY_FETCH']
        yield step('-C', '../lazy', 'cat-file', '-p', first)
        yield step('-C', '../lazy', 'cat-file', '-e', second)
        yield step('-C', '../lazy', 'cat-file', '-p', second)
    else:
        # Git promisor-remote.c:fetch_objects uses this exact argument order.
        yield step('-C', '../lazy', '-c', 'fetch.negotiationAlgorithm=noop', 'fetch', 'origin',
                   '--no-tags', '--no-write-fetch-head', '--recurse-submodules=no',
                   '--filter=blob:none', '--stdin', data=ids)
    assert not (r.base/'lazy/.git/FETCH_HEAD').exists()
    for oid in ids.decode().splitlines():
        r.setup('-C', '../lazy', '--no-lazy-fetch', 'cat-file', '-e', oid)
    r.setup('-C', '../lazy', 'fsck', '--full', '--strict')


def filtered_branch(r, ssh=False):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('branch', 'alias')
    r.setup('commit', '-q', '--allow-empty', '-m', 'unselected')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    if ssh:
        ssh_script(r)
    yield step('clone', '-q', '--no-local', '--template=', '--ref-format='+refs,
               '--filter=blob:none', '--single-branch', '--branch=topic', '--no-checkout',
               'fixture:../repo' if ssh else '.', '../selected')
    marker, = (r.base/'selected/.git/objects/pack').glob('*.promisor')
    assert marker.read_bytes() == r.setup('rev-parse', 'topic').strip()+b' refs/heads/topic\n'
    r.setup('-C', '../selected', 'fsck', '--full', '--strict')


def shallow_source(r, ssh=False):
    seed(r)
    for i in range(3):
        r.setup('commit', '-q', '--allow-empty', '-m', str(i))
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('clone', '--template=', '--depth=1', '--no-local', '-q', '.', '../source')
    if ssh:
        ssh_script(r)
    url = 'fixture:../source' if ssh else '../source'
    for name, extra in [('copy', []), ('wire', ['--no-local']), ('depth', ['--depth=1', '--no-local'])]:
        dest = '../'+name
        yield step('clone', '-q', '--template=', '--ref-format='+refs, *extra, url, dest)
        assert r.setup('-C', dest, 'rev-list', '--count', 'HEAD').strip() == b'1'
        r.setup('-C', dest, 'fsck', '--full', '--strict')


def shallow_rejections(r):
    r.setup('init', '-q', '-b', 'main', '--template=', '--object-format='+r.algo, '../full')
    for i in range(3):
        r.setup('-C', '../full', 'commit', '-q', '--allow-empty', '-m', str(i))
    r.setup('clone', '--template=', '--depth=1', '--no-local', '-q', '../full', '../short')
    yield step('remote', 'add', '-f', 'short', '../short')
    assert not r.setup('for-each-ref', 'refs/remotes/short')
    r.write('.git/FETCH_HEAD', b'old\n')
    yield step('fetch', '--multiple', 'short')
    assert not r.setup('for-each-ref', 'refs/remotes/short')
    yield step('-c', 'protocol.version=0', 'fetch', 'short')
    r.setup('-C', '../short', 'switch', '--orphan', 'other')
    r.setup('-C', '../short', 'commit', '-q', '--allow-empty', '-m', 'independent')
    yield step('fetch', '--porcelain', 'short')
    assert r.setup('for-each-ref', '--format=%(refname)', 'refs/remotes/short/main') == b''
    r.setup('rev-parse', '--verify', 'short/other')
    yield step('fetch', '--update-shallow', 'short')
    r.setup('rev-parse', '--verify', 'short/main')
    r.setup('fsck', '--full', '--strict')


def update_shallow(r, ssh=False):
    r.setup('init', '-q', '-b', 'main', '--template=', '--object-format='+r.algo, '../full')
    for i in range(3):
        r.setup('-C', '../full', 'commit', '-q', '--allow-empty', '-m', str(i))
    r.setup('clone', '--template=', '--depth=1', '--no-local', '-q', '../full', '../source')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../source' if ssh else '../source')
    yield step('fetch', '--porcelain', '--update-shallow', 'origin')
    assert r.setup('rev-list', '--count', 'origin/main').strip() == b'1'
    r.setup('fsck', '--full', '--strict')


def legacy_depth(r):
    r.env['GIT_TEST_PROTOCOL_VERSION'] = '0'
    yield from depth(r)


def staged_depth(r, flag, count, initial=0, *, tags=False, atomic=False):
    clone_source(r)
    for i in range(1, 5):
        r.env['GIT_COMMITTER_DATE'] = f'{1700000000+i} +0000'
        r.write('a', str(i).encode())
        r.setup('commit', '-qam', str(i))
    r.setup('branch', 'old', 'HEAD~2')
    r.setup('tag', '-am', 'recent', 'recent', 'HEAD^')
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*c, 'remote', 'add', 'origin', '../repo')
    dot = r.base/'client/.git'
    (dot/'modules').mkdir()
    if initial:
        r.setup(*c, 'fetch', '-q', '--no-tags', f'--depth={initial}', 'origin', 'main')
    args = ['--atomic'] if atomic else []
    if tags:
        r.write('../client/upload', b'#!/bin/sh\necho called >>calls\nexec git upload-pack "$@"\n').chmod(0o755)
        args.append('--upload-pack=./upload')
    spec = '+main:refs/remotes/origin/main' if tags else 'main'
    packets = yield from fetch_packets(r, *c, 'fetch', '--recurse-submodules=on-demand', flag, *args, 'origin', spec)
    assert r.setup(*c, 'rev-list', '--count', 'origin/main').strip() == str(count).encode()
    assert r.setup(*c, 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
    shallow = dot/'shallow'
    if count < 5:
        assert shallow.read_bytes() == r.setup('rev-parse', f'HEAD~{count-1}')
    else:
        assert not shallow.exists()
    if tags:
        assert packets.count(b'fetch> include-tag') == 1
        assert packets.count(b'fetch> deepen ') == 1
        assert (dot.parent/'calls').read_bytes() == b'called\ncalled\n'
        assert r.setup(*c, 'rev-parse', 'recent') == r.setup('rev-parse', 'recent')
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))
    r.setup(*c, 'fsck', '--full', '--strict')


def staged_partial_depth(r, mode, *, existing=False, reset=False):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    for i in range(5):
        r.env['GIT_COMMITTER_DATE'] = f'{1700000001+i} +0000'
        r.write('a', str(i).encode())
        r.write('dir/b', b'unchanged\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', str(i))
    r.setup('branch', 'old', 'HEAD~2')
    r.setup('tag', '-am', 'near', 'near', 'HEAD^')
    commits = r.setup('rev-list', 'HEAD').splitlines()
    blobs = r.setup('rev-parse', *(oid.decode()+':a' for oid in commits), 'HEAD:dir/b').splitlines()
    client = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*client, 'remote', 'add', 'origin', '../repo')
    dot = r.base/'client/.git'
    (dot/'modules').mkdir()
    cut = dot/'shallow'
    receipt = dot/'FETCH_HEAD'
    if existing:
        r.setup(*client, 'fetch', '-q', '--no-tags', '--depth=2', '--filter=blob:none', 'origin',
                'old:refs/remotes/origin/old')
        assert cut.read_bytes() == commits[3]+b'\n'
    config = (dot/'config').read_bytes()
    refs = r.setup(*client, 'for-each-ref')
    receipt.write_bytes(b'previous\n')
    flags = ['--no-filter'] if reset else [] if existing else ['--filter=blob:none']
    if mode == 'limit':
        flags = ['--filter=blob:limit=1k']
    if mode == 'combine':
        flags.append('--filter=blob:limit=1k')
    if mode in ('dry-run', 'atomic', 'refetch'):
        flags.append('--'+mode)
    if mode not in ('advance', 'refetch', 'noop'):
        flags.append({'since': '--shallow-since=1700000004', 'exclude': '--shallow-exclude=old',
                      'relative': '--deepen=1', 'full': '--unshallow', 'deep': '--depth=12',
                      'one': '--depth=1'}.get(mode, '--depth=2'))
    spec = 'old' if mode in ('same', 'noop') else 'main'
    if mode == 'tag':
        spec = '+main:refs/remotes/origin/main'
    packets = yield from fetch_packets(r, *client, 'fetch', '--no-auto-maintenance',
                                       '--recurse-submodules=on-demand', *flags, 'origin', spec)
    if existing:
        assert (dot/'config').read_bytes() == config
        assert r.setup(*client, 'rev-parse', 'origin/old').strip() == commits[2]
    else:
        expected = {'limit': b'blob:limit=1024', 'combine': b'combine:blob:none+blob:limit=1k'}.get(mode, b'blob:none')
        assert r.setup(*client, 'config', '--get-all', 'remote.origin.promisor') == b'true\n'
        assert r.setup(*client, 'config', '--get-all', 'remote.origin.partialclonefilter') == expected+b'\n'
    if mode == 'dry-run':
        assert receipt.read_bytes() == b'previous\n' and r.setup(*client, 'for-each-ref') == refs
    else:
        tip = commits[2] if spec == 'old' else commits[0]
        assert receipt.read_bytes().startswith(tip+b'\t')
        assert r.setup(*client, 'rev-parse', 'origin/'+('old' if spec == 'old' else 'main')).strip() == tip
    if mode == 'tag':
        assert r.setup(*client, 'rev-parse', 'near') == r.setup('rev-parse', 'near')
    if mode in ('full', 'deep'):
        assert not cut.exists()
        end = len(commits)
    else:
        roots = [3] if existing else [1]
        if mode == 'relative':
            roots = [4]
        elif mode == 'one':
            roots = [0]
        elif existing and mode in ('absolute', 'dry-run', 'atomic', 'limit'):
            roots.append(1)
        assert cut.read_bytes().splitlines() == sorted(commits[i] for i in roots)
        end = max(roots)+1
    objects = set(r.setup(*client, '--no-lazy-fetch', 'cat-file', '--batch-all-objects',
                          '--batch-check=%(objectname)').splitlines())
    start = 2 if spec == 'old' else 0
    assert set(commits) & objects == set(commits[start:end])
    expected_blobs = set()
    if reset or mode == 'limit':
        expected_blobs.update(blobs[:2])
        expected_blobs.update(blobs[4:end] if existing else blobs[-1:])
    assert set(blobs) & objects == expected_blobs
    assert (b'fetch> filter ' in packets) == (not reset and mode != 'noop')
    markers = list(dot.rglob('*.promisor'))
    assert len(markers) == 1+int(mode == 'tag' or existing and not reset and mode != 'noop')
    for marker in markers:
        r.setup(*client, 'verify-pack', str(marker.with_suffix('.idx')))
    assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def staged_depth_child(r, depth=1, mode='on-demand', *, filtered=False):
    parent, child = recursive_options_repo(r)
    before = r.setup(*child, 'rev-parse', 'origin/main')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child update')
    flags = []
    if filtered:
        r.setup('config', 'uploadpack.allowFilter', 'true')
        compact_child(r, child)
        r.write('new', b'parent\n')
        r.setup('add', 'new')
        flags.append('--filter=blob:none')
    r.setup('commit', '-qam', 'parent update')
    yield step(*parent, 'fetch', '--recurse-submodules='+mode, f'--depth={depth}', *flags, 'origin')
    if filtered:
        assert r.setup(*parent, 'config', 'remote.origin.partialclonefilter') == b'blob:none\n'
        assert r.call(r.git, [*child, 'config', 'remote.origin.promisor'])[0] == 1
        assert r.call(r.git, [*parent, '--no-lazy-fetch', 'cat-file', '-e', 'origin/main:new'])[0] != 0
    fetched = mode == 'yes' or depth > 1
    expected = r.setup('-C', 'sub', 'rev-parse', 'HEAD') if fetched else before
    assert r.setup(*child, 'rev-parse', 'origin/main') == expected
    assert r.setup(*parent, 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
    assert r.setup(*parent, 'rev-list', '--count', 'origin/main').strip() == str(depth).encode()
    assert r.setup(*child, 'rev-list', '--count', 'origin/main').strip() == (b'2' if fetched else b'1')
    for where in (parent, child):
        r.setup(*where, 'fsck', '--full', '--strict')


def staged_shallow_integration(r, command, *flags):
    clone_source(r)
    for n in range(4):
        r.write('a', str(n).encode())
        r.setup('commit', '-qam', str(n))
    client = ('-C', '../client')
    r.setup('clone', '-q', '--depth=2', '--no-local', '.', '../client')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    r.write('a', b'after\n')
    r.setup('commit', '-qam', 'next')
    history = r.setup('rev-list', 'HEAD').splitlines()
    tip, old = history[:2]
    dot = r.base/'client/.git'
    (dot/'modules').mkdir()
    shallow = dot/'shallow'
    assert shallow.read_bytes() == history[2]+b'\n'
    inode = shallow.stat().st_ino
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'prior receipt\n')
    config = (dot/'config').read_bytes()
    refs = r.setup(*client, 'for-each-ref')
    log = r.setup(*client, 'reflog', 'show', '--all', '--format=%H %gs')
    dry = '--dry-run' in flags
    yield step(*client, command, '--recurse-submodules', *flags, 'origin', 'main')
    if '--unshallow' in flags:
        assert not shallow.exists()
    elif '--deepen=1' in flags:
        assert shallow.read_bytes() == history[3]+b'\n'
    elif '--depth=1' in flags or '--depth=2' in flags:
        new_cut = tip if '--depth=1' in flags else old
        assert shallow.read_bytes().splitlines() == sorted((history[2], new_cut))
    else:
        assert shallow.read_bytes() == history[2]+b'\n' and shallow.stat().st_ino == inode
    # Dry runs receive the objects and their cut, not the tracking or checkout changes.
    r.setup(*client, 'cat-file', '-e', tip.decode())
    if dry:
        assert receipt.read_bytes() == b'prior receipt\n' and not (dot/'ORIG_HEAD').exists()
        assert r.setup(*client, 'for-each-ref') == refs
        assert r.setup(*client, 'reflog', 'show', '--all', '--format=%H %gs') == log
        assert r.setup(*client, 'rev-parse', 'HEAD').strip() == old
        assert (dot.parent/'a').read_bytes() == b'3'
    else:
        assert receipt.read_bytes().startswith(tip+b'\t\t')
        assert r.setup(*client, 'rev-parse', 'HEAD', 'origin/main', 'ORIG_HEAD').splitlines() == [tip, tip, old]
        assert (dot.parent/'a').read_bytes() == b'after\n'
    assert not r.setup(*client, 'status', '--porcelain') and (dot/'config').read_bytes() == config
    assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    r.setup(*client, 'fsck', '--full', '--strict')


def compact_child(r, child):
    # Keep the child stack compacted even when clone path compression varies.
    r.setup(*child, 'config', 'reftable.geometricFactor', '255')
    # A dry run won't write refs, so compact the clone's existing stack up front.
    if r.setup(*child, 'rev-parse', '--show-ref-format').strip() == b'reftable':
        r.setup(*child, 'pack-refs', '--all')
        assert len((r.base/'client/.git/modules/sub/reftable/tables.list').read_bytes().splitlines()) == 1


def staged_shallow_gitlink(r, dry, deepen):
    parent, child = recursive_options_repo(r)
    compact_child(r, child)
    # The parent of this shallow root is present but must not be traversed.
    r.setup(*parent, 'fetch', '-q', '--depth=1', 'origin', 'main')
    dot = r.base/'client/.git'
    cut = dot/'shallow'
    before = [r.setup(*where, 'rev-parse', 'HEAD').strip() for where in (parent, child)]
    assert cut.read_bytes().strip() == before[0]
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child update')
    r.setup('commit', '-qam', 'parent update')
    after = [r.setup(*where, 'rev-parse', 'HEAD').strip() for where in ((), ('-C', 'sub'))]
    flags = ['--deepen=1'] if deepen else []
    yield step(*parent, 'pull', '--dry-run' if dry else '--ff-only', '--recurse-submodules', *flags, 'origin', 'main')
    expected_cut = r.setup('rev-parse', 'HEAD~2').strip() if deepen else before[0]
    assert cut.read_bytes().strip() == expected_cut
    for i, where in enumerate((parent, child)):
        expected = before[i] if dry else after[i]
        assert r.setup(*where, 'rev-parse', 'HEAD', 'origin/main').splitlines() == [expected, expected]
        r.setup(*where, 'cat-file', '-e', after[i].decode())
        assert not r.setup(*where, 'status', '--porcelain')
        r.setup(*where, 'fsck', '--full', '--strict')
    assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))


def staged_shallow(r, mode):
    clone_source(r)
    r.setup('commit', '--allow-empty', '-qm', 'cut')
    cut = r.setup('rev-parse', 'HEAD')
    c = ('-C', '../client')
    r.setup('clone', '-q', '--depth=1', '--no-local', '.', '../client')
    r.setup(*c, 'remote', 'set-url', 'origin', '../repo')
    dot = r.base/'client/.git'
    (dot/'modules').mkdir()
    opts, spec = [], ['main']
    if mode != 'noop':
        r.write('a', b'new\n')
        r.setup('commit', '-qam', 'next')
    if mode == 'tags':
        r.setup('tag', '-am', 'middle', 'middle')
        r.setup('commit', '-qm', 'last', '--allow-empty')
        spec = []
    elif mode == 'literal':
        spec = [r.setup('rev-parse', 'HEAD').strip().decode()+':refs/remotes/origin/main']
    elif mode == 'forced':
        r.setup('reset', '--hard', 'HEAD~2')
        r.setup('commit', '--allow-empty', '-qm', 'replacement')
    elif mode == 'legacy':
        r.setup(*c, 'config', 'protocol.version', '0')
    elif mode not in ('noop', 'advance'):
        opts.append('--'+mode)
    shallow = dot/'shallow'
    before = shallow.stat().st_ino
    assert shallow.read_bytes() == cut
    packets = yield from fetch_packets(r, *c, 'fetch', '--recurse-submodules=on-demand', *opts, 'origin', *spec)
    assert shallow.read_bytes() == cut and shallow.stat().st_ino == before
    assert r.setup(*c, 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
    if mode == 'tags':
        assert r.setup(*c, 'rev-parse', 'middle') == r.setup('rev-parse', 'middle')
    if mode != 'noop':
        assert b'fetch> shallow '+cut.strip() in packets
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))
    r.setup(*c, 'fsck', '--full', '--strict')


def staged_shallow_roots(r, update, recursive=True):
    clone_source(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'main cut')
    r.setup('switch', '-qc', 'side', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'side cut')
    r.setup('switch', '-q', 'main')
    c = ('-C', '../client')
    r.setup('clone', '-q', '--depth=1', '--no-local', '.', '../client')
    dot = r.base/'client/.git'
    (dot/'modules').mkdir()
    shallow = dot/'shallow'
    cuts = r.setup('rev-parse', 'main', 'side').splitlines()
    if update:
        r.setup('clone', '-q', '--depth=1', '--no-local', '-b', 'side', '.', '../short')
        mode = '--recurse-submodules' if recursive else '--no-recurse-submodules'
        yield step(*c, 'fetch', mode, '--update-shallow', '../short/.git', 'side:refs/heads/other')
        assert shallow.read_bytes().splitlines() == cuts
        assert r.setup(*c, 'rev-list', '--count', 'other').strip() == b'1'
    else:
        r.setup(*c, 'fetch', '-q', '--depth=1', '../repo', 'side:refs/heads/other')
        # An ordinary fetch must not canonicalize a peer's boundary file.
        image = b''.join(oid+b'\n' for oid in sorted(cuts, reverse=True))
        shallow.write_bytes(image)
        before = shallow.stat().st_ino
        r.setup('commit', '--allow-empty', '-qm', 'advance')
        packets = yield from fetch_packets(r, *c, 'fetch', '--recurse-submodules', '../repo', 'main:refs/heads/new')
        assert all(b'fetch> shallow '+oid in packets for oid in cuts)
        assert shallow.read_bytes() == image and shallow.stat().st_ino == before
        assert r.setup(*c, 'rev-list', '--count', 'new').strip() == b'2'
    assert r.setup(*c, 'rev-parse', 'other').strip() == cuts[1]
    r.setup(*c, 'fsck', '--full', '--strict')


def shallow_source_order(r, recursive):
    clone_source(r)
    r.setup('branch', 'base')
    r.setup('commit', '-qm', 'old', '--allow-empty')
    old = r.setup('rev-parse', 'HEAD')
    r.setup('clone', '-q', '--depth=1', '--no-local', '.', '../client')
    dot = r.base/'client/.git'
    (dot/'modules').mkdir()
    roots = []
    for name in ('left', 'middle', 'right'):
        r.setup('switch', '-qc', name, 'base')
        r.setup('commit', '--allow-empty', '-qm', name)
        roots.append(r.setup('rev-parse', 'HEAD').strip())
    r.setup('branch', '-D', 'base', 'main')
    r.write('.git/shallow', b''.join(oid+b'\n' for oid in sorted(roots, reverse=True)))
    mode = '--recurse-submodules' if recursive else '--no-recurse-submodules'
    c = ('-C', '../client')
    packets = yield from fetch_packets(r, *c, 'fetch', mode, '--update-shallow', '../repo',
                                       'refs/heads/*:refs/remotes/other/*')
    sent = [line.split(b'upload-pack> shallow ')[1] for line in packets.splitlines() if b'upload-pack> shallow ' in line]
    assert sorted(sent) == sorted(roots)
    assert (dot/'shallow').read_bytes().splitlines() == [old.strip(), *sent]
    assert sorted(r.setup(*c, 'for-each-ref', '--format=%(objectname)', 'refs/remotes/other').splitlines()) == sorted(roots)
    r.setup(*c, 'fsck', '--full', '--strict')


def staged_shallow_child(r, mode):
    parent, child = recursive_options_repo(r)
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'checkpoint')
    r.setup(*child, 'fetch', '-q', '--depth=1', 'origin', 'main')
    cut = r.setup(*child, 'rev-parse', 'origin/main')
    shallow = r.base/'client/.git/modules/sub/shallow'
    before = shallow.stat().st_ino
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child change')
    r.setup('commit', '-qam', 'new link')
    yield step(*parent, 'fetch', '--recurse-submodules='+mode, 'origin')
    assert shallow.read_bytes() == cut and shallow.stat().st_ino == before
    assert r.setup(*child, 'rev-list', '--count', 'origin/main').strip() == b'2'
    for where, source in [(parent, ()), (child, ('-C', 'sub'))]:
        assert r.setup(*where, 'rev-parse', 'origin/main') == r.setup(*source, 'rev-parse', 'HEAD')
        r.setup(*where, 'fsck', '--full', '--strict')


def staged_branch(r):
    seed(r)
    (r.root/'.git/modules').mkdir()
    yield step('fetch', '--recurse-submodules', '.', 'main:refs/heads/copy')
    assert r.setup('rev-parse', 'copy') == r.setup('rev-parse', 'main')


def unadvertised(r):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../peer')
    r.setup('-C', '../peer', 'commit', '-qm', 'hidden', '--allow-empty')
    oid = r.setup('-C', '../peer', 'rev-parse', 'HEAD').strip().decode()
    r.setup('-C', '../peer', 'commit', '-qm', 'tip', '--allow-empty')
    r.setup('-C', '../peer', 'tag', '-am', 'tag', 'tag', 'HEAD^')
    (r.root/'.git/modules').mkdir()
    r.write('.git/FETCH_HEAD', b'old\n')
    yield step('-c', 'protocol.version=0', 'fetch', '../peer', oid)
    assert not (r.root/'.git/FETCH_HEAD').read_bytes()


def populated_shallow(r, by_id=False):
    seed(r)
    r.setup('commit', '-qm', 'boundary', '--allow-empty')
    r.setup('commit', '-qm', 'tip', '--allow-empty')
    r.setup('clone', '-q', '--depth=2', '--no-local', '.', '../short')
    root = r.setup('rev-parse', 'HEAD^').strip().decode()
    r.setup('clone', '-q', '--no-local', '.', '../child')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '--ref-format='+refs, '../client')
    client = ('-C', '../client')
    r.setup(*client, '-c', 'protocol.file.allow=always', 'submodule', 'add', '-q', '../child', 'child')
    r.setup(*client, 'commit', '-qm', 'populated child')
    spec = root+':refs/heads/boundary' if by_id else 'refs/heads/*:refs/remotes/short/*'
    yield step(*client, 'fetch', '--update-shallow', '../short/.git', spec)
    assert (r.base/'client/.git/shallow').read_text().strip() == root
    assert r.setup(*client, 'rev-list', '--count', 'boundary' if by_id else 'short/main').strip() == (b'1' if by_id else b'2')
    r.setup(*client, 'fsck', '--full', '--strict')
    r.setup(*client, '-C', 'child', 'fsck', '--full', '--strict')


def depth(r, ssh=False):
    seed(r)
    for i in range(3):
        r.setup('commit', '-q', '--allow-empty', '-m', str(i))
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    if ssh:
        ssh_script(r)
    url = 'fixture:../repo' if ssh else '.'
    yield step('clone', '-q', '--no-local', '--template=', '--ref-format='+refs,
               '--depth=1', url, '../short')
    r.write('a', b'new tip\n')
    r.setup('commit', '-qam', 'new tip')
    for option, count in (('--depth=1', b'1'), ('--deepen=1', b'2'), ('--unshallow', b'5')):
        r.setup('-C', '../short', 'fsck', '--full', '--strict')
        yield step('-C', '../short', 'fetch', '--porcelain', option, 'origin')
        assert r.setup('-C', '../short', 'rev-list', '--count', 'origin/main').strip() == count
    r.setup('-C', '../short', 'fsck', '--full', '--strict')


def shallow_date(r):
    r.env['GIT_TEST_DATE_NOW'] = '1700000000'  # 22:13:20 UTC
    r.env['GIT_COMMITTER_DATE'] = '2023-11-14 12:00:00 +0000'
    seed(r)
    r.env['GIT_COMMITTER_DATE'] = '2023-11-14 23:00:00 +0000'
    r.setup('commit', '--allow-empty', '-qm', 'after cutoff')
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../client')
    yield step('-C', '../client', 'fetch', '--shallow-since=2023-11-14', '../repo', 'main')
    assert r.setup('-C', '../client', 'rev-list', '--count', 'FETCH_HEAD').strip() == b'1'


def hidden_parent(r):
    seed(r)
    blob = r.setup('rev-parse', 'HEAD:a').decode().strip()
    r.write('a', b'new content\n')
    r.setup('commit', '-qam', 'child')
    for section in ('fetch', 'transfer'):
        client = '../'+section
        r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, client)
        old = r.setup('rev-parse', 'HEAD^').decode().strip()
        r.setup('-C', client, 'fetch', '-q', '../repo', old+':refs/heads/hidden')
        (r.cwd/client/'.git/objects'/blob[:2]/blob[2:]).unlink()
        yield step('-C', client, '-c', section+'.hideRefs=refs/heads/hidden', 'fetch', '../repo', 'main:refs/heads/visible')
        assert not r.setup('-C', client, 'for-each-ref', 'refs/heads/visible')


def recursive_missing(r):
    seed(r)
    r.env.update(GIT_ALLOW_PROTOCOL='file', GIT_DEFAULT_HASH=r.algo,
                 GIT_DEFAULT_REF_FORMAT=r.setup('rev-parse', '--show-ref-format').decode().strip())
    r.setup('init', '-q', '-b', 'main', 'sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'first')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'parent')
    r.setup('clone', '-q', '--recurse-submodules', '.', '../client')
    r.setup('clone', '-q', 'sub', '../other')
    r.setup('-C', '../other', 'commit', '--allow-empty', '-qm', 'unavailable')
    missing = r.setup('-C', '../other', 'rev-parse', 'HEAD').strip().decode()
    r.setup('update-index', '--cacheinfo', '160000,'+missing+',sub')
    r.setup('commit', '-qm', 'new gitlink')
    yield step('-C', '../client', 'fetch', '--recurse-submodules', 'origin')
    for ref in ('origin/main', 'FETCH_HEAD'):
        assert r.setup('-C', '../client', 'rev-parse', ref) == r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', '../client/sub', 'rev-parse', 'origin/main') == r.setup('-C', 'sub', 'rev-parse', 'HEAD')
    assert (r.base/'client/.git/modules/sub/FETCH_HEAD').read_bytes() == b''
    for path in ('../client', '../client/sub'):
        r.setup('-C', path, 'fsck', '--full', '--strict')


def recursive_branch(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '-q', '-b', 'main', '--ref-format='+refs, '--object-format='+r.algo, '../client')
    (r.base/'client/.git/modules').mkdir()
    yield step('-C', '../client', 'fetch', '--recurse-submodules', '../repo', 'main:refs/heads/topic')
    assert r.setup('-C', '../client', 'rev-parse', 'topic') == r.setup('rev-parse', 'HEAD')


def rounds(r, ssh=False):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    if ssh:
        ssh_script(r)
    url = 'fixture:../source' if ssh else '../source'
    # Independent tips force at least one round for both algorithms.
    stream = b''.join((f'commit refs/heads/side-{i}\ncommitter A <a@example.com> 17000000{i:02d} +0000\n'
                       f'data 2\n{i:02d}\nfrom refs/heads/main\n\n').encode() for i in range(20))
    r.setup('fast-import', '--quiet', data=stream)
    for mode in ('consecutive', 'skipping', 'noop'):
        r.setup('-C', '../source', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0',
                'commit', '-q', '--allow-empty', '-m', mode)
        yield step('-c', 'fetch.negotiationAlgorithm='+mode, 'fetch', '--porcelain', url, 'main:next')
    r.setup('fsck', '--full', '--strict')


def fetch_dwim(r):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-m', 'another')
    for name in ('refs/heads/s', 'refs/tags/t'):
        r.setup('-C', '../source', 'update-ref', name, 'HEAD')
    for name in ('refs/heads/refs/heads/s', 'refs/heads/t'):
        r.setup('-C', '../source', 'update-ref', name, 'HEAD~1')
    yield step('fetch', '--porcelain', '--no-tags', '../source',
               'refs/heads/s:refs/heads/check', 't:refs/heads/check-tag')


def unpack(r, *options):
    r.setup('init', '-q', '-b', 'main', '--template=', '--object-format='+r.algo, '../source')
    r.write('../source/a', b'a\n')
    r.write('../source/b', b'b\n')
    r.setup('-C', '../source', 'add', 'a', 'b')
    r.setup('-C', '../source', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0', 'commit', '-qm', 'four objects')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
cat >/dev/null
pack=no; keep=no
for path in .git/objects/pack/*.pack; do test ! -f "$path" || pack=yes; done
for path in .git/objects/pack/*.keep; do test ! -f "$path" || keep=yes; done
echo "$1 pack=$pack keep=$keep" >>hook-log
''').chmod(0o755)
    yield step('fetch', '--porcelain', '--no-tags', *options, '../source', 'main:refs/remotes/up/main')
    r.setup('fsck', '--full', '--strict')


def unpack_zero(r):
    r.setup('config', 'fetch.unpackLimit', '0')
    yield from unpack(r)


def unpack_keep(r):
    r.setup('config', 'fetch.unpackLimit', '0')
    yield from unpack(r, '--keep')


def unpack_override(r):
    r.setup('config', 'transfer.unpackLimit', '4')
    r.setup('config', 'fetch.unpackLimit', '5')
    yield from unpack(r)


def unpack_strict(r):
    r.setup('config', 'fetch.fsckObjects', 'true')
    yield from unpack(r)


def unpack_threshold(r):
    r.setup('config', 'fetch.unpackLimit', '4')
    yield from unpack(r)


def fetch_lock(r):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    r.setup('-C', '../source', 'branch', 'b')
    r.setup('-C', '../source', 'branch', 'c')
    r.setup('remote', 'add', 'origin', '../source')
    if r.setup('rev-parse', '--show-ref-format').strip() == b'files':
        r.write('.git/refs/remotes/origin/b.lock', b'foreign')
    yield step('fetch', '--porcelain', 'origin')
    yield step('ls-remote', '--symref', '.')
    r.setup('fsck', '--full', '--strict')


def fetch_lock_hooks(r):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    r.setup('-C', '../source', 'branch', 'topic')
    r.setup('-C', '../source', 'commit', '-q', '--allow-empty', '-m', 'main')
    r.setup('config', 'core.filesRefLockTimeout', '0')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
state=empty; test ! -s .git/FETCH_HEAD || state=filled
while read old new ref; do echo "$1:$ref:$state" >>hook-log; done
''').chmod(0o755)
    for name in ('first', 'second', 'both'):
        prefix = 'refs/remotes/'+name+'/'
        for row in ('main', 'topic'):
            if name == 'both' or (row == 'main') == (name == 'first'):
                r.write('.git/'+prefix+row+'.lock', b'foreign')
        specs = ['main:'+prefix+'main', 'topic:'+prefix+'topic']
        yield step('fetch', '--porcelain', '--atomic', '--no-tags', '../source', *specs)
        yield step('fetch', '--porcelain', '--no-tags', '../source', *specs)
        r.setup('fsck', '--full', '--strict')


def external_config(r):
    seed(r)
    r.setup('tag', 'hidden')
    r.setup('config', 'protocol.ext.allow', 'always')
    r.env.update(GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='transfer.hideRefs', GIT_CONFIG_VALUE_0='refs/heads')
    for url in ('ext::git %s .', '.'):
        yield step('-c', 'transfer.hideRefs=refs/tags', 'ls-remote', '--refs', url)


def external_transport(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    script = r.write('../service', b'''#!/bin/sh
printf '%s|%s|%s|%s|%s|%s\n' "$GIT_EXT_SERVICE" "$GIT_EXT_SERVICE_NOPREFIX" "$1" "$2" "$3" "$4" >>../invocations
exec "$1" ../peer
''')
    script.chmod(0o755)
    url = 'ext::../service %S %s %% a% b'
    yield step('ls-remote', url)
    assert not (r.base/'invocations').exists()
    r.setup('config', 'protocol.ext.allow', 'always')
    yield step('push', '--porcelain', url, 'main:refs/heads/main')
    yield step('ls-remote', '--refs', url)
    yield step('fetch', '-q', url, 'main:refs/remotes/peer/main')
    assert r.setup('rev-parse', 'peer/main') == r.setup('rev-parse', 'main')
    assert 'git-receive-pack|receive-pack|git-receive-pack|receive-pack|%|a b' in (r.base/'invocations').read_text()
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def existing_tag_targets(r):
    # Git t5515: br-config-explicit fetches into a clone after dropping
    # its branches and tags, not into an empty object database.
    r.env.update(GIT_AUTHOR_NAME='A U Thor', GIT_AUTHOR_EMAIL='author@example.com',
                 GIT_COMMITTER_NAME='C O Mitter', GIT_COMMITTER_EMAIL='committer@example.com',
                 GIT_AUTHOR_DATE='2006-06-26 00:00:00 +0000', GIT_COMMITTER_DATE='2006-06-26 00:00:00 +0000')
    content = b''
    for name in ('one', 'two', 'three', 'main'):
        content += (('original' if name == 'one' else name)+'\n').encode()
        r.write('file', content)
        r.setup('add', 'file')
        r.setup('commit', '-qm', name.title())
        if name != 'main':
            r.setup('branch', name)
        if name == 'one':
            r.setup('tag', 'tag-one')
            r.setup('tag', 'tag-one-tree', 'HEAD^{tree}')
        else:
            r.setup('tag', '-a', '-m', 'Tag '+name.title(), 'tag-'+name)
        if name == 'three':
            r.setup('tag', '-a', '-m', 'Tag Three file', 'tag-three-file', 'HEAD^{tree}:file')
    r.setup('checkout', '-q', 'three')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('clone', '-q', '--ref-format='+refs, '.', 'cloned')
    def dst(*args):
        return r.setup('-C', 'cloned', *args)
    dst('config', 'remote.origin.url', '../.git/')
    dst('config', 'remote.config-explicit.url', '../.git/')
    for branch in ('main','one','two','three'):
        src = branch if branch == 'two' else 'refs/heads/'+branch
        dst('config', '--add', 'remote.config-explicit.fetch', src+':remotes/rem/'+branch)
    dst('config', 'branch.br-config-explicit.remote', 'config-explicit')
    dst('symbolic-ref', 'HEAD', 'refs/heads/br-config-explicit')
    for ref in dst('for-each-ref', '--format=%(refname)', 'refs/heads', 'refs/remotes/rem', 'refs/tags').splitlines():
        dst('update-ref', '-d', ref.decode())
    yield step('-C', 'cloned', 'fetch')
    dst('config', '--add', 'branch.br-config-explicit.merge', 'refs/heads/one')
    dst('config', '--add', 'branch.br-config-explicit.merge', 'two')
    yield step('-C', 'cloned', 'fetch', 'config-explicit')
    for ref in dst('for-each-ref', '--format=%(refname)', 'refs/tags').splitlines():
        dst('update-ref', '-d', ref.decode())
    yield step('-C', 'cloned', 'fetch', '../.git', 'one', 'tag', 'tag-one-tree', 'tag', 'tag-three-file')
    dst('fsck', '--full', '--strict')


def legacy_rename(r):
    r.write('.git/branches/legacy', b'../source#main\n')
    yield step('remote', 'rename', 'legacy', 'legacy')


def legacy_listing_metadata(r):
    seed(r)
    for directory, data in [('remotes', b'URL: .\r\nURL: ../unused\r\nPull: HEAD\n'),
                            ('branches', b'  .#main  \r\nignored\n')]:
        path = r.write('.git/'+directory+'/peer', data)
        yield step('ls-remote', '--get-url', 'peer')
        yield step('ls-remote', '--sort=objectsize', 'peer')
        assert path.read_bytes() == data
        path.unlink()


def legacy_migrate(r):
    r.write('.git/remotes/peer', b'URL: ../source\nPull: refs/heads/main:refs/heads/local\nPush: HEAD:refs/heads/main\nPush: refs/heads/next:refs/heads/other\n')
    yield step('remote', 'rename', 'peer', 'peer')
    yield step('config', '--get-all', 'remote.peer.push')
    assert not (r.root/'.git/remotes/peer').exists()


def legacy_width(r, field):
    seed(r)
    local = r.setup('rev-parse', 'HEAD').strip()
    other = b'a'*(64 if len(local) == 40 else 40)
    for name, oid in [('invalid', local), ('valid', other)]:
        data = (b'URL: .\nPull: +refs/heads/*:refs/remotes/'+name.encode()+b'/*\n'
                + field+b': ^'+oid+b'\n')
        path = r.write('.git/remotes/'+name, data)
        receipt = r.write('.git/FETCH_HEAD', b'original\n')
        yield step('ls-remote', '--get-url', name)
        yield step('fetch', '-q', name)
        if oid == local:
            assert receipt.read_bytes() == b'original\n'
        else:
            assert r.setup('rev-parse', name+'/main').strip() == local
        before = (r.root/'.git/config').read_bytes()
        yield step('remote', 'rename', name, name)
        if oid == local:
            assert path.read_bytes() == data and (r.root/'.git/config').read_bytes() == before
        else:
            assert not path.exists()
            key = 'remote.valid.'+('fetch' if field == b'Pull' else 'push')
            assert r.setup('config', '--get-all', key).splitlines()[-1] == b'^'+other


def legacy_order(r):
    seed(r)
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    receipt = r.write('.git/FETCH_HEAD', b'old\n')
    for first, second in [(b'Push: HEAD:', b'Pull: bad..name'), (b'Pull: refs/*', b'Push: bad..name')]:
        data = b'URL: .\n'+first+b'\n'+second+b'\n'
        path = r.write('.git/remotes/nick', data)
        yield step('fetch', '--upload-pack=./gate', 'nick')
        yield step('remote', 'rename', 'nick', 'nick')
        assert path.read_bytes() == data and not (r.root/'called').exists()
        assert receipt.read_bytes() == b'old\n'


def legacy_multiple(r):
    seed(r)
    r.write('.git/remotes/nick', b'URL: .\nPull: refs/heads/main:refs/remotes/nick/main\n')
    r.write('.git/branches/old', b'.#main\n')
    r.setup('remote', 'add', 'up', '.')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('fetch', '--multiple', 'nick', 'absent')
    yield step('fetch', '--multiple', '.')
    assert receipt.read_bytes() == b'previous\n'
    yield step('fetch', '--multiple', 'nick', 'old')
    assert len(receipt.read_bytes().splitlines()) == 2
    for name in ('refs/remotes/nick/main', 'refs/heads/old'):
        assert r.setup('rev-parse', '--verify', name) == r.setup('rev-parse', 'HEAD')
    yield step('remote', 'update', 'nick')
    yield step('fetch', '--multiple', 'up', 'nick')
    assert len(receipt.read_bytes().splitlines()) == 3
    yield step('fetch', '--all', '-q')
    # The configured peer is this repo, which now also advertises old.
    rows = receipt.read_bytes().splitlines()
    assert len(rows) == 2 and all(b'\tnot-for-merge\t' in row for row in rows)
    assert b"branch 'main'" in rows[0] and b"branch 'old'" in rows[1]


def remote_update_errors(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for opts in [(), ('-c', 'remote.unused.push=bad..name'), ('-c', 'remote.up.prune=bad')]:
        yield step(*opts, 'remote', 'update', 'up', 'absent')
        yield step(*opts, 'fetch', '--multiple', 'up', 'absent')
        assert receipt.read_bytes() == b'previous\n'
        assert not r.setup('for-each-ref', 'refs/remotes/up')


def remote_policy_guard(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('update-ref', 'refs/remotes/up/main', 'HEAD')
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    before = (r.root/'.git/config').read_bytes()
    for args in [('remove', 'up'), ('rename', 'up', 'renamed'), ('set-head', 'up', 'main'),
                 ('set-branches', '--add', 'up', 'other'), ('set-url', 'up', './'), ('add', 'new', '.'),
                 ('-v',), ('get-url', 'up')]:
        yield step('-c', 'remote.unused.push=bad..name', 'remote', *args)
        assert (r.root/'.git/config').read_bytes() == before
        assert r.setup('rev-parse', '--verify', 'refs/remotes/up/main') == r.setup('rev-parse', 'HEAD')
    yield step('-c', 'remote.unused.prune=bad', 'remote', 'remove', 'up')
    yield step('-c', 'branch.unused.merge', 'remote', 'rename', 'up', 'renamed')
    assert (r.root/'.git/config').read_bytes() == before


def remote_negative_width(r):
    seed(r)
    local = r.setup('rev-parse', 'HEAD').strip().decode()
    foreign = 'a'*(64 if len(local) == 40 else 40)
    r.setup('remote', 'add', 'up', '.')
    r.setup('update-ref', 'refs/remotes/up/main', 'HEAD')
    r.setup('update-ref', 'refs/remotes/up/gone', 'HEAD')
    r.setup('config', '--add', 'remote.up.fetch', '^'+foreign)
    yield step('remote', 'show', '-n', 'up')
    yield step('remote', 'prune', '-n', 'up')
    yield step('remote', 'prune', 'up')
    assert not r.setup('for-each-ref', 'refs/remotes/up/gone')
    yield step('remote', 'rename', 'up', 'renamed')
    assert r.setup('config', '--get-all', 'remote.renamed.fetch').splitlines()[-1] == b'^'+foreign.encode()
    yield step('-c', 'remote.renamed.fetch=^'+local, 'remote', 'remove', 'renamed')
    assert r.setup('rev-parse', 'renamed/main') == r.setup('rev-parse', 'HEAD')
    yield step('remote', 'remove', 'renamed')
    assert not r.setup('for-each-ref', 'refs/remotes/renamed')


def remote_query_policy(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('update-ref', 'refs/remotes/up/main', 'HEAD')
    for args in [('show', '-n', 'up'), ('show', 'up')]:
        yield step('-c', 'remote.up.mirror', 'remote', *args)
        yield step('-c', 'remote.up.mirror', '-c', 'remote.up.mirror=', 'remote', *args)
        yield step('-c', 'remote.up.tagopt', 'remote', *args)
    yield step('-c', 'remote.up.tagopt', 'remote', 'prune', '-n', 'up')
    yield step('-c', 'remote.up.tagopt', 'remote', 'update', 'up')


def legacy_remote(r):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'source')
    r.write('.git/branches/old', b'../source#main\n')
    r.write('.git/remotes/nick', b'URL: ../source\nPull: +refs/heads/*:refs/remotes/nick/*\nPush: HEAD:refs/heads/test\n')
    yield step('fetch', '--porcelain', 'old')
    yield step('ls-remote', '--get-url', 'nick')
    yield step('fetch', '--porcelain', 'nick')
    yield step('push', '--porcelain', 'nick')
    r.setup('-C', '../source', 'fsck', '--full', '--strict')


def fetch_refmap(r):
    seed(r)
    r.setup('remote', 'add', 'source', '.')
    yield step('fetch', '--refmap=', 'source', 'main')
    yield step('fetch', '--refmap=refs/heads/*:refs/remotes/other/*', 'source', 'main')
    assert r.setup('rev-parse', 'refs/remotes/other/main') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('for-each-ref', 'refs/remotes/source/')
    yield step('fetch', '--refmap=', 'source')


def relative_fetch(r):
    seed(r)
    r.setup('clone', '-q', '--bare', '.', '../peer')
    r.setup('-C', '../peer', 'config', 'remote.origin.url', '../repo')
    r.setup('remote', 'add', 'up', '../peer')
    (r.root/'nested').mkdir()
    # Resolving from the subdirectory instead would contact an empty repository.
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, 'peer')
    sub = ('-C', 'nested')
    yield step(*sub, 'fetch', 'up')
    assert r.setup('rev-parse', 'up/main') == r.setup('rev-parse', 'main')
    yield step(*sub, 'fetch', '../peer', 'main')
    yield step(*sub, 'remote', 'show', 'up')
    yield step(*sub, 'remote', 'set-head', 'up', '-a')
    yield step(*sub, 'fetch', '--negotiate-only', '--negotiation-tip=HEAD', 'up')
    yield step(*sub, 'ls-remote', 'up')
    yield step(*sub, 'fetch-pack', '--no-progress', '../peer', 'refs/heads/main')


def branch_prune(r):
    seed(r)
    r.setup('clone', '-q', '.', '../two')
    for name in ('a', 'b', 'c'):
        r.setup('-C', '../two', 'branch', 'fetch/'+name)
    spec = 'refs/heads/fetch/*:refs/heads/copied/*'
    r.setup('fetch', '../two/.git', spec)
    r.setup('-C', '../two', 'branch', '-d', 'fetch/a', 'fetch/b')
    args = ('../two/.git', '--prune', spec, '^refs/heads/fetch/b')

    def copied():
        return r.setup('for-each-ref', '--format=%(refname:lstrip=3)', 'refs/heads/copied/').splitlines()

    yield step('fetch', '--dry-run', *args)
    assert copied() == [b'a', b'b', b'c']
    yield step('fetch', '-v', *args)
    assert copied() == [b'b', b'c']
    r.setup('branch', 'copied/nested/old')
    r.setup('branch', 'unrelated')
    yield step('fetch', '--atomic', '--porcelain', *args)
    assert copied() == [b'b', b'c']
    assert r.setup('rev-parse', 'unrelated') == r.setup('rev-parse', 'HEAD')
    r.setup('fsck', '--strict', '--full')


def custom_prune(r):
    seed(r)
    r.setup('remote', 'add', 'source', '.')
    for name in ('refs/remotes/source/stale', 'refs/hidden/stale', 'refs/hidden/excluded'):
        r.setup('update-ref', name, 'HEAD')
    args = ('--prune', '--refmap=', 'source', '+refs/heads/*:refs/hidden/*', '^refs/heads/excluded')
    yield step('fetch', '--dry-run', *args)
    r.setup('rev-parse', '--verify', 'refs/hidden/stale')
    yield step('fetch', '--atomic', *args)
    assert not r.setup('for-each-ref', 'refs/hidden/stale')
    for name in ('refs/remotes/source/stale', 'refs/hidden/main', 'refs/hidden/excluded'):
        r.setup('rev-parse', '--verify', name)


def fetch_detached(r):
    seed(r)
    for option in ('--no-ipv4', '--no-ipv6'):
        yield step('fetch', option)
    r.setup('checkout', '-q', '--detach')
    yield step('fetch', '--set-upstream', '.', 'main')
    yield step('-c', 'remotes.empty', 'fetch', 'empty')
    yield step('clone', '-o', 'bad...name', '.', '../invalid')


def fetch_branch_defaults(r, command):
    receipt = policy_remotes(r)
    for key, bad, valid in [('branch.autoSetupRebase', 'REMOTE', 'always'),
                            ('branch.autoSetupMerge', 'invalid', 'inherit'),
                            ('push.default', 'invalid', 'tracking')]:
        config = ('-c', key+'='+bad, '-c', key+'='+valid)
        yield step(*config, command, '--set-upstream', '--upload-pack=./gate', 'up', 'main')
        yield step(*config, command, '--git-completion-helper')
        if command == 'fetch':
            yield from check_policy_failure(r, receipt, *config)
        assert receipt.read_bytes() == b'original\n' and not (r.root/'called').exists()
    for key in ('branch.autoSetupRebase', 'push.default'):
        yield step('-c', key, command, '--upload-pack=./gate', 'up', 'main')
        assert receipt.read_bytes() == b'original\n' and not (r.root/'called').exists()
    assert not r.setup('for-each-ref', 'refs/remotes/')


def fetch_upstream_rebase(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('branch', 'other')
    r.setup('config', 'branch.main.rebase', 'false')
    for mode, remote, source in [('local', 'up', 'other'), ('never', '.', 'main'),
                                 ('remote', '.', 'HEAD'), ('always', 'up', 'main')]:
        yield step('-c', 'branch.autoSetupMerge=simple', '-c', 'push.default=tracking',
                   '-c', 'branch.autoSetupRebase=always', '-c', 'branch.autoSetupRebase='+mode,
                   'fetch', '--set-upstream', remote, source)
        assert r.setup('config', 'branch.main.remote').strip() == remote.encode()
        merge = 'HEAD' if source == 'HEAD' else 'refs/heads/'+source
        assert r.setup('config', '--get-all', 'branch.main.merge').strip() == merge.encode()
        expected = b'true' if mode in ('remote', 'always') else b'false'
        assert r.setup('config', 'branch.main.rebase').strip() == expected
        r.setup('config', 'branch.main.rebase', 'false')


def fetch_upstream_duplicates(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    for field in ('remote', 'merge', 'rebase'):
        for old in ('true', 'false'):
            r.setup('config', '--add', 'branch.main.'+field, old)
    yield step('-c', 'branch.autoSetupRebase=remote', 'fetch', '-q', '--set-upstream', 'up', 'main')
    for field in ('remote', 'merge', 'rebase'):
        expected = b'true\nfalse\n' + (b'refs/heads/main\n' if field == 'merge' else b'')
        assert r.setup('config', '--get-all', 'branch.main.'+field) == expected


def fetch_upstream_locked(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    config = r.root/'.git/config'
    original = config.read_bytes()
    lock = r.write('.git/config.lock', b'peer')
    args = ('-c', 'core.configLockTimeout=0', '-c', 'branch.autoSetupRebase=always',
            'fetch', '--set-upstream', 'up', 'main')
    yield step(*args)
    assert lock.read_bytes() == b'peer' and config.read_bytes() == original
    assert r.setup('rev-parse', 'up/main') == r.setup('rev-parse', 'HEAD')
    lock.unlink()
    yield step(*args)
    assert r.setup('config', 'branch.main.rebase') == b'true\n'
    assert r.setup('config', '--get-all', 'branch.main.merge') == b'refs/heads/main\n'


def fetch_upstream_sources(r, detached=False):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('branch', 'other')
    r.setup('tag', 'release')
    r.setup('update-ref', 'refs/other/tip', 'HEAD')
    if detached:
        r.setup('checkout', '-q', '--detach')
    config = r.root/'.git/config'
    original = config.read_bytes()
    for sources in [('main', 'other'), ('main', 'main'), ('refs/tags/release',), ('refs/other/tip',),
                    ('refs/remotes/up/main',), ('main:refs/remotes/copy/main',), ()]:
        yield step('fetch', '-q', '--set-upstream', 'up', *sources)
        assert config.read_bytes() == original
    if detached:
        yield step('fetch', '-q', '--set-upstream', 'up', 'main')
        assert config.read_bytes() == original


def fetch_upstream_multiple(r, staged=False):
    seed(r)
    if staged:
        (r.root/'.git/modules').mkdir()
    for name in ('first', 'second'):
        r.setup('remote', 'add', name, '.')
    r.setup('config', 'remotes.team', 'first second')
    r.setup('config', 'branch.main.remote', 'first')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('config', 'branch.autoSetupRebase', 'always')
    config = r.root/'.git/config'
    saved = config.read_bytes()
    for args in [('--multiple', 'first'), ('team',), ('--all',), ('--multiple', 'second', 'first')]:
        r.setup('commit', '-qm', 'advance', '--allow-empty')
        yield step('fetch', '--set-upstream', '--jobs=1', *args)
        assert config.read_bytes() == saved
        assert r.setup('rev-parse', 'first/main') == r.setup('rev-parse', 'HEAD')
        if args != ('--multiple', 'first'):
            assert r.setup('rev-parse', 'second/main') == r.setup('rev-parse', 'HEAD')


def fetch_staged_upstream(r):
    seed(r)
    (r.root/'.git/modules').mkdir()
    r.setup('branch', 'incoming')
    r.setup('remote', 'add', 'up', '.')
    receipt = r.write('.git/FETCH_HEAD', b'original\n')
    for args in [('main', 'incoming'), ('main:refs/remotes/up/copy',), ('--no-set-upstream', 'main')]:
        yield step('fetch', '-q', '--no-write-fetch-head', '--set-upstream', 'up', *args)
        assert r.call(r.git, ['config', 'branch.main.remote'])[0] == 1
        assert receipt.read_bytes() == b'original\n'
    yield step('fetch', '--no-write-fetch-head', '--set-upstream', 'up', 'HEAD')
    assert r.setup('config', 'branch.main.merge') == b'HEAD\n'
    assert receipt.read_bytes() == b'original\n'
    yield step('fetch', '--set-upstream', 'up', 'incoming')
    assert r.setup('config', '--get-all', 'branch.main.merge') == b'refs/heads/incoming\n'
    assert r.setup('rev-parse', 'FETCH_HEAD') == r.setup('rev-parse', '@{upstream}')


def fetch_set_upstream(r):
    seed(r)
    r.setup('tag', '-am', 'old tag', 'annotated')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'foo')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '--bare', '-q', '-b', 'main', '--object-format='+r.algo,
            '--ref-format='+refs, '../bare/.git')
    r.setup('-C', '../bare/.git', 'remote', 'add', 'origin', '../../repo')
    yield step('-C', '../bare/.git', 'fetch', 'origin', '--set-upstream', 'main',
               '+refs/heads/*:refs/remotes/origin/*')
    assert r.setup('-C', '../bare/.git', 'config', 'branch.main.remote').strip() == b'origin'
    r.setup('-C', '../bare/.git', 'rev-parse', '--verify', 'refs/tags/annotated')


def fetch_description(r):
    seed(r)
    r.setup('update-ref', 'refs/others/crazy', 'HEAD')
    r.setup('init', '-q', '-b', 'client', '--object-format='+r.algo, '../description')
    yield step('-C', '../description', 'fetch', '../repo',
               'refs/heads/*:refs/crazyheads/*', 'refs/others/*:refs/heads/*')


def hidden_head(r, detached=False):
    seed(r)
    r.setup('clone', '-q', '--no-hardlinks', '.', '../client')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    if detached:
        r.setup(*client, 'switch', '-q', '--detach')
    r.setup(*client, 'config', 'fetch.hideRefs', 'refs/')
    r.setup(*client, 'config', '--add', 'fetch.hideRefs', 'HEAD')
    oid = r.setup('rev-parse', 'HEAD:a').strip().decode()
    dot = r.base/'client/.git'
    path = f'objects/{oid[:2]}/{oid[2:]}'
    (dot/path).unlink()
    before = r.setup(*client, 'for-each-ref')
    dest = 'refs/test/tip'
    args = (*client, 'fetch', '--no-tags', 'origin', 'main:'+dest)
    yield step(*args)
    assert r.setup(*client, 'for-each-ref') == before
    assert not (dot/'FETCH_HEAD').read_bytes()
    # A visible HEAD is still an independent negative revision.
    r.setup(*client, 'config', '--add', 'fetch.hideRefs', '!HEAD')
    yield step(*args)
    assert r.setup(*client, 'rev-parse', dest) == r.setup('rev-parse', 'HEAD')
    assert (dot/'FETCH_HEAD').read_bytes().startswith(r.setup('rev-parse', 'HEAD').strip()+b'\t')
    (dot/path).write_bytes((r.root/'.git'/path).read_bytes())
    r.setup(*client, 'fsck', '--full', '--strict')


def unrelated_boundary(r):
    seed(r)
    r.write('same/sub/leaf', b'unchanged\n')
    r.setup('add', 'same')
    r.setup('commit', '-qm', 'base tree')
    r.setup('clone', '-q', '--no-hardlinks', '.', '../client')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    # An unrelated commit with exactly the old tree is not a negative parent.
    side = r.setup(*client, 'commit-tree', 'HEAD:', '-m', 'unrelated').strip()
    r.setup(*client, 'update-ref', 'refs/heads/main', side)
    r.setup(*client, 'symbolic-ref', '--delete', 'refs/remotes/origin/HEAD')
    r.setup(*client, 'update-ref', '-d', 'refs/remotes/origin/main')
    oid = r.setup('rev-parse', 'HEAD:same/sub/leaf').strip().decode()
    path = f'objects/{oid[:2]}/{oid[2:]}'
    dot = r.base/'client/.git'
    (dot/path).unlink()
    r.write('a', b'new\n')
    r.setup('commit', '-qam', 'new')
    ids = r.setup('rev-parse', 'HEAD', 'HEAD:', 'HEAD:a')
    r.write('.git/three.pack', r.setup('pack-objects', '--stdout', data=ids))
    r.write('.git/send', b'#!/bin/sh\ncat >/dev/null\ncat three.pack\n').chmod(0o755)
    upload = 'git -c uploadpack.packObjectsHook=./send upload-pack'
    before = r.setup(*client, 'for-each-ref')
    yield step(*client, '-c', 'fetch.unpackLimit=1', 'fetch', '--no-tags', '--upload-pack='+upload,
               'origin', 'main:refs/test/tip')
    assert before == r.setup(*client, 'for-each-ref') and not (dot/'FETCH_HEAD').read_bytes()
    assert not (dot/path).exists() and not list(dot.rglob('*.keep'))
    (dot/path).write_bytes((r.root/'.git'/path).read_bytes())
    yield step(*client, 'fetch', '--no-tags', 'origin', 'main:refs/test/tip')
    assert r.setup(*client, 'rev-parse', 'refs/test/tip') == r.setup('rev-parse', 'HEAD')
    r.setup(*client, 'fsck', '--full', '--strict')


def incomplete_tip(r):
    seed(r)
    r.setup('clone', '-q', '--no-hardlinks', '.', '../client')
    r.write('dir/new', b'new blob\n')
    r.setup('add', 'dir/new')
    r.setup('commit', '-qm', 'new tree')
    for spec in ('HEAD', 'HEAD:', 'HEAD:dir'):
        oid = r.setup('rev-parse', spec).decode().strip()
        path = f'.git/objects/{oid[:2]}/{oid[2:]}'
        r.write('../client/'+path, (r.cwd/path).read_bytes())
    # A valid but empty pack cannot repair the missing blob or advance the ref.
    header = r.setup('bundle', 'create', '-', 'main').split(b'\n\n', 1)[0]
    r.write('../empty.bundle', header + b'\n\n' + r.setup('pack-objects', '--stdout'))
    yield step('-C', '../client', 'fetch', '../empty.bundle', 'main:refs/remotes/origin/main')
    yield step('-C', '../client', 'rev-parse', 'origin/main')
    yield step('-C', '../client', 'fetch', '-q', 'origin')
    yield step('-C', '../client', 'cat-file', 'blob', 'origin/main:dir/new')
    r.setup('-C', '../client', 'fsck', '--full', '--strict')


def external_tree(r, partial=False, shallow=False, referenced=False):
    seed(r)
    r.setup('clone', '-q', '--no-hardlinks', '.', '../client')
    if partial:
        # An unrelated promisor must not bypass verification of the external tree.
        r.setup('-C', '../client', 'config', 'remote.secondary.promisor', 'true')
    r.write('dir/new', b'new blob\n')
    r.setup('add', 'dir/new')
    r.setup('commit', '-qm', 'new tree')
    # The pack links to a stored tree, but the tree's blob was never stored.
    oid = r.setup('rev-parse', 'HEAD:dir').decode().strip()
    path = f'.git/objects/{oid[:2]}/{oid[2:]}'
    r.write('../client/'+path, (r.cwd/path).read_bytes())
    if referenced:
        # Deepening must not stop at a local ref to this incomplete tree.
        r.setup('-C', '../client', 'update-ref', 'refs/remotes/other/tree', oid)
    ids = r.setup('rev-parse', 'HEAD', 'HEAD:')
    r.write('.git/partial.pack', r.setup('pack-objects', '--stdout', data=ids))
    r.write('.git/send-pack', b'#!/bin/sh\ncat >/dev/null\ncat partial.pack\n').chmod(0o755)
    before = r.setup('-C', '../client', 'rev-parse', 'origin/main')
    packs = r.base/'client/.git/objects/pack'
    existing = set(packs.glob('*.idx'))
    upload = 'git -c uploadpack.packObjectsHook=./send-pack upload-pack'
    ref = 'refs/remotes/test/tip'
    args = ['--depth=1', 'origin', 'HEAD:'+ref] if shallow else ['origin']
    yield step('-C', '../client', '-c', 'fetch.unpackLimit=1', 'fetch', '--upload-pack='+upload, *args)
    if shallow:
        assert not r.setup('-C', '../client', 'for-each-ref', ref)
        assert not (r.base/'client/.git/shallow').exists()
    assert set(packs.glob('*.idx')) - existing
    assert (r.base/'client/.git/FETCH_HEAD').read_bytes() == b''
    assert r.setup('-C', '../client', 'rev-parse', 'origin/main') == before


def partial_closure(r, promised, shallow=False):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-q', '--no-local', '--no-checkout', '--filter=blob:none', '.', '../client')
    r.setup('-C', '../client', 'config', 'extensions.partialClone', 'origin')
    assert list((r.base/'client/.git/objects/pack').glob('*.promisor'))
    if not promised:
        r.write('a', b'not in the promisor pack\n')
        r.setup('add', 'a')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    for spec in ('HEAD', 'HEAD:'):
        oid = r.setup('rev-parse', spec).decode().strip()
        path = f'.git/objects/{oid[:2]}/{oid[2:]}'
        if not promised or spec == 'HEAD':
            r.write('../client/'+path, (r.cwd/path).read_bytes())
    ref = 'refs/remotes/test/main'
    if shallow:
        yield step('-C', '../client', 'fetch', '--no-filter', '--depth=1', 'origin', 'main:'+ref)
        blob = r.setup('rev-parse', 'HEAD:a')
        assert blob.strip()+b' missing' in r.setup('-C', '../client', '--no-lazy-fetch', 'cat-file', '--batch-check', data=blob)
    else:
        header = r.setup('bundle', 'create', '-', 'main').split(b'\n\n', 1)[0]
        r.write('../empty.bundle', header + b'\n\n' + r.setup('pack-objects', '--stdout'))
        yield step('-C', '../client', 'fetch', '../empty.bundle', 'main:'+ref)
    names = r.setup('-C', '../client', 'for-each-ref', '--format=%(refname)').splitlines()
    assert (ref.encode() in names) == promised
    r.setup('-C', '../client', '--no-lazy-fetch', 'fsck', '--full')


def stale_promisor_graph(r):
    seed(r)
    oid = r.setup('rev-parse', 'HEAD').decode().strip()
    r.setup('clone', '-q', '--shared', '--no-checkout', '.', '../client')
    r.setup('-C', '../client', 'commit-graph', 'write', '--reachable')
    (r.base/'client/.git/objects/info/alternates').unlink()
    r.setup('-C', '../client', 'config', 'remote.origin.promisor', 'true')
    r.setup('-C', '../client', 'config', 'remote.origin.partialclonefilter', 'blob:none')
    yield step('-C', '../client', 'fetch', 'origin', oid)
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    yield step('-C', '../client', 'cat-file', '-e', oid)


def missing_clone_tip(r):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    blob = r.setup('hash-object', '-w', '--stdin', data=b'not in the pack\n').decode().strip()
    r.setup('tag', 'blob-tip', blob)
    r.write('.git/partial.pack', r.setup('pack-objects', '--stdout', data=r.setup('rev-parse', 'HEAD', 'HEAD:')))
    r.write('.git/send-pack', b'#!/bin/sh\ncat >/dev/null\ncat partial.pack\n').chmod(0o755)
    upload = 'git -c uploadpack.packObjectsHook=./send-pack upload-pack'
    yield step('clone', '-q', '--no-local', '--no-checkout', '--filter=blob:none', '--upload-pack='+upload,
               '.', '../missing-tip')
    assert not (r.base/'missing-tip').exists()


def negotiation_restrict(r):
    seed(r)
    for args in [('--negotiation-restrict=HEAD',), ('--negotiation-restrict', 'HEAD', '--negotiation-tip=main')]:
        yield step('fetch', '--negotiate-only', *args, '.')
    assert not (r.root/'.git/FETCH_HEAD').exists()


def fetch_packets(r, *args):
    import tempfile
    from pathlib import Path
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp).resolve()/'packets'
        r.env['GIT_TRACE_PACKET'] = str(path)
        try:
            yield step(*args)
            return path.read_bytes()
        finally:
            del r.env['GIT_TRACE_PACKET']


def negotiation_common(r, mode):
    clone_source(r)
    first = r.setup('rev-parse', 'HEAD').strip()
    tree = r.setup('rev-parse', 'HEAD:').strip().decode()
    linked = mode in ('parent', 'parent-v0', 'cut', 'skip')
    parents = ['-p', first.decode()] if linked else []
    second = r.setup('commit-tree', tree, *parents, '-m', 'second').strip()
    r.setup('branch', 'aa', second.decode())
    r.setup('branch', 'zz', first.decode())
    r.setup('branch', 'alias', second.decode())
    r.setup('tag', '-am', 'annotated', 'annotated', first.decode())
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    # Keep both objects without local references. Storage alone is not a
    # common mark, even when HEAD points directly to a detached commit.
    r.setup(*c, 'fetch-pack', '--no-progress', '--all', '../repo')
    r.setup('commit', '--allow-empty', '-qm', 'wanted')
    wanted = r.setup('rev-parse', 'HEAD').strip()
    local = r.setup(*c, 'commit-tree', tree, '-m', 'local').strip()
    r.setup(*c, 'branch', 'local', local.decode())
    dot = r.base/'client/.git'
    if mode == 'staged':
        (dot/'modules').mkdir()
    if mode in ('recent', 'shallow', 'older'):
        if mode == 'older':
            r.env['GIT_COMMITTER_DATE'] = '1699999999 +0000'
        parent = r.setup(*c, 'commit-tree', tree, '-p', first.decode(), '-m', 'parent').strip()
        child = r.setup(*c, 'commit-tree', tree, '-p', parent.decode(), '-m', 'child').strip()
        r.setup(*c, 'branch', 'other', child.decode())
        if mode == 'shallow':
            (dot/'shallow').write_bytes(parent+b'\n')
    elif mode == 'detached':
        r.setup(*c, 'update-ref', '--no-deref', 'HEAD', first.decode())
    elif mode != 'orphan':
        # Local name order is the reverse of the remote order.
        r.setup(*c, 'branch', 'a', first.decode())
        r.setup(*c, 'tag', '-am', 'last', 'last', second.decode())
    if mode == 'cut':
        (dot/'shallow').write_bytes(second+b'\n')
    if mode == 'skip':
        r.setup(*c, 'config', 'fetch.negotiationAlgorithm', 'skipping')
    legacy = mode in ('0', '1', 'parent-v0')
    version = '0' if mode == 'parent-v0' else mode if legacy else '2'
    args = ['-c', 'protocol.version='+version, 'fetch', '-q', '--no-auto-maintenance',
            '--recurse-submodules' if mode == 'staged' else '--no-recurse-submodules']
    if mode != 'peeled':
        args.append('--no-tags')
    if mode == 'configured':
        r.setup(*c, 'remote', 'add', 'origin', '../repo')
        r.setup(*c, 'config', 'remote.origin.negotiationRestrict', 'local')
    elif mode != 'all':
        args.append('--negotiation-tip='+('absent' if mode == 'absent' else 'local'))
    if mode == 'depth':
        args.append('--depth=1')
    if mode == 'refetch':
        args.append('--refetch')
    single = legacy or mode in ('prefix', 'peeled', 'depth', 'refetch')
    source = 'origin' if mode == 'configured' else '../repo'
    spec = 'main:refs/remotes/up/main' if single else '+refs/heads/*:refs/remotes/up/*'
    packets = yield from fetch_packets(r, *c, *args, source, spec)
    sent = [line.split(b'fetch> ')[1] for line in packets.splitlines() if b'fetch> ' in line]
    # Only the first window establishes the initial offer order. Later
    # windows repeat ACKs in object-set order, not advertisement order.
    window = sent[:sent.index(b'0000', sent.index(b'command=fetch'))] if not legacy else sent
    haves = [p.split()[1] for p in window if p.startswith(b'have ')]
    common = [second, first]
    if mode in ('orphan', 'detached', 'older', 'shallow', 'prefix', 'depth', 'refetch'):
        common = []
    elif mode in ('recent', 'peeled'):
        common = [first]
    # A common parent is not offered again, but it is still complete.
    offered = [second] if mode in ('parent', 'parent-v0', 'skip') else common
    expected = offered + ([] if mode in ('absent', 'refetch') else [local])
    assert haves == expected, (mode, haves, expected)
    if not single:
        wants = [p.split()[1] for p in window if p.startswith(b'want ')]
        # aa and alias are distinct source names even when their ID is shared.
        assert wants == [oid for oid in (second, second, wanted, first) if oid not in common]
    assert r.setup(*c, 'rev-parse', 'up/main').strip() == wanted
    assert r.setup(*c, 'rev-parse', 'local').strip() == local
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))
    r.setup(*c, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def negotiation_ancestry(r, mode, version='2', *, graft=False):
    clone_source(r)
    tree = r.setup('rev-parse', 'HEAD:').strip().decode()
    client = ('-C', '../client')
    dot = r.base/'client/.git'

    def commit(label, time, *parents, cwd=()):
        r.env['GIT_COMMITTER_DATE'] = str(1700000000+time)+' +0000'
        args = [arg for parent in parents for arg in ('-p', parent)]
        return r.setup(*cwd, 'commit-tree', tree, '-m', label, *args).strip().decode()

    chain = []
    for i in range(6):
        chain.append(commit(str(i), i, *chain[-1:]))
    r.setup('update-ref', 'refs/heads/main', chain[5])
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*client, 'fetch', '-q', '--no-tags', '../repo', 'main')
    local = commit('local', 9, chain[4], cwd=client)
    r.setup(*client, 'branch', 'local', local)
    r.setup(*client, 'config', 'advice.graftFileDeprecated', 'false')
    wanted = commit('wanted', 10, chain[5])
    r.setup('update-ref', 'refs/heads/main', wanted)
    target = chain[4] if mode == 'middle' else local
    if graft:
        parents = [chain[1], chain[3]] if mode == 'merge' else [chain[1]]
        r.write('../client/.git/info/grafts', (' '.join([target, *parents])+'\n').encode())
    elif mode == 'custom':
        r.env['GIT_REPLACE_REF_BASE'] = 'refs/custom/'
        r.setup(*client, 'update-ref', 'refs/custom/'+target, chain[2])
    else:
        r.setup(*client, 'replace', target, chain[2])
    # The logical tip keeps its ID, but its parents and priority come from
    # the replacement body. A physical replacement ref is a separate tip.
    expected = [local, chain[1], chain[0]]
    pack = mode == 'pack'
    args = ['fetch-pack', '--no-progress'] if pack else ['fetch', '-q', '--no-tags', '--negotiation-tip=local']
    if pack and not graft:
        expected.insert(1, chain[2])
    if mode == 'middle':
        expected.insert(1, chain[4])
    elif mode == 'merge':
        expected[1:1] = [chain[3], chain[2]]
    elif mode == 'priority':
        args.append('--negotiation-tip='+chain[4])
        expected = [chain[4], chain[3], local, chain[2], chain[1], chain[0]]
    elif mode == 'probe':
        args.append('--negotiate-only')
    elif mode == 'depth':
        args.append('--depth=4')
    elif mode in ('shallow', 'cut'):
        (dot/'shallow').write_text((local if mode == 'cut' else chain[1])+'\n')
        expected = expected[:1 if mode == 'cut' else 2]
    elif mode == 'skipping':
        r.setup(*client, 'config', 'fetch.negotiationAlgorithm', 'skipping')
        expected = [local, chain[0]]
    elif mode == 'stage':
        (dot/'modules').mkdir()
        args.append('--recurse-submodules')
    elif mode == 'disabled':
        r.setup(*client, 'config', 'core.useReplaceRefs', 'false')
        expected = [local, *reversed(chain[:5])]
    elif mode == 'older':
        # The physical parent is stored, but not COMPLETE through local.
        r.setup('branch', 'older', chain[4])
    before = r.setup(*client, 'for-each-ref')
    receipt = (dot/'FETCH_HEAD').read_bytes()
    args.append('../repo')
    if mode != 'probe':
        args.append('refs/heads/main' if pack else '+refs/heads/*:refs/remotes/up/*')
    trace = yield from fetch_packets(r, *client, '-c', 'protocol.version='+version, *args)
    prefix = b'fetch-pack> have ' if pack else b'fetch> have '
    offered = [line.split(prefix)[1].decode() for line in trace.splitlines() if prefix in line]
    assert offered == expected, (mode, offered, expected)
    if mode == 'probe' or pack:
        assert r.setup(*client, 'for-each-ref') == before and (dot/'FETCH_HEAD').read_bytes() == receipt
    else:
        assert r.setup(*client, 'rev-parse', 'up/main').strip().decode() == wanted
    assert r.setup(*client, 'rev-parse', 'local').strip().decode() == local
    assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    r.setup(*client, '--no-lazy-fetch', '--no-replace-objects', 'fsck', '--full', '--strict')


def common_frontier(r, mode, version='2'):
    clone_source(r)
    tree = r.setup('rev-parse', 'HEAD:').strip().decode()
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    chain = []
    for i in range(7):
        r.env['GIT_COMMITTER_DATE'] = str(1700000000+i)+' +0000'
        parents = ['-p', chain[-1]] if chain else []
        chain.append(r.setup('commit-tree', tree, '-m', str(i), *parents).strip().decode())
    r.setup('update-ref', 'refs/heads/main', chain[6])
    r.setup(*c, 'fetch', '-q', '--no-tags', '../repo', 'main')
    r.setup('branch', 'shared', chain[6])
    r.env['GIT_COMMITTER_DATE'] = '1700000010 +0000'
    wanted = r.setup('commit-tree', tree, '-m', 'want', '-p', chain[6]).strip().decode()
    r.setup('update-ref', 'refs/heads/main', wanted)
    # Only 6 is advertised as common. A queued ancestor can remain an
    # offer even though the common frontier suppresses its own parents.
    tips = [6, 0]
    expected = [6, 0]
    flags = []
    if mode == 'bridge':
        tips = expected = [6, 4, 2, 0]
    elif mode == 'all':
        tips = range(7)
        expected = [6, 4]
    elif mode == 'gap':
        tips = expected = [6, 3]
    elif mode == 'include':
        flags.append('--negotiation-include='+chain[4])
        expected = [4, 6, 0]
    elif mode in ('early', 'late', 'cut', 'skip-early', 'skip-late', 'stored', 'skip-stored'):
        early = mode.endswith('early')
        r.env['GIT_COMMITTER_DATE'] = '1700000009 +0000' if early else '1700000001 +0000'
        local = r.setup(*c, 'commit-tree', tree, '-p', chain[3], '-m', 'local').strip().decode()
        chain.append(local)
        r.setup(*c, 'branch', 'local', local)
        expected = [7, 6, 3, 0] if early else [6, 7, 0]
        if mode in ('cut', 'stored', 'skip-stored'):
            (r.base/'client/.git/shallow').write_text(chain[4]+'\n')
            expected = [6, 7, 3, 2, 1, 0]
            if mode != 'cut':
                # Stored and advertised, but outside the recent COMPLETE walk.
                r.setup('branch', 'older', chain[2])
                if mode == 'skip-stored':
                    expected = [6, 7, 0, 2, 1]
        if mode.startswith('skip-'):
            r.setup(*c, 'config', 'fetch.negotiationAlgorithm', 'skipping')
            if early:
                # Parsed dates win over newly discovered parents. A popped
                # parent cannot suppress a later offer via a second path.
                expected = [7, 6, 0, 2, 1]
    for i in tips:
        r.setup(*c, 'branch', 't'+str(i), chain[i])
    trace = yield from fetch_packets(r, *c, '-c', 'protocol.version='+version, 'fetch', '-q', '--no-tags',
                                     '--no-auto-maintenance', *flags, '../repo', '+refs/heads/*:refs/remotes/up/*')
    sent = [line.split(b'fetch> ')[1] for line in trace.splitlines() if b'fetch> ' in line]
    if version == '2':
        sent = sent[:sent.index(b'0000', sent.index(b'command=fetch'))]
    actual = [chain.index(line.split()[1].decode()) for line in sent if line.startswith(b'have ')]
    assert actual == expected, (mode, actual, expected)
    assert r.setup(*c, 'rev-parse', 'up/main', 'up/shared').decode().splitlines() == [wanted, chain[6]]
    assert not list((r.base/'client/.git').rglob('*.lock'))
    r.setup(*c, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def negotiation_aliases(r, version, depth=False):
    clone_source(r)
    r.setup('branch', 'first')
    r.setup('branch', 'second')
    old = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'next')
    tip = r.setup('rev-parse', 'HEAD').strip()
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    opts = ['--depth=1'] if depth else []
    # Two distinct sources point to old; two destinations of main share one want.
    trace = yield from fetch_packets(r, *c, '-c', 'protocol.version='+version, 'fetch', '-q', '--no-tags',
                                     *opts, '../repo', 'second:refs/heads/b', 'main:refs/heads/n',
                                     'main:refs/heads/m', 'first:refs/heads/a')
    wants = [line.split(b'fetch> want ')[1].split()[0] for line in trace.splitlines() if b'fetch> want ' in line]
    assert wants == [old, tip, old], wants
    assert r.setup(*c, 'rev-parse', 'a', 'b', 'm', 'n').splitlines() == [old, old, tip, tip]
    r.setup(*c, 'fsck', '--full', '--strict')


def negotiation_tip_order(r, mode):
    clone_source(r)
    r.setup('branch', 'old')
    r.setup('commit', '--allow-empty', '-qm', 'new')
    tip, base = r.setup('rev-parse', 'HEAD', 'old').splitlines()
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*c, 'fetch', '-q', '--no-tags', '../repo', 'old:refs/heads/base')
    r.setup(*c, 'switch', '-q', 'base')
    tree = r.setup(*c, 'rev-parse', 'HEAD:').strip().decode()
    legacy = mode in ('0', '1', 'depth')
    ids = []
    for i in range(5):
        if legacy:
            r.env['GIT_COMMITTER_DATE'] = f'{1700000000+i%3} +0000'
        oid = r.setup(*c, 'commit-tree', tree, '-m', str(i)).strip()
        r.setup(*c, 'branch', f'tip{i}', oid.decode())
        ids.append(oid)
    version = '0' if mode == 'depth' else mode if legacy else '2'
    args = ['-c', 'protocol.version='+version]
    if mode == 'pack':
        args.extend(['fetch-pack', '--no-progress', '../repo', 'refs/heads/main'])
    else:
        args.extend(['fetch', '-q', '--no-tags', '--no-auto-maintenance'])
        if mode == 'tags':
            r.setup(*c, 'tag', '-am', 'inner', 'inner', 'tip3')
            r.setup(*c, 'tag', '-am', 'outer', 'outer', 'inner')
            args.extend('--negotiation-tip='+s for s in ('outer', 'tip2', 'tip3', 'inner', 'base', 'tip0'))
        if legacy:
            r.setup(*c, 'branch', 'aaa', 'tip3')
            if mode == 'depth':
                args.append('--depth=2')
            else:
                args.append('--negotiation-include=tip0')
        args.extend(['../repo', 'main:refs/remotes/up/main'])
    packets = yield from fetch_packets(r, *c, *args)
    sent = [line.split(b'> have ')[1] for line in packets.splitlines() if b'> have ' in line]
    if mode == 'tags':
        # The first spelling survives peeling, even when a later alias points directly to it.
        expected = [ids[3], ids[2], base, ids[0]]
    elif mode == 'depth':
        # A depth request cannot treat the advertised old tip as complete.
        expected = [ids[2], ids[1], ids[4], ids[3], base, ids[0]]
    elif legacy:
        # Include first, then newest dates. The known common ref precedes local ties.
        expected = [ids[0], ids[2], ids[1], ids[4], base, ids[3]]
    else:
        expected = [base, *ids]
    assert sent == expected, (sent, expected)
    if mode != 'pack':
        assert r.setup(*c, 'rev-parse', 'up/main').strip() == tip
    r.setup(*c, 'fsck', '--full', '--strict')


def negotiation_order(r, mode):
    from tempfile import NamedTemporaryFile
    tree = r.setup('mktree').strip().decode()
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')

    def root(i, *prefix):
        ident = f'x <x@example.org> {1700000000+i} +0000'
        body = f'tree {tree}\nauthor {ident}\ncommitter {ident}\n\nx\n'.encode()
        oid = r.setup(*prefix, 'hash-object', '-w', '-t', 'commit', '--stdin', data=body).strip()
        r.setup(*prefix, 'update-ref', f'refs/heads/t{i}', oid.decode())
        return oid

    def packets(data, prefix):
        return [line.split(prefix)[1] for line in data.splitlines() if prefix in line]

    r.setup('symbolic-ref', 'HEAD', 'refs/heads/t0')
    fetch = ('-c', 'protocol.version=2', 'fetch')
    ids = []
    if mode == 'tips':
        for i in range(16):
            ids.append(root(i))
            if len(ids) in (3, 4, 6, 7, 12, 13, 16):
                trace = yield from fetch_packets(r, *fetch, '--negotiate-only', '--negotiation-tip=refs/heads/*', '.')
                assert packets(trace, b'fetch> have ') == ids[::-1]
                assert packets(trace, b'fetch< ACK ') == ids[::-1]
        assert receipt.read_bytes() == b'previous\n'
        return

    # Six hits a resize boundary; sixteen overlapping includes must not
    # consume the whole walk window before it reaches the oldest local tip.
    window = mode in ('window', 'legacy-window')
    count = 16 if window else 6
    ids = [root(i) for i in range(count)]
    r.setup('clone', '-q', '--bare', '--no-local', '.', '../peer')
    r.setup('-C', '../peer', 'remote', 'set-url', 'origin', '../repo')
    local = root(-1)
    wanted = root(count, '-C', '../peer')
    include = [f'--negotiation-include=t{i}' for i in range(count)]
    if mode == 'duplicate':
        include.append(include[0])
    # A single probe supplies the host's oidset order for both sets, without
    # assuming the byte order of the object hash or modifying the fixture.
    with NamedTemporaryFile() as oracle:
        r.env['GIT_TRACE_PACKET'] = oracle.name
        try:
            common = r.setup(*fetch, '--negotiate-only', '--negotiation-tip=t0', *include, '../peer').splitlines()
        finally:
            del r.env['GIT_TRACE_PACKET']
        offers = packets(oracle.read(), b'fetch> have ')
    assert sorted(offers) == sorted(common) == sorted(ids)
    tip = 'refs/heads/*' if window else 't-1'
    args = ('--negotiation-tip='+tip, *include, '../peer')
    if mode == 'legacy-window':
        # Unconditional offers count toward the threshold, but only a
        # walked commit triggers the flush. This batch therefore has 17.
        trace = yield from fetch_packets(r, '-c', 'protocol.version=0', 'fetch', '--no-tags', *args,
                                         f'refs/heads/t{count}')
        sent = packets(trace, b'fetch> ')
        assert sent[1:] == [b'0000', *(b'have '+oid for oid in (*offers, local)), b'0000', b'done'], sent
        assert receipt.read_bytes().startswith(wanted+b'\t')
        yield step('fsck', '--full', '--strict', '--no-dangling')
    elif mode in ('fetch', 'window'):
        trace = yield from fetch_packets(r, *fetch, '--no-tags', *args, f'refs/heads/t{count}')
        assert packets(trace, b'fetch> have ') == [*offers, local, *common, *offers]
        assert packets(trace, b'fetch< ACK ') == offers
        assert receipt.read_bytes().startswith(wanted+b'\t')
        yield step('fsck', '--full', '--strict', '--no-dangling')
    else:
        trace = yield from fetch_packets(r, *fetch, '--negotiate-only', *args)
        assert packets(trace, b'fetch> have ') == [*offers, local, *offers]
        assert packets(trace, b'fetch< ACK ') == offers*2
        assert receipt.read_bytes() == b'previous\n'
        assert b'fetch> want ' not in trace


def negotiation_probe(r):
    seed(r)
    r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('fetch', '--negotiate-only')
    r.setup('clone', '--bare', '-q', '.', '../peer')
    r.setup('-C', '../peer', 'remote', 'set-url', 'origin', '../repo')
    r.setup('remote', 'add', 'up', '../peer')
    yield step('fetch', '--negotiate-only', '--negotiation-include=HEAD', 'up')
    r.setup('config', 'remote.up.negotiationRestrict', 'HEAD')
    yield step('fetch', '--negotiate-only')
    root = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'local')
    local = r.setup('rev-parse', 'HEAD').strip()
    r.setup('config', 'remote.up.negotiationInclude', 'HEAD')
    for flags, expected in [((), [local, root]), (('--negotiation-include', 'HEAD^'), [root])]:
        packets = yield from fetch_packets(r, 'fetch', '--quiet', '--negotiate-only', '--negotiation-tip=HEAD^',
                                           *flags, 'up')
        assert packets.count(b'fetch> have ') == len(expected)
        assert all(b'fetch> have '+oid in packets for oid in expected)
        assert b'fetch> want ' not in packets
    r.setup('config', '--unset', 'remote.up.negotiationInclude')
    packets = yield from fetch_packets(r, 'fetch', '--dry-run', '--negotiate-only', '--negotiation-tip=missing', 'up')
    assert packets.count(b'fetch> wait-for-done') == 1 and b'fetch> have ' not in packets
    assert (r.root/'.git/FETCH_HEAD').read_bytes() == b'previous\n'
    assert not r.setup('for-each-ref', 'refs/remotes')


def negotiation_probe_selection(r):
    seed(r)
    r.write('.git/FETCH_HEAD', b'previous\n')
    r.setup('remote', 'add', 'origin', '.')
    r.setup('remote', 'add', 'other', '.')
    args = ('fetch', '--negotiate-only', '--negotiation-tip=HEAD')
    yield step('-c', 'fetch.all=true', *args)
    yield step(*args, '--multiple', 'origin', 'other')
    yield step(*args, '--all')
    r.setup('config', 'remote.other.skipFetchAll', 'true')
    yield step(*args, '--all')
    yield step(*args, '-v', '--atomic', '--no-write-fetch-head', 'origin', 'main')
    assert (r.root/'.git/FETCH_HEAD').read_bytes() == b'previous\n'
    assert not r.setup('for-each-ref', 'refs/remotes')


def negotiation_probe_options(r, mode):
    seed(r)
    root = r.setup('rev-parse', 'HEAD').strip()
    r.setup('clone', '-q', '--bare', '.', '../peer')
    r.setup('-C', '../peer', 'remote', 'set-url', 'origin', '../repo')
    r.setup('remote', 'add', 'up', '../peer')
    r.setup('config', 'remote.up.serverOption', 'probe')
    r.setup('config', 'fetch.recurseSubmodules', 'true')
    r.setup('update-ref', 'refs/remotes/up/stale', 'HEAD')
    r.setup('commit', '--allow-empty', '-qm', 'local')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    if mode == 'unshallow':
        r.write('.git/shallow', root+b'\n')
    git = r.root/'.git'

    def resources():
        return (r.setup('for-each-ref'), receipt.read_bytes(), (git/'config').read_bytes(),
                (git/'shallow').read_bytes() if (git/'shallow').exists() else None,
                sorted(p.name for p in (git/'objects/pack').iterdir()), (git/'objects/info/commit-graphs').exists())

    before = resources()
    args = ('fetch', '--negotiate-only', '--negotiation-tip=HEAD')
    flags = {
        'publication': [('-afptPku', '--atomic', '--write-fetch-head', '--set-upstream'),
                        ('--prefetch', '--refetch', '--prune', '--no-show-forced-updates', '--porcelain'),
                        ('--jobs=2', '--progress', '--write-commit-graph', '--auto-maintenance'),
                        ('--recurse-submodules-default=on-demand', '--submodule-prefix=child/'),
                        ('--refmap=refs/heads/*:refs/probe/*', '--refmap='),
                        ('--all', '--upload-pack=git-upload-pack')],
        'transfer': [('--depth=1', '--shallow-exclude=HEAD', '--update-shallow'),
                     ('--shallow-since=2023-01-01', '--deepen=2'), ('--filter=auto',),
                     ('--filter=tree:0', '--filter=blob:none'), ('--filter=blob:none', '--no-filter')],
        'unshallow': [('--unshallow', '--filter=blob:none'), ('--deepen=3', '--update-shallow')],
    }[mode]
    for options in flags:
        tail = () if '--all' in options else ('up', 'main:refs/heads/copy')
        packets = yield from fetch_packets(r, *args, *options, *tail)
        assert packets.count(b'fetch> wait-for-done') == 1 and b'fetch> server-option=probe' in packets
        assert b'fetch> have '+root in packets
        for field in (b'want ', b'filter ', b'shallow ', b'deepen', b'command=ls-refs'):
            assert b'fetch> '+field not in packets, (options, field)
        assert resources() == before, options


def negotiation_probe_errors(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for flags in [('--refmap=bad..name', '--depth=0'), ('--depth=0', '--recurse-submodules'),
                  ('--porcelain', '--recurse-submodules=on-demand'), ('--unshallow',),
                  ('--filter=auto', '--filter=tree:0'), ('--depth=2', '--deepen=1'),
                  ('--depth=invalid',), ('--depth=09',), ('--depth=02x',), ('--depth=0x10',)]:
        trace = r.base/'probe-packets'
        trace.write_bytes(b'')
        r.env['GIT_TRACE_PACKET'] = str(trace)
        try:
            yield step('fetch', '--negotiate-only', '--negotiation-tip=HEAD', *flags, 'up')
        finally:
            del r.env['GIT_TRACE_PACKET']
        assert not trace.read_bytes(), flags
    for version in ('0', '1'):
        yield step('-c', 'protocol.version='+version, 'fetch', '--negotiate-only', '--negotiation-tip=HEAD',
                   '--prune', '--tags', 'up')
    assert receipt.read_bytes() == b'previous\n' and not r.setup('for-each-ref', 'refs/remotes')


def negotiation_probe_overlap(r):
    seed(r)
    root = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'shared')
    shared = r.setup('rev-parse', 'HEAD').strip()
    r.setup('clone', '-q', '--bare', '.', '../peer')
    r.setup('-C', '../peer', 'remote', 'set-url', 'origin', '../repo')
    r.setup('commit', '--allow-empty', '-qm', 'local')
    local = r.setup('rev-parse', 'HEAD').strip()
    for tip, expected in [('HEAD', [shared, local]), ('HEAD^', [shared])]:
        packets = yield from fetch_packets(r, 'fetch', '--negotiate-only', '--negotiation-tip='+tip,
                                           '--negotiation-include=HEAD^', '--negotiation-include=HEAD^', '../peer')
        assert packets.count(b'fetch> have ') == len(expected)
        assert all(b'fetch> have '+oid in packets for oid in expected)
        assert b'fetch> have '+root not in packets and b'fetch> want ' not in packets


def fetch_depth_radix(r):
    seed(r)
    for i in range(10):
        r.setup('commit', '--allow-empty', '-qm', str(i))
    client = ('-C', '../short')
    r.setup('clone', '-q', '--no-local', '--depth=1', '.', '../short')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    for depth, count in [('010', 8), (' +011', 9), ('+10', 10)]:
        packets = yield from fetch_packets(r, *client, 'fetch', '-q', '--depth='+depth, 'origin')
        assert b'fetch> deepen '+str(count).encode() in packets
        assert int(r.setup(*client, 'rev-list', '--count', 'origin/main')) == count
        r.setup(*client, 'fsck', '--full', '--strict')


def probe_capabilities(r):
    seed(r)
    root = r.setup('rev-parse', 'HEAD').strip()
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    r.write('send', b'''#!/usr/bin/env python3
import sys
from pathlib import Path
sys.stdout.buffer.write(Path('input').read_bytes())
sys.stdout.buffer.flush()
# Consume at most one request, so an unexpected round cannot stall the test.
while header := sys.stdin.buffer.read(4):
    size = int(header, 16)
    if size == 0:
        break
    if size > 4:
        sys.stdin.buffer.read(size-4)
''').chmod(0o755)

    def section(*lines):
        return b''.join(b'%04x' % (len(line)+5)+line+b'\n' for line in lines)+b'0000'

    for capability, reply in [(b'ls-refs', None), (b'fetch', None), (b'fetch=shallow', None),
                              (b'fetch=filter wait-for-done-more', None), (b'fetch=wait-for-done', b'ready'),
                              (b'fetch=shallow wait-for-done filter', b'ACK '+root)]:
        data = section(b'version 2', b'object-format='+r.algo.encode(), capability)
        if reply:
            data += section(b'acknowledgments', reply)
        r.write('input', data)
        packets = yield from fetch_packets(r, 'fetch', '--upload-pack=./send', '--negotiate-only',
                                           '--negotiation-tip=HEAD', '.')
        assert packets.count(b'fetch> command=fetch') == int(bool(reply)), capability
        assert packets.count(b'fetch> have '+root) == int(bool(reply)), capability
        assert b'fetch> want ' not in packets and receipt.read_bytes() == b'previous\n'


def probe_coverage(r, mode):
    import json
    from tempfile import NamedTemporaryFile
    seed(r)
    root = r.setup('rev-parse', 'HEAD').strip()
    tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    r.setup('clone', '-q', '--bare', '.', '../peer')
    r.setup('-C', '../peer', 'remote', 'set-url', 'origin', '../repo')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')

    def commit(*parents):
        args = [arg for parent in parents for arg in ('-p', parent.decode())]
        return r.setup('commit-tree', tree, *args, '-m', 'local').strip()

    # An ACK can cover a tip even if the queue hasn't offered the whole path yet.
    chain = [commit(root) if mode == 'linear' else commit()]
    for _ in range(21):
        chain.append(commit(chain[-1]))
    chain.reverse()
    r.setup('branch', 'long', chain[0].decode())
    args = ['--negotiation-tip=long']
    if mode == 'merge':
        joined = commit(root, chain[0])
        r.setup('branch', 'joined', joined.decode())
        args = ['--negotiation-tip=joined', '--negotiation-tip=joined']
        expected = [[joined, root, *chain[:14]]]
    elif mode == 'linear':
        args.append('--negotiation-tip=HEAD')
        expected = [[chain[0], root, *chain[1:15]]]
    else:
        args.append('--negotiation-include=HEAD')
        expected = [[root, *chain[:16]], [root, *chain[16:]], [root]]
    with NamedTemporaryFile() as trace:
        r.env.update(GIT_TRACE2_EVENT=trace.name, GIT_TRACE2_EVENT_NESTING='8')
        try:
            packets = yield from fetch_packets(r, '-c', 'fetch.negotiationAlgorithm=consecutive', 'fetch',
                                               '--negotiate-only', *args, '../peer')
        finally:
            del r.env['GIT_TRACE2_EVENT'], r.env['GIT_TRACE2_EVENT_NESTING']
        events = [e for e in map(json.loads, trace) if e.get('category') == 'negotiate_using_fetch'
                  and e['event'] == 'data']
    sent = []
    for packet in packets.splitlines():
        if b'fetch> wait-for-done' in packet:
            sent.append([])
        if b'fetch> have ' in packet:
            sent[-1].append(packet.split(b'fetch> have ')[1])
    assert sent == expected, sent
    added = [len(row)-int(mode == 'isolated') for row in sent]
    for key, values in [('total_rounds', [len(sent)]), ('haves_added', added), ('in_vain', added)]:
        assert [int(e['value']) for e in events if e['key'] == key] == values, events
    assert b'fetch> want ' not in packets and receipt.read_bytes() == b'previous\n'


def negotiation_shallow_probe(r):
    seed(r)
    root = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'boundary')
    boundary = r.setup('rev-parse', 'HEAD').strip()
    r.setup('clone', '--bare', '-q', '.', '../peer')
    r.setup('-C', '../peer', 'remote', 'set-url', 'origin', '../repo')
    r.setup('commit', '--allow-empty', '-qm', 'local')
    # The parent still exists locally. A probe must honor the boundary anyway.
    r.write('.git/shallow', boundary+b'\n')
    for algorithm in ('consecutive', 'skipping'):
        packets = yield from fetch_packets(r, '-c', 'fetch.negotiationAlgorithm='+algorithm, 'fetch',
                                           '--negotiate-only', '--negotiation-tip=HEAD', '../peer')
        assert b'fetch> have '+boundary in packets and b'fetch> have '+root not in packets
        assert b'fetch> want ' not in packets
    assert (r.root/'.git/shallow').read_bytes() == boundary+b'\n'
    assert not (r.root/'.git/FETCH_HEAD').exists()


def negotiation_recursive(r, staged=False):
    seed(r)
    r.env.update(GIT_DEFAULT_HASH=r.algo, GIT_DEFAULT_REF_FORMAT=r.setup('rev-parse', '--show-ref-format').decode().strip())
    r.setup('init', '-q', '-b', 'main', 'sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'parent')
    r.setup('-c', 'protocol.file.allow=always', 'clone', '-q', '--no-local', '--recurse-submodules', '.', '../client')
    parent, child = ('-C', '../client'), ('-C', '../client/sub')
    r.setup(*parent, 'remote', 'set-url', 'origin', '../repo')
    base = r.setup('rev-parse', 'HEAD').strip()
    child_base = r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip()
    r.setup(*child, 'config', 'remote.origin.negotiationRestrict', 'HEAD^')
    for where, label in [(parent, 'parent'), (child, 'child')]:
        r.setup(*where, 'commit', '--allow-empty', '-qm', 'private '+label)
    r.setup(*child, 'branch', 'private')
    private = r.setup(*child, 'rev-parse', 'HEAD').strip()
    extra = r.setup(*parent, 'rev-parse', 'HEAD').strip()
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'next child')
    r.setup('commit', '--allow-empty', '-qm', 'next parent')
    packets = yield from fetch_packets(r, *parent, 'fetch', '--recurse-submodules', '--negotiation-tip=HEAD^',
                                       '--negotiation-include=HEAD', 'origin')
    for oid in (base, child_base, extra):
        assert b'fetch> have '+oid in packets, oid
    assert b'fetch> have '+private not in packets
    for where, source in [(parent, ()), (child, ('-C', 'sub'))]:
        assert r.setup(*where, 'rev-parse', 'origin/main') == r.setup(*source, 'rev-parse', 'HEAD')
        r.setup(*where, 'fsck', '--full', '--strict')
    # A gitlink not advertised by name forces the child's separate by-ID request.
    if staged:
        (r.base/'client/.git/modules/sub/modules').mkdir(exist_ok=True)
    hidden = sorted(r.setup('-C', 'sub', 'commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', label).strip()
                    for label in ('first hidden', 'second hidden'))
    for oid in (hidden[1], hidden[0], hidden[1]):
        r.setup('update-index', '--cacheinfo', '160000,'+oid.decode()+',sub')
        r.setup('commit', '-qm', 'new gitlink')
    r.setup(*child, 'config', 'remote.origin.serverOption', 'child')
    packets = yield from fetch_packets(r, *parent, 'fetch', '--recurse-submodules', '-oparent', 'origin')
    # Parent listing and fetch, child listing, then the child's by-ID listing and fetch.
    assert fetch_server_values(packets) == [b'parent']*2 + [b'child']*3
    assert b'fetch> have '+child_base in packets and b'fetch> have '+private not in packets
    for oid in hidden:
        assert b'fetch> want '+oid in packets
        r.setup(*child, 'cat-file', '-e', oid.decode())
    receipt = (r.base/'client/.git/modules/sub/FETCH_HEAD').read_bytes()
    assert [row.split(b'\t')[0] for row in receipt.splitlines()] == hidden
    assert r.setup(*child, 'rev-parse', 'FETCH_HEAD').strip() == hidden[0]
    assert r.setup(*child, 'rev-parse', 'origin/main') == r.setup('-C', 'sub', 'rev-parse', 'HEAD')


def legacy_walk(r, mode, version='0', *, partial=True, long=False):
    import json
    from tempfile import NamedTemporaryFile
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    if partial and mode in ('filter', 'skip-filter'):
        r.setup(*c, 'fetch', '-q', '--filter=blob:none', '--no-write-fetch-head', '../repo', 'main')
    else:
        r.setup(*c, 'fetch-pack', '--no-progress', '--all', '../repo')
    base = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'wanted')
    wanted = r.setup('rev-parse', 'HEAD').strip()
    # A single local tip can fill multiple windows. Keep the shared base
    # unadvertised so it must be found by walking, not by matching names.
    count = {'window': 15, 'include-window': 15, 'tail': 17, 'pipeline': 31, 'grow': 63, 'ready': 40}.get(mode, 6)
    if long:
        count = 33 if mode == 'pack-depth' else 17
    stream = bytearray()
    for i in range(count):
        stream.extend(f'commit refs/heads/local\ncommitter A <a@example.org> {1700000001+i} +0000\ndata 1\nx\n'.encode())
        if not i:
            stream.extend(b'from '+base+b'\n')
        stream.extend(b'\n')
    r.setup(*c, 'fast-import', '--quiet', data=bytes(stream))
    chain = r.setup(*c, 'rev-list', 'local').splitlines()
    assert len(chain) == count+1 and chain[-1] == base
    expected = chain
    opts = []
    dot = r.base/'client/.git'
    if mode in ('depth', 'pack-depth', 'advertised'):
        # An advertised side branch stops the ordinary walk, but not a
        # deepening request for main. The server does not cut this side.
        r.setup(*c, 'push', '-q', '../repo', 'local~3:refs/heads/share')
        if mode == 'advertised':
            expected = chain[:4]
    if mode in ('ready', 'cut', 'pack-cut', 'include'):
        # Hide the shared commit behind a remote tip. It is the only
        # common offer reachable before the cut or unconditional include.
        distance = {'include': 2, 'ready': 3}.get(mode, 4)
        r.setup(*c, 'push', '-q', '../repo', f'local~{distance}:refs/heads/share')
        r.setup('switch', '-q', 'share')
        r.setup('commit', '-qm', 'hide shared tip', '--allow-empty')
    if mode == 'ready' or long and mode == 'pack-depth':
        # A first-window ACK can stop the third window, not the second.
        expected = chain[:32]
    if mode in ('cut', 'pack-cut'):
        (dot/'shallow').write_bytes(chain[4]+b'\n')
        expected = chain[:5]
    if mode in ('depth', 'pack-depth', 'pack-combined', 'cut-depth'):
        opts.append('--depth=2')
    if mode in ('filter', 'pack-filter', 'skip-filter', 'pack-combined'):
        opts.append('--filter=blob:none')
    if mode in ('cut-depth', 'no-common', 'pack-no-common', 'keep', 'pack-keep', 'stage', 'stage-keep'):
        (dot/'shallow').write_bytes(chain[-2]+b'\n')
        expected = chain[:-1]
        if mode.endswith('keep'):
            opts.append('--keep')
        if mode == 'pack-keep':
            # A single -k with limit zero avoids a process-specific .keep receipt.
            r.setup(*c, 'config', 'fetch.unpackLimit', '0')
        if mode.startswith('stage'):
            (dot/'modules').mkdir()
            opts.append('--recurse-submodules')
    if mode in ('skip', 'skip-filter'):
        r.setup(*c, 'config', 'fetch.negotiationAlgorithm', 'skipping')
        expected = [chain[i] for i in (0, 2, 5, 6)]
    if mode == 'restrict':
        opts.append('--negotiation-tip=local~1')
        expected = chain[1:]
    if mode == 'include':
        opts.append('--negotiation-include=local~2')
        expected = [chain[2], *chain[:2]]
    if mode == 'include-window':
        opts.append('--negotiation-include='+base.decode())
        expected = [base, *chain[:-1]]
    if mode == 'tag':
        r.setup(*c, 'tag', '-am', 'shared', 'tagged', 'local~4')
    original = (dot/'shallow').read_bytes().splitlines() if (dot/'shallow').exists() else []
    pack = mode.startswith('pack')
    cmd = ['fetch-pack', '--no-progress'] if pack else ['fetch', '-q', '--no-tags', '--no-auto-maintenance']
    with NamedTemporaryFile() as events:
        r.env.update(GIT_TRACE2_EVENT=events.name, GIT_TRACE2_EVENT_NESTING='8')
        try:
            trace = yield from fetch_packets(r, *c, '-c', 'protocol.version='+version, *cmd, *opts,
                                             '../repo', 'refs/heads/main')
        finally:
            del r.env['GIT_TRACE2_EVENT'], r.env['GIT_TRACE2_EVENT_NESTING']
        counters = [(e['key'], int(e['value'])) for e in map(json.loads, events)
                    if e.get('category') == 'negotiation_v0_v1' and 'key' in e]
    prefix = b'fetch-pack> ' if pack else b'fetch> '
    sent = [line.split(prefix)[1] for line in trace.splitlines() if prefix in line]
    packets = []
    data = []
    total = 0
    for i, oid in enumerate(expected, 1):
        packets.append(b'have '+oid)
        if i in (16, 32, 64):
            packets.append(b'0000')
            added = (32 if i == 64 else 16) - int(mode == 'include-window')
            total += added
            data.extend([('haves_added', added), ('in_vain', total)])
    first = next(i for i, line in enumerate(sent) if line.startswith(b'have '))
    assert sent[first:] == packets+[b'done'], sent
    if long:
        header = [b'shallow '+oid for oid in original]
        if '--depth=2' in opts:
            header.append(b'deepen 2')
        if '--filter=blob:none' in opts:
            header.append(b'filter blob:none')
        assert sent[0].startswith(b'want '+wanted+b' ')
        assert sent[1:first] == [*header, b'0000'], sent
    assert counters == data+[('total_rounds', len(data)//2)], counters
    assert r.setup(*c, 'rev-parse', 'local').strip() == chain[0]
    if not pack:
        assert r.setup(*c, 'rev-parse', 'FETCH_HEAD').strip() == wanted
    if mode in ('cut', 'pack-cut'):
        assert (dot/'shallow').read_bytes() == chain[4]+b'\n'
    r.setup(*c, 'cat-file', '-e', wanted.decode()+'^{commit}')
    r.setup(*c, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def depth_walk(r, version='2', *, skipping=False):
    clone_source(r)
    r.setup('commit', '--allow-empty', '-qm', 'parent')
    r.setup('commit', '--allow-empty', '-qm', 'shared')
    r.setup('branch', 'share')
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*c, 'fetch', '-q', '../repo', 'share:refs/heads/base')
    r.setup(*c, 'switch', '-q', 'base')
    r.setup(*c, 'commit', '--allow-empty', '-qm', 'client')
    chain = r.setup(*c, 'rev-list', 'HEAD').splitlines()
    r.setup('commit', '--allow-empty', '-qm', 'remote')
    if skipping:
        r.setup(*c, 'config', 'fetch.negotiationAlgorithm', 'skipping')
    trace = yield from fetch_packets(r, *c, '-c', 'protocol.version='+version, 'fetch', '-q', '--no-tags',
                                     '--depth=2', '../repo', 'main', 'share')
    sent = [line.split(b'fetch> ')[1] for line in trace.splitlines() if b'fetch> ' in line]
    # In v2 the first walk precedes the shallow response. In v0/v1 the
    # server has already cut share's parent before the first offer.
    if version == '2':
        start = sent.index(b'command=fetch')
        window = sent[start:sent.index(b'0000', start)]
        assert [p[5:] for p in window if p.startswith(b'have ')] == chain, window
    else:
        expected = chain[:3:2] if skipping else chain[:3]
        assert sent[sent.index(b'0000')+1:] == [*(b'have '+oid for oid in expected), b'done'], sent
    assert chain[2] in (r.base/'client/.git/shallow').read_bytes().splitlines()
    r.setup(*c, 'fsck', '--full', '--strict')


def legacy_deepen(r, mode):
    clone_source(r)
    for i in range(5):
        r.setup('commit', '--allow-empty', '-qm', str(i))
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*c, 'fetch', '-q', '../repo', 'main:refs/heads/base')
    r.setup('commit', '--allow-empty', '-qm', 'new')
    chain = r.setup('rev-list', 'HEAD').splitlines()
    # The parent objects are physically present. Unshallowing affects
    # publication, not the walk through the previously parsed old cut.
    cut = r.base/'client/.git/shallow'
    cut.write_bytes(chain[2]+b'\n')
    if mode == 'noop':
        r.setup(*c, 'config', 'fetch.negotiationAlgorithm', 'noop')
    full = mode == 'full'
    option = '--unshallow' if full else '--deepen=2'
    trace = yield from fetch_packets(r, *c, '-c', 'protocol.version=1', 'fetch', '-q', '--no-tags',
                                     '--no-auto-maintenance', option, '../repo', 'main')
    sent = [line.split(b'fetch> ')[1] for line in trace.splitlines() if b'fetch> ' in line]
    assert sent[0].startswith(b'want '+chain[0]+b' ')
    assert (b'deepen-relative' in sent[0]) == (not full)
    amount = b'2147483647' if full else b'2'
    haves = [] if mode == 'noop' else [b'have '+oid for oid in chain[1:3]]
    assert sent[1:] == [b'shallow '+chain[2], b'deepen '+amount, b'0000', *haves, b'done'], sent
    if full:
        assert not cut.exists()
    else:
        assert cut.read_bytes() == chain[4]+b'\n'
    assert r.setup(*c, 'rev-parse', 'FETCH_HEAD').strip() == chain[0]
    r.setup(*c, 'fsck', '--full', '--strict')


def repair_walk(r, version, pack=False):
    clone_source(r)
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*c, 'fetch-pack', '--no-progress', '--all', '../repo')
    tree = r.setup('rev-parse', 'HEAD:').strip().decode()
    base = r.setup('rev-parse', 'HEAD').strip().decode()
    missing = r.setup(*c, 'commit-tree', tree, '-p', base, '-m', 'shared').strip().decode()
    tip = r.setup(*c, 'commit-tree', tree, '-p', missing, '-m', 'local').strip()
    r.setup(*c, 'branch', 'local', tip.decode())
    r.setup(*c, 'push', '-q', '../repo', 'local~1:refs/heads/share')
    r.setup('switch', '-q', 'share')
    r.setup('commit', '-qm', 'new', '--allow-empty')
    wanted = r.setup('rev-parse', 'HEAD').strip()
    dot = r.base/'client/.git'
    (dot/'objects'/missing[:2]/missing[2:]).unlink()
    cmd = ['fetch-pack', '--no-progress'] if pack else ['fetch', '-q', '--no-tags', '--no-auto-maintenance']
    trace = yield from fetch_packets(r, *c, '-c', 'protocol.version='+version, *cmd, '../repo', 'refs/heads/share')
    prefix = b'fetch-pack> have ' if pack else b'fetch> have '
    assert [line.split(prefix)[1] for line in trace.splitlines() if prefix in line] == [tip]
    assert b'> want '+wanted in trace
    assert r.setup(*c, 'rev-parse', 'local').strip() == tip
    assert r.setup(*c, 'rev-parse', 'local^', wanted.decode()+'^').splitlines() == [missing.encode()]*2
    r.setup(*c, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def negotiation_tagged_ancestors(r):
    seed(r)
    r.setup('tag', 'root')
    r.setup('commit', '-qm', 'middle', '--allow-empty')
    r.setup('tag', 'middle')
    # Put the common tip first, then fill the initial stateful window with
    # unrelated roots. Both older commits are independent negotiation tips.
    stream = b''.join((f'commit refs/heads/side-{i}\ncommitter A <a@example.com> 19000000{i:02d} +0000\n'
                       f'data 2\n{i:02d}\n\n').encode() for i in range(32))
    stream += b'commit refs/heads/main\ncommitter A <a@example.com> 2000000000 +0000\ndata 3\ntip\nfrom refs/tags/middle\n\n'
    r.setup('fast-import', '--quiet', data=stream)
    peer = ('-C', '../peer')
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../peer')
    r.setup(*peer, 'commit', '-qm', 'wanted', '--allow-empty')
    r.setup(*peer, 'fetch', '-q', '--no-tags', '../repo', 'main:common')
    r.setup(*peer, 'checkout', '-q', 'common')
    r.setup(*peer, 'commit', '-qm', 'hide common tip', '--allow-empty')
    tip, middle, root, other = r.setup('rev-parse', 'main', 'middle', 'root', 'side-0').splitlines()
    packets = yield from fetch_packets(r, '-c', 'protocol.version=0', '-c', 'fetch.negotiationAlgorithm=skipping',
                                       'fetch', '--no-tags', '../peer', 'main:incoming')
    assert b'fetch< ACK '+tip+b' common' in packets
    haves = {line.split(b'fetch> have ')[1] for line in packets.splitlines() if b'fetch> have ' in line}
    assert tip in haves and other in haves
    assert not haves.intersection((middle, root)), haves.intersection((middle, root))
    assert r.setup('rev-parse', 'incoming') == r.setup(*peer, 'rev-parse', 'main')
    r.setup('fsck', '--full', '--strict')


def negotiation_objects(r):
    seed(r)
    r.setup('tag', '-am', 'inner', 'inner')
    r.setup('tag', '-am', 'outer', 'outer', 'inner')
    r.setup('tag', '-am', 'blob', 'blob', 'HEAD:a')
    base = r.setup('rev-parse', 'HEAD').strip()
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('commit', '-qm', 'next', '--allow-empty')
    for name, targets, extra, offered in [
            ('noncommit', [('remotes/up/file', 'HEAD:a'), ('remotes/up/tree', 'HEAD:'),
                           ('tags/blob', 'blob')], [], False),
            ('tracking', [('remotes/up/tag', 'outer')], [], True),
            ('tag', [('tags/outer', 'outer'), ('tags/inner', 'inner')], ['--depth=2'], True),
            ('custom', [('custom/tip', 'HEAD^')], [], True),
            ('restricted', [('custom/tip', 'HEAD^')], ['--negotiation-tip=missing'], False),
            ('detached', [], [], False)]:
        client = ['-C', '../'+name]
        r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '--ref-format='+refs, client[1])
        r.setup(*client, 'fetch', '-q', '--no-tags', '../repo', 'refs/tags/outer', 'refs/tags/blob')
        for ref, obj in targets:
            oid = r.setup('rev-parse', obj).decode().strip()
            r.setup(*client, 'update-ref', 'refs/'+ref, oid)
        if name == 'detached':
            r.setup(*client, 'update-ref', '--no-deref', 'HEAD', base.decode())
        packets = yield from fetch_packets(r, *client, 'fetch', '--no-tags', *extra, '../repo',
                                           'main:refs/remotes/new/main')
        haves = [line.split(b'fetch> have ')[1] for line in packets.splitlines() if b'fetch> have ' in line]
        assert haves == ([base] if offered else []), (name, haves)
        assert r.setup(*client, 'rev-parse', 'new/main') == r.setup('rev-parse', 'HEAD')
        r.setup(*client, 'fsck', '--full', '--strict')


def negotiation_alternate(r):
    seed(r)
    base = r.setup('rev-parse', 'HEAD').strip()
    r.setup('tag', '-am', 'alternate', 'only')
    r.setup('clone', '-q', '--bare', '.', '../alt')
    r.setup('-C', '../alt', 'config', 'remote.origin.url', '../repo')
    r.setup('-C', '../alt', 'update-ref', '-d', 'refs/heads/main')
    r.setup('commit', '-qm', 'next', '--allow-empty')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    for name, prefix, args, offered in [
            ('normal', 'refs/tags', [], True),
            ('restricted', 'refs/tags', ['--negotiation-restrict=missing'], True),
            ('depth', 'refs/tags', ['--depth=2'], True),
            ('excluded', 'refs/heads', [], False)]:
        client = ['-C', '../'+name]
        r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '--ref-format='+refs, client[1])
        r.write(client[1]+'/.git/objects/info/alternates', b'../../../alt/objects\n')
        packets = yield from fetch_packets(r, *client, '-c', 'core.alternateRefsPrefixes='+prefix,
                                           'fetch', '--no-tags', *args, '../repo', 'main:refs/heads/new')
        haves = [line.split(b'fetch> have ')[1] for line in packets.splitlines() if b'fetch> have ' in line]
        assert haves == ([base] if offered else []), (name, haves)
        assert r.setup(*client, 'rev-parse', 'new') == r.setup('rev-parse', 'HEAD')
        r.setup(*client, 'fsck', '--full', '--strict')


def refetch_changed(r, staged=False):
    seed(r)
    r.setup('branch', 'stable')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('clone', '-q', '--no-local', '--no-checkout', '--filter=blob:none', '.', '../client')
    r.setup('-C', '../client', 'remote', 'set-url', 'origin', '../repo')
    r.setup('commit', '-qm', 'next', '--allow-empty')
    if staged:
        (r.root/'../client/.git/modules').mkdir()
    packets = yield from fetch_packets(r, '-C', '../client', 'fetch', '--refetch', 'origin')
    wants = [line.split(b'fetch> want ')[1] for line in packets.splitlines() if b'fetch> want ' in line]
    assert wants == [r.setup('rev-parse', 'main').strip()], wants


def pack_include_tag(r, protocol):
    seed(r)
    r.setup('tag', '-a', 'included', '-m', 'included')
    tag = r.setup('rev-parse', 'included').strip().decode()
    r.setup('config', 'uploadpack.allowRefInWant', 'true')
    backend = r.setup('rev-parse', '--show-ref-format').strip().decode()
    for include in (False, True):
        path = '../with-tag' if include else '../without-tag'
        r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '--ref-format='+backend, path)
        client = ('-C', path)
        args = ['-c', 'protocol.version='+protocol, 'fetch-pack', '--no-progress']
        if include:
            args.append('--include-tag')
        packets = yield from fetch_packets(r, *client, *args, '../repo', 'HEAD')
        assert (b'> want-ref HEAD' in packets) == (protocol == '2')
        assert (r.call(r.git, [*client, 'cat-file', '-e', tag])[0] == 0) == include
        assert not r.setup(*client, 'for-each-ref')
        r.setup(*client, 'fsck', '--full', '--strict')


def moving_head(r, staged=False, plumbing=False, mixed=False):
    seed(r)
    original = r.setup('rev-parse', 'HEAD').strip()
    r.setup('config', 'uploadpack.allowRefInWant', 'true')
    r.setup('switch', '-qc', 'next')
    r.write('a', b'new tip\n')
    r.setup('commit', '-qam', 'next')
    moved = r.setup('rev-parse', 'HEAD').strip()
    r.setup('switch', '-q', 'main')
    backend = r.setup('rev-parse', '--show-ref-format').strip().decode()
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '--ref-format='+backend, '../client')
    client = ('-C', '../client')
    git = r.root/'../client/.git'
    if staged:
        (git/'modules').mkdir()
    # Retarget HEAD without moving its advertised branch or the literal tip.
    r.write('../client/move', b'''#!/bin/sh
set -e
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git -C "$1" symbolic-ref HEAD refs/heads/next
exec git upload-pack --stateless-rpc "$@"
''').chmod(0o755)
    expected = [b'want-ref HEAD']
    if plumbing:
        option = '--exec=./move' if mixed else '--upload-pack=./move'
        args = ['fetch-pack', '--no-progress', option, '../repo', 'HEAD']
        if mixed:
            args.append('refs/heads/main')
            expected.append(b'want-ref refs/heads/main')
    else:
        args = ['fetch', '--upload-pack=./move', '../repo', 'HEAD:refs/remotes/up/default']
        if mixed:
            args.extend(['refs/heads/main', original.decode()])
            expected.extend([b'want-ref refs/heads/main', b'want '+original])
    packets = yield from fetch_packets(r, *client, *args)
    wants = [line.split(b'> ', 1)[1] for line in packets.splitlines()
             if b'> want-ref ' in line or b'> want ' in line]
    assert wants == expected, wants
    assert r.setup('rev-parse', 'HEAD').strip() == moved
    assert r.setup(*client, 'cat-file', 'blob', moved.decode()+':a') == b'new tip\n'
    if plumbing:
        assert not (git/'FETCH_HEAD').exists()
        assert not r.setup(*client, 'for-each-ref')
    else:
        assert r.setup(*client, 'rev-parse', 'up/default').strip() == moved
        tips = [line.split(b'\t')[0] for line in (git/'FETCH_HEAD').read_bytes().splitlines()]
        assert tips == ([moved, original, original] if mixed else [moved]), tips
    assert not list((git/'objects/pack').glob('*.keep'))
    r.setup(*client, 'fsck', '--full', '--strict')


def refetch_alias(r, staged=False):
    seed(r)
    r.setup('branch', 'stable')
    r.setup('config', 'uploadpack.allowRefInWant', 'true')
    r.setup('clone', '-q', '--no-local', '.', '../client')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    old = r.setup('rev-parse', 'HEAD')
    r.setup('branch', 'fresh')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    new = r.setup('rev-parse', 'HEAD')
    if staged:
        (r.root/'../client/.git/modules').mkdir()
    # Move both aliases between ls-refs and fetch. Only fresh was selected.
    r.write('../client/move', b'''#!/bin/sh
set -e
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git -C "$1" update-ref refs/heads/stable HEAD
git -C "$1" update-ref refs/heads/fresh HEAD
exec git upload-pack --stateless-rpc "$@"
''').chmod(0o755)
    packets = yield from fetch_packets(r, *client, 'fetch', '--refetch', '--upload-pack=./move', 'origin')
    wants = [line.split(b'fetch> ')[1] for line in packets.splitlines() if b'fetch> want' in line]
    assert wants == [b'want-ref refs/heads/fresh', b'want-ref refs/heads/main'], wants
    assert b'fetch> have ' not in packets
    assert r.setup(*client, 'rev-parse', 'origin/fresh') == new
    assert r.setup(*client, 'rev-parse', 'origin/stable') == old
    assert r.setup('rev-parse', 'stable') == new
    assert not list((r.root/'../client/.git/objects/pack').glob('*.keep'))
    r.setup(*client, 'fsck', '--full', '--strict')


def refetch_sources(r, staged=False):
    seed(r)
    r.setup('branch', 'alias')
    r.setup('clone', '-q', '--no-local', '.', '../client')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    if staged:
        (r.root/'../client/.git/modules').mkdir()
    tip = r.setup('rev-parse', 'HEAD').strip()
    for args, count in [((), 2), (('main', 'main'), 1), (('main', tip.decode()), 2)]:
        packets = yield from fetch_packets(r, *client, 'fetch', '--refetch', 'origin', *args)
        wants = [line.split(b'fetch> want ')[1] for line in packets.splitlines() if b'fetch> want ' in line]
        assert wants == [tip]*count and b'fetch> have ' not in packets, wants
    r.setup('config', 'uploadpack.allowRefInWant', 'true')
    packets = yield from fetch_packets(r, *client, 'fetch', '--refetch', 'origin', 'main', tip.decode())
    wants = [line.split(b'fetch> ')[1] for line in packets.splitlines() if b'fetch> want' in line]
    assert wants == [b'want-ref refs/heads/main', b'want '+tip], wants
    r.setup(*client, 'fsck', '--full', '--strict')


def refetch_repair(r):
    seed(r)
    r.setup('clone', '-q', '--no-hardlinks', '.', '../client')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    git = r.root/'../client/.git'
    (git/'modules').mkdir()
    blob = r.setup('rev-parse', 'HEAD:a').strip().decode()
    (git/'objects'/blob[:2]/blob[2:]).unlink()
    assert r.call(r.git, [*client, 'cat-file', '-e', blob])[0] != 0
    packets = yield from fetch_packets(r, *client, 'fetch', '--refetch', 'origin')
    assert b'fetch> have ' not in packets and b'fetch> want ' in packets
    assert r.setup(*client, 'cat-file', 'blob', blob) == (r.root/'a').read_bytes()
    r.setup(*client, 'fsck', '--full', '--strict')


def fetch_want_order(r, staged=False):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    ids = sorted(r.setup('rev-parse', 'HEAD', 'HEAD^').splitlines(), reverse=True)
    for name, oid in zip(('alpha', 'beta'), ids):
        r.setup('branch', name, oid.decode())
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../client')
    if staged:
        (r.root/'../client/.git/modules').mkdir()
    packets = yield from fetch_packets(r, '-C', '../client', 'fetch', '../repo', 'beta', 'alpha')
    assert [line.split(b'fetch> want ')[1] for line in packets.splitlines() if b'fetch> want ' in line] == ids


def fetch_backfill(r, restricted=False):
    seed(r)
    for i in range(3):
        r.setup('commit', '-qm', str(i), '--allow-empty')
    r.setup('tag', '-am', 'message', 'tag', 'HEAD^')
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../client')
    r.setup('-C', '../client', 'remote', 'add', 'origin', '../repo')
    if restricted:
        r.setup('-C', '../client', 'commit', '--allow-empty', '-qm', 'private')
    restrict = ['--negotiation-tip=missing'] if restricted else []
    packets = yield from fetch_packets(r, '-C', '../client', 'fetch', '--atomic', '--depth=3', *restrict, 'origin')
    if restricted:
        assert b'fetch> have '+r.setup('-C', '../client', 'rev-parse', 'HEAD').strip() not in packets
    assert b'fetch> have '+r.setup('rev-parse', 'HEAD').strip() in packets
    assert r.setup('-C', '../client', 'rev-parse', 'refs/tags/tag') == r.setup('rev-parse', 'tag')


def negotiation_transfer(r):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    r.setup('remote', 'add', 'origin', '../source')
    r.setup('commit', '-qm', 'local', '--allow-empty')
    for value in ('HEAD', '', 'HEAD^'):
        r.setup('config', '--add', 'remote.origin.negotiationRestrict', value)
    for i, args in enumerate(([], ['--negotiation-restrict=HEAD', '--negotiation-tip=missing'])):
        r.setup('-C', '../source', 'commit', '-qm', 'remote'+str(i), '--allow-empty')
        packets = yield from fetch_packets(r, 'fetch', '--no-tags', *args, 'origin')
        local = r.setup('rev-parse', 'HEAD').strip()
        assert (b'fetch> have '+local in packets) == bool(args)
        if not args:
            assert b'fetch> have '+r.setup('rev-parse', 'HEAD^').strip() in packets
    zero = '0' * len(local)
    yield step('fetch', '--negotiation-tip='+zero, 'origin')


def negotiation_include(r):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('remote', 'add', 'origin', '../source')
    for name in ('extra1', 'extra2'):
        r.setup('commit', '--allow-empty', '-qm', name)
        r.setup('tag', name)
    r.setup('config', 'remote.origin.negotiationInclude', 'refs/tags/extra*')
    for version, args in [('2', []), ('2', ['--negotiation-include=extra2']), ('0', ['--negotiation-include=extra2'])]:
        r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'next')
        packets = yield from fetch_packets(r, '-c', 'protocol.version='+version, 'fetch', '--no-tags',
                                           '--negotiation-restrict=HEAD~2', *args, 'origin')
        assert b'fetch> have '+r.setup('rev-parse', 'extra2').strip() in packets
        assert (b'fetch> have '+r.setup('rev-parse', 'extra1').strip() in packets) == (not args)


def negotiation_config(r):
    r.write('.git/FETCH_HEAD', b'old\n')
    yield step('-c', 'fetch.negotiationAlgorithm', 'fetch')
    yield step('-c', 'fetch.negotiationAlgorithm=SKIPPING', 'fetch', '.')
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../bad-config')
    with (r.base/'bad-config/.git/config').open('ab') as file:
        file.write(b'[fetch]\nnegotiationAlgorithm\n')
    yield step('-C', '../bad-config', 'fetch')


def fetch_no_default(r):
    seed(r)
    r.setup('checkout', '--detach', '-q')
    r.setup('remote', 'add', 'upstream', '../missing')
    r.setup('remote', 'add', 'fork', '../also-missing')
    r.write('.git/FETCH_HEAD', b'old\n')
    yield step('fetch', '--append')
    yield step('fetch')


def remote_update(r):
    seed(r)
    for name in ('first', 'other'):
        r.setup('clone', '-q', '.', '../'+name)
        r.setup('-C', '../'+name, 'commit', '--allow-empty', '-qm', name)
        r.setup('remote', 'add', name, '../'+name)
    r.setup('config', 'remote.other.skipDefaultUpdate', 'true')
    yield step('remote', 'update')
    r.setup('config', 'remotes.default', ' \tother  \n first ')
    yield step('remote', 'update', 'default')
    r.setup('config', 'remotes.pair', 'first')
    r.setup('config', '--add', 'remotes.pair', 'other')
    r.setup('update-ref', 'refs/remotes/other/stale', 'HEAD')
    yield step('remote', 'update', '--prune', 'pair')
    yield step('fetch', 'pair')
    yield step('fetch', 'pair', 'main')
    yield step('remote', 'update', 'first', 'other')


def parallel_gate(r, slow, fast):
    # Both servers must be live. Force the second remote to publish first so
    # exact FETCH_HEAD bytes and reftable update indices are reproducible.
    r.env['FAST_HEAD'] = 'refs/remotes/'+fast+'/HEAD'
    for name, role in ((slow, 'slow'), (fast, 'fast')):
        r.setup('config', 'remote.'+name+'.uploadpack', '../'+role+'-gate')
        r.write('../'+role+'-gate', b'''#!/bin/sh
case "$0" in
  */slow-gate) echo started >../slow-start ;;
esac
for i in $(seq 1 250); do
    case "$0" in
      */slow-gate) git rev-parse --verify -q "$FAST_HEAD" >/dev/null && exec git-upload-pack "$1" ;;
      */fast-gate) test -s ../slow-start && exec git-upload-pack "$1" ;;
    esac
    sleep 0.02
done
exit 1
''').chmod(0o755)


def parallel_receipts(r):
    seed(r)
    for name in ('slow', 'fast'):
        r.setup('clone', '-q', '--bare', '.', '../'+name)
        r.setup('-C', '../'+name, 'remote', 'remove', 'origin')
        r.setup('remote', 'add', name, '../'+name)
    parallel_gate(r, 'slow', 'fast')
    yield step('fetch', '--jobs=2', '--multiple', 'slow', 'fast')
    rows = (r.root/'.git/FETCH_HEAD').read_bytes().splitlines()
    assert len(rows) == 2 and rows[0].endswith(b'../fast') and rows[1].endswith(b'../slow'), rows


def fetch_maintenance(r):
    import tempfile
    from pathlib import Path
    seed(r)
    r.setup('remote', 'add', 'source', '.')
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp).resolve()/'trace'
        for flags, expected in [(('--no-auto-maintenance',), 0), ((), 1), (('-q',), 1)]:
            trace.write_bytes(b'')
            r.env['GIT_TRACE'] = str(trace)
            yield step('-c', 'maintenance.auto=true', '-c', 'maintenance.autoDetach=false',
                       'fetch', *flags, 'source')
            del r.env['GIT_TRACE']
            data = trace.read_bytes()
            assert data.count(b'built-in: git maintenance') == expected, data
            if expected:
                quiet = b'--quiet' if flags else b'--no-quiet'
                assert b'maintenance run --auto '+quiet in data, data


def fetch_readonly(r):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'next')
    r.setup('remote', 'add', 'source', '../source')
    dot = r.root/'.git'
    dirs = [dot, dot/'objects', dot/'objects/pack']
    modes = [d.stat().st_mode for d in dirs]
    try:
        for d in dirs:
            d.chmod(0o555)
        yield step('fetch', 'source')
    finally:
        for d, mode in zip(dirs, modes):
            d.chmod(mode)


def fetch_linked_branch(r):
    seed(r)
    r.setup('worktree', 'add', '-qb', 'topic', '../linked')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('fetch', '--atomic', '.', '+main:topic')
    assert not (r.root/'.git/FETCH_HEAD').read_bytes()
    assert r.setup('rev-parse', 'topic') == r.setup('rev-parse', 'main^')


def fetch_renamed_default(r):
    seed(r)
    r.setup('remote', 'add', 'source', '.')
    r.setup('fetch', '-q', 'source')
    r.setup('remote', 'set-head', 'source', 'main')
    r.setup('branch', '-m', 'trunk')
    yield step('fetch', '--prune', '--dry-run', 'source')
    yield step('fetch', '--prune', 'source')
    yield step('pull', '--ff-only', 'source', 'main')


def recursive_policy(r, all_remotes=False):
    seed(r)
    r.env.update(GIT_DEFAULT_HASH=r.algo, GIT_DEFAULT_REF_FORMAT=r.setup('rev-parse', '--show-ref-format').decode().strip())
    r.setup('init', '-q', '-b', 'main', 'sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'parent')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('-c', 'protocol.file.allow=always', 'clone', '-q', '--no-local', '--filter=blob:none',
            '--recurse-submodules', '.', '../client')
    r.setup('clone', '-q', '.', '../other')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    r.setup(*client, 'remote', 'add', 'other', '../other')
    for name, prune, tags in [('origin', 'true', '--no-tags'), ('other', 'false', '--tags')]:
        r.setup(*client, 'config', 'remote.'+name+'.prune', prune)
        r.setup(*client, 'config', 'remote.'+name+'.tagOpt', tags)
        r.setup(*client, 'update-ref', 'refs/remotes/'+name+'/old', 'HEAD')
    assert r.setup(*client, 'config', 'remote.origin.partialclonefilter').strip() == b'blob:none'
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'second')
    r.write('a', b'promised\n')
    r.setup('commit', '-qam', 'update')
    r.setup('tag', 'omit')
    r.setup('-C', '../other', 'tag', 'take')
    flags = ['--all'] if all_remotes else ['--multiple', 'origin', 'other']
    yield step(*client, 'fetch', '--recurse-submodules', *flags)
    assert r.setup(*client, 'tag').splitlines() == [b'take']
    assert r.setup(*client, 'for-each-ref', '--format=%(refname)', 'refs/remotes/*/old').splitlines() == [b'refs/remotes/other/old']
    assert r.setup(*client, 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', '../client/sub', 'rev-parse', 'origin/main') == r.setup('-C', 'sub', 'rev-parse', 'HEAD')
    assert b'?'+r.setup('rev-parse', 'HEAD:a').strip() in r.setup(*client, 'rev-list', '--objects', '--missing=print', 'origin/main')


def fetch_unshallow_guard(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for flags in [('--unshallow',), ('--unshallow', '--depth=1'), ('--depth=1', '--deepen=2'),
                  ('--deepen=-1',), ('--unsh', '--no-dept'), ('--deepen=1', '--unshallow')]:
        yield step('fetch', '--upload-pack=./gate', *flags, 'up')
        assert not (r.root/'called').exists()
        assert receipt.read_bytes() == b'previous\n'
        assert not r.setup('for-each-ref', 'refs/remotes/up')


def fetch_depth_resets(r):
    seed(r)
    for i in range(5):
        r.setup('commit', '--allow-empty', '-qm', str(i))
    client = ('-C', '../short')
    r.setup('clone', '-q', '--no-local', '--depth=1', '.', '../short')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    for flags, count in [(('--depth=0', '--depth', '2'), 2), (('--deepen=0',), 2),
                         (('--depth=5', '--no-depth', '--deep=1'), 3),
                         (('--deepen=2', '--no-deep', '--dept=4'), 4),
                         (('--deepen=-1', '--deepen=0x1'), 5), (('--unsh',), 6)]:
        yield step(*client, 'fetch', '-q', *flags, 'origin')
        assert int(r.setup(*client, 'rev-list', '--count', 'origin/main')) == count
        r.setup(*client, 'fsck', '--full', '--strict')
    assert not (r.base/'short/.git/shallow').exists()


def fetch_long_options(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('update-ref', 'refs/remotes/up/stale', 'HEAD')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('fetch', '--porc', '--no-write-f', '--prune', '--no-prune-t', 'up')
    assert not r.setup('for-each-ref', 'refs/remotes/up/stale')
    assert receipt.read_bytes() == b'previous\n'
    yield step('fetch', 'up', '--app', '--no-ta', '--fo', '--no-for', '--ver', 'main')
    assert receipt.read_bytes().startswith(b'previous\n')
    yield step('fetch', '--multi', '--recurse-submodules', '--no-recurse-submodules', '--q', 'up')
    yield step('fetch', '--al', '--no-al', '--at', '--no-at', '--no-auto-m', '--no-write-c', 'up')
    yield step('fetch', '--recurse-submodules-d', 'yes', '--no-recurse-submodules-d', '--subm', 'child/',
               '--no-subm', '--no-shallow-s', '--no-shallow-e', 'up')


def fetch_long_values(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    packets = yield from fetch_packets(r, 'fetch', '--upl=./gate', '--no-upl', '--ser=one', '--ser', '--ta',
                                       '--jo=1', '--refm=', 'up', 'main')
    assert fetch_server_values(packets) == [b'one', b'--ta']
    assert not (r.root/'called').exists()
    assert not r.setup('for-each-ref', 'refs/remotes/up')
    yield step('fetch', '--upl', 'git-upload-pack', '--ser=old', '--no-ser', '--negotiation-t=HEAD', 'up')
    assert r.setup('rev-parse', 'up/main') == r.setup('rev-parse', 'HEAD')


def fetch_long_errors(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for arg in ['--pr', '--no-pr', '--u', '--rec', '--no-rec', '--negotiation', '--negotiat', '--de',
                '--no-', '--n', '--no-ipv', '--no-refmap', '--no-unshallow', '--no-refetch', '--unknown',
                '--force=x', '--no-tags=x', '--no-upload-pack=x', '--depth', '--deepen=bad', '--shallow-since',
                '--filter', '--upload-pack', '--refmap', '--negotiation-include', '--submodule-prefix']:
        yield step('fetch', '--upload-pack=./gate', 'up', arg)
        assert not (r.root/'called').exists()
        assert receipt.read_bytes() == b'previous\n'


def fetch_strict_options(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for arg in ['--ver', '--pr', '--no-ta', '--ser=one']:
        yield step('fetch', arg, 'up')
        assert receipt.read_bytes() == b'previous\n'
    yield step('fetch', '--prune', '--no-tags', '--recurse-submodules=no', '--end-of-options', 'up')


def fetch_probe_prefixes(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('fetch', '--negotiate-o', '--negotiation-t=HEAD', '-qn', 'up')
    yield step('fetch', '--negotiate-only', '--negotiation-r', 'HEAD', '--negotiation-i=HEAD', '--qui', 'up')
    assert receipt.read_bytes() == b'previous\n'
    assert not r.setup('for-each-ref', 'refs/remotes/up')


def fetch_completion(r):
    seed(r)
    yield step('fetch', '--git-completion-helper')
    yield step('fetch', '--git-completion-helper-all')


def fetch_clusters(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('tag', 'one')
    r.setup('tag', 'stale')
    r.setup('update-ref', 'refs/remotes/up/gone', 'HEAD')
    r.setup('clone', '-q', '--bare', '.', '../peer')
    r.setup('-C', '../peer', 'tag', '-d', 'stale')
    r.setup('-C', '../peer', 'config', 'remote.origin.url', '../repo')
    r.setup('remote', 'set-url', 'up', '../peer')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('fetch', '-aqfpPt', 'up')
    assert receipt.read_bytes().startswith(b'previous\n')
    assert not r.setup('for-each-ref', 'refs/remotes/up/gone', 'refs/tags/stale')
    assert r.setup('rev-parse', 'up/main') == r.setup('rev-parse', 'HEAD')
    yield step('fetch', '-vqn', 'up', '-atn', 'main')
    yield step('fetch', '-qmu', 'up')


def fetch_child_options(r, cases):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    for config, flags, expected in cases:
        r.setup('update-ref', '-d', 'refs/remotes/up/main')
        prefix = ('-c', config) if config else ()
        yield step(*prefix, 'fetch', '--multiple', *flags.split(), 'up')
        subject = r.setup('reflog', 'show', '-1', '--format=%gs', 'up/main')
        action = 'fetch --append --no-auto-gc --no-write-commit-graph '+expected+'up: '
        assert subject.startswith(action.encode()), subject


def fetch_verbosity(r):
    yield from fetch_child_options(r, [
        ('', '-v -v', '-v -v '), ('', '-vvv', '-v -v '), ('', '-vvqv', '-v '),
        ('', '-vq', '-q '), ('', '-q --no-verbose', ''), ('', '-vv --no-quiet', ''),
        ('', '-qv --verbose', '-v -v ')])


def fetch_config_recursion(r):
    yield from fetch_child_options(r, [
        ('fetch.recurseSubmodules=true', '-q', '--recurse-submodules -q '),
        ('fetch.recurseSubmodules=false', '-q', '--no-recurse-submodules -q '),
        ('fetch.recurseSubmodules=on-demand', '-q', '--recurse-submodules=on-demand -q '),
        ('submodule.recurse', '-q', '--recurse-submodules -q '),
        ('submodule.recurse', '-q --no-recurse-submodules', '--no-recurse-submodules -q '),
        ('submodule.recurse', '--porcelain', '--no-recurse-submodules --porcelain ')])


def fetch_server_actions(r):
    yield from fetch_child_options(r, [
        ('', '-q -oone -otwo -p', '--server-option=one --server-option=two --prune -q '),
        ('', '-qpoone -o two', '--server-option=one --server-option=two --prune -q '),
        ('', '-qo=one -o -v', '--server-option==one --server-option=-v -q '),
        ('', '-qoone --no-server-option -olast', '--server-option=last -q ')])


def fetch_job_options(r):
    yield from fetch_child_options(r, [('', flags, '-q ') for flags in
                                      ('-qj1', '-qj 1', '-qj-1', '-qj1k', '-q --jobs=0x2', '-qj2 --no-jobs')])


def fetch_option_resets(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    yield step('fetch', '--upload-pack=./gate', '--no-upload-pack', '--dry-run', '--no-dry-run',
               '--set-upstream', '--no-set-upstream', '-kf', '--no-keep', '--no-force', 'up')
    assert not (r.root/'called').exists()
    assert r.setup('rev-parse', 'up/main') == r.setup('rev-parse', 'HEAD')
    yield step('fetch', '--atomic', '--no-atomic', '--negotiate-only', '--no-negotiate-only',
               '--negotiation-tip=absent', '--no-negotiation-restrict', '--negotiation-include=absent',
               '--no-negotiation-include', '--multiple', 'up')
    yield step('fetch', '--negotiation-restrict=absent', '--no-negotiation-tip', 'up')


def fetch_cluster_errors(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for bad in ['-prune', '-all', '-tags', '-force', '-quiet', '-qZ', '-qj', '-qo', '-j08', '-j=1',
                '-j2147483648', '--jobs', '--jobs=', '--jobs=bad', '--server-option']:
        yield step('fetch', 'up', bad)
        assert receipt.read_bytes() == b'previous\n'
        assert not r.setup('for-each-ref', 'refs/remotes/up')


def fetch_server_values(packets):
    return [line.split(b'fetch> server-option=')[1] for line in packets.splitlines()
            if b'fetch> server-option=' in line]


def recursive_options_repo(r):
    seed(r)
    r.env.update(GIT_DEFAULT_HASH=r.algo, GIT_DEFAULT_REF_FORMAT=r.setup('rev-parse', '--show-ref-format').decode().strip())
    r.setup('init', '-q', '-b', 'main', 'sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'parent')
    r.setup('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules', '.', '../client')
    parent, child = ('-C', '../client'), ('-C', '../client/sub')
    r.setup(*parent, 'remote', 'set-url', 'origin', '../repo')
    return parent, child


def family_ssh(r):
    script = r.write('../ssh', b'''#!/bin/sh
base=${0%/*}
echo "$*" >>"$base/calls"
case "$*" in
    *"'sub'") exec git-upload-pack "$base/repo/sub" ;;
    *"'src'"|*"'/src'") exec git-upload-pack "$base/repo" ;;
    *) exit 1 ;;
esac
''')
    script.chmod(0o755)
    r.env.update(GIT_SSH=str(script.resolve()), GIT_SSH_VARIANT='ssh', GIT_TEST_PROTOCOL_VERSION='2')
    return r.base/'calls'


def fetch_family(r, command):
    seed(r)
    calls = family_ssh(r)
    r.setup('remote', 'add', 'origin', 'fixture:src')
    # Pull passes IPv4 before IPv6 even when the command line says -64.
    both = 6 if command == 'pull' else 4
    options = [(['-4'], 4), (['--ipv6'], 6), (['-46'], 6), (['-q64'], both),
               (['--ipv6', '--ipv4'], both), (['--ipv4', '-6', '-4'], both), (['--dry-run', '-6'], 6)]
    if command == 'fetch':
        options.append((['--negotiate-only', '--negotiation-restrict=HEAD', '-4'], 4))
    for flags, family in options:
        calls.write_bytes(b'')
        yield step(command, *flags, 'origin', 'main')
        assert calls.read_text().splitlines() == [f"-o SendEnv=GIT_PROTOCOL -{family} fixture git-upload-pack 'src'"]
        assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')


def family_invalid(r, command):
    seed(r)
    calls = family_ssh(r)
    r.setup('remote', 'add', 'origin', 'fixture:src')
    calls.write_bytes(b'')
    receipt = r.root/'.git/FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    for bad in ('--no-ipv6', '--ipv4=1', '--ipv'):
        yield step(command, '-4', bad, 'origin', 'main')
        assert not calls.read_bytes() and receipt.read_bytes() == b'previous\n'


    r.env['GIT_SSH_VARIANT'] = 'simple'
    yield step(command, '--append', '--ipv6', 'origin', 'main')
    assert not calls.read_bytes() and receipt.read_bytes() == b'previous\n'


def family_backfill(r, staged):
    seed(r)
    calls = family_ssh(r)
    r.setup('tag', '-am', 'message', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    fmt = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '-q', '-b', 'main', '--ref-format='+fmt, '--object-format='+r.algo, '../client')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'add', 'origin', 'ssh://fixture:2222/src')
    if staged:
        (r.base/'client/.git/modules').mkdir()
    yield step(*client, '-c', 'remote.ssh://fixture:2222/src.vcs=testhelper', 'fetch', '-6', '--depth=2',
               '--upload-pack=custom', 'origin')
    assert calls.read_text().splitlines() == ["-o SendEnv=GIT_PROTOCOL -6 -p 2222 fixture custom '/src'"]*2
    for name, ref in [('origin/main', 'HEAD'), ('base', 'base')]:
        assert r.setup(*client, 'rev-parse', name) == r.setup('rev-parse', ref)
    r.setup(*client, 'fsck', '--full', '--strict')


def named_probe(r):
    seed(r)
    calls = family_ssh(r)
    r.setup('remote', 'add', 'origin', 'fixture:src')
    r.setup('config', 'remote.origin.uploadpack', 'configured')
    r.setup('config', 'remote.origin.serverOption', 'default')
    receipt = r.root/'.git/FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    refs = r.setup('for-each-ref')
    for flags, service, values in [
            (['--upload-pack=custom'], 'custom', [b'default']),
            (['--server-option=first', '-osecond'], 'configured', [b'first', b'second']),
            (['--upload-pack=custom', '-o', 'one'], 'custom', [b'one']),
            (['--upload-pack=custom', '--no-upload-pack', '-oone', '--no-server-option'],
             'configured', [b'default']),
            (['--server-option='], 'configured', [b''])]:
        calls.write_bytes(b'')
        packets = yield from fetch_packets(r, 'fetch', '-6', '--negotiate-only', '--negotiation-restrict=HEAD',
                                           *flags, 'origin')
        assert calls.read_text().splitlines() == [f"-o SendEnv=GIT_PROTOCOL -6 fixture {service} 'src'"]
        assert fetch_server_values(packets) == values
        assert b'have ' + r.setup('rev-parse', 'HEAD').strip() in packets and b'want ' not in packets
        assert receipt.read_bytes() == b'previous\n' and r.setup('for-each-ref') == refs


def named_lazy(r):
    client, ids, dot = promisor_without_default(r)
    calls = family_ssh(r)
    r.setup(*client, 'remote', 'set-url', 'origin', 'fixture:src')
    r.setup(*client, 'config', 'remote.origin.uploadpack', 'custom')
    r.setup(*client, 'config', 'remote.origin.serverOption', 'ordinary')
    receipt = (dot/'FETCH_HEAD').read_bytes()
    # An unrelated remote named like the URL must not choose the lazy transport.
    packets = yield from fetch_packets(r, *client, '-c', 'remote.fixture:src.vcs=testhelper',
                                       'cat-file', '-p', ids[0])
    assert calls.read_text().splitlines() == ["-o SendEnv=GIT_PROTOCOL fixture custom 'src'"]
    assert b'want '+ids[0].encode() in packets and b'server-option=ordinary' not in packets
    assert r.setup(*client, '--no-lazy-fetch', 'cat-file', '-p', ids[0]) == b'first\n'
    assert (dot/'FETCH_HEAD').read_bytes() == receipt
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def named_http(r, mode):
    from .smart_http import backend, peer
    peer(r)
    r.requests = []
    with backend(r) as url:
        url = url.replace('127.0.0.1', 'localhost')
        names = ['origin'] if mode in ('single', 'pull', 'probe', 'mismatch') else ['origin', 'other']
        for name in names:
            r.setup('remote', 'add', name, url)
            r.setup('config', 'remote.'+name+'.serverOption', name)
        if mode in ('all', 'staged'):
            # Group preflight must honor each named override, not the shadowed default.
            r.setup('config', 'http.proxy', 'http://127.0.0.1:1/bad')
            for name in names:
                r.setup('config', 'remote.'+name+'.proxy', '')
        if mode in ('probe', 'mismatch'):
            receipt = r.root/'.git/FETCH_HEAD'
            receipt.write_bytes(b'previous\n')
            if mode == 'probe':
                yield step('fetch', '-4', '--negotiate-only', '--negotiation-restrict=HEAD', '-otest', 'origin')
                assert len(r.requests) == 1 and b'server-option=test' in r.requests[0]
                assert b'server-option=origin' not in r.requests[0] and b'want ' not in r.requests[0]
            else:
                # The fixture listens on IPv4 only. Use a hostname so resolution honors the family.
                yield step('fetch', '--append', '--ipv6', '--all')
                assert not r.requests
            assert receipt.read_bytes() == b'previous\n' and not r.setup('for-each-ref', 'refs/remotes')
            return
        r.setup('config', 'branch.main.remote', 'origin')
        r.setup('config', 'branch.main.merge', 'refs/heads/main')
        if mode == 'staged':
            (r.root/'.git/modules').mkdir()
        args = ['--multiple', *names] if mode == 'multiple' else ['--all']
        yield step('pull' if mode == 'pull' else 'fetch', '-4', '--jobs=1', *args)
        assert len(r.requests) == len(names), r.requests
        for name in names:
            assert sum(b'server-option='+name.encode() in data for data in r.requests) == 1
            assert r.setup('rev-parse', name+'/main') == r.setup('rev-parse', 'HEAD')
        assert not list((r.root/'.git').rglob('*.lock'))


def staged_interior(r, mode, version='2', *, shallow=False, partial=False, loose=False, mixed=None):
    clone_source(r)
    client = ('-C', '../client')
    dot = r.base/'client/.git'
    r.setup('init', '-qb', 'local', '../client')
    if shallow:
        missing = r.setup('rev-parse', 'HEAD').strip()
        r.setup('commit', '-qm', 'boundary', '--allow-empty')
    base = r.setup('rev-parse', 'HEAD').strip()
    depth = ['--depth=1'] if shallow else []
    if partial and not loose and mode not in ('unfiltered', 'second'):
        # Start with a marked parent pack. Loose parents also require a
        # locally compressed protection pack; test those by membership.
        r.setup(*client, 'fetch-pack', '--from-promisor', '--no-progress', *depth, '../repo', 'refs/heads/main')
        r.setup(*client, 'update-ref', 'refs/heads/local', base.decode())
        assert len(list((dot/'objects/pack').glob('*.promisor'))) == 1
    else:
        r.setup(*client, 'fetch', '-qu', *depth, '../repo', 'main:local')
    (dot/'modules').mkdir()
    if shallow:
        roots = [base]
        cut = dot/'shallow'
        if mode == 'two-cuts':
            side = r.setup('commit-tree', 'HEAD:', '-p', missing.decode(), '-m', 'side').strip()
            r.setup('branch', 'side', side.decode())
            r.setup(*client, 'fetch', '-q', '--depth=1', '../repo', 'side:aux')
            roots.append(side)
            # A private seed is sorted; the live file must not be rewritten.
            cut.write_bytes(b''.join(oid+b'\n' for oid in sorted(roots, reverse=True)))
        original, inode = cut.read_bytes(), cut.stat().st_ino
        assert sorted(original.splitlines()) == sorted(roots)
    r.setup('branch', 'old')
    r.write('new', b'interior\n')
    r.setup('add', 'new')
    r.setup('commit', '-qm', 'inner')
    r.setup('branch', 'inner')
    inner = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '-qm', 'outer', '--allow-empty')
    r.setup('branch', 'outer')
    outer = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '-qm', 'tip', '--allow-empty')
    tip = r.setup('rev-parse', 'HEAD').strip()
    targets = [('refs/heads/inner', inner)]
    if mode == 'same' or mixed == 'same':
        targets = [('refs/heads/main', tip)]
    elif mode in ('tree', 'blob'):
        name = 'refs/interior/'+mode
        oid = r.setup('rev-parse', 'inner:' if mode == 'tree' else 'inner:new').strip()
        r.setup('update-ref', name, oid.decode())
        targets = [(name, oid)]
    elif mode == 'many':
        targets.extend([('refs/heads/old', base), ('refs/heads/outer', outer)])
    elif mixed == 'many':
        targets.append(('refs/heads/outer', outer))
    elif mode == 'alias':
        targets *= 2
    elif mode == 'repair':
        # The tip alone is resident, but neither local storage nor the
        # first peer's pack contains its tree. A second request is required.
        blob = r.setup('hash-object', '-w', '--stdin', data=b'separate\n').strip()
        tree = r.setup('mktree', data=b'100644 blob '+blob+b'\tseparate\n').strip()
        other = r.setup('commit-tree', tree.decode(), '-p', 'old', '-m', 'other').strip()
        r.setup('branch', 'other', other.decode())
        body = r.setup('cat-file', 'commit', other.decode())
        assert r.setup(*client, 'hash-object', '-w', '-t', 'commit', '--stdin', data=body).strip() == other
        targets = [('refs/heads/other', other)]
    names = ['one', 'two', 'last'] if mode == 'three' else ['one', 'two']
    for name in names:
        r.setup(*client, 'remote', 'add', name, '../repo')
        mappings = [('refs/heads/main', tip)] if name == 'one' else targets
        r.setup(*client, 'config', '--unset-all', 'remote.'+name+'.fetch')
        for i, (source, _) in enumerate(mappings):
            r.setup(*client, 'config', '--add', 'remote.'+name+'.fetch',
                    '+'+source+':refs/remotes/'+name+'/n'+str(i))
    if partial:
        r.setup('config', 'uploadpack.allowFilter', 'true')
        payload = r.setup('rev-parse', 'inner:new').strip()
        providers = ['one', 'two'] if mode in ('both', 'wider') else ['two'] if mode == 'second' else ['one']
        spec = {'limit': 'blob:limit=2', 'included': 'blob:limit=50',
                'combined': 'combine:blob:none+blob:limit=50'}.get(mode, 'blob:none')
        for name in providers:
            r.setup(*client, 'config', 'remote.'+name+'.promisor', 'true')
            if mode != 'unfiltered':
                # A more generous second filter is not a request to refetch.
                policy = 'blob:limit=50' if mode == 'wider' and name == 'two' else spec
                r.setup(*client, 'config', 'remote.'+name+'.partialclonefilter', policy)
    tags = []
    if mode in ('tags', 'unrelated', 'existing', 'mixed'):
        # Only the first pack contains outer. The second branch stops at
        # inner, so backfilling after a separate branch download loses a.
        r.setup(*client, 'config', 'remote.one.tagOpt', '--no-tags')
        r.setup('tag', 'a', 'outer')
        r.setup('tag', 'z', 'inner')
        tags = [('a', outer), ('z', inner)]
        if mode != 'tags':
            target = 'outer'
            if mode == 'unrelated':
                target = r.setup('commit-tree', 'HEAD:', '-m', 'other').strip().decode()
            r.setup('tag', '-a', '-m', 'annotated', 't', target)
            if mode == 'existing':
                r.setup(*client, 'tag', 't', 'local')
            elif mode == 'mixed':
                tags.insert(1, ('t', r.setup('rev-parse', 'refs/tags/t').strip()))
                if mixed == 'two':
                    r.setup('tag', '-a', '-m', 'second', 'u', 'inner')
                    tags.insert(2, ('u', r.setup('rev-parse', 'refs/tags/u').strip()))
                if mixed in ('noop', 'skipping'):
                    r.setup(*client, 'config', 'fetch.negotiationAlgorithm', mixed)
                if mixed == 'packed':
                    r.setup(*client, 'config', 'fetch.unpackLimit', '1')
    if mode == 'hidden':
        r.setup(*client, 'config', 'fetch.hideRefs', 'refs/remotes/one')
    if mode == 'packed':
        r.setup(*client, 'config', 'fetch.unpackLimit', '1')
    if mode == 'noop':
        r.setup(*client, 'config', 'fetch.negotiationAlgorithm', 'noop')
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    flags = ['--dry-run'] if mode == 'dry' else []
    config = (dot/'config').read_bytes()
    trace = yield from fetch_packets(r, *client, '-c', 'protocol.version='+version, 'fetch', '-q',
                                     '--jobs=1', '--no-auto-maintenance', *flags, '--multiple', *names)
    wants = [line.split(b'fetch> want ')[1].split()[0] for line in trace.splitlines() if b'fetch> want ' in line]
    if partial:
        assert (dot/'config').read_bytes() == config
        filtered = mode not in ('second', 'unfiltered')
        filters = [line.split(b'fetch> filter ')[1] for line in trace.splitlines() if b'fetch> filter ' in line]
        assert filters == ([spec.encode()] if filtered else []), filters
        # A later ordinary remote must not hydrate a promised blob just to
        # reuse a commit. A direct request for the blob must still fetch it.
        missing_blob = filtered and mode not in ('blob', 'included')
        status = r.call(r.git, [*client, '--no-lazy-fetch', 'cat-file', '-e', payload.decode()])[0]
        assert status == int(missing_blob), (mode, status)
        markers = list((dot/'objects/pack').glob('*.promisor'))
        assert len(markers) == (2 if filtered else 0), markers
        for marker in markers:
            assert marker.with_suffix('.idx').is_file() and marker.with_suffix('.pack').is_file()
    if partial and mode == 'blob':
        assert wants == [tip, payload], wants
    elif mode == 'repair':
        assert wants == [tip, other], wants
        assert r.setup(*client, '--no-lazy-fetch', 'cat-file', 'blob', blob.decode()) == b'separate\n'
    elif mode == 'mixed':
        # Only the annotation objects are absent. The earlier tracked tip
        # is advertised again as HEAD and participates in negotiation.
        assert wants == [tip]+[oid for name, oid in tags if name in ('t', 'u')], wants
        haves = [line.split(b'fetch> have ')[1] for line in trace.splitlines() if b'fetch> have ' in line]
        expected = {'noop': [], 'skipping': [base, tip]}.get(mixed, [base, tip, inner])
        assert haves == expected, (mixed, haves, expected)
    else:
        assert wants == [tip], (mode, wants)
        haves = [line.split(b'fetch> have ')[1] for line in trace.splitlines() if b'fetch> have ' in line]
        if mode == 'two-cuts':
            assert sorted(haves) == sorted(roots), haves
        else:
            assert haves == ([] if mode == 'noop' else [base]), (mode, haves)
    if shallow:
        advertised = [line.split(b'fetch> shallow ')[1] for line in trace.splitlines() if b'fetch> shallow ' in line]
        assert sorted(advertised) == sorted(roots)*(2 if mode in ('repair', 'mixed') else 1), advertised
        assert (cut.read_bytes(), cut.stat().st_ino) == (original, inode)
        assert r.call(r.git, [*client, '--no-lazy-fetch', 'cat-file', '-e', missing.decode()])[0] != 0
    if mode == 'dry':
        assert receipt.read_bytes() == b'previous\n' and not r.setup(*client, 'for-each-ref', 'refs/remotes')
        assert r.setup(*client, 'cat-file', '-t', inner.decode()) == b'commit\n'
    else:
        assert r.setup(*client, 'rev-parse', 'one/n0').strip() == tip
        for name in names[1:]:
            for i, (_, oid) in enumerate(targets):
                assert r.setup(*client, 'rev-parse', name+'/n'+str(i)).strip() == oid
        for tag, oid in tags:
            assert r.setup(*client, 'rev-parse', 'refs/tags/'+tag).strip() == oid
        if mode == 'existing':
            assert r.setup(*client, 'rev-parse', 'refs/tags/t').strip() == base
        if mode == 'unrelated':
            assert not r.setup(*client, 'for-each-ref', 'refs/tags/t')
        lines = receipt.read_bytes().splitlines()
        expected = [tip]+[oid for _, oid in targets]*(len(names)-1)+[oid for _, oid in tags]
        assert [line.split(b'\t')[0] for line in lines] == expected, (mode, lines)
        assert [line.split(b"'")[1].decode() for line in lines if b"tag '" in line] == [name for name, _ in tags]
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def staged_pair(r, mode, version='2', *, partial=False, shallow=False):
    clone_source(r)
    c = ('-C', '../client')
    dot = r.base/'client/.git'
    r.setup('init', '-qb', 'local', '../client')
    if shallow:
        missing = r.setup('rev-parse', 'HEAD').strip()
        r.setup('commit', '--allow-empty', '-qm', 'cut')
    base = r.setup('rev-parse', 'HEAD').strip()
    depth = ['--depth=1'] if shallow else []
    if partial:
        r.setup('config', 'uploadpack.allowFilter', 'true')
        r.setup(*c, 'fetch-pack', '--from-promisor', '--no-progress', *depth, '../repo', 'refs/heads/main')
        r.setup(*c, 'update-ref', 'refs/heads/local', base.decode())
    else:
        r.setup(*c, 'fetch', '-qu', *depth, '../repo', 'main:local')
    if shallow:
        cut = dot/'shallow'
        inode = cut.stat().st_ino
    (dot/'modules').mkdir()
    r.write('new', b'first history\n')
    r.setup('add', 'new')
    r.setup('commit', '-qm', 'inner')
    r.setup('branch', 'inner')
    inner = r.setup('rev-parse', 'HEAD').strip()
    blob = r.setup('rev-parse', 'HEAD:new').strip()
    r.setup('commit', '--allow-empty', '-qm', 'outer')
    r.setup('branch', 'outer')
    outer = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'main')
    main = r.setup('rev-parse', 'HEAD').strip()
    # The second pack can depend on the first, or be independent of it.
    parent = 'main' if mode == 'dependent' else base.decode()
    side = r.setup('commit-tree', parent+':', '-p', parent, '-m', 'side').strip()
    r.setup('branch', 'side', side.decode())
    targets = [('inner', inner), ('side', side)]
    if mode == 'many':
        targets.append(('outer', outer))
    if mode == 'first':
        targets = targets[:1]
    if mode == 'second':
        targets = targets[1:]
    if mode == 'tree':
        targets = [('tree', r.setup('rev-parse', 'inner:').strip()), ('side', side)]
        r.setup('update-ref', 'refs/extra/tree', targets[0][1].decode())
    groups = [('one', [('main', main)]), ('mid', [('side', side)]), ('two', targets)]
    if mode == 'repeat':
        groups.append(('last', [('outer', outer), ('side', side)]))
    for peer, refs in groups:
        url = '../repo/.' if peer == 'mid' and mode in ('independent', 'first', 'tags') else '../repo'
        r.setup(*c, 'remote', 'add', peer, url)
        r.setup(*c, 'config', '--unset-all', 'remote.'+peer+'.fetch')
        for name, _ in refs:
            source = 'refs/extra/tree' if name == 'tree' else 'refs/heads/'+name
            r.setup(*c, 'config', '--add', 'remote.'+peer+'.fetch', '+'+source+':refs/remotes/'+peer+'/'+name)
    if partial:
        r.setup(*c, 'config', 'remote.one.promisor', 'true')
        r.setup(*c, 'config', 'remote.one.partialclonefilter', 'blob:none')
    tags = []
    if mode in ('tags', 'follow'):
        for peer in ('one', 'mid'):
            r.setup(*c, 'config', 'remote.'+peer+'.tagOpt', '--no-tags')
        # Neither branch selected last reaches outer. Its lightweight tag
        # is visible only through the first private store.
        tags = [('a', outer), ('z', side)]
        for name, oid in tags:
            r.setup('tag', name, oid.decode())
    if mode == 'packed':
        r.setup(*c, 'config', 'fetch.unpackLimit', '1')
    if mode == 'restrict':
        r.setup(*c, 'config', 'remote.two.negotiationRestrict', 'local')
    config = (dot/'config').read_bytes()
    trace = yield from fetch_packets(r, *c, '-c', 'protocol.version='+version, 'fetch', '-q', '--jobs=1',
                                     '--no-auto-maintenance', '--multiple', *(peer for peer, _ in groups))
    wants = [line.split(b'fetch> want ')[1].split()[0] for line in trace.splitlines() if b'fetch> want ' in line]
    assert wants == [main, side], (mode, wants)
    assert trace.count(b'fetch> filter blob:none') == int(partial)
    assert (dot/'config').read_bytes() == config
    assert r.call(r.git, [*c, '--no-lazy-fetch', 'cat-file', '-e', blob.decode()])[0] == int(partial)
    assert len(list((dot/'objects/pack').glob('*.promisor'))) == (2 if partial else 0)
    if shallow:
        assert cut.stat().st_ino == inode and cut.read_bytes() == base+b'\n'
        assert r.call(r.git, [*c, '--no-lazy-fetch', 'cat-file', '-e', missing.decode()])[0] != 0
    for peer, refs in groups:
        for name, oid in refs:
            assert r.setup(*c, 'rev-parse', 'refs/remotes/'+peer+'/'+name).strip() == oid
    for name, oid in tags:
        assert r.setup(*c, 'rev-parse', 'refs/tags/'+name).strip() == oid
    receipt = (dot/'FETCH_HEAD').read_bytes().splitlines()
    expected = [oid for _, refs in groups for _, oid in refs]+[oid for _, oid in tags]
    assert [line.split(b'\t')[0] for line in receipt] == expected, receipt
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))
    r.setup(*c, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def staged_successor(r, mode, version='2', *, partial=False, shallow=False):
    clone_source(r)
    c = ('-C', '../client')
    dot = r.base/'client/.git'
    r.setup('init', '-qb', 'local', '../client')
    if shallow:
        missing = r.setup('rev-parse', 'HEAD').strip()
        r.setup('commit', '--allow-empty', '-qm', 'boundary')
    base = r.setup('rev-parse', 'HEAD').strip()
    depth = ['--depth=1'] if shallow else []
    if partial:
        r.setup('config', 'uploadpack.allowFilter', 'true')
        r.setup(*c, 'fetch-pack', '--from-promisor', '--no-progress', *depth, '../repo', 'refs/heads/main')
        r.setup(*c, 'update-ref', 'refs/heads/local', base.decode())
    else:
        r.setup(*c, 'fetch', '-qu', *depth, '../repo', 'main:local')
    if shallow:
        cut = dot/'shallow'
        inode = cut.stat().st_ino
    (dot/'modules').mkdir()
    r.write('payload', b'promised\n')
    r.setup('add', 'payload')
    r.setup('commit', '-qm', 'inner')
    r.setup('branch', 'inner')
    inner = r.setup('rev-parse', 'HEAD').strip()
    payload = r.setup('rev-parse', 'HEAD:payload').strip()
    r.setup('commit', '-qm', 'tip', '--allow-empty')
    tip = r.setup('rev-parse', 'HEAD').strip()
    first = [('main', tip)]
    second = [('inner', inner)] if mode not in ('only', 'tag-only') else []
    wants = [tip]
    offers = [base, tip, base]
    if mode in ('multi', 'reverse'):
        side = r.setup('commit-tree', base.decode()+':', '-p', base.decode(), '-m', 'side').strip()
        r.setup('branch', 'side', side.decode())
        first.append(('side', side))
        if mode == 'reverse':
            first.reverse()
        second.append(('side', side))
        wants.append(side)
        offers[-1] = side
    if mode not in ('explicit', 'tag-only', 'all'):
        # A new tree contains both a new blob and an inherited payload.
        # Only the former should arrive from the unfiltered second alias.
        r.write('fresh', b'new object\n')
        r.setup('add', 'fresh')
        tree = r.setup('write-tree').strip()
        successor = r.setup('commit-tree', tree.decode(), '-p', 'main', '-m', 'next').strip()
        r.setup('branch', 'next', successor.decode())
        second.append(('next', successor))
        wants.append(successor)
        if mode == 'two':
            other = r.setup('commit-tree', 'inner:', '-p', 'inner', '-m', 'other').strip()
            r.setup('branch', 'other', other.decode())
            second.append(('other', other))
            wants.append(other)
    for peer, targets in [('one', first), ('two', second)]:
        r.setup(*c, 'remote', 'add', peer, '../repo')
        r.setup(*c, 'config', '--unset-all', 'remote.'+peer+'.fetch')
        for name, _ in targets:
            r.setup(*c, 'config', '--add', 'remote.'+peer+'.fetch', '+refs/heads/'+name+':refs/remotes/'+peer+'/'+name)
    if partial:
        r.setup(*c, 'config', 'remote.one.promisor', 'true')
        r.setup(*c, 'config', 'remote.one.partialclonefilter', 'blob:none')
    tags = []
    if mode in ('explicit', 'tag-only', 'all', 'auto'):
        r.setup(*c, 'config', 'remote.one.tagOpt', '--no-tags')
        r.setup('tag', '-a', '-m', 'release', 't', 'main')
        tag = r.setup('rev-parse', 't').strip()
        wants.append(tag)
        if mode in ('explicit', 'tag-only'):
            r.setup(*c, 'config', 'remote.two.tagOpt', '--no-tags')
            r.setup(*c, 'config', '--add', 'remote.two.fetch', '+refs/tags/t:refs/tags/copy')
            tags.append(('copy', tag))
        else:
            if mode == 'all':
                r.setup(*c, 'config', 'remote.two.tagOpt', '--tags')
            tags.append(('t', tag))
    if mode in ('noop', 'skipping'):
        r.setup(*c, 'config', 'fetch.negotiationAlgorithm', mode)
        offers = [] if mode == 'noop' else [base, tip]
    if mode == 'packed':
        r.setup(*c, 'config', 'fetch.unpackLimit', '1')
    config = (dot/'config').read_bytes()
    trace = yield from fetch_packets(r, *c, '-c', 'protocol.version='+version, 'fetch', '-q', '--jobs=1',
                                     '--no-auto-maintenance', '--multiple', 'one', 'two')
    for key, expected in [(b'fetch> want ', wants), (b'fetch> have ', offers)]:
        actual = [line.split(key)[1].split()[0] for line in trace.splitlines() if key in line]
        assert actual == expected, (mode, key, actual, expected)
    assert (dot/'config').read_bytes() == config
    assert trace.count(b'fetch> filter blob:none') == int(partial)
    assert len(list((dot/'objects/pack').glob('*.promisor'))) == (2 if partial else 0)
    assert r.call(r.git, [*c, '--no-lazy-fetch', 'cat-file', '-e', payload.decode()])[0] == int(partial)
    if mode not in ('explicit', 'tag-only', 'all'):
        assert r.setup(*c, '--no-lazy-fetch', 'cat-file', 'blob', 'two/next:fresh') == b'new object\n'
    if shallow:
        assert cut.stat().st_ino == inode and cut.read_bytes() == base+b'\n'
        assert r.call(r.git, [*c, '--no-lazy-fetch', 'cat-file', '-e', missing.decode()])[0] != 0
    for prefix, targets in [('refs/remotes/one/', first), ('refs/remotes/two/', second), ('refs/tags/', tags)]:
        for name, oid in targets:
            assert r.setup(*c, 'rev-parse', prefix+name).strip() == oid
    receipt = (dot/'FETCH_HEAD').read_bytes().splitlines()
    assert [line.split(b'\t')[0] for line in receipt] == [oid for _, oid in first+second+tags], receipt
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))
    r.setup(*c, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def staged_alias_tags(r, mode, version='2'):
    clone_source(r)
    c = ('-C', '../client')
    dot = r.base/'client/.git'
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*c, 'fetch', '-qu', '../repo', 'main:local')
    (dot/'modules').mkdir()
    base = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '-qm', 'middle', '--allow-empty')
    r.setup('commit', '-qm', 'tip', '--allow-empty')
    tip = r.setup('rev-parse', 'HEAD').strip()
    names = ['one', 'two', 'three'] if mode in ('many', 'intervening') else ['one', 'two']
    for name in names:
        r.setup(*c, 'remote', 'add', name, '../repo')
    target = {'backfill': 'HEAD^', 'old': 'HEAD~2', 'tree': 'HEAD:'}.get(mode, 'HEAD')
    if mode == 'light':
        r.setup('tag', 't')
    else:
        r.setup('tag', '-a', '-m', 'first', 't', target)
    tag = r.setup('rev-parse', 'refs/tags/t').strip()
    expected = [tip, tag]
    if mode == 'backfill':
        expected = [tip]
    elif mode == 'many':
        # Different names can point at the same commit. Keep both rows.
        r.setup('tag', 'a')
        r.setup('tag', '-a', '-m', 'middle', 'z', 'HEAD^')
        expected = [tip, tip, tag]
    elif mode == 'existing':
        r.setup(*c, 'tag', 't', 'local')
        expected = [tip]
    elif mode == 'resident':
        r.setup(*c, 'fetch-pack', '--no-progress', '--all', '../repo')
        expected = []
    elif mode in ('collision', 'intervening'):
        peer = ('-C', '../other')
        r.setup('init', '-qb', 'main', '../other')
        r.setup(*peer, 'fetch', '-qu', '--no-tags', '../repo', 'main:main')
        if mode == 'intervening':
            r.setup(*peer, 'reset', '-q', '--hard', 'HEAD')
            r.setup(*peer, 'commit', '--allow-empty', '-qm', 'other')
        r.setup(*peer, 'tag', '-a', '-m', 'second', 't')
        rival = r.setup(*peer, 'rev-parse', 'refs/tags/t').strip()
        r.setup(*c, 'remote', 'set-url', 'two', '../other')
    elif mode in ('explicit', 'mapped', 'rename'):
        remote = 'two' if mode == 'explicit' else 'one'
        dest = 'copy' if mode == 'rename' else 't'
        if mode == 'rename':
            r.setup(*c, 'config', 'remote.one.tagOpt', '--no-tags')
        r.setup(*c, 'config', '--add', 'remote.'+remote+'.fetch', 'refs/tags/t:refs/tags/'+dest)
    elif mode == 'cut':
        (dot/'shallow').write_bytes(base+b'\n')
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    flags = ['--'+mode] if mode in ('tags', 'append', 'no-write-fetch-head', 'dry-run') else []
    trace = yield from fetch_packets(r, *c, '-c', 'protocol.version='+version, 'fetch', '-q', '--jobs=1',
                                     '--no-auto-maintenance', *flags, '--multiple', *names)
    wants = [line.split(b'fetch> want ')[1].split()[0] for line in trace.splitlines() if b'fetch> want ' in line]
    if mode not in ('intervening', 'cut'):
        assert wants == expected, (mode, wants, expected)
    if mode in ('collision', 'intervening'):
        assert rival not in wants and not r.setup(*c, 'for-each-ref', '--points-at='+rival.decode(), 'refs/tags')
    if mode == 'dry-run':
        assert not r.setup(*c, 'for-each-ref', 'refs/tags', 'refs/remotes')
        assert r.setup(*c, 'cat-file', '-t', tag.decode()) == b'tag\n'
    else:
        assert r.setup(*c, 'rev-parse', 'refs/tags/t').strip() == (base if mode == 'existing' else tag)
        for name in names:
            source = ('-C', '../other') if mode == 'intervening' and name == 'two' else ()
            assert r.setup(*c, 'rev-parse', name+'/main') == r.setup(*source, 'rev-parse', 'HEAD')
    if mode in ('no-write-fetch-head', 'dry-run'):
        assert receipt.read_bytes() == b'previous\n'
    else:
        lines = receipt.read_bytes().splitlines()
        if mode == 'append':
            assert lines.pop(0) == b'previous'
        tags = [line for line in lines if b"tag '" in line]
        count = {'existing': 0, 'many': 3, 'tags': 2, 'explicit': 2, 'rename': 2}.get(mode, 1)
        assert len(tags) == count and len(lines) == count+len(names), (mode, lines)
        if mode == 'many':
            assert [line.split(b"'")[1] for line in tags] == [b'a', b't', b'z']
            assert r.setup(*c, 'rev-parse', 'refs/tags/a').strip() == tip
            assert r.setup(*c, 'rev-parse', 'refs/tags/z') == r.setup('rev-parse', 'refs/tags/z')
        else:
            assert all(line.startswith(tag+b'\t') and b"tag 't'" in line for line in tags)
        if mode == 'rename':
            assert r.setup(*c, 'rev-parse', 'refs/tags/copy').strip() == tag
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))
    r.setup(*c, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def staged_aliases(r, mode, version='2'):
    clone_source(r)
    client = ('-C', '../client')
    dot = r.base/'client/.git'
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*client, 'fetch', '-qu', '../repo', 'main:local')
    (dot/'modules').mkdir()
    base = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '-qm', 'middle', '--allow-empty')
    middle = r.setup('rev-parse', 'HEAD').strip()
    if mode == 'multi':
        r.setup('branch', 'other')
    r.setup('commit', '-qm', 'next', '--allow-empty')
    tip = r.setup('rev-parse', 'HEAD').strip()
    names = ['one', 'two', 'three'] if mode == 'three' else ['one', 'two']
    for name in names:
        r.setup(*client, 'remote', 'add', name, '../repo')
    args = ['fetch', '-q', '--jobs=1', '--no-auto-maintenance']
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    if mode == 'packed':
        r.setup(*client, 'config', 'fetch.unpackLimit', '1')
    elif mode == 'advance':
        r.setup(*client, 'update-ref', 'refs/remotes/two/main', base.decode())
    elif mode == 'hidden':
        r.setup(*client, 'config', 'fetch.hideRefs', 'refs/remotes/one')
    elif mode == 'different':
        # An independent second peer must still receive its own request.
        r.setup('clone', '-q', '--no-local', '.', '../other')
        r.setup('-C', '../other', 'reset', '-q', '--hard', base.decode())
        r.setup('-C', '../other', 'commit', '--allow-empty', '-qm', 'independent')
        other = r.setup('-C', '../other', 'rev-parse', 'HEAD').strip()
        r.setup(*client, 'remote', 'set-url', 'two', '../other')
        r.setup(*client, 'config', 'remote.two.negotiationRestrict', 'local')
    elif mode in ('append', 'dry-run', 'no-write-fetch-head', 'keep'):
        args.append('--'+mode)
    trace = yield from fetch_packets(r, *client, '-c', 'protocol.version='+version, *args, '--multiple', *names)
    wants = [line.split(b'fetch> want ')[1].split()[0] for line in trace.splitlines() if b'fetch> want ' in line]
    expected = [tip, middle] if mode == 'multi' else [tip, other] if mode == 'different' else [tip]
    assert wants == expected, (mode, wants, expected)
    haves = [line.split(b'fetch> have ')[1] for line in trace.splitlines() if b'fetch> have ' in line]
    assert haves == [base]*(2 if mode == 'different' else 1), (mode, haves)
    for name in names:
        target = other if mode == 'different' and name == 'two' else tip
        assert r.setup(*client, 'cat-file', '-t', target.decode()) == b'commit\n'
        if mode == 'dry-run':
            assert not r.setup(*client, 'for-each-ref', 'refs/remotes')
        else:
            assert r.setup(*client, 'rev-parse', name+'/main').strip() == target
            if mode == 'multi':
                assert r.setup(*client, 'rev-parse', name+'/other').strip() == middle
    if mode in ('no-write-fetch-head', 'dry-run'):
        assert receipt.read_bytes() == b'previous\n'
    else:
        lines = receipt.read_bytes().splitlines()
        if mode == 'append':
            assert lines.pop(0) == b'previous'
        assert [line.split(b'\t')[0] for line in lines] == (expected if mode == 'different' else expected*len(names))
    assert not list(dot.rglob('*.keep')) and not list(dot.rglob('*.lock'))
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def dispatch_transport(r, mode):
    clone_source(r)
    calls = family_ssh(r)
    client = ('-C', '../client')
    dot = r.base/'client/.git'
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*client, 'fetch', '-qu', '../repo', 'main:local')
    base = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'middle')
    middle = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    tip = r.setup('rev-parse', 'HEAD').strip()
    for name in ('one', 'two'):
        r.setup(*client, 'remote', 'add', name, name+':src')
        r.setup(*client, 'config', 'remote.'+name+'.uploadpack', 'configured-'+name)
    r.setup(*client, 'config', 'remote.two.skipFetchAll', 'true')
    r.setup(*client, 'config', 'branch.local.remote', 'one')
    r.setup(*client, 'config', 'remote.one.negotiationRestrict', 'local')
    if mode == 'staged':
        (dot/'modules').mkdir()
    single = mode in ('all-one', 'default')
    flags = ['--all'] if mode == 'all-one' else ['--multiple']
    if not single:
        flags.append('one')
    # A one-member explicit list still starts a child. With no operands
    # --multiple uses the default remote, as does --all with one candidate.
    options = ['--depth=1', '--upload-pack=chosen', '--negotiation-tip=missing', '--negotiation-include=missing']
    if not single:
        options += ['--refetch', '--refmap=refs/heads/main:refs/test/discarded']
    trace = yield from fetch_packets(r, *client, 'fetch', '-q', '--jobs=1', '--no-tags', '-4', *options, *flags)
    service = 'chosen' if single else 'configured-one'
    assert calls.read_text().splitlines() == [f"-o SendEnv=GIT_PROTOCOL -4 one {service} 'src'"]
    assert (b'fetch> deepen 1' in trace) == single
    assert (b'fetch> have '+base in trace) != single
    assert b'fetch> want '+tip in trace
    assert r.setup(*client, 'rev-parse', 'one/main').strip() == tip
    assert not r.setup(*client, 'for-each-ref', 'refs/test', 'refs/remotes/two')
    if single:
        assert (dot/'shallow').read_bytes() == tip+b'\n'
    else:
        assert not (dot/'shallow').exists()
        assert r.setup(*client, 'rev-parse', 'one/main^').strip() == middle
        subject = r.setup(*client, 'reflog', 'show', '-1', '--format=%gs', 'one/main')
        assert b' --ipv4 ' in subject and b'--depth' not in subject and b'--upload-pack' not in subject
    assert (dot/'FETCH_HEAD').read_bytes().startswith(tip+b'\t')
    assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    r.setup(*client, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def dispatch_group(r, staged):
    seed(r)
    calls = family_ssh(r)
    if staged:
        (r.root/'.git/modules').mkdir()
    for name in ('one', 'two'):
        r.setup('remote', 'add', name, name+':src')
        r.setup('config', 'remote.'+name+'.uploadpack', 'configured-'+name)
    r.setup('config', 'remotes.pair', 'one two')
    for selection, options in [(['pair'], ['--depth=08', '--shallow-since=', '--negotiation-tip=missing']),
                               (['--all'], ['--deepen=1', '--shallow-exclude=missing', '--refmap=']),
                               (['--multiple', 'one', 'two'], ['--depth=1', '--shallow-since=2020-01-01'])]:
        calls.write_bytes(b'')
        r.setup('commit', '--allow-empty', '-qm', 'next')
        trace = yield from fetch_packets(r, 'fetch', '-q', '--jobs=1', '--upload-pack=ignored', '--server-option=sent',
                                         *options, *selection)
        assert calls.read_text().splitlines() == [f"-o SendEnv=GIT_PROTOCOL {name} configured-{name} 'src'"
                                                  for name in ('one', 'two')]
        assert fetch_server_values(trace) == [b'sent', b'sent']
        assert b'fetch> deepen' not in trace and not (r.root/'.git/shallow').exists()
        for name in ('one', 'two'):
            assert r.setup('rev-parse', name+'/main') == r.setup('rev-parse', 'HEAD')
        assert len((r.root/'.git/FETCH_HEAD').read_bytes().splitlines()) == 2


def dispatch_refusals(r):
    seed(r)
    calls = family_ssh(r)
    r.setup('remote', 'add', 'one', 'one:src')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    before = r.setup('for-each-ref')
    for flags in [('--filter=blob:none', '--atomic', '--stdin'), ('--atomic', '--stdin'), ('--stdin',),
                  ('--depth=0',), ('--deepen=-1',), ('--depth=2', '--deepen=1'), ('--unshallow',),
                  ('--refmap=bad:bad:bad',), ('--negotiate-only', '--negotiation-tip=HEAD')]:
        yield step('fetch', '--multiple', '--upload-pack=ignored', *flags, 'one')
        assert not calls.exists() and receipt.read_bytes() == b'previous\n'
        assert r.setup('for-each-ref') == before and not list((r.root/'.git').rglob('*.lock'))
    r.setup('config', 'remote.one.skipFetchAll', 'true')
    yield step('fetch', '--all', '--negotiation-tip=missing', '--depth=08', '--refmap=')
    assert not calls.exists() and receipt.read_bytes() == b''


def family_multiple(r, staged):
    seed(r)
    calls = family_ssh(r)
    for name in ('one', 'two'):
        r.setup('remote', 'add', name, name+':src')
    if staged:
        (r.root/'.git/modules').mkdir()
    for flags, family in [(['--all', '-q46'], 6), (['--multiple', '--ipv4', 'two', 'one'], 4)]:
        calls.write_bytes(b'')
        r.setup('commit', '--allow-empty', '-qm', 'next')
        yield step('fetch', '--jobs=1', *flags)
        assert sorted(calls.read_text().splitlines()) == [
            f"-o SendEnv=GIT_PROTOCOL -{family} {name} git-upload-pack 'src'" for name in ('one', 'two')]
        for name in ('one', 'two'):
            ref = name+'/main'
            assert r.setup('rev-parse', ref) == r.setup('rev-parse', 'HEAD')
            subject = r.setup('reflog', 'show', '-1', '--format=%gs', ref)
            assert f' --ipv{family} '.encode() in subject, subject


def family_recursive(r, by_id):
    parent, child = recursive_options_repo(r)
    compact_child(r, child)
    calls = family_ssh(r)
    r.setup(*parent, 'remote', 'set-url', 'origin', 'fixture:src')
    r.setup(*child, 'remote', 'set-url', 'origin', 'fixture:sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'next')
    target = r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip()
    r.setup('commit', '-qam', 'new gitlink')
    if by_id:
        r.setup('-C', 'sub', 'config', 'uploadpack.allowAnySHA1InWant', 'true')
        r.setup('-C', 'sub', 'reset', '--hard', 'HEAD^')
    yield step(*parent, 'fetch', '-q64', '--recurse-submodules=on-demand', 'origin')
    assert calls.read_text().splitlines() == ["-o SendEnv=GIT_PROTOCOL -4 fixture git-upload-pack '"+src+"'"
                                              for src in ['src', 'sub']+['sub']*by_id]
    assert r.setup(*parent, 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
    r.setup(*child, 'cat-file', '-e', target.decode())
    if not by_id:
        assert b' --ipv4 ' in r.setup(*child, 'reflog', 'show', '-1', '--format=%gs', 'origin/main')


def fetch_recursive_options(r):
    parent, child = recursive_options_repo(r)
    r.setup(*parent, 'config', 'remote.origin.serverOption', 'parent')
    r.setup(*child, 'config', 'remote.origin.serverOption', 'child')
    for flags, value in [(('--multiple', '-v', '-v', '-oone'), b'one'), (('--multiple', '-q'), b'parent'),
                         (('-v', '-v'), b'parent'), (('-qotwo',), b'two')]:
        r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child')
        r.setup('commit', '--allow-empty', '-qm', 'parent')
        packets = yield from fetch_packets(r, *parent, 'fetch', '--recurse-submodules', *flags, 'origin')
        sent = fetch_server_values(packets)
        assert sent == [value, value, b'child', b'child'], sent
        subject = r.setup(*child, 'reflog', 'show', '-1', '--format=%gs', 'origin/main')
        assert (b' -v -v ' if '-v' in flags else b' -q ') in subject
        assert b'server-option' not in subject
        for where, source in [(parent, ()), (child, ('-C', 'sub'))]:
            assert r.setup(*where, 'rev-parse', 'origin/main') == r.setup(*source, 'rev-parse', 'HEAD')


def fetch_recursive_upstream(r):
    parent, child = recursive_options_repo(r)
    r.setup(*parent, 'config', 'branch.autoSetupRebase', 'remote')
    r.setup(*parent, 'config', '--unset', 'branch.main.merge')
    r.setup(*parent, 'config', '--unset', 'branch.main.remote')
    child_config = r.root/'../client/.git/modules/sub/config'
    original = child_config.read_bytes()
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child')
    r.setup('checkout', '-qb', 'incoming')
    r.setup('commit', '--allow-empty', '-qm', 'incoming')
    yield step(*parent, 'fetch', '--atomic', '--recurse-submodules', '--set-upstream', 'origin', 'incoming')
    assert r.setup(*parent, 'config', 'branch.main.remote') == b'origin\n'
    assert r.setup(*parent, 'config', 'branch.main.merge') == b'refs/heads/incoming\n'
    assert r.setup(*parent, 'config', 'branch.main.rebase') == b'true\n'
    assert r.setup(*parent, 'rev-parse', '@{upstream}') == r.setup('rev-parse', 'HEAD')
    assert r.setup(*child, 'rev-parse', 'origin/main') == r.setup('-C', 'sub', 'rev-parse', 'HEAD')
    assert child_config.read_bytes() == original
    r.setup(*parent, 'fsck', '--full', '--strict')
    r.setup(*child, 'fsck', '--full', '--strict')


def fetch_recursive_defaults(r):
    parent, child = recursive_options_repo(r)
    r.setup(*child, 'config', 'remote.origin.uploadpack', './gate')
    r.write('../client/sub/gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    receipt = r.write('../client/.git/modules/sub/FETCH_HEAD', b'original\n')
    config = r.root/'../client/.git/modules/sub/config'
    saved = config.read_bytes()
    r.setup('commit', '--allow-empty', '-qm', 'parent')
    for key in ('branch.autoSetupRebase', 'branch.autoSetupMerge', 'push.default'):
        r.setup(*child, 'config', key, 'invalid')
        yield step(*parent, 'fetch', '--recurse-submodules', 'origin', 'main')
        assert not (r.root/'../client/sub/called').exists() and receipt.read_bytes() == b'original\n'
        assert r.setup(*parent, 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
        config.write_bytes(saved)
    r.setup(*child, 'config', '--unset', 'remote.origin.uploadpack')
    yield step(*parent, 'fetch', '--recurse-submodules', 'origin', 'main')
    assert receipt.read_bytes() != b'original\n'
    r.setup(*child, 'fsck', '--strict')


def fetch_parallel_actions(r):
    seed(r)
    for name in ('first', 'second'):
        r.setup('remote', 'add', name, '.')
    parallel_gate(r, 'first', 'second')
    import tempfile
    from pathlib import Path
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp).resolve()/'trace'
        r.env['GIT_TRACE'] = str(trace)
        yield step('-c', 'maintenance.auto=true', '-c', 'maintenance.autoDetach=false',
                   'fetch', '--jobs=2', '--no-write-fetch-head', '--all')
        del r.env['GIT_TRACE']
        data = trace.read_bytes()
        assert b'preparing to run up to 2 tasks' in data
        assert data.count(b'built-in: git maintenance') == 1, data
    for name in ('first', 'second'):
        action = r.setup('reflog', 'show', '-1', '--format=%gs', name+'/main')
        assert b'--end-of-options '+name.encode()+b':' in action


def policy_remotes(r):
    seed(r)
    for name in ('up', 'side.one'):
        r.setup('remote', 'add', name, '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    return r.write('.git/FETCH_HEAD', b'original\n')


def check_policy_failure(r, receipt, *config):
    yield step(*config, 'fetch', '--all', '-q', '--jobs=1', '--no-auto-maintenance')
    assert receipt.read_bytes() == b'original\n'
    assert not r.setup('for-each-ref', 'refs/remotes/')
    assert not (r.root/'called').exists()


def fetch_missing_fields(r):
    receipt = policy_remotes(r)
    for field in ('fetch', 'push', 'url', 'pushurl', 'proxy', 'proxyauthmethod', 'vcs'):
        key = 'remote.side.one.'+field
        yield from check_policy_failure(r, receipt, '-c', key)
        yield step('-c', key, 'ls-remote', '--upload-pack=./gate', 'up')
    with (r.root/'.git/config').open('ab') as f:
        f.write(b'[remote "not.selected"]\n fetch\n')
    yield step('ls-remote', '--get-url', 'up')
    yield step('fetch', '--upload-pack=./gate', 'up')
    assert receipt.read_bytes() == b'original\n' and not (r.root/'called').exists()


def fetch_missing_routes(r):
    receipt = policy_remotes(r)
    for key in ('branch.unused.remote', 'branch.unused.merge', 'branch.other.topic.pushremote',
                'url.other.path.insteadof', 'url.other.path.pushinsteadof', 'remote.pushdefault'):
        yield from check_policy_failure(r, receipt, '-c', key)
        yield step('-c', key, 'ls-remote', '--get-url', 'up')
    yield step('-c', 'branch.remote', '-c', 'remote.side.one.unknown', 'ls-remote', '--get-url', 'up')


def fetch_skipped_specs(r):
    receipt = policy_remotes(r)
    for field, raw in [('fetch', 'refs/*'), ('push', 'HEAD:'), ('fetch', 'bad..name'), ('push', 'bad..name')]:
        args = ('-c', 'remote.side.one.skipfetchall=true', '-c', 'remote.side.one.'+field+'='+raw)
        yield from check_policy_failure(r, receipt, *args)
        yield step(*args, 'ls-remote', '--get-url', 'up')
        yield step(*args, 'fetch', '--upload-pack=./gate', 'up')
        assert not (r.root/'called').exists()
    yield step('-c', 'remote.side.one.push=HEAD~1:next', '-c', 'remote.side.one.push=:',
               'ls-remote', '--get-url', 'up')


def fetch_negative_width(r):
    receipt = policy_remotes(r)
    local = r.setup('rev-parse', 'HEAD').strip().decode()
    foreign = 'a'*(64 if len(local) == 40 else 40)
    for field in ('fetch', 'push'):
        key = 'remote.side.one.'+field+'=^'
        yield from check_policy_failure(r, receipt, '-c', key+local)
        yield step('-c', key+foreign, 'ls-remote', '--get-url', 'side.one')
        yield step('-c', key+foreign, 'ls-remote', '--get-url', 'up')
    yield step('fetch', '-q', 'up', 'main', '^'+local)
    assert receipt.read_bytes() == b'original\n'
    yield step('fetch', '-q', 'up', 'main', '^'+foreign)
    assert receipt.read_bytes().startswith(local.encode())
    yield step('-c', 'remote.side.one.fetch=^'+foreign, 'fetch', '-q', '--all', '--jobs=1')
    assert len(receipt.read_bytes().splitlines()) == 2


def fetch_remote_booleans(r):
    receipt = policy_remotes(r)
    for field in ('prune', 'prunetags', 'mirror', 'skipfetchall', 'skipdefaultupdate'):
        key = 'remote.side.one.'+field
        yield from check_policy_failure(r, receipt, '-c', key+'=bad', '-c', key+'=true')
        yield step('-c', key+'=bad', 'ls-remote', '--get-url', 'up')
    yield from check_policy_failure(r, receipt, '-c', 'remote.side.one.prune=bad')
    yield step('-c', 'remote.up.prune=bad', 'fetch', '--no-prune', '--upload-pack=./gate', 'up')
    assert receipt.read_bytes() == b'original\n' and not (r.root/'called').exists()


def fetch_config_order(r):
    receipt = policy_remotes(r)
    for key in ('fetch.all', 'fetch.prune', 'fetch.prunetags', 'fetch.showforcedupdates', 'submodule.recurse'):
        yield from check_policy_failure(r, receipt, '-c', key+'=bad', '-c', key+'=true')
    yield from check_policy_failure(r, receipt, '-c', 'fetch.prune=bad')
    yield from check_policy_failure(r, receipt, '-c', 'fetch.output=bad', '-c', 'fetch.output=full')
    yield from check_policy_failure(r, receipt, '-c', 'fetch.output', '-c', 'fetch.output=compact')
    yield step('-c', 'fetch.prune=bad', 'ls-remote', '--get-url', 'up')
    yield step('-c', 'fetch.writecommitgraph=bad', '-c', 'fetch.writecommitgraph=false',
               'fetch', '-q', '--no-auto-maintenance', 'up')


def fetch_job_config(r):
    receipt = policy_remotes(r)
    for key in ('fetch.parallel', 'submodule.fetchjobs'):
        for suffix in ('', '=bad', '=-1', '=2147483648'):
            yield from check_policy_failure(r, receipt, '-c', key+suffix, '-c', key+'=1')
        yield step('-c', key+'=-1', 'fetch', '--jobs=1', '--upload-pack=./gate', 'up')
        assert not (r.root/'called').exists()
    yield step('-c', 'fetch.parallel=0x1', '-c', 'submodule.fetchjobs=0', 'fetch', '-q', '--all')


def fetch_skip_aliases(r):
    receipt = policy_remotes(r)
    for options, count in [(('skipfetchall',), 1), (('skipdefaultupdate',), 1),
                           (('skipfetchall=true', 'skipdefaultupdate=false'), 2),
                           (('skipfetchall=false', 'skipdefaultupdate=true'), 1),
                           (('skipdefaultupdate', 'skipfetchall='), 2)]:
        args = [arg for opt in options for arg in ('-c', 'remote.side.one.'+opt)]
        yield step(*args, 'fetch', '-q', '--all', '--jobs=1')
        assert len(receipt.read_bytes().splitlines()) == count
    yield step('-c', 'remote.side.one.skipfetchall', 'fetch', '-q', '--multiple', 'side.one')
    assert len(receipt.read_bytes().splitlines()) == 1
    yield step('-c', 'remote.up.skipdefaultupdate', '-c', 'remote.side.one.skipfetchall', 'fetch', '--all')
    assert receipt.read_bytes() == b''


def fetch_byte_policy(r):
    seed(r)
    r.setup('clone', '-q', '--bare', '.', '../peer')
    r.setup('-C', '../peer', 'config', 'remote.origin.url', '../repo')
    r.setup('update-ref', 'refs/remotes/up/gone', 'HEAD')
    r.setup('tag', 'stale')
    with (r.root/'.git/config').open('ab') as f:
        f.write(b'[fetch]\n prune = true\n pruneTags = true\n[remote "up-\xff"]\n url = ../peer\n'
                b' fetch = +refs/heads/*:refs/remotes/up/*\n prune = false\n pruneTags = false\n')
    yield step('fetch', '-q', b'up-\xff')
    assert r.setup('rev-parse', '--verify', 'refs/remotes/up/gone') == r.setup('rev-parse', 'HEAD')
    assert r.setup('tag', '-l') == b'stale\n'
    yield step('fetch', '-q', '--prune', b'up-\xff')
    assert not r.setup('for-each-ref', 'refs/remotes/up/gone')
    assert r.setup('tag', '-l') == b'stale\n'
    yield step('fetch', '-q', '--prune', '--prune-tags', b'up-\xff')
    assert not r.setup('tag', '-l')


def fetch_tag_options(r):
    prefetch_peer(r)
    key = 'remote.up.tagopt'
    r.setup('config', key, '--no-tags')
    for arg in (key+'=unknown', key+'=', key):
        yield step('-c', arg, 'fetch', '-q', 'up')
        assert not r.setup('tag', '-l')
    yield step('-c', key+'=--tags', '-c', key+'=ignore', 'fetch', '-q', '--no-tags', 'up')
    assert not r.setup('tag', '-l')
    yield step('-c', key+'=--tags', '-c', key+'=ignore', 'fetch', '-q', 'up')
    assert r.setup('tag', '-l') == b'one\n'
    yield step('-c', key, 'ls-remote', '--get-url', 'up')


def fetch_all(r):
    seed(r)
    for name in ('z', 'a', 'other'):
        r.setup('clone', '--no-local', '-q', '.', '../'+name)
        r.setup('-C', '../'+name, 'commit', '--allow-empty', '-qm', name)
    r.setup('remote', 'add', 'z', '../z')
    r.setup('remote', 'add', 'a', '../a')
    yield step('fetch', '--all')
    yield step('-c', 'fetch.bundleURI=', 'fetch', '--append', '--no-auto-gc', '--no-write-commit-graph', 'a')
    yield step('remote', 'add', '-f', 'other', '../other')
    yield step('fetch', '--all', '--porcelain', '-v')
    r.setup('config', 'remote.z.skipFetchAll', 'true')
    r.setup('-C', '../z', 'commit', '--allow-empty', '-qm', 'explicit')
    yield step('fetch', '--multiple', 'z', 'a')
    yield step('fetch', '--multiple', 'other')
    yield step('fetch', '--multiple', 'z', 'absent')
    r.setup('fsck', '--full', '--strict')


def sticky_clone(r):
    seed(r)
    yield step('-c', 'submodule.stickyRecursiveClone=true', 'clone', '-q', '--template=',
               '--recurse-submodules', '.', '../copy')
    yield step('-C', '../copy', 'config', '--local', '--get', 'submodule.recurse')


def recursive_mixed_names(r):
    seed(r)
    r.setup('clone', '-q', '.', 'sub')
    r.setup('submodule', 'add', './sub', 'sub')
    oid = r.setup('rev-parse', 'HEAD').decode().strip()
    r.setup('update-index', '--add', '--cacheinfo', f'160000,{oid},ignored')
    manifest = r.cwd/'.gitmodules'
    r.write('.gitmodules', manifest.read_bytes() + b'[submodule "../ignored"]\npath = ignored\nurl = ./sub\n')
    r.setup('add', '.gitmodules')
    r.setup('commit', '-qm', 'mixed submodule names')
    r.env['GIT_TEMPLATE_DIR'] = str(r.write('../templates/info/exclude', b'ignore-me\n').parent.parent)
    yield step('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules', '.', '../mixed')
    assert (r.base/'mixed/sub/.git').is_file()
    assert not (r.base/'mixed/ignored/.git').exists()
    assert not (r.base/'mixed/.git/ignored').exists()


def clone_source(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    template = r.write('../templates/info/exclude', b'ignore-me\n').parent.parent
    r.env.update(GIT_DEFAULT_REF_FORMAT=refs, GIT_DEFAULT_HASH=r.algo, GIT_TEMPLATE_DIR=str(template))
    return refs


def transfer_progress(r, command, version, flags, enabled, ssh=False):
    clone_source(r)
    if ssh:
        ssh_script(r)
    url = 'fixture:'+str(r.cwd) if ssh else r.cwd.as_uri()
    args = ['-c', 'protocol.version='+str(version)]
    if command == 'clone':
        args.extend(['clone', *flags, url, '../progress'])
    else:
        r.setup('init', '-q', '-b', 'main', '../progress')
        args.extend(['-C', '../progress', command, *flags, url, 'HEAD'])
    trace = yield from fetch_packets(r, *args)
    # Check the transmitted request, not the server's advertised capabilities.
    lines = [line for line in trace.splitlines() if b'> want ' in line or b'> no-progress' in line]
    assert any(b'> want ' in line for line in lines)
    assert any(b'no-progress' in line for line in lines) == (not enabled)
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('-C', '../progress', 'cat-file', '-e', oid+':a')
    if command == 'clone':
        assert r.setup('-C', '../progress', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
        assert (r.base/'progress/a').read_bytes() == b'first\n'
    elif command == 'fetch-pack':
        assert not (r.base/'progress/.git/FETCH_HEAD').exists()
    else:
        assert r.setup('-C', '../progress', 'rev-parse', 'FETCH_HEAD') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../progress', 'fsck', '--strict')


def clone_verbosity(r):
    clone_source(r)
    r.setup('branch', 'other')
    r.setup('tag', 'first')
    r.setup('commit', '-qm', 'next', '--allow-empty')
    for name, flags in [('all', ['-vv']), ('one', ['-qvv', '--single-branch', '-bother']),
                        ('quiet', ['-vnq']), ('normal', ['-q', '--no-quiet', '-v', '--no-verbose'])]:
        dest = '../'+name
        yield step('clone', *flags, '--no-progress', r.cwd.as_uri(), dest)
        assert r.setup('-C', dest, 'rev-parse', 'HEAD') == r.setup('rev-parse', 'other' if name == 'one' else 'HEAD')
        assert (r.base/name/'a').exists() == (name != 'quiet')
        r.setup('-C', dest, 'fsck', '--strict')


def recursive_clone(r, options=None):
    refs = clone_source(r)
    r.setup('clone', '-q', '.', 'sub')
    r.setup('-C', 'sub', 'remote', 'remove', 'origin')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'add submodule')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'next')
    if options == 'filter':
        for source in ('.', 'sub'):
            r.setup('-C', source, 'config', 'uploadpack.allowFilter', 'true')
        yield step('-c', 'protocol.file.allow=always', '-c', 'clone.filterSubmodules=true', 'clone', '-q',
                   '--recurse-submodules', '--filter=blob:none', r.cwd.as_uri(), '../recursive')
        yield step('-C', '../recursive/sub', 'config', 'remote.origin.partialclonefilter')
    elif options == 'storage':
        other = 'reftable' if refs == 'files' else 'files'
        r.setup('-C', 'sub', 'branch', 'other')
        yield step('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules', '--single-branch',
                   '--ref-storage-format='+other, '.', '../recursive')
        yield step('-C', '../recursive/sub', 'rev-parse', '--show-ref-storage-format')
        yield step('-C', '../recursive/sub', 'for-each-ref', '--format=%(refname)', 'refs/remotes')
    else:
        yield step('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules', '.', '../recursive')
    for path in ('../recursive', '../recursive/sub'):
        r.setup('-C', path, 'fsck', '--full', '--strict')
        assert not r.setup('-C', path, 'status', '--porcelain')
    assert r.setup('-C', '../recursive/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD:sub')
    assert (r.root/'../recursive/.git/modules/sub/info/exclude').read_bytes() == b'ignore-me\n'


def shallow_children(r, parent_depth, child_depth):
    clone_source(r)
    r.setup('clone', '-q', '.', 'sub')
    r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'child tip')
    r.setup('submodule', 'add', './sub', 'sub')
    r.setup('commit', '-qm', 'pin child')
    r.setup('commit', '--allow-empty', '-qm', 'parent tip')
    flags = ['--depth=2'] if parent_depth else ['--single-branch']
    if child_depth:
        flags.extend(['--no-shallow-submodules', '--shallow-submodules'])
    else:
        flags.extend(['--shallow-submodules', '--no-shallow-submodules'])
    yield step('-c', 'protocol.file.allow=always', 'clone', '-q', '--recurse-submodules',
               r.cwd.as_uri(), *flags, '../recursive')
    for path, count in [('../recursive', 2 if parent_depth else 3), ('../recursive/sub', 1 if child_depth else 2)]:
        assert int(r.setup('-C', path, 'rev-list', '--count', 'HEAD')) == count
        r.setup('-C', path, 'fsck', '--full', '--strict')
    assert r.setup('-C', '../recursive/sub', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD:sub')
    assert (r.base/'recursive/.git/modules/sub/shallow').exists() == child_depth
    assert (r.base/'recursive/.git/shallow').exists() == parent_depth
    assert (r.base/'recursive/sub/a').read_bytes() == b'first\n'


def separate_clone(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.write('../admin/keep', b'')
    yield step('clone', '-q', '--no-checkout', '--separate-git-dir', '../admin/.git',
               '--template=', '--ref-storage-format='+refs, '.', '../checkout')
    r.setup('-C', '../checkout', 'fsck', '--full', '--strict')
    # t5601: clone a gitfile itself, then fetch via either spelling.
    yield step('clone', '-q', '--template=', '--ref-format='+refs, '../checkout/.git', '../again')
    tip = r.setup('-C', '../again', 'rev-parse', 'HEAD').strip()
    for url in ('../checkout/.git', '../checkout'):
        yield step('-C', '../again', 'fetch', '-q', url)
        expected = tip+b'\t\t'+url.removesuffix('.git').encode()+b'\n'
        assert (r.base/'again/.git/FETCH_HEAD').read_bytes() == expected
    r.setup('-C', '../again', 'fsck', '--full', '--strict')


def proxy_fetch(r):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('-C', '../source', 'commit', '-qm', 'remote', '--allow-empty')
    r.write('proxy', b'''#!/usr/bin/env python3
import os, sys
assert sys.argv[1:] == ['repo.example.com', '9418']
length = int(os.read(0, 4), 16)
request = os.read(0, length-4)
assert request == b'git-upload-pack /source\\x00host=repo.example.com\\x00\\x00version=2\\x00', request
open('requests', 'ab').write(request)
os.execvp('git-upload-pack', ['git-upload-pack', '../source'])
''').chmod(0o755)
    r.setup('config', '--add', 'core.gitproxy', 'none for bad.example.com')
    r.setup('config', '--add', 'core.gitproxy', './proxy for example.com')
    yield step('-c', 'protocol.version=2', 'fetch', 'git://repo.example.com/source')
    yield step('ls-remote', 'git://-repo.example.com/source')
    assert (r.root/'requests').read_bytes().count(b'git-upload-pack') == 1


def wildcard_symref(r):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('remote', 'add', 'origin', '.')
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    r.setup('symbolic-ref', 'refs/remotes/origin/HEAD', 'refs/remotes/origin/main')
    r.setup('-C', '../source', 'commit', '-qm', 'ahead', '--allow-empty')
    r.setup('-C', '../source', 'update-ref', 'refs/remotes/origin/main', 'HEAD')
    yield step('fetch', '--porcelain', '../source', 'refs/remotes/*:refs/remotes/*')
    assert r.setup('symbolic-ref', 'refs/remotes/origin/HEAD') == b'refs/remotes/origin/main\n'
    assert r.setup('rev-parse', 'origin/main') == r.setup('-C', '../source', 'rev-parse', 'HEAD')


def merge_shorthand(r, staged=False):
    seed(r)
    r.setup('tag', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('branch', 'topic')
    r.setup('config', 'remote.up.url', '.')
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'topic')
    if staged:
        (r.root/'.git/modules').mkdir()
    fetch = ('fetch', '--recurse-submodules' if staged else '--no-recurse-submodules', '--no-tags', 'up')
    head = r.root/'.git/FETCH_HEAD'
    for namespaces in [('heads',), ('heads', 'tags'), ('tags', 'heads')]:
        for ns in namespaces:
            r.setup('config', '--add', 'remote.up.fetch', '+refs/'+ns+'/*:refs/test/'+ns+'/*')
        yield step(*fetch)
        expected = r.setup('rev-parse', 'refs/'+namespaces[0]+'/topic').strip()
        assert [line.split(b'\t')[0] for line in head.read_bytes().splitlines() if b'\t\t' in line] == [expected]
        r.setup('config', '--unset-all', 'remote.up.fetch')
    r.setup('config', '--add', 'remote.up.fetch', '+refs/heads/*:refs/test/heads/*')
    r.setup('config', '--add', 'remote.up.fetch', '+refs/tags/*:refs/test/tags/*')
    r.setup('config', '--add', 'remote.up.fetch', '^refs/heads/topic')
    yield step(*fetch)
    assert b'\t\t' not in head.read_bytes()


def merge_prefix(r, staged=False):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('config', 'remote.up.url', '.')
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'topic')
    if staged:
        (r.root/'.git/modules').mkdir()
    fetch = ('fetch', '--recurse-submodules' if staged else '--no-recurse-submodules', '--no-tags', 'up')
    head = r.root/'.git/FETCH_HEAD'
    for protocol in ('0', '2'):
        yield step('-c', 'protocol.version='+protocol, *fetch)
        assert bool(head.read_bytes()) == (protocol == '0')
    r.setup('config', 'branch.main.merge', 'refs/heads/topic')
    yield step('-c', 'protocol.version=2', *fetch)
    assert b"\t\tbranch 'topic'" in head.read_bytes()


def implicit_head(r):
    seed(r)
    r.setup('remote', 'add', 'tracked', '.')
    r.setup('config', 'branch.main.remote', 'tracked')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('config', 'remote.other.url', '.')
    tip = r.setup('rev-parse', 'HEAD').strip()
    yield step('fetch', '-q', 'other')
    assert (r.root/'.git/FETCH_HEAD').read_bytes() == tip+b'\t\t.\n'
    r.setup('config', 'remote.other.fetch', 'HEAD')
    yield step('fetch', '-q', 'other')
    assert (r.root/'.git/FETCH_HEAD').read_bytes() == tip+b'\tnot-for-merge\t.\n'


def fetch_filters(r):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '--ref-format='+refs, '../empty')
    r.setup('-C', '../empty', 'remote', 'add', 'origin', '../repo')
    yield step('-C', '../empty', 'fetch', '--filter=blob:none', '--filter=tree:1', 'origin')
    assert r.setup('-C', '../empty', 'config', 'remote.origin.partialclonefilter').strip() == b'combine:blob:none+tree:1'
    r.setup('-C', '../empty', 'fsck', '--full', '--strict')


def pack_sought(r, mode):
    clone_source(r)
    old = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '--allow-empty', '-qm', 'next')
    tip = r.setup('rev-parse', 'HEAD').strip()
    r.setup('init', '-q', '-b', 'main', '../client')
    client = ('-C', '../client')
    args = []
    if mode == 'names':
        args = [old.decode()+' refs/heads/main']
        data = tip+b' refs/heads/main\n'+old+b' HEAD\nHEAD'
    elif mode == 'literal':
        data = old+b' '+old+b'\n'+old+b' '+tip+b'\n'
    elif mode == 'width':
        other = b'1'*(40 if r.algo == 'sha256' else 64)
        data = other+b' HEAD\n'+tip+b' missing\nrefs/heads/main'
    elif mode == 'blank':
        data = b'\nrefs/heads/main\n\nHEAD\r\n'
    else:
        data = b'refs/heads/main\0suffix\n'
    yield step(*client, 'fetch-pack', '--no-progress', '--stdin', '../repo', *args, data=data)
    expected = old if mode == 'literal' else tip
    assert r.setup(*client, 'cat-file', '-t', expected.decode()) == b'commit\n'
    if mode == 'literal':
        assert r.call(r.git, [*client, 'cat-file', '-e', tip.decode()])[0] != 0
    assert not r.setup(*client, 'for-each-ref')
    assert not (r.root/'../client/.git/FETCH_HEAD').exists()
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_unadvertised(r):
    seed(r)
    old = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit', '--allow-empty', '-qm', 'next')
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('clone', '-q', '--no-local', '.', '../client')
    for version in ('0', '2'):
        yield step('-C', '../client', '-c', 'protocol.version='+version, 'fetch-pack', '--no-progress',
                   '../repo', old, tip)
    r.setup('-C', '../client', 'fsck', '--full', '--strict')


def pack_partial_depth(r, mode):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.write('rules', b'/dir/\n')
    r.write('dir/b', b'included\n')
    for n in range(3):
        r.write('a', str(n).encode()+b'\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', str(n))
    r.setup('branch', 'old', 'HEAD~2')
    ids = r.setup('rev-parse', 'HEAD', 'HEAD^', 'HEAD~2', 'HEAD~3', 'HEAD:', 'HEAD^:',
                  'HEAD:a', 'HEAD:dir/b', 'HEAD:rules').splitlines()
    client = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    dot = r.base/'client/.git'
    packs = dot/'objects/pack'
    shallow = dot/'shallow'
    receipt = dot/'FETCH_HEAD'
    prior = mode in ('relative', 'absolute', 'unshallow', 'same')
    if prior:
        r.setup(*client, 'fetch', '-q', '--depth=1', '--no-write-fetch-head', '../repo', 'HEAD:refs/heads/base')
        assert shallow.read_bytes() == ids[0]+b'\n'
    registered = mode in ('registered', 'registered-tree', 'unmarked')
    if registered:
        r.setup(*client, 'config', 'remote.origin.promisor', 'true')
    receipt.write_bytes(b'previous\n')
    config = (dot/'config').read_bytes()
    refs = r.setup(*client, 'for-each-ref')
    depth = {'same': '1', 'unshallow': '2147483647'}.get(mode, '2')
    args = ['--shallow-exclude=old' if mode == 'exclude' else '--depth='+depth]
    if mode == 'relative':
        args.append('--deepen-relative')
    if mode in ('clone', 'clone-tree'):
        args.append('--cloning')
    marked = mode in ('marked', 'full', 'registered', 'registered-tree', 'strict', 'strict-full', 'clone-tree')
    if marked:
        args.append('--from-promisor')
    if mode in ('strict', 'strict-full'):
        args.append('--check-self-contained-and-connected')
    if mode not in ('full', 'strict-full'):
        spec = {'sparse': 'sparse:oid=main:rules', 'limit': 'blob:limit=3', 'type': 'object:type=tree',
                'registered-tree': 'tree:0', 'clone-tree': 'tree:0'}.get(mode, 'blob:none')
        args.append('--filter='+spec)
    if mode == 'combined':
        args.append('--filter=blob:limit=3')
    packets = yield from fetch_packets(r, *client, '-c', 'protocol.version='+('0' if mode == 'legacy' else '2'),
                                       'fetch-pack', '--no-progress', *args, '../repo', 'HEAD')
    if mode != 'legacy':
        requests = (line.split(b'fetch-pack> ', 1)[1] for line in packets.splitlines() if b'fetch-pack> ' in line)
        sent = [line for line in requests if line.startswith((b'shallow ', b'deepen', b'filter '))]
        expected = [b'shallow '+ids[0]] if prior else []
        expected.append(b'deepen-not old' if mode == 'exclude' else b'deepen '+depth.encode())
        if mode == 'relative':
            expected.append(b'deepen-relative')
        if mode not in ('full', 'strict-full'):
            expected.append(b'filter '+(b'combine:blob:none+blob:limit=3' if mode == 'combined' else spec.encode()))
        assert sent == expected, (sent, expected)
    # A wire omission is not evidence of a registered promise. A rejected
    # deepening leaves the verified objects but must not move the old cut.
    if prior:
        assert shallow.read_bytes() == ids[0]+b'\n'
    elif mode in ('clone', 'clone-tree', 'registered', 'registered-tree', 'full', 'strict-full'):
        assert shallow.read_bytes() == ids[1]+b'\n'
    else:
        assert not shallow.exists()
    expected = {'relative': '111011111', 'absolute': '110011111', 'unshallow': '111111111',
                'same': '100010111', 'full': '110011111', 'strict-full': '110011111',
                'clone-tree': '110000000', 'registered-tree': '110000000', 'strict': '000000000',
                'sparse': '110011010', 'limit': '110011100', 'type': '100011000'}.get(mode, '110011000')
    objects = set(r.setup(*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
    assert ''.join('1' if oid in objects else '0' for oid in ids) == expected, (mode, objects)
    markers = list(packs.glob('*.promisor'))
    assert len(markers) == int(marked and mode != 'strict')
    for marker in markers:
        assert marker.read_bytes() == b''
        r.setup(*client, 'verify-pack', str(marker.with_suffix('.idx')))
    assert not list(dot.rglob('*.lock')) and not list(packs.glob('*.keep'))
    assert (dot/'config').read_bytes() == config and receipt.read_bytes() == b'previous\n'
    assert r.setup(*client, 'for-each-ref') == refs
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_depth(r, mode):
    clone_source(r)
    ids = [r.setup('rev-parse', 'HEAD').strip()]
    for n in range(1, 5):
        r.env['GIT_COMMITTER_DATE'] = str(1700000020 + n*2)+' +0000'
        r.write('a', str(n).encode()+b'\n')
        r.setup('commit', '-qam', 'step '+str(n))
        ids.append(r.setup('rev-parse', 'HEAD').strip())
    r.setup('tag', 'first', ids[0].decode())
    r.setup('tag', 'second', ids[1].decode())
    r.setup('tag', '-a', 'pin', '-m', 'pin', 'first')
    client = ('-C', '../client')
    git = r.root/'../client/.git'
    if mode == 'relative':
        r.setup('clone', '-q', '--no-local', '--depth=1', '.', '../client')
    else:
        r.setup('init', '-q', '-b', 'main', '../client')
    names = ['HEAD']
    if mode == 'relative':
        flags = ['--deepen-relative', '--depth=0x2']
        expected = [ids[2]]
    elif mode == 'reset':
        flags = ['--depth=1', '--depth=0']
        expected = []
    elif mode == 'revisions':
        flags = ['--shallow-exclude=second', '--shallow-since=2023-11-14T22:13:46Z',
                 '--shallow-exclude=first', '--shallow-exclude=second']
        expected = [ids[3]]
    else:
        flags = ['--depth=1', '--all']
        names = [] if mode == 'all' else ['refs/tags/pin']
        expected = [ids[4]] if not names else [ids[0], ids[4]]
    packets = yield from fetch_packets(r, *client, 'fetch-pack', '--no-progress', *flags, '../repo', *names)
    if mode == 'revisions':
        lines = [line.split(b'> ', 1)[1] for line in packets.splitlines() if b'> deepen-' in line]
        assert lines == [b'deepen-since 1700000026', b'deepen-not second', b'deepen-not first', b'deepen-not second'], lines
    if mode == 'relative':
        assert b'> deepen-relative' in packets
    if mode in ('all', 'explicit'):
        assert packets.count(b'> want '+ids[4]) == 2
    shallow = git/'shallow'
    if expected:
        assert sorted(shallow.read_bytes().splitlines()) == sorted(expected)
    else:
        assert not shallow.exists()
    assert not (git/'shallow.lock').exists() and not (git/'FETCH_HEAD').exists()
    assert not list((git/'objects/pack').glob('*.keep'))
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_update_shallow(r):
    clone_source(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    tip = r.setup('rev-parse', 'HEAD').strip()
    r.setup('clone', '-q', '--no-local', '--depth=1', '.', '../source')
    r.setup('init', '-q', '-b', 'main', '../client')
    client = ('-C', '../client')
    yield step(*client, 'fetch-pack', '--no-progress', '--update-shallow', '--stdin', '../source',
               data=tip+b' refs/heads/main\n')
    git = r.root/'../client/.git'
    assert (git/'shallow').read_bytes() == tip+b'\n'
    assert r.setup(*client, 'rev-list', '--count', tip.decode()) == b'1\n'
    assert not (git/'shallow.lock').exists() and not (git/'FETCH_HEAD').exists()
    r.setup(*client, 'fsck', '--full', '--strict')


def protected_depth(r, relative, filtered):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.write('rules', b'/dir/\n')
    for n in range(3):
        r.write('a', str(n).encode()+b'\n')
        r.write('dir/b', b'yes\n')
        r.setup('add', '.')
        r.setup('commit', '-qm', str(n))
    client = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*client, 'fetch', '-q', '--depth=1', '--no-write-fetch-head', '../repo', 'HEAD:refs/heads/old')
    dot = r.base/'client/.git'
    packs = dot/'objects/pack'
    cut = dot/'shallow'
    commits = r.setup('rev-list', 'HEAD').splitlines()
    assert cut.read_bytes().splitlines() == commits[:1] and not list(packs.iterdir())
    args = ['--depth=2', '--from-promisor']
    if filtered:
        r.setup(*client, 'config', 'remote.origin.promisor', 'true')
        args.append('--filter=blob:none')
    if relative:
        args.append('--deepen-relative')
    refs = r.setup(*client, 'for-each-ref')
    yield step(*client, 'fetch-pack', '--no-progress', *args, '../repo', 'HEAD')
    end = 2 if relative else 1
    assert cut.read_bytes() == commits[end]+b'\n'
    expected = set(commits[1:end+1])
    for i in range(1, end+1):
        paths = ('', 'dir') if filtered else ('', 'dir', 'dir/b', 'rules', 'a')
        expected.update(r.setup('rev-parse', *(f'HEAD~{i}:'+path for path in paths)).splitlines())
    groups = []
    for idx in packs.glob('*.idx'):
        r.setup(*client, 'verify-pack', str(idx))
        assert idx.with_suffix('.promisor').read_bytes() == b''
        groups.append({row.split()[1] for row in r.setup(*client, 'show-index', data=idx.read_bytes()).splitlines()})
    # The local probe order depends on the hashed object IDs. In this fixture
    # only SHA-1 relative depth avoids an empty auxiliary protection pack.
    assert sorted(groups, key=len) == ([expected] if relative and r.algo == 'sha1' else [set(), expected]), groups
    assert r.setup(*client, 'for-each-ref') == refs and not (dot/'FETCH_HEAD').exists()
    assert not list(dot.rglob('*.lock')) and not list(packs.glob('*.keep'))
    r.setup(*client, 'fsck', '--full', '--strict')


def shallow_rounds(r, mode, *, depth=False):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    for n in range(5):
        r.setup('commit', '--allow-empty', '-qm', 'base '+str(n))
    r.setup('branch', 'seed')
    client = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*client, 'fetch', '-q', '--depth=3', '--no-write-fetch-head', '../repo', 'seed:refs/heads/base')
    r.setup(*client, 'switch', '-q', 'base')
    r.setup('branch', '-D', 'seed')
    r.write('a', b'changed\n')
    r.setup('commit', '-qam', 'tip')
    history = r.setup('rev-list', 'HEAD').splitlines()
    r.setup('switch', '--orphan', 'isolated')
    r.write('a', b'unrelated\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'isolated')
    r.setup('switch', '-q', 'main')
    dot = r.base/'client/.git'
    cut = dot/'shallow'
    assert cut.read_bytes() == history[3]+b'\n'
    if mode == 'multiple':
        # Git advertises grafts by ID, not in the input file's order.
        cut.write_bytes(b''.join(oid+b'\n' for oid in sorted(history[2:4], reverse=True)))
    if mode == 'stored':
        for oid in history[4:]:
            path = '.git/objects/'+oid[:2].decode()+'/'+oid[2:].decode()
            r.write('../client/'+path, (r.cwd/path).read_bytes())
            r.setup(*client, 'cat-file', '-e', oid.decode())
    porcelain = mode in ('fetch', 'recursive', 'restricted')
    if mode == 'recursive':
        (dot/'modules').mkdir()
    if porcelain or mode in ('diverged', 'skipping', 'batch'):
        for n in range(17 if mode == 'batch' else 2):
            r.setup(*client, 'commit', '--allow-empty', '-qm', 'local '+str(n))
    if mode == 'restricted':
        tree = r.setup(*client, 'rev-parse', 'HEAD:').strip().decode()
        excluded = r.setup(*client, 'commit-tree', tree, '-m', 'other root').strip().decode()
        r.setup(*client, 'branch', 'excluded', excluded)
    before = cut.read_bytes(), cut.stat().st_ino
    local = r.setup(*client, 'rev-list', 'HEAD').splitlines()
    assert local[-1] == history[2 if mode == 'multiple' else 3]
    if mode in ('noop', 'skipping'):
        r.setup(*client, 'config', 'fetch.negotiationAlgorithm', mode)
    unrelated = mode in ('isolated', 'multiple', 'stored', 'batch', 'nested')
    name = 'refs/heads/isolated' if unrelated else 'refs/heads/main'
    tip, blob = r.setup('rev-parse', name, name+':a').splitlines()
    source = '../repo'
    if mode == 'source':
        r.setup('clone', '-q', '--depth=1', '--no-local', '.', '../source')
        r.setup('-C', '../source', 'config', 'uploadpack.allowFilter', 'true')
        source = '../source'
    filtered = not porcelain and (unrelated if depth else mode != 'plain')
    if depth and filtered:
        r.setup(*client, 'config', 'remote.origin.promisor', 'true')
    config = (dot/'config').read_bytes()
    refs = r.setup(*client, 'for-each-ref')
    args = ['-c', 'protocol.version='+('0' if mode == 'legacy' else '2')]
    if porcelain:
        args.extend(['fetch', '-q', '--no-auto-maintenance',
                     '--recurse-submodules' if mode == 'recursive' else '--no-recurse-submodules'])
        if mode == 'restricted':
            args.append('--negotiation-tip=base')
        name += ':refs/remotes/other/main'
    else:
        args.extend(['fetch-pack', '--no-progress'])
        if mode == 'nested':
            args.extend(['--filter=tree:2', '--filter=combine:tree:1+blob:none'])
        elif filtered:
            args.append('--filter=blob:none')
        if mode in ('refetch', 'update'):
            args.append('--refetch' if mode == 'refetch' else '--update-shallow')
    deepen = []
    if depth:
        if filtered:
            args.append('--from-promisor')
        if mode == 'exclude':
            r.setup('branch', 'cut', 'HEAD~3')
            args.append('--shallow-exclude=cut')
            deepen = [b'deepen-not cut']
        else:
            amount = '2147483647' if mode == 'full' else '2'
            args.append('--depth='+amount)
            deepen = [b'deepen '+amount.encode()]
            if mode == 'relative':
                args.append('--deepen-relative')
                deepen.append(b'deepen-relative')
    packets = yield from fetch_packets(r, *client, *args, source, name)
    sent = [line.split(b'> ', 1)[1] for line in packets.splitlines()
            if b'fetch-pack> ' in line or b'fetch> ' in line]
    sent = [line for line in sent if line.startswith((b'shallow ', b'deepen', b'filter ', b'want ', b'have ', b'done'))]
    roots = [b'shallow '+oid for oid in sorted(before[0].splitlines())]
    filters = [b'filter blob:none'] if filtered else []
    if mode == 'nested':
        filters = [b'filter combine:tree:2+combine:tree:1%2bblob:none']
    request = [*roots, *deepen, *filters, b'want '+tip]
    haves = [b'have '+oid for oid in local]
    if mode == 'legacy':
        assert sent[0].startswith(b'want '+tip+b' ')
        assert sent[1:] == [*roots, *filters, *haves, b'done']
    else:
        if mode in ('noop', 'refetch'):
            expected = [*request, b'done']
        elif mode == 'batch':
            expected = [*request, *haves[:16], *request, *haves[16:], *request, haves[17], b'done']
        elif unrelated:
            expected = [*request, *haves, *request, haves[0], b'done']
        elif mode == 'source':
            expected = [*request, *haves, *request, b'done']
        else:
            expected = request + (haves[::2] if mode == 'skipping' else haves)
        assert sent == expected, (sent, expected)
    objects = set(r.setup(*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
    assert tip in objects and (blob in objects) == (not filtered)
    if not depth:
        assert (cut.read_bytes(), cut.stat().st_ino) == before
    elif mode == 'full':
        assert not cut.exists() and set(history) <= objects
    else:
        cuts = before[0].splitlines()
        if mode == 'relative':
            cuts = [history[5]]
        elif not unrelated:
            cuts.append(history[{'source': 0, 'exclude': 2}.get(mode, 1)])
        assert cut.read_bytes().splitlines() == sorted(cuts) and set(cuts) <= objects
    assert (dot/'config').read_bytes() == config and not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    if porcelain:
        assert r.setup(*client, 'rev-parse', 'other/main').strip() == tip
        assert (dot/'FETCH_HEAD').read_bytes().startswith(tip+b'\t')
    else:
        assert not (dot/'FETCH_HEAD').exists() and r.setup(*client, 'for-each-ref') == refs
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_source_cut(r, mode):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('branch', 'old')
    for n in range(3):
        r.write('a', str(n).encode()+b'\n')
        r.setup('commit', '-qam', str(n))
    tip, cut, parent, old, tree, blob = r.setup('rev-parse', 'HEAD', 'HEAD^', 'HEAD~2', 'old', 'HEAD:', 'HEAD:a').splitlines()
    client = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    dot = r.base/'client/.git'
    shallow = dot/'shallow'
    local = mode.startswith(('local', 'both'))
    filtered_parents = mode in ('hint-type', 'both-type')
    if local:
        if mode == 'local-marked':
            r.setup(*client, 'fetch-pack', '--no-progress', '--depth=1', '--from-promisor', '../repo', 'refs/heads/old')
            r.setup(*client, 'update-ref', 'refs/heads/old', old.decode())
        else:
            r.setup(*client, 'fetch', '-q', '--depth=1', '--no-write-fetch-head', '../repo', 'old:refs/heads/old')
        assert shallow.read_bytes() == old+b'\n'
        inode = shallow.stat().st_ino
    source = not mode.startswith('local')
    if source:
        r.setup('clone', '-q', '--depth=2', '--no-local', '.', '../source')
        r.setup('-C', '../source', 'config', 'uploadpack.allowFilter', 'true')
    before = r.setup(*client, 'for-each-ref')
    config = (dot/'config').read_bytes()
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    filtered = mode not in ('plain', 'legacy', 'marked', 'literal', 'local-marked')
    marked = mode in ('marked', 'filtered-marked', 'local-marked', 'hint-marked', 'local-strict')
    update = mode.startswith('hint') or mode in ('literal', 'both-update', 'both-type')
    version = '0' if mode in ('legacy', 'local-legacy') else '2'
    args = ['-c', 'protocol.version='+version, 'fetch-pack', '--no-progress']
    spec = 'object:type=tree' if filtered_parents else 'blob:none'
    if filtered:
        args.append('--filter='+spec)
    if marked:
        args.append('--from-promisor')
    if mode == 'local-refetch':
        args.append('--refetch')
    if mode == 'local-strict':
        args.append('--check-self-contained-and-connected')
    if mode == 'clone':
        args.append('--cloning')
    if update:
        args.append('--update-shallow')
    name = 'refs/heads/old' if mode == 'local-same' else 'HEAD'
    if update:
        name = tip.decode() if mode == 'literal' else tip.decode()+' refs/heads/main'
    packets = yield from fetch_packets(r, *client, *args, '../source' if source else '../repo', name)
    sent = [line.split(b'fetch-pack> ')[1] for line in packets.splitlines() if b'fetch-pack> ' in line]
    transfer = mode != 'local-same'
    if version == '2':
        # The server can return a pack immediately or require another request.
        # Every request must describe the same local boundary, filter and tip.
        requests = [line for line in sent if line.startswith((b'shallow ', b'filter ', b'want '))]
        expected = [b'shallow '+old] if local else []
        if filtered:
            expected.append(b'filter '+spec.encode())
        expected.append(b'want '+tip)
        rounds = sent.count(b'command=fetch')
        assert (rounds > 0) == transfer and requests == expected * rounds, (requests, rounds)
    else:
        assert sent.count(b'filter blob:none') == int(filtered)
    roots = [old] if local else []
    if (update and not filtered_parents) or mode == 'clone':
        roots.append(cut)
    if roots:
        assert shallow.read_bytes().splitlines() == roots
        if local and not update:
            assert shallow.stat().st_ino == inode
    else:
        assert not shallow.exists()
    installed = transfer and mode != 'local-strict'
    ids = set(r.setup(*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
    assert (tip in ids) == (tree in ids) == installed
    assert (cut in ids) == (installed and not filtered_parents)
    assert (parent in ids) == (installed and not source)
    assert (blob in ids) == (installed and not filtered)
    assert (old in ids) == local
    assert r.setup(*client, 'for-each-ref') == before and receipt.read_bytes() == b'previous\n'
    assert (dot/'config').read_bytes() == config and not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    markers = list(dot.rglob('*.promisor'))
    assert len(markers) == (2 if mode == 'local-marked' else int(marked and installed))
    for marker in markers:
        assert marker.read_bytes() == b''
        r.setup(*client, 'verify-pack', str(marker.with_suffix('.idx')))
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_sought_roots(r, mode):
    clone_source(r)
    r.setup('branch', 'base')
    roots = []
    names = []
    for name in ('left', 'right'):
        r.setup('switch', '-qc', name, 'base')
        r.setup('commit', '--allow-empty', '-qm', name)
        roots.append(r.setup('rev-parse', 'HEAD').strip())
        r.setup('commit', '--allow-empty', '-qm', 'tip '+name)
        r.setup('tag', '-am', name, name+'-tag')
        ref = 'refs/tags/'+name+'-tag' if mode == 'tag' else 'refs/heads/'+name
        names.append(r.setup('rev-parse', ref).strip()+b' '+ref.encode()+b'\n')
    r.write('.git/shallow', b''.join(oid+b'\n' for oid in reversed(roots)))
    r.setup('init', '-qb', 'local', '../client')
    client = ('-C', '../client')
    dot = r.base/'client/.git'
    args = ['fetch-pack', '--no-progress', '--stdin', '--update-shallow']
    if mode == 'all':
        args.append('--all')
    data = b''.join(names) if mode == 'pair' else names[0]
    yield step(*client, *args, '../repo', data=data)
    expected = roots if mode == 'pair' else roots[:1]
    assert sorted((dot/'shallow').read_bytes().splitlines()) == sorted(expected)
    assert not r.setup(*client, 'for-each-ref') and not (dot/'FETCH_HEAD').exists()
    assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_local_selection(r, mode):
    clone_source(r)
    r.setup('branch', 'old')
    r.setup('tag', '-am', 'inner', 'inner')
    r.setup('tag', '-am', 'outer', 'outer', 'inner')
    r.setup('tag', '-am', 'direct', 'direct', 'HEAD:a')
    r.setup('tag', 'blob', 'HEAD:a')
    r.setup('tag', 'tree', 'HEAD:')
    for n in range(1, 4):
        if mode != 'equal-dates':
            r.env['GIT_COMMITTER_DATE'] = f'{1700000000+n} +0000'
        r.setup('commit', '-qm', str(n), '--allow-empty')
    main, old, outer, direct, blob, tree = r.setup(
        'rev-parse', 'HEAD', 'old', 'outer', 'direct', 'blob', 'tree').splitlines()
    r.setup('branch', 'parent', 'HEAD^')
    r.setup('init', '-qb', 'local', '../client')
    client = ['-C', '../client']
    git = r.base/'client/.git'
    if mode == 'alternate':
        r.write('../client/.git/objects/info/alternates', b'../../../repo/.git/objects\n')
    elif mode == 'marked':
        r.setup(*client, 'fetch-pack', '--no-progress', '--from-promisor', '../repo', 'HEAD')
    else:
        # A prior fetch-pack installs objects without giving them local names.
        r.setup(*client, 'fetch-pack', '--no-progress', '--all', '../repo')
    local = []
    flags = ['-v']
    names = ['HEAD', 'refs/heads/main']
    expected = [main, main]
    if mode == 'detached':
        r.setup(*client, 'update-ref', '--no-deref', 'HEAD', main.decode())
    elif mode == 'alternate':
        expected = []
    elif mode == 'orphan':
        flags = []
    elif mode == 'marked':
        flags.append('--from-promisor')
    elif mode == 'mixed':
        local = [old]
        names.append('refs/heads/old')
    elif mode == 'tags':
        local = [outer, direct, blob, tree]
        names = ['refs/tags/'+name for name in ('outer', 'inner', 'direct', 'blob', 'tree')] + ['refs/heads/old']
        expected = [blob, tree]
    elif mode == 'depth':
        local = [main]
        flags.append('--depth=2')
    elif mode in ('cutoff', 'equal-dates'):
        local = [main]
        names = ['refs/heads/old', 'refs/heads/parent']
        if mode == 'equal-dates':
            # Include all commits tied at the cutoff, not only the first parent.
            expected = []
        else:
            # Unrequested main stops expansion after its parent. Both v2 rounds want old.
            expected = [old, old]
    else:
        raise AssertionError(mode)
    for n, oid in enumerate(local):
        r.setup(*client, 'update-ref', 'refs/custom/'+str(n), oid.decode())
    before = r.setup(*client, 'for-each-ref')
    packets = yield from fetch_packets(r, *client, 'fetch-pack', '--no-progress', *flags, '../repo', *names)
    wants = [line.split(b'> want ')[1] for line in packets.splitlines() if b'> want ' in line]
    assert wants == expected, (mode, wants, expected)
    assert r.setup(*client, 'for-each-ref') == before and not (git/'FETCH_HEAD').exists()
    if mode == 'marked':
        pack, = (git/'objects/pack').glob('*.pack')
        assert pack.with_suffix('.promisor').is_file()
        rows = r.setup('verify-pack', '-v', str(pack.with_suffix('.idx'))).splitlines()
        protected = {row.split()[0] for row in rows if len(row.split()[0]) == len(main)}
        assert protected == set(r.setup('rev-list', '--objects', '--no-object-names', 'HEAD').splitlines())
    assert not list((git/'objects/pack').glob('*.keep'))
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_empty_link(r, *, fresh=False, history=False, tag=False):
    clone_source(r)
    tree = r.setup('mktree', data=b'').strip()
    tip = r.setup('commit-tree', tree.decode(), '-m', 'empty').strip()
    incoming = {tip, tree}
    if history:
        for i in range(3):
            tip = r.setup('commit-tree', tree.decode(), '-p', tip.decode(), '-m', str(i)).strip()
            incoming.add(tip)
    r.setup('update-ref', 'refs/heads/main', tip.decode())
    want = 'HEAD'
    if tag:
        r.setup('tag', '-am', 'empty', 'empty', tree.decode())
        want = 'refs/tags/empty'
        incoming = {tree, r.setup('rev-parse', want).strip()}
    client = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    dot = r.base/'client/.git'
    packs = dot/'objects/pack'
    if not fresh:
        r.setup(*client, 'fetch-pack', '--no-progress', '../repo', 'HEAD')
    assert (dot/'objects'/tree[:2].decode()/tree[2:].decode()).is_file() == (not fresh)
    assert not list(packs.iterdir()) and not r.setup(*client, 'for-each-ref')
    before = (dot/'config').read_bytes()
    for _ in range(2):
        yield step(*client, 'fetch-pack', '--no-progress', '--from-promisor', '../repo', want)
        groups = []
        for idx in packs.glob('*.idx'):
            assert idx.with_suffix('.promisor').read_bytes() == b''
            r.setup(*client, 'verify-pack', str(idx))
            groups.append({line.split()[1] for line in r.setup(*client, 'show-index', data=idx.read_bytes()).splitlines()})
        assert incoming in groups and {tree} in groups and len(groups) == 2, groups
        assert not list(packs.glob('*.keep')) and not list(dot.rglob('*.lock'))
        assert not (dot/'FETCH_HEAD').exists() and not r.setup(*client, 'for-each-ref')
        assert (dot/'config').read_bytes() == before
        r.setup(*client, 'fsck', '--full', '--strict')


def pack_refetch(r):
    seed(r)
    r.setup('clone', '-q', '--no-hardlinks', '.', '../client')
    tip = r.setup('rev-parse', 'HEAD').strip()
    oid = r.setup('rev-parse', 'HEAD:a').strip().decode()
    git = r.root/'../client/.git'
    (git/'objects'/oid[:2]/oid[2:]).unlink()
    client = ('-C', '../client')
    packets = yield from fetch_packets(r, *client, 'fetch-pack', '--no-progress', '--refetch', '-v', '../repo',
                                       'HEAD', 'refs/heads/main', 'HEAD')
    assert packets.count(b'> want '+tip) == 2 and b'> have ' not in packets
    assert r.setup(*client, 'cat-file', 'blob', oid) == (r.root/'a').read_bytes()
    assert not (git/'FETCH_HEAD').exists()
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_promisor(r, mode):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    client = ('-C', '../client')
    r.setup('init', '-q', '-b', 'main', '../client')
    git = r.base/'client/.git'
    packs = git/'objects/pack'
    tip, blob = r.setup('rev-parse', 'HEAD', 'HEAD:a').splitlines()
    args = ['--from-promisor']
    if mode in ('tree', 'tree-checked'):
        args.append('--filter=tree:0')
    elif mode not in ('plain', 'connected'):
        args.append('--filter=blob:none')
    if mode in ('checked', 'connected', 'tree-checked'):
        args.append('--check-self-contained-and-connected')
    if mode == 'zero':
        r.setup(*client, 'config', 'fetch.unpackLimit', '0')
        args.extend(['--lock-pack', '-k'])
    if mode == 'strict':
        r.setup(*client, 'config', 'fetch.fsckObjects', 'true')
    config = (git/'config').read_bytes()
    yield step(*client, 'fetch-pack', '--no-progress', *args, '../repo', 'HEAD')
    assert (git/'config').read_bytes() == config
    assert not (git/'FETCH_HEAD').exists() and not r.setup(*client, 'for-each-ref')
    if mode in ('checked', 'tree-checked'):
        assert not list(packs.glob('pack-*'))
    else:
        path, = packs.glob('*.promisor')
        assert path.read_bytes() == b''
        assert path.with_suffix('.pack').is_file() and path.with_suffix('.idx').is_file()
        assert not list(packs.glob('*.keep'))
        assert r.setup(*client, 'cat-file', '-t', tip.decode()) == b'commit\n'
        tree = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
        assert (r.call(r.git, [*client, 'cat-file', '-e', tree])[0] == 0) == (mode != 'tree')
        assert (r.call(r.git, [*client, 'cat-file', '-e', blob.decode()])[0] == 0) == (mode in ('plain', 'connected'))
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_diagnostic(r, *addresses, config=None):
    # A diagnostic must never run an upload service, SSH command or proxy.
    gate = r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n')
    gate.chmod(0o755)
    r.env.update(GIT_SSH_COMMAND='./gate', GIT_PROXY_COMMAND='./gate')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    prefix = ['-c', config] if config else []
    for address in addresses:
        yield step(*prefix, 'fetch-pack', '--diag-url', '--upload-pack=./gate', address)
        assert not (r.root/'called').exists()
        assert receipt.read_bytes() == b'previous\n'


def pack_diag_escapes(r):
    yield from pack_diagnostic(r, 'file://host%2Frepo', 'file:///a%20b+%2B', 'git://h%3A22/%7Erepo',
                               'ssh://host%2Fdir/repo', 'ssh://host%2frepo', 'file://host/%7Erepo',
                               'git://host/%ff%00%zz', 'ssh://host/%252f', 'host:repo%20name', './repo%20name')


def pack_diag_ports(r):
    yield from pack_diagnostic(r, 'ssh://host:00022/repo', 'ssh://host:65535/repo', 'ssh://host:65536/repo',
                               'ssh://host:service/repo', 'ssh://host:/repo', 'ssh://host:%2022/repo',
                               'ssh://host:-1/repo', 'ssh://host:+22/repo', 'ssh://host:22:33/repo')


def pack_diag_brackets(r):
    yield from pack_diagnostic(r, 'ssh://user@[::1]:0022/~repo', 'ssh://[::1]:bad/repo', 'ssh://[host:22]/repo',
                               'git+ssh://%5B::1%5D:22/repo', 'ssh+git://[::1]/repo', '[::1]:repo',
                               'user@[::1]:/~repo', 'git://[::1]:9418/repo')


def pack_diag_paths(r):
    yield from pack_diagnostic(r, 'host:', 'host::repo', 'host:-repo', 'host:/~repo', './host:repo',
                               'host:dir/repo', 'file://host', 'ssh://host', 'git://host', 'https://host/repo')


def pack_diag_policy(r):
    yield from pack_diagnostic(r, 'host:repo', 'git+ssh://host/repo', 'file://host/repo', 'git://host/repo',
                               config='protocol.allow=never')
    r.env['GIT_ALLOW_PROTOCOL'] = 'file'
    yield from pack_diagnostic(r, 'ssh://host/repo', config='protocol.ssh.allow=always')
    r.env['GIT_ALLOW_PROTOCOL'] = 'ssh'
    yield from pack_diagnostic(r, 'host:repo', config='protocol.ssh.allow=never')
    del r.env['GIT_ALLOW_PROTOCOL']
    yield from pack_diagnostic(r, 'file://host/repo', 'host:repo', config='protocol.version=9')


def pack_filtered_retarget(r):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowRefInWant', 'true')
    r.setup('switch', '-qc', 'next')
    r.write('a', b'next\n')
    r.setup('commit', '-qam', 'next')
    moved, tree, blob = r.setup('rev-parse', 'HEAD', 'HEAD:', 'HEAD:a').splitlines()
    r.setup('switch', '-q', 'main')
    r.setup('init', '-qb', 'local', '../client')
    client = ('-C', '../client')
    r.setup(*client, 'commit', '--allow-empty', '-qm', 'unrelated')
    local = r.setup(*client, 'rev-parse', 'HEAD').strip()
    # After ls-refs and an unacknowledged offer, change only the named want.
    r.write('../client/move', b'''#!/bin/sh
set -e
git upload-pack --stateless-rpc --advertise-refs "$@"
git upload-pack --stateless-rpc "$@"
git upload-pack --stateless-rpc "$@"
git -C "$1" symbolic-ref HEAD refs/heads/next
exec git upload-pack --stateless-rpc "$@"
''').chmod(0o755)
    packets = yield from fetch_packets(r, *client, '-c', 'protocol.version=2', 'fetch-pack', '--no-progress',
                                       '--upload-pack=./move', '--filter=blob:none', '../repo', 'HEAD')
    request = [b'filter blob:none', b'want-ref HEAD']
    assert filter_packets(packets) == [*request, b'have '+local, *request, b'done']
    assert r.setup('rev-parse', 'HEAD').strip() == moved
    ids = set(r.setup(*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
    assert {local, moved, tree} <= ids and blob not in ids
    assert r.setup(*client, 'rev-parse', 'HEAD').strip() == local
    assert not (r.base/'client/.git/FETCH_HEAD').exists()
    r.setup(*client, 'fsck', '--full', '--strict')


def filter_packets(packets):
    sent = (line.split(b'> ', 1)[1] for line in packets.splitlines() if b'> ' in line)
    return [p for p in sent if p.startswith((b'filter ', b'want ', b'want-ref ', b'have ', b'done'))]


def fetch_filter_rounds(r, mode, *, initial_filter=True):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('branch', 'old')
    if mode == 'batch':
        r.setup('switch', '--orphan', 'isolated')
    r.write('a', b'new contents\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'remote')
    name = 'isolated' if mode == 'batch' else 'main'
    tip, tree, blob = r.setup('rev-parse', 'HEAD', 'HEAD:', 'HEAD:a').splitlines()
    c = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    r.setup(*c, 'remote', 'add', 'origin', '../repo')
    initial = ['--filter=blob:none'] if initial_filter else []
    if mode == 'deepen':
        initial.append('--depth=1')
    r.setup(*c, 'fetch', '-q', '--no-tags', *initial, 'origin', 'old:refs/heads/base')
    r.setup(*c, 'switch', '-q', 'base')
    dot = r.base/'client/.git'
    if mode == 'staged':
        (dot/'modules').mkdir()
    for i in range(18 if mode == 'batch' else 3):
        r.setup(*c, 'commit', '--allow-empty', '-qm', str(i))
    local = r.setup(*c, 'rev-list', 'HEAD').splitlines()
    # The local branch and the old tracking ref are equally dated. The
    # already queued tracking ref precedes newly discovered parents.
    haves = [local[0], local[-1], *local[1:-1]]
    args = ['-c', 'protocol.version=2', 'fetch', '-q', '--no-tags', '--no-auto-maintenance',
            '--recurse-submodules' if mode == 'staged' else '--no-recurse-submodules']
    spec = 'tree:0' if mode == 'tree' else 'blob:none'
    if mode != 'default':
        args.append('--filter='+spec)
    request = [b'filter '+spec.encode(), b'want '+tip]
    if mode == 'deepen':
        args.append('--deepen=1')
        request = [b'shallow '+local[-1], b'deepen 1', b'deepen-relative', *request]
    if mode == 'include':
        args.append('--negotiation-include=HEAD^')
        haves = [local[1], local[0], local[-1]]
    if mode == 'restrict':
        args.append('--negotiation-tip=HEAD~2')
        haves = local[2:]
    if mode == 'skip':
        args[:0] = ['-c', 'fetch.negotiationAlgorithm=skipping']
        haves = [local[0], local[-1], local[2]]
    packets = yield from fetch_packets(r, *c, *args, 'origin', name+':refs/remotes/up/tip')
    sent = [line.split(b'fetch> ')[1] for line in packets.splitlines() if b'fetch> ' in line]
    sent = [p for p in sent if p.startswith((b'shallow ', b'deepen', b'filter ', b'want ', b'have ', b'done'))]
    offers = [b'have '+oid for oid in haves]
    if mode == 'batch':
        # The first ACK is common but unrelated to the want. Repeat it in
        # both the second walk window and the terminal request.
        expected = [*request, *offers[:16], *request, offers[1], *offers[16:], *request, offers[1], b'done']
    else:
        expected = [*request, *offers]
    assert sent == expected, (sent, expected)
    assert r.setup(*c, 'rev-parse', 'up/tip').strip() == tip
    assert (dot/'FETCH_HEAD').read_bytes().startswith(tip+b'\t')
    default = b'blob:none' if initial_filter else spec.encode()
    assert r.setup(*c, 'config', 'remote.origin.partialclonefilter').strip() == default
    ids = set(r.setup(*c, '--no-lazy-fetch', 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
    assert tip in ids and blob not in ids and (tree in ids) == (mode != 'tree')
    assert not list(dot.rglob('*.lock')) and not list(dot.rglob('*.keep'))
    r.setup(*c, '--no-lazy-fetch', 'fsck', '--full', '--strict')


def pack_filter_rounds(r, specs, wire, expected, *, mode='common'):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('branch', 'base')
    r.write('dir/b', b'b\n')
    r.write('x^', b'/dir/\n')
    r.setup('add', 'dir', 'x^')
    r.setup('commit', '-qm', 'filtered')
    tip, old, root, sub, blob, rules = r.setup('rev-parse', 'HEAD', 'HEAD^', 'HEAD:', 'HEAD:dir',
                                                'HEAD:dir/b', 'HEAD:x^').splitlines()
    client = ('-C', '../client')
    r.setup('init', '-qb', 'local', '../client')
    dot = r.base/'client/.git'
    if mode in ('unrelated', 'batch'):
        offers = []
        for i in range(18 if mode == 'batch' else 1):
            r.setup(*client, 'commit', '--allow-empty', '-qm', str(i))
            offers.insert(0, r.setup(*client, 'rev-parse', 'HEAD').strip())
    else:
        if mode == 'marked':
            r.setup(*client, 'fetch-pack', '--no-progress', '--from-promisor', '../repo', 'refs/heads/base')
            r.setup(*client, 'update-ref', 'refs/heads/base', old.decode())
        else:
            r.setup(*client, 'fetch', '-q', '../repo', 'base:refs/heads/base')
        offers = [old]
    before = r.setup(*client, 'for-each-ref')
    receipt = dot/'FETCH_HEAD'
    receipt.write_bytes(b'previous\n')
    config = (dot/'config').read_bytes()
    args = ['-c', 'protocol.version=2']
    if mode == 'noop':
        args.extend(['-c', 'fetch.negotiationAlgorithm=noop'])
    args.extend(['fetch-pack', '--no-progress'])
    if mode == 'marked':
        args.append('--from-promisor')
    if mode == 'refetch':
        args.append('--refetch')
    args.extend('--filter='+part if part is not None else '--no-filter' for part in specs)
    packets = yield from fetch_packets(r, *client, *args, '../repo', 'HEAD')
    sent = filter_packets(packets)
    request = ([b'filter '+wire.encode()] if wire else []) + [b'want '+tip]
    if mode in ('noop', 'refetch'):
        sequence = request + [b'done']
    else:
        sequence = []
        for start in range(0, len(offers), 16):
            sequence.extend(request)
            sequence.extend(b'have '+oid for oid in offers[start:start+16])
        # A common tip lets the server return the pack immediately. With no
        # common history the final done must repeat the same filter and want.
        if mode in ('unrelated', 'batch'):
            sequence.extend([*request, b'done'])
    assert sent == sequence, (sent, sequence)
    ids = set(r.setup(*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
    assert tip in ids and old in ids
    assert ''.join('1' if oid in ids else '0' for oid in (root, sub, blob, rules)) == expected
    assert r.setup(*client, 'for-each-ref') == before and receipt.read_bytes() == b'previous\n'
    assert (dot/'config').read_bytes() == config and not list(dot.rglob('*.lock'))
    assert not list(dot.rglob('*.keep'))
    markers = list(dot.rglob('*.promisor'))
    assert len(markers) == (2 if mode == 'marked' else 0)
    assert all(not marker.read_bytes() and marker.with_suffix('.idx').is_file() for marker in markers)
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_filter_parts(r, specs, expected, **options):
    clone_source(r)
    r.write('dir/b', b'b\n')
    r.write('dir/sub/c', b'sub\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'nested')
    names = ['HEAD', 'HEAD:', 'HEAD:a', 'HEAD:dir', 'HEAD:dir/b', 'HEAD:dir/sub', 'HEAD:dir/sub/c']
    yield from check_pack_filter(r, specs, names, expected, **options)


def pack_filter_type(r, specs, expected, **options):
    clone_source(r)
    r.setup('branch', 'old')
    r.write('dir/b', b'b\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'nested')
    r.setup('tag', '-am', 'tag', 'tag')
    r.setup('tag', '-am', 'outer', 'outer', 'tag')
    r.setup('tag', '-am', 'direct', 'direct', 'HEAD:a')
    names = ['HEAD', 'HEAD^', 'HEAD:', 'HEAD^:', 'HEAD:a', 'HEAD:dir', 'HEAD:dir/b',
             'refs/tags/tag', 'refs/tags/outer', 'refs/tags/direct']
    yield from check_pack_filter(r, specs, names, expected, **options)


def pack_filter_sparse(r, expected, *, source='main:rules', extra=(), **options):
    clone_source(r)
    r.write('dir/b', b'b\n')
    r.write('rules', b'/dir/\n')
    r.setup('add', 'dir', 'rules')
    r.setup('commit', '-qm', 'rules')
    names = ['HEAD', 'HEAD^', 'HEAD:', 'HEAD^:', 'HEAD:a', 'HEAD:dir', 'HEAD:dir/b', 'HEAD:rules']
    if source == 'oid':
        source = r.setup('rev-parse', 'HEAD:rules').strip().decode()
    yield from check_pack_filter(r, ['sparse:oid='+source, *extra], names, expected, **options)


def check_pack_filter(r, specs, names, expected, *, marked=False, checked=False, legacy=False, wants=('HEAD',)):
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('init', '-q', '-b', 'main', '../client')
    client = ('-C', '../client')
    git = r.base/'client/.git'
    config = (git/'config').read_bytes()
    args = ['--no-progress']
    if marked:
        args.append('--from-promisor')
    if checked:
        args.append('--check-self-contained-and-connected')
    active = []
    for spec in specs:
        if spec is None:
            active.clear()
            args.append('--no-filter')
        else:
            active.append(spec)
            args.append('--filter='+spec)
    packets = yield from fetch_packets(r, *client, '-c', 'protocol.version='+('0' if legacy else '2'),
                                       'fetch-pack', *args, '../repo', *wants)
    wire = ['combine:'+'+'.join(active)] if len(active) > 1 else active
    assert [line.split(b'> filter ')[1].decode() for line in packets.splitlines() if b'> filter ' in line] == wire
    # Check actual membership without lazy reads.
    ids = r.setup('rev-parse', *names).splitlines()
    present = set(r.setup(*client, 'cat-file', '--batch-all-objects', '--batch-check=%(objectname)').splitlines())
    assert ''.join('1' if oid in present else '0' for oid in ids) == expected
    packs = git/'objects/pack'
    if marked and present:
        marker, = packs.glob('*.promisor')
        assert marker.read_bytes() == b'' and marker.with_suffix('.idx').is_file()
    else:
        assert not list(packs.glob('pack-*'))
    assert not list(packs.glob('*.keep')) and (git/'config').read_bytes() == config
    assert not (git/'FETCH_HEAD').exists() and not r.setup(*client, 'for-each-ref')
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_tree_filter(r):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('init', '-q', '-b', 'main', '../client')
    client = ('-C', '../client')
    tip, tree = r.setup('rev-parse', 'HEAD', 'HEAD^{tree}').decode().splitlines()
    yield step(*client, 'fetch-pack', '--no-progress', '--filter=tree:0', '../repo', 'HEAD')
    assert r.setup(*client, 'cat-file', '-t', tip) == b'commit\n'
    assert r.call(r.git, [*client, 'cat-file', '-e', tree])[0] != 0
    assert not list((r.base/'client/.git/objects/pack').glob('pack-*'))
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_connectivity(r, mode):
    clone_source(r)
    client = ('-C', '../client')
    git = r.root/'../client/.git'
    packs = git/'objects/pack'
    if mode in ('parent', 'blob', 'noop'):
        r.setup('clone', '-q', '--no-local', '.', '../client')
        if mode == 'parent':
            r.write('a', b'new content\n')
            r.setup('commit', '-qam', 'new')
        elif mode == 'blob':
            r.write('b', b'added\n')
            r.setup('add', 'b')
            r.setup('commit', '-qm', 'added')
            # A root commit with an existing blob but no common parent.
            root = r.setup('commit-tree', 'HEAD^{tree}', '-m', 'root').strip().decode()
            r.setup('update-ref', 'HEAD', root)
    else:
        r.setup('init', '-q', '-b', 'main', '../client')
    if mode == 'depth':
        r.setup('commit', '--allow-empty', '-qm', 'second')
    tip = r.setup('rev-parse', 'HEAD').strip().decode()
    before = set(packs.glob('*.pack'))
    flags = ['--check-self-contained-and-connected']
    if mode == 'strict':
        r.setup(*client, 'config', 'fetch.fsckObjects', 'true')
    elif mode != 'loose':
        r.setup(*client, 'config', 'fetch.unpackLimit', '0')
        flags.append('-k')
    if mode == 'depth':
        flags.append('--depth=1')
    if mode == 'lock-first':
        flags.insert(0, '--lock-pack')
    yield step(*client, 'fetch-pack', '--no-progress', *flags, '../repo', 'refs/heads/main')
    assert r.setup(*client, 'cat-file', '-t', tip) == b'commit\n'
    assert len(set(packs.glob('*.pack'))-before) == int(mode not in ('loose', 'noop'))
    assert not list(packs.glob('*.keep')) and not (git/'FETCH_HEAD').exists()
    if mode == 'depth':
        assert (git/'shallow').read_bytes() == tip.encode()+b'\n'
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_check_filter(r, indexed):
    clone_source(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('init', '-q', '-b', 'main', '../client')
    client = ('-C', '../client')
    r.setup(*client, 'config', 'fetch.unpackLimit', '0')
    tip, blob = r.setup('rev-parse', 'HEAD', 'HEAD:a').decode().splitlines()
    flags = ['-k'] if indexed else []
    yield step(*client, 'fetch-pack', '--no-progress', '--filter=blob:none',
               '--check-self-contained-and-connected', *flags, '../repo', 'HEAD')
    assert (r.call(r.git, [*client, 'cat-file', '-e', tip])[0] == 0) == (not indexed)
    assert r.call(r.git, [*client, 'cat-file', '-e', blob])[0] != 0
    git = r.root/'../client/.git'
    assert not list((git/'objects/pack').glob('*.keep'))
    assert not (git/'FETCH_HEAD').exists() and not r.setup(*client, 'for-each-ref')
    r.setup(*client, 'fsck', '--full', '--strict')


def pack_report(r, strict):
    clone_source(r)
    r.setup('init', '-q', '-b', 'main', '../client')
    client = ('-C', '../client')
    if strict:
        r.setup(*client, 'config', 'transfer.fsckObjects', 'true')
        flags = []
    else:
        r.setup(*client, 'config', 'transfer.unpackLimit', '0')
        flags = ['--keep']
    yield step(*client, 'fetch-pack', '--no-progress', *flags, '../repo', 'HEAD')
    packs = r.root/'../client/.git/objects/pack'
    pack, = packs.glob('*.pack')
    assert pack.with_suffix('.idx').is_file() and not pack.with_suffix('.keep').exists()
    r.setup(*client, 'fsck', '--full', '--strict')


def fetch_pack_options(r):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '-q', '--object-format='+r.algo, '--ref-format='+refs, '-b', 'main', '../empty')
    yield step('-C', '../empty', 'fetch-pack', '-v', '--no-progress', '--filter=blob:limit=0', '../repo', 'HEAD')
    blob = r.setup('rev-parse', 'HEAD:a').strip()
    assert blob not in r.setup('-C', '../empty', 'rev-list', '--objects', '--missing=allow-any',
                               r.setup('rev-parse', 'HEAD').strip().decode())
    assert not r.setup('-C', '../empty', 'for-each-ref')


def fetch_summary_width(r):
    seed(r)
    r.setup('clone', '-q', '.', '../source')
    r.setup('remote', 'add', 'origin', '../source')
    r.setup('tag', 'anchor')
    yield step('-c', 'core.abbrev=10', 'fetch', 'origin')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'next')
    yield step('fetch', 'origin', 'main:refs/tags/anchor')
    assert r.setup('rev-parse', 'anchor') == r.setup('rev-parse', 'HEAD')
    assert r.setup('rev-parse', 'origin/main') == r.setup('-C', '../source', 'rev-parse', 'HEAD')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'last')
    r.setup('-C', '../source', 'branch', 'extra')
    yield step('-c', 'core.abbrev=4', 'fetch', 'origin')
    yield step('-c', 'core.abbrev=false', 'fetch', '-v', 'origin')


def fetch_forced_updates(r):
    seed(r)
    r.setup('clone', '-q', '.', '../source')
    r.setup('remote', 'add', 'origin', '../source')
    r.setup('commit', '--allow-empty', '-qm', 'local tip')
    for value, flags in [('true', ['--no-show-forced-updates']), ('false', ['--show-forced-updates']), ('false', [])]:
        r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
        yield step('-c', 'fetch.showForcedUpdates='+value, 'fetch', '--porcelain', *flags, 'origin')
        assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD^')
        detail = b'forced-update' if flags == ['--show-forced-updates'] else b'fast-forward'
        assert r.setup('reflog', 'show', '-1', '--format=%gs', 'origin/main').strip().endswith(b': '+detail)
    r.setup('update-ref', 'refs/remotes/origin/main', 'HEAD')
    yield step('-c', 'advice.fetchShowForcedUpdates=false', 'fetch', '--no-show-forced-updates', '-q', 'origin')


def fetch_options(r):
    seed(r)
    r.setup('clone', '--no-local', '-q', '.', '../source')
    r.setup('remote', 'add', 'origin', '../source')
    yield step('fetch', 'origin', '--porcelain')
    r.setup('tag', 'stale', 'origin/main')
    yield step('fetch', 'origin', '--prune', '--prune-tags', '--porcelain')
    yield step('fetch', 'origin', '--prefetch', '--porcelain')
    yield step('fetch', 'origin', '--set-upstream', 'main')
    yield step('-c', 'fetch.output=bad', 'fetch', 'origin')
    yield step('-c', 'fetch.output', 'fetch', 'origin')
    r.setup('-C', '../source', 'branch', 'topic')
    r.setup('-C', '../source', 'tag', 'same')
    yield step('-c', 'fetch.output=compact', 'fetch', '--porcelain', '--no-porcelain', 'origin')
    yield step('fetch', '--noshallow')
    for rejected in ('--noshallow', '--no-porcelain'):
        yield step('pull', rejected, 'origin', 'main')
    r.setup('fsck', '--full', '--strict')


def init_repo(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    flags = ['--object-format='+r.algo, '--ref-format='+refs, '--template=']
    yield step('init', '../new', '-q', '--initial-branch=chosen', *flags)
    yield step('-C', '../new', 'init', '-q', '--template=')
    yield step('-c', 'core.precomposeunicode=false', 'init', '-q', '-b', 'chosen', *flags, '../explicit')
    r.write('../probe/.git/ä', b'preserve me')
    yield step('init', '-q', '-b', 'chosen', *flags, '../probe')
    yield step('init', '-q', '--bare', '-b', 'chosen', *flags, '../bare/.git')
    yield step('init', '-q', '--shared=group', '-b', 'chosen', *flags, '../shared')
    for directory in ('../new', '../bare/.git', '../shared'):
        r.setup('-C', directory, 'fsck', '--full', '--strict')


def object_storage(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    flags = ['--template=', '--ref-format='+refs]
    payload = '--object-storage-format=files://objs'
    yield step('-c', 'core.logAllRefUpdates=false', 'init', '-q', '--object-format='+r.algo,
               *flags, payload, '../payload')
    yield step('clone', '-q', '--bare', *flags, payload, '.', '../custom/.git')
    yield step('-C', '../custom/.git', 'rev-parse', '--show-object-storage-format')
    assert (r.base/'custom/.git/objs/pack').is_dir()
    assert not (r.base/'custom/.git/objects/pack').exists()
    yield step('clone', '-q', '--local', *flags, '../custom/.git', '../denied')
    assert not (r.base/'denied').exists()
    yield step('clone', '-q', *flags, '../custom/.git', '../fallback')
    assert r.setup('-C', '../fallback', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
    for name in ('payload', 'custom/.git', 'fallback'):
        r.setup('-C', '../'+name, 'fsck', '--full', '--strict')


def init_environment(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    other = 'files' if refs == 'reftable' else 'reftable'
    r.env.update(GIT_DEFAULT_HASH=r.algo, GIT_DEFAULT_REF_FORMAT=refs,
                 GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME='from-env', GIT_DEFAULT_OBJECT_STORAGE_FORMAT='files')
    yield step('-c', 'init.defaultBranch=ignored', 'init', '-q', '--template=', '../defaults')
    assert r.setup('-C', '../defaults', 'symbolic-ref', 'HEAD').strip() == b'refs/heads/from-env'
    r.env.update(GIT_DEFAULT_REF_STORAGE_FORMAT=refs, GIT_DEFAULT_REF_FORMAT=other)
    yield step('init', '-q', '--template=', '-b', 'explicit', '../override')
    r.env.update(GIT_DEFAULT_HASH='sha1' if r.algo == 'sha256' else 'sha256', GIT_DEFAULT_REF_STORAGE_FORMAT=other)
    yield step('-C', '../defaults', 'init', '-q', '--template=')
    r.env['GIT_REFERENCE_BACKEND'] = refs
    yield step('init', '-q', '--template=', '--object-format='+r.algo, '../legacy')
    r.env.pop('GIT_REFERENCE_BACKEND')
    yield step('init', '-q', '--template=', '--object-format='+r.algo,
               '--ref-storage-format='+refs, '--object-storage-format=files', '../explicit')
    r.env.update(GIT_DIR='../unused.git', GIT_COMMON_DIR=str(r.base/'custom-common'))
    yield step('init', '-q', '--template=', '--bare', '--object-format='+r.algo,
               '--ref-storage-format='+refs, '../custom-common')
    r.env.pop('GIT_DIR')
    r.env.pop('GIT_COMMON_DIR')
    assert not (r.base/'unused.git').exists()
    for name in ('defaults', 'override', 'legacy', 'explicit', 'custom-common'):
        r.setup('-C', '../'+name, 'fsck', '--full', '--strict')


def init_templates(r):
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    flags = ['--object-format='+r.algo, '--ref-format='+refs]
    template = r.write('../templates/info/exclude', b'ignore-me\n').parent.parent
    r.write('../templates/hooks/pre-commit', b'#!/bin/sh\nexit 0\n').chmod(0o755)
    r.write('../templates/.hidden', b'not copied')
    r.write('../admin/keep', b'')
    r.write('../moved/keep', b'')
    yield step('init', '-q', '-b', 'chosen', '--template='+str(template), *flags,
               '--separate-git-dir=../admin/.git', '../work')
    r.setup('-C', '../work', 'fsck', '--full', '--strict')
    yield step('-C', '../work', 'init', '-q', '--template=')
    yield step('-C', '../work', 'init', '-q', '--template=', '--separate-git-dir=../moved/.git')
    r.setup('-C', '../work', 'fsck', '--full', '--strict')


def bundle_tree_import(r):
    seed(r)
    r.write('nested/content', b'nested\n')
    r.setup('add', 'nested')
    r.setup('commit', '-qm', 'nested')
    for depth in ('0', '1'):
        dst = '../tree'+depth
        r.setup('bundle', 'create', dst+'.bundle', '--filter=tree:'+depth, 'main')
        r.setup('init', '-q', '--object-format='+r.algo, dst)
        yield step('-C', dst, 'bundle', 'unbundle', dst+'.bundle')
        markers = list((r.root/dst/'.git/objects/pack').glob('*.promisor'))
        assert len(markers) == 1 and markers[0].read_bytes() == b'from-bundle\n'


def bundle_inspect(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('bundle', 'create', '../tip.bundle', '-1', 'main')
    yield step('bundle', 'list-heads', '../tip.bundle', 'refs/heads/main')
    yield step('bundle', 'verify', '../tip.bundle')
    r.setup('bundle', 'create', '../filtered.bundle', '--filter=blob:none', 'main')
    yield step('bundle', 'verify', '../filtered.bundle')
    r.setup('init', '-q', '--object-format='+r.algo, '../unpacked')
    yield step('-C', '../unpacked', 'bundle', 'unbundle', '../filtered.bundle')
    assert len(list((r.root.parent/'unpacked/.git/objects/pack').glob('*.promisor'))) == 1


def bundle_limits(r):
    seed(r)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('bundle', 'create', '-', '-1', 'main')
    yield step('bundle', 'create', '-', '--since=1.Jan.2000.00:00:00.+0000', 'main')
    yield step('bundle', 'create', '-', '--filter=tree:0', 'main')


def bundle_revisions(r):
    seed(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('bundle', 'create', '--progress', '-', 'main^!')
    yield step('bundle', 'create', '-', '--ignore-missing', '--stdin', 'main', data=b'^absent\n^base\n')
    yield step('bundle', 'create', '-', '--objects', '--all')


def observe_revisions(r, args, data):
    from tempfile import NamedTemporaryFile
    from ._patch_payload import bundle_records
    with NamedTemporaryFile() as source:
        source.write(data)
        source.flush()
        r.setup('bundle', 'verify', source.name)
    return bundle_records(data, r.algo)


bundle_limits.observe = observe_revisions
bundle_revisions.observe = observe_revisions


def linked_bundle(r):
    seed(r)
    r.setup('worktree', 'add', '-q', '--detach', '../linked', 'HEAD')
    r.write('../linked/only-there', b'detached\n')
    r.setup('-C', '../linked', 'add', 'only-there')
    r.setup('-C', '../linked', 'commit', '-qm', 'detached only')
    yield step('bundle', 'create', '-', '--all')
    yield step('-C', '../linked', 'bundle', 'create', '-', '--all')


def observe_linked_bundle(r, args, data):
    from ._patch_payload import verify_bundle
    # Header names and order are significant, including other worktrees.
    # A fresh upstream receiver must recover the entire detached history.
    header, sep, _ = data.partition(b'\n\n')
    assert sep
    tip = r.setup('-C', '../linked', 'rev-parse', 'HEAD').strip()
    assert tip + (b' HEAD' if args[0] == '-C' else b' worktrees/linked/HEAD') in header.splitlines()
    head, objects = verify_bundle(r, data)
    assert any(record.startswith(tip + b' commit ') for record in objects)
    return header, head, objects


linked_bundle.observe = observe_linked_bundle


def clone_bundle(r):
    seed(r)
    r.setup('tag', 'v1')
    r.setup('bundle', 'create', '../full.bundle', '--all')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    yield step('ls-remote', '--symref', '../full.bundle')
    for dest, flags in [('../from-bundle', []), ('../bare/.git', ['--bare']), ('../one', ['--single-branch','-b','main'])]:
        yield step('clone', '-q', '--template=', '--ref-format='+refs, *flags, '../full.bundle', dest)
        assert r.setup('-C', dest, 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
        r.setup('-C', dest, 'fsck', '--full', '--strict')
    r.setup('bundle', 'create', '../without-head.bundle', 'main')
    for branch in ('main', 'unborn'):
        dest = '../without-head-' + branch
        yield step('-c', 'init.defaultBranch='+branch, 'clone', '-q', '--template=', '--ref-format='+refs,
                   '../without-head.bundle', dest)
        r.setup('-C', dest, 'fsck', '--full', '--strict')


def fetch_bundle(r):
    r.setup('init', '-q', '--object-format='+r.algo, '-b', 'main', '../producer')
    def src(*args):
        return r.setup('-C', '../producer', *args)
    r.write('../producer/file', b'first\\n')
    src('add','file')
    src('commit', '-qm', 'one')
    src('bundle', 'create', '../first.bundle', '--all')
    r.write('../producer/file', b'second\\n')
    src('commit', '-qam', 'two')
    src('bundle', 'create', '../incremental.bundle', 'main', '^main~1')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
echo "$1" >> phases
cat >> phases
''').chmod(0o755)
    for flags in ([], ['--atomic']):
        yield step('fetch', '-q', '--porcelain', *flags, '../incremental.bundle', 'main:refs/remotes/peer/main')
        assert (r.root/'.git/FETCH_HEAD').read_bytes() == b''
    assert (r.root/'phases').read_text().splitlines() == ['preparing', 'prepared', 'committed', 'aborted']
    yield step('fetch', '-q', '--porcelain', '../first.bundle', 'main:refs/remotes/peer/main')
    yield step('fetch', '-q', '--porcelain', '--atomic', '../incremental.bundle', 'main:refs/remotes/peer/main')
    assert r.setup('rev-parse', 'refs/remotes/peer/main') == src('rev-parse', 'HEAD')
    r.setup('fsck', '--full', '--strict')


def clone_corrupt_ref(r):
    seed(r)
    r.setup('clone', '-q', '--bare', '--ref-format=files', '.', '../source.git')
    r.setup('-C', '../source.git', 'remote', 'remove', 'origin')
    r.write('../source.git/refs/heads/topic', b'a\n')
    yield step('clone', '-q', '../source.git', '../copy')


def clone_revision(r, rev, *flags, transport='local'):
    clone_source(r)
    first = r.setup('rev-parse', 'HEAD').strip()
    r.setup('tag', '-am', 'release', 'v1')
    r.setup('commit', '--allow-empty', '-qm', 'topic')
    r.setup('branch', 'topic')
    r.setup('update-ref', 'refs/snap/testing', 'HEAD')
    r.write('a', b'new\n')
    r.setup('commit', '-qam', 'later')
    r.setup('branch', 'v1')
    r.setup('config', 'uploadpack.allowfilter', 'true')
    raw = rev == 'oid'
    if raw:
        rev = first.decode()
    full = {'topic': 'refs/heads/topic', 'v1': 'refs/tags/v1'}.get(rev, rev)
    want = r.setup('rev-parse', full).strip()
    expected = r.setup('rev-parse', full + '^{commit}').strip()
    source = '.' if transport == 'local' else r.root.as_uri()
    if transport == 'ssh':
        ssh_script(r)
        source = 'fixture:' + str(r.root)
    version = '0' if transport == 'v0' else '2'
    dst = '../revision/.git' if '--bare' in flags else '../revision'
    args = ['-c', 'advice.detachedHead=false', '-c', 'protocol.version=' + version,
            'clone', '-q', '--revision=' + rev, *flags, source, dst]
    if transport == 'local':
        yield step(*args)
    else:
        packets = yield from fetch_packets(r, *args)
        wants = [line.split(b'> want ')[1].split()[0] for line in packets.splitlines() if b'> want ' in line]
        checkout_wants = [r.setup('rev-parse', full + ':a').strip()] if '--filter=blob:none' in flags else []
        assert wants == [want, *checkout_wants], wants
        prefixes = [line.split(b'> ref-prefix ')[1] for line in packets.splitlines() if b'> ref-prefix ' in line]
        if version == '0':
            assert not prefixes
            assert any(b'> want ' in line and b'ofs-delta' in line.split() for line in packets.splitlines())
        elif raw:
            assert prefixes == [b'HEAD'], prefixes
        else:
            bases = (b'', b'refs/', b'refs/tags/', b'refs/heads/', b'refs/remotes/')
            assert prefixes == [base + rev.encode() for base in bases] + [b'refs/remotes/' + rev.encode() + b'/HEAD'], prefixes
    def get(*args):
        return r.setup('-C', dst, *args)
    assert get('rev-parse', 'HEAD').strip() == expected
    assert not get('for-each-ref')
    assert get('remote') == b'origin\n'
    for check in [('symbolic-ref', '-q', 'HEAD'), ('config', '--get', 'remote.origin.fetch')]:
        code, out, _ = r.call(r.git, ['-C', dst, *check])
        assert code == 1 and not out
    if '--depth=1' in flags:
        assert get('rev-list', '--count', 'HEAD') == b'1\n'
    checkout = r.base/'revision/a'
    if '--bare' in flags or '--no-checkout' in flags:
        assert not checkout.exists()
    else:
        assert checkout.read_bytes() == r.setup('show', expected.decode() + ':a')
    if '--filter=blob:none' in flags:
        markers = (r.base/'revision/.git/objects/pack').glob('*.promisor')
        assert [body for path in markers if (body := path.read_bytes())] == [want + b' ' + full.encode() + b'\n']
    get('fsck', '--strict')


def clone_bad_revision(r, rev, *flags):
    clone_source(r)
    if rev == 'tree':
        rev = r.setup('rev-parse', 'HEAD^{tree}').strip().decode()
    if rev == 'short':
        rev = r.setup('rev-parse', '--short', 'HEAD').strip().decode()
    yield step('clone', '-q', '--revision', rev, *flags, '.', '../bad')
    assert not (r.base/'bad').exists()


def clone_literal(r, mode):
    clone_source(r)
    first = r.setup('rev-parse', 'HEAD')
    r.setup('clone', '-q', '.', '../other')
    r.setup('commit', '-qm', 'later', '--allow-empty')
    latest = r.setup('rev-parse', 'HEAD')
    assert first != latest
    r.cwd = r.base
    source, expected, recorded = 'repo', latest, str(r.root)
    other = str(r.base/'other')
    rules = []
    if mode == 'nickname':
        rules = ['remote.repo.url=other']
    elif mode == 'relative':
        rules = ['url.other.insteadOf=repo']
    elif mode == 'absolute':
        rules = ['url.' + other + '.insteadOf=' + recorded]
        expected = first
    elif mode == 'file':
        rules = ['url.' + (r.base/'other').as_uri() + '.insteadOf=' + recorded]
        expected = first
    elif mode == 'denied':
        rules = ['url.fixture:other.insteadOf=' + recorded, 'protocol.ssh.allow=never']
        expected = None
    elif mode == 'single':
        rules = ['url.' + other + '.insteadOf=' + recorded, 'url.' + recorded + '.insteadOf=' + other]
        expected = first
    elif mode == 'longest':
        source = recorded = 'fixture:sub/repo'
        rules = ['url.' + str(r.root) + '/.insteadOf=fixture:', 'url.' + other + '.insteadOf=' + source,
                 'remote.fixture:sub/repo.url=repo']
        expected = first
    elif mode == 'colon':
        source = 'host:repo'
        recorded = str(r.base/source)
        (r.base/(source + '.git')).symlink_to('repo', target_is_directory=True)
    elif mode == 'gitfile':
        source = 'host:link'
        recorded = str(r.base/source)
        (r.base/source).write_bytes(b'gitdir: repo/.git\n')
    elif mode in ('missing', 'missing-rule', 'directory'):
        source = 'absent'
        if mode == 'directory':
            (r.base/source).mkdir()
        rules = ['url.other.insteadOf=absent' if mode == 'missing-rule' else 'remote.absent.url=other']
        expected = None
    # Accidentally treating a local colon name as scp must never reach the network.
    r.env['GIT_SSH_COMMAND'] = 'false'
    config = [arg for rule in rules for arg in ('-c', rule)]
    yield step(*config, 'clone', '-q', source, 'copy')
    if expected is None:
        assert not (r.base/'copy').exists()
        return
    assert r.setup('-C', 'copy', 'rev-parse', 'HEAD') == expected
    assert r.setup('-C', 'copy', 'config', '--local', 'remote.origin.url') == recorded.encode() + b'\n'
    assert r.setup('-C', 'copy', 'reflog', '-1', '--format=%gs') == b'clone: from ' + recorded.encode() + b'\n'
    r.setup('-C', 'copy', 'fsck', '--strict')


def clone_source_name(r, mode):
    clone_source(r)
    first = r.setup('rev-parse', 'HEAD')
    name, dest = 'archive', 'copy'
    if mode == 'colon':
        name = 'host:archive'
    elif mode == 'suffix':
        name, dest = 'archive.git.bundle', 'archive.git'
    elif mode in ('noise', 'blocked'):
        name = 'snapshot'
    elif mode == 'spaces':
        name, dest = '  spaced   name.bundle', 'spaced name'
    elif mode == 'worktree':
        name, dest = '  spaced   source.git', 'spaced source'
    if mode == 'worktree':
        (r.base/name).symlink_to('repo', target_is_directory=True)
    else:
        archive = name if mode in ('suffix', 'spaces', 'colon', 'blocked') else name + '.bundle'
        r.setup('bundle', 'create', '../' + archive, '--all')
    if mode == 'noise':
        r.write('../snapshot', b'ordinary file\n')
    elif mode == 'blocked':
        r.write('../snapshot.bundle', b'not a bundle\n')
        yield step('clone', '-q', '../snapshot', 'copy')
        assert not (r.cwd/'copy').exists()
        return
    expected = first
    if mode in ('precedence', 'repository'):
        r.setup('commit', '-qm', 'newer', '--allow-empty')
        if mode == 'precedence':
            r.setup('bundle', 'create', '../' + name, '--all')
        else:
            (r.base/(name + '.git')).symlink_to('repo', target_is_directory=True)
            expected = r.setup('rev-parse', 'HEAD')
    r.env['GIT_SSH_COMMAND'] = 'false'
    source = '../' + name if mode != 'colon' else name
    if mode == 'colon':
        r.cwd = r.base
    args = [dest] if dest == 'copy' else []
    yield step('clone', '-q', source, *args)
    assert r.setup('-C', dest, 'rev-parse', 'HEAD') == expected
    recorded = str(r.cwd) + '/' + source
    assert r.setup('-C', dest, 'config', '--local', 'remote.origin.url') == recorded.encode() + b'\n'
    r.setup('-C', dest, 'fsck', '--strict')


def clone_implicit_suffix(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('clone', '-q', '--bare', '--ref-format='+refs, '.', '../source.git')
    r.setup('-C', '../source.git', 'remote', 'remove', 'origin')
    yield step('clone', '-q', '--shared', '--template=', '--ref-format='+refs, '../source', '../copy')
    yield step('-C', '../copy', 'remote', 'get-url', 'origin')


def clone_selection(r, *flags, version='2', extra=False, local=False, ssh=False, detached=False):
    clone_source(r)
    r.setup('branch', 'topic')
    r.setup('tag', '-am', 'base', 'base')
    r.setup('update-ref', 'refs/snap/base', 'HEAD')
    r.write('a', b'second\n')
    r.setup('commit', '-qam', 'second')
    r.setup('tag', '-am', 'tip', 'tip')
    r.setup('tag', 'light')
    if detached:
        r.setup('checkout', '-q', '--detach')
        r.setup('commit', '--allow-empty', '-qm', 'detached')
    mirror = '--mirror' in flags
    bare = mirror or '--bare' in flags
    single = '--single-branch' in flags or '--depth=1' in flags
    branch = next((flag.split('=', 1)[1] for flag in flags if flag.startswith('--branch=')), None)
    source = '.'
    client = ['-c', 'protocol.version=' + version]
    if ssh:
        ssh_script(r)
        source = 'fixture:' + str(r.root)
    elif not local:
        # Different clone URLs can change compressed reflog sizes and reftable compaction.
        source = 'file://localhost/selection.git'
        client.extend(['-c', 'url.' + r.root.as_uri() + '.insteadOf=' + source])
    duplicate = mirror and branch and (not single or branch == 'base')
    dest = '../selected/.git' if bare and branch != 'missing' and not duplicate else '../selected'
    mapping = '+refs/heads/*:refs/other/*'
    config = ['-c', 'remote.origin.fetch=' + mapping] if extra else []
    packets = yield from fetch_packets(r, *client, 'clone', '-q', *flags, *config, source, dest)
    if branch == 'missing' or duplicate:
        assert not (r.base/'selected').exists()
        if branch == 'missing':
            assert b'> want ' not in packets
        return

    def get(*args):
        return r.setup('-C', dest, *args).strip()
    assert get('rev-parse', 'HEAD') == r.setup('rev-parse', (branch or 'HEAD') + '^{commit}').strip()
    if not (local or ssh or bare):
        assert get('reflog', '-1', '--format=%gs') == b'clone: from file://localhost/selection.git'
    names = get('for-each-ref', '--format=%(refname)').splitlines()
    if branch == 'main' and single and not bare:
        assert (b'refs/remotes/origin/HEAD' in names) == (version != '2'), names
    if mirror:
        assert get('config', 'remote.origin.mirror') == b'true'
        assert get('config', 'remote.origin.fetch') == b'+refs/*:refs/*'
        if single:
            assert names == ([] if detached else [b'refs/heads/' + (branch or 'main').encode()]), names
        else:
            assert names == r.setup('for-each-ref', '--format=%(refname)').splitlines()
    if extra:
        if not detached and not branch:
            assert get('symbolic-ref', 'refs/remotes/origin/HEAD') == b'refs/other/main'
        other = [name for name in names if name.startswith(b'refs/other/')]
        assert other == ([] if detached else [b'refs/other/' + (branch or 'main').encode()]), other
        assert mapping.encode() in get('config', '--get-all', 'remote.origin.fetch').splitlines()
    if '--no-tags' in flags or mirror:
        assert get('config', 'remote.origin.tagOpt') == b'--no-tags'
    tags = [name for name in names if name.startswith(b'refs/tags/')]
    if not mirror:
        if not single:
            assert tags == [b'refs/tags/base', b'refs/tags/light', b'refs/tags/tip']
        elif branch == 'base':
            assert tags == [b'refs/tags/base']
        elif '--no-tags' in flags:
            assert not tags
        elif branch == 'topic' and not local:
            assert tags == [b'refs/tags/base']
    if not local:
        requests = [line.split(b'> ', 1)[1] for line in packets.splitlines() if b'> ' in line]
        if version == '2':
            prefixes = [line[11:] for line in requests if line.startswith(b'ref-prefix ')]
            assert (b'HEAD' in prefixes) == (not single or not branch), prefixes
            assert prefixes.count(b'refs/heads/') == int(not mirror) + int(extra), prefixes
            assert (b'refs/' in prefixes) == mirror
            assert (b'include-tag' in requests) == single
        elif single:
            assert any(line.startswith(b'want ') and b' include-tag' in line for line in requests)
        if single and branch != 'base':
            objects = get('cat-file', '--batch-all-objects', '--batch-check=%(objecttype)').splitlines()
            assert objects.count(b'tag') == (1 if branch == 'topic' or '--depth=1' in flags else 2), objects
    get('fsck', '--full', '--strict')


def clone_detached_source(r):
    seed(r)
    r.setup('branch', 'aaa')
    r.setup('checkout', '-q', '--detach')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    for dst, flags in [('../inferred', []), ('../partial', ['--no-local', '--filter=blob:none'])]:
        yield step('-c', 'init.defaultBranch=main', 'clone', '-q', '--template=', '--ref-format='+refs,
                   *flags, '.', dst)
        assert r.setup('-C', dst, 'symbolic-ref', 'HEAD').strip() == b'refs/heads/main'
        r.setup('-C', dst, 'fsck', '--full', '--strict')


def clone_shared(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    for flag, dst in [('-s', '../shared'), ('--shared', '../borrow')]:
        yield step('clone', '-q', flag, '--ref-format='+refs, '--template=', str(r.root), dst)
        objects = r.root/dst/'.git/objects'
        assert (objects/'info/alternates').read_text().strip() == str(r.root/'.git/objects')
        assert {p.name for p in objects.iterdir()} == {'info', 'pack'}
        r.setup('-C', dst, 'fsck', '--full', '--strict')


def clone_settings(r):
    seed(r)
    yield step('clone', '--shallow-since=01-01-2000', '--bundle-uri=bundle', '.', '../conflict')
    assert not (r.base / 'conflict').exists()
    r.setup('update-ref', 'refs/extra/tip', 'HEAD')
    r.write('../template/config', b'[demo]\n    priority = template\n')
    r.write('../admin/keep', b'')
    yield step('clone', '-q', '--template=../template', '--separate-git-dir=../admin/.git',
               '-c', 'demo.priority=inline', '-c', 'demo.item=', '--config=demo.item=a=b',
               '-c', 'demo.enabled', '-c', 'remote.other.fetch=+refs/extra/*:refs/extra/*',
               '--origin=other', '--server-option=hello', '--no-local', '.', '../configured')
    def get(*args):
        return r.setup('-C', '../configured', 'config', '--local', *args)
    assert get('remote.other.url') == str(r.root).encode()+b'/.\n'
    assert get('demo.priority') == b'inline\n'
    assert get('--get-all', 'demo.item') == b'\na=b\n'
    assert get('--bool', 'demo.enabled') == b'true\n'
    assert r.setup('-C', '../configured', 'rev-parse', 'refs/extra/tip') == r.setup('rev-parse', 'HEAD')


def clone_resets(r, flags):
    clone_source(r)
    r.setup('tag', 'first')
    r.setup('branch', 'other')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('config', 'uploadpack.allowfilter', 'true')
    yield step('clone', '-q', *flags, r.cwd.as_uri(), '../reset')
    def get(*args):
        return r.setup('-C', '../reset', *args)
    assert get('rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
    assert get('rev-list', '--count', 'HEAD') == b'2\n'
    assert get('rev-parse', 'origin/other', 'first') == r.setup('rev-parse', 'other', 'first')
    assert get('remote') == b'origin\n'
    assert (r.base/'reset/a').read_bytes() == b'first\n'
    assert not (r.base/'reset/.git/shallow').exists()
    assert not list((r.base/'reset/.git/objects/pack').glob('*.promisor'))
    get('fsck', '--strict')


def clone_cluster(r, mode):
    refs = clone_source(r)
    r.setup('branch', 'release=next')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    source = r.cwd.as_uri()
    dst = '../cluster'
    if mode == 'attached':
        yield step('clone', '-vqncbatch.item=a=b', source, '-qobrelease', dst, '-qnbrelease=next',
                   '-qj0x2', '-qugit-upload-pack')
    elif mode == 'separate':
        yield step('clone', source, '-nqcbatch.item=a=b', '-vqo', 'brelease', '-nqb', 'release=next',
                   '-qj', '1k', '-qu', 'git-upload-pack', dst)
    elif mode == 'shared':
        yield step('clone', '--no-local', '-snlq', '.', dst)
        assert (r.base/'cluster/.git/objects/info/alternates').read_bytes() == bytes(r.root) + b'/./.git/objects\n'
    elif mode == 'link':
        yield step('clone', '-nqls', '--no-shared', '--no-hardlinks', '--no-no-hardlinks',
                   '--no-no-checkout', '.', dst)
        oid = r.setup('rev-parse', 'HEAD').strip().decode()
        obj = '.git/objects/' + oid[:2] + '/' + oid[2:]
        assert (r.base/'cluster'/obj).samefile(r.root/obj)
    elif mode == 'ssh':
        script = r.write('../ssh', b'''#!/bin/sh
printf '%s\\n' "$1" >../family
exec git-upload-pack .
''')
        script.chmod(0o755)
        r.env.update(GIT_SSH='../ssh', GIT_SSH_VARIANT='ssh', GIT_TEST_PROTOCOL_VERSION='0')
        yield step('clone', '-q4vn6q', 'fixture:source', dst)
        assert (r.base/'family').read_bytes() == b'-6\n'
    elif mode == 'stop':
        dst = '-qnbmain'
        yield step('clone', '-qj-1', '--', source, dst)
    elif mode == 'bare':
        dst = '../cluster/.git'
        yield step('clone', '-q', '--naked', source, dst)
    elif mode == 'storage':
        other = 'files' if refs == 'reftable' else 'reftable'
        yield step('clone', '-q', '--ref-format=' + other, '--no-ref-storage-format',
                   '--object-storage-format=unused', '--no-object-storage-format', source, dst)
    elif mode == 'replace':
        yield step('clone', '-q', '--ref-storage-format=unused', '--ref-format=' + refs,
                   '--object-storage-format=unused', '--object-storage-format=files', source, dst)
    else:
        raise AssertionError(mode)

    def get(*args):
        return r.setup('-C', dst, *args).strip()
    assert get('rev-parse', '--show-ref-format') == refs.encode()
    assert get('rev-parse', '--is-bare-repository') == (b'true' if mode == 'bare' else b'false')
    branch = mode in ('attached', 'separate')
    if branch:
        assert get('config', 'batch.item') == b'a=b'
        assert get('config', 'branch.release=next.remote') == b'brelease'
    assert get('rev-parse', 'HEAD') == r.setup('rev-parse', 'release=next' if branch else 'HEAD').strip()
    if mode != 'bare':
        assert (r.cwd/dst/'a').exists() == (mode not in ('attached', 'separate', 'shared', 'ssh'))
    get('fsck', '--strict')


def clone_long(r, mode):
    refs = clone_source(r)
    r.setup('branch', 'release=next')
    r.setup('branch', 'ranch')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    source = r.cwd.as_uri()
    dest = '../long'
    branch = 'main'
    if mode == 'values':
        branch = 'release=next'
        yield step('clone', '--q', '--jo=1', source, '--br=' + branch, '--or', 'upstream',
                   dest, '--co=demo.key=a=b', '--up', 'git-upload-pack')
        assert r.setup('-C', dest, 'config', 'demo.key') == b'a=b\n'
        assert r.setup('-C', dest, 'remote') == b'upstream\n'
    elif mode == 'aliases':
        # Both recursive spellings and both ref-format spellings share a destination.
        yield step('clone', '--q', '--rec', '--no-rec', '--ref-=' + refs, source, dest)
    elif mode == 'exact':
        r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
        yield step('clone', '--quiet', '--recursive', '--no-recursive', '--ref-format=' + refs,
                   '--no-checkout', '--checkout', '--no-reference', source, dest)
    elif mode == 'negative':
        yield step('clone', '--q', '--na', '--no-n', '--no-ch', '--che', '--sin', '--no-sin',
                   '--br=missing', '--no-br', '--co=demo.bad=value', '--no-co', source, dest)
        assert r.setup('-C', dest, 'rev-parse', 'origin/ranch') == r.setup('rev-parse', 'ranch')
    elif mode == 'double':
        yield step('clone', '--q', '--no-ch', '--no-no-c', '--no-ha', '--no-no-h', '.', dest)
        oid = r.setup('rev-parse', 'HEAD').strip().decode()
        obj = '.git/objects/' + oid[:2] + '/' + oid[2:]
        assert (r.cwd/dest/obj).samefile(r.root/obj)
    elif mode == 'stop':
        dest = '--git-completion-helper'
        yield step('clone', '--q', '--end-of-options', source, dest)
    elif mode == 'short':
        # A value-taking short switch owns the suffix, even if it resembles a long name.
        branch = 'ranch'
        yield step('clone', '-q', '-branch', '-origin', source, dest)
        assert r.setup('-C', dest, 'remote') == b'rigin\n'
    elif mode == 'server':
        packets = yield from fetch_packets(r, '-c', 'protocol.version=2', 'clone', '--q', '--ser=discard',
                                           '--no-ser', '--ser=a=b', '--ser', 'second', source, dest)
        sent = [line.split(b'> server-option=')[1] for line in packets.splitlines() if b'> server-option=' in line]
        assert sent == [b'a=b', b'second', b'a=b', b'second'], sent
    else:
        raise AssertionError(mode)
    assert r.setup('-C', dest, 'symbolic-ref', 'HEAD') == b'refs/heads/' + branch.encode() + b'\n'
    assert r.setup('-C', dest, 'rev-parse', 'HEAD') == r.setup('rev-parse', branch)
    assert r.setup('-C', dest, 'rev-parse', '--show-ref-format').strip() == refs.encode()
    assert (r.cwd/dest/'a').read_bytes() == b'first\n'
    r.setup('-C', dest, 'fsck', '--strict')


def clone_completion(r):
    for flag in ('--git-completion-helper', '--git-completion-helper-all'):
        yield step('clone', flag)


def clone_strict_prefix(r, flag):
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    yield from clone_usage(r, flag)


def clone_usage(r, *flags):
    clone_source(r)
    ssh_script(r)
    r.env['REQUEST_LOG'] = str(r.base/'contacted')
    yield step('clone', 'fixture:' + str(r.root), '../unstarted', *flags)
    assert not (r.base/'unstarted').exists()
    assert not (r.base/'contacted').exists()


def clone_attached(r):
    clone_source(r)
    r.setup('branch', 'release=next')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    yield step('clone', '-q', '-bwrong', '-brelease=next', '-oupstream', '-j1', '-ugit-upload-pack',
               '-cdemo.key=a=b', r.cwd.as_uri(), '../attached')
    def get(*args):
        return r.setup('-C', '../attached', *args)
    assert get('rev-parse', 'HEAD') == r.setup('rev-parse', 'release=next')
    assert get('symbolic-ref', 'HEAD') == b'refs/heads/release=next\n'
    assert get('config', 'branch.release=next.remote') == b'upstream\n'
    assert get('config', 'demo.key') == b'a=b\n'
    get('fsck', '--strict')


def clone_reset_config(r):
    clone_source(r)
    r.write('../abandoned/info/exclude', b'not selected\n')
    yield step('clone', '-q', '--config', 'demo.first=value', '-cdemo.second=old', '--no-config',
               '-cdemo.second=new', '--template=../abandoned', '--no-template',
               '--separate-git-dir=../unused', '--no-separate-git-dir', '.', '../configured')
    assert not (r.base/'unused').exists()
    assert (r.base/'configured/.git').is_dir()
    assert r.setup('-C', '../configured', 'config', '--get-regexp', '^demo\\.') == b'demo.second new\n'
    assert (r.base/'configured/.git/info/exclude').read_bytes() == b'ignore-me\n'


def clone_hardlinks(r):
    clone_source(r)
    oid = r.setup('rev-parse', 'HEAD').strip().decode()
    path = '.git/objects/' + oid[:2] + '/' + oid[2:]
    yield step('clone', '-q', '--no-hardlinks', '--hardlinks', '.', '../linked')
    assert (r.base/'linked'/path).samefile(r.root/path)
    yield step('clone', '-q', '--hardlinks', '--no-hardlinks', '.', '../copied')
    assert not (r.base/'copied'/path).samefile(r.root/path)
    assert (r.base/'copied'/path).read_bytes() == (r.root/path).read_bytes()


def clone_depth_replace(r):
    clone_source(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    yield step('clone', '-q', '--depth=1', '--shallow-exclude=missing', '--no-shallow-exclude',
               '--depth', '2', r.cwd.as_uri(), '../short')
    assert r.setup('-C', '../short', 'rev-list', '--count', 'HEAD') == b'2\n'
    assert (r.base/'short/.git/shallow').read_bytes() == r.setup('rev-parse', 'HEAD^')
    r.setup('-C', '../short', 'fsck', '--strict')


def shallow_revisions(r, mode, fetch=False):
    clone_source(r)
    commits = [r.setup('rev-parse', 'HEAD').strip()]
    for n in range(2, 6):
        r.env['GIT_COMMITTER_DATE'] = str(1700000000 + 2*n) + ' +0000'
        r.write('a', str(n).encode() + b'\n')
        r.setup('commit', '-qam', 'change ' + str(n))
        commits.append(r.setup('rev-parse', 'HEAD').strip())
    for n in (1, 2, 3):
        r.setup('branch', 'floor' + str(n), commits[n-1].decode())
    since = '--shallow-since=2023-11-14T22:13:27Z'
    first, second, third = ['--shallow-exclude=floor' + str(n) for n in (1, 2, 3)]
    flags = [second, since, '--shallow-exclude', 'floor1', second]
    lines = [b'deepen-since 1700000007', b'deepen-not floor2', b'deepen-not floor1', b'deepen-not floor2']
    boundary = 4
    if mode == 'many':
        flags = [second, first]
        lines = [b'deepen-not floor2', b'deepen-not floor1']
        boundary = 3
    elif mode == 'clear':
        flags = ['--shallow-exclude=missing', since, '--no-shallow-exclude', first, second]
        lines = [lines[0], b'deepen-not floor1', b'deepen-not floor2']
    elif mode == 'clear-date':
        flags = [first, since, '--no-shallow-since', second]
        lines = [b'deepen-not floor1', b'deepen-not floor2']
        boundary = 3
    elif mode == 'replace':
        flags = ['--shallow-since=2023-11-14T22:13:29Z', second, since]
        lines = lines[:2]
    elif mode == 'exclude-wins':
        flags = ['--shallow-since=2023-11-14T22:13:23Z', first, third]
        lines = [b'deepen-since 1700000003', b'deepen-not floor1', b'deepen-not floor3']
    source = r.root.as_uri()
    if mode == 'ssh':
        ssh_script(r)
        source = 'fixture:' + str(r.root)
    version = {'legacy': '0', 'v1': '1'}.get(mode, '2')
    command = ['-c', 'protocol.version=' + version]
    if fetch:
        r.setup('init', '-q', '-b', 'main', '../limited')
        tip = 'refs/remotes/up/main'
        command.extend(['-C', '../limited', 'fetch', '-q', *flags, source, 'main:' + tip])
    else:
        tip = 'HEAD'
        command.extend(['clone', '-q', *flags, source, '../limited'])
    trace = yield from fetch_packets(r, *command)
    actual = [line.split(b'> ', 1)[1] for line in trace.splitlines() if b'> deepen' in line]
    assert actual == lines, actual
    git = r.base/'limited/.git'
    assert (git/'shallow').read_bytes() == commits[boundary-1] + b'\n'
    assert not (git/'shallow.lock').exists()
    history = r.setup('-C', '../limited', 'rev-list', tip).splitlines()
    assert history == list(reversed(commits[boundary-1:])), history
    if not fetch:
        assert (r.base/'limited/a').read_bytes() == b'5\n'
    r.setup('-C', '../limited', 'fsck', '--full', '--strict')


def local_shallow_options(r, numeric=False):
    clone_source(r)
    r.setup('branch', 'side')
    flags = ['--shallow-exclude=first', '--shallow-since=2023-11-14T22:13:27Z', '--shallow-exclude=second']
    if numeric:
        flags.append('--depth=1')
    yield step('clone', '-q', *flags, '.', '../local')
    assert not (r.base/'local/.git/shallow').exists()
    assert r.setup('-C', '../local', 'for-each-ref', '--format=%(refname)', 'refs/remotes').splitlines() == [
        b'refs/remotes/origin/HEAD', b'refs/remotes/origin/main']


def clone_reference_filter(r, mode):
    clone_source(r)
    r.write('shared/base', b'unchanged\n')
    r.setup('add', 'shared')
    r.setup('commit', '-qm', 'base')
    base = r.setup('rev-parse', 'HEAD').strip()
    if mode == 'empty':
        r.setup('init', '-qb', 'main', '../cache')
    elif mode != 'full':
        r.setup('clone', '-q', '--no-hardlinks', '.', '../cache')
    r.write('a', b'history\n')
    r.setup('commit', '-qam', 'intermediate')
    old = r.setup('rev-parse', 'HEAD:a').strip()
    r.write('a', b'current\n')
    r.write('new/b', b'x'*80)
    r.setup('add', 'a', 'new')
    r.setup('commit', '-qm', 'updated')
    tip = r.setup('rev-parse', 'HEAD').strip()
    if mode == 'full':
        r.setup('clone', '-q', '--no-hardlinks', '.', '../cache')
    if mode != 'ignored':
        r.setup('config', 'uploadpack.allowFilter', 'true')
    if mode == 'legacy':
        r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    url = r.root.as_uri()
    if mode == 'ssh':
        ssh_script(r)
        url = 'fixture:' + str(r.root)
    flags = ['--reference-if-able' if mode == 'optional' else '--reference', '../cache']
    if mode == 'multiple':
        r.setup('init', '-qb', 'main', '../empty')
        flags.extend(['--reference', '../empty'])
    if mode in ('no-checkout', 'limit'):
        flags.append('--no-checkout')
    elif mode in ('bare', 'single-branch', 'no-tags'):
        flags.append('--' + mode)
    elif mode == 'revision':
        flags.append('--revision=' + tip.decode())
    spec = 'blob:limit=16' if mode == 'limit' else 'blob:none'
    version = '0' if mode == 'legacy' else '2'
    dst = '../copy/.git' if mode == 'bare' else '../copy'
    # This secondary repo compares physical pack names. Store blocks verbatim
    # so a different deflater cannot obscure the local-link pack membership.
    packets = yield from fetch_packets(r, '-c', 'protocol.version=' + version, '-c', 'pack.compression=0',
                                       'clone', '-q', *flags, '--filter=' + spec, url, dst)
    git = r.base/'copy/.git'
    paths = [(r.base/'cache/.git/objects').resolve()]
    if mode == 'multiple':
        paths.append((r.base/'empty/.git/objects').resolve())
    assert (git/'objects/info/alternates').read_bytes() == b''.join(bytes(p) + b'\n' for p in paths)
    markers = list((git/'objects/pack').glob('*.promisor'))
    if mode == 'full':
        assert not markers and b'> want ' not in packets
    else:
        assert markers and b'> want ' + tip in packets
        if mode != 'empty':
            assert b'> have ' + base in packets
            expected = set(r.setup('rev-list', '--objects', '--no-object-names', base.decode()).splitlines())
            copies = []
            for marker in markers:
                if marker.read_bytes():
                    continue
                rows = r.setup('show-index', data=marker.with_suffix('.idx').read_bytes())
                copies.append({line.split()[1] for line in rows.splitlines()})
            assert copies.count(expected) == 1, copies
        if mode != 'ignored':
            assert b'> filter ' + spec.encode() in packets
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    def get(*args, data=b''):
        return r.setup('-C', dst, *args, data=data).strip()
    assert get('rev-parse', 'HEAD') == tip
    assert get('config', 'remote.origin.promisor') == b'true'
    assert get('config', 'remote.origin.partialclonefilter') == spec.encode()
    assert get('rev-list', '--count', 'HEAD') == b'4'
    checkout = mode not in ('bare', 'no-checkout', 'limit')
    if checkout:
        assert (r.base/'copy/a').read_bytes() == b'current\n'
        assert (r.base/'copy/shared/base').read_bytes() == b'unchanged\n'
        assert (r.base/'copy/new/b').read_bytes() == b'x'*80
    def present(oid):
        return get('cat-file', '--batch-check=%(objecttype)', data=oid + b'\n') == b'blob'
    assert present(old) == (mode in ('full', 'ignored', 'limit'))
    assert present(r.setup('rev-parse', 'HEAD:new/b').strip()) == checkout
    assert present(r.setup('rev-parse', 'HEAD:a').strip()) == (checkout or mode == 'limit')
    get('fsck', '--full', '--strict')
    del r.env['GIT_NO_LAZY_FETCH']


def clone_reference_depth(r, mode):
    clone_source(r)
    commits = [r.setup('rev-parse', 'HEAD').strip()]
    cut = {'empty': 0, 'boundary': 4, 'full': 5, 'revision': 4, 'diverged': 4}.get(mode, 2)
    if not cut:
        r.setup('init', '-q', '-b', 'main', '../borrow')
    for n in range(2, 6):
        if mode == 'since':
            r.env['GIT_COMMITTER_DATE'] = str(1700000000 + 2*n) + ' +0000'
        r.write('a', str(n).encode() + b'\n')
        r.setup('commit', '-qam', 'change ' + str(n))
        commits.append(r.setup('rev-parse', 'HEAD').strip())
        if n == cut:
            r.setup('clone', '-q', '--no-hardlinks', '.', '../borrow')
    if mode == 'multiple':
        r.setup('clone', '-q', '--no-hardlinks', '.', '../second')
    if mode == 'tagged':
        r.setup('-C', '../borrow', 'tag', '-am', 'base', 'base')
    if mode == 'diverged':
        r.setup('-C', '../borrow', 'remote', 'remove', 'origin')
        r.setup('-C', '../borrow', 'commit', '-qm', 'other tip', '--allow-empty')
    reference = r.setup('-C', '../borrow', 'rev-parse', 'HEAD').strip() if cut else None
    flags = ['--depth=2']
    tip, count = commits[4], 2
    if mode == 'exclude':
        r.setup('branch', 'floor', commits[1].decode())
        flags = ['--shallow-exclude=floor']
        count = 3
    elif mode == 'since':
        flags = ['--shallow-since=2023-11-14T22:13:27Z']
    elif mode == 'deep':
        flags = ['--depth=9']
        count = 5
    elif mode == 'revision':
        flags.append('--revision=' + commits[3].decode())
        tip = commits[3]
    elif mode == 'one':
        flags = ['--depth=1', '--no-checkout']
        count = 1
    elif mode == 'bare':
        flags.append('--bare')
    elif mode == 'branches':
        r.setup('branch', 'other', commits[2].decode())
        flags.append('--no-single-branch')
    source = r.root.as_uri()
    if mode == 'ssh':
        ssh_script(r)
        source = 'fixture:' + str(r.root)
    dst = '../copy/.git' if mode == 'bare' else '../copy'
    option = '--reference-if-able' if mode == 'optional' else '--reference'
    names = [] if mode == 'plain' else ['borrow']
    if mode == 'multiple':
        names.append('second')
    references = [arg for name in names for arg in (option, '../' + name)]
    config = ['-c', 'protocol.version=0' if mode == 'legacy' else 'protocol.version=2']
    if mode == 'noop':
        config.extend(['-c', 'fetch.negotiationAlgorithm=noop'])
    if mode in ('prefix', 'tagged'):
        prefix = 'refs/tags/' if mode == 'tagged' else 'refs/heads/absent'
        config.extend(['-c', 'core.alternateRefsPrefixes=' + prefix])
    packets = yield from fetch_packets(r, *config, 'clone', '-q', *references, *flags, source, dst)
    haves = [line.split(b'> have ')[1] for line in packets.splitlines() if b'> have ' in line]
    if mode in ('empty', 'noop', 'prefix', 'plain'):
        assert not haves, haves
    else:
        assert reference in haves, haves
        if mode == 'diverged':
            assert haves == [reference, *reversed(commits[:cut])], haves
    assert any(b'> want ' + tip in line for line in packets.splitlines())
    def get(*args):
        return r.setup('-C', dst, *args).strip()
    assert get('rev-parse', 'HEAD') == tip
    assert get('rev-list', '--count', 'HEAD') == str(count).encode()
    assert get('rev-parse', '--is-shallow-repository') == (b'false' if count == 5 else b'true')
    git = r.base/'copy/.git'
    alternates = git/'objects/info/alternates'
    if names:
        paths = [(r.base/name/'.git/objects').resolve() for name in names]
        assert alternates.read_bytes() == b''.join(str(path).encode() + b'\n' for path in paths)
    else:
        assert not alternates.exists()
    shallow = git/'shallow'
    roots = [] if count == 5 else [commits[commits.index(tip) + 1 - count]]
    if mode == 'branches':
        roots.append(commits[1])
        assert get('rev-parse', 'refs/remotes/origin/other') == commits[2]
    assert (shallow.read_bytes().splitlines() if shallow.exists() else []) == sorted(roots)
    if mode not in ('one', 'bare'):
        assert (r.base/'copy/a').read_bytes() == r.setup('show', tip.decode() + ':a')
    get('fsck', '--full', '--strict')


def clone_references(r, flags, expected):
    clone_source(r)
    for name in ['one', 'two', 'three']:
        r.setup('init', '-q', '--bare', '../' + name)
    yield step('clone', '-q', *flags, str(r.root), '../copy')
    path = r.base/'copy/.git/objects/info/alternates'
    if expected:
        assert path.read_text().splitlines() == [str((r.base/name/'objects').resolve()) for name in expected]
    else:
        assert not path.exists()
    assert r.setup('-C', '../copy', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../copy', 'fsck', '--strict')


def clone_unusable_reference(r, kind):
    clone_source(r)
    if kind == 'linked':
        r.setup('worktree', 'add', '-q', '--detach', '../reference')
    elif kind == 'shallow':
        r.setup('clone', '-q', '--depth=1', r.root.as_uri(), '../reference')
    elif kind == 'grafted':
        r.setup('init', '-q', '../reference')
        r.write('../reference/.git/info/grafts', b'')
    name = '../missing/path' if kind == 'missing' else '../reference'
    yield step('clone', '-q', '--reference', name, '.', '../required')
    assert not (r.base/'required').exists()
    yield step('clone', '-q', '--reference-if-able', name, '.', '../optional')
    assert not (r.base/'optional/.git/objects/info/alternates').exists()
    assert r.setup('-C', '../optional', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../optional', 'fsck', '--strict')


def clone_skipped_reference(r, local):
    clone_source(r)
    oid = r.setup('hash-object', '-w', '--stdin', data=b'unreachable').strip().decode()
    flags = ['--dissociate', '.'] if local else ['--depth=1', r.root.as_uri()]
    yield step('clone', '-q', '--reference-if-able=../absent', *flags, '../copy')
    git = r.base/'copy/.git'
    assert not (git/'objects/info/alternates').exists()
    assert (git/'objects'/oid[:2]/oid[2:]).exists() == local
    assert (git/'shallow').exists() != local
    r.setup('-C', '../copy', 'fsck', '--strict')


def clone_reference_contact(r, mixed):
    clone_source(r)
    ssh_script(r)
    marker = r.base/'contact'
    r.env['REQUEST_LOG'] = str(marker)
    flags = ['--recursive', '--reference=.', '--reference-if-able=.'] if mixed else ['--reference=../absent']
    yield step('clone', '-q', *flags, 'fixture:'+str(r.root), '../copy')
    assert not marker.exists() and not (r.base/'copy').exists()
    yield step('clone', '-q', '--reference=../absent', '--no-reference', 'fixture:'+str(r.root), '../retry')
    assert marker.read_text() == 'request\n'
    assert r.setup('-C', '../retry', 'rev-parse', 'HEAD') == r.setup('rev-parse', 'HEAD')


def clone_dissociate(r):
    seed(r)
    r.setup('clone', '-q', '--shared', '.', '../borrowed')
    r.write('../template/description', b'dissociated repository\n')
    for destination, args in [('local', ['--local', '../borrowed']), ('wire', ['--no-local', '--reference=.', '.'])]:
        yield step('clone', '-q', '--template=../template', '--dissociate', *args, '../'+destination)
        assert (r.base / destination / '.git/description').read_bytes() == b'dissociated repository\n'
        assert not (r.base / destination / '.git/objects/info/alternates').exists()
        r.setup('-C', '../'+destination, 'fsck', '--full', '--strict')


def clone_alternates(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    alt = str(r.root/'.git/objects').encode()
    template = r.write('../template/objects/info/alternates', b'# template\r\n# second')
    args = ('clone', '-q', '--shared', '--ref-format='+refs, '--template=../template', str(r.root))
    yield step(*args, '../seeded')
    assert (r.base/'seeded/.git/objects/info/alternates').read_bytes() == b'# template\n# second\n'+alt+b'\n'
    r.setup('-C', '../seeded', 'fsck', '--full', '--strict')
    lock = template.with_name('alternates.lock')
    lock.write_bytes(b'held\n')
    yield step(*args, '../locked')
    assert not (r.base/'locked').exists() and lock.read_bytes() == b'held\n'


def clone_attributes(r):
    seed(r)
    r.write('src/f.txt', b'actual\n')
    r.setup('add', 'src/f.txt')
    r.setup('commit', '-qm', 'input')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.write('../tmpl/info/attributes', b'*.txt text eol=crlf\n')
    yield step('clone', '-q', '--template=../tmpl', '--ref-format='+refs, '.', '../info')
    assert (r.base/'info/src/f.txt').read_bytes() == b'actual\r\n'
    r.write('src/.gitattributes', b'*.txt text eol=crlf\n')
    r.setup('add', 'src/.gitattributes')
    r.setup('commit', '-qm', 'tracked rules')
    yield step('clone', '-q', '--template=', '--ref-format='+refs, '.', '../tracked')
    assert (r.base/'tracked/src/f.txt').read_bytes() == b'actual\r\n'
    for name in ('info', 'tracked'):
        r.setup('-C', '../'+name, 'fsck', '--full', '--strict')


def clone_phases(r):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('tag', 'v1')
    r.setup('commit', '-qm', 'second', '--allow-empty')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.env['TRACE_DIR'] = str(r.base)
    for event in ('reference-transaction', 'post-index-change', 'post-checkout'):
        hook = r.write('../hooks/'+event, b'''#!/bin/sh
kept=no
for file in "$TRACE_DIR"/to/.git/objects/pack/*.keep; do
    if test -f "$file"; then kept=yes; fi
done
case "$0" in
    */reference-transaction)
        rows=$(cat)
        printf '%s %s %s\\n' "$1" "$kept" "$rows" >>"$TRACE_DIR/log"
        case "$REFUSE:$1:$rows" in
            head:prepared:*' ref:refs/heads/main HEAD') exit 1 ;;
            second:prepared:*' refs/remotes/origin/main'*)
                test ! -e "$TRACE_DIR/once" || exit 1
                touch "$TRACE_DIR/once" ;;
        esac ;;
    */post-checkout) echo "post-checkout $kept" >>"$TRACE_DIR/log"; exit 7 ;;
    *) echo "${0##*/} $kept" >>"$TRACE_DIR/log" ;;
esac
exit 0
''')
        hook.chmod(0o755)
    for refuse in (['head', 'second', ''] if refs == 'files' else ['head', '']):
        r.env['REFUSE'] = refuse
        yield step('-c', 'core.hooksPath='+str(r.base/'hooks'), 'clone', '-q', '--template=',
                   '--no-local', '--ref-format='+refs, '.', '../to')
        if refuse:
            assert not (r.base/'to').exists()
    assert (r.base/'log').read_text().splitlines()[-2:] == ['post-index-change no', 'post-checkout no']
    r.setup('-C', '../to', 'fsck', '--full', '--strict')


def clone_ssh_arguments(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    script = r.write('../ssh', b'''#!/bin/sh
echo "$*" >>../ssh-args
exec git-upload-pack .
''')
    script.chmod(0o755)
    r.env.update(GIT_SSH='../ssh', GIT_SSH_VARIANT='ssh', GIT_TEST_PROTOCOL_VERSION='0')
    for url, dest, flags in [('fixture:src', 'src', []), ('ssh://fixture:2222/src///.git/', 'other', ['-4']),
                             ('ssh://user@fixture:2222/', 'fixture', ['-6'])]:
        yield step('clone', '-q', '--template=', '--ref-format='+refs, *flags, url, *(['other'] if dest=='other' else []))
        r.setup('-C', dest, 'fsck', '--full', '--strict')
    assert (r.base/'ssh-args').read_text().splitlines() == ["fixture git-upload-pack 'src'",
        "-4 -p 2222 fixture git-upload-pack '/src///.git/'", "-6 -p 2222 user@fixture git-upload-pack '/'"]


def clone_worktree(r):
    r.write('file', b'incoming\n')
    r.setup('add', 'file')
    r.setup('commit', '-qm', 'initial')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    (r.base/'admin').mkdir()
    r.env['GIT_WORK_TREE'] = '../worktree'
    yield step('clone', '--template=', '--ref-format='+refs, '.', '../admin/.git')
    del r.env['GIT_WORK_TREE']
    assert (r.base/'admin/.git/config').is_file() and (r.base/'worktree/file').read_bytes() == b'incoming\n'
    assert not (r.base/'worktree/.git').exists()
    r.setup('--git-dir=../admin/.git', 'fsck', '--full', '--strict')
    assert not r.setup('--git-dir=../admin/.git', 'status', '--porcelain')


def clone_repo(r, ssh=False):
    seed(r)
    r.setup('branch', 'topic')
    r.setup('tag', 'v1')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    if ssh:
        ssh_script(r)
    url = 'fixture:.' if ssh else '.'
    for name, options in [('normal', []), ('copy', ['--no-hardlinks']),
                          ('wire', ['--no-local']), ('bare', ['--bare']),
                          ('mirror', ['--mirror']), ('no-checkout', ['--no-checkout']),
                          ('topic', ['--origin=up', '--single-branch', '--branch=topic'])]:
        dest = '../'+name+('/.git' if name in ('bare', 'mirror') else '')
        yield step('clone', '-q', '--template=', '--ref-format='+refs, *options, url, dest)
        if not ssh and name in ('normal', 'copy'):
            oid = r.setup('rev-parse', 'HEAD').strip().decode()
            obj = '.git/objects/'+oid[:2]+'/'+oid[2:]
            assert (r.root/obj).samefile(r.root/dest/obj) == (name == 'normal')
        r.setup('-C', dest, 'fsck', '--full', '--strict')


def refspec_config(r):
    seed(r)
    r.setup('remote', 'add', 'frotz', '.')
    for key, spec in [('push', 'refs/heads/*:refs/remotes/frotz'), ('push', 'HEAD:'),
                      ('push', 'HEAD~1:refs/heads/other'), ('push', ':'), ('push', ''),
                      ('fetch', 'refs/heads/main:refs/remotes/frotz/*'), ('fetch', '@')]:
        r.setup('config', 'remote.frotz.' + key, spec)
        yield step('ls-remote', 'frotz')
        r.setup('config', '--unset-all', 'remote.frotz.' + key)


def prefetch_peer(r):
    seed(r)
    r.setup('clone', '-q', '--bare', '.', '../peer')
    r.setup('-C', '../peer', 'config', 'remote.origin.url', '../repo')
    r.setup('-C', '../peer', 'tag', 'one')
    r.setup('remote', 'add', 'up', '../peer')
    return r.write('.git/FETCH_HEAD', b'previous\n')


def prefetch_tags(r, staged=False):
    receipt = prefetch_peer(r)
    if staged:
        (r.root/'.git/modules').mkdir(exist_ok=True)
    r.setup('tag', 'private')
    r.setup('update-ref', 'refs/prefetch/remotes/up/stale', 'HEAD')
    r.setup('update-ref', 'refs/remotes/up/stale', 'HEAD')
    yield step('fetch', '--prefetch', '--porcelain', '--prune', '--prune-tags', 'up')
    assert not r.setup('for-each-ref', 'refs/prefetch/remotes/up/stale')
    assert r.setup('for-each-ref', '--format=%(refname)', 'refs/remotes') == b'refs/remotes/up/stale\n'
    for name in ('refs/prefetch/remotes/up/main', 'refs/tags/one', 'refs/tags/private'):
        assert r.setup('rev-parse', name) == r.setup('rev-parse', 'HEAD')
    assert len(receipt.read_bytes().splitlines()) == 2
    r.setup('tag', '-d', 'one')
    r.setup('config', 'remote.up.tagOpt', '--no-tags')
    yield step('fetch', '--prefetch', 'up')
    assert not r.setup('for-each-ref', 'refs/tags/one')
    yield step('fetch', '--prefetch', '--tags', 'up')
    assert r.setup('rev-parse', 'refs/tags/one') == r.setup('rev-parse', 'HEAD')


def prefetch_backfill(r, staged=False):
    seed(r)
    r.setup('commit', '-qm', 'middle', '--allow-empty')
    r.setup('tag', '-am', 'message', 'interior')
    r.setup('commit', '-qm', 'tip', '--allow-empty')
    r.setup('tag', 'existing')
    fmt = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '-q', '-b', 'main', '--ref-format='+fmt, '--object-format='+r.algo, '../client')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'add', 'origin', '../repo')
    r.setup(*client, 'commit', '--allow-empty', '-qm', 'local')
    r.setup(*client, 'tag', 'existing')
    if staged:
        (r.base/'client/.git/modules').mkdir(exist_ok=True)
    yield step(*client, 'fetch', '--atomic', '--prefetch', '--porcelain', 'origin')
    assert r.setup(*client, 'rev-parse', 'refs/prefetch/remotes/origin/main') == r.setup('rev-parse', 'HEAD')
    assert r.setup(*client, 'rev-parse', 'interior') == r.setup('rev-parse', 'interior')
    assert r.setup(*client, 'rev-parse', 'existing') == r.setup(*client, 'rev-parse', 'HEAD')
    assert not r.setup(*client, 'for-each-ref', 'refs/remotes')
    assert not list((r.base/'client/.git/objects/pack').glob('*.keep'))
    r.setup(*client, 'fsck', '--full', '--strict')


def prefetch_head(r):
    receipt = prefetch_peer(r)
    r.setup('update-ref', 'refs/remotes/up/main', 'HEAD')
    args = ('fetch', '--prefetch', '--no-tags', '--no-write-fetch-head')
    # Explicit sources suppress following HEAD even when prefetch drops them.
    yield step(*args, 'up', 'main')
    assert not r.setup('for-each-ref', 'refs/remotes/up/HEAD')
    yield step('-c', 'remote.up.followRemoteHEAD=never', *args, 'up')
    assert not r.setup('for-each-ref', 'refs/remotes/up/HEAD')
    yield step(*args, 'up')
    assert r.setup('symbolic-ref', 'refs/remotes/up/HEAD') == b'refs/remotes/up/main\n'
    r.setup('symbolic-ref', '--delete', 'refs/remotes/up/HEAD')
    (r.root/'.git/modules').mkdir(exist_ok=True)
    yield step(*args, 'up')
    assert r.setup('symbolic-ref', 'refs/remotes/up/HEAD') == b'refs/remotes/up/main\n'
    assert receipt.read_bytes() == b'previous\n'


def prefetch_empty(r):
    receipt = prefetch_peer(r)
    r.setup('config', '--unset-all', 'remote.up.fetch')
    for flags in [('--dry-run',), ('--append',), ('--no-write-fetch-head',), ()]:
        yield step('fetch', '--prefetch', *flags, 'up', 'main')
        assert receipt.read_bytes() == (b'previous\n' if flags else b'')
        assert not r.setup('for-each-ref', 'refs/tags', 'refs/remotes', 'refs/prefetch')
    yield step('fetch', '--prefetch', '--tags', '../peer')
    assert len(receipt.read_bytes().splitlines()) == 1 and b"tag 'one'" in receipt.read_bytes()
    yield step('fetch', '--prefetch', '../absent')
    assert not receipt.read_bytes()
    yield step('fetch', '--prefetch', '--no-prefetch', 'up')
    assert receipt.read_bytes() == r.setup('rev-parse', 'HEAD').strip()+b'\t\t../peer\n'
    yield step('pull', '--no-prefetch', 'up', 'main')


def prefetch_override(r):
    receipt = prefetch_peer(r)
    yield step('fetch', '--prefetch', '--refmap=', 'up', 'main')
    assert not receipt.read_bytes()
    yield step('fetch', '--prefetch', '--porcelain', '--no-tags', '--refmap=refs/heads/*:refs/remotes/mapped/*',
               'up', 'refs/heads/main:refs/remotes/copy/main')
    assert r.setup('for-each-ref', '--format=%(refname)', 'refs/prefetch', 'refs/remotes').splitlines() == [
        b'refs/prefetch/remotes/copy/main', b'refs/remotes/mapped/main']
    assert len(receipt.read_bytes().splitlines()) == 1


def prefetch_multiple(r):
    prefetch_peer(r)
    (r.root/'.git/modules').mkdir(exist_ok=True)
    r.setup('remote', 'add', 'second', '../peer')
    yield step('fetch', '--prefetch', '--no-tags', '--multiple', 'up', 'second')
    assert not r.setup('for-each-ref', 'refs/prefetch', 'refs/tags')
    for name in ('up/main', 'second/main'):
        assert r.setup('rev-parse', name) == r.setup('rev-parse', 'HEAD')


def prune_tag_input(r, literal=False):
    receipt = prefetch_peer(r)
    r.setup('tag', 'private')
    remote = '../peer' if literal else 'up'
    args = ('fetch', '--no-tags', '--prune', '--prune-tags', '--porcelain')
    # A positional source disables implicit tag pruning, unlike a stdin record.
    yield step(*args, remote, 'refs/tags/one')
    assert not r.setup('for-each-ref', 'refs/tags/one')
    assert r.setup('for-each-ref', 'refs/tags/private')
    yield step(*args, '--stdin', remote, data=b'refs/tags/one\n')
    assert r.setup('rev-parse', 'refs/tags/one') == r.setup('rev-parse', 'HEAD')
    assert bool(r.setup('for-each-ref', 'refs/tags/private')) != literal
    assert len(receipt.read_bytes().splitlines()) == (2 if literal else 1)
    assert not r.setup('for-each-ref', 'refs/remotes')


def prune_tag_remote(r):
    receipt = prefetch_peer(r)
    r.setup('config', '--unset-all', 'remote.up.fetch')
    r.setup('config', 'remote.up.pruneTags', 'true')
    r.setup('tag', 'private')
    yield step('fetch', '--no-tags', '--prune', '--no-prune-tags', 'up')
    assert r.setup('for-each-ref', 'refs/tags/private')
    yield step('fetch', '--no-tags', '--prune', 'up')
    assert not r.setup('for-each-ref', 'refs/tags/private')
    assert b"\tnot-for-merge\ttag 'one'" in receipt.read_bytes()
    assert not r.setup('for-each-ref', 'refs/remotes')


def stdin_prune(r):
    seed(r)
    r.setup('branch', 'old')
    r.setup('clone', '-q', '--no-hardlinks', '.', '../client')
    client = ('-C', '../client')
    r.setup(*client, 'remote', 'set-url', 'origin', '../repo')
    r.setup('branch', '-D', 'old')
    r.setup('commit', '-qm', 'new', '--allow-empty')
    before = r.setup(*client, 'for-each-ref', 'refs/remotes')
    line = r.setup('rev-parse', 'HEAD').strip()+b'\t\t../repo\n'
    receipt = r.base/'client/.git/FETCH_HEAD'
    # A blank record requests HEAD. It must not select the configured prune map.
    for flags, records in [((), 1), (('--atomic',), 2), (('--recurse-submodules',), 1)]:
        if '--recurse-submodules' in flags:
            (r.base/'client/.git/modules').mkdir(exist_ok=True)
        yield step(*client, 'fetch', '--stdin', '--prune', *flags, 'origin', data=b'\n'*records)
        assert receipt.read_bytes() == line*records
        assert r.setup(*client, 'for-each-ref', 'refs/remotes') == before
    yield step(*client, 'fetch', '--stdin', '--prune', 'origin', data=b'')
    assert not r.setup(*client, 'for-each-ref', 'refs/remotes/origin/old')
    assert r.setup(*client, 'rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')


def stdin_records(r):
    seed(r)
    r.setup('branch', 'side')
    r.setup('remote', 'add', 'origin', '.')
    for data in (b'main\n\n', b'\nside', b'main\nside\n', b'main\nside'):
        yield step('fetch', '--stdin', '--refmap=', 'origin', data=data)
        assert len((r.root/'.git/FETCH_HEAD').read_bytes().splitlines()) == 2
    yield step('fetch', '--stdin', '--refmap=', 'origin', 'side', data=b'\nmain')
    assert len((r.root/'.git/FETCH_HEAD').read_bytes().splitlines()) == 3
    yield step('fetch', '--stdin', '--no-stdin', 'origin', data=b'invalid..name\n')
    assert r.setup('rev-parse', 'origin/side') == r.setup('rev-parse', 'side')


def stdin_refmap(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    for refmap, data in [('', b'\n\n'), ('main', b'main\n'), ('refs/heads/main', b'main\nmain\n')]:
        yield step('fetch', '--stdin', '--porcelain', '--refmap='+refmap, 'origin', data=data)
        assert len((r.root/'.git/FETCH_HEAD').read_bytes().splitlines()) == data.count(b'\n')
        assert not r.setup('for-each-ref', 'refs/remotes')


def stdin_missing_sources(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    r.setup('update-ref', 'refs/remotes/other/stale', 'HEAD')
    before = r.setup('for-each-ref')
    (r.root/'.git/modules').mkdir(exist_ok=True)
    for flags in [('--refmap=', '--prune-tags', '--no-recurse-submodules'),
                  ('--refmap=refs/heads/*:refs/remotes/other/*', '--recurse-submodules'),
                  ('--refmap=', '--recurse-submodules', '--append')]:
        receipt = r.write('.git/FETCH_HEAD', b'previous\n')
        yield step('fetch', '--stdin', '--prune', *flags, 'origin', data=b'')
        assert r.setup('for-each-ref') == before
        assert receipt.read_bytes() == (b'previous\n' if '--append' in flags else b'')


def stdin_invalid(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for bad in (b'main\r\n', b'main:refs/test/new\r\n', b'bad..name', b'bad name\n', b'^\n'):
        yield step('fetch', '--stdin', 'origin', data=b'main:refs/test/first\n'+bad)
        assert not r.setup('for-each-ref', 'refs/test', 'refs/remotes')
        assert receipt.read_bytes() == b'previous\n'
    yield step('fetch', 'origin', 'bad..name')
    yield step('pull', '--no-stdin', 'origin', 'main')
    assert receipt.read_bytes() == b'previous\n'


def stdin_selection(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    r.setup('remote', 'add', 'unused', '.')
    r.setup('config', 'remote.unused.skipFetchAll', 'true')
    yield step('fetch', '--all', '--stdin', '--refmap=', data=b'main\n')
    assert not r.setup('for-each-ref', 'refs/remotes')
    yield step('-c', 'fetch.all=true', 'fetch', '--stdin', data=b'main\n')
    assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
    r.setup('config', 'remote.unused.skipFetchAll', 'false')
    r.setup('config', 'remotes.both', 'origin unused')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('fetch', '--stdin', '--negotiate-only', '--negotiation-tip=HEAD', 'origin', data=b'bad..name\n')
    assert receipt.read_bytes() == b'previous\n'
    for flags in [('--all',), ('--multiple', 'origin'), ('both',), ('--all', 'origin'), ('--all', 'origin', 'main')]:
        yield step('fetch', '--stdin', *flags, data=b'main\n')
        assert receipt.read_bytes() == b'previous\n'
        assert not r.setup('for-each-ref', 'refs/remotes/unused')


def raw_oid(r, ssh=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    if ssh:
        ssh_script(r)
    url = 'fixture:../source' if ssh else '../source'
    r.write('../source/a', b'raw blob\n')
    r.setup('-C', '../source', 'add', 'a')
    r.setup('-C', '../source', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0', 'commit', '-qm', 'new')
    blob = r.setup('-C', '../source', 'rev-parse', 'HEAD:a').strip()
    commit = r.setup('-C', '../source', 'rev-parse', 'HEAD').strip()
    yield step('fetch', '--no-tags', '--porcelain', url, blob.decode())
    yield step('fetch', '--no-tags', '--stdin', '--porcelain', url, data=commit+b'\n'+blob+b'\n')
    yield step('fetch', '--no-tags', '--porcelain', url, commit.decode()+':refs/remotes/up/topic')
    r.setup('fsck', '--full', '--strict')


def auto_tags(r, ssh=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../source' if ssh else '../source')
    r.write('../source/added', b'newly reachable blob\n')
    r.setup('-C', '../source', 'add', 'added')
    r.setup('-C', '../source', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0', 'commit', '-qm', 'new')
    r.setup('-C', '../source', 'tag', 'tree', 'HEAD^{tree}')
    r.setup('-C', '../source', 'tag', 'blob', 'HEAD:added')
    r.setup('-C', '../source', 'tag', '-am', 'annotation', 'annotated', 'HEAD:added')
    r.setup('config', 'remote.origin.followRemoteHEAD', 'never')
    yield step('fetch', '--porcelain', 'origin')
    yield step('ls-remote', '--tags', '.')
    r.setup('config', 'remote.origin.followRemoteHEAD', 'create')
    yield step('fetch', '--porcelain', 'origin')
    r.setup('-C', '../source', 'switch', '-qc', 'changed')
    r.setup('config', 'remote.origin.followRemoteHEAD', 'always')
    yield step('fetch', '--porcelain', 'origin')
    r.setup('fsck', '--full', '--strict')


def fetch_policy(r):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('remote', 'add', 'origin', '../source')
    r.setup('update-ref', 'refs/remotes/origin/stale', 'HEAD')
    r.setup('tag', 'stale')
    r.setup('-C', '../source', 'commit', '-qm', 'new', '--allow-empty')
    r.setup('-C', '../source', 'tag', '-am', 'follow', 'follow')
    args = ('-c', 'fetch.hideRefs=refs/remotes/origin', 'fetch', '--negotiation-tip=HEAD', '--atomic')
    yield step(*args, '--prune', '--prune-tags', 'origin')
    assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'follow^{}')
    assert not r.setup('for-each-ref', 'refs/remotes/origin/stale', 'refs/tags/stale')
    r.setup('-C', '../source', 'commit', '-qm', 'again', '--allow-empty')
    r.setup('-C', '../source', 'tag', '-am', 'follow', 'second')
    yield step(*args, '--refmap=refs/heads/*:refs/remotes/mapped/*', 'origin', 'main')
    assert r.setup('rev-parse', 'mapped/main') == r.setup('-C', '../source', 'rev-parse', 'main')
    assert not r.setup('for-each-ref', 'refs/tags/second')
    yield step(*args, 'origin', 'main:refs/remotes/origin/main')
    assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'second^{}')
    r.setup('fsck', '--full', '--strict')


def fetch_directory_conflict(r, backend='files'):
    seed(r)
    dest = '../df'
    r.setup('clone', '-q', '--ref-format='+backend, '.', dest)
    r.setup('branch', 'blocked')
    r.setup('branch', 'other')
    r.setup('-C', dest, 'update-ref', 'refs/remotes/origin/blocked/file', 'HEAD')
    yield step('-C', dest, 'fetch', '--atomic', 'origin')
    assert not r.setup('-C', dest, 'for-each-ref', 'refs/remotes/origin/other')
    assert not (r.base/'df/.git/FETCH_HEAD').read_bytes()
    yield step('-C', dest, 'fetch', 'origin')
    r.setup('-C', dest, 'rev-parse', '--verify', 'refs/remotes/origin/other')
    r.setup('-C', dest, 'pack-refs', '--all')
    yield step('-C', dest, 'fetch', 'origin')
    r.setup('-C', dest, 'rev-parse', '--verify', 'refs/remotes/origin/blocked/file')
    r.setup('-C', dest, 'fsck', '--full', '--strict')


def fetch_conflicts(r):
    seed(r)
    r.setup('branch', 'other')
    r.setup('remote', 'add', 'up', '.')
    yield step('fetch', '-q', 'up', 'main:refs/remotes/up/main', 'other:refs/remotes/up/main')
    yield step('fetch', '-q', 'up', 'main:refs/remotes/up/other', 'other:refs/remotes/up/main')


def prune_mixed(r):
    seed(r)
    r.setup('branch', 'stale')
    r.setup('init', '-q', '-b', 'client', '--object-format='+r.algo, '../display')
    for name in ('origin', 'other'):
        r.setup('-C', '../display', 'remote', 'add', name, '../repo')
    r.setup('-C', '../display', 'config', '--add', 'remote.origin.fetch',
            'refs/heads/main:refs/heads/upstream')
    r.setup('-C', '../display', 'fetch', '--all', '-q')
    r.setup('branch', '-D', 'stale')
    yield step('-C', '../display', 'fetch', '--prune', '--multiple', '--all')


def prune_display(r):
    seed(r)
    r.setup('branch', 'stale')
    r.setup('init', '-q', '-b', 'client', '--object-format='+r.algo, '../display')
    r.setup('-C', '../display', 'remote', 'add', 'origin', '../repo')
    r.setup('-C', '../display', 'fetch', '-q', 'origin')
    r.setup('branch', '-D', 'stale')
    r.setup('commit', '-qm', 'next', '--allow-empty')
    yield step('-C', '../display', 'fetch', '--prune', 'origin')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    yield step('-C', '../display', 'fetch', 'origin')
    r.setup('branch', 'obsolete')
    r.setup('-C', '../display', 'fetch', '-q', 'origin')
    r.setup('branch', '-D', 'obsolete')
    yield step('-C', '../display', 'fetch', '--prune', 'origin')
    r.setup('-C', '../display', 'fsck', '--full', '--strict')


def prune_width(r):
    seed(r)
    r.setup('clone', '-q', '.', '../source')
    r.setup('remote', 'add', 'origin', '../source')
    r.setup('fetch', '-q', 'origin')
    stale = 'refs/remotes/origin/gone'
    r.setup('update-ref', stale, 'HEAD')
    r.setup('-C', '../source', 'branch', 'long-branch-name')
    yield step('-c', 'core.abbrev=10', 'fetch', '--prune', '--dry-run', 'origin')
    assert r.setup('rev-parse', stale) == r.setup('rev-parse', 'HEAD')
    yield step('-c', 'core.abbrev=4', 'fetch', '--prune', '--atomic', 'origin')
    assert not r.setup('for-each-ref', stale)
    r.setup('update-ref', stale, 'HEAD')
    yield step('-c', 'core.abbrev=false', 'fetch', '--prune', 'origin')
    assert not r.setup('for-each-ref', stale)


def prune_preview(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    r.setup('fetch', '-q', 'origin')
    name = 'refs/remotes/origin/stale'
    r.setup('update-ref', name, 'HEAD')
    yield step('fetch', '--atomic', '--prune', '--dry-run', '--porcelain', 'origin')
    assert r.setup('rev-parse', name) == r.setup('rev-parse', 'HEAD')
    yield step('fetch', '--atomic', '--prune', '--porcelain', 'origin')
    assert not r.setup('for-each-ref', name)


def prune_order(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '.')
    r.setup('fetch', '--no-tags', 'origin')
    r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
printf '%s\\n' "$1" >>hook-log
cat >>hook-log
cat .git/FETCH_HEAD >>hook-log
''').chmod(0o755)
    for opts in ([], ['--atomic']):
        r.setup('update-ref', 'refs/remotes/origin/gone', 'HEAD')
        yield step('fetch', '--porcelain', '--no-tags', '--prune', *opts, 'origin')


def mapped(r, ssh=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    if ssh:
        ssh_script(r)
    url = 'fixture:../source' if ssh else '../source'
    r.setup('remote', 'add', 'up', url)
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('-C', '../source', 'branch', 'nested/topic')
    r.setup('-C', '../source', 'branch', 'skip')
    r.setup('-C', '../source', 'tag', 'light')
    r.setup('-C', '../source', 'tag', '-am', 'release', 'v1')
    yield step('fetch', '--porcelain')
    yield step('fetch', '--tags', '--porcelain', '-v', 'up')
    r.setup('-C', '../source', '-c', 'maintenance.auto=false', '-c', 'gc.auto=0',
            'commit', '--allow-empty', '-qm', 'new')
    yield step('fetch', '--porcelain', 'up', 'main')
    # An overlapping Git writer may already have opened the append fd.
    import os
    head = r.root/'.git/FETCH_HEAD'
    with head.open('ab', buffering=0) as writer:
        yield step('fetch', '--append', '--porcelain', 'up', 'nested/topic')
        assert os.path.samestat(head.stat(), os.fstat(writer.fileno()))
        yield step('fetch', '--append', '--porcelain', '--atomic', 'up', 'main:other', 'nested/topic:topic')
        assert os.path.samestat(head.stat(), os.fstat(writer.fileno()))
    yield step('fetch', '--porcelain', url, 'refs/heads/*:refs/remotes/copy/*', '^refs/heads/skip')
    yield step('fetch', '--porcelain', '--atomic', url, 'nested/topic:other', 'main:extra')
    yield step('fetch', '--porcelain', url, 'nested/topic:other', 'main:extra')
    yield step('fetch', '--porcelain', '--force', url, 'nested/topic:other')
    r.setup('-C', '../source', 'tag', '-f', 'light')
    yield step('fetch', '--porcelain', '--tags', 'up')
    yield step('fetch', '--porcelain', '--force', '--tags', 'up')
    r.setup('-C', '../source', 'branch', '-D', 'skip')
    yield step('fetch', '--porcelain', '--prune', '--dry-run', 'up')
    yield step('fetch', '--porcelain', '--prune', '--atomic', 'up')
    r.setup('-C', '../source', 'branch', '-D', 'nested/topic')
    r.setup('config', 'remote.up.prune', 'true')
    yield step('fetch', '--porcelain', 'up')
    r.setup('fsck', '--full', '--strict')


def initial_obstruction(r, ignored=False):
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../src')
    for name in ('a', 'b'):
        r.write('../src/'+name, b'incoming\n')
    r.setup('-C', '../src', 'add', 'a', 'b')
    r.setup('-C', '../src', 'commit', '-qm', 'initial')
    r.setup('remote', 'add', 'origin', '../src')
    r.write('a', b'local\n')
    if ignored:
        r.write('.git/info/exclude', b'/a\n')
    yield step('pull', '-q', '--ff-only', '--no-stat', 'origin', 'main')
    assert (r.root/'a').read_bytes() == b'local\n' and not (r.root/'b').exists()
    assert not r.setup('for-each-ref', 'refs/heads') and not r.setup('ls-files')
    assert r.setup('rev-parse', 'origin/main') == r.setup('-C', '../src', 'rev-parse', 'HEAD')
    r.setup('fsck', '--full', '--strict')


def push_alternates(r):
    seed(r)
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('clone', '-q', '--bare', '--no-local', '--ref-format='+refs, '.', '../base')
    r.setup('-C', '../base', 'remote', 'remove', 'origin')
    r.setup('init', '-q', '--bare', '--ref-format='+refs, '--object-format='+r.algo, '../receiver')
    r.write('../receiver/objects/info/alternates', b'../../base/objects\n')
    r.setup('commit', '-qm', 'next', '--allow-empty')
    yield step('push', '--porcelain', '../receiver', 'main')
    r.setup('commit', '-qm', 'again', '--allow-empty')
    yield step('push', '--porcelain', '../receiver', 'main')
    r.setup('-C', '../receiver', 'fsck', '--full', '--strict')


def pull_partial(r):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('clone', '-q', '--no-local', '--template=', '--ref-format='+refs,
            '--filter=blob:none', '.', '../partial')
    r.setup('-C', '../partial', 'remote', 'set-url', 'origin', '../repo')
    r.write('a', b'partial fast-forward\n')
    r.setup('commit', '-qam', 'changed')
    yield step('-C', '../partial', 'pull')
    assert (r.cwd.parent / 'partial/a').read_bytes() == b'partial fast-forward\n'
    r.setup('-C', '../partial', 'fsck', '--full', '--strict')


def pull_current(r, dirty=False, options=()):
    seed(r)
    r.setup('checkout', '-qb', 'second')
    r.write('a', b'updated\n')
    r.setup('commit', '-qam', 'second')
    r.setup('checkout', '-q', 'main')
    if dirty:
        r.write('a', b'conflict\n')
    yield step('pull', *options, '.', 'second:main')
    assert r.setup('rev-parse', 'main') == r.setup('rev-parse', 'second')
    assert (r.root/'a').read_bytes() == (b'conflict\n' if dirty else b'updated\n')


def pull_multi(r):
    seed(r)
    r.setup('clone', '--bare', '-q', '.', '../parent')
    r.setup('-C', '../parent', 'remote', 'remove', 'origin')
    for name, dst in [('one', 'mirror'), ('two', 'origin')]:
        r.setup('config', 'remote.'+name+'.url', '../parent')
        r.setup('config', 'remote.'+name+'.fetch', 'refs/heads/main:refs/heads/'+dst)
    r.setup('config', 'branch.main.remote', 'two')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    yield step('pull', '--no-rebase', 'two')
    r.setup('commit', '-qm', 'ahead', '--allow-empty')
    r.setup('branch', '-f', 'origin')
    yield step('pull', '--no-rebase', '--all', '--force')
    assert len([line for line in (r.root/'.git/FETCH_HEAD').read_bytes().splitlines() if b'\t\t' in line]) == 1


def pull_missing(r):
    seed(r)
    r.setup('branch', 'other')
    r.setup('remote', 'add', 'up', '.')
    yield step('pull', '-q', 'up', 'refs/heads/absent/*:refs/remotes/up/*')
    yield step('pull', '-q', 'up')
    yield step('pull', '-q')
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'refs/heads/gone')
    yield step('pull', '-q')
    yield step('pull', '-q', '--rebase', '.', 'main', 'other')
    r.setup('checkout', '-q', '--detach')
    yield step('pull', '-q')


def pull_merge_shorthand(r):
    seed(r)
    old = r.setup('rev-parse', 'HEAD')
    r.setup('clone', '-q', '--no-local', '.', '../peer')
    r.setup('-C', '../peer', 'tag', 'topic')
    r.setup('-C', '../peer', 'checkout', '-qb', 'topic')
    r.write('../peer/a', b'branch tip\n')
    r.setup('-C', '../peer', 'commit', '-qam', 'next')
    r.setup('remote', 'add', 'up', '../peer')
    r.setup('config', 'branch.main.remote', 'up')
    r.setup('config', 'branch.main.merge', 'topic')
    yield step('pull', '--ff-only')
    assert r.setup('rev-parse', 'HEAD') == r.setup('-C', '../peer', 'rev-parse', 'HEAD')
    assert r.setup('rev-parse', 'ORIG_HEAD') == old
    assert (r.root/'a').read_bytes() == b'branch tip\n'


def pull_integrated_heads(r):
    seed(r)
    r.setup('tag', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    tip = r.setup('rev-parse', 'HEAD')
    yield step('pull', '--no-rebase', '.', 'main', 'base')
    assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'ORIG_HEAD') == tip


def pull_pending_after_fetch(r):
    seed(r)
    tip = r.setup('rev-parse', 'HEAD')
    r.setup('remote', 'add', 'up', '.')
    r.setup('config', 'remote.up.uploadpack', 'git rev-parse HEAD >.git/MERGE_HEAD; git upload-pack')
    yield step('pull', '--no-rebase', 'up', 'main')
    assert (r.root/'.git/MERGE_HEAD').read_bytes() == tip
    assert not (r.root/'.git/ORIG_HEAD').exists()


def pull_apply_replay(r, autostash=False, upstream=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.setup('remote', 'add', 'peer', '../source')
    for name in ('one', 'two'):
        r.write(name, name.encode()+b'\n')
        r.setup('add', name)
        r.setup('commit', '-qm', name)
    r.write('../source/new', b'incoming\n')
    r.setup('-C', '../source', 'add', 'new')
    r.setup('-C', '../source', 'commit', '-qm', 'incoming')
    if autostash:
        r.write('a', b'unsaved\n')
        r.setup('config', 'rebase.autoStash', 'true')
    args = ('--set-upstream',) if upstream else ()
    yield step('-c', 'rebase.backend=apply', 'pull', '--rebase', *args, 'peer', 'main')
    if upstream:
        assert r.setup('config', 'branch.main.remote') == b'peer\n'
        assert r.setup('config', '--get-all', 'branch.main.merge') == b'refs/heads/main\n'
        assert r.setup('rev-parse', '@{upstream}') == r.setup('rev-parse', 'peer/main')
    if autostash:
        assert (r.root/'a').read_bytes() == b'unsaved\n'
        assert not (r.root/'.git/rebase-apply').exists()
    assert r.setup('rev-parse', 'HEAD~2') == r.setup('rev-parse', 'peer/main')
    assert r.setup('log', '-2', '--format=%s') == b'two\none\n'
    r.setup('fsck', '--full', '--strict')


def pull_apply_forward(r):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    r.write('../source/new', b'incoming\n')
    r.setup('-C', '../source', 'add', 'new')
    r.setup('-C', '../source', 'commit', '-qm', 'incoming')
    yield step('-c', 'rebase.backend=apply', 'pull', '--rebase', '../source', 'main')
    assert r.setup('rev-parse', 'HEAD') == r.setup('-C', '../source', 'rev-parse', 'HEAD')
    assert b'Fast-forward' in r.setup('reflog', '-1')


def pull_rejected_options(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    r.setup('config', 'remote.up.uploadpack', './gate')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for option in ['--write-fetch-head', '--no-write-f', '--update-head-ok', '--prune-tags', '--atomic',
                   '--refetch', '--filter=blob:none', '--auto-gc', '--no-auto-maintenance', '--porc', '--pref',
                   '--stdi', '-qu', '-pP', '--pr', '--no-re', '--no-v', '--de', '--no-ff-only', '--no-refmap',
                   '--ff-only=x', '--no-tags=x', '-qrf', '-dry-run', '-ff-only']:
        yield step('pull', option, 'up', 'main')
        assert not (r.root/'called').exists() and receipt.read_bytes() == b'previous\n'
    for option in ['--server-option', '-o', '--strategy', '-X', '--depth']:
        yield step('pull', 'up', 'main', option)
        assert not (r.root/'called').exists() and receipt.read_bytes() == b'previous\n'


def pull_prefixes(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('branch', 'side')
    r.setup('checkout', '-q', 'side')
    r.setup('commit', '-qm', 'second', '--allow-empty')
    r.setup('checkout', '-q', 'main')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('pull', '--dry-r', '--ff-o', '--no-reb', '--rec=no', 'up', 'side')
    assert receipt.read_bytes() == b'previous\n' and not r.setup('for-each-ref', 'refs/remotes/up')
    yield step('pull', '--no-rec', '--ff-o', '--no-sum', '--no-aut', '--no-show-f', '--end-of-options', 'up', 'side')
    assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'side')
    assert r.setup('log', '-g', '-1', '--format=%gs').startswith(b'pull --no-rec --ff-o ')


def pull_values(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('branch', 'side')
    packets = yield from fetch_packets(r, 'pull', '--server-option', '--dry-run', '-qo--ff-only', 'up', 'side')
    assert fetch_server_values(packets) == [b'--dry-run', b'--ff-only']
    assert r.setup('rev-parse', 'up/side') == r.setup('rev-parse', 'HEAD')
    yield step('pull', '--strategy', 'ort', '--no-strategy', '-Xunused', '--no-strategy-o', '--strategy-o=ours',
               '--clea=strip', '--no-clea', '--no-allow-unrelated-histories', 'up', 'side')


def pull_forwarding(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.setup('branch', 'side')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    yield step('pull', '--jobs', '2', '--server-option=one', 'up', 'side')
    assert receipt.read_bytes() == b'previous\n'
    yield step('pull', '-qj', '2', 'up', 'side')
    assert r.setup('rev-parse', 'up/side') == r.setup('rev-parse', 'HEAD')
    yield step('pull', '--jobs=bad', '-j1', '--refmap=refs/heads/*:refs/remotes/extra/*', '--refmap=', 'up', 'main')
    assert not r.setup('for-each-ref', 'refs/remotes/extra', 'refs/remotes/up/main')


def pull_dry_reset(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('a', b'updated\n')
    r.setup('commit', '-qam', 'second')
    r.setup('checkout', '-q', 'main')
    yield step('pull', '--dry-run', '--no-dry-run', '-qf', '.', 'side')
    assert (r.root/'a').read_bytes() == b'updated\n'
    assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'side')


def pull_strict_options(r):
    seed(r)
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for arg in ['--ff-o', '--pr', '--no-rec', '--ser=one']:
        yield step('pull', arg, '.', 'main')
        assert receipt.read_bytes() == b'previous\n'
    yield step('pull', '--ff-only', '--no-recurse-submodules', '.', 'main')


def pull_completion(r):
    seed(r)
    yield step('pull', '--git-completion-helper')
    yield step('pull', '--git-completion-helper-all')


def pull_options(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    r.setup('checkout', '-q', 'main')
    yield step('pull', '--no-write-fetch-head', '.', 'side')
    yield step('pull', '--no-ff', '--no-edit', '--log=1', '--cleanup=strip', '--signoff', '.', 'side')
    yield step('log', '-1', '--format=%B')


def pull_nonlinear(r):
    seed(r)
    for branch in ('incoming', 'other', 'main'):
        r.setup('checkout', '-qB', branch, 'main')
        r.write(branch, b'change\n')
        r.setup('add', branch)
        r.setup('commit', '-qm', branch)
    r.setup('merge', '-q', '--no-edit', 'other')
    yield step('pull', '--rebase', '.', 'incoming')
    yield step('log', '--format=%s', 'incoming..')


def pull_config_guard(r):
    seed(r)
    r.setup('remote', 'add', 'up', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    r.setup('config', 'remote.up.uploadpack', './gate')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    for key in ['rebase.autoStash', 'pull.autoStash', 'submodule.recurse']:
        yield step('-c', key+'=bad', '-c', key+'=false', 'pull', '--no-autostash', '--no-rebase', 'up', 'main')
        yield step('-c', key+'=bad', 'pull', '--git-completion-helper')
        assert not (r.root/'called').exists() and receipt.read_bytes() == b'previous\n'
    yield step('-c', 'pull.autoStash=first', '-c', 'rebase.autoStash=second', 'pull', '--bad')


def pull_ff_guard(r):
    import os
    seed(r)
    # Keep the cached size independent of Git's racy-clean timestamp window.
    os.utime(r.root/'a', (1550000000,) * 2)
    r.setup('add', 'a')
    r.setup('remote', 'add', 'up', '.')
    r.write('gate', b'#!/bin/sh\ntouch called\nexit 1\n').chmod(0o755)
    r.setup('config', 'remote.up.uploadpack', './gate')
    receipt = r.write('.git/FETCH_HEAD', b'previous\n')
    os.utime(r.write('a', b'dirty\n'), (1550000010,) * 2)
    for args in [('--rebase', '--ff-only'), ('--ff-only', '--rebase', '--dry-run'), ('--rebase=m', '--ff-only')]:
        yield step('pull', *args, 'up', 'main')
        assert not (r.root/'called').exists() and receipt.read_bytes() == b'previous\n'
    r.setup('add', 'a')
    r.setup('config', 'branch.main.rebase', 'true')
    r.setup('config', 'pull.ff', 'only')
    r.setup('config', 'merge.autoStash', 'true')
    yield step('pull', 'up', 'main')
    r.write('a', b'more changes\n')
    yield step('pull', '--ff-only', 'up', 'main')
    assert not (r.root/'called').exists() and receipt.read_bytes() == b'previous\n'
    assert r.setup('show', ':a') == b'dirty\n' and (r.root/'a').read_bytes() == b'more changes\n'


def pull_ff_stash(r):
    import os
    seed(r)
    os.utime(r.root/'a', (1550000000,) * 2)
    r.setup('add', 'a')
    r.setup('checkout', '-qb', 'incoming')
    r.write('other', b'incoming\n')
    r.setup('add', 'other')
    r.setup('commit', '-qm', 'incoming')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'unsaved\n')
    r.setup('config', 'pull.rebase', 'true')
    r.setup('config', 'rebase.autoStash', 'true')
    r.setup('config', 'merge.autoStash', 'false')
    yield step('-c', 'pull.autoStash=false', 'pull', '--ff-only', '.', 'incoming')
    assert not (r.root/'.git/FETCH_HEAD').exists()
    yield step('pull', '--ff-only', '.', 'incoming')
    assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'incoming')
    assert (r.root/'a').read_bytes() == b'unsaved\n' and not (r.root/'.git/MERGE_AUTOSTASH').exists()


def pull_mode_reset(r):
    seed(r)
    r.setup('branch', 'other')
    yield step('pull', '--rebase=merges', '--no-rebase', '.', 'other')
    yield step('pull', '-rm', '--rebase=false', '.', 'other')
    yield step('-c', 'pull.rebase=merges', 'pull', '--ff-only', '.', 'other')
    yield step('pull', '--rebase=merges', '--ff-only', '.', 'other', 'main')
    yield step('pull', '--rebase=merges', '--dry-run', '.', 'main')


def pull_replay_strategy(r, args, result):
    seed(r)
    r.setup('checkout', '-qb', 'incoming')
    r.write('a', b'other\n')
    r.setup('commit', '-qam', 'incoming')
    r.setup('checkout', '-q', 'main')
    r.write('a', b'here\n')
    r.setup('commit', '-qam', 'mine')
    yield step('pull', '--rebase', *args, '.', 'incoming')
    replay = r.root/'.git/rebase-merge'
    if result == 'conflict':
        assert r.setup('ls-files', '-u') and (replay/'strategy').read_bytes() == b'ort\n'
        assert (replay/'strategy_opts').read_bytes() == b'"no-renames"\n'
        yield step('rebase', '--abort')
        assert r.setup('log', '-1', '--format=%s') == b'mine\n'
    else:
        assert (r.root/'a').read_bytes() == result and not replay.exists()
        tip = 'HEAD^' if result == b'here\n' else 'HEAD'
        assert r.setup('rev-parse', tip) == r.setup('rev-parse', 'incoming')
    r.setup('fsck', '--strict')


def pull_sparse_stat(r):
    seed(r)
    for name in ['in/local', 'in/upstream', 'out/skip']:
        r.write(name, b'base\n')
    r.setup('add', 'in', 'out')
    r.setup('commit', '-qm', 'base')
    r.setup('checkout', '-qb', 'incoming')
    r.write('in/upstream', b'incoming\n')
    r.setup('commit', '-qam', 'incoming')
    r.setup('checkout', '-q', 'main')
    r.write('in/local', b'local\n')
    r.setup('commit', '-qam', 'local')
    r.setup('sparse-checkout', 'set', '--sparse-index', 'in')
    yield step('pull', '--rebase', '--stat', '.', 'incoming')
    assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'incoming')
    assert not (r.root/'out').exists() and (r.root/'in/local').read_bytes() == b'local\n'


def pull_replay_summary(r, apply=False):
    seed(r)
    if apply:
        r.setup('config', 'rebase.backend', 'apply')
    r.setup('checkout', '-qb', 'incoming')
    r.setup('commit', '--allow-empty', '-qm', 'one')
    r.setup('checkout', '-q', 'main')
    yield step('pull', '--rebase', '--summary', '.', 'incoming')
    assert r.setup('rev-parse', 'HEAD') == r.setup('rev-parse', 'incoming')
    r.setup('commit', '--allow-empty', '-qm', 'two')
    r.setup('checkout', '-q', 'incoming')
    r.setup('commit', '--allow-empty', '-qm', 'three')
    r.setup('checkout', '-q', 'main')
    yield step('pull', '--rebase', '--compact-summary', '.', 'incoming')
    assert r.setup('log', '-1', '--format=%s') == b'two\n'
    assert r.setup('rev-parse', 'FETCH_HEAD') == r.setup('rev-parse', 'incoming')


def pull_rebase_verify(r):
    seed(r)
    r.setup('checkout', '-qb', 'side')
    r.write('side', b'side\n')
    r.setup('add', 'side')
    r.setup('commit', '-qm', 'side')
    r.setup('checkout', '-q', 'main')
    r.write('main', b'main\n')
    r.setup('add', 'main')
    r.setup('commit', '-qm', 'main')
    yield step('pull', '--rebase', '--verify-signatures', '.', 'side')
    assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'side')


def pull_verify_initial(r):
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../src')
    r.write('../src/tracked', b'unsigned\n')
    r.setup('-C', '../src', 'add', 'tracked')
    r.setup('-C', '../src', 'commit', '-qm', 'initial')
    yield step('pull', '--verify-signatures', '../src')
    assert not r.setup('for-each-ref', 'refs/heads')
    assert not r.setup('ls-files') and not (r.root/'tracked').exists()
    assert (r.root/'.git/FETCH_HEAD').read_bytes()


def pull_orphan_index(r):
    seed(r)
    r.setup('switch', '-q', '--orphan', 'empty')
    assert not r.setup('ls-files') and (r.root/'.git/index').exists()
    yield step('pull', '--rebase', '.', 'main')
    assert not (r.root/'.git/FETCH_HEAD').exists()


def pull_into_unborn(r):
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../src')
    r.write('../src/tracked', b'new content\n')
    r.setup('-C', '../src', 'add', 'tracked')
    r.setup('-C', '../src', 'commit', '-qm', 'initial')
    yield step('pull', '../src', 'main:main')
    assert (r.root/'tracked').read_bytes() == b'new content\n'
    r.setup('fsck', '--full', '--strict')


def custom_upload(r):
    seed(r)
    r.setup('remote', 'add', 'origin', '../missing')
    r.setup('config', 'remote.origin.uploadpack', 'echo used-custom >upload-log; echo used-custom >&2; false')
    yield step('fetch', 'origin', '--prefetch', '--prune', '--no-tags', '--no-write-fetch-head',
               '--recurse-submodules=no', '--quiet')
    assert (r.root/'upload-log').read_bytes() == b'used-custom\n'


def pull_changes(r, ssh=False, unborn=False):
    if unborn:
        r.setup('init', '-q', '-b', 'main', '--template=', '--object-format='+r.algo, '../source')
    else:
        seed(r)
        r.setup('clone', '-q', '--no-local', '.', '../source')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../source' if ssh else '../source')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.write('../source/new', b'new file\n')
    r.setup('-C', '../source', 'add', 'new')
    r.setup('-C', '../source', 'commit', '-qm', 'second')
    yield step('pull', '-q', '--ff-only', 'origin', 'main')
    yield step('pull', '-q')
    r.setup('config', 'pull.rebase', 'true')
    r.setup('-C', '../source', 'commit', '-qm', 'next', '--allow-empty')
    yield step('pull', '-q')
    r.setup('config', 'pull.ff', 'only')
    r.setup('config', 'branch.main.rebase', 'false')
    r.setup('commit', '--allow-empty', '-qm', 'local')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'remote')
    yield step('pull', '-q')
    yield step('pull', '-q', '--no-rebase', '--no-edit')
    r.setup('fsck', '--full', '--strict')


def pull_rewritten(r, ssh=False, explicit=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../source' if ssh else '../source')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.write('../source/obsolete', b'removed by upstream rewrite\n')
    r.setup('-C', '../source', 'add', 'obsolete')
    r.setup('-C', '../source', 'commit', '-qm', 'obsolete')
    r.setup('fetch', '-q', 'origin')
    r.setup('reset', '-q', '--hard', 'origin/main')
    r.write('local', b'keep this change\n')
    r.setup('add', 'local')
    r.setup('commit', '-qm', 'local')
    r.setup('-C', '../source', 'reset', '-q', '--hard', 'HEAD^')
    r.write('../source/new', b'replacement\n')
    r.setup('-C', '../source', 'add', 'new')
    r.setup('-C', '../source', 'commit', '-qm', 'replacement')
    if explicit:
        yield step('pull', '-qr', '--server-option', 'one', 'origin', 'main')
    else:
        yield step('pull', '-q', '--rebase', *(['origin', 'main'] if ssh else []))
    assert not (r.root/'obsolete').exists() and (r.root/'local').read_bytes() == b'keep this change\n'
    assert r.setup('rev-parse', 'HEAD^') == r.setup('rev-parse', 'origin/main')
    r.setup('fsck', '--full', '--strict')


def pull_dirty(r, ssh=False):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../source')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../source' if ssh else '../source')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.write('../source/remote', b'upstream\n')
    r.setup('-C', '../source', 'add', 'remote')
    r.setup('-C', '../source', 'commit', '-qm', 'upstream')
    r.write('a', b'local unstaged\n')
    hook = r.write('.git/hooks/reference-transaction', b'''#!/bin/sh
while read old new ref; do
    case "$1:$ref" in
        committed:ORIG_HEAD|committed:MERGE_AUTOSTASH)
            case "$new" in *[!0]*) echo "$ref" >>.git/pull-order ;; esac ;;
    esac
done
''')
    hook.chmod(0o755)
    yield step('pull', '--ff-only', '-q', '--autostash')
    assert (r.root/'.git/pull-order').read_bytes().splitlines()[:2] == [b'ORIG_HEAD', b'MERGE_AUTOSTASH']
    hook.unlink()
    assert (r.root/'a').read_bytes() == b'local unstaged\n'
    r.setup('commit', '-qam', 'local')
    r.write('../source/remote', b'next upstream\n')
    r.setup('-C', '../source', 'commit', '-qam', 'third')
    r.setup('config', 'pull.rebase', 'false')
    r.setup('config', 'branch.main.rebase', 'true')
    yield step('pull', '-q')
    r.setup('fsck', '--full', '--strict')


def plumbing(r, ssh=False):
    seed(r)
    r.setup('clone', '-q', '--bare', '--no-local', '.', '../peer')
    r.setup('-C', '../peer', 'config', '--remove-section', 'remote.origin')
    r.setup('-C', '../peer', 'config', 'gc.auto', '0')
    r.setup('-C', '../peer', 'config', 'maintenance.auto', 'false')
    if ssh:
        ssh_script(r)
    url = 'fixture:../peer' if ssh else '../peer'
    r.write('.git/hooks/pre-push', b'#!/bin/sh\nexit 1\n').chmod(0o755)
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('send-pack', '--helper-status', '--thin', url, 'main')
    yield step('send-pack', '--helper-status', '--stdin', url, data=b'main:refs/heads/topic\n')
    yield step('send-pack', '--helper-status', url, 'main')
    yield step('send-pack', '--helper-status', '--atomic', url, ':refs/heads/topic')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')
    r.setup('-C', '../peer', 'branch', 'side')
    for address in ('ssh://user@[::1]:22/~repo', 'host:repo', './host:repo', 'file://host/~repo', 'git://host/~repo'):
        yield step('fetch-pack', '--diag-url', address)
    yield step('fetch-pack', '--no-progress', url, 'refs/heads/main')
    yield step('fetch-pack', '--no-progress', '--stdin', url, data=b'refs/heads/side\nHEAD\n')
    yield step('fetch-pack', '--no-progress', '--all', url)
    yield step('fetch-pack', '--no-progress', url, 'missing')
    r.setup('fsck', '--full', '--strict')


def push_url_tracking(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--template=', '--object-format='+r.algo, '../fork')
    r.setup('remote', 'add', 'named', '../other')
    r.setup('remote', 'set-url', '--push', 'named', '../fork')
    r.setup('config', 'branch.main.pushRemote', '../fork')
    r.setup('config', 'push.default', 'current')
    yield step('push')
    assert r.setup('rev-parse', 'named/main') == r.setup('rev-parse', 'HEAD')
    r.setup('commit', '-qm', 'advance', '--allow-empty')
    r.setup('-C', '../fork', 'fetch', '-q', '../repo', 'main:main')
    yield step('push')
    assert r.setup('rev-parse', 'named/main') == r.setup('rev-parse', 'HEAD')
    r.setup('remote', 'add', 'duplicate', '../fork')
    r.setup('commit', '-qm', 'ambiguous', '--allow-empty')
    yield step('push')
    assert r.setup('rev-parse', 'named/main') == r.setup('rev-parse', 'HEAD^')


def push_unqualified(r):
    seed(r)
    r.setup('tag', '-am', 'annotated', 'annotated')
    r.setup('init', '-q', '--bare', '--template=', '--object-format='+r.algo, '../new-peer')
    r.setup('remote', 'add', 'origin', '../new-peer')
    for target in ('HEAD', 'annotated', 'HEAD^{tree}', 'HEAD:a'):
        oid = r.setup('rev-parse', target).strip().decode()
        yield step('push', 'origin', oid+':dst')
        yield step('-c', 'advice.pushUnqualifiedRefName=false', 'push', 'origin', oid+':dst')


def push_shallow(r):
    seed(r)
    r.setup('commit', '-qm', 'second', '--allow-empty')
    r.setup('clone', '-q', '--no-local', '--depth=1', '.', '../short')
    r.setup('init', '-q', '--bare', '../sink/.git')
    r.setup('-C', '../sink', 'config', 'receive.autogc', 'false')
    r.setup('-C', '../short', 'config', 'receive.autogc', 'false')
    yield step('-C', '../short', 'push', '--porcelain', '../sink', 'HEAD:refs/heads/topic')
    r.setup('-C', '../sink', 'config', 'receive.shallowUpdate', 'true')
    yield step('-C', '../short', 'push', '--porcelain', '../sink', 'HEAD:refs/heads/topic')
    r.setup('commit', '-qm', 'third', '--allow-empty')
    yield step('push', '--porcelain', '../short', 'HEAD:refs/heads/next')
    for peer in ('../short', '../sink'):
        r.setup('-C', peer, 'fsck', '--full', '--strict')


def push_fetch_first(r):
    seed(r)
    r.setup('clone', '-q', '--no-local', '.', '../peer')
    r.setup('-C', '../peer', 'commit', '-qm', 'incoming', '--allow-empty')
    r.setup('commit', '-qm', 'local', '--allow-empty')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >observed\n').chmod(0o755)
    yield step('push', '../peer', 'main')
    assert (r.root/'observed').read_bytes().split() == [
        b'refs/heads/main', r.setup('rev-parse', 'HEAD').strip(),
        b'refs/heads/main', r.setup('-C', '../peer', 'rev-parse', 'HEAD').strip()]
    yield step('-c', 'advice.pushFetchFirst=false', 'push', '../peer', 'main')


def merge_hook_action(r):
    seed(r)
    r.setup('switch', '-qc', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    r.setup('switch', '-q', 'main')
    r.write('.git/hooks/post-merge', b'#!/bin/sh\necho "$GIT_REFLOG_ACTION:$1" >observed\n').chmod(0o755)
    yield step('merge', '--ff-only', 'topic')
    assert (r.root/'observed').read_bytes() == b'merge topic:0\n'


def hook_registration(r, changes, expected, other):
    for name in 'abcd':
        r.setup('config', f'hook.{name}.command', f'echo {name} >>order')
        for event in ('pre-push', 'post-checkout'):
            r.setup('config', '--add', f'hook.{name}.event', event)
    options = []
    for name in changes:
        event = 'pre-push' if name.islower() else ''
        options.extend(['-c', f'hook.{name.lower()}.event={event}'])
    for event, names in [('pre-push', expected), ('post-checkout', other)]:
        yield step(*options, 'hook', 'list', '-z', '--show-scope', event)
        yield step(*options, 'hook', 'run', event)
        path = r.root/'order'
        assert path.read_text().splitlines() == list(names)
        path.unlink()


def hook_name_overlap(r, mode):
    event = 'quality'
    r.setup('config', 'hook.normal.event', event)
    r.setup('config', 'hook.normal.command', 'echo normal >>order')
    r.setup('config', 'hook.quality.enabled', 'false')
    if mode in ('same', 'other', 'reset'):
        r.setup('config', 'hook.quality.event', event if mode == 'same' else 'post-checkout')
    if mode in ('same', 'other', 'command'):
        r.setup('config', 'hook.quality.command', 'echo disabled >>order')
    if mode == 'reset':
        r.setup('config', '--add', 'hook.quality.event', '')
    if mode == 'parallel':
        r.setup('config', 'hook.quality.parallel', 'true')
    r.write('.git/hooks/quality', b'#!/bin/sh\necho file >>order\n').chmod(0o755)
    yield step('hook', 'list', '--allow-unknown-hook-name', '--show-scope', event)
    yield step('hook', 'run', '--allow-unknown-hook-name', event)
    if mode == 'reset':
        assert not (r.root/'order').exists()
    else:
        assert (r.root/'order').read_bytes() == b'normal\nfile\n'
    if mode == 'other':
        yield step('hook', 'list', 'post-checkout')
        yield step('hook', 'run', 'post-checkout')
        assert (r.root/'order').read_bytes() == b'normal\nfile\n'


def hook_custom_component(r, event):
    r.setup('config', 'core.hooksPath', 'custom')
    r.setup('config', 'hook.lint.command', 'echo configured >>order')
    r.setup('config', 'hook.lint.event', event)
    r.write('custom/'+event, b'#!/bin/sh\necho file >>order\n').chmod(0o755)
    yield step('hook', 'run', event)
    assert not (r.root/'order').exists()
    yield step('hook', 'list', '--allow-unknown-hook-name', '--show-scope', '-z', event)
    yield step('hook', 'run', '--allow-unknown-hook-name', event)
    assert (r.root/'order').read_bytes() == b'configured\nfile\n'
    yield step('-c', f'hook.{event}.enabled=false', 'hook', 'list', '--allow-unknown-hook-name', event)
    yield step('-c', f'hook.{event}.enabled=false', 'hook', 'run', '--allow-unknown-hook-name', event)
    assert (r.root/'order').read_bytes() == b'configured\nfile\n'


def hook_custom_bindings(r, event, mode):
    other = event+'-other'
    for name in ('first', 'second', 'last'):
        r.setup('config', 'hook.'+name+'.command', 'echo '+name+' >>order')
        for target in (event, other):
            r.setup('config', '--add', 'hook.'+name+'.event', target)
    r.setup('config', 'hook.second.enabled', 'false')
    r.setup('config', 'hook.last.command', 'echo replaced >>order')
    options = ['-c', 'hook.first.event='+event]
    expected = [b'replaced\nfirst\n', b'first\nreplaced\n']
    if mode == 'reset':
        options += ['-c', 'hook.last.event=', '-c', 'hook.second.enabled=true']
        expected = [b'first\nsecond\n', b'first\nsecond\n']
    elif mode == 'disabled':
        options += ['-c', 'hook.'+event+'.enabled=false']
        expected[0] = b''
    for target, commands in zip((event, other), expected):
        yield step(*options, 'hook', 'list', '--show-scope', '--allow-unknown-hook-name', '-z', target)
        yield step(*options, 'hook', 'run', '--allow-unknown-hook-name', target)
        path = r.root/'order'
        if commands:
            assert path.read_bytes() == commands
            path.unlink()
        else:
            assert not path.exists()


def hook_custom_input(r, event, parallel):
    r.setup('config', 'core.hooksPath', 'team')
    r.setup('config', 'hook.reader.event', event)
    r.setup('config', 'hook.reader.command', 'sh configured')
    r.setup('config', 'hook.reader.parallel', 'true')
    r.write('input', b'line one\nline two\n')
    for script, dest in [('configured', 'config-result'), ('team/'+event, 'file-result')]:
        r.write(script, ('#!/bin/sh\nprintf "<%s>\\\\n" "$@" >'+dest+'\ncat >>'+dest+'\n').encode()).chmod(0o755)
    yield step('hook', 'run', '--allow-unknown-hook-name', '--to-stdin=input', '-j2' if parallel else '-j1',
               '--end-of-options', event, '--', 'two words', '--flag')
    for dest in ('config-result', 'file-result'):
        assert (r.root/dest).read_bytes() == b'<two words>\n<--flag>\nline one\nline two\n'


def hook_custom_missing(r):
    event = 'review:local+quick'
    yield step('hook', 'list', '--allow-unknown-hook-name', event)
    yield step('hook', 'run', '--allow-unknown-hook-name', event)
    yield step('hook', 'run', '--allow-unknown-hook-name', '--ignore-missing', event)
    r.write('.git/hooks/'+event, b'#!/bin/sh\necho called >unexpected\n').chmod(0o644)
    yield step('hook', 'run', '--allow-unknown-hook-name', '--ignore-missing', event)
    yield step('hook', 'list', '--allow-unknown-hook-name', event)
    assert not (r.root/'unexpected').exists()


def hook_custom_veto(r, parallel):
    event = 'ci:unit@v2'
    for name, code in [('first', 2), ('second', 4)]:
        r.setup('config', 'hook.'+name+'.event', event)
        r.setup('config', 'hook.'+name+'.parallel', 'true')
        r.setup('config', 'hook.'+name+'.command', 'echo called >'+name+'; exit '+str(code))
    r.write('.git/hooks/'+event, b'#!/bin/sh\necho called >traditional\nexit 8\n').chmod(0o755)
    yield step('hook', 'run', '--allow-unknown-hook-name', '-j2' if parallel else '-j1', event)
    for name in ('first', 'second', 'traditional'):
        assert (r.root/name).read_bytes() == b'called\n'


def hook_custom_global(r):
    event = 'ci:global'
    path = r.write('../global', b'[hook "record"]\n  event = ci:global\n  command = sh observe\n')
    r.env['GIT_CONFIG_GLOBAL'] = str(path)
    r.cwd = r.base
    r.write('observe', b'#!/bin/sh\necho "$1" >seen\ncat >>seen\n')
    r.write('feed', b'payload\n')
    yield step('hook', 'list', '--allow-unknown-hook-name', '--show-scope', '-z', event)
    yield step('hook', 'run', '--allow-unknown-hook-name', '--to-stdin=feed', event, '--', 'argument')
    assert (r.base/'seen').read_bytes() == b'argument\npayload\n'
    r.cwd = r.root


def hook_unknown_bytes(r):
    for op in ('run', 'list'):
        yield step('hook', op, b'lint-\xff')
        yield step('hook', op, '--allow-unknown-hook-name', '--no-allow-unknown-hook-name', b'lint-\xff')


def hook_membership(r, operation, change):
    event = {'run': 'post-merge', 'push': 'pre-push', 'ref': 'reference-transaction',
             'commit': 'pre-commit'}[operation]
    if operation == 'push':
        upstream_peer(r)
    elif operation in ('commit', 'ref'):
        seed(r)
    directory = '.git/hooks'
    if change == 'path':
        directory = 'custom'
        (r.root/directory).mkdir()
        r.setup('config', 'core.hooksPath', directory)
    hook = directory+'/'+event
    traditional = b'#!/bin/sh\necho file "$@" >>seen\ncat >>file-input\n'
    r.write('next', traditional).chmod(0o755)
    remove = change in ('remove', 'revoke', 'veto-remove')
    if remove or change == 'enable':
        r.write(hook, traditional).chmod(0o644 if change == 'enable' else 0o755)
    action = {'enable': 'chmod +x', 'revoke': 'chmod -x', 'remove': 'rm -f',
              'veto-remove': 'rm -f'}.get(change, 'cp next')+' '+hook
    if operation == 'ref':
        action = 'if test "$1" = preparing; then '+action+'; fi'
    script = '#!/bin/sh\necho configured "$@" >>seen\ncat >>config-input\n'+action+' || exit 32\n'
    if change == 'veto-remove':
        script += 'exit 4\n'
    r.write('first', script.encode()).chmod(0o755)
    r.setup('config', 'hook.first.event', event)
    r.setup('config', 'hook.first.command', './first')
    if operation == 'run':
        r.write('input', b'payload\0data\n')
        yield step('hook', 'run', '--to-stdin=input', event, '--', 'arg')
        assert (r.root/'config-input').read_bytes() == b'payload\0data\n'
        if not remove:
            assert not (r.root/'file-input').exists()
            yield step('hook', 'run', '--to-stdin=input', event, '--', 'arg')
            assert (r.root/'file-input').read_bytes() == b'payload\0data\n'
    elif operation == 'push':
        yield step('push', '--porcelain', 'origin', 'main')
        tip = r.setup('rev-parse', 'main').strip()
        assert (r.root/'config-input').read_bytes() == (
            b'refs/heads/main '+tip+b' refs/heads/main '+b'0'*len(tip)+b'\n')
        assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)') == (b'' if remove else tip+b'\n')
    elif operation == 'ref':
        yield step('update-ref', 'refs/heads/check', 'HEAD')
        assert bool(r.setup('for-each-ref', 'refs/heads/check')) != remove
        phases = ['configured preparing', 'configured aborted'] if remove else [
            'configured preparing', 'configured prepared', 'file prepared', 'configured committed', 'file committed']
        assert (r.root/'seen').read_text().splitlines() == phases
        if not remove:
            assert (r.root/'file-input').read_bytes().splitlines() == (r.root/'config-input').read_bytes().splitlines()[1:]
    else:
        before = r.setup('rev-parse', 'HEAD')
        yield step('commit', '--allow-empty', '-qm', 'next')
        assert (r.setup('rev-parse', 'HEAD') == before) == remove
    if operation != 'ref':
        names = [line.split()[0] for line in (r.root/'seen').read_bytes().splitlines()]
        assert names == ([b'configured', b'configured', b'file'] if operation == 'run' and not remove else [b'configured'])


def hook_commit_launch(r, veto):
    seed(r)
    before = r.setup('rev-parse', 'HEAD')
    for name, command in [('first', 'echo first >>seen; exit '+str(veto)),
                          ('missing', './absent-command'), ('last', 'echo last >>seen')]:
        r.setup('config', f'hook.{name}.event', 'pre-commit')
        r.setup('config', f'hook.{name}.command', command)
    r.write('.git/hooks/pre-commit', b'#!/bin/sh\necho file >>seen\n').chmod(0o755)
    yield step('commit', '--allow-empty', '-qm', 'next')
    assert (r.root/'seen').read_bytes() == b'first\n'
    assert r.setup('rev-parse', 'HEAD') == before


def hook_value_push(r, key):
    upstream_peer(r)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho ran >seen\n').chmod(0o755)
    yield step('-c', key, 'push', '--porcelain', 'origin', 'main')
    assert not (r.root/'seen').exists()
    assert not r.setup('-C', '../peer', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')


def hook_value(r, key, source):
    args = []
    if source == 'cli':
        args = ['-c', key]
    else:
        _, name, field = key.split('.', 2)
        config = f'[hook "{name}"]\n {field}\n'.encode()
        if source == 'include':
            r.write('.git/extra', config)
            r.setup('config', 'include.path', 'extra')
        else:
            with (r.root/'.git/config').open('ab') as file:
                file.write(config)
            args = ['-c', key+'=2']
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho ran >seen\n').chmod(0o755)
    yield step(*args, 'hook', 'list', 'pre-push')
    yield step(*args, 'hook', 'run', 'pre-push')
    assert (r.root/'seen').exists() == (key in ('hook.jobs', 'hook.test.enabled', 'hook.test.parallel'))


def hook_push_order(r, veto):
    upstream_peer(r)
    for name in 'abcd':
        code = 3 if veto and name == 'b' else 0
        script = f'#!/bin/sh\ncat >input-{name}\necho {name} "$@" >>order\nexit {code}\n'
        r.write('run-'+name, script.encode()).chmod(0o755)
        pre_push_command(r, name, './run-'+name, parallel=False)
    yield step('-c', 'hook.a.event=pre-push', 'push', '--porcelain', 'origin', 'main')
    assert (r.root/'order').read_text().splitlines() == [f'{name} origin ../peer' for name in 'dbca']
    tip = r.setup('rev-parse', 'main').strip()
    for name in 'abcd':
        assert (r.root/('input-'+name)).read_bytes() == (
            b'refs/heads/main '+tip+b' refs/heads/main '+b'0'*len(tip)+b'\n')
    peer = r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)')
    assert peer == (b'' if veto else tip+b'\n')


def hook_parallel(r):
    # The first command cannot finish until the third replaces the second.
    r.write('gate', b'''#!/bin/sh
printf '%s\\n' "$1" >first
cat >>first
echo beginning
i=0
while ! test -f released && test "$i" -lt 200; do
    sleep 0.02
    i=$((i+1))
done
test -f released || exit 64
echo end >&2
exit 2
''').chmod(0o755)
    r.write('.git/hooks/pre-push', b'''#!/bin/sh
cat >last
touch released
exit 4
''').chmod(0o755)
    for name, command in [('hold', './gate'), ('next', 'echo middle >&2; cat >second; exit 8')]:
        r.setup('config', f'hook.{name}.event', 'pre-push')
        r.setup('config', f'hook.{name}.command', command)
    data = b'one\0two\n'
    r.write('feed', data)
    yield step('hook', 'run', '-j2', '--to-stdin=feed', 'pre-push', '--', 'two words')
    assert (r.root / 'first').read_bytes() == b'two words\n' + data
    for path in ('second', 'last'):
        assert (r.root / path).read_bytes() == data


def hook_config_jobs(r):
    r.setup('config', 'hook.jobs', '1')
    r.setup('config', 'hook.pre-push.jobs', '2')
    r.setup('config', 'hook.detect.event', 'pre-push')
    r.setup('config', 'hook.detect.command', './detect')
    r.setup('config', 'hook.detect.parallel', 'true')
    r.write('detect', b'#!/bin/sh\necho first >>order\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho last >>order\n').chmod(0o755)
    yield step('hook', 'run', '--jobs', '1', 'pre-push')
    assert (r.root / 'order').read_bytes() == b'first\nlast\n'
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch ready\n').chmod(0o755)
    r.write('detect', b'''#!/bin/sh
i=0
while ! test -f ready && test "$i" -lt 200; do
    sleep 0.02
    i=$((i+1))
done
test -f ready && touch concurrent
''').chmod(0o755)
    yield step('hook', 'run', '-j0', 'pre-push')
    assert (r.root / 'concurrent').exists()


def hook_arguments(r):
    r.write('.git/hooks/pre-push', b'''#!/bin/sh
for arg do printf '<%s>' "$arg"; done >>seen
printf '\\n' >>seen
''').chmod(0o755)
    yield step('hook', 'run', '--end-of-options', 'pre-push', '--', '--jobs=0', '-h', '', 'two words')
    yield step('hook', 'run', 'pre-push', '--', '--end-of-options', '--', '--to-stdin=absent')
    yield step('hook', 'run', 'pre-push', '--end-of-options', '--', 'value')
    yield step('hook', 'run', 'pre-push', '--end-of-options')
    yield step('hook', 'run', 'pre-push', '--end-of-options', '--jobs=2')
    yield step('hook', 'run', '--', 'pre-push')
    yield step('hook', 'run', 'pre-push', 'extra', '--', 'tail')
    assert (r.root/'seen').read_bytes() == (b'<--jobs=0><-h><><two words>\n'
                                           b'<--end-of-options><--><--to-stdin=absent>\n<value>\n\n')


def hook_option_inputs(r):
    r.write('data=one', b'first\0line\n')
    r.write('--', b'second\n')
    r.write('--end-of-options', b'third\n')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho start >>seen\ncat >>seen\n').chmod(0o755)
    yield step('hook', 'run', '--to=data=one', 'pre-push', '--j=1')
    yield step('hook', 'run', 'pre-push', '--t', '--', '--jobs', '1')
    yield step('hook', 'run', '--jo', '1', '--to-stdin', '--end-of-options', 'pre-push')
    yield step('hook', 'run', '--to=absent', '--no-t', '--jobs=-2', '--no-j', 'pre-push')
    assert (r.root/'seen').read_bytes() == b'start\nfirst\0line\nstart\nsecond\nstart\nthird\nstart\n'


def hook_list_options(r):
    r.setup('config', 'hook.one.event', 'pre-push')
    r.setup('config', 'hook.one.command', 'touch called')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch called\n').chmod(0o755)
    for args in [('--', 'pre-push'), ('--end-of-options', 'pre-push'), ('-zz', '--s', 'pre-push'),
                 ('pre-push', '--show', '--no-s', '-z'), ('--s', 'pre-push', '--end-of-options'),
                 ('pre-push', '--', '-z'), ('--', '-'), ('--n', 'pre-push'), ('--show=1', 'pre-push')]:
        yield step('hook', 'list', *args)
    assert not (r.root/'called').exists()


def hook_option_policy(r):
    r.write('.git/hooks/custom', b'#!/bin/sh\necho custom >>seen\n').chmod(0o755)
    yield step('hook', 'run', '--i', 'pre-push')
    yield step('hook', 'run', '--ignore-missing', '--no-ign', 'pre-push')
    yield step('hook', 'list', '--a', 'custom')
    yield step('hook', 'run', '--allow', '--no-a', 'custom')
    assert not (r.root/'seen').exists()
    yield step('hook', 'run', 'custom', '--a')
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = '1'
    for option in ('--a', '--j=1', '--n', '--no-i'):
        yield step('hook', 'run', '--allow-unknown-hook-name', option, 'custom')
    yield step('hook', 'list', '--s', 'pre-push')
    yield step('hook', 'run', '--allow-unknown-hook-name', 'custom', '--', '--j')
    assert (r.root/'seen').read_bytes() == b'custom\ncustom\n'


def hook_bad_options(r):
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch called\n').chmod(0o755)
    for args in [(), ('unknown',), ('--', 'run', 'pre-push'), ('--end-of-options', 'run', 'pre-push'),
                 ('list',), ('list', '-x', 'pre-push'), ('run',), ('run', '--'), ('run', '-'),
                 ('run', '--jobs=-2', 'pre-push', 'extra')]:
        yield step('hook', *args)
    for option in ('--no', '--no-', '--no-j=1', '--no-to-stdin=', '--i=false', '--allow=yes',
                   '--jo=bad', '--jo', '--t', '-x', '--end', '--h', '--git-completion-helper'):
        yield step('hook', 'run', 'pre-push', option)
    assert not (r.root/'called').exists()


def hook_usage(r):
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch called\n').chmod(0o755)
    for sub in [(), ('run',), ('list',)]:
        for option in ('--git-completion-helper', '--git-completion-helper-all'):
            yield step('hook', *sub, option)
    for sub in ('run', 'list'):
        for option in ('-h', '--help', '--help-all'):
            yield step('hook', sub, 'pre-push', option)
    yield step('hook', 'list', '-zh')
    yield step('hook', 'run', '--jobs=-3', '-h')
    assert not (r.root/'called').exists()


def hook_standalone_jobs(r, settings, options=(), *, runs=False, event='pre-push', mode='normal'):
    r.cwd = r.base
    if mode != 'missing':
        config = f'[hook "record"]\n event = {event}\n command = cat >seen\n parallel = true\n'
        if mode == 'file':
            config += '[hook]\n jobs = invalid\n'
        r.env['GIT_CONFIG_GLOBAL'] = str(r.write('global', config.encode()))
    r.write('feed', b'payload\0line\n')
    args = []
    for setting in settings:
        args.extend(['-c', setting])
    args.extend(['hook', 'run', '--to-stdin=feed', *options, event])
    yield step(*args)
    if runs:
        assert (r.base/'seen').read_bytes() == b'payload\0line\n'
    else:
        assert not (r.base/'seen').exists()
    r.cwd = r.root


def hook_reopen_input(r, replace):
    r.write('input', b'original\n')
    r.write('next', b'replacement\n')
    edit = 'mv next input' if replace else 'rm input'
    r.setup('config', 'hook.first.event', 'pre-push')
    r.setup('config', 'hook.first.command', 'cat >first && '+edit)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >second\n').chmod(0o755)
    yield step('hook', 'run', '-j1', '--to-stdin=input', 'pre-push')
    assert (r.root/'first').read_bytes() == b'original\n'
    if replace:
        assert (r.root/'second').read_bytes() == b'replacement\n'
    else:
        assert not (r.root/'second').exists()


def hook_input_path(r, case):
    if case.startswith('outside'):
        r.cwd = r.base
    root = r.cwd
    r.write('part', b'payload\0line\n')
    prefix = []
    if case == 'nested':
        r.write('sub/part/input', b'wrong input\n')
        prefix = ['-C', 'sub']
    path = 'part/input'
    if case.endswith('loop'):
        path = 'loop'
        (root/path).symlink_to(path)
    elif case == 'long':
        path = 'x'*275
    elif case == 'slash':
        path = 'part/'
    elif case == 'relative':
        path = './part//input'
    elif case == 'quoted':
        path = "part/a 'file'"
    elif case == 'reopen':
        r.write('feed/input', b'first payload\n')
        path = 'feed/input'
        prefix.extend(['-c', 'hook.first.event=pre-push', '-c',
                       'hook.first.command=cat >first && rm feed/input && rmdir feed && touch feed'])
    if case == 'traditional':
        r.write('.git/hooks/pre-push', b'#!/bin/sh\necho launched >seen\n').chmod(0o755)
    elif case not in ('missing', 'ignore'):
        prefix.extend(['-c', 'hook.reader.event=pre-push', '-c', 'hook.reader.parallel=true',
                       '-c', 'hook.reader.command=echo launched >seen; cat >>seen'])
    if case == 'disabled':
        prefix.extend(['-c', 'hook.reader.enabled=false'])
    flags = ['-j2' if case.startswith('parallel') or case == 'outside-loop' else '-j1']
    flags.extend(['--to-stdin', path] if case == 'separate' else ['--to-stdin='+path])
    if case == 'ignore':
        flags.append('--ignore-missing')
    if case in ('reset', 'replace'):
        flags.append('--no-to-stdin' if case == 'reset' else '--to-stdin=part')
    yield step(*prefix, 'hook', 'run', *flags, 'pre-push')
    if case == 'reopen':
        assert (root/'first').read_bytes() == b'first payload\n' and (root/'feed').is_file()
    if case in ('reset', 'replace'):
        assert (root/'seen').read_bytes() == b'launched\n'+(b'payload\0line\n' if case == 'replace' else b'')
    else:
        assert not (root/'seen').exists()
    r.cwd = r.root


def hook_ignored_path(r, case):
    directory = {'dot': './team', 'slashes': './//team/', 'trailing': 'team//',
                 'newline': 'team\nhooks', 'blank': 'team\n\nhooks'}.get(case, 'team')
    r.write(directory+'/pre-push', b'#!/bin/sh\ntouch seen\n').chmod(0o644)
    if case in ('quiet', 'off', 'enabled'):
        r.env['GIT_ADVICE'] = {'quiet': '0', 'off': 'off', 'enabled': 'yes'}[case]
    prefix = ['-c', 'core.hooksPath='+directory]
    if case in ('enabled', 'run-disabled'):
        prefix.extend(['-c', 'advice.ignoredHook=false'])
    if case in ('invalid', 'absent'):
        r.env['GIT_ADVICE'] = 'bad'
        prefix.extend(['-c', 'hook.reader.event=pre-push', '-c', 'hook.reader.command=touch seen'])
        if case == 'absent':
            (r.root/directory/'pre-push').unlink()
    if case in ('quiet', 'newline', 'run-disabled'):
        yield step(*prefix, 'hook', 'run', '--ignore-missing', 'pre-push')
    else:
        yield step(*prefix, 'hook', 'list', 'pre-push')
    assert not (r.root/'seen').exists()


def hook_empty_input(r, case):
    outside = case.startswith('outside')
    if outside:
        r.cwd = r.base
    root = r.cwd
    flags = ['--to-stdin=']
    prefix = []
    if case == 'nested':
        r.write('nested/input', b'unused')
        prefix = ['-C', 'nested']
    if case == 'traditional':
        r.write('.git/hooks/pre-push', b'#!/bin/sh\necho traditional >>seen\n').chmod(0o755)
    elif case not in ('missing', 'ignore', 'outside-missing'):
        for name in ('first', 'second') if case in ('parallel', 'outside-parallel') else ('first',):
            prefix.extend(['-c', f'hook.{name}.event=pre-push', '-c', f'hook.{name}.parallel=true',
                           '-c', f'hook.{name}.command=echo {name} >>seen; cat >>seen'])
        if case == 'disabled':
            prefix.extend(['-c', 'hook.first.enabled=false'])
        if case == 'event-disabled':
            prefix.extend(['-c', 'hook.pre-push.enabled=false'])
    if case in ('parallel', 'outside-parallel'):
        flags.append('-j2')
    if case == 'ignore':
        flags.append('--ignore-missing')
    if case in ('not-found', 'outside-not-found'):
        flags = ['--to-stdin=missing file', '-j2']
    if case == 'separate':
        flags = ['--to-stdin', '']
    if case == 'abbreviated':
        flags = ['--t=']
    if case in ('reset', 'outside-reset'):
        flags.append('--no-to-stdin')
    if case in ('replace', 'outside-replace', 'last-empty'):
        r.write('input', b'payload\0line\n')
        flags.insert(0 if case == 'last-empty' else 1, '--to-stdin=input')
    yield step(*prefix, 'hook', 'run', *flags, 'pre-push')
    if case in ('reset', 'outside-reset'):
        assert (root/'seen').read_bytes() == b'first\n'
    elif case in ('replace', 'outside-replace'):
        assert (root/'seen').read_bytes() == b'first\npayload\0line\n'
    else:
        assert not (root/'seen').exists()
    r.cwd = r.root


def hook_standalone_scopes(r, source):
    r.cwd = r.base
    r.env['GIT_CONFIG_GLOBAL'] = str(r.write('global', b'[hook "base"]\n event = pre-push\n command = echo base >>seen\n'))
    changes = ['hook.extra.event=pre-push', 'hook.extra.command=echo extra >>seen', 'hook.base.enabled=false']
    args = []
    if source == 'cli':
        for option in changes:
            args.extend(['-c', option])
    else:
        r.env['GIT_CONFIG_COUNT'] = str(len(changes))
        for i, option in enumerate(changes):
            key, value = option.split('=', 1)
            r.env[f'GIT_CONFIG_KEY_{i}'] = key
            r.env[f'GIT_CONFIG_VALUE_{i}'] = value
    yield step(*args, 'hook', 'list', '--show-scope', '-z', 'pre-push')
    assert not (r.base/'seen').exists()
    yield step(*args, 'hook', 'run', 'pre-push')
    assert (r.base/'seen').read_bytes() == b'extra\n'
    r.cwd = r.root
    yield step(*args, 'hook', 'list', '--show-scope', '-z', 'pre-push')
    yield step(*args, 'hook', 'run', 'pre-push')
    assert (r.root/'seen').read_bytes() == b'extra\n'


def hook_standalone_list(r):
    r.cwd = r.base
    yield step('-c', 'hook.one.event=pre-push', 'hook', 'list', 'pre-push')
    yield step('-c', 'hook.jobs=bad', '-c', 'hook.one.event=pre-push', '-c', 'hook.one.command=touch seen',
               'hook', 'list', '--show-scope', 'pre-push')
    assert not (r.base/'seen').exists()
    r.cwd = r.root


def hook_cli_spelling(r, command):
    r.write('.git/hooks/pre-push', b'#!/bin/sh\nprintf "%s\\n" "$@" >seen\n').chmod(0o755)
    if command == 'top':
        for word in ('-help', '-hh', '-no-run', '-no-list'):
            yield step('hook', word)
    elif command == 'list':
        for word in ('-show', '-show-scope', '-allow', '-no-show', '-zh', '-zz'):
            yield step('hook', 'list', 'pre-push', word)
    elif command == 'jobs':
        for word in ('-j4g', '--jobs=-3G', '--j=0x80000000', '-j-2147483649', '-jobs', '-j', '--jobs='):
            yield step('hook', 'run', 'pre-push', word)
    else:
        for word in ('-ignore', '-ignore-missing', '-allow', '-no-ignore', '-to-stdin', '-no-jobs'):
            yield step('hook', 'run', 'pre-push', word)
    assert not (r.root/'seen').exists()
    yield step('hook', 'run', 'pre-push', '--', '-ignore', '-no-jobs', '-j4g')
    assert (r.root/'seen').read_bytes() == b'-ignore\n-no-jobs\n-j4g\n'


def hook_job_options(r):
    r.setup('config', 'hook.check.event', 'pre-push')
    r.setup('config', 'hook.check.command', 'echo ran >>seen')
    r.setup('config', 'hook.check.parallel', 'true')
    for option in ('-j-2', '--jobs=bad', '--jobs=', '--jobs=2147483648'):
        yield step('hook', 'run', option, 'pre-push')
        assert not (r.root / 'seen').exists()
    yield step('-c', 'hook.check.parallel=invalid', 'hook', 'list', 'pre-push')
    for options in (('-j-1',), ('--jobs=2', '--no-jobs'), ('-j', '2'), ('--jobs=+2',)):
        yield step('hook', 'run', *options, 'pre-push')
    assert (r.root / 'seen').read_bytes() == b'ran\n' * 4


def hook_exec_failure(r):
    for name, command in [('started', 'echo ran >>started; exit 4'),
                          ('broken', './missing-hook'), ('late', 'touch unwanted')]:
        r.setup('config', f'hook.{name}.event', 'pre-push')
        r.setup('config', f'hook.{name}.command', command)
        r.setup('config', f'hook.{name}.parallel', 'true')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch unwanted\n').chmod(0o755)
    for jobs in ('-j1', '-j2'):
        yield step('hook', 'run', jobs, 'pre-push')
        assert not (r.root / 'unwanted').exists()
    assert (r.root / 'started').read_bytes() == b'ran\nran\n'


def hook_subdir_input(r):
    r.write('input', b'root\0data')
    r.write('nested/input', b'nested')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >>observed\n').chmod(0o755)
    for jobs in ('-j1', '-j2'):
        yield step('-C', 'nested', 'hook', 'run', jobs, '--to-stdin=input', 'pre-push')
    assert (r.root / 'observed').read_bytes() == b'root\0data' * 2


def hook_parallel_disabled(r):
    r.setup('config', 'hook.jobs', '2')
    r.setup('config', 'hook.skip.event', 'pre-push')
    r.setup('config', 'hook.skip.command', 'touch unwanted')
    r.setup('config', 'hook.skip.enabled', 'false')
    yield step('hook', 'run', '--jobs=2', 'pre-push')
    yield step('hook', 'run', '-j2', 'post-merge')
    yield step('hook', 'run', '-j2', '--ignore-missing', 'post-merge')
    assert not (r.root / 'unwanted').exists()


def ignored_hook(r):
    seed(r)
    r.write('.git/hooks/reference-transaction', b'#!/bin/sh\nexit 1\n').chmod(0o644)
    yield step('update-ref', 'refs/heads/topic', 'HEAD')
    yield step('-c', 'advice.ignoredHook=false', 'update-ref', 'refs/heads/other', 'HEAD')


def bare_peer(r, path='../peer'):
    r.setup('init', '-q', '--bare', '--object-format=' + r.algo, path)
    r.setup('push', '-q', path, 'main')


def bare_transfer(r):
    seed(r)
    path = '../peer/.git'
    bare_peer(r, path)
    yield step('-C', path, '--bare', 'update-server-info')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    yield step('-C', path, '--bare', 'fetch', '../../repo', 'main:refs/heads/new')
    assert r.setup('-C', path, 'rev-parse', 'new') == r.setup('rev-parse', 'HEAD')


def alternate_command(r):
    seed(r)
    r.setup('clone', '-q', '--shared', '.', '../copy')
    r.write('../copy/enumerate', b'#!/bin/sh\ngit --git-dir="$1" rev-parse HEAD\n').chmod(0o755)
    r.setup('-C', '../copy', 'config', 'core.alternateRefsCommand', './enumerate')
    yield step('-C', '../copy', 'rev-list', '--alternate-refs')


def inherited_clone(r):
    seed(r)
    r.setup('clone', '-q', '.', '../source')
    r.setup('-C', '../source', 'commit', '--allow-empty', '-qm', 'source only')
    tip = r.setup('-C', '../source', 'rev-parse', 'HEAD')
    assert tip != r.setup('rev-parse', 'HEAD')
    admin = r.root/'.git/modules/child'
    admin.parent.mkdir()
    r.env['GIT_TEMPLATE_DIR'] = str(r.write('../templates/description', b'child\n').parent)
    r.env['GIT_DIR'] = '.git'
    yield step('clone', '--no-checkout', '--separate-git-dir', str(admin), '--',
               str(r.base/'source'), str(r.base/'child'))
    del r.env['GIT_DIR']
    assert r.setup('-C', '../child', 'rev-parse', 'HEAD') == tip
    assert (r.base/'child/.git').read_text().strip() == 'gitdir: ' + str(admin)
    r.setup('-C', '../child', 'fsck', '--full', '--strict')


def helper_clone(r):
    seed(r)
    r.env['GIT_DIR'] = '.git'
    yield step('clone', '--no-checkout', '--separate-git-dir', str(r.base/'admin'), '--', '../missing', str(r.base/'child'))
    del r.env['GIT_DIR']
    assert not (r.base/'admin').exists() and not (r.base/'child').exists()


def push_mismatch(r):
    seed(r)
    bare_peer(r)
    r.setup('remote', 'add', 'origin', '../peer')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/old')
    yield step('-c', 'push.default=simple', 'push')
    r.setup('config', '--add', 'branch.main.merge', 'refs/heads/main')
    yield step('-c', 'push.default=upstream', 'push')
    r.setup('switch', '-q', '--detach')
    yield step('push', 'origin')


def push_signal(r):
    seed(r)
    bare_peer(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    for action in (b'kill -TERM $$', b'exit 143'):
        r.write('.git/hooks/pre-push', b'#!/bin/sh\n'+action+b'\n').chmod(0o755)
        yield step('push', '../peer', 'main')
        assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')


def push_colour(r):
    seed(r)
    bare_peer(r)
    r.setup('remote', 'add', 'origin', '../peer')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('push', '-q', 'origin', 'main')
    r.setup('reset', '--hard', '-q', 'HEAD^')
    for args in (('origin', 'main'), ('origin', 'HEAD:a:dst'), ('origin/main',)):
        yield step('-c', 'color.advice=always', '-c', 'color.advice.hint=bold blue',
                   '-c', 'color.transport=always', '-c', 'color.push=always', 'push', *args)
    r.env['GIT_ADVICE'] = '0'
    yield step('push', 'origin', 'main')
    yield step('push', 'origin', 'HEAD:a:dst')


def push_relative_peers(r):
    seed(r)
    bare_peer(r)
    bare_peer(r, 'peer')
    r.setup('remote', 'add', 'origin', '../peer')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    (r.root/'dir').mkdir()


def push_from_subdir(r):
    push_relative_peers(r)
    r.setup('config', 'push.negotiate', 'true')
    yield step('-C', 'dir', 'push', 'origin', 'main')
    tip = r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == tip
    assert r.setup('rev-parse', 'origin/main') == tip
    assert r.setup('-C', 'peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')


def send_from_subdir(r):
    push_relative_peers(r)
    yield step('-C', 'dir', 'send-pack', '../peer', 'main')
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', 'peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')


def ssh_push_peer(r):
    import os
    seed(r)
    bare_peer(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('config', 'gpg.format', 'ssh')
    r.setup('config', 'gpg.ssh.program', './decline')
    r.setup('config', 'gpg.ssh.defaultKeyCommand', "'./pick key' 'two words' '$HOME'")
    r.setup('-C', '../peer', 'config', 'receive.certNonceSeed', 'fixture')
    r.env['PATH'] = str(r.root/'bin') + os.pathsep + r.env['PATH']
    r.write('pick key', b'''#!/bin/sh
set -e
test "$#" = 2 && test "$1" = 'two words' && test "$2" = '$HOME' || exit 1
if read input; then exit 1; fi
echo select >>calls
cat choices
''').chmod(0o755)
    r.write('bin/ssh-keygen', b'''#!/bin/sh
set -e
test "$*" = '-lf -'
test "$(cat)" = 'ssh-ed25519 first'
echo fingerprint >>calls
echo '256 SHA256:fixture comment'
''').chmod(0o755)
    # Stop before publication, but only after checking what the signer received.
    r.write('decline', b'''#!/bin/sh
set -e
test "$1 $2 $3 $4 $5" = '-Y sign -n git -f'
test "$7" = -U
test "$(cat "$6")" = 'ssh-ed25519 first'
grep '^pusher SHA256:fixture ' "$8" >/dev/null
grep '^nonce ' "$8" >/dev/null
grep ' refs/heads/main$' "$8" >/dev/null
echo sign >>calls
exit 1
''').chmod(0o755)
    r.write('choices', b'key::ssh-ed25519 first\nssh-ed25519 second\n')


def push_ssh_selector(r):
    ssh_push_peer(r)
    yield step('push', '--signed', '../peer', 'main')
    assert (r.root/'calls').read_bytes() == b'select\nfingerprint\nselect\nsign\n'
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')


def send_ssh_selector(r):
    ssh_push_peer(r)
    r.write('choices', b'ssh-ed25519 first')
    yield step('send-pack', '--signed=if-asked', '../peer', 'main')
    assert (r.root/'calls').read_bytes() == b'select\nfingerprint\nselect\nsign\n'
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')


def push_ssh_precedence(r):
    ssh_push_peer(r)
    yield step('push', '--dry-run', '--signed', '../peer', 'main')
    assert not (r.root/'calls').exists()
    yield step('-c', 'user.signingKey=key::ssh-ed25519 first', 'push', '--signed', '../peer', 'main')
    assert (r.root/'calls').read_bytes() == b'fingerprint\nsign\n'
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')


def push_ssh_malformed(r):
    ssh_push_peer(r)
    r.setup('config', 'gpg.ssh.defaultKeyCommand', "'./pick key' 'unfinished")
    yield step('push', '--signed', '../peer', 'main')
    assert not (r.root/'calls').exists()
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')


def push_ssh_optional(r):
    ssh_push_peer(r)
    r.setup('-C', '../peer', 'config', '--unset', 'receive.certNonceSeed')
    yield step('push', '--signed=if-asked', '../peer', 'main')
    assert not (r.root/'calls').exists()
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_ssh_veto(r):
    ssh_push_peer(r)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\nexit 1\n').chmod(0o755)
    yield step('-c', 'push.gpgSign=true', 'push', '../peer', 'main')
    assert not (r.root/'calls').exists()
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')


def push_signing(r):
    seed(r)
    bare_peer(r)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    yield step('push', '--signed', '../peer', 'main')
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')
    yield step('push', '--signed=if-asked', '--dry-run', '../peer', 'main')
    yield step('-c', 'push.gpgSign=true', 'push', '--no-signed', '--dry-run', '../peer', 'main')


def missing_parent(r):
    seed(r)
    parent = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit', '--allow-empty', '-qm', 'child')
    (r.root/'.git/objects'/parent[:2]/parent[2:]).unlink()
    child = r.setup('rev-parse', 'HEAD')
    yield step('rev-list', '--objects', '--quiet', '--stdin', '--connectivity-check=full', data=child)
    yield step('rev-list', '--objects', '--quiet', '--stdin', data=child)


def push_rejection_advice(r):
    seed(r)
    r.setup('tag', 'existing')
    bare_peer(r)
    r.setup('push', '-q', '../peer', 'tag', 'existing')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('tag', '-f', 'existing')
    yield step('push', '../peer', 'tag', 'existing')
    yield step('-c', 'advice.pushAlreadyExists=false', 'push', '../peer', 'tag', 'existing')


def push_default_errors(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    for remote in ('origin', 'other'):
        r.setup('remote', 'add', remote, '../peer')
        r.setup('config', 'remote.'+remote+'.receivepack', 'touch contacted; git-receive-pack')
    for mode in ('nothing', 'simple', 'upstream'):
        yield step('-c', 'push.default='+mode, 'push', 'origin')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    yield step('-c', 'branch.main.pushRemote=other', '-c', 'push.default=upstream', 'push')
    assert not (r.root/'contacted').exists()


def push_snapshot(r):
    seed(r)
    selected = r.setup('rev-parse', 'HEAD')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    r.setup('remote', 'add', 'peer', '../peer')
    r.setup('config', 'remote.peer.receivepack', 'git commit -qm newer --allow-empty && git-receive-pack')
    yield step('push', '--verbose', 'peer', 'main')
    assert r.setup('rev-parse', 'HEAD') != selected
    assert r.setup('rev-parse', 'peer/main') == selected
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == selected


def push_receiver(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    r.setup('remote', 'add', 'peer', '../peer')
    r.setup('config', 'remote.peer.receivepack', 'echo invoked >>receiver.log; git-receive-pack')
    r.setup('branch', 'both')
    r.setup('tag', 'both')
    for src in ('missing', 'main~2:main', 'both'):
        yield step('push', 'peer', src)
        assert not (r.root/'receiver.log').exists()
    yield step('push', '--atomic', '--no-atomic', 'peer', 'main')
    assert (r.root/'receiver.log').read_bytes() == b'invoked\n'
    yield step('push', '--receive-pack=git-receive-pack', 'peer', 'main')
    assert (r.root/'receiver.log').read_bytes() == b'invoked\n'


def transfer_usage(r):
    for name in ('fetch-pack', 'index-pack'):
        yield step(name, '--git-completion-helper')
    yield step('remote-http')
    yield step('send-pack')


def send_literal(r):
    upstream_peer(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, 'origin')
    r.setup('config', 'remote.origin.pushurl', '../peer')
    r.setup('config', 'remote.origin.receivepack', 'false')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\nexit 1\n').chmod(0o755)
    yield step('send-pack', 'origin', 'main:refs/heads/direct')
    assert r.setup('-C', 'origin', 'rev-parse', 'direct') == r.setup('rev-parse', 'main')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')
    r.setup('-C', 'origin', 'fsck', '--strict')


def send_literal_alias(r):
    upstream_peer(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../literal')
    for key in ('insteadOf', 'pushInsteadOf'):
        r.setup('config', 'url.../peer.'+key, '../literal')
        yield step('send-pack', '--helper-status', '../literal', 'main:refs/heads/'+key)
        assert r.setup('-C', '../literal', 'rev-parse', key) == r.setup('rev-parse', 'HEAD')
        assert not r.setup('-C', '../peer', 'for-each-ref')
        r.setup('config', '--unset', 'url.../peer.'+key)
    r.setup('-C', '../literal', 'fsck', '--strict')


def send_remote(r):
    upstream_peer(r)
    tip = r.setup('rev-parse', 'HEAD')
    ref = 'refs/remotes/origin/topic'
    yield step('send-pack', '--remote=origin', '--dry-run', '../peer', 'main:refs/heads/topic')
    assert not r.setup('for-each-ref', ref)
    yield step('send-pack', '--remote', 'origin', '--helper-status', '../peer', 'main:refs/heads/topic')
    assert r.setup('rev-parse', ref) == tip
    r.setup('update-ref', '-d', ref)
    yield step('send-pack', '--remote=origin', '../peer', 'main:refs/heads/topic')
    assert r.setup('rev-parse', ref) == tip
    yield step('send-pack', '--remote=origin', '--force-with-lease', '../peer', ':refs/heads/topic')
    assert not r.setup('for-each-ref', ref)
    assert not r.setup('-C', '../peer', 'for-each-ref')


def send_remote_partial(r):
    upstream_peer(r)
    r.write('../peer/hooks/update', b'#!/bin/sh\ntest "$1" != refs/heads/deny\n').chmod(0o755)
    yield step('send-pack', '--remote=origin', '--helper-status', '../peer',
               'main:refs/heads/deny', 'main:refs/heads/allow')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/allow\n'
    assert r.setup('for-each-ref', '--format=%(refname)', 'refs/remotes') == b'refs/remotes/origin/allow\n'
    assert r.setup('rev-parse', 'origin/allow') == r.setup('rev-parse', 'HEAD')


def send_remote_urls(r):
    upstream_peer(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../second')
    r.setup('config', 'remote.origin.pushurl', '../second')
    r.write('receiver', b'#!/bin/sh\ntouch contacted\nexit 1\n').chmod(0o755)
    yield step('send-pack', '--remote=origin', '--exec=./receiver', '../second', 'main')
    assert not (r.root / 'contacted').exists()
    yield step('send-pack', '--remote=origin', '../peer', 'main')
    assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'main')
    r.setup('config', '--add', 'remote.origin.url', 'alias')
    r.setup('config', 'url.../second.insteadOf', 'alias')
    yield step('send-pack', '--remote=origin', '../second', 'main:refs/heads/other')
    assert r.setup('rev-parse', 'origin/other') == r.setup('-C', '../second', 'rev-parse', 'other')
    yield step('send-pack', '--remote=origin', '--no-remote', '../second', 'main:refs/heads/untracked')
    assert not r.setup('for-each-ref', 'refs/remotes/origin/untracked')
    r.setup('-C', '../second', 'fsck', '--strict')


def send_invalid_options(r):
    upstream_peer(r)
    r.setup('push', '-q', 'origin', 'main:keep')
    r.setup('tag', 'example')
    r.setup('-C', '../peer', 'config', 'receive.advertisePushOptions', 'true')
    before = r.setup('-C', '../peer', 'for-each-ref')
    for arg in ('--delete', '-d', '--tags', '--branches', '--porcelain', '--no-verify', '-oserver'):
        specs = () if arg == '--branches' else ('refs/heads/keep',) if arg in ('--delete', '-d') else ('main',)
        yield step('send-pack', arg, '../peer', *specs)
        assert r.setup('-C', '../peer', 'for-each-ref') == before


def send_receiver_reset(r, case):
    upstream_peer(r)
    peer = '../peer'
    push_option_receipt(r, peer)
    r.write('discarded', b'#!/bin/sh\ntouch wrong\nexit 9\n').chmod(0o755)
    r.write('receiver', b'#!/bin/sh\necho "$1" >>calls\nexec git receive-pack "$@"\n').chmod(0o755)
    flags = ['--helper-status', '--remote=origin', '--exec=./discarded']
    spec = 'main:refs/heads/topic'
    data = b''
    receipt = b'0||\n'
    if case == 'literal' or case == 'end':
        source = '--no-exec' if case == 'literal' else '--no-receive-pack'
        r.setup('update-ref', 'refs/heads/'+source, 'HEAD')
        stop = '--' if case == 'literal' else '--end-of-options'
        args = ['--exec=./receiver', peer, stop, source+':refs/heads/topic']
    elif case == 'value':
        args = ['--exec=./receiver', '--push-option', '--no-exec', '--push-option=--no-receive-pack', peer, spec]
        receipt = b'2|--no-exec|--no-receive-pack\n'
    elif case == 'completion-value':
        args = ['--exec=./receiver', '--push-option', '--git-completion-helper', peer, spec]
        receipt = b'1|--git-completion-helper|\n'
    elif case == 'late':
        args = [peer, spec, '--no-exec', '--receive-pack', './receiver']
    elif case == 'stdin':
        args = ['--stdin', '--no-rec', '--exe=./receiver', peer]
        data = (spec+'\n').encode()
    else:
        flags.extend({
            'exec': ['--no-exec', '--exec=./receiver'],
            'receive': ['--no-receive-pack', '--receive-pack=./receiver'],
            'alias': ['--no-receive-pack', '--exec', './receiver'],
            'short': ['--no-ex', '--rec=./receiver'],
            'repeated': ['--no-exec', '--exec=./discarded', '--no-rec', '--no-ex', '--exec=./receiver'],
            'stateless': ['--stateless-rpc', '--no-exec', '--no-stateless-rpc', '--exec=./receiver'],
            'lease': ['--no-exec', '--force-with-lease=topic:', '--exec=./receiver'],
        }[case])
        args = [peer, spec]
    yield step('send-pack', *flags, *args, data=data)
    assert not (r.root/'wrong').exists()
    assert (r.root/'calls').read_bytes() == b'../peer\n'
    assert (r.root/peer/'receipt').read_bytes() == receipt
    tip = r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', peer, 'rev-parse', 'topic') == r.setup('rev-parse', 'origin/topic') == tip
    assert (r.root/peer/'input').read_bytes() == b'0'*len(tip.strip())+b' '+tip.strip()+b' refs/heads/topic\n'
    r.setup('-C', peer, 'fsck', '--strict')


def send_replaced_status(r, case):
    upstream_peer(r)
    peer = '../peer'
    r.write('discarded', b'#!/bin/sh\ntouch wrong\nexit 9\n').chmod(0o755)
    r.write('receiver', b'#!/bin/sh\necho call >>calls\ngit receive-pack "$@" || exit $?\nexit 17\n').chmod(0o755)
    flags = ['--exec=./discarded', '--no-receive-pack', '--exec=./receiver', '--remote=origin', '--helper-status']
    if case == 'dry':
        flags.append('--dry-run')
    elif case == 'stale':
        flags.append('--force-with-lease=topic:HEAD')
    reject = b'exit 1\n' if case == 'veto' else b''
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\n'+reject).chmod(0o755)
    yield step('send-pack', *flags, peer, 'main:refs/heads/topic')
    assert (r.root/'calls').read_bytes() == b'call\n' and not (r.root/'wrong').exists()
    assert (r.root/peer/'input').exists() == (case in ('late', 'veto'))
    expected = r.setup('rev-parse', 'HEAD') if case == 'late' else b''
    for repo, name in ((peer, 'refs/heads/topic'), ('.', 'refs/remotes/origin/topic')):
        assert r.setup('-C', repo, 'for-each-ref', '--format=%(objectname)', name) == expected
    r.setup('-C', peer, 'fsck', '--strict')


def send_receiver_errors(r, case):
    upstream_peer(r)
    r.write('discarded', b'#!/bin/sh\ntouch contacted\nexit 9\n').chmod(0o755)
    if case == 'strict':
        r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = 'true'
    for flag in {
        'missing': ('--exec', '--receive-pack', '--remote', '--push-option'),
        'bad': ('--signed=bad', '--force-with-lease=topic:bad..ref', '--no-exec=x', '--no-receive-pack=x'),
        'ambiguous': ('--no-re', '--no-st', '--no-s', '--no-f'),
        'strict': ('--no-rec', '--no-ex', '--exe=./discarded', '--rec=./discarded'),
        'completion': ('--git-completion-helper', '--git-completion-helper-all', '--git-completion-helper=x'),
    }[case]:
        yield step('send-pack', '--exec=./discarded', '../peer', 'main', '--no-exec', flag)
        assert not (r.root/'contacted').exists()
        assert not r.setup('-C', '../peer', 'for-each-ref')
        assert not r.setup('for-each-ref', 'refs/remotes')


def send_stdin_record(r, case):
    from . import Pipe
    upstream_peer(r)
    peer = '../peer'
    flags = ['--stdin', '--helper-status', '--remote=origin', '--exec=./receiver']
    args = []
    records = b'main:refs/heads/one\r\n'
    expected = []
    if case in ('blank', 'crlf', 'bare-cr', 'double-cr', 'wildcard', 'negative', 'bad-first'):
        records += {'blank': b'\n', 'crlf': b'\r\n', 'bare-cr': b'main:refs/heads/two\r',
                    'double-cr': b'main:refs/heads/two\r\r\n', 'wildcard': b'main:refs/heads/*\n',
                    'negative': b'^main:next\n', 'bad-first': b'bad..name\nsecond..error\n'}[case]
    elif case in ('all', 'mirror', 'remote'):
        flags.append('--remote=other' if case == 'remote' else '--'+case)
        records += b'invalid..ref\n'
    elif case == 'argv':
        args.append('bad..argument')
        records += b'bad..input\n'
    else:
        expected = ['one', 'two']
        if case == 'argv-first':
            args.append('main:refs/heads/two')
        elif case == 'disabled':
            flags.append('--no-stdin')
            args.append('main:refs/heads/one')
            records = b'bad..input\n'
            expected = ['one']
        else:
            if case == 'reenabled':
                flags.extend(['--no-stdin', '--stdin'])
            records += b'main:refs/heads/two' + (b'' if case == 'final' else b'\n')
    r.write('receiver', b'#!/bin/sh\necho call >>calls\nexec git receive-pack "$@"\n').chmod(0o755)
    yield step('send-pack', *flags, peer, *args, data=Pipe(records, bytewise=True))
    if expected:
        assert (r.root/'calls').read_bytes() == b'call\n'
    else:
        assert not (r.root/'calls').exists()
    for repo, prefix in ((peer, 'refs/heads/'), ('.', 'refs/remotes/origin/')):
        names = r.setup('-C', repo, 'for-each-ref', '--format=%(refname)', prefix)
        assert names.splitlines() == [(prefix+name).encode() for name in expected]
    r.setup('-C', peer, 'fsck', '--strict')


def send_stdin_lines(r):
    upstream_peer(r)
    r.write('receiver', b'#!/bin/sh\ntouch contacted\nexit 1\n').chmod(0o755)
    for suffix in (b'\n', b'\r\n', b'invalid..ref\n', b'main:refs/heads/tail\r'):
        yield step('send-pack', '--stdin', '--exec=./receiver', '../peer', data=b'main:refs/heads/bad\n'+suffix)
        assert not (r.root / 'contacted').exists()
    yield step('send-pack', '--stdin', '--helper-status', '../peer',
               data=b'main:refs/heads/one\r\nmain:refs/heads/two')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/one\nrefs/heads/two\n'


def send_remote_literal(r):
    upstream_peer(r)
    yield step('send-pack', '--remote=../peer', '--no-stdin', '--helper-status', '--no-helper-status',
               '../peer', 'main:refs/heads/plain', data=b'main:refs/heads/skipped\n')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/plain\n'
    assert not r.setup('for-each-ref', 'refs/remotes')


def push_invalid_server_config(r):
    upstream_peer(r)
    r.setup('-C', '../peer', 'config', 'receive.advertisePushOptions', 'true')
    yield step('-c', 'push.pushOption', 'push', '-ooverride', 'origin', 'main')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    for command in ('send-pack', 'push'):
        yield step('-c', 'push.gpgSign=invalid', '-c', 'push.gpgSign=false', command, '../peer', 'main')
        assert not r.setup('-C', '../peer', 'for-each-ref')


def push_reset_selections(r):
    upstream_peer(r)
    r.setup('tag', 'skip')
    r.setup('branch', 'other')
    yield step('push', '--branches', '--no-all', '--all', '--no-branches', '--mirror', '--no-mirror',
               '--tags', '--no-tags', '--delete', '--no-delete', '--dry-run', '--no-dry-run',
               '--porcelain', '--no-porcelain', 'origin', 'main:topic')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/topic\n'


def push_repo_option(r):
    upstream_peer(r)
    r.setup('config', 'push.default', 'current')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../other')
    r.setup('remote', 'add', 'other', '../other')
    yield step('push', '--repo', 'other', '--porcelain')
    assert r.setup('rev-parse', 'other/main') == r.setup('rev-parse', 'main')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    yield step('push', '--repo=other', '--porcelain', 'origin', 'main:topic')
    assert r.setup('rev-parse', 'origin/topic') == r.setup('rev-parse', 'main')
    assert not r.setup('-C', '../other', 'for-each-ref', 'refs/heads/topic')


def push_invalid_refspecs(r):
    upstream_peer(r)
    r.setup('config', 'remote.origin.receivepack', 'touch contacted; git-receive-pack')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch checked\n').chmod(0o755)
    for bad in ('main:@', 'main:', 'main:bad..name', 'HEAD~', 'main^{}', '', '+'):
        yield step('push', '-u', '--porcelain', 'origin', 'main:first', bad)
        assert not (r.root / 'contacted').exists() and not (r.root / 'checked').exists()
    assert not r.setup('-C', '../peer', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    yield step('push', '--porcelain', 'origin', 'HEAD~:refs/heads/base', '@:next')
    assert (r.root / 'contacted').exists() and (r.root / 'checked').exists()
    assert r.setup('-C', '../peer', 'rev-parse', 'base', 'next') == r.setup('rev-parse', 'HEAD^', 'HEAD')


def push_invalid_deletions(r):
    upstream_peer(r)
    r.setup('tag', 'v1')
    r.setup('push', '-q', 'origin', 'main:topic', 'tag', 'v1')
    r.setup('config', 'remote.origin.receivepack', 'touch contacted; git-receive-pack')
    for bad in (('',), (':topic',), ('topic:other',), ('bad..name',), ('tag', 'v*'), ('tag',)):
        yield step('push', '--porcelain', '--delete', 'origin', 'topic', *bad)
        assert not (r.root / 'contacted').exists()
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/topic\nrefs/tags/v1\n'
    yield step('push', '--porcelain', '-qd', 'origin', 'topic', 'tag', 'v1')
    assert (r.root / 'contacted').exists() and not r.setup('-C', '../peer', 'for-each-ref')


def push_literal_delete(r):
    upstream_peer(r)
    r.setup('push', '-q', 'origin', 'main:topic', 'main:refs/heads/+topic')
    yield step('push', '--delete', '--porcelain', 'origin', '+topic')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/topic\n'
    assert r.setup('for-each-ref', '--format=%(refname)', 'refs/remotes') == b'refs/remotes/origin/topic\n'


def push_tag_patterns(r):
    upstream_peer(r)
    for tag in ('v1', 'v2', 'draft'):
        r.setup('tag', tag)
    r.setup('config', 'remote.origin.push', 'refs/tags/*:refs/tags/mapped/*')
    yield step('push', '--porcelain', 'origin', 'tag', 'v*', '^refs/tags/v2', 'main:next')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/next\nrefs/tags/v1\n'
    yield step('push', '--porcelain', 'origin', 'tag', 'draft', 'tag', 'v2:refs/tags/published')
    assert r.setup('-C', '../peer', 'tag', '--list') == b'draft\npublished\nv1\n'
    yield step('push', '--porcelain', 'origin', 'v2')
    assert r.setup('-C', '../peer', 'rev-parse', 'refs/tags/mapped/v2') == r.setup('rev-parse', 'v2')


def push_tag_receiver(r):
    upstream_peer(r)
    r.setup('tag', 'v1')
    r.setup('config', 'remote.origin.receivepack', 'touch contacted; git-receive-pack')
    yield step('push', 'origin', 'tag', 'v1:')
    assert not (r.root / 'contacted').exists()
    yield step('push', '--porcelain', 'origin', 'tag', 'v1:refs/tags/copied', 'tag', '*')
    assert (r.root / 'contacted').exists()
    assert r.setup('-C', '../peer', 'tag', '--list') == b'copied\nv1\n'


def push_lease_reset_invalid(r, plumbing):
    upstream_peer(r)
    r.write('receiver', b'#!/bin/sh\ntouch contacted\nexit 7\n').chmod(0o755)
    cmd = ('send-pack', '--remote=origin') if plumbing else ('push', '--porcelain')
    dest = '../peer' if plumbing else 'origin'
    for bad in ('bad..ref', 'topic:missing', '', 'topic:HEAD^'):
        yield step(*cmd, '--exec=./receiver', '--force-with-lease='+bad,
                   '--no-force-with-lease', dest, 'main:topic')
        assert not (r.root / 'contacted').exists()
    yield step(*cmd, '--exec=./receiver', '--force-with-lease=topic:',
               '--force-with-lease=topic:missing', '--force', dest, 'main:topic')
    assert not (r.root / 'contacted').exists()
    assert not r.setup('-C', '../peer', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')


def push_lease_urls(r):
    upstream_peer(r)
    r.setup('branch', 'expect')
    r.setup('commit', '--allow-empty', '-qm', 'second')
    previous = r.setup('rev-parse', 'HEAD')
    r.setup('push', '-q', 'origin', 'main:topic')
    r.setup('commit', '--allow-empty', '-qm', 'third')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../other')
    r.setup('push', '-q', '../other', 'expect:topic')
    for url in ('../other', '../peer'):
        r.setup('config', '--add', 'remote.origin.pushurl', url)
    # Moving the named expectation during the first send cannot authorize the second.
    r.write('.git/hooks/pre-push', b'''#!/bin/sh
cat >>seen
if test "$2" = ../other; then git update-ref refs/heads/expect HEAD^; fi
''').chmod(0o755)
    yield step('push', '--porcelain', '--force-with-lease=topic:expect', 'origin', 'main:topic')
    assert r.setup('rev-parse', 'expect') == previous
    assert r.setup('-C', '../peer', 'rev-parse', 'topic') == previous
    assert r.setup('-C', '../other', 'rev-parse', 'topic') == r.setup('rev-parse', 'HEAD')
    assert len((r.root / 'seen').read_bytes().splitlines()) == 1


def push_negative_width(r, mode):
    upstream_peer(r)
    local = r.setup('rev-parse', 'main').strip().decode()
    other = 'a'*(64 if len(local) == 40 else 40)
    r.write('gate', b'#!/bin/sh\necho called >>calls\nexec git-receive-pack "$@"\n').chmod(0o755)
    for oid in (local, other):
        negative = '^'+oid
        spec = 'main:refs/heads/out'
        if mode in ('send', 'stdin'):
            cmd = ['send-pack', '--helper-status', '--exec=./gate']
            if mode == 'stdin':
                yield step(*cmd, '--stdin', '../peer', data=(spec+'\r\n'+negative+'\n').encode())
            else:
                yield step(*cmd, '../peer', spec, negative)
        else:
            remote = '../peer' if mode == 'alias' else 'origin'
            yield step('-c', 'remote.origin.fetch='+negative, 'push', '--porcelain',
                       '--receive-pack=./gate', remote, spec)
        if oid == local:
            assert not (r.root/'calls').exists()
            assert not r.setup('-C', '../peer', 'for-each-ref')
            assert not r.setup('for-each-ref', 'refs/remotes/')
    assert (r.root/'calls').read_bytes() == b'called\n'
    assert r.setup('-C', '../peer', 'rev-parse', 'out') == r.setup('rev-parse', 'main')
    if mode == 'named':
        assert r.setup('rev-parse', 'origin/out') == r.setup('rev-parse', 'main')


def push_lease_order(r):
    upstream_peer(r)
    yield step('push', '--po', '--force-w=topic:HEAD', '--force-w=topic:', 'origin', 'main:topic')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    yield step('push', '--po', '--force-w=topic:', '--force-w=topic:HEAD', 'origin', 'main:topic')
    assert r.setup('rev-parse', 'origin/topic') == r.setup('rev-parse', 'HEAD')
    yield step('push', '--po', '--force-with-lease=next:HEAD', '--no-force-w',
               '--force-w', 'origin', 'main:next')
    assert r.setup('rev-parse', 'origin/next') == r.setup('rev-parse', 'HEAD')


def lease_peer(r, destination='refs/heads/topic'):
    upstream_peer(r)
    r.setup('branch', 'base')
    r.setup('commit', '--allow-empty', '-qm', 'remote')
    r.setup('branch', 'published')
    r.setup('push', '-q', 'origin', 'published:'+destination)
    r.setup('commit', '--allow-empty', '-qm', 'local')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    return r.setup('rev-parse', 'published')


def push_lease_hook(r, mode):
    old = lease_peer(r)
    new = r.setup('rev-parse', 'main')
    base = r.setup('rev-parse', 'base')
    target = 'refs/remotes/origin/topic'
    move = 'git update-ref '+target+' base'
    options, specs, action = {
        'unrelated': ([], ['main:topic'], 'git update-ref refs/remotes/origin/other base'),
        'restored': ([], ['main:topic'], move+' && git update-ref '+target+' published'),
        'packed': ([], ['main:topic'], 'git pack-refs --all'),
        'rejected': (['--force-if-includes'], ['base:topic', 'main:other'], move),
        'atomic': (['--force-if-includes', '--atomic'], ['base:topic', 'main:other'], move),
        'veto': ([], ['main:topic'], move+' && exit 4'),
        'dry': (['--dry-run'], ['main:topic'], move),
        'excluded': ([], ['main:topic', 'main:other', '^refs/heads/topic'], move),
    }[mode]
    r.write('.git/hooks/pre-push', ('#!/bin/sh\ncat >seen\n'+action+'\n').encode()).chmod(0o755)
    yield step('push', '--porcelain', '--force-with-lease', *options, 'origin', *specs)
    peer = lambda ref: r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', 'refs/heads/'+ref)
    updated = mode in ('unrelated', 'restored', 'packed')
    assert peer('topic') == (new if updated else old)
    assert r.setup('rev-parse', target) == (new if updated else base)
    assert peer('other') == (new if mode in ('rejected', 'excluded') else b'')
    if mode == 'unrelated':
        assert r.setup('rev-parse', 'refs/remotes/origin/other') == base
    seen = (r.root/'seen').read_bytes().splitlines()
    assert len(seen) == 1
    assert seen[0].split()[2] == (b'refs/heads/other' if len(specs) > 1 else b'refs/heads/topic')
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_lease_batch(r, plumbing):
    old = lease_peer(r)
    r.setup('push', '-q', 'origin', 'published:two')
    r.setup('update-ref', 'refs/remotes/origin/two', 'base')
    r.setup('pack-refs', '--all')
    cmd = (['send-pack', '--remote=origin', '--force-with-lease', '../peer'] if plumbing else
           ['push', '--porcelain', '--force-with-lease', 'origin'])
    names = ['a', 'topic', 'twin', 'two', 'z']
    yield step(*cmd, *['main:refs/heads/'+name for name in names])
    for name in names:
        actual = r.setup('-C', '../peer', 'rev-parse', 'refs/heads/'+name)
        assert actual == (old if name == 'two' else r.setup('rev-parse', 'main'))
        assert r.setup('rev-parse', 'origin/'+name) == (r.setup('rev-parse', 'base') if name == 'two' else actual)
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_includes_missing(r):
    old = lease_peer(r)
    for source in ('base', 'main', ''):
        yield step('push', '--porcelain', '--force-with-lease', '--force-if-includes',
                   'origin', source+':topic')
        assert r.setup('-C', '../peer', 'rev-parse', 'topic') == old
        assert r.setup('rev-parse', 'origin/topic') == old
        assert (r.root / 'seen').read_bytes() == b''
    yield step('push', '--porcelain', '--force-with-lease=topic:published',
               '--force-if-includes', 'origin', 'base:topic')
    assert r.setup('rev-parse', 'origin/topic') == r.setup('rev-parse', 'base')


def push_includes_delete(r):
    old = lease_peer(r)
    r.setup('branch', 'topic', 'base')
    args = ('push', '--porcelain', '--force-with-lease=topic', '--force-if-includes', 'origin', ':topic')
    yield step(*args)
    assert r.setup('-C', '../peer', 'rev-parse', 'topic') == old
    assert (r.root / 'seen').read_bytes() == b''
    # The local destination's previous tip integrated the remote through ancestry.
    r.setup('branch', '-f', 'topic', 'main')
    r.setup('branch', '-f', 'topic', 'base')
    yield step(*args)
    assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/topic')
    assert not r.setup('for-each-ref', 'refs/remotes/origin/topic')
    assert (r.root / 'seen').read_bytes().startswith(b'(delete) ')


def push_includes_policy(r):
    old = lease_peer(r)
    r.setup('config', 'push.useForceIfIncludes', 'true')
    r.setup('branch', 'topic', 'published')
    r.setup('branch', '-D', 'topic')
    yield step('push', '--porcelain', '--force-with-lease=topic', 'origin', 'base:topic')
    assert r.setup('-C', '../peer', 'rev-parse', 'topic') == old
    yield step('push', '--porcelain', '--force-with-lease=topic', '--no-force-if-includes',
               'origin', 'base:topic')
    assert r.setup('rev-parse', 'origin/topic') == r.setup('rev-parse', 'base')


def protected_group(r):
    old = lease_peer(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../other')
    r.setup('remote', 'add', 'other', '../other')
    r.setup('push', '-q', 'other', 'published:topic')
    r.setup('config', 'remotes.pair', 'origin other')
    r.setup('config', 'remotes.one', 'origin')
    r.setup('config', 'remotes.outer', 'pair other')
    for peer in ('../peer', '../other'):
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >>input\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$1" >>events\ncat >>feed\n').chmod(0o755)
    return old


def check_group_tips(r, tips, events):
    assert (r.root/'events').read_text().splitlines() == events
    for name, peer, tip in zip(('origin', 'other'), ('../peer', '../other'), tips):
        assert r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', 'refs/heads/topic') == tip
        assert r.setup('for-each-ref', '--format=%(objectname)', 'refs/remotes/'+name+'/topic') == tip
        r.setup('-C', peer, 'fsck', '--strict')


def lease_series(r, case):
    old = protected_group(r)
    base = r.setup('rev-parse', 'base')
    target = 'pair'
    tracking = 'refs/remotes/other/topic'
    if case.startswith('urls'):
        target = 'origin'
        tracking = 'refs/remotes/origin/topic'
        for url in ('../peer', '../other'):
            r.setup('config', '--add', 'remote.origin.pushurl', url)
    flags = ['--force-with-lease=topic']
    specs = ['base:topic']
    edit = 'git update-ref refs/remotes/other/unrelated main'
    if case in ('stale', 'stale-mixed', 'stale-delete', 'custom-stale'):
        r.setup('update-ref', tracking, 'base')
    if case in ('revoke', 'custom-revoke', 'explicit', 'force', 'plus'):
        edit = 'git update-ref '+tracking+' base'
    if case == 'explicit':
        flags = ['--force-with-lease=topic:published', '--force-with-lease']
    elif case == 'force':
        flags.append('--force')
    elif case == 'plus':
        specs = ['+base:topic']
    elif case == 'restored':
        edit = 'git update-ref '+tracking+' base && git update-ref '+tracking+' published'
    elif case == 'packed':
        edit = 'git pack-refs --all'
    elif case in ('dry', 'urls-dry'):
        flags.append('--dry-run')
    elif case == 'urls-atomic':
        flags.append('--atomic')
    elif case == 'urls-delivered':
        edit = 'git -C ../other update-ref refs/heads/topic topic^'
    elif case == 'stale-mixed':
        specs.append('main:new')
    elif case == 'stale-delete':
        specs = [':topic']
    if case.startswith('custom'):
        if case == 'custom':
            # A successful packet includes client-specific capabilities. Check
            # the actual old/new/ref command in each pre-receive feed below.
            r.write('receiver', b'#!/bin/sh\necho "$1" >>calls\nexec git receive-pack "$@"\n').chmod(0o755)
        else:
            record_push_input(r)
        flags.append('--exec=./receiver')
    hook = b'''#!/bin/sh
echo "$2" >>events
cat >>feed
unset GIT_DIR GIT_WORK_TREE GIT_OBJECT_DIRECTORY GIT_INDEX_FILE
if test "$2" = ../peer; then '''+edit.encode()+b'; fi\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    yield step('push', '--porcelain', *flags, target, *specs)
    assert (r.root/'events').read_bytes() == b'../peer\n../other\n'
    if case == 'custom':
        assert (r.root/'calls').read_bytes() == b'../peer\n../other\n'
    elif case.startswith('custom'):
        assert (r.root/'calls').read_bytes() == b'call\ncall\n'
        assert (r.root/'received').read_bytes() == b'0000'
    dry = '--dry-run' in flags
    first = old if dry else b'' if case == 'stale-delete' else base
    rejected = case in ('stale', 'stale-delete', 'stale-mixed', 'revoke', 'custom-stale', 'custom-revoke',
                        'urls', 'urls-atomic')
    second = old if rejected or dry else base
    for peer, tip in (('../peer', first), ('../other', second)):
        assert r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', 'refs/heads/topic') == tip
        path = r.root/peer/'input'
        expected = []
        if tip != old and not (peer == '../other' and case == 'urls-delivered'):
            expected.append(old.strip()+b' '+(tip.strip() or b'0'*len(old.strip()))+b' refs/heads/topic')
        if case == 'stale-mixed':
            expected.append(b'0'*len(old.strip())+b' '+r.setup('rev-parse', 'main').strip()+b' refs/heads/new')
        if expected:
            assert path.read_bytes().splitlines() == expected
        else:
            assert not path.exists()
        r.setup('-C', peer, 'fsck', '--strict')
    assert r.setup('for-each-ref', '--format=%(objectname)', 'refs/remotes/origin/topic') == first
    assert r.setup('rev-parse', tracking) == (old if dry else base)


def custom_lease_source(r, case):
    old = protected_group(r)
    base = r.setup('rev-parse', 'base')
    main = r.setup('rev-parse', 'main')
    r.setup('branch', 'send', 'base')
    flags = ['--force-with-lease=topic']
    specs = ['send:topic']
    first = second = base
    edit = 'git update-ref refs/heads/unrelated main'
    if case in ('force', 'plus', 'exact', 'restored'):
        edit = 'git update-ref refs/heads/send main'
        second = main
        if case == 'force':
            flags.append('--force')
        elif case == 'plus':
            specs = ['+send:topic']
        elif case == 'exact':
            flags = ['--force-with-lease=topic:published', '--force-with-lease']
        else:
            edit += ' && git update-ref refs/heads/send base'
            second = base
    elif case == 'packed':
        edit = 'git pack-refs --all'
    elif case == 'excluded':
        specs = ['main:skip', 'send:topic', '^refs/heads/skip']
        edit = 'git update-ref refs/heads/main published'
    elif case in ('pattern', 'prune'):
        specs = ['refs/heads/out/*:refs/heads/*']
        if case == 'pattern':
            r.setup('branch', 'out/topic', 'base')
        else:
            flags.append('--prune')
            first = second = b''
    elif case == 'matching':
        r.setup('branch', 'topic', 'base')
        specs = [':']
    elif case == 'delete':
        specs = [':topic']
        first = second = b''
    elif case == 'revision':
        specs = ['main~2:topic']
    elif case == 'head':
        specs = ['HEAD:topic']
        first = second = main
    elif case == 'tag':
        r.setup('tag', 'snapshot', 'base')
        specs = ['snapshot:topic']
    elif case == 'dry':
        flags.append('--dry-run')
        first = second = old
    script = b'''#!/bin/sh
set -e
echo "$1" >>calls
if test "$1" = ../peer; then '''+edit.encode()+b'''; fi
exec git receive-pack "$@"
'''
    r.write('receiver', script).chmod(0o755)
    yield step('push', '--porcelain', '--exec=./receiver', *flags, 'pair', *specs)
    assert (r.root/'calls').read_bytes() == b'../peer\n../other\n'
    check_group_tips(r, (first, second), ['origin', 'other'])
    for peer, tip in (('../peer', first), ('../other', second)):
        path = r.root/peer/'input'
        if tip == old:
            assert not path.exists()
        else:
            new = tip.strip() or b'0'*len(old.strip())
            assert path.read_bytes() == old.strip()+b' '+new+b' refs/heads/topic\n'


def group_includes(r, case):
    old = protected_group(r)
    r.setup('config', 'push.useForceIfIncludes', 'true')
    target = {'single': 'origin', 'one': 'one', 'nested': 'outer'}.get(case, 'pair')
    source = {'advance': 'main', 'delete': '', 'integrated-delete': ''}.get(case, 'base')
    lease = '--force-with-lease=topic'
    flags = ['--no-force-if-includes']
    config = []
    if case == 'exact':
        lease += ':published'
    elif case == 'off':
        config = ['-c', 'push.useForceIfIncludes=false']
    elif case == 'command':
        r.setup('config', 'push.useForceIfIncludes', 'false')
        config = ['-c', 'push.useForceIfIncludes']
    elif case == 'positive':
        r.setup('config', 'push.useForceIfIncludes', 'false')
        flags.append('--force-if-includes')
    elif case == 'reset':
        flags.insert(0, '--force-if-includes')
    elif case == 'dry':
        flags.append('--dry-run')
    elif case.startswith('integrated'):
        r.setup('branch', 'topic', 'published')
        r.setup('branch', '-f', 'topic', 'base')
    specs = [source+':topic']
    if case == 'mixed':
        specs.append('main:new')
    yield step(*config, 'push', '--porcelain', lease, *flags, target, *specs)
    events = ['origin', 'other'] if target == 'pair' else ['origin']
    if case == 'nested':
        events = ['origin', 'other', 'other']
    allowed = case in ('exact', 'integrated', 'integrated-delete', 'off', 'one', 'single')
    tip = (r.setup('rev-parse', 'base') if source else b'') if allowed else old
    check_group_tips(r, [tip, tip if len(events) > 1 else old], events)
    feed = (r.root/'feed').read_bytes().splitlines()
    assert len(feed) == (len(events) if allowed or case == 'mixed' else 0)
    for name, peer in (('origin', '../peer'), ('other', '../other')):
        path = r.root/peer/'input'
        if case == 'mixed':
            new = r.setup('rev-parse', 'main').strip()
            assert path.read_bytes() == b'0'*len(new)+b' '+new+b' refs/heads/new\n'
            assert r.setup('rev-parse', name+'/new').strip() == new
            assert r.setup('-C', peer, 'rev-parse', 'new').strip() == new
        elif allowed and name in events:
            new = tip.strip() or b'0'*len(old.strip())
            assert path.read_bytes() == old.strip()+b' '+new+b' refs/heads/topic\n'
        else:
            assert not path.exists()


def group_sign_policy(r, case):
    old = protected_group(r)
    r.setup('config', 'push.gpgSign', 'if-asked' if case == 'optional' else 'true')
    target = {'one': 'one', 'single': 'origin', 'nested': 'outer'}.get(case, 'pair')
    flags = ['--no-signed']
    config = []
    if case == 'off':
        config = ['-c', 'push.gpgSign=false']
    elif case == 'command':
        r.setup('config', 'push.gpgSign', 'false')
        config = ['-c', 'push.gpgSign=true']
    elif case == 'negative':
        flags = ['--signed=no']
    elif case == 'reset':
        flags.insert(0, '--signed=if-asked')
    elif case == 'positive':
        flags.append('--signed=if-asked')
    elif case == 'veto':
        r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$1" >>events\ncat >>feed\nexit 1\n').chmod(0o755)
    elif case == 'dry':
        flags.append('--dry-run')
    elif case == 'only':
        flags.append('--recurse-submodules=only')
    elif case == 'custom-dry':
        record_push_input(r)
        flags.extend(['--exec=./receiver', '--dry-run'])
    yield step(*config, 'push', '--porcelain', *flags, target, 'main:topic')
    if case == 'custom-dry':
        assert (r.root/'calls').read_bytes() == b'call\ncall\n'
        assert (r.root/'received').read_bytes() == b''
    events = ['origin', 'other'] if target == 'pair' else ['origin']
    if case == 'nested':
        events = ['origin', 'other', 'other']
    new = r.setup('rev-parse', 'main')
    allowed = case in ('optional', 'off', 'positive', 'one', 'single')
    tip = new if allowed else old
    check_group_tips(r, [tip, tip if len(events) > 1 else old], events)
    assert len((r.root/'feed').read_bytes().splitlines()) == len(events)
    for name, peer in (('origin', '../peer'), ('other', '../other')):
        path = r.root/peer/'input'
        if allowed and name in events:
            assert path.read_bytes() == old.strip()+b' '+new.strip()+b' refs/heads/topic\n'
        else:
            assert not path.exists()


def push_includes_window(r):
    old = lease_peer(r)
    r.env['GIT_COMMITTER_DATE'] = '1700000000 +0000'
    r.setup('branch', 'topic', 'published')
    r.setup('branch', '-f', 'topic', 'base')
    r.env['GIT_COMMITTER_DATE'] = '1800000000 +0000'
    r.setup('update-ref', 'refs/remotes/origin/topic', 'base')
    r.setup('update-ref', 'refs/remotes/origin/topic', 'published')
    args = ('push', '--porcelain', '--force-with-lease', '--force-if-includes', 'origin', 'base:topic')
    yield step(*args)
    assert r.setup('-C', '../peer', 'rev-parse', 'topic') == old
    # Include the first older entry, but no earlier history.
    r.env['GIT_COMMITTER_DATE'] = '1700000001 +0000'
    r.setup('branch', '-f', 'topic', 'main')
    yield step(*args)
    assert r.setup('rev-parse', 'origin/topic') == r.setup('rev-parse', 'base')


def push_includes_discovery(r, case):
    old = lease_peer(r)
    base = r.setup('rev-parse', 'base')
    dest = 'refs/heads/topic'
    tracking = 'refs/remotes/origin/topic'
    flags = ['--force-with-lease=topic', '--force-if-includes']
    specs = ['base:topic']
    edit = 'git branch topic published'
    if case in ('force', 'plus', 'exact', 'disabled', 'other'):
        if case == 'force':
            flags.append('--force')
        elif case == 'plus':
            specs = ['+base:topic']
        elif case == 'exact':
            flags = ['--force-with-lease=topic:published', '--force-with-lease', '--force-if-includes']
        elif case == 'disabled':
            flags.append('--no-force-if-includes')
        else:
            flags[0] = '--force-with-lease=other'
            specs = ['main:topic']
    elif case in ('missing', 'stale', 'current'):
        if case == 'stale':
            r.setup('update-ref', tracking, 'base')
        elif case == 'current':
            specs = ['published:topic']
        else:
            edit = 'git branch unrelated main'
    else:
        r.setup('branch', 'topic', 'main')
        edit = 'git update-ref refs/heads/topic base'
        if case == 'restored':
            edit = 'git update-ref -d refs/heads/topic && git branch topic published'
        elif case == 'packed':
            edit = 'git pack-refs --all'
        elif case == 'all':
            flags[0] = '--force-with-lease'
        elif case == 'full':
            flags[0] = '--force-with-lease='+dest
        elif case == 'heads':
            flags[0] = '--force-with-lease=heads/topic'
        elif case == 'remap':
            tracking = 'refs/cache/topic'
            r.setup('config', '--replace-all', 'remote.origin.fetch', '+refs/heads/*:refs/cache/*')
            r.setup('update-ref', tracking, 'published')
        elif case == 'delete':
            specs = [':topic']
        elif case == 'dry':
            flags.append('--dry-run')
    script = '#!/bin/sh\nset -e\necho "$1" >>calls\n'+edit+'\nexec git receive-pack "$@"\n'
    r.write('gate', script.encode()).chmod(0o755)
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >>input\n').chmod(0o755)
    yield step('push', '--porcelain', '--exec=./gate', *flags, 'origin', *specs)
    assert (r.root/'calls').read_bytes() == b'../peer\n'
    expected = base
    if case in ('stale', 'missing', 'current', 'dry'):
        expected = old
    elif case == 'delete':
        expected = b''
    elif case == 'other':
        expected = r.setup('rev-parse', 'main')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', dest) == expected
    assert r.setup('for-each-ref', '--format=%(objectname)', tracking) == (base if case == 'stale' else expected)
    path = r.root/'../peer/input'
    if expected == old:
        assert not path.exists()
    else:
        new = expected.strip() or b'0'*len(old.strip())
        assert path.read_bytes() == old.strip()+b' '+new+b' refs/heads/topic\n'
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_includes_refresh(r, case):
    old = lease_peer(r)
    base = r.setup('rev-parse', 'base')
    main = r.setup('rev-parse', 'main')
    r.setup('branch', 'topic', 'published')
    flags = ['--force-with-lease=topic', '--force-if-includes']
    spec = 'base:topic'
    expected = base
    edit = 'git update-ref -d refs/heads/topic'
    if case == 'exact':
        flags = ['--force-with-lease=topic:published', '--force-with-lease', '--force-if-includes']
    elif case == 'force':
        flags.append('--force')
    elif case == 'plus':
        spec = '+base:topic'
    elif case == 'disabled':
        r.setup('config', 'push.useForceIfIncludes', 'true')
        flags.append('--no-force-if-includes')
    elif case == 'no-lease':
        flags = ['--force-if-includes']
        spec = 'main:topic'
        expected = main
    elif case == 'dry':
        flags.append('--dry-run')
        expected = old
    elif case == 'veto':
        edit += '; exit 1'
        expected = old
    elif case == 'current':
        spec = 'published:topic'
        expected = old
    elif case == 'restored':
        edit += ' && git branch topic published'
    elif case == 'ancestor':
        edit += ' && git branch topic main'
    elif case == 'delete':
        spec = ':topic'
        expected = b''
        edit = 'git update-ref refs/heads/topic main'
    elif case == 'old-entry':
        edit = 'git update-ref refs/heads/topic base'
    elif case == 'unrelated':
        edit = 'git update-ref refs/heads/unrelated main'
    r.write('.git/hooks/pre-push', b'#!/bin/sh\nset -e\ncat >seen\n'+edit.encode()+b'\n').chmod(0o755)
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >>input\n').chmod(0o755)
    yield step('push', '--porcelain', *flags, 'origin', spec)
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', 'refs/heads/topic') == expected
    assert r.setup('for-each-ref', '--format=%(objectname)', 'refs/remotes/origin/topic') == expected
    assert len((r.root/'seen').read_bytes().splitlines()) == int(case != 'current')
    received = r.root/'../peer/input'
    if expected == old:
        assert not received.exists()
    else:
        new = expected.strip() or b'0'*len(old.strip())
        assert received.read_bytes() == old.strip()+b' '+new+b' refs/heads/topic\n'
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_includes_partial(r, atomic):
    old = lease_peer(r)
    args = ['push', '--porcelain', '--force-with-lease', '--force-if-includes']
    if atomic:
        args.append('--atomic')
    yield step(*args, 'origin', 'base:topic', 'main:good')
    assert r.setup('-C', '../peer', 'rev-parse', 'topic') == old
    seen = (r.root / 'seen').read_bytes().splitlines()
    assert len(seen) == 1 and seen[0].split()[2] == b'refs/heads/good'
    actual = r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', 'refs/heads/good')
    assert actual == (b'' if atomic else r.setup('rev-parse', 'main'))


def push_includes_object(r, tag):
    upstream_peer(r)
    r.setup('config', 'remote.origin.fetch', '+refs/mail/*:refs/remotes/origin/*')
    r.setup('config', 'core.logAllRefUpdates', 'always')
    r.setup('tag', '-am', 'marked', 'marked')
    source = 'marked' if tag else 'HEAD:a'
    r.setup('push', '-q', 'origin', source+':refs/mail/topic')
    r.setup('update-ref', 'refs/mail/topic', 'HEAD' if tag else source)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    yield step('push', '--porcelain', '--force-with-lease', '--force-if-includes',
               'origin', 'main:refs/mail/topic')
    expected = r.setup('rev-parse', 'main' if tag else source)
    assert r.setup('-C', '../peer', 'rev-parse', 'refs/mail/topic') == expected
    assert r.setup('rev-parse', 'origin/topic') == expected


def push_includes_diagnostics(r, case):
    upstream_peer(r)
    r.setup('config', 'remote.origin.fetch', '+refs/mail/*:refs/remotes/origin/*')
    r.setup('config', 'core.logAllRefUpdates', 'always')
    r.setup('branch', 'base')
    dest = 'refs/mail/topic'
    track = 'refs/remotes/origin/topic'
    source = 'base' if case.startswith('local-') else 'HEAD:a'
    if case in ('tree', 'tag-tree'):
        source = 'HEAD^{tree}'
    if case.startswith('tag-'):
        r.setup('tag', '-am', 'object', 'object', source)
        source = 'object'
    old = r.setup('rev-parse', source)
    r.setup('push', '-q', 'origin', source+':'+dest)
    if case != 'no-log':
        r.setup('update-ref', dest, source)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    flags = ['--force-with-lease', '--force-if-includes']
    specs = ['main:'+dest]
    target = 'origin'
    if case.startswith('local-'):
        if case == 'local-cutoff':
            r.env['GIT_COMMITTER_DATE'] = '1050000000 +0000'
        if case == 'local-tag':
            r.setup('tag', '-am', 'object', 'object', 'HEAD:a')
        r.setup('update-ref', dest, 'object' if case == 'local-tag' else 'HEAD:a')
        if case == 'local-two':
            r.setup('update-ref', dest, 'HEAD^{tree}')
        elif case == 'local-direct':
            r.setup('update-ref', dest, 'base')
        elif case == 'local-ancestor':
            r.setup('update-ref', dest, 'main')
        elif case == 'local-peeled':
            r.setup('tag', '-am', 'marked', 'marked', 'base')
            r.setup('update-ref', dest, 'marked')
        elif case == 'local-delete':
            specs = [':'+dest]
        elif case == 'local-mixed':
            specs.append('main:refs/mail/new')
        elif case == 'local-expired':
            r.setup('reflog', 'expire', '--expire=all', dest)
            r.setup('update-ref', dest, 'HEAD^{tree}')
    elif case == 'stale':
        r.setup('update-ref', track, 'base')
    elif case == 'missing':
        r.setup('update-ref', '-d', track)
    elif case == 'current':
        specs = [source+':'+dest]
    elif case == 'force':
        flags.append('--force')
    elif case == 'plus':
        specs = ['+'+specs[0]]
    elif case == 'exact':
        flags.insert(0, '--force-with-lease='+dest+':'+old.strip().decode())
    elif case == 'disabled':
        flags.append('--no-force-if-includes')
    elif case in ('unselected', 'excluded', 'other-lease'):
        specs = ['main:refs/mail/new']
        if case == 'excluded':
            specs.append('^'+dest)
        elif case == 'other-lease':
            flags[0] = '--force-with-lease=refs/mail/new'
    elif case == 'multi':
        # Deliberately request the tree before the blob. The receiver advertises it last.
        r.setup('push', '-q', 'origin', 'HEAD^{tree}:refs/mail/z')
        specs.insert(0, 'main:refs/mail/z')
    elif case == 'group':
        flags[0] = '--force-with-lease='+dest
        r.setup('config', 'remotes.pair', 'origin origin')
        target = 'pair'
    elif case == 'urls':
        for _ in range(2):
            r.setup('config', '--add', 'remote.origin.pushurl', '../peer')
    elif case == 'dry':
        flags.append('--dry-run')
    elif case == 'quiet':
        flags.append('--quiet')
    hook = b'#!/bin/sh\necho "$1" >>events\ncat >>feed\n'
    r.write('.git/hooks/pre-push', hook+(b'exit 1\n' if case == 'veto' else b'')).chmod(0o755)
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >>input\n').chmod(0o755)
    yield step('push', '--porcelain', *flags, target, *specs)
    assert (r.root/'events').read_bytes() == b'origin\n'*(2 if case in ('group', 'urls') else 1)
    accepted = case in ('force', 'plus', 'exact', 'disabled') or (
        case.startswith('local-') and case not in ('local-cutoff', 'local-expired'))
    main = r.setup('rev-parse', 'main')
    tip = b'' if case == 'local-delete' else main if accepted else old
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', dest) == tip
    received = r.root/'../peer/input'
    expected = []
    if accepted:
        expected.append(old.strip()+b' '+(tip.strip() or b'0'*len(old.strip()))+b' '+dest.encode())
    if case in ('local-mixed', 'unselected', 'excluded', 'other-lease'):
        expected.append(b'0'*len(old.strip())+b' '+main.strip()+b' refs/mail/new')
    if expected:
        assert received.read_bytes().splitlines() == expected
    else:
        assert not received.exists()
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_tag_advance(r):
    upstream_peer(r)
    dest = 'refs/mail/topic'
    r.setup('tag', '-am', 'first', 'first')
    r.setup('push', '-q', 'origin', 'first:'+dest, 'first:refs/tags/stable')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    r.setup('tag', '-am', 'second', 'second')
    yield step('push', '--porcelain', 'origin', 'second:'+dest, 'second:refs/tags/stable')
    assert r.setup('-C', '../peer', 'rev-parse', dest) == r.setup('rev-parse', 'second')
    assert r.setup('-C', '../peer', 'rev-parse', 'stable') == r.setup('rev-parse', 'first')
    yield step('push', '--porcelain', 'origin', 'first:'+dest)
    assert r.setup('-C', '../peer', 'rev-parse', dest) == r.setup('rev-parse', 'second')
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_lease_alias(r, plumbing):
    dest = 'refs/remotes/nested/pub/HEAD'
    old = lease_peer(r, dest)
    command = ('send-pack', '--helper-status') if plumbing else ('push', '--porcelain')
    target = '../peer' if plumbing else 'origin'
    for source in ('main', ''):
        yield step(*command, '--force-with-lease=nested/pub:base', target, source+':'+dest)
        assert r.setup('-C', '../peer', 'rev-parse', dest) == old
    yield step(*command, '--force-with-lease=nested/pub:published', target, 'base:'+dest)
    assert r.setup('-C', '../peer', 'rev-parse', dest) == r.setup('rev-parse', 'base')


def push_lease_precedence(r):
    dest = 'refs/remotes/pub/HEAD'
    old = lease_peer(r, dest)
    short, full = '--force-with-lease=pub:', '--force-with-lease='+dest+':published'
    yield step('push', '--porcelain', short, full, 'origin', 'main:'+dest)
    assert r.setup('-C', '../peer', 'rev-parse', dest) == old
    assert (r.root / 'seen').read_bytes() == b''
    yield step('push', '--porcelain', full, short, 'origin', 'main:'+dest)
    assert r.setup('-C', '../peer', 'rev-parse', dest) == r.setup('rev-parse', 'main')


def push_long_values(r):
    upstream_peer(r)
    r.setup('-C', '../peer', 'config', 'receive.advertisePushOptions', 'true')
    r.write('../peer/hooks/pre-receive', b'''#!/bin/sh
cat >/dev/null
echo "$GIT_PUSH_OPTION_COUNT:$GIT_PUSH_OPTION_0:$GIT_PUSH_OPTION_1" >>options
''').chmod(0o755)
    yield step('push', '--po', '--pu=left=right', 'origin', '--pu', '--dr', 'main:topic')
    yield step('push', '--po', '--pu=x', '--no-pu', '-o--end-of-options',
               'origin', '--pu=--no-veri', 'main:other')
    assert (r.base / 'peer/options').read_bytes() == (
        b'2:left=right:--dr\n2:--end-of-options:--no-veri\n')


def push_long_verify(r):
    upstream_peer(r)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >>seen\nexit 1\n').chmod(0o755)
    for verify in ('--veri', '--no-no-veri', '--no-no-verify'):
        yield step('push', '--po', '--no-verify', verify, 'origin', 'main:blocked')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    assert len((r.root / 'seen').read_bytes().splitlines()) == 3
    yield step('push', '--po', '--no-veri', 'origin', 'main:topic')
    assert r.setup('rev-parse', 'origin/topic') == r.setup('rev-parse', 'HEAD')


def push_long_ambiguous(r, plumbing):
    upstream_peer(r)
    r.write('receiver', b'#!/bin/sh\ntouch contacted\nexit 7\n').chmod(0o755)
    if plumbing:
        command, dest = 'send-pack', '../peer'
        flags = ('--st', '--no-st', '--re=origin', '--no-re', '--f', '--he=yes')
    else:
        command, dest = 'push', 'origin'
        flags = ('--rec=no', '--s', '--ver', '--no-v', '--no-n', '--no-d', '--po=1', '--no-pu=x')
    for flag in flags:
        yield step(command, '--exec=./receiver', dest, flag, 'main:topic')
        assert not (r.root / 'contacted').exists()
    assert not r.setup('-C', '../peer', 'for-each-ref')


def push_long_strict(r):
    upstream_peer(r)
    r.env['GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS'] = 'true'
    for flag in ('--po', '--fo', '--no-ver', '--pu=value'):
        yield step('push', flag, 'origin', 'main:blocked')
    yield step('send-pack', '--hel', '../peer', 'main:blocked')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    yield step('push', '--force', '--porcelain', 'origin', 'main:ok')
    assert r.setup('rev-parse', 'origin/ok') == r.setup('rev-parse', 'HEAD')


def push_long_literal(r):
    upstream_peer(r)
    r.setup('update-ref', 'refs/heads/--dry', 'HEAD')
    yield step('push', '--po', '--dr', 'origin', '--no-dr', '--end-of-options', '--dry')
    assert r.setup('-C', '../peer', 'rev-parse', 'refs/heads/--dry') == r.setup('rev-parse', 'HEAD')
    yield step('send-pack', '--hel', '../peer', '--end-of-options', '--dry:refs/heads/next')
    assert r.setup('-C', '../peer', 'rev-parse', 'next') == r.setup('rev-parse', 'HEAD')


def send_long_remote(r):
    upstream_peer(r)
    yield step('send-pack', '--rem=origin', '--hel', '--std', '../peer', data=b'main:topic\n')
    assert r.setup('rev-parse', 'origin/topic') == r.setup('rev-parse', 'HEAD')
    yield step('send-pack', '--rem', 'origin', '--no-rem', '--hel', '--stateless-rpc',
               '--no-stat', '--std', '--no-std', '../peer', 'main:extra', data=b'main:unused\n')
    assert r.setup('-C', '../peer', 'rev-parse', 'extra') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('for-each-ref', 'refs/remotes/origin/extra')
    assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/unused')


def push_single_dash(r, flag, command='push', early=False):
    upstream_peer(r)
    peer = '../peer'
    rival = r.setup('commit-tree', 'HEAD^{tree}', '-m', 'independent').strip().decode()
    r.setup('push', '-q', peer, rival+':refs/heads/main')
    # Without push-options support, an accidental -f -o cluster can fail before
    # the receiver exposes the unintended forced update.
    push_option_receipt(r, peer)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    args = [peer, 'main']
    args.insert(0 if early else len(args), flag)
    yield step(command, *args)
    assert r.setup('-C', peer, 'rev-parse', 'main').strip().decode() == rival
    assert not (r.root/'seen').exists()
    assert not (r.root/peer/'input').exists() and not (r.root/peer/'receipt').exists()
    r.setup('-C', peer, 'fsck', '--strict')


def push_typo_literals(r, case):
    upstream_peer(r)
    peer = '../peer'
    push_option_receipt(r, peer)
    if case in ('dash', 'end'):
        r.setup('update-ref', 'refs/heads/-force', 'HEAD')
        stop = '--' if case == 'dash' else '--end-of-options'
        yield step('push', peer, stop, '-force')
        assert (r.root/peer/'receipt').read_bytes() == b'0||\n'
    else:
        args, value = {
            'next': (['-o', '-force'], b'-force'),
            'long': (['--push-option', '-follow-tags'], b'-follow-tags'),
            'tail': (['-qforce'], b'rce'),
            'attached': (['-o-force'], b'-force'),
            'short': (['-fo', '-no-verify'], b'-no-verify'),
            'help': (['-o', '--help-all'], b'--help-all'),
            'other': (['-fodata'], b'data'),
        }[case]
        yield step('push', *args, peer, 'main')
        assert (r.root/peer/'receipt').read_bytes() == b'1|'+value+b'|\n'
    target = 'refs/heads/-force' if case in ('dash', 'end') else 'refs/heads/main'
    assert r.setup('-C', peer, 'rev-parse', target) == r.setup('rev-parse', 'HEAD')
    r.setup('-C', peer, 'fsck', '--strict')


def push_option_help(r, case):
    upstream_peer(r)
    r.write('receiver', b'#!/bin/sh\ntouch contacted\nexit 9\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch seen\n').chmod(0o755)
    if case == 'completion':
        yield step('push', '--git-completion-helper')
        yield step('push', '--git-completion-helper-all')
    elif case == 'single':
        yield step('push', '-h')
        yield step('push', '--help-all')
    else:
        for flag in {
            'cluster': ['-qh', '-hf', '-nhq'],
            'late': ['--help', '--help-all', '-h'],
            'errors': ['--unknown=value', '-nz', '--fo', '--ver', '--no-'],
        }[case]:
            yield step('push', '--exec=./receiver', 'origin', 'main', flag)
    assert not (r.root/'contacted').exists() and not (r.root/'seen').exists()
    assert not r.setup('-C', '../peer', 'for-each-ref')


def push_short_flags(r):
    upstream_peer(r)
    yield step('push', '--porcelain', 'origin', '-qun', 'main:preview')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    yield step('push', '-qfu', 'origin', '--porcelain', 'main:publish')
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/publish\n'
    assert r.setup('rev-parse', '@{u}') == r.setup('rev-parse', 'HEAD')
    yield step('push', '-fnz', 'origin', 'main:blocked')
    assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/blocked')


def push_cluster_value(r):
    upstream_peer(r)
    r.setup('-C', '../peer', 'config', 'receive.advertisePushOptions', 'true')
    r.write('../peer/hooks/pre-receive', b'''#!/bin/sh
cat >/dev/null
echo "$GIT_PUSH_OPTION_COUNT:$GIT_PUSH_OPTION_0:$GIT_PUSH_OPTION_1" >>options
''').chmod(0o755)
    yield step('push', '-qonf', 'origin', '-qo', '--dry-run', 'main')
    assert (r.base / 'peer/options').read_bytes() == b'2:nf:--dry-run\n'
    yield step('push', '-qnoother', 'origin', 'main:preview')
    assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/preview')
    assert (r.base / 'peer/options').read_bytes() == b'2:nf:--dry-run\n'


def push_dash_operand(r):
    upstream_peer(r)
    r.setup('update-ref', 'refs/heads/-', 'HEAD')
    r.setup('update-ref', 'refs/heads/-n', 'HEAD')
    yield step('push', '--porcelain', 'origin', '-')
    yield step('push', '-q', '--', 'origin', '-n')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/-\nrefs/heads/-n\n'


def send_short_flags(r):
    upstream_peer(r)
    yield step('send-pack', '-qnf', '--remote', 'origin', '../peer', 'main:refs/heads/preview')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    yield step('send-pack', '-qfu', '../peer', 'main:refs/heads/blocked')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    yield step('send-pack', '--remote', 'origin', '-qf', '../peer', 'main')
    assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')


def push_verbosity_reset(r):
    upstream_peer(r)
    yield step('push', '-q', '--no-quiet', '--porcelain', 'origin', 'main')
    assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
    yield step('push', '-vv', '--no-verbose', 'origin', 'main')
    for flags in (('-v',), ('-vv',), ('-q', '--no-quiet'), ('-v', '--no-verbose')):
        yield step('send-pack', *flags, '--remote=origin', '../peer', 'main')
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_option_reset(r):
    upstream_peer(r)
    r.setup('config', 'push.pushOption', 'default')
    r.setup('-C', '../peer', 'config', 'receive.advertisePushOptions', 'true')
    r.write('../peer/hooks/pre-receive', b'''#!/bin/sh
cat >/dev/null
echo "$GIT_PUSH_OPTION_COUNT:$GIT_PUSH_OPTION_0" >>options
''').chmod(0o755)
    yield step('push', '-oold', '--no-push-option', 'origin', 'main')
    yield step('push', '-oold', '--no-push-option', '-onew', 'origin', 'main:next')
    assert (r.base/'peer/options').read_bytes() == b'1:default\n1:new\n'
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch ran\nexit 1\n').chmod(0o755)
    yield step('push', '--no-verify', '--verify', 'origin', 'main:blocked')
    assert (r.root / 'ran').exists()
    assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/blocked')


def send_options(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    yield step('send-pack', '--exec=git-receive-pack', '--verbose', '--atomic', '--no-atomic', '../peer', 'main')
    yield step('send-pack', '--all', '../peer', 'main')


def push_config_mirror(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    r.setup('remote', 'add', '--mirror=push', 'peer', '../peer')
    r.setup('update-ref', 'refs/custom/one', 'HEAD')
    yield step('push', '--porcelain', 'peer')
    yield step('push', 'peer', 'main')
    r.setup('config', 'remote.peer.mirror', 'false')
    yield step('push', 'peer', 'main')
    yield step('send-pack', '--mirror', '../peer', 'main')
    yield step('send-pack', '--mirror', '--stdin', '../peer', data=b'main\n')
    yield step('send-pack', '--mirror', '../peer')


def mirror_mapping(r, case):
    upstream_peer(r)
    r.setup('config', '--unset-all', 'remote.origin.fetch')
    peer = '../peer'
    old = r.setup('rev-parse', 'main').strip()
    r.setup('branch', 'private')
    r.setup('tag', 'v1')
    r.setup('push', '-q', peer, 'main', 'main:keep', 'main:gone', 'main:refs/backup/stale')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    new = r.setup('rev-parse', 'main').strip()
    r.setup('branch', 'added')
    initial = {'backup/stale': old, 'heads/gone': old, 'heads/keep': old, 'heads/main': old}
    heads = {'heads/added': new, 'heads/main': new, 'heads/private': old}
    all_refs = {**heads, 'tags/v1': old}
    public = {'heads/added': new, 'heads/main': new, 'heads/keep': old, 'tags/v1': old}
    backup = {'backup/added': new, 'backup/main': new, 'backup/private': old}
    remap = 'refs/heads/*:refs/backup/*'
    omit = ['^refs/heads/private', '^refs/heads/keep']
    if case in ('follow', 'follow-exclude'):
        r.setup('tag', '-a', 'release', '-m', 'release')
        if case == 'follow':
            backup['tags/release'] = r.setup('rev-parse', 'release').strip()
    specs, expected = {
        'matching': ([':', *omit], public),
        'configured': (['refs/*:refs/*', *omit], public),
        'wildcard': (['refs/*', '^refs/heads/pri*', '^refs/heads/k*'], public),
        'heads': (['refs/heads/*'], heads),
        'negative': (['^refs/heads/keep'], {'heads/keep': old}),
        'tags': (['refs/tags/*', '^refs/heads/*'], {'tags/v1': old, 'heads/main': old,
                                                    'heads/keep': old, 'heads/gone': old}),
        'remap': ([remap], backup),
        'destination': ([remap, '^refs/backup/private', '^refs/heads/keep'],
                        {'backup/added': new, 'backup/main': new, 'heads/keep': old}),
        'fallback': ([':', remap], {**backup, 'tags/v1': old}),
        'prune-fallback': ([':', remap], {**backup, 'tags/v1': old}),
        'prune-shadow': ([remap, 'refs/heads/*:refs/heads/*'], backup),
        'single': (['main:refs/heads/out'], {'heads/out': new}),
        'reserve': ([remap, 'private:refs/backup/main'], {**backup, 'backup/main': old}),
        'delete': ([':gone', ':'], all_refs),
        'prune': ([remap], backup),
        'follow': ([remap], backup),
        'follow-exclude': ([remap, '^refs/tags/release'], backup),
        'missing': (['missing:refs/heads/out'], initial),
        'dry': ([':', *omit], initial),
        'veto': ([':', *omit], initial),
        'atomic': ([':', *omit], public),
        'lease': ([':', *omit], {**public, 'heads/gone': old}),
    }[case]
    for spec in specs:
        r.setup('config', '--add', 'remote.origin.push', spec)
    args = ['--mirror']
    if case == 'configured':
        r.setup('config', 'remote.origin.mirror', 'true')
        args = []
    if case.startswith('prune'):
        args.append('--prune')
    if case == 'atomic':
        args.append('--atomic')
    if case in ('follow', 'follow-exclude'):
        args.append('--follow-tags')
    if case == 'dry':
        args.append('--dry-run')
    if case == 'lease':
        args.extend(['--no-force', '--force-with-lease=gone:'])
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >feed\nexit '+(b'3' if case == 'veto' else b'0')+b'\n').chmod(0o755)
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    yield step('push', '--porcelain', *args, 'origin')
    actual = r.setup('-C', peer, 'for-each-ref', '--format=%(refname) %(objectname)')
    assert actual.splitlines() == [b'refs/'+name.encode()+b' '+oid for name, oid in sorted(expected.items())]
    feed = r.root/'feed'
    sent = r.root/peer/'sent'
    if case == 'missing':
        assert not feed.exists()
    else:
        rows = [line.split() for line in feed.read_bytes().splitlines()]
        deletes = [row[2] for row in rows if row[0] == b'(delete)']
        assert deletes == {
            'prune': [b'refs/backup/stale'],
            'prune-fallback': [b'refs/backup/stale', b'refs/heads/gone', b'refs/heads/keep'],
            'prune-shadow': [b'refs/backup/stale', b'refs/heads/gone', b'refs/heads/keep'],
            'delete': [b'refs/heads/gone'],
        }.get(case, [])
        if case in ('matching', 'configured', 'wildcard', 'atomic', 'dry', 'veto', 'lease'):
            assert [row[2] for row in rows] == [b'refs/heads/main', b'refs/heads/added', b'refs/tags/v1']
    if expected == initial:
        assert not sent.exists()
    else:
        changed = {name for name in initial.keys() | expected.keys() if initial.get(name) != expected.get(name)}
        assert sorted(line.split()[2] for line in sent.read_bytes().splitlines()) == sorted(
            b'refs/'+name.encode() for name in changed)
    r.setup('-C', peer, 'fsck', '--strict')


def mirror_force(r, command, case):
    seed(r)
    base = r.setup('rev-parse', 'main').strip()
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    tip = r.setup('rev-parse', 'main').strip()
    r.setup('tag', 'release')
    r.setup('branch', 'gone')
    peer = '../peer/.git'
    refs = r.setup('rev-parse', '--show-ref-format').decode().strip()
    r.setup('init', '-q', '--bare', '-b', 'main', '--object-format='+r.algo, '--ref-format='+refs, peer)
    r.setup('-C', peer, 'config', 'receive.autogc', 'false')
    r.setup('push', '-q', peer, 'main', 'gone', 'refs/tags/release')
    r.setup('branch', '-D', 'gone')
    r.setup('tag', '-f', 'release', 'main^')
    r.setup('reset', '-q', '--hard', 'main^')
    r.setup('branch', 'added')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >rows\n').chmod(0o755)
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    plumbing = command == 'send-pack'
    args = [] if plumbing else ['--porcelain']
    dest = peer
    specs = []
    if case == 'config':
        r.setup('remote', 'add', '--mirror=push', 'backup', peer)
        dest = 'backup'
        args.append('--no-force')
    elif case in ('cancel', 'cancel-both', 'plus', 'restore'):
        args.append('-f')
        if case == 'cancel-both':
            args.append('--mirror')
        args.append('--no-mirror')
        if case == 'restore':
            args.append('--force')
        specs = ['+main' if case == 'plus' else 'main']
    else:
        args.append('--mirror')
        if not plumbing and case != 'default':
            args.append('--no-force')
        if case == 'lease':
            args.append('--force-with-lease=main:'+tip.decode())
        elif case == 'stale':
            args.append('--force-with-lease=gone:')
        elif case not in ('default', 'plain'):
            args.append('--'+case)
    yield step(command, *args, dest, *specs)
    forced = case in ('force', 'config', 'restore', 'plus') or (case == 'default' and not plumbing)
    if specs:
        forced = forced or plumbing
    rewound = forced or case == 'lease'
    partial = not specs and case not in ('atomic', 'dry-run')
    expected = {'refs/heads/main': base if rewound else tip,
                'refs/tags/release': base if forced and not specs else tip,
                'refs/heads/gone': None if partial and case != 'stale' else tip,
                'refs/heads/added': base if partial else None}
    actual = r.setup('-C', peer, 'for-each-ref', '--format=%(refname) %(objectname)')
    assert actual.splitlines() == [name.encode()+b' '+oid for name, oid in sorted(expected.items()) if oid]
    sent = r.root/peer/'sent'
    updates = {name.encode() for name, oid in expected.items() if oid != (None if name == 'refs/heads/added' else tip)}
    if updates:
        assert {line.split()[2] for line in sent.read_bytes().splitlines()} == updates
    else:
        assert not sent.exists()
    rows = r.root/'rows'
    if plumbing:
        assert not rows.exists()
    else:
        zero = b'0'*len(base)
        feed = []
        if not specs and case == 'prune':
            feed.append([b'(delete)', zero, b'refs/heads/gone', tip])
        if rewound:
            feed.append([b'refs/heads/main', base, b'refs/heads/main', tip])
        if not specs:
            feed.append([b'refs/tags/release', base, b'refs/tags/release', tip])
            feed.append([b'refs/heads/added', base, b'refs/heads/added', zero])
        assert [line.split() for line in rows.read_bytes().splitlines()] == feed
    r.setup('-C', peer, 'fsck', '--strict')


def mirror_deletion(r, veto):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    r.setup('push', '-q', '../peer', 'main', 'main:refs/heads/gone')
    old = r.setup('rev-parse', 'main').strip()
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >rows\nexit '+(b'3' if veto else b'0')+b'\n').chmod(0o755)
    yield step('push', '--porcelain', '--mirror', '../peer')
    assert (r.root/'rows').read_bytes() == b''
    remaining = r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', 'refs/heads/gone')
    assert remaining.strip() == (old if veto else b'')
    assert r.setup('-C', '../peer', 'rev-parse', 'main').strip() == old


def mirror_urls(r):
    seed(r)
    base = r.setup('rev-parse', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    tip = r.setup('rev-parse', 'main')
    peers = ('../first', '../last')
    r.setup('config', 'remote.pair.url', peers[0])
    for peer in peers:
        r.setup('init', '-q', '--bare', '--object-format='+r.algo, peer)
        r.setup('push', '-q', peer, 'main')
        r.setup('config', '--add', 'remote.pair.pushurl', peer)
    r.setup('reset', '-q', '--hard', 'main^')
    r.setup('branch', 'added')
    yield step('push', '--porcelain', '--mirror', '--no-force', 'pair')
    for peer in peers:
        assert r.setup('-C', peer, 'rev-parse', 'main') == tip
        assert r.setup('-C', peer, 'rev-parse', 'added') == base


def mirror_invalid_options(r, command):
    upstream_peer(r)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch unexpected\n').chmod(0o755)
    for flag in ('--unknown=value', '--mirror=yes', '--no-mirror=no', '-fnz'):
        yield step(command, '--mirror', flag, '../peer')
    assert not (r.root/'unexpected').exists()
    assert not r.setup('-C', '../peer', 'for-each-ref')


def mirror_conflicts(r):
    seed(r)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch unexpected\n').chmod(0o755)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    for options in [('--tags',), ('--all',), ('--branches',), ('--delete',), ('--all', '--tags'),
                    ('--delete', '--branches'), ('--delete', '--tags', '--all')]:
        yield step('push', '--mirror', *options, '../peer')
    yield step('push', '--mirror', '../peer', 'main')
    assert not (r.root/'unexpected').exists()
    assert not r.setup('-C', '../peer', 'for-each-ref')


def push_mirror(r):
    seed(r)
    r.setup('clone', '-q', '--bare', '.', '../peer/.git')
    r.setup('-C', '../peer', 'config', 'receive.autogc', 'false')
    r.setup('-C', '../peer', 'branch', 'gone')
    r.setup('branch', 'side')
    r.setup('tag', 'light')
    r.setup('update-ref', 'refs/custom/one', 'HEAD')
    r.setup('commit', '-q', '--allow-empty', '-m', 'second')
    yield step('push', '--mirror', '--porcelain', '--dry-run', '../peer')
    yield step('push', '--atomic', '--mirror', '--porcelain', '../peer')
    assert r.setup('show-ref') == r.setup('-C', '../peer', 'show-ref')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def transfer_disconnect(r):
    import random
    seed(r)
    r.setup('clone', '-q', '--bare', '.', '../peer/.git')
    r.write('../dead', b'#!/bin/sh\nexit 17\n').chmod(0o755)
    head = r.write('.git/FETCH_HEAD', b'old head\n')
    for flag in ('--append', '--no-write-fetch-head', '--dry-run', '--atomic'):
        yield step('fetch', flag, '--upload-pack=../dead', '../peer')
        assert head.read_bytes() == (b'' if flag == '--atomic' else b'old head\n')
    r.write('../advertise', b'#!/bin/sh\ngit-receive-pack --advertise-refs "$@"\nexit 17\n').chmod(0o755)
    # Exceed the socket buffer. A peer that exits after the advertisement
    # must not take the client down with SIGPIPE or trigger a second push.
    r.write('large', random.Random(42).randbytes(512 * 1024))
    r.setup('add', 'large')
    r.setup('commit', '-qm', 'large')
    yield step('push', '--receive-pack=../advertise', '../peer', 'main:lost')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def push_late_exit(r):
    seed(r)
    r.setup('clone', '-q', '--bare', '.', '../peer/.git')
    r.setup('-C', '../peer', 'config', 'receive.autogc', 'false')
    r.setup('remote', 'add', 'up', '../peer')
    r.write('../receiver', b'#!/bin/sh\ngit-receive-pack "$@"\nexit 1\n').chmod(0o755)
    yield step('push', '--atomic', '--receive-pack=../receiver', 'up', 'HEAD:refs/heads/first')
    yield step('push', '--atomic', '--porcelain', '--receive-pack=../receiver', 'up', 'HEAD:refs/heads/second')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def push_physical(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('commit', '--allow-empty', '-qm', 'ancestor')
    r.setup('commit', '--allow-empty', '-qm', 'physical parent')
    parent = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit', '--allow-empty', '-qm', 'tip')
    replacement = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD~3', '-m', 'other').strip().decode()
    r.setup('replace', 'HEAD', replacement)
    yield step('push', '--porcelain', '../sink', 'HEAD^:refs/heads/logical', 'HEAD:refs/heads/actual')
    assert r.setup('-C', '../sink', 'rev-parse', 'logical') == r.setup('rev-parse', 'HEAD^')
    assert r.setup('-C', '../sink', 'rev-parse', 'actual^').strip().decode() == parent
    r.setup('-C', '../sink', 'fsck', '--strict')


def legacy_push_peers(r, urls):
    seed(r)
    for peer in ('first', 'second', 'publish'):
        r.setup('init', '-q', '--bare', '-b', 'main', '--object-format='+r.algo, '../'+peer)
    if urls:
        lines = ''.join('URL: '+url+'\n' for url in urls)
        r.write('.git/remotes/nick', (lines+'Pull: +refs/heads/*:refs/remotes/nick/*\n'
                                     'Push: HEAD:refs/heads/published\n').encode())
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$1 $2" >>seen\ncat >/dev/null\n').chmod(0o755)


def push_series(r, urls=('first', 'missing', 'second')):
    legacy_push_peers(r, ())
    r.setup('remote', 'add', 'pair', '../first')
    for peer in urls:
        r.setup('config', '--add', 'remote.pair.pushurl', '../'+peer)


def receiver_programs(r):
    push_series(r, ('first', 'second'))
    for name in ('a', 'b', 'with space', 'stop'):
        command = 'exit 7' if name == 'stop' else 'exec git-receive-pack "$@"'
        r.write(name, ('#!/bin/sh\necho "'+name+' $1" >>seen\n'+command+'\n').encode()).chmod(0o755)
    r.setup('remote', 'add', 'last', '../publish')
    r.setup('config', 'remotes.all', 'pair last')


def push_receiver_first(r):
    receiver_programs(r)
    r.setup('config', 'remote.last.receivepack', './stop')
    r.setup('config', '--add', 'remote.last.receivepack', './b')
    yield step('push', '--porcelain', 'last', 'main')
    assert (r.root / 'seen').read_bytes() == b'stop ../publish\n'
    assert not r.setup('-C', '../publish', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')
    yield step('push', '--porcelain', '--exec=./a', 'last', 'main')
    assert (r.root / 'seen').read_bytes() == b'stop ../publish\na ../publish\nlast ../publish\n'
    assert r.setup('rev-parse', 'last/main') == r.setup('rev-parse', 'HEAD')


def push_receiver_empty_tail(r):
    receiver_programs(r)
    r.setup('config', 'remote.last.receivepack', './a')
    r.setup('config', '--add', 'remote.last.receivepack', '')
    yield step('push', '--porcelain', 'last', 'main')
    assert (r.root / 'seen').read_bytes() == b'a ../publish\nlast ../publish\n'
    assert r.setup('-C', '../publish', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_receiver_reset(r):
    receiver_programs(r)
    r.setup('config', 'remote.last.receivepack', './a')
    yield step('push', '--receive-pack=./stop', '--no-exec', 'last', 'main')
    yield step('push', '--exec', './stop', '--no-receive-pack', 'last', 'main:out')
    assert (r.root / 'seen').read_bytes() == b'a ../publish\nlast ../publish\n'*2
    assert r.setup('rev-parse', 'last/out') == r.setup('rev-parse', 'HEAD')


def push_receiver_invalid(r):
    receiver_programs(r)
    for key in ('remote.last.receivepack', 'remote.other.receivepack'):
        yield step('-c', key, 'push', '--exec=./a', 'last', 'main')
    yield step('-c', 'remote.last.receivepack', 'send-pack', '--remote=last', '--exec=./a', '../publish', 'main')
    assert not (r.root / 'seen').exists()
    assert not r.setup('-C', '../publish', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')


def push_receiver_urls(r):
    receiver_programs(r)
    r.setup('config', 'remote.pair.receivepack', "'./with space'")
    r.setup('config', '--add', 'remote.pair.receivepack', './stop')
    yield step('push', '-u', '--atomic', '--porcelain', 'pair', 'main:out')
    assert (r.root / 'seen').read_bytes() == (b'with space ../first\npair ../first\n'
                                              b'with space ../second\npair ../second\n')
    for peer in ('first', 'second'):
        assert r.setup('-C', '../'+peer, 'rev-parse', 'out') == r.setup('rev-parse', 'HEAD')
    assert r.setup('rev-parse', 'pair/out') == r.setup('rev-parse', 'HEAD')
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/out\n'


def push_receiver_preview(r):
    receiver_programs(r)
    r.setup('config', 'remote.pair.receivepack', './stop')
    yield step('push', '--dry-run', '--porcelain', '--receive-pack=./a', 'pair', 'main')
    assert (r.root / 'seen').read_bytes() == b'a ../first\npair ../first\na ../second\npair ../second\n'
    for peer in ('first', 'second'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')


def push_receiver_group_invalid(r):
    receiver_programs(r)
    yield step('-c', 'remote.last.receivepack', 'push', '--exec=./a', '--porcelain', 'all', 'main')
    assert not (r.root / 'seen').exists()
    assert not r.setup('for-each-ref', 'refs/remotes')
    for peer in ('first', 'second', 'publish'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')


def push_receiver_late_exit(r):
    receiver_programs(r)
    r.write('late', b'#!/bin/sh\necho "late $1" >>seen\ngit-receive-pack "$@"\nexit 7\n').chmod(0o755)
    yield step('push', '--porcelain', '--receive-pack=./late', 'pair', 'main:out')
    assert (r.root / 'seen').read_bytes() == b'late ../first\npair ../first\nlate ../second\npair ../second\n'
    assert r.setup('rev-parse', 'pair/out') == r.setup('rev-parse', 'HEAD')
    for peer in ('first', 'second'):
        assert r.setup('-C', '../'+peer, 'rev-parse', 'out') == r.setup('rev-parse', 'HEAD')


def push_source_failure(r):
    upstream_peer(r)
    r.setup('branch', 'both')
    r.setup('tag', 'both')
    for name in ('missing', 'both'):
        yield step('push', '--porcelain', '../absent', 'main:ok', name+':topic')
    r.setup('remote', 'add', 'broken', '../absent')
    r.setup('config', 'remote.broken.push', 'missing:topic')
    yield step('push', '--porcelain', 'broken')
    r.setup('symbolic-ref', 'HEAD', 'refs/heads/unborn')
    yield step('-c', 'push.default=current', 'push', '--porcelain', '../absent')


def push_source_gate(r, change, args, dest, plumbing=False):
    upstream_peer(r)
    old = r.setup('rev-parse', 'main').strip()
    r.setup('branch', 'topic')
    r.setup('tag', 'mark')
    if 'pointer:refs/heads/out' in args:
        r.setup('symbolic-ref', 'refs/heads/pointer', 'refs/heads/topic')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    if '--prune' in args or '--mirror' in args or ':' in args:
        r.setup('push', '-q', '../peer', 'topic')
    r.write('gate', ('#!/bin/sh\necho start >>calls\n'+change+' || exit 33\n'
                     'exec git-receive-pack "$@"\n').encode()).chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >updates\n').chmod(0o755)
    if plumbing:
        yield step('send-pack', '--helper-status', '--receive-pack=./gate', '../peer', *args)
        assert not (r.root / 'updates').exists()
        expected = r.setup('rev-parse', 'main').strip()
    else:
        opts = [a for a in args if a.startswith('--')]
        specs = [a for a in args if not a.startswith('--')]
        yield step('push', '--porcelain', '--receive-pack=./gate', *opts, 'origin', *specs)
        rows = (r.root / 'updates').read_bytes().splitlines()
        for row in rows:
            fields = row.split()
            if fields[2] == dest.encode():
                assert fields[1] == old
        assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/late', 'refs/tags/late')
        expected = old
    assert (r.root / 'calls').read_bytes() == b'start\n'
    assert r.setup('-C', '../peer', 'rev-parse', dest).strip() == expected
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_source_snapshot(r, mode):
    move = 'git update-ref refs/heads/topic main'
    remove = 'git update-ref -d refs/heads/topic'
    change, args, dest = {
        'move': (move, ['topic:out'], 'refs/heads/out'),
        'delete': (remove, ['topic:refs/heads/out'], 'refs/heads/out'),
        'symbolic': ('git symbolic-ref refs/heads/pointer refs/heads/main', ['pointer:refs/heads/out'], 'refs/heads/out'),
        'tag': ('git update-ref refs/tags/mark main && git tag late', ['--tags'], 'refs/tags/mark'),
        'all': (move+' && git branch late', ['--all'], 'refs/heads/topic'),
        'matching': (move, [':'], 'refs/heads/topic'),
        'prune': (remove, ['--prune', 'refs/heads/*:refs/heads/*'], 'refs/heads/topic'),
        'mirror': (remove, ['--mirror'], 'refs/heads/topic'),
        'send': (move, ['topic:refs/heads/out'], 'refs/heads/out'),
    }[mode]
    yield from push_source_gate(r, change, args, dest, mode == 'send')


def push_source_conflict(r):
    upstream_peer(r)
    r.setup('branch', 'topic')
    r.setup('branch', 'refs/heads/topic')
    yield step('push', '--porcelain', 'origin', 'refs/heads/topic:out')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    r.setup('tag', 'v1')
    r.setup('symbolic-ref', 'refs/heads/pointer', 'refs/tags/v1')
    yield step('push', '--porcelain', 'origin', 'pointer')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    yield step('push', '--porcelain', 'origin', 'pointer:refs/heads/out')
    assert r.setup('-C', '../peer', 'rev-parse', 'out') == r.setup('rev-parse', 'main')


def push_source_head(r):
    upstream_peer(r)
    old = r.setup('rev-parse', 'HEAD')
    r.setup('update-ref', 'refs/tags/HEAD', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >updates\n').chmod(0o755)
    for src, dest in [('HEAD', 'out'), ('@', 'other')]:
        yield step('push', '--porcelain', 'origin', src+':refs/heads/'+dest)
        assert r.setup('-C', '../peer', 'rev-parse', dest) == old
        assert (r.root / 'updates').read_bytes().split()[:2] == [b'refs/tags/HEAD', old.strip()]


def push_destination_claims(r):
    upstream_peer(r)
    r.setup('branch', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    for name in ('refs/tags/pub', 'refs/remotes/pub/HEAD', 'refs/heads/pub'):
        yield step('push', '--porcelain', 'origin', 'topic:'+name, 'main:pub')
        assert not r.setup('-C', '../peer', 'for-each-ref')


def push_destination_alias(r, plumbing):
    upstream_peer(r)
    dest = 'refs/remotes/nested/pub/HEAD'
    r.setup('push', '-q', 'origin', 'main:'+dest)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    cmd = ('send-pack', '--helper-status', '../peer') if plumbing else ('push', '--porcelain', 'origin')
    yield step(*cmd, 'main:nested/pub')
    assert r.setup('-C', '../peer', 'rev-parse', dest) == r.setup('rev-parse', 'main')
    assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/nested/pub')
    yield step(*cmd, ':nested/pub')
    assert not r.setup('-C', '../peer', 'for-each-ref')


def push_receiver_sources(r):
    receiver_programs(r)
    r.setup('config', 'remote.pair.receivepack', './a')
    r.setup('config', 'remote.last.receivepack', './b')
    r.setup('branch', 'both')
    r.setup('tag', 'both')
    for source in ('missing', 'both', 'main:@'):
        yield step('push', '--porcelain', 'all', source)
    assert not (r.root / 'seen').exists()
    for peer in ('first', 'second', 'publish'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')


def push_receiver_group(r):
    receiver_programs(r)
    r.setup('config', 'remote.pair.receivepack', './a')
    r.setup('config', 'remote.last.receivepack', './b')
    yield step('push', '--porcelain', 'all', 'main')
    assert (r.root / 'seen').read_bytes() == (b'a ../first\npair ../first\na ../second\npair ../second\n'
                                              b'b ../publish\nlast ../publish\n')
    for peer in ('first', 'second', 'publish'):
        assert r.setup('-C', '../'+peer, 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_receiver_group_failure(r):
    receiver_programs(r)
    r.setup('config', 'remote.pair.receivepack', './stop')
    r.setup('config', 'remote.last.receivepack', './b')
    yield step('push', '--porcelain', 'all', 'main')
    assert (r.root / 'seen').read_bytes() == b'stop ../first\nb ../publish\nlast ../publish\n'
    for peer in ('first', 'second'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes/pair')
    assert r.setup('rev-parse', 'last/main') == r.setup('rev-parse', 'HEAD')


def push_receiver_group_override(r):
    receiver_programs(r)
    for remote in ('pair', 'last'):
        r.setup('config', 'remote.'+remote+'.receivepack', './stop')
    yield step('push', '--porcelain', '--exec=./a', '--receive-pack=./b', 'all', 'main')
    assert (r.root / 'seen').read_bytes() == (b'b ../first\npair ../first\nb ../second\npair ../second\n'
                                              b'b ../publish\nlast ../publish\n')
    assert r.setup('rev-parse', 'last/main') == r.setup('rev-parse', 'HEAD')


def push_urls_fatal_first(r):
    push_series(r, ('missing', 'first', 'second'))
    config = (r.root / '.git/config').read_bytes()
    yield step('push', '--porcelain', '-u', 'pair', 'main:out')
    assert not (r.root / 'seen').exists()
    assert config == (r.root / '.git/config').read_bytes()
    assert not r.setup('for-each-ref', 'refs/remotes')
    for peer in ('first', 'second'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')


def push_urls_fatal_middle(r):
    push_series(r)
    yield step('push', '--porcelain', '-u', 'pair', 'main:out')
    assert (r.root / 'seen').read_bytes() == b'pair ../first\n'
    assert r.setup('rev-parse', 'pair/out') == r.setup('rev-parse', 'HEAD')
    assert r.setup('config', 'branch.main.remote') == b'pair\n'
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/out\n'
    assert r.setup('-C', '../first', 'rev-parse', 'out') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('-C', '../second', 'for-each-ref')


def push_urls_dry_failure(r):
    push_series(r)
    yield step('push', '--dry-run', '--porcelain', '--atomic', 'pair', 'main')
    assert (r.root / 'seen').read_bytes() == b'pair ../first\n'
    assert not r.setup('for-each-ref', 'refs/remotes')
    for peer in ('first', 'second'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')


def push_legacy_fatal(r):
    legacy_push_peers(r, ('../first', '../missing', '../second'))
    yield step('push', '--porcelain', '-q', 'nick')
    assert (r.root / 'seen').read_bytes() == b'nick ../first\n'
    assert r.setup('rev-parse', 'nick/published') == r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', '../first', 'rev-parse', 'published') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('-C', '../second', 'for-each-ref')


def push_group_url_failure(r):
    push_series(r)
    r.setup('remote', 'add', 'last', '../publish')
    r.setup('config', 'remotes.all', 'pair last')
    yield step('push', '--porcelain', 'all', 'main:out')
    assert (r.root / 'seen').read_bytes() == b'pair ../first\nlast ../publish\n'
    assert not r.setup('-C', '../second', 'for-each-ref')
    for peer, remote in [('first', 'pair'), ('publish', 'last')]:
        assert r.setup('-C', '../'+peer, 'rev-parse', 'out') == r.setup('rev-parse', 'HEAD')
        assert r.setup('rev-parse', remote+'/out') == r.setup('rev-parse', 'HEAD')


def push_group_nested_failure(r):
    push_series(r, ('missing', 'first'))
    r.setup('remote', 'add', 'next', '../second')
    r.setup('remote', 'add', 'last', '../publish')
    r.setup('config', 'remotes.inner', 'pair next')
    r.setup('config', 'remotes.outer', 'inner last')
    yield step('push', '--porcelain', 'outer', 'main')
    assert (r.root / 'seen').read_bytes() == b'next ../second\nlast ../publish\n'
    assert not r.setup('-C', '../first', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes/pair')
    for peer in ('second', 'publish'):
        assert r.setup('-C', '../'+peer, 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_urls_option(r, veto=False):
    push_series(r, ('first', 'second', 'publish'))
    for peer in ('first', 'publish'):
        r.setup('-C', '../'+peer, 'config', 'receive.advertisePushOptions', 'true')
    if veto:
        r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$1 $2" >>seen\ntest "$2" != ../second\n').chmod(0o755)
    yield step('push', '--porcelain', '-o', 'example', 'pair', 'main')
    seen = b'pair ../first\npair ../second\n'
    if veto:
        seen += b'pair ../publish\n'
        assert r.setup('-C', '../publish', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    else:
        assert not r.setup('-C', '../publish', 'for-each-ref')
    assert (r.root / 'seen').read_bytes() == seen
    assert r.setup('-C', '../first', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('-C', '../second', 'for-each-ref')


def push_refused_series(r, group, dry=False):
    push_series(r, ('first', 'second'))
    r.setup('remote', 'add', 'last', '../publish')
    r.setup('config', 'remotes.all', 'pair last')
    for peer in ('second', 'publish'):
        r.setup('-C', '../'+peer, 'config', 'receive.advertisePushOptions', 'true')
    args = ['push', '--porcelain', '-o', 'review']
    if dry:
        args.append('--dry-run')
    yield step(*args, 'all' if group else 'pair', 'main')
    expected = b'pair ../first\n'
    if group:
        expected += b'last ../publish\n'
    assert (r.root/'seen').read_bytes() == expected
    assert not r.setup('for-each-ref', 'refs/remotes/pair')
    for peer in ('first', 'second', 'publish'):
        if peer == 'publish' and group and not dry:
            tip = r.setup('rev-parse', 'main')
            assert r.setup('-C', '../publish', 'rev-parse', 'main') == tip
            assert r.setup('rev-parse', 'last/main') == tip
        else:
            assert not r.setup('-C', '../'+peer, 'for-each-ref')
        r.setup('-C', '../'+peer, 'fsck', '--strict')


def push_child_tracking(r, case):
    from .nested import recursive_push
    next(recursive_push(r))
    track = 'refs/remotes/origin/main'
    old = r.setup('-C', 'sub', 'rev-parse', 'main^')
    new = r.setup('-C', 'sub', 'rev-parse', 'main')
    before = r.setup('rev-parse', 'main^')
    mode = 'check'
    action = ':'
    if case == 'veto':
        action = 'exit 7'
    elif 'unmapped' in case:
        mode = 'only' if case == 'only-unmapped' else 'on-demand'
        r.setup('-C', 'sub', 'config', 'remote.origin.fetch', '+refs/heads/other:refs/remotes/origin/other')
    elif case != 'missing':
        r.setup('-C', 'sub', 'push', '-q', 'origin', 'main')
        move = 'git -C sub update-ref ' + track + ' '
        action = move + 'main^'
        if case == 'delete':
            r.setup('-C', 'sub', 'update-ref', 'refs/remotes/other/old', 'main^')
            action = 'git -C sub update-ref -d ' + track
        elif case == 'packed':
            r.setup('-C', 'sub', 'pack-refs', '--all')
            action += ' && git -C sub pack-refs --all'
        elif case == 'alternate':
            action += ' && git -C sub update-ref refs/remotes/other/tip main'
        elif case == 'advance':
            r.setup('-C', 'sub', 'commit', '--allow-empty', '-qm', 'later')
            action = move + 'main'
        elif case in ('restore', 'late', 'dry-late'):
            r.setup('-C', 'sub', 'update-ref', track, 'main^')
            action = move + 'main'
            if case != 'restore':
                mode = 'on-demand'
    r.write('.git/hooks/pre-push', ('#!/bin/sh\ncat >seen\n' + action + '\n').encode()).chmod(0o755)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    flags = ['--dry-run'] if case.startswith('dry-') else []
    yield step('push', '--recurse-submodules='+mode, *flags, 'origin', 'HEAD:main')
    assert (r.root / 'seen').read_bytes().split()[2] == b'refs/heads/main'
    assert (r.root / 'sub/seen').exists() == ('unmapped' in case)
    sent = case in ('alternate', 'advance', 'restore', 'late')
    expected = r.setup('rev-parse', 'main') if sent else before
    assert r.setup('-C', '../parent.git', 'rev-parse', 'main') == expected
    assert r.setup('rev-parse', 'origin/main') == expected
    child = old if case in ('missing', 'veto', 'dry-unmapped') else new
    assert r.setup('-C', '../child.git', 'rev-parse', 'main') == child


def push_child_sibling(r):
    from .nested import recursive_push
    next(recursive_push(r))
    before = r.setup('rev-parse', 'origin/main')
    r.setup('-C', 'sub', 'push', '-q', 'origin', 'main')
    r.setup('init', '-qb', 'main', 'two')
    r.setup('-C', 'two', 'commit', '--allow-empty', '-qm', 'initial')
    r.setup('submodule', 'add', './two', 'two')
    r.setup('init', '-q', '--bare', '-b', 'main', '../two.git')
    r.setup('-C', 'two', 'remote', 'add', 'origin', '../../two.git')
    r.setup('-C', 'two', 'push', '-q', 'origin', 'main')
    r.setup('-C', 'two', 'commit', '--allow-empty', '-qm', 'next')
    r.setup('commit', '-qam', 'second child')
    r.write('two/.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n'
            b'git -C ../sub update-ref refs/remotes/origin/main main^\n').chmod(0o755)
    yield step('push', '--recurse-submodules=on-demand', 'origin', 'HEAD:main')
    assert (r.root / 'two/seen').read_bytes().split()[2] == b'refs/heads/main'
    assert r.setup('-C', '../two.git', 'rev-parse', 'main') == r.setup('-C', 'two', 'rev-parse', 'main')
    assert r.setup('-C', 'sub', 'rev-parse', 'origin/main') == r.setup('-C', 'sub', 'rev-parse', 'main^')
    assert r.setup('-C', '../parent.git', 'rev-parse', 'main') == before
    assert r.setup('rev-parse', 'origin/main') == before


def recursive_operand(r, case):
    from .nested import recursive_push
    next(recursive_push(r))
    parent, peer = '../parent.git', '../child.git'

    def child(*args):
        return r.setup('-C', 'sub', *args)

    src, dst = 'refs/heads/main', 'refs/heads/release'
    child('config', 'remote.origin.push', 'refs/heads/*:refs/heads/other-*')
    before = child('rev-parse', 'main^')
    tip = child('rev-parse', 'main')
    mapping = src+':'+dst
    flags, specs = [], ['main']
    if case == 'full':
        specs = [src]
    elif case == 'pattern':
        mapping = 'refs/heads/*:refs/heads/release-*'
        dst += '-main'
    elif case in ('force', 'reject'):
        rival = child('commit-tree', 'HEAD^{tree}', '-m', 'independent').strip().decode()
        child('push', '-q', 'origin', rival+':'+dst)
        if case == 'force':
            mapping = '+'+mapping
    elif case == 'ambiguous':
        child('tag', 'main', 'HEAD^')
    elif case == 'short':
        # Resolve the same short destination against two different advertisements.
        dst = 'refs/tags/release'
        child('push', '-q', 'origin', 'HEAD^:'+dst)
        mapping = '+'+src+':release'
    elif case in ('upstream', 'fallback'):
        r.setup('branch', '-u', 'origin/main', 'main')
        r.setup('config', 'push.default', 'upstream')
        r.setup('config', 'branch.main.merge', dst)
        mapping = 'refs/heads/x:refs/heads/y' if case == 'fallback' else None
    elif case == 'plain':
        mapping, dst = None, 'refs/heads/other-main'
    elif case == 'plus':
        specs, dst = ['+main'], src
    elif case == 'explicit':
        dst = 'refs/heads/explicit'
        specs = ['main:'+dst]
    elif case == 'ordered':
        r.setup('config', '--add', 'remote.origin.push', 'refs/heads/*:refs/heads/first-*')
        dst = 'refs/heads/first-main'
    elif case == 'mixed':
        for repo in ('.', 'sub'):
            r.setup('-C', repo, 'branch', 'topic')
        specs = ['topic:refs/heads/topic', '^refs/heads/private*', 'main']
    elif case == 'packed':
        child('pack-refs', '--all')
        r.setup('pack-refs', '--all')
    elif case == 'dry':
        flags.append('--dry-run')
    elif case in ('tags', 'tag'):
        child('tag', 'marker')
        r.setup('tag', 'marker')
        if case == 'tags':
            flags.append('--tags')
        else:
            child('branch', 'marker', 'HEAD^')
            specs = ['tag', 'marker', 'main']
    elif case == 'veto':
        r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\nexit 8\n').chmod(0o755)
    if mapping:
        r.setup('config', '--add', 'remote.origin.push', mapping)
    for repo in (parent, peer):
        r.write(repo+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    mode = 'only' if case == 'only' else 'on-demand'
    yield step('push', '--porcelain', '--recurse-submodules='+mode, *flags, 'origin', *specs)
    sent = case not in ('dry', 'veto', 'reject')
    assert (r.root/peer/'sent').exists() == sent
    assert (r.root/parent/'sent').exists() == (sent and case not in ('only', 'short'))
    if case != 'plain':
        assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/other-main')
    if sent:
        assert r.setup('-C', peer, 'rev-parse', dst) == tip
    if case == 'reject':
        assert r.setup('-C', peer, 'rev-parse', dst).strip().decode() == rival
    if dst != src:
        assert r.setup('-C', peer, 'rev-parse', src) == before
    for repo in (parent, peer):
        r.setup('-C', repo, 'fsck', '--strict')


def operand_exclusion(r, case):
    upstream_peer(r)
    main, dst = 'refs/heads/main', 'refs/heads/saved'
    rival = r.setup('commit-tree', 'HEAD^{tree}', '-m', 'independent').strip().decode()
    r.setup('push', '-q', '../peer', rival+':'+dst)
    mapping = '+'+main+':'+dst
    negative = '^'+main
    extra = []
    if case == 'wildcard':
        negative = '^refs/heads/m*'
    elif case == 'upstream':
        r.setup('config', 'push.default', 'upstream')
        r.setup('config', 'branch.main.remote', 'origin')
        r.setup('config', 'branch.main.merge', 'refs/heads/track')
    elif case == 'destination':
        negative = '^'+dst
    elif case != 'exact':
        mapping = '+refs/heads/*:refs/heads/saved-*'
        if case == 'inverse':
            negative = '^refs/tmp/main'
            extra = ['refs/tmp/*:refs/heads/*']
        elif case == 'matching':
            extra = [':']
        elif case == 'bare':
            extra = ['refs/heads/*']
        elif case == 'source':
            extra = [main]
    for spec in (mapping, *extra, negative):
        r.setup('config', '--add', 'remote.origin.push', spec)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    yield step('push', '--porcelain', 'origin', 'main')
    target = {'upstream': 'refs/heads/track', 'destination': dst, 'forward': dst+'-main'}.get(case, main)
    assert r.setup('-C', '../peer', 'rev-parse', target) == r.setup('rev-parse', 'main')
    if target != dst:
        assert r.setup('-C', '../peer', 'rev-parse', dst).strip().decode() == rival
    r.setup('-C', '../peer', 'fsck', '--strict')


def recursive_selection(r, case):
    from .nested import recursive_push
    next(recursive_push(r))
    parent, peer = '../parent.git', '../child.git'

    def child(*args):
        return r.setup('-C', 'sub', *args)

    old = child('rev-parse', 'main^')
    tip = child('rev-parse', 'main')
    private = child('commit-tree', 'HEAD^{tree}', '-m', 'child only').strip()
    child('branch', 'private', private.decode())
    child('branch', 'topic')
    child('tag', 'local')
    child('push', '-q', 'origin', 'main^:refs/heads/topic', 'main^:refs/heads/keep')
    r.setup('branch', 'extra')
    r.setup('branch', '-u', 'origin/main', 'main')
    r.setup('push', '-q', parent, 'main^:refs/heads/stale')
    mode = 'on-demand'
    flags, specs = [], []
    if case in ('all', 'branches', 'all-only', 'all-dry', 'all-force'):
        flags.append('--branches' if case == 'branches' else '--all')
    elif case == 'configured':
        r.setup('config', 'remote.origin.mirror', 'true')
    elif case.startswith('mirror'):
        flags.append('--mirror')
        if case == 'mirror-map':
            r.setup('config', 'remote.origin.push', 'refs/heads/main:refs/heads/main')
        elif case == 'mirror-objects':
            r.setup('tag', '-am', 'annotation', 'marker')
            r.setup('update-ref', 'refs/data/blob', r.setup('rev-parse', 'HEAD:.gitmodules').strip().decode())
        elif case == 'mirror-veto':
            r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\nexit 3\n').chmod(0o755)
        elif case in ('mirror-check', 'mirror-covered'):
            mode = 'check'
            if case == 'mirror-covered':
                child('push', '-q', 'origin', 'main')
    elif case == 'wildcard':
        specs.append('refs/heads/*:refs/heads/*')
    elif case in ('tags', 'mixed-tags', 'tags-conflict'):
        r.setup('tag', 'marker')
        flags.append('--tags')
        if case == 'mixed-tags':
            specs.append('main')
    elif case in ('current', 'matching', 'upstream'):
        r.setup('config', 'push.default', case)
        if case == 'upstream':
            r.setup('config', 'branch.main.merge', 'refs/heads/target')
    if case.endswith('-only'):
        mode = 'only'
    if case.endswith('-dry'):
        flags.append('--dry-run')
    if case in ('all-force', 'mirror-atomic', 'mirror-prune'):
        flags.append('--'+case.split('-')[1])
    if case in ('conflict', 'tags-conflict'):
        child('config', 'remote.origin.mirror', 'true')
    elif case == 'other':
        child('switch', '-qc', 'other')
        child('config', 'push.default', 'current')
    elif case in ('current', 'configured', 'branches'):
        child('config', 'push.default', 'nothing')
    else:
        # A child default must not enlarge an implicit parent selection.
        child('config', '--add', 'remote.origin.push', 'main:refs/heads/main')
        child('config', '--add', 'remote.origin.push', 'private:refs/heads/unrequested')
    for dest in (parent, peer):
        r.write(dest+'/hooks/pre-receive', b'#!/bin/sh\ncat >>sent\n').chmod(0o755)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >>seen\n').chmod(0o755)
    yield step('push', '--porcelain', '--recurse-submodules='+mode, *flags, 'origin', *specs)
    stopped = case in ('conflict', 'tags-conflict', 'mirror-veto', 'mirror-check') or '--dry-run' in flags
    parent_sent = not stopped and mode != 'only' and case != 'tags'
    assert (r.root/parent/'sent').exists() == parent_sent
    assert (r.root/peer/'sent').exists() == (not stopped and case != 'mirror-covered')
    assert r.setup('-C', peer, 'rev-parse', 'keep') == old
    assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/unrequested', 'refs/heads/other')
    if case == 'wildcard':
        assert r.setup('-C', peer, 'rev-parse', 'private').strip() == private
    else:
        assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/private')
        assert r.setup('-C', peer, 'cat-file', '--batch-check', data=private+b'\n') == private+b' missing\n'
    matching = case in ('all', 'branches', 'all-force', 'all-only', 'configured', 'matching', 'wildcard') or (
        case.startswith('mirror') and case not in ('mirror-covered', 'mirror-map'))
    assert r.setup('-C', peer, 'rev-parse', 'topic') == (tip if matching and not stopped else old)
    if case in ('tags', 'mixed-tags'):
        assert r.setup('-C', peer, 'rev-parse', 'refs/tags/local') == tip
    if case == 'upstream':
        assert r.setup('-C', peer, 'rev-parse', 'target') == tip
    mirrored = '--mirror' in flags or case == 'configured'
    assert bool(r.setup('-C', parent, 'for-each-ref', 'refs/heads/stale')) == (not mirrored or not parent_sent)
    for dest in (peer, parent):
        r.setup('-C', dest, 'fsck', '--strict')


def recursive_hook_order(r, case, veto=False):
    from .nested import recursive_push
    next(recursive_push(r))
    parent, peer = '../parent.git', '../child.git'

    def child(*args):
        return r.setup('-C', 'sub', *args)

    for repo, dest in (('.', parent), ('sub', peer)):
        r.setup('-C', repo, 'push', '-q', 'origin', 'main^:refs/heads/keep')
        r.write(dest+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    mode = 'only' if case == 'only' else 'on-demand'
    flags, specs = [], ['main']
    target = 'refs/heads/unexpected'
    if case in ('delete', 'no-verify'):
        specs.append(':refs/heads/keep')
        if case == 'no-verify':
            flags.append('--no-verify')
    elif case in ('revision', 'atomic'):
        specs.append('main^:'+target)
        if case == 'atomic':
            flags.append('--atomic')
    elif case == 'object':
        specs.append(r.setup('rev-parse', 'main^').strip().decode()+':'+target)
    elif case == 'path':
        specs.append('HEAD:.gitmodules:refs/data/file')
    elif case in ('head', 'alias', 'detached'):
        if case == 'detached':
            child('switch', '-q', '--detach')
        else:
            child('switch', '-qc', 'other')
        specs = ['@:main' if case == 'alias' else 'HEAD:main']
    elif case in ('ambiguous', 'upstream'):
        child('tag', 'main', 'HEAD^')
        if case == 'upstream':
            r.setup('branch', '-u', 'origin/main', 'main')
            r.setup('config', 'push.default', 'upstream')
            r.setup('config', 'branch.main.merge', target)
    elif case == 'remote':
        child('remote', 'rename', 'origin', 'elsewhere')
    elif case == 'tag':
        r.setup('tag', 'mark')
        specs.extend(['tag', 'mark'])
    elif case == 'negative':
        specs.append('^refs/heads/never')
    else:
        r.setup('branch', 'topic')
        specs.append(('+topic:' if case == 'forced' else 'topic:')+target)
        if case == 'dry':
            flags.append('--dry-run')
        elif case == 'configured':
            for spec in specs:
                r.setup('config', '--add', 'remote.origin.push', spec)
            specs = []
        elif case == 'parallel':
            r.setup('config', 'hook.pre-push.jobs', '2')
            pre_push_command(r, 'observe', 'cat >configured; :')
        elif case == 'option':
            for dest in (parent, peer):
                r.setup('-C', dest, 'config', 'receive.advertisePushOptions', 'true')
            flags.extend(['-o', 'data'])
    r.write('.git/hooks/pre-push', b'#!/bin/sh\nprintf "%s\\n" "$@" >args\ncat >seen\nexit '+
            (b'4' if veto else b'0')+b'\n').chmod(0o755)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    yield step('push', '--porcelain', '--recurse-submodules='+mode, *flags, 'origin', *specs)
    if case == 'no-verify':
        assert not (r.root/'args').exists() and not (r.root/'seen').exists()
    else:
        assert (r.root/'args').read_bytes() == b'origin\n../parent.git\n'
        rows = (r.root/'seen').read_bytes().splitlines()
        assert len(rows) == (2 if len(specs) > 1 and case != 'negative' or case == 'configured' else 1)
        assert any(row.split()[1] == r.setup('rev-parse', 'main').strip() for row in rows)
        if case == 'parallel':
            assert (r.root/'configured').read_bytes() == (r.root/'seen').read_bytes()
    assert not (r.root/'sub/seen').exists()
    for dest in (parent, peer):
        assert not (r.root/dest/'sent').exists()
        assert r.setup('-C', dest, 'rev-parse', 'main') == r.setup('-C', dest, 'rev-parse', 'keep')
        assert not r.setup('-C', dest, 'for-each-ref', target, 'refs/data/file', 'refs/tags/mark')
        r.setup('-C', dest, 'fsck', '--strict')


def child_check_exchange(r, case, *, veto=False, status=None, flags=()):
    for args, data in recursive_hook_order(r, case, veto):
        r.setup('config', 'remote.origin.receivepack', './receiver')
        record_push_input(r, status)
        yield step('push', *flags, *args[1:], data=data)
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'received').read_bytes() == (b'0000' if veto else b'')


def child_exclusion_hook(r, create):
    from .nested import recursive_push
    next(recursive_push(r))
    if not create:
        r.setup('-C', 'sub', 'branch', 'skip')
    edit = b'branch skip' if create else b'update-ref -d refs/heads/skip'
    hook = b'''#!/bin/sh
cat >feed
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY
git -C sub '''+edit+b'\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >feed\n').chmod(0o755)
    if not create:
        r.setup('config', 'remote.origin.receivepack', './receiver')
        record_push_input(r)
    yield step('push', '--recurse-submodules=on-demand', 'origin', 'main', '^refs/heads/skip')
    assert (r.root/'feed').read_bytes().split()[1] == r.setup('rev-parse', 'main').strip()
    assert bool(r.setup('-C', 'sub', 'for-each-ref', 'refs/heads/skip')) == create
    assert (r.root/'sub/feed').exists() == create
    if not create:
        assert (r.root/'calls').read_bytes() == b'call\n'
        assert (r.root/'received').read_bytes() == b''
    for repo, peer in (('.', '../parent.git'), ('sub', '../child.git')):
        expected = r.setup('-C', repo, 'rev-parse', 'main' if create else 'main^')
        assert r.setup('-C', peer, 'rev-parse', 'main') == expected
        assert r.setup('-C', repo, 'rev-parse', 'origin/main') == expected
        assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/skip')
        r.setup('-C', peer, 'fsck', '--strict')


def sibling_check_exchange(r, case):
    next(push_child_sibling(r))
    # Both children need checking. Only the second lacks the requested name.
    r.setup('-C', 'sub', 'update-ref', 'refs/remotes/origin/main', 'main^')
    r.setup('-C', 'sub', 'branch', 'topic')
    r.setup('branch', 'topic')
    if case == 'remote':
        r.setup('-C', 'two', 'remote', 'rename', 'origin', 'other')
    peers = ('../parent.git', '../child.git', '../two.git')
    before = [r.setup('-C', peer, 'for-each-ref') for peer in peers]
    for peer in peers:
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\nexit 1\n').chmod(0o755)
    for repo in ('sub', 'two'):
        r.write(repo+'/.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\nexit 1\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >feed\n').chmod(0o755)
    r.setup('config', 'remote.origin.receivepack', './receiver')
    record_push_input(r)
    specs = ['main']
    if case == 'source':
        specs.append('topic:refs/heads/new')
    if case == 'negative':
        specs.append('^refs/heads/topic')
    yield step('push', '--recurse-submodules=on-demand', 'origin', *specs)
    assert (r.root/'feed').read_bytes().split()[1] == r.setup('rev-parse', 'main').strip()
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'received').read_bytes() == b''
    for repo in ('sub', 'two'):
        assert not (r.root/repo/'seen').exists()
        r.setup('-C', repo, 'fsck', '--strict')
    for peer, refs in zip(peers, before):
        assert not (r.root/peer/'input').exists()
        assert r.setup('-C', peer, 'for-each-ref') == refs
        r.setup('-C', peer, 'fsck', '--strict')


def recursive_invalid_source(r, case, mirror=False):
    from .nested import recursive_push
    next(recursive_push(r))
    peers = ('../parent.git', '../child.git')
    for repo, peer in zip(('.', 'sub'), peers):
        r.setup('-C', repo, 'push', '-q', 'origin', 'main^:refs/heads/keep')
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    if case == 'missing':
        specs = ['refs/heads/*:refs/heads/*', '^refs/heads/missing']
    elif case == 'detached':
        for repo in ('.', 'sub'):
            r.setup('-C', repo, 'switch', '-q', '--detach')
        specs = ['HEAD:main']
    elif case == 'alias':
        r.setup('-C', 'sub', 'switch', '-qc', 'other')
        specs = ['@:main']
    else:
        specs = ['main', ':refs/heads/keep' if case == 'delete' else 'main^:refs/heads/old']
    args = ['push', '--recurse-submodules=on-demand']
    if mirror:
        for spec in specs:
            r.setup('config', '--add', 'remote.origin.push', spec)
        args.append('--mirror')
        specs = []
    yield step(*args, 'origin', *specs)
    for peer in peers:
        assert not (r.root/peer/'sent').exists()
        assert r.setup('-C', peer, 'rev-parse', 'main') == r.setup('-C', peer, 'rev-parse', 'keep')
        assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/old')
        r.setup('-C', peer, 'fsck', '--strict')


def recursive_bare(r, selection, mode):
    from .nested import recursive_push
    next(recursive_push(r))
    r.setup('init', '-q', '--bare', '../sink')
    r.write('../sink/hooks/pre-receive', b'#!/bin/sh\ncat >>sent\n').chmod(0o755)
    yield step('-C', '../parent.git', 'push', '--porcelain', '--recurse-submodules='+mode, selection, '../sink')
    if mode == 'only':
        assert not r.setup('-C', '../sink', 'for-each-ref') and not (r.base/'sink/sent').exists()
    else:
        assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'main^')
        assert len((r.base/'sink/sent').read_bytes().splitlines()) == 1
    r.setup('-C', '../sink', 'fsck', '--strict')


def push_recursive_targets(r, case, group=False):
    from .nested import recursive_push
    next(recursive_push(r))
    peers = ['../parent.git', '../next.git']
    r.setup('init', '--bare', '-qb', 'main', peers[1])
    r.setup('push', '-q', peers[1], 'main^:refs/heads/main')
    for path in ('.', 'sub'):
        r.setup('-C', path, 'branch', 'topic')
    if group:
        r.setup('remote', 'add', 'next', peers[1])
        r.setup('-C', 'sub', 'remote', 'add', 'next', '../../child.git')
        r.setup('config', 'remotes.both', 'origin next')
    else:
        for peer in peers:
            r.setup('config', '--add', 'remote.origin.pushurl', peer)
    flags = ['--dry-run'] if case == 'dry' else []
    mode = 'only' if case == 'only' else 'on-demand'
    if case == 'check':
        mode = 'check'
        r.setup('-C', 'sub', 'update-ref', 'refs/remotes/origin/proof', 'main')
    veto = case in ('veto', 'restore', 'packed', 'covered', 'unrelated') or (not group and case != 'check')
    action = {
        'restore': 'git -C sub branch -f topic main^ && git -C sub branch -f topic main',
        'packed': 'git -C sub pack-refs --all',
        'covered': 'git -C sub update-ref refs/remotes/origin/proof main',
        'unrelated': 'git -C sub branch extra',
    }.get(case, ':')
    hook = ('#!/bin/sh\ncat >>seen\necho "$1 $2" >>runs\n'
            'if ! test -e first; then touch first; '+action+' || exit 13; exit '+str(int(veto))+'; fi\n')
    r.write('.git/hooks/pre-push', hook.encode()).chmod(0o755)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >>seen\necho "$1 $2" >>runs\n').chmod(0o755)
    for peer in [*peers, '../child.git']:
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    yield step('push', '--porcelain', *flags, '--recurse-submodules='+mode,
               'both' if group else 'origin', 'topic:main')
    names = ['origin', 'next' if group else 'origin']
    assert (r.root/'runs').read_text().splitlines() == [name+' '+peer for name, peer in zip(names, peers)]
    for index, peer in enumerate(peers):
        sent = case not in ('only', 'dry') and (index == 1 or not veto)
        assert (r.root/peer/'sent').exists() == sent
        assert r.setup('-C', peer, 'rev-parse', 'main') == r.setup('rev-parse', 'main' if sent else 'main^')
    child_sent = case not in ('covered', 'dry', 'check')
    assert (r.root/'../child.git/sent').exists() == child_sent
    assert r.setup('-C', '../child.git', 'rev-parse', 'main') == r.setup(
        '-C', 'sub', 'rev-parse', 'main' if child_sent else 'main^')
    assert not r.setup('-C', '../child.git', 'for-each-ref', 'refs/heads/extra')
    runs = r.root/'sub/runs'
    if case in ('covered', 'check'):
        assert not runs.exists()
    else:
        expected = names[int(veto):] if case == 'dry' else [names[int(veto)]]
        assert runs.read_text().splitlines() == [name+' ../../child.git' for name in expected]


def push_recursive_group_rows(r, rejected, dry=False):
    from .nested import recursive_push
    next(recursive_push(r))
    r.setup('init', '--bare', '-qb', 'main', '../next.git')
    r.setup('remote', 'add', 'next', '../next.git')
    r.setup('-C', 'sub', 'remote', 'add', 'next', '../../child.git')
    r.setup('config', 'remotes.both', 'origin next')
    for path in ('.', 'sub'):
        r.setup('-C', path, 'branch', 'older', 'main^')
    peers = {'origin': '../parent.git', 'next': '../next.git'}
    r.setup('push', '-q', rejected, 'main:refs/heads/older')
    r.setup('update-ref', '-d', 'refs/remotes/'+rejected+'/older')
    for peer in peers.values():
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    flags = ['--dry-run'] if dry else []
    yield step('push', '--porcelain', *flags, '--recurse-submodules=on-demand', 'both', 'main', 'older')
    for name, peer in peers.items():
        sent = r.root/peer/'sent'
        if dry:
            assert not sent.exists()
            assert not r.setup('for-each-ref', 'refs/remotes/'+name+'/older')
            assert r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', 'refs/heads/main') == (
                r.setup('rev-parse', 'main^') if name == 'origin' else b'')
            assert r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', 'refs/heads/older') == (
                r.setup('rev-parse', 'main') if name == rejected else b'')
            continue
        expected = [b'refs/heads/main']
        if name != rejected:
            expected.append(b'refs/heads/older')
            assert r.setup('rev-parse', name+'/older') == r.setup('rev-parse', 'older')
        else:
            assert not r.setup('for-each-ref', 'refs/remotes/'+name+'/older')
        assert sorted(line.split()[2] for line in sent.read_bytes().splitlines()) == expected
        assert r.setup('rev-parse', name+'/main') == r.setup('rev-parse', 'main')
        assert r.setup('-C', peer, 'rev-parse', 'main') == r.setup('rev-parse', 'main')
        assert r.setup('-C', peer, 'rev-parse', 'older') == r.setup(
            'rev-parse', 'main' if name == rejected else 'older')
    assert r.setup('-C', '../child.git', 'rev-parse', 'main') == r.setup(
        '-C', 'sub', 'rev-parse', 'main^' if dry else 'main')


def push_child_mixed(r, mode, flag=None):
    from .nested import recursive_push
    next(recursive_push(r))
    r.setup('branch', 'topic', 'HEAD^')
    r.setup('-C', 'sub', 'branch', 'topic', 'HEAD^')
    r.setup('push', '-q', 'origin', 'main:topic')
    r.setup('update-ref', '-d', 'refs/remotes/origin/topic')
    r.setup('-C', 'sub', 'push', '-q', 'origin', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    flags = [flag] if flag else []
    yield step('push', '--porcelain', *flags, '--recurse-submodules='+mode, 'origin', 'main', 'topic')
    assert (r.root / 'sub/seen').read_bytes().split()[2] == b'refs/heads/main'
    parent = 'main' if mode == 'on-demand' and not flag else 'main^^'
    child = 'main^' if flag == '--dry-run' else 'main'
    assert r.setup('-C', '../parent.git', 'rev-parse', 'main') == r.setup('rev-parse', parent)
    assert r.setup('-C', '../parent.git', 'rev-parse', 'topic') == r.setup('rev-parse', 'main^')
    assert r.setup('-C', '../child.git', 'rev-parse', 'main') == r.setup('-C', 'sub', 'rev-parse', child)


def push_child_only_current(r, dry=False):
    from .nested import recursive_push
    next(recursive_push(r))
    r.setup('push', '-q', 'origin', 'main')
    r.setup('update-ref', 'refs/remotes/origin/main', 'main^')
    r.write('../parent.git/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    flags = ['--dry-run'] if dry else []
    yield step('push', '--porcelain', *flags, '--recurse-submodules=only', 'origin', 'main')
    assert not (r.root / '../parent.git/sent').exists()
    assert r.setup('-C', '../parent.git', 'rev-parse', 'main') == r.setup('rev-parse', 'main')
    assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'main^')
    tip = r.setup('-C', 'sub', 'rev-parse', 'main^' if dry else 'main')
    assert r.setup('-C', '../child.git', 'rev-parse', 'main') == tip
    assert r.setup('-C', 'sub', 'rev-parse', 'origin/main') == tip


def push_child_source(r, case):
    from .nested import recursive_push
    next(recursive_push(r))
    for path in ('.', 'sub'):
        r.setup('-C', path, 'branch', 'topic')
    specs = ['topic:main']
    action = 'git -C sub branch unrelated main^'
    if case == 'packed':
        r.setup('-C', 'sub', 'pack-refs', '--all')
    elif case == 'restore':
        action = 'git -C sub branch -f topic main^ && git -C sub branch -f topic main'
    elif case == 'wildcard':
        specs = ['refs/heads/*:refs/heads/*', '^refs/heads/unrelated']
    elif case in ('tag', 'duplicate'):
        r.setup('-C', 'sub', 'tag', '-am', 'release', 'release')
        r.setup('-C', 'sub', 'config', 'push.followTags', 'true')
        if case == 'duplicate':
            for _ in range(2):
                r.setup('-C', 'sub', 'config', '--add', 'remote.origin.pushurl', '../../child.git')
    elif case == 'multi':
        r.setup('init', '--bare', '-q', '-b', 'main', '../second.git')
        for url in ('../../child.git', '../../second.git'):
            r.setup('-C', 'sub', 'config', '--add', 'remote.origin.pushurl', url)
    r.write('.git/hooks/pre-push', ('#!/bin/sh\ncat >seen\n'+action+'\n').encode()).chmod(0o755)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >>seen\necho ran >>runs\n').chmod(0o755)
    flags = ['--dry-run'] if case == 'dry' else []
    mode = 'only' if case == 'only' else 'on-demand'
    yield step('push', '--porcelain', *flags, '--recurse-submodules='+mode, 'origin', *specs)
    assert (r.root / 'seen').read_bytes()
    assert (r.root / 'sub/runs').read_bytes() == b'ran\n' * (2 if case in ('multi', 'duplicate') else 1)
    child = r.setup('-C', 'sub', 'rev-parse', 'main').strip()
    assert [b'refs/heads/topic', child, b'refs/heads/topic' if case == 'wildcard' else b'refs/heads/main'] in [
        line.split()[:3] for line in (r.root / 'sub/seen').read_bytes().splitlines()]
    for path, peer, sent in [('.', '../parent.git', case not in ('dry', 'only')),
                             ('sub', '../child.git', case != 'dry')]:
        tip = r.setup('-C', path, 'rev-parse', 'main' if sent else 'main^')
        assert r.setup('-C', peer, 'rev-parse', 'main') == tip
        assert r.setup('-C', path, 'rev-parse', 'origin/main') == tip
        assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/unrelated')
    if case == 'multi':
        assert r.setup('-C', '../second.git', 'rev-parse', 'main').strip() == child
    if case in ('tag', 'duplicate'):
        assert r.setup('-C', '../child.git', 'rev-parse', 'release^{}').strip() == child


def push_option_receipt(r, peer, advertise=True):
    if advertise:
        r.setup('-C', peer, 'config', 'receive.advertisePushOptions', 'true')
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\n'
            b'printf "%s|%s|%s\\n" "$GIT_PUSH_OPTION_COUNT" "$GIT_PUSH_OPTION_0" '
            b'"$GIT_PUSH_OPTION_1" >receipt\n').chmod(0o755)


def push_descendants(r, case):
    from .nested import recursive_push
    next(recursive_push(r))
    paths = ['.', 'sub']
    peers = ['../parent.git', '../child.git']
    for depth in range(2, 4 if case == 'deep' else 3):
        parent = paths[-1]
        path = parent+'/nested'
        peer = f'../leaf{depth}.git'
        r.setup('init', '-qb', 'main', path)
        r.setup('-C', path, 'commit', '--allow-empty', '-qm', 'base')
        r.setup('init', '-q', '--bare', '-b', 'main', peer)
        r.setup('-C', path, 'remote', 'add', 'origin', '../'*depth+peer)
        r.setup('-C', path, 'push', '-q', 'origin', 'main')
        r.setup('-C', parent, 'submodule', 'add', './nested', 'nested')
        r.setup('-C', parent, 'config', 'push.recurseSubmodules', 'on-demand')
        paths.append(path)
        peers.append(peer)
    leaf = paths[-1]
    r.setup('-C', leaf, 'commit', '--allow-empty', '-qm', 'leaf')
    for path in reversed(paths[:-1]):
        r.setup('-C', path, 'commit', '-qam', 'include child')
    old = [r.setup('-C', peer, 'rev-parse', 'main') for peer in peers]
    new = [r.setup('-C', path, 'rev-parse', 'main') for path in paths]
    for path in paths:
        r.setup('-C', path, 'branch', 'topic')
        r.write(path+'/.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    action = 'git -C '+leaf+' branch unrelated main^'
    if case == 'restore':
        action = f'git -C {leaf} branch -f topic main^ && git -C {leaf} branch -f topic main'
    elif case == 'packed':
        action = f'git -C {leaf} pack-refs --all'
    elif case == 'covered':
        action = f'git -C {leaf} update-ref refs/remotes/origin/proof main'
    elif case == 'check':
        r.setup('-C', 'sub', 'config', 'push.recurseSubmodules', 'check')
        r.setup('-C', leaf, 'update-ref', 'refs/remotes/origin/proof', 'main')
    elif case == 'veto':
        r.write(leaf+'/.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\nexit 1\n').chmod(0o755)
    elif case == 'absorb':
        r.setup('submodule', 'absorbgitdirs')
    elif case in ('forward', 'local'):
        r.setup('-C', 'sub', 'config', 'push.pushOption', 'from child')
        r.setup('-C', leaf, 'config', 'push.pushOption', 'leaf default')
        for peer in peers:
            push_option_receipt(r, peer)
    r.write('.git/hooks/pre-push', ('#!/bin/sh\ncat >seen\n'+action+'\n').encode()).chmod(0o755)
    mode = 'only' if case == 'only' else 'on-demand'
    flags = ['--dry-run'] if case == 'dry' else []
    if case == 'forward':
        flags.extend(['-o', 'from parent', '-o', 'last'])
    yield step('push', '--porcelain', *flags, '--recurse-submodules='+mode, 'origin', 'topic:main')
    for path, peer, before, after in zip(paths, peers, old, new):
        skip = path == leaf and case in ('covered', 'check')
        seen = r.root/path/'seen'
        if skip:
            assert not seen.exists()
        else:
            assert seen.read_bytes().split() == [b'refs/heads/topic', after.strip(), b'refs/heads/main', before.strip()]
        sent = not skip and case not in ('veto', 'dry') and not (case == 'only' and path == '.')
        expected = after if sent else before
        assert r.setup('-C', peer, 'rev-parse', 'main') == expected
        assert r.setup('-C', path, 'rev-parse', 'origin/main') == expected
        assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/unrelated')
        if case in ('local', 'forward'):
            options = b'0||\n' if path == '.' else b'1|from child|\n'
            assert (r.root/peer/'receipt').read_bytes() == (b'2|from parent|last\n' if case == 'forward' else options)


def push_child_mode(r, mode):
    from .nested import recursive_push
    next(recursive_push(r))
    modifier = '--recurse-submodules=only-is-on-demand'
    args = [modifier]
    if mode == 'reset':
        args = ['--recurse-submodules=only', '--no-recurse-submodules', modifier]
    elif mode == 'repeat':
        args = ['--recurse-submodules=only', modifier, modifier]
    elif mode == 'check':
        args.insert(0, '--recurse-submodules=check')
    elif mode == 'invalid':
        r.setup('config', 'push.recurseSubmodules', 'only-is-on-demand')
        args = ['--no-recurse-submodules']
    elif mode in ('only', 'configured-check'):
        r.setup('config', 'push.recurseSubmodules', mode.removeprefix('configured-'))
    yield step('push', *args, 'origin', 'HEAD:main')
    for src, dest, sent in [('.', '../parent.git', mode not in ('check', 'configured-check', 'invalid')),
                            ('sub', '../child.git', mode in ('only', 'repeat'))]:
        tip = r.setup('-C', src, 'rev-parse', 'HEAD' if sent else 'HEAD^')
        assert r.setup('-C', dest, 'rev-parse', 'main') == tip
        assert r.setup('-C', src, 'rev-parse', 'origin/main') == tip


def push_recursive_signing(r, mode, case):
    from .nested import recursive_push
    next(recursive_push(r))
    parent, child = '../parent.git', '../child.git'
    covered = mode == 'check' and case != 'missing' or case == 'covered'
    if covered:
        r.setup('-C', 'sub', 'push', '-q', 'origin', 'main')
    if case not in ('fallback', 'no-capability'):
        r.setup('-C', parent, 'config', 'receive.certNonceSeed', 'fixture')
    r.setup('config', 'user.signingKey', 'fixture')
    r.setup('config', 'gpg.program', './decline')
    r.write('decline', b'#!/bin/sh\ncat >/dev/null\necho sign >>events\nexit 1\n').chmod(0o755)
    for path, event, veto in (('.git/hooks/pre-push', 'parent', 'veto'),
                              ('sub/.git/hooks/pre-push', 'child', 'child-veto')):
        log = 'events' if event == 'parent' else '../events'
        script = f'#!/bin/sh\ncat >feed\necho {event} >>{log}\n'
        if case == veto:
            script += 'exit 1\n'
        r.write(path, script.encode()).chmod(0o755)
    for dest in (parent, child):
        r.write(dest+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\ntest -z "$GIT_PUSH_CERT"\n').chmod(0o755)
    args = ['--recurse-submodules='+mode]
    if case in ('config', 'reset'):
        r.setup('config', 'push.gpgSign', 'true')
        if case == 'reset':
            args.append('--no-signed')
    elif case in ('optional', 'fallback'):
        args.append('--signed=if-asked')
    else:
        args.append('--signed')
    if case == 'dry':
        args.append('--dry-run')
    if case == 'porcelain':
        args.append('--porcelain')
    yield step('push', *args, 'origin', 'HEAD:main')

    child_hook = not covered and mode != 'check' and case != 'veto'
    child_sent = child_hook and case not in ('child-veto', 'dry')
    parent_sent = mode != 'only' and case in ('fallback', 'reset')
    sign = mode != 'only' and case in ('decline', 'covered', 'config', 'optional', 'porcelain')
    events = ['parent'] + (['child'] if child_hook else []) + (['sign'] if sign else [])
    assert (r.root/'events').read_text().splitlines() == events
    assert (r.root/'feed').read_bytes().split()[2] == b'refs/heads/main'
    assert (r.root/'sub/feed').exists() == child_hook
    assert (r.root/parent/'input').exists() == parent_sent
    assert (r.root/child/'input').exists() == child_sent
    for source, peer, updated in (('.', parent, parent_sent), ('sub', child, covered or child_sent)):
        expected = r.setup('-C', source, 'rev-parse', 'HEAD' if updated else 'HEAD^')
        assert r.setup('-C', peer, 'rev-parse', 'main') == expected
        assert r.setup('-C', source, 'rev-parse', 'origin/main') == expected
        r.setup('-C', peer, 'fsck', '--strict')


def push_child_signing(r, mode, case):
    from .nested import recursive_push
    next(recursive_push(r))
    parent, child = '../parent.git', '../child.git'
    if case == 'covered':
        r.setup('-C', 'sub', 'push', '-q', 'origin', 'main')
    if case != 'fallback':
        r.setup('-C', child, 'config', 'receive.certNonceSeed', 'child')
    r.setup('-C', parent, 'config', 'receive.certNonceSeed', 'parent')
    for dest in (parent, child):
        r.setup('-C', dest, 'config', 'receive.advertisePushOptions', 'true')
        r.write(dest+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\ntest -z "$GIT_PUSH_CERT"\n').chmod(0o755)
    for repo, path, event in (('.', '', 'parent'), ('sub', 'sub/', 'child')):
        r.setup('-C', repo, 'config', 'user.signingKey', event)
        r.setup('-C', repo, 'config', 'gpg.program', './decline')
        log = '../events' if path else 'events'
        hook = f'#!/bin/sh\ncat >feed\necho {event} >>{log}\n'
        if case == event+'-veto':
            hook += 'exit 1\n'
        r.write(path+'.git/hooks/pre-push', hook.encode()).chmod(0o755)
        # Keep the deterministic command, not the timestamp or the receiver nonce.
        signer = f'#!/bin/sh\ntail -1 >command\necho sign-{event} >>{log}\nexit 1\n'
        r.write(path+'decline', signer.encode()).chmod(0o755)
    prefix = []
    if case == 'override':
        prefix = ['-c', 'push.gpgSign=true']
    else:
        policy = 'if-asked' if case in ('optional', 'fallback') else 'true'
        r.setup('-C', 'sub', 'config', 'push.gpgSign', policy)
        if case == 'reset':
            prefix = ['-c', 'push.gpgSign=false']
    flags = ['--recurse-submodules='+mode]
    if case in ('override', 'unsigned'):
        flags.append('--no-signed')
    elif case == 'both':
        flags.append('--signed')
    elif case in ('dry', 'porcelain', 'no-verify'):
        flags.append('--dry-run' if case == 'dry' else '--'+case)
    elif case == 'option':
        flags.extend(['-o', 'review'])
    yield step(*prefix, 'push', *flags, 'origin', 'HEAD:main')

    parent_hook = case != 'no-verify'
    child_hook = case not in ('parent-veto', 'covered')
    sign = child_hook and case not in ('child-veto', 'dry', 'fallback', 'reset')
    events = (['parent'] if parent_hook else []) + (['child'] if child_hook else [])
    if sign:
        events.append('sign-child')
    assert (r.root/'events').read_text().splitlines() == events
    assert (r.root/'feed').exists() == parent_hook
    assert (r.root/'sub/feed').exists() == child_hook
    assert not (r.root/'command').exists()
    assert (r.root/'sub/command').exists() == sign
    if sign:
        old = r.setup('-C', 'sub', 'rev-parse', 'HEAD^').strip()
        new = r.setup('-C', 'sub', 'rev-parse', 'HEAD').strip()
        assert (r.root/'sub/command').read_bytes() == old+b' '+new+b' refs/heads/main\n'
    sent = case in ('fallback', 'reset')
    for source, peer, updated in (('.', parent, mode != 'only' and (sent or case == 'covered')),
                                  ('sub', child, sent)):
        assert (r.root/peer/'input').exists() == updated
        tip = updated or source == 'sub' and case == 'covered'
        expected = r.setup('-C', source, 'rev-parse', 'HEAD' if tip else 'HEAD^')
        assert r.setup('-C', peer, 'rev-parse', 'main') == expected
        assert r.setup('-C', source, 'rev-parse', 'origin/main') == expected
        r.setup('-C', peer, 'fsck', '--strict')


def child_capability_setup(r, feature, case):
    from .nested import recursive_push
    next(recursive_push(r))
    args = ['push', '--recurse-submodules='+('only' if case == 'only' else 'on-demand')]
    r.setup('-C', '../parent.git', 'config', 'receive.advertisePushOptions', 'true')
    if feature in ('signed', 'both'):
        r.setup('-C', 'sub', 'config', 'push.gpgSign', 'true')
        r.setup('-C', 'sub', 'config', 'user.signingKey', 'fixture')
        r.setup('-C', 'sub', 'config', 'gpg.program', './decline')
        r.write('sub/decline', b'#!/bin/sh\necho sign >>../events\nexit 1\n').chmod(0o755)
    if feature in ('option', 'both'):
        if case == 'config':
            r.setup('-C', 'sub', 'config', 'push.pushOption', 'review')
        else:
            args.extend(['-o', 'review'])
    if case in ('dry-run', 'porcelain', 'quiet', 'verbose', 'no-verify'):
        args.append('--'+case)
    for name, path in (('parent', ''), ('child', 'sub/')):
        log = '../events' if path else 'events'
        hook = f'#!/bin/sh\ncat >feed\necho {name} >>{log}\n'
        if case == name+'-veto':
            hook += 'exit 1\n'
        r.write(path+'.git/hooks/pre-push', hook.encode()).chmod(0o755)
        r.write('../'+name+'.git/hooks/pre-receive', b'#!/bin/sh\ncat >input\nexit 1\n').chmod(0o755)
    return [*args, 'origin', 'HEAD:main']


def push_child_capability(r, feature, case):
    yield step(*child_capability_setup(r, feature, case))
    expected = [] if case == 'no-verify' else ['parent']
    if case != 'parent-veto':
        expected.append('child')
    assert (r.root/'events').read_text().splitlines() == expected
    for name, repo in (('parent', '.'), ('child', 'sub')):
        peer = '../'+name+'.git'
        old = r.setup('-C', repo, 'rev-parse', 'HEAD^').strip()
        new = r.setup('-C', repo, 'rev-parse', 'HEAD').strip()
        feed = r.root/repo/'feed'
        if name in expected:
            assert feed.read_bytes().split()[1:] == [new, b'refs/heads/main', old]
        else:
            assert not feed.exists()
        assert not (r.root/peer/'input').exists()
        assert r.setup('-C', peer, 'rev-parse', 'main').strip() == old
        assert r.setup('-C', repo, 'rev-parse', 'origin/main').strip() == old
        r.setup('-C', peer, 'fsck', '--strict')


def push_child_options(r, mode):
    from .nested import recursive_push
    next(recursive_push(r))
    args = ['--recurse-submodules=on-demand']
    parent = b'0||\n'
    child = b'1|child|\n'
    r.setup('-C', 'sub', 'config', 'push.pushOption', 'child')
    if mode == 'reset':
        for value in ('', 'last'):
            r.setup('-C', 'sub', 'config', '--add', 'push.pushOption', value)
        child = b'1|last|\n'
    elif mode == 'local':
        r.setup('-C', 'sub', 'config', '--add', 'push.pushOption', 'two words')
        child = b'2|child|two words\n'
    elif mode == 'override':
        args.extend(['-o', 'explicit'])
        parent = child = b'1|explicit|\n'
    elif mode == 'inherited':
        r.setup('config', 'push.pushOption', 'parent')
        parent = child = b'1|parent|\n'
    elif mode == 'only':
        r.setup('-C', 'sub', 'config', 'push.recurseSubmodules', 'only')
    elif mode == 'dry':
        args.append('--dry-run')
    for peer in ('../child.git', '../parent.git'):
        push_option_receipt(r, peer, mode != 'unsupported' or peer == '../parent.git')
    yield step('push', *args, 'origin', 'HEAD:main')
    sent = mode not in ('dry', 'unsupported')
    for src, peer, expected in [('sub', '../child.git', child), ('.', '../parent.git', parent)]:
        receipt = r.root / peer / 'receipt'
        if sent:
            assert receipt.read_bytes() == expected
        else:
            assert not receipt.exists()
        tip = r.setup('-C', src, 'rev-parse', 'HEAD' if sent else 'HEAD^')
        assert r.setup('-C', peer, 'rev-parse', 'main') == tip
        assert r.setup('-C', src, 'rev-parse', 'origin/main') == tip


def push_child_url_failure(r):
    from .nested import recursive_push
    # Stop after setup, before the fixture's first push.
    next(recursive_push(r))
    for url in ('../../missing', '../../child.git'):
        r.setup('-C', 'sub', 'config', '--add', 'remote.origin.pushurl', url)
    yield step('push', '--porcelain', '--recurse-submodules=on-demand', 'origin', 'HEAD:main')
    for src, dest in [('.', '../parent.git'), ('sub', '../child.git')]:
        before = r.setup('-C', src, 'rev-parse', 'HEAD^')
        assert r.setup('-C', src, 'rev-parse', 'origin/main') == before
        assert r.setup('-C', dest, 'rev-parse', 'main') == before


def push_urls_signed(r):
    push_series(r, ('first', 'second'))
    yield step('push', '--porcelain', '--signed=yes', 'pair', 'main')
    assert (r.root / 'seen').read_bytes() == b'pair ../first\n'
    assert not r.setup('for-each-ref', 'refs/remotes')
    for peer in ('first', 'second'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')


def push_legacy_partial_alias(r):
    legacy_push_peers(r, ('../first', '../second'))
    r.setup('config', 'url.../publish.pushInsteadOf', '../first')
    yield step('remote', 'get-url', '--all', 'nick')
    yield step('remote', 'get-url', '--push', '--all', 'nick')
    yield step('remote', 'show', 'nick')
    yield step('push', '--porcelain', 'nick')
    assert (r.root / 'seen').read_bytes() == b'nick ../publish\n'
    assert r.setup('-C', '../publish', 'rev-parse', 'published') == r.setup('rev-parse', 'HEAD')
    assert r.setup('rev-parse', 'nick/published') == r.setup('rev-parse', 'HEAD')
    for peer in ('first', 'second'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')


def push_legacy_alias_order(r):
    legacy_push_peers(r, ('../first', '../second'))
    r.setup('config', 'remote.nick.pushurl', 'write')
    r.setup('config', 'url.../first.insteadOf', 'write')
    r.setup('config', 'url.../publish.pushInsteadOf', '../second')
    yield step('remote', 'get-url', '--push', '--all', 'nick')
    yield step('push', '--porcelain', 'nick', 'main')
    assert (r.root / 'seen').read_bytes() == b'nick ../first\nnick ../publish\n'
    assert not r.setup('-C', '../second', 'for-each-ref')
    for peer in ('first', 'publish'):
        assert r.setup('-C', '../'+peer, 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_legacy_reset(r):
    legacy_push_peers(r, ('../first', '', '../second'))
    yield step('ls-remote', '--get-url', 'nick')
    yield step('remote', 'get-url', '--all', 'nick')
    yield step('remote', 'show', 'nick')
    yield step('push', '--porcelain', 'nick', 'main')
    assert (r.root / 'seen').read_bytes() == b'nick ../second\n'
    assert not r.setup('-C', '../first', 'for-each-ref')
    assert r.setup('-C', '../second', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_legacy_split_lists(r):
    legacy_push_peers(r, ('../first', '', 'read'))
    r.setup('config', 'url.../publish.pushInsteadOf', '../first')
    r.setup('config', 'url.../second.insteadOf', 'read')
    r.setup('push', '-q', '../second', 'main:source')
    yield step('remote', 'get-url', 'nick')
    yield step('remote', 'get-url', '--push', 'nick')
    yield step('fetch', '--porcelain', 'nick')
    assert r.setup('rev-parse', 'nick/source') == r.setup('rev-parse', 'HEAD')
    yield step('push', '--porcelain', 'nick', 'main')
    assert r.setup('-C', '../publish', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', '../second', 'for-each-ref', '--format=%(refname)') == b'refs/heads/source\n'
    assert not r.setup('-C', '../first', 'for-each-ref')


def push_legacy_branch_file(r):
    legacy_push_peers(r, ())
    r.write('.git/branches/nick', b'../first#topic\n')
    r.setup('config', 'remote.nick.pushurl', '../publish')
    yield step('remote', 'get-url', 'nick')
    yield step('remote', 'get-url', '--push', 'nick')
    yield step('push', '--porcelain', 'nick')
    assert r.setup('-C', '../publish', 'rev-parse', 'topic') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('-C', '../first', 'for-each-ref')
    assert (r.root / 'seen').read_bytes() == b'nick ../publish\n'


def push_legacy_veto(r):
    legacy_push_peers(r, ('../first', '../second'))
    r.setup('config', 'url.../publish.pushInsteadOf', '../second')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$2" >>seen\nexit 1\n').chmod(0o755)
    yield step('push', '--porcelain', '-u', 'nick', 'main')
    assert (r.root / 'seen').read_bytes() == b'../publish\n'
    assert not r.setup('for-each-ref', 'refs/remotes')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    for peer in ('first', 'second', 'publish'):
        assert not r.setup('-C', '../'+peer, 'for-each-ref')


def send_legacy_membership(r):
    legacy_push_peers(r, ('../first', 'read'))
    r.setup('config', 'url.../second.insteadOf', 'read')
    r.setup('config', 'url.../publish.pushInsteadOf', 'read')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, 'nick')
    for target in ('nick', '../publish'):
        yield step('send-pack', '--remote=nick', '--helper-status', target, 'main')
        assert not r.setup('-C', target, 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')
    yield step('send-pack', '--remote=nick', '--helper-status', '../second', 'main')
    assert r.setup('rev-parse', 'nick/main') == r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', '../second', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('-C', '../first', 'for-each-ref')
    assert not (r.root / 'seen').exists()


def send_legacy_reset(r):
    legacy_push_peers(r, ('../first', '', '../second'))
    yield step('send-pack', '--remote=nick', '--exec=touch contacted; git-receive-pack', '../first', 'main')
    assert not (r.root / 'contacted').exists()
    assert not r.setup('-C', '../first', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')
    yield step('send-pack', '--remote=nick', '--helper-status', '../second', 'main')
    assert r.setup('rev-parse', 'nick/main') == r.setup('rev-parse', 'HEAD')


def push_legacy_rewritten_reset(r):
    legacy_push_peers(r, ('../first', 'reset', '../second'))
    r.setup('config', 'url..insteadOf', 'reset')
    r.setup('config', 'url.../publish.pushInsteadOf', '../first')
    yield step('remote', 'get-url', '--all', 'nick')
    yield step('remote', 'get-url', '--push', '--all', 'nick')
    yield step('send-pack', '--remote=nick', '--helper-status', '../first', 'main')
    assert not r.setup('-C', '../first', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')
    yield step('send-pack', '--remote=nick', '--helper-status', '../second', 'main')
    assert r.setup('rev-parse', 'nick/main') == r.setup('rev-parse', 'HEAD')
    yield step('push', '--porcelain', 'nick', 'main:out')
    assert r.setup('-C', '../publish', 'rev-parse', 'out') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('-C', '../second', 'for-each-ref', 'refs/heads/out')


def push_legacy_alias_reset(r):
    legacy_push_peers(r, ('../first', '../second'))
    r.setup('config', 'url.../publish.pushInsteadOf', '../first')
    r.setup('config', 'url..pushInsteadOf', '../second')
    yield step('remote', 'get-url', '--push', '--all', 'nick')
    yield step('push', '--porcelain', 'nick', 'main')
    assert (r.root / 'seen').read_bytes() == b'nick ../first\nnick ../second\n'
    assert not r.setup('-C', '../publish', 'for-each-ref')
    for peer in ('first', 'second'):
        assert r.setup('-C', '../'+peer, 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_literal_alias_order(r):
    legacy_push_peers(r, ())
    r.setup('config', 'remote.nick.pushurl', '../first')
    r.setup('config', 'url.../publish.pushInsteadOf', 'nick')
    yield step('remote', 'get-url', '--all', '--push', 'nick')
    yield step('push', '--porcelain', 'nick', 'main')
    assert (r.root / 'seen').read_bytes() == b'nick ../first\nnick ../publish\n'
    r.setup('config', 'remote.nick.url', 'nick')
    yield step('remote', 'get-url', '--all', '--push', 'nick')
    yield step('push', '--porcelain', 'nick', 'main:next')
    assert not r.setup('-C', '../publish', 'for-each-ref', 'refs/heads/next')
    assert r.setup('-C', '../first', 'rev-parse', 'next') == r.setup('rev-parse', 'HEAD')


def push_urls(r):
    seed(r)
    for name in ('first', 'last'):
        r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../'+name)
        r.setup('config', '--add', 'remote.pair.pushurl', '../'+name)
    r.setup('config', 'remote.pair.push', 'refs/heads/main:refs/heads/topic')
    yield step('push', '--porcelain', 'pair')
    r.write('../first/hooks/pre-receive', b'#!/bin/sh\nexit 1\n').chmod(0o755)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    yield step('push', '--porcelain', 'pair')
    for name, expected in [('first', 'HEAD^'), ('last', 'HEAD')]:
        assert r.setup('-C', '../'+name, 'rev-parse', 'topic') == r.setup('rev-parse', expected)


def push_negotiate(r, wildcard=False):
    import json
    from pathlib import Path
    from tempfile import TemporaryDirectory
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('remote', 'add', 'up', '../sink')
    r.setup('push', '-q', 'up', 'main:refs/heads/hidden')
    r.setup('-C', '../sink', 'config', 'receive.hideRefs', 'refs/heads/hidden')
    r.setup('config', 'push.negotiate', 'true')
    if wildcard:
        r.setup('branch', 'base/one')
        r.setup('tag', '-am', 'base', 'annotated')
        r.setup('config', 'remote.up.negotiationRestrict', 'tags/annot*')
        r.setup('config', 'remote.up.negotiationInclude', 'refs/heads/base/?n[e]')
    # A second path reuses the blob already present in the hidden base.
    r.write('b', b'first\n')
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'duplicate blob')
    with TemporaryDirectory() as directory:
        trace = Path(directory)/'event'
        r.env['GIT_TRACE2_EVENT'] = str(trace)
        yield step('-c', 'protocol.version=2', 'push', '--porcelain', 'up', 'main')
        del r.env['GIT_TRACE2_EVENT']
        values = {e['key']: e['value'] for e in map(json.loads, trace.read_bytes().splitlines()) if 'key' in e}
        assert int(values['total_rounds']) == 1 and int(values['write_pack_file/wrote']) == 2, values
    r.setup('commit', '--allow-empty', '-qm', 'fallback')
    yield step('-c', 'protocol.version=0', 'push', '--porcelain', 'up', 'main')
    assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    yield step('push', '--porcelain', 'up', ':main')


def push_count(r, count, *args):
    import json
    from pathlib import Path
    from tempfile import TemporaryDirectory
    with TemporaryDirectory() as directory:
        trace = Path(directory)/'event'
        r.env['GIT_TRACE2_EVENT'] = str(trace)
        try:
            yield step(*args)
        finally:
            del r.env['GIT_TRACE2_EVENT']
        events = map(json.loads, trace.read_bytes().splitlines())
        written = [int(e['value']) for e in events if e.get('key') == 'write_pack_file/wrote']
        assert written == [count], written


def push_reuse(r):
    seed(r)
    r.write('z', b'last\n')
    r.write('old/file', b'child\n')
    r.write('old/sub/deep', b'deep\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'boundary')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('push', '-q', '../sink', 'main')
    r.setup('repack', '-adb')
    # Look both ways in tree order. The renamed directory is already complete.
    r.write('b', b'last\n').chmod(0o755)
    r.write('z', b'first\n')
    (r.root/'old').rename(r.root/'moved')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'move')
    yield from push_count(r, 2, 'push', '--porcelain', '../sink', 'main')
    assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    # A blob that is only needed by the intermediate snapshot must still arrive.
    r.write('temp', b'intermediate\n')
    r.setup('add', 'temp')
    r.setup('commit', '-qm', 'middle')
    r.setup('rm', '-q', 'temp')
    r.write('extra', b'last\n')
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'final')
    yield from push_count(r, 5, 'send-pack', '../sink', 'main')
    assert r.setup('-C', '../sink', 'show', 'main^:temp') == b'intermediate\n'
    r.setup('-C', '../sink', 'fsck', '--strict')


def push_sparse_boundary(r):
    r.write('first/file', b'first\n')
    r.write('last/sub/data', b'last\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('push', '-q', '../sink', 'main')
    # New paths can precede the changed directory that proves peer ownership.
    r.write('a', b'first\n')
    r.write('first/new', b'changed\n')
    r.write('last/new', b'changed\n')
    r.write('copy/data', b'last\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'reuse across directories')
    yield from push_count(r, 5, 'push', '--no-thin', '--porcelain', '../sink', 'main')
    assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../sink', 'fsck', '--strict')


def push_late_boundary(r):
    r.write('a/deep/sub/data', b'old payload\n')
    r.write('z/sub/data', b'other payload\n')
    r.write('z/anchor', b'keep\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('push', '-q', '../sink', 'main')
    # z/sub replaces a different tree before the walk reaches a/deep.
    # Excluding just the tree ID would still send its children.
    r.setup('rm', '-qr', 'z/sub')
    (r.root/'a/deep/sub').rename(r.root/'z/sub')
    r.write('a/deep/new', b'new payload\n')
    r.setup('add', '-A')
    r.setup('commit', '-qm', 'replace')
    yield from push_count(r, 6, 'push', '--porcelain', '../sink', 'main')
    assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../sink', 'fsck', '--strict')


def push_gitlink_boundary(r):
    seed(r)
    data = b'not held by the peer\n'
    oid = r.setup('hash-object', '-w', '--stdin', data=data).strip().decode()
    r.setup('update-index', '--add', '--cacheinfo', '160000', oid, 'nested')
    r.setup('commit', '-qm', 'gitlink')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('push', '-q', '../sink', 'main')
    assert r.call(r.git, ['-C', '../sink', 'cat-file', '-e', oid])[0] != 0
    r.write('regular', data)
    r.setup('add', 'regular')
    r.setup('commit', '-qm', 'real blob')
    yield from push_count(r, 3, 'push', '--porcelain', '../sink', 'main')
    assert r.setup('-C', '../sink', 'show', 'main:regular') == data
    r.setup('-C', '../sink', 'fsck', '--strict')


def push_offline_reuse(r):
    seed(r)
    r.write('dir/name', b'payload\n')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('push', '-q', '../sink', 'main')
    r.setup('clone', '-q', '--no-local', '--no-checkout', '--filter=tree:1', '.', '../lazy')
    r.setup('-C', '../lazy', 'remote', 'set-url', 'origin', '../absent')
    entries = r.setup('ls-tree', 'HEAD').replace(b'\ta\n', b'\tb\n').replace(b'\tdir\n', b'\tmoved\n')
    tree = r.setup('-C', '../lazy', 'mktree', '--missing', data=entries).strip().decode()
    tip = r.setup('-C', '../lazy', 'commit-tree', tree, '-p', 'HEAD', '-m', 'move').strip().decode()
    r.setup('-C', '../lazy', 'update-ref', 'HEAD', tip)
    def missing():
        ids = r.setup('-C', '../lazy', '--no-lazy-fetch', 'rev-list', '--objects', '--missing=print', 'HEAD')
        return {line[1:] for line in ids.splitlines() if line.startswith(b'?')}
    expected = set(r.setup('rev-parse', 'HEAD:a', 'HEAD:dir').splitlines())
    assert missing() == expected
    yield from push_count(r, 2, '-C', '../lazy', 'push', '--porcelain', '../sink', 'main')
    assert missing() == expected
    assert r.setup('-C', '../sink', 'rev-parse', 'main').strip().decode() == tip
    r.setup('-C', '../sink', 'fsck', '--strict')


def push_optional_base(r, tree):
    r.write('dir/file', b'old data\n'*100)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'base')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('push', '-q', '../sink', 'main')
    old = r.setup('rev-parse', 'HEAD:dir' if tree else 'HEAD:dir/file').strip().decode()
    r.write('dir/file', b'old data\n'*99+b'new data\n')
    r.setup('commit', '-qam', 'change')
    # Only the receiver still has this old object. Never offer it as a local delta base.
    path = r.root/'.git/objects'/old[:2]/old[2:]
    data = path.read_bytes()
    path.unlink()
    try:
        yield step('push', '--porcelain', '../sink', 'main')
        assert not path.exists()
    finally:
        path.write_bytes(data)
    assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../sink', 'fsck', '--strict')


def push_bitmaps(r):
    import json
    from pathlib import Path
    from tempfile import TemporaryDirectory
    seed(r)
    r.setup('repack', '-adb')
    r.write('b', b'first\n')  # Reuse a blob from the advertised commit under a different name.
    r.setup('add', 'b')
    r.setup('commit', '-qm', 'reuse')
    r.setup('branch', 'topic')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    for name, config, hit in [('default', (), True), ('off', ('push.useBitmaps=false',), False),
                              ('pack-off', ('pack.useBitmaps=false', 'push.useBitmaps=true'), False)]:
        peer = '../'+name+'/.git'
        r.setup('init', '-q', '--bare', '--object-format='+r.algo, peer)
        r.setup('push', '-q', peer, 'HEAD~2:refs/heads/main')
        with TemporaryDirectory() as directory:
            trace = Path(directory)/'event'
            r.env['GIT_TRACE2_EVENT'] = str(trace)
            yield step(*(arg for key in config for arg in ('-c', key)), 'push', '--porcelain', peer, 'main', 'topic')
            del r.env['GIT_TRACE2_EVENT']
            events = [json.loads(line) for line in trace.read_bytes().splitlines()]
            assert any(e.get('key') == 'bitmap/hits' and int(e['value']) > 0 for e in events) == hit
            assert any(e.get('key') == 'write_pack_file/wrote' and int(e['value']) == 3 for e in events)
        assert r.setup('-C', peer, 'rev-parse', 'main', 'topic') == r.setup('rev-parse', 'main', 'topic')
        r.setup('-C', peer, 'fsck', '--strict')
    yield step('-c', 'push.useBitmaps=wrong', 'push', peer, 'main:new')
    assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/new')


def push_prune(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('remote', 'add', 'up', '../sink')
    r.setup('push', '-q', 'up', 'main', 'main:refs/heads/stale', 'main:refs/tmp/stale', 'main:refs/other/keep')
    r.setup('branch', 'topic')
    yield step('push', '--porcelain', '--prune', 'up', ':')
    assert r.setup('-C', '../sink', 'for-each-ref', '--format=%(refname)', 'refs/heads') == b'refs/heads/main\n'
    yield step('push', '--porcelain', '--prune', 'up', 'refs/heads/*:refs/tmp/*')
    assert r.setup('-C', '../sink', 'for-each-ref', '--format=%(refname)', 'refs/tmp', 'refs/other').splitlines() == [
        b'refs/other/keep', b'refs/tmp/main', b'refs/tmp/topic']


def push_one_level_ref(r, mode):
    upstream_peer(r)
    r.setup('config', '--unset-all', 'remote.origin.fetch')
    peer = '../peer'
    tip = r.setup('rev-parse', 'main').strip()
    blob = r.setup('hash-object', '-w', '--stdin', data=b'one level only\n').strip()
    r.setup('update-ref', 'refs/short', blob.decode())
    if mode == 'packed':
        r.setup('pack-refs', '--all')
    args = ['push', '--porcelain']
    specs = ['refs/*:refs/saved/*']
    target = b'refs/saved/heads/main'
    if mode in ('mirror', 'prune'):
        r.setup('push', '-q', peer, 'main')
        r.setup('-C', peer, 'update-ref', 'refs/short', tip.decode())
        args.append('--'+mode)
        specs = [] if mode == 'mirror' else ['refs/*']
        target = b'refs/heads/main'
    elif mode == 'explicit':
        specs = ['refs/short:refs/saved/one']
        target = b'refs/saved/one'
    elif mode == 'identity':
        specs = ['*:*']
        target = b'refs/heads/main'
    elif mode == 'atomic':
        args.append('--atomic')
    elif mode == 'configured':
        r.setup('config', 'remote.origin.push', specs[0])
        specs = []
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >rows\n').chmod(0o755)
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    if mode == 'plumbing':
        yield step('send-pack', '--helper-status', peer, *specs)
        assert not (r.root/'rows').exists()
    else:
        yield step(*args, 'origin', *specs)
        rows = (r.root/'rows').read_bytes().splitlines()
        assert all(line.split()[0] != b'refs/short' or mode == 'explicit' for line in rows)
    sent = (r.root/peer/'sent').read_bytes().splitlines()
    expected = blob if mode == 'explicit' else tip
    assert len(sent) == 1
    if mode in ('mirror', 'prune'):
        assert sent[0].split() == [tip, b'0'*len(tip), b'refs/short']
    else:
        assert sent[0].split() == [b'0'*len(tip), expected, target]
    refs = r.setup('-C', peer, 'for-each-ref', '--format=%(refname) %(objectname)')
    assert refs.split() == [target, expected]
    assert r.setup('rev-parse', 'refs/short').strip() == blob
    if mode != 'explicit':
        assert r.setup('-C', peer, 'cat-file', '--batch-check', data=blob+b'\n') == blob+b' missing\n'
    r.setup('-C', peer, 'fsck', '--strict')


def push_literal_inverse(r, mode):
    upstream_peer(r)
    r.setup('config', '--unset-all', 'remote.origin.fetch')
    peer = '../peer'
    old = r.setup('rev-parse', 'main').strip()
    stale = ['HEAD', 'main', 'heads/main', 'refs/short', 'refs/heads/gone', 'refs/heads/main']
    r.setup('push', '-q', peer, *['main:refs/saved/'+n for n in stale])
    before = {'refs/saved/'+n: old for n in stale}
    r.setup('commit', '--allow-empty', '-qm', 'next')
    tip = r.setup('rev-parse', 'main').strip()
    args = ['--prune']
    specs = ['*:refs/saved/*']
    expected = {'refs/saved/refs/heads/main': tip}
    if mode == 'outside':
        specs = ['heads/*:refs/saved/*']
        expected = {}
    elif mode == 'later':
        specs = ['heads/*:refs/saved/*', 'refs/heads/*:refs/saved/*']
        expected = {'refs/saved/main': tip}
    elif mode == 'shadow':
        specs = ['refs/heads/*:refs/backup/*', '*:refs/saved/*', 'refs/heads/*:refs/saved/*']
        expected = {'refs/backup/main': tip, 'refs/saved/refs/heads/main': old}
    elif mode == 'exclude':
        specs.append('^refs/saved/HEAD')
        expected['refs/saved/HEAD'] = old
    elif mode == 'reserve':
        specs.append('main:refs/saved/main')
        expected['refs/saved/main'] = tip
    elif mode == 'dry':
        args.append('--dry-run')
    elif mode == 'atomic':
        args.append('--atomic')
    elif mode in ('configured', 'mirror', 'mirror-prune'):
        r.setup('config', 'remote.origin.push', specs[0])
        specs = []
        if mode.startswith('mirror'):
            args = ['--mirror'] if mode == 'mirror' else ['--mirror', '--prune']
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >rows\nexit '+(b'1' if mode == 'veto' else b'0')+b'\n').chmod(0o755)
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    yield step('push', '--porcelain', *args, 'origin', *specs)
    rows = (r.root/'rows').read_bytes().splitlines()
    deleted = [line.split()[2].decode() for line in rows if line.startswith(b'(delete) ')]
    assert sorted(deleted) == ([] if mode == 'mirror' else sorted(before.keys()-expected.keys()))
    sent = r.root/peer/'sent'
    if mode in ('dry', 'veto'):
        assert not sent.exists()
        expected = before
    else:
        changed = [n for n in before.keys() | expected.keys() if before.get(n) != expected.get(n)]
        assert sorted(line.split()[2].decode() for line in sent.read_bytes().splitlines()) == sorted(changed)
    refs = r.setup('-C', peer, 'for-each-ref', '--format=%(refname) %(objectname)')
    assert {name.decode(): oid for name, oid in map(bytes.split, refs.splitlines())} == expected
    r.setup('-C', peer, 'fsck', '--strict')


def push_pattern_capture(r, mode):
    upstream_peer(r)
    r.setup('config', '--unset-all', 'remote.origin.fetch')
    peer = '../peer'
    stale = b'refs/heads/gone-copy'
    old = r.setup('rev-parse', 'main').strip()
    r.setup('push', '-q', peer, 'main:'+stale.decode())
    r.setup('commit', '--allow-empty', '-qm', 'next')
    tip = r.setup('rev-parse', 'main').strip()
    r.setup('branch', 'nested/topic')
    r.setup('tag', 'v1')
    main = b'refs/heads/main-copy'
    branch = b'refs/heads/nested/topic-copy'
    tag = b'refs/tags/v1-copy'
    updates = {main, branch, tag}
    spec = '*:*-copy'
    args = []
    if mode == 'partial':
        spec = 'r*:r*-copy'
    elif mode == 'suffix':
        spec = '*main:*main-copy'
        updates = {main}
    elif mode == 'exclude':
        updates.remove(tag)
    elif mode == 'lease':
        args.append('--force-with-lease='+main.decode()+':'+old.decode())
        updates.remove(main)
    elif mode in ('prune', 'atomic', 'protect'):
        args.append('--prune')
        if mode == 'atomic':
            args.append('--atomic')
    elif mode == 'mirror':
        args.append('--mirror')
    elif mode == 'dry':
        args.append('--dry-run')
    specs = [spec]
    if mode in ('configured', 'mirror', 'single'):
        r.setup('config', 'remote.origin.push', spec)
        specs = []
        if mode == 'single':
            specs = ['main']
            updates = {main}
    elif mode == 'exclude':
        specs.append('^'+tag.decode())
    elif mode == 'protect':
        specs.append('^'+stale.decode())
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >rows\nexit '+(b'1' if mode == 'veto' else b'0')+b'\n').chmod(0o755)
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    if mode == 'plumbing':
        yield step('send-pack', '--helper-status', peer, *specs)
        assert not (r.root/'rows').exists()
    else:
        yield step('push', '--porcelain', *args, 'origin', *specs)
        rows = [row.split()[2] for row in (r.root/'rows').read_bytes().splitlines()]
        assert sorted(rows) == sorted(updates | ({stale} if mode in ('prune', 'atomic') else set()))
    sent = r.root/peer/'sent'
    expected = {stale: old}
    if mode in ('dry', 'veto'):
        assert not sent.exists()
    else:
        expected.update(dict.fromkeys(updates, tip))
        if mode in ('prune', 'atomic', 'mirror'):
            del expected[stale]
        commands = [row.split()[2] for row in sent.read_bytes().splitlines()]
        assert sorted(commands) == sorted(updates | (set() if stale in expected else {stale}))
    refs = r.setup('-C', peer, 'for-each-ref', '--format=%(refname) %(objectname)')
    assert dict(row.split() for row in refs.splitlines()) == expected
    r.setup('-C', peer, 'fsck', '--strict')


def push_pattern_operand(r, mode):
    upstream_peer(r)
    old = r.setup('rev-parse', 'main').strip()
    dest = 'refs/heads/tags/main'
    pattern = 'refs/heads/*:tags/*'
    if mode == 'identity':
        pattern, dest = '*:*', 'refs/heads/main'
    elif mode == 'existing':
        pattern, dest = '+refs/heads/*:release-*', 'refs/tags/release-main'
        r.setup('push', '-q', '../peer', 'main:'+dest)
    elif mode == 'tag':
        pattern, dest = 'refs/tags/*:published-*', 'refs/tags/published-v1'
    elif mode == 'exact':
        pattern, dest = 'refs/heads/main:tags/main', 'refs/heads/tags/main'
    r.setup('config', 'remote.origin.push', pattern)
    r.setup('commit', '--allow-empty', '-qm', 'next')
    tip = r.setup('rev-parse', 'main').strip()
    r.setup('tag', 'v1')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >rows\n').chmod(0o755)
    yield step('push', '--porcelain', 'origin', 'v1' if mode == 'tag' else 'main')
    rows = (r.root/'rows').read_bytes().splitlines()
    previous = old if mode == 'existing' else b'0'*len(old)
    assert len(rows) == 1 and rows[0].split()[1:] == [tip, dest.encode(), previous]
    refs = r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname) %(objectname)')
    assert refs.split() == [dest.encode(), tip]
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_pattern_conflict(r, reserved):
    upstream_peer(r)
    r.setup('config', 'remote.origin.push', '+refs/heads/*:release-*')
    tag = 'refs/tags/release-main'
    if not reserved:
        r.setup('push', '-q', '../peer', 'main:refs/heads/release-main', 'main:'+tag)
    before = r.setup('-C', '../peer', 'for-each-ref')
    r.setup('tag', 'v1')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch ran\n').chmod(0o755)
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ntouch sent\n').chmod(0o755)
    earlier = ['v1:'+tag] if reserved else []
    yield step('push', '--porcelain', 'origin', *earlier, 'main')
    assert not (r.root/'ran').exists() and not (r.root/'../peer/sent').exists()
    assert r.setup('-C', '../peer', 'for-each-ref') == before
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_prune_overlap(r, mode):
    upstream_peer(r)
    r.setup('config', '--unset-all', 'remote.origin.fetch')
    peer = '../peer'
    dst = 'refs/heads/gone'
    r.setup('push', '-q', peer, 'main', 'main:'+dst, 'main:refs/heads/remove')
    old = r.setup('rev-parse', 'main').strip()
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    new = r.setup('rev-parse', 'main').strip()
    heads = 'refs/heads/*:refs/heads/*'
    tags = 'refs/tags/*:refs/heads/*'
    save = 'refs/tags/*:refs/saved/*'
    specs = [heads, tags]
    args = ['--prune']
    if mode == 'matching':
        specs = [':', tags]
    elif mode == 'duplicate':
        specs = [heads, heads, tags]
    elif mode == 'explicit':
        specs.append(':'+dst)
    elif mode == 'exclude':
        specs.append('^'+dst)
    elif mode == 'stale':
        args.append('--force-with-lease='+dst+':')
    elif mode == 'dry':
        args.append('--dry-run')
    elif mode in ('shadow', 'shadow-existing', 'mirror', 'mirror-prune'):
        specs.insert(0, save)
        if mode.startswith('mirror'):
            args = ['--mirror'] if mode == 'mirror' else ['--mirror', '--prune']
            for spec in specs:
                r.setup('config', '--add', 'remote.origin.push', spec)
            specs = []
    existing = mode in ('second', 'matching', 'duplicate', 'shadow-existing')
    if existing:
        r.setup('tag', 'gone')
    script = '#!/bin/sh\ncat >rows\n'
    if not existing:
        script += 'git tag gone || exit 2\n'
    if mode == 'restore':
        script += 'git tag -d gone >/dev/null || exit 3\n'
    if mode == 'veto':
        script += 'exit 4\n'
    r.write('.git/hooks/pre-push', script.encode()).chmod(0o755)
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >sent\n').chmod(0o755)
    yield step('push', '--porcelain', *args, 'origin', *specs)
    rows = [line.split() for line in (r.root/'rows').read_bytes().splitlines()]
    deletes = [row[2] for row in rows if row[0] == b'(delete)']
    selected = existing and mode != 'shadow-existing'
    keep = mode in ('exclude', 'stale')
    expected = [b'refs/heads/remove']
    if not selected and not keep:
        expected.insert(0, dst.encode())
    assert deletes == ([] if mode == 'mirror' else expected)
    assert r.setup('for-each-ref', '--format=%(objectname)', 'refs/tags/gone').strip() == (
        b'' if mode == 'restore' else new)
    sent = r.root/peer/'sent'
    if mode in ('veto', 'dry'):
        assert not sent.exists()
        assert r.setup('-C', peer, 'rev-parse', 'main', 'gone', 'remove').splitlines() == [old]*3
    else:
        assert r.setup('-C', peer, 'rev-parse', 'main').strip() == new
        assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/remove')
        gone = r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', dst).strip()
        assert gone == (new if selected else old if keep else b'')
        received = [line.split()[2] for line in sent.read_bytes().splitlines()]
        assert received.count(dst.encode()) == (0 if keep else 1)
        assert (b'refs/saved/gone' in received) == (mode == 'shadow-existing')
    r.setup('-C', peer, 'fsck', '--strict')


def push_prune_hook(r, mode):
    upstream_peer(r)
    dst = 'refs/heads/gone'
    r.setup('push', '-q', '../peer', 'main', 'main:'+dst, 'main:refs/heads/remove')
    old = r.setup('rev-parse', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    new = r.setup('rev-parse', 'main')
    options, specs = {
        'explicit': ([], [':'+dst]),
        'excluded': ([], ['^'+dst]),
        'stale': (['--force-with-lease='+dst+':'+new.strip().decode()], []),
        'unrelated': (['--atomic'], []),
        'veto': ([], []),
        'dry': (['--dry-run'], []),
    }[mode]
    branch = 'other' if mode == 'unrelated' else 'gone'
    hook = '#!/bin/sh\ncat >updates\ngit branch '+branch+' || exit 2\n'
    if mode == 'veto':
        hook += 'exit 5\n'
    r.write('.git/hooks/pre-push', hook.encode()).chmod(0o755)
    yield step('push', '--porcelain', '--prune', *options, 'origin', ':', *specs)
    assert r.setup('rev-parse', 'refs/heads/'+branch) == new
    updates = {line.split()[2] for line in (r.root/'updates').read_bytes().splitlines()}
    assert (dst.encode() in updates) == (mode not in ('excluded', 'stale'))
    assert b'refs/heads/remove' in updates
    peer = lambda ref: r.setup('-C', '../peer', 'for-each-ref', '--format=%(objectname)', ref)
    published = mode not in ('veto', 'dry')
    assert peer('refs/heads/main') == (new if published else old)
    assert peer('refs/heads/remove') == (b'' if published else old)
    assert peer(dst) == (b'' if mode in ('explicit', 'unrelated') else old)
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_exclude(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('remote', 'add', 'up', '../sink')
    for name in ('one', 'two', 'nested/keep', 'drop'):
        r.setup('branch', 'ours/'+name)
    source = 'refs/heads/ours/*'
    mapped = source+':refs/heads/theirs/*'
    yield step('push', '--porcelain', 'up', source)
    yield step('push', '--porcelain', 'up', mapped)
    r.setup('branch', '-d', 'ours/drop', 'ours/nested/keep')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    r.setup('branch', '-f', 'ours/one')
    r.setup('branch', '-f', 'ours/two')
    hook = r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >updates\n')
    hook.chmod(0o755)
    yield step('push', '--atomic', '--porcelain', '--prune', 'up', '^refs/heads/theirs/*/keep', mapped,
               '^refs/heads/theirs/two', '^refs/heads/ours/one')
    assert {line.split()[2] for line in (r.root/'updates').read_bytes().splitlines()} == {
        b'refs/heads/theirs/drop', b'refs/heads/theirs/one'}
    for name, rev in [('one', 'HEAD'), ('two', 'HEAD^'), ('nested/keep', 'HEAD^')]:
        tip = r.setup('rev-parse', rev)
        assert r.setup('-C', '../sink', 'rev-parse', 'theirs/'+name) == tip
        assert r.setup('rev-parse', 'up/theirs/'+name) == tip
    assert not r.setup('-C', '../sink', 'for-each-ref', 'refs/heads/theirs/drop')
    yield step('push', '--porcelain', '--prune', 'up', source, '^refs/heads/ours/nested/keep')
    assert r.setup('-C', '../sink', 'rev-parse', 'ours/nested/keep') == r.setup('rev-parse', 'HEAD^')
    assert not r.setup('-C', '../sink', 'for-each-ref', 'refs/heads/ours/drop')


def push_matching_exclusions(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('remote', 'add', 'up', '../sink')
    r.setup('push', '-q', 'up', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'advance')
    r.setup('config', 'remote.up.receivepack', 'echo ran >>receiver.log; git-receive-pack')
    for bad in ('^', '^refs/heads/*/*', '^refs/heads/main:dst', '^'+r.setup('rev-parse', 'HEAD').strip().decode()):
        yield step('push', 'up', 'main', bad)
        assert not (r.root/'receiver.log').exists()
    for matching in (':', '+:'):
        r.setup('config', '--replace-all', 'remote.up.push', matching)
        r.setup('config', '--add', 'remote.up.push', '^refs/heads/main')
        yield step('push', '--porcelain', 'up')
        assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD^')
    assert (r.root/'receiver.log').read_bytes() == b'ran\nran\n'
    yield step('send-pack', '--helper-status', '../sink', ':', '^refs/heads/*')
    r.setup('tag', '-am', 'release', 'release')
    yield step('push', '--porcelain', '--follow-tags', 'up', 'main', '^refs/tags/*')
    assert not r.setup('-C', '../sink', 'tag')
    yield step('push', '--porcelain', 'up', ':main', '^refs/heads/main')
    assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_pattern_priority(r):
    seed(r)
    r.setup('init', '-q', '--bare', '-b', 'src/a', '--object-format='+r.algo, '../sink')
    r.setup('remote', 'add', 'up', '../sink')
    r.setup('branch', 'src/a')
    r.setup('branch', 'src/b')
    r.setup('push', '-q', 'up', 'src/a', 'main:dst/stale')
    r.setup('commit', '--allow-empty', '-qm', 'explicit')
    first = 'refs/heads/src/*:refs/heads/dst/*'
    second = 'refs/heads/src/*:refs/heads/other/*'
    yield step('push', '--porcelain', '--prune', 'up', ':', first, second, 'main:dst/a', 'main:dst/stale')
    assert not r.setup('-C', '../sink', 'for-each-ref', 'refs/heads/other')
    assert r.setup('-C', '../sink', 'rev-parse', 'dst/a', 'dst/b', 'dst/stale') == r.setup(
        'rev-parse', 'HEAD', 'HEAD^', 'HEAD')
    yield step('push', '--porcelain', 'up', 'main:x', 'main:x', '^refs/heads/x')
    r.setup('config', '--add', 'remote.up.push', first)
    r.setup('config', '--add', 'remote.up.push', '^refs/heads/dst/a')
    yield step('remote', 'show', 'up')
    yield step('remote', 'show', '-n', 'up')
    yield step('send-pack', '--helper-status', '--stdin', '../sink',
               data=b'refs/heads/src/*:refs/heads/new/*\n^refs/heads/new/a\n^refs/heads/dst/*\n')
    assert r.setup('-C', '../sink', 'for-each-ref', '--format=%(refname)', 'refs/heads/new') == b'refs/heads/new/b\n'


def push_follow(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('tag', '-am', 'reachable', 'release')
    r.setup('tag', 'light')
    r.setup('branch', 'published')
    r.setup('commit', '--allow-empty', '-qm', 'later')
    r.setup('tag', '-am', 'unreachable', 'future')
    yield step('push', '--porcelain', '--follow-tags', '../sink', 'published')
    assert r.setup('-C', '../sink', 'tag') == b'release\n'
    yield step('-c', 'push.followTags=true', 'push', '--no-follow-tags', '../sink', 'main')
    assert r.setup('-C', '../sink', 'tag') == b'release\n'
    yield step('-c', 'push.followTags=true', 'push', '../sink', 'main')
    assert r.setup('-C', '../sink', 'tag') == b'future\nrelease\n'


def push_follow_snapshot(r, mode):
    upstream_peer(r)
    r.setup('tag', '-am', 'first', 'early')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('tag', '-am', 'second', 'mark')
    r.setup('tag', 'light')
    if mode == 'nested':
        r.setup('tag', '-am', 'nested', 'outer', 'mark')
    if mode == 'symbolic':
        r.setup('symbolic-ref', 'refs/tags/alias', 'refs/tags/mark')
    if mode == 'packed':
        r.setup('pack-refs', '--all')
    if mode == 'matching':
        r.setup('push', '-q', '../peer', 'main')
    change = {
        'move': 'git update-ref refs/tags/mark refs/tags/early',
        'packed': 'git update-ref -d refs/tags/mark',
        'light': 'git update-ref refs/tags/light refs/tags/early',
        'nested': 'git update-ref refs/tags/outer refs/tags/early',
        'symbolic': 'git symbolic-ref refs/tags/alias refs/tags/early',
    }.get(mode, 'git tag -am late late')
    r.write('gate', ('#!/bin/sh\necho start >>calls\n'+change+' || exit 32\n'
                     'exec git-receive-pack "$@"\n').encode()).chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >updates\n').chmod(0o755)
    options = ['--follow-tags']
    specs = ['main']
    if mode == 'configured':
        r.setup('config', 'push.followTags', 'true')
        options = []
    elif mode == 'matching':
        specs = [':']
    elif mode == 'dry':
        options.append('--dry-run')
    elif mode == 'all':
        options.append('--all')
        specs = []
    elif mode == 'exclude':
        specs.append('^refs/tags/early')
    names = ['early', 'mark']
    if mode == 'exclude':
        names.remove('early')
    if mode in ('nested', 'symbolic'):
        names.append('outer' if mode == 'nested' else 'alias')
    selected = {b'refs/tags/'+n.encode(): r.setup('rev-parse', 'refs/tags/'+n).strip() for n in names}
    yield step('push', '--porcelain', '--receive-pack=./gate', *options, 'origin', *specs)
    assert (r.root / 'calls').read_bytes() == b'start\n'
    rows = [line.split() for line in (r.root / 'updates').read_bytes().splitlines()]
    assert {row[2]: row[1] for row in rows if row[2].startswith(b'refs/tags/')} == selected
    tags = r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname) %(objectname)', 'refs/tags/')
    assert dict(line.split() for line in tags.splitlines()) == ({} if mode == 'dry' else selected)
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_follow_urls(r):
    push_series(r, ('first', 'second'))
    r.setup('tag', '-am', 'early', 'early')
    r.write('gate', b'''#!/bin/sh
if test "$1" = ../first; then git tag -am late late || exit 32; fi
echo "$1" >>calls
exec git-receive-pack "$@"
''').chmod(0o755)
    yield step('push', '--porcelain', '--follow-tags', '--receive-pack=./gate', 'pair', 'main')
    assert (r.root / 'calls').read_bytes() == b'../first\n../second\n'
    assert r.setup('-C', '../first', 'tag') == b'early\n'
    assert r.setup('-C', '../second', 'tag') == b'early\nlate\n'


def push_follow_reservations(r):
    upstream_peer(r)
    r.setup('tag', '-am', 'deleted', 'gone')
    r.setup('tag', '-am', 'added', 'keep')
    r.setup('tag', '-am', 'occupied', 'taken')
    yield step('push', '--porcelain', '--follow-tags', 'origin', ':refs/tags/gone',
               'main:refs/tags/taken', 'main:out')
    assert r.setup('-C', '../peer', 'tag') == b'keep\ntaken\n'
    assert r.setup('-C', '../peer', 'rev-parse', 'taken') == r.setup('rev-parse', 'main')
    assert r.setup('-C', '../peer', 'rev-parse', 'keep') == r.setup('rev-parse', 'keep')


def push_follow_optional(r, target):
    upstream_peer(r)
    r.setup('tag', '-am', 'reachable', 'keep')
    other = r.setup('commit-tree', '-m', 'unrelated', 'HEAD^{tree}').strip().decode()
    r.setup('tag', '-am', 'unrelated', 'other', other)
    missing = other if target else r.setup('rev-parse', 'other').strip().decode()
    path = r.root/'.git/objects'/missing[:2]/missing[2:]
    data = path.read_bytes()
    path.unlink()
    try:
        yield step('push', '--porcelain', '--follow-tags', 'origin', 'main')
        assert not path.exists()
    finally:
        path.write_bytes(data)
    assert r.setup('-C', '../peer', 'tag') == b'keep\n'
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'main')
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_progress(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    yield step('push', '--progress', '--porcelain', '../sink', 'main')
    r.setup('commit', '--allow-empty', '-qm', 'later')
    yield step('push', '--no-progress', '--porcelain', '../sink', 'main')


def push_target_hint(r):
    seed(r)
    r.setup('remote', 'add', 'peer', '.')
    yield step('push', 'peer/topic/part')
    yield step('-c', 'advice.pushRepoLooksLikeRef=false', 'push', 'peer/topic/part')


def push_family(r, case, flags, family):
    from tempfile import NamedTemporaryFile
    upstream_peer(r)
    r.setup('remote', 'set-url', 'origin', 'fixture:peer')
    r.write('../ssh', b'''#!/bin/sh
echo "$*" >>"$SSH_CALLS"
case "$*" in
    *"'peer'") exec git-receive-pack ../peer ;;
    *"'two'") exec git-receive-pack ../two ;;
    *) exit 1 ;;
esac
''').chmod(0o755)
    r.env.update(GIT_SSH='../ssh', GIT_SSH_VARIANT='ssh', GIT_TEST_PROTOCOL_VERSION='0')
    name = 'origin'
    peers = ['peer']
    if case in ('group', 'urls'):
        r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../two')
        peers.append('two')
        if case == 'group':
            name = 'pair'
            r.setup('remote', 'add', 'two', 'fixture:two')
            r.setup('config', 'remotes.pair', 'origin two')
        else:
            for peer in peers:
                r.setup('config', '--add', 'remote.origin.pushurl', 'fixture:'+peer)
    elif case == 'simple':
        r.env['GIT_SSH_VARIANT'] = 'simple'
    elif case == 'veto':
        r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >../veto\nexit 7\n').chmod(0o755)
    elif case == 'v1':
        r.env['GIT_TEST_PROTOCOL_VERSION'] = '1'
    for peer in peers:
        r.write('../'+peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >>updates\n').chmod(0o755)
    with NamedTemporaryFile(mode='r') as calls:
        r.env['SSH_CALLS'] = calls.name
        yield step('push', '--porcelain', *flags, name, 'main', *(['--ipv6'] if case == 'late' else []))
        actual = calls.read().splitlines()
    if case == 'simple':
        assert not actual
    else:
        prefix = '-o SendEnv=GIT_PROTOCOL ' if case == 'v1' else ''
        program = 'custom' if case == 'custom' else 'git-receive-pack'
        expected = [f"{prefix}-{family} fixture {program} '{peer}'" for peer in peers]
        # Native multi-target pushes also preview every URL before publication.
        assert actual == expected or len(peers) > 1 and actual == expected * 2, actual
    if case == 'veto':
        assert (r.base/'veto').read_bytes().startswith(b'refs/heads/main ')
    for peer in peers:
        updates = r.base/peer/'updates'
        if case in ('simple', 'dry', 'veto'):
            assert not updates.exists() and not r.setup('-C', '../'+peer, 'for-each-ref')
        else:
            assert len(updates.read_bytes().splitlines()) == 1
            assert r.setup('-C', '../'+peer, 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
        r.setup('-C', '../'+peer, 'fsck', '--strict')


def push_family_helper(r, family):
    import os
    from tempfile import NamedTemporaryFile
    upstream_peer(r)
    r.setup('remote', 'set-url', 'origin', 'sample::peer')
    r.env['PATH'] = str(r.base) + os.pathsep + r.env['PATH']
    r.write('../git-remote-sample', b'''#!/bin/sh
while IFS= read -r row; do
    echo "$row" >>"$HELPER_CALLS"
    case "$row" in
        capabilities) printf 'option\\nconnect\\n\\n' ;;
        option*) echo ok ;;
        'connect git-receive-pack')
            # The receiver must not borrow objects from the helper's sender.
            unset GIT_DIR GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES
            echo; exec git-receive-pack ../peer ;;
        *) exit 1 ;;
    esac
done
''').chmod(0o755)
    with NamedTemporaryFile(mode='r') as trace:
        r.env['HELPER_CALLS'] = trace.name
        yield step('-c', 'protocol.sample.allow=always', 'push', '--porcelain', '-6', f'--ipv{family}', 'origin', 'main')
        calls = trace.read().splitlines()
    options = ['capabilities', 'option progress false', 'option verbosity 1', f'option family ipv{family}']
    connect = ['connect git-receive-pack']
    assert calls == options + ['option thin true'] + connect, calls
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_family_errors(r, command):
    upstream_peer(r)
    flags = ('--ipv', '--no-ip', '--ipv6=x', '--ipv4=') if command == 'push' else ('-4', '-6', '--ipv4', '--ipv6')
    r.write('../ssh', b'#!/bin/sh\ntouch ../contacted\nexit 1\n').chmod(0o755)
    r.env.update(GIT_SSH='../ssh', GIT_SSH_VARIANT='ssh')
    for flag in flags:
        yield step(command, 'fixture:peer', flag, 'main')
        assert not (r.base/'contacted').exists()


def push_missing_values(r, command):
    upstream_peer(r)
    flags = ['--rece', '--exec', '--push-option']
    flags += ['-o', '-4o', '--repo', '--recurse-submodules'] if command == 'push' else ['--remote']
    for flag in flags:
        yield step(command, '../peer', 'main', flag)
        assert not r.setup('-C', '../peer', 'for-each-ref')


def push_invalid_family(r):
    for flag in ('--no-ipv4', '--no-ipv6'):
        yield step('push', flag)


def push_wrong_name(r):
    r.write('a', b'original\n')
    r.setup('add', 'a')
    r.setup('commit', '-qm', 'good')
    r.setup('branch', 'good')
    seed(r)
    blob = r.setup('rev-parse', 'HEAD:a').strip().decode()
    other = r.setup('rev-parse', 'good:a').strip().decode()
    objects = r.root/'.git/objects'
    target = objects/blob[:2]/blob[2:]
    target.unlink()
    target.write_bytes((objects/other[:2]/other[2:]).read_bytes())
    for strict in ('true', 'false'):
        dest = '../sink-'+strict
        r.setup('init', '-q', '--bare', '--object-format='+r.algo, dest)
        r.setup('-C', dest, 'config', 'receive.fsckObjects', strict)
        yield step('push', '--porcelain', dest, 'main:refs/heads/test', 'good')
        refs = r.setup('-C', dest, 'for-each-ref', '--format=%(refname)')
        assert refs == (b'' if strict == 'true' else b'refs/heads/good\n')


def push_group(r):
    seed(r)
    for name in ('first', 'last'):
        r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../'+name)
        r.setup('remote', 'add', name, '../'+name)
    r.setup('remote', 'add', 'missing', '../missing')
    r.setup('config', 'remotes.pair', 'first last')
    yield step('push', '--atomic', 'pair', 'main')
    yield step('push', '--porcelain', 'pair', 'main')
    r.setup('commit', '-qm', 'next', '--allow-empty')
    r.write('../first/hooks/pre-receive', b'#!/bin/sh\nexit 1\n').chmod(0o755)
    r.setup('config', 'remotes.all', 'first missing last')
    yield step('push', '--porcelain', 'all', 'main')
    for name, expected in [('first', 'HEAD^'), ('last', 'HEAD')]:
        assert r.setup('-C', '../'+name, 'rev-parse', 'main') == r.setup('rev-parse', expected)
        assert r.setup('rev-parse', name+'/main') == r.setup('rev-parse', expected)


def push_partial(r, recursive=False):
    seed(r)
    r.setup('config', 'uploadpack.allowFilter', 'true')
    r.setup('config', 'uploadpack.allowAnySHA1InWant', 'true')
    r.setup('clone', '-q', '--no-local', '--template=', '--filter=blob:none', '--no-checkout', '.', '../lazy')
    r.setup('-C', '../lazy', 'remote', 'set-url', 'origin', '../repo')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    flags = ['--recurse-submodules=check'] if recursive else []
    yield step('-C', '../lazy', 'push', *flags, '--porcelain', '../sink', 'main')
    r.setup('-C', '../lazy', '--no-lazy-fetch', 'cat-file', '-e', 'HEAD:a')
    assert r.setup('-C', '../sink', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../sink', 'fsck', '--full', '--strict')


def push_only_rejection(r):
    seed(r)
    r.setup('branch', 'back')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    r.setup('remote', 'add', 'up', '../sink')
    r.setup('push', '-q', 'up', 'main')
    yield step('push', '--porcelain', '--recurse-submodules=only', 'up', 'back:main', 'main:fresh')
    assert not r.setup('for-each-ref', 'refs/remotes/up/fresh')
    assert not r.setup('-C', '../sink', 'for-each-ref', 'refs/heads/fresh')


def push_nested(r):
    seed(r)
    for name in ('first', 'second', 'last'):
        r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../'+name)
        r.setup('remote', 'add', name, '../'+name)
    r.setup('config', 'remotes.inner', 'first second')
    r.setup('config', 'remotes.outer', 'inner last')
    yield step('push', '--porcelain', 'outer', 'main')
    for name in ('first', 'second', 'last'):
        assert r.setup('-C', '../'+name, 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def send_match_failure(r, case):
    upstream_peer(r)
    peer = '../peer'
    r.setup('branch', 'both')
    r.setup('tag', 'both')
    r.setup('send-pack', peer, 'main:refs/heads/both', 'main:refs/tags/both')
    r.setup('commit', '--allow-empty', '-qm', 'next')
    before = r.setup('-C', peer, 'for-each-ref')
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >input\nexit 1\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    # Record the client bytes and propagate the real receiver exit. A flush
    # would turn the disconnect into a successful end of negotiation.
    r.write('receiver', b'#!/bin/sh\necho call >>calls\ntee received | git receive-pack "$@"\n').chmod(0o755)
    flags = ['--exec=./receiver', '--remote=origin']
    if case != 'missing':
        flags.append('--helper-status')
    if case in ('signed', 'option', 'dry', 'atomic'):
        flags.append({'signed': '--signed', 'option': '--push-option=abc',
                      'dry': '--dry-run', 'atomic': '--atomic'}[case])
    specs = {
        'source': ['both'],
        'destination': ['main:both'],
        'delete': [':gone'],
        'ambiguous-delete': [':both'],
        'duplicate': ['main:one', 'main:refs/heads/one'],
        'triple': ['main:one', 'main:one', 'main:one'],
        'excluded': ['main:one', 'main:one', '^refs/heads/one'],
        'unqualified': ['HEAD^:new'],
        'tree': ['HEAD^{tree}:new'],
        'mixed': [':gone', 'missing', 'main:both', 'absent'],
        'ordered': ['main:both', 'missing', 'main:one', 'main:one', 'both'],
        'valid-first': ['main:refs/heads/both', 'missing'],
        'valid-last': ['missing', 'main:refs/heads/both'],
    }.get(case, ['missing'])
    if case == 'stdin':
        yield step('send-pack', *flags, '--stdin', peer, ':gone', data=b'missing\nmain:both\nabsent\n')
    else:
        yield step('send-pack', *flags, peer, *specs)
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'received').read_bytes() == b''
    assert not (r.root/'seen').exists() and not (r.root/peer/'input').exists()
    assert before == r.setup('-C', peer, 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes/origin/')
    r.setup('-C', peer, 'fsck', '--strict')


def hook_group_warnings(r, case):
    upstream_peer(r)
    r.setup('init', '--bare', '-q', '--object-format='+r.algo, '../other')
    r.setup('remote', 'add', 'other', '../other')
    r.setup('config', 'remotes.pair', 'origin other')
    r.setup('config', 'remotes.outer', 'pair other')
    r.setup('config', 'remotes.one', 'origin')
    r.setup('config', 'remotes.again', 'origin origin')
    r.setup('config', 'hook.jobs', 'bad')
    group = {'nested': 'outer', 'single': 'one', 'repeat': 'again', 'urls': 'origin'}.get(case, 'pair')
    flags = ['--porcelain']
    specs = ['main:topic']
    if case in ('urls', 'mixed'):
        r.setup('config', '--add', 'remote.origin.pushurl', '../peer')
        r.setup('config', '--add', 'remote.origin.pushurl', '../other')
    elif case == 'multi':
        specs.append('main:second')
    elif case in ('dry', 'quiet', 'unverified', 'no-track'):
        flags.append({'dry': '--dry-run', 'quiet': '--quiet'}.get(case, '--no-verify'))
        if case == 'no-track':
            r.setup('config', '--unset-all', 'remote.origin.fetch')
    elif case == 'duplicate':
        r.setup('config', '--add', 'hook.jobs', 'bad')
    elif case == 'disabled':
        r.setup('config', 'hook.reader.event', 'other')
        r.setup('config', 'hook.reader.enabled', 'false')
    if case in ('ignored', 'both', 'advice', 'change', 'remove'):
        r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$1" >>seen\ncat >/dev/null\n').chmod(0o644)
    if case in ('ref', 'both'):
        r.write('.git/hooks/reference-transaction', b'#!/bin/sh\ntouch unexpected\nexit 1\n').chmod(0o644)
    if case == 'advice':
        r.setup('config', 'advice.ignoredHook', 'false')
    if case in ('change', 'remove'):
        action = b'chmod +x' if case == 'change' else b'rm -f'
        r.write('.git/hooks/reference-transaction', b'#!/bin/sh\ncat >/dev/null\nif test "$1" = committed; then '
                +action+b' .git/hooks/pre-push; fi\n').chmod(0o755)
    if case in ('early', 'late', 'veto'):
        test = {'early': b'test "$1" != origin', 'late': b'test "$1" != other', 'veto': b'exit 1'}[case]
        r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$1" >>seen\ncat >/dev/null\n'+test+b'\n').chmod(0o755)
    for peer in ('../peer', '../other'):
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >>input\n').chmod(0o755)
    yield step('push', *flags, group, *specs)
    assert not (r.root/'unexpected').exists()
    if case in ('early', 'late', 'veto'):
        assert (r.root/'seen').read_bytes() == b'origin\nother\n'
    elif case == 'change':
        assert (r.root/'seen').read_bytes() == b'other\n'
    else:
        assert not (r.root/'seen').exists()
    tip = r.setup('rev-parse', 'HEAD').strip()
    for peer, remote in (('../peer', 'origin'), ('../other', 'other')):
        active = case not in ('veto', 'dry')
        if remote == 'origin':
            active &= case != 'early'
        else:
            active &= case not in ('late', 'repeat', 'single')
        tracked = active and not (remote == 'origin' and case == 'no-track' or remote == 'other' and case == 'urls')
        assert (r.root/peer/'input').exists() == active
        rows = []
        for spec in specs:
            name = spec.split(':')[1]
            head = 'refs/heads/'+name
            rows.append(b'0'*len(tip)+b' '+tip+b' '+head.encode())
            actual = r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', head)
            assert actual.splitlines() == ([tip] if active else [])
            local = r.setup('for-each-ref', '--format=%(objectname)', 'refs/remotes/'+remote+'/'+name)
            assert local.splitlines() == ([tip] if tracked else [])
        if active:
            assert sorted((r.root/peer/'input').read_bytes().splitlines()) == sorted(rows)
        r.setup('-C', peer, 'fsck', '--strict')


def hook_warning_phases(r, case):
    upstream_peer(r)
    peer = '../peer'
    tip = r.setup('rev-parse', 'HEAD').strip()
    zero = b'0'*len(tip)
    r.setup('config', 'hook.jobs', 'bad')
    args = ['push', '--porcelain', 'origin', 'main:topic']
    targets = ['topic']
    if case == 'repeat':
        r.setup('config', '--add', 'hook.jobs', 'bad')
    elif case == 'shadow':
        r.setup('config', '--add', 'hook.jobs', '1')
    elif case == 'parallel':
        r.setup('config', 'hook.recorder.parallel', 'bad')
    elif case == 'event':
        r.setup('config', 'hook.pre-push.jobs', '0')
    elif case == 'ambiguous':
        r.setup('config', 'hook.custom.event', 'custom')
        r.setup('config', 'hook.custom.command', 'touch unexpected')
    elif case == 'disabled':
        r.setup('config', 'hook.off.event', 'pre-push')
        r.setup('config', 'hook.off.enabled', 'false')
    elif case == 'friendly':
        r.setup('config', 'hook.recorder.jobs', '2')
    elif case in ('multiple', 'atomic'):
        targets.append('second')
        args.append('main:second')
        if case == 'atomic':
            args.insert(1, '--atomic')
    elif case == 'unverified':
        args.insert(1, '--no-verify')
    elif case == 'send':
        args = ['send-pack', '--helper-status', '--remote=origin', peer, 'main:topic']
    elif case == 'advice':
        r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch unexpected\n').chmod(0o644)
        r.write('.git/hooks/reference-transaction', b'#!/bin/sh\ntouch unexpected\n').chmod(0o644)
    elif case in ('change', 'remove'):
        # The configured warning is shared, but the executable is looked up at each phase.
        r.write('next', b'#!/bin/sh\necho new-"$1" >>called\ncat >/dev/null\n').chmod(0o755)
        change = b'mv next "$0"' if case == 'change' else b'rm "$0"'
        r.write('.git/hooks/reference-transaction',
                b'#!/bin/sh\necho old-"$1" >>called\ncat >/dev/null\n'+change+b'\n').chmod(0o755)
    transaction_reader(r, 'recorder', parallel=False)
    if case in ('abort', 'commit'):
        yield step('update-ref', '--stdin', data=b'start\ncreate refs/heads/topic HEAD\nprepare\n'+case.encode()+b'\n')
        end = 'aborted' if case == 'abort' else 'committed'
        transaction_rows(r, ('recorder',), ['preparing', 'prepared', end], zero+b' '+tip+b' refs/heads/topic\n')
        actual = r.setup('for-each-ref', '--format=%(objectname)', 'refs/heads/topic')
        assert actual == (b'' if case == 'abort' else tip+b'\n')
        return
    yield step(*args)
    phases = ['preparing', 'prepared', 'committed']
    assert (r.root/'recorder.phases').read_text().splitlines() == phases*len(targets)
    for phase in phases:
        rows = (r.root/('recorder.'+phase)).read_bytes().splitlines()
        assert sorted(rows) == sorted(zero+b' '+tip+b' refs/remotes/origin/'+name.encode() for name in targets)
    for name in targets:
        assert r.setup('-C', peer, 'rev-parse', name) == r.setup('rev-parse', 'origin/'+name) == tip+b'\n'
    if case in ('change', 'remove'):
        expected = b'old-preparing\n'
        if case == 'change':
            expected += b'new-prepared\nnew-committed\n'
        assert (r.root/'called').read_bytes() == expected
    assert not (r.root/'unexpected').exists()
    r.setup('-C', peer, 'fsck', '--strict')


def advice_config(r, command, case):
    hook = command == 'hook'
    send = command == 'send-pack'
    if not hook:
        upstream_peer(r)
        r.write('receiver', b'#!/bin/sh\necho call >>calls\nexec git-receive-pack "$@"\n').chmod(0o755)
        r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >input\n').chmod(0o755)
        if case == 'delete':
            r.setup('push', '-q', 'origin', 'main:topic')
            (r.base/'peer/input').unlink()
        local = r.setup('for-each-ref')
        remote = r.setup('-C', '../peer', 'for-each-ref')
    elif case.startswith('outside'):
        r.cwd = r.base
    prefix = ['-c', 'hook.reader.event=pre-push', '-c', 'hook.reader.command=echo ran >>seen']
    key = {'hint': 'color.advice.hint', 'reset': 'color.advice.reset', 'outside-color': 'color.advice',
           'disabled': 'advice.pushFetchFirst', 'alias': 'advice.pushNonFastForward',
           'ui': 'color.ui', 'unknown': 'color.advice.unused', 'custom': 'advice.custom'}.get(case, 'advice.ignoredHook')
    prefix.extend(['-c', key+'=bogus'])
    if case == 'shadow':
        prefix.extend(['-c', key+'=false'])
    if case == 'disabled':
        r.env['GIT_ADVICE'] = '0'
    data = b''
    if hook:
        args = ['hook', 'list' if case == 'list' else 'run']
        if case == 'parallel':
            args.append('-j2')
        if case == 'missing':
            args.append('--ignore-missing')
        if case != 'usage':
            args.append({'missing': 'pre-commit', 'event': 'custom'}.get(case, 'pre-push'))
    else:
        args = [command, '--receive-pack=./receiver', '--helper-status' if send else '--porcelain']
        if send:
            args.append('--remote=origin')
        if case in ('atomic', 'no-verify', 'dry-run', 'stdin'):
            args.append('--'+case)
        args.append('../peer' if send else 'origin')
        if case == 'stdin':
            data = b'main:topic\n'
        else:
            args.append(':topic' if case == 'delete' else 'main:topic')
    yield step(*prefix, *args, data=data)
    valid = case in ('ui', 'unknown', 'custom')
    assert (r.cwd/'seen').exists() == (valid and not send)
    r.cwd = r.root
    if not hook:
        assert (r.root/'calls').exists() == valid
        assert (r.base/'peer/input').exists() == valid
        if valid:
            assert (r.root/'calls').read_bytes() == b'call\n'
            tip = r.setup('rev-parse', 'HEAD')
            assert r.setup('-C', '../peer', 'rev-parse', 'topic') == tip
            assert r.setup('rev-parse', 'origin/topic') == tip
        else:
            assert r.setup('for-each-ref') == local
            assert r.setup('-C', '../peer', 'for-each-ref') == remote
        r.setup('-C', '../peer', 'fsck', '--strict')


def push_advice_reset(r):
    next(push_colour(r))
    yield step('-c', 'color.advice=always', '-c', 'color.advice.reset=bold red',
               '-c', 'color.advice.hint=blue', 'push', 'origin', 'main')
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'origin/main')


def tracking_hook_config(r, case):
    upstream_peer(r)
    peer = '../peer'
    target = 'refs/heads/topic'
    send = case.startswith('send')
    flags = ['send-pack', '--helper-status'] if send else ['push', '--no-verify', '--porcelain']
    if send and case != 'send-untracked':
        flags.append('--remote=origin')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch unexpected\nexit 1\n').chmod(0o755)
    r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\n').chmod(0o755)
    event = 'reference-transaction' if case in ('disabled', 'reference', 'send-reference') else 'pre-push'
    r.setup('config', 'hook.reader.event', event)
    tracked = True
    published = True
    if case in ('dry', 'send-dry', 'only', 'stale', 'send-stale'):
        published = tracked = False
        if case == 'only':
            flags.append('--recurse-submodules=only')
        elif case.endswith('stale'):
            flags.append('--force-with-lease=topic:HEAD')
        else:
            flags.append('--dry-run')
    elif case == 'send-untracked':
        tracked = False
    elif case == 'no-fetch':
        r.setup('config', '--unset-all', 'remote.origin.fetch')
        tracked = False
    elif case in ('unmapped', 'send-unmapped'):
        target = 'refs/other/topic'
        tracked = False
    elif case == 'other-map':
        r.setup('config', 'remote.origin.fetch', '+refs/heads/other:refs/remotes/origin/other')
        tracked = False
    elif case == 'disabled':
        r.setup('config', 'hook.reader.enabled', 'false')
    elif case in ('reset', 'send-reset'):
        r.setup('config', '--add', 'hook.reader.event', '')
    elif case in ('reference', 'send-reference'):
        r.write('reader', b'#!/bin/sh\necho "$1" >>phases\ncat >"$1.input"\n').chmod(0o755)
        r.setup('config', 'hook.reader.command', './reader')
    else:
        r.setup('config', 'hook.reader.command', 'touch unexpected; exit 1')
        if case == 'warning':
            r.setup('config', 'hook.reader.parallel', 'bad')
        elif case == 'jobs':
            r.setup('config', 'hook.jobs', 'bad')
        elif case == 'friendly':
            r.setup('config', 'hook.reader.jobs', '1')
    yield step(*flags, peer if send else 'origin', 'main:'+target)
    assert not (r.root/'unexpected').exists()
    assert (r.root/peer/'input').exists() == published
    tip = r.setup('rev-parse', 'main')
    assert r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', target) == (tip if published else b'')
    assert r.setup('for-each-ref', '--format=%(objectname)', 'refs/remotes/') == (tip if tracked else b'')
    if case in ('reference', 'send-reference'):
        assert (r.root/'phases').read_bytes().splitlines() == [b'preparing', b'prepared', b'committed']
        for phase in ('preparing', 'prepared', 'committed'):
            assert (r.root/(phase+'.input')).read_bytes().endswith(tip.strip()+b' refs/remotes/origin/topic\n')
    else:
        assert not (r.root/'phases').exists()
    r.setup('-C', peer, 'fsck', '--strict')


def record_push_input(r, status=None):
    script = b'#!/bin/sh\necho call >>calls\ntee received | git receive-pack "$@"\n'
    if status is not None:
        script += f'exit {status}\n'.encode()
    r.write('receiver', script).chmod(0o755)


def flush_receiver_exit(r, case):
    upstream_peer(r)
    r.setup('send-pack', '../peer', 'main')
    before = r.setup('-C', '../peer', 'for-each-ref')
    record_push_input(r, 17)
    if case.startswith('ssh'):
        ssh_script(r)
        r.setup('remote', 'set-url', 'origin', 'fixture:../peer')
    if case.startswith('dry'):
        r.setup('commit', '--allow-empty', '-qm', 'next')
    hook = b'#!/bin/sh\ncat >feed\n'
    if case == 'veto':
        hook += b'exit 1\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    flags = {'quiet': ['-q'], 'verbose': ['-v'], 'setup': ['-u'], 'status': ['--porcelain'],
             'ssh': ['-q'], 'ssh-status': ['--porcelain'], 'only': ['--recurse-submodules=only'],
             'dry': ['-n'], 'dry-status': ['-n', '--porcelain']}
    spec = 'refs/heads/absent/*:refs/heads/absent/*' if case == 'unmatched' else 'main'
    if case == 'plumbing':
        yield step('send-pack', '--exec=./receiver', '../peer', spec)
        assert not (r.root/'feed').exists()
    else:
        yield step('push', '--exec=./receiver', *flags.get(case, []), 'origin', spec)
        assert bool((r.root/'feed').read_bytes()) == case.startswith('dry')
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'received').read_bytes() == b'0000'
    assert r.setup('-C', '../peer', 'for-each-ref') == before
    tracked = r.setup('for-each-ref', '--format=%(objectname)', 'refs/remotes/origin/main')
    if case.startswith('dry') or case in ('only', 'unmatched', 'veto', 'plumbing'):
        assert not tracked
    else:
        assert tracked == r.setup('rev-parse', 'main')
    if case == 'setup':
        assert r.setup('rev-parse', '--symbolic-full-name', '@{u}') == b'refs/remotes/origin/main\n'
    r.setup('-C', '../peer', 'fsck', '--strict')


def refused_push_exchange(r, command, feature, case):
    upstream_peer(r)
    peer = '../peer'
    if case == 'same':
        r.setup('send-pack', peer, 'main')
    if case == 'ssh':
        ssh_script(r)
    before = r.setup('-C', peer, 'for-each-ref')
    record_push_input(r, {'masked': 0, 'exit': 42}.get(case))
    hook = b'#!/bin/sh\ncat >seen\n'
    if case == 'veto':
        hook += b'exit 1\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >input\nexit 1\n').chmod(0o755)
    r.write('decline', b'#!/bin/sh\ntouch signed\nexit 1\n').chmod(0o755)
    r.setup('config', 'user.signingKey', 'fixture')
    r.setup('config', 'gpg.program', './decline')
    flags = ['--exec=./receiver']
    if feature == 'atomic':
        r.setup('-C', peer, 'config', 'receive.advertiseAtomic', 'false')
        flags.append('--atomic')
    if feature in ('signed', 'both') or case == 'signed':
        flags.append('--signed')
    if case == 'optional':
        flags.append('--signed=if-asked')
    if feature in ('option', 'both') or case == 'option':
        flags.append('--push-option=review')
    if case == 'status':
        flags.append('--helper-status' if command == 'send-pack' else '--porcelain')
    if case in ('dry-run', 'no-verify'):
        flags.append('--'+case)
    yield step(command, *flags, 'fixture:../peer' if case == 'ssh' else peer, 'main')
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'received').read_bytes() == (b'0000' if case == 'veto' else b'')
    if command == 'send-pack' or case == 'no-verify':
        assert not (r.root/'seen').exists()
    elif case == 'same':
        assert (r.root/'seen').read_bytes() == b''
    else:
        tip = r.setup('rev-parse', 'main').strip()
        assert (r.root/'seen').read_bytes().split() == [b'refs/heads/main', tip, b'refs/heads/main', b'0'*len(tip)]
    assert not (r.root/'signed').exists() and not (r.root/peer/'input').exists()
    assert before == r.setup('-C', peer, 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes/')
    r.setup('-C', peer, 'fsck', '--strict')


def atomic_selection(r, command, case):
    upstream_peer(r)
    peer = '../peer'
    r.setup('-C', peer, 'config', 'receive.advertiseAtomic', 'false')
    tip = r.setup('rev-parse', 'main').strip()
    zero = b'0'*len(tip)
    specs = [':']
    feed = []
    if case != 'empty':
        r.setup('branch', 'old')
        if case in ('reject', 'mixed'):
            r.setup('commit', '--allow-empty', '-qm', 'advance')
        r.setup('send-pack', peer, 'main')
    if case in ('reject', 'mixed'):
        specs = ['old:main']
        if case == 'mixed':
            specs.append('old:other')
            feed = [b'refs/heads/old', tip, b'refs/heads/other', zero]
    elif case == 'delete':
        specs = [':main']
        feed = [b'(delete)', zero, b'refs/heads/main', tip]
    elif case == 'excluded':
        specs.append('^refs/heads/*')
    elif case == 'unmatched':
        specs = ['refs/heads/absent*:refs/heads/absent*']
    before = r.setup('-C', peer, 'for-each-ref')
    record_push_input(r)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >seen\n').chmod(0o755)
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >input\nexit 1\n').chmod(0o755)
    yield step(command, '--atomic', '--exec=./receiver', peer, *specs)
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'received').read_bytes() == b''
    if command == 'push':
        assert (r.root/'seen').read_bytes().split() == feed
    else:
        assert not (r.root/'seen').exists()
    assert not (r.root/peer/'input').exists()
    assert r.setup('-C', peer, 'for-each-ref') == before
    assert not r.setup('for-each-ref', 'refs/remotes/')
    r.setup('-C', peer, 'fsck', '--strict')


def atomic_urls(r, position, case):
    push_series(r, ('first', 'second', 'publish'))
    peer = '../'+position
    r.setup('-C', peer, 'config', 'receive.advertiseAtomic', 'false')
    r.setup('branch', 'old')
    if case == 'reject':
        r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('send-pack', peer, 'main')
    before = r.setup('-C', peer, 'for-each-ref')
    flags = ['--atomic', '--porcelain', '--no-verify']
    if case == 'dry':
        flags.append('--dry-run')
    yield step('push', *flags, 'pair', 'old:main')
    assert not (r.root/'seen').exists()
    assert r.setup('-C', peer, 'for-each-ref') == before
    assert not r.setup('-C', '../publish', 'for-each-ref')
    if position == 'second' and case != 'dry':
        tip = r.setup('rev-parse', 'old')
        assert r.setup('-C', '../first', 'rev-parse', 'main') == tip
        assert r.setup('rev-parse', 'pair/main') == tip
    else:
        assert not r.setup('for-each-ref', 'refs/remotes/')
        other = '../first' if position == 'second' else '../second'
        assert not r.setup('-C', other, 'for-each-ref')
    for target in ('../first', '../second', '../publish'):
        r.setup('-C', target, 'fsck', '--strict')


def atomic_boundary(r, case):
    recursive = case.startswith('check-')
    remote = 'origin' if recursive else 'pair'
    sequence = check_atomic_last(r, case[6:]) if recursive else atomic_last_url(r, case)
    for command in sequence:
        # A receiver after the refusal must not be contacted, even by discovery.
        ssh_script(r)
        r.env['REQUEST_LOG'] = str(r.root/'requested')
        r.setup('init', '--bare', '-qb', 'main', '../suffix')
        r.setup('config', '--add', 'remote.'+remote+'.pushurl', 'fixture:../suffix')
        yield command
    assert not (r.root/'requested').exists()
    assert not r.setup('-C', '../suffix', 'for-each-ref')
    r.setup('-C', '../suffix', 'fsck', '--strict')


def atomic_uncovered(r, flags):
    from .nested import recursive_push
    next(recursive_push(r))
    ssh_script(r)
    r.env['REQUEST_LOG'] = str(r.root/'requested')
    parent = '../parent.git'
    r.setup('-C', parent, 'config', 'receive.advertiseAtomic', 'false')
    r.setup('config', '--add', 'remote.origin.pushurl', parent)
    r.setup('config', '--add', 'remote.origin.pushurl', 'fixture:../child.git')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$2" >>seen\ncat >feed\n').chmod(0o755)
    yield step('push', '--recurse-submodules=check', '--atomic', *flags, 'origin', 'main')
    assert not (r.root/'requested').exists()
    if '--no-verify' in flags:
        assert not (r.root/'seen').exists() and not (r.root/'feed').exists()
    else:
        assert (r.root/'seen').read_bytes() == b'../parent.git\n'
        assert (r.root/'feed').read_bytes().split()[1] == r.setup('rev-parse', 'main').strip()
    for repo, peer in (('.', parent), ('sub', '../child.git')):
        old = r.setup('-C', repo, 'rev-parse', 'HEAD^')
        assert r.setup('-C', repo, 'rev-parse', 'origin/main') == old
        assert r.setup('-C', peer, 'rev-parse', 'main') == old
        r.setup('-C', peer, 'fsck', '--strict')


def atomic_first(r, case):
    push_series(r, ('first', 'second', 'publish'))
    first = '../first'
    r.setup('-C', first, 'config', 'receive.advertiseAtomic', 'false')
    if case in ('same', 'reject', 'delete'):
        if case == 'reject':
            r.setup('commit', '--allow-empty', '-qm', 'ahead')
        r.setup('send-pack', first, 'main')
        if case == 'reject':
            r.setup('reset', '--hard', 'HEAD^')
    before = r.setup('-C', first, 'for-each-ref')
    hook = b'#!/bin/sh\necho "$1 $2" >>seen\ncat >feed\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    flags = ['--atomic', '--porcelain']
    if case == 'dry':
        flags.append('--dry-run')
    if case == 'check':
        flags.append('--recurse-submodules=check')
    if case == 'optional':
        flags.append('--signed=if-asked')
    yield step('push', *flags, 'pair', ':main' if case == 'delete' else 'main')
    assert (r.root/'seen').read_bytes() == b'pair ../first\n'
    tip = r.setup('rev-parse', 'main').strip()
    zero = b'0'*len(tip)
    expected = [b'refs/heads/main', tip, b'refs/heads/main', zero]
    if case in ('same', 'reject'):
        expected = []
    elif case == 'delete':
        expected = [b'(delete)', zero, b'refs/heads/main', tip]
    assert (r.root/'feed').read_bytes().split() == expected
    assert r.setup('-C', first, 'for-each-ref') == before
    assert not r.setup('for-each-ref', 'refs/remotes/')
    for peer in ('../second', '../publish'):
        assert not r.setup('-C', peer, 'for-each-ref')
    for peer in (first, '../second', '../publish'):
        r.setup('-C', peer, 'fsck', '--strict')


def atomic_last_url(r, case):
    urls = ('first', 'publish', 'second') if case in ('three', 'three-veto') else ('first', 'second')
    push_series(r, urls)
    final = '../second'
    r.setup('-C', final, 'config', 'receive.advertiseAtomic', 'false')
    r.setup('branch', 'source')
    if case in ('reject', 'mixed', 'reject-veto'):
        r.setup('commit', '--allow-empty', '-qm', 'ahead')
    if case in ('same', 'same-veto', 'reject', 'mixed', 'reject-veto', 'both-same'):
        r.setup('send-pack', final, 'main')
    if case in ('both-same', 'first-same'):
        r.setup('send-pack', '../first', 'main')
    before = r.setup('-C', final, 'for-each-ref')
    r.write('../second/hooks/pre-receive', b'#!/bin/sh\ncat >input\nexit 1\n').chmod(0o755)
    hook = b'#!/bin/sh\necho "$1 $2" >>seen\ncat >"$2/feed"\n'
    if case == 'first-veto':
        hook += b'test "$2" != ../first\n'
    elif case.endswith('veto'):
        hook += b'test "$2" != ../second\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    flags = ['--atomic']
    if case not in ('plain', 'plain-veto'):
        flags.append('--porcelain')
    if case in ('dry', 'dry-veto'):
        flags.append('--dry-run')
    if case in ('quiet', 'verbose', 'no-verify'):
        flags.append('--'+case)
    if case == 'upstream':
        flags.append('--set-upstream')
    if case == 'option':
        r.setup('-C', '../first', 'config', 'receive.advertisePushOptions', 'true')
        flags.extend(['-o', 'review'])
    if case == 'lease':
        flags.append('--force-with-lease=refs/heads/main:')
    if case == 'reset':
        flags.append('--no-atomic')
        (r.root/final/'hooks/pre-receive').unlink()
    specs = ['source:main']
    if case == 'mixed':
        specs.append('source:other')
    yield step('push', *flags, 'pair', *specs)
    if case == 'no-verify':
        assert not (r.root/'seen').exists()
    else:
        assert (r.root/'seen').read_text().splitlines() == ['pair ../'+url for url in urls]
        tip = r.setup('rev-parse', 'source').strip()
        expected = []
        if case not in ('same', 'same-veto', 'reject', 'reject-veto', 'both-same'):
            dst = b'refs/heads/other' if case == 'mixed' else b'refs/heads/main'
            expected = [b'refs/heads/source', tip, dst, b'0'*len(tip)]
        assert (r.root/final/'feed').read_bytes().split() == expected
    assert not (r.root/final/'input').exists()
    if case == 'reset':
        assert r.setup('-C', final, 'rev-parse', 'main') == r.setup('rev-parse', 'source')
    else:
        assert r.setup('-C', final, 'for-each-ref') == before
    if case in ('dry', 'dry-veto', 'first-veto'):
        assert not r.setup('-C', '../first', 'for-each-ref')
        assert not r.setup('for-each-ref', 'refs/remotes/')
    else:
        tip = r.setup('rev-parse', 'source')
        assert r.setup('rev-parse', 'pair/main') == tip
        for url in urls[:-1]:
            assert r.setup('-C', '../'+url, 'rev-parse', 'main') == tip
    if case == 'upstream':
        assert r.setup('config', 'branch.source.remote') == b'pair\n'
        assert r.setup('config', 'branch.source.merge') == b'refs/heads/main\n'
    for url in urls:
        r.setup('-C', '../'+url, 'fsck', '--strict')


def atomic_only(r, case):
    parent, child = '../parent.git', '../child.git'
    args = child_capability_setup(r, 'option', case)
    args[1] = '--recurse-submodules=only'
    if case != 'option':
        args.insert(1, '--atomic')
    r.setup('-C', parent, 'config', 'receive.advertiseAtomic', 'false')
    r.setup('-C', parent, 'config', 'receive.advertisePushOptions', 'false')
    r.setup('-C', child, 'config', 'receive.advertiseAtomic', 'false')
    push_option_receipt(r, child, case != 'missing')
    r.setup('config', 'remote.origin.receivepack', './receiver')
    record_push_input(r)
    yield step(*args)
    sent = case in ('normal', 'option', 'no-verify')
    expected = [] if case == 'no-verify' else ['parent']
    if case != 'parent-veto':
        expected.append('child')
    assert (r.root/'events').read_text().splitlines() == expected
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'received').read_bytes() == (b'' if case in ('child-veto', 'missing') else b'0000')
    assert not (r.root/parent/'input').exists()
    if sent:
        assert (r.root/child/'receipt').read_bytes() == b'1|review|\n'
    else:
        assert not (r.root/child/'input').exists()
    for repo, peer in (('.', parent), ('sub', child)):
        tip = r.setup('-C', repo, 'rev-parse', 'HEAD' if repo == 'sub' and sent else 'HEAD^')
        assert r.setup('-C', repo, 'rev-parse', 'origin/main') == tip
        assert r.setup('-C', peer, 'rev-parse', 'main') == tip
        r.setup('-C', peer, 'fsck', '--strict')


def demand_dry_exchange(r, feature, case):
    parent, child = '../parent.git', '../child.git'
    option = feature in ('option', 'combined', 'child-missing')
    args = child_capability_setup(r, 'option' if option else 'plain', case)
    if case != 'live-veto':
        args.insert(1, '--dry-run')
    else:
        r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >feed\necho child >>../events\nexit 1\n').chmod(0o755)
    if case == 'configured':
        args.remove('--recurse-submodules=on-demand')
        r.setup('config', 'push.recurseSubmodules', 'on-demand')
    if feature in ('atomic', 'optional-atomic', 'combined'):
        args.insert(1, '--atomic')
        r.setup('-C', parent, 'config', 'receive.advertiseAtomic', 'false')
    if feature in ('signed', 'combined'):
        args.insert(1, '--signed')
    if feature in ('optional', 'optional-atomic'):
        args.insert(1, '--signed=if-asked')
    if option:
        r.setup('-C', parent, 'config', 'receive.advertisePushOptions', 'false')
        if feature != 'child-missing':
            r.setup('-C', child, 'config', 'receive.advertisePushOptions', 'true')
    if case == 'covered':
        (r.root/child/'hooks/pre-receive').unlink()
        r.setup('-C', 'sub', 'send-pack', '../../child.git', 'main')
        r.setup('-C', 'sub', 'update-ref', 'refs/remotes/origin/main', 'main')
    r.setup('config', 'remote.origin.receivepack', './receiver')
    record_push_input(r, 42 if case == 'exit' else None)
    yield step(*args)
    expected = [] if case == 'no-verify' else ['parent']
    if case not in ('covered', 'parent-veto'):
        expected.append('child')
    assert (r.root/'events').read_text().splitlines() == expected
    assert (r.root/'calls').read_bytes() == b'call\n'
    flush = case == 'parent-veto' or feature == 'optional' and case not in ('child-veto', 'live-veto')
    assert (r.root/'received').read_bytes() == (b'0000' if flush else b'')
    for name, repo, peer in (('parent', '.', parent), ('child', 'sub', child)):
        old = r.setup('-C', repo, 'rev-parse', 'HEAD^').strip()
        new = r.setup('-C', repo, 'rev-parse', 'HEAD').strip()
        feed = r.root/repo/'feed'
        if name in expected:
            assert feed.read_bytes().split()[1:] == [new, b'refs/heads/main', old]
        else:
            assert not feed.exists()
        assert not (r.root/peer/'input').exists()
        tip = new if name == 'child' and case == 'covered' else old
        assert r.setup('-C', peer, 'rev-parse', 'main').strip() == tip
        assert r.setup('-C', repo, 'rev-parse', 'origin/main').strip() == tip
        r.setup('-C', peer, 'fsck', '--strict')
    r.setup('-C', 'sub', 'fsck', '--strict')


def atomic_skip_signing(r, mode, case):
    push_series(r, ('first',))
    r.setup('-C', '../first', 'config', 'receive.advertiseAtomic', 'false')
    ssh_script(r)
    r.env['REQUEST_LOG'] = str(r.root/'requested')
    r.setup('config', '--add', 'remote.pair.pushurl', 'fixture:../unused')
    flags = ['--atomic', '--no-verify', '--signed='+mode]
    if case == 'current':
        r.setup('send-pack', '../first', 'main')
    elif case == 'option':
        flags.extend(['-o', 'review'])
    elif case == 'dry':
        flags.append('--dry-run')
    before = r.setup('-C', '../first', 'for-each-ref')
    yield step('push', *flags, 'pair', 'main')
    assert not (r.root/'seen').exists() and not (r.root/'requested').exists()
    assert r.setup('-C', '../first', 'for-each-ref') == before
    assert not r.setup('for-each-ref', 'refs/remotes/')
    r.setup('-C', '../first', 'fsck', '--strict')


def atomic_demand_url(r, case, *flags):
    # The first incapable receiver is also the last one eligible for discovery.
    feature = 'option' if case == 'option' else 'plain'
    mode = 'no-verify' if case == 'skip-veto' else case
    for args, data in push_child_capability(r, feature, mode):
        if case == 'skip-veto':
            r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ncat >feed\necho child >>../events\nexit 1\n').chmod(0o755)
        peer = '../parent.git'
        r.setup('-C', peer, 'config', 'receive.advertiseAtomic', 'false')
        if feature == 'option':
            r.setup('-C', peer, 'config', 'receive.advertisePushOptions', 'false')
            r.setup('-C', '../child.git', 'config', 'receive.advertisePushOptions', 'true')
        ssh_script(r)
        r.env['REQUEST_LOG'] = str(r.root/'requested')
        r.setup('config', '--add', 'remote.origin.pushurl', peer)
        r.setup('config', '--add', 'remote.origin.pushurl', 'fixture:../unused')
        yield step('push', '--atomic', '--dry-run', *flags, *args[1:], data=data)
    assert not (r.root/'requested').exists()


def atomic_demand_covered(r, *flags):
    from .nested import recursive_push
    next(recursive_push(r))
    parent, child = '../parent.git', '../child.git'
    r.setup('-C', 'sub', 'push', '-q', 'origin', 'main')
    r.setup('-C', parent, 'config', 'receive.advertiseAtomic', 'false')
    r.setup('config', '--add', 'remote.origin.pushurl', parent)
    r.setup('config', '--add', 'remote.origin.pushurl', 'fixture:../unused')
    ssh_script(r)
    r.env['REQUEST_LOG'] = str(r.root/'requested')
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ntouch ../child-called\nexit 1\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho "$2" >>events\ncat >feed\n').chmod(0o755)
    yield step('push', '--atomic', '--recurse-submodules=on-demand', *flags, 'origin', 'main')
    old, tip = r.setup('rev-parse', 'main^'), r.setup('rev-parse', 'main')
    if '--no-verify' in flags:
        assert not (r.root/'events').exists() and not (r.root/'feed').exists()
    else:
        assert (r.root/'events').read_bytes() == b'../parent.git\n'
        assert (r.root/'feed').read_bytes().split() == [b'refs/heads/main', tip.strip(), b'refs/heads/main', old.strip()]
    assert not (r.root/'child-called').exists() and not (r.root/'requested').exists()
    assert r.setup('-C', parent, 'rev-parse', 'main') == r.setup('rev-parse', 'origin/main') == old
    assert r.setup('-C', child, 'rev-parse', 'main') == r.setup('-C', 'sub', 'rev-parse', 'main')
    for repo in (parent, child, 'sub'):
        r.setup('-C', repo, 'fsck', '--strict')


def demand_dry_last(r, case):
    from .nested import recursive_push
    next(recursive_push(r))
    peers = ('../parent.git', '../last.git')
    r.setup('init', '--bare', '-qb', 'main', peers[1])
    r.setup('send-pack', peers[1], 'main^:refs/heads/main')
    for peer in peers:
        r.setup('config', '--add', 'remote.origin.pushurl', peer)
    if case != 'success':
        r.setup('-C', peers[1], 'config', 'receive.advertiseAtomic', 'false')
    hook = b'#!/bin/sh\ncat >>feed\necho "$2" >>events\n'
    if case == 'last-veto':
        hook += b'test "$2" != ../last.git\n'
    if case == 'first-veto':
        hook += b'test "$2" != ../parent.git\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    child = b'#!/bin/sh\ncat >>feed\necho child >>../events\n'
    if case == 'child-veto':
        child += b'test "$(wc -l <feed)" -lt 2\n'
    r.write('sub/.git/hooks/pre-push', child).chmod(0o755)
    for peer in (*peers, '../child.git'):
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\nexit 1\n').chmod(0o755)
    flags = ['--no-verify'] if case == 'skip' else []
    yield step('push', '--atomic', '--dry-run', '--porcelain', '--recurse-submodules=on-demand', *flags, 'origin', 'main')
    expected = []
    for peer, veto in zip(peers, ('first-veto', 'last-veto')):
        if case != 'skip':
            expected.append(peer)
        if case != veto:
            expected.append('child')
    assert (r.root/'events').read_text().splitlines() == expected
    for repo, destinations, count in (('.', peers, 2), ('sub', ('../child.git',), expected.count('child'))):
        old = r.setup('-C', repo, 'rev-parse', 'main^').strip()
        new = r.setup('-C', repo, 'rev-parse', 'main').strip()
        if repo == '.' and case == 'skip':
            assert not (r.root/'feed').exists()
        else:
            assert (r.root/repo/'feed').read_bytes().split() == [b'refs/heads/main', new, b'refs/heads/main', old]*count
        assert r.setup('-C', repo, 'rev-parse', 'origin/main').strip() == old
        for peer in destinations:
            assert not (r.root/peer/'input').exists()
            assert r.setup('-C', peer, 'rev-parse', 'main').strip() == old
            r.setup('-C', peer, 'fsck', '--strict')
    r.setup('-C', 'sub', 'fsck', '--strict')


def demand_dry_rejected(r, capable, veto):
    parent, child = '../parent.git', '../child.git'
    args = child_capability_setup(r, 'plain', 'child-veto' if veto else 'normal')
    rival = r.setup('commit-tree', 'HEAD^{tree}', '-p', 'HEAD', '-m', 'ahead').strip()
    # Seed the conflicting destination before installing the receiver guard.
    guard = r.root/parent/'hooks/pre-receive'
    guard.rename(guard.with_suffix('.saved'))
    r.setup('send-pack', parent, rival.decode()+':refs/heads/other')
    guard.with_suffix('.saved').rename(guard)
    r.setup('-C', parent, 'config', 'receive.advertiseAtomic', str(capable).lower())
    record_push_input(r)
    yield step('push', '--atomic', '--dry-run', '--porcelain', '--receive-pack=./receiver', *args[1:], 'HEAD:other')
    assert (r.root/'events').read_bytes() == b'parent\nchild\n'
    assert (r.root/'received').read_bytes() == (b'0000' if capable and not veto else b'')
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert r.setup('-C', parent, 'rev-parse', 'other').strip() == rival
    assert not r.setup('-C', child, 'for-each-ref', 'refs/heads/other')
    for repo, peer in (('.', parent), ('sub', child)):
        old = r.setup('-C', repo, 'rev-parse', 'HEAD^')
        assert not (r.root/peer/'input').exists()
        assert r.setup('-C', peer, 'rev-parse', 'main') == old
        assert r.setup('-C', repo, 'rev-parse', 'origin/main') == old
        r.setup('-C', peer, 'fsck', '--strict')


def check_parent_exchange(r, case):
    from .nested import recursive_push
    if case in ('siblings', 'both'):
        next(push_child_sibling(r))
        if case == 'both':
            r.setup('-C', 'sub', 'update-ref', 'refs/remotes/origin/main', 'main^')
    else:
        next(recursive_push(r))
    peer = '../parent.git'
    args = ['push', '--recurse-submodules=check', '--receive-pack=./receiver']
    if case == 'configured':
        args.remove('--recurse-submodules=check')
        r.setup('config', 'push.recurseSubmodules', 'check')
    if case in ('dry-run', 'quiet', 'verbose', 'no-verify', 'porcelain', 'signed'):
        args.append('--'+case)
    if case == 'optional':
        args.append('--signed=if-asked')
    if case == 'option':
        args.extend(['-o', 'review'])
    if case in ('atomic', 'dry-atomic', 'veto', 'covered', 'lost', 'repair', 'combined'):
        args.append('--atomic')
        r.setup('-C', peer, 'config', 'receive.advertiseAtomic', 'false')
    if case == 'combined':
        args.extend(['--signed', '-o', 'review'])
    if case == 'dry-atomic':
        args.append('--dry-run')
    if case in ('covered', 'lost', 'success'):
        r.setup('-C', 'sub', 'push', '-q', 'origin', 'main')
    if case == 'same':
        r.setup('send-pack', peer, 'main')
    if case == 'success':
        # Compare the decoded update, not the clients' different capability lists and pack encodings.
        r.write('receiver', b'#!/bin/sh\necho call >>calls\nexec git receive-pack "$@"\n').chmod(0o755)
        r.write(peer+'/hooks/pre-receive', b'#!/bin/sh\ncat >input\n').chmod(0o755)
    else:
        record_push_input(r, 42 if case == 'exit' else None)
    hook = b'#!/bin/sh\ncat >feed\n'
    if case == 'veto':
        hook += b'exit 1\n'
    if case in ('lost', 'repair'):
        hook += b'unset GIT_DIR GIT_INDEX_FILE GIT_WORK_TREE\ngit -C sub update-ref refs/remotes/origin/main '
        hook += b'HEAD^\n' if case == 'lost' else b'HEAD\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ntouch ran\nexit 1\n').chmod(0o755)
    old = r.setup('-C', peer, 'rev-parse', 'main')
    tracking = r.setup('rev-parse', 'origin/main')
    child = r.setup('-C', '../child.git', 'rev-parse', 'main')
    yield step(*args, 'origin', 'HEAD:main')
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'feed').exists() == (case != 'no-verify')
    assert not (r.root/'sub/ran').exists()
    assert r.setup('-C', '../child.git', 'rev-parse', 'main') == child
    if case == 'success':
        tip = r.setup('rev-parse', 'main')
        assert (r.root/peer/'input').read_bytes() == old.strip()+b' '+tip.strip()+b' refs/heads/main\n'
        old = tracking = tip
    else:
        assert (r.root/'received').read_bytes() == (b'0000' if case == 'veto' else b'')
    assert r.setup('-C', peer, 'rev-parse', 'main') == old
    assert r.setup('rev-parse', 'origin/main') == tracking
    if case in ('lost', 'repair'):
        expected = 'HEAD^' if case == 'lost' else 'HEAD'
        assert r.setup('-C', 'sub', 'rev-parse', 'origin/main') == r.setup('-C', 'sub', 'rev-parse', expected)
    for repo in (peer, 'sub', '../child.git'):
        r.setup('-C', repo, 'fsck', '--strict')
    if case in ('siblings', 'both'):
        assert not (r.root/'two/seen').exists()
        r.setup('-C', 'two', 'fsck', '--strict')
        r.setup('-C', '../two.git', 'fsck', '--strict')


def check_atomic_last(r, case):
    from .nested import recursive_push
    next(recursive_push(r))
    first, last = '../parent.git', '../last.git'
    r.setup('init', '--bare', '-qb', 'main', last)
    r.setup('send-pack', last, 'main^:refs/heads/main')
    for peer in (first, last):
        r.setup('config', '--add', 'remote.origin.pushurl', peer)
    r.setup('-C', last, 'config', 'receive.advertiseAtomic', 'false')
    if case != 'missing':
        r.setup('-C', 'sub', 'push', '-q', 'origin', 'main')
    hook = b'#!/bin/sh\necho "$2" >>seen\ncat >"$2/feed"\n'
    if case in ('first-veto', 'missing'):
        hook += b'test "$2" != ../parent.git\n'
    if case == 'last-veto':
        hook += b'test "$2" != ../last.git\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    flags = ['--dry-run'] if case == 'dry' else []
    yield step('push', '--atomic', '--recurse-submodules=check', '--porcelain', *flags, 'origin', 'main')
    assert (r.root/'seen').read_text().splitlines() == [first, last]
    old, tip = r.setup('rev-parse', 'main^'), r.setup('rev-parse', 'main')
    sent = case not in ('first-veto', 'missing', 'dry')
    assert r.setup('-C', first, 'rev-parse', 'main') == (tip if sent else old)
    assert r.setup('rev-parse', 'origin/main') == (tip if sent else old)
    assert r.setup('-C', last, 'rev-parse', 'main') == old
    assert (r.root/last/'feed').read_bytes().split() == [b'refs/heads/main', tip.strip(), b'refs/heads/main', old.strip()]
    for repo in (first, last, 'sub', '../child.git'):
        r.setup('-C', repo, 'fsck', '--strict')


def refused_parent_exchange(r, feature, case):
    for command in push_child_capability(r, feature, case):
        r.setup('config', 'remote.origin.receivepack', './receiver')
        record_push_input(r)
        yield command
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/'received').read_bytes() == (b'0000' if case == 'parent-veto' else b'')


def empty_push_exchange(r, command, case):
    upstream_peer(r)
    peer = '../peer'
    plumbing = command == 'send-pack'
    flags = ['--exec=./receiver']
    specs = [':']
    if case in ('masked', 'masked-quiet', 'status'):
        flags.append('--helper-status' if plumbing else '--porcelain')
    if case == 'masked-quiet':
        flags.append('--quiet')
    if case in ('option', 'signed', 'if-asked', 'only'):
        flags.append({'option': '--push-option=abc', 'signed': '--signed',
                      'if-asked': '--signed=if-asked', 'only': '--recurse-submodules=only'}[case])
    if case in ('same', 'unmatched', 'excluded'):
        r.setup('send-pack', peer, 'main')
        if case == 'unmatched':
            specs = ['refs/heads/other*:refs/heads/other*']
        elif case == 'excluded':
            specs.append('^refs/heads/*')
    if case == 'pattern':
        specs = ['refs/heads/other*:refs/heads/other*']
    if case == 'ssh':
        ssh_script(r)
    before = r.setup('-C', peer, 'for-each-ref')
    hook = b'#!/bin/sh\ncat >seen\n'
    if case == 'veto':
        hook += b'exit 1\n'
    r.write('.git/hooks/pre-push', hook).chmod(0o755)
    r.write('../peer/hooks/pre-receive', b'#!/bin/sh\ncat >input\nexit 1\n').chmod(0o755)
    record_push_input(r, 0 if case.startswith('masked') else None)
    yield step(command, *flags, 'fixture:../peer' if case == 'ssh' else peer, *specs)
    assert (r.root/'calls').read_bytes() == b'call\n'
    flush = case in ('same', 'unmatched', 'only', 'veto')
    assert (r.root/'received').read_bytes() == (b'0000' if flush else b'')
    if plumbing:
        assert not (r.root/'seen').exists()
    else:
        assert (r.root/'seen').read_bytes() == b''
    assert not (r.root/peer/'input').exists()
    assert r.setup('-C', peer, 'for-each-ref') == before
    r.setup('-C', peer, 'fsck', '--strict')


def push_selection(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../sink')
    yield step('push', '--porcelain', '../sink', ':')
    yield step('send-pack', '--helper-status', '../sink', ':')
    for args in [('main',), ('--tags',), ('--delete', 'main')]:
        yield step('push', '../sink', '--all', *args)
    yield step('push', '', 'main')
    yield step('push', '../sink', 'main:other')
    yield step('push', '--porcelain', '../sink', ':')


def upstream_peer(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    r.setup('remote', 'add', 'origin', '../peer')


def pre_push_command(r, name, command, parallel=True):
    r.setup('config', f'hook.{name}.event', 'pre-push')
    r.setup('config', f'hook.{name}.command', command)
    if parallel:
        r.setup('config', f'hook.{name}.parallel', 'true')


def push_parallel_input(r):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', '1')
    r.setup('config', 'hook.pre-push.jobs', '2')
    # The first slot needs the traditional hook to replace the early reader.
    pre_push_command(r, 'wait', './wait-for-peer')
    pre_push_command(r, 'early', './early')
    r.write('early', b'#!/bin/sh\nread -r line && echo "$line" >first-row\n').chmod(0o755)
    r.write('wait-for-peer', b'''#!/bin/sh
echo "$1 $2" >configured
cat >>configured
i=0
while ! test -f ready && test "$i" -lt 200; do
    sleep 0.02
    i=$((i+1))
done
test -f ready || exit 1
echo grouped
''').chmod(0o755)
    r.write('.git/hooks/pre-push', b'''#!/bin/sh
echo "$1 $2" >traditional
cat >>traditional
touch ready
''').chmod(0o755)
    yield step('push', '--porcelain', 'origin', 'main:one', 'main:two')
    tip = r.setup('rev-parse', 'HEAD').strip()
    rows = [b'refs/heads/main ' + tip + b' refs/heads/' + name + b' ' + b'0'*len(tip) + b'\n'
            for name in (b'one', b'two')]
    assert (r.root / 'first-row').read_bytes() == rows[0]
    for path in ('configured', 'traditional'):
        assert (r.root / path).read_bytes() == b'origin ../peer\n' + b''.join(rows)
    assert r.setup('-C', '../peer', 'rev-parse', 'one', 'two') == (tip + b'\n')*2


def push_parallel_veto(r):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', '2')
    pre_push_command(r, 'veto', 'exit 7')
    pre_push_command(r, 'read', './record')
    r.write('record', b'#!/bin/sh\ncat >observed\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >also-observed\n').chmod(0o755)
    yield step('push', '--porcelain', '-u', 'origin', 'main:topic')
    assert (r.root / 'observed').read_bytes() == (r.root / 'also-observed').read_bytes() != b''
    assert not r.setup('-C', '../peer', 'for-each-ref')
    assert not r.setup('for-each-ref', 'refs/remotes')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    yield step('push', '--no-verify', '--porcelain', '-u', 'origin', 'main:topic')
    assert r.setup('rev-parse', '@{u}') == r.setup('rev-parse', 'HEAD')


def push_hook_start_failure(r):
    upstream_peer(r)
    pre_push_command(r, 'started', './read-refs')
    pre_push_command(r, 'broken', './missing-command')
    pre_push_command(r, 'later', './unexpected')
    r.write('read-refs', b'#!/bin/sh\ncat >>started\n').chmod(0o755)
    r.write('unexpected', b'#!/bin/sh\ntouch unwanted\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch unwanted\n').chmod(0o755)
    for jobs in ('1', '2'):
        yield step('-c', 'hook.jobs='+jobs, 'push', '--porcelain', 'origin', 'main:topic')
        assert not (r.root / 'unwanted').exists()
        assert not r.setup('-C', '../peer', 'for-each-ref')
    assert len((r.root / 'started').read_bytes().splitlines()) == 2


def push_parallel_empty(r):
    upstream_peer(r)
    r.setup('push', '-q', 'origin', 'main')
    r.setup('config', 'hook.jobs', '2')
    pre_push_command(r, 'check', './check-empty')
    r.write('check-empty', b'#!/bin/sh\ncat >empty\necho marker\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >other\n').chmod(0o755)
    yield step('push', '--porcelain', 'origin', 'main')
    for path in ('empty', 'other'):
        assert (r.root / path).read_bytes() == b''


def push_parallel_delete(r):
    upstream_peer(r)
    r.setup('push', '-q', 'origin', 'main:keep', 'main:drop')
    r.setup('config', 'hook.jobs', '2')
    pre_push_command(r, 'inspect', './inspect')
    r.write('inspect', b'#!/bin/sh\ncat >pending\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >updates\n').chmod(0o755)
    tip = r.setup('rev-parse', 'main').strip()
    expected = b'(delete) ' + b'0'*len(tip) + b' refs/heads/drop ' + tip + b'\n'
    for option in ('--dry-run', '--quiet'):
        yield step('push', option, '--porcelain', 'origin', 'main:keep', ':drop')
        for path in ('pending', 'updates'):
            assert (r.root / path).read_bytes() == expected
            (r.root / path).unlink()
        refs = r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)')
        assert (b'refs/heads/drop\n' in refs) == (option == '--dry-run')


def push_parallel_traditional(r):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', '2')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho merged\ncat >pending\n').chmod(0o755)
    yield step('push', '--porcelain', 'origin', 'main:topic')
    assert (r.root / 'pending').read_bytes().startswith(b'refs/heads/main ')
    r.setup('config', 'hook.pre-push.jobs', '1')
    yield step('push', '--porcelain', 'origin', 'main:other')
    assert b' refs/heads/other ' in (r.root / 'pending').read_bytes()


def push_hook_serial(r):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', '2')
    pre_push_command(r, 'one', './first')
    pre_push_command(r, 'two', './second', parallel=False)
    r.write('first', b'#!/bin/sh\ncat >refs-one\necho first\n').chmod(0o755)
    r.write('second', b'#!/bin/sh\ncat >refs-two\necho second\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\necho third\n').chmod(0o755)
    yield step('push', '--porcelain', 'origin', 'main')
    assert (r.root / 'refs-one').read_bytes() == (r.root / 'refs-two').read_bytes() != b''


def push_upstream_receipts(r):
    upstream_peer(r)
    yield step('push', '-u', '--porcelain', '--dry-run', 'origin', 'HEAD:other')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    yield step('push', '-u', '--porcelain', 'origin', 'HEAD:other')
    yield step('push', '-u', '--porcelain', 'origin', 'HEAD:other')
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/other\n'


def transaction_command(r, name, command, parallel=True):
    r.setup('config', f'hook.{name}.event', 'reference-transaction')
    r.setup('config', f'hook.{name}.command', command)
    if parallel:
        r.setup('config', f'hook.{name}.parallel', 'true')


def transaction_reader(r, name, after=':', parallel=True, traditional=False):
    path = '.git/hooks/reference-transaction' if traditional else 'read-'+name
    body = (f'#!/bin/sh\necho "$1" >>{name}.phases\n'
            f'cat >>{name}."$1" || exit 1\n{after}\n')
    r.write(path, body.encode()).chmod(0o755)
    if not traditional:
        transaction_command(r, name, './'+path, parallel)


def transaction_rows(r, names, phases, rows):
    for name in names:
        assert (r.root / (name+'.phases')).read_text().splitlines() == phases
        for phase in phases:
            assert (r.root / (name+'.'+phase)).read_bytes() == rows


def push_reference_parallel(r):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', '1')
    r.setup('config', 'hook.reference-transaction.jobs', '2')
    # The traditional hook must start in the slot left by the early reader.
    transaction_reader(r, 'first', '''i=0
while ! test -f "ready-$1" && test "$i" -lt 200; do
    sleep 0.02
    i=$((i+1))
done
test -f "ready-$1" || exit 1
echo "checked $1"''')
    transaction_command(r, 'early', 'true')
    transaction_reader(r, 'last', 'touch "ready-$1"', traditional=True)
    yield step('push', '--porcelain', 'origin', 'main:topic')
    tip = r.setup('rev-parse', 'HEAD').strip()
    row = b'0'*len(tip)+b' '+tip+b' refs/remotes/origin/topic\n'
    transaction_rows(r, ('first', 'last'), ['preparing', 'prepared', 'committed'], row)
    assert r.setup('rev-parse', 'origin/topic').strip() == tip
    assert r.setup('-C', '../peer', 'rev-parse', 'topic').strip() == tip


def push_reference_phase(r, phase):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', '2')
    transaction_reader(r, 'left', f'test "$1" != {phase} || exit 3')
    transaction_reader(r, 'right', 'test "$1" != aborted || exit 7')
    transaction_reader(r, 'tail')
    yield step('push', '--porcelain', 'origin', 'main:topic')
    tip = r.setup('rev-parse', 'HEAD').strip()
    assert r.setup('-C', '../peer', 'rev-parse', 'topic').strip() == tip
    phases = ['preparing']
    if phase != 'preparing':
        phases.append('prepared')
    if phase == 'committed':
        phases.append('committed')
        assert r.setup('rev-parse', 'origin/topic').strip() == tip
    else:
        phases.append('aborted')
        assert not r.setup('for-each-ref', 'refs/remotes')
    row = b'0'*len(tip)+b' '+tip+b' refs/remotes/origin/topic\n'
    transaction_rows(r, ('left', 'right', 'tail'), phases, row)


def push_reference_missing(r, jobs):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', str(jobs))
    transaction_reader(r, 'first')
    transaction_command(r, 'missing', './missing-hook')
    transaction_reader(r, 'skipped')
    yield step('push', '--porcelain', 'origin', 'main:topic')
    tip = r.setup('rev-parse', 'HEAD').strip()
    row = b'0'*len(tip)+b' '+tip+b' refs/remotes/origin/topic\n'
    transaction_rows(r, ('first',), ['preparing', 'aborted'], row)
    assert not (r.root / 'skipped.phases').exists()
    assert not r.setup('for-each-ref', 'refs/remotes')
    assert r.setup('-C', '../peer', 'rev-parse', 'topic').strip() == tip


def push_reference_serial(r):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', '2')
    transaction_reader(r, 'left', 'echo "left $1" >>order')
    transaction_reader(r, 'right', 'echo "right $1" >>order', parallel=False)
    yield step('push', '--porcelain', 'origin', 'main:topic')
    phases = ['preparing', 'prepared', 'committed']
    tip = r.setup('rev-parse', 'HEAD').strip()
    row = b'0'*len(tip)+b' '+tip+b' refs/remotes/origin/topic\n'
    transaction_rows(r, ('left', 'right'), phases, row)
    assert (r.root / 'order').read_text().splitlines() == [
        name+' '+phase for phase in phases for name in ('left', 'right')]


def push_reference_send(r):
    upstream_peer(r)
    r.setup('config', 'hook.jobs', '2')
    transaction_reader(r, 'first')
    transaction_reader(r, 'disabled', 'exit 9')
    r.setup('config', 'hook.disabled.enabled', 'false')
    transaction_reader(r, 'last')
    yield step('send-pack', '--helper-status', '--remote=origin', '../peer', 'main:topic')
    tip = r.setup('rev-parse', 'HEAD').strip()
    row = b'0'*len(tip)+b' '+tip+b' refs/remotes/origin/topic\n'
    transaction_rows(r, ('first', 'last'), ['preparing', 'prepared', 'committed'], row)
    assert not (r.root / 'disabled.phases').exists()
    assert r.setup('rev-parse', 'origin/topic').strip() == tip


def hook_reference_transaction(r, end):
    seed(r)
    r.setup('config', 'hook.jobs', '2')
    transaction_reader(r, 'first')
    transaction_reader(r, 'last')
    commands = b'start\n'
    rows = b''
    tip = r.setup('rev-parse', 'HEAD').strip()
    if end != 'empty':
        for branch in (b'left', b'right'):
            commands += b'create refs/heads/'+branch+b' HEAD\n'
            rows += b'0'*len(tip)+b' '+tip+b' refs/heads/'+branch+b'\n'
    abort = end == 'abort'
    commands += b'prepare\n'+(b'abort\n' if abort else b'commit\n')
    yield step('update-ref', '--stdin', data=commands)
    phases = ['preparing', 'prepared', 'aborted' if abort else 'committed']
    transaction_rows(r, ('first', 'last'), phases, rows)
    for branch in ('left', 'right'):
        actual = r.setup('for-each-ref', '--format=%(objectname)', 'refs/heads/'+branch)
        assert actual == (tip+b'\n' if end == 'commit' else b'')


def push_tracking_veto(r):
    upstream_peer(r)
    hook = r.write('.git/hooks/reference-transaction', b'#!/bin/sh\ntest "$1" != prepared\n')
    hook.chmod(0o755)
    yield step('push', '--porcelain', 'origin', 'main:topic')
    tip = r.setup('rev-parse', 'main')
    assert r.setup('-C', '../peer', 'rev-parse', 'topic') == tip
    assert not r.setup('for-each-ref', 'refs/remotes')
    hook.unlink()
    yield step('push', '--porcelain', 'origin', 'main:topic')
    assert r.setup('rev-parse', 'origin/topic') == tip


def push_quiet_receipts(r):
    upstream_peer(r)
    yield step('push', '-q', '--porcelain', '-u', 'origin', 'main')
    assert r.setup('rev-parse', '@{u}') == r.setup('rev-parse', 'HEAD')
    yield step('push', '-q', '--porcelain', 'origin', 'main')
    r.write('../peer/hooks/update', b'#!/bin/sh\ntest "$1" != refs/heads/reject\n').chmod(0o755)
    yield step('push', '-q', '--porcelain', 'origin', 'main:accept', 'main:reject')
    assert r.setup('for-each-ref', '--format=%(refname)', 'refs/remotes/origin') == (
        b'refs/remotes/origin/accept\nrefs/remotes/origin/main\n')


def push_upstream_partial(r):
    upstream_peer(r)
    r.setup('branch', 'other')
    r.write('../peer/hooks/update', b'#!/bin/sh\ntest "$1" != refs/heads/main\n').chmod(0o755)
    yield step('push', '--porcelain', '-u', 'origin', 'main', 'other')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    assert r.setup('config', 'branch.other.merge') == b'refs/heads/other\n'


def push_upstream_rebase(r):
    upstream_peer(r)
    for mode in ('never', 'local', 'remote', 'always'):
        r.setup('checkout', '-qb', mode)
        r.setup('config', 'branch.autoSetupRebase', mode)
        yield step('push', '--porcelain', '-u', 'origin', mode)
        config = r.setup('config', '--local', '--list')
        assert (f'branch.{mode}.rebase=true'.encode() in config) == (mode in ('remote', 'always'))
    r.setup('checkout', '-qb', 'auto')
    yield step('-c', 'push.autoSetupRemote=true', 'push', '--porcelain')
    assert r.setup('config', 'branch.auto.rebase') == b'true\n'


def push_setup_existing(r):
    upstream_peer(r)
    r.setup('config', 'branch.main.remote', 'old')
    r.setup('config', 'branch.main.merge', 'refs/heads/old')
    r.setup('config', 'branch.main.description', 'keep')
    r.write('.git/other', b'[branch "main"]\n\tmerge = refs/heads/included\n')
    r.setup('config', 'include.path', 'other')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ngit config branch.main.description updated\n').chmod(0o755)
    yield step('push', '--porcelain', '-u', 'origin', 'main:topic')
    assert r.setup('config', 'branch.main.description') == b'updated\n'
    assert r.setup('config', '--local', '--get-regexp', '^branch.main.').splitlines() == [
        b'branch.main.remote origin', b'branch.main.description updated', b'branch.main.merge refs/heads/topic']
    assert r.setup('config', '--get-all', 'branch.main.merge') == b'refs/heads/topic\nrefs/heads/included\n'


def push_setup_group(r):
    upstream_peer(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../next')
    r.setup('remote', 'add', 'second', '../next')
    r.setup('config', 'remotes.both', 'origin second')
    r.setup('config', 'branch.autoSetupRebase', 'remote')
    r.setup('branch', 'Topic.1')
    r.setup('config', 'branch.Topic.1.remote', 'old')
    r.write('../peer/hooks/update', b'#!/bin/sh\ntest "$1" != refs/heads/later\n').chmod(0o755)
    yield step('push', '--porcelain', '-u', 'both', 'main:topic', 'Topic.1:later')
    for name, target in [('main', 'topic'), ('Topic.1', 'later')]:
        assert r.setup('config', f'branch.{name}.remote') == b'second\n'
        assert r.setup('config', f'branch.{name}.merge') == f'refs/heads/{target}\n'.encode()
        assert r.setup('config', f'branch.{name}.rebase') == b'true\n'
    assert not r.setup('-C', '../peer', 'for-each-ref', 'refs/heads/later')
    assert r.setup('-C', '../next', 'rev-parse', 'later') == r.setup('rev-parse', 'Topic.1')


def push_setup_urls(r):
    upstream_peer(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../next')
    for url in ('../peer', '../next'):
        r.setup('config', '--add', 'remote.origin.pushurl', url)
    for name in ('old', 'also'):
        r.setup('config', '--add', 'branch.main.merge', 'refs/heads/'+name)
    yield step('push', '--porcelain', '-u', 'origin', 'main:topic')
    assert r.setup('config', '--get-all', 'branch.main.merge').splitlines() == [
        b'refs/heads/old', b'refs/heads/also', b'refs/heads/topic', b'refs/heads/topic']
    for url in ('../peer', '../next'):
        assert r.setup('-C', url, 'rev-parse', 'topic') == r.setup('rev-parse', 'main')


def push_setup_repeated(r):
    upstream_peer(r)
    r.setup('config', 'branch.autoSetupRebase', 'always')
    yield step('push', '--porcelain', '-u', 'origin', 'main:first', 'main:second')
    assert r.setup('config', '--get-all', 'branch.main.merge') == b'refs/heads/second\n'
    assert r.setup('config', '--get-all', 'branch.main.rebase') == b'true\n'


def push_invalid_tracking(r):
    upstream_peer(r)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch ran\n').chmod(0o755)
    for key in ('branch.other.remote', 'branch.main.pushRemote', 'branch.other.merge', 'remote.pushDefault'):
        yield step('-c', key, 'push', '-u', '--porcelain', 'origin', 'main:topic')
        assert not (r.root / 'ran').exists()
        assert not r.setup('-C', '../peer', 'for-each-ref')
        assert b'branch.main.' not in r.setup('config', '--local', '--list')
    yield step('-c', 'branch.other.merge=', 'push', '-u', '--porcelain', 'origin', 'main:topic')
    assert (r.root / 'ran').exists()


def push_multiple_merges(r):
    upstream_peer(r)
    r.setup('config', 'branch.main.remote', 'other')
    for branch in ('one', 'two'):
        r.setup('config', '--add', 'branch.main.merge', 'refs/heads/'+branch)
    yield step('push', '--porcelain', '-u', 'origin', 'main:topic')
    assert r.setup('config', '--get-all', 'branch.main.merge').splitlines() == [
        b'refs/heads/one', b'refs/heads/two', b'refs/heads/topic']


def push_invalid_rebase(r):
    upstream_peer(r)
    r.write('receive', b'#!/bin/sh\ntouch contacted\nexec git-receive-pack "$@"\n').chmod(0o755)
    for value in ('branch.autoSetupRebase=Remote', 'branch.autoSetupRebase'):
        yield step('-c', value, 'push', '-u', '--receive-pack=./receive', 'origin', 'main')
        assert not (r.root/'contacted').exists()
        assert not r.setup('-C', '../peer', 'for-each-ref')
        assert b'branch.main.' not in r.setup('config', '--local', '--list')


def push_symbolic_source(r):
    upstream_peer(r)
    r.setup('symbolic-ref', 'refs/heads/pointer', 'refs/heads/main')
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ncat >updates\n').chmod(0o755)
    for src, dst in [('pointer', 'main'), ('refs/heads/pointer:topic', 'topic')]:
        yield step('push', '--porcelain', '-u', 'origin', src)
        fields = (r.root/'updates').read_bytes().split()
        assert fields[0] == b'refs/heads/pointer' and fields[2] == b'refs/heads/' + dst.encode()
        assert r.setup('config', 'branch.main.merge').strip() == fields[2]
        assert b'branch.pointer.' not in r.setup('config', '--local', '--list')


def push_upstream(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    r.setup('remote', 'add', 'origin', '../peer')
    yield step('push', '-u', 'origin', 'HEAD:other')
    yield step('push', '--dry-run', '--set-upstream', 'origin', 'main:next')
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/other\n'
    r.setup('-C', '../peer', 'config', 'receive.denyDeletes', 'true')
    yield step('push', '-u', 'origin', ':other')
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/other\n'


def push_setup_without_target(r):
    upstream_peer(r)
    r.setup('config', 'remote.origin.receivepack', 'touch contacted; git-receive-pack')
    for mode in ('simple', 'upstream', 'tracking'):
        yield step('-c', 'push.default='+mode, 'push', '--porcelain', '-u', 'origin')
        assert not (r.root / 'contacted').exists()
        assert not r.setup('-C', '../peer', 'for-each-ref')
        assert b'branch.main.' not in r.setup('config', '--local', '--list')
    yield step('-c', 'push.autoSetupRemote=true', 'push', '--porcelain', '-u', 'origin')
    assert (r.root / 'contacted').exists()
    assert r.setup('rev-parse', '@{u}') == r.setup('rev-parse', 'main')


def push_auto_policy(r):
    upstream_peer(r)
    yield step('-c', 'push.autoSetupRemote=true', '-c', 'push.autoSetupRemote=false',
               'push', '--porcelain', 'origin')
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/main\n'
    assert r.setup('rev-parse', '@{u}') == r.setup('rev-parse', 'HEAD')


def send_pack_push_policy(r):
    upstream_peer(r)
    yield step('-c', 'push.autoSetupRemote=invalid', '-c', 'push.followTags=invalid',
               '-c', 'push.useForceIfIncludes=invalid', 'send-pack', '../peer', 'main')
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')


def push_setup_current(r):
    upstream_peer(r)
    yield step('-c', 'push.default=current', 'push', '--porcelain', '-u')
    assert r.setup('config', 'branch.main.remote') == b'origin\n'
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/main\n'


def push_simple_fallback(r):
    upstream_peer(r)
    r.setup('remote', 'rename', 'origin', 'one')
    yield step('push', '--porcelain', 'one')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../second')
    r.setup('remote', 'add', 'two', '../second')
    yield step('-c', 'push.default=upstream', 'push', '--porcelain', 'one')
    assert not r.setup('-C', '../peer', 'for-each-ref')
    yield step('push', '--porcelain', 'one')
    assert r.setup('rev-parse', 'one/main') == r.setup('rev-parse', 'HEAD')
    assert not r.setup('-C', '../second', 'for-each-ref')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')


def push_orphan_merge(r):
    upstream_peer(r)
    r.setup('branch', 'topic')
    r.setup('config', 'push.default', 'upstream')
    r.setup('config', 'branch.topic.merge', 'refs/heads/other')
    yield step('push', '--porcelain', 'origin', 'topic')
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/topic\n'
    r.setup('config', 'branch.topic.remote', 'origin')
    yield step('push', '--porcelain', 'origin', 'topic')
    assert r.setup('rev-parse', 'origin/other') == r.setup('rev-parse', 'topic')


def push_local_setup(r):
    upstream_peer(r)
    yield step('push', '--porcelain', '-u', '--dry-run', '../peer', 'HEAD:other')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    yield step('push', '--porcelain', '-u', '../peer', 'HEAD:other')
    assert r.setup('config', 'branch.main.remote') == b'../peer\n'
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/other\n'
    assert r.setup('rev-parse', 'origin/other') == r.setup('rev-parse', 'HEAD')
    yield step('-c', 'push.default=upstream', 'push', '--porcelain')
    yield step('push', '--porcelain', '-u', '../peer', ':other')
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/other\n'
    assert not r.setup('-C', '../peer', 'for-each-ref')


def push_local_alias_setup(r):
    upstream_peer(r)
    r.setup('config', 'url.../peer.insteadOf', 'shortcut')
    r.setup('config', 'branch.autoSetupRebase', 'remote')
    yield step('-c', 'push.autoSetupRemote=true', 'push', '--porcelain', 'shortcut')
    assert r.setup('config', 'branch.main.remote') == b'shortcut\n'
    assert r.setup('config', 'branch.main.rebase') == b'true\n'
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')


def push_local_setup_partial(r):
    upstream_peer(r)
    r.setup('branch', 'reject')
    r.setup('tag', 'label')
    r.write('../peer/hooks/update', b'#!/bin/sh\ntest "$1" != refs/heads/reject\n').chmod(0o755)
    yield step('push', '--porcelain', '-u', '../peer', 'main', 'reject', 'label')
    assert r.setup('config', 'branch.main.remote') == b'../peer\n'
    config = r.setup('config', '--local', '--list')
    assert b'branch.reject.' not in config and b'branch.label.' not in config
    assert r.setup('-C', '../peer', 'for-each-ref', '--format=%(refname)') == b'refs/heads/main\nrefs/tags/label\n'


def push_policy_order(r, declarations, plumbing=False):
    upstream_peer(r)
    r.write('receive', b'#!/bin/sh\ntouch contacted\nexec git-receive-pack "$@"\n').chmod(0o755)
    r.write('.git/hooks/pre-push', b'#!/bin/sh\ntouch ran\n').chmod(0o755)
    before = (r.root / '.git/config').read_bytes()
    command = 'send-pack' if plumbing else 'push'
    target = ('../peer', 'main:refs/heads/main') if plumbing else ('origin', 'main')
    settings = [arg for value in declarations for arg in ('-c', value)]
    # Configuration errors take precedence over usage and invalid lease arguments.
    for flags in [('--bad-option',), ('--force-with-lease=main:missing',), ('--no-signed',)]:
        yield step(*settings, command, '--receive-pack=./receive', *flags, *target)
        assert not (r.root / 'contacted').exists() and not (r.root / 'ran').exists()
        assert not r.setup('-C', '../peer', 'for-each-ref')
        assert (r.root / '.git/config').read_bytes() == before


def push_policy_child(r):
    from .nested import recursive_push
    next(recursive_push(r))
    for value in ('invalid', 'false'):
        r.setup('-C', 'sub', 'config', '--add', 'push.gpgSign', value)
    r.write('sub/.git/hooks/pre-push', b'#!/bin/sh\ntouch ran\n').chmod(0o755)
    yield step('push', '--recurse-submodules=on-demand', 'origin', 'HEAD:main')
    assert not (r.root / 'sub/ran').exists()
    for src, dest in [('.', '../parent.git'), ('sub', '../child.git')]:
        before = r.setup('-C', src, 'rev-parse', 'HEAD^')
        assert r.setup('-C', src, 'rev-parse', 'origin/main') == before
        assert r.setup('-C', dest, 'rev-parse', 'main') == before


def push_policy_group(r):
    upstream_peer(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../other')
    r.setup('remote', 'add', 'other', '../other')
    r.setup('config', 'remotes.both', 'origin other')
    for peer in ('../peer', '../other'):
        r.setup('-C', peer, 'config', 'receive.advertisePushOptions', 'true')
        r.write(peer + '/hooks/pre-receive', b'#!/bin/sh\ncat >/dev/null\n'
                b'printf "%s:%s:%s\\n" "$GIT_PUSH_OPTION_COUNT" "$GIT_PUSH_OPTION_0" '
                b'"$GIT_PUSH_OPTION_1" >options\n').chmod(0o755)
    for value in ('discard', '', 'first', 'two words'):
        r.setup('config', '--add', 'push.pushOption', value)
    # Invalid defaults fail once, not as independent errors from each remote.
    yield step('-c', 'push.default=invalid', 'push', 'both', 'main')
    yield step('-c', 'push.pushOption', 'push', '-ooverride', 'both', 'main')
    for peer in ('../peer', '../other'):
        assert not (r.root / peer / 'options').exists()
        assert not r.setup('-C', peer, 'for-each-ref')
    yield step('push', '-oreplaced', '--no-push-option', 'both', 'main')
    for peer in ('../peer', '../other'):
        assert (r.root / peer / 'options').read_bytes() == b'2:first:two words\n'
        assert r.setup('-C', peer, 'rev-parse', 'main') == r.setup('rev-parse', 'main')


def push_invalid_defaults(r):
    upstream_peer(r)
    r.setup('config', 'remote.origin.receivepack', 'touch contacted; git-receive-pack')
    for key, valid in [('push.default', 'current'), ('push.autoSetupRemote', 'true'),
                       ('push.followTags', 'false'), ('push.useForceIfIncludes', 'false'),
                       ('branch.autoSetupMerge', 'simple')]:
        yield step('-c', key+'=invalid', '-c', key+'='+valid, 'push', '--porcelain', 'origin', 'main')
        assert not (r.root / 'contacted').exists()
    yield step('-c', 'push.default', 'send-pack', '../peer', 'main')
    assert not r.setup('-C', '../peer', 'for-each-ref')


def auto_upstream(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    r.setup('remote', 'add', 'origin', '../peer')
    r.setup('config', 'push.autoSetupRemote', 'true')
    yield step('push', '--dry-run')
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    for mode in ('simple', 'upstream', 'current'):
        r.setup('checkout', '-qb', mode)
        yield step('-c', 'push.default='+mode, 'push')
        assert r.setup('rev-parse', '@{u}') == r.setup('rev-parse', 'HEAD')


def push_defaults(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--template=', '--object-format='+r.algo, '../new-peer')
    r.setup('remote', 'add', 'origin', '../new-peer')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/upstream')
    yield step('-c', 'push.default=upstream', 'push', '--porcelain')
    yield step('-c', 'push.default=current', 'push', '--porcelain')
    r.setup('branch', 'other')
    yield step('push', 'origin', '--all', '--porcelain')
    yield step('push', 'origin', '--delete', '--porcelain', 'other')
    r.setup('config', 'branch.main.pushRemote', 'origin')
    yield step('-c', 'remote.pushDefault=missing', '-c', 'push.default=current', 'push', '--porcelain')
    r.setup('-C', '../new-peer', 'fsck', '--full', '--strict')


def push_options(r, ssh=False):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../peer' if ssh else '../peer')
    r.setup('-C', '../peer', 'config', 'receive.advertisePushOptions', 'true')
    r.write('../peer/hooks/pre-receive', b'''#!/bin/sh
cat >/dev/null
echo "$GIT_PUSH_OPTION_COUNT:$GIT_PUSH_OPTION_0:$GIT_PUSH_OPTION_1" >>options
''').chmod(0o755)
    for value in ('ignored', '', 'one', 'two'):
        r.setup('config', '--add', 'push.pushOption', value)
    yield step('push', '-q', 'origin', 'main')
    yield step('push', '--porcelain', 'origin', '-o', 'three', '--push-option=four 4', 'main:topic')
    assert (r.base/'peer/options').read_bytes() == b'2:one:two\n2:three:four 4\n'
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def rewrite_peer(r, ssh=False, mode='multi'):
    seed(r)
    first = r.setup('rev-parse', 'HEAD').strip()
    r.setup('commit', '-qm', 'next', '--allow-empty')
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../peer' if ssh else '../peer')
    r.setup('-C', '../peer', 'config', 'receive.procReceiveRefs', 'refs/for/')
    r.write('../peer/hooks/proc-receive', b'''#!/usr/bin/env python3
import sys
reader, writer = sys.stdin.buffer, sys.stdout.buffer
def receive():
    while (n := int(reader.read(4), 16)):
        yield reader.read(n-4)
def send(*lines):
    for line in lines:
        writer.write(b'%04x' % (len(line)+4) + line)
    writer.write(b'0000')
    writer.flush()
list(receive())
send(b'version=1')
commands = list(receive())
mode = '''+repr(mode).encode()+b'''
if mode == 'reverse':
    reports = []
    for command in reversed(commands):
        old, new, name = command.strip().split()
        reports.extend([b'ok ' + name, b'option refname refs/heads/' + name.split(b'/')[-1], b'option new-oid ' + new])
    send(*reports)
else:
    command, = commands
    old, new, name = command.strip().split()
    if mode == 'multi':
        send(b'ok ' + name, b'option refname refs/heads/first', b'option new-oid '''+first+b'''',
             b'ok ' + name, b'option refname refs/heads/second', b'option old-oid '''+first+b'''', b'option forced-update')
    elif mode == 'reject':
        send(b'ng ' + name + b' denied by hook')
    else:
        options = {'plain': [], 'old': [b'old-oid '+old], 'new': [b'new-oid '+new],
                   'forced': [b'forced-update'], 'name': [b'refname refs/heads/out'],
                   'collision': [b'refname refs/heads/keep'],
                   'all': [b'forced-update', b'new-oid '+new, b'old-oid '+old, b'refname refs/heads/out']}
        send(b'ok ' + name, *(b'option '+field for field in options[mode]))
''').chmod(0o755)
    return first


def push_rewrites(r, ssh=False):
    first = rewrite_peer(r, ssh)
    yield step('push', '--porcelain', 'origin', 'HEAD:refs/for/main')
    assert r.setup('rev-parse', 'origin/first').strip() == first
    assert r.setup('rev-parse', 'origin/second') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def send_rewrites(r, case):
    ssh = case == 'ssh'
    mode = case if case in ('plain', 'old', 'new', 'forced', 'name', 'all', 'collision', 'reverse', 'reject') else 'multi'
    first = rewrite_peer(r, ssh, mode)
    head = r.setup('rev-parse', 'HEAD').strip()
    peer = '../peer'
    url = 'fixture:../peer' if ssh else peer
    flags = ['--helper-status']
    if case != 'untracked':
        flags.append('--remote=origin')
    specs = ['HEAD:refs/for/main']
    if case in ('collision', 'unmatched', 'same', 'rejected', 'stale', 'atomic', 'reverse'):
        # A push to the literal URL would also populate origin/keep before the test.
        r.setup('send-pack', '-q', peer, 'HEAD:refs/heads/keep')
        assert not r.setup('for-each-ref', 'refs/remotes/origin/')
    if case in ('same', 'rejected', 'stale', 'atomic', 'reverse'):
        source = 'HEAD' if case in ('same', 'reverse') else 'HEAD^'
        specs = [source+':refs/heads/keep', 'HEAD:refs/heads/new', *specs]
    if case == 'reverse':
        specs.append('HEAD^:refs/for/topic')
    if case == 'stale':
        flags.append('--force-with-lease=keep:')
    if case in ('atomic', 'dry'):
        flags.append('--atomic' if case == 'atomic' else '--dry-run')
    if case == 'ordinary':
        flags.append('--no-helper-status')
    if case == 'stdin':
        yield step('send-pack', *flags, '--stdin', url, data=b'HEAD:refs/for/main\n')
    else:
        yield step('send-pack', *flags, url, *specs)
    if mode == 'multi' and case not in ('atomic', 'dry', 'untracked'):
        assert r.setup('rev-parse', 'origin/first').strip() == first
        assert r.setup('rev-parse', 'origin/second').strip() == head
    elif mode == 'reverse':
        assert r.setup('rev-parse', 'origin/main').strip() == head
        assert r.setup('rev-parse', 'origin/topic').strip() == first
    elif mode in ('name', 'all', 'collision'):
        target = 'keep' if mode == 'collision' else 'out'
        assert r.setup('rev-parse', 'origin/'+target).strip() == head
    else:
        assert not r.setup('for-each-ref', 'refs/remotes/origin/')
    if case in ('same', 'rejected', 'stale', 'reverse'):
        assert r.setup('-C', peer, 'rev-parse', 'new').strip() == head
        assert r.setup('rev-parse', 'origin/new').strip() == head
    if case in ('rejected', 'stale', 'atomic', 'collision'):
        assert r.setup('-C', peer, 'rev-parse', 'keep').strip() == head
    if case in ('unmatched', 'rejected', 'stale', 'atomic'):
        assert not r.setup('for-each-ref', 'refs/remotes/origin/keep')
    if case == 'same':
        assert r.setup('rev-parse', 'origin/keep').strip() == head
    if case == 'atomic':
        assert not r.setup('-C', peer, 'for-each-ref', 'refs/heads/new')
    assert not r.setup('-C', peer, 'for-each-ref', 'refs/for/')
    r.setup('-C', peer, 'fsck', '--full', '--strict')


def late_receiver(r, code):
    action = 'kill -TERM $$' if code == 'signal' else f'exit {code}'
    r.write('gate', f'''#!/bin/sh
echo call >>calls
git receive-pack "$@"
{action}
'''.encode()).chmod(0o755)
    return '--exec=./gate'


def send_exit(r, case, code=42, *, helper=True):
    upstream_peer(r)
    peer = '../peer'
    url = peer
    flags = [late_receiver(r, code), '--remote=origin']
    if helper:
        flags.append('--helper-status')
    if case == 'ssh':
        ssh_script(r)
        url = 'fixture:../peer'
        r.setup('remote', 'set-url', 'origin', url)
    specs = ['main']
    published = {'main'}
    tracked = {'main'}
    if case in ('reject', 'mixed', 'remote-atomic'):
        r.write('../peer/hooks/update', b'#!/bin/sh\ntest "$1" != refs/heads/main\n').chmod(0o755)
        if case != 'reject':
            specs.append('main:second')
        if case == 'remote-atomic':
            flags.append('--atomic')
        published = tracked = {'second'} if case == 'mixed' else set()
    elif case in ('same', 'unmatched', 'local', 'atomic', 'stale', 'delete'):
        if case in ('local', 'atomic'):
            r.setup('commit', '--allow-empty', '-qm', 'advance')
            specs = ['main~1:refs/heads/main', 'main:second']
            if case == 'atomic':
                flags.append('--atomic')
                tracked = set()
            else:
                published.add('second')
                tracked = {'second'}
        elif case == 'unmatched':
            specs = ['refs/heads/other*:refs/heads/other*']
            tracked = set()
        elif case == 'stale':
            flags.append('--force-with-lease=main:')
            specs = [':main']
            tracked = set()
        if case == 'delete':
            r.setup('push', 'origin', 'main')
            assert r.setup('rev-parse', 'origin/main') == r.setup('rev-parse', 'HEAD')
            r.setup('-C', peer, 'config', 'receive.denyDeleteCurrent', 'ignore')
            specs = [':main']
            published = tracked = set()
        else:
            r.setup('send-pack', peer, 'main')
            assert not r.setup('for-each-ref', 'refs/remotes/origin/')
    elif case in ('dry', 'empty', 'match'):
        if case == 'dry':
            flags.append('--dry-run')
        else:
            specs = [':' if case == 'empty' else 'absent']
        published = tracked = set()
    if case == 'stdin':
        yield step('send-pack', *flags, '--stdin', url, data=b'main\n')
    else:
        yield step('send-pack', *flags, url, *specs)
    assert (r.root/'calls').read_bytes() == b'call\n'
    head = r.setup('rev-parse', 'HEAD').strip()
    for args, prefix, names in [(('-C', peer), 'refs/heads/', published), ((), 'refs/remotes/origin/', tracked)]:
        refs = r.setup(*args, 'for-each-ref', '--format=%(refname) %(objectname)', prefix)
        assert refs.splitlines() == [(prefix+name).encode()+b' '+head for name in sorted(names)]
    r.setup('-C', peer, 'fsck', '--strict')


def send_late_report(r, case):
    # Exercise the same receipt and tracking assertions with a failing service wrapper.
    fixture = send_rewrites(r, 'multi') if case == 'rewrite' else send_partial_report(r, case)
    for args, data in fixture:
        yield step('send-pack', late_receiver(r, 42), *args[1:], data=data)
    assert (r.root/'calls').read_bytes() == b'call\n'


def filter_receive_report(r, mode):
    # Filter actual receive-pack packets after publication, not the updates.
    r.write('../peer/hooks/receive-report', b'''#!/usr/bin/env python3
import sys
mode = '''+repr(mode).encode()+b'''
reader, writer = sys.stdin.buffer, sys.stdout.buffer
while True:
    header = reader.read(4)
    size = int(header, 16)
    if not size:
        writer.write(header)
        break
    packet = reader.read(size-4)
    if mode == 'unpack' and packet.startswith(b'unpack ok'):
        packet = packet.replace(b'unpack ok', b'unpack no')
    if packet.startswith(b'ok '):
        name = packet[3:].rstrip(b'\\n')
        if isinstance(mode, str) and (mode == 'both' or name.endswith(b'/'+mode.encode())):
            continue
        if isinstance(mode, bytes):
            with open('verdict-input', 'ab') as log:
                log.write(name+b'\\n')
        if isinstance(mode, bytes) and name != b'refs/heads/keep':
            packet = mode.replace(b'%ref', name)+b'\\n'
            header = b'%04x' % (len(packet)+4)
    writer.write(header+packet)
sys.exit(mode == 'veto')
''').chmod(0o755)


def send_invalid_status(r, case, *, helper=True, code=0):
    upstream_peer(r)
    peer = url = '../peer'
    dest = 'main'
    spec = 'main'
    flags = [late_receiver(r, code)]
    if helper:
        flags.append('--helper-status')
    if case != 'untracked':
        flags.append('--remote=origin')
    if case == 'ssh':
        ssh_script(r)
        url = 'fixture:../peer'
        r.setup('remote', 'set-url', 'origin', url)
    if case in ('advance', 'delete', 'force', 'lease'):
        r.setup('push', 'origin', 'main')
        if case == 'delete':
            r.setup('-C', peer, 'config', 'receive.denyDeleteCurrent', 'ignore')
            spec = ':main'
        elif case == 'force':
            r.setup('commit', '--amend', '-qm', 'replacement')
            spec = '+main'
        else:
            r.setup('commit', '--allow-empty', '-qm', 'advance')
            if case == 'lease':
                flags.append('--force-with-lease')
    if case == 'unmatched':
        r.setup('send-pack', peer, 'main:keep')
    if case == 'rename':
        dest = 'topic'
        spec = 'HEAD:refs/heads/topic'
    if case in ('atomic', 'quiet', 'verbose'):
        flags.append('--'+case)
    if case == 'option':
        r.setup('-C', peer, 'config', 'receive.advertisePushOptions', 'true')
        flags.append('--push-option=review')
    before = r.setup('for-each-ref', 'refs/remotes/')
    filter_receive_report(r, b'no %ref' if case == 'no' else b'unknown-status %ref')
    if case == 'stdin':
        yield step('send-pack', *flags, '--stdin', url, data=b'main\n')
    else:
        yield step('send-pack', *flags, url, spec)
    assert (r.root/'calls').read_bytes() == b'call\n'
    assert (r.root/peer/'verdict-input').read_bytes() == b'refs/heads/'+dest.encode()+b'\n'
    assert r.setup('for-each-ref', 'refs/remotes/') == before
    expected = b'' if case == 'delete' else r.setup('rev-parse', 'HEAD')
    assert r.setup('-C', peer, 'for-each-ref', '--format=%(objectname)', 'refs/heads/'+dest) == expected
    r.setup('-C', peer, 'fsck', '--strict')


def send_partial_report(r, mode):
    upstream_peer(r)
    filter_receive_report(r, mode)
    yield step('send-pack', '--helper-status', '--remote=origin', '../peer', 'main:first', 'main:second')
    for branch in ('first', 'second'):
        assert r.setup('-C', '../peer', 'rev-parse', branch) == r.setup('rev-parse', 'HEAD')
        if mode in ('both', 'veto', branch):
            assert not r.setup('for-each-ref', 'refs/remotes/origin/'+branch)
        else:
            assert r.setup('rev-parse', 'origin/'+branch) == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../peer', 'fsck', '--strict')


def push_rewrite_upstream(r):
    fixture = push_rewrites(r)
    args, _ = next(fixture)
    yield step('push', '-u', *args[1:])
    assert b'branch.main.' not in r.setup('config', '--local', '--list')
    r.setup('-C', '../peer', 'config', 'receive.procReceiveRefs', 'refs/heads/')
    yield step('push', '-u', '--porcelain', 'origin', 'HEAD:refs/heads/topic')
    assert r.setup('config', 'branch.main.merge') == b'refs/heads/topic\n'
    assert r.setup('rev-parse', 'origin/first') == r.setup('rev-parse', 'HEAD^')
    assert r.setup('rev-parse', 'origin/second') == r.setup('rev-parse', 'HEAD')


def remote_diagnostics(r, ssh=False):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '../peer')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../peer' if ssh else '../peer')
    # A server refusal must never be mistaken for the client's own
    # unsupported-feature sentinel, even after receiving a full pack.
    hook = r.write('../peer/hooks/pre-receive', b'''#!/bin/sh
cat >/dev/null
echo 'rejecting update' >&2
echo 'fatal: not supported by fori yet: nested server diagnostic' >&2
exit 1
''')
    hook.chmod(0o755)
    yield step('push', '--porcelain', 'origin', 'main')
    hook.write_bytes(b'#!/bin/sh\ncat >/dev/null\necho hello >&2\n')
    yield step('push', '--porcelain', 'origin', 'HEAD:main', 'HEAD:next')
    hook.write_bytes(b'''#!/bin/sh
cat >/dev/null
printf '  ERROR: message\\nwarning: test\\nhinting: plain\\nSUCCESS\\n\\033[31mred\\033[m\\033[2K\\007\\n' >&2
''')
    yield step('-c', 'color.remote=always', '-c', 'color.remote.error=blue',
               'push', '--porcelain', 'origin', 'HEAD:refs/heads/keywords')
    hook.unlink()
    r.setup('-C', '../peer', 'config', 'transfer.fsckObjects', 'true')
    # Isolate the intentionally invalid sender from the checked repository.
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../sender')
    r.write('../sender/.gitmodules', b'[submodule "sub"]\npath = -sub\nurl = ./upstream\n')
    r.setup('-C', '../sender', 'add', '.gitmodules')
    r.setup('-C', '../sender', 'commit', '-qm', 'invalid submodule path')
    yield step('-C', '../sender', 'push', '--porcelain', 'fixture:../peer' if ssh else '../peer', 'HEAD:refs/heads/rejected')
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def push_refmaps(r):
    seed(r)
    r.setup('init', '-q', '--bare', '--object-format='+r.algo, '-b', 'main', '../peer')
    r.setup('remote', 'add', 'dst', '../peer')
    r.setup('tag', 'v1')
    r.setup('config', 'remote.dst.push', '+refs/heads/*:refs/remotes/src/*')
    yield step('push', 'dst', 'main:frotz', 'main:refs/heads/frotz')
    yield step('push', '--dry-run', 'dst', 'main:frotz', 'main:frotz')
    yield step('push', 'dst', './refs/heads/main:frotz')
    yield step('push', 'dst', 'main')
    yield step('push', 'dst', 'tag', 'v1')
    yield step('push', '--delete', 'dst', 'tag', 'v1')
    yield step('push', 'dst', 'main:src/main')
    r.setup('config', '--unset', 'remote.dst.push')
    r.setup('config', 'push.default', 'upstream')
    r.setup('config', 'branch.main.remote', 'dst')
    r.setup('config', 'branch.main.merge', 'refs/heads/trunk')
    yield step('push', 'dst', 'main')
    assert r.setup('-C', '../peer', 'rev-parse', 'refs/heads/trunk') == r.setup('rev-parse', 'HEAD')
    oid = r.setup('rev-parse', 'HEAD')
    yield step('rev-list', '--objects', '--stdin', '--not', '--exclude-hidden=receive', '--all',
               '--alternate-refs', '--quiet', '--connectivity-check=full', data=oid)
    if r.setup('rev-parse', '--show-ref-format').strip() == b'files':
        # During clone HEAD is a deliberate placeholder until connectivity passes.
        r.write('.git/HEAD', b'ref: refs/heads/.invalid\n')
        yield step('rev-list', '--objects', '--stdin', '--not', '--all', '--alternate-refs',
                   '--quiet', '--connectivity-check=full', data=oid)
        r.write('.git/HEAD', b'ref: refs/heads/main\n')
    yield step('fetch', '-q', 'dst', '+refs/heads/*:refs/imported/dst/*')
    assert r.setup('rev-parse', 'refs/imported/dst/trunk') == oid
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def push_tracking_lease(r):
    seed(r)
    r.setup('clone', '--bare', '--no-local', '-q', '.', '../peer')
    r.setup('-C', '../peer', 'config', '--remove-section', 'remote.origin')
    r.setup('remote', 'add', 'origin', '../peer')
    r.setup('-C', '../peer', 'branch', 'other')
    r.setup('-C', '../peer', 'symbolic-ref', 'HEAD', 'refs/heads/other')
    r.setup('fetch', '-q', 'origin')
    r.setup('commit', '--allow-empty', '-qm', 'new')
    yield step('push', '--force-with-lease=./refs/heads/main', 'origin', 'main')
    yield step('push', '--force-with-lease=main:main', '-f', 'origin', 'main')
    yield step('push', '--force-with-lease=main:main^', '-f', 'origin', ':main')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def legacy_unadvertised(r):
    seed(r)
    old = r.setup('rev-parse', 'HEAD').strip().decode()
    r.setup('commit', '--allow-empty', '-qm', 'next')
    r.setup('init', '-q', '-b', 'main', '--object-format='+r.algo, '../client')
    yield step('-C', '../client', '-c', 'protocol.version=0', 'fetch', '../repo', old)
    r.setup('tag', '-am', 'peeled', 'annotated', old)
    modules = r.base/'client/.git/modules'
    modules.mkdir()
    yield step('-C', '../client', '-c', 'protocol.version=0', 'fetch', '../repo', old)
    yield step('-C', '../client', '-c', 'protocol.version=0', 'fetch', '../repo', old, '1'*len(old))
    assert not (modules.parent/'FETCH_HEAD').read_bytes()
    assert not r.setup('-C', '../client', 'for-each-ref')
    modules.rmdir()
    r.setup('config', 'uploadpack.allowReachableSHA1InWant', 'true')
    yield step('-C', '../client', '-c', 'protocol.version=0', 'fetch', '-q', '../repo', old)
    r.setup('-C', '../client', 'fsck', '--full', '--strict')


def push_snapshots(r, ssh=False):
    r.write('a/leaf', b'a' * 500)
    r.write('file', b'file')
    r.write('a.c', b'unchanged')
    r.write('sibling/x/y', b'untouched')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'boundary')
    r.setup('clone', '--bare', '--no-local', '-q', '.', '../peer')
    r.setup('-C', '../peer', 'config', '--remove-section', 'remote.origin')
    if ssh:
        ssh_script(r)
    url = 'fixture:../peer' if ssh else '../peer'
    r.setup('rm', '-qr', 'a', 'file')
    r.write('a', b'intermediate')
    r.write('file/sub', b'b' * 500)
    r.setup('add', '.')
    r.setup('commit', '-qm', 'intermediate file-directory swaps')
    r.setup('rm', '-qr', 'file', 'a')
    r.write('a/leaf', b'a' * 499 + b'z')
    r.write('file', b'restored')
    r.setup('add', '.')
    r.setup('commit', '-qm', 'final')
    r.setup('commit', '-qm', 'same tree', '--allow-empty')
    yield step('push', '--porcelain', url, 'main')
    assert r.setup('-C', '../peer', 'show', 'main~2:a') == b'intermediate'
    assert r.setup('-C', '../peer', 'show', 'main~2:file/sub') == b'b' * 500
    assert r.setup('-C', '../peer', 'rev-parse', 'main') == r.setup('rev-parse', 'HEAD')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')


def push_roundtrip(r, ssh=False):
    seed(r)
    r.setup('clone', '--bare', '--no-local', '-q', '.', '../peer')
    r.setup('-C', '../peer', 'config', '--remove-section', 'remote.origin')
    r.setup('-C', '../peer', 'config', 'gc.auto', '0')
    r.setup('-C', '../peer', 'config', 'maintenance.auto', 'false')
    if ssh:
        ssh_script(r)
    r.setup('remote', 'add', 'origin', 'fixture:../peer' if ssh else '../peer')
    r.setup('config', 'branch.main.remote', 'origin')
    r.setup('config', 'branch.main.merge', 'refs/heads/main')
    r.setup('fetch', '--no-tags', 'origin')
    r.write('.git/hooks/pre-push', b'''#!/bin/sh
printf '%s %s\\n' "$1" "$2" >>hook-log
cat >>hook-log
if test -f veto; then exit 1; fi
''').chmod(0o755)
    r.setup('branch', 'base')
    r.write('extra', b'abc' * 1000)
    r.setup('add', 'extra')
    r.setup('commit', '-qm', 'extra')
    yield step('push', '--dry-run', '--porcelain', 'origin', 'main')
    yield step('push', '--porcelain')
    yield step('push', '--porcelain', 'origin', 'main')
    yield step('push', '--porcelain', 'origin', 'HEAD:refs/heads/feature')
    r.setup('tag', '-am', 'tagged', 'v1')
    r.setup('tag', 'light')
    yield step('push', '--tags', '--porcelain', 'origin')
    yield step('push', '--porcelain', 'origin', 'base:feature')
    yield step('push', '--atomic', '--porcelain', 'origin', 'base:feature', 'base:other')
    yield step('push', '--force-with-lease=feature:', '--porcelain', 'origin', 'base:feature')
    yield step('push', '--force-with-lease', '--porcelain', 'origin', 'base:feature')
    yield step('push', '--atomic', '--porcelain', 'origin', 'main:feature', 'base:other')
    yield step('push', '--porcelain', '--delete', 'origin', 'feature')
    r.write('veto', b'')
    yield step('push', '--porcelain', 'origin', 'main:refused')
    yield step('ls-remote', '--refs', 'origin')
    r.setup('-C', '../peer', 'fsck', '--full', '--strict')
    r.setup('fsck', '--full', '--strict')


cases = {'init.storage': object_storage, 'init.environment': init_environment, 'init.formats': init_repo, 'init.templates': init_templates, 'clone.local': clone_repo, 'clone.phases': clone_phases, 'clone.bundle': clone_bundle, 'fetch.bundle': fetch_bundle, 'fetch.linked-bundle': linked_bundle, 'clone.worktree': clone_worktree, 'clone.ssh-arguments': clone_ssh_arguments, 'clone.ssh': lambda r: clone_repo(r, ssh=True),
         'push.refmaps': push_refmaps, 'push.tracking-lease': push_tracking_lease,
         'push.group': push_group, 'push.partial': push_partial, 'push.selection': push_selection,
         'send-pack.match-missing': lambda r: send_match_failure(r, 'missing'),
         'send-pack.match-source': lambda r: send_match_failure(r, 'source'),
         'send-pack.match-destination': lambda r: send_match_failure(r, 'destination'),
         'send-pack.match-delete': lambda r: send_match_failure(r, 'delete'),
         'send-pack.match-ambiguous-delete': lambda r: send_match_failure(r, 'ambiguous-delete'),
         'send-pack.match-duplicate': lambda r: send_match_failure(r, 'duplicate'),
         'send-pack.match-triple': lambda r: send_match_failure(r, 'triple'),
         'send-pack.match-excluded': lambda r: send_match_failure(r, 'excluded'),
         'send-pack.match-unqualified': lambda r: send_match_failure(r, 'unqualified'),
         'send-pack.match-tree': lambda r: send_match_failure(r, 'tree'),
         'send-pack.match-mixed': lambda r: send_match_failure(r, 'mixed'),
         'send-pack.match-ordered': lambda r: send_match_failure(r, 'ordered'),
         'send-pack.match-valid-first': lambda r: send_match_failure(r, 'valid-first'),
         'send-pack.match-valid-last': lambda r: send_match_failure(r, 'valid-last'),
         'send-pack.match-stdin': lambda r: send_match_failure(r, 'stdin'),
         'send-pack.match-signed': lambda r: send_match_failure(r, 'signed'),
         'send-pack.match-option': lambda r: send_match_failure(r, 'option'),
         'send-pack.match-dry': lambda r: send_match_failure(r, 'dry'),
         'send-pack.match-atomic': lambda r: send_match_failure(r, 'atomic'),
         'send-pack.exit-success': lambda r: send_exit(r, 'accept', 0),
         'send-pack.exit-odd': lambda r: send_exit(r, 'accept', 7),
         'send-pack.exit-even': lambda r: send_exit(r, 'accept'),
         'send-pack.exit-high': lambda r: send_exit(r, 'accept', 143),
         'send-pack.exit-max': lambda r: send_exit(r, 'accept', 255),
         'send-pack.exit-signal': lambda r: send_exit(r, 'accept', 'signal'),
         'send-pack.exit-ordinary': lambda r: send_exit(r, 'accept', helper=False),
         'send-pack.exit-ssh': lambda r: send_exit(r, 'ssh'),
         'send-pack.exit-stdin': lambda r: send_exit(r, 'stdin'),
         'send-pack.exit-delete': lambda r: send_exit(r, 'delete'),
         'send-pack.exit-reject': lambda r: send_exit(r, 'reject'),
         'send-pack.exit-reject-odd': lambda r: send_exit(r, 'reject', 7),
         'send-pack.exit-mixed': lambda r: send_exit(r, 'mixed'),
         'send-pack.exit-mixed-ordinary': lambda r: send_exit(r, 'mixed', helper=False),
         'send-pack.exit-remote-atomic': lambda r: send_exit(r, 'remote-atomic'),
         'send-pack.exit-local': lambda r: send_exit(r, 'local'),
         'send-pack.exit-atomic': lambda r: send_exit(r, 'atomic'),
         'send-pack.exit-atomic-ordinary': lambda r: send_exit(r, 'atomic', helper=False),
         'send-pack.exit-stale': lambda r: send_exit(r, 'stale'),
         'send-pack.exit-same': lambda r: send_exit(r, 'same'),
         'send-pack.exit-same-ordinary': lambda r: send_exit(r, 'same', helper=False),
         'send-pack.exit-unmatched': lambda r: send_exit(r, 'unmatched'),
         'send-pack.exit-dry': lambda r: send_exit(r, 'dry'),
         'send-pack.exit-dry-ordinary': lambda r: send_exit(r, 'dry', helper=False),
         'send-pack.exit-empty': lambda r: send_exit(r, 'empty'),
         'send-pack.exit-empty-ordinary': lambda r: send_exit(r, 'empty', 7, helper=False),
         'send-pack.exit-match': lambda r: send_exit(r, 'match'),
         'send-pack.exit-rewrite': lambda r: send_late_report(r, 'rewrite'),
         'send-pack.exit-drop-first': lambda r: send_late_report(r, 'first'),
         'send-pack.exit-drop-both': lambda r: send_late_report(r, 'both'),
         'send-pack.exit-unpack': lambda r: send_late_report(r, 'unpack'),
         'send-pack.report-unpack': lambda r: send_partial_report(r, 'unpack'),
         'send-pack.invalid-create': lambda r: send_invalid_status(r, 'create'),
         'send-pack.invalid-ordinary': lambda r: send_invalid_status(r, 'create', helper=False),
         'send-pack.invalid-late': lambda r: send_invalid_status(r, 'create', code=42),
         'send-pack.invalid-late-ordinary': lambda r: send_invalid_status(r, 'create', helper=False, code=42),
         'send-pack.invalid-no': lambda r: send_invalid_status(r, 'no'),
         'send-pack.invalid-untracked': lambda r: send_invalid_status(r, 'untracked'),
         'send-pack.invalid-ssh': lambda r: send_invalid_status(r, 'ssh'),
         'send-pack.invalid-stdin': lambda r: send_invalid_status(r, 'stdin'),
         'send-pack.invalid-rename': lambda r: send_invalid_status(r, 'rename'),
         'send-pack.invalid-advance': lambda r: send_invalid_status(r, 'advance'),
         'send-pack.invalid-advance-ordinary': lambda r: send_invalid_status(r, 'advance', helper=False),
         'send-pack.invalid-delete': lambda r: send_invalid_status(r, 'delete'),
         'send-pack.invalid-delete-ordinary': lambda r: send_invalid_status(r, 'delete', helper=False),
         'send-pack.invalid-force': lambda r: send_invalid_status(r, 'force'),
         'send-pack.invalid-lease': lambda r: send_invalid_status(r, 'lease'),
         'send-pack.invalid-unmatched': lambda r: send_invalid_status(r, 'unmatched'),
         'send-pack.invalid-atomic': lambda r: send_invalid_status(r, 'atomic'),
         'send-pack.invalid-option': lambda r: send_invalid_status(r, 'option'),
         'send-pack.invalid-quiet': lambda r: send_invalid_status(r, 'quiet', helper=False),
         'send-pack.invalid-verbose': lambda r: send_invalid_status(r, 'verbose', helper=False),
         'push.atomic-missing': lambda r: refused_push_exchange(r, 'push', 'atomic', 'normal'),
         'push.atomic-same': lambda r: refused_push_exchange(r, 'push', 'atomic', 'same'),
         'push.atomic-dry': lambda r: refused_push_exchange(r, 'push', 'atomic', 'dry-run'),
         'push.atomic-ssh': lambda r: refused_push_exchange(r, 'push', 'atomic', 'ssh'),
         'push.atomic-masked': lambda r: refused_push_exchange(r, 'push', 'atomic', 'masked'),
         'push.atomic-exit': lambda r: refused_push_exchange(r, 'push', 'atomic', 'exit'),
         'push.atomic-status': lambda r: refused_push_exchange(r, 'push', 'atomic', 'status'),
         'push.atomic-signed': lambda r: refused_push_exchange(r, 'push', 'atomic', 'signed'),
         'push.atomic-optional': lambda r: refused_push_exchange(r, 'push', 'atomic', 'optional'),
         'push.atomic-option': lambda r: refused_push_exchange(r, 'push', 'atomic', 'option'),
         'push.atomic-veto': lambda r: refused_push_exchange(r, 'push', 'atomic', 'veto'),
         'push.atomic-no-verify': lambda r: refused_push_exchange(r, 'push', 'atomic', 'no-verify'),
         'push.atomic-empty': lambda r: atomic_selection(r, 'push', 'empty'),
         'push.atomic-unmatched': lambda r: atomic_selection(r, 'push', 'unmatched'),
         'push.atomic-excluded': lambda r: atomic_selection(r, 'push', 'excluded'),
         'push.atomic-reject': lambda r: atomic_selection(r, 'push', 'reject'),
         'push.atomic-mixed': lambda r: atomic_selection(r, 'push', 'mixed'),
         'push.atomic-delete': lambda r: atomic_selection(r, 'push', 'delete'),
         'push.atomic-uncovered-first': lambda r: atomic_uncovered(r, []),
         'push.atomic-uncovered-skip': lambda r: atomic_uncovered(r, ['--no-verify']),
         'push.atomic-uncovered-dry': lambda r: atomic_uncovered(r, ['--dry-run', '--no-verify']),
         'push.atomic-first-new': lambda r: atomic_first(r, 'new'),
         'push.atomic-first-dry': lambda r: atomic_first(r, 'dry'),
         'push.atomic-first-reject': lambda r: atomic_first(r, 'reject'),
         'push.atomic-first-same': lambda r: atomic_first(r, 'same'),
         'push.atomic-first-delete': lambda r: atomic_first(r, 'delete'),
         'push.atomic-first-check': lambda r: atomic_first(r, 'check'),
         'push.atomic-first-optional': lambda r: atomic_first(r, 'optional'),
         'push.atomic-boundary-new': lambda r: atomic_boundary(r, 'new'),
         'push.atomic-boundary-same': lambda r: atomic_boundary(r, 'same'),
         'push.atomic-boundary-reject': lambda r: atomic_boundary(r, 'reject'),
         'push.atomic-boundary-mixed': lambda r: atomic_boundary(r, 'mixed'),
         'push.atomic-boundary-dry': lambda r: atomic_boundary(r, 'dry'),
         'push.atomic-boundary-three': lambda r: atomic_boundary(r, 'three'),
         'push.atomic-boundary-upstream': lambda r: atomic_boundary(r, 'upstream'),
         'push.atomic-boundary-lease': lambda r: atomic_boundary(r, 'lease'),
         'push.atomic-boundary-quiet': lambda r: atomic_boundary(r, 'quiet'),
         'push.atomic-boundary-verbose': lambda r: atomic_boundary(r, 'verbose'),
         'push.atomic-boundary-earlier-veto': lambda r: atomic_boundary(r, 'first-veto'),
         'push.atomic-boundary-check-covered': lambda r: atomic_boundary(r, 'check-covered'),
         'push.atomic-boundary-check-dry': lambda r: atomic_boundary(r, 'check-dry'),
         'push.atomic-boundary-check-missing': lambda r: atomic_boundary(r, 'check-missing'),
         'push.atomic-boundary-check-veto': lambda r: atomic_boundary(r, 'check-first-veto'),
         'push.atomic-last-new': lambda r: atomic_last_url(r, 'new'),
         'push.atomic-last-veto': lambda r: atomic_last_url(r, 'veto'),
         'push.atomic-last-first-veto': lambda r: atomic_last_url(r, 'first-veto'),
         'push.atomic-last-same': lambda r: atomic_last_url(r, 'same'),
         'push.atomic-last-same-veto': lambda r: atomic_last_url(r, 'same-veto'),
         'push.atomic-last-first-same': lambda r: atomic_last_url(r, 'first-same'),
         'push.atomic-last-both-same': lambda r: atomic_last_url(r, 'both-same'),
         'push.atomic-last-reject': lambda r: atomic_last_url(r, 'reject'),
         'push.atomic-last-reject-veto': lambda r: atomic_last_url(r, 'reject-veto'),
         'push.atomic-last-mixed': lambda r: atomic_last_url(r, 'mixed'),
         'push.atomic-last-plain': lambda r: atomic_last_url(r, 'plain'),
         'push.atomic-last-plain-veto': lambda r: atomic_last_url(r, 'plain-veto'),
         'push.atomic-last-dry': lambda r: atomic_last_url(r, 'dry'),
         'push.atomic-last-dry-veto': lambda r: atomic_last_url(r, 'dry-veto'),
         'push.atomic-last-quiet': lambda r: atomic_last_url(r, 'quiet'),
         'push.atomic-last-verbose': lambda r: atomic_last_url(r, 'verbose'),
         'push.atomic-last-no-verify': lambda r: atomic_last_url(r, 'no-verify'),
         'push.atomic-last-three': lambda r: atomic_last_url(r, 'three'),
         'push.atomic-last-three-veto': lambda r: atomic_last_url(r, 'three-veto'),
         'push.atomic-last-upstream': lambda r: atomic_last_url(r, 'upstream'),
         'push.atomic-last-option': lambda r: atomic_last_url(r, 'option'),
         'push.atomic-last-lease': lambda r: atomic_last_url(r, 'lease'),
         'push.atomic-last-reset': lambda r: atomic_last_url(r, 'reset'),
         'push.atomic-urls-first': lambda r: atomic_urls(r, 'first', 'same'),
         'push.atomic-urls-middle': lambda r: atomic_urls(r, 'second', 'same'),
         'push.atomic-urls-first-reject': lambda r: atomic_urls(r, 'first', 'reject'),
         'push.atomic-urls-middle-reject': lambda r: atomic_urls(r, 'second', 'reject'),
         'push.atomic-urls-first-dry': lambda r: atomic_urls(r, 'first', 'dry'),
         'push.atomic-urls-middle-dry': lambda r: atomic_urls(r, 'second', 'dry'),
         'push.atomic-only': lambda r: atomic_only(r, 'normal'),
         'push.atomic-only-option': lambda r: atomic_only(r, 'option'),
         'push.atomic-only-missing': lambda r: atomic_only(r, 'missing'),
         'push.atomic-only-dry': lambda r: atomic_only(r, 'dry-run'),
         'push.atomic-only-parent-veto': lambda r: atomic_only(r, 'parent-veto'),
         'push.atomic-only-child-veto': lambda r: atomic_only(r, 'child-veto'),
         'push.atomic-only-no-verify': lambda r: atomic_only(r, 'no-verify'),
         'send-pack.atomic-missing': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'normal'),
         'send-pack.atomic-same': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'same'),
         'send-pack.atomic-dry': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'dry-run'),
         'send-pack.atomic-ssh': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'ssh'),
         'send-pack.atomic-masked': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'masked'),
         'send-pack.atomic-exit': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'exit'),
         'send-pack.atomic-status': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'status'),
         'send-pack.atomic-signed': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'signed'),
         'send-pack.atomic-optional': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'optional'),
         'send-pack.atomic-option': lambda r: refused_push_exchange(r, 'send-pack', 'atomic', 'option'),
         'send-pack.atomic-empty': lambda r: atomic_selection(r, 'send-pack', 'empty'),
         'send-pack.atomic-unmatched': lambda r: atomic_selection(r, 'send-pack', 'unmatched'),
         'send-pack.atomic-excluded': lambda r: atomic_selection(r, 'send-pack', 'excluded'),
         'send-pack.atomic-reject': lambda r: atomic_selection(r, 'send-pack', 'reject'),
         'send-pack.atomic-mixed': lambda r: atomic_selection(r, 'send-pack', 'mixed'),
         'send-pack.atomic-delete': lambda r: atomic_selection(r, 'send-pack', 'delete'),
         'send-pack.refused-signed': lambda r: refused_push_exchange(r, 'send-pack', 'signed', 'normal'),
         'send-pack.refused-option': lambda r: refused_push_exchange(r, 'send-pack', 'option', 'normal'),
         'send-pack.refused-both': lambda r: refused_push_exchange(r, 'send-pack', 'both', 'normal'),
         'send-pack.refused-same': lambda r: refused_push_exchange(r, 'send-pack', 'signed', 'same'),
         'send-pack.refused-dry': lambda r: refused_push_exchange(r, 'send-pack', 'option', 'dry-run'),
         'send-pack.refused-status': lambda r: refused_push_exchange(r, 'send-pack', 'signed', 'status'),
         'send-pack.refused-masked': lambda r: refused_push_exchange(r, 'send-pack', 'option', 'masked'),
         'send-pack.refused-exit': lambda r: refused_push_exchange(r, 'send-pack', 'signed', 'exit'),
         'send-pack.refused-ssh': lambda r: refused_push_exchange(r, 'send-pack', 'option', 'ssh'),
         'push.refused-signed': lambda r: refused_push_exchange(r, 'push', 'signed', 'normal'),
         'push.refused-option': lambda r: refused_push_exchange(r, 'push', 'option', 'normal'),
         'push.refused-both': lambda r: refused_push_exchange(r, 'push', 'both', 'normal'),
         'push.refused-same': lambda r: refused_push_exchange(r, 'push', 'option', 'same'),
         'push.refused-dry': lambda r: refused_push_exchange(r, 'push', 'signed', 'dry-run'),
         'push.refused-status': lambda r: refused_push_exchange(r, 'push', 'option', 'status'),
         'push.refused-masked': lambda r: refused_push_exchange(r, 'push', 'signed', 'masked'),
         'push.refused-exit': lambda r: refused_push_exchange(r, 'push', 'option', 'exit'),
         'push.refused-ssh': lambda r: refused_push_exchange(r, 'push', 'signed', 'ssh'),
         'push.refused-veto': lambda r: refused_push_exchange(r, 'push', 'option', 'veto'),
         'push.refused-no-verify': lambda r: refused_push_exchange(r, 'push', 'signed', 'no-verify'),
         'push.refused-parent-sign': lambda r: refused_parent_exchange(r, 'signed', 'normal'),
         'push.atomic-skip-required': lambda r: atomic_skip_signing(r, 'yes', 'normal'),
         'push.atomic-skip-required-current': lambda r: atomic_skip_signing(r, 'yes', 'current'),
         'push.atomic-skip-required-option': lambda r: atomic_skip_signing(r, 'yes', 'option'),
         'push.atomic-skip-required-dry': lambda r: atomic_skip_signing(r, 'yes', 'dry'),
         'push.atomic-skip-optional': lambda r: atomic_skip_signing(r, 'if-asked', 'normal'),
         'push.atomic-skip-optional-current': lambda r: atomic_skip_signing(r, 'if-asked', 'current'),
         'push.atomic-skip-optional-option': lambda r: atomic_skip_signing(r, 'if-asked', 'option'),
         'push.atomic-skip-optional-dry': lambda r: atomic_skip_signing(r, 'if-asked', 'dry'),
         'push.atomic-demand-dry': lambda r: atomic_demand_url(r, 'normal'),
         'push.atomic-demand-skip': lambda r: atomic_demand_url(r, 'no-verify'),
         'push.atomic-demand-quiet': lambda r: atomic_demand_url(r, 'quiet'),
         'push.atomic-demand-verbose': lambda r: atomic_demand_url(r, 'verbose'),
         'push.atomic-demand-porcelain': lambda r: atomic_demand_url(r, 'porcelain'),
         'push.atomic-demand-signed': lambda r: atomic_demand_url(r, 'normal', '--signed'),
         'push.atomic-demand-optional': lambda r: atomic_demand_url(r, 'normal', '--signed=if-asked'),
         'push.atomic-demand-option': lambda r: atomic_demand_url(r, 'option'),
         'push.atomic-demand-veto': lambda r: atomic_demand_url(r, 'child-veto'),
         'push.atomic-demand-skip-veto': lambda r: atomic_demand_url(r, 'skip-veto'),
         'push.atomic-demand-signed-veto': lambda r: atomic_demand_url(r, 'child-veto', '--signed'),
         'push.atomic-demand-optional-veto': lambda r: atomic_demand_url(r, 'child-veto', '--signed=if-asked'),
         'push.atomic-demand-live': lambda r: atomic_demand_covered(r),
         'push.atomic-demand-live-skip': lambda r: atomic_demand_covered(r, '--no-verify'),
         'push.atomic-demand-live-signed': lambda r: atomic_demand_covered(r, '--signed'),
         'push.atomic-demand-live-optional': lambda r: atomic_demand_covered(r, '--signed=if-asked'),
         'push.demand-dry-atomic': lambda r: demand_dry_exchange(r, 'atomic', 'normal'),
         'push.demand-dry-atomic-config': lambda r: demand_dry_exchange(r, 'atomic', 'configured'),
         'push.demand-dry-atomic-veto': lambda r: demand_dry_exchange(r, 'atomic', 'child-veto'),
         'push.demand-dry-atomic-parent': lambda r: demand_dry_exchange(r, 'atomic', 'parent-veto'),
         'push.demand-dry-atomic-skip': lambda r: demand_dry_exchange(r, 'atomic', 'no-verify'),
         'push.demand-dry-atomic-covered': lambda r: demand_dry_exchange(r, 'atomic', 'covered'),
         'push.demand-dry-atomic-exit': lambda r: demand_dry_exchange(r, 'atomic', 'exit'),
         'push.demand-dry-atomic-porcelain': lambda r: demand_dry_exchange(r, 'atomic', 'porcelain'),
         'push.demand-dry-signed': lambda r: demand_dry_exchange(r, 'signed', 'normal'),
         'push.demand-dry-signed-veto': lambda r: demand_dry_exchange(r, 'signed', 'child-veto'),
         'push.demand-dry-signed-skip': lambda r: demand_dry_exchange(r, 'signed', 'no-verify'),
         'push.demand-dry-signed-quiet': lambda r: demand_dry_exchange(r, 'signed', 'quiet'),
         'push.demand-dry-option': lambda r: demand_dry_exchange(r, 'option', 'normal'),
         'push.demand-dry-option-veto': lambda r: demand_dry_exchange(r, 'option', 'child-veto'),
         'push.demand-dry-option-skip': lambda r: demand_dry_exchange(r, 'option', 'no-verify'),
         'push.demand-dry-option-verbose': lambda r: demand_dry_exchange(r, 'option', 'verbose'),
         'push.demand-dry-child-missing': lambda r: demand_dry_exchange(r, 'child-missing', 'normal'),
         'push.demand-dry-child-veto': lambda r: demand_dry_exchange(r, 'child-missing', 'child-veto'),
         'push.demand-dry-combined': lambda r: demand_dry_exchange(r, 'combined', 'normal'),
         'push.demand-dry-combined-veto': lambda r: demand_dry_exchange(r, 'combined', 'child-veto'),
         'push.demand-dry-optional': lambda r: demand_dry_exchange(r, 'optional', 'normal'),
         'push.demand-dry-optional-veto': lambda r: demand_dry_exchange(r, 'optional', 'child-veto'),
         'push.demand-dry-optional-atomic': lambda r: demand_dry_exchange(r, 'optional-atomic', 'normal'),
         'push.demand-live-optional-veto': lambda r: demand_dry_exchange(r, 'optional', 'live-veto'),
         'push.demand-dry-last-first-veto': lambda r: demand_dry_last(r, 'first-veto'),
         'push.demand-dry-rejected': lambda r: demand_dry_rejected(r, True, False),
         'push.demand-dry-rejected-veto': lambda r: demand_dry_rejected(r, True, True),
         'push.demand-dry-rejected-missing': lambda r: demand_dry_rejected(r, False, False),
         'push.demand-dry-rejected-both': lambda r: demand_dry_rejected(r, False, True),
         'push.check-wire-missing': lambda r: check_parent_exchange(r, 'missing'),
         'push.check-wire-configured': lambda r: check_parent_exchange(r, 'configured'),
         'push.check-wire-dry': lambda r: check_parent_exchange(r, 'dry-run'),
         'push.check-wire-quiet': lambda r: check_parent_exchange(r, 'quiet'),
         'push.check-wire-verbose': lambda r: check_parent_exchange(r, 'verbose'),
         'push.check-wire-no-verify': lambda r: check_parent_exchange(r, 'no-verify'),
         'push.check-wire-porcelain': lambda r: check_parent_exchange(r, 'porcelain'),
         'push.check-wire-signed': lambda r: check_parent_exchange(r, 'signed'),
         'push.check-wire-optional': lambda r: check_parent_exchange(r, 'optional'),
         'push.check-wire-option': lambda r: check_parent_exchange(r, 'option'),
         'push.check-wire-atomic': lambda r: check_parent_exchange(r, 'atomic'),
         'push.check-wire-dry-atomic': lambda r: check_parent_exchange(r, 'dry-atomic'),
         'push.check-wire-combined': lambda r: check_parent_exchange(r, 'combined'),
         'push.check-wire-veto': lambda r: check_parent_exchange(r, 'veto'),
         'push.check-wire-covered': lambda r: check_parent_exchange(r, 'covered'),
         'push.check-wire-lost': lambda r: check_parent_exchange(r, 'lost'),
         'push.check-wire-repair': lambda r: check_parent_exchange(r, 'repair'),
         'push.check-wire-same': lambda r: check_parent_exchange(r, 'same'),
         'push.check-wire-exit': lambda r: check_parent_exchange(r, 'exit'),
         'push.check-wire-siblings': lambda r: check_parent_exchange(r, 'siblings'),
         'push.check-wire-both': lambda r: check_parent_exchange(r, 'both'),
         'push.check-wire-success': lambda r: check_parent_exchange(r, 'success'),
         'push.check-last-covered': lambda r: check_atomic_last(r, 'covered'),
         'push.check-last-dry': lambda r: check_atomic_last(r, 'dry'),
         'push.check-last-missing': lambda r: check_atomic_last(r, 'missing'),
         'push.check-last-veto': lambda r: check_atomic_last(r, 'last-veto'),
         'push.check-last-first-veto': lambda r: check_atomic_last(r, 'first-veto'),
         'push.refused-parent-option': lambda r: refused_parent_exchange(r, 'option', 'config'),
         'push.refused-parent-only': lambda r: refused_parent_exchange(r, 'both', 'only'),
         'push.refused-parent-dry': lambda r: refused_parent_exchange(r, 'option', 'dry-run'),
         'push.refused-parent-veto': lambda r: refused_parent_exchange(r, 'signed', 'parent-veto'),
         'push.refused-child-veto': lambda r: refused_parent_exchange(r, 'option', 'child-veto'),
         'send-pack.empty-status': lambda r: empty_push_exchange(r, 'send-pack', 'status'),
         'send-pack.empty-ssh': lambda r: empty_push_exchange(r, 'send-pack', 'ssh'),
         'send-pack.empty-masked': lambda r: empty_push_exchange(r, 'send-pack', 'masked'),
         'send-pack.empty-option': lambda r: empty_push_exchange(r, 'send-pack', 'option'),
         'send-pack.empty-signed': lambda r: empty_push_exchange(r, 'send-pack', 'signed'),
         'send-pack.empty-if-asked': lambda r: empty_push_exchange(r, 'send-pack', 'if-asked'),
         'send-pack.empty-pattern': lambda r: empty_push_exchange(r, 'send-pack', 'pattern'),
         'send-pack.empty-excluded': lambda r: empty_push_exchange(r, 'send-pack', 'excluded'),
         'send-pack.empty-same': lambda r: empty_push_exchange(r, 'send-pack', 'same'),
         'send-pack.empty-unmatched': lambda r: empty_push_exchange(r, 'send-pack', 'unmatched'),
         'push.empty-status': lambda r: empty_push_exchange(r, 'push', 'status'),
         'push.empty-ssh': lambda r: empty_push_exchange(r, 'push', 'ssh'),
         'push.empty-masked': lambda r: empty_push_exchange(r, 'push', 'masked'),
         'push.empty-masked-quiet': lambda r: empty_push_exchange(r, 'push', 'masked-quiet'),
         'push.empty-signed': lambda r: empty_push_exchange(r, 'push', 'signed'),
         'push.empty-option': lambda r: empty_push_exchange(r, 'push', 'option'),
         'push.empty-pattern': lambda r: empty_push_exchange(r, 'push', 'pattern'),
         'push.empty-excluded': lambda r: empty_push_exchange(r, 'push', 'excluded'),
         'push.empty-only': lambda r: empty_push_exchange(r, 'push', 'only'),
         'push.empty-veto': lambda r: empty_push_exchange(r, 'push', 'veto'),
         'push.empty-same': lambda r: empty_push_exchange(r, 'push', 'same'),
         'push.empty-unmatched': lambda r: empty_push_exchange(r, 'push', 'unmatched'),
         'push.bitmaps': push_bitmaps,
         'push.reuse': push_reuse,
         'push.sparse-boundary': push_sparse_boundary,
         'push.late-boundary': push_late_boundary,
         'push.gitlink-boundary': push_gitlink_boundary,
         'push.offline-reuse': push_offline_reuse,
         'push.optional-tree': lambda r: push_optional_base(r, True),
         'push.optional-blob': lambda r: push_optional_base(r, False),
         'push.physical': push_physical, 'push.urls': push_urls, 'push.negotiate': push_negotiate,
         'push.prune': push_prune,
         'push.one-level-map': lambda r: push_one_level_ref(r, 'map'),
         'push.one-level-packed': lambda r: push_one_level_ref(r, 'packed'),
         'push.one-level-atomic': lambda r: push_one_level_ref(r, 'atomic'),
         'push.one-level-configured': lambda r: push_one_level_ref(r, 'configured'),
         'push.one-level-explicit': lambda r: push_one_level_ref(r, 'explicit'),
         'push.one-level-identity': lambda r: push_one_level_ref(r, 'identity'),
         'push.one-level-mirror': lambda r: push_one_level_ref(r, 'mirror'),
         'push.one-level-prune': lambda r: push_one_level_ref(r, 'prune'),
         'send-pack.one-level-map': lambda r: push_one_level_ref(r, 'plumbing'),
         'push.literal-inverse-all': lambda r: push_literal_inverse(r, 'all'),
         'push.literal-inverse-outside': lambda r: push_literal_inverse(r, 'outside'),
         'push.literal-inverse-later': lambda r: push_literal_inverse(r, 'later'),
         'push.literal-inverse-shadow': lambda r: push_literal_inverse(r, 'shadow'),
         'push.literal-inverse-exclude': lambda r: push_literal_inverse(r, 'exclude'),
         'push.literal-inverse-reserve': lambda r: push_literal_inverse(r, 'reserve'),
         'push.literal-inverse-atomic': lambda r: push_literal_inverse(r, 'atomic'),
         'push.literal-inverse-configured': lambda r: push_literal_inverse(r, 'configured'),
         'push.literal-inverse-mirror': lambda r: push_literal_inverse(r, 'mirror'),
         'push.literal-inverse-mirror-prune': lambda r: push_literal_inverse(r, 'mirror-prune'),
         'push.literal-inverse-dry': lambda r: push_literal_inverse(r, 'dry'),
         'push.literal-inverse-veto': lambda r: push_literal_inverse(r, 'veto'),
         'push.pattern-capture-all': lambda r: push_pattern_capture(r, 'all'),
         'push.pattern-capture-partial': lambda r: push_pattern_capture(r, 'partial'),
         'push.pattern-capture-suffix': lambda r: push_pattern_capture(r, 'suffix'),
         'push.pattern-capture-configured': lambda r: push_pattern_capture(r, 'configured'),
         'push.pattern-capture-single': lambda r: push_pattern_capture(r, 'single'),
         'push.pattern-capture-prune': lambda r: push_pattern_capture(r, 'prune'),
         'push.pattern-capture-mirror': lambda r: push_pattern_capture(r, 'mirror'),
         'push.pattern-capture-exclude': lambda r: push_pattern_capture(r, 'exclude'),
         'push.pattern-capture-protect': lambda r: push_pattern_capture(r, 'protect'),
         'push.pattern-capture-atomic': lambda r: push_pattern_capture(r, 'atomic'),
         'push.pattern-capture-lease': lambda r: push_pattern_capture(r, 'lease'),
         'push.pattern-capture-dry': lambda r: push_pattern_capture(r, 'dry'),
         'push.pattern-capture-veto': lambda r: push_pattern_capture(r, 'veto'),
         'send-pack.pattern-capture': lambda r: push_pattern_capture(r, 'plumbing'),
         'push.pattern-operand-short': lambda r: push_pattern_operand(r, 'short'),
         'push.pattern-operand-existing': lambda r: push_pattern_operand(r, 'existing'),
         'push.pattern-operand-tag': lambda r: push_pattern_operand(r, 'tag'),
         'push.pattern-operand-identity': lambda r: push_pattern_operand(r, 'identity'),
         'push.pattern-operand-exact': lambda r: push_pattern_operand(r, 'exact'),
         'push.pattern-operand-ambiguous': lambda r: push_pattern_conflict(r, False),
         'push.pattern-operand-reserved': lambda r: push_pattern_conflict(r, True),
         'push.prune-overlap-second': lambda r: push_prune_overlap(r, 'second'),
         'push.prune-overlap-matching': lambda r: push_prune_overlap(r, 'matching'),
         'push.prune-overlap-duplicate': lambda r: push_prune_overlap(r, 'duplicate'),
         'push.prune-overlap-shadow': lambda r: push_prune_overlap(r, 'shadow'),
         'push.prune-overlap-existing': lambda r: push_prune_overlap(r, 'shadow-existing'),
         'push.prune-overlap-mirror': lambda r: push_prune_overlap(r, 'mirror'),
         'push.prune-overlap-mirror-prune': lambda r: push_prune_overlap(r, 'mirror-prune'),
         'push.prune-overlap-explicit': lambda r: push_prune_overlap(r, 'explicit'),
         'push.prune-overlap-exclude': lambda r: push_prune_overlap(r, 'exclude'),
         'push.prune-overlap-stale': lambda r: push_prune_overlap(r, 'stale'),
         'push.prune-overlap-restore': lambda r: push_prune_overlap(r, 'restore'),
         'push.prune-overlap-veto': lambda r: push_prune_overlap(r, 'veto'),
         'push.prune-overlap-dry': lambda r: push_prune_overlap(r, 'dry'),
         'push.prune-explicit': lambda r: push_prune_hook(r, 'explicit'),
         'push.prune-excluded': lambda r: push_prune_hook(r, 'excluded'),
         'push.prune-stale': lambda r: push_prune_hook(r, 'stale'),
         'push.prune-unrelated': lambda r: push_prune_hook(r, 'unrelated'),
         'push.prune-veto': lambda r: push_prune_hook(r, 'veto'),
         'push.prune-dry': lambda r: push_prune_hook(r, 'dry'),
         'push.exclude': push_exclude,
         'push.matching-exclusions': push_matching_exclusions,
         'push.pattern-priority': push_pattern_priority,
         'push.follow-tags': push_follow,
         'push.follow-move': lambda r: push_follow_snapshot(r, 'move'),
         'push.follow-packed': lambda r: push_follow_snapshot(r, 'packed'),
         'push.follow-light': lambda r: push_follow_snapshot(r, 'light'),
         'push.follow-nested': lambda r: push_follow_snapshot(r, 'nested'),
         'push.follow-symbolic': lambda r: push_follow_snapshot(r, 'symbolic'),
         'push.follow-configured': lambda r: push_follow_snapshot(r, 'configured'),
         'push.follow-matching': lambda r: push_follow_snapshot(r, 'matching'),
         'push.follow-dry': lambda r: push_follow_snapshot(r, 'dry'),
         'push.follow-all': lambda r: push_follow_snapshot(r, 'all'),
         'push.follow-exclude': lambda r: push_follow_snapshot(r, 'exclude'),
         'push.follow-urls': push_follow_urls,
         'push.follow-reservations': push_follow_reservations,
         'push.follow-optional-tag': lambda r: push_follow_optional(r, False),
         'push.follow-optional-target': lambda r: push_follow_optional(r, True),
         'push.progress': push_progress,
         'push.negotiate-glob': lambda r: push_negotiate(r, True), 'push.invalid-family': push_invalid_family,
         'push.missing-values': lambda r: push_missing_values(r, 'push'),
         'send-pack.missing-values': lambda r: push_missing_values(r, 'send-pack'),
         'push.family-short': lambda r: push_family(r, 'short', ['-4'], 4),
         'push.family-long': lambda r: push_family(r, 'long', ['--ipv6'], 6),
         'push.family-cluster': lambda r: push_family(r, 'cluster', ['-q46'], 6),
         'push.family-late': lambda r: push_family(r, 'late', ['--ipv4'], 6),
         'push.family-simple': lambda r: push_family(r, 'simple', ['-4'], 4),
         'push.family-dry': lambda r: push_family(r, 'dry', ['--dry-run', '-6'], 6),
         'push.family-veto': lambda r: push_family(r, 'veto', ['-64'], 4),
         'push.family-v1': lambda r: push_family(r, 'v1', ['-6'], 6),
         'push.family-custom': lambda r: push_family(r, 'custom', ['-4', '--receive-pack=custom'], 4),
         'push.family-group': lambda r: push_family(r, 'group', ['--ipv6', '--ipv4'], 4),
         'push.family-urls': lambda r: push_family(r, 'urls', ['-6'], 6),
         'push.family-helper4': lambda r: push_family_helper(r, 4),
         'push.family-helper6': lambda r: push_family_helper(r, 6),
         'push.family-errors': lambda r: push_family_errors(r, 'push'),
         'send-pack.family-errors': lambda r: push_family_errors(r, 'send-pack'),
         'push.wrong-name': push_wrong_name, 'push.nested': push_nested, 'push.only-rejection': push_only_rejection,
         'push.recursive-partial': lambda r: push_partial(r, True),
         'fetch.legacy-unadvertised': legacy_unadvertised,
         'fetch.populated-shallow': populated_shallow,
         'fetch.populated-boundary': lambda r: populated_shallow(r, by_id=True),
         'fetch.reftable-conflict': lambda r: fetch_directory_conflict(r, 'reftable'),
         'fetch.policy': fetch_policy,
         'fetch.parallel-actions': fetch_parallel_actions,
         'fetch.clusters': fetch_clusters,
         'fetch.unshallow-guard': fetch_unshallow_guard,
         'fetch.follow-locked': follow_locked,
         'fetch.depth-resets': fetch_depth_resets,
         'fetch.long-options': fetch_long_options,
         'fetch.long-values': fetch_long_values,
         'fetch.long-errors': fetch_long_errors,
         'fetch.strict-options': fetch_strict_options,
         'fetch.probe-prefixes': fetch_probe_prefixes,
         'fetch.completion': fetch_completion,
         'fetch.verbosity': fetch_verbosity,
         'fetch.config-recursion': fetch_config_recursion,
         'fetch.server-actions': fetch_server_actions,
         'fetch.job-options': fetch_job_options,
         'fetch.option-resets': fetch_option_resets,
         'fetch.cluster-errors': fetch_cluster_errors,
         'fetch.recursive-options': fetch_recursive_options,
         'fetch.recursive-upstream': fetch_recursive_upstream,
         'fetch.recursive-defaults': fetch_recursive_defaults,
         'fetch.staged-upstream': fetch_staged_upstream,
         'fetch.upstream-multiple': fetch_upstream_multiple,
         'fetch.upstream-staged-multiple': lambda r: fetch_upstream_multiple(r, True),
         'fetch.maintenance': fetch_maintenance,
         'fetch.recursive-missing': recursive_missing,
         'fetch.combined-filters': fetch_filters,
         'fetch.pack-options': fetch_pack_options,
         'fetch-pack.promisor-plain': lambda r: pack_promisor(r, 'plain'),
         'fetch-pack.promisor-filter': lambda r: pack_promisor(r, 'filter'),
         'fetch-pack.promisor-connected': lambda r: pack_promisor(r, 'connected'),
         'fetch-pack.promisor-checked': lambda r: pack_promisor(r, 'checked'),
         'fetch-pack.promisor-strict': lambda r: pack_promisor(r, 'strict'),
         'fetch-pack.promisor-zero': lambda r: pack_promisor(r, 'zero'),
         'fetch-pack.promisor-tree': lambda r: pack_promisor(r, 'tree'),
         'fetch-pack.promisor-tree-checked': lambda r: pack_promisor(r, 'tree-checked'),
         'fetch-pack.tree-filter': pack_tree_filter,
         'fetch-pack.diag-escapes': pack_diag_escapes,
         'fetch-pack.diag-ports': pack_diag_ports,
         'fetch-pack.diag-brackets': pack_diag_brackets,
         'fetch-pack.diag-paths': pack_diag_paths,
         'fetch-pack.diag-policy': pack_diag_policy,
         'fetch-pack.type-commit': lambda r: pack_filter_type(r, ['object:type=commit'], '1100000000'),
         'fetch-pack.type-tree': lambda r: pack_filter_type(r, ['object:type=tree'], '1011010000', marked=True),
         'fetch-pack.type-blob': lambda r: pack_filter_type(r, ['object:type=blob'], '1000101000'),
         'fetch-pack.type-tag': lambda r: pack_filter_type(r, ['object:type=tag'], '1000000000', marked=True),
         'fetch-pack.type-depth': lambda r: pack_filter_type(r, ['object:type=tree', 'tree:1'], '1011000000'),
         'fetch-pack.type-intersection': lambda r: pack_filter_type(r, ['object:type=tree', 'object:type=blob'], '1000000000', marked=True),
         'fetch-pack.type-reset': lambda r: pack_filter_type(r, ['object:type=tree', None], '1111111000'),
         'fetch-pack.type-legacy': lambda r: pack_filter_type(r, ['object:type=tree'], '1011010000', legacy=True),
         'fetch-pack.type-strict': lambda r: pack_filter_type(r, ['object:type=tree'], '0000000000', marked=True, checked=True),
         'fetch-pack.type-peeled': lambda r: pack_filter_type(r, ['object:type=tag'], '1000000110', wants=('refs/tags/outer',)),
         'fetch-pack.type-direct': lambda r: pack_filter_type(r, ['object:type=tag'], '0000100001', marked=True, wants=('refs/tags/direct',)),
         'fetch-pack.type-wanted': lambda r: pack_filter_type(r, ['object:type=tree'], '1111010000', wants=('HEAD', 'refs/heads/old')),
         'fetch-pack.sparse-name': lambda r: pack_filter_sparse(r, '11110110'),
         'fetch-pack.sparse-id': lambda r: pack_filter_sparse(r, '11110110', source='oid', marked=True),
         'fetch-pack.sparse-missing': lambda r: pack_filter_sparse(r, '00000000', source='main:missing'),
         'fetch-pack.sparse-kind': lambda r: pack_filter_sparse(r, '00000000', source='main', marked=True),
         'fetch-pack.sparse-depth': lambda r: pack_filter_sparse(r, '11110000', extra=['tree:1']),
         'fetch-pack.round-retarget': pack_filtered_retarget,
         'fetch.round-ready': lambda r: fetch_filter_rounds(r, 'ready'),
         'fetch.round-default': lambda r: fetch_filter_rounds(r, 'default'),
         'fetch.round-deepen': lambda r: fetch_filter_rounds(r, 'deepen'),
         'fetch.round-tree': lambda r: fetch_filter_rounds(r, 'tree'),
         'fetch.round-staged': lambda r: fetch_filter_rounds(r, 'staged'),
         'fetch.round-include': lambda r: fetch_filter_rounds(r, 'include'),
         'fetch.round-restrict': lambda r: fetch_filter_rounds(r, 'restrict'),
         'fetch.round-skip': lambda r: fetch_filter_rounds(r, 'skip'),
         'fetch.round-batch': lambda r: fetch_filter_rounds(r, 'batch'),
         'fetch-pack.round-ready': lambda r: pack_filter_rounds(r, ['blob:none'], 'blob:none', '1100'),
         'fetch-pack.round-final': lambda r: pack_filter_rounds(r, ['blob:none'], 'blob:none', '1100', mode='unrelated'),
         'fetch-pack.round-batch': lambda r: pack_filter_rounds(r, ['tree:1', 'blob:none'], 'combine:tree:1+blob:none', '1000', mode='batch'),
         'fetch-pack.round-marked': lambda r: pack_filter_rounds(r, ['blob:none'], 'blob:none', '1100', mode='marked'),
         'fetch-pack.round-noop': lambda r: pack_filter_rounds(r, ['tree:0'], 'tree:0', '0000', mode='noop'),
         'fetch-pack.round-refetch': lambda r: pack_filter_rounds(r, ['blob:none'], 'blob:none', '1100', mode='refetch'),
         'fetch-pack.round-reset': lambda r: pack_filter_rounds(r, ['blob:none', None], None, '1111'),
         'fetch-pack.round-nested': lambda r: pack_filter_rounds(r, ['tree:2', 'combine:blob:none+tree:1'], 'combine:tree:2+combine:blob:none%2btree:1', '1000'),
         'fetch-pack.round-sparse': lambda r: pack_filter_rounds(r, ['sparse:oid=main:x^', 'tree:1'], 'combine:sparse:oid=main:x%5e+tree:1', '1000'),
         'fetch-pack.round-escaped': lambda r: pack_filter_rounds(r, ['tree:2', 'combine:sparse:oid=main:x%5e+blob:none'], 'combine:tree:2+combine:sparse:oid=main:x%255e%2bblob:none', '1100', mode='unrelated'),
         'fetch-pack.round-append': lambda r: pack_filter_rounds(r, ['combine:tree:2+blob:none', 'tree:1'], 'combine:tree:2+blob:none+tree:1', '1000'),
         'fetch-pack.round-limit': lambda r: pack_filter_rounds(r, ['tree:2', 'combine:tree:2+blob:none', 'blob:limit=1k'], 'combine:tree:2+combine:tree:2%2bblob:none+blob:limit=1k', '1100'),
         'fetch-pack.sparse-type': lambda r: pack_filter_sparse(r, '10110100', extra=['object:type=tree'], marked=True),
         'fetch-pack.sparse-reset': lambda r: pack_filter_sparse(r, '11111111', extra=[None]),
         'fetch-pack.sparse-strict': lambda r: pack_filter_sparse(r, '00000000', checked=True, marked=True),
         'fetch-pack.tree-one': lambda r: pack_filter_parts(r, ['tree:1'], '1100000'),
         'fetch-pack.tree-two': lambda r: pack_filter_parts(r, ['tree:2'], '1111000', marked=True),
         'fetch-pack.tree-three': lambda r: pack_filter_parts(r, ['tree:3'], '1111110'),
         'fetch-pack.tree-combine': lambda r: pack_filter_parts(r, ['blob:none', 'tree:2'], '1101000', marked=True),
         'fetch-pack.tree-explicit': lambda r: pack_filter_parts(r, ['combine:tree:2+blob:none'], '1101000'),
         'fetch-pack.tree-tighten': lambda r: pack_filter_parts(r, ['tree:2', 'tree:1'], '1100000'),
         'fetch-pack.tree-legacy': lambda r: pack_filter_parts(r, ['tree:1', 'blob:none'], '1100000', legacy=True),
         'fetch-pack.blob-combine': lambda r: pack_filter_parts(r, ['blob:none', 'blob:limit=1k'], '1101010'),
         'fetch-pack.tree-reset': lambda r: pack_filter_parts(r, ['tree:0', None, 'tree:2'], '1111000'),
         'fetch-pack.tree-clear': lambda r: pack_filter_parts(r, ['tree:1', None], '1111111', marked=True),
         'fetch-pack.tree-loose-check': lambda r: pack_filter_parts(r, ['tree:2'], '1111000', checked=True),
         'fetch-pack.tree-pack-check': lambda r: pack_filter_parts(r, ['tree:2'], '0000000', checked=True, marked=True),
         'fetch-pack.check-full': lambda r: pack_connectivity(r, 'full'),
         'fetch-pack.check-shallow': lambda r: pack_connectivity(r, 'depth'),
         'fetch-pack.check-loose': lambda r: pack_connectivity(r, 'loose'),
         'fetch-pack.check-noop': lambda r: pack_connectivity(r, 'noop'),
         'fetch-pack.check-parent': lambda r: pack_connectivity(r, 'parent'),
         'fetch-pack.check-blob': lambda r: pack_connectivity(r, 'blob'),
         'fetch-pack.check-strict': lambda r: pack_connectivity(r, 'strict'),
         'fetch-pack.check-lock-first': lambda r: pack_connectivity(r, 'lock-first'),
         'fetch-pack.check-filter': lambda r: pack_check_filter(r, True),
         'fetch-pack.check-filter-loose': lambda r: pack_check_filter(r, False),
         'fetch-pack.keep-zero': lambda r: pack_report(r, False),
         'fetch-pack.strict-report': lambda r: pack_report(r, True),
         'fetch-pack.sought-names': lambda r: pack_sought(r, 'names'),
         'fetch-pack.sought-literal': lambda r: pack_sought(r, 'literal'),
         'fetch-pack.sought-width': lambda r: pack_sought(r, 'width'),
         'fetch-pack.sought-blank': lambda r: pack_sought(r, 'blank'),
         'fetch-pack.sought-nul': lambda r: pack_sought(r, 'nul'),
         'fetch-pack.unadvertised': pack_unadvertised,
         'fetch-pack.partial-loose': lambda r: pack_partial_depth(r, 'loose'),
         'fetch-pack.partial-marked': lambda r: pack_partial_depth(r, 'marked'),
         'fetch-pack.partial-full': lambda r: pack_partial_depth(r, 'full'),
         'fetch-pack.partial-legacy': lambda r: pack_partial_depth(r, 'legacy'),
         'fetch-pack.partial-relative': lambda r: pack_partial_depth(r, 'relative'),
         'fetch-pack.partial-absolute': lambda r: pack_partial_depth(r, 'absolute'),
         'fetch-pack.partial-unshallow': lambda r: pack_partial_depth(r, 'unshallow'),
         'fetch-pack.partial-same': lambda r: pack_partial_depth(r, 'same'),
         'fetch-pack.partial-registered': lambda r: pack_partial_depth(r, 'registered'),
         'fetch-pack.partial-registered-tree': lambda r: pack_partial_depth(r, 'registered-tree'),
         'fetch-pack.partial-unmarked': lambda r: pack_partial_depth(r, 'unmarked'),
         'fetch-pack.partial-clone': lambda r: pack_partial_depth(r, 'clone'),
         'fetch-pack.partial-clone-tree': lambda r: pack_partial_depth(r, 'clone-tree'),
         'fetch-pack.partial-strict': lambda r: pack_partial_depth(r, 'strict'),
         'fetch-pack.partial-strict-full': lambda r: pack_partial_depth(r, 'strict-full'),
         'fetch-pack.partial-sparse': lambda r: pack_partial_depth(r, 'sparse'),
         'fetch-pack.partial-limit': lambda r: pack_partial_depth(r, 'limit'),
         'fetch-pack.partial-type': lambda r: pack_partial_depth(r, 'type'),
         'fetch-pack.partial-combined': lambda r: pack_partial_depth(r, 'combined'),
         'fetch-pack.partial-exclude': lambda r: pack_partial_depth(r, 'exclude'),
         'fetch-pack.depth-relative': lambda r: pack_depth(r, 'relative'),
         'fetch-pack.depth-reset': lambda r: pack_depth(r, 'reset'),
         'fetch-pack.depth-revisions': lambda r: pack_depth(r, 'revisions'),
         'fetch-pack.depth-all': lambda r: pack_depth(r, 'all'),
         'fetch-pack.depth-explicit': lambda r: pack_depth(r, 'explicit'),
         'fetch-pack.local-orphan': lambda r: pack_local_selection(r, 'orphan'),
         'fetch-pack.local-marked': lambda r: pack_local_selection(r, 'marked'),
         'fetch-pack.local-detached': lambda r: pack_local_selection(r, 'detached'),
         'fetch-pack.links-empty': pack_empty_link,
         'fetch-pack.links-virtual': lambda r: pack_empty_link(r, fresh=True),
         'fetch-pack.links-history': lambda r: pack_empty_link(r, fresh=True, history=True),
         'fetch-pack.links-tag': lambda r: pack_empty_link(r, fresh=True, tag=True),
         'fetch-pack.local-alternate': lambda r: pack_local_selection(r, 'alternate'),
         'fetch-pack.local-mixed': lambda r: pack_local_selection(r, 'mixed'),
         'fetch-pack.local-tags': lambda r: pack_local_selection(r, 'tags'),
         'fetch-pack.local-depth': lambda r: pack_local_selection(r, 'depth'),
         'fetch-pack.local-cutoff': lambda r: pack_local_selection(r, 'cutoff'),
         'fetch-pack.local-equal-dates': lambda r: pack_local_selection(r, 'equal-dates'),
         'fetch-pack.refetch': pack_refetch,
         'fetch-pack.update-shallow': pack_update_shallow,
         'fetch-pack.protect-absolute': lambda r: protected_depth(r, False, False),
         'fetch-pack.protect-filtered': lambda r: protected_depth(r, False, True),
         'fetch-pack.protect-relative': lambda r: protected_depth(r, True, False),
         'fetch-pack.protect-relative-filtered': lambda r: protected_depth(r, True, True),
         'fetch-pack.deep-ready': lambda r: shallow_rounds(r, 'plain', depth=True),
         'fetch-pack.deep-relative': lambda r: shallow_rounds(r, 'relative', depth=True),
         'fetch-pack.deep-full': lambda r: shallow_rounds(r, 'full', depth=True),
         'fetch-pack.deep-exclude': lambda r: shallow_rounds(r, 'exclude', depth=True),
         'fetch-pack.deep-source': lambda r: shallow_rounds(r, 'source', depth=True),
         'fetch-pack.deep-batch': lambda r: shallow_rounds(r, 'batch', depth=True),
         'fetch-pack.deep-nested': lambda r: shallow_rounds(r, 'nested', depth=True),
         'fetch-pack.deep-multiple': lambda r: shallow_rounds(r, 'multiple', depth=True),
         'fetch-pack.deep-skipping': lambda r: shallow_rounds(r, 'skipping', depth=True),
         'fetch-pack.deep-refetch': lambda r: shallow_rounds(r, 'refetch', depth=True),
         'fetch-pack.deep-noop': lambda r: shallow_rounds(r, 'noop', depth=True),
         'fetch.deep-direct': lambda r: shallow_rounds(r, 'fetch', depth=True),
         'fetch.deep-staged': lambda r: shallow_rounds(r, 'recursive', depth=True),
         'fetch.deep-restricted': lambda r: shallow_rounds(r, 'restricted', depth=True),
         'fetch-pack.graft-ready': lambda r: shallow_rounds(r, 'ready'),
         'fetch-pack.graft-plain': lambda r: shallow_rounds(r, 'plain'),
         'fetch-pack.graft-isolated': lambda r: shallow_rounds(r, 'isolated'),
         'fetch-pack.graft-source': lambda r: shallow_rounds(r, 'source'),
         'fetch-pack.graft-stored': lambda r: shallow_rounds(r, 'stored'),
         'fetch-pack.graft-multiple': lambda r: shallow_rounds(r, 'multiple'),
         'fetch-pack.graft-diverged': lambda r: shallow_rounds(r, 'diverged'),
         'fetch-pack.graft-skipping': lambda r: shallow_rounds(r, 'skipping'),
         'fetch-pack.graft-batch': lambda r: shallow_rounds(r, 'batch'),
         'fetch-pack.graft-noop': lambda r: shallow_rounds(r, 'noop'),
         'fetch-pack.graft-refetch': lambda r: shallow_rounds(r, 'refetch'),
         'fetch-pack.graft-update': lambda r: shallow_rounds(r, 'update'),
         'fetch-pack.graft-nested': lambda r: shallow_rounds(r, 'nested'),
         'fetch-pack.graft-legacy': lambda r: shallow_rounds(r, 'legacy'),
         'fetch.graft-direct': lambda r: shallow_rounds(r, 'fetch'),
         'fetch.graft-recursive': lambda r: shallow_rounds(r, 'recursive'),
         'fetch.graft-restricted': lambda r: shallow_rounds(r, 'restricted'),
         'fetch-pack.cut-plain': lambda r: pack_source_cut(r, 'plain'),
         'fetch-pack.cut-legacy': lambda r: pack_source_cut(r, 'legacy'),
         'fetch-pack.cut-marked': lambda r: pack_source_cut(r, 'marked'),
         'fetch-pack.cut-filter': lambda r: pack_source_cut(r, 'filter'),
         'fetch-pack.cut-filtered-marked': lambda r: pack_source_cut(r, 'filtered-marked'),
         'fetch-pack.cut-clone': lambda r: pack_source_cut(r, 'clone'),
         'fetch-pack.cut-literal': lambda r: pack_source_cut(r, 'literal'),
         'fetch-pack.cut-hint': lambda r: pack_source_cut(r, 'hint'),
         'fetch-pack.cut-hint-marked': lambda r: pack_source_cut(r, 'hint-marked'),
         'fetch-pack.cut-local': lambda r: pack_source_cut(r, 'local'),
         'fetch-pack.cut-local-refetch': lambda r: pack_source_cut(r, 'local-refetch'),
         'fetch-pack.cut-local-same': lambda r: pack_source_cut(r, 'local-same'),
         'fetch-pack.cut-local-legacy': lambda r: pack_source_cut(r, 'local-legacy'),
         'fetch-pack.cut-local-marked': lambda r: pack_source_cut(r, 'local-marked'),
         'fetch-pack.cut-local-strict': lambda r: pack_source_cut(r, 'local-strict'),
         'fetch-pack.cut-both': lambda r: pack_source_cut(r, 'both'),
         'fetch-pack.cut-both-update': lambda r: pack_source_cut(r, 'both-update'),
         'fetch-pack.cut-hint-type': lambda r: pack_source_cut(r, 'hint-type'),
         'fetch-pack.cut-both-type': lambda r: pack_source_cut(r, 'both-type'),
         'fetch-pack.cut-pair': lambda r: pack_sought_roots(r, 'pair'),
         'fetch-pack.cut-all': lambda r: pack_sought_roots(r, 'all'),
         'fetch-pack.cut-tag': lambda r: pack_sought_roots(r, 'tag'),
         'fetch.summary-width': fetch_summary_width,
         'fetch.forced-updates': fetch_forced_updates,
         'fetch.recursive-policy': recursive_policy,
         'fetch.recursive-all': lambda r: recursive_policy(r, True),
         'push.offline-promisor': offline_promisor,
         'fetch.linked-branch': fetch_linked_branch,
         'fetch.readonly': fetch_readonly,
         'fetch.renamed-default': fetch_renamed_default,
         'fetch.refetch-changed': refetch_changed,
         'fetch.refetch-staged-changed': lambda r: refetch_changed(r, True),
         'fetch.refetch-staged-filter': lambda r: refetch(r, staged=True),
         'fetch.moving-head': moving_head,
         'fetch.moving-staged': lambda r: moving_head(r, staged=True),
         'fetch.moving-mixed': lambda r: moving_head(r, mixed=True),
         'fetch.moving-staged-mixed': lambda r: moving_head(r, staged=True, mixed=True),
         'fetch-pack.include-tag': lambda r: pack_include_tag(r, '2'),
         'fetch-pack.include-tag-v0': lambda r: pack_include_tag(r, '0'),
         'fetch-pack.moving-head': lambda r: moving_head(r, plumbing=True),
         'fetch-pack.moving-mixed': lambda r: moving_head(r, plumbing=True, mixed=True),
         'fetch.refetch-alias': refetch_alias,
         'fetch.refetch-staged-alias': lambda r: refetch_alias(r, True),
         'fetch.refetch-sources': refetch_sources,
         'fetch.refetch-staged-sources': lambda r: refetch_sources(r, True),
         'fetch.refetch-repair': refetch_repair,
         'fetch.staged-want-order': lambda r: fetch_want_order(r, True),
         'pull.orphan-index': pull_orphan_index,
         'fetch.parallel-receipts': parallel_receipts,
         'fetch.custom-prune': custom_prune,
         'fetch.branch-prune': branch_prune,
         'fetch.relative': relative_fetch,
         'fetch.negotiation-include': negotiation_include,
         'fetch.named-probe': named_probe,
         'fetch.named-lazy': named_lazy,
         'http.fetch-named-single': lambda r: named_http(r, 'single'),
         'http.fetch-named-all': lambda r: named_http(r, 'all'),
         'http.fetch-named-multiple': lambda r: named_http(r, 'multiple'),
         'http.fetch-named-staged': lambda r: named_http(r, 'staged'),
         'http.fetch-named-pull': lambda r: named_http(r, 'pull'),
         'http.fetch-named-probe': lambda r: named_http(r, 'probe'),
         'http.fetch-named-mismatch': lambda r: named_http(r, 'mismatch'),
         'fetch.family': lambda r: fetch_family(r, 'fetch'),
         'pull.family': lambda r: fetch_family(r, 'pull'),
         'fetch.family-invalid': lambda r: family_invalid(r, 'fetch'),
         'pull.family-invalid': lambda r: family_invalid(r, 'pull'),
         'fetch.family-tags': lambda r: family_backfill(r, False),
         'fetch.family-staged-tags': lambda r: family_backfill(r, True),
         'fetch.pair-both': lambda r: staged_pair(r, 'both'),
         'fetch.pair-legacy': lambda r: staged_pair(r, 'both', '0'),
         'fetch.pair-first': lambda r: staged_pair(r, 'first'),
         'fetch.pair-second': lambda r: staged_pair(r, 'second'),
         'fetch.pair-independent': lambda r: staged_pair(r, 'independent', partial=True),
         'fetch.pair-dependent': lambda r: staged_pair(r, 'dependent', partial=True),
         'fetch.pair-partial': lambda r: staged_pair(r, 'both', partial=True),
         'fetch.pair-cut': lambda r: staged_pair(r, 'both', shallow=True),
         'fetch.pair-cut-partial': lambda r: staged_pair(r, 'both', '0', partial=True, shallow=True),
         'fetch.pair-repeat': lambda r: staged_pair(r, 'repeat'),
         'fetch.pair-tags': lambda r: staged_pair(r, 'tags'),
         'fetch.pair-follow': lambda r: staged_pair(r, 'follow', partial=True),
         'fetch.pair-many': lambda r: staged_pair(r, 'many', '1'),
         'fetch.pair-tree': lambda r: staged_pair(r, 'tree'),
         'fetch.pair-restrict': lambda r: staged_pair(r, 'restrict'),
         'fetch.pair-packed': lambda r: staged_pair(r, 'packed'),
         'fetch.successor-branch': lambda r: staged_successor(r, 'branch'),
         'fetch.successor-partial': lambda r: staged_successor(r, 'branch', partial=True),
         'fetch.successor-legacy': lambda r: staged_successor(r, 'branch', '0', partial=True),
         'fetch.successor-cut': lambda r: staged_successor(r, 'branch', shallow=True, partial=True),
         'fetch.successor-only': lambda r: staged_successor(r, 'only'),
         'fetch.successor-multi': lambda r: staged_successor(r, 'multi', partial=True),
         'fetch.successor-reverse': lambda r: staged_successor(r, 'reverse'),
         'fetch.successor-two': lambda r: staged_successor(r, 'two', '1'),
         'fetch.successor-packed': lambda r: staged_successor(r, 'packed'),
         'fetch.successor-noop': lambda r: staged_successor(r, 'noop'),
         'fetch.successor-skip': lambda r: staged_successor(r, 'skipping'),
         'fetch.successor-explicit': lambda r: staged_successor(r, 'explicit'),
         'fetch.successor-tag-only': lambda r: staged_successor(r, 'tag-only', partial=True),
         'fetch.successor-all': lambda r: staged_successor(r, 'all', partial=True),
         'fetch.successor-auto': lambda r: staged_successor(r, 'auto'),
         'fetch.serial-mixed-partial': lambda r: staged_interior(r, 'mixed', partial=True),
         'fetch.serial-mixed-legacy': lambda r: staged_interior(r, 'mixed', '0', partial=True),
         'fetch.serial-mixed-cut': lambda r: staged_interior(r, 'mixed', shallow=True, partial=True),
         'fetch.serial-mixed-v1': lambda r: staged_interior(r, 'mixed', '1'),
         'fetch.serial-mixed-many': lambda r: staged_interior(r, 'mixed', mixed='many'),
         'fetch.serial-mixed-same': lambda r: staged_interior(r, 'mixed', mixed='same'),
         'fetch.serial-mixed-two': lambda r: staged_interior(r, 'mixed', mixed='two'),
         'fetch.serial-mixed-two-partial': lambda r: staged_interior(r, 'mixed', mixed='two', partial=True),
         'fetch.serial-mixed-skip': lambda r: staged_interior(r, 'mixed', mixed='skipping'),
         'fetch.serial-mixed-noop': lambda r: staged_interior(r, 'mixed', mixed='noop'),
         'fetch.serial-mixed-packed': lambda r: staged_interior(r, 'mixed', mixed='packed'),
         'fetch.serial-partial-same': lambda r: staged_interior(r, 'same', partial=True),
         'fetch.serial-partial-inner': lambda r: staged_interior(r, 'inner', '0', partial=True),
         'fetch.serial-partial-three': lambda r: staged_interior(r, 'three', partial=True),
         'fetch.serial-partial-both': lambda r: staged_interior(r, 'both', partial=True),
         'fetch.serial-partial-second': lambda r: staged_interior(r, 'second', partial=True),
         'fetch.serial-partial-wider': lambda r: staged_interior(r, 'wider', partial=True),
         'fetch.serial-partial-combined': lambda r: staged_interior(r, 'combined', partial=True),
         'fetch.serial-partial-cut-tags': lambda r: staged_interior(r, 'tags', shallow=True, partial=True),
         'fetch.serial-partial-many': lambda r: staged_interior(r, 'many', partial=True),
         'fetch.serial-partial-alias': lambda r: staged_interior(r, 'alias', partial=True),
         'fetch.serial-partial-unfiltered': lambda r: staged_interior(r, 'unfiltered', partial=True),
         'fetch.serial-partial-tree': lambda r: staged_interior(r, 'tree', '1', partial=True),
         'fetch.serial-partial-blob': lambda r: staged_interior(r, 'blob', partial=True),
         'fetch.serial-partial-limit': lambda r: staged_interior(r, 'limit', partial=True),
         'fetch.serial-partial-included': lambda r: staged_interior(r, 'included', partial=True),
         'fetch.serial-partial-dry': lambda r: staged_interior(r, 'dry', partial=True),
         'fetch.serial-partial-tags': lambda r: staged_interior(r, 'tags', partial=True),
         'fetch.serial-partial-existing': lambda r: staged_interior(r, 'existing', partial=True),
         'fetch.serial-partial-hidden': lambda r: staged_interior(r, 'hidden', partial=True),
         'fetch.serial-partial-cut': lambda r: staged_interior(r, 'inner', shallow=True, partial=True),
         'fetch.serial-partial-cut-both': lambda r: staged_interior(r, 'both', '0', shallow=True, partial=True),
         'fetch.serial-cut-same': lambda r: staged_interior(r, 'same', shallow=True),
         'fetch.serial-cut-interior': lambda r: staged_interior(r, 'commit', '0', shallow=True),
         'fetch.serial-cut-tree': lambda r: staged_interior(r, 'tree', shallow=True),
         'fetch.serial-cut-blob': lambda r: staged_interior(r, 'blob', '1', shallow=True),
         'fetch.serial-cut-three': lambda r: staged_interior(r, 'three', shallow=True),
         'fetch.serial-cut-many': lambda r: staged_interior(r, 'many', shallow=True),
         'fetch.serial-cut-roots': lambda r: staged_interior(r, 'two-cuts', shallow=True),
         'fetch.serial-cut-tags': lambda r: staged_interior(r, 'tags', '0', shallow=True),
         'fetch.serial-cut-existing': lambda r: staged_interior(r, 'existing', shallow=True),
         'fetch.serial-cut-unrelated': lambda r: staged_interior(r, 'unrelated', shallow=True),
         'fetch.serial-cut-mixed': lambda r: staged_interior(r, 'mixed', shallow=True),
         'fetch.serial-cut-hidden': lambda r: staged_interior(r, 'hidden', shallow=True),
         'fetch.serial-cut-packed': lambda r: staged_interior(r, 'packed', shallow=True),
         'fetch.serial-cut-dry': lambda r: staged_interior(r, 'dry', shallow=True),
         'fetch.serial-cut-noop': lambda r: staged_interior(r, 'noop', shallow=True),
         'fetch.serial-cut-repair': lambda r: staged_interior(r, 'repair', shallow=True),
         'fetch.interior-commit': lambda r: staged_interior(r, 'commit'),
         'fetch.interior-tree': lambda r: staged_interior(r, 'tree', '0'),
         'fetch.interior-blob': lambda r: staged_interior(r, 'blob'),
         'fetch.interior-many': lambda r: staged_interior(r, 'many'),
         'fetch.interior-alias': lambda r: staged_interior(r, 'alias', '1'),
         'fetch.interior-three': lambda r: staged_interior(r, 'three'),
         'fetch.interior-tags': lambda r: staged_interior(r, 'tags'),
         'fetch.interior-unrelated': lambda r: staged_interior(r, 'unrelated', '0'),
         'fetch.interior-existing': lambda r: staged_interior(r, 'existing'),
         'fetch.interior-mixed': lambda r: staged_interior(r, 'mixed'),
         'fetch.interior-hidden': lambda r: staged_interior(r, 'hidden'),
         'fetch.interior-packed': lambda r: staged_interior(r, 'packed'),
         'fetch.interior-dry': lambda r: staged_interior(r, 'dry'),
         'fetch.interior-noop': lambda r: staged_interior(r, 'noop'),
         'fetch.interior-repair': lambda r: staged_interior(r, 'repair'),
         'fetch.serial-tag-tip': lambda r: staged_alias_tags(r, 'tip'),
         'fetch.serial-tag-light': lambda r: staged_alias_tags(r, 'light', '0'),
         'fetch.serial-tag-backfill': lambda r: staged_alias_tags(r, 'backfill'),
         'fetch.serial-tag-old': lambda r: staged_alias_tags(r, 'old', '1'),
         'fetch.serial-tag-tree': lambda r: staged_alias_tags(r, 'tree'),
         'fetch.serial-tag-many': lambda r: staged_alias_tags(r, 'many'),
         'fetch.serial-tag-existing': lambda r: staged_alias_tags(r, 'existing'),
         'fetch.serial-tag-resident': lambda r: staged_alias_tags(r, 'resident'),
         'fetch.serial-tag-collision': lambda r: staged_alias_tags(r, 'collision', '0'),
         'fetch.serial-tag-intervening': lambda r: staged_alias_tags(r, 'intervening'),
         'fetch.serial-tag-explicit': lambda r: staged_alias_tags(r, 'explicit'),
         'fetch.serial-tag-mapped': lambda r: staged_alias_tags(r, 'mapped'),
         'fetch.serial-tag-rename': lambda r: staged_alias_tags(r, 'rename'),
         'fetch.serial-tag-all': lambda r: staged_alias_tags(r, 'tags'),
         'fetch.serial-tag-append': lambda r: staged_alias_tags(r, 'append'),
         'fetch.serial-tag-no-head': lambda r: staged_alias_tags(r, 'no-write-fetch-head'),
         'fetch.serial-tag-dry': lambda r: staged_alias_tags(r, 'dry-run'),
         'fetch.serial-tag-cut': lambda r: staged_alias_tags(r, 'cut'),
         'fetch.staged-alias-three': lambda r: staged_aliases(r, 'three'),
         'fetch.staged-alias-multi': lambda r: staged_aliases(r, 'multi', '0'),
         'fetch.staged-alias-append': lambda r: staged_aliases(r, 'append'),
         'fetch.staged-alias-no-head': lambda r: staged_aliases(r, 'no-write-fetch-head', '1'),
         'fetch.staged-alias-dry': lambda r: staged_aliases(r, 'dry-run'),
         'fetch.staged-alias-keep': lambda r: staged_aliases(r, 'keep', '0'),
         'fetch.staged-alias-packed': lambda r: staged_aliases(r, 'packed'),
         'fetch.staged-alias-advance': lambda r: staged_aliases(r, 'advance'),
         'fetch.staged-alias-hidden': lambda r: staged_aliases(r, 'hidden'),
         'fetch.staged-alias-different': lambda r: staged_aliases(r, 'different'),
         'fetch.dispatch-one': lambda r: dispatch_transport(r, 'one'),
         'fetch.dispatch-staged': lambda r: dispatch_transport(r, 'staged'),
         'fetch.dispatch-all-one': lambda r: dispatch_transport(r, 'all-one'),
         'fetch.dispatch-default': lambda r: dispatch_transport(r, 'default'),
         'fetch.dispatch-group': lambda r: dispatch_group(r, False),
         'fetch.dispatch-group-staged': lambda r: dispatch_group(r, True),
         'fetch.dispatch-refusals': dispatch_refusals,
         'fetch.family-multiple': lambda r: family_multiple(r, False),
         'fetch.family-staged': lambda r: family_multiple(r, True),
         'fetch.family-child': lambda r: family_recursive(r, False),
         'fetch.family-by-id': lambda r: family_recursive(r, True),
         'fetch.ancestry-probe': lambda r: negotiation_ancestry(r, 'probe'),
         'fetch.ancestry-probe-graft': lambda r: negotiation_ancestry(r, 'probe', graft=True),
         'fetch.ancestry-middle': lambda r: negotiation_ancestry(r, 'middle', '0'),
         'fetch.ancestry-merge': lambda r: negotiation_ancestry(r, 'merge', graft=True),
         'fetch.ancestry-priority': lambda r: negotiation_ancestry(r, 'priority'),
         'fetch.ancestry-disabled': lambda r: negotiation_ancestry(r, 'disabled'),
         'fetch.ancestry-custom': lambda r: negotiation_ancestry(r, 'custom'),
         'fetch.ancestry-cut': lambda r: negotiation_ancestry(r, 'cut', graft=True),
         'fetch.ancestry-shallow': lambda r: negotiation_ancestry(r, 'shallow'),
         'fetch.ancestry-depth': lambda r: negotiation_ancestry(r, 'depth', '1'),
         'fetch.ancestry-depth-graft': lambda r: negotiation_ancestry(r, 'depth', graft=True),
         'fetch.ancestry-skipping': lambda r: negotiation_ancestry(r, 'skipping'),
         'fetch.ancestry-stage': lambda r: negotiation_ancestry(r, 'stage'),
         'fetch.ancestry-older': lambda r: negotiation_ancestry(r, 'older'),
         'fetch-pack.ancestry-replace': lambda r: negotiation_ancestry(r, 'pack'),
         'fetch-pack.ancestry-graft': lambda r: negotiation_ancestry(r, 'pack', '0', graft=True),
         'fetch.common-frontier-bridge': lambda r: common_frontier(r, 'bridge'),
         'fetch.common-frontier-all': lambda r: common_frontier(r, 'all'),
         'fetch.common-frontier-gap': lambda r: common_frontier(r, 'gap', '1'),
         'fetch.common-frontier-early': lambda r: common_frontier(r, 'early'),
         'fetch.common-frontier-late': lambda r: common_frontier(r, 'late', '0'),
         'fetch.common-frontier-cut': lambda r: common_frontier(r, 'cut'),
         'fetch.common-frontier-stored': lambda r: common_frontier(r, 'stored'),
         'fetch.common-frontier-skip-stored': lambda r: common_frontier(r, 'skip-stored'),
         'fetch.common-frontier-include': lambda r: common_frontier(r, 'include'),
         'fetch.common-frontier-skip-early': lambda r: common_frontier(r, 'skip-early'),
         'fetch.common-frontier-skip-late': lambda r: common_frontier(r, 'skip-late', '1'),
         'fetch.common-aliases': lambda r: negotiation_aliases(r, '2'),
         'fetch.common-aliases-v0': lambda r: negotiation_aliases(r, '0'),
         'fetch.common-aliases-v1': lambda r: negotiation_aliases(r, '1'),
         'fetch.common-aliases-depth': lambda r: negotiation_aliases(r, '2', True),
         'fetch.common-v0': lambda r: negotiation_common(r, '0'),
         'fetch.common-v1': lambda r: negotiation_common(r, '1'),
         'fetch.common-all': lambda r: negotiation_common(r, 'all'),
         'fetch.common-parent': lambda r: negotiation_common(r, 'parent'),
         'fetch.common-parent-v0': lambda r: negotiation_common(r, 'parent-v0'),
         'fetch.common-cut': lambda r: negotiation_common(r, 'cut'),
         'fetch.common-skip': lambda r: negotiation_common(r, 'skip'),
         'fetch.common-configured': lambda r: negotiation_common(r, 'configured'),
         'fetch.common-staged': lambda r: negotiation_common(r, 'staged'),
         'fetch.common-absent': lambda r: negotiation_common(r, 'absent'),
         'fetch.common-recent': lambda r: negotiation_common(r, 'recent'),
         'fetch.common-older': lambda r: negotiation_common(r, 'older'),
         'fetch.common-shallow': lambda r: negotiation_common(r, 'shallow'),
         'fetch.common-orphan': lambda r: negotiation_common(r, 'orphan'),
         'fetch.common-detached': lambda r: negotiation_common(r, 'detached'),
         'fetch.common-prefix': lambda r: negotiation_common(r, 'prefix'),
         'fetch.common-peeled': lambda r: negotiation_common(r, 'peeled'),
         'fetch.common-depth': lambda r: negotiation_common(r, 'depth'),
         'fetch.common-refetch': lambda r: negotiation_common(r, 'refetch'),
         'fetch.tip-order': lambda r: negotiation_tip_order(r, 'refs'),
         'fetch.tip-order-tags': lambda r: negotiation_tip_order(r, 'tags'),
         'fetch.tip-order-v0': lambda r: negotiation_tip_order(r, '0'),
         'fetch.tip-order-v1': lambda r: negotiation_tip_order(r, '1'),
         'fetch.tip-order-depth': lambda r: negotiation_tip_order(r, 'depth'),
         'fetch-pack.tip-order': lambda r: negotiation_tip_order(r, 'pack'),
         'fetch.negotiation-order': lambda r: negotiation_order(r, 'tips'),
         'fetch.negotiation-order-repeat': lambda r: negotiation_order(r, 'repeat'),
         'fetch.negotiation-order-duplicate': lambda r: negotiation_order(r, 'duplicate'),
         'fetch.negotiation-order-fetch': lambda r: negotiation_order(r, 'fetch'),
         'fetch.negotiation-order-window': lambda r: negotiation_order(r, 'window'),
         'fetch.negotiation-probe': negotiation_probe,
         'fetch.negotiation-probe-selection': negotiation_probe_selection,
         'fetch.probe-publication': lambda r: negotiation_probe_options(r, 'publication'),
         'fetch.probe-transfer': lambda r: negotiation_probe_options(r, 'transfer'),
         'fetch.probe-unshallow': lambda r: negotiation_probe_options(r, 'unshallow'),
         'fetch.probe-errors': negotiation_probe_errors,
         'fetch.probe-overlap': negotiation_probe_overlap,
         'fetch.probe-capabilities': probe_capabilities,
         'fetch.probe-merge': lambda r: probe_coverage(r, 'merge'),
         'fetch.probe-linear': lambda r: probe_coverage(r, 'linear'),
         'fetch.probe-isolated': lambda r: probe_coverage(r, 'isolated'),
         'fetch.depth-radix': fetch_depth_radix,
         'fetch.negotiation-shallow-probe': negotiation_shallow_probe,
         'fetch.negotiation-recursive': negotiation_recursive,
         'fetch.negotiation-staged-retry': lambda r: negotiation_recursive(r, True),
         'fetch.backfill-restricted': lambda r: fetch_backfill(r, True),
         'fetch.negotiation-objects': negotiation_objects,
         'fetch.legacy-walk': lambda r: legacy_walk(r, 'normal'),
         'fetch.legacy-walk-skip': lambda r: legacy_walk(r, 'skip', '1'),
         'fetch.legacy-walk-tag': lambda r: legacy_walk(r, 'tag'),
         'fetch.legacy-walk-advertised': lambda r: legacy_walk(r, 'advertised'),
         'fetch.depth-walk': depth_walk,
         'fetch.depth-walk-v0': lambda r: depth_walk(r, '0'),
         'fetch.legacy-deepen-relative': lambda r: legacy_deepen(r, 'relative'),
         'fetch.legacy-deepen-full': lambda r: legacy_deepen(r, 'full'),
         'fetch.legacy-deepen-noop': lambda r: legacy_deepen(r, 'noop'),
         'fetch.depth-walk-skip': lambda r: depth_walk(r, '1', skipping=True),
         'fetch.legacy-batch-depth': lambda r: legacy_walk(r, 'depth', long=True),
         'fetch.legacy-batch-filter': lambda r: legacy_walk(r, 'filter', '1', long=True),
         'fetch.legacy-batch-cut': lambda r: legacy_walk(r, 'cut-depth', long=True),
         'fetch.legacy-batch-nak': lambda r: legacy_walk(r, 'no-common', '1', long=True),
         'fetch.legacy-batch-keep': lambda r: legacy_walk(r, 'keep', long=True),
         'fetch.legacy-batch-stage': lambda r: legacy_walk(r, 'stage', long=True),
         'fetch.legacy-batch-stage-keep': lambda r: legacy_walk(r, 'stage-keep', '1', long=True),
         'fetch-pack.legacy-batch-depth': lambda r: legacy_walk(r, 'pack-depth', '1', long=True),
         'fetch-pack.legacy-batch-filter': lambda r: legacy_walk(r, 'pack-filter', long=True),
         'fetch-pack.legacy-batch-combined': lambda r: legacy_walk(r, 'pack-combined', '1', long=True),
         'fetch-pack.legacy-batch-nak': lambda r: legacy_walk(r, 'pack-no-common', long=True),
         'fetch-pack.legacy-batch-keep': lambda r: legacy_walk(r, 'pack-keep', '1', long=True),
         'fetch.repair-walk': lambda r: repair_walk(r, '2'),
         'fetch.repair-walk-legacy': lambda r: repair_walk(r, '0'),
         'fetch-pack.repair-walk': lambda r: repair_walk(r, '2', True),
         'fetch-pack.repair-walk-legacy': lambda r: repair_walk(r, '1', True),
         'fetch.legacy-walk-restrict': lambda r: legacy_walk(r, 'restrict', '1'),
         'fetch.legacy-walk-include': lambda r: legacy_walk(r, 'include'),
         'fetch.legacy-walk-window': lambda r: legacy_walk(r, 'window'),
         'fetch.legacy-walk-overlap': lambda r: negotiation_order(r, 'legacy-window'),
         'fetch.legacy-walk-include-window': lambda r: legacy_walk(r, 'include-window', '1'),
         'fetch.legacy-walk-tail': lambda r: legacy_walk(r, 'tail'),
         'fetch.legacy-walk-pipeline': lambda r: legacy_walk(r, 'pipeline', '1'),
         'fetch.legacy-walk-grow': lambda r: legacy_walk(r, 'grow'),
         'fetch.legacy-walk-ready': lambda r: legacy_walk(r, 'ready'),
         'fetch.legacy-walk-cut': lambda r: legacy_walk(r, 'cut'),
         'fetch.legacy-walk-depth': lambda r: legacy_walk(r, 'depth', '1'),
         'fetch.legacy-walk-filter': lambda r: legacy_walk(r, 'filter'),
         'fetch.legacy-walk-skip-filter': lambda r: legacy_walk(r, 'skip-filter', '1'),
         'fetch-pack.legacy-walk': lambda r: legacy_walk(r, 'pack', '1'),
         'fetch-pack.legacy-walk-cut': lambda r: legacy_walk(r, 'pack-cut'),
         'fetch-pack.legacy-walk-depth': lambda r: legacy_walk(r, 'pack-depth'),
         'fetch-pack.legacy-walk-filter': lambda r: legacy_walk(r, 'pack-filter', '1'),
         'fetch.negotiation-tagged-ancestors': negotiation_tagged_ancestors,
         'fetch.negotiation-alternate': negotiation_alternate,
         'pull.merge-shorthand': pull_merge_shorthand,
         'fetch.merge-shorthand': merge_shorthand,
         'fetch.merge-shorthand-staged': lambda r: merge_shorthand(r, True),
         'fetch.merge-prefix': merge_prefix,
         'fetch.merge-prefix-staged': lambda r: merge_prefix(r, True),
         'ls-remote.legacy': legacy_listing,
         'ls-remote.prefixes': listing_prefixes,
         'ls-remote.reset': listing_reset,
         'ls-remote.sort': listing_sort,
         'ls-remote.metadata': listing_metadata,
         'ls-remote.signature': lambda r: listing_signatures(r, 'direct'),
         'ls-remote.signature-peeled': lambda r: listing_signatures(r, 'peeled'),
         'ls-remote.signature-local': lambda r: listing_signatures(r, 'local'),
         'ls-remote.signature-transcript': lambda r: listing_signatures(r, 'transcript'),
         'ls-remote.signature-x509': lambda r: listing_signatures(r, 'x509'),
         'ls-remote.signature-ssh': lambda r: listing_signatures(r, 'ssh'),
         'ls-remote.signature-config': lambda r: listing_signatures(r, 'config'),
         'ls-remote.signature-errors': lambda r: listing_signatures(r, 'errors'),
         'ls-remote.describe': lambda r: listing_describe(r, 'patterns'),
         'ls-remote.describe-peeled': lambda r: listing_describe(r, 'peeled'),
         'ls-remote.describe-local': lambda r: listing_describe(r, 'local'),
         'ls-remote.describe-errors': listing_description_errors,
         'ls-remote.describe-missing': listing_description_missing,
         'ls-remote.comparisons': listing_comparisons,
         'ls-remote.peeled': listing_peeled,
         'ls-remote.peeled-names': listing_peeled_names,
         'ls-remote.peeled-missing': listing_peeled_missing,
         'ls-remote.peeled-replace': listing_peeled_replace,
         'fetch.upload-selection': upload_selection,
         'fetch.upload-missing': upload_missing,
         'fetch.transport-missing': transport_missing,
         'fetch.missing-fields': fetch_missing_fields,
         'fetch.missing-routes': fetch_missing_routes,
         'fetch.remote-booleans': fetch_remote_booleans,
         'fetch.skipped-specs': fetch_skipped_specs,
         'fetch.negative-width': fetch_negative_width,
         'fetch.config-order': fetch_config_order,
         'fetch.job-config': fetch_job_config,
         'fetch.skip-aliases': fetch_skip_aliases,
         'fetch.tag-options': fetch_tag_options,
         'fetch.byte-policy': fetch_byte_policy,
         'fetch.upload-lazy': upload_lazy,
         'ls-remote.option-prefixes': listing_option_prefixes,
         'ls-remote.option-stop': listing_option_stop,
         'ls-remote.server-clusters': listing_server_clusters,
         'ls-remote.option-errors': listing_option_errors,
         'ls-remote.completion': listing_completion,
         'ls-remote.format-atoms': listing_format_atoms,
         'ls-remote.format-errors': listing_format_errors,
         'ls-remote.messages': listing_messages,
         'ls-remote.peeled-messages': listing_peeled_messages,
         'ls-remote.raw': listing_raw,
         'ls-remote.trailers': listing_trailers,
         'ls-remote.message-errors': listing_message_errors,
         'ls-remote.links': listing_links,
         'ls-remote.tag-links': listing_tag_links,
         'ls-remote.link-overrides': listing_link_overrides,
         'ls-remote.link-errors': listing_link_errors,
         'ls-remote.link-grafts': listing_link_grafts,
         'ls-remote.link-collision': listing_link_collision,
         'ls-remote.dates': listing_dates,
         'ls-remote.people': listing_people,
         'ls-remote.peeled-people': listing_peeled_people,
         'ls-remote.identity-errors': listing_identity_errors,
         'ls-remote.storage': listing_storage,
         'ls-remote.missing': listing_missing,
         'ls-remote.metadata-errors': listing_metadata_errors,
         'ls-remote.legacy-metadata': legacy_listing_metadata,
         'ls-remote.short-names': listing_short_names,
         'ls-remote.local-head': listing_local_head,
         'ls-remote.upstream-names': lambda r: listing_tracking(r, 'upstream', 'names'),
         'ls-remote.upstream-counts': lambda r: listing_tracking(r, 'upstream', 'counts'),
         'ls-remote.push-names': lambda r: listing_tracking(r, 'push', 'names'),
         'ls-remote.push-counts': lambda r: listing_tracking(r, 'push', 'counts'),
         'ls-remote.push-policy': listing_push_policy,
         'ls-remote.tracking-errors': listing_tracking_errors,
         'ls-remote.short-ids': listing_short_ids,
         'ls-remote.versions': listing_versions,
         'ls-remote.sort-errors': listing_sort_errors,
         'push.snapshots': push_snapshots, 'push.snapshots-ssh': lambda r: push_snapshots(r, ssh=True),
         'push.mirror': push_mirror, 'push.late-exit': push_late_exit, 'transfer.disconnect': transfer_disconnect, 'push.shallow': push_shallow,
         'push.options': push_options, 'push.options-ssh': lambda r: push_options(r, ssh=True),
         'push.rewrites': push_rewrites, 'push.rewrites-ssh': lambda r: push_rewrites(r, ssh=True),
         'fetch.promisor-ids': promisor_ids, 'fetch.promisor-ids-ssh': lambda r: promisor_ids(r, ssh=True),
         'clone.alternates': clone_alternates,
         'clone.reference-order': lambda r: clone_references(r, [
             '--reference-if-able=../one', '--reference=../two', '--reference-if-able=../three',
             '--reference=.', '--reference-if-able=../two'], ['two', 'repo/.git', 'one', 'three']),
         'clone.reference-reset': lambda r: clone_references(r, [
             '--reference=../missing', '--reference-if-able=../one', '--no-reference', '--reference=../two'], ['two', 'one']),
         'clone.reference-reset-optional': lambda r: clone_references(r, [
             '--reference=../one', '--reference-if-able=../two', '--no-reference-if-able'], ['one']),
         'clone.reference-clear': lambda r: clone_references(r, [
             '--reference=../one', '--reference-if-able=../two', '--no-reference', '--no-reference-if-able'], []),
         'clone.reference-shared': lambda r: clone_references(r, [
             '--shared', '--reference-if-able=../one', '--reference=../two'], ['two', 'one', 'repo/.git']),
         'clone.reference-linked': lambda r: clone_unusable_reference(r, 'linked'),
         'clone.reference-shallow': lambda r: clone_unusable_reference(r, 'shallow'),
         'clone.reference-grafted': lambda r: clone_unusable_reference(r, 'grafted'),
         'clone.reference-missing': lambda r: clone_unusable_reference(r, 'missing'),
         'clone.reference-local-skip': lambda r: clone_skipped_reference(r, True),
         'clone.reference-depth-skip': lambda r: clone_skipped_reference(r, False),
         'clone.reference-contact': lambda r: clone_reference_contact(r, False),
         'fetch.boundaries-many': lambda r: shallow_revisions(r, 'many', True),
         'fetch.boundaries-combined': lambda r: shallow_revisions(r, 'combined', True),
         'fetch.boundaries-clear': lambda r: shallow_revisions(r, 'clear', True),
         'fetch.boundaries-clear-date': lambda r: shallow_revisions(r, 'clear-date', True),
         'fetch.boundaries-replace': lambda r: shallow_revisions(r, 'replace', True),
         'fetch.boundaries-legacy': lambda r: shallow_revisions(r, 'legacy', True),
         'clone.boundaries-many': lambda r: shallow_revisions(r, 'many'),
         'clone.boundaries-combined': lambda r: shallow_revisions(r, 'combined'),
         'clone.boundaries-clear': lambda r: shallow_revisions(r, 'clear'),
         'clone.boundaries-clear-date': lambda r: shallow_revisions(r, 'clear-date'),
         'clone.boundaries-replace': lambda r: shallow_revisions(r, 'replace'),
         'clone.boundaries-exclude': lambda r: shallow_revisions(r, 'exclude-wins'),
         'clone.boundaries-ssh': lambda r: shallow_revisions(r, 'ssh'),
         'clone.boundaries-legacy': lambda r: shallow_revisions(r, 'legacy'),
         'clone.boundaries-v1': lambda r: shallow_revisions(r, 'v1'),
         'clone.boundaries-local': local_shallow_options,
         'clone.boundaries-local-all': lambda r: local_shallow_options(r, True),
         'clone.cache-filter': lambda r: clone_reference_filter(r, 'older'),
         'clone.cache-filter-empty': lambda r: clone_reference_filter(r, 'empty'),
         'clone.cache-filter-full': lambda r: clone_reference_filter(r, 'full'),
         'clone.cache-filter-optional': lambda r: clone_reference_filter(r, 'optional'),
         'clone.cache-filter-multiple': lambda r: clone_reference_filter(r, 'multiple'),
         'clone.cache-filter-ssh': lambda r: clone_reference_filter(r, 'ssh'),
         'clone.cache-filter-legacy': lambda r: clone_reference_filter(r, 'legacy'),
         'clone.cache-filter-bare': lambda r: clone_reference_filter(r, 'bare'),
         'clone.cache-filter-single': lambda r: clone_reference_filter(r, 'single-branch'),
         'clone.cache-filter-no-tags': lambda r: clone_reference_filter(r, 'no-tags'),
         'clone.cache-filter-no-checkout': lambda r: clone_reference_filter(r, 'no-checkout'),
         'clone.cache-filter-limit': lambda r: clone_reference_filter(r, 'limit'),
         'clone.cache-filter-revision': lambda r: clone_reference_filter(r, 'revision'),
         'clone.cache-filter-ignored': lambda r: clone_reference_filter(r, 'ignored'),
         'clone.borrow-empty': lambda r: clone_reference_depth(r, 'empty'),
         'clone.borrow-boundary': lambda r: clone_reference_depth(r, 'boundary'),
         'clone.borrow-full': lambda r: clone_reference_depth(r, 'full'),
         'clone.borrow-deep': lambda r: clone_reference_depth(r, 'deep'),
         'clone.borrow-one': lambda r: clone_reference_depth(r, 'one'),
         'clone.borrow-optional': lambda r: clone_reference_depth(r, 'optional'),
         'clone.borrow-bare': lambda r: clone_reference_depth(r, 'bare'),
         'clone.borrow-ssh': lambda r: clone_reference_depth(r, 'ssh'),
         'clone.borrow-exclude': lambda r: clone_reference_depth(r, 'exclude'),
         'clone.borrow-revision': lambda r: clone_reference_depth(r, 'revision'),
         'clone.borrow-branches': lambda r: clone_reference_depth(r, 'branches'),
         'clone.borrow-diverged': lambda r: clone_reference_depth(r, 'diverged'),
         'clone.borrow-noop': lambda r: clone_reference_depth(r, 'noop'),
         'clone.borrow-prefix': lambda r: clone_reference_depth(r, 'prefix'),
         'clone.borrow-plain': lambda r: clone_reference_depth(r, 'plain'),
         'clone.borrow-multiple': lambda r: clone_reference_depth(r, 'multiple'),
         'clone.borrow-tagged': lambda r: clone_reference_depth(r, 'tagged'),
         'clone.borrow-since': lambda r: clone_reference_depth(r, 'since'),
         'clone.borrow-legacy': lambda r: clone_reference_depth(r, 'legacy'),
         'clone.reference-mixed': lambda r: clone_reference_contact(r, True),
         'clone.settings': clone_settings,
         'clone.dissociate': clone_dissociate,
         'clone.revision-branch': lambda r: clone_revision(r, 'refs/heads/topic'),
         'clone.revision-tag': lambda r: clone_revision(r, 'refs/tags/v1'),
         'clone.revision-head': lambda r: clone_revision(r, 'HEAD', transport='file'),
         'clone.revision-custom': lambda r: clone_revision(r, 'refs/snap/testing', transport='ssh'),
         'clone.revision-ambiguous': lambda r: clone_revision(r, 'v1', transport='file'),
         'clone.revision-oid': lambda r: clone_revision(r, 'oid'),
         'clone.revision-raw': lambda r: clone_revision(r, 'oid', transport='file'),
         'clone.revision-bare': lambda r: clone_revision(r, 'topic', '--bare'),
         'clone.revision-no-checkout': lambda r: clone_revision(r, 'topic', '--no-checkout', '--no-tags'),
         'clone.revision-depth': lambda r: clone_revision(r, 'topic', '--depth=1', transport='file'),
         'clone.revision-v0': lambda r: clone_revision(r, 'refs/heads/topic', transport='v0'),
         'clone.revision-filter': lambda r: clone_revision(r, 'topic', '--filter=blob:none', transport='file'),
         'clone.revision-filter-id': lambda r: clone_revision(r, 'oid', '--filter=blob:none', transport='ssh'),
         'clone.revision-reset': lambda r: clone_resets(r, ['--revision=absent', '--no-revision']),
         'clone.revision-short': lambda r: clone_bad_revision(r, 'short'),
         'clone.revision-tree': lambda r: clone_bad_revision(r, 'tree'),
         'clone.revision-parent': lambda r: clone_bad_revision(r, 'HEAD^'),
         'clone.revision-conflict': lambda r: clone_bad_revision(r, 'HEAD', '--branch=main'),
         'clone.revision-mirror': lambda r: clone_bad_revision(r, 'HEAD', '--mirror'),
         'clone.corrupt-ref': clone_corrupt_ref, 'clone.implicit-suffix': clone_implicit_suffix,
         'clone.literal-nickname': lambda r: clone_literal(r, 'nickname'),
         'clone.literal-relative': lambda r: clone_literal(r, 'relative'),
         'clone.literal-absolute': lambda r: clone_literal(r, 'absolute'),
         'clone.literal-file': lambda r: clone_literal(r, 'file'),
         'clone.literal-denied': lambda r: clone_literal(r, 'denied'),
         'clone.literal-single': lambda r: clone_literal(r, 'single'),
         'clone.literal-longest': lambda r: clone_literal(r, 'longest'),
         'clone.literal-colon': lambda r: clone_literal(r, 'colon'),
         'clone.literal-gitfile': lambda r: clone_literal(r, 'gitfile'),
         'clone.literal-missing': lambda r: clone_literal(r, 'missing'),
         'clone.literal-missing-rule': lambda r: clone_literal(r, 'missing-rule'),
         'clone.literal-directory': lambda r: clone_literal(r, 'directory'),
         'clone.source-implicit': lambda r: clone_source_name(r, 'implicit'),
         'clone.source-noise': lambda r: clone_source_name(r, 'noise'),
         'clone.source-blocked': lambda r: clone_source_name(r, 'blocked'),
         'clone.source-precedence': lambda r: clone_source_name(r, 'precedence'),
         'clone.source-repository': lambda r: clone_source_name(r, 'repository'),
         'clone.source-colon': lambda r: clone_source_name(r, 'colon'),
         'clone.source-suffix': lambda r: clone_source_name(r, 'suffix'),
         'clone.source-spaces': lambda r: clone_source_name(r, 'spaces'),
         'clone.source-worktree': lambda r: clone_source_name(r, 'worktree'),
         'clone.select-mirror': lambda r: clone_selection(r, '--mirror'),
         'clone.select-mirror-one': lambda r: clone_selection(r, '--mirror', '--single-branch'),
         'clone.select-mirror-shallow': lambda r: clone_selection(r, '--mirror', '--depth=1'),
         'clone.select-mirror-topic': lambda r: clone_selection(r, '--mirror', '--single-branch', '--branch=topic'),
         'clone.select-mirror-local': lambda r: clone_selection(r, '--mirror', '--single-branch', local=True),
         'clone.select-mirror-detached': lambda r: clone_selection(r, '--mirror', '--single-branch', detached=True),
         'clone.select-mirror-missing': lambda r: clone_selection(r, '--mirror', '--single-branch', '--branch=missing'),
         'clone.select-extra': lambda r: clone_selection(r, '--single-branch', extra=True),
         'clone.select-extra-topic': lambda r: clone_selection(r, '--single-branch', '--branch=topic', extra=True),
         'clone.select-extra-local': lambda r: clone_selection(r, '--single-branch', '--branch=topic', extra=True, local=True),
         'clone.select-extra-detached': lambda r: clone_selection(r, '--single-branch', extra=True, detached=True),
         'clone.select-extra-missing': lambda r: clone_selection(r, '--single-branch', '--branch=missing', extra=True),
         'clone.select-tag': lambda r: clone_selection(r, '--single-branch', '--branch=base', '--no-tags'),
         'clone.select-bare': lambda r: clone_selection(r, '--bare', '--single-branch', '--branch=base'),
         'clone.select-branch-tags': lambda r: clone_selection(r, '--branch=topic', '--no-tags'),
         'clone.select-tag-tags': lambda r: clone_selection(r, '--branch=base', '--no-tags'),
         'clone.select-no-tags': lambda r: clone_selection(r, '--single-branch', '--no-tags'),
         'clone.select-ssh': lambda r: clone_selection(r, '--single-branch', '--branch=topic', ssh=True),
         'clone.select-legacy': lambda r: clone_selection(r, '--single-branch', '--branch=topic', version='0'),
         'clone.select-main': lambda r: clone_selection(r, '--single-branch', '--branch=main'),
         'clone.select-main-local': lambda r: clone_selection(r, '--single-branch', '--branch=main', local=True),
         'clone.select-main-v0': lambda r: clone_selection(r, '--single-branch', '--branch=main', version='0'),
         'clone.select-main-v1-local': lambda r: clone_selection(r, '--single-branch', '--branch=main', version='1', local=True),
         'clone.select-duplicate': lambda r: clone_selection(r, '--mirror', '--branch=topic'),
         'clone.select-duplicate-tag': lambda r: clone_selection(r, '--mirror', '--single-branch', '--branch=base'),
         'clone.select-v1': lambda r: clone_selection(r, '--single-branch', '--no-tags', version='1'),
         'clone.inferred': clone_detached_source, 'clone.shared': clone_shared, 'clone.attributes': clone_attributes, 'clone.blob-limit': blob_limit,
         'fetch.filter-promisor': filter_promisor,
         'fetch.register-first': lambda r: register_filter(r, 'first'),
         'fetch.register-limit': lambda r: register_filter(r, 'limit'),
         'fetch.register-combine': lambda r: register_filter(r, 'combine'),
         'fetch.register-noop': lambda r: register_filter(r, 'noop'),
         'fetch.register-existing': lambda r: register_filter(r, 'existing'),
         'fetch.register-disabled': lambda r: register_filter(r, 'disabled'),
         'fetch.register-dotted': lambda r: register_filter(r, 'dotted'),
         'fetch.register-literal': lambda r: register_filter(r, 'literal'),
         'fetch.register-atomic': lambda r: register_filter(r, 'atomic'),
         'fetch.register-legacy': lambda r: register_filter(r, 'legacy'),
         'fetch.register-ignored': lambda r: register_filter(r, 'ignored'),
         'fetch.register-tag': lambda r: register_filter(r, 'tag'),
         'fetch.register-direct': lambda r: register_filter(r, 'first', staged=False),
         'fetch.lazy-default': lazy_default,
         'fetch.lazy-filter-race': lazy_filter_race,
         'fetch.lazy-filter-lock': lazy_filter_lock,
         'fetch.prefetch-tags': prefetch_tags,
         'fetch.prefetch-staged': lambda r: prefetch_tags(r, staged=True),
         'fetch.prefetch-backfill': prefetch_backfill,
         'fetch.prefetch-backfill-staged': lambda r: prefetch_backfill(r, staged=True),
         'fetch.prefetch-head': prefetch_head,
         'fetch.prefetch-empty': prefetch_empty,
         'fetch.prefetch-override': prefetch_override,
         'fetch.prefetch-multiple': prefetch_multiple,
         'fetch.prune-tag-input': prune_tag_input,
         'fetch.prune-tag-url': lambda r: prune_tag_input(r, literal=True),
         'fetch.prune-tag-remote': prune_tag_remote,
         'fetch.stdin-prune': stdin_prune,
         'fetch.stdin-records': stdin_records,
         'fetch.stdin-refmap': stdin_refmap,
         'fetch.stdin-missing-sources': stdin_missing_sources,
         'fetch.stdin-invalid': stdin_invalid,
         'fetch.stdin-selection': stdin_selection,
         'fetch.lazy-pack-default': lazy_pack_default,
         'fetch.existing-promisor': existing_promisor,
         'fetch.backfill-promisors': backfill_promisors,
         'fetch.filtered': filtered, 'fetch.filtered-ssh': lambda r: filtered(r, ssh=True),
         'clone.shallow-source': shallow_source, 'clone.shallow-source-ssh': lambda r: shallow_source(r, ssh=True),
         'fetch.depth': depth, 'fetch.depth-ssh': lambda r: depth(r, ssh=True),
         'fetch.shallow-rejections': shallow_rejections, 'fetch.graph': fetch_graph,
         'fetch.implicit-head': implicit_head, 'fetch.wildcard-symref': wildcard_symref,
         'fetch.proxy': proxy_fetch,
         'fetch.update-shallow': update_shallow, 'fetch.update-shallow-ssh': lambda r: update_shallow(r, ssh=True),
         'fetch.rounds': rounds, 'fetch.rounds-ssh': lambda r: rounds(r, ssh=True),
         'clone.filtered-branch': filtered_branch, 'clone.filtered-branch-ssh': lambda r: filtered_branch(r, ssh=True),
         'fetch.unpack-keep': unpack_keep, 'fetch.unpack-override': unpack_override,
         'fetch.unpack-zero': unpack_zero, 'fetch.unpack-strict': unpack_strict, 'fetch.unpack-threshold': unpack_threshold,
         'fetch.existing-tag-targets': existing_tag_targets, 'fetch.ext': external_transport,
         'clone.progress': lambda r: transfer_progress(r, 'clone', 2, ['--progress'], True),
         'clone.progress-quiet': lambda r: transfer_progress(r, 'clone', 2, ['-q', '--progress'], True),
         'clone.progress-reset': lambda r: transfer_progress(r, 'clone', 2, ['--progress', '--no-progress'], False),
         'clone.progress-ssh': lambda r: transfer_progress(r, 'clone', 2, ['-v', '--progress'], True, True),
         'clone.progress-legacy': lambda r: transfer_progress(r, 'clone', 0, ['--no-progress', '--progress'], True),
         'clone.progress-v1': lambda r: transfer_progress(r, 'clone', 1, ['-v', '--no-progress'], False),
         'clone.verbosity': clone_verbosity,
         'fetch.progress': lambda r: transfer_progress(r, 'fetch', 2, ['--progress', '-q'], True),
         'fetch.progress-reset': lambda r: transfer_progress(r, 'fetch', 0, ['--progress', '--no-progress'], False),
         'fetch-pack.progress': lambda r: transfer_progress(r, 'fetch-pack', 2, [], True),
         'fetch-pack.progress-quiet': lambda r: transfer_progress(r, 'fetch-pack', 0, ['-q'], True),
         'fetch-pack.progress-off': lambda r: transfer_progress(r, 'fetch-pack', 2, ['--no-progress'], False),
         'clone.shallow-both': lambda r: shallow_children(r, True, True),
         'clone.shallow-child': lambda r: shallow_children(r, False, True),
         'clone.shallow-parent': lambda r: shallow_children(r, True, False),
         'clone.reset-layout': lambda r: clone_resets(r, ['--mirror', '--no-mirror', '--bare', '--no-bare', '-n', '--checkout']),
         'clone.reset-refs': lambda r: clone_resets(r, ['-o', 'other', '--no-origin', '-b', 'other', '--no-branch', '--no-tags', '--tags']),
         'clone.reset-depth': lambda r: clone_resets(r, ['--depth=1', '--no-depth', '--shallow-since=yesterday', '--no-shallow-since']),
         'clone.reset-excludes': lambda r: clone_resets(r, ['--shallow-exclude=other', '--shallow-exclude=missing', '--no-shallow-exclude']),
         'clone.reset-filter': lambda r: clone_resets(r, ['--filter=blob:none', '--filter=tree:0', '--no-filter']),
         'clone.reset-auto': lambda r: clone_resets(r, ['--filter=auto', '--no-filter']),
         'clone.reset-seed': lambda r: clone_resets(r, ['--bundle-uri=missing', '--no-bundle-uri', '--server-option=test', '--no-server-option']),
         'clone.reset-service': lambda r: clone_resets(r, ['--upload-pack=unused', '--no-upload-pack', '--jobs=2', '--no-jobs']),
         'clone.reset-config': clone_reset_config,
         'clone.long-values': lambda r: clone_long(r, 'values'),
         'clone.long-aliases': lambda r: clone_long(r, 'aliases'),
         'clone.long-exact': lambda r: clone_long(r, 'exact'),
         'clone.long-negative': lambda r: clone_long(r, 'negative'),
         'clone.long-double': lambda r: clone_long(r, 'double'),
         'clone.long-stop': lambda r: clone_long(r, 'stop'),
         'clone.long-short': lambda r: clone_long(r, 'short'),
         'clone.long-server': lambda r: clone_long(r, 'server'),
         'clone.long-completion': clone_completion,
         'clone.long-ambiguous': lambda r: clone_usage(r, '--shallow-s=1'),
         'clone.long-reference': lambda r: clone_usage(r, '--ref=unused'),
         'clone.long-negative-ambiguous': lambda r: clone_usage(r, '--no-b'),
         'clone.long-nonnegatable': lambda r: clone_usage(r, '--no-ip'),
         'clone.long-strict': lambda r: clone_strict_prefix(r, '--br=main'),
         'clone.long-strict-ambiguous': lambda r: clone_strict_prefix(r, '--re'),
         'clone.long-typo-local': lambda r: clone_usage(r, '-local'),
         'clone.long-typo-prefix': lambda r: clone_usage(r, '-loc'),
         'clone.long-typo-negative': lambda r: clone_usage(r, '-no-local'),
         'clone.long-mixed-completion': lambda r: clone_usage(r, '--git-completion-helper'),
         'clone.cluster-attached': lambda r: clone_cluster(r, 'attached'),
         'clone.cluster-separate': lambda r: clone_cluster(r, 'separate'),
         'clone.cluster-shared': lambda r: clone_cluster(r, 'shared'),
         'clone.cluster-link': lambda r: clone_cluster(r, 'link'),
         'clone.cluster-ssh': lambda r: clone_cluster(r, 'ssh'),
         'clone.cluster-stop': lambda r: clone_cluster(r, 'stop'),
         'clone.cluster-bare': lambda r: clone_cluster(r, 'bare'),
         'clone.cluster-storage': lambda r: clone_cluster(r, 'storage'),
         'clone.cluster-replace': lambda r: clone_cluster(r, 'replace'),
         'clone.cluster-reset': lambda r: clone_resets(r, ['--naked', '--no-naked', '--ref-format=unused', '--no-ref-format']),
         'clone.usage-value': lambda r: clone_usage(r, '--bare=1'),
         'clone.usage-reset': lambda r: clone_usage(r, '--no-filter=ignored'),
         'clone.usage-missing': lambda r: clone_usage(r, '--branch'),
         'clone.usage-switch': lambda r: clone_usage(r, '-nqo'),
         'clone.usage-unknown': lambda r: clone_usage(r, '-nqz'),
         'clone.usage-negative': lambda r: clone_usage(r, '--no-ipv4'),
         'clone.usage-jobs': lambda r: clone_usage(r, '-qj08'),
         'clone.usage-overflow': lambda r: clone_usage(r, '--jobs=2147483648'),
         'clone.usage-scaled': lambda r: clone_usage(r, '--jobs=2g'),
         'clone.usage-empty': lambda r: clone_usage(r, '--jobs='),
         'clone.usage-storage': lambda r: clone_usage(r, '--ref-format=files', '--ref-storage-format=invalid'),
         'clone.attached': clone_attached,
         'clone.hardlinks': clone_hardlinks,
         'clone.replace-depth': clone_depth_replace,
         'clone.sticky': sticky_clone, 'clone.recursive-options': lambda r: recursive_clone(r, 'storage'),
         'clone.recursive-filter': lambda r: recursive_clone(r, 'filter'), 'clone.mixed-names': recursive_mixed_names,
         'ls-remote.ext-config': external_config, 'remote.legacy-rename': legacy_rename,
         'fetch.lock-hooks': fetch_lock_hooks, 'fetch.all': fetch_all, 'remote.update': remote_update, 'fetch.legacy': legacy_remote, 'clone.separate': separate_clone, 'clone.recursive': recursive_clone,
         'fetch.dwim': fetch_dwim, 'fetch.lock': fetch_lock, 'fetch.options': fetch_options, 'push.alternates': push_alternates,
         'push.local': push_roundtrip, 'push.ssh': lambda r: push_roundtrip(r, ssh=True),
         'pull.current': pull_current, 'pull.current-dirty': lambda r: pull_current(r, dirty=True),
         'pull.multi': pull_multi, 'pull.missing': pull_missing, 'pull.local': pull_changes, 'pull.ssh': lambda r: pull_changes(r, ssh=True),
         'pull.rewritten': pull_rewritten, 'pull.rewritten-ssh': lambda r: pull_rewritten(r, ssh=True),
         'pull.integrated-heads': pull_integrated_heads, 'pull.pending-after-fetch': pull_pending_after_fetch,
         'pull.verify-initial': pull_verify_initial,
         'pull.unborn': lambda r: pull_changes(r, unborn=True), 'pull.unborn-destination': pull_into_unborn,
         'pull.unborn-ignored': lambda r: initial_obstruction(r, ignored=True), 'pull.unborn-untracked': initial_obstruction,
         'fetch.uploadpack': custom_upload,
         'pull.partial': pull_partial, 'pull.dirty': pull_dirty, 'pull.dirty-ssh': lambda r: pull_dirty(r, ssh=True),
         'push.plumbing': plumbing, 'push.plumbing-ssh': lambda r: plumbing(r, ssh=True),
         'push.diagnostics': remote_diagnostics, 'push.diagnostics-ssh': lambda r: remote_diagnostics(r, ssh=True),
         'fetch.set-upstream': fetch_set_upstream,
         'fetch.branch-defaults': lambda r: fetch_branch_defaults(r, 'fetch'),
         'pull.branch-defaults': lambda r: fetch_branch_defaults(r, 'pull'),
         'fetch.upstream-rebase': fetch_upstream_rebase,
         'fetch.upstream-duplicates': fetch_upstream_duplicates,
         'fetch.upstream-locked': fetch_upstream_locked,
         'fetch.upstream-sources': fetch_upstream_sources,
         'fetch.upstream-detached': lambda r: fetch_upstream_sources(r, True),
         'fetch.refmap': fetch_refmap,
         'remote.set-branches': set_branches,
         'remote.query': remote_query,
         'fetch.follow-head': follow_head,
         'fetch.follow-staged': lambda r: follow_head(r, staged=True),
         'fetch.follow-advice': follow_advice,
         'fetch.follow-defaults': follow_defaults,
         'fetch.follow-submodule': follow_submodule,
         'remote.discover-head': discover_remote_head,
         'remote.remove-mirror': remote_remove_mirror,
         'remote.prune-mirror': remote_prune_mirror,
         'remote.push-rows': remote_push_rows,
         'remote.push-ties': remote_push_ties,
         'remote.legacy-migrate': legacy_migrate,
         'fetch.legacy-pull-width': lambda r: legacy_width(r, b'Pull'),
         'fetch.legacy-push-width': lambda r: legacy_width(r, b'Push'),
         'fetch.legacy-order': legacy_order,
         'fetch.legacy-multiple': legacy_multiple,
         'remote.policy-guard': remote_policy_guard,
         'remote.update-errors': remote_update_errors,
         'remote.negative-width': remote_negative_width,
         'remote.query-policy': remote_query_policy,
         'push.target-hint': push_target_hint,
         'push.config-mirror': push_config_mirror,
         'push.mirror-map-matching': lambda r: mirror_mapping(r, 'matching'),
         'push.mirror-map-configured': lambda r: mirror_mapping(r, 'configured'),
         'push.mirror-map-wildcard': lambda r: mirror_mapping(r, 'wildcard'),
         'push.mirror-map-heads': lambda r: mirror_mapping(r, 'heads'),
         'push.mirror-map-negative': lambda r: mirror_mapping(r, 'negative'),
         'push.mirror-map-tags': lambda r: mirror_mapping(r, 'tags'),
         'push.mirror-map-remap': lambda r: mirror_mapping(r, 'remap'),
         'push.mirror-map-destination': lambda r: mirror_mapping(r, 'destination'),
         'push.mirror-map-fallback': lambda r: mirror_mapping(r, 'fallback'),
         'push.mirror-map-single': lambda r: mirror_mapping(r, 'single'),
         'push.mirror-map-reserve': lambda r: mirror_mapping(r, 'reserve'),
         'push.mirror-map-delete': lambda r: mirror_mapping(r, 'delete'),
         'push.mirror-map-prune': lambda r: mirror_mapping(r, 'prune'),
         'push.mirror-map-prune-fallback': lambda r: mirror_mapping(r, 'prune-fallback'),
         'push.mirror-map-prune-shadow': lambda r: mirror_mapping(r, 'prune-shadow'),
         'push.mirror-map-follow': lambda r: mirror_mapping(r, 'follow'),
         'push.mirror-map-follow-exclude': lambda r: mirror_mapping(r, 'follow-exclude'),
         'push.mirror-map-missing': lambda r: mirror_mapping(r, 'missing'),
         'push.mirror-map-dry': lambda r: mirror_mapping(r, 'dry'),
         'push.mirror-map-veto': lambda r: mirror_mapping(r, 'veto'),
         'push.mirror-map-atomic': lambda r: mirror_mapping(r, 'atomic'),
         'push.mirror-map-lease': lambda r: mirror_mapping(r, 'lease'),
         'push.mirror-conflicts': mirror_conflicts,
         'push.mirror-invalid': lambda r: mirror_invalid_options(r, 'push'),
         'send-pack.mirror-invalid': lambda r: mirror_invalid_options(r, 'send-pack'),
         'push.mirror-deletion': lambda r: mirror_deletion(r, False),
         'push.mirror-veto': lambda r: mirror_deletion(r, True),
         'push.mirror-urls': mirror_urls,
         'push.mirror-default': lambda r: mirror_force(r, 'push', 'default'),
         'push.mirror-config-force': lambda r: mirror_force(r, 'push', 'config'),
         'push.mirror-no-force': lambda r: mirror_force(r, 'push', 'plain'),
         'push.mirror-force-again': lambda r: mirror_force(r, 'push', 'force'),
         'push.mirror-cancel': lambda r: mirror_force(r, 'push', 'cancel'),
         'push.mirror-cancel-both': lambda r: mirror_force(r, 'push', 'cancel-both'),
         'push.mirror-plus': lambda r: mirror_force(r, 'push', 'plus'),
         'push.mirror-restore': lambda r: mirror_force(r, 'push', 'restore'),
         'push.mirror-lease': lambda r: mirror_force(r, 'push', 'lease'),
         'push.mirror-stale': lambda r: mirror_force(r, 'push', 'stale'),
         'push.mirror-atomic': lambda r: mirror_force(r, 'push', 'atomic'),
         'push.mirror-dry': lambda r: mirror_force(r, 'push', 'dry-run'),
         'push.mirror-prune': lambda r: mirror_force(r, 'push', 'prune'),
         'send-pack.mirror-default': lambda r: mirror_force(r, 'send-pack', 'default'),
         'send-pack.mirror-force': lambda r: mirror_force(r, 'send-pack', 'force'),
         'send-pack.mirror-cancel': lambda r: mirror_force(r, 'send-pack', 'cancel'),
         'send-pack.mirror-lease': lambda r: mirror_force(r, 'send-pack', 'lease'),
         'send-pack.mirror-stale': lambda r: mirror_force(r, 'send-pack', 'stale'),
         'send-pack.mirror-atomic': lambda r: mirror_force(r, 'send-pack', 'atomic'),
         'send-pack.mirror-dry': lambda r: mirror_force(r, 'send-pack', 'dry-run'),
         'send-pack.mirror-status': lambda r: mirror_force(r, 'send-pack', 'helper-status'),
         'push.receiver': push_receiver,
         'push.receiver-first': push_receiver_first,
         'push.receiver-empty-tail': push_receiver_empty_tail,
         'push.receiver-reset': push_receiver_reset,
         'push.receiver-invalid': push_receiver_invalid,
         'push.receiver-urls': push_receiver_urls,
         'push.receiver-preview': push_receiver_preview,
         'push.receiver-sources': push_receiver_sources,
         'push.source-failure': push_source_failure,
         'push.source-move': lambda r: push_source_snapshot(r, 'move'),
         'push.source-delete': lambda r: push_source_snapshot(r, 'delete'),
         'push.source-symbolic': lambda r: push_source_snapshot(r, 'symbolic'),
         'push.source-tag': lambda r: push_source_snapshot(r, 'tag'),
         'push.source-all': lambda r: push_source_snapshot(r, 'all'),
         'push.source-matching': lambda r: push_source_snapshot(r, 'matching'),
         'push.source-prune': lambda r: push_source_snapshot(r, 'prune'),
         'push.source-mirror': lambda r: push_source_snapshot(r, 'mirror'),
         'push.source-send': lambda r: push_source_snapshot(r, 'send'),
         'push.source-conflict': push_source_conflict,
         'push.source-head': push_source_head,
         'push.destination-claims': push_destination_claims,
         'push.destination-alias': lambda r: push_destination_alias(r, False),
         'push.destination-send-alias': lambda r: push_destination_alias(r, True),
         'push.receiver-group-invalid': push_receiver_group_invalid,
         'push.receiver-late-exit': push_receiver_late_exit,
         'push.flush-same': lambda r: flush_receiver_exit(r, 'same'),
         'push.flush-quiet': lambda r: flush_receiver_exit(r, 'quiet'),
         'push.flush-verbose': lambda r: flush_receiver_exit(r, 'verbose'),
         'push.flush-setup': lambda r: flush_receiver_exit(r, 'setup'),
         'push.flush-status': lambda r: flush_receiver_exit(r, 'status'),
         'push.flush-ssh': lambda r: flush_receiver_exit(r, 'ssh'),
         'push.flush-ssh-status': lambda r: flush_receiver_exit(r, 'ssh-status'),
         'push.flush-dry': lambda r: flush_receiver_exit(r, 'dry'),
         'push.flush-dry-status': lambda r: flush_receiver_exit(r, 'dry-status'),
         'push.flush-only': lambda r: flush_receiver_exit(r, 'only'),
         'push.flush-unmatched': lambda r: flush_receiver_exit(r, 'unmatched'),
         'push.flush-veto': lambda r: flush_receiver_exit(r, 'veto'),
         'send-pack.flush-exit': lambda r: flush_receiver_exit(r, 'plumbing'),
         'push.receiver-group': push_receiver_group,
         'push.receiver-group-failure': push_receiver_group_failure,
         'push.receiver-group-override': push_receiver_group_override,
         'push.send-options': send_options,
         'push.send-literal': send_literal,
         'push.send-literal-alias': send_literal_alias,
         'push.send-remote': send_remote,
         'push.send-remote-urls': send_remote_urls,
         'push.send-remote-partial': send_remote_partial,
         'push.send-invalid-options': send_invalid_options,
         'push.send-stdin-lines': send_stdin_lines,
         'send-pack.reset-exec': lambda r: send_receiver_reset(r, 'exec'),
         'send-pack.reset-receive': lambda r: send_receiver_reset(r, 'receive'),
         'send-pack.reset-alias': lambda r: send_receiver_reset(r, 'alias'),
         'send-pack.reset-short': lambda r: send_receiver_reset(r, 'short'),
         'send-pack.reset-repeated': lambda r: send_receiver_reset(r, 'repeated'),
         'send-pack.reset-stateless': lambda r: send_receiver_reset(r, 'stateless'),
         'send-pack.reset-lease': lambda r: send_receiver_reset(r, 'lease'),
         'send-pack.reset-late': lambda r: send_receiver_reset(r, 'late'),
         'send-pack.reset-stdin': lambda r: send_receiver_reset(r, 'stdin'),
         'send-pack.reset-literal': lambda r: send_receiver_reset(r, 'literal'),
         'send-pack.reset-end': lambda r: send_receiver_reset(r, 'end'),
         'send-pack.reset-value': lambda r: send_receiver_reset(r, 'value'),
         'send-pack.reset-completion-value': lambda r: send_receiver_reset(r, 'completion-value'),
         'send-pack.reset-status-late': lambda r: send_replaced_status(r, 'late'),
         'send-pack.reset-status-veto': lambda r: send_replaced_status(r, 'veto'),
         'send-pack.reset-status-dry': lambda r: send_replaced_status(r, 'dry'),
         'send-pack.reset-status-stale': lambda r: send_replaced_status(r, 'stale'),
         'send-pack.reset-missing': lambda r: send_receiver_errors(r, 'missing'),
         'send-pack.reset-bad': lambda r: send_receiver_errors(r, 'bad'),
         'send-pack.reset-ambiguous': lambda r: send_receiver_errors(r, 'ambiguous'),
         'send-pack.reset-strict': lambda r: send_receiver_errors(r, 'strict'),
         'send-pack.reset-completion': lambda r: send_receiver_errors(r, 'completion'),
         'send-pack.record-blank': lambda r: send_stdin_record(r, 'blank'),
         'send-pack.record-crlf': lambda r: send_stdin_record(r, 'crlf'),
         'send-pack.record-bare-cr': lambda r: send_stdin_record(r, 'bare-cr'),
         'send-pack.record-double-cr': lambda r: send_stdin_record(r, 'double-cr'),
         'send-pack.record-wildcard': lambda r: send_stdin_record(r, 'wildcard'),
         'send-pack.record-negative': lambda r: send_stdin_record(r, 'negative'),
         'send-pack.record-bad-first': lambda r: send_stdin_record(r, 'bad-first'),
         'send-pack.record-all': lambda r: send_stdin_record(r, 'all'),
         'send-pack.record-mirror': lambda r: send_stdin_record(r, 'mirror'),
         'send-pack.record-remote': lambda r: send_stdin_record(r, 'remote'),
         'send-pack.record-argv': lambda r: send_stdin_record(r, 'argv'),
         'send-pack.record-argv-first': lambda r: send_stdin_record(r, 'argv-first'),
         'send-pack.record-disabled': lambda r: send_stdin_record(r, 'disabled'),
         'send-pack.record-reenabled': lambda r: send_stdin_record(r, 'reenabled'),
         'send-pack.record-final': lambda r: send_stdin_record(r, 'final'),
         'push.send-remote-literal': send_remote_literal,
         'push.invalid-server-config': push_invalid_server_config,
         'push.reset-selections': push_reset_selections,
         'push.repo-option': push_repo_option,
         'push.option-reset': push_option_reset,
         'push.invalid-refspecs': push_invalid_refspecs,
         'push.invalid-deletions': push_invalid_deletions,
         'push.literal-delete': push_literal_delete,
         'push.tag-patterns': push_tag_patterns,
         'push.tag-receiver': push_tag_receiver,
         'push.single-dash-force': lambda r: push_single_dash(r, '-force'),
         'push.single-dash-for': lambda r: push_single_dash(r, '-for'),
         'push.single-dash-forc': lambda r: push_single_dash(r, '-forc'),
         'push.single-dash-lease': lambda r: push_single_dash(r, '-force-with-lease'),
         'push.single-dash-includes': lambda r: push_single_dash(r, '-force-if-includes'),
         'push.single-dash-follow': lambda r: push_single_dash(r, '-follow-tags'),
         'push.single-dash-prefix': lambda r: push_single_dash(r, '-fol'),
         'push.single-dash-early': lambda r: push_single_dash(r, '-force', early=True),
         'push.single-dash-negative': lambda r: push_single_dash(r, '-no-verify'),
         'push.single-dash-unknown': lambda r: push_single_dash(r, '-no-other'),
         'push.single-dash-quiet': lambda r: push_single_dash(r, '-quiet'),
         'push.single-dash-delete': lambda r: push_single_dash(r, '-delete'),
         'send-pack.single-dash-force': lambda r: push_single_dash(r, '-force', 'send-pack'),
         'send-pack.single-dash-remote': lambda r: push_single_dash(r, '-remote', 'send-pack'),
         'send-pack.single-dash-stateless': lambda r: push_single_dash(r, '-stateless-rpc', 'send-pack'),
         'send-pack.single-dash-helper': lambda r: push_single_dash(r, '-helper-status', 'send-pack'),
         'push.typo-literal-dash': lambda r: push_typo_literals(r, 'dash'),
         'push.typo-literal-end': lambda r: push_typo_literals(r, 'end'),
         'push.typo-literal-next': lambda r: push_typo_literals(r, 'next'),
         'push.typo-literal-long': lambda r: push_typo_literals(r, 'long'),
         'push.typo-literal-tail': lambda r: push_typo_literals(r, 'tail'),
         'push.typo-literal-attached': lambda r: push_typo_literals(r, 'attached'),
         'push.typo-literal-short': lambda r: push_typo_literals(r, 'short'),
         'push.typo-literal-help': lambda r: push_typo_literals(r, 'help'),
         'push.typo-literal-other': lambda r: push_typo_literals(r, 'other'),
         'push.option-help-completion': lambda r: push_option_help(r, 'completion'),
         'push.option-help-single': lambda r: push_option_help(r, 'single'),
         'push.option-help-cluster': lambda r: push_option_help(r, 'cluster'),
         'push.option-help-late': lambda r: push_option_help(r, 'late'),
         'push.option-help-errors': lambda r: push_option_help(r, 'errors'),
         'push.short-flags': push_short_flags,
         'push.lease-reset-invalid': lambda r: push_lease_reset_invalid(r, False),
         'push.lease-reset-send': lambda r: push_lease_reset_invalid(r, True),
         'push.lease-urls': push_lease_urls,
         'push.lease-source-force': lambda r: custom_lease_source(r, 'force'),
         'push.lease-source-plus': lambda r: custom_lease_source(r, 'plus'),
         'push.lease-source-exact': lambda r: custom_lease_source(r, 'exact'),
         'push.lease-source-restored': lambda r: custom_lease_source(r, 'restored'),
         'push.lease-source-packed': lambda r: custom_lease_source(r, 'packed'),
         'push.lease-source-excluded': lambda r: custom_lease_source(r, 'excluded'),
         'push.lease-source-pattern': lambda r: custom_lease_source(r, 'pattern'),
         'push.lease-source-prune': lambda r: custom_lease_source(r, 'prune'),
         'push.lease-source-matching': lambda r: custom_lease_source(r, 'matching'),
         'push.lease-source-delete': lambda r: custom_lease_source(r, 'delete'),
         'push.lease-source-revision': lambda r: custom_lease_source(r, 'revision'),
         'push.lease-source-head': lambda r: custom_lease_source(r, 'head'),
         'push.lease-source-tag': lambda r: custom_lease_source(r, 'tag'),
         'push.lease-source-dry': lambda r: custom_lease_source(r, 'dry'),
         'hook.group-warning-pair': lambda r: hook_group_warnings(r, 'pair'),
         'hook.group-warning-single': lambda r: hook_group_warnings(r, 'single'),
         'hook.group-warning-repeat': lambda r: hook_group_warnings(r, 'repeat'),
         'hook.group-warning-nested': lambda r: hook_group_warnings(r, 'nested'),
         'hook.group-warning-urls': lambda r: hook_group_warnings(r, 'urls'),
         'hook.group-warning-mixed': lambda r: hook_group_warnings(r, 'mixed'),
         'hook.group-warning-multi': lambda r: hook_group_warnings(r, 'multi'),
         'hook.group-warning-duplicate': lambda r: hook_group_warnings(r, 'duplicate'),
         'hook.group-warning-disabled': lambda r: hook_group_warnings(r, 'disabled'),
         'hook.group-warning-quiet': lambda r: hook_group_warnings(r, 'quiet'),
         'hook.group-warning-dry': lambda r: hook_group_warnings(r, 'dry'),
         'hook.group-warning-unverified': lambda r: hook_group_warnings(r, 'unverified'),
         'hook.group-warning-no-track': lambda r: hook_group_warnings(r, 'no-track'),
         'hook.group-warning-ignored': lambda r: hook_group_warnings(r, 'ignored'),
         'hook.group-warning-ref': lambda r: hook_group_warnings(r, 'ref'),
         'hook.group-warning-both': lambda r: hook_group_warnings(r, 'both'),
         'hook.group-warning-advice': lambda r: hook_group_warnings(r, 'advice'),
         'hook.group-warning-change': lambda r: hook_group_warnings(r, 'change'),
         'hook.group-warning-remove': lambda r: hook_group_warnings(r, 'remove'),
         'hook.group-warning-veto': lambda r: hook_group_warnings(r, 'veto'),
         'hook.group-warning-early': lambda r: hook_group_warnings(r, 'early'),
         'hook.group-warning-late': lambda r: hook_group_warnings(r, 'late'),
         'hook.warning-repeat': lambda r: hook_warning_phases(r, 'repeat'),
         'hook.warning-shadow': lambda r: hook_warning_phases(r, 'shadow'),
         'hook.warning-parallel': lambda r: hook_warning_phases(r, 'parallel'),
         'hook.warning-event': lambda r: hook_warning_phases(r, 'event'),
         'hook.warning-ambiguous': lambda r: hook_warning_phases(r, 'ambiguous'),
         'hook.warning-disabled': lambda r: hook_warning_phases(r, 'disabled'),
         'hook.warning-friendly': lambda r: hook_warning_phases(r, 'friendly'),
         'hook.warning-multiple': lambda r: hook_warning_phases(r, 'multiple'),
         'hook.warning-atomic': lambda r: hook_warning_phases(r, 'atomic'),
         'hook.warning-unverified': lambda r: hook_warning_phases(r, 'unverified'),
         'hook.warning-send': lambda r: hook_warning_phases(r, 'send'),
         'hook.warning-advice': lambda r: hook_warning_phases(r, 'advice'),
         'hook.warning-change': lambda r: hook_warning_phases(r, 'change'),
         'hook.warning-remove': lambda r: hook_warning_phases(r, 'remove'),
         'hook.warning-abort': lambda r: hook_warning_phases(r, 'abort'),
         'hook.warning-commit': lambda r: hook_warning_phases(r, 'commit'),
         'push.tracking-hook-dry': lambda r: tracking_hook_config(r, 'dry'),
         'push.tracking-hook-only': lambda r: tracking_hook_config(r, 'only'),
         'push.tracking-hook-stale': lambda r: tracking_hook_config(r, 'stale'),
         'push.tracking-hook-no-fetch': lambda r: tracking_hook_config(r, 'no-fetch'),
         'push.tracking-hook-unmapped': lambda r: tracking_hook_config(r, 'unmapped'),
         'push.tracking-hook-other-map': lambda r: tracking_hook_config(r, 'other-map'),
         'push.tracking-hook-disabled': lambda r: tracking_hook_config(r, 'disabled'),
         'push.tracking-hook-reset': lambda r: tracking_hook_config(r, 'reset'),
         'push.tracking-hook-reference': lambda r: tracking_hook_config(r, 'reference'),
         'push.tracking-hook-command': lambda r: tracking_hook_config(r, 'command'),
         'push.tracking-hook-warning': lambda r: tracking_hook_config(r, 'warning'),
         'push.tracking-hook-jobs': lambda r: tracking_hook_config(r, 'jobs'),
         'push.tracking-hook-friendly': lambda r: tracking_hook_config(r, 'friendly'),
         'send-pack.tracking-hook-dry': lambda r: tracking_hook_config(r, 'send-dry'),
         'send-pack.tracking-hook-stale': lambda r: tracking_hook_config(r, 'send-stale'),
         'send-pack.tracking-hook-untracked': lambda r: tracking_hook_config(r, 'send-untracked'),
         'send-pack.tracking-hook-unmapped': lambda r: tracking_hook_config(r, 'send-unmapped'),
         'send-pack.tracking-hook-reset': lambda r: tracking_hook_config(r, 'send-reset'),
         'send-pack.tracking-hook-reference': lambda r: tracking_hook_config(r, 'send-reference'),
         'push.lease-series-unrelated': lambda r: lease_series(r, 'unrelated'),
         'push.lease-series-restored': lambda r: lease_series(r, 'restored'),
         'push.lease-series-packed': lambda r: lease_series(r, 'packed'),
         'push.lease-series-stale': lambda r: lease_series(r, 'stale'),
         'push.lease-series-stale-mixed': lambda r: lease_series(r, 'stale-mixed'),
         'push.lease-series-stale-delete': lambda r: lease_series(r, 'stale-delete'),
         'push.lease-series-revoke': lambda r: lease_series(r, 'revoke'),
         'push.lease-series-explicit': lambda r: lease_series(r, 'explicit'),
         'push.lease-series-force': lambda r: lease_series(r, 'force'),
         'push.lease-series-plus': lambda r: lease_series(r, 'plus'),
         'push.lease-series-dry': lambda r: lease_series(r, 'dry'),
         'push.lease-series-custom': lambda r: lease_series(r, 'custom'),
         'push.lease-series-custom-stale': lambda r: lease_series(r, 'custom-stale'),
         'push.lease-series-custom-revoke': lambda r: lease_series(r, 'custom-revoke'),
         'push.lease-series-urls': lambda r: lease_series(r, 'urls'),
         'push.lease-series-urls-atomic': lambda r: lease_series(r, 'urls-atomic'),
         'push.lease-series-urls-dry': lambda r: lease_series(r, 'urls-dry'),
         'push.lease-series-urls-delivered': lambda r: lease_series(r, 'urls-delivered'),
         'push.negative-named': lambda r: push_negative_width(r, 'named'),
         'push.negative-alias': lambda r: push_negative_width(r, 'alias'),
         'push.negative-send': lambda r: push_negative_width(r, 'send'),
         'push.negative-stdin': lambda r: push_negative_width(r, 'stdin'),
         'push.lease-order': push_lease_order,
         'push.lease-alias': lambda r: push_lease_alias(r, False),
         'push.lease-send-alias': lambda r: push_lease_alias(r, True),
         'push.lease-precedence': push_lease_precedence,
         'push.lease-hook-unrelated': lambda r: push_lease_hook(r, 'unrelated'),
         'push.lease-hook-restored': lambda r: push_lease_hook(r, 'restored'),
         'push.lease-hook-packed': lambda r: push_lease_hook(r, 'packed'),
         'push.lease-hook-rejected': lambda r: push_lease_hook(r, 'rejected'),
         'push.lease-hook-atomic': lambda r: push_lease_hook(r, 'atomic'),
         'push.lease-hook-veto': lambda r: push_lease_hook(r, 'veto'),
         'push.lease-hook-dry': lambda r: push_lease_hook(r, 'dry'),
         'push.lease-hook-excluded': lambda r: push_lease_hook(r, 'excluded'),
         'push.lease-batch': lambda r: push_lease_batch(r, False),
         'push.lease-batch-send': lambda r: push_lease_batch(r, True),
         'push.includes-missing': push_includes_missing,
         'push.includes-delete': push_includes_delete,
         'push.includes-policy': push_includes_policy,
         'push.includes-window': push_includes_window,
         'push.includes-discovery-force': lambda r: push_includes_discovery(r, 'force'),
         'push.includes-discovery-plus': lambda r: push_includes_discovery(r, 'plus'),
         'push.includes-discovery-exact': lambda r: push_includes_discovery(r, 'exact'),
         'push.includes-discovery-disabled': lambda r: push_includes_discovery(r, 'disabled'),
         'push.includes-discovery-other': lambda r: push_includes_discovery(r, 'other'),
         'push.includes-discovery-missing': lambda r: push_includes_discovery(r, 'missing'),
         'push.includes-discovery-stale': lambda r: push_includes_discovery(r, 'stale'),
         'push.includes-discovery-current': lambda r: push_includes_discovery(r, 'current'),
         'push.includes-discovery-restored': lambda r: push_includes_discovery(r, 'restored'),
         'push.includes-discovery-packed': lambda r: push_includes_discovery(r, 'packed'),
         'push.includes-discovery-all': lambda r: push_includes_discovery(r, 'all'),
         'push.includes-discovery-full': lambda r: push_includes_discovery(r, 'full'),
         'push.includes-discovery-heads': lambda r: push_includes_discovery(r, 'heads'),
         'push.includes-discovery-remap': lambda r: push_includes_discovery(r, 'remap'),
         'push.includes-discovery-delete': lambda r: push_includes_discovery(r, 'delete'),
         'push.includes-discovery-dry': lambda r: push_includes_discovery(r, 'dry'),
         'push.includes-refresh-exact': lambda r: push_includes_refresh(r, 'exact'),
         'push.includes-refresh-force': lambda r: push_includes_refresh(r, 'force'),
         'push.includes-refresh-plus': lambda r: push_includes_refresh(r, 'plus'),
         'push.includes-refresh-disabled': lambda r: push_includes_refresh(r, 'disabled'),
         'push.includes-refresh-no-lease': lambda r: push_includes_refresh(r, 'no-lease'),
         'push.includes-refresh-dry': lambda r: push_includes_refresh(r, 'dry'),
         'push.includes-refresh-veto': lambda r: push_includes_refresh(r, 'veto'),
         'push.includes-refresh-current': lambda r: push_includes_refresh(r, 'current'),
         'push.includes-refresh-restored': lambda r: push_includes_refresh(r, 'restored'),
         'push.includes-refresh-ancestor': lambda r: push_includes_refresh(r, 'ancestor'),
         'push.includes-refresh-delete': lambda r: push_includes_refresh(r, 'delete'),
         'push.includes-refresh-old-entry': lambda r: push_includes_refresh(r, 'old-entry'),
         'push.includes-refresh-unrelated': lambda r: push_includes_refresh(r, 'unrelated'),
         'push.group-includes-rewind': lambda r: group_includes(r, 'rewind'),
         'push.group-includes-advance': lambda r: group_includes(r, 'advance'),
         'push.group-includes-delete': lambda r: group_includes(r, 'delete'),
         'push.group-includes-dry': lambda r: group_includes(r, 'dry'),
         'push.group-includes-mixed': lambda r: group_includes(r, 'mixed'),
         'push.group-includes-integrated': lambda r: group_includes(r, 'integrated'),
         'push.group-includes-integrated-delete': lambda r: group_includes(r, 'integrated-delete'),
         'push.group-includes-command': lambda r: group_includes(r, 'command'),
         'push.group-includes-off': lambda r: group_includes(r, 'off'),
         'push.group-includes-positive': lambda r: group_includes(r, 'positive'),
         'push.group-includes-reset': lambda r: group_includes(r, 'reset'),
         'push.group-includes-exact': lambda r: group_includes(r, 'exact'),
         'push.group-includes-nested': lambda r: group_includes(r, 'nested'),
         'push.group-includes-one': lambda r: group_includes(r, 'one'),
         'push.group-includes-single': lambda r: group_includes(r, 'single'),
         'push.group-sign-required': lambda r: group_sign_policy(r, 'required'),
         'push.group-sign-optional': lambda r: group_sign_policy(r, 'optional'),
         'push.group-sign-command': lambda r: group_sign_policy(r, 'command'),
         'push.group-sign-negative': lambda r: group_sign_policy(r, 'negative'),
         'push.group-sign-reset': lambda r: group_sign_policy(r, 'reset'),
         'push.group-sign-positive': lambda r: group_sign_policy(r, 'positive'),
         'push.group-sign-veto': lambda r: group_sign_policy(r, 'veto'),
         'push.group-sign-dry': lambda r: group_sign_policy(r, 'dry'),
         'push.group-sign-custom-dry': lambda r: group_sign_policy(r, 'custom-dry'),
         'push.group-sign-only': lambda r: group_sign_policy(r, 'only'),
         'push.group-sign-off': lambda r: group_sign_policy(r, 'off'),
         'push.group-sign-nested': lambda r: group_sign_policy(r, 'nested'),
         'push.group-sign-one': lambda r: group_sign_policy(r, 'one'),
         'push.group-sign-single': lambda r: group_sign_policy(r, 'single'),
         'push.includes-partial': lambda r: push_includes_partial(r, False),
         'push.includes-atomic': lambda r: push_includes_partial(r, True),
         'push.includes-tag': lambda r: push_includes_object(r, True),
         'push.tag-advance': push_tag_advance,
         'push.includes-blob': lambda r: push_includes_object(r, False),
         'push.includes-diag-tree': lambda r: push_includes_diagnostics(r, 'tree'),
         'push.includes-diag-tag-blob': lambda r: push_includes_diagnostics(r, 'tag-blob'),
         'push.includes-diag-tag-tree': lambda r: push_includes_diagnostics(r, 'tag-tree'),
         'push.includes-diag-no-log': lambda r: push_includes_diagnostics(r, 'no-log'),
         'push.includes-diag-stale': lambda r: push_includes_diagnostics(r, 'stale'),
         'push.includes-diag-missing': lambda r: push_includes_diagnostics(r, 'missing'),
         'push.includes-diag-current': lambda r: push_includes_diagnostics(r, 'current'),
         'push.includes-diag-force': lambda r: push_includes_diagnostics(r, 'force'),
         'push.includes-diag-plus': lambda r: push_includes_diagnostics(r, 'plus'),
         'push.includes-diag-exact': lambda r: push_includes_diagnostics(r, 'exact'),
         'push.includes-diag-disabled': lambda r: push_includes_diagnostics(r, 'disabled'),
         'push.includes-diag-unselected': lambda r: push_includes_diagnostics(r, 'unselected'),
         'push.includes-diag-excluded': lambda r: push_includes_diagnostics(r, 'excluded'),
         'push.includes-diag-other-lease': lambda r: push_includes_diagnostics(r, 'other-lease'),
         'push.includes-diag-multi': lambda r: push_includes_diagnostics(r, 'multi'),
         'push.includes-diag-group': lambda r: push_includes_diagnostics(r, 'group'),
         'push.includes-diag-urls': lambda r: push_includes_diagnostics(r, 'urls'),
         'push.includes-diag-dry': lambda r: push_includes_diagnostics(r, 'dry'),
         'push.includes-diag-quiet': lambda r: push_includes_diagnostics(r, 'quiet'),
         'push.includes-diag-veto': lambda r: push_includes_diagnostics(r, 'veto'),
         'push.includes-diag-local-two': lambda r: push_includes_diagnostics(r, 'local-two'),
         'push.includes-diag-local-tag': lambda r: push_includes_diagnostics(r, 'local-tag'),
         'push.includes-diag-local-cutoff': lambda r: push_includes_diagnostics(r, 'local-cutoff'),
         'push.includes-diag-local-direct': lambda r: push_includes_diagnostics(r, 'local-direct'),
         'push.includes-diag-local-ancestor': lambda r: push_includes_diagnostics(r, 'local-ancestor'),
         'push.includes-diag-local-peeled': lambda r: push_includes_diagnostics(r, 'local-peeled'),
         'push.includes-diag-local-delete': lambda r: push_includes_diagnostics(r, 'local-delete'),
         'push.includes-diag-local-mixed': lambda r: push_includes_diagnostics(r, 'local-mixed'),
         'push.includes-diag-local-expired': lambda r: push_includes_diagnostics(r, 'local-expired'),
         'push.long-values': push_long_values,
         'push.long-verify': push_long_verify,
         'push.long-ambiguous': lambda r: push_long_ambiguous(r, False),
         'push.long-send-ambiguous': lambda r: push_long_ambiguous(r, True),
         'push.long-strict': push_long_strict,
         'push.long-literal': push_long_literal,
         'push.long-send': send_long_remote,
         'push.cluster-value': push_cluster_value,
         'push.dash-operand': push_dash_operand,
         'push.send-short-flags': send_short_flags,
         'push.verbosity-reset': push_verbosity_reset,
         'transfer.usage': transfer_usage,
         'pull.apply-forward': pull_apply_forward,
         'pull.apply-replay': pull_apply_replay,
         'pull.apply-upstream': lambda r: pull_apply_replay(r, upstream=True),
         'pull.apply-autostash': lambda r: pull_apply_replay(r, True),
         'push.snapshot': push_snapshot,
         'merge.hook-action': merge_hook_action,
         'transfer.ignored-hook': ignored_hook,
         'hook.registration-first': lambda r: hook_registration(r, 'a', 'dbca', 'abcd'),
         'hook.registration-middle': lambda r: hook_registration(r, 'b', 'adcb', 'abcd'),
         'hook.registration-reset': lambda r: hook_registration(r, 'A', 'dbc', 'dbc'),
         'hook.registration-multi': lambda r: hook_registration(r, 'aB', 'dac', 'adc'),
         'hook.registration-restore': lambda r: hook_registration(r, 'ABba', 'dcba', 'dc'),
         'hook.registration-repeat': lambda r: hook_registration(r, 'babaca', 'bdca', 'abcd'),
         'hook.overlap-same': lambda r: hook_name_overlap(r, 'same'),
         'hook.overlap-other': lambda r: hook_name_overlap(r, 'other'),
         'hook.overlap-command': lambda r: hook_name_overlap(r, 'command'),
         'hook.overlap-reset': lambda r: hook_name_overlap(r, 'reset'),
         'hook.overlap-parallel': lambda r: hook_name_overlap(r, 'parallel'),
         'hook.custom-dot': lambda r: hook_custom_component(r, 'lint.check'),
         'hook.custom-colon': lambda r: hook_custom_component(r, 'ci:lint'),
         'hook.custom-plus': lambda r: hook_custom_component(r, 'check+format'),
         'hook.custom-at': lambda r: hook_custom_component(r, 'test@release'),
         'hook.custom-letter': lambda r: hook_custom_component(r, 'stage-\u03b2'),
         'hook.custom-number': lambda r: hook_custom_component(r, 'stage-\u2161'),
         'hook.custom-reassign': lambda r: hook_custom_bindings(r, 'ci:check', 'reassign'),
         'hook.custom-reset': lambda r: hook_custom_bindings(r, 'check+format', 'reset'),
         'hook.custom-disabled': lambda r: hook_custom_bindings(r, 'test@release', 'disabled'),
         'hook.custom-input': lambda r: hook_custom_input(r, '-stage+dev', False),
         'hook.custom-parallel': lambda r: hook_custom_input(r, 'stage-\u03b2', True),
         'hook.custom-missing': hook_custom_missing,
         'hook.custom-veto': lambda r: hook_custom_veto(r, False),
         'hook.custom-parallel-veto': lambda r: hook_custom_veto(r, True),
         'hook.custom-global': hook_custom_global,
         'hook.unknown-bytes': hook_unknown_bytes,
         'hook.custom-underscore': lambda r: hook_custom_component(r, 'lint_check'),
         'hook.membership-add': lambda r: hook_membership(r, 'run', 'add'),
         'hook.membership-enable': lambda r: hook_membership(r, 'run', 'enable'),
         'hook.membership-remove': lambda r: hook_membership(r, 'run', 'remove'),
         'hook.membership-revoke': lambda r: hook_membership(r, 'run', 'revoke'),
         'hook.membership-veto': lambda r: hook_membership(r, 'run', 'veto-remove'),
         'hook.membership-path': lambda r: hook_membership(r, 'run', 'path'),
         'hook.membership-push-add': lambda r: hook_membership(r, 'push', 'add'),
         'hook.membership-push-remove': lambda r: hook_membership(r, 'push', 'remove'),
         'hook.membership-ref-add': lambda r: hook_membership(r, 'ref', 'add'),
         'hook.membership-ref-remove': lambda r: hook_membership(r, 'ref', 'remove'),
         'hook.membership-commit-add': lambda r: hook_membership(r, 'commit', 'add'),
         'hook.membership-commit-remove': lambda r: hook_membership(r, 'commit', 'remove'),
         'hook.membership-commit-launch': lambda r: hook_commit_launch(r, 0),
         'hook.membership-commit-veto': lambda r: hook_commit_launch(r, 4),
         'hook.value-push-jobs': lambda r: hook_value_push(r, 'hook.pre-push.jobs'),
         'hook.value-push-unknown': lambda r: hook_value_push(r, 'hook.other.unknown'),
         'hook.value-jobs': lambda r: hook_value(r, 'hook.pre-push.jobs', 'cli'),
         'hook.value-global': lambda r: hook_value(r, 'hook.jobs', 'cli'),
         'hook.value-command': lambda r: hook_value(r, 'hook.test.command', 'include'),
         'hook.value-event': lambda r: hook_value(r, 'hook.test.event', 'include'),
         'hook.value-hidden': lambda r: hook_value(r, 'hook.test.jobs', 'override'),
         'hook.value-unknown': lambda r: hook_value(r, 'hook.test.unknown', 'cli'),
         'hook.value-enabled': lambda r: hook_value(r, 'hook.test.enabled', 'cli'),
         'hook.value-parallel': lambda r: hook_value(r, 'hook.test.parallel', 'cli'),
         'hook.push-order': lambda r: hook_push_order(r, False),
         'hook.push-order-veto': lambda r: hook_push_order(r, True),
         'hook.parallel': hook_parallel,
         'hook.config-jobs': hook_config_jobs,
         'hook.job-options': hook_job_options,
         'hook.input-path-component': lambda r: hook_input_path(r, 'component'),
         'hook.input-path-outside': lambda r: hook_input_path(r, 'outside'),
         'hook.input-path-outside-loop': lambda r: hook_input_path(r, 'outside-loop'),
         'hook.input-path-loop': lambda r: hook_input_path(r, 'loop'),
         'hook.input-path-parallel': lambda r: hook_input_path(r, 'parallel'),
         'hook.input-path-parallel-loop': lambda r: hook_input_path(r, 'parallel-loop'),
         'hook.input-path-traditional': lambda r: hook_input_path(r, 'traditional'),
         'hook.input-path-relative': lambda r: hook_input_path(r, 'relative'),
         'hook.input-path-slash': lambda r: hook_input_path(r, 'slash'),
         'hook.input-path-long': lambda r: hook_input_path(r, 'long'),
         'hook.input-path-quoted': lambda r: hook_input_path(r, 'quoted'),
         'hook.input-path-separate': lambda r: hook_input_path(r, 'separate'),
         'hook.input-path-nested': lambda r: hook_input_path(r, 'nested'),
         'hook.input-path-reopen': lambda r: hook_input_path(r, 'reopen'),
         'hook.input-path-missing': lambda r: hook_input_path(r, 'missing'),
         'hook.input-path-ignore': lambda r: hook_input_path(r, 'ignore'),
         'hook.input-path-disabled': lambda r: hook_input_path(r, 'disabled'),
         'hook.input-path-reset': lambda r: hook_input_path(r, 'reset'),
         'hook.input-path-replace': lambda r: hook_input_path(r, 'replace'),
         'hook.ignored-path-dot': lambda r: hook_ignored_path(r, 'dot'),
         'hook.ignored-path-slashes': lambda r: hook_ignored_path(r, 'slashes'),
         'hook.ignored-path-trailing': lambda r: hook_ignored_path(r, 'trailing'),
         'hook.ignored-path-newline': lambda r: hook_ignored_path(r, 'newline'),
         'hook.ignored-path-blank': lambda r: hook_ignored_path(r, 'blank'),
         'hook.ignored-path-quiet': lambda r: hook_ignored_path(r, 'quiet'),
         'hook.ignored-path-off': lambda r: hook_ignored_path(r, 'off'),
         'hook.ignored-path-enabled': lambda r: hook_ignored_path(r, 'enabled'),
         'hook.ignored-path-run-disabled': lambda r: hook_ignored_path(r, 'run-disabled'),
         'hook.ignored-path-invalid': lambda r: hook_ignored_path(r, 'invalid'),
         'hook.ignored-path-absent': lambda r: hook_ignored_path(r, 'absent'),
         'hook.reopen-delete': lambda r: hook_reopen_input(r, False),
         'hook.reopen-replace': lambda r: hook_reopen_input(r, True),
         'hook.empty-input-not-found': lambda r: hook_empty_input(r, 'not-found'),
         'hook.empty-input-outside-not-found': lambda r: hook_empty_input(r, 'outside-not-found'),
         'hook.empty-input-config': lambda r: hook_empty_input(r, 'config'),
         'hook.empty-input-traditional': lambda r: hook_empty_input(r, 'traditional'),
         'hook.empty-input-separate': lambda r: hook_empty_input(r, 'separate'),
         'hook.empty-input-abbreviated': lambda r: hook_empty_input(r, 'abbreviated'),
         'hook.empty-input-nested': lambda r: hook_empty_input(r, 'nested'),
         'hook.empty-input-parallel': lambda r: hook_empty_input(r, 'parallel'),
         'hook.empty-input-disabled': lambda r: hook_empty_input(r, 'disabled'),
         'hook.empty-input-event-disabled': lambda r: hook_empty_input(r, 'event-disabled'),
         'hook.empty-input-missing': lambda r: hook_empty_input(r, 'missing'),
         'hook.empty-input-ignore': lambda r: hook_empty_input(r, 'ignore'),
         'hook.empty-input-reset': lambda r: hook_empty_input(r, 'reset'),
         'hook.empty-input-replace': lambda r: hook_empty_input(r, 'replace'),
         'hook.empty-input-last': lambda r: hook_empty_input(r, 'last-empty'),
         'hook.empty-input-outside': lambda r: hook_empty_input(r, 'outside'),
         'hook.empty-input-outside-parallel': lambda r: hook_empty_input(r, 'outside-parallel'),
         'hook.empty-input-outside-missing': lambda r: hook_empty_input(r, 'outside-missing'),
         'hook.empty-input-outside-reset': lambda r: hook_empty_input(r, 'outside-reset'),
         'hook.empty-input-outside-replace': lambda r: hook_empty_input(r, 'outside-replace'),
         'hook.number-global': lambda r: hook_standalone_jobs(r, ['hook.jobs=9223372036854775808']),
         'hook.number-event': lambda r: hook_standalone_jobs(r, ['hook.pre-push.jobs=-9223372036854775809']),
         'hook.number-scaled': lambda r: hook_standalone_jobs(r, ['hook.jobs=9007199254740992k']),
         'hook.number-shadow': lambda r: hook_standalone_jobs(r, ['hook.jobs=9223372036854775808', 'hook.jobs=1'], runs=True),
         'hook.number-override': lambda r: hook_standalone_jobs(r, ['hook.jobs=9223372036854775808'], ['-j1'], runs=True),
         'hook.number-reset': lambda r: hook_standalone_jobs(r, ['hook.jobs=9223372036854775808'], ['-j1', '--no-jobs']),
         'hook.number-short': lambda r: hook_standalone_jobs(r, [], ['-j9223372036854775808']),
         'hook.number-separate': lambda r: hook_standalone_jobs(r, [], ['-j', '-9223372036854775809']),
         'hook.number-long': lambda r: hook_standalone_jobs(r, [], ['--jobs=0x10000000000000000']),
         'hook.number-early': lambda r: hook_standalone_jobs(r, [], ['--jobs=9223372036854775808', '-j1']),
         'hook.number-suffix': lambda r: hook_standalone_jobs(r, [], ['--jo=9223372036854775808x']),
         'hook.number-invalid': lambda r: hook_standalone_jobs(r, [], ['--jo=9223372036854775807x']),
         'hook.number-min': lambda r: hook_standalone_jobs(r, [], ['-j-2g']),
         'hook.standalone-invalid': lambda r: hook_standalone_jobs(r, ['hook.jobs=bad']),
         'hook.standalone-invalid-event': lambda r: hook_standalone_jobs(r, ['hook.pre-push.jobs=bad']),
         'hook.standalone-empty': lambda r: hook_standalone_jobs(r, ['hook.jobs=']),
         'hook.standalone-bare': lambda r: hook_standalone_jobs(r, ['hook.jobs']),
         'hook.standalone-range': lambda r: hook_standalone_jobs(r, ['hook.jobs=2g']),
         'hook.standalone-file': lambda r: hook_standalone_jobs(r, [], mode='file'),
         'hook.standalone-shadow': lambda r: hook_standalone_jobs(r, ['hook.jobs=bad', 'hook.jobs=1'], runs=True),
         'hook.standalone-last': lambda r: hook_standalone_jobs(r, ['hook.jobs=2', 'hook.jobs=bad']),
         'hook.standalone-global-first': lambda r: hook_standalone_jobs(r, ['hook.pre-push.jobs=1', 'hook.jobs=bad']),
         'hook.standalone-unrelated': lambda r: hook_standalone_jobs(r, ['hook.other.jobs=bad'], runs=True),
         'hook.standalone-disabled': lambda r: hook_standalone_jobs(r, ['hook.jobs=bad', 'hook.record.enabled=false']),
         'hook.standalone-absent': lambda r: hook_standalone_jobs(r, ['hook.jobs=bad'], mode='missing'),
         'hook.standalone-ignore': lambda r: hook_standalone_jobs(r, ['hook.jobs=bad'], ['--ignore-missing'], mode='missing'),
         'hook.standalone-explicit': lambda r: hook_standalone_jobs(r, ['hook.jobs=bad'], ['-j1'], runs=True),
         'hook.standalone-parallel': lambda r: hook_standalone_jobs(r, ['hook.pre-push.jobs=bad'], ['-j2'], runs=True),
         'hook.standalone-zero': lambda r: hook_standalone_jobs(r, ['hook.jobs=bad'], ['-j0']),
         'hook.standalone-reset': lambda r: hook_standalone_jobs(r, ['hook.jobs=bad'], ['-j2', '--no-jobs']),
         'hook.standalone-nonpositive': lambda r: hook_standalone_jobs(r, ['hook.jobs=0', 'hook.pre-push.jobs=-2'], runs=True),
         'hook.standalone-event': lambda r: hook_standalone_jobs(r, ['hook.jobs=1', 'hook.pre-push.jobs=2'], runs=True),
         'hook.standalone-custom': lambda r: hook_standalone_jobs(r, ['hook.QA.check.jobs=bad'], ['--allow-unknown-hook-name'], event='QA.check'),
         'hook.standalone-cli': lambda r: hook_standalone_scopes(r, 'cli'),
         'hook.standalone-env': lambda r: hook_standalone_scopes(r, 'env'),
         'hook.standalone-list': hook_standalone_list,
         'hook.spelling-top': lambda r: hook_cli_spelling(r, 'top'),
         'hook.spelling-run': lambda r: hook_cli_spelling(r, 'run'),
         'hook.spelling-list': lambda r: hook_cli_spelling(r, 'list'),
         'hook.spelling-jobs': lambda r: hook_cli_spelling(r, 'jobs'),
         'hook.arguments': hook_arguments,
         'hook.option-inputs': hook_option_inputs,
         'hook.list-options': hook_list_options,
         'hook.option-policy': hook_option_policy,
         'hook.bad-options': hook_bad_options,
         'hook.usage': hook_usage,
         'hook.parallel-disabled': hook_parallel_disabled,
         'hook.exec-failure': hook_exec_failure,
         'hook.subdir-input': hook_subdir_input,
         'transfer.bare': bare_transfer,
         'fetch.prune-width': prune_width,
         'fetch.prune-preview': prune_preview,
         'transfer.alternate-command': alternate_command,
         'transfer.separate-clone': helper_clone,
         'transfer.inherited-clone': inherited_clone,
         'push.mismatch': push_mismatch,
         'push.signal': push_signal,
         'push.colour': push_colour,
         'push.advice-reset': push_advice_reset,
         'push.advice-config-invalid': lambda r: advice_config(r, 'push', 'invalid'),
         'push.advice-config-no-verify': lambda r: advice_config(r, 'push', 'no-verify'),
         'push.advice-config-delete': lambda r: advice_config(r, 'push', 'delete'),
         'push.advice-config-atomic': lambda r: advice_config(r, 'push', 'atomic'),
         'push.advice-config-dry-run': lambda r: advice_config(r, 'push', 'dry-run'),
         'push.advice-config-disabled': lambda r: advice_config(r, 'push', 'disabled'),
         'push.advice-config-shadow': lambda r: advice_config(r, 'push', 'shadow'),
         'push.advice-config-alias': lambda r: advice_config(r, 'push', 'alias'),
         'push.advice-config-hint': lambda r: advice_config(r, 'push', 'hint'),
         'push.advice-config-reset': lambda r: advice_config(r, 'push', 'reset'),
         'push.advice-config-ui': lambda r: advice_config(r, 'push', 'ui'),
         'push.advice-config-unknown': lambda r: advice_config(r, 'push', 'unknown'),
         'push.advice-config-custom': lambda r: advice_config(r, 'push', 'custom'),
         'send-pack.advice-config-invalid': lambda r: advice_config(r, 'send-pack', 'invalid'),
         'send-pack.advice-config-delete': lambda r: advice_config(r, 'send-pack', 'delete'),
         'send-pack.advice-config-stdin': lambda r: advice_config(r, 'send-pack', 'stdin'),
         'send-pack.advice-config-disabled': lambda r: advice_config(r, 'send-pack', 'disabled'),
         'send-pack.advice-config-shadow': lambda r: advice_config(r, 'send-pack', 'shadow'),
         'send-pack.advice-config-hint': lambda r: advice_config(r, 'send-pack', 'hint'),
         'send-pack.advice-config-ui': lambda r: advice_config(r, 'send-pack', 'ui'),
         'send-pack.advice-config-unknown': lambda r: advice_config(r, 'send-pack', 'unknown'),
         'hook.advice-config-invalid': lambda r: advice_config(r, 'hook', 'invalid'),
         'hook.advice-config-outside': lambda r: advice_config(r, 'hook', 'outside'),
         'hook.advice-config-outside-color': lambda r: advice_config(r, 'hook', 'outside-color'),
         'hook.advice-config-event': lambda r: advice_config(r, 'hook', 'event'),
         'hook.advice-config-usage': lambda r: advice_config(r, 'hook', 'usage'),
         'hook.advice-config-list': lambda r: advice_config(r, 'hook', 'list'),
         'hook.advice-config-missing': lambda r: advice_config(r, 'hook', 'missing'),
         'hook.advice-config-shadow': lambda r: advice_config(r, 'hook', 'shadow'),
         'hook.advice-config-disabled': lambda r: advice_config(r, 'hook', 'disabled'),
         'hook.advice-config-parallel': lambda r: advice_config(r, 'hook', 'parallel'),
         'hook.advice-config-custom': lambda r: advice_config(r, 'hook', 'custom'),
         'hook.advice-config-ui': lambda r: advice_config(r, 'hook', 'ui'),
         'push.signing': push_signing,
         'push.from-subdir': push_from_subdir,
         'push.send-from-subdir': send_from_subdir,
         'push.ssh-selector': push_ssh_selector,
         'push.send-ssh-selector': send_ssh_selector,
         'push.ssh-precedence': push_ssh_precedence,
         'push.ssh-malformed': push_ssh_malformed,
         'push.ssh-optional': push_ssh_optional,
         'push.ssh-veto': push_ssh_veto,
         'transfer.missing-parent': missing_parent,
         'push.rejection-advice': push_rejection_advice,
         'push.default-errors': push_default_errors,
         'push.fetch-first': push_fetch_first,
         'fetch.staged-branch': staged_branch,
         'fetch.staged-shallow-advance': lambda r: staged_shallow(r, 'advance'),
         'fetch.staged-shallow-noop': lambda r: staged_shallow(r, 'noop'),
         'fetch.staged-shallow-tags': lambda r: staged_shallow(r, 'tags'),
         'fetch.staged-shallow-literal': lambda r: staged_shallow(r, 'literal'),
         'fetch.staged-shallow-forced': lambda r: staged_shallow(r, 'forced'),
         'fetch.staged-shallow-legacy': lambda r: staged_shallow(r, 'legacy'),
         'fetch.staged-shallow-atomic': lambda r: staged_shallow(r, 'atomic'),
         'fetch.staged-shallow-refetch': lambda r: staged_shallow(r, 'refetch'),
         'fetch.staged-shallow-update': lambda r: staged_shallow(r, 'update-shallow'),
         'fetch.staged-shallow-roots': lambda r: staged_shallow_roots(r, False),
         'fetch.staged-shallow-add': lambda r: staged_shallow_roots(r, True),
         'fetch.shallow-root-order': lambda r: staged_shallow_roots(r, True, recursive=False),
         'fetch.shallow-source-order': lambda r: shallow_source_order(r, False),
         'fetch.staged-shallow-source-order': lambda r: shallow_source_order(r, True),
         'fetch.staged-shallow-child': lambda r: staged_shallow_child(r, 'on-demand'),
         'fetch.staged-shallow-always': lambda r: staged_shallow_child(r, 'yes'),
         'fetch.cut-dry': lambda r: staged_shallow_integration(r, 'fetch', '--dry-run'),
         'fetch.cut-dry-atomic': lambda r: staged_shallow_integration(r, 'fetch', '--dry-run', '--atomic'),
         'fetch.cut-dry-new': lambda r: staged_shallow_integration(r, 'fetch', '--dry-run', '--depth=1'),
         'fetch.cut-dry-deeper': lambda r: staged_shallow_integration(r, 'fetch', '--dry-run', '--deepen=1'),
         'fetch.cut-dry-remove': lambda r: staged_shallow_integration(r, 'fetch', '--dry-run', '--unshallow'),
         'pull.cut-dry': lambda r: staged_shallow_integration(r, 'pull', '--dry-run'),
         'pull.cut-forward': lambda r: staged_shallow_integration(r, 'pull', '--ff-only'),
         'pull.cut-merge': lambda r: staged_shallow_integration(r, 'pull', '--no-rebase'),
         'pull.cut-rebase': lambda r: staged_shallow_integration(r, 'pull', '--rebase'),
         'pull.cut-deeper': lambda r: staged_shallow_integration(r, 'pull', '--ff-only', '--deepen=1'),
         'pull.cut-remove': lambda r: staged_shallow_integration(r, 'pull', '--rebase', '--unshallow'),
         'pull.cut-new': lambda r: staged_shallow_integration(r, 'pull', '--ff-only', '--depth=2'),
         'pull.cut-child': lambda r: staged_shallow_gitlink(r, False, False),
         'pull.cut-child-dry': lambda r: staged_shallow_gitlink(r, True, False),
         'pull.cut-child-deeper': lambda r: staged_shallow_gitlink(r, False, True),
         'fetch.stage-filter-child': lambda r: staged_depth_child(r, filtered=True),
         'fetch.stage-filter-child-always': lambda r: staged_depth_child(r, mode='yes', filtered=True),
         'fetch.stage-filter-first': lambda r: staged_partial_depth(r, 'absolute'),
         'fetch.stage-filter-limit': lambda r: staged_partial_depth(r, 'limit'),
         'fetch.stage-filter-combine': lambda r: staged_partial_depth(r, 'combine'),
         'fetch.stage-filter-one': lambda r: staged_partial_depth(r, 'one'),
         'fetch.stage-filter-deep': lambda r: staged_partial_depth(r, 'deep'),
         'fetch.stage-filter-tag': lambda r: staged_partial_depth(r, 'tag'),
         'fetch.stage-filter-since': lambda r: staged_partial_depth(r, 'since'),
         'fetch.stage-filter-exclude': lambda r: staged_partial_depth(r, 'exclude'),
         'fetch.stage-filter-advance': lambda r: staged_partial_depth(r, 'advance', existing=True),
         'fetch.stage-filter-absolute': lambda r: staged_partial_depth(r, 'absolute', existing=True),
         'fetch.stage-filter-relative': lambda r: staged_partial_depth(r, 'relative', existing=True),
         'fetch.stage-filter-full': lambda r: staged_partial_depth(r, 'full', existing=True),
         'fetch.stage-filter-dry': lambda r: staged_partial_depth(r, 'dry-run', existing=True),
         'fetch.stage-filter-atomic': lambda r: staged_partial_depth(r, 'atomic', existing=True),
         'fetch.stage-filter-same': lambda r: staged_partial_depth(r, 'same', existing=True),
         'fetch.stage-filter-noop': lambda r: staged_partial_depth(r, 'noop', existing=True),
         'fetch.stage-filter-refetch': lambda r: staged_partial_depth(r, 'refetch', existing=True),
         'fetch.stage-filter-override': lambda r: staged_partial_depth(r, 'limit', existing=True),
         'fetch.stage-filter-reset': lambda r: staged_partial_depth(r, 'advance', existing=True, reset=True),
         'fetch.stage-filter-reset-abs': lambda r: staged_partial_depth(r, 'absolute', existing=True, reset=True),
         'fetch.stage-filter-reset-rel': lambda r: staged_partial_depth(r, 'relative', existing=True, reset=True),
         'fetch.stage-filter-reset-full': lambda r: staged_partial_depth(r, 'full', existing=True, reset=True),
         'fetch.staged-depth': lambda r: staged_depth(r, '--depth=1', 1),
         'fetch.staged-depth-child': staged_depth_child,
         'fetch.staged-depth-changed': lambda r: staged_depth_child(r, depth=2),
         'fetch.staged-depth-always': lambda r: staged_depth_child(r, mode='yes'),
         'fetch.staged-depth-relative': lambda r: staged_depth(r, '--deepen=2', 3, 1, atomic=True),
         'fetch.staged-depth-remove': lambda r: staged_depth(r, '--unshallow', 5, 2),
         'fetch.staged-depth-since': lambda r: staged_depth(r, '--shallow-since=1700000003', 2),
         'fetch.staged-depth-exclude': lambda r: staged_depth(r, '--shallow-exclude=old', 2, 1),
         'fetch.staged-depth-tags': lambda r: staged_depth(r, '--depth=2', 2, tags=True),
         'fetch.staged-depth-tag-remove': lambda r: staged_depth(r, '--unshallow', 5, 1, tags=True),
         'fetch.legacy-depth': legacy_depth,
         'fetch.unadvertised': unadvertised,
         'fetch.detached-upstream': fetch_detached,
         'bundle.revisions': bundle_revisions,
         'bundle.limits': bundle_limits,
         'bundle.inspect': bundle_inspect,
         'bundle.tree-import': bundle_tree_import,
         'push.auto-upstream': auto_upstream,
         'push.setup-without-target': push_setup_without_target,
         'push.setup-current': push_setup_current,
         'push.auto-policy': push_auto_policy,
         'push.send-push-policy': send_pack_push_policy,
         'push.simple-fallback': push_simple_fallback,
         'push.orphan-merge': push_orphan_merge,
         'push.local-setup': push_local_setup,
         'push.local-alias-setup': push_local_alias_setup,
         'push.local-setup-partial': push_local_setup_partial,
         'push.policy-default': lambda r: push_policy_order(r, ['push.default=bad', 'push.gpgSign=bad']),
         'push.policy-rebase': lambda r: push_policy_order(r, ['branch.autoSetupRebase', 'submodule.recurse=bad']),
         'push.policy-merge': lambda r: push_policy_order(r, ['branch.autoSetupMerge=bad', 'push.default=bad']),
         'push.policy-auto': lambda r: push_policy_order(r, ['push.autoSetupRemote', 'push.autoSetupRemote=bad']),
         'push.policy-option': lambda r: push_policy_order(r, ['push.pushOption', 'push.pushOption=']),
         'push.policy-tags': lambda r: push_policy_order(r, ['push.followTags=bad', 'push.followTags=false']),
         'push.policy-includes': lambda r: push_policy_order(r, ['push.useForceIfIncludes=bad', 'push.gpgSign=bad']),
         'push.policy-sign': lambda r: push_policy_order(r, ['push.gpgSign=bad', 'push.recurseSubmodules=bad']),
         'push.policy-child': push_policy_child,
         'push.policy-group': push_policy_group,
         'send-pack.policy-default': lambda r: push_policy_order(r, ['push.default', 'push.gpgSign=bad'], True),
         'send-pack.policy-rebase': lambda r: push_policy_order(r, ['branch.autoSetupRebase=bad'], True),
         'send-pack.policy-merge': lambda r: push_policy_order(r, ['push.followTags=bad', 'branch.autoSetupMerge=bad'], True),
         'send-pack.policy-sign': lambda r: push_policy_order(r, ['push.gpgSign=bad', 'push.gpgSign=no'], True),
         'push.invalid-defaults': push_invalid_defaults,
         'push.upstream': push_upstream,
         'push.upstream-receipts': push_upstream_receipts,
         'push.quiet-receipts': push_quiet_receipts,
         'push.tracking-veto': push_tracking_veto,
         'push.reference-parallel': push_reference_parallel,
         'push.reference-preparing': lambda r: push_reference_phase(r, 'preparing'),
         'push.reference-prepared': lambda r: push_reference_phase(r, 'prepared'),
         'push.reference-committed': lambda r: push_reference_phase(r, 'committed'),
         'push.reference-missing': lambda r: push_reference_missing(r, 2),
         'push.reference-serial-missing': lambda r: push_reference_missing(r, 1),
         'push.reference-serial': push_reference_serial,
         'push.reference-send': push_reference_send,
         'hook.reference-commit': lambda r: hook_reference_transaction(r, 'commit'),
         'hook.reference-abort': lambda r: hook_reference_transaction(r, 'abort'),
         'hook.reference-empty': lambda r: hook_reference_transaction(r, 'empty'),
         'push.upstream-partial': push_upstream_partial,
         'push.upstream-rebase': push_upstream_rebase,
         'push.invalid-rebase': push_invalid_rebase,
         'push.multiple-merges': push_multiple_merges,
         'push.parallel-input': push_parallel_input,
         'push.parallel-veto': push_parallel_veto,
         'push.hook-start-failure': push_hook_start_failure,
         'push.parallel-empty': push_parallel_empty,
         'push.hook-serial': push_hook_serial,
         'push.parallel-delete': push_parallel_delete,
         'push.parallel-traditional': push_parallel_traditional,
         'push.setup-existing': push_setup_existing,
         'push.setup-group': push_setup_group,
         'push.setup-urls': push_setup_urls,
         'push.setup-repeated': push_setup_repeated,
         'push.invalid-tracking': push_invalid_tracking,
         'push.symbolic-source': push_symbolic_source,
         'push.rewrite-upstream': push_rewrite_upstream,
         'send-pack.report-multi': lambda r: send_rewrites(r, 'multi'),
         'send-pack.report-ssh': lambda r: send_rewrites(r, 'ssh'),
         'send-pack.report-stdin': lambda r: send_rewrites(r, 'stdin'),
         'send-pack.report-ordinary': lambda r: send_rewrites(r, 'ordinary'),
         'send-pack.report-untracked': lambda r: send_rewrites(r, 'untracked'),
         'send-pack.report-plain': lambda r: send_rewrites(r, 'plain'),
         'send-pack.report-old': lambda r: send_rewrites(r, 'old'),
         'send-pack.report-new': lambda r: send_rewrites(r, 'new'),
         'send-pack.report-forced': lambda r: send_rewrites(r, 'forced'),
         'send-pack.report-name': lambda r: send_rewrites(r, 'name'),
         'send-pack.report-all': lambda r: send_rewrites(r, 'all'),
         'send-pack.report-collision': lambda r: send_rewrites(r, 'collision'),
         'send-pack.report-reverse': lambda r: send_rewrites(r, 'reverse'),
         'send-pack.report-reject': lambda r: send_rewrites(r, 'reject'),
         'send-pack.report-rejected': lambda r: send_rewrites(r, 'rejected'),
         'send-pack.report-stale': lambda r: send_rewrites(r, 'stale'),
         'send-pack.report-atomic': lambda r: send_rewrites(r, 'atomic'),
         'send-pack.report-dry': lambda r: send_rewrites(r, 'dry'),
         'send-pack.report-unmatched': lambda r: send_rewrites(r, 'unmatched'),
         'send-pack.report-same': lambda r: send_rewrites(r, 'same'),
         'send-pack.report-drop-first': lambda r: send_partial_report(r, 'first'),
         'send-pack.report-drop-second': lambda r: send_partial_report(r, 'second'),
         'send-pack.report-drop-both': lambda r: send_partial_report(r, 'both'),
         'send-pack.report-passthrough': lambda r: send_partial_report(r, 'pass'),
         'send-pack.report-veto': lambda r: send_partial_report(r, 'veto'),
         'pull.rebase-verify': pull_rebase_verify,
         'pull.config-guard': pull_config_guard,
         'pull.ff-guard': pull_ff_guard,
         'pull.ff-stash': pull_ff_stash,
         'pull.mode-reset': pull_mode_reset,
         'pull.replay-ours': lambda r: pull_replay_strategy(r, ['-Xtheirs', '-Xours'], b'other\n'),
         'pull.replay-theirs': lambda r: pull_replay_strategy(r, ['-s', 'ort', '-Xours', '-Xtheirs'], b'here\n'),
         'pull.replay-journal': lambda r: pull_replay_strategy(r, ['-Xours', '--no-strategy-option', '-Xno-renames'], 'conflict'),
         'pull.replay-stat': lambda r: pull_replay_strategy(r, ['--summary', '--stat', '-Xtheirs'], b'here\n'),
         'pull.replay-verbose': lambda r: pull_replay_strategy(r, ['-qv', '-Xtheirs'], b'here\n'),
         'pull.replay-summary': pull_replay_summary,
         'pull.replay-apply-summary': lambda r: pull_replay_summary(r, apply=True),
         'pull.sparse-stat': pull_sparse_stat,
         'pull.options': pull_options,
         'pull.rejected-options': pull_rejected_options,
         'pull.prefixes': pull_prefixes,
         'pull.values': pull_values,
         'pull.forwarding': pull_forwarding,
         'pull.dry-reset': pull_dry_reset,
         'pull.strict-options': pull_strict_options,
         'pull.completion': pull_completion,
         'pull.current-option': lambda r: pull_current(r, options=('--server-option', 'one')),
         'pull.rewritten-option': lambda r: pull_rewritten(r, explicit=True),
         'pull.nonlinear': pull_nonlinear,
         'fetch.hidden-head': hidden_head,
         'fetch.hidden-detached': lambda r: hidden_head(r, detached=True),
         'fetch.unrelated-boundary': unrelated_boundary,
         'fetch.incomplete-tip': incomplete_tip, 'fetch.external-tree': external_tree,
         'fetch.external-tree-promisor': lambda r: external_tree(r, partial=True),
         'fetch.depth-external-tree': lambda r: external_tree(r, shallow=True),
         'fetch.depth-referenced-tree': lambda r: external_tree(r, shallow=True, referenced=True),
         'fetch.shallow-date': shallow_date,
         'fetch.hidden-parent': hidden_parent,
         'fetch.recursive-branch': recursive_branch,
         'fetch.negotiation-transfer': negotiation_transfer,
         'fetch.want-order': fetch_want_order,
         'fetch.backfill-haves': fetch_backfill,
         'fetch.depth-promised-blob': lambda r: partial_closure(r, True, shallow=True),
         'clone.missing-tip': missing_clone_tip,
         'fetch.negotiation-config': negotiation_config, 'fetch.negotiation-restrict': negotiation_restrict,
         'fetch.stale-promisor-graph': stale_promisor_graph,
         'fetch.unpromised-blob': lambda r: partial_closure(r, False),
         'fetch.promised-blob': lambda r: partial_closure(r, True),
         'fetch.no-default': fetch_no_default, 'fetch.description': fetch_description,
         'remote.mirror': remote_mirror, 'remote.unborn': remote_unborn, 'remote.names': remote_names, 'fetch.prune-mixed': prune_mixed,
         'push.url-tracking': push_url_tracking,
         'push.urls-fatal-first': push_urls_fatal_first,
         'push.urls-fatal-middle': push_urls_fatal_middle,
         'push.urls-dry-failure': push_urls_dry_failure,
         'push.legacy-fatal': push_legacy_fatal,
         'push.group-url-failure': push_group_url_failure,
         'push.group-nested-failure': push_group_nested_failure,
         'push.refused-urls': lambda r: push_refused_series(r, False),
         'push.refused-group': lambda r: push_refused_series(r, True),
         'push.refused-group-dry': lambda r: push_refused_series(r, True, dry=True),
         'push.urls-option': push_urls_option,
         'push.urls-option-veto': lambda r: push_urls_option(r, veto=True),
         'push.urls-signed': push_urls_signed,
         'push.child-track-sibling': push_child_sibling,
         'push.child-track-missing': lambda r: push_child_tracking(r, 'missing'),
         'push.child-track-veto': lambda r: push_child_tracking(r, 'veto'),
         'push.child-track-move': lambda r: push_child_tracking(r, 'move'),
         'push.child-track-delete': lambda r: push_child_tracking(r, 'delete'),
         'push.child-track-packed': lambda r: push_child_tracking(r, 'packed'),
         'push.child-track-alternate': lambda r: push_child_tracking(r, 'alternate'),
         'push.child-track-advance': lambda r: push_child_tracking(r, 'advance'),
         'push.child-track-restore': lambda r: push_child_tracking(r, 'restore'),
         'push.child-track-late': lambda r: push_child_tracking(r, 'late'),
         'push.child-track-dry-late': lambda r: push_child_tracking(r, 'dry-late'),
         'push.child-track-dry-move': lambda r: push_child_tracking(r, 'dry-move'),
         'push.child-track-unmapped': lambda r: push_child_tracking(r, 'unmapped'),
         'push.child-track-only-unmapped': lambda r: push_child_tracking(r, 'only-unmapped'),
         'push.child-track-dry-unmapped': lambda r: push_child_tracking(r, 'dry-unmapped'),
         'push.child-only-current': push_child_only_current,
         'push.child-only-current-dry': lambda r: push_child_only_current(r, True),
         'push.descendants-forward': lambda r: push_descendants(r, 'forward'),
         'push.descendants-local': lambda r: push_descendants(r, 'local'),
         'push.descendants-deep': lambda r: push_descendants(r, 'deep'),
         'push.descendants-restore': lambda r: push_descendants(r, 'restore'),
         'push.descendants-packed': lambda r: push_descendants(r, 'packed'),
         'push.descendants-covered': lambda r: push_descendants(r, 'covered'),
         'push.descendants-check': lambda r: push_descendants(r, 'check'),
         'push.descendants-veto': lambda r: push_descendants(r, 'veto'),
         'push.descendants-absorb': lambda r: push_descendants(r, 'absorb'),
         'push.descendants-only': lambda r: push_descendants(r, 'only'),
         'push.descendants-dry': lambda r: push_descendants(r, 'dry'),
         'push.child-source-packed': lambda r: push_child_source(r, 'packed'),
         'push.child-source-restore': lambda r: push_child_source(r, 'restore'),
         'push.child-source-wildcard': lambda r: push_child_source(r, 'wildcard'),
         'push.child-source-tag': lambda r: push_child_source(r, 'tag'),
         'push.child-source-multi': lambda r: push_child_source(r, 'multi'),
         'push.child-source-duplicate': lambda r: push_child_source(r, 'duplicate'),
         'push.child-source-only': lambda r: push_child_source(r, 'only'),
         'push.child-source-dry': lambda r: push_child_source(r, 'dry'),
         'push.operand-exclude-exact': lambda r: operand_exclusion(r, 'exact'),
         'push.operand-exclude-wildcard': lambda r: operand_exclusion(r, 'wildcard'),
         'push.operand-exclude-upstream': lambda r: operand_exclusion(r, 'upstream'),
         'push.operand-exclude-destination': lambda r: operand_exclusion(r, 'destination'),
         'push.operand-exclude-forward': lambda r: operand_exclusion(r, 'forward'),
         'push.operand-exclude-inverse': lambda r: operand_exclusion(r, 'inverse'),
         'push.operand-exclude-matching': lambda r: operand_exclusion(r, 'matching'),
         'push.operand-exclude-bare': lambda r: operand_exclusion(r, 'bare'),
         'push.operand-exclude-source': lambda r: operand_exclusion(r, 'source'),
         'push.operand-exact': lambda r: recursive_operand(r, 'exact'),
         'push.operand-full': lambda r: recursive_operand(r, 'full'),
         'push.operand-pattern': lambda r: recursive_operand(r, 'pattern'),
         'push.operand-force': lambda r: recursive_operand(r, 'force'),
         'push.operand-reject': lambda r: recursive_operand(r, 'reject'),
         'push.operand-ambiguous': lambda r: recursive_operand(r, 'ambiguous'),
         'push.operand-short': lambda r: recursive_operand(r, 'short'),
         'push.operand-upstream': lambda r: recursive_operand(r, 'upstream'),
         'push.operand-fallback': lambda r: recursive_operand(r, 'fallback'),
         'push.operand-plain': lambda r: recursive_operand(r, 'plain'),
         'push.operand-plus': lambda r: recursive_operand(r, 'plus'),
         'push.operand-explicit': lambda r: recursive_operand(r, 'explicit'),
         'push.operand-ordered': lambda r: recursive_operand(r, 'ordered'),
         'push.operand-mixed': lambda r: recursive_operand(r, 'mixed'),
         'push.operand-packed': lambda r: recursive_operand(r, 'packed'),
         'push.operand-only': lambda r: recursive_operand(r, 'only'),
         'push.operand-dry': lambda r: recursive_operand(r, 'dry'),
         'push.operand-tags': lambda r: recursive_operand(r, 'tags'),
         'push.operand-tag': lambda r: recursive_operand(r, 'tag'),
         'push.operand-veto': lambda r: recursive_operand(r, 'veto'),
         'push.selection-all': lambda r: recursive_selection(r, 'all'),
         'push.selection-branches': lambda r: recursive_selection(r, 'branches'),
         'push.selection-all-only': lambda r: recursive_selection(r, 'all-only'),
         'push.selection-all-dry': lambda r: recursive_selection(r, 'all-dry'),
         'push.selection-all-force': lambda r: recursive_selection(r, 'all-force'),
         'push.selection-wildcard': lambda r: recursive_selection(r, 'wildcard'),
         'push.selection-mirror': lambda r: recursive_selection(r, 'mirror'),
         'push.selection-configured': lambda r: recursive_selection(r, 'configured'),
         'push.selection-mirror-only': lambda r: recursive_selection(r, 'mirror-only'),
         'push.selection-mirror-dry': lambda r: recursive_selection(r, 'mirror-dry'),
         'push.selection-mirror-atomic': lambda r: recursive_selection(r, 'mirror-atomic'),
         'push.selection-mirror-prune': lambda r: recursive_selection(r, 'mirror-prune'),
         'push.selection-mirror-map': lambda r: recursive_selection(r, 'mirror-map'),
         'push.selection-mirror-objects': lambda r: recursive_selection(r, 'mirror-objects'),
         'push.selection-mirror-check': lambda r: recursive_selection(r, 'mirror-check'),
         'push.selection-mirror-covered': lambda r: recursive_selection(r, 'mirror-covered'),
         'push.selection-mirror-veto': lambda r: recursive_selection(r, 'mirror-veto'),
         'push.selection-simple': lambda r: recursive_selection(r, 'simple'),
         'push.selection-current': lambda r: recursive_selection(r, 'current'),
         'push.selection-matching': lambda r: recursive_selection(r, 'matching'),
         'push.selection-upstream': lambda r: recursive_selection(r, 'upstream'),
         'push.selection-other': lambda r: recursive_selection(r, 'other'),
         'push.selection-tags': lambda r: recursive_selection(r, 'tags'),
         'push.selection-mixed-tags': lambda r: recursive_selection(r, 'mixed-tags'),
         'push.selection-conflict': lambda r: recursive_selection(r, 'conflict'),
         'push.selection-tags-conflict': lambda r: recursive_selection(r, 'tags-conflict'),
         'push.child-wire-missing': lambda r: child_check_exchange(r, 'missing'),
         'push.child-wire-delete': lambda r: child_check_exchange(r, 'delete'),
         'push.child-wire-revision': lambda r: child_check_exchange(r, 'revision'),
         'push.child-wire-object': lambda r: child_check_exchange(r, 'object'),
         'push.child-wire-path': lambda r: child_check_exchange(r, 'path'),
         'push.child-wire-head': lambda r: child_check_exchange(r, 'head'),
         'push.child-wire-alias': lambda r: child_check_exchange(r, 'alias'),
         'push.child-wire-detached': lambda r: child_check_exchange(r, 'detached'),
         'push.child-wire-ambiguous': lambda r: child_check_exchange(r, 'ambiguous'),
         'push.child-wire-upstream': lambda r: child_check_exchange(r, 'upstream'),
         'push.child-wire-remote': lambda r: child_check_exchange(r, 'remote'),
         'push.child-wire-tag': lambda r: child_check_exchange(r, 'tag'),
         'push.child-wire-negative': lambda r: child_check_exchange(r, 'negative'),
         'push.child-wire-forced': lambda r: child_check_exchange(r, 'forced'),
         'push.child-wire-dry': lambda r: child_check_exchange(r, 'dry'),
         'push.child-wire-only': lambda r: child_check_exchange(r, 'only'),
         'push.child-wire-configured': lambda r: child_check_exchange(r, 'configured'),
         'push.child-wire-atomic': lambda r: child_check_exchange(r, 'atomic'),
         'push.child-wire-option': lambda r: child_check_exchange(r, 'option'),
         'push.child-wire-parallel': lambda r: child_check_exchange(r, 'parallel'),
         'push.child-wire-skip': lambda r: child_check_exchange(r, 'no-verify'),
         'push.child-wire-exit': lambda r: child_check_exchange(r, 'missing', status=42),
         'push.child-wire-masked': lambda r: child_check_exchange(r, 'head', status=0),
         'push.child-wire-veto': lambda r: child_check_exchange(r, 'missing', veto=True),
         'push.child-wire-veto-negative': lambda r: child_check_exchange(r, 'negative', veto=True),
         'push.child-wire-negative-signed': lambda r: child_check_exchange(r, 'negative', flags=('--signed',)),
         'push.child-wire-negative-dry': lambda r: child_check_exchange(r, 'negative', flags=('--dry-run',)),
         'push.child-wire-hook-create': lambda r: child_exclusion_hook(r, True),
         'push.child-wire-hook-remove': lambda r: child_exclusion_hook(r, False),
         'push.child-wire-sibling-source': lambda r: sibling_check_exchange(r, 'source'),
         'push.child-wire-sibling-remote': lambda r: sibling_check_exchange(r, 'remote'),
         'push.child-wire-sibling-negative': lambda r: sibling_check_exchange(r, 'negative'),
         'push.hook-order-missing': lambda r: recursive_hook_order(r, 'missing'),
         'push.hook-order-delete': lambda r: recursive_hook_order(r, 'delete'),
         'push.hook-order-revision': lambda r: recursive_hook_order(r, 'revision'),
         'push.hook-order-object': lambda r: recursive_hook_order(r, 'object'),
         'push.hook-order-path': lambda r: recursive_hook_order(r, 'path'),
         'push.hook-order-head': lambda r: recursive_hook_order(r, 'head'),
         'push.hook-order-alias': lambda r: recursive_hook_order(r, 'alias'),
         'push.hook-order-detached': lambda r: recursive_hook_order(r, 'detached'),
         'push.hook-order-ambiguous': lambda r: recursive_hook_order(r, 'ambiguous'),
         'push.hook-order-upstream': lambda r: recursive_hook_order(r, 'upstream'),
         'push.hook-order-remote': lambda r: recursive_hook_order(r, 'remote'),
         'push.hook-order-tag': lambda r: recursive_hook_order(r, 'tag'),
         'push.hook-order-negative': lambda r: recursive_hook_order(r, 'negative'),
         'push.hook-order-forced': lambda r: recursive_hook_order(r, 'forced'),
         'push.hook-order-dry': lambda r: recursive_hook_order(r, 'dry'),
         'push.hook-order-only': lambda r: recursive_hook_order(r, 'only'),
         'push.hook-order-configured': lambda r: recursive_hook_order(r, 'configured'),
         'push.hook-order-atomic': lambda r: recursive_hook_order(r, 'atomic'),
         'push.hook-order-option': lambda r: recursive_hook_order(r, 'option'),
         'push.hook-order-parallel': lambda r: recursive_hook_order(r, 'parallel'),
         'push.hook-order-no-verify': lambda r: recursive_hook_order(r, 'no-verify'),
         'push.hook-order-veto-missing': lambda r: recursive_hook_order(r, 'missing', True),
         'push.hook-order-veto-delete': lambda r: recursive_hook_order(r, 'delete', True),
         'push.hook-order-veto-revision': lambda r: recursive_hook_order(r, 'revision', True),
         'push.hook-order-veto-object': lambda r: recursive_hook_order(r, 'object', True),
         'push.hook-order-veto-head': lambda r: recursive_hook_order(r, 'head', True),
         'push.hook-order-veto-detached': lambda r: recursive_hook_order(r, 'detached', True),
         'push.hook-order-veto-alias': lambda r: recursive_hook_order(r, 'alias', True),
         'push.hook-order-veto-ambiguous': lambda r: recursive_hook_order(r, 'ambiguous', True),
         'push.hook-order-veto-remote': lambda r: recursive_hook_order(r, 'remote', True),
         'push.hook-order-veto-tag': lambda r: recursive_hook_order(r, 'tag', True),
         'push.hook-order-veto-parallel': lambda r: recursive_hook_order(r, 'parallel', True),
         'push.selection-invalid-delete': lambda r: recursive_invalid_source(r, 'delete'),
         'push.selection-invalid-revision': lambda r: recursive_invalid_source(r, 'revision'),
         'push.selection-invalid-mirror-delete': lambda r: recursive_invalid_source(r, 'delete', True),
         'push.selection-invalid-mirror-revision': lambda r: recursive_invalid_source(r, 'revision', True),
         'push.selection-invalid-exclusion': lambda r: recursive_invalid_source(r, 'missing'),
         'push.selection-invalid-mirror-exclusion': lambda r: recursive_invalid_source(r, 'missing', True),
         'push.selection-invalid-detached': lambda r: recursive_invalid_source(r, 'detached'),
         'push.selection-invalid-alias': lambda r: recursive_invalid_source(r, 'alias'),
         'push.selection-bare-all': lambda r: recursive_bare(r, '--all', 'on-demand'),
         'push.selection-bare-mirror': lambda r: recursive_bare(r, '--mirror', 'check'),
         'push.selection-bare-only': lambda r: recursive_bare(r, '--mirror', 'only'),
         'push.recursive-urls-check': lambda r: push_recursive_targets(r, 'check'),
         'push.recursive-urls-veto': lambda r: push_recursive_targets(r, 'veto'),
         'push.recursive-urls-restore': lambda r: push_recursive_targets(r, 'restore'),
         'push.recursive-urls-packed': lambda r: push_recursive_targets(r, 'packed'),
         'push.recursive-urls-covered': lambda r: push_recursive_targets(r, 'covered'),
         'push.recursive-urls-unrelated': lambda r: push_recursive_targets(r, 'unrelated'),
         'push.recursive-urls-veto-dry': lambda r: push_recursive_targets(r, 'dry'),
         'push.recursive-urls-veto-only': lambda r: push_recursive_targets(r, 'only'),
         'push.recursive-group': lambda r: push_recursive_targets(r, 'stable', True),
         'push.recursive-group-veto': lambda r: push_recursive_targets(r, 'veto', True),
         'push.recursive-group-restore': lambda r: push_recursive_targets(r, 'restore', True),
         'push.recursive-group-packed': lambda r: push_recursive_targets(r, 'packed', True),
         'push.recursive-group-covered': lambda r: push_recursive_targets(r, 'covered', True),
         'push.recursive-group-dry': lambda r: push_recursive_targets(r, 'dry', True),
         'push.recursive-group-only': lambda r: push_recursive_targets(r, 'only', True),
         'push.recursive-group-reject-first': lambda r: push_recursive_group_rows(r, 'origin'),
         'push.recursive-group-reject-last': lambda r: push_recursive_group_rows(r, 'next'),
         'push.recursive-group-reject-dry': lambda r: push_recursive_group_rows(r, 'origin', True),
         'push.child-mixed': lambda r: push_child_mixed(r, 'on-demand'),
         'push.child-mixed-atomic': lambda r: push_child_mixed(r, 'on-demand', '--atomic'),
         'push.child-mixed-dry': lambda r: push_child_mixed(r, 'on-demand', '--dry-run'),
         'push.child-mixed-only': lambda r: push_child_mixed(r, 'only'),
         'push.child-mixed-only-atomic': lambda r: push_child_mixed(r, 'only', '--atomic'),
         'push.child-mode-default': lambda r: push_child_mode(r, 'default'),
         'push.child-mode-reset': lambda r: push_child_mode(r, 'reset'),
         'push.child-mode-repeat': lambda r: push_child_mode(r, 'repeat'),
         'push.child-mode-check': lambda r: push_child_mode(r, 'check'),
         'push.child-mode-configured-check': lambda r: push_child_mode(r, 'configured-check'),
         'push.child-mode-only': lambda r: push_child_mode(r, 'only'),
         'push.child-mode-invalid': lambda r: push_child_mode(r, 'invalid'),
         'push.child-sign-required': lambda r: push_child_signing(r, 'on-demand', 'required'),
         'push.child-sign-optional': lambda r: push_child_signing(r, 'on-demand', 'optional'),
         'push.child-sign-fallback': lambda r: push_child_signing(r, 'on-demand', 'fallback'),
         'push.child-sign-unsigned': lambda r: push_child_signing(r, 'on-demand', 'unsigned'),
         'push.child-sign-both': lambda r: push_child_signing(r, 'on-demand', 'both'),
         'push.child-sign-override': lambda r: push_child_signing(r, 'on-demand', 'override'),
         'push.child-sign-reset': lambda r: push_child_signing(r, 'on-demand', 'reset'),
         'push.child-sign-option': lambda r: push_child_signing(r, 'on-demand', 'option'),
         'push.child-sign-dry': lambda r: push_child_signing(r, 'on-demand', 'dry'),
         'push.child-sign-porcelain': lambda r: push_child_signing(r, 'on-demand', 'porcelain'),
         'push.child-sign-no-verify': lambda r: push_child_signing(r, 'on-demand', 'no-verify'),
         'push.child-sign-parent-veto': lambda r: push_child_signing(r, 'on-demand', 'parent-veto'),
         'push.child-sign-child-veto': lambda r: push_child_signing(r, 'on-demand', 'child-veto'),
         'push.child-sign-covered': lambda r: push_child_signing(r, 'on-demand', 'covered'),
         'push.child-sign-only': lambda r: push_child_signing(r, 'only', 'required'),
         'push.child-sign-only-both': lambda r: push_child_signing(r, 'only', 'both'),
         'push.child-sign-only-dry': lambda r: push_child_signing(r, 'only', 'dry'),
         'push.child-sign-only-fallback': lambda r: push_child_signing(r, 'only', 'fallback'),
         'push.recursive-sign-check': lambda r: push_recursive_signing(r, 'check', 'decline'),
         'push.recursive-sign-check-dry': lambda r: push_recursive_signing(r, 'check', 'dry'),
         'push.recursive-sign-check-missing': lambda r: push_recursive_signing(r, 'check', 'missing'),
         'push.recursive-sign-check-veto': lambda r: push_recursive_signing(r, 'check', 'veto'),
         'push.recursive-sign-check-no-capability': lambda r: push_recursive_signing(r, 'check', 'no-capability'),
         'push.recursive-sign-check-fallback': lambda r: push_recursive_signing(r, 'check', 'fallback'),
         'push.recursive-sign-demand': lambda r: push_recursive_signing(r, 'on-demand', 'decline'),
         'push.recursive-sign-covered': lambda r: push_recursive_signing(r, 'on-demand', 'covered'),
         'push.recursive-sign-dry': lambda r: push_recursive_signing(r, 'on-demand', 'dry'),
         'push.recursive-sign-optional': lambda r: push_recursive_signing(r, 'on-demand', 'optional'),
         'push.recursive-sign-fallback': lambda r: push_recursive_signing(r, 'on-demand', 'fallback'),
         'push.recursive-sign-config': lambda r: push_recursive_signing(r, 'on-demand', 'config'),
         'push.recursive-sign-reset': lambda r: push_recursive_signing(r, 'on-demand', 'reset'),
         'push.recursive-sign-porcelain': lambda r: push_recursive_signing(r, 'on-demand', 'porcelain'),
         'push.recursive-sign-veto': lambda r: push_recursive_signing(r, 'on-demand', 'veto'),
         'push.recursive-sign-child-veto': lambda r: push_recursive_signing(r, 'on-demand', 'child-veto'),
         'push.recursive-sign-only': lambda r: push_recursive_signing(r, 'only', 'decline'),
         'push.recursive-sign-only-config': lambda r: push_recursive_signing(r, 'only', 'config'),
         'push.recursive-sign-only-dry': lambda r: push_recursive_signing(r, 'only', 'dry'),
         'push.recursive-sign-only-no-capability': lambda r: push_recursive_signing(r, 'only', 'no-capability'),
         'push.recursive-sign-only-porcelain': lambda r: push_recursive_signing(r, 'only', 'porcelain'),
         'push.child-cap-sign': lambda r: push_child_capability(r, 'signed', 'normal'),
         'push.child-cap-sign-only': lambda r: push_child_capability(r, 'signed', 'only'),
         'push.child-cap-sign-dry': lambda r: push_child_capability(r, 'signed', 'dry-run'),
         'push.child-cap-sign-veto': lambda r: push_child_capability(r, 'signed', 'parent-veto'),
         'push.child-cap-sign-child-veto': lambda r: push_child_capability(r, 'signed', 'child-veto'),
         'push.child-cap-sign-no-verify': lambda r: push_child_capability(r, 'signed', 'no-verify'),
         'push.child-cap-sign-porcelain': lambda r: push_child_capability(r, 'signed', 'porcelain'),
         'push.child-cap-sign-quiet': lambda r: push_child_capability(r, 'signed', 'quiet'),
         'push.child-cap-sign-verbose': lambda r: push_child_capability(r, 'signed', 'verbose'),
         'push.child-cap-option': lambda r: push_child_capability(r, 'option', 'normal'),
         'push.child-cap-option-config': lambda r: push_child_capability(r, 'option', 'config'),
         'push.child-cap-option-only': lambda r: push_child_capability(r, 'option', 'only'),
         'push.child-cap-option-dry': lambda r: push_child_capability(r, 'option', 'dry-run'),
         'push.child-cap-option-veto': lambda r: push_child_capability(r, 'option', 'parent-veto'),
         'push.child-cap-option-child-veto': lambda r: push_child_capability(r, 'option', 'child-veto'),
         'push.child-cap-option-no-verify': lambda r: push_child_capability(r, 'option', 'no-verify'),
         'push.child-cap-option-porcelain': lambda r: push_child_capability(r, 'option', 'porcelain'),
         'push.child-cap-option-quiet': lambda r: push_child_capability(r, 'option', 'quiet'),
         'push.child-cap-option-verbose': lambda r: push_child_capability(r, 'option', 'verbose'),
         'push.child-cap-both': lambda r: push_child_capability(r, 'both', 'normal'),
         'push.child-cap-both-only': lambda r: push_child_capability(r, 'both', 'only'),
         'push.child-cap-both-veto': lambda r: push_child_capability(r, 'both', 'parent-veto'),
         'push.child-cap-both-child-veto': lambda r: push_child_capability(r, 'both', 'child-veto'),
         'push.child-options-reset': lambda r: push_child_options(r, 'reset'),
         'push.child-options-local': lambda r: push_child_options(r, 'local'),
         'push.child-options-override': lambda r: push_child_options(r, 'override'),
         'push.child-options-inherited': lambda r: push_child_options(r, 'inherited'),
         'push.child-options-only': lambda r: push_child_options(r, 'only'),
         'push.child-options-dry': lambda r: push_child_options(r, 'dry'),
         'push.child-options-unsupported': lambda r: push_child_options(r, 'unsupported'),
         'push.child-url-failure': push_child_url_failure,
         'push.legacy-partial-alias': push_legacy_partial_alias,
         'push.legacy-alias-order': push_legacy_alias_order,
         'push.legacy-reset': push_legacy_reset,
         'push.legacy-split-lists': push_legacy_split_lists,
         'push.legacy-branch-file': push_legacy_branch_file,
         'push.legacy-veto': push_legacy_veto,
         'push.send-legacy-membership': send_legacy_membership,
         'push.send-legacy-reset': send_legacy_reset,
         'push.literal-alias-order': push_literal_alias_order,
         'push.legacy-rewritten-reset': push_legacy_rewritten_reset,
         'push.legacy-alias-reset': push_legacy_alias_reset,
         'remote.track': remote_track, 'push.defaults': push_defaults, 'push.unqualified': push_unqualified,
         'remote.url-scope-command': lambda r: remote_url_scope(r, 'command'),
         'remote.url-scope-global': lambda r: remote_url_scope(r, 'global'),
         'remote.url-scope-local': lambda r: remote_url_scope(r, 'local'),
         'remote.url-scope-worktree': lambda r: remote_url_scope(r, 'worktree'),
         'remote.url-scope-other': lambda r: remote_url_scope(r, 'other'),
         'remote.url-scope-push': lambda r: remote_url_scope(r, 'push'),
         'remote.url-scope-legacy': lambda r: remote_url_scope(r, 'legacy'),
         'ls-remote.local': listing, 'ls-remote.ssh': ssh_listing, 'remote.urls': urls, 'remote.edit': edit_remote,
         'remote.rename-progress': rename_progress, 'remote.set-head': set_remote_head,
         'remote.order': remote_order, 'remote.rename-veto': lambda r: remote_order(r, 'rename'),
         'remote.remove-veto': lambda r: remote_order(r, 'remove'),
         'fetch.branch': fetch_branch, 'fetch.ssh': lambda r: fetch_branch(r, ssh=True),
         'ls-remote.refspec': refspec_config, 'fetch.oid': raw_oid, 'fetch.oid-ssh': lambda r: raw_oid(r, ssh=True),
         'fetch.auto-tags': auto_tags, 'fetch.auto-tags-ssh': lambda r: auto_tags(r, ssh=True),
         'fetch.filtered-wants': filtered_wants, 'fetch.manual-wants': manual_wants, 'fetch.lazy-diff': lazy_diff, 'fetch.lazy-read': lambda r: promisor_ids(r, lazy=True),
         'fetch.lazy-read-ssh': lambda r: promisor_ids(r, ssh=True, lazy=True),
         'fetch.partial-upgrade': partial_upgrade, 'fetch.refetch': refetch, 'fetch.no-filter': lambda r: refetch(r, full=True),
         'fetch.directory-conflict': fetch_directory_conflict, 'fetch.conflicts': fetch_conflicts, 'fetch.prune-display': prune_display, 'fetch.prune-order': prune_order, 'fetch.mapping': mapped, 'fetch.mapping-ssh': lambda r: mapped(r, ssh=True)}
