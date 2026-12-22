//! Compares cutting off the history of shallow repositories with upstream.

mod upstream;

use std::collections::{HashMap, HashSet};
use upstream::Repo;

fn history(up: &Repo) -> Vec<String> {
    let mut date = 1_100_000_000;
    let mut commit = |message: &str| {
        date += 100;
        up.commit(message, date, date)
    };
    for i in 0..6 {
        commit(&format!("base {i}"));
    }
    up.git(&["checkout", "-q", "-b", "side", "HEAD~3"]);
    for i in 0..5 {
        commit(&format!("side {i}"));
    }
    up.git(&["checkout", "-q", "--orphan", "other"]);
    commit("other root");
    commit("other");
    up.git(&["checkout", "-q", "main"]);
    up.git(&["merge", "-q", "-m", "merged", "side"]);
    up.git(&["merge", "-q", "--allow-unrelated-histories", "-m", "merged other", "other"]);
    commit("last");
    up.git(&["tag", "-a", "-m", "tag", "v1", "HEAD~1"]);
    let all = up.text(&["rev-list", "--topo-order", "--reverse", "--all"]);
    all.lines().map(str::to_owned).collect()
}

fn sorted(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.lines().map(|line| line.trim_start_matches("shallow ")).collect();
    lines.sort_unstable();
    lines.dedup();
    lines
}

