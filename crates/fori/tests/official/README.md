# Git's own tests against fori

From the repository root with the pinned Git 2.98.0 build and a built fori:

```sh
d=crates/fori/tests/official
w=$(mktemp -d)
cargo rustc --manifest-path crates/fori/Cargo.toml --locked -p fori-core --example official-wrapper -- -Dwarnings
cp "$CARGO_TARGET_DIR/debug/examples/official-wrapper" "$w/git"
python3 -B "$d/controls.py" "$w/git" .work/upstream
python3 "$d/run.py" --wrapper "$w/git" --fori "$CARGO_TARGET_DIR/debug/fori" --out "$w/results" t2200
```

### Known trace difference

In `t0213.2` through `t0213.5`, Git's alias chain includes a separate Git process. fori expands ordinary aliases in process, so Trace2 does not show the same child and ancestry events. Report the difference; do not invent processes in the trace or exclude these cases from comparison.

### Comparing a run with a frozen table

From this repository, run `python3 -B crates/fori/tests/official/run_table.py RUN_ID TABLE.md` with read-only `gh` access. Start with a previous table whose rows are `|Script|Format|Passed|Failed|By fori alone|Run / job / shard|Failed cases|`, with comma-separated TAP numbers in the last column (empty for zero). The script keeps that baseline below a marker on every refresh. It replaces only the current results, using completed comparison jobs from one revision, and prints new failures shortest script first. Jobs still running are not filled from another run. A new failure is a lead, not a proven regression; replay the script and inspect its trace.

### Comparing two shard layouts

Use separate directories containing the original `official-sha*.zip` artifacts from one complete run each. Check the run IDs and revisions before downloading. From this repository, with `d=crates/fori/tests/official`, run:

```sh
python3 -B "$d/compare_shares.py" .work/upstream focused PREVIOUS CURRENT
```

Both runs must use the same upstream revision and scope. The check joins by format, script and TAP number, never by artifact number. It verifies the selected script inventory, raw TAP and command traces before reporting case transitions. It counts title changes separately because titles can include temporary paths. It does not authenticate archive origin or require a particular number of jobs.

Exit 1 means review the printed transitions, missing cases, incomplete plans, timeouts, lost calls or new alerts. Even an unchanged incomplete run needs review. Invalid or missing evidence raises an error. Exit 0 means no such regression was found, **not** that all tests passed. Existing failures and alerts still require the normal workflow and `report.py` checks.

### Offline run tables (`run_table.py`)

For offline analysis add `--cache DIR`. Supply the complete Actions `jobs.json` and `artifacts.json` responses for that run and one `official-FORMAT-PART.zip` per finished comparison in `DIR`. The command does not use `gh` in this mode. The refresh checks each ZIP against its SHA-256 digest when provided. Missing archives, mismatched revisions, duplicate ZIP entries or inconsistent calls, alerts or failed case numbers stop the refresh before the table is replaced. Incomplete TAP plans, missing case numbers and wrapper alerts appear above the case differences. Both clients must report consecutive numbers from 1 through their plan and the same case numbers, even if one plan is zero. The missing candidate count includes all baseline outcomes. Only missing cases that passed on the baseline count toward the failed total. Compare runs by script, format and TAP number, not by share.

For rows present in both tables, the summary distinguishes previous failures that now pass on both clients from cases no longer compared (for example, when a prerequisite is missing). Neither a missing row nor a skipped case counts as a fix. A paired pass can still involve fallback.

The explicit fallback count is the number of paired passes with at least one `unsupported` handoff in that case. Count each case once even if the wrapper handed off several calls. The difference between all passes and native-only passes is not the fallback count: it can also include server-only cases, cases without calls and blocked calls.

### Choosing coverage

Branch pushes and manual runs default to `focused`: all scripts on SHA-1/files, plus hash, ref and pack tests on the three other kinds. The manual `scope` input also accepts `full` (everything on all four) and `sha1-files` (only the full primary kind). `plan.py` selects by plumbing family, filename and explicit format probes or storage commands in the script, not ordinary setup commands. It is a heuristic; choose `full` to catch dependencies hidden in helpers or unrelated scripts. The comparison matrix uses at most 14 runners at once. For the pinned suite, `focused` creates 14 comparison jobs (five primary and three per secondary kind), `full` creates 20 and `sha1-files` creates five.

Inspect the exact jobs with `python3 -B "$d/plan.py" .work/upstream focused`. The local runner defaults to `--scope full` so named single-script probes on secondary kinds remain available. `report.py --whole BUILD` infers the scope from the saved results (`full` for old artifacts); pass `--scope focused` explicitly to check against a chosen plan. Missing and extra results are reported.

