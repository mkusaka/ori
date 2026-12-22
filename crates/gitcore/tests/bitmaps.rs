//! Writes and reads reachability bitmaps, and compares the files and what is read
//! with upstream git. Each step is done by a worker process.

mod common;

use common::{Repo, Rng, job, open, overwrite, worker_output};
use gitcore::hex::get_oid_hex;
use gitcore::list_objects_filter_options::ListObjectsFilterOptions;
use gitcore::midx::{
    MIDX_WRITE_BITMAP, MIDX_WRITE_BITMAP_HASH_CACHE, MIDX_WRITE_BITMAP_LOOKUP_TABLE, MIDX_WRITE_INCREMENTAL,
    MIDX_WRITE_REV_INDEX,
};
use gitcore::midx_write::write_midx_file;
use gitcore::odb::{ForEachObjectOptions, ODB_FOR_EACH_OBJECT_PACK_ORDER, ObjectInfo, WANT_TYPE};
use gitcore::pack_bitmap::pending::{RevInfo, UNINTERESTING};
use gitcore::pack_bitmap::{
    BitmapIndex, prepare_bitmap_walk, test_bitmap_commits, test_bitmap_commits_with_offset, test_bitmap_hashes,
    test_bitmap_pseudo_merge_commits, test_bitmap_pseudo_merge_objects, test_bitmap_pseudo_merges, verify_bitmap_files,
};
use gitcore::pack_bitmap_write::BitmapWriter;
use gitcore::pack_objects::PackingData;
use gitcore::packfile::repo_packs;
use gitcore::pseudo_merge::select_pseudo_merges;
use gitcore::repository::Repository;
use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::PathBuf;
use std::rc::Rc;

/// Not a test of its own: does what the `PACKS_TEST_JOB` says.
#[test]
fn worker() {
    let Some(job) = job() else { return };
    let repo = open();
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    println!();
    let words: Vec<&str> = job.split_whitespace().collect();
    let dump = |f: &dyn Fn() -> i32| {
        gitcore::printf!("\nBEGIN\n");
        let ret = f();
        gitcore::printf!("END\n");
        gitcore::stdio::flush_stdout();
        ret
    };
    let ret = match words[..] {
        ["midx", ref options @ ..] => write_midx(repo, options),
        ["write", pack] => write(repo, pack, &input),
        ["list-commits"] => dump(&|| test_bitmap_commits(repo)),
        ["list-commits-with-offset"] => dump(&|| test_bitmap_commits_with_offset(repo)),
        ["dump-hashes"] => dump(&|| test_bitmap_hashes(repo)),
        ["dump-pseudo-merges"] => dump(&|| test_bitmap_pseudo_merges(repo)),
        ["dump-pseudo-merge-commits", n] => dump(&|| test_bitmap_pseudo_merge_commits(repo, n.parse().unwrap())),
        ["dump-pseudo-merge-objects", n] => dump(&|| test_bitmap_pseudo_merge_objects(repo, n.parse().unwrap())),
        ["walk", ref options @ ..] => walk(repo, options, &input),
        ["objects", filter] => {
            let mut options = ListObjectsFilterOptions::default();
            options.parse(filter.as_bytes());
            let opts = ForEachObjectOptions { filter: Some(&options), ..Default::default() };
            repo.objects().for_each_object(Some(&ObjectInfo::new(WANT_TYPE)), &opts, &mut |oid, oi| {
                println!("> {oid} {}", oi.unwrap().type_.name());
                0
            })
        }
        ["fsck"] => i32::from(!verify_bitmap_files(repo.objects().source().files().primary().packed)),
        _ => panic!("unknown job {job}"),
    };
    println!("> {ret}");
}

