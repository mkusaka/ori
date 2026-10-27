mod support;

use support::Twin;

#[test]
fn clone_fetch_and_push_match_git() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file.txt", "initial\n")
        .fixture("source", &["add", "file.txt"])
        .fixture("source", &["commit", "-m", "initial"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);

    twin.both(".", &["clone", "remote.git", "clone"]);
    twin.both("clone", &["rev-parse", "HEAD"]);
    twin.both("clone", &["ls-files", "--stage"]);

    twin.write("clone/next.txt", "next\n")
        .fixture("clone", &["add", "next.txt"])
        .fixture("clone", &["commit", "-m", "next"]);
    twin.both("clone", &["push", "origin", "HEAD:refs/heads/main"]);
    twin.both("remote.git", &["show-ref", "refs/heads/main"]);
    twin.both("clone", &["fetch", "origin"]);
}

#[test]
fn fetch_pack_download_matches_git() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file.txt", "packed\n")
        .fixture("source", &["add", "file.txt"])
        .fixture("source", &["commit", "-m", "packed"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture(".", &["init", "client"]);

    twin.both(
        "client",
        &[
            "fetch-pack",
            "--no-progress",
            "../remote.git",
            "refs/heads/main",
        ],
    );
    twin.assert_same_state("client");
}

#[test]
fn fetch_refspec_does_not_resolve_a_short_tag_name() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-b", "main"])
        .write("file.txt", "tag target\n")
        .fixture(".", &["add", "file.txt"])
        .fixture(".", &["commit", "-m", "tag target"])
        .fixture(".", &["tag", "-a", "-m", "tag target", "anno"])
        .fixture(".", &["init", "five"]);

    twin.both("five", &["fetch", "-q", "..", "anno:five"]);
}

#[test]
fn fetch_refuses_to_update_the_checked_out_branch_without_permission() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-b", "main"])
        .write("file.txt", "base\n")
        .fixture(".", &["add", "file.txt"])
        .fixture(".", &["commit", "-m", "base"])
        .fixture(".", &["branch", "side"])
        .write("file.txt", "main\n")
        .fixture(".", &["commit", "-am", "main"]);

    twin.both(".", &["fetch", ".", "side:main"]);
}

#[test]
fn clone_keeps_large_fetches_packed_like_git() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"]);
    for index in 0..110 {
        twin.write(
            &format!("source/file-{index:03}"),
            format!("contents {index}\n"),
        );
    }
    twin.fixture("source", &["add", "."])
        .fixture("source", &["commit", "-m", "large tree"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);

    twin.both(".", &["clone", "-q", "--no-local", "remote.git", "clone"]);
    twin.both("clone", &["count-objects"]);
}

#[test]
fn fetch_into_a_packed_repository_can_read_a_kept_pack() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-b", "main", "source"])
        .write("source/base", "base\n")
        .fixture("source", &["add", "base"])
        .fixture("source", &["commit", "-m", "base"])
        .fixture(
            ".",
            &["clone", "--no-local", "--bare", "source", "clone.git"],
        );
    for index in 0..110 {
        twin.write(
            &format!("source/file-{index:03}"),
            format!("contents {index}\n"),
        );
    }
    twin.fixture("source", &["add", "."])
        .fixture("source", &["commit", "-m", "large tree"]);

    twin.both(
        ".",
        &["--git-dir=clone.git", "fetch", "origin", "main:main"],
    );
    twin.both(".", &["--git-dir=clone.git", "rev-parse", "main"]);
}

#[test]
fn clone_shallow_since_with_no_matching_commits_fails_like_git() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file.txt", "old history\n")
        .fixture("source", &["add", "file.txt"])
        .fixture("source", &["commit", "-m", "old history"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);

    twin.both(
        ".",
        &[
            "clone",
            "-q",
            "--no-local",
            "--shallow-since",
            "9000000000 +0700",
            "remote.git",
            "clone",
        ],
    );
}

#[test]
fn bundle_create_verify_and_list_heads_match_git() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "repo"])
        .write("repo/file.txt", "bundled\n")
        .fixture("repo", &["add", "file.txt"])
        .fixture("repo", &["commit", "-m", "bundle"]);

    twin.both("repo", &["bundle", "create", "snapshot.bundle", "HEAD"]);
    twin.both("repo", &["bundle", "list-heads", "snapshot.bundle"]);
    twin.both("repo", &["bundle", "verify", "snapshot.bundle"]);
}

