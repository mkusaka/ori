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
	# Expose only the static PCRE2 archive to -lpcre2-8, not a builder's dylib directory.
	pcre=$(brew --prefix pcre2)
	mkdir -p "$dst/portable-pcre2"
	cp "$pcre/lib/libpcre2-8.a" "$dst/portable-pcre2/"
	cat >>"$dst/config.mak" <<EOF
NO_HOMEBREW = YesPlease
NO_GETTEXT = YesPlease
CURL_CONFIG = /usr/bin/curl-config
CURL_LDFLAGS = -lcurl
CFLAGS += -I$pcre/include
LDFLAGS += -L$dst/portable-pcre2
EOF
fi

jobs=$(getconf _NPROCESSORS_ONLN)
unset GIT_DIR GIT_WORK_TREE CARGO_TARGET_DIR || :
make -C "$dst" -j"$jobs" all
make -C "$dst/t" -j"$jobs" unit-tests 2>/dev/null || :
if test "$(uname -s)" = Darwin
then
	python3 -B "$here/mac_libraries.py" "$dst/git"
fi
"$dst/git" version --build-options | tee "$dst/build-options.txt"
