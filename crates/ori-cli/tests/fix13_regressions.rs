mod support;
use support::Twin;

#[test]
fn local_clone_checks_ownership_and_safe_directory() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "source"])
        .write("source/file", b"content\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-q", "-m", "initial"])
        .fixture(
            "",
            &[
                "config",
                "--global",
                "alias.clone-unsafe",
                "!GIT_TEST_ASSUME_DIFFERENT_OWNER=1 git clone --local source target",
            ],
        );

    t.both("", &["clone-unsafe"]);
    t.fixture("", &["config", "--global", "--add", "safe.directory", "*"]);
    t.both("", &["clone-unsafe"]);
}

#[test]
fn local_git_remote_helper_url_clones_repository() {
    let t = Twin::new();
    let helper_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.build/git/t/t5801")
        .display()
        .to_string();
    let alias = format!("!PATH={helper_dir}:$PATH git clone testgit::$PWD/server local");
    t.fixture("", &["init", "-q", "-b", "main", "server"])
        .write("server/file", b"content\n")
        .fixture("server", &["add", "file"])
        .fixture("server", &["commit", "-q", "-m", "initial"])
        .fixture(
            "",
            &["config", "--global", "alias.clone-through-helper", &alias],
        );
    t.both("", &["clone-through-helper"]);
    t.both("local", &["status", "--short"]);
}

#[test]
fn configured_local_git_remote_helper_is_reported_and_clones() {
    let t = Twin::new();
    let helper_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.build/git/t/t5801")
        .display()
        .to_string();
    let clone_alias = format!(
        "!PATH={helper_dir}:$PATH GIT_TRACE=$PWD/vcs.trace git clone --no-local -c remote.origin.vcs=testgit $PWD/server vcs-clone"
    );
    t.fixture("", &["init", "-q", "-b", "main", "server"])
        .write("server/file", b"content\n")
        .fixture("server", &["add", "file"])
        .fixture("server", &["commit", "-q", "-m", "initial"])
        .fixture(
            "",
            &[
                "config",
                "--global",
                "alias.clone-config-helper",
                &clone_alias,
            ],
        )
        .fixture(
            "",
            &[
                "config",
                "--global",
                "alias.check-helper-trace",
                "!grep -q remote-testgit vcs.trace",
            ],
        );
    t.both("", &["clone-config-helper"]);
    t.both("", &["check-helper-trace"]);
    t.both("vcs-clone", &["status", "--short"]);
}

#[test]
fn invalid_merge_options_and_alias_commands_are_rejected() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"content\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["config", "alias.split-cmdline-fix", "echo \""]);
    t.both("repo", &["split-cmdline-fix"]);
    t.fixture("repo", &["config", "branch.main.mergeoptions", "echo \""]);
    t.both("repo", &["merge", "main"]);
}

#[test]
fn checkout_force_does_not_follow_a_symlinked_parent_when_removing_files() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .mkdir("repo/a/b/c")
        .write("repo/a/b/c/d", b"initial\n")
        .fixture("repo", &["add", "-A"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["tag", "start"])
        .fixture("repo", &["checkout", "-q", "-b", "add-dir"])
        .mkdir("repo/dir")
        .write("repo/dir/f", b"")
        .fixture("repo", &["add", "dir/f"])
        .fixture("repo", &["commit", "-q", "-m", "add dir/f"])
        .fixture(
            "repo",
            &[
                "config",
                "alias.force-checkout-start",
                "!mv dir untracked && ln -s untracked dir && git checkout -q -f start && test -f untracked/f",
            ],
        );
    t.both("repo", &["force-checkout-start"]);
}