#[test]
fn pull_rebase_replays_local_commits_onto_the_fetched_upstream() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/base.txt", "base\n")
        .fixture("source", &["add", "base.txt"])
        .fixture("source", &["commit", "-m", "base"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"])
        .fixture(".", &["clone", "remote.git", "client"]);
    twin.write("client/local.txt", "local\n")
        .fixture("client", &["add", "local.txt"])
        .fixture("client", &["commit", "-m", "local"])
        .write("source/upstream.txt", "upstream\n")
        .fixture("source", &["add", "upstream.txt"])
        .fixture("source", &["commit", "-m", "upstream"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"]);

    twin.both("client", &["pull", "--rebase", "--quiet"]);
    twin.both("client", &["log", "--format=%s", "-2"]);
    twin.assert_same_state("client");
}

#[test]
fn remote_configuration_and_empty_ls_remote_match_git() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "client"])
        .both("client", &["remote", "add", "origin", "../remote.git"]);

    twin.both("client", &["remote", "get-url", "origin"]);
    twin.both("client", &["remote", "-v"]);
    twin.both("client", &["ls-remote", "../remote.git"]);
    twin.assert_same_state("client");
}

#[test]
fn fetch_deepen_extends_shallow_history_and_updates_shallow_file() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "one\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "one"])
        .write("source/file", "two\n")
        .fixture("source", &["commit", "-am", "two"])
        .write("source/file", "three\n")
        .fixture("source", &["commit", "-am", "three"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);
    let root_commit = twin
        .both("source", &["rev-parse", "HEAD~2"])
        .stdout
        .trim()
        .to_owned();

    twin.both(
        ".",
        &[
            "clone",
            "--quiet",
            "--no-local",
            "--depth=1",
            "remote.git",
            "client",
        ],
    );
    twin.both("client", &["fetch", "--quiet", "--deepen=2", "origin"]);
    twin.both("client", &["rev-parse", "--is-shallow-repository"]);
    twin.both("client", &["cat-file", "-e", &root_commit]);
}

#[test]
fn force_with_lease_empty_expectation_rejects_an_existing_remote_ref() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/base", "base\n")
        .fixture("source", &["add", "base"])
        .fixture("source", &["commit", "-m", "base"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);
    twin.both(".", &["clone", "--quiet", "remote.git", "client"]);
    twin.fixture("source", &["branch", "feature"])
        .fixture("source", &["push", "../remote.git", "feature"]);
    twin.both("client", &["switch", "-c", "feature"]);
    twin.write("client/local", "local\n")
        .fixture("client", &["add", "local"])
        .fixture("client", &["commit", "-m", "local"]);

    twin.both(
        "client",
        &["push", "--force-with-lease=feature:", "origin", "feature"],
    );
}

#[test]
fn fetch_can_want_an_unadvertised_object_when_upload_pack_allows_it() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "source"])
        .write("source/file", "reachable\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "reachable"]);
    let blob = twin.both_stdin(
        "source",
        &["hash-object", "-w", "--stdin"],
        b"unreachable\n",
    );
    twin.fixture(
        "source",
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    )
    .fixture(".", &["init", "client"]);

    twin.both(
        "client",
        &[
            "fetch-pack",
            "--no-progress",
            "../source",
            blob.stdout.trim(),
        ],
    );
    assert_eq!(
        twin.reference("client", &["cat-file", "-e", blob.stdout.trim()])
            .code,
        Some(0)
    );
    assert_eq!(
        twin.candidate("client", &["cat-file", "-e", blob.stdout.trim()])
            .code,
        Some(0)
    );
}

