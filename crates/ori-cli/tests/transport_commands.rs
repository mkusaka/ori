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
