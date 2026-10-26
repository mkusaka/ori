mod support;

use support::Twin;

#[test]
fn rebase_preserves_an_ancient_author_timestamp() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/base", b"base\n")
        .fixture("repo", &["add", "base"])
        .fixture("repo", &["commit", "-q", "-m", "base"]);

    for (path, date, message) in [
        ("old.one", "@12345 +0400", "Old one"),
        ("old.two", "@23456 +0500", "Old two"),
        ("old.three", "@34567 +0600", "Old three"),
    ] {
        t.write(&format!("repo/{path}"), b"");
        t.both("repo", &["add", path]);
        t.both("repo", &["commit", "-q", "--date", date, "-m", message]);
    }

    let reference = t.reference("repo", &["rebase", "--onto", "HEAD^^", "HEAD^"]);
    let candidate = t.candidate("repo", &["rebase", "--onto", "HEAD^^", "HEAD^"]);
    assert_eq!(reference.code, Some(0), "{reference:?}");
    assert_eq!(candidate.code, Some(0), "{candidate:?}");

    let reference = t.reference("repo", &["cat-file", "commit", "HEAD"]);
    let candidate = t.candidate("repo", &["cat-file", "commit", "HEAD"]);
    assert_eq!(candidate.stdout, reference.stdout);
    assert!(
        candidate
            .stdout
            .contains("author A U Thor <author@example.com> 34567 +0600\n"),
        "rebase changed the ancient author timestamp: {candidate:?}"
    );
}

#[test]
fn rebase_reports_the_invalid_onto_revision() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/file", b"contents\n")
        .fixture("repo", &["add", "file"])
        .fixture("repo", &["commit", "-q", "-m", "initial"]);

    for outcome in [
        t.reference("repo", &["rebase", "--onto", "invalid-ref", "HEAD", "HEAD"]),
        t.candidate("repo", &["rebase", "--onto", "invalid-ref", "HEAD", "HEAD"]),
    ] {
        assert_ne!(outcome.code, Some(0));
        assert!(outcome.stderr.contains("invalid-ref"), "{outcome:?}");
    }
}

#[test]
fn bare_clone_can_update_its_head_branch() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "source"])
        .write("source/file", b"contents\n")
        .fixture("source", &["add", "file"])
        .fixture("source", &["commit", "-q", "-m", "initial"])
        .fixture("source", &["tag", "snapshot"]);

    t.both("", &["clone", "--bare", "source", "clone.git"]);
    t.both("clone.git", &["rev-parse", "HEAD"]);
    t.both("", &["clone", "--mirror", "source", "mirror.git"]);
    t.both("mirror.git", &["rev-parse", "refs/tags/snapshot"]);
    t.both(
        "",
        &[
            "clone",
            "--ref-format=files",
            "--mirror",
            "source",
            "files.git",
        ],
    );
    t.both("files.git", &["rev-parse", "--show-ref-format"]);
}

#[test]
fn remote_prune_maps_mirror_refspec_destinations() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "parent"])
        .write("parent/file", b"contents\n")
        .fixture("parent", &["add", "file"])
        .fixture("parent", &["commit", "-q", "-m", "initial"])
        .fixture("", &["init", "-q", "--bare", "mirror"]);

    t.fixture(
        "mirror",
        &[
            "remote",
            "add",
            "--mirror=fetch",
            "-f",
            "parent",
            "../parent",
        ],
    )
    .fixture("parent", &["branch", "-m", "main", "renamed"])
    .fixture("mirror", &["fetch", "parent"]);
    for outcome in [
        t.reference("mirror", &["remote", "prune", "parent"]),
        t.candidate("mirror", &["remote", "prune", "parent"]),
    ] {
        assert_eq!(outcome.code, Some(0), "{outcome:?}");
    }
    for outcome in [
        t.reference("mirror", &["rev-parse", "--verify", "refs/heads/main"]),
        t.candidate("mirror", &["rev-parse", "--verify", "refs/heads/main"]),
    ] {
        assert_ne!(
            outcome.code,
            Some(0),
            "stale mirror ref was not pruned: {outcome:?}"
        );
    }
    t.both("mirror", &["rev-parse", "refs/heads/renamed"]);
}