#[test]
fn fetch_hide_refs_excludes_hidden_local_tips_from_negotiation() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "one\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "one"])
        .fixture("source", &["tag", "reachable"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("source", &["push", "../remote.git", "refs/tags/reachable"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"])
        .both(".", &["clone", "--quiet", "remote.git", "client"]);
    twin.both("client", &["config", "--add", "fetch.hideRefs", "refs"]);
    twin.both(
        "client",
        &["config", "--add", "fetch.hideRefs", "!refs/tags/"],
    );
    twin.both("client", &["fetch", "--quiet", "origin"]);
}

#[test]
fn fetch_follow_remote_head_obeys_create_and_never_modes() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "main\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "main"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"])
        .both(".", &["clone", "--quiet", "remote.git", "client"]);
    twin.both(
        "client",
        &["update-ref", "--no-deref", "-d", "refs/remotes/origin/HEAD"],
    );
    twin.both(
        "client",
        &["config", "remote.origin.followRemoteHEAD", "never"],
    );
    twin.both("client", &["fetch", "origin"]);
    twin.both(
        "client",
        &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"],
    );

    twin.both(
        "client",
        &["config", "remote.origin.followRemoteHEAD", "create"],
    );
    twin.both("client", &["fetch", "origin"]);
    twin.both("client", &["symbolic-ref", "refs/remotes/origin/HEAD"]);
}

#[test]
fn branch_track_accepts_a_remote_tracking_start_point() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "main\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "main"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"])
        .both(".", &["clone", "--quiet", "remote.git", "client"]);

    twin.both(
        "client",
        &[
            "config",
            "--add",
            "remote.origin.fetch",
            "refs/heads/main:refs/heads/upstream",
        ],
    );
    twin.both("client", &["fetch", "--quiet", "origin"]);
    twin.both("client", &["branch", "--track", "topic", "origin/main"]);
    twin.both("client", &["config", "get", "branch.topic.remote"]);
    twin.both("client", &["config", "get", "branch.topic.merge"]);
}

#[test]
fn fetch_set_upstream_records_remote_and_merge_ref() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "main\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "main"])
        .fixture(".", &["init", "--bare", "--initial-branch=main", "client"])
        .both("client", &["remote", "add", "origin", "../source"]);

    twin.both("client", &["fetch", "origin", "--set-upstream", "main"]);
    twin.both("client", &["config", "get", "branch.main.remote"]);
    twin.both("client", &["config", "get", "branch.main.merge"]);
}

#[test]
fn negotiate_only_reports_common_commits_without_fetching() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/base", "base\n")
        .fixture("source", &["add", "base"])
        .fixture("source", &["commit", "-m", "base"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);
    twin.both(".", &["clone", "--quiet", "remote.git", "client"]);
    twin.both("client", &["config", "protocol.version", "2"]);
    twin.write("client/local", "local\n")
        .fixture("client", &["add", "local"])
        .fixture("client", &["commit", "-m", "local"]);
    let common = twin.reference("remote.git", &["rev-parse", "HEAD"]);

    let reference = twin.reference(
        "client",
        &[
            "fetch",
            "--no-tags",
            "--negotiate-only",
            "--negotiation-tip=HEAD",
            "origin",
        ],
    );
    let candidate = twin.candidate(
        "client",
        &[
            "fetch",
            "--no-tags",
            "--negotiate-only",
            "--negotiation-tip=HEAD",
            "origin",
        ],
    );
    assert_eq!(reference.code, Some(0), "{}", reference.stderr);
    assert_eq!(candidate.code, Some(0), "{}", candidate.stderr);
    assert!(
        reference
            .stdout
            .lines()
            .any(|line| line == common.stdout.trim())
    );
    assert!(
        candidate
            .stdout
            .lines()
            .any(|line| line == common.stdout.trim())
    );
}

#[test]
fn signed_push_is_refused_when_the_receiver_does_not_advertise_signing() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/base", "base\n")
        .fixture("source", &["add", "base"])
        .fixture("source", &["commit", "-m", "base"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);
    twin.both(".", &["clone", "--quiet", "remote.git", "client"]);
    twin.write("client/next", "next\n")
        .fixture("client", &["add", "next"])
        .fixture("client", &["commit", "-m", "next"]);

    twin.both("client", &["push", "--signed", "origin", "HEAD"]);
}

#[test]
fn clone_shallow_exclude_stops_before_excluded_history() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "one\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "one"])
        .write("source/file", "two\n")
        .fixture("source", &["commit", "-am", "two"])
        .fixture("source", &["branch", "excluded"]);
    let excluded_commit = twin
        .both("source", &["rev-parse", "HEAD"])
        .stdout
        .trim()
        .to_owned();
    twin.write("source/file", "three\n")
        .fixture("source", &["commit", "-am", "three"])
        .fixture("source", &["push", "--all", "../remote.git"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);

    twin.both(
        ".",
        &[
            "clone",
            "--quiet",
            "--no-local",
            "--single-branch",
            "--branch=main",
            "--shallow-exclude=excluded",
            "remote.git",
            "client",
        ],
    );
    twin.both("client", &["rev-parse", "--is-shallow-repository"]);
    let reference = twin.reference("client", &["cat-file", "-e", &excluded_commit]);
    let candidate = twin.candidate("client", &["cat-file", "-e", &excluded_commit]);
    assert_eq!(reference.code, Some(1));
    assert_ne!(candidate.code, Some(0), "excluded history was transferred");
}

