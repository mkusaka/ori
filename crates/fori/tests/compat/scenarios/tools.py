from . import step


def browser(r):
    r.setup('config', 'browser.capture.cmd', 'printf "%s\\n" >urls')
    r.setup('config', 'web.browser', 'capture')
    yield step('web--browse', 'https://example.invalid/?a&b', 'a; b', '$(false)')
    r.setup('config', 'browser.capture.cmd', 'exit 17; :')
    yield step('web--browse', '--browser=capture', 'url')


def substitution(r):
    fmt = '$LANG ${LANG} $_x $1 ${bad:-x} $GIT_AUTHOR_NAME'
    yield step('sh-i18n--envsubst', '--variables', fmt)
    yield step('sh-i18n--envsubst', fmt, data=b'$GIT_AUTHOR_NAME\n$PATH ${LANG} $1 ${bad:-x} $\xff')


def correction(r):
    r.setup('config', 'alias.recordexample', '!printf "%s\\n" >result')
    yield step('-c', 'help.autocorrect=never', 'recordexmaple', 'not run')
    yield step('-c', 'help.autocorrect=immediate', 'recordexmaple', 'safe; argument')


def reports(r):
    # The editor keeps the questionnaire, not host- and build-dependent diagnostics.
    r.env['GIT_EDITOR'] = 'f() { sed \'/^\\[System Info\\]/,$d\' "$1" >questions && cat questions >"$1"; }; f'
    yield step('bugreport', '-o', 'reports', '-s', 'fixture')
    yield step('bugreport', '-o', 'reports', '-s', 'fixture')
    yield step('bugreport', '--no-suffix')
    yield step('diagnose', '--mode=invalid', '-o', 'unused')
    # Verify the archive before the configured editor discards machine-specific data.
    r.env['GIT_EDITOR'] = ('f() { z=git-diagnostics-check.zip; '
                           'unzip -p "$z" .git/HEAD >"$1" && '
                           'unzip -p "$z" objects-local.txt | grep "^Total:" >>"$1" && rm "$z"; }; f')
    yield step('bugreport', '--diagnose=all', '-s', 'check')


def diff_paths(r):
    r.write('dir/with spaces.txt', b'first\n')
    r.setup('add', 'dir')
    r.setup('commit', '-qm', 'base')
    r.write('dir/with spaces.txt', b'second\n')
    r.setup('config', 'difftool.probe.cmd',
            'printf "%s\\n" "${LOCAL##*/}" "$REMOTE" "$MERGED" >seen; cat "$LOCAL" "$REMOTE" >>seen')
    yield step('difftool', '-y', '-t', 'probe')


cases = {'tools.browser': browser, 'tools.substitution': substitution, 'tools.correction': correction,
         'tools.reports': reports, 'tools.diff-paths': diff_paths}