#[test]
fn gc_no_prune_keeps_an_unreachable_loose_object() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/tracked", b"reachable\n")
        .fixture("repo", &["add", "tracked"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture(
            "repo",
            &[
                "config",
                "alias.age-orphan",
                "!oid=$(printf 'unreachable\\n' | git hash-object -w --stdin) && prefix=$(printf '%s' \"$oid\" | cut -c1-2) && suffix=$(printf '%s' \"$oid\" | cut -c3-) && touch -t 200001010000 \".git/objects/$prefix/$suffix\"",
            ],
        );
    t.both("repo", &["age-orphan"]);
    t.fixture("repo", &["config", "gc.pruneExpire", "2.days.ago"]);
    t.both("repo", &["gc", "--quiet", "--no-prune", "--no-cruft"]);
    let count = t.both("repo", &["count-objects"]);
    assert!(count.stdout.starts_with("1 objects,"), "{count:?}");
}

#[test]
fn split_commit_graph_replace_writes_a_single_layer() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"one\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "one"])
        .write("repo/file", b"two\n")
        .fixture("repo", &["commit", "-qam", "two"])
        .write("repo/file", b"three\n")
        .fixture("repo", &["commit", "-qam", "three"]);
    let a = t.both("repo", &["rev-list", "-1", "HEAD~2"]);
    let b = t.both("repo", &["rev-list", "-1", "HEAD~1"]);
    let c = t.both("repo", &["rev-list", "-1", "HEAD"]);
    for commit in [&a.stdout, &b.stdout, &c.stdout] {
        t.both_stdin(
            "repo",
            &[
                "commit-graph",
                "write",
                "--split=no-merge",
                "--stdin-commits",
            ],
            commit.as_bytes(),
        );
    }
    t.both("repo", &["commit-graph", "verify"]);
    t.both_stdin(
        "repo",
        &[
            "commit-graph",
            "write",
            "--stdin-commits",
            "--split=replace",
        ],
        b.stdout.as_bytes(),
    );
    t.both("repo", &["commit-graph", "verify"]);
}

#[test]
fn receive_hook_cannot_update_a_ref_to_an_incoming_quarantined_object() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "source"])
        .write("source/file", b"payload\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-q", "-m", "initial"])
        .fixture("", &["init", "--bare", "-q", "remote.git"])
        .write(
            "remote.git/hooks/pre-receive",
            b"#!/bin/sh\nread old new refname\ngit update-ref refs/heads/unrelated \"$new\"\nexit 1\n",
        )
        .chmod("remote.git/hooks/pre-receive", 0o755)
        .fixture("source", &["remote", "add", "origin", "../remote.git"])
        .fixture(
            "source",
            &[
                "config",
                "alias.push-hook",
                "!git push -q origin HEAD:refs/heads/main >/dev/null 2>&1",
            ],
        );
    let outcome = t.both("source", &["push-hook"]);
    assert_ne!(outcome.code, Some(0));
    t.assert_same_state("remote.git");
}

#[test]
fn rev_list_max_zero_parents_lists_root_commits() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["checkout", "--orphan", "unrelated"])
        .write("repo/other", b"other\n")
        .fixture("repo", &["add", "other"])
        .fixture("repo", &["commit", "-q", "-m", "unrelated root"]);
    t.both("repo", &["rev-list", "--max-parents=0", "--all"]);
}

#[test]
fn rev_list_all_includes_detached_head() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"one\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "one"])
        .write("repo/file", b"two\n")
        .fixture("repo", &["commit", "-qam", "two"])
        .fixture("repo", &["checkout", "--detach", "HEAD^"])
        .write("repo/file", b"detached\n")
        .fixture("repo", &["commit", "-qam", "detached"]);
    t.both("repo", &["rev-list", "--all"]);
}

#[test]
fn for_each_ref_push_is_empty_for_invalid_simple_remote_configuration() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"initial\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["update-ref", "refs/remotes/origin/main", "main"])
        .fixture("repo", &["remote", "add", "origin", "nowhere"])
        .fixture("repo", &["config", "branch.main.remote", "origin"])
        .fixture("repo", &["config", "branch.main.merge", "refs/heads/main"])
        .fixture("repo", &["remote", "add", "myfork", "elsewhere"])
        .fixture("repo", &["config", "remote.pushdefault", "myfork"]);
    t.both(
        "repo",
        &[
            "-c",
            "push.default=simple",
            "-c",
            "remote.pushdefault=myfork",
            "for-each-ref",
            "--format=%(refname) %(push)",
            "refs/heads/main",
        ],
    );
}