#[test]
fn ls_remote_symref_and_sort_are_applied_to_the_remote_refs() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "branch\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "branch"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"])
        .fixture(".", &["init", "client"])
        .both("client", &["remote", "add", "origin", "../remote.git"]);

    twin.both(
        "client",
        &[
            "ls-remote",
            "--quiet",
            "--symref",
            "--sort=-refname",
            "origin",
        ],
    );
}

#[test]
fn upload_pack_hide_refs_filters_remote_advertisements() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "tag target\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "tag target"])
        .fixture("source", &["tag", "hidden"])
        .fixture("source", &["push", "../remote.git", "HEAD:refs/heads/main"])
        .fixture("source", &["push", "../remote.git", "refs/tags/hidden"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"])
        .fixture(
            "remote.git",
            &["config", "uploadpack.hideRefs", "refs/tags"],
        )
        .fixture(".", &["init", "client"]);

    twin.both("client", &["ls-remote", "--quiet", "../remote.git"]);
}

#[test]
fn fetch_prune_config_removes_stale_branches_and_tags() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "--bare", "remote.git"])
        .fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "one\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "one"])
        .fixture("source", &["branch", "stale"])
        .fixture("source", &["tag", "remote-tag"])
        .fixture("source", &["push", "--all", "../remote.git"])
        .fixture("source", &["push", "--tags", "../remote.git"])
        .fixture("remote.git", &["symbolic-ref", "HEAD", "refs/heads/main"]);
    twin.both(".", &["clone", "--quiet", "remote.git", "client"]);
    twin.both("client", &["tag", "local-only"]);
    twin.fixture("source", &["push", "--delete", "../remote.git", "stale"])
        .fixture(
            "source",
            &["push", "--delete", "../remote.git", "refs/tags/remote-tag"],
        );
    twin.both("client", &["config", "fetch.prune", "true"]);
    twin.both("client", &["config", "fetch.pruneTags", "true"]);
    twin.both("client", &["fetch", "--quiet", "origin"]);
    twin.both(
        "client",
        &[
            "show-ref",
            "--verify",
            "--quiet",
            "refs/remotes/origin/stale",
        ],
    );
    twin.both("client", &["tag", "--list"]);
}

#[test]
fn branch_track_local_and_inherit_modes_configure_upstreams() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-b", "main", "repo"])
        .write("repo/file", "content\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-m", "initial"])
        .fixture("repo", &["config", "branch.main.remote", "origin"])
        .fixture(
            "repo",
            &["config", "branch.main.merge", "refs/heads/upstream"],
        );

    twin.both("repo", &["branch", "--track", "direct", "main"]);
    twin.both("repo", &["config", "get", "branch.direct.remote"]);
    twin.both("repo", &["config", "get", "branch.direct.merge"]);
    twin.both(
        "repo",
        &["checkout", "--track=inherit", "-b", "inherited", "main"],
    );
    twin.both("repo", &["config", "get", "branch.inherited.remote"]);
    twin.both("repo", &["config", "get", "branch.inherited.merge"]);
}

#[test]
fn fetch_set_upstream_without_a_selected_branch_does_not_configure_tracking() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-b", "main", "source"])
        .write("source/file", "content\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-m", "initial"])
        .fixture(".", &["init", "-b", "main", "client"])
        .both("client", &["remote", "add", "origin", "../source"]);

    twin.both("client", &["fetch", "--quiet", "--set-upstream", "origin"]);
    twin.both("client", &["config", "get", "branch.main.remote"]);
}

