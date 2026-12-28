#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use fori_core::{FileDigest, HashKind, Id, Sha1, Sha256};
use fori_history::{Graph, History, Options, Order, Overrides, Parents};
use fori_odb::ObjectStore;

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;
struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Repo {
    fn init<H: HashKind>() -> Test<Self> {
        static SERIAL: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fori-history-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir)?;
        let repo = Self(dir);
        repo.git(&["init", "-q", "-b", "main", &format!("--object-format={}", H::FORMAT.name())], "")?;
        Ok(repo)
    }

    fn git(&self, args: &[&str], input: &str) -> Test<String> {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let git = git.canonicalize().map_err(|_| "set FORI_GIT to the upstream Git executable")?;
        let mut child = Command::new(git)
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        child.stdin.take().ok_or("missing pipe")?.write_all(input.as_bytes())?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            return Err(format!("git {args:?}: {}", out.status).into());
        }
        Ok(String::from_utf8(out.stdout)?)
    }

    fn list<H: HashKind>(&self, args: &[&str]) -> Test<Vec<Id<H>>> {
        self.git(args, "")?.lines().map(|s| Ok(Id::parse(s.as_bytes())?)).collect()
    }

    fn store<H: HashKind>(&self) -> Test<ObjectStore<H>> {
        Ok(ObjectStore::open(self.0.join(".git/objects"), &Default::default())?)
    }
}

#[test]
fn first_page() -> Test {
    let repo = Repo::init::<Sha1>()?;
    let mut input = String::new();
    for i in 0..20_000 {
        writeln!(input, "commit refs/heads/main\ncommitter A <a@b> {} +0000\ndata 1\nx\n", 1_700_000_000 + i)?;
    }
    repo.git(&["fast-import", "--quiet"], &input)?;
    let expected = repo.list::<Sha1>(&["rev-list", "--max-count=10", "HEAD"])?;
    let store = repo.store()?;
    let mut history = History::new(&store, Overrides::default());
    let tips = expected.get(..1).ok_or("empty history")?;
    let page = history
        .walk(tips, Options { max_count: Some(10), ..Default::default() })?
        .collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(page, expected);
    println!("--max-count=10 / 20,000: {} object reads", history.object_reads());
    assert_eq!(history.object_reads(), 11);
    Ok(())
}

fn random_history<H: HashKind>() -> Test {
    let repo = Repo::init::<H>()?;
    let mut input = String::new();
    let mut seed = 1307u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed >> 8
    };
    for i in 1..=81 {
        writeln!(
            input,
            "commit refs/heads/b{i}\nmark :{i}\nauthor B <b@b> 17000000{i:02} +0000\ncommitter A <a@b> {} +0000\ndata 2\n{i:02}",
            1_700_000_000 + next() % 9
        )?;
        match i {
            1..=3 => (),
            81 => writeln!(input, "from :35\nmerge :3")?,
            42 => writeln!(input, "from :41\nmerge :4\nmerge :12\nmerge :20")?,
            4 => writeln!(input, "from :1\nmerge :2")?,
            5 => writeln!(input, "from :2\nmerge :1")?,
            _ => {
                writeln!(input, "from :{}", i - 1)?;
                if next() % 3 == 0 || i == 6 {
                    writeln!(input, "merge :{}", if i == 6 { 4 } else { 1 + next() % (i - 2) })?;
                }
            }
        }
        let path = if i % 5 == 0 {
            "dir/café"
        } else if i % 3 == 0 {
            "file"
        } else {
            "other"
        };
        writeln!(input, "M 100644 inline {path}\ndata 2\n{i:02}\n")?;
    }
    repo.git(&["fast-import", "--quiet"], &input)?;
    let objects = repo.0.join(".git/objects");
    let single = objects.join("info/commit-graph");
    compare::<H>(&repo, None)?;
    let base = repo.git(&["rev-parse", "b35"], "")?;
    repo.git(&["commit-graph", "write", "--split=no-merge", "--stdin-commits"], &base)?;
    let partial = Graph::<H>::open(&objects).ok_or("missing partial graph")?;
    assert_eq!(partial.layer_count(), 1);
    compare(&repo, Some(partial))?;
    repo.git(&["commit-graph", "write", "--split=no-merge", "--reachable"], "")?;
    let chain = Graph::<H>::open(&objects).ok_or("missing chain")?;
    assert_eq!(chain.layer_count(), 2);
    assert!(chain.corrected_dates());
    compare(&repo, Some(chain))?;
    repo.git(&["-c", "commitGraph.generationVersion=1", "commit-graph", "write", "--reachable"], "")?;
    let whole = Graph::<H>::open(&objects).ok_or("missing whole graph")?;
    assert!(!whole.corrected_dates());
    compare(&repo, Some(whole))?;
    for version in [1, 2] {
        std::fs::remove_file(&single)?;
        repo.git(
            &[
                "-c",
                &format!("commitGraph.changedPathsVersion={version}"),
                "commit-graph",
                "write",
                "--reachable",
                "--changed-paths",
            ],
            "",
        )?;
        let graph = Graph::<H>::open(&objects).ok_or("missing filtered graph")?;
        let tip = Id::<H>::parse(repo.git(&["rev-parse", "b80"], "")?.trim().as_bytes())?;
        let filter = graph.filter(tip).ok_or("missing filter")?;
        assert_eq!(filter.version(), version);
        assert!(filter.maybe_changed("dir/café".as_bytes()));
        assert!(!filter.maybe_changed(b"never"));
        compare(&repo, Some(graph))?;
    }
    damage::<H>(std::fs::read(&single)?)?;
    check_overrides::<H>(&repo)?;
    let mut damaged = std::fs::read(&single)?;
    *damaged.last_mut().ok_or("no trailer")? ^= 1;
    std::fs::remove_file(&single)?;
    std::fs::write(single, damaged)?;
    assert!(Graph::<H>::open(&objects).is_none());
    Ok(())
}

