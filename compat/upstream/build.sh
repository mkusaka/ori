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
	# NO_GETTEXT also disables Git's HTTP language fallback. Keep it with static libintl.
	pcre=$(brew --prefix pcre2)
	intl=$(brew --prefix gettext)
	mkdir -p "$dst/portable-libs"
	cp "$pcre/lib/libpcre2-8.a" "$intl/lib/libintl.a" "$dst/portable-libs/"
	cat >>"$dst/config.mak" <<EOF
NO_HOMEBREW = YesPlease
MSGFMT = $intl/bin/msgfmt
CURL_CONFIG = /usr/bin/curl-config
CURL_LDFLAGS = -lcurl
LDFLAGS += -L$dst/portable-libs -framework CoreFoundation
EOF
	# gitcore uses Darwin iconv. Only fori needs GNU Shift-JIS (keep -liconv for libintl).
	if test "${1:-}" = --fori
	then
		iconv=$(brew --prefix libiconv)
		cat >>"$dst/config.mak" <<EOF
HAS_GOOD_LIBICONV = YesPlease
CFLAGS += -I$iconv/include
EXTLIBS += $iconv/lib/libiconv.a
EOF
	fi
	echo "CFLAGS += -I$pcre/include -I$intl/include" >>"$dst/config.mak"
fi

jobs=$(getconf _NPROCESSORS_ONLN)
unset GIT_DIR GIT_WORK_TREE CARGO_TARGET_DIR || :
make -C "$dst" -j"$jobs" all
make -C "$dst/t" -j"$jobs" unit-tests 2>/dev/null || :
if test "$(uname -s)" = Darwin
then
	python3 -B "$here/mac_libraries.py" "$dst/git"
	if test "${1:-}" = --fori
	then
		python3 -B "$here/mac_iconv.py" "$dst/git"
	else
		python3 -B "$here/mac_iconv.py" "$dst/git" --system
	fi
	python3 -B "$here/mac_libraries.py" "$dst/git-remote-http"
	python3 -B "$here/mac_http.py" "$dst/git-remote-http"
fi
"$dst/git" version --build-options | tee "$dst/build-options.txt"
