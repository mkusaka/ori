//! Compares the checks of malformed objects with upstream.

mod upstream;

use upstream::Repo;

/// Each line replaces a part of the text, with `\n` and `\0` escaped.
fn mutations(base: &str, changes: &str) -> Vec<Vec<u8>> {
    let unescape = |s: &str| s.replace("\\n", "\n").replace("\\0", "\0").replace("\\t", "\t");
    let mut all = vec![base.as_bytes().to_vec()];
    for line in changes.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (from, to) = line.split_once("=>").unwrap();
        let (from, to) = (unescape(from), unescape(to));
        assert!(base.contains(&from), "{from:?} is not in {base:?}");
        all.push(base.replacen(&from, &to, 1).into_bytes());
    }
    // Truncated at each line, with and without the newline
    for (i, _) in base.match_indices('\n') {
        all.push(base.as_bytes()[..i].to_vec());
        all.push(base.as_bytes()[..=i].to_vec());
    }
    all
}

const IDENT: &str = " A U Thor <author@example.com> 1112911993 -0700\n";

const IDENT_CHANGES: &str = r"
    A U Thor =>
    A U Thor <=><
    Thor <=>Thor<
    Thor =>Th>or
    Thor <=>Thor <<
    <author@=>author@
    com>=>com
    com> =>com>
    com> =>com>  \t
    1112911993=>
    1112911993=>x
    1112911993=>01112911993
    1112911993=>0
    1112911993=>9223372036854775807
    1112911993=>9223372036854775808
    1112911993=>18446744073709551615
    1112911993=>18446744073709551616
    1112911993=>99999999999999999999999
    1112911993=>999999999999999999999999
    1112911993=>1112911993x
    1112911993 =>1112911993
    -0700=>0700
    -0700=>-070
    -0700=>-07000
    -0700=>+0000
    -0700=>-07a0
    -0700=>
    -0700\n=>-0700 \n
    author@=>aut\0hor@
    Thor=>Th\0or
";

fn commits(tree: &str, parent: &str) -> Vec<Vec<u8>> {
    let base = format!("tree {tree}\nparent {parent}\nauthor{IDENT}committer{IDENT}\nmessage\n");
    let mut changes = IDENT_CHANGES.to_owned();
    for line in IDENT_CHANGES.lines().filter(|line| !line.is_empty()) {
        // The same for the committer, which is the second one.
        let (from, to) = line.trim_start().split_once("=>").unwrap();
        if from.contains("A U Thor") {
            changes += &format!("committer {from}=>committer {to}\n");
        }
    }
    changes += &format!(
        "tree =>tre
        tree =>tree x
        {tree}=>{}
        tree {tree}\\n=>
        parent {parent}\\n=>
        parent =>parent x
        parent {parent}=>parent {parent}0
        parent {parent}=>parent {parent} x
        parent {parent}\\n=>parent {parent}\\nparent {parent}\\nparent x\\n
        author=>auth
        author{author}=>
        author{author}=>author{author}author{author}
        committer{author}=>
        committer =>commit
        message=>mess\\0age
        \\nmessage=>gpgsig x\\n y\\n\\nmessage
        \\nmessage=>encoding\\0 x\\n\\nmessage
        message\\n=>message",
        &tree[1..],
        author = IDENT.replace('\n', "\\n")
    );
    mutations(&base, &changes)
}

fn tags(object: &str) -> Vec<Vec<u8>> {
    let base = format!("object {object}\ntype commit\ntag v1.0\ntagger{IDENT}\nmessage\n");
    let changes = format!(
        "{IDENT_CHANGES}
        object =>obj
        object {object}=>object {object}0
        object {object}=>object {}
        type =>typ
        commit=>blob
        commit=>commi
        commit=>
        tag v=>ta v
        v1.0=>v1..0
        v1.0=>-v1
        v1.0=>
        v1.0=>v 1
        v1.0=>.x
        tagger{author}=>
        tagger{author}=>\\n
        tagger=>taggr
        \\nmessage=>gpgsig x\\n y\\n\\nmessage
        \\nmessage=>gpgsig-sha256 x\\n y\\n z\\nother x\\n\\nmessage
        \\nmessage=>gpgsig x\\nother\\n\\nmessage
        \\nmessage=>other x\\n\\nmessage
        \\nmessage=> x\\n\\nmessage
        \\nmessage=>gpgsig x
        \\nmessage=>gpgsig
        message=>mess\\0age",
        &object[1..],
        author = IDENT.replace('\n', "\\n")
    );
    mutations(&base, &changes)
}

