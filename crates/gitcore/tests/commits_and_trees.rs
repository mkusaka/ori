//! Compares reading commits, tags and trees with upstream git.

mod upstream;

use gitcore::commit::{self, RevSortOrder, list_from, list_iter, lookup_commit, lookup_commit_reference};
use gitcore::hash::ObjectId;
use gitcore::hex::get_oid_hex;
use gitcore::object::ObjectType;
use gitcore::pathspec::{
    PATHSPEC_EXCLUDE, PATHSPEC_GLOB, PATHSPEC_ICASE, PATHSPEC_MAXDEPTH, PATHSPEC_ONESTAR, Pathspec, PathspecItem,
};
use gitcore::repository::Repository;
use gitcore::tree::{ReadTree, parse_tree_indirect, read_tree};
use gitcore::tree_walk::{FollowedEntry, get_tree_entry, get_tree_entry_follow_symlinks};
use std::cell::Cell;
use std::fmt::Write as _;
use upstream::Repo;

fn oid(r: &Repository, hex: &str) -> ObjectId {
    get_oid_hex(hex.as_bytes(), r.hash_algo()).unwrap()
}

fn history(up: &Repo) {
    let mut date = 1_000_000_000;
    for i in 0..12u32 {
        up.write(&format!("d{}/f{i}", i % 3), format!("{i}\n"));
        date += [100, 0, 50][i as usize % 3];
        up.commit(&format!("c{i}"), date - i % 5 * 1000, date);
        if i % 4 == 1 {
            up.git(&["checkout", "-q", "-b", &format!("side{i}"), "HEAD^"]);
            up.write(&format!("side{i}/x"), "x");
            let clock_skew = if i == 5 { 5000 } else { 0 };
            up.commit(&format!("s{i}"), date + 7, date - clock_skew);
            up.git(&["checkout", "-q", "main"]);
            up.git(&["merge", "-q", "--no-edit", &format!("side{i}")]);
        }
    }
    up.git(&["tag", "-a", "-m", "msg", "v1"]);
    up.git(&["tag", "-a", "-m", "tag of a tag", "v2", "v1"]);
    up.git(&["tag", "-a", "-m", "tree", "vtree", "HEAD^{tree}"]);
}

fn check_commits(up: &Repo, r: &'static Repository, revs: &[&str]) {
    let order = |flags: &[&str]| up.text(&[&["rev-list"], flags, revs].concat());
    let expect = order(&["--parents", "--timestamp"]);
    let mut commits = Vec::new();
    for line in expect.lines() {
        let mut fields = line.split(' ');
        let date: u64 = fields.next().unwrap().parse().unwrap();
        let c = lookup_commit(r, &oid(r, fields.next().unwrap())).unwrap();
        assert_eq!(c.parse(r), 0);
        assert_eq!(c.date(), date);
        let parents: Vec<_> = list_iter(c.parents()).map(|p| p.object.oid).collect();
        assert_eq!(parents, fields.map(|f| oid(r, f)).collect::<Vec<_>>());
        commits.push(c);
    }
    for (sort, flag) in [
        (RevSortOrder::InGraphOrder, "--topo-order"),
        (RevSortOrder::ByCommitDate, "--date-order"),
        (RevSortOrder::ByAuthorDate, "--author-date-order"),
    ] {
        let list = Cell::new(list_from(commits.iter().copied()));
        commit::sort_in_topological_order(r, &list, sort);
        let got: String = list_iter(list.get()).map(|c| format!("{}\n", c.object.oid)).collect();
        assert_eq!(got.trim_end(), order(&[flag]), "{flag}");
    }
}

fn commits(format: &str) {
    let Some(up) = Repo::new("commits", format) else { return };
    history(&up);
    let r = up.open();
    check_commits(&up, r, &["HEAD"]);

    let head = oid(r, &up.text(&["rev-parse", "HEAD"]));
    let v2 = oid(r, &up.text(&["rev-parse", "v2"]));
    let c = lookup_commit_reference(r, &v2).unwrap();
    assert_eq!(c.object.oid, head);
    assert_eq!(c.tree_oid(r).unwrap().to_string(), up.text(&["rev-parse", "HEAD^{tree}"]));
    let tag = r.parse_object(&v2).unwrap().as_tag().unwrap();
    assert_eq!((tag.tag(), tag.date()), (Some(&b"v2"[..]), 1_112_911_993));
    assert_eq!(tag.tagged_oid().to_string(), up.text(&["rev-parse", "v1"]));
    let vtree = oid(r, &up.text(&["rev-parse", "vtree"]));
    assert!(commit::lookup_commit_reference_gently(r, &vtree, true).is_none());
    assert_eq!(parse_tree_indirect(r, &vtree), parse_tree_indirect(r, &v2));

    // What upstream does not take for a commit or a tag, we do not either.
    let raw = up.git(&["cat-file", "commit", "HEAD"]);
    for cut in [raw.len() - 1, 48, 47, 46, 40, 10] {
        let ty = "commit";
        let data = &raw[..cut];
        let hex = up.git_with(&["hash-object", "-w", "--literally", "-t", ty, "--stdin"], &[], data);
        let hex = String::from_utf8(hex).unwrap().trim_end().to_owned();
        let ok = up.run("git", &["rev-list", "-1", &hex], &[], b"").status.success();
        assert_eq!(r.parse_object(&oid(r, &hex)).is_some(), ok, "{cut} bytes");
    }
}

