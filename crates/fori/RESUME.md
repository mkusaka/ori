# Resume fori on a fresh clone

Start at the repository root on macOS or Linux. [HANDOFF.md](HANDOFF.md) lists the open work. The previous machine’s `.work/` directory, Ohm toolchain, agent sessions and build caches are optional. Never copy PIDs, sockets or credentials.

## Build and smoke test

Use Bash, Git, Python 3.9+, a native build toolchain and rustup. For the upstream build, install the platform dependencies listed in [ci/upstream.sh](ci/upstream.sh). That script expects an Actions runner. Use the commands below locally.

```bash
set -e
export RUSTUP_TOOLCHAIN=1.100.1
rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --component rustfmt,clippy
(
  cd crates/fori
  python3 check_commands.py
  python3 ci/check.py
  cargo fmt --all --check
  cargo build --locked -p fori
)
host=$(rustc -vV | awk '/^host:/ {print $2}')
export FORI_BINARY="$PWD/crates/fori/target/$host/debug/fori"
"$FORI_BINARY" version
```

For comparisons use Git 2.98.0. Set `FORI_GIT` to an existing installation's absolute executable path or build it once outside the checkout. Keep the same shell. The [build script](../../compat/upstream/build.sh) verifies the tag against [BASE](../../compat/upstream/BASE).

```bash
export ORI_WORK=$(mktemp -d /tmp/fori-oracle.XXXXXXXX)
export ORI_GIT_SRC="$ORI_WORK/git-src"
. compat/upstream/BASE
git clone --depth=1 --branch "$tag" https://github.com/git/git "$ORI_GIT_SRC"
bash compat/upstream/build.sh
make -C "$ORI_WORK/upstream" -j2 install
export FORI_GIT="$ORI_WORK/upstream-install/bin/git"
```

```bash
"$FORI_GIT" version
python3 crates/fori/tests/compat/run.py --upstream "$FORI_GIT" \
  --fori "$FORI_BINARY" --jobs 2 --filter '^first$'
```

Expect four comparisons, one for each hash and reference backend. The temporary install lasts until cleanup. Save its path or install in a persistent writable directory. A shallow source clone cannot run the optional full-history tests. See [BUILD.md](BUILD.md) for release and dynamic builds.

## Start new workers

Claude Code coordinates from the root of the same checkout. Check `git status -sb` and `pi --help` first. Use the new machine’s configured model and authentication. Assign each worker a goal, owned paths, checks and a stop condition. Example for one read-only investigation with headless pi:

```bash
tasks=$(mktemp -d /tmp/fori-tasks.XXXXXXXX)
pi -p --session-dir "$tasks/mixed" \
  'Read crates/fori/HANDOFF.md and STATUS.md. Inspect tests/compat/overlap.py under crates/fori for the three missed control stops. Report evidence and a Linux reproduction plan. Do not edit, commit or push. Stop after reporting.' \
  >"$tasks/mixed.log" 2>&1 &
worker=$!
wait "$worker" || tail -50 "$tasks/mixed.log"
cat "$tasks/mixed.log"
```

For independent jobs use separate session directories and logs. With pi-aim and pi-steer-inbox installed, use `--goal-file` and a unique `PI_STEER_INBOX_DIR` per worker. Verify each worker received its instructions. Check the process and final log because an active goal can restart work. No extension is required for a one-shot task.

Keep mixed tests, ref migration, pack maintenance, rebase and HTTP in separate lanes. Coordinate shared files before edits. Workers report changed paths, checks and remaining gaps. Only the lead edits shared manifests, commits or pushes. Review the diff and run the fast checks above, then from crates/fori run `cargo clippy --locked --workspace --all-targets -- -D warnings` and `cargo test --locked -p fori-odb` (select the affected packages). Check workflow changes with actionlint. Stage explicit paths and verify the final tree still matches what was tested.

## CI backlog

These 18 request names were local notes on December 29, not evidence of runs. Check GitHub for newer results and deduplicate official runs on the same commit.

- Safety and compatibility: `mixed-effects-2`, `check-nested-2`, `upkeep-7`, `search-exact-7`.
- Official suite: `official-patches-1`, `official-sequence-1`, `official-tools-1`.
- Profiles: `profile-upkeep-deltas-2`, `profile-daily-1`, `profile-http-1`, `profile-look-diff-2`, `profile-names-1`, `profile-notes-graph-2`, `profile-sequence-3`, `profile-start-layout-arm-2`, `profile-start-order-1`, `profile-streams-3`, `profile-transfer-2`.

For an authorized run inspect the matching [workflow](../../.github/workflows), fetch main and use an unused branch name matching its trigger. Example for the lead:

```bash
git fetch origin main
branch=fori-ci/mixed-effects-2
git ls-remote origin "refs/heads/$branch"
# Only if absent, with the intended changes already on origin/main
git push origin "origin/main:refs/heads/$branch"
gh run list --branch "$branch" --json databaseId,headSha,status,conclusion
```

Check individual jobs and logs even while a run is queued. Record commit, platform, hash, backend, native passes, assisted passes and failures separately.
