#!/usr/bin/env bash
# Same-run clients can move between pools, but Git embeds its install prefix.
set -euo pipefail
work=$HOME/fori-work
archive=$2
platform=$(uname -sm)
prefix=$(printf '%s' "$HOME" | git hash-object --stdin)
archive_digest() {
  test -f "$archive" && test ! -L "$archive" || exit 1
  local sum
  sum=$(shasum -a 256 < "$archive")
  digest=${sum%% *}
  [[ $digest =~ ^[0-9a-f]{64}$ ]] || exit 1
  printf 'Transfer SHA-256: %s  %s\n' "$digest" "${archive##*/}"
}
case $1 in
  pack)
    shift 2
    test -x "$work/upstream-install/bin/git"
    stage=$(mktemp -d "$RUNNER_TEMP/transfer.XXXXXXXX")
    printf '%s\n' "$platform" "$prefix" > "$stage/client-origin"
    [[ ! -e $archive && ! -L $archive ]] || exit 1
    set -o noclobber
    tar -cf - -C "$stage" client-origin -C "$work" upstream-install "$@" > "$archive"
    archive_digest
    echo "transfer=$digest" >> "$GITHUB_OUTPUT"
    ;;
  restore|restore-sequence)
    archive_digest
    if [[ $digest != "${FORI_TRANSFER_SHA256:-}" ]]; then
      echo 'Transfer does not match the producer output' >&2
      exit 1
    fi
    origin=$(tar -xOf "$archive" client-origin)
    if [[ ${origin%%$'\n'*} != "$platform" ]]; then
      echo 'Client platform changed; rebuild the producer on the selected platform.' >&2
      exit 1
    fi
    producer=${origin#*$'\n'}
    [[ $producer =~ ^[0-9a-f]{40}$ || $producer =~ ^[0-9a-f]{64}$ ]] || exit 1
    # A fresh directory also avoids silently retaining stale files with BSD tar -k.
    mkdir "$work"
    if [[ $producer == "$prefix" ]]; then
      tar -xf "$archive" -C "$work"
      test -x "$work/upstream-install/bin/git"
    else
      echo 'Git install prefix changed; building the pinned Git locally.'
      tar --exclude=upstream-install -xf "$archive" -C "$work"
      [[ ! -e $work/upstream-install && ! -L $work/upstream-install ]] || exit 1
    fi
    # Sequence shards already have their runtime dependencies on a matching image.
    if [[ $1 != restore-sequence || $producer != "$prefix" ]]; then
      bash crates/fori/ci/upstream.sh
    fi
    if [[ $1 == restore-sequence ]]; then
      bash crates/fori/ci/upstream.sh --verify
    fi
    ;;
  *) exit 2 ;;
esac
