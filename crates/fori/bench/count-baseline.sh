#!/usr/bin/env bash
# Resolve each panel independently; an older scheduled run may have the only copy.
set -euo pipefail
out=${1:?output directory required}
repo="repos/${GITHUB_REPOSITORY:?}"
mkdir "$out"
jq -r '.[].id' <<< "${SHARDS:?}" > "$out/shards"
shards=()
while read -r shard; do
    [[ $shard =~ ^[a-zA-Z0-9_-]+$ ]]
    shards+=("$shard")
done < "$out/shards"

parent=$(git rev-parse HEAD^1)
head=$(git rev-parse HEAD)
# The regular main artifacts are from scheduled runs; on-demand panels have
# distinct names and need not contain the full set of operations.
runs=$(gh api --paginate "$repo/actions/workflows/fori.yml/runs?branch=main&event=schedule&per_page=100" \
    --jq '.workflow_runs[] | [.head_sha, .id] | @tsv')
main=$(git rev-list --first-parent refs/remotes/origin/main)
# Rank by main history, not run creation time (reruns can finish out of order).
ranked=$(awk 'NR == FNR { runs[$1] = runs[$1] " " $2; next } { if ($1 in runs) print $1 runs[$1] }' \
    <(printf '%s\n' "$runs") <(printf '%s\n' "$main"))
while read -r sha candidates; do
    [[ -n $sha && $sha != "$head" ]] || continue
    git merge-base --is-ancestor "$sha" "$head" || continue
    read -ra ids <<< "$candidates"
    for run in "${ids[@]}"; do
        names=$(gh api --paginate "$repo/actions/runs/$run/artifacts?per_page=100" \
            --jq '.artifacts[] | select(.expired == false) | .name')
        missing=0
        for shard in "${shards[@]}"; do
            [[ ! -f $out/$shard/counts.json ]] || continue
            name="counts-$shard-$sha"
            if grep -Fxq -- "$name" <<< "$names"; then
                gh run download "$run" -n "$name" -D "$out/$shard"
                test -f "$out/$shard/counts.json"
                printf '%s %s (main)\n' "$shard" "$sha"
            else
                missing=1
            fi
        done
        [[ $missing != 0 ]] || exit 0
    done
done <<< "$ranked"

for shard in "${shards[@]}"; do
    [[ ! -f $out/$shard/counts.json ]] || continue
    name="counts-$shard-$parent"
    run=$(gh api "$repo/actions/artifacts?name=$name" \
        --jq '[.artifacts[] | select(.expired == false)][0].workflow_run.id // empty')
    if [[ -n $run ]]; then
        gh run download "$run" -n "$name" -D "$out/$shard"
        test -f "$out/$shard/counts.json"
        printf '%s %s (parent)\n' "$shard" "$parent"
    fi
done
