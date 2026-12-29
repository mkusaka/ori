#![forbid(unsafe_code)]
use fori_repo::{Attributes, Pathspec};
use std::{env, fs, path::Path, process::Command};
#[test]
fn magic() {
    let git = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let root = env::temp_dir().join(format!("fori-spec-{}", std::process::id()));
    fs::create_dir_all(root.join("src/sub")).unwrap();
    let run = |dir: &Path, args: &[&str]| {
        let output = Command::new(&git)
            .current_dir(dir)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .expect("set FORI_GIT to upstream git");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    };
    run(&root, &["init", "-q"]);
    run(&root, &["config", "core.ignorecase", "false"]);
    let rules = b"*.rs rust lang=rs -doc\n*.txt doc\n";
    fs::write(root.join(".gitattributes"), rules).unwrap();
    for file in ["src/sub/lib.rs", "src/Foo.RS", "src/bin.rs", "top.rs", "note.txt", "src/*.txt", "src/other.txt"] {
        fs::write(root.join(file), []).unwrap()
    }
    run(&root, &["add", "."]);
    let tracked = run(&root, &["ls-files", "-z"]);
    let mut attrs = Attributes::new(false);
    attrs.push(b"", rules);
    for specs in [
        &["*.rs"][..],
        &["src/"],
        &["src/."],
        &["note.txt/"],
        &["top.rs/."],
        &["s*/"],
        &[":(glob)s*/"],
        &[":(icase)SRC/"],
        &[":(glob)*.rs"],
        &[":(glob,icase)**/*.RS"],
        &[":(icase)[S]rc/bin.rs"],
        &[":(icase)[S-S]rc/bin.rs"],
        &[":(glob)[s-a]rc/bin.rs"],
        &[r":(icase)\Src/bin.rs"],
        &[r":(glob)**\/*.rs"],
        &[":(glob)**/**"],
        &[":(literal)src/*.txt"],
        &[":(top)src", ":!src/sub"],
        &[":/src", ":^src/*.txt"],
        &[":(attr:rust -doc lang=rs)"],
        &[":(attr:!doc)"],
        &[":(exclude)src/*"],
        &["src", ":(exclude,attr:doc)"],
    ] {
        let mut args = vec!["ls-files", "-z", "--full-name", "--"];
        args.extend_from_slice(specs);
        let expected = run(&root, &args);
        let patterns = specs.iter().map(Into::into).collect::<Vec<_>>();
        let spec = Pathspec::parse(b"", &patterns).unwrap();
        let mut actual = Vec::new();
        for p in tracked.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            let resolved = attrs.query(p, false);
            let mut hits = vec![false; patterns.len()];
            spec.mark_matches(p, Some(&resolved), &mut hits).unwrap();
            for (pattern, hit) in patterns.iter().zip(hits) {
                let single = Pathspec::parse(b"", std::slice::from_ref(pattern)).unwrap();
                assert_eq!(hit, single.matches(p, Some(&resolved)).unwrap(), "{pattern:?} {p:?}");
            }
            if spec.matches(p, Some(&resolved)).unwrap() {
                actual.extend_from_slice(p);
                actual.push(0)
            }
        }
        assert_eq!(actual, expected, "{specs:?}");
        eprintln!("ls-files matched {specs:?}: {} paths", actual.iter().filter(|&&b| b == 0).count());
    }
    fs::remove_dir_all(root).unwrap();
}