#[test]
fn ssh_command_arguments_follow_the_variant_of_the_configured_program() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "repo"]);
    for name in ["ssh", "plink", "plink.exe", "tortoiseplink", "uplink"] {
        let path = format!("fake ssh/{name}");
        twin.write(
            &path,
            "#!/bin/sh\necho \"${0##*/}: $*\" >>ssh.log\nexit 1\n",
        )
        .chmod(&path, 0o755);
    }
    let run = |env: &[(&str, &str)], args: &[&str]| {
        let mut full = vec!["-c", "protocol.version=0"];
        full.extend_from_slice(args);
        twin.both_with_env("repo", &full, env);
    };
    for name in ["ssh", "plink", "tortoiseplink", "uplink"] {
        let program = format!("../fake ssh/{name}");
        run(&[("GIT_SSH", &program)], &["ls-remote", "[myhost:123]:src"]);
        run(&[("GIT_SSH", &program)], &["ls-remote", "user@myhost:src"]);
    }
    run(
        &[("GIT_SSH_COMMAND", "'../fake ssh/plink.exe' -v")],
        &["ls-remote", "[myhost:123]:src"],
    );
    run(
        &[("GIT_SSH", "../fake ssh/plink"), ("GIT_SSH_VARIANT", "ssh")],
        &["ls-remote", "[myhost:123]:src"],
    );
    run(
        &[("GIT_SSH", "../fake ssh/tortoiseplink")],
        &["fetch", "-4", "[myhost:123]:src"],
    );
    run(
        &[("GIT_SSH", "../fake ssh/ssh")],
        &["fetch", "-4", "-6", "user@myhost:src"],
    );
    run(
        &[
            ("GIT_SSH", "../fake ssh/uplink"),
            ("GIT_SSH_VARIANT", "simple"),
        ],
        &["fetch", "-4", "myhost:src"],
    );
    for url in [
        "ssh://host.xz:22/~repo",
        "ssh://host.xz:/home/user/repo",
        "ssh://[user@::1]:22/~repo",
        "ssh://user@[::1]:/home/user/repo",
        "git+ssh://host.xz/repo",
        "[::1]:/~repo",
        "user@[::1]:rep",
        "[user@myhost:123]:src",
        "ssh://-remote/repo.git",
        "remote:-repo.git",
    ] {
        run(&[("GIT_SSH", "../fake ssh/ssh")], &["ls-remote", url]);
    }
    twin.assert_same_state("repo");
}

#[test]
fn clone_of_an_existing_directory_named_like_host_path_is_local() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "foo:bar"])
        .write("foo:bar/file", "content\n")
        .fixture("foo:bar", &["add", "file"])
        .fixture("foo:bar", &["commit", "-q", "-m", "initial"]);
    twin.both(".", &["clone", "foo:bar", "foobar"]);
    twin.both("foobar", &["log", "--format=%H %s"]);
    twin.both("foobar", &["config", "remote.origin.url"]);
}

#[test]
fn fetch_pack_diag_url_reports_how_each_url_form_is_parsed() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "repo"]);
    for url in [
        "ssh+git://host/~re:po",
        "git+ssh://user@[::1]:/repo",
        "ssh://user@::1:/~re/po",
        "ssh://User@[::1]:22/repo",
        "ssh://user@h:abc/x",
        "git://user@[::1]:/~re:po",
        "git://User@host:22/re/po",
        "file://User@[::1]/~repo",
        "file:///repo",
        "./[::1]:23:repo",
        "./file:[:aa/~repo",
        "host:re:po",
        "[::1]:/~re/po",
        "/abs/repo",
    ] {
        twin.both("repo", &["fetch-pack", "--diag-url", url]);
    }
}

#[test]
fn fetch_with_a_glob_refspec_downloads_the_matched_refs_and_follows_tags() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"])
        .write("src/a", "a\n")
        .fixture("src", &["add", "a"])
        .fixture("src", &["commit", "-q", "-m", "a"])
        .fixture(".", &["clone", "-q", "src", "one"])
        .write("src/b", "b\n")
        .fixture("src", &["add", "b"])
        .fixture("src", &["commit", "-q", "-m", "b"])
        .fixture("src", &["branch", "newbranch"])
        .fixture("src", &["tag", "newtag"]);
    twin.both(
        "one",
        &["fetch", "../src", "+refs/heads/*:refs/remotes/origin/*"],
    );
    twin.both("one", &["cat-file", "-t", "refs/remotes/origin/main"]);
    twin.both("one", &["rev-parse", "--verify", "refs/tags/newtag"]);
}

