#!/usr/bin/env bash
# Keep relative reduction paths replayable, but never collect from the checkout.
set -euo pipefail
suite=$PWD/${SUITE:?}
args=(--upstream "$FORI_GIT" --fori "$FORI")
case $1 in
  kills)
    args+=(--kind "$2" --seed 3001)
    python3 "$suite/faults.py" "${args[@]}" --controls
    trial=("$suite/faults.py" "${args[@]}" --sample 250)
    ;;
  effects)
    read -ra names <<< "$WRITERS"
    ((${#names[@]})) || exit 1
    trial=("$suite/faults.py" "${args[@]}" --effects "${names[@]}")
    ;;
  series)
    [[ $3 =~ ^(0|[1-9][0-9]{0,4})$ && $4 =~ ^([1-9]|[1-5][0-9]|60)$ ]] || exit 2
    python3 "$suite/sequences.py" "${args[@]}" --kind "$2" --controls
    trial=("$suite/mixed_jobs.py" --kind "$2" --seed "$3" --count "$4")
    ;;
  *) exit 2 ;;
esac

dir=$(mktemp -d "$RUNNER_TEMP/mixed.XXXXXXXX")
cd "$dir" || exit 1
echo "dir=$dir" >> "$GITHUB_OUTPUT"
python3 -u "${trial[@]}" 2>&1 | tee run.log
test -s run.log
case $1 in
  kills) python3 -B "$suite/mixed_receipts.py" . "$2" 3001 ;;
  series)
    for ((seed=$3; seed < $3 + $4; seed++)); do
      test -s "series-$seed.log"
      test -s "mixed-failures/$2-$seed.full.refs.jsonl.gz"
    done
    ;;
esac
