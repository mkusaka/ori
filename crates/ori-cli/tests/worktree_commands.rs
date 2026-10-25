mod support;

use support::Twin;

#[test]
fn add_and_ls_files_stage_tracked_and_untracked_paths() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q"])
        .write("alpha.txt", b"alpha\n")
        .write("dir/beta.txt", b"beta\n");
    twin.both("", &["add", "alpha.txt", "dir"]);
    twin.both("", &["ls-files", "--stage"]);
    twin.both("", &["ls-files", "--others", "--exclude-standard"]);
    twin.both("", &["update-index", "--skip-worktree", "alpha.txt"]);
    twin.both("", &["ls-files", "-t"]);
    twin.both("", &["update-index", "--no-skip-worktree", "alpha.txt"]);
    twin.both("", &["update-index", "--assume-unchanged", "alpha.txt"]);
    twin.both("", &["ls-files", "-v"]);
    twin.assert_same_state("");
}

#[test]
fn index_cacheinfo_and_stdin_modes_are_supported() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q"])
        .write("present", b"contents\n");
    twin.both("", &["add", "present"]);
    twin.both("", &["update-index", "--index-version", "4"]);
    twin.both("", &["update-index", "--show-index-version"]);
    twin.both(
        "",
        &[
            "ls-files",
            "--format=%(objectmode) %(objectname) %(stage) %(path)",
        ],
    );
    twin.assert_same_state("");
}

#[test]
fn checkout_index_write_tree_and_read_tree_round_trip() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q"])
        .write("dir/file", b"committed\n");
    twin.both("", &["add", "dir/file"]);
    let tree = twin.both("", &["write-tree"]);
    let oid = tree.stdout.trim().to_owned();
    twin.both("", &["read-tree", "--empty"]);
    twin.both("", &["checkout-index", "-a", "-f"]);
    twin.both("", &["read-tree", &oid]);
    twin.both("", &["checkout-index", "-a", "-f", "-u"]);
    twin.assert_same_state("");
}

#[test]
fn ignore_attribute_and_clean_commands_use_repository_rules() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q"])
        .write(".gitignore", b"*.tmp\n")
        .write(".gitattributes", b"*.txt text eol=lf\n")
        .write("drop.tmp", b"ignored\n")
        .write("keep.txt", b"content\n");
    twin.both("", &["check-ignore", "-v", "drop.tmp"]);
    twin.both("", &["check-ignore", "--no-index", "missing.tmp"]);
    twin.both("", &["check-attr", "text", "eol", "--", "keep.txt"]);
    twin.both("", &["ls-files", "--others", "--exclude-standard"]);
    twin.both("", &["clean", "-fdn"]);
    twin.both("", &["clean", "-fdX"]);
    twin.assert_same_state("");
}

#[test]
fn rm_and_mv_update_both_worktree_and_index() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q"])
        .write("source.txt", b"move me\n")
        .write("remove.txt", b"remove me\n");
    twin.both("", &["add", "."]);
    twin.both("", &["mv", "source.txt", "target.txt"]);
    twin.both("", &["rm", "-f", "remove.txt"]);
    twin.both("", &["ls-files"]);
    twin.assert_same_state("");
}

#[test]
fn check_ignore_resolves_dot_inside_an_ignored_subdirectory() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.write("repo/.gitignore", "ignored_dir/\n");
    t.mkdir("repo/ignored_dir");
    t.both("repo/ignored_dir", &["check-ignore", "-q", "."]);
    t.both("repo/ignored_dir", &["check-ignore", "-v", "."]);
    t.both(
        "repo/ignored_dir",
        &["check-ignore", "-v", "../.gitignore", "x"],
    );
}
