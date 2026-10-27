mod support;

use support::Twin;

#[test]
fn bare_epoch_dates_take_the_local_zone_offset() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"one\n")
        .fixture("repo", &["add", "file"]);
    t.both_with_env(
        "repo",
        &["commit", "-q", "-m", "utc"],
        &[("GIT_AUTHOR_DATE", "1112912233")],
    );
    t.both_with_env(
        "repo",
        &["commit", "-q", "--allow-empty", "-m", "zone"],
        &[
            ("GIT_AUTHOR_DATE", "1112912293"),
            ("TZ", "America/New_York"),
        ],
    );
    t.both_with_env(
        "repo",
        &["commit", "-q", "--allow-empty", "-m", "small"],
        &[("GIT_AUTHOR_DATE", "99999999")],
    );
    t.assert_same_state("repo");
}

#[test]
fn name_rev_keeps_tags_prefix_unless_tags_and_name_only() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"one\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "one"])
        .fixture("repo", &["tag", "A"])
        .write("repo/file", b"two\n")
        .fixture("repo", &["commit", "-q", "-am", "two"])
        .fixture("repo", &["checkout", "-q", "--detach"])
        .fixture("repo", &["branch", "-q", "-D", "main"]);
    t.both("repo", &["name-rev", "--tags", "HEAD~1"]);
    t.both("repo", &["name-rev", "--name-only", "HEAD~1"]);
    t.both("repo", &["name-rev", "--tags", "--name-only", "HEAD~1"]);
    let log = t.reference("repo", &["log", "--format=%H %s"]);
    t.both_stdin(
        "repo",
        &["name-rev", "--tags", "--annotate-stdin"],
        log.stdout.as_bytes(),
    );
}

#[test]
fn merge_resolved_to_the_head_tree_still_commits() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/lost", b"initial\n")
        .fixture("repo", &["add", "lost"])
        .fixture("repo", &["commit", "-q", "-m", "A"])
        .fixture("repo", &["branch", "other"])
        .write("repo/lost", b"second\n")
        .fixture("repo", &["commit", "-q", "-am", "B"])
        .fixture("repo", &["checkout", "-q", "other"])
        .write("repo/lost", b"")
        .fixture("repo", &["commit", "-q", "-am", "C"]);
    t.both("repo", &["merge", "-m", "merge", "main"]);
    t.write("repo/lost", b"");
    t.both("repo", &["commit", "-q", "-a", "-m", "merge"]);
    t.assert_same_state("repo");
}

#[test]
fn commit_without_message_uses_merge_msg() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "A"])
        .fixture("repo", &["checkout", "-q", "-b", "side"])
        .write("repo/other", b"side\n")
        .fixture("repo", &["add", "other"])
        .fixture("repo", &["commit", "-q", "-m", "S"])
        .fixture("repo", &["checkout", "-q", "main"])
        .write("repo/file", b"main\n")
        .fixture("repo", &["commit", "-q", "-am", "B"])
        .fixture("repo", &["merge", "-q", "--no-commit", "side"]);
    t.both("repo", &["commit", "-q"]);
    t.assert_same_state("repo");
}

#[test]
fn switch_create_on_unborn_branch() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.both("repo", &["switch", "-c", "topic"]);
    t.both("repo", &["symbolic-ref", "HEAD"]);
}

/// Builds history with the reference Git from a shell script, so commits can
/// carry distinct dates. `c` runs a command one minute after the previous one.
fn scripted(t: &Twin, script: &str) {
    let prelude = format!(
        "G='{}'\nt=1112912053\nc() {{ t=$((t + 60)); GIT_COMMITTER_DATE=\"@$t +0000\" GIT_AUTHOR_DATE=\"@$t +0000\" \"$@\"; }}\n\
         tc() {{ printf '%s\\n' \"$3\" >\"$2\" && $G add \"$2\" && c $G commit -q -m \"$1\" && $G tag \"$4\"; }}\n",
        support::reference_git().display()
    );
    t.write("build.sh", format!("{prelude}{script}"));
    t.fixture("", &["-c", "alias.build=!sh build.sh", "build"]);
}

/// t6111's history: A creates "file", B and F change it, odd merge G takes
/// B's version, I changes it and J reverts it, H and L change it, M merges.
fn treesame_history(t: &Twin) {
    scripted(
        t,
        r#"$G init -q -b main repo && cd repo &&
tc "Initial file" file "Hi there" A && $G branch other-branch &&
tc "file=Hello" file Hello B && $G branch third-branch &&
$G checkout -q other-branch && tc "Added other" other Hello C &&
$G checkout -q main && c $G merge -q -m D other-branch && $G tag D &&
$G checkout -q third-branch && tc "Third file" third Nothing E &&
$G checkout -q main && tc "file=Blah" file Blah F &&
c $G merge -q --no-commit third-branch && $G checkout third-branch file &&
c $G commit -q -m G && $G tag G && $G branch fiddler-branch &&
$G checkout -q -b part2-branch && tc "file=Part 2" file "Part 2" H &&
$G checkout -q fiddler-branch && tc "Bad commit" file Silly I &&
c $G revert --no-edit I >/dev/null && $G tag J &&
$G checkout -q main && c $G merge -q --no-ff -m K fiddler-branch && $G tag K &&
tc "file=Part 1" file "Part 1" L &&
{ c $G merge -q part2-branch >/dev/null 2>&1; tc M file "Parts 1+2" M; }
"#,
    );
}

