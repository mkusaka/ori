//! Compares reachability queries with `test-tool reach`.

mod upstream;

use gitcore::alloc::CommitRef;
use gitcore::commit::{commit_tree, list_from, lookup_commit, lookup_commit_reference};
use gitcore::commit_reach::*;
use gitcore::hex::get_oid_hex;
use gitcore::object::{ObjectArray, ObjectType, add_object_array};
use gitcore::repository::Repository;
use gitcore::wrapper::setenv;
use std::fmt::Write as _;
use upstream::Repo;

/// A repeatable pseudo-random sequence.
struct Rng(u32);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (self.0 >> 16) as usize % n
    }

    fn pick<'a, T>(&mut self, from: &'a [T], max: usize) -> Vec<&'a T> {
        (0..=self.below(max)).map(|_| &from[self.below(from.len())]).collect()
    }
}

/// A history with several roots, octopus merges and clock skew.
fn history(r: &'static Repository, rng: &mut Rng, n: usize) -> Vec<CommitRef> {
    let mut commits: Vec<CommitRef> = Vec::new();
    for i in 0..n {
        let date = 1_000_000_000 + i * 10 - if rng.below(6) == 0 { rng.below(300) } else { 0 };
        for who in ["AUTHOR", "COMMITTER"] {
            setenv(&format!("GIT_{who}_NAME"), b"x");
            setenv(&format!("GIT_{who}_EMAIL"), b"x@example.com");
            setenv(&format!("GIT_{who}_DATE"), format!("{date} +0000").as_bytes());
        }
        let mut parents: Vec<CommitRef> = Vec::new();
        if i > 0 && rng.below(15) != 0 {
            for _ in 0..=[0, 0, 0, 1, 1, 2][rng.below(6)] {
                let p = commits[i - 1 - rng.below(i.min(8))];
                if !parents.contains(&p) {
                    parents.push(p);
                }
            }
        }
        let tree = r.hash_algo().empty_tree();
        let message = format!("commit {i}\n");
        let oid = commit_tree(message.as_bytes(), tree, list_from(parents), None, None).unwrap();
        commits.push(lookup_commit(r, &oid).unwrap());
    }
    commits
}

fn check(format: &str, seed: u32) {
    let Some(up) = Repo::new("reach", format) else { return };
    let r = up.open();
    let mut rng = Rng(seed);
    r.objects().write_object(b"", ObjectType::Tree).unwrap();
    let commits = history(r, &mut rng, 60);
    let reach = |args: &[&str], input: &[(char, &[&CommitRef])]| {
        let mut text = String::new();
        for (name, commits) in input {
            for c in *commits {
                writeln!(text, "{name}:{}", c.object.oid).unwrap();
            }
        }
        let args = [&["reach"], args].concat();
        let out = up.run("t/helper/test-tool", &args, &[], text.as_bytes());
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let out = String::from_utf8(out.stdout).unwrap();
        // Either a number after a colon, or names after the first line.
        let (head, names) = out.split_once('\n').unwrap();
        match head.rsplit_once(':') {
            Some((_, number)) if !number.is_empty() => number.to_owned(),
            _ => names.to_owned(),
        }
    };
    let sorted = |commits: Vec<CommitRef>| {
        let mut names: Vec<String> = commits.iter().map(|c| format!("{}\n", c.object.oid)).collect();
        names.sort();
        names.concat()
    };
    let flag = |b: bool| i32::from(b).to_string();
    for round in 0..12 {
        let (a, b) = (&commits[rng.below(60)], &commits[rng.below(60)]);
        let (x, mut y) = (rng.pick(&commits, 6), rng.pick(&commits, 6));
        // `test-tool reach get_reachable_subset` dies for duplicates.
        y.sort_by_key(|c| c.object.oid);
        y.dedup();
        let (xs, ys): (Vec<_>, Vec<_>) = (x.iter().map(|c| **c).collect(), y.iter().map(|c| **c).collect());
        let ax = [('A', &[a][..]), ('X', &x[..])];
        let ab = [('A', &[a][..]), ('B', &[b][..])];
        let xy = [('X', &x[..]), ('Y', &y[..])];

        assert_eq!(flag(ref_newer(&a.object.oid, &b.object.oid)), reach(&["ref_newer"], &ab), "{round}");
        assert_eq!(flag(repo_in_merge_bases(r, *a, *b).unwrap()), reach(&["in_merge_bases"], &ab), "{round}");
        let many = repo_in_merge_bases_many(r, *a, &xs, false).unwrap();
        assert_eq!(flag(many), reach(&["in_merge_bases_many"], &ax), "{round}");
        assert_eq!(flag(repo_is_descendant_of(r, *a, &xs).unwrap()), reach(&["is_descendant_of"], &ax), "{round}");
        let bases = repo_get_merge_bases_many(r, *a, &xs).unwrap();
        assert_eq!(sorted(bases), reach(&["get_merge_bases_many"], &ax), "{round}");
        assert_eq!(sorted(reduce_heads(&xs)), reach(&["reduce_heads"], &xy[..1]), "{round}");
        // The list of upstream is in reverse order.
        let mut from = xs.clone();
        from.reverse();
        assert_eq!(flag(can_all_from_reach(r, &from, &ys, true)), reach(&["can_all_from_reach"], &xy), "{round}");
        for tag_algo in [false, true] {
            let args = if tag_algo { &["commit_contains", "--tag"][..] } else { &["commit_contains"] };
            let contains = commit_contains(tag_algo, *a, &xs, &mut ContainsCache::new());
            assert_eq!(flag(contains), reach(args, &ax), "{round}");
        }
        let mut objs = ObjectArray::new();
        xs.iter().for_each(|c| add_object_array(c.obj(), None, &mut objs));
        ys.iter().for_each(|c| c.object.set_flags(2));
        let all = can_all_from_reach_with_flag(r, &objs, 2, 4, 0, 0);
        ys.iter().for_each(|c| c.object.clear_flags(2));
        assert_eq!(flag(all), reach(&["can_all_from_reach_with_flag"], &xy), "{round}");
        let subset = get_reachable_subset(&xs, &ys, 1);
        ys.iter().for_each(|c| c.object.clear_flags(1));
        assert_eq!(sorted(subset), reach(&["get_reachable_subset"], &xy), "{round}");
        let names: Vec<String> = xs.iter().map(|c| c.object.oid.to_string()).collect();
        let args = [vec!["merge-base", "--octopus", "--all"], names.iter().map(String::as_str).collect()].concat();
        let expect = String::from_utf8(up.run("git", &args, &[], b"").stdout).unwrap();
        let mut bases = get_octopus_merge_bases(&xs).unwrap();
        bases = reduce_heads(&bases);
        assert_eq!(bases.iter().map(|c| format!("{}\n", c.object.oid)).collect::<String>(), expect, "{round}");

        tips_reachable_from_bases(r, &xs, &ys, 2);
        for c in &ys {
            let expect = repo_in_merge_bases_many(r, *c, &xs, false).unwrap();
            assert_eq!(c.object.has(2), expect, "{round}");
        }
        ys.iter().for_each(|c| c.object.clear_flags(2));
        // No flags are left behind.
        assert!(commits.iter().all(|c| c.object.flags() == 0));
    }
}

