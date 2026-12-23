//! Repacks with a small driver around the functions that `git repack` uses, and
//! compares the packs with those of upstream. What only writes packs or indices
//! is run by upstream git in both cases.

mod common;

use common::{Repo, job, open, worker_output};
use gitcore::environment::fspathcmp;
use gitcore::odb::{
    ODB_OPTIMIZE_AUTO, ODB_OPTIMIZE_NO_REUSE_DELTAS, ODB_OPTIMIZE_VERBOSE, OptimizeOptions, OptimizeStrategy,
};
use gitcore::repack::{
    ExistingPacks, GeneratedPack, PackObjectsArgs, WritePackOpts, finish_pack_objects_cmd, prepare_pack_objects,
};
use gitcore::repack_cruft::write_cruft_pack;
use gitcore::repack_filtered::write_filtered_pack;
use gitcore::repack_geometry::PackGeometry;
use gitcore::repack_midx::{RepackWriteMidxMode, RepackWriteMidxOpts, midx_snapshot_refs, repack_write_midx};
use gitcore::repack_promisor::{pack_geometry_repack_promisors, repack_promisor_objects};
use gitcore::repository::Repository;
use gitcore::run_command::{ChildProcess, run_command, start_command};
use gitcore::stdio::Stream;
use gitcore::string_list::StringList;
use gitcore::tempfile::xmks_tempfile;
use std::collections::BTreeMap;
use std::process::{Command, Output};
use std::time::Duration;

/// Not a test of its own: does what the `PACKS_TEST_JOB` says.
#[test]
fn worker() {
    let Some(job) = job() else { return };
    let repo = open();
    println!();
    let words: Vec<&str> = job.split_whitespace().collect();
    let ret = match words[0] {
        "repack" => repack(repo, &words[1..]),
        "optimize" => repo.objects().optimize(&optimize_options(&words[1..])),
        "optimize-required" => i32::from(repo.objects().optimize_required(&optimize_options(&words[1..]))),
        _ => panic!("unknown job {job}"),
    };
    println!("> {ret}");
    // Removes temporary files
    gitcore::stdio::exit(0);
}