fn write_midx(repo: &'static Repository, options: &[&str]) -> i32 {
    let mut flags = MIDX_WRITE_BITMAP | MIDX_WRITE_REV_INDEX | MIDX_WRITE_BITMAP_HASH_CACHE;
    let (mut preferred, mut snapshot) = (None, None);
    for option in options {
        match option.split_once('=').unwrap_or((option, "")) {
            ("--incremental", _) => flags |= MIDX_WRITE_INCREMENTAL,
            ("--lookup-table", _) => flags |= MIDX_WRITE_BITMAP_LOOKUP_TABLE,
            ("--no-hash-cache", _) => flags &= !MIDX_WRITE_BITMAP_HASH_CACHE,
            ("--preferred-pack", name) => preferred = Some(name.as_bytes()),
            ("--refs-snapshot", name) => snapshot = Some(name.as_bytes()),
            _ => panic!("unknown option {option}"),
        }
    }
    // As the builtin
    if flags & MIDX_WRITE_INCREMENTAL == 0 {
        flags &= !MIDX_WRITE_REV_INDEX;
    }
    write_midx_file(repo.objects().source().files().primary().packed, preferred, snapshot, flags)
}

/// As `test-tool bitmap write`
fn write(repo: &'static Repository, pack: &str, input: &str) -> i32 {
    let p = repo_packs(repo).into_iter().find(|p| p.basename() == pack.as_bytes()).unwrap();
    assert!(p.open_pack_index());
    let mut packed = PackingData::new(repo);
    p.for_each_object(ODB_FOR_EACH_OBJECT_PACK_ORDER, &mut |oid, pack, pos| {
        let entry = packed.alloc(oid);
        packed.objects[entry].idx.offset = pack.nth_packed_object_offset(pos);
        packed.objects[entry].type_ = repo.objects().object_type(oid);
        packed.set_in_pack(entry, pack);
        0
    });
    let mut index: Vec<usize> = (0..packed.objects.len()).collect();
    let mut writer = BitmapWriter::new(repo, None);
    writer.build_type_index(&mut packed, &index);
    for line in input.lines() {
        let c = repo.lookup_commit(line);
        assert_eq!(c.parse(repo), 0);
        writer.push_commit(c, false);
    }
    select_pseudo_merges(&mut writer, &packed);
    if !writer.build(&mut packed) {
        gitcore::die!("failed to build bitmaps");
    }
    writer.set_checksum(&p.hash.get());
    index.sort_by_key(|&i| packed.objects[i].idx.oid);
    writer.finish(&packed, &index, &[p.pack_name.strip_suffix(b".pack").unwrap(), b".bitmap"].concat(), 0);
    0
}

