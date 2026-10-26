mod support;
use support::Twin;

fn repository_with_merge() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["checkout", "-qb", "side"])
        .write("repo/side", b"side\n")
        .fixture("repo", &["add", "side"])
        .fixture("repo", &["commit", "-q", "-m", "side"])
        .fixture("repo", &["checkout", "-q", "main"])
        .write("repo/main", b"main\n")
        .fixture("repo", &["add", "main"])
        .fixture("repo", &["commit", "-q", "-m", "main"])
        .fixture("repo", &["merge", "--no-ff", "-qm", "merge", "side"]);
    t
}

#[test]
fn merge_diff_defaults_and_explicit_modes_match_git() {
    let t = repository_with_merge();
    for args in [
        vec!["log", "--stat", "-1", "HEAD"],
        vec!["log", "--name-status", "--first-parent", "-3"],
        vec!["show", "--stat", "HEAD"],
        vec!["show", "HEAD"],
        vec!["show", "--name-status", "HEAD"],
        vec!["log", "--stat", "-m", "-1", "HEAD"],
        vec!["log", "--stat", "--cc", "-1", "HEAD"],
        vec!["log", "--stat", "--first-parent", "-1", "HEAD"],
        vec!["log", "--stat", "--diff-merges=off", "-1", "HEAD"],
        vec!["log", "--stat", "--diff-merges=first-parent", "-1", "HEAD"],
        vec!["log", "--stat", "--diff-merges=separate", "-1", "HEAD"],
        vec!["show", "--stat", "-m", "HEAD"],
        vec!["show", "--stat", "--cc", "HEAD"],
        vec!["show", "--stat", "--first-parent", "HEAD"],
    ] {
        t.both("repo", &args);
    }
}

#[test]
fn merge_graph_spacing_matches_git() {
    let t = repository_with_merge();
    t.fixture("repo", &["checkout", "-q", "side"])
        .fixture("repo", &["checkout", "-qb", "inner"])
        .write("repo/inner", b"inner\n")
        .fixture("repo", &["add", "inner"])
        .fixture("repo", &["commit", "-q", "-m", "inner"])
        .fixture("repo", &["checkout", "-q", "side"])
        .write("repo/side-again", b"side\n")
        .fixture("repo", &["add", "side-again"])
        .fixture("repo", &["commit", "-q", "-m", "side again"])
        .fixture("repo", &["merge", "--no-ff", "-qm", "inner merge", "inner"]);

    let args = ["log", "--graph", "--oneline", "--all"];
    let expected = t.reference("repo", &args);
    let actual = t.candidate("repo", &args);
    assert_eq!(actual.code, expected.code);
    let expected_merge = expected
        .stdout
        .lines()
        .find(|line| line.contains("inner merge"))
        .unwrap();
    let actual_merge = actual
        .stdout
        .lines()
        .find(|line| line.contains("inner merge"))
        .unwrap();
    let marker_prefix = |line: &str| {
        let star = line.find('*').unwrap();
        let subject = line.find("inner merge").unwrap();
        let before_subject = line[..subject].trim_end();
        let hash = before_subject.rfind(' ').unwrap() + 1;
        line[star..hash].to_owned()
    };
    assert_eq!(
        marker_prefix(actual_merge),
        marker_prefix(expected_merge),
        "merge graph marker spacing"
    );
}

#[test]
fn rev_list_topological_and_object_order_match_git() {
    let t = repository_with_merge();
    t.both("repo", &["rev-list", "-n", "20", "--topo-order", "HEAD"]);
    t.both("repo", &["rev-list", "--objects", "-n", "20", "HEAD"]);
}

#[test]
fn rev_list_keeps_pending_merge_lanes_ahead_of_newer_lineage() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/root", b"root\n")
        .fixture("repo", &["add", "root"])
        .fixture("repo", &["commit", "-q", "-m", "root"])
        .fixture("repo", &["checkout", "-qb", "mainline"])
        .write("repo/mainline", b"mainline\n")
        .fixture("repo", &["add", "mainline"])
        .fixture("repo", &["commit", "-q", "-m", "mainline"])
        .fixture("repo", &["checkout", "-qb", "stale", "main"])
        .write("repo/stale", b"stale\n")
        .fixture("repo", &["add", "stale"])
        .fixture("repo", &["commit", "-q", "-m", "stale"])
        .fixture("repo", &["checkout", "-qb", "deep", "main"]);
    for index in 1..=3 {
        t.write(
            &format!("repo/deep-{index}"),
            format!("{index}\n").as_bytes(),
        )
        .fixture("repo", &["add", &format!("deep-{index}")])
        .fixture("repo", &["commit", "-q", "-m", &format!("deep {index}")]);
    }
    t.fixture("repo", &["checkout", "-q", "stale"])
        .fixture("repo", &["merge", "--no-ff", "-qm", "inner", "deep"])
        .fixture("repo", &["checkout", "-q", "mainline"])
        .fixture("repo", &["merge", "--no-ff", "-qm", "outer", "stale"]);
    t.both("repo", &["rev-list", "--topo-order", "HEAD"]);
}

