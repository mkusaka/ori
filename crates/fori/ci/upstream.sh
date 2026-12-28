#!/usr/bin/env bash
# Dependencies also have to be present when the binary cache hits.
set -euo pipefail
. compat/upstream/BASE
if [[ ${1:-} == --verify ]]; then
  "$FORI_GIT" version --build-options
  [[ $("$FORI_GIT" version) == "git version ${tag#v}"* ]]
  exit
fi
if [[ $OSTYPE == darwin* ]]; then
  for dep in gettext pcre2 openssl@3; do
    brew list --versions "$dep" || brew install "$dep"
  done
else
  sudo apt-get update -qq
  sudo apt-get install -y libcurl4-openssl-dev libexpat1-dev libpcre2-dev libssl-dev gettext strace valgrind linux-tools-common linux-tools-generic
fi
export ORI_WORK="$PWD/.work" ORI_GIT_SRC="$RUNNER_TEMP/git-src"
if [[ ! -x $FORI_GIT ]]; then
  git clone --depth=1 --branch "$tag" https://github.com/git/git "$ORI_GIT_SRC"
  # build.sh verifies the commit and sets -O2 and USE_LIBPCRE2.
  bash compat/upstream/build.sh
  make -C "$ORI_WORK/upstream" -j2 install
fi
"$FORI_GIT" version --build-options
