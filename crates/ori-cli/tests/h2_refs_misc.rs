mod support;
use support::Twin;

fn committed_repo() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/Documentation/guide.txt", b"guide\n")
        .write("repo/root.txt", b"root\n");
    t.fixture("repo", &["add", "."]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t
}

#[test]
fn ls_tree_trailing_slash_lists_directory_contents() {
    let t = committed_repo();
    t.both("repo", &["ls-tree", "-l", "HEAD", "Documentation/"]);
}

#[test]
fn branch_all_verbose_lists_remote_head_when_head_is_detached() {
    let t = committed_repo();
    t.fixture("", &["clone", "-q", "repo", "clone"]);
    t.fixture("clone", &["checkout", "-q", "--detach", "HEAD"]);
    t.both("clone", &["branch", "-a", "-v"]);
}

#[test]
fn describe_all_keeps_reference_namespace_in_the_name() {
    let t = committed_repo();
    t.fixture("repo", &["tag", "v1"]);
    t.write("repo/root.txt", b"next\n");
    t.fixture("repo", &["commit", "-qam", "next"]);
    t.both("repo", &["describe", "--all", "HEAD"]);
}

#[test]
fn describe_all_counts_the_commit_set_difference_across_merges() {
    let t = committed_repo();
    t.fixture("repo", &["branch", "side"]);
    t.write("repo/root.txt", b"side one\n");
    t.fixture("repo", &["commit", "-qam", "side one"]);
    t.write("repo/root.txt", b"side two\n");
    t.fixture("repo", &["commit", "-qam", "side two"]);
    t.fixture("repo", &["tag", "side-point"]);
    t.fixture("repo", &["checkout", "-q", "main"]);
    t.write("repo/root.txt", b"main point\n");
    t.fixture("repo", &["commit", "-qam", "main point"]);
    t.fixture("repo", &["tag", "main-point"]);
    t.fixture(
        "repo",
        &["merge", "--no-ff", "-q", "side", "-m", "merge side"],
    );
    t.write("repo/root.txt", b"after merge\n");
    t.fixture("repo", &["commit", "-qam", "after merge"]);
    t.fixture("repo", &["checkout", "-q", "--detach", "HEAD"]);
    t.fixture("repo", &["branch", "-D", "main"]);
    t.fixture("repo", &["branch", "-D", "side"]);
    t.both("repo", &["describe", "--all", "HEAD"]);
}

#[test]
fn shortlog_accepts_revision_ranges() {
    let t = committed_repo();
    t.write("repo/root.txt", b"second\n");
    t.fixture("repo", &["commit", "-qam", "second"]);
    t.write("repo/root.txt", b"third\n");
    t.fixture("repo", &["commit", "-qam", "third"]);
    t.both("repo", &["shortlog", "-sn", "HEAD~2..HEAD"]);
}

#[test]
fn rev_parse_emits_each_argument_with_the_mode_active_at_that_position() {
    let t = committed_repo();
    t.write("repo/root.txt", b"second\n");
    t.fixture("repo", &["commit", "-qam", "second"]);
    t.both(
        "repo",
        &[
            "rev-parse",
            "HEAD",
            "HEAD~1^{tree}",
            "--abbrev-ref",
            "HEAD",
            "--show-toplevel",
        ],
    );
}

#[test]
fn rev_parse_short_keeps_mode_outputs_when_verifying_a_revision() {
    let t = committed_repo();
    t.both(
        "repo",
        &[
            "rev-parse",
            "--git-dir",
            "--is-inside-git-dir",
            "--is-bare-repository",
            "--is-inside-work-tree",
            "--show-ref-format",
            "--short",
            "--verify",
            "HEAD",
        ],
    );
}

#[test]
fn count_objects_reports_repacked_pack_disk_usage() {
    let t = committed_repo();
    t.fixture("repo", &["repack", "-a", "-d", "-q"]);
    t.both("repo", &["count-objects", "-v"]);
}

#[test]
fn fsck_connectivity_handles_unreferenced_commit_objects() {
    let t = committed_repo();
    let tree = t.both("repo", &["rev-parse", "HEAD^{tree}"]);
    t.fixture(
        "repo",
        &["commit-tree", tree.stdout.trim(), "-m", "unreferenced"],
    );
    t.both("repo", &["fsck", "--connectivity-only"]);
}

#[test]
fn fsck_dangling_packed_commits_follow_git_object_order() {
    let t = committed_repo();
    for name in ["dangling-a", "dangling-b", "dangling-c", "dangling-d"] {
        t.fixture("repo", &["checkout", "-qb", name, "main"])
            .write(&format!("repo/{name}.txt"), format!("{name}\n"))
            .fixture("repo", &["add", &format!("{name}.txt")])
            .fixture("repo", &["commit", "-q", "-m", name]);
    }
    t.fixture("repo", &["repack", "-a", "-d", "-q"]);
    for name in ["dangling-a", "dangling-b", "dangling-c", "dangling-d"] {
        t.fixture("repo", &["update-ref", "-d", &format!("refs/heads/{name}")]);
    }
    t.both("repo", &["fsck", "--connectivity-only", "--no-reflogs"]);
}

#[test]
fn fsck_rejects_shell_commands_in_committed_gitmodules() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write(
            "repo/.gitmodules",
            b"[submodule \"submodule\"]\n\tpath = submodule\n\turl = ../child\n\tupdate = !false\n",
        )
        .fixture("repo", &["add", ".gitmodules"])
        .fixture(
            "repo",
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000,1111111111111111111111111111111111111111,submodule",
            ],
        )
        .fixture("repo", &["commit", "-q", "-m", "unsafe update command"]);

    t.both("repo", &["fsck"]);
}

#[test]
fn fsck_rejects_shell_commands_in_nested_gitmodules_files() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write(
            "repo/nested/.gitmodules",
            b"[submodule \"nested\"]\n\tpath = nested\n\turl = ../child\n\tupdate = !false\n",
        )
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "nested config"]);

    let fsck = t.both("repo", &["fsck"]);
    assert_eq!(fsck.code, Some(1));
}

#[test]
fn name_rev_and_merge_base_share_ancestor_walks() {
    let t = committed_repo();
    t.write("repo/root.txt", b"second\n");
    t.fixture("repo", &["commit", "-qam", "second"]);
    t.fixture("repo", &["branch", "side", "HEAD~1"]);
    t.write("repo/root.txt", b"main tip\n");
    t.fixture("repo", &["commit", "-qam", "main tip"]);
    t.fixture("repo", &["checkout", "-q", "side"]);
    t.write("repo/side.txt", b"side\n");
    t.fixture("repo", &["add", "side.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "side tip"]);
    t.fixture("repo", &["commit-graph", "write", "--reachable"]);
    t.both("repo", &["name-rev", "HEAD~1"]);
    t.both("repo", &["merge-base", "main", "side"]);
}