#[test]
fn fetch_backfills_annotated_tags_on_history_the_client_already_has() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"])
        .write("src/a", "a\n")
        .fixture("src", &["add", "a"])
        .fixture("src", &["commit", "-q", "-m", "a"])
        .fixture(".", &["clone", "-q", "src", "one"])
        .fixture("src", &["tag", "-a", "-m", "old", "old"])
        .write("src/b", "b\n")
        .fixture("src", &["add", "b"])
        .fixture("src", &["commit", "-q", "-m", "b"]);
    twin.both("one", &["fetch"]);
    twin.both("one", &["cat-file", "-t", "refs/tags/old"]);
}

#[test]
fn fetch_from_a_shallow_repository_needs_update_shallow_for_new_roots() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"]);
    for n in ["1", "2", "3"] {
        twin.write("src/f", n)
            .fixture("src", &["add", "f"])
            .fixture("src", &["commit", "-q", "-m", n]);
    }
    twin.fixture(
        ".",
        &["clone", "-q", "--no-local", "--depth=1", "src", "shallow"],
    )
    .fixture(".", &["init", "-q", "-b", "main", "other"])
    .write("other/x", "x")
    .fixture("other", &["add", "x"])
    .fixture("other", &["commit", "-q", "-m", "x"]);
    let refspec = "refs/heads/*:refs/remotes/shallow/*";
    twin.both("other", &["fetch", "../shallow/.git", refspec]);
    twin.both("other", &["for-each-ref"]);
    // Git also prints "error: Could not read <parent>" here; compare the result only.
    let args = ["fetch", "--update-shallow", "../shallow/.git", refspec];
    assert_eq!(
        twin.candidate("other", &args).code,
        twin.reference("other", &args).code
    );
    twin.assert_same_state("other");
}

#[test]
fn fetch_prune_options_and_url_fetches_follow_git() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"])
        .write("src/a", "a\n")
        .fixture("src", &["add", "a"])
        .fixture("src", &["commit", "-q", "-m", "a"])
        .fixture("src", &["branch", "gone"])
        .fixture("src", &["tag", "gone-tag"])
        .fixture(".", &["clone", "-q", "src", "one"])
        .fixture("src", &["branch", "-D", "gone"])
        .fixture("src", &["tag", "-d", "gone-tag"]);
    twin.both("one", &["fetch", "--no-prune"]);
    twin.both("one", &["for-each-ref"]);
    let url = "../src";
    let heads = "+refs/heads/*:refs/remotes/origin/*";
    twin.both(
        "one",
        &["-c", "remote.origin.prune=true", "fetch", url, heads],
    );
    twin.both("one", &["for-each-ref"]);
    twin.both("one", &["-c", "fetch.prune=true", "fetch", url, heads]);
    twin.both("one", &["for-each-ref"]);
    twin.both("one", &["fetch", "--prune", "--prune-tags", url]);
    twin.both("one", &["for-each-ref"]);
}

#[test]
fn command_line_config_does_not_reach_the_receiving_repository() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "local"])
        .write("local/a", "a\n")
        .fixture("local", &["add", "a"])
        .fixture("local", &["commit", "-q", "-m", "a"])
        .fixture(".", &["init", "-q", "-b", "main", "remote"])
        .write("remote/b", "b\n")
        .fixture("remote", &["add", "b"])
        .fixture("remote", &["commit", "-q", "-m", "b"]);
    let push = [
        "-c",
        "receive.denyCurrentBranch=false",
        "push",
        "--force",
        "../remote",
        "main",
    ];
    assert_eq!(
        twin.candidate("local", &push).code,
        twin.reference("local", &push).code
    );
    twin.both("remote", &["rev-parse", "main"]);
}

#[test]
fn history_of_a_shallow_clone_stops_at_its_shallow_roots() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"]);
    for n in ["1", "2", "3"] {
        twin.write("src/f", n)
            .fixture("src", &["add", "f"])
            .fixture("src", &["commit", "-q", "-m", n]);
    }
    twin.fixture(
        ".",
        &["clone", "-q", "--no-local", "--depth=2", "src", "shallow"],
    )
    .fixture("shallow", &["commit-graph", "write", "--reachable"]);
    twin.both("shallow", &["rev-list", "--count", "HEAD"]);
    twin.both("shallow", &["log", "--format=%s %p"]);
    twin.both("shallow", &["rev-list", "--parents", "HEAD"]);
}