fn raw(oid: &str) -> Vec<u8> {
    (0..oid.len()).step_by(2).map(|i| u8::from_str_radix(&oid[i..i + 2], 16).unwrap()).collect()
}

fn trees(blob: &str, tree: &str) -> Vec<Vec<u8>> {
    let null = "0".repeat(blob.len());
    let make = |entries: &[(&str, &str, &str)]| {
        let entry = |&(mode, name, oid): &(&str, &str, &str)| {
            [mode.as_bytes(), b" ", name.as_bytes(), b"\0", &raw(oid)].concat()
        };
        entries.iter().flat_map(entry).collect::<Vec<u8>>()
    };
    let mut all = vec![Vec::new()];
    for name in [
        "a",
        ".",
        "..",
        "a/b",
        ".git",
        ".GIT",
        ".giT ",
        "git~1",
        "GIT~1",
        "git~2",
        ".g\u{200c}it",
        ".git.",
        ".git\\x",
        "x\\.git",
        "x\\git~1\\y",
        ".git:x",
        ".gitmodules",
        ".GitModules ",
        "GITMOD~1",
        "gi7eba~1",
        "x\\.gitmodules",
        ".gitattributes",
        "GITATT~1",
        ".gitignore",
        "gitign~1",
        ".mailmap",
        "MAILMA~1",
        "\u{ff}",
        &"n".repeat(4096),
        &"n".repeat(4097),
    ] {
        for mode in ["100644", "120000", "40000"] {
            all.push(make(&[(mode, name, if mode == "40000" { tree } else { blob })]));
        }
    }
    for mode in
        ["100755", "100664", "100600", "160000", "0100644", "040000", "1", "0", "300000", "7777777100644", "", "x"]
    {
        all.push(make(&[(mode, "a", blob)]));
    }
    all.push(make(&[("100644", "a", &null)]));
    all.push(make(&[("100644", "", blob)]));
    all.push(make(&[("100644", "a", blob), ("100644", "", blob)]));
    let file = |name| ("100644", name, blob);
    let dir = |name| ("40000", name, tree);
    for entries in [
        &[file("a"), file("b")][..],
        &[file("b"), file("a")],
        &[file("a"), file("a")],
        &[file("a"), dir("a")],
        &[dir("a"), file("a")],
        &[file("a.c"), dir("a")],
        &[dir("a"), file("a.c")],
        &[file("a"), file("a.c"), dir("a")],
        &[file("foo"), file("foo.bar"), file("foo.bar.baz"), dir("foo.bar"), dir("foo")],
        &[file("foo"), file("foo.bar"), file("foo.bar.baz"), dir("foo.bar"), file("foo0")],
        &[file("foo"), file("foo.bar"), file("foo.bar.baz"), file("foo.bar.x"), dir("foo")],
        &[file("foo"), file("foo!"), file("foo#"), dir("foo")],
        &[file("a0"), dir("a")],
        &[file("ab"), file("a")],
    ] {
        all.push(make(entries));
    }
    let two = make(&[file("a"), file("b")]);
    all.extend([1, 3, 10, two.len() / 2 - 1, two.len() / 2 + 1, two.len() - 1].map(|len| two[..len].to_vec()));
    all
}

