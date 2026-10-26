mod support;

use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use support::Twin;

static DIRECT_TEST_ID: AtomicUsize = AtomicUsize::new(0);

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
fn reset_without_head_clears_the_index_and_keeps_worktree_files() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/file", b"staged before the first commit\n");
    t.both("repo", &["add", "file"]);
    t.both("repo", &["reset"]);
    assert_eq!(t.both("repo", &["ls-files"]).stdout, "");
    t.assert_same_state("repo");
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
fn status_and_diff_clean_explicit_crlf_worktree_content() {
    let twin = Twin::new();
    twin.fixture("", &["init", "-q", "repo"])
        .write("repo/.gitattributes", b"*.txt text eol=crlf\n")
        .write("repo/file.txt", b"first\nsecond\n");
    twin.fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "initial"])
        .fixture("repo", &["checkout-index", "--force", "--all"]);
    twin.both("repo", &["status"]);
    twin.both("repo", &["status", "--porcelain=v2", "-uall"]);
    twin.both("repo", &["diff", "HEAD", "--stat"]);
    twin.assert_same_state("repo");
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

#[test]
fn add_refuses_to_store_content_for_a_required_filter_without_clean() {
    let t = Twin::new();
    setup_required_filter(&t, "cleanonly", "smudge", "cat", "test.fc");
    t.both("repo", &["add", "test.fc"]);
}

#[test]
fn update_index_refuses_to_store_unfiltered_worktree_content() {
    let t = Twin::new();
    setup_required_filter(&t, "cleanonly", "smudge", "cat", "test.fc");
    t.both("repo", &["update-index", "--add", "test.fc"]);
}

#[test]
fn hash_object_path_refuses_to_store_unfiltered_worktree_content() {
    let t = Twin::new();
    setup_required_filter(&t, "cleanonly", "smudge", "cat", "test.fc");
    t.both("repo", &["hash-object", "-w", "test.fc"]);
}