#[test]
fn default_simplification_prunes_merged_side_branches() {
    let t = Twin::new();
    treesame_history(&t);
    for args in [
        &["log", "--format=%s", "--", "file"][..],
        &["log", "--format=%s", "-n", "3", "-p", "--", "file"],
        &["log", "--format=%P %s", "--parents", "--", "file"],
        &["rev-list", "--parents", "HEAD", "--", "file"],
        &["rev-list", "--children", "HEAD"],
        &["log", "--children", "-n", "4"],
        &["log", "--format=%s", "--full-history", "--", "file"],
        &[
            "log",
            "--format=%P %s",
            "--full-history",
            "--parents",
            "--",
            "file",
        ],
        &["log", "--format=%P %s", "--simplify-merges", "--", "file"],
        &["log", "--format=%s", "--show-pulls", "--", "file"],
        &["log", "--format=%s", "--sparse", "--", "file"],
        &["log", "--format=%s", "--sparse", "--dense", "--", "file"],
        &["log", "--format=%s", "--first-parent", "--", "file"],
        &["log", "--format=%s", "F..M", "--", "file"],
        &["log", "--format=%P %s", "--parents", "F..M", "--", "file"],
        &[
            "log",
            "--format=%s",
            "F..M",
            "--ancestry-path",
            "--",
            "file",
        ],
        &[
            "log",
            "--format=%P %s",
            "E..M",
            "--ancestry-path",
            "--parents",
            "--",
            "file",
        ],
        &["log", "--format=%s", "B..F", "--full-history", "--", "file"],
        &[
            "log",
            "--format=%P %s",
            "B..F",
            "--simplify-merges",
            "--",
            "file",
        ],
        &["log", "--format=%s", "E...F", "--", "file"],
        &["log", "--graph", "--oneline", "--", "file"],
        &[
            "log",
            "--graph",
            "--oneline",
            "--full-history",
            "--",
            "file",
        ],
        &[
            "log",
            "--format=%s",
            "--exclude-first-parent-only",
            "F",
            "^L",
        ],
        &["show", "--format=%s", "-s", "M", "K", "--", "file"],
    ] {
        t.both("repo", args);
    }
}

#[test]
fn ordering_options_apply_to_every_walk_including_graph() {
    let t = Twin::new();
    // rev-list-options' example: 8 merges 6 (first parent) and 7; numbers
    // are commit timestamps. Author dates run the other way on the side line.
    scripted(
        &t,
        r#"$G init -q -b main repo && cd repo &&
e() { t=$((1112912000 + $1 * 60)); GIT_COMMITTER_DATE="@$t +0000" GIT_AUTHOR_DATE="@${3:-$t} +0000" $G commit -q --allow-empty -m "$2"; } &&
e 1 1 && e 2 2 && $G branch side && e 4 4 && e 7 7 &&
$G checkout -q side && e 3 3 && e 5 5 && e 6 6 1112900000 &&
t=$((1112912000 + 8 * 60)) && GIT_COMMITTER_DATE="@$t +0000" GIT_AUTHOR_DATE="@$t +0000" $G merge -q --no-ff -m 8 main &&
$G checkout -q -b tie main~1 && e 9 tie1 && $G checkout -q -b tie2 main~1 && e 9 tie2
"#,
    );
    for order in [
        &[][..],
        &["--topo-order"],
        &["--date-order"],
        &["--author-date-order"],
        &["--graph"],
        &["--graph", "--date-order"],
        &["--graph", "--author-date-order"],
        &["--reverse", "-n", "3"],
        &["--all"],
        &["--all", "--topo-order"],
        &["--graph", "--all"],
        &["tie", "tie2", "side"],
        &["--topo-order", "tie2", "tie", "side"],
    ] {
        let mut args = vec!["log", "--format=%s"];
        args.extend_from_slice(order);
        t.both("repo", &args);
    }
    t.both("repo", &["rev-list", "--topo-order", "--all"]);
    t.both("repo", &["rev-list", "--date-order", "--parents", "side"]);
}

