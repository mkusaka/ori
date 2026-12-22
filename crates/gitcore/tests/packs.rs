//! Reads packs made by upstream git, and compares what is found with what
//! upstream finds. The reading is done by worker processes, since a process has
//! one repository and corruption may be fatal.

mod common;

use common::{Repo, Rng, job, open, overwrite, worker_output};
use gitcore::hash::ObjectId;
use gitcore::hex::get_oid_hex;
use gitcore::object::ObjectType;
use gitcore::odb::{
    ForEachObjectOptions, FsckOptions, OBJECT_INFO_LOOKUP_REPLACE, ODB_FOR_EACH_OBJECT_PACK_ORDER, ODB_FSCK_FULL,
    ObjectInfo, Odb, WANT_CONTENT, WANT_DELTA_BASE, WANT_DISK_SIZE, WANT_SIZE, WANT_TYPE, enable_obj_read_lock,
};
use std::io::Read as _;
use std::path::Path;

/// The object database for the threads that read objects.
struct Shared(&'static Odb);
// SAFETY: with `enable_obj_read_lock()`, reading an object uses the database only
// while the global lock is held.
unsafe impl Sync for Shared {}

impl Shared {
    fn odb(&self) -> &'static Odb {
        self.0
    }
}

/// Not a test of its own: does what the `PACKS_TEST_JOB` says, with object names
/// on the standard input.
#[test]
fn worker() {
    let Some(job) = job() else { return };
    let repo = open();
    let odb = repo.objects();
    let algo = repo.hash_algo();
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let oids: Vec<ObjectId> = input.lines().map(|l| get_oid_hex(l.as_bytes(), algo).unwrap()).collect();
    println!();
    match job.as_str() {
        // As cat-file --batch-check
        "info" => {
            for oid in &oids {
                let mut oi = ObjectInfo::new(WANT_TYPE | WANT_SIZE | WANT_DISK_SIZE | WANT_DELTA_BASE);
                if odb.read_object_info(oid, Some(&mut oi), OBJECT_INFO_LOOKUP_REPLACE).is_err() {
                    println!("> {oid} missing");
                    continue;
                }
                let base = oi.delta_base_oid.unwrap_or_else(|| algo.null_oid());
                println!("> {oid} {} {} {} {base}", oi.type_.name(), oi.size, oi.disk_size);
            }
        }
        // Checks the contents
        "content" | "content-threads" => {
            let check = |oid: &ObjectId, ty: ObjectType, data: &[u8]| {
                assert_eq!(gitcore::object_file::hash_object_file(algo, data, ty), *oid);
            };
            if job == "content" {
                // Backwards, so that delta bases are cached late
                for oid in oids.iter().chain(oids.iter().rev()) {
                    let (ty, data) = odb.read_object(oid).unwrap();
                    check(oid, ty, &data);
                }
                for oid in &oids {
                    let mut stream = odb.stream_object(oid, None).unwrap();
                    let mut data = vec![0; stream.size];
                    let (mut len, mut n) = (0, 1);
                    while n > 0 && len < data.len() {
                        let end = data.len().min(len + 10_007);
                        n = stream.read(&mut data[len..end]);
                        len += n as usize;
                    }
                    assert_eq!(stream.read(&mut [0; 1]), 0);
                    check(oid, stream.type_, &data);
                }
            } else {
                enable_obj_read_lock();
                let shared = Shared(odb);
                std::thread::scope(|s| {
                    for t in 0..4 {
                        let (oids, check, shared) = (&oids, &check, &shared);
                        s.spawn(move || {
                            for i in 0..oids.len() {
                                let oid = &oids[(i * 7 + t * 31) % oids.len()];
                                let (ty, data) = shared.odb().read_object(oid).unwrap();
                                check(oid, ty, &data);
                            }
                        });
                    }
                });
            }
            println!("> ok");
        }
        "abbrev" => {
            for oid in &oids {
                let len = odb.find_abbrev_len(oid, Some(4)).unwrap();
                println!("> {}", &oid.to_string()[..len as usize]);
            }
        }
        "all" | "all-content" | "pack-order" => {
            let want = if job == "all-content" { WANT_TYPE | WANT_CONTENT } else { WANT_TYPE };
            let flags = if job == "pack-order" { ODB_FOR_EACH_OBJECT_PACK_ORDER } else { 0 };
            let opts = ForEachObjectOptions { flags, ..Default::default() };
            let ret = odb.for_each_object(Some(&ObjectInfo::new(want)), &opts, &mut |oid, oi| {
                println!("> {oid} {}", oi.unwrap().type_.name());
                0
            });
            println!("> {ret}");
        }
        "prefix" => {
            for oid in &oids {
                let opts = ForEachObjectOptions { prefix: Some(oid), prefix_hex_len: 2, ..Default::default() };
                odb.for_each_object(None, &opts, &mut |found, _| {
                    println!("> {found}");
                    0
                });
            }
        }
        "count" => println!("> {}", odb.count_objects(0).unwrap()),
        "fsck" => {
            let mut nr = 0;
            let mut cb = |_: &ObjectId, _: ObjectType, _: usize, _: Option<Vec<u8>>| {
                nr += 1;
                0
            };
            let ret = odb.fsck(&mut FsckOptions { flags: ODB_FSCK_FULL, object_cb: &mut cb });
            println!("> {ret}\n> {nr}");
        }
        _ => panic!("unknown job {job}"),
    }
}