#[test]
fn rev_list_objects_orders_subtrees_and_gitlinks_like_git() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/sha1dc/source", b"subtree\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "base"]);
    let target = t.reference("repo", &["rev-parse", "HEAD"]);
    let cacheinfo = format!("160000,{},sha1collisiondetection", target.stdout.trim());
    t.fixture(
        "repo",
        &["update-index", "--add", "--cacheinfo", &cacheinfo],
    )
    .fixture("repo", &["commit", "-q", "-m", "gitlink"]);
    t.both("repo", &["rev-list", "--objects", "-n", "1", "HEAD"]);
}

#[test]
fn follow_with_limit_tracks_a_renamed_file() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"start\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "start"]);
    let mut contents = b"start\n".to_vec();
    for index in 0..8 {
        let name = if index < 4 { "file" } else { "renamed" };
        if index == 4 {
            t.fixture("repo", &["mv", "file", "renamed"]);
        }
        contents.extend_from_slice(format!("change {index}\n").as_bytes());
        t.write(&format!("repo/{name}"), &contents)
            .fixture("repo", &["add", "-A"])
            .fixture("repo", &["commit", "-q", "-m", &format!("change {index}")]);
    }
    t.both(
        "repo",
        &["log", "--follow", "-n", "5", "--oneline", "--", "renamed"],
    );
}

