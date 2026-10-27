mod support;
use support::Twin;

fn repo_with_history() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"alpha\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t.write("repo/file", b"alpha\nbeta\n");
    t.fixture("repo", &["commit", "-qam", "Add beta"]);
    t.fixture("repo", &["tag", "v1"]);
    t.write("repo/file", b"ALPHA\nbeta\ngamma\n");
    t.fixture(
        "repo",
        &[
            "commit",
            "-qam",
            "Change alpha\n\nReviewed-by: Reviewer <review@example.com>",
        ],
    );
    t
}

#[test]
fn graph_parent_edges_and_first_parent_are_rendered() {
    let t = repo_with_history();
    t.fixture("repo", &["checkout", "-qb", "side"]);
    t.write("repo/side", b"side\n");
    t.fixture("repo", &["add", "side"]);
    t.fixture("repo", &["commit", "-q", "-m", "side"]);
    t.fixture("repo", &["checkout", "-q", "main"]);
    t.fixture("repo", &["merge", "--no-ff", "-qm", "merge side", "side"]);
    t.both("repo", &["log", "--graph", "--all", "--pretty=format:%s"]);
    t.both(
        "repo",
        &[
            "log",
            "--graph",
            "--first-parent",
            "--color=always",
            "--pretty=format:%s",
        ],
    );
    t.both("repo", &["log", "--parents", "--no-patch", "-1"]);
    let colored = t.candidate(
        "repo",
        &[
            "-c",
            "log.graphColors=red,green,yellow,blue",
            "log",
            "--graph",
            "--color=always",
            "--oneline",
        ],
    );
    assert!(colored.stdout.contains("\u{1b}["));
}

#[test]
fn graph_octopus_merge_matches_git() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/base", b"base\n");
    t.fixture("repo", &["add", "base"]);
    t.fixture("repo", &["commit", "-q", "-m", "base"]);
    t.fixture("repo", &["branch", "side-one"]);
    t.fixture("repo", &["branch", "side-two"]);
    t.fixture("repo", &["checkout", "-q", "side-one"]);
    t.write("repo/one", b"one\n");
    t.fixture("repo", &["add", "one"]);
    t.fixture("repo", &["commit", "-q", "-m", "one"]);
    t.fixture("repo", &["checkout", "-q", "side-two"]);
    t.write("repo/two", b"two\n");
    t.fixture("repo", &["add", "two"]);
    t.fixture("repo", &["commit", "-q", "-m", "two"]);
    t.fixture("repo", &["checkout", "-q", "main"]);
    t.write("repo/main", b"main\n");
    t.fixture("repo", &["add", "main"]);
    t.fixture("repo", &["commit", "-q", "-m", "main"]);
    t.fixture(
        "repo",
        &["merge", "--no-ff", "-qm", "octopus", "side-one", "side-two"],
    );
    t.both("repo", &["log", "--graph", "--all", "--oneline"]);
    t.both("repo", &["log", "--graph", "--first-parent", "--oneline"]);
}

/// Builds commits with explicit parents on an empty tree and tags each one.
/// Every commit here descends from the one before it, so the topological
/// order Git draws is forced even though the fixture dates are all equal.
fn tagged_dag(commits: &[(&str, &[&str])]) -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    for (name, parents) in commits {
        let mut args = vec![
            "commit-tree",
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
            "-m",
            name,
        ];
        for parent in *parents {
            args.extend(["-p", parent]);
        }
        let oid = t.reference("repo", &args).stdout.trim().to_owned();
        t.fixture("repo", &args)
            .fixture("repo", &["tag", name, &oid]);
    }
    t
}

#[test]
fn graph_collapses_far_lanes_with_horizontal_runs() {
    let t = tagged_dag(&[
        ("c0", &[]),
        ("c1", &["c0"]),
        ("c2", &["c1"]),
        ("c3", &["c2"]),
        ("c4", &["c3"]),
        ("octopus", &["c4", "c1", "c2", "c3"]),
    ]);
    for format in ["--oneline", "--format=medium", "--format=%s%n%b"] {
        t.both("repo", &["log", "--graph", format, "octopus"]);
    }
}

#[test]
fn graph_expands_octopus_lanes_and_continues_diagonals() {
    let t = tagged_dag(&[
        ("c0", &[]),
        ("c1", &["c0"]),
        ("c2", &["c1"]),
        ("c3", &["c2"]),
        ("c4", &["c3"]),
        ("c5", &["c4"]),
        ("merge", &["c5", "c3"]),
        ("octopus", &["merge", "c1", "c4"]),
        ("top", &["octopus", "c2"]),
    ]);
    for format in ["--oneline", "--format=medium", "--format=format:%s"] {
        t.both("repo", &["log", "--graph", format, "top"]);
    }
    t.both(
        "repo",
        &[
            "-c",
            "log.graphColors=red,green,yellow,blue,magenta,cyan",
            "log",
            "--graph",
            "--color=always",
            "--format=%s",
            "top",
        ],
    );
}

#[test]
fn log_filters_dates_decorations_sources_and_no_walk_match_git() {
    let t = repo_with_history();
    t.fixture("repo", &["branch", "topic"]);
    t.both(
        "repo",
        &[
            "-c",
            "log.decorate=full",
            "log",
            "--decorate=short",
            "--decorate-refs=refs/heads/*",
            "--decorate-refs-exclude=refs/heads/topic",
            "--source",
            "--date=short",
            "--format=%s %ad %D %S",
        ],
    );
    t.both(
        "repo",
        &[
            "log",
            "--grep=alpha",
            "--grep=Reviewed-by",
            "--all-match",
            "--invert-grep",
            "--author=A U Thor",
            "--format=%s",
        ],
    );
    t.both(
        "repo",
        &["log", "--no-walk=unsorted", "HEAD", "HEAD~1", "--oneline"],
    );
    t.both(
        "repo",
        &["log", "-L", "1,1:file", "--format=%s", "--no-patch"],
    );
    t.both("repo", &["log", "--children", "--no-patch", "-2"]);
    t.both(
        "repo",
        &["log", "--ancestry-path=HEAD~1", "--all", "--format=%s"],
    );
}

