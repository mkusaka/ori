#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use fori_core::{FileDigest, HashKind, Id, Sha1, Sha256};
use fori_history::{Commit, Graph, History, Options, Order, Overrides, Parents, Tag};
use fori_odb::ObjectStore;

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;
struct Repo(PathBuf);

#[test]
fn split_graph_opens_the_validated_chain_spelling() {
    let line = "aB".repeat(32);
    let mut opened = Vec::new();
    for input in [line.clone(), line.replacen('B', "/", 1)] {
        assert!(
            Graph::<Sha256>::open_split_for_write(input.as_bytes(), |id, name| {
                opened.push((id.to_string(), name.to_owned()));
                Ok(Vec::new())
            })
            .is_err()
        );
    }
    assert_eq!(opened, [(line.to_ascii_lowercase(), format!("graph-{line}.graph"))]);
}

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
fn graph_threshold_counts_new_names_without_losing_parent_validation() -> Test {
    use fori_core::ObjectKind;
    use fori_history::encode_commit;

    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let store = repo.store::<H>()?;
        let tree = store.write(ObjectKind::Tree, b"")?;
        let who = b"A <a@b> 1700000000 +0000";
        let commit = |parents: &[Id<H>], tag: u8| {
            store.write(ObjectKind::Commit, &encode_commit(tree, parents, who, who, &[tag, b'\n']))
        };
        let root = commit(&[], 1)?;
        let base = commit(&[root], 2)?;
        let left = commit(&[base], 3)?;
        let right = commit(&[base], 4)?;
        let merge = commit(&[right, left, right, base], 5)?;
        let tip = commit(&[merge], 6)?;
        let base_bytes = Graph::encode_layer(&store, &[base], None, true, None)?.ok_or("base")?.bytes;
        let graph = Graph::<H>::parse(base_bytes).ok_or("base graph")?;
        let tips = [base, tip, left, root, left, tip];
        for (prior, expected) in [(Some(&graph), 4), (None, 6)] {
            for limit in 0..=8 {
                assert_eq!(Graph::needs_layer(&store, &tips, prior, limit)?, expected >= limit);
            }
            let full = Graph::encode_layer(&store, &tips, prior, true, None)?.ok_or("full")?;
            assert_eq!(full.count, expected);
        }
        // Reaching the threshold in a callback does not excuse a malformed
        // parent later in the same commit, or force a read of its parents.
        let bad = store.write(
            ObjectKind::Commit,
            format!("tree {tree}\nparent {base}\nparent {}\n\n", "z".repeat(2 * H::LEN)).as_bytes(),
        )?;
        let wrong = commit(&[tree], 7)?;
        assert!(Graph::needs_layer(&store, &[wrong], None, 2)?);
        for (start, limit, offender) in [(bad, 2, bad), (wrong, 3, tree)] {
            let threshold = Graph::needs_layer(&store, &[start], None, limit).unwrap_err();
            let full = Graph::encode_layer(&store, &[start], None, true, None).err().ok_or("expected refusal")?;
            assert_eq!(threshold.to_string(), full.to_string());
            assert!(threshold.to_string().contains(&offender.to_string()));
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn dated_limit_does_not_load_the_excluded_tail_of_a_merge_range() -> Test {
    use fori_core::ObjectKind;
    use fori_history::encode_commit;

    let repo = Repo::init::<Sha1>()?;
    let store = repo.store::<Sha1>()?;
    let tree = store.write(ObjectKind::Tree, b"")?;
    let commit = |parents: &[Id<Sha1>], time| {
        let who = format!("A <a@b> {time} +0000");
        store.write(ObjectKind::Commit, &encode_commit(tree, parents, who.as_bytes(), who.as_bytes(), b"message\n"))
    };
    let mut root = commit(&[], 1_699_999_000)?;
    for i in 1..160 {
        root = commit(&[root], 1_699_999_000 + i)?;
    }
    let base = commit(&[root], 1_700_000_200)?;
    let left = commit(&[base], 1_700_000_060)?;
    let right = commit(&[base], 1_700_000_050)?;
    let tip = commit(&[left, right], 1_700_000_010)?;
    let mut history = History::new(&store, Overrides::default());
    let actual = history.excluding(&[tip], &[base], Options::default())?.collect::<Result<Vec<_>, _>>()?;
    let expected = repo.list::<Sha1>(&["rev-list", &format!("{base}..{tip}")])?;
    assert_eq!(actual, expected);
    let counts = history.ahead_behind(tip, base)?;
    assert_eq!((counts.ahead, counts.behind), (3, 0));
    assert!(history.object_reads() < 20, "read {} commits", history.object_reads());
    Ok(())
}

#[test]
fn counts_follow_verified_parents_without_needing_dates() -> Test {
    use fori_core::ObjectKind;
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let store = repo.store::<H>()?;
        let tree = store.write(ObjectKind::Tree, b"")?;
        let write = |headers: &str| store.write(ObjectKind::Commit, format!("tree {tree}\n{headers}").as_bytes());
        let root = write("\nroot")?;
        let left = write(&format!("parent {root}\n\nleft"))?;
        let right = write(&format!("parent {root}\n\nright"))?;
        let tip = write(&format!("parent {left}\nparent {right}\n\nmerge"))?;
        let history = || History::new(&store, Overrides::default());
        assert_eq!(history().count_reachable(&[tip, right, tip], &[left])?, 2);
        assert_eq!(history().count_reachable(&[tip], &[])?, 4);
        let mut overrides = Overrides::default();
        overrides.keep_true_parents = true;
        overrides.shallow(tip);
        let shallow = History::new(&store, overrides);
        assert_eq!(shallow.graft_ids().collect::<Vec<_>>(), [tip]);
        assert_eq!(shallow.count_reachable(&[tip], &[])?, 1);
        let mut overrides = Overrides::default();
        overrides.replace(tip, right);
        overrides.graft(tip, vec![left]);
        assert_eq!(History::new(&store, overrides).count_reachable(&[tip], &[right])?, 2);
        let mut overrides = Overrides::default();
        overrides.replace(tip, right);
        assert_eq!(History::new(&store, overrides).count_reachable(&[tip], &[])?, 2);
        let truncated = write(&format!("parent {root}\n"))?;
        let bad_parent = write(&format!("parent {}\n\n", "z".repeat(H::LEN * 2)))?;
        let bad_tree = store.write(ObjectKind::Commit, b"tree invalid\n\n")?;
        for bad in [truncated, bad_tree, bad_parent, tree] {
            let mut overrides = Overrides::default();
            overrides.shallow(bad);
            assert!(History::new(&store, overrides).count_reachable(&[bad], &[]).is_err());
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn count_promotion_keeps_exclusions_and_the_first_failure() -> Test {
    use fori_core::ObjectKind;

    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let store = repo.store::<H>()?;
        let tree = store.write(ObjectKind::Tree, b"")?;
        let mut ids = Vec::new();
        for i in 0..8 {
            let body = format!("tree {tree}\n\nroot {i}");
            ids.push(store.write(ObjectKind::Commit, body.as_bytes())?);
        }
        let history = || History::new(&store, Overrides::default());
        for excluded in 0..=ids.len() {
            assert_eq!(history().count_reachable(&ids, &ids[..excluded])?, ids.len() - excluded);
        }
        let mut cycle = Overrides::default();
        cycle.graft(ids[4], vec![ids[0], ids[5], ids[4]]);
        cycle.graft(ids[5], vec![ids[4], ids[1]]);
        assert_eq!(History::new(&store, cycle).count_reachable(&ids[4..5], &ids[..4])?, 2);

        // Discover the fifth name from the first commit while two bad
        // parents are still queued. The first pending error must win.
        let blob = store.write(ObjectKind::Blob, b"not a commit")?;
        for (a, b) in [(tree, blob), (blob, tree)] {
            let mut graft = Overrides::default();
            graft.graft(ids[0], vec![ids[4], ids[0]]);
            let tips = [ids[0], a, b, ids[1]];
            let error = History::new(&store, graft).count_reachable(&tips, &[]).expect_err("wrong kind");
            assert_eq!(error.to_string(), format!("object {a} is not a commit"));
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn count_frontiers_match_git_and_cached_walks() -> Test {
    use fori_core::{Error, ObjectKind};
    use fori_history::{WalkBoundary, encode_commit};

    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let store = repo.store::<H>()?;
        let tree = store.write(ObjectKind::Tree, b"")?;
        let who = b"A <a@b> 1700000000 +0000";
        let commit = |parents: &[Id<H>], n: u8| {
            store.write(ObjectKind::Commit, &encode_commit(tree, parents, who, who, &[n, b'\n']))
        };
        let root = commit(&[], b'r')?;
        let mut sides = Vec::new();
        for i in b'A'..=b'L' {
            sides.push(commit(&[root], i)?);
        }
        let left = commit(&sides[..8], b'l')?;
        let right = commit(&sides[4..], b'm')?;
        let tip = commit(&[left, right], b't')?;
        repo.git(&["update-ref", "refs/heads/main", &tip.to_string()], "")?;
        repo.git(&["commit-graph", "write", "--reachable"], "")?;
        let graph = || Graph::<H>::open(&repo.0.join(".git/objects")).ok_or("missing graph");
        let plain = || History::new(&store, Overrides::default());
        let uncovered = commit(&[tip], b'u')?;
        for (tips, negative) in [
            (vec![tip], vec![]),
            (vec![tip, tip, left], vec![]),
            (vec![uncovered, right], vec![]),
            (vec![tip, tip, left], vec![left, left]),
            (vec![tip], vec![left, right]),
            (vec![right, left, root], vec![sides[6], sides[8]]),
            (vec![left, right], vec![tip]),
            (vec![left, right], vec![root]),
        ] {
            let mut args = vec!["rev-list".to_owned(), "--count".to_owned()];
            args.extend(tips.iter().map(ToString::to_string));
            args.extend(negative.iter().map(|id| format!("^{id}")));
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            let expected = repo.git(&args, "")?.trim().parse::<usize>()?;
            let mut cached = plain();
            let pos = cached.position(right)?;
            assert_eq!(cached.get(pos)?.parents.len(), 8);
            assert_eq!(cached.count_reachable(&tips, &negative)?, expected);
            assert_eq!(plain().count_reachable(&tips, &negative)?, expected);
            let display = History::with_graph(&store, Overrides::default(), Some(graph()?)).for_display();
            assert_eq!(display.count_reachable(&tips, &negative)?, expected);
            let mut indexed = History::with_graph(&store, Overrides::default(), Some(graph()?));
            indexed.check_graph_parents(|_, _| Error::invalid("missing graph parent"));
            assert_eq!(indexed.count_reachable(&tips, &negative)?, expected);
        }
        assert_eq!(plain().count_reachable(&[], &[tip])?, 0);
        let mut stopped = plain();
        stopped.stop_at(false, |id| Ok(if id == left { WalkBoundary::Packed } else { WalkBoundary::Follow }));
        assert_eq!(stopped.count_reachable(&[tip], &[])?, 11);

        // Grafts can create a cycle even when the stored objects cannot.
        let mut cycle = Overrides::default();
        cycle.graft(root, vec![tip, root]);
        assert_eq!(History::new(&store, cycle).count_reachable(&[tip], &[])?, 16);
        let mut replaced = Overrides::default();
        replaced.replace(left, right);
        assert_eq!(History::new(&store, replaced).count_reachable(&[tip], &[right])?, 2);

        // Excluding the tip must still check its graph parents on disk.
        let empty = Repo::init::<H>()?;
        let missing = empty.store::<H>()?;
        let mut indexed = History::with_graph(&missing, Overrides::default(), Some(graph()?));
        indexed.check_graph_parents(|_, _| Error::invalid("missing graph parent"));
        let error = indexed.count_reachable(&[tip], &[tip]).expect_err("unavailable graph parents");
        assert!(error.to_string().contains("missing graph parent"));

        // The last side is a tree, including when reached only via exclusions.
        let mut invalid = sides;
        invalid.push(tree);
        let bad = commit(&invalid, b'x')?;
        for (tips, negative) in [(vec![bad], vec![]), (vec![tip], vec![bad]), (vec![bad], vec![bad])] {
            assert!(plain().count_reachable(&tips, &negative).is_err());
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn nested_tags() -> Test {
    use fori_core::ObjectKind;
    use fori_history::{Peel, peel, peel_with};
    let repo = Repo::init::<Sha256>()?;
    repo.git(&["fast-import", "--quiet"], "commit refs/heads/main\nmark :1\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx\n\ntag inner\nfrom :1\ntagger A <a@b> 1700000000 +0000\ndata 1\ny\n")?;
    repo.git(
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "-c",
            "advice.nestedTag=false",
            "tag",
            "-am",
            "z",
            "outer",
            "inner",
        ],
        "",
    )?;
    let ids = repo.list::<Sha256>(&["rev-parse", "outer", "inner", "outer^{}", "outer^{tree}"])?;
    let &[outer, inner, commit, tree] = ids.as_slice() else { return Err("missing ids".into()) };
    let store = repo.store()?;
    let mut buf = Vec::new();
    use fori_odb::Connectivity;
    let mut overrides = Overrides::default();
    overrides.replace(commit, tree);
    overrides.replace(Id::null(), commit);
    assert_eq!(overrides.peel(&store, commit, Peel::Tags, &mut buf)?, (commit, ObjectKind::Tree));
    assert!(overrides.peel(&store, outer, Peel::Tags, &mut buf).is_err());
    let mut links = History::new(&store, overrides);
    links.check(&commit, ObjectKind::Commit)?;
    links.check(&outer, ObjectKind::Tag)?;
    assert!(links.check(&outer, ObjectKind::Commit).is_err());
    assert!(links.check(&Id::null(), ObjectKind::Commit).is_err());
    let mut visited = Vec::new();
    assert_eq!(peel_with(&store, outer, Peel::Tags, &mut buf, |id| visited.push(id))?, (commit, ObjectKind::Commit));
    assert_eq!(visited, [outer, inner, commit]);
    assert_eq!(peel(&store, outer, Peel::Object, &mut buf)?, (outer, ObjectKind::Tag));
    assert_eq!(peel(&store, outer, Peel::To(ObjectKind::Tag), &mut buf)?.0, outer);
    assert_eq!(peel(&store, outer, Peel::To(ObjectKind::Tree), &mut buf)?.0, tree);
    assert!(peel(&store, outer, Peel::To(ObjectKind::Blob), &mut buf).is_err());
    Ok(())
}

#[test]
fn lazy_author_dates_follow_replacements_after_eviction() -> Test {
    let repo = Repo::init::<Sha1>()?;
    repo.git(&["fast-import", "--quiet"], "commit refs/heads/main\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx\n\n")?;
    let tip = Id::parse(repo.git(&["rev-parse", "HEAD"], "")?.trim().as_bytes())?;
    let store = repo.store::<Sha1>()?;
    let mut overrides = Overrides::default();
    overrides.replace(Id::null(), tip);
    let mut history = History::new(&store, overrides);
    history.walk(&[Id::null()], Options::default())?;
    let alias = history.position(Id::null())?;
    let other = history.position(tip)?;
    history.get(other)?;
    assert_eq!(history.author_time(other)?, 1700000000);
    assert_eq!(history.object_reads(), 2);
    assert_eq!(history.author_time(alias)?, 1700000000);
    assert_eq!(history.author_time(alias)?, 1700000000);
    assert_eq!(history.object_reads(), 3);
    Ok(())
}

#[test]
fn replay_only_reuses_the_verified_tip() -> Test {
    let repo = Repo::init::<Sha1>()?;
    repo.git(&["fast-import", "--quiet"], "commit refs/heads/main\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx\n\n")?;
    let tip = Id::parse(repo.git(&["rev-parse", "HEAD"], "")?.trim().as_bytes())?;
    let store = repo.store::<Sha1>()?;
    let mut history = History::new(&store, Overrides::default());
    history.walk(&[tip], Options::default())?;
    assert_eq!(history.into_verified_commit(tip), Some(repo.git(&["cat-file", "commit", "HEAD"], "")?.into_bytes()));
    let mut display = History::new(&store, Overrides::default()).for_display();
    display.walk(&[tip], Options::default())?;
    assert!(display.into_verified_commit(tip).is_none());
    let mut overrides = Overrides::default();
    overrides.replace(Id::null(), tip);
    let mut replaced = History::new(&store, overrides);
    replaced.walk(&[Id::null()], Options::default())?;
    assert!(replaced.into_verified_commit(Id::null()).is_none());
    Ok(())
}

#[test]
fn bloom_probes_follow_the_current_name_without_discarding_the_walk_literal() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let mut input = String::new();
        for i in 0..8 {
            let path = if i % 3 == 0 { "dir/sub/file" } else { "unrelated" };
            writeln!(
                input,
                "commit refs/heads/main\ncommitter A <a@b> 170000000{i} +0000\ndata 1\nx\nM 100644 inline {path}\ndata 1\n{i}\n"
            )?;
        }
        repo.git(&["fast-import", "--quiet"], &input)?;
        repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"], "")?;
        let tips = repo.list::<H>(&["rev-parse", "HEAD"])?;
        let expected = repo.list::<H>(&["rev-list", "HEAD", "--", "dir/sub/file"])?;
        assert_eq!(expected.len(), 3);
        let store = repo.store::<H>()?;
        let graph = Graph::open(&repo.0.join(".git/objects")).ok_or("missing graph")?;
        let changed = expected[0];
        let filter = graph.filter(changed).ok_or("missing filter")?;
        let missing = (0..32)
            .map(|i| format!("absent-{i}").into_bytes())
            .find(|p| !filter.maybe_changed(p))
            .ok_or("no negative control")?;
        let mut history = History::with_graph(&store, Overrides::default(), Some(graph));
        let path = b"dir/sub/file".to_vec();
        let mut walk = history.walk(&tips, Options { paths: vec![path.clone()], ..Default::default() })?;
        let mut name = path.clone();
        assert!(walk.follow_change(changed, &mut name, |name| {
            name.clone_from(&missing);
            Ok(true)
        })?);
        assert!(!walk.follow_change(changed, &mut name, |_| unreachable!())?);
        assert_eq!(walk.bloom_skips(), 1);
        name.clone_from(&path);
        assert!(walk.follow_change(changed, &mut name, |_| Ok(true))?);
        assert_eq!(walk.by_ref().collect::<fori_core::Result<Vec<_>>>()?, expected);
        assert!(walk.bloom_skips() > 1);
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn portable_changed_paths() -> Test {
    let repo = Repo::init::<Sha1>()?;
    repo.git(&["fast-import", "--quiet"], "commit refs/heads/main\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx\nM 100644 inline dir/café\ndata 1\na\n\n")?;
    repo.git(
        &["-c", "commitGraph.changedPathsVersion=1", "commit-graph", "write", "--reachable", "--changed-paths"],
        "",
    )?;
    let bytes = std::fs::read(repo.0.join(".git/objects/info/commit-graph"))?;
    let tips = repo.list::<Sha1>(&["rev-parse", "HEAD"])?;
    let tip = *tips.first().ok_or("missing HEAD")?;
    let store = repo.store()?;
    let mut history = History::new(&store, Overrides::default());
    let options = Options {
        paths: vec![b"missing".to_vec(), b"dir/nothing".to_vec(), "dir/café".as_bytes().to_vec()],
        ..Default::default()
    };
    let expected = repo.list::<Sha1>(&["rev-list", "HEAD", "--", "missing", "dir/nothing", "dir/café"])?;
    assert_eq!(history.walk(&tips, options)?.collect::<fori_core::Result<Vec<_>>>()?, expected);
    assert_eq!(history.object_reads(), 3, "commit, root and shared directory");
    // Git 2.98 BDAT for dir/café and dir: signed v1, then unsigned v1 (same bits as v2).
    for bits in [[0xa7, 0x62, 0x2a], [0x95, 0x40, 0x3b]] {
        let mut graph = bytes.clone();
        let len = graph.len().checked_sub(Sha1::LEN).ok_or("short graph")?;
        let (body, trailer) = graph.split_at_mut(len);
        let data = body.last_chunk_mut::<15>().ok_or("missing BDAT")?;
        assert_eq!(data.first_chunk::<12>(), Some(&[0, 0, 0, 1, 0, 0, 0, 7, 0, 0, 0, 10]));
        *data.last_chunk_mut::<3>().ok_or("missing filter")? = bits;
        let mut hash = <Sha1 as HashKind>::File::default();
        hash.update(body);
        trailer.copy_from_slice(hash.finish().as_bytes());
        let graph = Graph::parse(graph).ok_or("invalid graph")?;
        let filter = graph.filter(tip).ok_or("missing filter")?;
        assert!(!filter.maybe_changed(b"never"));
        for path in ["dir/café".as_bytes(), b"\x80", b"\xff/subdir", b"\xff/subdir/file"] {
            assert!(filter.maybe_changed(path));
        }
        let mut history = History::with_graph(&store, Overrides::default(), Some(graph));
        let options = Options { paths: vec!["dir/café".as_bytes().to_vec()], ..Default::default() };
        assert_eq!(history.walk(&tips, options)?.collect::<fori_core::Result<Vec<_>>>()?, tips);
    }
    Ok(())
}

#[test]
fn literal_route_cache_distinguishes_the_same_tree_at_different_depths() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let mut input = String::new();
        // The first root becomes the second commit's subtree. A miss for
        // 'dir' in that root cannot answer a lookup for 'file' below 'dir'.
        for (i, path) in ["file", "dir/file", "dir", "dir/other", "dir/file", "file"].iter().enumerate() {
            writeln!(
                input,
                "commit refs/heads/main\ncommitter A <a@b> 170000000{i} +0000\ndata 1\nx\ndeleteall\nM 100644 inline {path}\ndata 1\na\n"
            )?;
        }
        repo.git(&["fast-import", "--quiet"], &input)?;
        let roots = repo.list::<H>(&["rev-parse", "HEAD^{tree}", "HEAD~1:dir", "HEAD~5^{tree}"])?;
        assert_eq!(roots[0], roots[1]);
        assert_eq!(roots[0], roots[2]);
        let tips = repo.list::<H>(&["rev-parse", "HEAD"])?;
        let store = repo.store::<H>()?;
        for path in ["dir/file", "dir", "dir/missing", "file", "never"] {
            let expected = repo.list::<H>(&["rev-list", "HEAD", "--", path])?;
            let mut reads = Vec::new();
            for copies in [1, 2] {
                let mut history = History::new(&store, Overrides::default());
                let options = Options { paths: vec![path.as_bytes().to_vec(); copies], ..Default::default() };
                let actual = history.walk(&tips, options)?.collect::<fori_core::Result<Vec<_>>>()?;
                assert_eq!(actual, expected, "{path} x {copies}");
                reads.push(history.object_reads());
            }
            assert_eq!(reads[0], reads[1]);
            // Six commits, four distinct roots, and two distinct subtrees.
            assert_eq!(reads[0], if path.contains('/') { 12 } else { 10 });
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn dense_topo_rewrite_does_not_compare_the_pruned_side_of_a_merge() -> Test {
    let repo = Repo::init::<Sha1>()?;
    repo.git(
        &["fast-import", "--quiet"],
        "commit refs/heads/main\nmark :1\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx\nM 100644 inline file\ndata 1\na\n\
         commit refs/heads/side\nmark :2\ncommitter A <a@b> 1700000001 +0000\ndata 1\nx\nfrom :1\nM 100644 inline file\ndata 1\nb\n\
         commit refs/heads/main\ncommitter A <a@b> 1700000002 +0000\ndata 1\nx\nfrom :1\nmerge :2\n",
    )?;
    let ids = repo.list::<Sha1>(&["rev-parse", "HEAD", "HEAD^", "HEAD^2^{tree}"])?;
    let store = repo.store()?;
    let mut compared = Vec::new();
    {
        let mut history = History::new(&store, Overrides::default()).for_display();
        history.filter_trees(|_, tree| {
            compared.push(tree);
            Ok(true)
        });
        let opts = Options { order: Order::Topo, rewrite_parents: true, ..Options::default() };
        let rows = history.walk(&ids[..1], opts)?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(rows, ids[1..2]);
    }
    assert!(!compared.contains(&ids[2]));
    Ok(())
}

#[test]
fn literal_match_never_hides_a_malformed_tree_tail() -> Test {
    use fori_core::ObjectKind;
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let store = repo.store::<H>()?;
        let blob = store.write(ObjectKind::Blob, b"contents")?;
        let mut body = b"100644 file\0".to_vec();
        body.extend_from_slice(blob.as_bytes());
        body.extend_from_slice(b"100644 truncated\0");
        let tree = store.write(ObjectKind::Tree, &body)?;
        let commit = store
            .write(ObjectKind::Commit, format!("tree {tree}\ncommitter A <a@b> 1700000000 +0000\n\nx").as_bytes())?;
        for copies in [1, 2] {
            let mut history = History::new(&store, Overrides::default());
            let options = Options { paths: vec![b"file".to_vec(); copies], ..Default::default() };
            let mut walk = history.walk(&[commit], options)?;
            let err = walk.next().ok_or("missing tree error")?.expect_err("truncated tree");
            assert!(matches!(err.reason(), fori_core::Reason::Corrupt(_)));
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn path_pages_keep_parent_bodies() -> Test {
    let repo = Repo::init::<Sha1>()?;
    let mut input = String::new();
    for i in 0..8 {
        writeln!(
            input,
            "commit refs/heads/main\ncommitter A <a@b> 170000000{i} +0000\ndata 1\n{i}\nM 100644 inline file\ndata 1\n{i}\n"
        )?;
    }
    repo.git(&["fast-import", "--quiet"], &input)?;
    let tips = repo.list::<Sha1>(&["rev-parse", "HEAD"])?;
    let store = repo.store()?;
    let mut history = History::new(&store, Overrides::default()).for_display();
    let options = Options { paths: vec![b"file".to_vec()], ..Default::default() };
    let mut walk = history.walk(&tips, options)?;
    let mut page = fori_history::Page::default();
    let mut messages = Vec::new();
    while walk.read_page(fori_history::Need::Bodies, 3, &mut page)? {
        for (_, body) in page.bodies() {
            messages.extend_from_slice(Commit::<Sha1>::parse(body)?.message());
        }
    }
    assert_eq!(messages, b"76543210");
    assert_eq!(history.object_reads(), 16, "one commit and one tree per revision");
    Ok(())
}

#[test]
fn interleaved_history_pages_keep_edges_dates_and_failed_slots_separate() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let mut input = String::new();
        for i in 0..6 {
            writeln!(input, "commit refs/heads/main\ncommitter A <a@b> {} +0000\ndata 1\nx\n", 1700000000 + i)?;
        }
        repo.git(&["fast-import", "--quiet"], &input)?;
        let all = repo.list::<H>(&["rev-list", "HEAD"])?;
        let store = repo.store::<H>()?;
        repo.git(&["commit-graph", "write", "--reachable"], "")?;
        for indexed in [false, true] {
            let graph = indexed.then(|| Graph::open(&repo.0.join(".git/objects"))).flatten();
            assert_eq!(graph.is_some(), indexed);
            let mut history = History::with_graph(&store, Overrides::default(), graph);
            // Intern names only. No extra commits or objects for the gaps.
            let mut slots = Vec::new();
            let mut gap = 0u32;
            for (&id, at) in all.iter().zip([0, 255, 256, 511, 512, 2048]) {
                while gap < at {
                    let mut bytes = H::Bytes::default();
                    bytes.as_mut()[..4].copy_from_slice(&gap.to_be_bytes());
                    history.position(Id::from_bytes(bytes.as_ref()).ok_or("bad test name")?)?;
                    gap += 1;
                }
                slots.push(history.position(id)?);
                gap += 1;
            }
            let missing = history.position(Id::null())?;
            for i in [5, 0, 4, 2, 1, 3] {
                let parsed = history.get(slots[i])?;
                assert_eq!(parsed.id, all[i]);
                assert_eq!(parsed.parents, &slots[i + 1..(i + 2).min(slots.len())]);
                assert!(history.get(missing).is_err());
            }
            let before = history.object_reads();
            assert_eq!(history.merge_base(all[0], all[5])?, Some(all[5]));
            assert_eq!(history.merge_base(all[4], all[1])?, Some(all[4]));
            let walk = history.walk(&all[..1], Options::default())?;
            assert_eq!(walk.collect::<fori_core::Result<Vec<_>>>()?, all);
            assert_eq!(history.object_reads(), before);
            for (i, &pos) in slots.iter().enumerate() {
                assert_eq!(history.author_time(pos)?, 1700000005 - i as u64);
            }
            let dated = history.object_reads();
            for (i, &pos) in slots.iter().enumerate().rev() {
                assert_eq!(history.author_time(pos)?, 1700000005 - i as u64);
            }
            assert_eq!(history.object_reads(), dated);
            assert_eq!(history.count_reachable(&all[..1], &all[4..])?, 4);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

fn projected_lines<H: HashKind>(walk: &mut fori_history::Walk<'_, '_, H>) -> Test<String> {
    let mut parents = Vec::new();
    let mut actual = String::new();
    while let Some(row) = walk.next() {
        let id = row?;
        write!(actual, "{id}")?;
        assert!(walk.rewritten_parents(id, &mut parents)?);
        for parent in &parents {
            write!(actual, " {parent}")?;
        }
        actual.push('\n');
    }
    Ok(actual)
}

#[test]
fn stopped_path_rewrites_keep_hidden_chains_separate_across_merges() -> Test {
    use fori_history::WalkBoundary;
    let repo = Repo::init::<Sha1>()?;
    let mut input = String::new();
    // The first merge shares two unchanged chains. The second has an
    // unchanged root on one side, so that side has no visible target.
    for (mark, parents, content) in [
        (1, &[][..], Some('a')),
        (2, &[1][..], None),
        (3, &[2][..], None),
        (4, &[3][..], None),
        (5, &[1][..], None),
        (6, &[4, 5][..], Some('b')),
        (7, &[][..], None),
        (8, &[7][..], None),
        (9, &[6, 8][..], Some('c')),
    ] {
        writeln!(
            input,
            "commit refs/heads/p{mark}\nmark :{mark}\ncommitter A <a@b> {} +0000\ndata 1\nx",
            1700000000 + mark
        )?;
        if let Some((first, rest)) = parents.split_first() {
            writeln!(input, "from :{first}")?;
            for parent in rest {
                writeln!(input, "merge :{parent}")?;
            }
        }
        if let Some(c) = content {
            writeln!(input, "M 100644 inline file\ndata 1\n{c}")?;
        }
        input.push('\n');
    }
    repo.git(&["fast-import", "--quiet"], &input)?;
    let ids = repo.list::<Sha1>(&["rev-parse", "p1", "p2", "p3", "p4", "p5", "p6", "p7", "p8", "p9"])?;
    let store = repo.store::<Sha1>()?;
    for first_parent in [false, true] {
        let options = Options {
            paths: vec![b"file".to_vec()],
            full_history: true,
            rewrite_parents: true,
            first_parent,
            ..Options::default()
        };
        let mut history = History::new(&store, Overrides::default());
        history.stop_at(false, |_| Ok(WalkBoundary::Follow));
        let mut walk = history.walk(&[ids[8]], options)?;
        let mut parents = Vec::new();
        let actual = projected_lines(&mut walk)?;
        let mut args = vec!["rev-list", "--full-history", "--parents"];
        if first_parent {
            args.push("--first-parent");
        }
        args.extend(["p9", "--", "file"]);
        assert_eq!(actual, repo.git(&args, "")?);
        for &hidden in &ids[1..4] {
            assert!(walk.rewritten_parents(hidden, &mut parents)?);
            assert_eq!(parents, [ids[0]]);
        }
        if !first_parent {
            for &hidden in &ids[6..8] {
                assert!(walk.rewritten_parents(hidden, &mut parents)?);
                assert!(parents.is_empty());
            }
        }
    }
    let options =
        Options { paths: vec![b"file".to_vec()], full_history: true, rewrite_parents: true, ..Options::default() };
    let mut history = History::new(&store, Overrides::default());
    let packed = ids[2];
    history.stop_at(false, move |id| Ok(if id == packed { WalkBoundary::Packed } else { WalkBoundary::Follow }));
    let mut walk = history.walk(&[ids[5]], options.clone())?;
    assert_eq!(walk.next().transpose()?, Some(ids[5]));
    let mut parents = Vec::new();
    assert!(walk.rewritten_parents(ids[5], &mut parents)?);
    assert_eq!(parents, [packed, ids[0]]);
    assert!(walk.rewritten_parents(ids[3], &mut parents)?);
    assert_eq!(parents, [packed]);

    let mut grafts = Overrides::default();
    grafts.graft(ids[1], vec![ids[3]]);
    let mut cyclic = History::new(&store, grafts);
    cyclic.stop_at(false, |_| Ok(WalkBoundary::Follow));
    let mut walk = cyclic.walk(&[ids[5]], options)?;
    let err = walk.next().ok_or("missing cycle error")?.expect_err("accepted hidden cycle");
    assert!(err.to_string().contains("cycle in history"));
    Ok(())
}

#[test]
fn wide_path_rewrites_preserve_order_and_distinguish_cycles_from_shared_parents() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let mut input = String::from(
            "commit refs/heads/base\nmark :1\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx\nM 100644 inline file\ndata 1\nx\n\n",
        );
        for i in 2..=11 {
            writeln!(
                input,
                "commit refs/heads/b{i}\nmark :{i}\ncommitter A <a@b> {} +0000\ndata 1\nx\nfrom :1\nM 100644 inline file\ndata 1\n{}\n",
                1700000000 + i,
                i % 10
            )?;
        }
        // The two unchanged branches collapse onto b2, including one
        // duplicate after the unique-parent set has crossed its threshold.
        for i in [12, 13] {
            writeln!(
                input,
                "commit refs/heads/b{i}\nmark :{i}\ncommitter A <a@b> {} +0000\ndata 1\nx\nfrom :2\n",
                1700000000 + i
            )?;
        }
        input.push_str("commit refs/heads/main\ncommitter A <a@b> 1700000014 +0000\ndata 1\nx\nfrom :12\n");
        for i in [7, 4, 9, 8, 3, 5, 10, 11, 13, 6] {
            writeln!(input, "merge :{i}")?;
        }
        input.push_str("M 100644 inline file\ndata 1\nz\n\n");
        repo.git(&["fast-import", "--quiet"], &input)?;
        let ids = repo.list::<H>(&["rev-parse", "HEAD", "base", "b2"])?;
        let store = repo.store::<H>()?;
        let options =
            Options { paths: vec![b"file".to_vec()], full_history: true, rewrite_parents: true, ..Options::default() };
        for exclude in [false, true] {
            let mut args = vec!["rev-list", "--full-history", "--parents", "HEAD"];
            if exclude {
                args.push("^base");
            }
            args.extend(["--", "file"]);
            let expected = repo.git(&args, "")?;
            assert_eq!(expected.lines().next().ok_or("missing merge")?.split_whitespace().count(), 11);
            // A stop callback selects on-demand rewriting. The two hidden
            // arms reach the same target on opposite sides of map promotion.
            let mut stopped = History::new(&store, Overrides::default());
            stopped.stop_at(false, |_| Ok(fori_history::WalkBoundary::Follow));
            let negative = if exclude { &ids[1..2] } else { &[] };
            let mut walk = stopped.excluding(&ids[..1], negative, options.clone())?;
            let mut parents = Vec::new();
            assert_eq!(projected_lines(&mut walk)?, expected);
            for hidden in repo.list::<H>(&["rev-parse", "b12", "b13"])? {
                assert!(walk.rewritten_parents(hidden, &mut parents)?);
                assert_eq!(parents, [ids[2]]);
            }
            for gap in [0u32, 256] {
                let mut history = History::new(&store, Overrides::default());
                history.position(ids[0])?;
                for i in 0..gap {
                    let mut name = H::Bytes::default();
                    name.as_mut()[..4].copy_from_slice(&i.to_be_bytes());
                    history.position(Id::from_bytes(name.as_ref()).ok_or("bad name")?)?;
                }
                let mut walk = history.excluding(&ids[..1], negative, options.clone())?;
                assert_eq!(projected_lines(&mut walk)?, expected);
            }
        }
        let mut grafts = Overrides::default();
        grafts.graft(ids[1], vec![ids[0]]);
        let mut history = History::new(&store, grafts);
        let Err(err) = history.walk(&ids[..1], options) else { panic!("accepted cycle") };
        assert!(err.to_string().contains("cycle in history"));
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn merge_edges_survive_parent_loads_during_the_same_walk_step() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let mut input = String::from(
            "commit refs/heads/base\nmark :1\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx\nM 100644 inline file\ndata 1\na\n\n",
        );
        // Loading the first side commit appends a ninth edge while the walk
        // still needs the seven remaining parents of the original merge.
        for i in 2..=9 {
            writeln!(
                input,
                "commit refs/heads/b{i}\nmark :{i}\ncommitter A <a@b> 170000000{i} +0000\ndata 1\nx\nfrom :1\n"
            )?;
        }
        input.push_str("commit refs/heads/main\ncommitter A <a@b> 1700000010 +0000\ndata 1\nx\nfrom :2\n");
        for i in 3..=9 {
            writeln!(input, "merge :{i}")?;
        }
        input.push_str("M 100644 inline file\ndata 1\nb\n\n");
        repo.git(&["fast-import", "--quiet"], &input)?;
        let ids = repo.list::<H>(&["rev-parse", "HEAD", "base", "b2", "b3", "b4", "b5", "b6", "b7", "b8", "b9"])?;
        let (tip, base, parents) = (ids[0], ids[1], &ids[2..]);
        let store = repo.store::<H>()?;
        repo.git(&["commit-graph", "write", "--reachable"], "")?;
        for indexed in [false, true] {
            for (order, flag) in [
                (Order::Default, "--max-count=10"),
                (Order::Date, "--date-order"),
                (Order::Topo, "--topo-order"),
                (Order::AuthorDate, "--author-date-order"),
            ] {
                let graph = indexed.then(|| Graph::open(&repo.0.join(".git/objects"))).flatten();
                assert_eq!(graph.is_some(), indexed);
                let mut history = History::with_graph(&store, Overrides::default(), graph);
                let options = Options { order, rewrite_parents: true, ..Options::default() };
                let mut walk = history.walk(&[tip], options)?;
                walk.prepare_children()?;
                let mut edges = Vec::new();
                assert!(walk.rewritten_parents(tip, &mut edges)?);
                assert_eq!(edges, parents);
                for &parent in parents {
                    walk.child_ids(parent, &mut edges)?;
                    assert_eq!(edges, [tip]);
                    assert!(walk.rewritten_parents(parent, &mut edges)?);
                    assert_eq!(edges, [base]);
                }
                walk.child_ids(base, &mut edges)?;
                let expected = repo.list::<H>(&["rev-list", flag, "HEAD"])?;
                assert_eq!(edges, expected[1..9].iter().rev().copied().collect::<Vec<_>>());
                assert_eq!(walk.collect::<fori_core::Result<Vec<_>>>()?, expected);
                let edge = history.object_edges(&[tip], &[base], &Options::default(), &[], false)?;
                assert_eq!(edge.len(), 1);
                assert_eq!(edge[0].id, base);
                assert!(edge[0].tree.is_some());
            }
            // All eight unchanged sides must project to a single parent,
            // without replacing the original merge's edge range.
            let graph = indexed.then(|| Graph::open(&repo.0.join(".git/objects"))).flatten();
            let mut history = History::with_graph(&store, Overrides::default(), graph);
            let options = Options {
                paths: vec![b"file".to_vec()],
                rewrite_parents: true,
                order: Order::Topo,
                ..Options::default()
            };
            let mut walk = history.walk(&[tip], options)?;
            let mut projected = Vec::new();
            assert!(walk.rewritten_parents(tip, &mut projected)?);
            assert_eq!(projected, [base]);
            let expected = repo.list::<H>(&["rev-list", "--topo-order", "HEAD", "--", "file"])?;
            assert_eq!(walk.collect::<fori_core::Result<Vec<_>>>()?, expected);
            let mut original = history.walk(&[tip], Options { rewrite_parents: true, ..Options::default() })?;
            assert!(original.rewritten_parents(tip, &mut projected)?);
            assert_eq!(projected, parents);
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn ordered_children_match_git_across_dense_and_gapped_positions() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let mut input = String::new();
        for i in 1..=40 {
            writeln!(
                input,
                "commit refs/heads/main\nmark :{i}\ncommitter A <a@b> {} +0000\ndata 1\nx\n",
                1700000000 + i
            )?;
        }
        input.push_str("commit refs/heads/side\nmark :41\ncommitter A <a@b> 1700000010 +0000\ndata 1\ny\nfrom :4\n\n");
        input
            .push_str("commit refs/heads/main\ncommitter A <a@b> 1700000042 +0000\ndata 1\nz\nfrom :40\nmerge :41\n\n");
        repo.git(&["fast-import", "--quiet"], &input)?;
        let tips = repo.list::<H>(&["rev-parse", "HEAD", "side"])?;
        let store = repo.store::<H>()?;
        repo.git(&["commit-graph", "write", "--reachable"], "")?;
        for (order, flag) in
            [(Order::Topo, "--topo-order"), (Order::Date, "--date-order"), (Order::AuthorDate, "--author-date-order")]
        {
            let expected = repo.git(&["rev-list", "--children", flag, "HEAD", "side"], "")?;
            for indexed in [false, true] {
                for gap in [0u32, 512] {
                    let graph = indexed.then(|| Graph::open(&repo.0.join(".git/objects"))).flatten();
                    assert_eq!(graph.is_some(), indexed);
                    let mut history = History::with_graph(&store, Overrides::default(), graph);
                    history.position(tips[0])?;
                    for n in 0..gap {
                        let mut bytes = H::Bytes::default();
                        bytes.as_mut()[..4].copy_from_slice(&n.to_be_bytes());
                        history.position(Id::from_bytes(bytes.as_ref()).ok_or("bad test name")?)?;
                    }
                    let mut walk = history.walk(&tips, Options { order, ..Options::default() })?;
                    walk.prepare_children()?;
                    let mut actual = String::new();
                    let mut children = Vec::new();
                    while let Some(row) = walk.next() {
                        let id = row?;
                        write!(actual, "{id}")?;
                        walk.child_ids(id, &mut children)?;
                        for child in &children {
                            write!(actual, " {child}")?;
                        }
                        actual.push('\n');
                    }
                    assert_eq!(actual, expected);
                }
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn overlapping_tips_keep_git_order_across_walks() -> Test {
    let repo = Repo::init::<Sha1>()?;
    let mut input = String::new();
    for _ in 0..130 {
        input.push_str("commit refs/heads/main\ncommitter A <a@b> 1700000000 +0000\ndata 1\nx\n\n");
    }
    repo.git(&["fast-import", "--quiet"], &input)?;
    let store = repo.store::<Sha1>()?;
    let mut history = History::new(&store, Overrides::default());
    let all = repo.list::<Sha1>(&["rev-list", "HEAD"])?;
    let tips = [all[0], all[64], all[0]];
    let expected = repo.list::<Sha1>(&["rev-list", "HEAD", "HEAD~64", "HEAD"])?;
    assert_eq!(history.walk(&tips, Options::default())?.collect::<fori_core::Result<Vec<_>>>()?, expected);
    // Re-enter at a high position, then exclude the same commit from another walk.
    let tail = history.walk(&all[128..129], Options::default())?.collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(tail, all[128..]);
    let range = history.excluding(&all[..1], &all[128..129], Options::default())?;
    assert_eq!(range.collect::<fori_core::Result<Vec<_>>>()?, all[..128]);
    assert_eq!(history.object_reads(), all.len());
    Ok(())
}

#[test]
fn short_split_layers_survive_rotation_but_new_opens_require_the_complete_chain() -> Test {
    let repo = Repo::init::<Sha1>()?;
    let objects = repo.0.join(".git/objects");
    let dir = objects.join("info/commit-graphs");
    let chain = dir.join("commit-graph-chain");
    for message in ["one", "two", "three"] {
        repo.git(
            &["-c", "user.name=A", "-c", "user.email=a@example.org", "commit", "-q", "--allow-empty", "-m", message],
            "",
        )?;
        repo.git(&["commit-graph", "write", "--split=no-merge", "--reachable"], "")?;
    }
    let expected = repo.list::<Sha1>(&["rev-list", "HEAD"])?;
    let graph = Graph::<Sha1>::open_for_walk(&objects).ok_or("missing split graph")?;
    assert_eq!(graph.layer_count(), 3);
    let names = std::fs::read_to_string(&chain)?;
    let mut size = 0;
    for line in names.lines() {
        size += std::fs::metadata(dir.join(format!("graph-{line}.graph")))?.len();
    }
    assert_eq!(graph.bytes_read() as u64, size);
    let hidden = dir.join("old-chain");
    std::fs::rename(&chain, &hidden)?;
    assert!(Graph::<Sha1>::open_for_walk(&objects).is_none());
    std::fs::write(&chain, format!("{names}{}\n", "0".repeat(40)))?;
    assert!(Graph::<Sha1>::open_for_walk(&objects).is_none());
    std::fs::rename(hidden, chain)?;
    assert!(Graph::<Sha1>::open(&objects).is_some_and(|g| g.verify_checksums()));
    std::fs::rename(&dir, objects.join("info/old-graphs"))?;
    assert!(Graph::<Sha1>::open_for_walk(&objects).is_none());
    assert!(graph.verify_checksums());
    let store = repo.store()?;
    let mut history = History::with_graph(&store, Overrides::default(), Some(graph));
    let actual = history.walk(&expected[..1], Default::default())?.collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(actual, expected);
    assert_eq!(history.object_reads(), 0);
    Ok(())
}

#[test]
fn short_walk_graph_reads_each_byte_once_and_keeps_paged_validation() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let mut input = String::new();
        for i in 0..129 {
            writeln!(input, "commit refs/heads/main\ncommitter A <a@b> {} +0000\ndata 1\nx\n", 1_700_000_000 + i)?;
        }
        repo.git(&["fast-import", "--quiet"], &input)?;
        let ids = repo.list::<H>(&["rev-list", "HEAD"])?;
        assert_eq!(ids.len(), 129);
        let tip = ids[0];
        let store = repo.store::<H>()?;
        let objects = repo.0.join(".git/objects");
        let path = objects.join("info/commit-graph");
        assert!(Graph::<H>::open_for_walk(&objects).is_none());
        repo.git(&["commit-graph", "write", "--reachable", "--no-changed-paths"], "")?;
        let mut bytes = std::fs::read(&path)?;
        let graph = Graph::<H>::open_for_walk(&objects).ok_or("missing graph")?;
        let initial = graph.bytes_read();
        assert!(graph.verify_checksums());
        eprintln!("{} graph file/open/verified {}/{}/{}", H::FORMAT.name(), bytes.len(), initial, graph.bytes_read());
        assert_eq!(graph.bytes_read(), bytes.len());
        assert_eq!(initial, bytes.len());
        let count = |graph| History::with_graph(&store, Overrides::default(), Some(graph)).count_reachable(&[tip], &[]);
        assert_eq!(count(graph)?, ids.len());

        // Make the tip its own parent, without changing the chunk layout.
        // An in-memory walk still checks each row lazily and falls back to
        // the verified commit. Strict graph consumers reject the whole file.
        let chunk = |tag: &[u8]| -> Test<usize> {
            let row = bytes[8..]
                .as_chunks::<12>()
                .0
                .iter()
                .take(bytes[6] as usize)
                .find(|row| row.starts_with(tag))
                .ok_or("chunk")?;
            Ok(usize::try_from(u64::from_be_bytes(row[4..].try_into()?))?)
        };
        let names = chunk(b"OIDL")?;
        let data = chunk(b"CDAT")?;
        let row =
            bytes[names..].chunks_exact(H::LEN).take(ids.len()).position(|id| id == tip.as_bytes()).ok_or("tip")?;
        let parent = data + row * (H::LEN + 16) + H::LEN;
        bytes[parent..parent + 4].copy_from_slice(&(row as u32).to_be_bytes());
        let replacement = path.with_extension("new");
        std::fs::write(&replacement, &bytes)?;
        std::fs::rename(replacement, &path)?;
        assert!(Graph::<H>::open(&objects).is_none());
        assert!(Graph::<H>::open_for_repack(&objects).is_none());
        let damaged = Graph::<H>::open_for_walk(&objects).ok_or("walk rejected the layer eagerly")?;
        assert!(!damaged.verify_checksums());
        assert!(!damaged.repack_links(tip, &mut Vec::new()));
        assert_eq!(count(damaged)?, ids.len());
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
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
    let mut history = History::new(&store, Overrides::default());
    let mut walk = history.walk(tips, Options { max_count: Some(10), ..Default::default() })?;
    let mut page = fori_history::Page::default();
    let mut ids = Vec::new();
    while walk.read_page(fori_history::Need::Bodies, 3, &mut page)? {
        assert!(page.ids().len() <= 3);
        for (id, body) in page.bodies() {
            assert_eq!(Commit::<Sha1>::parse(body)?.message(), b"x");
            assert_eq!(fori_core::hash_object(fori_core::ObjectKind::Commit, body)?, id);
            ids.push(id);
        }
    }
    assert_eq!(ids, expected);
    assert_eq!(history.object_reads(), 11);
    println!("10 bodies in four pages / 20,000: {} object reads", history.object_reads());
    let mut history = History::new(&store, Overrides::default());
    let &head = tips.first().ok_or("no head")?;
    let mut pos = history.position(head)?;
    for _ in 0..24 {
        pos = *history.get(pos)?.parents.first().ok_or("short first-parent chain")?;
    }
    let old = history.id(pos)?;
    assert_eq!(history.merge_bases(head, &[old])?, vec![old]);
    assert_eq!(history.merge_bases(old, &[head])?, vec![old]);
    println!("merge-base HEAD HEAD~24 / 20,000: {} object reads including suffix resolution", history.object_reads());
    assert_eq!(history.object_reads(), 25);
    repo.git(&["commit-graph", "write", "--reachable", "--changed-paths"], "")?;
    let objects = repo.0.join(".git/objects");
    let size = std::fs::metadata(objects.join("info/commit-graph"))?.len();
    let graph = Graph::<Sha1>::open_for_walk(&objects).ok_or("no paged graph")?;
    let initial = graph.bytes_read();
    let mut history = History::with_graph(&store, Overrides::default(), Some(graph));
    let ids = history
        .walk(tips, Options { max_count: Some(10), ..Default::default() })?
        .collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(ids, expected);
    let fetched = history.graph().ok_or("missing graph")?.bytes_read();
    println!("paged graph / 20,000: {initial} bytes on open, {fetched} after 10 commits of {size} bytes");
    assert!(initial <= 2 * 4160);
    assert!((fetched as u64) < size / 4);
    assert_eq!(history.object_reads(), 0);
    Ok(())
}

#[test]
fn paint_crosses_dense_and_sparse_marks_without_changing_bases_or_counts() -> Test {
    fn check<H: HashKind>() -> Test {
        let repo = Repo::init::<H>()?;
        let mut input = String::new();
        // Two independent roots, criss-cross merges, then unequal arms. A root
        // appears newer than both merges when generations are unavailable.
        for i in 1..=51 {
            let time = if i == 1 { 90 } else { i };
            writeln!(
                input,
                "commit refs/heads/b{i}\nmark :{i}\ncommitter A <a@b> {} +0000\ndata 1\nx",
                1700000000 + time
            )?;
            match i {
                1 | 2 => (),
                3 => writeln!(input, "from :1\nmerge :2")?,
                4 => writeln!(input, "from :2\nmerge :1")?,
                5 => writeln!(input, "from :3")?,
                31 => writeln!(input, "from :4")?,
                _ => writeln!(input, "from :{}", i - 1)?,
            }
            input.push('\n');
        }
        repo.git(&["fast-import", "--quiet"], &input)?;
        let ids = repo.list::<H>(&["rev-parse", "b30", "b51", "b1", "b2", "b3", "b4"])?;
        let &[left, right, a, b, c, d] = ids.as_slice() else { return Err("missing tips".into()) };
        let expected = repo.list::<H>(&["merge-base", "--all", "b30", "b51"])?;
        assert_eq!(expected, [a, b]);
        let counts = repo.git(&["rev-list", "--left-right", "--count", "b30...b51"], "")?;
        assert_eq!(counts.trim(), "27\t22");
        let store = repo.store::<H>()?;
        repo.git(&["commit-graph", "write", "--reachable"], "")?;
        for indexed in [false, true] {
            for sparse in [false, true] {
                let graph = indexed.then(|| Graph::open(&repo.0.join(".git/objects"))).flatten();
                assert_eq!(graph.is_some(), indexed);
                let mut history = History::with_graph(&store, Overrides::default(), graph);
                if sparse {
                    for id in [left, a, d] {
                        history.position(id)?;
                    }
                    for i in 0..80u8 {
                        history.position(Id::from_bytes(&vec![i; H::LEN]).ok_or("invalid id")?)?;
                    }
                    for id in [right, b, c] {
                        history.position(id)?;
                    }
                }
                let forward = history.ahead_behind(left, right)?;
                assert_eq!((forward.ahead, forward.behind), (27, 22));
                let before = history.object_reads();
                let reverse = history.ahead_behind(right, left)?;
                assert_eq!((reverse.ahead, reverse.behind), (22, 27));
                assert_eq!(history.merge_bases(left, &[right, right])?, expected);
                assert_eq!(history.merge_base(right, left)?, Some(a));
                assert_eq!(history.merge_bases(left, &[right, c])?, [c]);
                assert_eq!(history.object_reads(), before);
            }
        }
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
}

#[test]
fn stale_paint_retracts_a_newer_dated_ancestor() -> Test {
    let repo = Repo::init::<Sha1>()?;
    let mut input = String::new();
    // Both tips reach b1 directly and through b3 -> b2 -> b1. Without generations,
    // b1 is popped as a candidate before the better common ancestor b3.
    for (i, time, parents) in [
        (1, 3, ""),
        (2, 1, "from :1\n"),
        (3, 2, "from :2\n"),
        (4, 4, "from :1\nmerge :3\n"),
        (5, 5, "from :3\nmerge :1\n"),
    ] {
        writeln!(
            input,
            "commit refs/heads/b{i}\nmark :{i}\ncommitter A <a@b> 170000000{time} +0000\ndata 1\n{i}\n{parents}"
        )?;
    }
    repo.git(&["fast-import", "--quiet"], &input)?;
    let ids = repo.list::<Sha1>(&["rev-parse", "b3", "b4", "b5"])?;
    let &[base, left, right] = ids.as_slice() else { return Err("missing tips".into()) };
    assert_eq!(repo.list::<Sha1>(&["merge-base", "--all", "b4", "b5"])?, [base]);
    let store = repo.store()?;
    let mut history = History::new(&store, Overrides::default());
    assert_eq!(history.merge_base(left, right)?, Some(base));
    assert_eq!(history.merge_bases(right, &[left])?, [base]);
    let counts = history.ahead_behind(left, right)?;
    assert_eq!((counts.ahead, counts.behind), (1, 1));
    Ok(())
}

fn random_history<H: HashKind>() -> Test {
    let repo = Repo::init::<H>()?;
    let mut input = String::new();
    let mut seed = 1307u32 + H::LEN as u32;
    println!(
        "{} fast-import seed={seed}: roots 1,2,3; criss-cross 4,5; four parents 42; equal/skew dates, random merges",
        H::FORMAT.name()
    );
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed >> 8
    };
    for i in 1..=81 {
        writeln!(
            input,
            "commit refs/heads/b{i}\nmark :{i}\nauthor B <b@b> 17000000{i:02} +0000\ncommitter A <a@b> {} +0000\ndata 2\n{i:02}",
            if i == 42 { 4_100_000_000 } else { 1_700_000_000 + next() % 9 }
        )?;
        match i {
            1..=3 => (),
            81 => writeln!(input, "from :35\nmerge :3")?,
            42 => writeln!(input, "from :41\nmerge :4\nmerge :12\nmerge :20")?,
            46 | 66 | 76 => writeln!(input, "from :{}", i - 2)?,
            47 | 67 | 77 => writeln!(input, "from :{}\nmerge :{}", i - 1, i - 2)?,
            4 => writeln!(input, "from :1\nmerge :2")?,
            5 => writeln!(input, "from :2\nmerge :1")?,
            _ => {
                writeln!(input, "from :{}", i - 1)?;
                if next() % 3 == 0 || i == 6 {
                    writeln!(input, "merge :{}", if i == 6 { 4 } else { 1 + next() % (i - 2) })?;
                }
            }
        }
        let path = if i % 5 == 0 || matches!(i, 47 | 66 | 67 | 76) {
            "dir/café"
        } else if i % 3 == 0 {
            "file"
        } else {
            "other"
        };
        let contents = if i == 47 { 45 } else { i };
        writeln!(input, "M 100644 inline {path}\ndata 2\n{contents:02}\n")?;
    }
    input.push_str("tag annotated\nfrom :80\ntagger T <t@b> 1700000999 +0000\ndata 4\nnote\n");
    repo.git(&["fast-import", "--quiet"], &input)?;
    let raw = repo.git(&["cat-file", "tag", "annotated"], "")?;
    let tag = Tag::<H>::parse(raw.as_bytes())?;
    assert_eq!(tag.time, 1_700_000_999);
    assert_eq!(tag.name, b"annotated");
    assert_eq!(tag.message(), b"note");
    let raw = repo.git(&["cat-file", "commit", "b80"], "")?;
    let commit = Commit::<H>::parse(raw.as_bytes())?;
    let data = repo.git(&["show", "-s", "--format=%H %T %at %ct %P", "b80"], "")?;
    let parents = commit.parents().map(|id| id.to_string()).collect::<Vec<_>>().join(" ");
    assert_eq!(
        data.trim(),
        format!("{} {} {} {} {parents}", tag.target, commit.tree, commit.author_time(), commit.time)
    );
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
    assert!(chain.verify_checksums());
    assert!(chain.corrected_dates());
    compare(&repo, Some(chain))?;
    compare(&repo, Some(Graph::<H>::open_for_walk(&objects).ok_or("missing paged chain")?))?;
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
        let graph = Graph::<H>::open_for_walk(&objects).ok_or("missing filtered graph")?;
        let tip = Id::<H>::parse(repo.git(&["rev-parse", "b80"], "")?.trim().as_bytes())?;
        let filter = graph.filter(tip).ok_or("missing filter")?;
        assert_eq!(filter.version(), version);
        assert!(filter.maybe_changed("dir/café".as_bytes()));
        assert!(!filter.maybe_changed(b"never"));
        compare(&repo, Some(graph))?;
    }
    damage::<H>(std::fs::read(&single)?)?;
    repo.git(&["update-ref", "--create-reflog", "refs/heads/upstream", "b70"], "")?;
    repo.git(&["update-ref", "refs/heads/upstream", "b81"], "")?;
    let tips = repo.list::<H>(&["rev-parse", "b70", "b81", "b80"])?;
    let &[old, current, tip] = tips.as_slice() else { return Err("missing reflog tips".into()) };
    let store = repo.store()?;
    let mut history = History::with_graph(&store, Overrides::default(), Graph::open(&objects));
    assert_eq!(
        history.fork_point(tip, current, &[old, current])?,
        repo.list::<H>(&["merge-base", "--fork-point", "upstream", "b80"])?.first().copied()
    );
    check_overrides::<H>(&repo)?;
    let mut damaged = std::fs::read(&single)?;
    *damaged.last_mut().ok_or("no trailer")? ^= 1;
    std::fs::remove_file(&single)?;
    std::fs::write(&single, &damaged)?;
    let graph = Graph::<H>::open(&objects).ok_or("read rejected a modified trailer")?;
    assert!(!graph.verify_checksums());
    let mut unverified = History::with_graph(&store, Overrides::default(), Some(graph));
    let pos = unverified.position(tip)?;
    assert_eq!(unverified.get(pos)?.tree, commit.tree);
    assert_eq!(unverified.object_reads(), 0);
    *damaged.first_mut().ok_or("no header")? ^= 1;
    std::fs::write(single, damaged)?;
    assert!(Graph::<H>::open(&objects).is_none());
    let mut fallback = History::with_graph(&store, Overrides::default(), Graph::open(&objects));
    let pos = fallback.position(tip)?;
    assert_eq!(fallback.get(pos)?.tree, commit.tree);
    assert_eq!(fallback.object_reads(), 1);
    println!("{}: graft, shallow, replace and graph fallback checked", H::FORMAT.name());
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
            assert!(Graph::<H>::parse(mutated).is_none_or(|g| !g.verify_checksums()));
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
    println!("{}: 2048 graph mutations, including recomputed checksums", H::FORMAT.name());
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
    let tip_pos = history.position(left)?;
    if history.graph().is_some_and(Graph::corrected_dates) {
        let row = history.get(tip_pos)?;
        if row.generation != u64::MAX {
            assert!(row.generation > row.time + (1 << 31));
        }
    }
    assert_eq!(history.merge_bases(a, &[b])?, repo.list::<H>(&["merge-base", "--all", "b4", "b5"])?);
    assert_eq!(history.merge_base(a, b)?, repo.list::<H>(&["merge-base", "b4", "b5"])?.first().copied());
    assert_eq!(history.merge_bases(left, &[right])?, repo.list::<H>(&["merge-base", "--all", "b80", "b81"])?);
    assert_eq!(
        history.octopus(&[left, right, common])?,
        repo.list::<H>(&["merge-base", "--all", "--octopus", "b80", "b81", "b35"])?
    );
    assert!(history.is_ancestor(common, right)?);
    assert!(!history.is_ancestor(left, right)?);
    for (ancestor, tip) in [(common, right), (left, right), (right, common), (right, right)] {
        assert_eq!(history.is_ancestor_for_display(ancestor, tip)?, history.is_ancestor(ancestor, tip)?);
    }
    if history.graph().is_none() {
        let parent = *repo.list::<H>(&["rev-parse", "b80^"])?.first().ok_or("missing first parent")?;
        let mut fast = History::with_graph(&store, Overrides::default(), None);
        assert!(fast.is_ancestor(parent, left)?);
        assert_eq!(fast.object_reads(), 2);
    }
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
    if history.graph().is_some() && history.get(tip_pos)?.generation != u64::MAX {
        assert_eq!(history.object_reads(), 0);
    }
    let path = "dir/café";
    let paths = vec![path.as_bytes().to_vec()];
    for with_path in [false, true] {
        let mut args = vec!["rev-list", "--ancestry-path", "b35..b80"];
        let mut options = Options { ancestry_path: true, ..Default::default() };
        if with_path {
            args.extend(["--", path]);
            options.paths.clone_from(&paths);
        }
        let actual = history.excluding(&[left], &[common], options)?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(actual, repo.list::<H>(&args)?, "{args:?}");
    }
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
    let mut checked = String::new();
    for (args, options) in [
        (vec![], Options::default()),
        (vec!["--full-history"], Options { full_history: true, ..Default::default() }),
        (vec!["--simplify-merges"], Options { simplify_merges: true, ..Default::default() }),
        (vec!["--first-parent"], Options { first_parent: true, ..Default::default() }),
        (
            vec!["--reverse", "--skip=3", "--max-count=11"],
            Options { reverse: true, skip: 3, max_count: Some(11), ..Default::default() },
        ),
        (vec!["--merges"], Options { parents: Parents { min: 2, max: None }, ..Default::default() }),
        (vec!["--no-merges"], Options { parents: Parents { min: 0, max: Some(1) }, ..Default::default() }),
        (vec!["--max-parents=0"], Options { parents: Parents { min: 0, max: Some(0) }, ..Default::default() }),
        (
            vec!["--min-parents=2", "--max-parents=2"],
            Options { parents: Parents { min: 2, max: Some(2) }, ..Default::default() },
        ),
        (vec!["--until=@1700000004"], Options { until: Some(1700000004), ..Default::default() }),
        (vec!["--since=@1700000002"], Options { since: Some(1700000002), ..Default::default() }),
    ] {
        write!(checked, " {}", args.join(" "))?;
        let mut argv = vec!["rev-list"];
        argv.extend(args);
        argv.push("b80");
        let expected = repo.list::<H>(&argv)?;
        let actual = history.walk(&tips, options.clone())?.collect::<fori_core::Result<Vec<_>>>()?;
        assert_eq!(actual, expected, "{argv:?}");
        argv.extend(["--", path]);
        let expected = repo.list::<H>(&argv)?;
        let version = history.graph().and_then(|g| g.filter(left)).map(|f| f.version());
        let mut walk = history.walk(&tips, Options { paths: paths.clone(), ..options })?;
        let actual = walk.by_ref().collect::<fori_core::Result<Vec<_>>>()?;
        if let Some(version) = version
            && argv.len() == 4
        {
            assert_eq!(walk.bloom_skips() > 0, version == 2);
            println!("{} Bloom skips: {}", H::FORMAT.name(), walk.bloom_skips());
        }
        assert_eq!(actual, expected, "{argv:?}");
    }
    println!(
        "{}: matched Git rev-list with/without {path}: default --topo-order --date-order --author-date-order a..b ^a a...b --ancestry-path{checked}; merge-base single/--all/--octopus and ahead-behind",
        H::FORMAT.name()
    );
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
