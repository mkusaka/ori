//! Reads packs made by upstream git, and compares what is found with what
//! upstream finds. The reading is done by worker processes, since a process has
//! one repository and corruption may be fatal.

mod common;

use common::{Repo, Rng, job, open, overwrite, worker_output};
use gitcore::bswap::get_be32;
use gitcore::csum_file::CSUM_HASH_IN_STREAM;
use gitcore::environment::FSYNC_COMPONENT_PACK;
use gitcore::hash::{HashCtx, ObjectId};
use gitcore::hex::get_oid_hex;
use gitcore::midx::{MIDX_WRITE_INCREMENTAL, MIDX_WRITE_NO_CHAIN, MIDX_WRITE_REV_INDEX, verify_midx_file};
use gitcore::midx_write::{
    expire_midx_packs, midx_repack, write_midx_file, write_midx_file_compact, write_midx_file_only,
};
use gitcore::object::ObjectType;
use gitcore::odb::{
    ForEachObjectOptions, FsckOptions, OBJECT_INFO_LOOKUP_REPLACE, ODB_FOR_EACH_OBJECT_PACK_ORDER, ODB_FSCK_FULL,
    ObjectInfo, Odb, WANT_CONTENT, WANT_DELTA_BASE, WANT_DISK_SIZE, WANT_SIZE, WANT_TYPE, enable_obj_read_lock,
};
use gitcore::oidtree::OidPrefix;
use gitcore::pack_objects::{pack_name_hash, pack_name_hash_v2};
use gitcore::pack_write::{
    PackIdxEntry, PackIdxOption, WRITE_IDX_STRICT, WRITE_IDX_VERIFY, WRITE_MTIMES, WRITE_REV, WRITE_REV_VERIFY,
    create_tmp_packfile, fixup_pack_header_footer, rename_tmp_packfile_idx, stage_tmp_packfiles, write_idx_file,
    write_rev_file,
};
use gitcore::packfile::{is_promisor_object, repo_packs};
use gitcore::repository::Repository;
use gitcore::string_list::StringList;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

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
    let oids: Vec<ObjectId> = input.lines().filter_map(|l| get_oid_hex(l.as_bytes(), algo)).collect();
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
                println!("> {oid} {} {} {} {base}", oi.type_.name(), oi.size, oi.disk_size as u64);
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
        "promisor" => oids.iter().for_each(|oid| println!("> {oid} {}", is_promisor_object(repo, oid))),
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
                let opts = ForEachObjectOptions { prefix: Some(OidPrefix::new(oid, 2)), ..Default::default() };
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
        "write" => write_again(repo, &std::fs::read_to_string("limit").unwrap_or_default()),
        job if job.starts_with("midx") => midx_job(repo, &job[4..], &input),
        "name-hash" => {
            for name in input.lines().map(str::as_bytes) {
                println!(
                    "> {:10} {:10} {}",
                    pack_name_hash(name),
                    pack_name_hash_v2(name),
                    String::from_utf8_lossy(name)
                );
            }
        }
        _ => panic!("unknown job {job}"),
    }
}

