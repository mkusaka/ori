mod support;

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use support::Twin;

static NEXT: AtomicUsize = AtomicUsize::new(0);

#[test]
fn blame_matches_git_across_moves_merges_and_renames() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);

    let base = concat!(
        "header stable\n",
        "moved block alpha has enough alphanumeric characters\n",
        "moved block beta has enough alphanumeric characters\n",
        "moved block gamma has enough alphanumeric characters\n",
        "middle stable\n",
        "tail stable\n",
    );
    t.write("repo/story.txt", base)
        .write("repo/notes.txt", b"notes from base\n")
        .fixture("repo", &["add", "story.txt", "notes.txt"])
        .fixture("repo", &["commit", "-q", "-m", "base"])
        .fixture("repo", &["checkout", "-q", "-b", "topic"]);

    let moved = concat!(
        "header stable\n",
        "middle stable\n",
        "tail stable\n",
        "moved block alpha has enough alphanumeric characters\n",
        "moved block beta has enough alphanumeric characters\n",
        "moved block gamma has enough alphanumeric characters\n",
    );
    t.write("repo/story.txt", moved)
        .fixture("repo", &["add", "story.txt"])
        .fixture("repo", &["commit", "-q", "-m", "move block"])
        .fixture("repo", &["checkout", "-q", "main"]);

    t.write("repo/notes.txt", b"notes changed on main\n")
        .fixture("repo", &["add", "notes.txt"])
        .fixture("repo", &["commit", "-q", "-m", "main change"])
        .fixture(
            "repo",
            &["merge", "--no-ff", "-q", "-m", "merge topic", "topic"],
        )
        .fixture("repo", &["mv", "story.txt", "renamed.txt"])
        .fixture("repo", &["commit", "-q", "-m", "rename story"]);

    t.both("repo", &["blame", "--line-porcelain", "-M", "renamed.txt"]);
}

fn commit_file(t: &Twin, path: &str, contents: &str, message: &str) {
    t.write(&format!("repo/{path}"), contents)
        .fixture("repo", &["add", path])
        .fixture("repo", &["commit", "-q", "-m", message]);
}

#[test]
fn merge_hands_lines_to_parents_in_order() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    let numbered = |line: &dyn Fn(usize) -> String| -> String {
        (1..=10)
            .map(|i| match i {
                5 => format!("{}shared\n", line(i)),
                _ => line(i),
            })
            .collect()
    };
    commit_file(
        &t,
        "f",
        &(1..=10).map(|i| format!("line {i}\n")).collect::<String>(),
        "base",
    );
    t.fixture("repo", &["checkout", "-q", "-b", "side"]);
    commit_file(
        &t,
        "f",
        &numbered(&|i| format!("line {i}\n")),
        "side adds shared",
    );
    t.fixture("repo", &["checkout", "-q", "main"]);
    let main = numbered(&|i| match i {
        1..=8 => format!("main {i}\n"),
        _ => format!("line {i}\n"),
    });
    commit_file(&t, "f", &main, "main rewrites and adds shared");
    t.fixture(
        "repo",
        &["merge", "-q", "-s", "ours", "--no-commit", "side"],
    );
    let merged = numbered(&|i| match i {
        1 => "main 1\n".to_owned(),
        _ => format!("line {i}\n"),
    });
    commit_file(&t, "f", &merged, "merge side, closer to it");
    t.both("repo", &["blame", "--porcelain", "f"]);
}

#[test]
fn porcelain_names_previous_only_when_a_parent_had_the_file() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    commit_file(&t, "lib.c", "one\ntwo\nthree\n", "base");
    commit_file(
        &t,
        "copy.c",
        "one\ntwo\nthree\nfour\n",
        "copy without rename",
    );
    commit_file(&t, "copy.c", "zero\none\ntwo\nthree\nfour\n", "edit copy");
    t.fixture("repo", &["mv", "copy.c", "moved.c"])
        .fixture("repo", &["commit", "-q", "-m", "rename"]);
    t.both("repo", &["blame", "--porcelain", "moved.c"]);
    t.both("repo", &["blame", "--line-porcelain", "lib.c"]);
}

#[test]
fn blame_matches_lines_with_unchanged_tail_dropped() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    let filler: String = (0..102).map(|i| format!("f{i:08}\n")).collect();
    // The first tail is dropped up to "M"; the longer ones keep "}" visible.
    for extra in ["", "g\n", "gg\n"] {
        let tail = format!("M\n}}\n{filler}{extra}");
        commit_file(&t, "f", &format!("b\nX\nb\n{tail}"), "old");
        commit_file(&t, "f", &format!("}}\nb\nb\nY\nb\n{tail}"), "new");
        t.both("repo", &["blame", "--porcelain", "f"]);
    }
}

