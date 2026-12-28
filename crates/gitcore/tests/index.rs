//! Reads and writes the same index files with upstream's test-tool and with the
//! `test_tool` example, which must print the same and leave the same bytes.

mod upstream;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{File, FileTimes};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use upstream::Repo;

const THEIRS: &str = "t/helper/test-tool";

fn ours() -> String {
    // Below <target>/<profile>; how deep depends on the version of cargo.
    let exe = std::env::current_exe().unwrap();
    let ours = exe.ancestors().map(|p| p.join("examples/test_tool")).find(|p| p.is_file());
    ours.expect("cargo builds the examples along with the tests").to_str().unwrap().to_owned()
}

/// Which files make up the index, their contents and when they were written.
type Files = BTreeMap<PathBuf, (Vec<u8>, SystemTime)>;

fn index_files(repo: &Repo) -> Files {
    let dir = repo.dir.join(".git");
    let names = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
    let index = names.filter(|p| {
        let name = p.file_name().unwrap().to_str().unwrap();
        name.starts_with("index") || name.starts_with("sharedindex")
    });
    let modified = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
    index.map(|p| (p.clone(), (std::fs::read(&p).unwrap(), modified(&p)))).collect()
}

/// The times are part of the input: entries that are not older than the index
/// file are racily clean, and written with a size of 0. With the time of the
/// copy, this would depend on the second in which each tool has its turn.
fn restore(repo: &Repo, files: &Files) {
    for path in index_files(repo).keys() {
        std::fs::remove_file(path).unwrap();
    }
    for (path, (data, time)) in files {
        std::fs::write(path, data).unwrap();
        File::open(path).unwrap().set_times(FileTimes::new().set_modified(*time)).unwrap();
    }
}

/// Without where the message was issued.
fn text(v: &[u8]) -> String {
    let v = String::from_utf8_lossy(v);
    v.lines().fold(String::new(), |mut out, l| {
        let bug = l.strip_prefix("BUG: ").and_then(|l| l.split_once(": "));
        let _ = writeln!(out, "{}", bug.map_or(l, |(_, msg)| msg));
        out
    })
}

/// Runs both tools on the same index files. The files are left as upstream wrote
/// them; `--print-and-refresh` changes its file as well.
fn both(repo: &Repo, args: &[&str], env: &[(&str, &str)]) -> String {
    let before = index_files(repo);
    // Which entries are racy depends on the time of the index: it must be the same for both.
    let times: Vec<_> = before.keys().map(|p| std::fs::metadata(p).unwrap().modified().unwrap()).collect();
    let probed = args.iter().find_map(|a| a.strip_prefix("--print-and-refresh=")).map(|name| repo.dir.join(name));
    let probed = probed.and_then(|path| {
        let file = (std::fs::read(&path).ok()?, std::fs::metadata(&path).unwrap().modified().unwrap());
        Some((path, file))
    });
    let mut outcome = [ours().as_str(), THEIRS].map(|tool| {
        restore(repo, &before);
        for (path, time) in before.keys().zip(&times) {
            File::options().write(true).open(path).unwrap().set_times(FileTimes::new().set_modified(*time)).unwrap();
        }
        if let Some((path, (content, time))) = &probed {
            std::fs::write(path, content).unwrap();
            File::open(path).unwrap().set_times(FileTimes::new().set_modified(*time)).unwrap();
        }
        let out = repo.run(tool, args, env, b"");
        (format!("{:?}\n{}\n{}", out.status.code(), text(&out.stdout), text(&out.stderr)), index_files(repo))
    });
    let (theirs, their_files) = std::mem::take(&mut outcome[1]);
    let (ours, our_files) = std::mem::take(&mut outcome[0]);
    assert_eq!(ours, theirs, "{args:?} {env:?}");
    let names = |files: &Files| files.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&our_files), names(&their_files), "{args:?} {env:?}");
    for (path, (data, _)) in &their_files {
        let at = data.iter().zip(&our_files[path].0).position(|(a, b)| a != b);
        assert!(*data == our_files[path].0, "{args:?} {env:?}: {} differs at {at:?}", path.display());
    }
    theirs
}

fn has_extension(repo: &Repo, name: &str) -> bool {
    index_files(repo).values().any(|(data, _)| data.windows(4).any(|w| w == name.as_bytes()))
}

