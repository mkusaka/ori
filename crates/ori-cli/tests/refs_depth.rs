mod support;
use support::Twin;

fn history() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"one\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "one"]);
    t.fixture("repo", &["branch", "older"]);
    t.write("repo/file", b"two\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture(
        "repo",
        &[
            "commit",
            "-q",
            "-m",
            "two\n\nbody line\n\nReviewed-by: A U Thor <author@example.com>",
        ],
    );
    t.fixture("repo", &["branch", "topic"]);
    t.fixture("repo", &["tag", "v1", "HEAD~"]);
    t.fixture("repo", &["tag", "-a", "-m", "release", "v2", "HEAD"]);
    t.fixture("repo", &["update-ref", "refs/remotes/origin/main", "HEAD~"]);
    t.fixture("repo", &["remote", "add", "origin", "."]);
    t.fixture("repo", &["config", "set", "branch.topic.remote", "origin"]);
    t.fixture(
        "repo",
        &["config", "set", "branch.topic.merge", "refs/heads/main"],
    );
    t
}

#[test]
fn tag_create_reflog_uses_short_commit_and_short_date() {
    let t = history();
    t.both("repo", &["tag", "--create-reflog", "tag-with-reflog"]);
    t.both(
        "repo",
        &[
            "reflog",
            "show",
            "--format=%gs",
            "refs/tags/tag-with-reflog",
        ],
    );
}

#[test]
fn show_keeps_multiple_explicit_commits_in_argument_order() {
    let t = history();
    t.both(
        "repo",
        &["show", "--no-patch", "--format=%H", "HEAD~", "HEAD"],
    );
}

#[test]
fn for_each_ref_formats_commit_contents_trailers_and_upstream_metadata() {
    let t = history();
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(refname:short)|%(objectname:short=12)|%(contents:subject)|%(contents:lines=2)|%(trailers:key=Reviewed-by)|%(upstream:track,nobracket)|%(upstream:remotename)|%(upstream:remoteref)",
            "refs/heads/topic",
        ],
    );
    for format in [
        "%(trailers:only)",
        "%(trailers:only=no)",
        "%(trailers:unfold)",
        "%(trailers:key=Reviewed-by,valueonly)",
        "%(trailers:separator=%x2C,key=Reviewed-by)",
        "%(trailers:key_value_separator=%x2C,key=Reviewed-by)",
    ] {
        t.both(
            "repo",
            &[
                "for-each-ref",
                &format!("--format={format}"),
                "refs/heads/main",
            ],
        );
    }
}

#[test]
fn push_atoms_follow_push_default_and_remote_push_refspecs() {
    let t = history();
    t.fixture("repo", &["remote", "add", "myfork", "elsewhere"]);
    t.fixture("repo", &["config", "set", "remote.pushDefault", "myfork"]);
    t.fixture("repo", &["config", "set", "push.default", "current"]);
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(push)|%(push:short)",
            "refs/heads/main",
        ],
    );
    t.fixture(
        "repo",
        &[
            "config",
            "set",
            "remote.myfork.push",
            "refs/heads/*:refs/heads/pushed/*",
        ],
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(push)|%(push:remotename)|%(push:remoteref)",
            "refs/heads/main",
        ],
    );
}

#[test]
fn for_each_ref_supports_reachability_filters_and_revision_atoms() {
    let t = history();
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--contains=HEAD~",
            "--format=%(refname:short)|%(ahead-behind:older)|%(is-base:older)|%(describe:tags=true)",
            "refs/heads",
        ],
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(refname)|%(describe)|%(*describe)",
        ],
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(describe:tags)|%(describe:abbrev=12)",
            "refs/heads",
        ],
    );
    t.fixture("repo", &["tag", "-a", "-m", "tagged", "tagname"]);
    t.fixture("repo", &["tag", "-a", "-m", "tag foo", "tag-foo"]);
    t.fixture("repo", &["tag", "-a", "-m", "tag bar", "tag-bar"]);
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(describe:exclude=*-bar)",
            "refs/heads/main",
        ],
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--merged=HEAD~",
            "--format=%(refname:short)",
            "refs/heads",
        ],
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--no-contains=HEAD~",
            "--format=%(refname:short)",
            "refs/heads",
        ],
    );
}

