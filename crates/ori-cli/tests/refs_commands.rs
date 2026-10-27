mod support;
use support::Twin;

fn repo_with_commit() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", b"reference payload\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t
}

#[test]
fn check_ref_format_matches_git_rules_and_modes() {
    let t = repo_with_commit();
    for (args, input) in [
        (vec!["check-ref-format", "refs/heads/topic"], ""),
        (vec!["check-ref-format", "--allow-onelevel", "topic"], ""),
        (
            vec!["check-ref-format", "--normalize", "//refs///heads/topic"],
            "",
        ),
        (vec!["check-ref-format", "--branch", "topic/feature"], ""),
        (vec!["check-ref-format", "refs/heads/a..b"], ""),
    ] {
        let _ = t.both_stdin("repo", &args, input.as_bytes());
    }
}

#[test]
fn update_ref_symbolic_ref_and_show_ref_cover_loose_refs() {
    let t = repo_with_commit();
    t.both("repo", &["update-ref", "refs/heads/topic", "HEAD"]);
    t.both("repo", &["show-ref", "--head"]);
    t.both(
        "repo",
        &["show-ref", "--verify", "--hash", "refs/heads/topic"],
    );
    t.both("repo", &["symbolic-ref", "--short", "HEAD"]);
    t.both(
        "repo",
        &["symbolic-ref", "refs/heads/alias", "refs/heads/topic"],
    );
    t.both(
        "repo",
        &["symbolic-ref", "--no-recurse", "refs/heads/alias"],
    );
    t.both(
        "repo",
        &["update-ref", "--no-deref", "refs/heads/alias", "HEAD"],
    );
    t.assert_same_state("repo");
}

#[test]
fn update_ref_stdin_transaction_and_reflog_match_git() {
    let t = repo_with_commit();
    let id = t.both("repo", &["rev-parse", "HEAD"]);
    let id = id.stdout.trim();
    t.both_stdin(
        "repo",
        &["update-ref", "--stdin"],
        format!(
            "start\ncreate refs/heads/topic {id}\nverify refs/heads/main {id}\nprepare\ncommit\n"
        )
        .as_bytes(),
    );
    t.both("repo", &["reflog", "exists", "refs/heads/topic"]);
    t.both(
        "repo",
        &["reflog", "show", "--format=%gs", "refs/heads/topic"],
    );
    t.assert_same_state("repo");
}

#[test]
fn show_ref_exists_exclude_existing_and_for_each_ref_format() {
    let t = repo_with_commit();
    t.both("repo", &["show-ref", "--exists", "refs/heads/main"]);
    t.both("repo", &["show-ref", "--exists", "refs/heads/missing"]);
    t.both_stdin(
        "repo",
        &["show-ref", "--exclude-existing"],
        b"refs/heads/main\nrefs/heads/new\n",
    );
    t.both(
        "repo",
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname) %(HEAD)",
            "refs/heads",
        ],
    );
}

#[test]
fn packed_refs_and_namespaces_preserve_reference_lookup() {
    let t = repo_with_commit();
    t.both("repo", &["tag", "v1"]);
    t.both("repo", &["branch", "topic"]);
    t.both("repo", &["pack-refs", "--all"]);
    t.both("repo", &["show-ref", "--tags", "--heads"]);
    t.both("repo", &["update-ref", "refs/heads/topic", "HEAD"]);
    t.both("repo", &["show-ref", "--verify", "refs/heads/topic"]);
    t.both(
        "repo",
        &[
            "--namespace=tenant",
            "update-ref",
            "refs/heads/isolated",
            "HEAD",
        ],
    );
    t.both(
        "repo",
        &[
            "--namespace=tenant",
            "show-ref",
            "--verify",
            "refs/heads/isolated",
        ],
    );
}

#[test]
fn update_ref_z_and_suppressed_auto_reflog_match_git() {
    let t = repo_with_commit();
    t.both("repo", &["config", "set", "core.logAllRefUpdates", "true"]);
    t.both_stdin(
        "repo",
        &["update-ref", "--stdin", "-z"],
        b"create refs/heads/zref\0HEAD\0",
    );
    t.both(
        "repo",
        &[
            "update-ref",
            "--no-create-reflog",
            "refs/foo/no-log",
            "HEAD",
        ],
    );
    t.both("repo", &["reflog", "exists", "refs/foo/no-log"]);
}

#[test]
fn reference_format_validation_and_transaction_errors_match_git() {
    let t = repo_with_commit();
    t.both("repo", &["for-each-ref", "--format=%(INVALID)"]);
    t.both("repo", &["for-each-ref", "--format=%(refname:INVALID)"]);
    t.both("repo", &["for-each-ref", "--format=%(objectname:short=0)"]);
    t.both("repo", &["for-each-ref", "--format=%(raw)", "--tcl"]);
    t.both("repo", &["tag", "--list", "--sort=notvalid"]);
    t.both_stdin("repo", &["update-ref", "--stdin"], b"abort\nabort\n");
    t.both_stdin("repo", &["update-ref", "--stdin"], b"prepare\nstart\n");
    t.both_stdin(
        "repo",
        &["update-ref", "--stdin"],
        b"symref-verify refs/heads/main\n",
    );
}

#[test]
fn branch_and_tag_create_list_delete() {
    let t = repo_with_commit();
    t.both("repo", &["branch", "topic"]);
    t.both("repo", &["branch", "--list", "-v"]);
    t.both("repo", &["tag", "lightweight"]);
    t.both("repo", &["tag", "--list", "-n"]);
    t.both("repo", &["tag", "-d", "lightweight"]);
    t.both("repo", &["branch", "-D", "topic"]);
    t.assert_same_state("repo");
}

#[test]
fn deleting_a_ref_deletes_its_reflog() {
    let twin = Twin::new();
    twin.fixture(".", &["init", "-q", "-b", "main", "repo"])
        .fixture("repo", &["commit", "-q", "--allow-empty", "-m", "x"])
        .fixture("repo", &["branch", "doomed"]);
    twin.both("repo", &["update-ref", "-d", "refs/heads/doomed"]);
    twin.assert_same_state("repo");
}