fn ours(up: &Repo, args: &[&str]) -> String {
    let (dir, args) = if args[0] == "-C" { args.split_at(2) } else { (&[][..], args) };
    let out = up.ours(&[dir, &["shallow"], args].concat(), &[], b"");
    assert_eq!(out.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn shallow_file(up: &Repo, dir: &str) -> String {
    std::fs::read_to_string(up.dir.join(dir).join("shallow")).unwrap_or_default()
}

fn check(format: &str) {
    let Some(up) = Repo::new("shallow", format) else { return };
    let commits = history(&up);
    let url = format!("file://{}", up.dir.display());
    let oid = |name: &str| up.text(&["rev-parse", name]);
    for branch in ["main", "side", "v1"] {
        for depth in ["1", "2", "3", "4", "5", "7", "9", "20"] {
            let dir = format!("clone-{branch}-{depth}.git");
            up.git(&[
                "clone",
                "-q",
                "--bare",
                "--single-branch",
                "--no-tags",
                "-b",
                branch,
                "--depth",
                depth,
                &url,
                &dir,
            ]);
            let theirs = shallow_file(&up, &dir);
            let found = ours(&up, &["depth", depth, &oid(branch)]);
            assert_eq!(sorted(&found), sorted(&theirs), "{branch} {depth}");

            // Again in a repository that is shallow itself
            let found = ours(&up, &["-C", &dir, "depth", "3", &oid(branch)]);
            up.git(&[
                "clone",
                "-q",
                "--bare",
                "--depth",
                "3",
                "-b",
                branch,
                "--no-tags",
                &format!("{url}/{dir}"),
                "again.git",
            ]);
            assert_eq!(sorted(&found), sorted(&shallow_file(&up, "again.git")), "{branch} {depth}");

            if let Some(shallow) = theirs.lines().next() {
                let found = ours(&up, &["deepen", "2", shallow, &oid(branch)]);
                let (depth_line, found) = found.split_once('\n').unwrap();
                assert_eq!(depth_line, format!("depth {depth}"));
                up.git(&["-C", &dir, "fetch", "-q", "--deepen", "2", "origin", branch]);
                assert_eq!(sorted(found), sorted(&shallow_file(&up, &dir)), "{branch} {depth}");
            }
            std::fs::remove_dir_all(up.dir.join("again.git")).unwrap();
        }
    }

    writing(&up, &commits);
    assigning(&up, &commits);
}

fn writing(up: &Repo, commits: &[String]) {
    let empty = ours(up, &["write"]);
    assert_eq!(empty, "\n\ntrue \ntrue \n");
    let mut some = [commits[2].as_str(), commits[7].as_str()];
    some.sort_unstable();
    up.write(".git/shallow", some.join("\n") + "\n");
    let out = ours(up, &["write", &commits[4]]);
    let packets = |end: &str| {
        let line = |oid: &&str| format!("{:04x}shallow {oid}{end}", 4 + 8 + oid.len() + end.len());
        some.iter().map(line).collect::<String>()
    };
    let (sent, files) = out.split_once("\nfalse shallow_").unwrap();
    assert_eq!(sent, format!("{}\n{}", packets(""), packets("\n")));
    let list = format!("{}\n{}\n{}\n", some[0], some[1], commits[4]);
    assert_eq!(&files[6..], format!("\n{list}false shallow.lock\n{list}"));
    let left = std::fs::read_dir(up.dir.join(".git")).unwrap().map(|e| e.unwrap().file_name());
    assert_eq!(left.filter(|name| name.to_str().unwrap().starts_with("shallow")).count(), 1);

    // Only existing commits are kept.
    let missing = "1".repeat(commits[0].len());
    let content = format!("{missing}\n{}\n", some.join("\n"));
    up.write(".git/shallow", &content);
    let out = ours(up, &["prune", "show"]);
    let removed = |oid: &str| format!("Removing {oid} from .git/shallow\n");
    // Nothing was marked as reachable.
    assert_eq!(out, removed(&missing) + &removed(some[0]) + &removed(some[1]));
    assert_eq!(shallow_file(up, ".git"), content);
    ours(up, &["prune", "quick"]);
    assert_eq!(shallow_file(up, ".git"), some.join("\n") + "\n");
    ours(up, &["prune", "all"]);
    assert!(!up.dir.join(".git/shallow").exists());
}

/// Compares with a simple search in the history.
fn assigning(up: &Repo, commits: &[String]) {
    let list = up.text(&["rev-list", "--parents", "--all"]);
    let parents: HashMap<&str, Vec<&str>> = list
        .lines()
        .map(|line| {
            let mut words = line.split(' ');
            (words.next().unwrap(), words.collect())
        })
        .collect();
    let reachable = |starts: &[&str], bottom: &HashSet<&str>| {
        let mut found = HashSet::new();
        let mut pending: Vec<&str> = parents.keys().copied().filter(|oid| starts.contains(oid)).collect();
        while let Some(oid) = pending.pop() {
            if found.insert(oid) && !bottom.contains(oid) {
                pending.extend(&parents[oid]);
            }
        }
        found
    };
    let refs = up.git(&["for-each-ref", "--format=delete %(refname)"]);
    up.git_with(&["update-ref", "--stdin"], &[], &refs);
    let missing = "1".repeat(commits[0].len());
    let n = commits.len();
    for round in 0..12 {
        // What is known already
        let known: Vec<&str> = if round % 3 == 0 { vec![] } else { vec![&commits[round * 5 % n]] };
        up.git(&["update-ref", "-d", "refs/heads/known"]);
        for oid in &known {
            up.git(&["update-ref", "refs/heads/known", oid]);
        }
        let mut shallow = vec![missing.as_str()];
        shallow.extend((0..5).map(|i| commits[(round + i * 7) % n].as_str()));
        // More than one word of the bitmap
        let new: Vec<&str> = (0..40).map(|i| commits[(round * 3 + i * 5) % n].as_str()).collect();
        let args = [&["assign", "6"], &shallow[..], &new].concat();
        let out = ours(up, &args);

        let bottom: HashSet<&str> = shallow.iter().copied().collect();
        let existing = reachable(&known, &HashSet::new());
        // The search only knows the parents of what is parsed: older shallow commits are
        // used until delayed_reachability_test() finds that they are reachable.
        let marked: HashSet<&str> = known.iter().flat_map(|&oid| parents[oid].iter().copied().chain([oid])).collect();
        let limits: HashSet<&str> = bottom.union(&marked).copied().collect();
        let paths: Vec<_> = new.iter().map(|new| reachable(&[new], &limits)).collect();
        let mut expected = "ours [1, 2, 3, 4, 5]\ntheirs [0]\n".to_owned();
        let mut status = vec![0; new.len()];
        let mut ours = Vec::new();
        for (i, oid) in shallow.iter().enumerate() {
            let used: Vec<usize> =
                (0..new.len()).filter(|&n| paths[n].contains(oid) && !marked.contains(oid)).collect();
            let used = Some(used).filter(|used| !used.is_empty());
            expected += &format!("used {i} {used:?}\n");
            if let Some(used) = used.filter(|_| !existing.contains(oid)) {
                ours.push(i);
                used.iter().for_each(|&n| status[n] += 1);
            }
        }
        for (i, oid) in shallow.iter().enumerate().skip(1) {
            expected += &format!("reachable {i} {}\n", existing.contains(oid));
        }
        expected += &format!("ours {ours:?}\ntheirs []\nstatus {status:?}\n");
        assert_eq!(out, expected, "{round}");
        assert!(round % 3 != 0 || ours.len() > 1);
    }
}

#[test]
fn sha1() {
    check("sha1");
}

#[test]
fn sha256() {
    check("sha256");
}
