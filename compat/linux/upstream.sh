# Sourced by lane.sh: builds upstream in the container, with $src, $tag, $commit and in_container() of it.
# The cache of the workflows has the image and this build. Its key is made of this file, Dockerfile and ../upstream/BASE; what else would
# change them (the packing in ci.sh, the call of docker in lane.sh) needs another number in the key.
got=$(git -C "$src" rev-parse "$tag^{commit}")
test "$got" = "$commit" || die "base mismatch: $got != $commit"
in_container none 'test ! -e .work/upstream && mkdir -p .work/upstream' || die "upstream was already built"
git -C "$src" archive "$commit" | in_container none 'tar -xf - -C .work/upstream'
in_container none '
	cd .work/upstream
	: >".exported-$1"
	cat >config.mak <<-EOF
	prefix = /ori/.work/upstream-install
	CFLAGS = -O2 -g -Wall
	USE_LIBPCRE2 = YesPlease
	GIT_BUILT_FROM_COMMIT = $1
	DEFAULT_TEST_TARGET = prove
	EOF
	make -j"$JOBS" all
	make -C t -j"$JOBS" unit-tests
	./git version --build-options | tee build-options.txt' "$commit"