fn check_overrides<H: HashKind>(repo: &Repo) -> Test {
    let ids = repo.list::<H>(&["rev-parse", "b80", "b79", "b4", "b5"])?;
    let &[tip, parent, a, b] = ids.as_slice() else { return Err("missing tips".into()) };
    let store = repo.store::<H>()?;
    let check = |overrides: Overrides<H>| -> Test {
        let graph = Graph::open(&repo.0.join(".git/objects")).ok_or("missing graph")?;
        let mut history = History::with_graph(&store, overrides, Some(graph));
        assert!(history.graph().is_none());
        let actual = history.walk(&[tip], Options::default())?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(actual, repo.list::<H>(&["-c", "advice.graftFileDeprecated=false", "rev-list", "b80"])?);
        Ok(())
    };
    let graft = format!("# boundary\n{parent} {a} {b}\n");
    let file = repo.0.join(".git/info/grafts");
    std::fs::write(&file, &graft)?;
    let mut overrides = Overrides::default();
    let mut bad = 0;
    overrides.read_grafts(graft.as_bytes(), |_| bad += 1);
    assert_eq!(bad, 0);
    check(overrides)?;
    let shallow = format!("{parent}\n");
    let boundary = repo.0.join(".git/shallow");
    std::fs::write(&boundary, &shallow)?;
    let mut overrides = Overrides::default();
    overrides.read_grafts(graft.as_bytes(), |_| bad += 1);
    overrides.read_shallow(shallow.as_bytes())?;
    check(overrides)?;
    std::fs::remove_file(file)?;
    std::fs::remove_file(boundary)?;
    repo.git(&["replace", "b79", "b4"], "")?;
    repo.git(&["replace", "b4", "b5"], "")?;
    let mut overrides = Overrides::default();
    overrides.replace(parent, a);
    overrides.replace(a, b);
    check(overrides)
}

fn damage<H: HashKind>(bytes: Vec<u8>) -> Test {
    let len = bytes.len().checked_sub(H::LEN).ok_or("short graph")?;
    let mut seed = 3321u32;
    for i in 0..2048 {
        let mut mutated = bytes.clone();
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        if let Some(byte) = mutated.get_mut(seed as usize % len) {
            *byte ^= 1 << (seed >> 29);
        }
        if i % 3 == 0 {
            assert!(Graph::<H>::parse(mutated).is_none());
            continue;
        }
        if i % 5 == 0 {
            mutated.truncate(seed as usize % len);
        } else {
            let (body, trailer) = mutated.split_at_mut(len);
            let mut hash = H::File::default();
            hash.update(body);
            trailer.copy_from_slice(hash.finish().as_bytes());
        }
        let _ = Graph::<H>::parse(mutated);
    }
    Ok(())
}

