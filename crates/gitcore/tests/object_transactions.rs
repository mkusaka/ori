//! Compares adding files and packs in transactions with upstream.

mod upstream;

use std::collections::BTreeMap;
use std::path::Path;
use upstream::Repo;

/// The files below the object directory.
fn object_files(up: &Repo) -> BTreeMap<String, Vec<u8>> {
    fn visit(dir: &Path, base: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, base, out);
            } else {
                let name = path.strip_prefix(base).unwrap().to_str().unwrap().to_owned();
                out.insert(name, std::fs::read(&path).unwrap());
            }
        }
    }
    let base = up.dir.join(".git/objects");
    let mut out = BTreeMap::new();
    visit(&base, &base, &mut out);
    out
}

fn noise(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed;
    (0..len)
        .map(|_| {
            x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (x >> 16) as u8
        })
        .collect()
}

fn setup(name: &str, format: &str, config: &[&str]) -> Option<Repo> {
    let up = Repo::new(name, format)?;
    for config in config {
        let (key, value) = config.split_once('=').unwrap();
        up.git(&["config", key, value]);
    }
    up.write(".gitattributes", "*.txt text\n*.crlf text eol=crlf\n*.up filter=up\n");
    up.write("small.txt", "a\r\nb\r\n");
    up.write("big.txt", "line\r\n".repeat(20_000));
    up.write("b.crlf", "a\r\nb\n");
    up.write("c.up", "filtered\n");
    up.write("empty", "");
    up.write("mid", noise(1, 40_000));
    up.write("big1", noise(2, 100_000));
    up.write("big2", vec![b'x'; 300_000]);
    up.write("big3", noise(4, 70_000));
    up.write("copy-of-big1", noise(2, 100_000));
    std::os::unix::fs::symlink("some target", up.dir.join("link")).unwrap();
    Some(up)
}

const FILES: &[&str] =
    &["b.crlf", "big.txt", "big1", "big2", "big3", "c.up", "copy-of-big1", "empty", "link", "mid", "small.txt"];

#[test]
fn adding_files() {
    let filter = "filter.up.clean=tr a-z A-Z";
    let cases: [(&str, &str, &[&str]); 6] = [
        ("sha1", "plain", &[filter]),
        ("sha1", "packed", &[filter, "core.bigFileThreshold=50k"]),
        ("sha256", "packed", &[filter, "core.bigFileThreshold=50k", "pack.compression=1"]),
        (
            "sha1",
            "limited",
            &[filter, "core.bigFileThreshold=50k", "pack.packSizeLimit=1m", "pack.writeReverseIndex=false"],
        ),
        ("sha1", "single", &[filter, "core.bigFileThreshold=250k"]),
        ("sha1", "batch", &[filter, "core.fsync=all", "core.fsyncMethod=batch"]),
    ];
    for (format, name, config) in cases {
        let Some(ours) = setup(&format!("add-{name}-ours"), format, config) else { return };
        let theirs = setup(&format!("add-{name}-theirs"), format, config).unwrap();
        let limit = [("GIT_CONFIG_PARAMETERS", "'pack.packSizeLimit=120000'")];
        let env = if name == "limited" { &limit[..] } else { &[] };
        let (args, git_args) = ([&["add-files"], FILES].concat(), [&["add"], FILES].concat());
        let (a, b) = (ours.ours(&args, env, b""), theirs.run("git", &git_args, env, b""));
        assert_eq!(a.status.code(), Some(0), "{}", String::from_utf8_lossy(&a.stderr));
        assert_eq!((a.status.code(), &a.stderr), (b.status.code(), &b.stderr), "{name}");
        let (a, b) = (object_files(&ours), object_files(&theirs));
        assert_eq!(a.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>(), "{name}");
        assert!(a == b, "{name}: contents differ");
        assert_eq!(a.keys().any(|name| name.ends_with(".pack")), !matches!(name, "plain" | "batch"), "{name}");
        ours.git(&["fsck", "--strict"]);

        // Each on its own, only hashed and written
        for file in FILES.iter().filter(|name| **name != "link") {
            for args in [
                &["hash-object", file][..],
                &["hash-object", "--no-filters", file],
                &["hash-object", "--path=x.txt", file],
                &["hash-object", "-w", file],
                &["hash-object", "-w", "--path=other.up", file],
            ] {
                ours.compare(args, args, &[]);
            }
            let input = std::fs::read(ours.dir.join(file)).unwrap();
            for args in [&["hash-object", "--stdin"][..], &["hash-object", "-w", "--path=x.txt", "--stdin"]] {
                ours.compare_with(args, args, &[], &input);
            }
        }
    }
}