#[test]
fn commits_sha1() {
    commits("sha1");
}

#[test]
fn commits_sha256() {
    commits("sha256");
}

#[test]
fn grafts_and_shallow() {
    let Some(up) = Repo::new("grafts", "sha1") else { return };
    history(&up);
    let c = |rev: &str| up.text(&["rev-parse", rev]);
    let grafts = format!("# comment\n{} {} {}\n{}\nbad\n", c("HEAD~2"), c("HEAD~5"), c("side5"), c("HEAD~5^"));
    up.write(".git/info/grafts", grafts);
    up.write(".git/shallow", format!("{}\n", c("side9")));
    let r = up.open();
    check_commits(&up, r, &["HEAD"]);
    assert!(gitcore::shallow::is_repository_shallow(r));
    let mut n = 0;
    commit::for_each_commit_graft(r, &mut |_| {
        n += 1;
        0
    });
    assert_eq!(n, 3);
}

fn trees(format: &str) {
    let Some(up) = Repo::new("trees", format) else { return };
    let files =
        ["a", "a.c", "a-b/x", "b/c/d/e", "b/c.txt", "b/c-1/y", "U/upper", "docs/x.md", "docs/deep/y.md", "z[1]/q"];
    for f in files {
        up.write(f, f);
    }
    for (target, link) in [
        ("b/c", "link"),
        ("../outside/x", "up"),
        ("/abs/path", "abs"),
        ("loop2", "loop1"),
        ("loop1", "loop2"),
        ("missing", "dangling"),
        ("link/d//e", "b/no"),
        ("../link/d//e", "b/yes"),
        ("d/..", "b/c/dots"),
    ] {
        std::os::unix::fs::symlink(target, up.dir.join(link)).unwrap();
    }
    let head = up.commit("one", 1_000_000_000, 1_000_000_000);
    up.git(&["update-index", "--add", "--cacheinfo", &format!("160000,{head},sub/mod")]);
    up.git(&["commit", "-q", "-m", "submodule"]);
    let r = up.open();
    let head = oid(r, &up.text(&["rev-parse", "HEAD"]));
    let tree = parse_tree_indirect(r, &head).unwrap();

    let list = |ps: &Pathspec| {
        let mut out = String::new();
        let ret = read_tree(r, tree, ps, &mut |oid, base, name, mode| {
            let ty = ObjectType::from_mode(mode);
            let path = String::from_utf8([base, name].concat()).unwrap();
            writeln!(out, "{mode:06o} {} {oid}\t{path}", ty.name()).unwrap();
            if ty == ObjectType::Tree { ReadTree::Recurse } else { ReadTree::Continue }
        });
        assert_eq!(ret, 0);
        out
    };
    let everything = Pathspec { max_depth: -1, recursive: true, ..Default::default() };
    assert_eq!(list(&everything).trim_end(), up.text(&["ls-tree", "-r", "-t", "HEAD"]));

    for path in ["", "a", "a/", "b", "b/", "b/c", "b/c/d/e", "b/c.txt/x", "nope", "b/zzz", "sub/mod", "sub/mod/x"] {
        let out = up.run("git", &["rev-parse", "--verify", "-q", &format!("HEAD:{path}")], &[], b"");
        let expect = String::from_utf8(out.stdout).unwrap();
        let got = get_tree_entry(r, &head, path.as_bytes()).map_or(String::new(), |(oid, _)| format!("{oid}\n"));
        assert_eq!(got, expect, "{path}");
    }

    for path in
        ["", "link", "link/d/e", "link/../c.txt", "up", "up/y", "abs", "abs/y", "loop1", "dangling", "b/no", "b/yes"]
            .into_iter()
            .chain([
                "b/c/dots",
                "b/c/dots/d",
                "a/x",
                "nope",
                "link/d/../../../..",
                "link//d///e",
                "sub/mod",
                "sub/mod/x",
            ])
    {
        use gitcore::object_name::GetOidError::*;
        let args = ["cat-file", "--batch-check=%(objectname)", "--follow-symlinks"];
        let expect = up.git_with(&args, &[], format!("HEAD:{path}\n").as_bytes());
        let len = |s: &str| format!("{} {}\n{s}\n", "?", s.len());
        let got = match get_tree_entry_follow_symlinks(r, &head, path.as_bytes()) {
            Ok(FollowedEntry::Inside(oid, _)) => format!("{oid}\n"),
            Ok(FollowedEntry::Outside(p)) => len(std::str::from_utf8(&p).unwrap()).replace('?', "symlink"),
            Err(MissingObject) => format!("HEAD:{path} missing\n"),
            Err(DanglingSymlink) => len(&format!("HEAD:{path}")).replace('?', "dangling"),
            Err(SymlinkLoop) => len(&format!("HEAD:{path}")).replace('?', "loop"),
            Err(NotDir) => len(&format!("HEAD:{path}")).replace('?', "notdir"),
            Err(ShortNameAmbiguous) => unreachable!(),
        };
        assert_eq!(got, String::from_utf8(expect).unwrap(), "{path}");
    }

    // Upstream's parsed form, for what is needed here.
    let item = |spec: &str| {
        let (magic, text) = match spec.strip_prefix(":(").and_then(|s| s.split_once(')')) {
            None => (0, spec),
            Some((names, text)) => (
                names.split(',').fold(0, |m, name| {
                    m | match name {
                        "glob" => PATHSPEC_GLOB,
                        "icase" => PATHSPEC_ICASE,
                        "exclude" => PATHSPEC_EXCLUDE,
                        _ => panic!("{name}"),
                    }
                }),
                text,
            ),
        };
        let nowildcard_len = text.find(['*', '?', '[', '\\']).unwrap_or(text.len());
        let rest = text[nowildcard_len..].strip_prefix('*');
        let onestar = magic & PATHSPEC_GLOB == 0 && rest.is_some_and(|r| !r.contains(['*', '?', '[', '\\']));
        PathspecItem {
            match_: text.into(),
            original: spec.into(),
            magic,
            nowildcard_len,
            flags: if onestar { PATHSPEC_ONESTAR } else { 0 },
            ..Default::default()
        }
    };
    for specs in [
        &["a"][..],
        &["a", "zzz"],
        &["b/c"],
        &["b/c/"],
        &["b/c/d/e/f"],
        &["sub/mod/"],
        &["sub/mod/x"],
        &["*.md"],
        &["docs/*.md"],
        &[":(glob)docs/*.md"],
        &[":(glob)**/*.md"],
        &["b/*/e", "a*"],
        &["z[1]"],
        &["z[1]/*"],
        &["z?1?/q"],
        &[":(icase)b/C*"],
        &[":(icase)DOCS"],
        &["docs", ":(exclude)docs/deep"],
        &["docs", ":(exclude)*.md"],
        &[".", ":(exclude)b"],
        &["b", ":(exclude,glob)b/*.txt"],
        &["docs", ":(exclude)docs"],
        &["s*d"],
    ] {
        let mut items: Vec<_> = specs.iter().map(|s| item(if *s == "." { "" } else { s })).collect();
        items.sort_by(|a, b| a.match_.cmp(&b.match_));
        let ps = Pathspec {
            has_wildcard: items.iter().any(|i| i.nowildcard_len < i.match_.len()),
            recursive: true,
            magic: items.iter().fold(0, |m, i| m | i.magic),
            max_depth: -1,
            items,
            ..Default::default()
        };
        // Directories may be visited in vain.
        let got: Vec<_> = list(&ps)
            .lines()
            .filter(|l| !l.starts_with("04"))
            .map(|l| l.split_once('\t').unwrap().1.to_owned())
            .collect();
        let empty = r.hash_algo().empty_tree().to_string();
        let args = [&["diff-tree", "-r", "--name-only", &empty, "HEAD", "--"], specs].concat();
        let expect = up.text(&args);
        assert_eq!(got.join("\n"), expect.replace("\"", ""), "{specs:?}");
    }

    let shallow = Pathspec { magic: PATHSPEC_MAXDEPTH, max_depth: 1, recursive: true, ..Default::default() };
    let got = list(&shallow);
    let depth = got.lines().map(|l| l.matches('/').count()).max();
    assert_eq!(depth, Some(1));
}

#[test]
fn trees_sha1() {
    trees("sha1");
}

#[test]
fn trees_sha256() {
    trees("sha256");
}
