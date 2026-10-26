mod support;

use support::Twin;

fn status_formats_match(t: &Twin) {
    t.both("repo", &["status"]);
    t.both("repo", &["status", "--branch"]);
    t.both("repo", &["status", "--short", "--branch"]);
    t.both("repo", &["status", "--porcelain=v2", "--branch"]);
}

fn committed_repo(t: &Twin) {
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/tracked", "content\n")
        .fixture("repo", &["add", "tracked"])
        .fixture("repo", &["commit", "-q", "-m", "initial"]);
}

#[test]
fn detached_head_uses_the_last_checkout_target_from_the_head_reflog() {
    let t = Twin::new();
    committed_repo(&t);
    t.fixture("repo", &["branch", "topic"])
        .fixture("repo", &["tag", "release"])
        .fixture("repo", &["checkout", "--quiet", "--detach", "topic"]);
    status_formats_match(&t);

    t.fixture("repo", &["commit", "--allow-empty", "-q", "-m", "detached"]);
    status_formats_match(&t);

    t.fixture("repo", &["checkout", "--quiet", "--detach", "release"]);
    status_formats_match(&t);

    t.fixture("repo", &["checkout", "--quiet", "--detach", "HEAD"]);
    status_formats_match(&t);
}

#[test]
fn raw_oid_checkout_does_not_borrow_a_tag_name_for_the_same_commit() {
    let t = Twin::new();
    committed_repo(&t);
    t.fixture("repo", &["tag", "release"])
        .fixture("repo", &["checkout", "--quiet", "--detach", "HEAD"]);
    status_formats_match(&t);
}

#[test]
fn detached_head_without_a_checkout_reflog_entry_uses_generic_wording() {
    let t = Twin::new();
    committed_repo(&t);
    t.fixture("repo", &["checkout", "--quiet", "--detach", "HEAD"])
        .fixture("repo", &["reflog", "expire", "--expire=now", "--all"]);
    status_formats_match(&t);
}

#[test]
fn interactive_rebase_in_progress_does_not_get_a_detached_head_header() {
    let t = Twin::new();
    committed_repo(&t);
    t.fixture("repo", &["branch", "topic"])
        .fixture("repo", &["checkout", "--quiet", "topic"])
        .write("repo/topic-only", "topic\n")
        .fixture("repo", &["add", "topic-only"])
        .fixture("repo", &["commit", "-q", "-m", "topic"])
        .fixture("repo", &["checkout", "--quiet", "main"])
        .write("repo/main-only", "main\n")
        .fixture("repo", &["add", "main-only"])
        .fixture("repo", &["commit", "-q", "-m", "main"])
        .fixture("repo", &["checkout", "--quiet", "topic"])
        .fixture(
            "repo",
            &["config", "sequence.editor", "sed -i.bak '1s/^pick/edit/'"],
        )
        .fixture("repo", &["rebase", "-i", "main"]);
    status_formats_match(&t);
}

#[test]
fn bisect_detached_head_status_formats_match_git() {
    let t = Twin::new();
    committed_repo(&t);
    for message in ["second", "third", "fourth"] {
        t.write("repo/tracked", format!("{message}\n"));
        t.fixture("repo", &["commit", "-q", "-a", "-m", message]);
    }
    t.fixture("repo", &["bisect", "start"])
        .fixture("repo", &["bisect", "bad", "HEAD"])
        .fixture("repo", &["bisect", "good", "HEAD~3"]);
    status_formats_match(&t);
}
