#!/usr/bin/env bash
# Git embeds its helper and template paths. Never restore a foreign prefix over the local cache.
set -euo pipefail
work=$HOME/fori-work
stage=$(mktemp -d "$RUNNER_TEMP/upkeep.XXXXXXXX")
tar -xzf linked-tools.tgz -C "$stage" git-prefix linked-fori
test -x "$stage/linked-fori"
echo "FORI=$stage/linked-fori" >> "$GITHUB_ENV"
prefix=$(printf '%s' "$HOME" | git hash-object --stdin)
test ! -L "$work/upstream-install"
if [[ $(<"$stage/git-prefix") != "$prefix" || -e $work/upstream-install ]]; then
  echo 'local_git=true' >> "$GITHUB_OUTPUT"
else
  mkdir -p "$work"
  mkdir "$work/upstream-install"
  tar -xzkf linked-tools.tgz -C "$work" upstream-install
fi