/// Three authors with names of different lengths; the file is renamed and
/// edited in the last commit, so some lines come from the old name.
fn renamed_history() -> Twin {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    let base: String = (1..=12).map(|i| format!("line {i}\n")).collect();
    commit_file(&t, "a", &base, "base");
    t.write("repo/a", base.replace("line 3\n", "LINE 3\n"))
        .fixture("repo", &["add", "a"])
        .fixture(
            "repo",
            &[
                "commit",
                "-q",
                "--author=Bartholomew Longname <b@x>",
                "-m",
                "two",
            ],
        )
        .fixture("repo", &["mv", "a", "b"]);
    t.write(
        "repo/b",
        base.replace("line 3\n", "LINE 3\n")
            .replace("line 9\n", "LINE 9\n"),
    )
    .fixture("repo", &["add", "b"])
    .fixture(
        "repo",
        &["commit", "-q", "--author=Cy <c@x>", "-m", "three"],
    );
    t
}

#[test]
fn renamed_and_edited_file_keeps_lines_from_its_old_name() {
    let t = renamed_history();
    t.both("repo", &["blame", "--porcelain", "b"]);
}

#[test]
fn default_output_pads_columns_like_git() {
    let t = renamed_history();
    for args in [
        &["blame", "b"][..],
        &["blame", "-L", "2,4", "b"],
        &["blame", "-L", "9,9", "b"],
        &["blame", "-n", "-L", "9,10", "b"],
        &["blame", "-s", "-n", "b"],
        &["blame", "-e", "-L", "8,10", "b"],
        &["blame", "-f", "-L", "9,9", "b"],
        &["blame", "-t", "-L", "8,9", "b"],
        &["blame", "-l", "-L", "8,9", "b"],
        &["blame", "--root", "-L", "8,9", "b"],
        &["blame", "nothere"],
        &["blame", "HEAD~1", "--", "b"],
    ] {
        t.both("repo", args);
    }
}

#[test]
fn full_git_source_blame_porcelain_matches_reference() {
    if std::env::var("ORI_BLAME_CORPUS").as_deref() != Ok("full") {
        return;
    }

    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.build/git")
        .canonicalize()
        .expect(".build/git source repository is required for the full blame corpus");
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("ori-blame-corpus-{}-{unique}", std::process::id()));
    let repo = root.join("git-source");
    fs::create_dir_all(&root).expect("create full blame corpus temp directory");

    let reference = support::reference_git();
    let clone = Command::new(&reference)
        .args(["clone", "--quiet", "--no-hardlinks"])
        .arg(&source)
        .arg(&repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("clone Git source corpus");
    assert!(clone.status.success(), "clone failed: {clone:?}");

    let ori = Path::new(env!("CARGO_BIN_EXE_ori"));
    let home = root.join("home");
    fs::create_dir_all(&home).expect("create isolated HOME");
    for path in ["gitk-git/gitk", "Makefile", "diff.c"] {
        let git_output = blame_output(&reference, &repo, path, &home);
        let ori_output = blame_output(ori, &repo, path, &home);
        assert_eq!(
            ori_output.status.code(),
            Some(0),
            "ori blame failed for {path}: {ori_output:?}"
        );
        assert_eq!(
            git_output.status.code(),
            Some(0),
            "reference blame failed for {path}: {git_output:?}"
        );
        if ori_output.stdout != git_output.stdout {
            let mismatch = ori_output
                .stdout
                .iter()
                .zip(&git_output.stdout)
                .position(|(ori, git)| ori != git)
                .unwrap_or(ori_output.stdout.len().min(git_output.stdout.len()));
            let start = mismatch.saturating_sub(64);
            let ori_end = (mismatch + 128).min(ori_output.stdout.len());
            let git_end = (mismatch + 128).min(git_output.stdout.len());
            panic!(
                "full --porcelain output differs for {path} at byte {mismatch} (ori={} bytes, git={} bytes); ori context: {:?}; git context: {:?}",
                ori_output.stdout.len(),
                git_output.stdout.len(),
                String::from_utf8_lossy(&ori_output.stdout[start..ori_end]),
                String::from_utf8_lossy(&git_output.stdout[start..git_end]),
            );
        }
        assert_eq!(
            ori_output.stderr, git_output.stderr,
            "stderr differs for {path}"
        );
    }

    fs::remove_dir_all(root).expect("remove full blame corpus temp directory");
}

fn blame_output(binary: &Path, repo: &Path, path: &str, home: &Path) -> Output {
    Command::new(binary)
        .args(["blame", "--porcelain", "--", path])
        .current_dir(repo)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_PAGER", "cat")
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .expect("run blame")
}