#[test]
fn graph_draws_lanes_for_selected_parents_beyond_the_limit() {
    let t = Twin::new();
    scripted(
        &t,
        r#"$G init -q -b main repo && cd repo &&
tc base f base base && tc m1 f m1 m1 && $G checkout -q -b side base &&
tc s1 f s1 s1 && tc s2 g s2 s2 && $G checkout -q main && tc m2 h m2 m2 &&
{ c $G merge -q --no-ff -m merge side >/dev/null 2>&1; tc merge f merged merge; }
"#,
    );
    for args in [
        &["-n", "1", "--", "f"][..],
        &["-n", "2", "--full-history", "--", "f"],
        &["--simplify-merges", "-n", "1", "--", "f"],
        &["--grep=m", "-n", "2"],
        &["--skip=1", "-n", "2"],
        &["-n", "1", "main~1..main"],
    ] {
        let mut full = vec!["log", "--graph", "--format=%s"];
        full.extend_from_slice(args);
        t.both("repo", &full);
    }
}

fn two_commit_repo(t: &Twin) {
    scripted(
        t,
        r#"$G init -q -b main repo && cd repo &&
seq 1 50 >main && $G add main && c $G commit -q -m one &&
seq 1 200 >main && echo x >other && $G add main other && c $G commit -q -m two
"#,
    );
}

#[test]
fn full_and_fuller_pretty_formats() {
    let t = Twin::new();
    two_commit_repo(&t);
    for format in [
        "--pretty=full",
        "--pretty=fuller",
        "--format=full",
        "--format=fuller",
    ] {
        t.both("repo", &["log", format]);
        t.both("repo", &["show", "-s", format]);
    }
}

#[test]
fn shortlog_lists_subjects_under_name_with_count() {
    let t = Twin::new();
    two_commit_repo(&t);
    t.both("repo", &["shortlog", "HEAD"]);
    t.both("repo", &["shortlog", "-e", "HEAD"]);
}

#[test]
fn no_patch_cancels_earlier_diff_formats() {
    let t = Twin::new();
    two_commit_repo(&t);
    t.both("repo", &["show", "--stat", "-s"]);
    t.both("repo", &["show", "-s", "--stat"]);
    t.both("repo", &["log", "-p", "--no-patch", "-n", "1"]);
}

#[test]
fn rev_list_quiet_prints_nothing() {
    let t = Twin::new();
    two_commit_repo(&t);
    t.both("repo", &["rev-list", "--quiet", "HEAD"]);
    t.both("repo", &["rev-list", "--quiet", "--objects", "HEAD"]);
}

#[test]
fn blame_path_after_double_dash_is_a_path_even_if_it_names_a_branch() {
    let t = Twin::new();
    two_commit_repo(&t);
    t.both("repo", &["blame", "--", "main"]);
    t.both("repo", &["blame", "-L", "1,3", "HEAD~1", "--", "main"]);
}

#[test]
fn graph_prefixes_diff_output_with_graph_columns() {
    let t = Twin::new();
    two_commit_repo(&t);
    for extra in [
        &["-p"][..],
        &["-p", "--format=%s"],
        &["--stat"],
        &["--raw"],
        &["--name-status", "--format=%s"],
    ] {
        let mut args = vec!["log", "--graph"];
        args.extend_from_slice(extra);
        t.both("repo", &args);
    }
}

#[test]
fn unknown_log_options_are_errors_not_paths() {
    let t = Twin::new();
    two_commit_repo(&t);
    t.both("repo", &["log", "--bogus-opt"]);
    t.both("repo", &["show", "-x"]);
    t.both("repo", &["log", "--oneline", "--", "--bogus-opt"]);
}

#[test]
fn format_patch_and_apply_scale_diffstat_bars() {
    let t = Twin::new();
    two_commit_repo(&t);
    t.both("repo", &["format-patch", "-1", "--stdout"]);
    let patch = t.reference("repo", &["diff", "HEAD~1", "HEAD"]);
    t.both_stdin("repo", &["apply", "--stat"], patch.stdout.as_bytes());
    t.both_stdin("repo", &["apply", "--numstat"], patch.stdout.as_bytes());
    scripted(
        &t,
        r#"cd repo && seq 1 2000 | sed 's/^/x/' >main && seq 1 60 >other &&
for i in 1 2 3; do echo q$i >>other; done
"#,
    );
    let wide = t.reference("repo", &["diff"]);
    t.both_stdin("repo", &["apply", "--stat"], wide.stdout.as_bytes());
}

#[test]
fn add_pathspec_stages_removals_unless_ignore_removal() {
    let t = Twin::new();
    scripted(
        &t,
        r#"$G init -q -b main repo && cd repo && mkdir d &&
echo a >a && echo b >d/b && echo c >d/c && $G add . && c $G commit -q -m base &&
rm a d/b
"#,
    );
    t.both("repo", &["add", "--ignore-removal", "."]);
    t.both("repo", &["status", "--short"]);
    t.both("repo", &["add", "d"]);
    t.both("repo", &["status", "--short"]);
    t.both("repo", &["add", "."]);
    t.both("repo", &["status", "--short"]);
    t.assert_same_state("repo");
}
