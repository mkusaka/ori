//! Compares the mapping of names with `git check-mailmap`.

mod upstream;

use upstream::Repo;

const MAILMAP: &str = "# comment <c@x>
Simple Name <simple@x>
<proper@x> <mail-only@x>
Proper Name <proper2@x> <commit@x>
Both Names <both@x> Old Name <commit@x>
\t  Spaces Around \t <spaces@x>  Old   \t <OLD@x> trailing
No Close <broken@x
Empty <>
Empty Old <new@x> <>
Second Broken <second@x> Old <oops
Upper <UPPER@X>
upper <upper@x>
<only@x>
Only Name <only@x>
<replaced@x> <commit@x>
Prefix <prefix@xyz> <p@xyz>
Shorter <prefix@x> <p@x>
Case <case@x> old NAME <case-old@x>
Case Simple <case-old@x>
nothing here
";

const CONTACTS: &[&str] = &[
    "A <simple@x>",
    "A <SIMPLE@x>",
    "A <mail-only@x>",
    "A <commit@x>",
    "Old Name <commit@x>",
    "OLD NAME <Commit@X>",
    "Old Name2 <commit@x>",
    "Old <commit@x>",
    "Old <old@x>",
    "Other <old@x>",
    "X <broken@x>",
    "X <>",
    "<>",
    "<simple@x>",
    "simple@x",
    "A <second@x>",
    "A <upper@x>",
    "A <only@x>",
    "A <p@xyz>",
    "A <p@x>",
    "A <p@xy>",
    "A <p@xyzz>",
    "Old Name <case-old@x>",
    "New <case-old@x>",
    "A <unknown@x>",
    "nobody",
    "A <c@x>",
    "",
];

#[test]
fn maps_like_upstream() {
    let Some(up) = Repo::new("mailmap", "sha1") else { return };
    let check = |extra: &[&str]| {
        let args: Vec<&str> = extra.iter().chain(CONTACTS).copied().collect();
        let args = [&["check-mailmap"], args.as_slice()].concat();
        up.compare(&args, &args, &[])
    };
    check(&[]);
    up.write(".mailmap", MAILMAP);
    let out = check(&[]);
    assert!(out.contains("Both Names <replaced@x>") || out.contains("Both Names <both@x>"));
    up.write("other", "Long".to_owned() + &" ".repeat(1016) + "<long@x>\nLast <a@x> <unknown@x>");
    check(&["--mailmap-file=other"]);
    check(&["--mailmap-file=none"]);
    check(&["--mailmap-file=."]);
    up.write(".mailmap", "Work Tree <simple@x>\n");
    up.write("tree/.mailmap", MAILMAP);
    up.commit("x", 1_100_000_000, 1_100_000_000);
    check(&["--mailmap-blob=HEAD:tree/.mailmap"]);
    check(&["--mailmap-blob=HEAD:none"]);
    check(&["--mailmap-blob=HEAD:tree"]);
    up.git(&["config", "mailmap.file", "tree/.mailmap"]);
    check(&[]);
    up.git(&["config", "mailmap.blob", "HEAD:tree/.mailmap"]);
    check(&[]);
    std::fs::remove_file(up.dir.join(".mailmap")).unwrap();
    std::os::unix::fs::symlink("tree/.mailmap", up.dir.join(".mailmap")).unwrap();
    up.git(&["config", "--remove-section", "mailmap"]);
    check(&[]);
    up.git(&["config", "core.bare", "true"]);
    check(&[]);
}

#[test]
fn maps_headers_like_upstream() {
    let Some(up) = Repo::new("mailmap-headers", "sha1") else { return };
    up.write(".mailmap", MAILMAP.to_owned() + "A Much Longer Name <long@x> <l@x>\nS <s@x> <much-longer-address@x>\n");
    up.commit("x", 1_100_000_000, 1_100_000_000);
    let tree = format!("tree {}\n", up.text(&["rev-parse", "HEAD^{tree}"]));
    let idents = [
        "A <l@x>",
        "Somebody <much-longer-address@x>",
        "<l@x>",
        "Unknown <u@x>",
        "Old Name <commit@x>",
        "A <l@x> <l@x>",
        "broken",
        "A <l@x",
        "",
        "A\0 <l@x>",
    ];
    let ends = [
        "\n\nauthor A <l@x> 1 +0000\n\ncommitter A <l@x> 1 +0000\n",
        "\n",
        "\nencoding x\n\nauthor A <l@x> 1 +0000\n",
        "\n\n\nauthor A <l@x> 1 +0000",
        "\n\n",
    ];
    for (i, author) in idents.iter().enumerate() {
        for committer in idents {
            let end = ends[i % ends.len()];
            for (ty, text) in [
                ("commit", format!("{tree}author {author} 1 +0000\ncommitter {committer} 2 +0000{end}")),
                (
                    "tag",
                    format!("object {}\ntype tree\ntag x\ntagger {committer} 2 +0000{end}", &tree[5..tree.len() - 1]),
                ),
            ] {
                let oid = up.git_with(&["hash-object", "--literally", "-t", ty, "-w", "--stdin"], &[], text.as_bytes());
                let oid = String::from_utf8(oid).unwrap();
                up.compare(&["mapped-object", oid.trim()], &["cat-file", "--use-mailmap", ty, oid.trim()], &[]);
            }
        }
    }
}