fn compare<H: HashKind>(repo: &Repo, graph: Option<Graph<H>>) -> Test {
    let tips = repo.list::<H>(&["rev-parse", "b80"])?;
    let store = repo.store()?;
    let mut history = History::with_graph(&store, Overrides::default(), graph);
    let ids = repo.list::<H>(&["rev-parse", "b4", "b5", "b80", "b81", "b35"])?;
    let &[a, b, left, right, common] = ids.as_slice() else { return Err("missing tips".into()) };
    let base_pos = history.position(common)?;
    let covered = history.get(base_pos)?.generation != u64::MAX;
    assert_eq!(covered, history.graph().is_some());
    assert_eq!(history.object_reads(), usize::from(!covered));
    assert_eq!(history.merge_bases(a, &[b])?, repo.list::<H>(&["merge-base", "--all", "b4", "b5"])?);
    assert_eq!(history.merge_bases(left, &[right])?, repo.list::<H>(&["merge-base", "--all", "b80", "b81"])?);
    assert_eq!(
        history.octopus(&[left, right, common])?,
        repo.list::<H>(&["merge-base", "--all", "--octopus", "b80", "b81", "b35"])?
    );
    assert!(history.is_ancestor(common, right)?);
    assert!(!history.is_ancestor(left, right)?);
    let counts = history.ahead_behind(left, right)?;
    assert_eq!(
        format!("{}\t{}\n", counts.ahead, counts.behind),
        repo.git(&["rev-list", "--left-right", "--count", "b80...b81"], "")?
    );
    let diff = history.excluding(&[left], &[right], Options::default())?.collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(diff, repo.list::<H>(&["rev-list", "b81..b80"])?);
    assert_eq!(diff, repo.list::<H>(&["rev-list", "b80", "^b81"])?);
    let symmetric = history.symmetric(left, right, Options::default())?.collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(symmetric, repo.list::<H>(&["rev-list", "b80...b81"])?);
    println!(
        "{} graph layers={:?} corrected={:?} reads before author order={}",
        H::FORMAT.name(),
        history.graph().map(Graph::layer_count),
        history.graph().map(Graph::corrected_dates),
        history.object_reads()
    );
    let tip_pos = history.position(left)?;
    if history.graph().is_some() && history.get(tip_pos)?.generation != u64::MAX {
        assert_eq!(history.object_reads(), 0);
    }
    let path = "dir/café";
    let paths = vec![path.as_bytes().to_vec()];
    let range_options = Options { paths: paths.clone(), ..Default::default() };
    let diff = history.excluding(&[left], &[right], range_options.clone())?.collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(diff, repo.list::<H>(&["rev-list", "b81..b80", "--", path])?);
    assert_eq!(diff, repo.list::<H>(&["rev-list", "b80", "^b81", "--", path])?);
    let symmetric = history.symmetric(left, right, range_options)?.collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(symmetric, repo.list::<H>(&["rev-list", "b80...b81", "--", path])?);
    for (arg, order) in
        [("--topo-order", Order::Topo), ("--date-order", Order::Date), ("--author-date-order", Order::AuthorDate)]
    {
        let options = Options { order, ..Default::default() };
        let ordered = history.walk(&tips, options.clone())?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(ordered, repo.list::<H>(&["rev-list", arg, "b80"])?, "{arg}");
        let symmetric = history.symmetric(left, right, options)?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(symmetric, repo.list::<H>(&["rev-list", arg, "b80...b81"])?, "{arg} symmetric");
        let options = Options { order, paths: paths.clone(), ..Default::default() };
        let ordered = history.walk(&tips, options.clone())?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(ordered, repo.list::<H>(&["rev-list", arg, "b80", "--", path])?, "{arg} path");
        let symmetric = history.symmetric(left, right, options)?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(symmetric, repo.list::<H>(&["rev-list", arg, "b80...b81", "--", path])?, "{arg} symmetric path");
    }
    for (args, options) in [
        (vec![], Options::default()),
        (vec!["--full-history"], Options { full_history: true, ..Default::default() }),
        (vec!["--first-parent"], Options { first_parent: true, ..Default::default() }),
        (
            vec!["--reverse", "--skip=3", "--max-count=11"],
            Options { reverse: true, skip: 3, max_count: Some(11), ..Default::default() },
        ),
        (vec!["--merges"], Options { parents: Parents::Merges, ..Default::default() }),
        (vec!["--no-merges"], Options { parents: Parents::NonMerges, ..Default::default() }),
        (vec!["--until=@1700000004"], Options { until: Some(1700000004), ..Default::default() }),
        (vec!["--since=@1700000002"], Options { since: Some(1700000002), ..Default::default() }),
    ] {
        let mut argv = vec!["rev-list"];
        argv.extend(args);
        argv.push("b80");
        let expected = repo.list::<H>(&argv)?;
        let actual = history.walk(&tips, options.clone())?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(actual, expected, "{argv:?}");
        argv.extend(["--", path]);
        let expected = repo.list::<H>(&argv)?;
        let filtered = history.graph().and_then(|g| g.filter(left)).is_some();
        let mut walk = history.walk(&tips, Options { paths: paths.clone(), ..options })?;
        let actual = walk.by_ref().collect::<fori_core::Result<Vec<_>>>()?;
        if filtered && argv.len() == 4 {
            assert!(walk.bloom_skips() > 0);
            println!("{} Bloom skips: {}", H::FORMAT.name(), walk.bloom_skips());
        }
        assert_eq!(actual, expected, "{argv:?}");
    }
    Ok(())
}

#[test]
fn sha1() -> Test {
    random_history::<Sha1>()
}

#[test]
fn sha256() -> Test {
    random_history::<Sha256>()
}
