//! Writes, reads and verifies commit-graph files, and compares the files and what
//! is reported with upstream git. Each step is done by a worker process.

mod common;

use common::{Repo, job, open, worker_output};
use gitcore::bloom::{
    BloomFilterSettings, bloom_keyvec_new, get_bloom_filter, load_bloom_filter_from_graph, test_bloom_murmur3_seeded,
};
use gitcore::bswap::{get_be32, get_be64};
use gitcore::commit::{list_iter, lookup_commit};
use gitcore::commit_graph::{
    COMMIT_GRAPH_NO_WRITE_BLOOM_FILTERS, COMMIT_GRAPH_VERIFY_SHALLOW, COMMIT_GRAPH_WRITE_APPEND,
    COMMIT_GRAPH_WRITE_BLOOM_FILTERS, COMMIT_GRAPH_WRITE_REACHABLE, COMMIT_GRAPH_WRITE_SPLIT, CommitGraphSplit,
    CommitGraphWriteOptions, commit_graph_generation, commit_graph_verify, commit_graph_write,
    ensure_generations_valid, get_bloom_filter_settings, get_commit_graph_chain_filename, get_commit_graph_filename,
    load_commit_graph_chain_fd_st, load_commit_graph_one_fd_st, open_commit_graph, open_commit_graph_chain,
    prepare_commit_graph, read_commit_graph_one,
};
use gitcore::hex::get_oid_hex;
use gitcore::oidset::OidSet;
use gitcore::replace_object::disable_replace_refs;
use gitcore::repository::Repository;
use gitcore::string_list::StringList;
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
    if job.starts_with("write") || job.starts_with("verify") {
        disable_replace_refs();
    }
    let mut words = job.split_whitespace();
    let ret = match words.next().unwrap() {
        "write" => write(repo, words, &input),
        "verify" => verify(repo, words.next() == Some("--shallow")),
        "log" => {
            let commits: Vec<_> = input
                .lines()
                .map(|l| lookup_commit(repo, &get_oid_hex(l.as_bytes(), repo.hash_algo()).unwrap()).unwrap())
                .collect();
            for c in &commits {
                assert_eq!(c.parse(repo), 0);
            }
            for c in &commits {
                let parents: Vec<String> = list_iter(c.parents()).map(|p| p.object.oid.to_string()).collect();
                println!("> {} {} {} {}", c.object.oid, c.tree_oid(repo).unwrap(), c.date(), parents.join(" "));
            }
            let in_graph: Vec<u64> = commits.iter().map(|c| commit_graph_generation(*c)).collect();
            ensure_generations_valid(repo, &commits);
            for (c, was) in commits.iter().zip(in_graph) {
                let now = commit_graph_generation(*c);
                assert!(now != 0 && now < u64::MAX >> 1 && (was == now || was == u64::MAX >> 1));
                if prepare_commit_graph(repo).is_some() {
                    eprintln!("{} generation {now}", c.object.oid);
                }
            }
            0
        }
        "bloom-filters" => {
            let g = read_commit_graph_one(repo, b".git/objects").unwrap();
            for pos in 0..g.num_commits + g.num_commits_in_base {
                if let Some(filter) = load_bloom_filter_from_graph(&g, pos).filter(|f| !f.data().is_empty()) {
                    println!("> {}", filter.data().iter().map(|b| format!("{b:02x}")).collect::<String>());
                }
            }
            0
        }
        // For lines with a commit and a path that it changes
        "bloom-paths" => {
            let settings = get_bloom_filter_settings(repo).unwrap();
            for line in input.lines() {
                let (hex, path) = line.split_once(' ').unwrap();
                let c = lookup_commit(repo, &get_oid_hex(hex.as_bytes(), repo.hash_algo()).unwrap()).unwrap();
                let filter = get_bloom_filter(repo, c).unwrap();
                let keys = bloom_keyvec_new(path.as_bytes(), &settings);
                assert_eq!(keys.len(), path.split('/').count());
                assert_eq!(filter.contains_vec(&keys), Some(true));
                let other = bloom_keyvec_new(format!("{path}/no such/file").as_bytes(), &settings);
                println!("> {}", i32::from(filter.data().len() > 2 && filter.contains_vec(&other) == Some(true)));
            }
            0
        }
        _ => panic!("unknown job {job}"),
    };
    println!("> {ret}");
}

