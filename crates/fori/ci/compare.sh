#!/usr/bin/env bash
set -eu
script=crates/fori/tests/compat/$1.py
if [[ ! -f $script ]]; then
  echo "::notice::$script not present yet"
  exit 0
fi
rc=0
if [[ $1 == controls ]]; then
  python3 "$script" --upstream "$FORI_GIT" > controls.txt || rc=$?
  { echo '### Controls'; echo '```'; head -c 8000 controls.txt; echo; echo '```'; } >> "$GITHUB_STEP_SUMMARY"
  exit "$rc"
fi
python3 "$script" --upstream "${FORI_GIT%/bin/git}" --fori "$FORI" --jobs "$(getconf _NPROCESSORS_ONLN)" --kinds "$2" --filter "${FORI_FILTER:-}" --json "$1.json" || rc=$?
python3 - "$1.json" >> "$GITHUB_STEP_SUMMARY" <<'PY'
import collections,json,sys
rows=json.load(open(sys.argv[1]))
print('###',sys.argv[1])
if isinstance(rows,list):
    print(dict(collections.Counter(r['result'] for r in rows)))
else:
    print(json.dumps(rows)[:2000])
PY
exit "$rc"