#[test]
fn fetch_pack_reports_only_requested_refs_and_missing_ones() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"]);
    for name in ["A", "B", "C"] {
        twin.fixture("src", &["commit", "-q", "--allow-empty", "-m", name])
            .fixture("src", &["branch", name])
            .fixture("src", &["tag", &format!("t{name}")]);
    }
    twin.fixture(".", &["init", "-q", "one"])
        .fixture(".", &["init", "-q", "two"])
        .fixture(".", &["init", "-q", "three"]);
    twin.both(
        "one",
        &[
            "fetch-pack",
            "--no-progress",
            "../src",
            "refs/tags/tB",
            "refs/heads/C",
            "refs/heads/C",
        ],
    );
    twin.both(
        "two",
        &[
            "fetch-pack",
            "--no-progress",
            "../src",
            "refs/heads/A",
            "refs/heads/xyz",
        ],
    );
    twin.both_stdin(
        "three",
        &[
            "fetch-pack",
            "--stdin",
            "--no-progress",
            "../src",
            "refs/heads/A",
        ],
        b"refs/heads/B\nrefs/heads/A\n",
    );
}

#[test]
fn push_refspecs_expand_like_git_push() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"])
        .write("src/a", "a\n")
        .fixture("src", &["add", "a"])
        .fixture("src", &["commit", "-q", "-m", "first"])
        .fixture("src", &["tag", "frotz"])
        .fixture("src", &["branch", "old"])
        .write("src/b", "b\n")
        .fixture("src", &["add", "b"])
        .fixture("src", &["commit", "-q", "-m", "second"]);
    let cases: &[(&[&str], &[&str])] = &[
        (&["refs/heads/main", "refs/heads/old"], &[":"]),
        (&["refs/remotes/origin/main"], &["main:origin/main"]),
        (&["refs/heads/frotz", "refs/tags/frotz"], &["main:frotz"]),
        (&[], &["frotz"]),
        (&[], &["@:branch"]),
        (&[], &["main^:branch"]),
        (&["refs/heads/main"], &[":nothere"]),
        (&["refs/heads/main"], &["main", "nonexist"]),
        (&["refs/heads/main"], &["HEAD:refs/onelevel"]),
    ];
    for (i, (remote_refs, args)) in cases.iter().enumerate() {
        let remote = format!("remote{i}");
        twin.fixture(".", &["init", "-q", "--bare", &remote]);
        for name in *remote_refs {
            twin.fixture(
                "src",
                &[
                    "push",
                    "-q",
                    &format!("../{remote}"),
                    &format!("old:{name}"),
                ],
            );
        }
        let mut push = vec!["push", "-q"];
        let target = format!("../{remote}");
        push.push(&target);
        push.extend_from_slice(args);
        assert_eq!(
            twin.candidate("src", &push).code,
            twin.reference("src", &push).code,
            "exit status of {push:?}"
        );
        twin.both(&remote, &["for-each-ref"]);
    }
}

#[test]
fn shallow_boundary_uses_each_commits_shortest_depth() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"]);
    for message in ["one", "two", "three"] {
        twin.fixture("src", &["commit", "-q", "--allow-empty", "-m", message]);
    }
    twin.fixture("src", &["switch", "-q", "-c", "branch"]);
    for message in ["four", "five"] {
        twin.fixture("src", &["commit", "-q", "--allow-empty", "-m", message]);
    }
    twin.fixture("src", &["switch", "-q", "main"])
        .fixture("src", &["merge", "-q", "--no-ff", "-m", "merge", "branch"]);
    let clone = [
        "clone",
        "-q",
        "--bare",
        "--depth",
        "3",
        "--no-local",
        "src",
        "deep.git",
    ];
    assert_eq!(
        twin.candidate(".", &clone).code,
        twin.reference(".", &clone).code
    );
    twin.both("deep.git", &["config", "--get-all", "remote.origin.fetch"]);
    let history = |twin: &Twin| {
        // Equal commit dates make log order a tie-break detail; compare sets.
        let lines = |out: support::Outcome| {
            let mut lines = out.stdout.lines().map(str::to_owned).collect::<Vec<_>>();
            lines.sort();
            lines
        };
        let args = ["log", "--format=%s", "--all"];
        assert_eq!(
            lines(twin.candidate("deep.git", &args)),
            lines(twin.reference("deep.git", &args))
        );
    };
    history(&twin);
    let deepen = ["fetch", "-q", "origin", "--deepen=1"];
    assert_eq!(
        twin.candidate("deep.git", &deepen).code,
        twin.reference("deep.git", &deepen).code
    );
    history(&twin);
}

