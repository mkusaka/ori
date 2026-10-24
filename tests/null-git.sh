#!/bin/sh
# Noise-floor candidate for tests/upstream.py: just enough Git for test-lib to
# create its trash repository. Upstream tests that still pass with this as
# `git` do not exercise ori, so they are subtracted from ori's score.
case "$1" in
--exec-path) dirname "$0"; exit 0 ;;
version | --version) echo "git version 2.56.0.null"; exit 0 ;;
init) exec "${ORI_NULL_REAL:?}" "$@" ;;
esac
echo "fatal: null candidate does not implement '$1'" >&2
exit 128