#[test]
fn diff_stat_uses_git_default_algorithm_for_reordered_repeated_blocks() {
    let t = Twin::new();
    let blocks = (0..20)
        .map(|block| {
            (0..24)
                .map(|line| format!("{block}-{line}"))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let old = blocks
        .iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let mut new = [
        13_usize, 7, 0, 12, 14, 17, 10, 19, 11, 2, 9, 4, 8, 5, 15, 6, 18, 3, 16, 1,
    ]
    .into_iter()
    .flat_map(|block| blocks[block].iter().cloned())
    .collect::<Vec<_>>();
    for (start, end, insert) in [
        (459, 480, 159),
        (11, 35, 291),
        (206, 230, 72),
        (207, 231, 116),
        (555, 573, 466),
    ] {
        let duplicate = new[start..end].to_vec();
        new.splice(insert..insert, duplicate);
    }
    new.rotate_left(24);
    let new = new.join("\n") + "\n";

    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/repeated.txt", old.as_bytes())
        .fixture("repo", &["add", "repeated.txt"])
        .fixture("repo", &["commit", "-q", "-m", "old"])
        .write("repo/repeated.txt", new.as_bytes())
        .fixture("repo", &["commit", "-qam", "new"]);
    t.both("repo", &["diff", "HEAD~", "HEAD", "--stat"]);
}

#[test]
fn diffstat_scales_each_nonzero_side_independently() {
    let t = Twin::new();
    let large = (0..1000)
        .map(|line| format!("large {line}\n"))
        .collect::<String>();
    let small = (0..100)
        .map(|line| format!("small {line}\n"))
        .collect::<String>();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/large.txt", b"stable\n")
        .write("repo/small.txt", b"before\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .write("repo/large.txt", format!("stable\n{large}"))
        .write("repo/small.txt", small)
        .fixture("repo", &["commit", "-qam", "scaled changes"])
        .write("repo/large.txt", "stable\nlarge 0\n")
        .write("repo/small.txt", "small 0\nsmall 1\nnew\n")
        .fixture("repo", &["commit", "-qam", "mostly deletions"]);
    t.both("repo", &["diff", "HEAD~2", "HEAD~", "--stat"]);
    t.both("repo", &["diff", "HEAD~", "HEAD", "--stat"]);
}

#[test]
fn diff_hunk_function_context_is_limited_to_eighty_bytes() {
    for (function, expected) in [
        (
            format!("AB {}\n", "日".repeat(50)),
            "AB ".len() + 25 * "日".len(),
        ),
        (format!("{} 日日\n", "x".repeat(78)), 79),
    ] {
        let t = Twin::new();
        let mut original = function.into_bytes();
        original.extend_from_slice(b"  B\n  C\n  D\n  E\n  F\n  G\n  H\n  I\n  J\n  K\n");
        t.fixture("", &["init", "-q", "-b", "main", "repo"])
            .write("repo/file", &original)
            .fixture("repo", &["add", "file"])
            .fixture("repo", &["commit", "-q", "-m", "base"]);
        let changed = original
            .windows(b"  E\n".len())
            .position(|window| window == b"  E\n")
            .unwrap();
        original.splice(changed..changed + 4, b"  E changed\n".iter().copied());
        t.write("repo/file", original);
        let output = t.both("repo", &["diff"]);
        let hunk = output
            .stdout
            .lines()
            .find(|line| line.starts_with("@@"))
            .unwrap();
        let context = hunk.rsplit_once("@@ ").unwrap().1;
        assert_eq!(context.len(), expected, "cut at 80 bytes: {context:?}");
    }
}

#[test]
fn log_mailmap_defaults_on_and_matches_email_case_insensitively() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"line\n")
        .fixture("repo", &["add", "file"])
        .fixture(
            "repo",
            &[
                "commit",
                "-q",
                "-m",
                "mailmapped author",
                "--author=Johannes Schindelin <johannes.schindelin@gmx.de>",
            ],
        )
        .write(
            "repo/.mailmap",
            b"Johannes Schindelin <Johannes.Schindelin@gmx.de> <JOHANNES.SCHINDELIN@GMX.DE>\n",
        );

    t.both("repo", &["log", "-1", "-p"]);
    t.both("repo", &["log", "--format=%an <%ae>|%aN <%aE>"]);
    t.both(
        "repo",
        &["log", "--use-mailmap", "--format=%an <%ae>|%aN <%aE>"],
    );
    t.both("repo", &["show", "-1"]);
    t.both("repo", &["whatchanged", "-1", "-p"]);
    t.both("repo", &["log", "--no-use-mailmap", "-1", "-p"]);
    t.both("repo", &["-c", "log.mailmap=false", "log", "-1", "-p"]);
    t.both("repo", &["blame", "file"]);
    t.both("repo", &["shortlog", "-sne", "HEAD"]);
}

#[test]
fn configured_abbreviation_is_shared_by_history_diff_and_describe() {
    let t = repository_with_merge();
    t.fixture("repo", &["config", "core.abbrev", "12"])
        .fixture("repo", &["tag", "v1"]);
    t.both("repo", &["log", "-1"]);
    t.both("repo", &["log", "-1", "--format=%h %p %t"]);
    t.both("repo", &["show", "--stat", "HEAD"]);
    t.both("repo", &["diff", "HEAD~", "HEAD"]);
    t.both("repo", &["describe", "--tags", "HEAD"]);
    t.both("repo", &["branch", "-v"]);
    t.both("repo", &["blame", "-L", "1,1", "--", "base"]);
    t.both("repo", &["-c", "core.abbrev=no", "branch", "-v"]);
    t.both("repo", &["-c", "core.abbrev=no", "blame", "base"]);
}

#[test]
fn log_quiet_suppresses_only_the_default_diff() {
    let t = repository_with_merge();
    t.both("repo", &["show", "--quiet", "--format=%s", "HEAD"]);
    t.both("repo", &["show", "--quiet", "--format=%s", "HEAD^"]);
    t.both(
        "repo",
        &["show", "--quiet", "--stat", "--format=%s", "HEAD^"],
    );
    t.both("repo", &["log", "-q", "-1", "--format=%s"]);
    t.both("repo", &["show", "--quiet", "HEAD"]);
    t.both("repo", &["show", "-s", "HEAD"]);
    t.both("repo", &["show", "--format=%s", "HEAD"]);
    t.both("repo", &["show", "--oneline", "HEAD"]);
}

#[test]
fn show_no_diff_merges_prints_merges_without_their_diff() {
    let t = repository_with_merge();
    t.both("repo", &["show", "--no-diff-merges", "HEAD", "HEAD^"]);
    t.both("repo", &["show", "--no-diff-merges"]);
    t.both("repo", &["show", "--diff-merges=off", "--format=%s"]);
}

#[test]
fn suppressed_merge_diff_keeps_one_line_formats_compact() {
    let t = repository_with_merge();
    for args in [
        vec!["show", "-s", "--format=%s", "HEAD", "HEAD^"],
        vec!["show", "-s", "--format=%s", "HEAD"],
        vec!["show", "--oneline", "-s", "HEAD", "HEAD^"],
        vec!["show", "-s", "HEAD", "HEAD^"],
    ] {
        t.both("repo", &args);
    }
}