/// What a job prints; it must succeed.
fn ori(repo: &Repo, job: &str, input: &[u8]) -> String {
    let out = repo.worker("worker", job, input);
    assert!(out.status.success(), "{job}: {}", String::from_utf8_lossy(&out.stderr));
    worker_output(&out)
}

fn sorted(text: &str) -> Vec<&str> {
    let mut lines: Vec<_> = text.lines().collect();
    lines.sort_unstable();
    lines
}

const CHECK: &str = "--batch-check=%(objectname) %(objecttype) %(objectsize) %(objectsize:disk) %(deltabase)";

/// Compares everything that can be read.
fn compare(repo: &Repo) {
    let oids = repo.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"]);
    let list = oids.as_bytes();
    let theirs = String::from_utf8(repo.git_in(&["cat-file", CHECK], list)).unwrap();
    assert!(ori(repo, "info", list) == theirs);
    assert_eq!(ori(repo, "content", list), "ok\n");

    let mut args = vec!["rev-parse", "--short=4"];
    let few: Vec<&str> = oids.lines().take(400).collect();
    args.extend(&few);
    let mut short = String::new();
    for oid in &few {
        args.truncate(2);
        args.push(oid);
        if short.len() < 200 {
            short += &repo.git(&args);
        }
    }
    let ours = ori(repo, "abbrev", (few.join("\n") + "\n").as_bytes());
    assert!(ours.starts_with(&short), "{ours} {short}");

    let theirs = repo.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname) %(objecttype)"]);
    let all = ori(repo, "all", b"");
    let mut ours = sorted(all.strip_suffix("0\n").unwrap());
    ours.dedup();
    assert!(ours == theirs.lines().collect::<Vec<_>>());

    let prefixed = ori(repo, "prefix", few[0].as_bytes());
    let mut ours = sorted(&prefixed);
    ours.dedup();
    assert_eq!(ours, oids.lines().filter(|o| o[..2] == few[0][..2]).collect::<Vec<_>>());

    let count = ori(repo, "count", b"").trim_end().parse::<usize>().unwrap();
    assert!(count >= oids.lines().count());
    let fsck = ori(repo, "fsck", b"");
    assert!(fsck.starts_with("0\n"), "{fsck}");
}

fn formats(test: impl Fn(&Repo)) {
    for format in ["sha1", "sha256"] {
        let Some(repo) = Repo::new(format) else { return };
        repo.import("main", 1, 90);
        test(&repo);
    }
}

#[test]
fn offset_deltas() {
    formats(|repo| {
        repo.git(&["repack", "-adfq", "--depth=50", "--window=20"]);
        compare(repo);
        let theirs =
            repo.git(&["cat-file", "--batch-all-objects", "--unordered", "--batch-check=%(objectname) %(objecttype)"]);
        assert!(ori(repo, "pack-order", b"") == theirs + "0\n");
        let list = repo.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"]);
        assert_eq!(ori(repo, "content-threads", list.as_bytes()), "ok\n");
        // With little memory
        for (name, value) in
            [("core.packedGitWindowSize", "1"), ("core.packedGitLimit", "1"), ("core.deltaBaseCacheLimit", "20000")]
        {
            repo.git(&["config", name, value]);
        }
        compare(repo);
        assert_eq!(ori(repo, "content-threads", list.as_bytes()), "ok\n");
        // Big files are streamed.
        repo.git(&["config", "core.bigFileThreshold", "10000"]);
        compare(repo);
    });
}

#[test]
fn name_deltas_and_old_index() {
    formats(|repo| {
        let config = ["-c", "repack.useDeltaBaseOffset=false", "-c", "pack.indexVersion=1"];
        repo.git(&[&config[..], &["repack", "-adfq"]].concat());
        compare(repo);
        assert!(repo.packs("rev").is_empty() || std::fs::read(&repo.packs("idx")[0]).unwrap()[..4] != *b"\xfftOc");
    });
}

fn index_pack(repo: &Repo, version: &str) {
    let pack = repo.packs("pack").pop().unwrap();
    std::fs::remove_file(pack.with_extension("idx")).unwrap();
    let _ = std::fs::remove_file(pack.with_extension("rev"));
    repo.git(&["index-pack", &format!("--index-version={version}"), "--rev-index", pack.to_str().unwrap()]);
}

#[test]
fn large_offsets() {
    formats(|repo| {
        repo.git(&["repack", "-adfq"]);
        index_pack(repo, "2,0x4000");
        compare(repo);
        for ext in ["rev", "idx"] {
            // Without a reverse index, it is computed.
            if ext == "rev" {
                std::fs::remove_file(&repo.packs("rev")[0]).unwrap();
            }
            compare(repo);
        }
    });
}