/// The part of `cmd_repack()` that these tests need.
fn repack(repo: &'static Repository, options: &[&str]) -> i32 {
    let mut po_args = PackObjectsArgs { quiet: true, ..Default::default() };
    let mut geometry = PackGeometry::default();
    let mut keep_pack_list: StringList = StringList::with_cmp(fspathcmp);
    let mut write_midx = RepackWriteMidxMode::None;
    let (mut all, mut loosen, mut cruft, mut delete, mut bitmaps) = (false, false, false, false, false);
    let (mut expiration, mut expire_to, mut filter_to, mut combine_below) = (None, None, None, 0);
    for option in options {
        match option.split_once('=').unwrap_or((option, "")) {
            ("-a", _) => all = true,
            ("-A", _) => (all, loosen) = (true, true),
            ("-d", _) => delete = true,
            ("-b", _) => bitmaps = true,
            ("-l", _) => po_args.local = true,
            ("--cruft", _) => (all, cruft) = (true, true),
            ("--cruft-expiration", v) => expiration = Some(v.as_bytes()),
            ("--combine-cruft-below-size", v) => combine_below = v.parse().unwrap(),
            ("--expire-to", v) => expire_to = Some(v.as_bytes()),
            ("--geometric", v) => geometry.split_factor = v.parse().unwrap(),
            ("--keep-pack", v) => _ = keep_pack_list.append(v),
            ("--filter", v) => po_args.filter_options.parse(v.as_bytes()),
            ("--filter-to", v) => filter_to = Some(v.as_bytes()),
            ("--write-midx", "") => write_midx = RepackWriteMidxMode::Default,
            ("--write-midx", _) => write_midx = RepackWriteMidxMode::Incremental,
            _ => panic!("unknown option {option}"),
        }
    }
    let midx = write_midx != RepackWriteMidxMode::None;
    let mut must_contain_cruft = repo.config_get_bool("repack.midxmustcontaincruft").unwrap_or(true);
    po_args.pack_kept_objects = Some(bitmaps && !midx);

    let objdir = repo.objects().source().files().primary().abspath();
    let mut refs_snapshot = (midx && bitmaps).then(|| xmks_tempfile(&[objdir, b"/bitmap-ref-tips_XXXXXX"].concat()));
    if let Some(snapshot) = &mut refs_snapshot {
        midx_snapshot_refs(repo, snapshot);
    }
    let packdir = [objdir, b"/pack"].concat();
    let packtmp_name = format!(".tmp-{}-pack", std::process::id());
    let packtmp = [&packdir[..], b"/", packtmp_name.as_bytes()].concat();

    keep_pack_list.sort();
    let mut existing = ExistingPacks::collect(repo, &keep_pack_list);
    if geometry.split_factor != 0 {
        if write_midx == RepackWriteMidxMode::Incremental {
            geometry.midx_layer_threshold =
                Some(repo.config_get_int("repack.midxnewlayerthreshold").unwrap_or(8) as u32);
        }
        geometry.init(&existing, &po_args);
        geometry.split();
    }

    let mut names: StringList<GeneratedPack> = StringList::new();
    let mut cmd = ChildProcess::new();
    prepare_pack_objects(&mut cmd, &po_args, &packtmp);
    cmd.arg("--keep-true-parents");
    if geometry.split_factor == 0 || must_contain_cruft {
        for name in keep_pack_list.strings() {
            cmd.arg([b"--keep-pack=", name].concat());
        }
    }
    cmd.arg("--non-empty");
    if geometry.split_factor == 0 {
        cmd.args(["--all", "--reflog", "--indexed-objects"]);
    }
    if gitcore::promisor_remote::repo_has_promisor_remote(repo) {
        cmd.arg("--exclude-promisor-objects");
    }
    if bitmaps && !midx {
        cmd.arg("--write-bitmap-index");
    }
    if all {
        repack_promisor_objects(repo, &po_args, &mut names, &packtmp, None);
        if existing.has_non_kept() && delete && !cruft {
            for name in names.strings() {
                cmd.arg([b"--keep-pack=", packtmp_name.as_bytes(), b"-", name, b".pack"].concat());
            }
            if loosen {
                cmd.arg("--unpack-unreachable");
            }
        }
    } else if geometry.split_factor != 0 {
        pack_geometry_repack_promisors(repo, &po_args, &geometry, &mut names, &packtmp);
        cmd.args([if must_contain_cruft { "--stdin-packs" } else { "--stdin-packs=follow" }, "--unpacked"]);
    } else {
        must_contain_cruft = true;
        cmd.args(["--unpacked", "--incremental"]);
    }
    let filtered = po_args.filter_options.choice != Default::default();
    if filtered {
        cmd.arg([b"--filter=", po_args.filter_options.clone().expand_spec()].concat());
    }
    cmd.no_stdin = geometry.split_factor == 0;
    cmd.in_ = if cmd.no_stdin { 0 } else { -1 };
    assert_eq!(start_command(&mut cmd), 0);
    if geometry.split_factor != 0 {
        let mut in_ = Stream::from_fd(cmd.in_);
        for (i, p) in geometry.pack.iter().enumerate() {
            let marker = match () {
                () if i < geometry.split => &b""[..],
                () if !must_contain_cruft && !existing.midx_packs.has_string(p.basename()) => b"!",
                () => b"^",
            };
            in_.write(&[marker, p.basename(), b"\n"].concat());
        }
        in_.close();
    }
    let opts = WritePackOpts { po_args: &po_args, destination: &packdir, packdir: &packdir, packtmp: &packtmp };
    let ret = finish_pack_objects_cmd(repo.hash_algo(), &opts, &mut cmd, &mut names);
    if ret != 0 {
        return ret;
    }

    let packed = repo.objects().source().files().primary().packed;
    if names.is_empty() && packed.get_multi_pack_index().is_none() {
        must_contain_cruft = true;
    }
    if cruft {
        let cruft_args = PackObjectsArgs { pack_kept_objects: Some(false), ..po_args.clone() };
        let opts = WritePackOpts { po_args: &cruft_args, destination: &packtmp, ..opts };
        let ret = write_cruft_pack(&opts, expiration, combine_below, &mut names, &mut existing);
        if ret != 0 {
            return ret;
        }
        if let Some(destination) = expire_to.filter(|_| delete) {
            let ret = write_cruft_pack(&WritePackOpts { destination, ..opts }, None, 0, &mut names, &mut existing);
            if ret != 0 {
                return ret;
            }
        }
    }
    if filtered {
        let opts = WritePackOpts { destination: filter_to.unwrap_or(&packtmp), ..opts };
        let ret = write_filtered_pack(&opts, &existing, &mut names);
        if ret != 0 {
            return ret;
        }
    }

    names.sort();
    repo.objects().close();
    for item in &mut names.items {
        item.util.as_mut().unwrap().install(&item.string, &packdir, &packtmp);
    }
    if delete && all {
        if write_midx == RepackWriteMidxMode::Incremental {
            existing.retain_midx_packs();
        }
        existing.mark_for_deletion(&names);
    }
    if midx {
        let ret = repack_write_midx(&RepackWriteMidxOpts {
            existing: &existing,
            geometry: &geometry,
            names: &names,
            refs_snapshot: refs_snapshot.as_ref().map(|f| f.path()),
            packdir: &packdir,
            show_progress: false,
            write_bitmaps: bitmaps,
            midx_must_contain_cruft: must_contain_cruft,
            midx_split_factor: repo.config_get_int("repack.midxsplitfactor").unwrap_or(2) as u32,
            mode: write_midx,
        });
        if let Some(snapshot) = &mut refs_snapshot {
            snapshot.delete();
        }
        if ret != 0 {
            return ret;
        }
    }
    repo.objects().reprepare();
    if delete {
        let incremental = write_midx == RepackWriteMidxMode::Incremental;
        existing.remove_redundant(&packdir, incremental);
        if geometry.split_factor != 0 {
            geometry.remove_redundant(&names, &existing, &packdir, incremental);
        }
        let mut prune = ChildProcess::new();
        prune.git_cmd = true;
        prune.args(["prune-packed", "-q"]);
        assert_eq!(run_command(&mut prune), 0);
    }
    0
}