/// Observes the index with all commands, and rewrites it in both ways.
fn check(repo: &Repo, what: &str) {
    eprintln!("checking {what}");
    assert!(both(repo, &["read-cache", "2"], &[]).starts_with("Some(0)"), "{what}");
    both(repo, &["dump-split-index", ".git/index"], &[]);
    both(repo, &["dump-fsmonitor"], &[]);
    both(repo, &["dump-cache-tree"], &[]);
    let stage = repo.git(&["ls-files", "--stage"]);
    assert!(both(repo, &["write-cache"], &[]).starts_with("Some(0)"), "{what}");
    both(repo, &["write-cache", "2"], &[]);
    assert!(repo.git(&["ls-files", "--stage"]) == stage, "{what}");
    repo.git(&["fsck", "--no-dangling"]);
}

/// Old files are not racy.
fn age(path: &Path) {
    let time = SystemTime::now() - Duration::from_secs(1000);
    File::open(path).unwrap().set_times(FileTimes::new().set_modified(time)).unwrap();
}

/// Files, a script, a link and a submodule in several directories.
fn populate(repo: &Repo) {
    for (i, dir) in ["", "a/", "a/b/", "a/b/c/", "a-b/", "a.b/", "deep/er/and/deep/er/", "z/"].iter().enumerate() {
        for name in ["file", "file1", "file10", "other name", "\u{e9}t\u{e9}"] {
            repo.write(&format!("{dir}{name}"), format!("{name} {i}\n"));
            age(&repo.dir.join(dir).join(name));
        }
    }
    let script = repo.dir.join("z/script");
    repo.write("z/script", "#!/bin/sh\n");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    age(&script);
    symlink("nowhere", repo.dir.join("z/link")).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    repo.git(&["add", "."]);
    let oid = "1".repeat(repo.text(&["hash-object", "file"]).len());
    repo.git(&["update-index", "--add", "--cacheinfo", &format!("160000,{oid},sub/module")]);
}

fn states(format: &str) {
    let Some(repo) = Repo::new("index", format) else { return };
    // Without an index file.
    both(&repo, &["read-cache"], &[]);
    both(&repo, &["write-cache"], &[]);
    populate(&repo);
    check(&repo, "added files");

    repo.git(&["commit", "-qm", "first"]);
    assert!(has_extension(&repo, "TREE"));
    for args in [&["control"][..], &["update"], &["--empty", "update"], &["--invalidate=7", "update"], &["prime"]] {
        assert!(both(&repo, &[&["cache-tree"], args].concat(), &[]).starts_with("Some(0)"));
    }
    check(&repo, "a cache tree");
    for version in ["4", "3", "2"] {
        repo.git(&["update-index", "--index-version", version]);
        check(&repo, version);
    }
    for (key, value) in [("index.skipHash", "true"), ("index.version", "4"), ("feature.manyFiles", "true")] {
        repo.git(&["config", key, value]);
        check(&repo, key);
        repo.git(&["config", "--unset", key]);
    }
    repo.git(&["update-index", "--no-untracked-cache"]);

    repo.write("a/new", "new\n");
    repo.git(&["add", "-N", "a/new"]);
    check(&repo, "intent to add");
    repo.git(&["update-index", "--skip-worktree", "a/file"]);
    repo.git(&["update-index", "--assume-unchanged", "a/b/file"]);
    check(&repo, "skip-worktree and assume-unchanged");
    repo.git(&["update-index", "--index-version", "4"]);
    check(&repo, "extended flags in version 4");
    repo.git(&["update-index", "--index-version", "2"]);

    let oid = repo.text(&["rev-parse", ":file"]);
    let other = repo.text(&["rev-parse", ":file1"]);
    let conflicts = format!(
        "0 {oid} 0\ta/file1\n100644 {oid} 1\ta/file1\n100644 {other} 2\ta/file1\n100755 {other} 3\ta/file1\n\
         100644 {oid} 1\tdeleted\n100644 {other} 3\tdeleted\n"
    );
    repo.git_with(&["update-index", "--index-info"], &[], conflicts.as_bytes());
    check(&repo, "conflicts");
    repo.git(&["add", "a/file1"]);
    repo.git(&["rm", "-q", "--cached", "deleted"]);
    assert!(has_extension(&repo, "REUC"));
    check(&repo, "resolved conflicts");
    both(&repo, &["scrap-cache-tree"], &[]);
}

#[test]
fn states_sha1() {
    states("sha1");
}

#[test]
fn states_sha256() {
    states("sha256");
}