#[test]
fn fsck_allows_encoded_newline_with_unrecognized_scheme_and_gitlink() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write(
            "repo/.gitmodules",
            b"[submodule \"foo\"]\n\tpath = sub\n\turl = ../sub\n",
        )
        .fixture("repo", &["add", ".gitmodules"])
        .fixture(
            "repo",
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000,1111111111111111111111111111111111111111,sub",
            ],
        )
        .fixture("repo", &["commit", "-q", "-m", "submodule"]);
    t.reference("repo", &["checkout", "--orphan", "newscheme"]);
    t.candidate("repo", &["checkout", "--orphan", "newscheme"]);
    t.write(
        "repo/.gitmodules",
        b"[submodule \"foo\"]\n\turl = \"data://acjbkd%0akajfdickajkd\"\n",
    );
    t.both("repo", &["add", ".gitmodules"]);
    t.both(
        "repo",
        &["commit", "-q", "-m", "gitmodules with unrecognized scheme"],
    );
    t.fixture("", &["init", "-q", "--bare", "destination"])
        .fixture("destination", &["config", "transfer.fsckObjects", "true"]);

    for outcome in [
        t.reference("repo", &["push", "../destination", "HEAD"]),
        t.candidate("repo", &["push", "../destination", "HEAD"]),
    ] {
        assert_eq!(outcome.code, Some(0), "{outcome:?}");
    }
}

#[test]
fn reset_after_rebasing_a_tag_does_not_follow_a_dangling_branch() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/n1.t", b"n1\n")
        .fixture("repo", &["add", "n1.t"])
        .fixture("repo", &["commit", "-q", "-m", "n1"])
        .fixture("repo", &["tag", "n1"])
        .write("repo/n2.t", b"n2\n")
        .fixture("repo", &["add", "n2.t"])
        .fixture("repo", &["commit", "-q", "-m", "n2"])
        .fixture("repo", &["tag", "n2"])
        .write("repo/n3.t", b"n3\n")
        .fixture("repo", &["add", "n3.t"])
        .fixture("repo", &["commit", "-q", "-m", "n3"])
        .fixture("repo", &["tag", "n3"])
        .fixture("repo", &["config", "notes.rewrite.rebase", "true"])
        .fixture("repo", &["config", "notes.rewriteRef", "refs/notes/*"])
        .fixture("repo", &["notes", "add", "-m", "a note", "n3"]);

    t.reference("repo", &["rebase", "--onto", "n1", "n2"]);
    t.candidate("repo", &["rebase", "--onto", "n1", "n2"]);
    t.fixture("repo", &["reset", "--hard", "n3"])
        .fixture("repo", &["checkout", "n1"])
        .write("repo/n3.t", b"n3\n")
        .write("repo/n4.t", b"n4\n")
        .fixture("repo", &["add", "n3.t", "n4.t"])
        .fixture("repo", &["commit", "-q", "-m", "n34"]);

    t.reference("repo", &["rebase", "HEAD", "n3"]);
    t.candidate("repo", &["rebase", "HEAD", "n3"]);

    let reset = t.candidate("repo", &["reset", "--hard"]);
    assert_eq!(
        reset.code,
        Some(0),
        "a failed tag-based rebase left HEAD unusable for the following rebase test: {reset:?}"
    );
}

#[test]
fn push_recurse_submodules_check_rejects_unpublished_gitlinks() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "--bare", "subremote.git"])
        .fixture(
            "",
            &[
                "--git-dir=subremote.git",
                "symbolic-ref",
                "HEAD",
                "refs/heads/main",
            ],
        )
        .fixture("", &["init", "-q", "-b", "main", "sub-source"])
        .write("sub-source/file", b"initial\n")
        .fixture("sub-source", &["add", "file"])
        .fixture("sub-source", &["commit", "-q", "-m", "initial"])
        .fixture("sub-source", &["push", "-u", "../subremote.git", "main"])
        .fixture("", &["init", "-q", "-b", "main", "parent"])
        .write("parent/base", b"base\n")
        .fixture("parent", &["add", "base"])
        .fixture("parent", &["commit", "-q", "-m", "base"])
        .fixture("", &["init", "-q", "--bare", "pub.git"])
        .fixture(
            "",
            &[
                "--git-dir=pub.git",
                "symbolic-ref",
                "HEAD",
                "refs/heads/main",
            ],
        )
        .fixture("parent", &["remote", "add", "origin", "../pub.git"])
        .fixture("parent", &["push", "-u", "origin", "main"])
        .fixture(
            "parent",
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../subremote.git",
                "sub",
            ],
        )
        .write("parent/sub/unpublished", b"not on the submodule remote\n")
        .fixture("parent/sub", &["add", "unpublished"])
        .fixture("parent/sub", &["commit", "-q", "-m", "unpublished"])
        .fixture("parent", &["add", "sub"])
        .fixture("parent", &["commit", "-q", "-m", "advance submodule"]);

    let published_superproject_tip = t.both("pub.git", &["rev-parse", "refs/heads/main"]);
    for outcome in [
        t.reference(
            "parent",
            &["push", "--recurse-submodules=check", "origin", "main"],
        ),
        t.candidate(
            "parent",
            &["push", "--recurse-submodules=check", "origin", "main"],
        ),
    ] {
        assert_ne!(
            outcome.code,
            Some(0),
            "unpublished submodule push succeeded: {outcome:?}"
        );
    }
    let current_superproject_tip = t.both("pub.git", &["rev-parse", "refs/heads/main"]);
    assert_eq!(
        current_superproject_tip.stdout,
        published_superproject_tip.stdout
    );
}