#[test]
fn reach_sha1() {
    check("sha1", 1);
}

#[test]
fn reach_sha256() {
    check("sha256", 2);
}

#[test]
#[ignore = "needs ensure_generations_valid() of the commit-graph"]
fn ahead_behind_and_branch_base() {
    let Some(up) = Repo::new("ahead-behind", "sha1") else { return };
    let r = up.open();
    let mut rng = Rng(3);
    r.objects().write_object(b"", ObjectType::Tree).unwrap();
    let commits = history(r, &mut rng, 60);
    for round in 0..10 {
        let tips: Vec<CommitRef> = rng.pick(&commits, 5).into_iter().copied().collect();
        let mut counts: Vec<_> =
            (1..tips.len()).map(|i| AheadBehindCount { base_index: i, ..Default::default() }).collect();
        ahead_behind(r, &tips, &mut counts);
        for count in &counts {
            let range = format!("{}...{}", tips[0].object.oid, tips[count.base_index].object.oid);
            let expect = up.text(&["rev-list", "--count", "--left-right", &range]);
            assert_eq!(format!("{}\t{}", count.ahead, count.behind), expect, "{round}");
        }
        let input: String = std::iter::once(format!("A:{}\n", tips[0].object.oid))
            .chain(tips[1..].iter().map(|c| format!("X:{}\n", c.object.oid)))
            .collect();
        let out = up.run("t/helper/test-tool", &["reach", "get_branch_base_for_tip"], &[], input.as_bytes());
        let best = get_branch_base_for_tip(r, tips[0], &tips[1..]).map_or(-1, |i| i as i32);
        assert_eq!(format!("get_branch_base_for_tip(A,X):{best}\n"), String::from_utf8(out.stdout).unwrap(), "{round}");
    }
}

#[test]
fn missing_commits() {
    let Some(up) = Repo::new("reach-missing", "sha1") else { return };
    up.write("f", "1");
    let gone = up.commit("one", 1_000_000_000, 1_000_000_000);
    let two = up.commit("two", 1_000_000_010, 1_000_000_010);
    up.git(&["checkout", "-q", "--orphan", "other"]);
    let other = up.commit("other", 1_000_000_020, 1_000_000_020);
    std::fs::remove_file(up.dir.join(format!(".git/objects/{}/{}", &gone[..2], &gone[2..]))).unwrap();
    let r = up.open();
    let [two, other] = [two, other]
        .map(|hex| lookup_commit_reference(r, &get_oid_hex(hex.as_bytes(), r.hash_algo()).unwrap()).unwrap());
    assert_eq!(repo_get_merge_bases(r, two, other), None);
    assert_eq!(repo_in_merge_bases_many(r, other, &[two], false), None);
    assert_eq!(repo_in_merge_bases_many(r, other, &[two], true), Some(false));
}