fn split(format: &str) {
    let Some(repo) = Repo::new("split-index", format) else { return };
    populate(&repo);
    repo.git(&["commit", "-qm", "first"]);
    let full = index_files(&repo);
    // Splitting writes the shared index.
    both(&repo, &["write-cache"], &[("GIT_TEST_SPLIT_INDEX", "1")]);
    restore(&repo, &full);
    repo.git(&["update-index", "--split-index"]);
    check(&repo, "split");
    repo.write("a/new", "new\n");
    repo.write("a/file", "changed\n");
    // Whether an entry is racy decides what a split index has, and the clock goes on between the two programs.
    for name in ["a/new", "a/file"] {
        age(&repo.dir.join(name));
    }
    repo.git(&["config", "splitIndex.maxPercentChange", "100"]);
    repo.git(&["add", "a/new", "a/file"]);
    repo.git(&["rm", "-q", "--cached", "a-b/file", "z/link"]);
    assert!(has_extension(&repo, "link"));
    check(&repo, "replaced, deleted and added entries");
    // Too many changes write a new shared index.
    repo.git(&["config", "splitIndex.maxPercentChange", "3"]);
    check(&repo, "a new shared index");
    repo.git(&["config", "splitIndex.maxPercentChange", "0"]);
    check(&repo, "always a new shared index");
    repo.git(&["config", "core.splitIndex", "false"]);
    check(&repo, "joined again");
}

#[test]
fn split_index() {
    split("sha1");
    split("sha256");
}

#[test]
fn untracked_cache_and_fsmonitor() {
    let Some(repo) = Repo::new("untr", "sha1") else { return };
    populate(&repo);
    repo.git(&["commit", "-qm", "first"]);
    repo.write("a/untracked", "");
    repo.write("u/untracked", "");
    repo.write(".gitignore", "*.o\n");
    repo.write("a/.gitignore", "*.p\n");
    repo.git(&["config", "core.untrackedCache", "true"]);
    repo.git(&["status"]);
    repo.git(&["status"]);
    assert!(has_extension(&repo, "UNTR"));
    check(&repo, "an untracked cache");

    repo.write(".git/monitor", "#!/bin/sh\nprintf 'token\\0a/file\\0a/b/\\0'\n");
    let monitor = repo.dir.join(".git/monitor");
    std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o755)).unwrap();
    repo.git(&["config", "core.fsmonitor", ".git/monitor"]);
    repo.git(&["config", "core.fsmonitorHookVersion", "2"]);
    repo.git(&["update-index", "--fsmonitor"]);
    repo.git(&["status"]);
    assert!(has_extension(&repo, "FSMN"));
    check(&repo, "the state of a file system monitor");
    both(&repo, &["read-cache", "--print-and-refresh=file1", "1"], &[]);
}

/// Enough entries for several threads.
#[test]
fn threads() {
    let Some(repo) = Repo::new("threads", "sha1") else { return };
    repo.write("file", "x\n");
    let oid = repo.text(&["hash-object", "-w", "file"]);
    let entries = (0..45000).fold(String::new(), |mut out, i| {
        let _ = writeln!(out, "100644 {oid} 0\tdir{:02}/sub{:02}/file{i}", i % 71, i % 13);
        out
    });
    repo.git(&["config", "index.threads", "4"]);
    repo.git_with(&["update-index", "--index-info"], &[], entries.as_bytes());
    for version in ["2", "4"] {
        repo.git(&["update-index", "--force-write-index", "--index-version", version]);
        assert!(has_extension(&repo, "IEOT") && has_extension(&repo, "EOIE"));
        check(&repo, version);
        for threads in ["1", "3", "true"] {
            repo.git(&["config", "index.threads", threads]);
            both(&repo, &["write-cache"], &[]);
        }
        repo.git(&["config", "index.threads", "4"]);
    }
    let sorted = |args: &[&str]| {
        let [ours, theirs] = [ours().as_str(), THEIRS].map(|tool| {
            let out = repo.run(tool, args, &[], b"");
            assert!(out.status.success(), "{}", text(&out.stderr));
            let out = text(&out.stdout);
            let mut lines: Vec<&str> = out.lines().collect();
            lines.sort_unstable();
            lines.join("\n")
        });
        assert!(ours == theirs, "{args:?}");
        ours
    };
    assert!(sorted(&["lazy-init-name-hash", "-d", "-s"]) == sorted(&["lazy-init-name-hash", "-d", "-m"]));
}

