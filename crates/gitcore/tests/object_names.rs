//! Compares how object names are resolved, including messages, with upstream.

mod upstream;

use upstream::Repo;

fn history(up: &Repo) {
    let git = |args: &[&str]| up.git(args);
    up.write("a", "a\n");
    up.write("dir/b", "b\n");
    up.commit("first", 1_100_000_000, 1_100_000_000);
    git(&["tag", "light"]);
    up.write("a", "a2\n");
    up.commit("second line\n\nwith a body", 1_100_000_100, 1_100_000_100);
    git(&["tag", "-a", "-m", "annotated", "v1.0"]);
    git(&["tag", "-a", "-m", "nested", "nested", "v1.0"]);
    git(&["tag", "-a", "-m", "tree", "tree-tag", "HEAD^{tree}"]);
    git(&["checkout", "-q", "-b", "side", "HEAD^"]);
    up.write("dir/c", "c\n");
    up.commit("side work", 1_100_000_200, 1_100_000_200);
    git(&["checkout", "-q", "main"]);
    git(&["merge", "-q", "-m", "merged", "side"]);
    git(&["repack", "-qad"]);
    up.commit("after the merge", 1_100_000_400, 1_100_000_400);
    git(&["branch", "dead-beef"]);
    git(&["branch", "ambiguous"]);
    git(&["tag", "ambiguous", "HEAD~2"]);
    git(&["update-ref", "refs/remotes/origin/main", "HEAD^"]);
    git(&["symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main"]);
    git(&["checkout", "-q", "HEAD~1"]);
    git(&["checkout", "-q", "main"]);
}