/// Does what git multi-pack-index does with the same arguments, and prints the
/// result.
fn midx_job(repo: &'static Repository, job: &str, input: &str) {
    let source = repo.objects().source().files().primary().packed;
    let mut flags = 0;
    let (mut preferred, mut base, mut batch_size) = (None, None, 0);
    let mut words = Vec::new();
    for word in job.split_whitespace() {
        match word.split_once('=') {
            _ if word == "--rev" => flags |= MIDX_WRITE_REV_INDEX,
            _ if word == "--incremental" => flags |= MIDX_WRITE_INCREMENTAL,
            _ if word == "--no-write-chain-file" => flags |= MIDX_WRITE_NO_CHAIN,
            Some(("--preferred-pack", name)) => preferred = Some(name.as_bytes()),
            Some(("--base", name)) => base = Some(name.as_bytes()),
            Some(("--batch-size", size)) => batch_size = size.parse().unwrap(),
            _ => words.push(word),
        }
    }
    let ret = match words[..] {
        ["write"] if base.is_none() => write_midx_file(source, preferred, None, flags),
        ["write"] => write_midx_file_only(source, None, preferred, None, base, flags),
        ["only"] => {
            let mut list: StringList = StringList::new();
            input.lines().for_each(|l| _ = list.insert(l));
            write_midx_file_only(source, Some(&list), preferred, None, base, flags)
        }
        ["compact", from, to] => {
            let m = source.get_multi_pack_index().unwrap();
            let find = |hash: &str| {
                std::iter::successors(Some(m.clone()), |m| m.base_midx.clone())
                    .find(|m| m.checksum().to_string() == hash)
                    .unwrap()
            };
            write_midx_file_compact(source, &find(from), &find(to), base, flags | MIDX_WRITE_INCREMENTAL)
        }
        ["expire"] => expire_midx_packs(source, flags),
        ["repack"] => midx_repack(source, batch_size, flags),
        ["verify"] => i32::from(!verify_midx_file(source, flags)),
        ["show"] => {
            let m = source.get_multi_pack_index().unwrap();
            // The test tool of upstream looks for it in the last layer only.
            if !m.has_chain {
                println!("> {}", String::from_utf8_lossy(m.pack_name(m.midx_preferred_pack().unwrap())));
            }
            for i in 0..m.total_packs() {
                let p = m.nth_bitmapped_pack(i).unwrap();
                println!("> {}", String::from_utf8_lossy(p.p.basename()));
                println!(">   bitmap_pos: {}\n>   bitmap_nr: {}", p.bitmap_pos, p.bitmap_nr);
            }
            assert!(m.layers().all(|m| m.load_midx_revindex()));
            for i in 0..m.total_objects() {
                assert_eq!(m.midx_to_pack_pos(m.pack_pos_to_midx(i)), Some(i));
            }
            0
        }
        _ => panic!("unknown job {job}"),
    };
    println!("> {ret}");
}