fn write<'a>(repo: &'static Repository, words: impl Iterator<Item = &'a str>, input: &str) -> i32 {
    let mut opts = CommitGraphWriteOptions::default();
    let mut packs: StringList = StringList::new();
    let mut commits = OidSet::default();
    let (mut stdin_packs, mut stdin_commits) = (false, false);
    for word in words {
        let value = word.split_once('=').and_then(|(_, value)| value.parse().ok());
        match word.split_once('=').map_or(word, |(name, _)| name) {
            "--reachable" => opts.flags |= COMMIT_GRAPH_WRITE_REACHABLE,
            "--append" => opts.flags |= COMMIT_GRAPH_WRITE_APPEND,
            "--changed-paths" => opts.flags |= COMMIT_GRAPH_WRITE_BLOOM_FILTERS,
            "--no-changed-paths" => opts.flags |= COMMIT_GRAPH_NO_WRITE_BLOOM_FILTERS,
            "--split" => {
                opts.flags |= COMMIT_GRAPH_WRITE_SPLIT;
                opts.split_flags = match word {
                    "--split=no-merge" => CommitGraphSplit::MergeProhibited,
                    "--split=replace" => CommitGraphSplit::Replace,
                    _ => CommitGraphSplit::Unspecified,
                };
            }
            "--size-multiple" => opts.size_multiple = value.unwrap(),
            "--max-commits" => opts.max_commits = value.unwrap(),
            "--max-new-filters" => opts.max_new_filters = value.unwrap(),
            "--expire-time" => opts.expire_time = 1_000_000_000,
            "--stdin-packs" => {
                input.lines().for_each(|l| _ = packs.append(format!(".git/objects/pack/{l}")));
                stdin_packs = true;
            }
            "--stdin-commits" => {
                commits.extend(input.lines().map(|l| get_oid_hex(l.as_bytes(), repo.hash_algo()).unwrap()));
                stdin_commits = true;
            }
            _ => panic!("unknown option {word}"),
        }
    }
    opts.pack_indexes = stdin_packs.then_some(&packs);
    opts.commits = stdin_commits.then_some(&commits);
    i32::from(commit_graph_write(repo, b".git/objects", &opts) != 0)
}

/// As the builtin
fn verify(repo: &'static Repository, shallow: bool) -> i32 {
    let dir = repo.objects().source().files().primary().abspath();
    let mut incomplete = false;
    let graph = if let Some((fd, st)) = open_commit_graph(&get_commit_graph_filename(dir)) {
        load_commit_graph_one_fd_st(repo, dir, fd, &st).map(Rc::new)
    } else if let Some((fd, st)) = open_commit_graph_chain(&get_commit_graph_chain_filename(dir), repo.hash_algo()) {
        let graph;
        (graph, incomplete) = load_commit_graph_chain_fd_st(repo.objects(), fd, &st);
        graph
    } else {
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::NotFound {
            eprintln!("fatal: could not open commit-graph chain: {err}");
            return 128;
        }
        return 0;
    };
    if graph.is_none() {
        return 1;
    }
    let ret = commit_graph_verify(graph.as_ref(), if shallow { COMMIT_GRAPH_VERIFY_SHALLOW } else { 0 });
    if incomplete {
        eprintln!("error: one or more commit-graph chain files could not be loaded");
    }
    ret | i32::from(incomplete)
}

fn info(repo: &Repo) -> PathBuf {
    repo.dir.join(".git/objects/info")
}