const NAMES: &str = "HEAD @ main heads/main refs/heads/main light v1.0 nested tree-tag side ambiguous origin
    HEAD^ HEAD^0 HEAD^1 HEAD~1^2 HEAD^3 HEAD^^ HEAD~0 HEAD~ HEAD~2 HEAD~1^2~1 HEAD~99 HEAD^99999999999 HEAD~4294967295
    HEAD~4294967296 HEAD^2147483648 v1.0^{} v1.0^{tag} v1.0^{commit} v1.0^{tree} v1.0^{blob} v1.0^{object} v1.0^{none}
    v1.0^0 v1.0~1 nested^{} tree-tag^{} tree-tag^{tree} tree-tag^{commit} tree-tag^0 light^{tag} HEAD^{/first}
    HEAD^{/second} HEAD^{/none} HEAD^{/!-after} HEAD^{/!!x} HEAD^{/!x} HEAD^{/[} HEAD^{/} v1.0^{/first} tree-tag^{/x} ^{} HEAD^{
    :/first :/side :/!-merged :/body :/none :/!x :/[ :/! HEAD: HEAD:a HEAD:dir HEAD:dir/b HEAD:dir/ HEAD:none HEAD:dir/none
    HEAD:a/x HEAD^:dir/c side:a none:a v1.0:a tree-tag:a HEAD~1^2:dir/c HEAD^{/merged}:a HEAD:./a HEAD:../a HEAD:b
    @{0} @{1} @{2} @{3} HEAD@{1} HEAD@{2} HEAD@{99} main@{0} main@{1} main@{2} main@{3} main@{4} side@{0} side@{1} light@{0} none@{1}
    @{-1} @{-2} @{-3} @{-99} @{-0} @{-x} @{-1}^ @{-1}@{0} x@{-1} @{-1}x main@{now} main@{yesterday} main@{2004-11-09}
    main@{1.day.ago} main@{bogus} main@{100000000} main@{1100000100} main@{99999999999} HEAD@{2004-11-09} side@{}
    v1.0-0-gDESC v1.0-1-gDESC v1.0-gDESC x-gDESC -1-gDESC a..b-1-gDESC gDESC v1.0-1-gzz dead dead-beef deadbeef
    . ./ / main/ /main .. x:y a b-1-g @{ } {} ~ ^ ~1 ^1 @@ @@{0} @^ @~1 @: @:a @x refs/heads heads refs
    HEXHEX OID OID4 OID5 OID8 OID39 OIDx OID^ OID8~1 OID8:a ZERO";

fn check(format: &str) {
    let Some(up) = Repo::new("names", format) else { return };
    history(&up);
    let oid = up.text(&["rev-parse", "HEAD~1"]);
    let mut found = 0;
    for name in NAMES.split_whitespace() {
        let mut name = name
            .replace("DESC", &oid[..9])
            .replace("HEXHEX", &format!("{oid}{oid}"))
            .replace("ZERO", &"0".repeat(oid.len()));
        for len in ["39", "8", "5", "4"] {
            name = name.replace(&format!("OID{len}"), &oid[..len.parse().unwrap()]);
        }
        let name = name.replace("OID", &oid);
        let out = up.compare(&["rev-parse", "--verify", &name], &["rev-parse", "--verify", &name], &[]);
        found += usize::from(out.starts_with("Some(0)"));
        up.compare(&["rev-parse", "--verify", "-q", &name], &["rev-parse", "--verify", "-q", &name], &[]);
        // rev-parse itself takes ranges and options apart.
        if !name.contains("..") && !name.starts_with(['-', '^']) {
            up.compare(&["rev-parse", &name], &["rev-parse", &name], &[]);
        }
        if name.contains(":.") {
            up.compare(&["-C", "dir", "rev-parse", &name], &["-C", "dir", "rev-parse", &name], &[]);
        }
    }
    assert!(found > 80, "only {found} names were found");

    // References whose names look like object names
    let looks_like_oid = format!("refs/heads/{oid}");
    up.git(&["update-ref", &looks_like_oid, "HEAD"]);
    up.git(&["update-ref", &format!("refs/heads/{}", &oid[..7]), "HEAD"]);
    for name in [&oid[..], &oid[..7], &format!("{oid}^0")] {
        up.compare(&["rev-parse", name], &["rev-parse", name], &[]);
    }
    up.git(&["config", "core.warnAmbiguousRefs", "false"]);
    for name in [&oid[..], &oid[..7], "ambiguous"] {
        up.compare(&["rev-parse", name], &["rev-parse", name], &[]);
    }

    for args in [
        ["main", "HEAD"],
        ["main", "side"],
        ["side", "main"],
        ["none", "main"],
        ["ambiguous", "main"],
        ["light", "main"],
    ] {
        up.compare(&["fork-point", args[0], args[1]], &["merge-base", "--fork-point", args[0], args[1]], &[]);
    }
    for (name, args) in
        [("main...side", ["main", "side"]), ("...side", ["HEAD", "side"]), ("side...", ["side", "HEAD"])]
    {
        up.compare(&["get-oid-mb", name], &["merge-base", args[0], args[1]], &[]);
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

/// Entries of the index, at each stage, below a sparse directory and missing.
#[test]
fn index_entries() {
    let Some(up) = Repo::new("index-names", "sha1") else { return };
    history(&up);
    up.git(&["checkout", "-q", "-b", "conflict", "light"]);
    up.write("a", "a3\n");
    up.commit("conflict", 1_100_000_300, 1_100_000_300);
    assert_eq!(up.run("git", &["merge", "-q", "main"], &[], b"").status.code(), Some(1));
    up.write("untracked", "x");
    let names = ":a :0:a :1:a :2:a :3:a :4:a :dir/b :2:dir/b :dir :dir/ :none :1:none :untracked :3:untracked :dir/none
        :./a :../a :b :0:b :0:./b :./b :1:./b :./dir/b :0: :: : :a/b :dir/b/x :b/ :./untracked :../untracked :./ :../dir";
    let compare = |names: &str| {
        for name in names.split_whitespace() {
            for args in [&["rev-parse", name][..], &["rev-parse", "--verify", name]] {
                up.compare(args, args, &[]);
                let args = [&["-C", "dir"], args].concat();
                up.compare(&args, &args, &[]);
            }
        }
    };
    compare(names);

    up.git(&["reset", "-q", "--hard", "main"]);
    up.git(&["sparse-checkout", "set", "--cone", "--sparse-index", "none"]);
    let out = String::from_utf8(up.git(&["ls-files", "--sparse", "--stage"])).unwrap();
    assert!(out.contains("040000"), "{out}");
    std::fs::create_dir_all(up.dir.join("dir")).unwrap();
    compare(":a :dir :dir/ :dir/b :0:dir/ :1:dir/ :./b :b :none");
    std::fs::remove_file(up.dir.join(".git/index")).unwrap();
    compare(":a :dir/b :none");
}

/// Names that several blobs, trees and tags share.
#[test]
fn ambiguous_short_names() {
    let Some(up) = Repo::new("short-names", "sha1") else { return };
    up.write("a", "a\n");
    up.commit("first", 1_100_000_000, 1_100_000_000);
    let input: String = (0..3000).map(|i| format!("blob {i}\n")).collect();
    let mut oids = Vec::new();
    for (i, line) in input.lines().enumerate().take(600) {
        up.write(&format!("blobs/{i}"), line);
        oids.push(format!("{}/{i}", up.dir.join("blobs").display()));
    }
    let list = up.git_with(&["hash-object", "-w", "--stdin-paths"], &[], oids.join("\n").as_bytes());
    let mut names: Vec<String> = String::from_utf8(list).unwrap().lines().map(str::to_owned).collect();
    // Half of them are packed.
    up.git_with(&["pack-objects", "-q", ".git/objects/pack/pack"], &[], (names[..300].join("\n") + "\n").as_bytes());
    up.git(&["prune-packed", "-q"]);
    for (i, name) in names.clone().iter().take(300).enumerate() {
        let tag =
            format!("object {name}\ntype blob\ntag t{i}\ntagger A <a@b> {} +0000\n\nm\n", 1_100_000_000 + i * 86400);
        names.push(String::from_utf8(up.git_with(&["mktag"], &[], tag.as_bytes())).unwrap().trim().to_owned());
    }
    names.sort();
    let mut ambiguous: Vec<&str> = names.windows(2).filter(|w| w[0][..4] == w[1][..4]).map(|w| &w[0][..4]).collect();
    ambiguous.dedup();
    assert!(!ambiguous.is_empty());
    for prefix in ambiguous.into_iter().chain([&names[0][..4], "ffff", "000"]) {
        for name in [
            prefix.to_owned(),
            format!("{prefix}^{{tag}}"),
            format!("{prefix}:a"),
            format!("{prefix}^{{blob}}"),
            prefix.to_uppercase(),
        ] {
            up.compare(&["rev-parse", &name], &["rev-parse", &name], &[]);
            up.compare(&["rev-parse", "-q", "--verify", &name], &["rev-parse", "-q", "--verify", &name], &[]);
        }
        up.git(&["config", "core.disambiguate", "blob"]);
        up.compare(&["rev-parse", prefix], &["rev-parse", prefix], &[]);
        up.git(&["config", "core.disambiguate", "committish"]);
        up.compare(&["rev-parse", prefix], &["rev-parse", prefix], &[]);
        up.git(&["config", "--unset", "core.disambiguate"]);
    }
}

#[test]
fn branch_names() {
    let Some(up) = Repo::new("branch-names", "sha1") else { return };
    history(&up);
    // "check-ref-format --branch" expands names like this.
    for name in ["@{-1}", "@{-2}", "@{-3}", "@{-99}", "main", "@", "@{-2}x", "@@{-2}", "@{-2}@{-1}"] {
        let ours = String::from_utf8(up.ours(&["interpret-branch-name", "local", name], &[], b"").stdout).unwrap();
        let mut fields = ours.trim_end_matches('\n').splitn(3, ' ').skip(1);
        let used = fields.next().unwrap().parse::<isize>().unwrap().max(0) as usize;
        let expanded = format!("{}{}", fields.next().unwrap(), &name[used..]);
        let theirs = up.run("git", &["check-ref-format", "--branch", name], &[], b"");
        if theirs.status.success() {
            assert_eq!(expanded.as_bytes(), theirs.stdout.trim_ascii_end(), "{name}");
        }
    }
    let ours =
        up.ours(&["interpret-branch-name", "any", "@", "@{-2}", "@@{-1}", "x@y", "@{-1}^", "x@", "main"], &[], b"");
    let text = String::from_utf8(ours.stdout).unwrap();
    let lines: Vec<&str> = text.lines().map(|l| l.split_once(' ').unwrap().1).collect();
    assert_eq!(lines[0], "1 HEAD");
    assert_eq!(lines[1], "5 main");
    assert_eq!(lines[3], "-1 ");
    assert_eq!(lines[5..], ["-1 ", "-1 "]);
}