#[test]
fn several_packs() {
    formats(|repo| {
        repo.git(&["repack", "-adq"]);
        for (branch, seed) in [("a", 2), ("b", 3), ("c", 4)] {
            repo.import(branch, seed, 20);
        }
        std::fs::write(repo.dir.join("loose"), "loose").unwrap();
        repo.git(&["hash-object", "-w", "loose"]);
        assert_eq!(repo.packs("pack").len(), 4);
        compare(repo);

        // Some packs are covered by a multi-pack index, others are not.
        repo.git(&["multi-pack-index", "write"]);
        compare(repo);
        repo.import("d", 5, 10);
        compare(repo);
        repo.git(&["multi-pack-index", "write"]);
        compare(repo);
    });
}

#[test]
fn incremental_multi_pack_index() {
    formats(|repo| {
        repo.git(&["repack", "-adq"]);
        for (branch, seed) in [("a", 2), ("b", 3), ("c", 4)] {
            repo.git(&["multi-pack-index", "write", "--incremental", "--bitmap"]);
            repo.import(branch, seed, 20);
        }
        let chain = repo.pack_dir().join("multi-pack-index.d/multi-pack-index-chain");
        assert_eq!(std::fs::read_to_string(chain).unwrap().lines().count(), 3);
        compare(repo);
    });
}

#[test]
fn cruft_pack() {
    formats(|repo| {
        repo.import("gone", 2, 20);
        repo.git(&["repack", "-adq"]);
        repo.git(&["update-ref", "-d", "refs/heads/gone"]);
        repo.git(&["repack", "--cruft", "-dq"]);
        assert_eq!(repo.packs("mtimes").len(), 1);
        compare(repo);
        repo.git(&["pack-refs", "--all"]);
    });
}

fn upstream_info(repo: &Repo, list: &[u8]) -> (String, String) {
    let out = repo.try_git(&["cat-file", CHECK], list);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    (String::from_utf8_lossy(&out.stdout).into_owned(), err)
}

/// The messages in a form that does not depend on the path that is used for the
/// repository.
fn messages(repo: &Repo, err: &str) -> String {
    let dir = std::fs::canonicalize(&repo.dir).unwrap();
    err.replace(&format!("{}/", dir.display()), "")
}

fn compare_damage(repo: &Repo, path: &Path, good: &[u8], damage: &dyn Fn(&mut Vec<u8>), list: &[u8], what: &str) {
    let mut data = good.to_vec();
    damage(&mut data);
    overwrite(path, &data);
    let (theirs, their_err) = upstream_info(repo, list);
    let out = repo.worker("worker", "info", list);
    let ours_err = String::from_utf8_lossy(&out.stderr);
    // Upstream reads whatever follows the table of offsets, or crashes.
    if ours_err.contains("offset beyond end of pack index") {
        return;
    }
    assert_eq!(messages(repo, &ours_err), messages(repo, &their_err), "{what}");
    let ours = worker_output(&out);
    // Upstream may die before it has written what it has buffered.
    if out.status.success() {
        assert!(ours == theirs, "{what}");
    } else {
        assert!(their_err.contains("fatal: "), "{what}");
    }

    // The errors of verify_pack()
    let theirs = repo.try_git(&["fsck", "--full", "--no-dangling", "--no-progress"], b"");
    let ours = repo.worker("worker", "fsck", b"");
    let ours_err = messages(repo, &String::from_utf8_lossy(&ours.stderr));
    for line in messages(repo, &String::from_utf8_lossy(&theirs.stderr)).lines() {
        if ["pack", "index", "rev-index", "delta", "inflate", "bad object"].iter().any(|w| line.contains(w)) {
            assert!(ours_err.contains(line), "{what}: '{line}' not in\n{ours_err}");
        }
    }
}

#[test]
fn damaged_packs() {
    let Some(repo) = Repo::new("sha1") else { return };
    repo.import("main", 1, 30);
    repo.git(&["repack", "-adfq"]);
    let list = repo.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"]);
    let mut rng = Rng(7);
    for ext in ["pack", "idx", "rev"] {
        let path = &repo.packs(ext)[0];
        let good = std::fs::read(path).unwrap();
        let mut at: Vec<usize> = vec![0, 5, 8, 11, good.len() - 1, good.len() - 21];
        at.extend((0..10).map(|_| rng.next() as usize % good.len()));
        for at in at {
            compare_damage(&repo, path, &good, &|data| data[at] ^= 0x41, list.as_bytes(), &format!("{ext} byte {at}"));
        }
        for len in [0, 10, good.len() / 2, good.len() - 1] {
            let what = format!("{ext} cut at {len}");
            compare_damage(&repo, path, &good, &|data| data.truncate(len), list.as_bytes(), &what);
        }
        overwrite(path, &good);
    }
    compare(&repo);
}
