#!/bin/sh
# The steps of .github/workflows/proofs.yml:
#   ci.sh list|shares|libraries|run I/N
# IDS names optional proofs. Empty IDS and BEFORE run everything, including on grouped pushes.
# Set BEFORE locally to compare against a known base, not a potentially skipped pending push.
set -eu
cd "$(dirname "$0")/../.."

run() {
	# A list.
	# shellcheck disable=SC2086
	set -- "$@" ${IDS-}
	if test -n "${BEFORE-}"; then
		# The history is not there, and a new branch has no commit before.
		git cat-file -e "$BEFORE^{commit}" 2>/dev/null || git fetch -q --depth=1 origin "$BEFORE" || BEFORE=HEAD^
		set -- --changed "$BEFORE" "$@"
	fi
	python3 -B compat/verify/run.py "$@"
}

case $1 in
list) run --list ;;
# About 20 minutes of proofs for each machine, which needs some minutes to compile.
shares)
	# Only the matrix may reach stdout.
	python3 -B -m unittest discover -s compat/verify -p test_rounds.py >&2
	run --shares 1200 ;;
# As for the build. Kani makes no program, but the build scripts look for them.
libraries)
	# Standalone roots read source modules directly, without Cargo or build scripts.
	if test -n "${SHARE-}"; then
		tools=$(run --share "$SHARE" --list-tools)
		case " $tools " in *" kani "*) ;; *) exit 0 ;; esac
	fi
	sudo apt-get update -q
	sudo apt-get install -q -y --no-install-recommends pkg-config libcurl4-openssl-dev libexpat1-dev libpcre2-dev zlib1g-dev ;;
# One hour for each harness, and what the machine has without the system.
run)
	case " $(run --share "$2" --list-tools) " in
		*" miri "*) sh compat/verify/tools.sh --miri ;;
	esac
	run --timeout 3600 --memory 14.5 --share "$2" --results "results-${2%/*}.tsv" ;;
esac
