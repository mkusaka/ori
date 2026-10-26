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
