#!/bin/sh
# Installs a build of ori into a prefix, laid out like an installed Git:
#   compat/install.sh <directory with the git binary> <prefix> <upstream build>
# The upstream build only supplies data files: the repository templates.
set -eu

bin=$1 prefix=$2 upstream=$3
mkdir -p "$prefix/bin" "$prefix/libexec/git-core" "$prefix/share/git-core/templates"
# Replace the file instead of writing into it: running processes keep the old one.
cp "$bin/git" "$prefix/bin/git.new"
mv -f "$prefix/bin/git.new" "$prefix/bin/git"
ln -f "$prefix/bin/git" "$prefix/libexec/git-core/git"
cp -R "$upstream/templates/blt/." "$prefix/share/git-core/templates/"

# Programs that others start by their full names.
for name in git-upload-pack git-receive-pack git-upload-archive; do
	ln -f "$prefix/bin/git" "$prefix/bin/$name"
done
"$prefix/bin/git" --list-cmds=builtins | while read -r name; do
	ln -f "$prefix/bin/git" "$prefix/libexec/git-core/git-$name"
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

# Programs that upstream has as shell scripts.
for name in git-merge-octopus git-merge-one-file git-merge-resolve; do
	cp "$bin/$name" "$prefix/libexec/git-core/$name.new"
	mv -f "$prefix/libexec/git-core/$name.new" "$prefix/libexec/git-core/$name"
done
