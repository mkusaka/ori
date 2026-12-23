#!/bin/sh
# Installs a build of ori into a prefix, laid out like an installed Git:
#   compat/install.sh <directory with the git binary> <prefix>
# SHELL_PATH, PERL_PATH, DIFF and PAGER_ENV can be set as for upstream's Makefile.
set -eu

bin=$1 prefix=$2
source=$(cd "$(dirname "$0")/.." && pwd)
SHELL_PATH=${SHELL_PATH-/bin/sh} PERL_PATH=${PERL_PATH-/usr/bin/perl}
DIFF=${DIFF-diff} PAGER_ENV=${PAGER_ENV-LESS=FRX LV=-c}
core=$prefix/libexec/git-core templates=$prefix/share/git-core/templates
umask 022
mkdir -p "$prefix/bin" "$core/mergetools" "$templates/hooks" "$templates/info"
localedir=$(cd "$prefix" && pwd)/share/locale

# Replace the file instead of writing into it: running processes keep the old one.
cp "$bin/git" "$prefix/bin/git.new"
mv -f "$prefix/bin/git.new" "$prefix/bin/git"
ln -f "$prefix/bin/git" "$core/git"

# As tools/generate-script.sh and templates/Makefile of upstream do. There is no
# translation, so USE_GETTEXT_SCHEME is empty.
substitute() {
	sed -e "1s|#!.*/sh|#!$SHELL_PATH|" \
	    -e "s|@SHELL_PATH@|$SHELL_PATH|" \
	    -e "s|@DIFF@|$DIFF|" \
	    -e "s|@LOCALEDIR@|$localedir|g" \
	    -e "s/@USE_GETTEXT_SCHEME@//g" \
	    -e '/^# @BROKEN_PATH_FIX@$/d' \
	    -e "s|@PERL_PATH@|$PERL_PATH|g" \
	    -e "s|@PAGER_ENV@|$PAGER_ENV|g" \
	    "$1" >"$2.new"
	if test -x "$1"; then chmod 755 "$2.new"; else chmod 644 "$2.new"; fi
	mv -f "$2.new" "$2"
}
for script in "$source"/scripts/git-*.sh; do
	name=$(basename "$script" .sh)
	substitute "$script" "$core/$name"
	case $name in
	git-mergetool--lib | git-sh-i18n | git-sh-setup) chmod 644 "$core/$name" ;; # only sourced
	*) chmod 755 "$core/$name" ;;
	esac
done
for tool in "$source"/scripts/mergetools/*; do
	substitute "$tool" "$core/mergetools/$(basename "$tool")"
done
for file in description info/exclude $(cd "$source/templates" && echo hooks/*.sample); do
	substitute "$source/templates/$file" "$templates/$file"
done

# Programs that others start by their full names.
for name in git-upload-pack git-receive-pack git-upload-archive; do
	ln -f "$prefix/bin/git" "$prefix/bin/$name"
done
# This one is a script in upstream, so it is not in the list of builtins.
ln -f "$prefix/bin/git" "$prefix/libexec/git-core/git-submodule"
"$prefix/bin/git" --list-cmds=builtins | while read -r name; do
	ln -f "$prefix/bin/git" "$core/git-$name"
done

# Programs that upstream has as shell scripts.
for name in git-merge-octopus git-merge-one-file git-merge-resolve; do
	cp "$bin/$name" "$prefix/libexec/git-core/$name.new"
	mv -f "$prefix/libexec/git-core/$name.new" "$prefix/libexec/git-core/$name"
done

# Programs of their own.
for name in git-daemon git-http-backend git-http-fetch git-http-push git-imap-send git-remote-http git-sh-i18n--envsubst git-shell; do
	cp "$bin/$name" "$prefix/libexec/git-core/$name.new"
	mv -f "$prefix/libexec/git-core/$name.new" "$prefix/libexec/git-core/$name"
done
ln -f "$prefix/libexec/git-core/git-shell" "$prefix/bin/git-shell"
for name in git-remote-https git-remote-ftp git-remote-ftps; do
	ln -f "$prefix/libexec/git-core/git-remote-http" "$prefix/libexec/git-core/$name"
done