fn check(format: &str) {
    let Some(up) = Repo::new("checks", format) else { return };
    up.write("a", "a\n");
    let commit = up.commit("first", 1_100_000_000, 1_100_000_000);
    let (tree, blob) = (up.text(&["rev-parse", "HEAD^{tree}"]), up.text(&["rev-parse", "HEAD:a"]));
    let objects: Vec<(&str, Vec<u8>)> = commits(&tree, &commit)
        .into_iter()
        .map(|data| ("commit", data))
        .chain(tags(&commit).into_iter().map(|data| ("tag", data)))
        .chain(trees(&blob, &tree).into_iter().map(|data| ("tree", data)))
        .collect();
    let mut refused = 0;
    for (type_, data) in &objects {
        let args = ["hash-object", "-t", type_, "--stdin"];
        let out = up.compare_with(&args, &args, &[], data);
        refused += usize::from(out.starts_with("Some(128)"));
    }
    assert!(refused > 80, "only {refused} objects were refused");

    for (_, data) in objects.iter().filter(|(type_, _)| *type_ == "tag") {
        up.compare_with(&["mktag"], &["mktag"], &[], data);
        up.compare_with(&["mktag", "--no-strict"], &["mktag", "--no-strict"], &[], data);
    }
    for config in ["missingTaggerEntry=ignore", "extraHeaderEntry=ignore", "BADTAGNAME=warn", "badType=ignore"] {
        let config = [("GIT_CONFIG_PARAMETERS", format!("'fsck.{config}'"))];
        let env = [(config[0].0, config[0].1.as_str())];
        for (_, data) in objects.iter().filter(|(type_, _)| *type_ == "tag") {
            // Upstream does not find out about the type here.
            if !config[0].1.contains("badType") || String::from_utf8_lossy(data).contains("type commit\n") {
                up.compare_with(&["mktag"], &["mktag"], &env, data);
            }
        }
    }

    // The same objects with the levels and messages of fsck
    let mut oids = Vec::new();
    for (type_, data) in &objects {
        let oid = up.git_with(&["hash-object", "-t", type_, "-w", "--literally", "--stdin"], &[], data);
        oids.push(String::from_utf8(oid).unwrap().trim().to_owned());
    }
    oids.push(gitmodules(&up));
    oids.push(gitattributes(&up));
    let all = up.text(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"]);
    let all: Vec<&str> = all.lines().collect();
    up.write("skip", format!("# some\n{}\n  {} # the last\n", oids[3], oids[oids.len() - 1]));
    let problems = |out: &std::process::Output| {
        let text = String::from_utf8_lossy(&out.stderr).into_owned();
        let mut lines: Vec<String> = text
            .lines()
            .filter(|line| ["error in", "warning in", "fatal"].iter().any(|start| line.starts_with(start)))
            .map(str::to_owned)
            .collect();
        // git fsck reads the objects in the order of the directories, ours in that of `all`.
        lines.sort();
        lines
    };
    let mut total = 0;
    for config in [
        "",
        "fsck.missingemail=warn",
        "fsck.BadTree=ignore",
        "fsck.nulInHeader=error",
        "fsck.nulInHeader=warn",
        "fsck.none=warn",
        "fsck.badTree=no",
        "fsck.skipList=skip",
        "fsck.skipList=missing",
        "fsck.largePathname=error:3",
        "fsck.largePathname=warn:x",
        "fsck.badFilemode=error",
        "fsck.gitmodulesUrl=warn",
        "fsck.gitmodulesParse=error",
        "fsck.gitmodulesSymlink=ignore",
    ] {
        let config = format!("'{config}'");
        let env = [("GIT_CONFIG_PARAMETERS", config.as_str())];
        let env = if config == "''" { &[][..] } else { &env };
        for strict in [&[][..], &["--strict"]] {
            let theirs = up.run("git", &[&["fsck", "--no-dangling"], strict].concat(), env, b"");
            let ours = up.ours(&[&["fsck-objects"], strict, &all].concat(), env, b"");
            let (ours, theirs) = (problems(&ours), problems(&theirs));
            let only = |a: &[String], b: &[String]| -> Vec<String> {
                a.iter().filter(|line| !b.contains(line)).cloned().collect()
            };
            assert_eq!((only(&ours, &theirs), only(&theirs, &ours)), (vec![], vec![]), "{config} {strict:?}");
            assert_eq!(ours, theirs, "{config} {strict:?}");
            total += ours.len();
        }
    }
    assert!(total > 1000, "only {total} problems were found");
}

/// Adds trees with all kinds of `.gitmodules` files; returns one of the files.
fn gitmodules(up: &Repo) -> String {
    let mut last = String::new();
    for (i, text) in [
        "[submodule \"a\"]\npath = a\nurl = https://example.com/a\nupdate = none\n",
        "[submodule \"../a\"]\n\tpath = -a\n\turl = -u\n\tupdate = !cmd\n",
        "[submodule \"a/../b\"]\n[submodule \"a\\\\..\\\\b\"]\nurl = x\n[submodule \"\"]\nurl\n[submodule \"..a/a..\"]\nx=1\n",
        "[submodule \"a\"]\nurl = ./x%0ay\n[submodule \"b\"]\nurl = ../x\n[submodule \"c\"]\nurl = git://x/%0a\n",
        "[submodule \"a\"]\nurl = ../:x\n[submodule \"b\"]\nurl = ..\\\\./..//x\n[submodule \"c\"]\nurl = ././x\n",
        "[submodule \"a\"]\nurl = http::x\n[submodule \"b\"]\nurl = https::https://x/%0a\n[submodule \"c\"]\nurl = ftp://x/%0a\n",
        "[submodule \"a\"]\nurl = https://\n[submodule \"b\"]\nurl = ftps::http://ok/x\n[submodule \"c\"]\nurl = \"a\\nb\"\n",
        "[submodule \"a\"\nurl = x\n",
        "[submodule]\nurl = -x\n[other \"..\"]\nurl = -x\n",
        "",
    ]
    .iter()
    .enumerate()
    {
        up.write(&format!("mod{i}/.gitmodules"), text);
        last = format!("mod{i}/.gitmodules");
    }
    up.git(&["add", "-A"]);
    let tree = up.text(&["write-tree"]);
    // Entries that are missing or not blobs
    let missing = "1".repeat(tree.len());
    for input in [
        format!("100644 blob {missing}\t.gitmodules\n100644 blob {missing}\t.gitattributes\n"),
        format!("40000 tree {tree}\t.gitmodules\n40000 tree {tree}\t.gitattributes\n"),
    ] {
        up.git_with(&["mktree", "--missing"], &[], input.as_bytes());
    }
    up.text(&["rev-parse", &format!(":{last}")])
}

fn gitattributes(up: &Repo) -> String {
    for (i, len) in [2047, 2048].into_iter().enumerate() {
        up.write(&format!("attr{i}/.gitattributes"), "a b\n".to_owned() + &"x".repeat(len) + "\nc\n");
    }
    up.write("attr2/.gitattributes", "a\0".to_owned() + &"x".repeat(3000));
    up.write("attr3/.gitattributes", "x".repeat(5000));
    up.git(&["add", "-A"]);
    up.git(&["write-tree"]);
    up.text(&["rev-parse", ":attr3/.gitattributes"])
}

#[test]
fn sha1() {
    check("sha1");
}

#[test]
fn sha256() {
    check("sha256");
}

/// The names that objects get while walking to them are names that git
/// understands.
#[test]
fn names() {
    let Some(up) = Repo::new("fsck-names", "sha1") else { return };
    up.write("a", "1\n");
    up.write("dir/sub/b", "2\n");
    for i in 0..12 {
        up.write("a", format!("{i}\n"));
        up.commit("linear", 1_100_000_000 + i, 1_100_000_000 + i);
    }
    up.git(&["checkout", "-q", "-b", "side", "HEAD~3"]);
    up.write("c", "3\n");
    up.commit("side", 1_100_000_100, 1_100_000_100);
    up.git(&["checkout", "-q", "main"]);
    up.git(&["merge", "-q", "--no-ff", "-m", "merged", "side"]);
    up.git(&["tag", "v1"]);
    for start in ["HEAD", "main^2", "v1~2", "HEAD~12"] {
        let oid = up.text(&["rev-parse", start]);
        let out = up.ours(&["fsck-names", start, &oid], &[], b"");
        let out = String::from_utf8(out.stdout).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert!(lines.len() > 4 && lines.len().is_multiple_of(2));
        for pair in lines.chunks(2) {
            let (oid, name) = pair[0].split_once(' ').unwrap();
            let name = name.trim_start_matches('(').trim_end_matches(')');
            assert_eq!((up.text(&["rev-parse", name]).as_str(), pair[1]), (oid, "0"), "{name}");
        }
    }
}
