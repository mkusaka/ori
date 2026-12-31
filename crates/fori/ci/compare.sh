#!/usr/bin/env bash
set -eu
script=crates/fori/tests/compat/$1.py
if [[ ! -f $script ]]; then
  echo "::error::Missing comparison script: $script" >&2
  exit 1
fi
rc=0
if [[ $1 == controls ]]; then
  python3 "$script" --upstream "$FORI_GIT" > controls.txt || rc=$?
  { echo '### Controls'; echo '```'; head -c 8000 controls.txt; echo; echo '```'; } >> "$GITHUB_STEP_SUMMARY"
  exit "$rc"
fi
# An interrupted invocation must not upload stale results from the checkout.
report=run.json
if [[ -n ${GITHUB_OUTPUT:-} ]]; then
  report=$(mktemp -d "$RUNNER_TEMP/compat.XXXXXXXX")/run.json
  echo "report=$report" >> "$GITHUB_OUTPUT"
fi
panel=(--filter "${FORI_FILTER:-}" --part "${FORI_PART:-0}" --parts "${FORI_PARTS:-2}" --timings)
python3 "$script" --upstream "${FORI_GIT%/bin/git}" --fori "$FORI" --jobs "$(getconf _NPROCESSORS_ONLN)" --kinds "$2" "${panel[@]}" --json "$report" || rc=$?
if [[ ! -s $report ]]; then
  echo '::error::No compatibility report produced' >&2
  if ((rc != 0)); then exit "$rc"; fi
  exit 1
fi
args=("$report" "$2" "${panel[@]}")
if [[ $FORI -ef $FORI_GIT ]]; then
  args+=(--self-test)
fi
python3 -B crates/fori/tests/compat/results.py "${args[@]}" >> "$GITHUB_STEP_SUMMARY" || {
  if ((rc == 0)); then rc=1; fi
}
exit "$rc"