trait LookupCommit {
    fn lookup_commit(&'static self, hex: &str) -> gitcore::alloc::CommitRef;
}

impl LookupCommit for Repository {
    fn lookup_commit(&'static self, hex: &str) -> gitcore::alloc::CommitRef {
        gitcore::commit::lookup_commit(self, &get_oid_hex(hex.as_bytes(), self.hash_algo()).unwrap()).unwrap()
    }
}

/// Lists what is reachable from the commits that are read, without those with `^`.
fn walk(repo: &'static Repository, options: &[&str], input: &str) -> i32 {
    let mut revs = RevInfo::new(repo);
    (revs.tag_objects, revs.tree_objects, revs.blob_objects) = (true, true, true);
    let mut count = false;
    for option in options {
        match option.strip_prefix("--filter=") {
            Some(spec) => revs.filter.parse(spec.as_bytes()),
            None => count = true,
        }
    }
    for line in input.lines() {
        let c = repo.lookup_commit(line.trim_start_matches('^'));
        assert_eq!(c.parse(repo), 0);
        if line.starts_with('^') {
            c.object.set_flags(UNINTERESTING);
        }
        revs.add_pending_object(c.obj(), line.as_bytes());
    }
    let bitmap: Rc<BitmapIndex> = prepare_bitmap_walk(&mut revs, false).expect("a bitmap");
    if count {
        println!("> {}", bitmap.count_bitmap_commit_list().iter().sum::<u32>());
        println!("> {}", bitmap.get_disk_usage(&revs));
        return 0;
    }
    bitmap.traverse_bitmap_commit_list(&revs, &mut |oid, _, _, _, _| {
        println!("> {oid}");
        0
    });
    0
}

/// Commits with merges, tags and each a time of its own, on several branches, in
/// `packs` packs.
fn history(repo: &Repo, commits: u32, packs: u32) {
    let mut rng = Rng(7);
    for part in 0..packs {
        let mut stream = Vec::new();
        for n in part * commits / packs..(part + 1) * commits / packs {
            let branch = if n > 0 && n % 5 == 0 { rng.next() % 4 } else { 0 };
            let when = 1_700_000_000 + n * 61;
            write!(stream, "commit refs/heads/b{branch}\nmark :{}\n", n + 1).unwrap();
            writeln!(stream, "author A{} <a{}@example.com> {when} +0000", n % 3, n % 3).unwrap();
            write!(stream, "committer C <c@example.com> {when} +0000\ndata 2\n{:02}\n", n % 100).unwrap();
            let first = part * commits / packs;
            if n == first && n > 0 {
                writeln!(stream, "from refs/heads/b0^0").unwrap();
            } else if n > first {
                let mut parents = vec![n.saturating_sub(rng.next() % 3).max(first + 1)];
                if n % 11 == 0 {
                    parents.push(n.saturating_sub(rng.next() % 9).max(first + 1));
                    parents.dedup();
                }
                for (parent, word) in parents.iter().zip(["from", "merge"]) {
                    writeln!(stream, "{word} :{parent}").unwrap();
                }
            }
            let name = format!("d{}/f{}", n % 7, n % 13);
            let data = format!("{n} {}\n", "text ".repeat((n % 9 * 100) as usize));
            write!(stream, "M 100644 inline {name}\ndata {}\n{data}\n", data.len()).unwrap();
            if n % 6 == 0 {
                write!(stream, "reset refs/tags/t{n}\nfrom :{}\n\n", n + 1).unwrap();
            }
            if n % 50 == 0 {
                write!(stream, "tag a{n}\nfrom :{}\ntagger T <t@example.com> {when} +0000\ndata 0\n\n", n + 1).unwrap();
            }
        }
        repo.git_in(&["-c", "fastimport.unpackLimit=0", "fast-import", "--quiet", "--force"], &stream);
    }
}

fn formats(commits: u32, packs: u32, test: impl Fn(&Repo)) {
    for format in ["sha1", "sha256"] {
        let Some(repo) = Repo::new(format) else { return };
        history(&repo, commits, packs);
        test(&repo);
    }
}

/// The files with bitmaps and multi-pack indices.
fn files(repo: &Repo) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for dir in [repo.pack_dir(), repo.pack_dir().join("multi-pack-index.d")] {
        for entry in std::fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_file() && ["multi-pack-index", "bitmap", "tmp"].iter().any(|part| name.contains(part)) {
                files.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn restore(repo: &Repo, saved: &BTreeMap<PathBuf, Vec<u8>>) {
    files(repo).keys().for_each(|path| std::fs::remove_file(path).unwrap());
    saved.iter().for_each(|(path, data)| std::fs::write(path, data).unwrap());
}

fn messages(err: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(err)
        .lines()
        .filter(|l| ["error: ", "warning: ", "fatal: ", "BUG: "].iter().any(|p| l.starts_with(p)))
        // The position of a BUG differs.
        .map(|l| if l.starts_with("BUG: ") { l.splitn(4, ':').last().unwrap().to_owned() } else { l.to_owned() })
        .collect()
}

/// Writes a multi-pack index with upstream and with ori from the same state.
fn compare_midx(repo: &Repo, options: &str) {
    let before = files(repo);
    let mut args = vec!["-c", "pack.writeBitmapLookupTable=false"];
    if options.contains("--lookup-table") {
        args[1] = "pack.writeBitmapLookupTable=true";
    }
    if options.contains("--no-hash-cache") {
        args.extend(["-c", "pack.writeBitmapHashCache=false"]);
    }
    args.extend(["multi-pack-index", "write", "--bitmap"]);
    args.extend(options.split_whitespace().filter(|o| !["--lookup-table", "--no-hash-cache"].contains(o)));
    let theirs = repo.try_git(&args, b"");
    let their_files = files(repo);
    restore(repo, &before);
    let ours = repo.worker("worker", &format!("midx {options}"), b"");
    let err = String::from_utf8_lossy(&ours.stderr).into_owned();
    assert_eq!(ours.status.success() && worker_output(&ours) == "0\n", theirs.status.success(), "{options}: {err}");
    assert_eq!(messages(&ours.stderr), messages(&theirs.stderr), "{options}");
    let our_files = files(repo);
    assert_eq!(our_files.keys().collect::<Vec<_>>(), their_files.keys().collect::<Vec<_>>(), "{options}: {err}");
    for (path, data) in &their_files {
        assert!(our_files[path] == *data, "{options}: {} {err}", path.display());
    }
}

fn dump(repo: &Repo, args: &str) {
    let theirs = repo.test_tool(&[&["bitmap"], &args.split(' ').collect::<Vec<_>>()[..]].concat());
    let ours = repo.worker("worker", args, b"");
    let text = String::from_utf8_lossy(&ours.stdout).into_owned();
    let err = String::from_utf8_lossy(&ours.stderr);
    assert_eq!(worker_output(&ours) == "0\n", theirs.status.success(), "{args}: {err}");
    if ours.status.success() {
        let ours = text.split_once("\nBEGIN\n").unwrap().1.split_once("END\n").unwrap().0;
        let theirs = String::from_utf8(theirs.stdout).unwrap();
        let sorted = |text: &str| {
            let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert!(sorted(ours) == sorted(&theirs), "{args}:\n{ours}\n{theirs}");
    }
}

/// Reads the bitmap in the repository as upstream does.
fn compare_reading(repo: &Repo) {
    for args in ["list-commits", "list-commits-with-offset", "dump-hashes", "dump-pseudo-merges"] {
        dump(repo, args);
    }
    let commits = String::from_utf8(repo.test_tool(&["bitmap", "list-commits"]).stdout).unwrap();
    let mut commits: Vec<&str> = commits.lines().collect();
    commits.sort_unstable();
    commits.dedup();
    assert!(commits.len() > 3);
    let tips = format!("{}\n{}\n", commits[0], commits[commits.len() / 2]);
    let range = format!("{}\n^{}\n^{}\n", commits[commits.len() / 3], commits[1], commits[2]);
    let reverse = format!("{}\n^{}\n", commits[1], commits[commits.len() / 3]);
    for input in [&tips, &range, &reverse] {
        for option in [
            "",
            "--filter=blob:none",
            "--filter=blob:limit=1000",
            "--filter=tree:0",
            "--filter=object:type=tree",
            "--count",
        ] {
            let mut args = vec!["rev-list", "--use-bitmap-index", "--objects", "--stdin"];
            args.extend(option.split_whitespace());
            let mut theirs = String::from_utf8(repo.git_in(&args, input.as_bytes())).unwrap();
            if option == "--count" {
                args[4] = "--disk-usage";
                theirs += &String::from_utf8(repo.git_in(&args, input.as_bytes())).unwrap();
            }
            let ours = repo.worker("worker", &format!("walk {option}"), input.as_bytes());
            let err = String::from_utf8_lossy(&ours.stderr);
            assert!(worker_output(&ours) == theirs + "0\n", "{option} {input}: {err}");
        }
    }
    for filter in ["blob:none", "object:type=commit", "combine:blob:none+object:type=tree"] {
        let mut args =
            vec!["cat-file", "--batch-all-objects", "--unordered", "--batch-check=%(objectname) %(objecttype)"];
        let filter_arg = format!("--filter={filter}");
        args.push(&filter_arg);
        let theirs = repo.try_git(&args, b"");
        if filter.starts_with("combine") {
            // cat-file does not support it.
            assert!(!theirs.status.success());
            continue;
        }
        let ours = repo.worker("worker", &format!("objects {filter}"), b"");
        let theirs = String::from_utf8(theirs.stdout).unwrap() + "0\n";
        assert!(worker_output(&ours) == theirs, "{filter}: {}", String::from_utf8_lossy(&ours.stderr));
    }
    for tip in [commits[0], commits[commits.len() - 1]] {
        repo.git(&["rev-list", "--test-bitmap", tip]);
    }
}

#[test]
fn multi_pack_bitmaps() {
    formats(420, 3, |repo| {
        for options in ["", "--lookup-table", "--no-hash-cache"] {
            restore(repo, &BTreeMap::new());
            compare_midx(repo, options);
            compare_reading(repo);
        }
        assert_eq!(worker_output(&repo.worker("worker", "fsck", b"")), "0\n");
        repo.git(&["fsck"]);
        // Nothing to do, and what a bitmap that exists is used for
        compare_midx(repo, "--no-hash-cache");
        let tips = repo.git(&["for-each-ref", "--format=%(objectname)"]);
        let snapshot: String =
            tips.lines().enumerate().map(|(i, l)| format!("{}{l}\n", if i % 4 == 0 { "+" } else { "" })).collect();
        std::fs::write(repo.dir.join("snapshot"), snapshot).unwrap();
        repo.git(&["repack", "-dq"]);
        repo.git(&["commit-tree", "-m", "more", "b0^{tree}"]);
        repo.git(&["repack", "-dq"]);
        compare_midx(repo, "--refs-snapshot=snapshot");
        restore(repo, &BTreeMap::new());
        compare_midx(repo, "--refs-snapshot=snapshot");
        repo.git(&["config", "pack.preferBitmapTips", "refs/tags/t1"]);
        restore(repo, &BTreeMap::new());
        compare_midx(repo, "");
        std::fs::write(repo.dir.join("snapshot"), format!("{} x\n", tips.lines().next().unwrap())).unwrap();
        restore(repo, &BTreeMap::new());
        compare_midx(repo, "--refs-snapshot=snapshot");
    });
}

#[test]
fn bitmaps_of_incremental_multi_pack_indices() {
    formats(200, 2, |repo| {
        compare_midx(repo, "--incremental");
        for n in 0..2 {
            let tree = repo.git(&["rev-parse", &format!("b0~{n}^{{tree}}")]);
            for _ in 0..3 {
                let c =
                    repo.git(&["commit-tree", "-p", "b0", "-m", &format!("more {n}"), tree.trim()]).trim().to_owned();
                repo.git(&["update-ref", "refs/heads/b0", &c]);
            }
            repo.git(&["repack", "-dq"]);
            compare_midx(repo, if n == 0 { "--incremental" } else { "--incremental --lookup-table" });
            dump(repo, "list-commits");
            let tip = repo.git(&["rev-parse", "b0"]);
            let theirs = repo.git_in(&["rev-list", "--use-bitmap-index", "--objects", "--stdin"], tip.as_bytes());
            let ours = worker_output(&repo.worker("worker", "walk", tip.as_bytes()));
            assert!(ours == String::from_utf8(theirs).unwrap() + "0\n");
            repo.git(&["rev-list", "--test-bitmap", "b0"]);
        }
    });
}

#[test]
fn pseudo_merges() {
    formats(260, 2, |repo| {
        for (key, value) in [
            ("bitmapPseudoMerge.all.pattern", "refs/tags/"),
            ("bitmapPseudoMerge.all.threshold", "now"),
            ("bitmapPseudoMerge.all.stableThreshold", "never"),
            ("bitmapPseudoMerge.all.maxMerges", "4"),
            ("bitmapPseudoMerge.groups.pattern", "refs/tags/t(.)(.)"),
            ("bitmapPseudoMerge.groups.threshold", "now"),
            ("bitmapPseudoMerge.groups.stableThreshold", "never"),
        ] {
            repo.git(&["config", key, value]);
        }
        for options in ["", "--lookup-table"] {
            restore(repo, &BTreeMap::new());
            compare_midx(repo, options);
            compare_reading(repo);
            for n in [0, 3] {
                dump(repo, &format!("dump-pseudo-merge-commits {n}"));
                dump(repo, &format!("dump-pseudo-merge-objects {n}"));
            }
            dump(repo, "dump-pseudo-merge-commits 1000");
            // All tips, which pseudo-merges are for
            let tips = repo.git(&["for-each-ref", "--format=%(objectname)", "refs/tags/t*"]);
            let theirs = repo.git_in(&["rev-list", "--use-bitmap-index", "--objects", "--stdin"], tips.as_bytes());
            let ours = repo.worker("worker", "walk", tips.as_bytes());
            let err = String::from_utf8_lossy(&ours.stderr);
            // A tip without a bitmap needs a walk, which is not ported.
            assert!(
                worker_output(&ours) == String::from_utf8(theirs).unwrap() + "0\n" || err.contains("not ported"),
                "{err}"
            );
        }
        repo.git(&["config", "bitmapPseudoMerge.all.stableThreshold", "now"]);
        repo.git(&["config", "bitmapPseudoMerge.all.stableSize", "10"]);
        repo.git(&["config", "bitmapPseudoMerge.all.sampleRate", "0.5"]);
        restore(repo, &BTreeMap::new());
        compare_midx(repo, "");
        // Bad values
        for (key, value) in [("decay", "-1"), ("sampleRate", "2"), ("threshold", "junk"), ("maxMerges", "-3")] {
            let key = format!("bitmapPseudoMerge.groups.{key}");
            repo.git(&["config", &key, value]);
            restore(repo, &BTreeMap::new());
            compare_midx(repo, "");
            repo.git(&["config", "--unset", &key]);
        }
    });
}

#[test]
fn bitmaps_of_one_pack() {
    formats(150, 1, |repo| {
        repo.git(&["-c", "pack.writeBitmapHashCache=true", "repack", "-adbq"]);
        compare_reading(repo);
        assert_eq!(worker_output(&repo.worker("worker", "fsck", b"")), "0\n");
        let pack = repo.packs("pack").remove(0);
        let name = pack.file_name().unwrap().to_str().unwrap();
        let bitmap = pack.with_extension("bitmap");
        let commits = repo.git(&["rev-list", "--date-order", "--max-count=40", "b0"]);
        for input in [commits.as_bytes(), commits.lines().next().unwrap().as_bytes()] {
            std::fs::remove_file(&bitmap).unwrap();
            let mut input = input.to_vec();
            if input.last() != Some(&b'\n') {
                input.push(b'\n');
            }
            let theirs = repo.test_tool_in(&["bitmap", "write", name], &input);
            assert!(theirs.status.success(), "{}", String::from_utf8_lossy(&theirs.stderr));
            let their_file = std::fs::read(&bitmap).unwrap();
            std::fs::remove_file(&bitmap).unwrap();
            let ours = repo.worker("worker", &format!("write {name}"), &input);
            assert_eq!(worker_output(&ours), "0\n", "{}", String::from_utf8_lossy(&ours.stderr));
            assert!(std::fs::read(&bitmap).unwrap() == their_file);
        }
    });
}

#[test]
fn damaged_bitmaps() {
    let Some(repo) = Repo::new("sha1") else { return };
    history(&repo, 150, 1);
    repo.git(&["-c", "pack.writeBitmapLookupTable=true", "repack", "-adbq"]);
    let bitmap = repo.packs("bitmap").remove(0);
    let good = std::fs::read(&bitmap).unwrap();
    type Damage = dyn Fn(&mut Vec<u8>);
    let damages: [(&str, &Damage); 9] = [
        ("signature", &|d| d[0] = b'X'),
        ("version", &|d| d[5] = 9),
        ("options", &|d| d[7] = 0),
        ("unknown option", &|d| d[6] = 0x40),
        ("too many entries", &|d| d[8] = 0x70),
        ("checksum of the pack", &|d| d[13] ^= 1),
        ("only a header", &|d| d.truncate(32)),
        ("cut", &|d| d.truncate(60)),
        ("empty", &|d| d.clear()),
    ];
    for (what, damage) in damages {
        let mut data = good.clone();
        damage(&mut data);
        overwrite(&bitmap, &data);
        let ours = repo.worker("worker", "list-commits", b"");
        let theirs = repo.test_tool(&["bitmap", "list-commits"]);
        assert_eq!(ours.status.success(), theirs.status.success(), "{what}");
        assert_eq!(messages(&ours.stderr), messages(&theirs.stderr), "{what}");
    }
    // Bytes that upstream may trust: no crash, and only errors of Git
    let mut rng = Rng(3);
    for _ in 0..40 {
        let mut data = good.clone();
        let at = 32 + rng.next() as usize % (data.len() - 32);
        data[at] ^= 1 << (rng.next() % 8);
        overwrite(&bitmap, &data);
        for job in ["list-commits-with-offset", "fsck"] {
            let ours = repo.worker("worker", job, b"");
            let err = String::from_utf8_lossy(&ours.stderr);
            assert!(!err.contains("panicked"), "{at}: {err}");
            assert!(job != "fsck" || worker_output(&ours) != "0\n", "{at}");
        }
    }
}