Use a new output directory per kind. The positional arguments are script prefixes. Only one script at a time on macOS. To reproduce a CI share, omit prefixes and use the same revision, `--scope`, `--balanced-share K/N` (one-based) and `--kind sha256-reftable` etc. The original `--share K/N` still selects round robin over sorted scripts. With no `--kind`, `GIT_TEST_DEFAULT_HASH` and `GIT_TEST_DEFAULT_REF_FORMAT` default to `sha1` and `files`. `--timeout` is seconds per side.

`plan.py` schedules the most expensive scripts first on the least loaded share, then runs each share in filename order. Weights affect placement only. To refresh them, use one complete run of the pinned suite: add `baseline.seconds` and `candidate.seconds` in each `*.sh.json`, take the median across available formats for each script and round to seconds. Record weights of four or more by script number. Other scripts count as one. Check the split against a different run with `python3 -B "$d/replay.py" .work/upstream focused ARCHIVES`, where `ARCHIVES` holds its `official-sha*.zip` artifacts. This sums actual script times per proposed share and checks the exact `(kind, script)` inventory. It does not model queueing, setup or artifact transfers. The 420-unit target leaves room for setup; it is not a timeout or a reason to omit a script.

Both sides use a private copy of `t/`, the built helpers and `GIT_TEST_INSTALLED` with a matching exec path. The only case instrumentation is an export after the copied test-lib increments its counter. The reference runs first for each script. The wrapper is a separate test executable, not linked with fori. Dashed clients are tried as subcommands, then executed with their original names on refusal. Servers go directly to Git. Upstream can still launch clients through PATH or its exec path. Git builtins called in-process by Git itself are not separate invocations.

When stdout and stderr share a file or pipe, the wrapper captures both in one append log. Each stream has its own write offset, so stdout still disqualifies a refusal from replay. Separate stdout streams remain live for batch replies.

The wrapper compares lstat images of the entire disposable fixture, including inode, ctime and mtime with nanoseconds, modes, ownership and sizes, without following symlinks. Atime is not state. It requires an explicit unsupported diagnostic, unsuccessful normal exit, no stdout and equal images. Inaccessible or racing paths block replay (`unverified`), as do observed changes (`changed`). This is a guard for these test fixtures, not isolation: it cannot detect effects outside the fixture, pipe input consumed, network traffic or other external effects. Parallel changes can produce false alarms. The wrapper serializes the guarded part of sibling submodule clones and coordinates marks-writing exporters and importers with import and fetch probes. Queued probes finish before fallback starts. For connected streams the wait is bounded to avoid blocking a producer behind its consumer. The full comparison still applies on contention. Investigate remaining alerts before interpreting failures.

Each `.calls` line has case (blank for startup), disposition, command, original invocation, arguments and detail in Rust debug escaping. If the process group is killed before the wrapper can log the result, the runner records the pending command as `interrupted`. Per-script JSON holds both TAP outcomes, findings, guard and crash alerts and the command table. Passed/failed columns count distinct reference-passing cases using each command, not calls; commands overlap. A missing or skipped candidate case is not a pass. Check `.tap`, verbose `.log` and `.calls` together. `review` is unsorted, not a defect classification. Reproduce before assigning a cause; include only verified human diagnostics in `expected.tsv`, keyed by kind, script, case number and title. New differences, incomplete runs and guard alerts exit nonzero. Keep reproductions in `../compat/scenarios/official.py` and `official_ci.py`.

The goal metric is **passed by fori alone**, not the assisted TAP pass count. Count only baseline passes that pass again with at least one client call and every client disposition `fori`. A direct server is allowed, but a server-only or no-call case earns no credit. Startup calls outside numbered cases affect call totals, not case credit. `Calls` counts completed fori calls beside actual handoffs (`unsupported` + `server`); blocked calls remain separate and reduce the per-command fori percentage. The ten most common handoff reasons include direct servers. Exclude `difftool--helper`, `web--browse` and `sh-i18n--envsubst` from call totals, percentages and the coverage gate: they recursively inflated official-3. The command rows, raw traces, alerts and case accounting are retained. Each share prints its own `passed by fori alone` count.

`run.py` exits 2 with a coverage error below 25% of client calls to `done` commands in `crates/fori/COMMANDS.md`, even with perfect TAP. When there are no such calls, check `partly` commands instead (the initial inventory has no `done` rows). Other regressions and gaps exit 1. The controls run an all-refusing client through the real wrapper. `report.py` also reads older results with matching `.calls` traces and reconstructs the same metrics.

Combine the result directories with `python3 -B "$d/report.py" ARTIFACTS --whole .work/upstream --reviews reviews.tsv --json reviewed.json`. Omit `--whole` for a subset. The reviewer supplies tab-separated kind, full script name, case numbers (`1,3-5`), category and cause, for this run only. Categories: `wrong state`, `crash`, `wrong result`, `missing feature not refused`, `time limit`, `wording`. Results are ordered with wrong state and crashes first. Missing scripts, incomplete TAP, unmatched reviews and alerts in otherwise passing cases are reported separately. Report exit status checks review coverage and gaps, not whether the implementations agree.
