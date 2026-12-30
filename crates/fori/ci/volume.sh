#!/usr/bin/env bash
# Give each trial its own filesystem, even after a failed or full previous one.
set -euo pipefail
case ${1:-} in
  kernel) trial=("$SUITE/full_volume.py" --upstream "$FORI_GIT" --fori "$FORI"); log=volume.log ;;
  add|commit|stash) trial=("$SUITE/blob_faults.py" --only "$1"); log=blobs.log ;;
  *) exit 2 ;;
esac

test -d "${VOLUME_LOGS:?}" && test ! -L "$VOLUME_LOGS" || exit 1
log=$VOLUME_LOGS/$log
test ! -L "$log" || exit 1
before=0
if [[ -e $log ]]; then
  test -f "$log" || exit 1
  before=$(wc -c < "$log")
fi
base=$(mktemp -d "$RUNNER_TEMP/volume.XXXXXXXX")
image=$base/image
volume=$base/mount
mounted=false
cleanup() {
  if $mounted; then
    sudo umount "$volume" || exit 1
  fi
  # Never recursively remove a mount point or a directory left by another trial.
  rm -f "$image"
  rmdir "$volume" "$base"
}
mkdir "$volume"
trap cleanup EXIT
truncate -s 64M "$image"
mkfs.ext4 -q -m 0 -b 4096 "$image"
sudo mount -o loop,nodev,nosuid "$image" "$volume"
mounted=true
mountpoint -q "$volume"
sudo chown "$(id -u):$(id -g)" "$volume"
python3 -u "${trial[@]}" --volume "$volume" 2>&1 | tee -a "$log"
after=$(wc -c < "$log")
test "$after" -gt "$before"