/// Files that were changed, removed or touched since they were added.
#[test]
fn refresh() {
    let Some(repo) = Repo::new("refresh", "sha1") else { return };
    populate(&repo);
    repo.git(&["commit", "-qm", "first"]);
    let probe = |name: &str| both(&repo, &["read-cache", &format!("--print-and-refresh={name}"), "1"], &[]);
    let restore_file = |name: &str| repo.git(&["checkout", "--", name]);
    assert!(probe("file").contains("file is up to date"));
    restore_file("file");
    // Same contents, other times.
    let content = std::fs::read(repo.dir.join("a/file")).unwrap();
    repo.write("a/file", &content);
    assert!(probe("a/file").contains("up to date"));
    restore_file("a/file");
    // Racy: same size, changed right after the index was written.
    for _ in 0..3 {
        let mut content = std::fs::read(repo.dir.join("a/file1")).unwrap();
        repo.git(&["add", "a/file1"]);
        content[0] ^= 1;
        repo.write("a/file1", &content);
        both(&repo, &["write-cache"], &[]);
        assert!(!repo.git(&["diff-files", "--name-only"]).is_empty());
    }
    assert!(probe("nothing").contains("not in index"));
}

/// A NUL within a name is refused in each version of the format. Upstream takes the name up to the NUL in some
/// places and all of it in others.
#[test]
fn nul_in_name() {
    for version in ["2", "4"] {
        let Some(repo) = Repo::new("nul", "sha1") else { return };
        populate(&repo);
        repo.git(&["update-index", "--index-version", version]);
        let files = index_files(&repo);
        let (path, (data, _)) = files.first_key_value().unwrap();
        let at = data.windows(4).position(|w| w == b"file").unwrap();
        let mut data = data.clone();
        data[at + 2] = 0;
        std::fs::write(path, data).unwrap();
        let out = repo.run(&ours(), &["read-cache"], &[], b"");
        assert_eq!(out.status.code(), Some(128), "version {version}");
        assert!(
            text(&out.stderr).starts_with("fatal: malformed name field in the index, near path '"),
            "{}",
            text(&out.stderr)
        );
        assert!(out.stdout.is_empty());
    }
}

/// Damages index files in many places. Neither side may accept what the other
/// one rejects, except where upstream reads beyond the end of the file.
#[test]
fn corruption() {
    let Some(repo) = Repo::new("corrupt", "sha1") else { return };
    populate(&repo);
    repo.git(&["commit", "-qm", "first"]);
    let good = index_files(&repo);
    let (path, (data, _)) = good.first_key_value().unwrap();
    let nr = u32::from_be_bytes(data[8..12].try_into().unwrap());
    let with = |edit: &dyn Fn(&mut Vec<u8>), env: &[(&str, &str)]| {
        let mut data = data.clone();
        edit(&mut data);
        std::fs::write(path, data).unwrap();
        both(&repo, &["read-cache"], env)
    };
    for len in [0, 1, 11, 12, 20, 31] {
        with(&|d| d.truncate(len), &[]);
    }
    // Upstream reads entries from beyond the end, which are zeros.
    std::fs::write(path, &data[..32]).unwrap();
    assert_eq!(text(&repo.run(&ours(), &["read-cache"], &[], b"").stderr), "fatal: index file corrupt\n");
    with(&|d| d[0] = b'X', &[]);
    for version in [0, 1, 5, 255] {
        let out = with(&|d| d[7] = version, &[]);
        assert!(!out.starts_with("Some(0)"), "{version}: {out}");
    }
    // Extended flags in version 2, and unknown ones in version 3.
    with(&|d| d[12 + 60] |= 0x40, &[]);
    with(
        &|d| {
            d[7] = 3;
            d[12 + 60] |= 0x40;
            d[12 + 62] = 0x90;
        },
        &[],
    );
    // Unknown extensions: optional ones are ignored.
    let tree = data.windows(4).position(|w| w == b"TREE").unwrap();
    for name in [b"ABCD", b"abcd", b"TREX", b"tree", b"AB\0D", b"ab\0d"] {
        with(&|d| d[tree..tree + 4].copy_from_slice(name), &[]);
    }
    with(&|d| d[tree + 8] = b'x', &[]);
    with(&|d| d[tree + 10] = b'x', &[]);
    // Entries out of order are only looked for on request.
    let env: &[(&str, &str)] = &[("GIT_FORCE_VERIFY_INDEX_CHECKSUM", "1")];
    with(&|d| d[12 + 62] = b'z', env);
    with(&|d| d[12 + 62] = b'z', &[]);
    with(&|d| d[11] = (nr - 1) as u8, &[]);
    std::fs::write(path, data).unwrap();
}
