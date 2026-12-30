#!/usr/bin/env bash
# Keep the expected hash outside the artifact. A static build publishes two tars.
set -euo pipefail
mode=$1
archive=$2
case $mode in
  pack)
    output=$3
    shift 3
    [[ $output == transfer || $output == client ]] || exit 2
    [[ ! -e $archive && ! -L $archive ]] || exit 1
    set -o noclobber
    tar -cf - "$@" > "$archive"
    if [[ ${RUNNER_OS:-} == macOS ]]; then
      python3 -B "$(dirname "$0")/../../../compat/upstream/mac_libraries.py" --archive "$archive"
    fi
    ;;
  verify) ;;
  *) exit 2 ;;
esac
test -f "$archive" && test ! -L "$archive" || exit 1
sum=$(shasum -a 256 < "$archive")
digest=${sum%% *}
[[ $digest =~ ^[0-9a-f]{64}$ ]] || exit 1
printf 'Transfer SHA-256: %s  %s\n' "$digest" "${archive##*/}"
if [[ $mode == pack ]]; then
  echo "$output=$digest" >> "$GITHUB_OUTPUT"
elif [[ $digest != "${3:-}" ]]; then
  echo 'Transfer does not match the producer output' >&2
  exit 1
fi
