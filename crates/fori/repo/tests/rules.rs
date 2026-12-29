#![forbid(unsafe_code)]
use fori_repo::{Attribute, Attributes, Ignore};
use std::{env, fs, path::Path, process::Command};
#[test]
fn declaration_order_is_stable_across_queries() {
    let mut attrs = Attributes::new(false);
    attrs.push(b"", b"[attr]macro zeta -alpha\n* macro binary extra\nx bogus builtin_objectmode=123\n");
    for name in [b"x", b"y"] {
        let resolved = attrs.query(name, false);
        let keys: Vec<_> = resolved.iter().map(|(key, _)| key).collect();
        assert_eq!(keys, [b"binary".as_slice(), b"diff", b"merge", b"text", b"macro", b"zeta", b"alpha", b"extra"]);
        assert_eq!(resolved.diagnostics(), ["builtin_objectmode is not a valid attribute name: .gitattributes:3"]);
    }
}

#[test]
fn negative_patterns_warn_once_per_declaration() {
    let mut attrs = Attributes::new(false);
    attrs.push(b"", b"!bad test=no\n\"!quoted\" test=no\n\\!ok test=yes\n!unused\n");
    for name in [b"!bad".as_slice(), b"!quoted"] {
        let resolved = attrs.query(name, false);
        assert_eq!(resolved.negative_patterns(), 3);
        assert_eq!(resolved.get(b"test"), Attribute::Unspecified);
    }
    assert_eq!(attrs.query(b"!ok", false).get(b"test"), Attribute::Value(b"yes"));
    attrs.push(b"dir", b"!nested test=no\n");
    assert_eq!(attrs.query(b"dir/item", false).negative_patterns(), 4);
    attrs.pop();
    assert!(attrs.resume(b"dir"));
    assert_eq!(attrs.query(b"dir/item", false).negative_patterns(), 4);
}

#[test]
fn random_rules() {
    let root = env::temp_dir().join(format!("fori-rules-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let upstream = env::var_os("FORI_GIT")
        .map(Into::into)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let git = || {
        let mut c = Command::new(&upstream);
        c.current_dir(&root)
            .env_clear()
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        c
    };
    assert!(git().args(["init", "-q"]).status().expect("set FORI_GIT to upstream git").success());
    let mut seed = 12345u32;
    let mut choose = |len: usize| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as usize % len
    };
    let mut paths = Vec::new();
    for base in ["", "a/", "a/d/", "b/", "b/d/", "x/y/z/"] {
        fs::create_dir_all(root.join(base)).unwrap();
        for name in ["file", "x.txt", "a1.bin", "x.rs", "#tag", "a5", "b9", "foo bar", "keep.txt"] {
            let path = format!("{base}{name}");
            fs::write(root.join(&path), []).unwrap();
            paths.push(path)
        }
    }
    let dirs = ["d/", "x/", "ab/", "nested/", "src/"];
    let names = ["x.txt", "file", "a1.bin", "keep.TXT", "b9", "X.rs", "a5", "A2.BIN"];
    for i in 0..64 {
        let mut base = format!("{}tree{i}/", ["", "a/", "b/d/", "x/"][choose(4)]);
        for _ in 0..choose(5) {
            base.push_str(dirs[choose(dirs.len())])
        }
        fs::create_dir_all(root.join(&base)).unwrap();
        let path = format!("{base}{}", names[choose(names.len())]);
        fs::write(root.join(&path), []).unwrap();
        paths.push(path);
    }
    let patterns = [
        "*.txt",
        "/file",
        "**/d/?*.bin",
        "a/",
        "b/*/x.*",
        "[ab][0-9]",
        "x/**",
        "**/keep.*",
        "x?rs",
        "\\#tag",
        "/a*/**/x.rs",
        "a[[:digit:]]*",
        "b/**/file",
        "*.bin",
        "**/x.*",
        "[!a]*.txt",
    ];
    let assignments = [
        "binary",
        "-diff text",
        "!text",
        "demo=one",
        "demo=two",
        "special",
        "!demo -text",
        "filter=f",
        "text=auto",
        "-merge",
        "-special",
    ];
    for fold in [false, true] {
        for round in 0..4 {
            let mut ignore = Ignore::new(fold);
            let mut attrs = Attributes::new(fold);
            for dir in ["", "a", "b/d"] {
                let mut excludes = String::from("# comment\nfoo bar  \n");
                let mut attributes = String::from("\"foo bar\" spaces\n");
                if dir.is_empty() {
                    attributes.push_str("[attr]special binary demo=macro\n")
                }
                for _ in 0..10 {
                    let pat = patterns[choose(patterns.len())];
                    if choose(3) == 0 {
                        excludes.push('!')
                    }
                    excludes.push_str(pat);
                    excludes.push('\n');
                    attributes.push_str(&format!("{pat} {}\n", assignments[choose(assignments.len())]))
                }
                let origin = Path::new(dir).join(".gitignore");
                fs::write(root.join(&origin), &excludes).unwrap();
                fs::write(root.join(dir).join(".gitattributes"), &attributes).unwrap();
                ignore.push(dir.as_bytes(), origin, excludes.as_bytes());
                attrs.push(dir.as_bytes(), attributes.as_bytes())
            }
            let flag = format!("core.ignorecase={fold}");
            let result =
                git().args(["-c", &flag, "check-ignore", "-v", "--no-index", "--"]).args(&paths).output().unwrap();
            assert!(matches!(result.status.code(), Some(0 | 1)));
            let mut expected = String::new();
            for path in &paths {
                if let Some(hit) = ignore.check(path.as_bytes(), false) {
                    expected.push_str(&format!(
                        "{}:{}:{}\t{path}\n",
                        hit.origin.display(),
                        hit.line,
                        String::from_utf8_lossy(hit.pattern)
                    ))
                }
            }
            assert_eq!(expected, String::from_utf8(result.stdout).unwrap());
            let result = git().args(["-c", &flag, "check-attr", "-a", "--"]).args(&paths).output().unwrap();
            assert!(result.status.success());
            let mut expected = Vec::new();
            for path in &paths {
                for (key, v) in attrs.query(path.as_bytes(), false).iter() {
                    let value = match v {
                        Attribute::Set => "set",
                        Attribute::Unset => "unset",
                        Attribute::Value(t) => std::str::from_utf8(t).unwrap(),
                        Attribute::Unspecified => unreachable!(),
                    };
                    expected.push(format!("{path}: {}: {value}", std::str::from_utf8(key).unwrap()))
                }
            }
            let actual = String::from_utf8(result.stdout).unwrap();
            let mut actual = actual.lines().collect::<Vec<_>>();
            actual.sort_unstable();
            expected.sort_unstable();
            assert_eq!(expected, actual);
            eprintln!(
                "check-ignore -v + check-attr -a matched {} paths, ignorecase={fold}, random rule set={round}",
                paths.len()
            );
        }
    }
    fs::remove_dir_all(root).unwrap();
}
