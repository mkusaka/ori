#!/usr/bin/env bash
# Git embeds its helper and template paths. Never restore a foreign prefix over the local cache.
set -euo pipefail
case ${1:-} in
  ''|--pack-linked) archive=linked-tools.tgz; client=linked-fori ;;
  --release|--pack-release) archive=release-tools.tgz; client=fori ;;
  *) exit 2 ;;
esac
work=$HOME/fori-work
stage=$(mktemp -d "$RUNNER_TEMP/upkeep.XXXXXXXX")
# Darwin's Git also depends on the local package manager's libraries.
local_git=false
if [[ $client == linked-fori && ${UPKEEP_SYSTEM:-Linux} == Darwin ]]; then
  local_git=true
fi
if [[ ${1:-} == --pack-* ]]; then
  [[ -f $FORI && -x $FORI ]] || exit 1
  cp -L "$FORI" "$stage/$client"
  members=(-C "$stage" "$client")
  if ! $local_git; then
    printf '%s' "$HOME" | git hash-object --stdin > "$stage/git-prefix"
    members=(-C "$stage" git-prefix "$client" -C "$work" upstream-install)
  fi
  [[ ! -e $archive && ! -L $archive ]] || exit 1
  set -o noclobber
  tar -czf - "${members[@]}" > "$archive"
  exit 0
fi
if $local_git; then
  tar -xzf "$archive" -C "$stage" "$client"
else
  tar -xzf "$archive" -C "$stage" git-prefix "$client"
  prefix=$(printf '%s' "$HOME" | git hash-object --stdin)
  [[ $(<"$stage/git-prefix") == "$prefix" ]] || local_git=true
fi
[[ -f $stage/$client && ! -L $stage/$client && -x $stage/$client ]] || exit 1
test ! -L "$work/upstream-install"
if $local_git || [[ -e $work/upstream-install ]]; then
  echo 'local_git=true' >> "$GITHUB_OUTPUT"
else
  mkdir -p "$work"
  mkdir "$work/upstream-install"
  tar -xzkf "$archive" -C "$work" upstream-install
fi
echo "FORI=$stage/$client" >> "$GITHUB_ENV"