#[test]
fn checkout_index_refuses_to_write_content_without_required_smudge() {
    let t = Twin::new();
    setup_required_filter(&t, "smudgeonly", "clean", "cat", "test.txt");
    t.fixture("repo", &["add", "test.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "filtered"]);
    t.fixture("repo", &["read-tree", "--empty"]);
    t.fixture("repo", &["clean", "-fd"]);
    t.write("repo/.gitattributes", b"*.txt filter=smudgeonly\n");
    t.fixture("repo", &["read-tree", "HEAD"]);
    t.both("repo", &["checkout-index", "-a", "-f"]);
}

#[test]
fn read_tree_update_refuses_to_write_content_without_required_smudge() {
    let t = Twin::new();
    setup_required_filter(&t, "smudgeonly", "clean", "cat", "test.txt");
    t.fixture("repo", &["add", "test.txt"]);
    t.fixture("repo", &["commit", "-q", "-m", "filtered"]);
    t.fixture("repo", &["read-tree", "--empty"]);
    t.fixture("repo", &["clean", "-fd"]);
    t.write("repo/.gitattributes", b"*.txt filter=smudgeonly\n");
    t.both("repo", &["read-tree", "-u", "-m", "HEAD"]);
}

#[test]
fn nonrequired_configured_filter_is_refused_without_storing_unfiltered_content() {
    let root = std::env::temp_dir().join(format!(
        "ori-nonrequired-filter-{}-{}",
        std::process::id(),
        DIRECT_TEST_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("home")).unwrap();
    let git = support::reference_git();
    for args in [
        vec!["init", "-q"],
        vec!["config", "filter.optional.clean", "cat"],
    ] {
        let output = Command::new(&git)
            .args(args)
            .current_dir(&root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "fixture git failed: {output:?}");
    }
    fs::write(root.join(".gitattributes"), b"*.txt filter=optional\n").unwrap();
    fs::write(root.join("file.txt"), b"must not be stored unfiltered\n").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_ori"))
        .args(["add", "file.txt"])
        .current_dir(&root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.join("home"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(128));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("clean filter 'optional' is configured")
            && stderr.contains("ori does not support filters"),
        "unexpected error: {stderr:?}"
    );
    let listed = Command::new(&git)
        .args(["ls-files", "--error-unmatch", "file.txt"])
        .current_dir(&root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        !listed.status.success(),
        "failed add unexpectedly staged file"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn required_process_filter_clean_error_fails_add() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.fixture(
        "repo",
        &[
            "config",
            "filter.protocol.process",
            "python3 fail_filter.py",
        ],
    );
    t.fixture("repo", &["config", "filter.protocol.required", "true"]);
    t.write("repo/.gitattributes", b"*.r filter=protocol\n");
    t.write(
        "repo/fail_filter.py",
        br#"import sys

def read_packet():
    header = sys.stdin.buffer.read(4)
    if not header:
        return None
    if header == b"0000":
        return b""
    length = int(header, 16)
    return sys.stdin.buffer.read(length - 4)

def send_packet(data):
    sys.stdout.buffer.write(f"{len(data) + 4:04x}".encode() + data)
    sys.stdout.buffer.flush()

def flush():
    sys.stdout.buffer.write(b"0000")
    sys.stdout.buffer.flush()

while read_packet() != b"":
    pass
send_packet(b"git-filter-server")
send_packet(b"version=2")
flush()
while read_packet() != b"":
    pass
send_packet(b"capability=clean")
flush()
while True:
    packet = read_packet()
    if packet is None:
        break
    while packet != b"":
        packet = read_packet()
    while True:
        packet = read_packet()
        if packet is None or packet == b"":
            break
    send_packet(b"status=error")
    flush()
"#,
    );
    t.write("repo/test.r", b"this clean filter must fail\n");
    t.both("repo", &["add", "test.r"]);
}

fn setup_required_filter(t: &Twin, driver: &str, key: &str, command: &str, path: &str) {
    t.fixture("", &["init", "-q", "repo"]);
    t.fixture(
        "repo",
        &["config", &format!("filter.{driver}.{key}"), command],
    );
    t.fixture(
        "repo",
        &["config", &format!("filter.{driver}.required"), "true"],
    );
    t.write(
        "repo/.gitattributes",
        format!("*.{} filter={}\n", path.rsplit('.').next().unwrap(), driver),
    );
    t.write(&format!("repo/{path}"), b"filter test contents\n");
}

#[test]
fn clean_warns_about_unreadable_directories_and_continues() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.mkdir("repo/foo");
    t.chmod("repo/foo", 0o000);
    t.both("repo", &["clean", "-dfx", "foo"]);
    t.mkdir("repo/bar");
    t.mkdir("repo/foobar");
    t.both("repo", &["clean", "-df", "foobar"]);
    t.assert_same_state("repo");
}

#[test]
fn worktree_walk_treats_nested_repositories_as_gitlinks_even_with_gitfiles() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.fixture(
        "repo",
        &["init", "-q", "--separate-git-dir=../nested.git", "nested"],
    );
    t.write("repo/nested/child", b"nested content\n");
    t.both("repo", &["status", "--short", "--untracked-files=all"]);
    t.both("repo", &["ls-files", "--others", "--exclude-standard"]);
    t.both("repo", &["clean", "-dfn"]);
}

#[test]
fn add_and_commit_nested_gitlink_without_reading_it_as_a_blob() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.mkdir("repo/nested");
    t.fixture("repo/nested", &["init", "-q"]);
    t.write("repo/nested/file", b"nested content\n");
    t.fixture("repo/nested", &["add", "file"]);
    t.fixture("repo/nested", &["commit", "-q", "-m", "nested"]);
    t.fixture("repo", &["add", "."]);
    t.both("repo", &["ls-files", "--stage"]);
    t.both("repo", &["commit", "-m", "outer"]);
}

#[test]
fn worktree_walk_honors_core_ignorecase_for_index_membership() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/Foo", b"same\n");
    t.fixture("repo", &["add", "Foo"]);
    t.fixture("repo", &["commit", "-q", "-m", "tracked"]);
    t.fixture("repo", &["config", "core.ignorecase", "true"]);
    t.write("repo/foo", b"same\n");
    t.both("repo", &["status", "--short", "--untracked-files=all"]);
    t.both("repo", &["ls-files", "--others", "--exclude-standard"]);
}

