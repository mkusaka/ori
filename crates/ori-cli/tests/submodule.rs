mod support;
use support::Twin;

fn committed_superproject() -> Twin {
    let twin = Twin::new();
    twin.fixture("", &["config", "--global", "protocol.file.allow", "always"]);
    twin.fixture("", &["init", "-q", "-b", "main", "child"]);
    twin.write("child/file", "one\n");
    twin.fixture("child", &["add", "file"]);
    twin.fixture("child", &["commit", "-q", "-m", "child-one"]);
    twin.fixture("", &["init", "-q", "-b", "main", "super"]);
    twin.fixture("super", &["submodule", "add", "../child", "sub"]);
    twin.fixture("super", &["commit", "-q", "-m", "add-submodule"]);
    twin
}

#[test]
fn add_reset_and_ls_files_match_for_trailing_slash_submodule_path() {
    let twin = Twin::new();
    twin.fixture("", &["config", "--global", "protocol.file.allow", "always"]);
    twin.fixture("", &["init", "-q", "-b", "main", "child"]);
    twin.write("child/a", "a\n");
    twin.fixture("child", &["add", "a"]);
    twin.fixture("child", &["commit", "-q", "-m", "child-one"]);
    twin.fixture("", &["init", "-q", "-b", "main", "super"]);
    twin.write("super/t", "initial\n");
    twin.fixture("super", &["add", "t"]);
    twin.fixture("super", &["commit", "-q", "-m", "initial"]);
    twin.fixture("super", &["branch", "initial"]);
    twin.fixture("super", &["submodule", "add", "../child", "init"]);
    twin.fixture("super", &["commit", "-q", "-m", "add-submodule"]);
    twin.fixture("super", &["checkout", "-q", "initial"]);
    twin.both("super", &["checkout", "-q", "main"]);
    let add_inside_submodule = twin.both("super", &["add", "init/a"]);
    assert_ne!(add_inside_submodule.code, Some(0));

    twin.write("super/init/a", "b\n");
    twin.both("super/init", &["commit", "-q", "-m", "child-two", "a"]);
    let child_two = twin.both("super/init", &["rev-parse", "HEAD"]);
    twin.both("super", &["reset", "--hard"]);
    let after_reset = twin.both("super/init", &["rev-parse", "HEAD"]);
    assert_eq!(after_reset.stdout, child_two.stdout);
    twin.both(
        "super",
        &["commit", "-q", "-m", "commit-subproject", "init"],
    );

    twin.write("super/init/a", "c\n");
    twin.both("super", &["add", "init/"]);
    let unchanged = twin.both("super", &["diff", "--exit-code", "--cached", "init"]);
    assert_eq!(unchanged.code, Some(0));
    twin.assert_same_state("super");

    twin.both("super/init", &["commit", "-q", "-m", "child-three", "a"]);
    twin.both("super", &["add", "init/"]);
    let staged_diff = twin.both("super", &["diff", "--exit-code", "--cached", "init"]);
    assert_eq!(staged_diff.code, Some(1));
    let commit = twin.both("super/init", &["rev-parse", "HEAD"]);
    let staged = twin.both("super", &["ls-files", "--stage"]);
    assert!(
        staged
            .stdout
            .contains(&format!("160000 {} 0\tinit\n", commit.stdout.trim())),
        "{}",
        staged.stdout
    );
    twin.assert_same_state("super");

    let reset = twin.both("super", &["reset", "init/"]);
    assert_eq!(reset.stdout, "Unstaged changes after reset:\nM\tinit\n");
    twin.assert_same_state("super");
    let clean = twin.both("super", &["diff", "--exit-code", "--cached", "init"]);
    assert_eq!(clean.code, Some(0));
    let listed = twin.both("super", &["ls-files", "init/"]);
    assert_eq!(listed.stdout, "init\n");
}

#[test]
fn status_reports_initialized_and_uninitialized_gitlinks() {
    let twin = committed_superproject();
    twin.both("super", &["submodule", "status"]);
    twin.fixture("super", &["submodule", "deinit", "-f", "--", "sub"]);
    twin.both("super", &["submodule", "status"]);
}

#[test]
fn status_tracks_dirty_submodule_contents_and_honors_ignore_flag() {
    let twin = committed_superproject();
    twin.write("super/sub/file", "dirty\n");

    let status = twin.both("super", &["status", "--short"]);
    assert_eq!(status.code, Some(0));
    assert!(status.stdout.contains("m sub"), "{}", status.stdout);

    let ignored = twin.both("super", &["status", "--short", "--ignore-submodules=dirty"]);
    assert_eq!(ignored.code, Some(0));
    assert!(ignored.stdout.is_empty(), "{}", ignored.stdout);
}

#[test]
fn summary_and_diff_show_submodule_commit_changes() {
    let twin = committed_superproject();
    twin.write("super/sub/file", "two\n");
    twin.fixture("super/sub", &["commit", "-qam", "child-two"]);

    let summary = twin.both("super", &["submodule", "summary"]);
    assert_eq!(summary.code, Some(0));
    assert!(summary.stdout.contains("child-two"), "{}", summary.stdout);

    let diff = twin.both("super", &["diff"]);
    assert_eq!(diff.code, Some(0));
    assert!(diff.stdout.contains("Subproject commit"), "{}", diff.stdout);

    let ignored = twin.both("super", &["diff", "--ignore-submodules=all"]);
    assert_eq!(ignored.code, Some(0));
    assert!(ignored.stdout.is_empty(), "{}", ignored.stdout);
}

#[test]
fn diff_log_reports_a_gitlink_removed_from_the_worktree() {
    let twin = committed_superproject();
    twin.fixture("super", &["rm", "-f", "sub"])
        .fixture("super", &["commit", "-q", "-m", "remove-submodule"])
        .fixture("super", &["reset", "--mixed", "HEAD^"]);

    twin.both("super", &["diff-index", "-p", "--submodule=log", "HEAD"]);
    twin.both("super", &["diff-index", "-p", "--submodule=diff", "HEAD"]);
}

#[test]
fn update_init_clones_and_checks_out_the_recorded_gitlink() {
    let twin = committed_superproject();
    twin.fixture("super", &["submodule", "deinit", "-f", "--", "sub"]);
    twin.both("super", &["submodule", "update", "--init"]);
    twin.assert_same_state("super");
}