#[test]
fn for_each_ref_matches_git_trailer_modifiers_and_folding() {
    let t = history();
    t.write("repo/trailer-message", b"trailers: test\n\nBody paragraph.\n\nReviewed-by: A U Thor <author@example.com>\nSigned-off-by: A U Thor <author@example.com>\n[ v2 updated patch description ]\nAcked-by: A U Thor\n  <author@example.com>\n");
    t.fixture(
        "repo",
        &["commit", "--allow-empty", "-F", "trailer-message"],
    );
    for format in [
        "%(trailers)",
        "%(trailers:unfold)",
        "%(trailers:only)",
        "%(trailers:only=no)",
        "%(trailers:only=no,only=true)",
        "%(trailers:key=Acked-by)",
        "%(trailers:key=nonexistent)",
        "%(trailers:key=Acked-by,unfold)",
    ] {
        t.both(
            "repo",
            &[
                "for-each-ref",
                &format!("--format={format}"),
                "refs/heads/main",
            ],
        );
    }
}

#[test]
fn for_each_ref_handles_nested_formatting_quoting_start_after_and_root_refs() {
    let t = history();
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(if)%(HEAD)%(then)current%(else)other%(end):%(align:width=10,position=right)%(refname:short)%(end)",
            "refs/heads",
        ],
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--shell",
            "--format=ref=%(refname:short)",
            "refs/heads/topic",
        ],
    );
    t.both(
        "repo",
        &["for-each-ref", "--format=%(refname)", "--include-root-refs"],
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--start-after=refs/heads/older",
            "--format=%(refname)",
        ],
    );
}

#[test]
fn for_each_ref_patterns_include_prefix_and_exclude_glob_subtrees() {
    let t = history();
    for name in ["foo/one", "foo/two", "foo/three", "bar", "baz"] {
        t.fixture("repo", &["tag", name]);
    }
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--exclude=refs/tags/foo",
            "refs/tags/",
        ],
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(refname)",
            "--exclude=refs/tags/foo/t*",
            "refs/tags/",
        ],
    );
}

#[test]
fn branch_listing_uses_format_sort_reachability_and_verbose_tracking() {
    let t = history();
    t.both(
        "repo",
        &[
            "branch",
            "--list",
            "--sort=-committerdate",
            "--format=%(refname:short)|%(objectname:short=10)|%(if)%(HEAD)%(then)*%(end)",
        ],
    );
    t.both("repo", &["branch", "--list", "--contains", "HEAD~"]);
    t.both("repo", &["branch", "--list", "--merged", "HEAD~"]);
    t.both("repo", &["branch", "-vv"]);
}

#[test]
fn branch_and_tag_listings_support_explicit_columns() {
    let t = history();
    for name in [
        "a1", "aa1", "cba", "t210", "t211", "v0.2.1", "v1.0", "v1.0.1", "v1.1.3",
    ] {
        t.fixture("repo", &["tag", name]);
    }
    t.fixture("repo", &["branch", "a/b/c"]);
    t.fixture("repo", &["branch", "topic2"]);
    t.both("repo", &["tag", "--list", "--column=row"]);
    t.fixture("repo", &["config", "set", "column.tag", "row"]);
    t.fixture("repo", &["config", "set", "column.ui", "dense"]);
    t.both_with_env("repo", &["tag", "--list"], &[("COLUMNS", "40")]);
    t.both("repo", &["branch", "--list", "--column=column"]);
}

#[test]
fn tag_listing_uses_format_annotation_version_sort_and_reachability() {
    let t = history();
    t.fixture("repo", &["tag", "v10", "HEAD"]);
    t.fixture("repo", &["tag", "v3", "HEAD~"]);
    t.both("repo", &["tag", "--list", "--sort=version:refname"]);
    t.both("repo", &["tag", "--list", "-n2"]);
    t.both(
        "repo",
        &[
            "tag",
            "--list",
            "--contains",
            "HEAD~",
            "--format=%(refname:short)|%(contents:subject)",
        ],
    );
    t.both("repo", &["tag", "--list", "--merged", "HEAD~"]);
}
