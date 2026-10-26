mod support;
use std::time::{Duration, Instant};

use support::Twin;

#[test]
fn blame_finishes_quickly_and_follows_branchy_history() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);

    let mut lines = (0..240)
        .map(|n| format!("line-{n:03}-original\n"))
        .collect::<Vec<_>>();
    t.write("repo/story.txt", lines.concat());
    t.fixture("repo", &["add", "story.txt"])
        .fixture("repo", &["commit", "-q", "-m", "base"]);

    for branch in 0..16 {
        let name = format!("topic-{branch:02}");
        t.fixture("repo", &["checkout", "-q", "-b", &name]);
        for step in 0..3 {
            let line = branch * 3 + step;
            lines[line] = format!("line-{line:03}-branch-{branch:02}-step-{step}\n");
            t.write("repo/story.txt", lines.concat());
            t.fixture("repo", &["add", "story.txt"])
                .fixture("repo", &["commit", "-q", "-m", "branch change"]);
        }
        t.fixture("repo", &["checkout", "-q", "main"]).fixture(
            "repo",
            &["merge", "--no-ff", "-q", "-m", "merge topic", &name],
        );
    }
    t.fixture("repo", &["mv", "story.txt", "story-renamed.txt"])
        .fixture("repo", &["commit", "-q", "-m", "rename file"])
        .fixture(
            "repo",
            &["commit-graph", "write", "--reachable", "--changed-paths"],
        );

    let start = Instant::now();
    let got = t.candidate("repo", &["blame", "--line-porcelain", "story-renamed.txt"]);
    let elapsed = start.elapsed();
    assert_eq!(got.code, Some(0), "ori blame failed: {got:?}");
    assert!(
        elapsed < Duration::from_secs(10),
        "ori blame took {elapsed:?}, expected under 10 seconds"
    );
    let want = t.reference("repo", &["blame", "--line-porcelain", "story-renamed.txt"]);
    assert_eq!(got, want, "ori differs from Git on branchy blame history");
}