/// Writes what is next to the only pack again, and the pack with another number
/// of objects and back.
fn write_again(repo: &'static Repository, limit: &str) {
    let algo = repo.hash_algo();
    let p = repo_packs(repo).remove(0);
    assert!(p.open_pack_index());
    let hash = ObjectId::from_raw(
        &std::fs::read(path(&p.pack_name)).unwrap()[p.pack_size.get() as usize - algo.rawsz()..],
        algo,
    );
    let (idx, v2) = (std::fs::read(path(&p.pack_name).with_extension("idx")).unwrap(), p.index_version() == 2);
    let mtimes = p.is_cruft.get();
    assert!(!mtimes || p.load_pack_mtimes());
    let mut entries: Vec<(PackIdxEntry, u32)> = (0..p.num_objects.get())
        .map(|i| {
            let crc32 = if v2 {
                get_be32(&idx, 1032 + (algo.rawsz() * p.num_objects.get() as usize) + 4 * i as usize)
            } else {
                0
            };
            let oid = p.nth_packed_object_id(i).unwrap();
            let entry = PackIdxEntry { oid, crc32, offset: p.nth_packed_object_offset(i) };
            (entry, if mtimes { p.nth_packed_mtime(i) } else { 0 })
        })
        .collect();
    entries.sort_by_key(|(e, _)| e.offset);

    struct Entry(PackIdxEntry, u32);
    impl AsRef<PackIdxEntry> for Entry {
        fn as_ref(&self) -> &PackIdxEntry {
            &self.0
        }
    }
    let entries: Vec<Entry> = entries.into_iter().map(|(e, mtime)| Entry(e, mtime)).collect();
    let mut list: Vec<&Entry> = entries.iter().collect();
    let base = |ext: &str| [p.pack_name.strip_suffix(b"pack").unwrap(), ext.as_bytes()].concat();
    let mut opts = PackIdxOption { version: p.index_version() as u32, ..Default::default() };
    if let Ok(limit) = limit.trim_end().parse() {
        opts.off32_limit = limit;
    }
    // Verification of what upstream wrote
    let verify = PackIdxOption { flags: WRITE_IDX_VERIFY | WRITE_IDX_STRICT, ..opts.clone() };
    write_idx_file(repo, Some(&base("idx")), &mut list, &verify, &hash);
    // Both flags, as in "git index-pack --verify": the first alone syncs /dev/null, which Linux refuses.
    write_rev_file(repo, Some(&base("rev")), &list, &hash, WRITE_REV_VERIFY | WRITE_IDX_VERIFY);

    let (mut f, tmp) = create_tmp_packfile(repo);
    f.write(&std::fs::read(path(&p.pack_name)).unwrap()[..p.pack_size.get() as usize - algo.rawsz()]);
    let (written, fd) = f.finalize(FSYNC_COMPONENT_PACK, CSUM_HASH_IN_STREAM);
    assert_eq!(written, hash);
    // Drop the hash and compute it again, as after thin packs are completed.
    let truncate = |fd: i32| {
        // SAFETY: a plain system call.
        assert_eq!(unsafe { libc::ftruncate(fd, p.pack_size.get() - algo.rawsz() as i64) }, 0);
    };
    truncate(fd);
    let (other, _) = fixup_pack_header_footer(algo, fd, &tmp, 1, None);
    assert_ne!(other, hash);
    truncate(fd);
    let end = p.pack_size.get() - algo.rawsz() as i64;
    let (again, rest) = fixup_pack_header_footer(algo, fd, &tmp, p.num_objects.get(), Some((&other, end)));
    assert_eq!(again, hash);
    assert_eq!(rest, Some(HashCtx::new(algo).finish()));

    let dir = p.pack_name.rsplitn(2, |&c| c == b'/').last().unwrap();
    let prefix = [dir, b"/../again."].concat();
    list.reverse();
    opts.flags = WRITE_REV | if mtimes { WRITE_MTIMES } else { 0 };
    let idx = stage_tmp_packfiles(repo, &prefix, &tmp, &mut list, Some(&|e: &Entry| e.1), &opts, &hash);
    rename_tmp_packfile_idx(repo, &prefix, &idx);
    println!("> ok");
}

fn path(name: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(name))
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

/// A pack for a fetch lacks bases, which index-pack adds at the end.
#[test]
fn thin_pack() {
    formats(|repo| {
        for args in [&[][..], &["--delta-base-offset"]] {
            let args = [&["pack-objects", "--thin", "--stdout", "--revs", "-q"], args].concat();
            let thin = repo.git_in(&args, b"main\n^main~20\n");
            let before = repo.packs("pack");
            repo.git_in(&["index-pack", "--stdin", "--fix-thin"], &thin);
            assert_eq!(repo.packs("pack").len(), before.len() + 1);
            compare(repo);
            for path in ["pack", "idx", "rev"].iter().flat_map(|ext| repo.packs(ext)) {
                if !before.contains(&path.with_extension("pack")) {
                    std::fs::remove_file(path).unwrap();
                }
            }
        }
    });
}

