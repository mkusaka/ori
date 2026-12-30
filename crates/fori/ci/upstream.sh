#!/usr/bin/env bash
# Dependencies also have to be present when the binary cache hits.
set -euo pipefail
. compat/upstream/BASE
# Not below the checkout: cargo would take the crate of upstream for a part of the workspace of ori.
export ORI_WORK="$HOME/fori-work" ORI_GIT_SRC="$RUNNER_TEMP/git-src"
FORI_GIT=$ORI_WORK/upstream-install/bin/git
verify() {
  local helpers version
  if [[ $OSTYPE == darwin* ]]; then
    python3 -B compat/upstream/mac_libraries.py "$FORI_GIT"
  fi
  "$FORI_GIT" version --build-options
  version=$("$FORI_GIT" version)
  if [[ $version != "git version ${tag#v}" ]]; then
    echo "Expected Git ${tag#v}, got $version" >&2
    exit 1
  fi
  helpers=$("$FORI_GIT" --exec-path)
  if [[ ! $helpers -ef $ORI_WORK/upstream-install/libexec/git-core || ! -x $helpers/git-submodule || ! -x $helpers/git-http-backend ]]; then
    echo 'The Git helper directory does not match this installation.' >&2
    exit 1
  fi
  if [[ ! -f $ORI_WORK/upstream-install/share/git-core/templates/info/exclude ]]; then
    echo 'The Git installation is missing its info template.' >&2
    exit 1
  fi
  if [[ $OSTYPE == darwin* ]]; then
    python3 -B compat/upstream/mac_iconv.py "$FORI_GIT"
    python3 -B compat/upstream/mac_libraries.py "$helpers/git-remote-http"
    python3 -B compat/upstream/mac_http.py "$helpers/git-remote-http"
  fi
}
if [[ ${1:-} == --verify ]]; then
  verify
  exit
fi
if [[ $OSTYPE == darwin* ]]; then
  # The oracle uses static PCRE2, libintl and GNU libiconv; TLS fixtures use the OpenSSL command.
  for dep in pcre2 gettext libiconv openssl@3; do
    brew list --versions "$dep" || brew install "$dep"
  done
else
  packages=(libcurl4-openssl-dev libexpat1-dev libpcre2-dev libssl-dev gettext strace)
  # Direct callers include instruction counts and the static metrics fallback.
  if [[ ${FORI_FUNCTIONAL_ONLY:-} != true ]]; then
    packages+=(valgrind linux-tools-common linux-tools-generic)
  fi
  sudo apt-get update -qq
  echo "Installing Linux dependencies: ${packages[*]}"
  sudo apt-get install -y "${packages[@]}"
  echo 'Linux dependencies installed'
fi
if [[ ! -x $FORI_GIT ]]; then
  git clone --quiet --no-progress --depth=1 --branch "$tag" https://github.com/git/git "$ORI_GIT_SRC"
  # build.sh verifies the commit and sets -O2 and USE_LIBPCRE2.
  bash compat/upstream/build.sh --fori
  make -C "$ORI_WORK/upstream" -j2 install
fi
verify
echo "FORI_GIT=$FORI_GIT" >>"$GITHUB_ENV"