#[test]
fn rm_resolves_an_absent_path_with_only_unmerged_index_stages() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "base", "repo"])
        .write("repo/numbers", b"1\n2\n3\n4\n5\n6\n7\n8\n9\n")
        .write("repo/letters", b"a\nb\nc\nd\ne\nf\ng\nh\ni\n")
        .write("repo/content", b"in the way\n")
        .fixture("repo", &["add", "numbers", "letters", "content"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "side1"])
        .fixture("repo", &["branch", "side2"])
        .fixture("repo", &["checkout", "-q", "side1"])
        .write("repo/numbers", b"1\n2\nthree\n4\n5\n6\n7\n8\n9\n")
        .fixture("repo", &["mv", "letters", "letters_side1"])
        .fixture("repo", &["mv", "content", "file_or_directory"])
        .fixture("repo", &["add", "numbers"])
        .fixture("repo", &["commit", "-q", "-m", "side1"])
        .fixture("repo", &["checkout", "-q", "side2"])
        .fixture("repo", &["rm", "-q", "numbers"])
        .fixture("repo", &["mv", "letters", "letters_side2"])
        .mkdir("repo/file_or_directory")
        .write("repo/file_or_directory/world", b"hello\n")
        .fixture("repo", &["add", "file_or_directory/world"])
        .fixture("repo", &["commit", "-q", "-m", "side2"])
        .fixture("repo", &["checkout", "-q", "-b", "resolution", "side1"]);

    assert_ne!(t.reference("repo", &["merge", "side2"]).code, Some(0));
    assert_ne!(t.candidate("repo", &["merge", "side2"]).code, Some(0));
    t.write("repo/numbers", b"1\n2\nthree\n4\n5\n6\n7\n8\n9\n");
    t.both("repo", &["add", "numbers"]);
    t.both("repo", &["add", "letters_side1"]);
    t.both("repo", &["rm", "letters"]);
    t.both("repo", &["rm", "letters_side2"]);
    t.both("repo", &["add", "file_or_directory~HEAD"]);
    t.both("repo", &["mv", "file_or_directory~HEAD", "wanted_content"]);
    t.both("repo", &["commit", "-q", "-m", "resolved"]);
    t.assert_same_state("repo");

    t.both("repo", &["switch", "--orphan", "newbase"]);
    t.both("repo", &["ls-files"]);
    t.write("repo/numbers", b"1\n2\n3\n4\n5\n6\n7\n8\n9\n")
        .fixture("repo", &["add", "numbers"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["branch", "newside1"])
        .fixture("repo", &["branch", "newside2"])
        .fixture("repo", &["checkout", "-q", "newside1"])
        .write("repo/numbers", b"1\n2\nthree\n4\n5\n6\n7\n8\n9\n")
        .fixture("repo", &["add", "numbers"])
        .fixture("repo", &["commit", "-q", "-m", "side1"])
        .fixture("repo", &["checkout", "-q", "newside2"])
        .write("repo/numbers", b"1\n2\ndrei\n4\n5\n6\n7\n8\n9\n")
        .fixture("repo", &["add", "numbers"])
        .fixture("repo", &["commit", "-q", "-m", "side2"])
        .fixture(
            "repo",
            &["checkout", "-q", "-b", "newresolution", "newside1"],
        );
    assert_ne!(t.reference("repo", &["merge", "newside2"]).code, Some(0));
    assert_ne!(t.candidate("repo", &["merge", "newside2"]).code, Some(0));
    t.both("repo", &["checkout", "--theirs", "numbers"]);
    t.both("repo", &["add", "-u", "numbers"]);
    t.both("repo", &["commit", "-q", "-m", "resolved"]);
    t.assert_same_state("repo");
}