#[test]
fn line_log_tracks_numeric_and_function_ranges() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write(
        "repo/file.c",
        b"int f() {\n    return 1;\n}\n\nint g() {\n    return 2;\n}\n",
    );
    t.fixture("repo", &["add", "file.c"]);
    t.fixture("repo", &["commit", "-q", "-m", "base"]);
    t.write(
        "repo/file.c",
        b"int f() {\n    return 3;\n}\n\nint g() {\n    return 2;\n}\n",
    );
    t.fixture("repo", &["commit", "-qam", "change f"]);
    t.both(
        "repo",
        &["log", "-L", ":f:file.c", "--format=%s", "--no-patch"],
    );
    t.both("repo", &["log", "-L", ":f:file.c", "--format=%s"]);
    t.both(
        "repo",
        &["log", "-L", "2,2:file.c", "--format=%s", "--no-patch"],
    );
    t.both("repo", &["log", "-L", "2,2:file.c", "--format=%s"]);
}

#[test]
fn show_pulls_keeps_merges_treesame_to_a_non_first_parent() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"base\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "base"]);
    t.fixture("repo", &["branch", "side"]);
    t.fixture("repo", &["checkout", "-q", "side"]);
    t.write("repo/file", b"side\n");
    t.fixture("repo", &["commit", "-qam", "side change"]);
    t.fixture("repo", &["checkout", "-q", "main"]);
    t.write("repo/other", b"main\n");
    t.fixture("repo", &["add", "other"]);
    t.fixture("repo", &["commit", "-q", "-m", "main change"]);
    t.fixture("repo", &["merge", "--no-ff", "-qm", "merge side", "side"]);
    t.both("repo", &["log", "--format=%s", "--", "file"]);
    t.both(
        "repo",
        &["log", "--full-history", "--format=%s", "--", "file"],
    );
    t.both(
        "repo",
        &[
            "log",
            "--full-history",
            "--simplify-merges",
            "--format=%s",
            "--",
            "file",
        ],
    );
    t.both(
        "repo",
        &["log", "--show-pulls", "--format=%s", "--", "file"],
    );
}

#[test]
fn pretty_format_supports_mailmap_trailers_wrapping_padding_and_colors() {
    let t = repo_with_history();
    t.write(
        "repo/.mailmap",
        b"Canonical Author <author@example.com> A U Thor <author@example.com>\n",
    );
    t.both(
        "repo",
        &[
            "log",
            "-1",
            "--format=%aN <%aE>%n%(trailers:key=Reviewed-by,valueonly,separator=%x2C )",
        ],
    );
    t.both("repo", &["log", "-1", "--format=%w(20,2,4)B"]);
    t.both(
        "repo",
        &["log", "-1", "--format=%<(8,trunc)%s:%C(red)%h%C(reset)"],
    );
    t.both("repo", &["log", "-1", "--format=%(describe:tags,abbrev=8)"]);
    let signature = t.candidate("repo", &["log", "-1", "--format=%G?"]);
    assert_eq!(signature.code, Some(128));
    assert!(
        signature
            .stderr
            .contains("signature verification is not implemented")
    );
}

#[test]
fn pickaxe_and_follow_select_history_across_renames() {
    let t = repo_with_history();
    t.both("repo", &["log", "-Sbeta", "--format=%s"]);
    t.both("repo", &["log", "-G^ALPHA$", "--format=%s"]);
    t.write("repo/file", b"ALPHA\nbeta\ngamma\nmarker\n");
    t.write("repo/side", b"unrelated\n");
    t.fixture("repo", &["add", "file", "side"]);
    t.fixture("repo", &["commit", "-q", "-m", "pickaxe-all fixture"]);
    t.both("repo", &["log", "-S", "marker", "-1", "--format=%s", "-p"]);
    t.both(
        "repo",
        &[
            "log",
            "-S",
            "marker",
            "--pickaxe-all",
            "-1",
            "--format=%s",
            "-p",
        ],
    );
    t.fixture("repo", &["mv", "file", "renamed"]);
    t.fixture("repo", &["commit", "-q", "-m", "rename"]);
    t.both("repo", &["log", "--follow", "--format=%s", "renamed"]);
}

#[test]
fn show_handles_multiple_objects_and_whatchanged_is_available() {
    let t = repo_with_history();
    t.fixture("repo", &["hash-object", "-w", "file"]);
    let blob = t.reference("repo", &["hash-object", "file"]);
    let blob = blob.stdout.trim().to_owned();
    t.both("repo", &["show", "--no-patch", "HEAD", "HEAD~1"]);
    t.both("repo", &["show", &blob]);
    t.write("repo/other", b"other blob\n");
    t.fixture("repo", &["hash-object", "-w", "other"]);
    let other_blob = t.reference("repo", &["hash-object", "other"]);
    t.both("repo", &["show", &blob, other_blob.stdout.trim()]);
    t.both("repo", &["show", "HEAD:file"]);
    t.both("repo", &["show", "HEAD^{tree}"]);
    t.fixture("repo", &["tag", "-a", "v2", "-m", "annotated release"]);
    t.both("repo", &["show", "--no-patch", "v2"]);
    t.both(
        "repo",
        &["whatchanged", "--i-still-use-this", "-1", "--format=%s"],
    );
    t.both("repo", &["whatchanged", "-1"]);
}