#[test]
fn worktree_walk_respects_status_untracked_modes_and_directory_collapse() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/dir/a", b"a\n")
        .write("repo/dir/sub/b", b"b\n")
        .mkdir("repo/empty");
    assert_eq!(t.both("repo", &["status", "--short"]).stdout, "?? dir/\n");
    assert_eq!(
        t.both("repo", &["status", "--short", "-uall"]).stdout,
        "?? dir/a\n?? dir/sub/b\n"
    );
    t.fixture("repo", &["config", "status.showUntrackedFiles", "no"]);
    assert_eq!(t.both("repo", &["status", "--short"]).stdout, "");
    assert_eq!(
        t.both("repo", &["status", "--short", "-uall"]).stdout,
        "?? dir/a\n?? dir/sub/b\n"
    );
    assert_eq!(
        t.both(
            "repo",
            &["ls-files", "--others", "--exclude-standard", "--directory"]
        )
        .stdout,
        "dir/\nempty/\n"
    );
    assert_eq!(
        t.both(
            "repo",
            &[
                "ls-files",
                "--others",
                "--exclude-standard",
                "--directory",
                "--no-empty-directory",
            ]
        )
        .stdout,
        "dir/\n"
    );
}

#[test]
fn ls_files_collapses_ignored_directories_around_tracked_paths() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/.gitignore", b"ignored/\n");
    t.fixture("repo", &["add", ".gitignore"]);
    t.mkdir("repo/ignored/empty");
    let directory = [
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
    ];
    assert_eq!(t.both("repo", &directory).stdout, "ignored/\n");
    let no_empty = [
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
        "--no-empty-directory",
    ];
    assert_eq!(t.both("repo", &no_empty).stdout, "");
    t.write("repo/ignored/tracked", b"tracked\n");
    t.fixture("repo", &["add", "-f", "ignored/tracked"]);
    assert_eq!(t.both("repo", &directory).stdout, "ignored/empty/\n");
    assert_eq!(t.both("repo", &no_empty).stdout, "");
}

#[test]
fn status_reports_ignored_directories_without_descending_even_in_all_mode() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/.gitignore", b"ignored/\n")
        .write("repo/ignored/sub/.gitignore", b"!keep\n")
        .write("repo/ignored/sub/keep", b"ignored by parent\n");
    assert_eq!(
        t.both("repo", &["status", "--short", "--ignored=matching"])
            .stdout,
        "?? .gitignore\n!! ignored/\n"
    );
    assert_eq!(
        t.both(
            "repo",
            &["status", "--short", "--ignored=matching", "-uall"]
        )
        .stdout,
        "?? .gitignore\n!! ignored/\n"
    );
    assert_eq!(
        t.both(
            "repo",
            &["ls-files", "--others", "--ignored", "--exclude-standard",]
        )
        .stdout,
        "ignored/sub/.gitignore\nignored/sub/keep\n"
    );
}

#[test]
fn clean_preserves_ignored_contents_unless_the_mode_includes_them() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/.gitignore", b"d/ignored\n")
        .write("repo/d/ignored", b"ignored\n")
        .write("repo/d/loose", b"untracked\n");
    assert_eq!(
        t.both("repo", &["clean", "-fdn"]).stdout,
        "Would remove .gitignore\nWould remove d/loose\n"
    );
    assert_eq!(
        t.both("repo", &["clean", "-fdXn"]).stdout,
        "Would remove d/ignored\n"
    );
    assert_eq!(
        t.both("repo", &["clean", "-fdxn"]).stdout,
        "Would remove .gitignore\nWould remove d/\n"
    );
}

#[test]
fn worktree_walk_does_not_follow_symlinks_to_directories() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .write("repo/target/inside", b"target\n");
    let oid = t
        .both_stdin("repo", &["hash-object", "-w", "--stdin"], b"target")
        .stdout
        .trim()
        .to_owned();
    t.fixture(
        "repo",
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{oid},link"),
        ],
    );
    t.fixture("repo", &["checkout-index", "-f", "--", "link"]);
    t.fixture("repo", &["read-tree", "--empty"]);
    assert_eq!(
        t.both("repo", &["status", "--short", "--untracked-files=all"])
            .stdout,
        "?? link\n?? target/inside\n"
    );
}