/// What the objects of a promisor pack refer to may be missing.
#[test]
fn promisor_objects() {
    formats(|repo| {
        repo.git(&["repack", "-adq"]);
        let pack = repo.git_in(&["pack-objects", "--stdout", "--revs", "-q"], b"main~2\n^main~5\n");
        for path in ["pack", "idx", "rev"].iter().flat_map(|ext| repo.packs(ext)) {
            std::fs::remove_file(path).unwrap();
        }
        let promised = repo.git_in(&["index-pack", "--stdin", "--promisor"], &pack);
        assert!(!promised.is_empty());
        repo.git(&["config", "remote.origin.promisor", "true"]);
        let packed = repo.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"]);
        let expect: Vec<_> = packed.lines().map(|oid| format!("{oid} true\n")).collect();
        assert_eq!(ori(repo, "promisor", packed.as_bytes()), expect.concat());
        // The parent of the oldest commit is not here.
        let commits = packed.lines().filter(|oid| repo.git(&["cat-file", "-t", oid]) == "commit\n");
        let parents = commits.map(|oid| repo.git(&["cat-file", "commit", oid]));
        let parents: Vec<String> = parents
            .map(|text| text.lines().find_map(|l| l.strip_prefix("parent ")).unwrap().to_owned())
            .filter(|oid| !packed.contains(oid))
            .collect();
        assert_eq!(parents.len(), 1);
        let other = "1".repeat(parents[0].len());
        let list = format!("{}\n{other}\n", parents[0]);
        assert_eq!(ori(repo, "promisor", list.as_bytes()), format!("{} true\n{other} false\n", parents[0]));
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
    repo.git(&["-c", "pack.threads=1", "repack", "-adfq"]);
    let list = repo.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"]);
    let mut rng = Rng(7);
    for ext in ["pack", "idx", "rev"] {
        let path = &repo.packs(ext)[0];
        let good = std::fs::read(path).unwrap();
        let mut at: Vec<usize> = vec![0, 5, 8, 11, good.len() - 1, good.len() - 21];
        at.extend((0..10).map(|_| rng.next() as usize % good.len()));
        if ext == "idx" {
            // The second lowest byte of offsets: they stay inside the pack, but not in order.
            let nr = list.lines().count();
            at.extend((0..10).map(|_| 8 + 1024 + 24 * nr + 4 * (rng.next() as usize % nr) + 2));
        }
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

/// Offsets of delta bases for which signed 64 bits do not suffice.
#[test]
fn damaged_delta_offsets() {
    let Some(repo) = Repo::new("sha1") else { return };
    repo.import("main", 1, 30);
    repo.git(&["-c", "pack.threads=1", "repack", "-adfq"]);
    let list = repo.git(&["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"]);
    let path = &repo.packs("pack")[0];
    let good = std::fs::read(path).unwrap();
    let verified = repo.git(&["verify-pack", "-v", path.to_str().unwrap()]);
    // Name, type, size, size in the pack, offset, depth and base
    let mut at: usize = verified
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find_map(|fields| (fields.len() == 7).then(|| fields[4].parse().unwrap()))
        .unwrap();
    while good[at] & 0x80 != 0 {
        at += 1;
    }
    at += 1;
    let encoded = |mut value: u64| {
        let mut bytes = vec![(value & 127) as u8];
        while value > 127 {
            value = (value >> 7) - 1;
            bytes.insert(0, 128 | (value & 127) as u8);
        }
        bytes
    };
    let max = i64::MAX as u64;
    // Goes on after the value.
    let continued = |value| {
        let mut bytes = encoded(value);
        *bytes.last_mut().unwrap() |= 0x80;
        bytes
    };
    let offsets = [
        encoded(max),
        encoded(max + 1),
        encoded(max + 2),
        encoded(u64::MAX),
        vec![0xff; 10],
        continued(max),
        continued(u64::MAX),
    ];
    for bytes in offsets {
        let damage = |data: &mut Vec<u8>| data[at..at + bytes.len()].copy_from_slice(&bytes);
        compare_damage(&repo, path, &good, &damage, list.as_bytes(), &format!("offset {bytes:x?}"));
    }
}

/// Compares the files that ori wrote for a copy of a pack.
fn compare_written(repo: &Repo) {
    assert_eq!(ori(repo, "write", b""), "ok\n");
    let pack = &repo.packs("pack")[0];
    for ext in ["pack", "idx", "rev", "mtimes"] {
        let (theirs, ours) = (pack.with_extension(ext), repo.dir.join(".git/objects/again").with_extension(ext));
        if !theirs.exists() {
            assert!(!ours.exists());
            continue;
        }
        assert!(std::fs::read(&theirs).unwrap() == std::fs::read(&ours).unwrap(), "{ext}");
        assert_eq!(std::fs::metadata(&ours).unwrap().permissions().mode() & 0o777, 0o444, "{ext}");
        std::fs::remove_file(ours).unwrap();
    }
    let left = std::fs::read_dir(repo.pack_dir())
        .unwrap()
        .filter(|e| e.as_ref().unwrap().file_name().as_bytes().starts_with(b"tmp_"));
    assert_eq!(left.count(), 0);
}

#[test]
fn writes_the_same_files() {
    formats(|repo| {
        repo.git(&["repack", "-adfq"]);
        repo.git(&["index-pack", "--rev-index", repo.packs("pack")[0].to_str().unwrap()]);
        compare_written(repo);
        index_pack(repo, "2,0x4000");
        std::fs::write(repo.dir.join("limit"), "16384").unwrap();
        compare_written(repo);
        std::fs::remove_file(repo.dir.join("limit")).unwrap();
        index_pack(repo, "1");
        compare_written(repo);
        // Only cruft
        repo.git(&["update-ref", "-d", "refs/heads/main"]);
        repo.git(&["-c", "pack.writeReverseIndex=true", "repack", "--cruft", "-dq"]);
        assert_eq!((repo.packs("pack").len(), repo.packs("mtimes").len()), (1, 1));
        compare_written(repo);
    });
}

#[test]
fn name_hashes() {
    let Some(repo) = Repo::new("sha1") else { return };
    let names = "a\nMakefile\ndir/file.c\nother/file.c\nwith space/and\ttab\n\u{e9}t\u{e9}/x\n/\na//b\n";
    let theirs = repo.test_tool_in(&["name-hash"], names.as_bytes());
    assert_eq!(ori(&repo, "name-hash", names.as_bytes()), String::from_utf8(theirs.stdout).unwrap());
}

/// The files of the multi-pack index.
fn midx_files(repo: &Repo) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    for dir in ["", "multi-pack-index.d"] {
        for entry in std::fs::read_dir(repo.pack_dir().join(dir)).into_iter().flatten() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.contains("multi-pack-index") && path.is_file() || name.contains("tmp") {
                files.insert(format!("{dir}/{name}"), std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn restore(repo: &Repo, files: &BTreeMap<String, Vec<u8>>) {
    for name in midx_files(repo).keys() {
        std::fs::remove_file(repo.pack_dir().join(name.trim_start_matches('/'))).unwrap();
    }
    for (name, data) in files {
        std::fs::write(repo.pack_dir().join(name.trim_start_matches('/')), data).unwrap();
    }
}

/// Runs the same with upstream and ori, starting from the same files.
fn compare_midx(repo: &Repo, args: &str, input: &str) {
    let before = midx_files(repo);
    // The packs must keep their time.
    let packs: Vec<PathBuf> = ["pack", "idx", "rev"].iter().flat_map(|ext| repo.packs(ext)).collect();
    let saved = |path: &Path| repo.dir.join(path.file_name().unwrap());
    packs.iter().for_each(|p| std::fs::hard_link(p, saved(p)).unwrap());
    let theirs =
        repo.try_git(&[&["multi-pack-index"], &args.split(' ').collect::<Vec<_>>()[..]].concat(), input.as_bytes());
    let their_files = midx_files(repo);
    let their_packs = repo.packs("pack");
    for path in ["pack", "idx", "rev"].iter().flat_map(|ext| repo.packs(ext)).filter(|path| !packs.contains(path)) {
        std::fs::remove_file(path).unwrap();
    }
    for path in &packs {
        if !path.exists() {
            std::fs::hard_link(saved(path), path).unwrap();
        }
        std::fs::remove_file(saved(path)).unwrap();
    }
    restore(repo, &before);
    let job = if args.contains("--stdin-packs") {
        args.replace("--stdin-packs", "").replacen("write", "only", 1)
    } else {
        args.to_owned()
    };
    let job = job.replace("--bitmap", "--rev");
    let ours = repo.worker("worker", &format!("midx {job}"), input.as_bytes());
    let what = format!("{args}: {}", String::from_utf8_lossy(&ours.stderr));
    let ours_out = worker_output(&ours);
    assert_eq!(theirs.status.success(), ours_out.ends_with("0\n") && ours.status.success(), "{what}");
    assert_eq!(
        messages(repo, &String::from_utf8_lossy(&ours.stderr)),
        messages(repo, &String::from_utf8_lossy(&theirs.stderr))
    );
    let ours = midx_files(repo);
    assert_eq!(ours.keys().collect::<Vec<_>>(), their_files.keys().collect::<Vec<_>>(), "{what}");
    assert!(ours == their_files, "{what}");
    assert_eq!(repo.packs("pack"), their_packs);
    assert!(repo.try_git(&["multi-pack-index", "verify"], b"").status.success() || !theirs.stderr.is_empty(), "{what}");
}

fn show(repo: &Repo) {
    let mut theirs = Vec::new();
    if repo.pack_dir().join("multi-pack-index").exists() {
        theirs = repo.test_tool(&["read-midx", "--preferred-pack", ".git/objects"]).stdout;
    }
    theirs.extend(repo.test_tool(&["read-midx", "--bitmap", ".git/objects"]).stdout);
    assert_eq!(ori(repo, "midx show", b""), String::from_utf8(theirs).unwrap() + "0\n");
}

#[test]
fn writes_the_same_multi_pack_index() {
    formats(|repo| {
        repo.git(&["repack", "-adq"]);
        for (branch, seed) in [("a", 2), ("b", 3), ("c", 4)] {
            repo.import(branch, seed, 20);
            // Objects that are in several packs
            repo.git(&["repack", "-q"]);
            let some = repo.git(&["rev-parse", "main~5", "main~5^{tree}", branch]);
            let before = repo.packs("pack");
            repo.git_in(&["pack-objects", "-q", ".git/objects/pack/pack"], some.as_bytes());
            // The newest pack is used for objects in several packs. The small one must be
            // the older one, for expiring to find it unused however long this takes.
            for pack in repo.packs("pack").iter().filter(|pack| !before.contains(pack)) {
                let time = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
                std::fs::File::open(pack).unwrap().set_modified(time).unwrap();
            }
        }
        // The newest pack that has an object is used: the small ones are not needed.
        for path in repo.packs("pack") {
            let file = std::fs::File::open(&path).unwrap();
            let when = 1_600_000_000 + file.metadata().unwrap().len();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(when)).unwrap();
        }
        let names: Vec<String> =
            repo.packs("idx").iter().map(|p| p.file_name().unwrap().to_str().unwrap().to_owned()).collect();
        compare_midx(repo, "write", "");
        compare_midx(repo, "write", ""); // nothing to do
        repo.git(&["config", "midx.version", "2"]);
        compare_midx(repo, "write", "");
        repo.git(&["config", "--unset", "midx.version"]);
        compare_midx(repo, &format!("write --preferred-pack={}", names[2]), "");
        compare_midx(repo, "write --preferred-pack=nonsense", "");
        std::fs::remove_file(repo.pack_dir().join("multi-pack-index")).unwrap();
        compare_midx(repo, "write --stdin-packs", &(names[1..3].join("\n") + "\n"));
        repo.import("d", 5, 10);
        compare_midx(repo, "write", "");
        compare_midx(repo, "expire", "");
        let nr = repo.packs("pack").len();
        assert!(nr < 7);
        compare_midx(repo, "repack --batch-size=100000", "");
        compare_midx(repo, "repack", "");
        assert!(repo.packs("pack").len() > nr);
        compare_midx(repo, "expire", "");
        assert_eq!(repo.packs("pack").len(), 1);
    });
}

/// Only the part of the bitmap that is in the index itself; upstream writes the
/// bitmap for the other tests.
#[test]
fn writes_the_same_reverse_index() {
    formats(|repo| {
        repo.git(&["repack", "-adq"]);
        repo.import("a", 2, 20);
        let write = |repo: &Repo, git: &[&str], ori_job: &str| {
            let before = midx_files(repo);
            repo.git(git);
            let mut theirs = midx_files(repo);
            show(repo);
            restore(repo, &before);
            assert_eq!(ori(repo, ori_job, b""), "0\n");
            let ours = midx_files(repo);
            restore(repo, &theirs);
            theirs.retain(|name, _| !name.ends_with(".bitmap"));
            let ours: BTreeMap<_, _> = ours.into_iter().filter(|(name, _)| !name.ends_with(".bitmap")).collect();
            assert_eq!(ours.keys().collect::<Vec<_>>(), theirs.keys().collect::<Vec<_>>());
            assert!(ours == theirs);
        };
        write(repo, &["multi-pack-index", "write", "--bitmap"], "midx write --rev");
        for (branch, seed) in [("b", 3), ("c", 4), ("d", 5)] {
            repo.import(branch, seed, 20);
            write(repo, &["multi-pack-index", "write", "--bitmap", "--incremental"], "midx write --rev --incremental");
        }
        let chain = std::fs::read_to_string(repo.pack_dir().join("multi-pack-index.d/multi-pack-index-chain")).unwrap();
        let layers: Vec<&str> = chain.lines().collect();
        assert_eq!(layers.len(), 4);
        repo.git(&["config", "midx.version", "2"]);
        write(
            repo,
            &["multi-pack-index", "compact", "--bitmap", "--incremental", layers[1], layers[2]],
            &format!("midx compact --rev {} {}", layers[1], layers[2]),
        );
        compare(repo);
    });
}

/// Index files with offsets that need 64 bits; there are no packs that large.
#[test]
fn midx_with_large_offsets() {
    formats(|repo| {
        repo.git(&["repack", "-adq"]);
        index_pack(repo, "2,0x4000");
        let idx = &repo.packs("idx")[0];
        let mut data = std::fs::read(idx).unwrap();
        let nr = u32::from_be_bytes(data[8 + 4 * 255..][..4].try_into().unwrap()) as usize;
        let rawsz = if repo.git(&["rev-parse", "HEAD"]).trim_end().len() == 40 { 20 } else { 32 };
        let table = 8 + 1024 + nr * (rawsz + 8);
        data[table + 3] = 2; // the first large offset is above 2^33
        data[table + 8 + 4] = 0x90; // the second one above 2^31
        overwrite(idx, &data);
        compare_midx(repo, "write", "");
    });
}

#[test]
fn damaged_midx() {
    let Some(repo) = Repo::new("sha1") else { return };
    repo.import("main", 1, 10);
    repo.git(&["repack", "-adq"]);
    repo.import("a", 2, 10);
    repo.git(&["multi-pack-index", "write"]);
    let path = repo.pack_dir().join("multi-pack-index");
    let good = std::fs::read(&path).unwrap();
    let mut rng = Rng(9);
    let mut at: Vec<usize> = vec![0, 4, 5, 6, 11, 12, 20, 25, 80, good.len() - 1];
    at.extend((0..15).map(|_| rng.next() as usize % good.len()));
    for at in at {
        let mut data = good.clone();
        data[at] ^= 0x41;
        overwrite(&path, &data);
        let theirs = repo.try_git(&["multi-pack-index", "verify"], b"");
        let ours = repo.worker("worker", "midx verify", b"");
        let (ours_err, their_err) = (String::from_utf8_lossy(&ours.stderr), String::from_utf8_lossy(&theirs.stderr));
        // The order in which objects of a pack are checked is up to qsort().
        let (ours_err, their_err) = (messages(&repo, &ours_err), messages(&repo, &their_err));
        assert_eq!(sorted(&ours_err), sorted(&their_err), "byte {at}");
        assert_eq!(worker_output(&ours) == "0\n", theirs.status.success(), "byte {at}");
    }
}
