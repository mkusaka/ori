#!/bin/sh
# Export the pinned upstream commit into .work/ and build it reproducibly.
# The source checkout ($ORI_GIT_SRC) is only ever read.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
. "$here/BASE"
src=${ORI_GIT_SRC:-$HOME/src/github.com/git/git}
work=${ORI_WORK:-$root/.work}
dst=$work/upstream

got=$(git -C "$src" rev-parse "$tag^{commit}")
test "$got" = "$commit" || { echo >&2 "base mismatch: $got != $commit"; exit 1; }

if ! test -f "$dst/.exported-$commit"
then
	test ! -e "$dst" || { echo >&2 "$dst exists but is not $commit; remove it first"; exit 1; }
	mkdir -p "$dst"
	git -C "$src" archive "$commit" | tar -xf - -C "$dst"
	: >"$dst/.exported-$commit"
fi

cat >"$dst/config.mak" <<EOF
prefix = $work/upstream-install
CFLAGS = -O2 -g -Wall
USE_LIBPCRE2 = YesPlease
GIT_BUILT_FROM_COMMIT = $commit
DEFAULT_TEST_TARGET = prove
EOF
if test "$(uname -s)" = Darwin
then
	brew=$(brew --prefix)
	cat >>"$dst/config.mak" <<EOF
CFLAGS += -I$brew/include -I$brew/opt/openssl@3/include
LDFLAGS += -L$brew/lib -L$brew/opt/openssl@3/lib
EOF
fi

jobs=$(getconf _NPROCESSORS_ONLN)
unset GIT_DIR GIT_WORK_TREE CARGO_TARGET_DIR || :
make -C "$dst" -j"$jobs" all
make -C "$dst/t" -j"$jobs" unit-tests 2>/dev/null || :
"$dst/git" version --build-options | tee "$dst/build-options.txt"