fn optimize_options(words: &[&str]) -> OptimizeOptions {
    let mut opts = OptimizeOptions {
        strategy: OptimizeStrategy::Incremental,
        flags: 0,
        prune_expire: None,
        expire_to: None,
        depth: 0,
        window: 0,
        keep_largest_pack: None,
        cruft_packs: false,
        max_cruft_size: 0,
    };
    for word in words {
        match word.split_once('=').unwrap_or((word, "")) {
            ("--geometric", _) => opts.strategy = OptimizeStrategy::Geometric,
            ("--auto", _) => opts.flags |= ODB_OPTIMIZE_AUTO,
            ("--verbose", _) => opts.flags |= ODB_OPTIMIZE_VERBOSE,
            ("--no-reuse", _) => opts.flags |= ODB_OPTIMIZE_NO_REUSE_DELTAS,
            ("--prune", v) => opts.prune_expire = Some(v.into()),
            ("--expire-to", v) => opts.expire_to = Some(v.into()),
            ("--depth", v) => opts.depth = v.parse().unwrap(),
            ("--window", v) => opts.window = v.parse().unwrap(),
            ("--keep-largest-pack", v) => opts.keep_largest_pack = Some(v != "no"),
            ("--cruft", _) => opts.cruft_packs = true,
            ("--max-cruft-size", v) => opts.max_cruft_size = v.parse().unwrap(),
            _ => panic!("unknown option {word}"),
        }
    }
    opts
}