#[test]
fn push_status_lines_and_rejections_match_git() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"])
        .write("src/f", "1\n")
        .fixture("src", &["add", "f"])
        .fixture("src", &["commit", "-q", "-m", "one"])
        .fixture("src", &["tag", "-a", "-m", "t", "v1"])
        .fixture("src", &["branch", "other"])
        .fixture(".", &["init", "-q", "--bare", "r"]);
    twin.both(
        "src",
        &["push", "../r", "main", "v1", "HEAD:refs/foo/bar", "other"],
    );
    twin.both("src", &["push", "../r", "main"]);
    twin.write("src/f", "2\n")
        .fixture("src", &["commit", "-q", "-a", "-m", "two"]);
    twin.both("src", &["push", "../r", "main"]);
    twin.fixture("src", &["reset", "-q", "--hard", "HEAD~1"])
        .write("src/f", "3\n")
        .fixture("src", &["commit", "-q", "-a", "-m", "three"]);
    twin.both("src", &["push", "../r", "main"]);
    twin.both(
        "src",
        &["push", "--porcelain", "--dry-run", "../r", "main", "other"],
    );
    twin.both("src", &["push", "../r", "+main", "other:refs/heads/other2"]);
    twin.both("src", &["push", "--porcelain", "../r", ":other2"]);
    twin.fixture("src", &["tag", "-f", "-a", "-m", "t2", "v1"]);
    twin.both("src", &["push", "../r", "v1"]);
    twin.both("r", &["for-each-ref"]);
}

#[test]
fn receive_hooks_run_in_git_dir_with_deletions_first() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"])
        .write("src/f", "1\n")
        .fixture("src", &["add", "f"])
        .fixture("src", &["commit", "-q", "-m", "one"])
        .fixture(".", &["init", "-q", "-b", "trunk", "remote"])
        .fixture("src", &["push", "-q", "../remote", "main:a", "main:b"])
        .write("src/f", "2\n")
        .fixture("src", &["commit", "-q", "-a", "-m", "two"]);
    for hook in ["pre-receive", "post-receive"] {
        let path = format!("remote/.git/hooks/{hook}");
        twin.write(
            &path,
            format!("#!/bin/sh\nsed 's/^/{hook} /' >>../hooks.log\n"),
        )
        .chmod(&path, 0o755);
    }
    for hook in ["update", "post-update"] {
        let path = format!("remote/.git/hooks/{hook}");
        twin.write(
            &path,
            format!("#!/bin/sh\necho {hook} \"$@\" >>../hooks.log\n"),
        )
        .chmod(&path, 0o755);
    }
    let push = [
        "push",
        "-q",
        "../remote",
        "main:a",
        ":b",
        ":refs/heads/none",
    ];
    assert_eq!(
        twin.candidate("src", &push).code,
        twin.reference("src", &push).code
    );
    let alone = ["push", "-q", "../remote", ":refs/heads/none"];
    assert_eq!(
        twin.candidate("src", &alone).code,
        twin.reference("src", &alone).code
    );
    twin.both("remote", &["for-each-ref"]);
    twin.assert_same_state("remote");
}

#[test]
fn push_default_remote_applies_on_a_detached_head() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "src"])
        .fixture("src", &["commit", "-q", "--allow-empty", "-m", "one"])
        .fixture(".", &["init", "-q", "--bare", "down.git"])
        .fixture("src", &["push", "-q", "../down.git", "main"])
        .fixture("src", &["commit", "-q", "--allow-empty", "-m", "two"])
        .fixture("src", &["checkout", "-q", "--detach"])
        .fixture("src", &["config", "remote.down.url", "../down.git"])
        .fixture("src", &["config", "remote.pushdefault", "down"])
        .fixture("src", &["config", "push.default", "matching"]);
    twin.both("src", &["push"]);
    twin.both("down.git", &["for-each-ref"]);
    twin.fixture(".", &["init", "-q", "--bare", "empty.git"]);
    twin.both("src", &["push", "../empty.git", ":"]);
}
