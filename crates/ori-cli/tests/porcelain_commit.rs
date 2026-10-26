mod support;

use support::Twin;

#[test]
fn commit_rejects_path_arguments_during_a_merge() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"base\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "side"])
        .write("repo/file", b"main\n")
        .fixture("repo", &["commit", "-a", "-q", "-m", "main"])
        .fixture("repo", &["checkout", "side"])
        .write("repo/file", b"side\n")
        .fixture("repo", &["commit", "-a", "-q", "-m", "side"])
        .fixture("repo", &["checkout", "main"]);
    t.both("repo", &["merge", "side"]);
    t.both("repo", &["commit", "-m", "merge", "--", "file"]);
}

#[test]
fn commit_verbose_template_diff_is_not_recorded_in_the_commit() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"contents\n")
        .fixture("repo", &["add", "file"]);
    let editor =
        "sh -c 'printf \"message\\n\\n\" | cat - \"$1\" > \"$1.new\" && mv \"$1.new\" \"$1\"' sh";
    t.both_with_env("repo", &["commit", "-v"], &[("GIT_EDITOR", editor)]);
    t.assert_same_state("repo");
}

#[test]
fn log_color_always_colors_the_commit_header() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"content\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "base"]);
    t.both("repo", &["log", "--color=always", "--no-patch"]);
}
