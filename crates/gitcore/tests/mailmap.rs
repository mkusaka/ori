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