/// All files of the object database, and of what is next to it.
fn files(repo: &Repo) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![repo.dir.join(".git/objects"), repo.dir.join("limbo")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let name = path.strip_prefix(&repo.dir).unwrap().to_string_lossy().into_owned();
                files.insert(name, std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn copy(repo: &Repo, from: &str, to: &str) {
    let _ = std::fs::remove_dir_all(repo.dir.join(to));
    let done = Command::new("cp").arg("-Rp").arg(repo.dir.join(from)).arg(repo.dir.join(to)).status().unwrap();
    assert!(done.success());
}

fn messages(out: &Output) -> Vec<String> {
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let wanted = |l: &&str| ["error: ", "warning: ", "fatal: ", "BUG: "].iter().any(|p| l.starts_with(p));
    err.lines().filter(wanted).map(str::to_owned).collect()
}

/// Makes the packs older, in the same order, so that none has the time of one that
/// a command writes next.
fn age_packs(repo: &Repo) {
    let hour = Duration::from_secs(3600);
    for path in repo.packs("pack") {
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        if modified.elapsed().is_ok_and(|age| age < hour / 2) {
            std::fs::File::open(&path).and_then(|file| file.set_modified(modified - hour)).unwrap();
        }
    }
}

/// Repacks with upstream and with ori, starting from the same state.
fn compare(repo: &Repo, options: &str) {
    age_packs(repo);
    copy(repo, ".git/objects", "saved");
    let mut args = vec!["repack", "-q", "-n"];
    args.extend(options.split_whitespace());
    let theirs = repo.try_git(&args, b"");
    let their_files = files(repo);
    std::fs::remove_dir_all(repo.dir.join(".git/objects")).unwrap();
    copy(repo, "saved", ".git/objects");
    if let Ok(dir) = std::fs::read_dir(repo.dir.join("limbo")) {
        dir.for_each(|entry| std::fs::remove_file(entry.unwrap().path()).unwrap());
    }
    let ours = repo.worker("worker", &format!("repack {options}"), b"");
    let err = String::from_utf8_lossy(&ours.stderr).into_owned();
    assert_eq!(worker_output(&ours) == "0\n", theirs.status.success(), "{options}: {err}");
    assert_eq!(messages(&ours), messages(&theirs), "{options}");
    let our_files = files(repo);
    let missing: Vec<_> = their_files.keys().filter(|name| !our_files.contains_key(*name)).collect();
    let added: Vec<_> = our_files.keys().filter(|name| !their_files.contains_key(*name)).collect();
    assert!(missing.is_empty() && added.is_empty(), "{options}: {missing:?} {added:?} {err}");
    for (name, data) in &their_files {
        assert!(our_files[name] == *data, "{options}: {name} {err}");
    }
}

fn formats(test: impl Fn(&Repo)) {
    for format in ["sha1", "sha256"] {
        let Some(repo) = Repo::new(format) else { return };
        repo.git(&["config", "pack.threads", "1"]);
        repo.git(&["config", "fastimport.unpackLimit", "0"]);
        repo.import("main", 1, 30);
        test(&repo);
    }
}

/// Loose objects that nothing refers to, but for a commit.
fn unreachable(repo: &Repo, seed: u32) {
    let mut paths = String::new();
    for i in 0..20 {
        std::fs::write(repo.dir.join(format!("blob{i}")), format!("unreachable {seed} {i}\n")).unwrap();
        paths += &format!("blob{i}\n");
    }
    repo.git_in(&["hash-object", "-w", "--stdin-paths"], paths.as_bytes());
    let commit = repo.git(&["commit-tree", "-p", "main", "-m", &format!("new {seed}"), "main^{tree}"]);
    repo.git(&["update-ref", "refs/heads/main", commit.trim()]);
}

#[test]
fn everything_into_one_pack() {
    formats(|repo| {
        repo.import("other", 2, 20);
        compare(repo, "-a");
        compare(repo, "-a -d");
        compare(repo, "-a -d");
        unreachable(repo, 1);
        repo.git(&["repack", "-dq"]);
        repo.git(&["update-ref", "-d", "refs/heads/other"]);
        compare(repo, "-A -d");
        compare(repo, "-a -d -b");
        unreachable(repo, 2);
        compare(repo, "-d --write-midx");
        compare(repo, "-a -d --write-midx");
        compare(repo, "-a -d -b --write-midx");
        repo.git(&["fsck"]);
        // Packs that are kept
        let name = repo.packs("pack")[0].file_name().unwrap().to_string_lossy().into_owned();
        unreachable(repo, 3);
        compare(repo, &format!("-a -d --keep-pack={name}"));
        std::fs::write(repo.pack_dir().join(name.replace(".pack", ".keep")), "").unwrap();
        unreachable(repo, 4);
        compare(repo, "-a -d --write-midx");
        compare(repo, "-a -d -b");
    });
}

#[test]
fn cruft_packs() {
    formats(|repo| {
        for round in 0..4 {
            unreachable(repo, round);
            if round == 1 {
                repo.import("other", 2, 20);
                repo.git(&["update-ref", "-d", "refs/heads/other"]);
            }
            compare(
                repo,
                [
                    "--cruft -d",
                    "--cruft -d --write-midx -b",
                    "--cruft -d --combine-cruft-below-size=3000",
                    "--cruft -d --cruft-expiration=never",
                ][round as usize],
            );
        }
        repo.git(&["fsck"]);
        std::fs::create_dir(repo.dir.join("limbo")).unwrap();
        compare(repo, "--cruft -d --cruft-expiration=now --expire-to=limbo/pack");
        assert!(files(repo).keys().any(|name| name.starts_with("limbo") && name.ends_with(".mtimes")));
    });
}

fn geometric(modes: &[&str]) {
    for midx in modes {
        formats(|repo| {
            repo.git(&["config", "repack.midxNewLayerThreshold", "2"]);
            for round in 0..6 {
                unreachable(repo, round);
                if round % 3 == 2 {
                    repo.git(&["repack", "-dq"]);
                    unreachable(repo, 100 + round);
                }
                compare(repo, &format!("--geometric=2 -d{midx}"));
                if round == 3 {
                    repo.import("other", 3, 20);
                    repo.git(&["config", "repack.midxMustContainCruft", "false"]);
                }
            }
            repo.git(&["fsck"]);
            if !midx.is_empty() {
                repo.git(&["multi-pack-index", "verify"]);
            }
            if midx.contains("incremental") {
                compare(repo, "-d --write-midx=incremental");
                unreachable(repo, 200);
                compare(repo, "-a -d --write-midx=incremental");
            }
        });
    }
}

#[test]
fn geometric_progressions() {
    geometric(&["", " --write-midx", " --write-midx -b"]);
}

#[test]
fn geometric_progressions_with_incremental_indices() {
    geometric(&[" --write-midx=incremental", " --write-midx=incremental -b"]);
}

/// Layers that are not at the end of the chain are combined, too.
#[test]
fn compacts_layers() {
    formats(|repo| {
        let chain = repo.pack_dir().join("multi-pack-index.d/multi-pack-index-chain");
        let layers = || std::fs::read_to_string(&chain).unwrap().lines().count();
        for (seed, commits) in [(2, 120), (3, 20), (4, 18), (5, 17)] {
            repo.import(&format!("b{seed}"), seed, commits);
            repo.git(&["multi-pack-index", "write", "--incremental", "--bitmap"]);
        }
        assert_eq!(layers(), 4);
        unreachable(repo, 1);
        compare(repo, "--geometric=2 -d --write-midx=incremental -b");
        assert_eq!(layers(), 3);
        repo.git(&["multi-pack-index", "verify"]);
        repo.git(&["fsck"]);
    });
}

#[test]
fn filtered_and_promisor_packs() {
    formats(|repo| {
        compare(repo, "-a -d --filter=blob:none");
        assert_eq!(repo.packs("pack").len(), 2);
        std::fs::create_dir(repo.dir.join("limbo")).unwrap();
        compare(repo, "-a -d --filter=blob:limit=1k --filter-to=limbo/pack");

        let promisor = |repo: &Repo| {
            for path in repo.packs("pack") {
                std::fs::write(path.with_extension("promisor"), "").unwrap();
            }
        };
        repo.git(&["config", "remote.origin.promisor", "true"]);
        repo.git(&["config", "remote.origin.url", "nowhere"]);
        for name in files(repo).keys().filter(|name| name.starts_with("limbo")) {
            let (from, to) = (repo.dir.join(name), repo.pack_dir().join(name.rsplit('/').next().unwrap()));
            std::fs::rename(from, to).unwrap();
        }
        repo.import("other", 3, 5);
        repo.import("third", 4, 5);
        promisor(repo);
        let before = repo.packs("promisor").len();
        unreachable(repo, 1);
        compare(repo, "--geometric=2 -d");
        assert!(repo.packs("promisor").len() < before);
        unreachable(repo, 2);
        compare(repo, "-a -d");
        assert_eq!(repo.packs("promisor").len(), 1);
        assert_eq!(repo.packs("pack").len(), 2);
    });
}

/// Compares the commands that upstream and ori run to optimize the repository.
fn compare_optimize(repo: &mut Repo, command: &[&str], options: &str) -> Vec<String> {
    let commands = |out: &Output| -> Vec<String> {
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        let run = err.lines().filter_map(|l| l.split_once("run_command: ")).map(|(_, run)| run.replace('\'', ""));
        let run = run.map(|run| run[run.find("git ").unwrap()..].to_owned());
        run.filter(|run| ["git repack ", "git prune "].iter().any(|p| run.starts_with(p))).collect()
    };
    copy(repo, ".git/objects", "saved");
    repo.trace = true;
    let out = repo.try_git(command, b"");
    let (theirs, their_messages) = (commands(&out), messages(&out));
    let their_files = files(repo);
    std::fs::remove_dir_all(repo.dir.join(".git/objects")).unwrap();
    copy(repo, "saved", ".git/objects");
    let (mut ours, mut our_messages) = (Vec::new(), Vec::new());
    let required = !options.contains("--auto") || {
        let out = repo.worker("worker", &format!("optimize-required {options}"), b"");
        assert!(out.status.success(), "{options}");
        worker_output(&out) == "1\n"
    };
    if required {
        let out = repo.worker("worker", &format!("optimize {options}"), b"");
        assert_eq!(worker_output(&out), "0\n", "{options}");
        (ours, our_messages) = (commands(&out), messages(&out));
    }
    repo.trace = false;
    assert_eq!(ours, theirs, "{options}");
    assert_eq!(our_messages, their_messages, "{options}");
    let packs = |files: &BTreeMap<String, Vec<u8>>| -> Vec<String> {
        files.keys().filter(|name| name.ends_with(".pack")).cloned().collect()
    };
    assert_eq!(packs(&files(repo)), packs(&their_files), "{options}");
    ours
}

#[test]
fn optimizes_the_object_database() {
    let Some(mut repo) = Repo::new("sha1") else { return };
    let repo = &mut repo;
    for (name, value) in [
        ("pack.threads", "1"),
        ("fastimport.unpackLimit", "0"),
        ("gc.packRefs", "false"),
        ("gc.reflogExpire", "never"),
        ("gc.auto", "6700"),
        ("gc.writeCommitGraph", "false"),
        ("maintenance.commit-graph.enabled", "false"),
    ] {
        repo.git(&["config", name, value]);
    }
    for seed in 1..5 {
        repo.import("main", seed, 2 * seed);
        unreachable(repo, seed);
    }
    let gc = ["gc", "--no-detach", "--quiet"];
    let prune = "--cruft --prune=2.weeks.ago";
    let run =
        |repo: &mut Repo, more: &[&str], options: &str| compare_optimize(repo, &[&gc[..], more].concat(), options);
    let auto = |repo: &mut Repo| run(repo, &["--auto"], &format!("--auto {prune}"));

    assert!(auto(repo).is_empty());
    repo.git(&["config", "gc.autoPackLimit", "3"]);
    assert!(auto(repo)[0].contains("--cruft"));
    for seed in 5..9 {
        repo.import("main", seed, seed);
        unreachable(repo, seed);
    }
    repo.git(&["config", "gc.bigPackThreshold", "1"]);
    assert!(auto(repo)[0].contains("--keep-pack"));
    run(repo, &[], prune);
    repo.git(&["config", "--unset", "gc.bigPackThreshold"]);
    repo.git(&["config", "gc.autoPackLimit", "0"]);
    repo.git(&["config", "gc.auto", "1"]);
    for seed in 9..40 {
        unreachable(repo, seed);
    }
    let commands = auto(repo);
    assert!(commands.is_empty() || commands[0].contains("--no-write-bitmap-index"));
    assert!(run(repo, &["--keep-largest-pack"], &format!("--keep-largest-pack {prune}"))[0].contains("--keep-pack"));
    run(repo, &["--no-cruft"], "--prune=2.weeks.ago");
    run(repo, &["--no-prune"], "--cruft");
    run(repo, &["--aggressive", "--prune=now"], "--no-reuse --depth=50 --window=250 --cruft --prune=now");
    repo.git(&["config", "gc.repackFilter", "blob:none"]);
    run(repo, &["--max-cruft-size=1m"], &format!("--max-cruft-size=1048576 {prune}"));
    repo.git(&["config", "--unset", "gc.repackFilter"]);
    repo.git(&["config", "remote.origin.promisor", "true"]);
    run(repo, &[], prune);
    repo.git(&["config", "--unset", "remote.origin.promisor"]);

    let geometric = |repo: &mut Repo, auto: bool| {
        let mut args = vec!["maintenance", "run", "--quiet", "--no-detach", "--task=geometric-repack"];
        args.extend(auto.then_some("--auto"));
        let options = format!("--geometric {prune}{}", if auto { " --auto" } else { "" });
        compare_optimize(repo, &args, &options)
    };
    for seed in 40..44 {
        geometric(repo, true);
        unreachable(repo, seed);
        geometric(repo, false);
    }
    for value in ["0", "-1", "100000"] {
        repo.git(&["config", "maintenance.geometric-repack.auto", value]);
        geometric(repo, true);
    }
    repo.git(&["config", "core.multiPackIndex", "false"]);
    repo.git(&["config", "maintenance.geometric-repack.splitFactor", "4"]);
    geometric(repo, false);
}
