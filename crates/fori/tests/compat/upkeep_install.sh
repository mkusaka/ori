#!/usr/bin/env bash
# Git embeds its helper and template paths. Never restore a foreign prefix over the local cache.
set -euo pipefail
case ${1:-} in
  '') archive=linked-tools.tgz; client=linked-fori ;;
  --release) archive=release-tools.tgz; client=fori ;;
  *) exit 2 ;;
esac
work=$HOME/fori-work
stage=$(mktemp -d "$RUNNER_TEMP/upkeep.XXXXXXXX")
tar -xzf "$archive" -C "$stage" git-prefix "$client"
[[ -f $stage/$client && ! -L $stage/$client && -x $stage/$client ]]
prefix=$(printf '%s' "$HOME" | git hash-object --stdin)
test ! -L "$work/upstream-install"
if [[ $(<"$stage/git-prefix") != "$prefix" || -e $work/upstream-install ]]; then
  echo 'local_git=true' >> "$GITHUB_OUTPUT"
else
  mkdir -p "$work"
  mkdir "$work/upstream-install"
  tar -xzkf "$archive" -C "$work" upstream-install
fi
echo "FORI=$stage/$client" >> "$GITHUB_ENV"