/// An add that fails leaves nothing behind.
#[test]
fn failing() {
    let Some(up) = setup("add-failing", "sha1", &["core.bigFileThreshold=50k"]) else { return };
    let before = object_files(&up);
    std::fs::create_dir(up.dir.join("dir")).unwrap();
    let out = up.ours(&["add-files", "small.txt", "big1", "dir"], &[], b"");
    assert_eq!(out.status.code(), Some(128));
    let after = object_files(&up);
    // Upstream leaves the temporary pack, too.
    let new: Vec<_> = after.keys().filter(|name| !before.contains_key(*name)).collect();
    assert!(new.iter().all(|name| name.starts_with("pack/tmp_pack_")), "{new:?}");
    let dirs = std::fs::read_dir(up.dir.join(".git/objects")).unwrap();
    assert!(!dirs.map(|e| e.unwrap().file_name()).any(|name| name.to_str().unwrap().starts_with("tmp_objdir")));
}

#[test]
fn ingesting_packs() {
    let Some(source) = setup("ingest-source", "sha1", &[]) else { return };
    let commit = source.commit("all", 1_100_000_000, 1_100_000_000);
    let list = source.git(&["rev-list", "--objects", "--all", "--no-object-names"]);
    let pack = source.git_with(&["pack-objects", "-q", "--stdout"], &[], &list);
    let bad = {
        let commit = format!("tree {}\nauthor x\ncommitter x\n\nm\n", source.text(&["rev-parse", "HEAD^{tree}"]));
        let args = ["hash-object", "-t", "commit", "-w", "--literally", "--stdin"];
        let oid = source.git_with(&args, &[], commit.as_bytes());
        source.git_with(&["pack-objects", "-q", "--stdout"], &[], &oid)
    };
    let name = |up: &Repo| object_files(up).into_keys().find(|name| name.ends_with(".pack"));
    for (i, (args, unpacked, kept)) in [
        (&["--commit"][..], false, true),
        (&["--receive", "--commit"], true, false),
        (&["--receive", "--commit", "--fsck"], true, false),
        (&["--fsck", "--commit"], false, true),
        (&["--receive"], false, false),
    ]
    .into_iter()
    .enumerate()
    {
        let up = Repo::new(&format!("ingest-{i}"), "sha1").unwrap();
        let out = up.ours(&[&["ingest-pack"], args].concat(), &[], &pack);
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        if !args.contains(&"--commit") {
            assert!(object_files(&up).is_empty());
            continue;
        }
        let (committed, finalized) = text.trim().split_once('\n').unwrap();
        assert_eq!((committed.contains(".keep"), finalized.contains(".keep")), (kept, false), "{text}");
        assert!(!text.contains("tmp_objdir"), "{text}");
        assert_eq!(name(&up).is_none(), unpacked, "{args:?}");
        up.git(&["fsck", "--strict", &commit]);

        for (input, message) in [
            (&pack[..5], "eof before pack header was fully read"),
            (&[b"JUNK", &pack[4..]].concat(), "protocol error (pack signature mismatch detected)"),
            (&[&pack[..7], b"\x09", &pack[8..]].concat(), "protocol error (pack version unsupported)"),
        ] {
            let out = up.ours(&[&["ingest-pack"], args].concat(), &[], input);
            assert_eq!(String::from_utf8_lossy(&out.stderr), format!("fatal: {message}\n"));
        }
        let before = object_files(&up);
        let out = up.ours(&[&["ingest-pack", "--fsck"], args].concat(), &[], &bad);
        let program = if unpacked { "unpack-objects" } else { "index-pack" };
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(err.ends_with(&format!("fatal: {program} abnormal exit\n")), "{err}");
        assert_eq!(object_files(&up), before);
    }
}