/// The commit-graph files.
fn graphs(repo: &Repo) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    for dir in ["", "commit-graphs/"] {
        for entry in std::fs::read_dir(info(repo).join(dir)).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let name = path.file_name().unwrap().to_string_lossy();
                files.insert(format!("{dir}{name}"), std::fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn restore(repo: &Repo, files: &BTreeMap<String, Vec<u8>>) {
    for name in graphs(repo).keys() {
        std::fs::remove_file(info(repo).join(name)).unwrap();
    }
    for (name, data) in files {
        std::fs::write(info(repo).join(name), data).unwrap();
    }
}

fn messages(repo: &Repo, err: &[u8]) -> String {
    let dir = std::fs::canonicalize(&repo.dir).unwrap();
    String::from_utf8_lossy(err).replace(&format!("{}/", dir.display()), "")
}

/// Runs the same with upstream and ori, starting from the same files.
fn compare_with(repo: &Repo, args: &str, input: &str) {
    let before = graphs(repo);
    let theirs =
        repo.try_git(&[&["commit-graph"], &args.split_whitespace().collect::<Vec<_>>()[..]].concat(), input.as_bytes());
    let their_files = graphs(repo);
    restore(repo, &before);
    let ours = repo.worker("worker", args, input.as_bytes());
    let their_messages = messages(repo, &theirs.stderr);
    if !their_messages.contains("fatal: could not open commit-graph chain") {
        assert_eq!(messages(repo, &ours.stderr), their_messages, "{args}");
    }
    if ours.status.success() {
        assert_eq!(worker_output(&ours), format!("{}\n", theirs.status.code().unwrap()), "{args}");
    } else {
        assert!(!theirs.status.success(), "{args}");
    }
    let ours = graphs(repo);
    assert_eq!(ours.keys().collect::<Vec<_>>(), their_files.keys().collect::<Vec<_>>(), "{args}");
    assert!(ours == their_files, "{args}");
}

fn compare(repo: &Repo, args: &str) {
    compare_with(repo, args, "");
    if args.starts_with("write") {
        compare_with(repo, "verify", "");
    }
}

/// Reads all commits, and compares them and their generations.
fn read(repo: &Repo) {
    let commits = repo.git(&["rev-list", "--all"]);
    let out = repo.worker("worker", "log", commits.as_bytes());
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let theirs = repo.git(&["-c", "core.commitGraph=false", "log", "--all", "--format=%H %T %ct %P"]);
    let sorted = |text: &str| {
        let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
        lines.sort();
        lines
    };
    assert_eq!(sorted(worker_output(&out).trim_end_matches("0\n")), sorted(&theirs));
    let args: Vec<&str> = ["read-graph", "commit-info"].into_iter().chain(commits.lines()).collect();
    let theirs = String::from_utf8(repo.test_tool(&args).stdout).unwrap();
    let ours = String::from_utf8(out.stderr).unwrap();
    let ours = ours.lines().filter(|l| theirs.contains(&l[..l.find(' ').unwrap()]));
    assert_eq!(sorted(&ours.map(|l| format!("{l}\n")).collect::<String>()), sorted(&theirs));
}

/// Adds commits whose dates are not in order, with merges of up to five parents.
fn import(repo: &Repo, branch: &str, commits: usize, dates: &[u64]) {
    let mut stream = Vec::new();
    for n in 1..=commits {
        let date = dates[n % dates.len()] + n as u64;
        write!(stream, "commit refs/heads/{branch}\nmark :{n}\ncommitter C <c@example.com> {date} +0000\n").unwrap();
        write!(stream, "data {}\n{branch}\n", branch.len()).unwrap();
        if n > 1 {
            writeln!(stream, "from :{}", if n % 7 == 0 { n / 2 } else { n - 1 }).unwrap();
        }
        if n > 12 && n % 5 == 0 {
            for back in 2..2 + n / 5 % 5 {
                writeln!(stream, "merge :{}", n - 2 * back).unwrap();
            }
        }
        write!(stream, "M 100644 inline dir{}/sub/{n}\ndata 2\n{}\n", n % 3, n % 10).unwrap();
    }
    repo.git_in(&["fast-import", "--quiet", "--force"], &stream);
}

const DATES: &[u64] = &[1_700_000_000, 1_600_000_000, 1_700_000_500];
/// Dates that need the overflow chunk, and zero.
const FAR_DATES: &[u64] = &[1_700_000_000, 12_000_000_000, 0, 500];

fn formats(test: impl Fn(&Repo)) {
    for format in ["sha1", "sha256"] {
        let Some(repo) = Repo::new(format) else { return };
        std::fs::create_dir_all(info(&repo).join("commit-graphs")).unwrap();
        test(&repo);
    }
}

#[test]
fn single_file() {
    formats(|repo| {
        compare(repo, "write");
        compare(repo, "write --reachable");
        import(repo, "a", 40, DATES);
        repo.git(&["tag", "-a", "-m", "tag", "v1", "a"]);
        compare(repo, "write --reachable");
        read(repo);
        import(repo, "b", 30, FAR_DATES);
        repo.git(&["repack", "-dq"]);
        read(repo); // some are not in the graph
        compare(repo, "write");
        read(repo);
        let some = repo.git(&["rev-parse", "a~5", "b~3"]);
        compare_with(repo, "write --stdin-commits", &some);
        compare_with(repo, "write --stdin-commits --append", &repo.git(&["rev-parse", "a"]));
        let mut packs = repo.packs("idx");
        packs.sort();
        let name = packs[0].file_name().unwrap().to_str().unwrap();
        compare_with(repo, "write --stdin-packs", &format!("{name}\n"));
        compare_with(repo, "write --stdin-packs", "none.idx\n");
        repo.git(&["config", "commitGraph.generationVersion", "1"]);
        compare(repo, "write --reachable");
        read(repo);
        repo.git(&["config", "core.commitGraph", "false"]);
        compare(repo, "write --reachable");
        read(repo);
    });
}

#[test]
fn incompatible_repositories() {
    formats(|repo| {
        import(repo, "a", 10, DATES);
        compare(repo, "write --reachable");
        repo.git(&["replace", "a~3", "a~4"]);
        read(repo);
        compare(repo, "write --reachable --split");
        repo.git(&["replace", "-d", repo.git(&["rev-parse", "a~3"]).trim()]);
        std::fs::write(repo.dir.join(".git/shallow"), repo.git(&["rev-parse", "a~5"])).unwrap();
        compare(repo, "write --reachable --split");
    });
}

#[test]
fn chains() {
    formats(|repo| {
        compare(repo, "write --reachable --split=replace");
        import(repo, "a", 60, DATES);
        compare(repo, "write --reachable --split");
        for (branch, commits) in [("b", 20), ("c", 9), ("d", 3)] {
            import(repo, branch, commits, if branch == "c" { FAR_DATES } else { DATES });
            compare(repo, "write --reachable --split=no-merge");
            compare(repo, "verify --shallow");
            read(repo);
        }
        assert_eq!(graphs(repo).len(), 5);
        // A layer without corrected commit dates
        repo.git(&["config", "commitGraph.generationVersion", "1"]);
        import(repo, "e", 2, DATES);
        compare(repo, "write --reachable --split=no-merge");
        repo.git(&["config", "--unset", "commitGraph.generationVersion"]);
        read(repo);
        let mixed = graphs(repo);
        import(repo, "f", 4, DATES);
        compare(repo, "write --reachable --split --size-multiple=1");
        read(repo);
        for args in ["--split", "--split --max-commits=5", "--split --size-multiple=100", "--split=replace", ""] {
            restore(repo, &mixed);
            compare(repo, format!("write --reachable {args}").trim_end());
            read(repo);
            compare(repo, format!("write --reachable {args} --expire-time=2001-09-09").trim_end());
        }
        // A chain on top of a single file
        import(repo, "g", 4, DATES);
        compare(repo, "write --reachable --split=no-merge");
        assert!(!graphs(repo).contains_key("commit-graph"));
        compare(repo, "write --reachable");
    });
}

#[test]
fn chain_with_alternate() {
    formats(|repo| {
        import(repo, "a", 50, DATES);
        repo.git(&["commit-graph", "write", "--reachable"]);
        repo.git(&["clone", "-q", "--shared", "--bare", "-c", "maintenance.auto=false", ".", "other"]);
        // Use the clone's object directory in place, with its alternate
        let objects = repo.dir.join("other/objects");
        let old = repo.dir.join(".git/objects");
        let alternate = repo.dir.join("alternate");
        std::fs::rename(&old, &alternate).unwrap();
        std::fs::rename(objects, &old).unwrap();
        std::fs::write(old.join("info/alternates"), format!("{}\n", alternate.display())).unwrap();
        std::fs::create_dir_all(info(repo).join("commit-graphs")).unwrap();
        read(repo);
        import(repo, "b", 30, DATES);
        let before = std::fs::read(alternate.join("info/commit-graph")).unwrap();
        compare(repo, "write --reachable --split");
        repo.git_in(
            &["commit-graph", "write", "--reachable", "--split", "--object-dir", alternate.to_str().unwrap()],
            b"",
        );
        assert!(!before.is_empty());
        import(repo, "c", 5, DATES);
        compare(repo, "write --reachable --split");
        read(repo);
        import(repo, "d", 5, DATES);
        compare(repo, "write --reachable --split");
        read(repo);
    });
}

fn chunk(data: &[u8], id: &[u8; 4]) -> usize {
    let toc = (0..usize::from(data[6])).map(|i| 8 + 12 * i).find(|&at| data[at..at + 4] == *id).unwrap();
    get_be64(data, toc + 4) as usize
}

/// Nothing is verified when a graph is used, so that only the verification is
/// compared for all damages.
#[test]
fn damaged_files() {
    formats(|repo| {
        import(repo, "a", 40, FAR_DATES);
        repo.git(&["commit-graph", "write", "--reachable"]);
        let good = std::fs::read(info(repo).join("commit-graph")).unwrap();
        let rawsz = if good[5] == 1 { 20 } else { 32 };
        let data = chunk(&good, b"CDAT");
        let set = |at: usize, value: u32| move |d: &mut Vec<u8>| d[at..at + 4].copy_from_slice(&value.to_be_bytes());
        let last = get_be32(&good, chunk(&good, b"OIDF") + 4 * 255);
        let merge = (0..last as usize)
            .map(|i| data + i * (rawsz + 16) + rawsz + 4)
            .find(|&at| get_be32(&good, at) & 0x8000_0000 != 0)
            .unwrap();
        type Damage<'a> = Box<dyn Fn(&mut Vec<u8>) + 'a>;
        let mut damages: Vec<(String, Damage<'_>)> = vec![
            ("signature".into(), Box::new(|d| d[0] = 1)),
            ("version".into(), Box::new(|d| d[4] = 2)),
            ("hash version".into(), Box::new(|d| d[5] = 3)),
            ("chunk count".into(), Box::new(|d| d[6] += 1)),
            ("fewer chunks".into(), Box::new(|d| d[6] -= 1)),
            ("many chunks".into(), Box::new(|d| d[6] = 255)),
            ("fanout order".into(), Box::new(set(chunk(&good, b"OIDF") + 40, 0xffff))),
            ("fanout value".into(), Box::new(set(chunk(&good, b"OIDF") + 1016, last))),
            ("commit count".into(), Box::new(set(chunk(&good, b"OIDF") + 1020, last + 1))),
            ("name".into(), Box::new(|d| d[chunk(&good, b"OIDL") + 5] ^= 1)),
            ("name order".into(), Box::new(|d| d[chunk(&good, b"OIDL") + rawsz] = 0)),
            ("tree".into(), Box::new(|d| d[data + 3] ^= 1)),
            ("first parent".into(), Box::new(set(data + rawsz, 3))),
            ("no first parent".into(), Box::new(set(data + rawsz, 0x7000_0000))),
            ("bad first parent".into(), Box::new(set(data + rawsz, 0x1000_0000))),
            ("second parent".into(), Box::new(set(data + rawsz + 4, 3))),
            ("no more parents".into(), Box::new(set(merge, 0x7000_0000))),
            ("edge out of bounds".into(), Box::new(set(merge, 0x8000_4000))),
            ("other edges".into(), Box::new(set(merge, 0x8000_0001))),
            ("edge parent".into(), Box::new(set(chunk(&good, b"EDGE"), 1))),
            ("bad edge parent".into(), Box::new(set(chunk(&good, b"EDGE"), 0x100_0000))),
            ("last edge".into(), Box::new(set(chunk(&good, b"EDGE"), 0x8000_0001))),
            ("generation".into(), Box::new(set(chunk(&good, b"GDA2") + 8, 0))),
            ("overflow".into(), Box::new(set(chunk(&good, b"GDA2") + 8, 0x8000_1000))),
            ("overflow value".into(), Box::new(|d| d[chunk(&good, b"GDO2") + 4] ^= 1)),
            (
                "no overflow chunk".into(),
                Box::new(|d| {
                    let at = (0..10).map(|i| 8 + 12 * i).find(|&at| d[at..at + 4] == *b"GDO2").unwrap();
                    d[at] = b'g';
                }),
            ),
            ("date".into(), Box::new(|d| d[data + rawsz + 15] ^= 1)),
            ("checksum".into(), Box::new(|d| *d.last_mut().unwrap() ^= 1)),
            ("tiny".into(), Box::new(|d| d.truncate(100))),
            ("empty".into(), Box::new(Vec::clear)),
            ("truncated".into(), Box::new(|d| d.truncate(good.len() - 600))),
        ];
        for id in [b"OIDF", b"OIDL", b"CDAT", b"GDA2", b"EDGE"] {
            let at = (0..10).map(|i| 8 + 12 * i).find(|&at| good[at..at + 4] == *id).unwrap();
            damages.push((format!("missing chunk at {at}"), Box::new(move |d| d[at] = b'x')));
            damages
                .push((format!("offset of chunk at {at}"), Box::new(move |d| d[at + 11] = d[at + 11].wrapping_sub(8))));
        }
        for (what, damage) in damages {
            eprintln!("damage: {what}");
            let mut bad = good.clone();
            damage(&mut bad);
            restore(repo, &BTreeMap::from([("commit-graph".into(), bad)]));
            compare(repo, "verify");
        }
        // Topological levels
        repo.git(&["-c", "commitGraph.generationVersion=1", "commit-graph", "write", "--reachable"]);
        let good = std::fs::read(info(repo).join("commit-graph")).unwrap();
        for level in [0, 1, 0x3fff_ffff] {
            let mut bad = good.clone();
            set(chunk(&good, b"CDAT") + rawsz + 8, level << 2)(&mut bad);
            restore(repo, &BTreeMap::from([("commit-graph".into(), bad)]));
            compare(repo, "verify");
        }
    });
}

/// As [`read`], but upstream may refuse to use the graph.
fn read_damaged(repo: &Repo, commits: &str) {
    let theirs = repo.try_git(&["rev-list", "--all"], b"");
    if theirs.status.success() {
        return read(repo);
    }
    let ours = repo.worker("worker", "log", commits.as_bytes());
    assert!(!ours.status.success());
    assert_eq!(messages(repo, &ours.stderr), messages(repo, &theirs.stderr));
}

#[test]
fn damaged_chains() {
    formats(|repo| {
        for (branch, commits) in [("a", 30), ("b", 10), ("c", 3)] {
            import(repo, branch, commits, DATES);
            repo.git(&["commit-graph", "write", "--reachable", "--split=no-merge"]);
        }
        let good = graphs(repo);
        let commits = repo.git(&["rev-list", "--all"]);
        let chain = String::from_utf8(good["commit-graphs/commit-graph-chain"].clone()).unwrap();
        let lines: Vec<&str> = chain.lines().collect();
        let chains = [
            String::new(),
            "short\n".to_owned(),
            chain.trim_end().to_owned(),
            format!("{}\n", lines[0]),
            format!("{}\n{}\n", lines[1], lines[0]),
            format!("{}\n{}\n{}\n", lines[0], lines[2], lines[1]),
            format!("{}\n{}\n", lines[0], "x".repeat(lines[0].len())),
            format!("{}\n{}\n", lines[0], "0".repeat(lines[0].len())),
            chain.replace('\n', "\r\n"),
        ];
        for chain in chains {
            let mut files = good.clone();
            files.insert("commit-graphs/commit-graph-chain".into(), chain.clone().into_bytes());
            restore(repo, &files);
            compare(repo, "verify");
            read_damaged(repo, &commits);
            compare_with(repo, "write --reachable --split", "");
        }
        // Damage the list of bases and the content of layers
        for (layer, line) in lines.iter().enumerate() {
            let name = format!("commit-graphs/graph-{line}.graph");
            for at in [0, 1] {
                let mut files = good.clone();
                let data = files.get_mut(&name).unwrap();
                let id = if at == 0 { b"CDAT" } else { b"BASE" };
                if layer == 0 && at == 1 {
                    continue;
                }
                let at = chunk(data, id) + 2;
                data[at] ^= 1;
                restore(repo, &files);
                compare(repo, "verify");
                compare(repo, "verify --shallow");
            }
            let mut files = good.clone();
            files.remove(&name);
            restore(repo, &files);
            compare(repo, "verify");
            read_damaged(repo, &commits);
        }
    });
}

fn bloom_filters(repo: &Repo) {
    let theirs = String::from_utf8(repo.test_tool(&["read-graph", "bloom-filters"]).stdout).unwrap();
    let out = repo.worker("worker", "bloom-filters", b"");
    assert_eq!(worker_output(&out), theirs + "0\n", "{}", String::from_utf8_lossy(&out.stderr));
}

/// Existing filters are read and kept; upstream computes them.
#[test]
fn changed_path_filters() {
    formats(|repo| {
        import(repo, "a", 40, DATES);
        repo.git(&[
            "-c",
            "commitGraph.changedPathsVersion=1",
            "commit-graph",
            "write",
            "--reachable",
            "--changed-paths",
        ]);
        bloom_filters(repo);
        let v1 = graphs(repo);
        compare(repo, "write --reachable");
        assert!(graphs(repo) == v1);
        let paths: String =
            (repo.git(&["log", "a", "--no-merges", "--format=", "--raw", "--no-abbrev", "--root"]).lines())
                .zip(repo.git(&["log", "a", "--no-merges", "--format=%H"]).lines())
                .map(|(raw, commit)| format!("{commit} {}\n", raw.split('\t').next_back().unwrap()))
                .collect();
        let out = repo.worker("worker", "bloom-paths", paths.as_bytes());
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(worker_output(&out).matches('1').count() < 5);
        // Upgraded, as all paths are ASCII
        repo.git(&["config", "commitGraph.changedPathsVersion", "2"]);
        compare(repo, "write --reachable --changed-paths");
        bloom_filters(repo);
        assert!(graphs(repo) != v1);
        compare(repo, "write --reachable --split --changed-paths");
        compare(repo, "write --reachable --no-changed-paths");
        // Filters that may not be computed
        restore(repo, &v1);
        compare(repo, "write --reachable --changed-paths --max-new-filters=0");
        restore(repo, &v1);
        import(repo, "b", 5, DATES);
        compare(repo, "write --reachable --changed-paths --max-new-filters=0 --split=no-merge");
        bloom_filters(repo);
        repo.git(&["config", "commitGraph.changedPathsVersion", "3"]);
        compare(repo, "write --reachable");
    });
}

/// Filters are computed from the changes of commits.
#[test]
fn computes_changed_path_filters() {
    formats(|repo| {
        import(repo, "a", 40, DATES);
        import(repo, "b", 9, DATES);
        let mut stream = String::from("commit refs/heads/c\ncommitter C <c@example.com> 1700000000 +0000\ndata 0\n");
        let commit = |s: &mut String, n| {
            *s += &format!("commit refs/heads/c\ncommitter C <c@example.com> {} +0000\ndata 0\n", 1_700_000_001 + n);
        };
        // More paths than a filter covers, once only because of the directories
        (0..600).for_each(|i| stream += &format!("M 100644 inline many/{i}\ndata 2\n{}\n", i % 10));
        commit(&mut stream, 0);
        (0..500).for_each(|i| stream += &format!("M 100755 inline d{}/e{i}/f\ndata 1\nx\n", i % 20));
        commit(&mut stream, 1);
        (0..511).for_each(|i| stream += &format!("M 100644 inline few/{i}\ndata 1\ny\n"));
        // No changes, names that are not ASCII, and a removed directory
        commit(&mut stream, 2);
        commit(&mut stream, 3);
        stream += "M 100644 inline \"\\303\\244/\\303\\266\"\ndata 1\nx\n";
        commit(&mut stream, 4);
        stream += "D few\nD d1\nR many moved\n";
        repo.git_in(&["fast-import", "--quiet"], stream.as_bytes());
        for version in ["1", "2"] {
            repo.git(&["config", "commitGraph.changedPathsVersion", version]);
            restore(repo, &BTreeMap::new());
            compare(repo, "write --reachable --changed-paths");
            bloom_filters(repo);
            restore(repo, &BTreeMap::new());
            compare(repo, "write --reachable --changed-paths --max-new-filters=10");
            compare(repo, "write --reachable --changed-paths --split --max-new-filters=12");
        }
        // Computed again, as the version differs and there are other names
        repo.git(&["config", "commitGraph.changedPathsVersion", "1"]);
        compare(repo, "write --reachable --changed-paths");
        bloom_filters(repo);
    });
}

#[test]
fn damaged_filters() {
    formats(|repo| {
        import(repo, "a", 40, DATES);
        repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"]);
        let good = std::fs::read(info(repo).join("commit-graph")).unwrap();
        let index = chunk(&good, b"BIDX");
        for (at, value) in [(index + 8, 0xffff), (index + 8, 0), (index + 156, 0xffff_ffff)] {
            let mut bad = good.clone();
            bad[at..at + 4].copy_from_slice(&u32::to_be_bytes(value));
            restore(repo, &BTreeMap::from([("commit-graph".into(), bad)]));
            let theirs = repo.test_tool(&["read-graph", "bloom-filters"]);
            let ours = repo.worker("worker", "bloom-filters", b"");
            assert_eq!(worker_output(&ours), String::from_utf8(theirs.stdout).unwrap() + "0\n");
            assert_eq!(messages(repo, &ours.stderr), messages(repo, &theirs.stderr));
        }
        for id in [b"BIDX", b"BDAT"] {
            let at = (0..10).map(|i| 8 + 12 * i).find(|&at| good[at..at + 4] == *id).unwrap();
            for byte in [at, at + 11] {
                let mut bad = good.clone();
                bad[byte] = bad[byte].wrapping_sub(8);
                restore(repo, &BTreeMap::from([("commit-graph".into(), bad)]));
                compare(repo, "verify");
            }
        }
    });
}

#[test]
fn bloom_hashes() {
    let Some(repo) = Repo::new("sha1") else { return };
    let settings = BloomFilterSettings::default();
    for text in ["", "a", "Hello world!", "The quick brown fox jumps over the lazy dog", "\u{e9}t\u{e9}/\u{3042}"] {
        let theirs = String::from_utf8(repo.test_tool(&["bloom", "get_murmur3", text]).stdout).unwrap();
        let hash = test_bloom_murmur3_seeded(0, text.as_bytes(), 2);
        assert_eq!(format!("Murmur3 Hash with seed=0:0x{hash:08x}\n"), theirs);
        let theirs = String::from_utf8(repo.test_tool(&["bloom", "generate_filter", text]).stdout).unwrap();
        let key = &bloom_keyvec_new(text.replace('/', "_").as_bytes(), &settings)[0];
        if !text.contains('/') {
            let hashes: String = key.0.iter().map(|hash| format!("0x{hash:08x}|")).collect();
            assert!(theirs.contains(&hashes), "{theirs} {hashes}");
        }
    }
    let same = test_bloom_murmur3_seeded(0, b"\x99\xaa\xbb", 1) == test_bloom_murmur3_seeded(0, b"\x99\xaa\xbb", 2);
    assert_eq!(same, std::ffi::c_char::MIN == 0);
}
