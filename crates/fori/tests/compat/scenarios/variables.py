"""Variable output uses display paths, not configuration origin spellings."""
from . import step


def global_paths(r):
    r.write('cfg', b'[demo]\n value = local\n')
    r.write('sub/cfg', b'[demo]\n value = nested\n')
    for path in ('./cfg', 'sub/../cfg', 'missing/../cfg', 'missing//sub/..', 'missing/.', 'missing/..'):
        r.env['GIT_CONFIG_GLOBAL'] = path
        yield step('-C', 'sub', 'var', 'GIT_CONFIG_GLOBAL')
        yield step('-C', 'sub', 'config', '--show-origin', '--get', 'demo.value')


def xdg(r):
    r.env.pop('GIT_CONFIG_GLOBAL', None)
    r.env.update(HOME='./home//dir/..', XDG_CONFIG_HOME='./settings/../xdg')
    yield step('var', 'GIT_CONFIG_GLOBAL')
    yield step('var', '-z', 'GIT_CONFIG_GLOBAL', 'GIT_ATTR_GLOBAL', 'GIT_CONFIG_GLOBAL')
    r.env.pop('XDG_CONFIG_HOME')
    yield step('var', 'GIT_CONFIG_GLOBAL', 'GIT_ATTR_GLOBAL')
    r.env.pop('HOME')
    yield step('var', 'GIT_CONFIG_GLOBAL')
    yield step('var', 'GIT_ATTR_GLOBAL', 'GIT_CONFIG_GLOBAL', 'GIT_COMMENT_STRING')


def system(r):
    r.env.update(GIT_CONFIG_SYSTEM='./missing/../system', GIT_CONFIG_NOSYSTEM='false', GIT_ATTR_NOSYSTEM='true')
    yield step('var', '-z', 'GIT_CONFIG_SYSTEM', 'GIT_ATTR_SYSTEM')
    for value in ('settings/.', 'settings/sub/..'):
        r.env['GIT_CONFIG_SYSTEM'] = value
        yield step('var', 'GIT_CONFIG_SYSTEM')
    r.env['GIT_CONFIG_NOSYSTEM'] = 'yes'
    yield step('var', 'GIT_CONFIG_SYSTEM')
    yield step('var', 'GIT_ATTR_SYSTEM')
    r.env['GIT_ATTR_NOSYSTEM'] = 'invalid'
    yield step('var', 'GIT_ATTR_SYSTEM')
    yield step('var', '-z', 'GIT_EDITOR', 'GIT_ATTR_SYSTEM')
    yield step('var', '-l')
    r.env['GIT_ATTR_NOSYSTEM'] = '1'


def attributes(r):
    r.write('sub/inner', b'')
    r.write('outer', b'')
    r.env['XDG_CONFIG_HOME'] = './dir/../settings'
    for value in ('./outer', ':(optional)./outer', ':(optional)inner', ':(optional)absent', ':(optional)', ''):
        opts = ('-C', 'sub', '-c', 'core.attributesfile=' + value)
        yield step(*opts, 'var', 'GIT_ATTR_GLOBAL')
        yield step(*opts, 'config', '--path', '--get', 'core.attributesfile')


def optional(r):
    r.write('present', b'')
    (r.root / 'link').symlink_to('absent')
    r.env['XDG_CONFIG_HOME'] = 'settings'
    for path in ('link', 'absent', './present'):
        opts = ('-c', 'core.attributesfile=first', '-c', 'core.attributesfile=:(optional)' + path)
        yield step(*opts, 'var', 'GIT_ATTR_GLOBAL')
        yield step(*opts, 'config', '--path', '--get', 'core.attributesfile')
        yield step(*opts, 'config', '--path', '--get-all', '--show-origin', 'core.attributesfile')


def invalid_path(r):
    r.write('leaf', b'')
    (r.root / 'loop').symlink_to('loop')
    for name in ('leaf/child', 'loop'):
        opts = ('-c', 'core.attributesfile=:(optional)' + name)
        yield step(*opts, 'var', 'GIT_ATTR_GLOBAL')
        yield step(*opts, 'config', '--path', '--get', 'core.attributesfile')
        yield step(*opts, '-c', 'core.attributesfile=other', 'var', 'GIT_EDITOR')
        yield step(*opts, 'var', '-lz')


def tilde(r):
    r.write('settings/rules', b'')
    r.env['HOME'] = str(r.root) + '/./settings'
    for path in ('~/rules', ':(optional)~/rules', ':(optional)~/absent'):
        yield step('-c', 'core.attributesfile=' + path, 'var', 'GIT_ATTR_GLOBAL')


def comments(r):
    for first, second in ((';', '//'), ('//', 'auto'), ('auto', '!!')):
        yield step('-c', 'core.commentchar=' + first, '-c', 'core.commentstring=' + second, 'var', 'GIT_COMMENT_STRING')
        yield step('-c', 'core.commentstring=' + first, '-c', 'core.commentchar=' + second, 'var', 'GIT_COMMENT_STRING')


def invalid_config(r):
    for bad in ('core.commentchar=', 'core.commentstring=two\nlines', 'core.commentchar', 'core.attributesfile'):
        yield step('-c', bad, '-c', 'core.commentchar=;', 'var', 'GIT_EDITOR')
        yield step('-c', bad, 'var', '-lz')


def file_error(r):
    r.write('config', b'[core]\n commentString =\n')
    r.env['GIT_CONFIG_GLOBAL'] = 'config'
    yield step('var', 'GIT_COMMENT_STRING')
    yield step('var', '-z', '-l')
    r.env.pop('GIT_CONFIG_GLOBAL')


def listing(r):
    r.env.update(GIT_ATTR_NOSYSTEM='1', GIT_CONFIG_GLOBAL='./cfg', GIT_EDITOR='first\nsecond')
    r.write('cfg', b'[demo]\n valueless\n empty =\n value = first\n value = second\n')
    for flags in [('-l',), ('-zl',), ('-lz', '--'), ('-l', '--end-of-options')]:
        yield step('-c', 'core.attributesfile=./dir/../rules', 'var', *flags)


def operands(r):
    for flags in [('--end-of-options',), ('--',), ('-zz', '--end-of-options')]:
        yield step('var', *flags, 'GIT_EDITOR', 'GIT_CONFIG_GLOBAL')
    for args in [('GIT_EDITOR', '-l'), ('-z', 'GIT_EDITOR', '--help-all'), ('--', '-h'), ('-', 'GIT_EDITOR')]:
        yield step('var', *args)


def help_options(r):
    for args in [('-h',), ('--help-all',), ('-zh',), ('-l', '-h'), ('-z', '--help'),
                 ('--git-completion-helper',), ('--git-completion-helper-all',)]:
        yield step('var', *args)


def usage(r):
    for args in [(), ('-z',), ('-l', 'GIT_EDITOR'), ('-l', '-'), ('--bogus',), ('-no-list',),
                 ('-lzq',), ('-z\u00e9',), ('-\x01',), ('--no-l',), ('--git-completion-helper', 'GIT_EDITOR')]:
        yield step('var', *args)


cases = {
    'config.vars-global': global_paths,
    'config.vars-xdg': xdg,
    'config.vars-system': system,
    'config.vars-attributes': attributes,
    'config.vars-optional': optional,
    'config.vars-stat-error': invalid_path,
    'config.vars-tilde': tilde,
    'config.vars-comments': comments,
    'config.vars-invalid': invalid_config,
    'config.vars-file-error': file_error,
    'config.vars-list': listing,
    'config.vars-operands': operands,
    'config.vars-help': help_options,
    'config.vars-usage': usage,
}
