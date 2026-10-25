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
fn update_init_clones_and_checks_out_the_recorded_gitlink() {
    let twin = committed_superproject();
    twin.fixture("super", &["submodule", "deinit", "-f", "--", "sub"]);
    twin.both("super", &["submodule", "update", "--init"]);
    twin.assert_same_state("super");
}
