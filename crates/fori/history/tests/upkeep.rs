#![forbid(unsafe_code)]

use fori_core::{FileDigest, HashKind, Id, Sha1, Sha256};
use fori_history::{BloomWrite, Graph, History, Options, Overrides};
use fori_odb::ObjectStore;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

type Test<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Fixture {
    fn git(&self, args: &[&str], date: &str) -> Test<String> {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let output = Command::new(git.canonicalize().map_err(|_| "set FORI_GIT to upstream Git")?)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=f@example.com",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "-c",
                "core.ignorecase=false",
            ])
            .args(args)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .output()?;
        if !output.status.success() {
            return Err(format!("git {args:?}: {}", String::from_utf8_lossy(&output.stderr)).into());
        }
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }
}

#[test]
fn bloom_prefixes_match_git_across_file_and_directory_swaps() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-prefixes-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let repo = Fixture(dir);
    let date = "@1700000000 +0000";
    repo.git(&["init", "-q", "-b", "main", "--object-format=sha1", "--ref-format=files"], date)?;
    for name in ["a", "a.txt", "b"] {
        fs::write(repo.0.join(name), b"old")?;
    }
    repo.git(&["add", "."], date)?;
    repo.git(&["commit", "-qm", "files"], date)?;
    repo.git(&["rm", "-q", "a", "a.txt", "b"], date)?;
    for name in ["a", "b"] {
        let path = repo.0.join(name);
        fs::create_dir(&path)?;
        fs::write(path.join("one"), b"one")?;
        fs::write(path.join("two"), b"two")?;
    }
    repo.git(&["add", "."], date)?;
    repo.git(&["commit", "-qm", "directories"], date)?;
    repo.git(&["revert", "--no-edit", "HEAD"], date)?;
    let objects = repo.0.join(".git/objects");
    let store = ObjectStore::<Sha1>::open(&objects, &Default::default())?;
    let tip = Id::parse(repo.git(&["rev-parse", "HEAD"], date)?.as_bytes())?;
    repo.git(
        &["-c", "commitGraph.changedPathsVersion=2", "commit-graph", "write", "--reachable", "--changed-paths"],
        date,
    )?;
    let graph = Graph::encode_layer(&store, &[tip], None, true, Some(2))?.ok_or("missing layer")?;
    assert_eq!(graph.bytes, fs::read(objects.join("info/commit-graph"))?);
    Ok(())
}

#[test]
fn limited_rewrites_keep_cached_filters_out_of_the_new_budget() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-budget-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let repo = Fixture(dir);
    let date = "@1700000000 +0000";
    repo.git(&["init", "-q", "-b", "main", "--object-format=sha256", "--ref-format=files"], date)?;
    let tree = repo.git(&["write-tree"], date)?;
    let mut tip = repo.git(&["commit-tree", &tree, "-m", "root"], date)?;
    for i in 1..17 {
        let earlier = format!("@{} +0000", 1700000000 - i);
        tip = repo.git(&["commit-tree", &tree, "-m", &i.to_string(), "-p", &tip], &earlier)?;
    }
    repo.git(&["update-ref", "HEAD", &tip], date)?;
    let objects = repo.0.join(".git/objects");
    let store = ObjectStore::<Sha256>::open(&objects, &Default::default())?;
    let tip = Id::parse(tip.as_bytes())?;
    let mut prior = None;
    for (limit, count) in [(1, 1), (0, 1), (2, 3), (5, 8), (12, 17), (0, 17)] {
        repo.git(
            &["commit-graph", "write", "--reachable", "--changed-paths", &format!("--max-new-filters={limit}")],
            date,
        )?;
        let settings = BloomWrite { limit: Some(limit), prior: prior.as_ref(), ..BloomWrite::new(1) };
        let image = Graph::encode_layer_with_budget(&store, &[tip], None, true, Some(settings))?.ok_or("layer")?;
        let expected = fs::read(objects.join("info/commit-graph"))?;
        assert_eq!(image.bytes.len(), expected.len());
        assert_eq!(image.bytes.iter().zip(expected).position(|(&a, b)| a != b), None, "limit {limit}");
        let graph = Graph::<Sha256>::parse(image.bytes).ok_or("graph")?;
        assert_eq!(graph.commit_ids().filter(|&id| graph.filter(id).is_some()).count(), count);
        prior = Some(graph);
    }
    Ok(())
}

#[test]
fn automatic_layer_threshold_matches_git_with_shared_base_refs() -> Test {
    let dir = std::env::temp_dir().join(format!("fori-threshold-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let repo = Fixture(dir);
    let date = "@1700000000 +0000";
    repo.git(&["init", "-q", "-b", "main", "--object-format=sha1", "--ref-format=files"], date)?;
    let tree = repo.git(&["write-tree"], date)?;
    let root = repo.git(&["commit-tree", &tree, "-m", "root"], date)?;
    for name in ["HEAD", "refs/heads/base", "refs/heads/alias"] {
        repo.git(&["update-ref", name, &root], date)?;
    }
    repo.git(&["commit-graph", "write", "--reachable", "--split=no-merge"], date)?;
    let objects = repo.0.join(".git/objects");
    let store = ObjectStore::<Sha1>::open(&objects, &Default::default())?;
    let base = Graph::<Sha1>::open_for_walk(&objects).ok_or("base")?;
    let root_id = Id::parse(root.as_bytes())?;
    let mut tips = vec![root_id, root_id, root_id];
    for name in ["left", "right"] {
        let tip = repo.git(&["commit-tree", &tree, "-m", name, "-p", &root], date)?;
        repo.git(&["update-ref", &format!("refs/heads/{name}"), &tip], date)?;
        tips.push(Id::parse(tip.as_bytes())?);
    }
    for limit in [3, 2] {
        let needed = Graph::needs_layer(&store, &tips, Some(&base), limit)?;
        repo.git(
            &[
                "-c",
                "maintenance.auto=true",
                "-c",
                &format!("maintenance.commit-graph.auto={limit}"),
                "maintenance",
                "run",
                "--auto",
                "--no-detach",
                "--task=commit-graph",
            ],
            date,
        )?;
        let graph = Graph::<Sha1>::open(&objects).ok_or("updated graph")?;
        assert_eq!(needed, limit == 2);
        assert_eq!(graph.commit_ids().count(), if needed { 3 } else { 1 });
        assert!(!Graph::needs_layer(&store, &tips, Some(&graph), limit)?);
    }
    repo.git(&["commit-graph", "verify"], date)?;
    Ok(())
}

fn compare<H: HashKind>(backend: &str) -> Test {
    let name = H::FORMAT.name();
    let dir = std::env::temp_dir().join(format!("fori-graph-{name}-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let repo = Fixture(dir);
    let early = "@1000000000 +0000";
    let late = "@4000000000 +0000";
    repo.git(
        &["init", "-q", "-b", "main", &format!("--object-format={name}"), &format!("--ref-format={backend}")],
        early,
    )?;
    let tree = repo.git(&["write-tree"], early)?;
    let root = repo.git(&["commit-tree", &tree, "-m", "root"], late)?;
    let left = repo.git(&["commit-tree", &tree, "-m", "left", "-p", &root], early)?;
    let right = repo.git(&["commit-tree", &tree, "-m", "right", "-p", &root], late)?;
    let third = repo.git(&["commit-tree", &tree, "-m", "third", "-p", &root], early)?;
    let tip = repo.git(&["commit-tree", &tree, "-m", "octopus", "-p", &left, "-p", &right, "-p", &third], early)?;
    repo.git(&["update-ref", "HEAD", &tip], early)?;
    let objects = repo.0.join(".git/objects");
    let store = ObjectStore::<H>::open(&objects, &Default::default())?;
    let single = objects.join("info/commit-graph");
    for (version, corrected) in [("commitGraph.generationVersion=1", false), ("commitGraph.generationVersion=2", true)]
    {
        repo.git(&["-c", version, "commit-graph", "write", "--reachable"], early)?;
        let bytes = Graph::encode_layer(&store, &[Id::parse(tip.as_bytes())?], None, corrected, None)?
            .ok_or("empty layer")?
            .bytes;
        assert_eq!(fs::read(&single)?, bytes);
        fs::remove_file(&single)?;
        fs::write(&single, bytes)?;
        repo.git(&["commit-graph", "verify"], early)?;
        let graph = Graph::<H>::open(&objects).ok_or("cannot open graph")?;
        graph.verify_commits(&store, false)?;
        let checked = Graph::<H>::open_for_repack(&objects).ok_or("rejected checked graph")?;
        let mut pending = Vec::new();
        assert!(checked.repack_links(Id::parse(tip.as_bytes())?, &mut pending));
        assert!(!checked.repack_links(Id::parse(tree.as_bytes())?, &mut pending));
        assert_eq!(
            pending.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [&tree, &left, &right, &third].map(String::as_str)
        );
        pending.clear();
        let tip_id = Id::parse(tip.as_bytes())?;
        assert!(checked.repack_parents(tip_id, &mut pending));
        assert_eq!(pending, [Id::parse(left.as_bytes())?, Id::parse(right.as_bytes())?, Id::parse(third.as_bytes())?]);
        assert_eq!(checked.nth_first_parent(tip_id, 1), pending.first().copied());
        assert_eq!(checked.nth_first_parent(tip_id, usize::MAX), None);
        let mut damaged = fs::read(&single)?;
        *damaged.last_mut().ok_or("short graph")? ^= 1;
        fs::write(&single, &damaged)?;
        assert!(Graph::<H>::open_for_repack(&objects).is_none());
        // A valid checksum does not excuse an impossible topological level,
        // even if corrected commit dates are present and still increasing.
        let chunk = damaged
            .get(8..)
            .ok_or("header")?
            .as_chunks::<12>()
            .0
            .iter()
            .find(|c| c.starts_with(b"CDAT"))
            .ok_or("CDAT")?;
        let start = u64::from_be_bytes(*chunk.last_chunk().ok_or("chunk offset")?) as usize;
        *damaged.get_mut(start + H::LEN + 8).ok_or("level")? ^= 0x10;
        let end = damaged.len() - H::LEN;
        let (body, tail) = damaged.split_at_mut(end);
        let mut hash = H::File::default();
        hash.update(body);
        tail.copy_from_slice(hash.finish().as_bytes());
        fs::write(&single, &damaged)?;
        assert!(Graph::<H>::open(&objects).is_some_and(|g| g.verify_checksums()));
        assert!(Graph::<H>::open_for_repack(&objects).is_none());
        fs::remove_file(&single)?;
    }
    fs::create_dir(repo.0.join("nested"))?;
    fs::write(repo.0.join("nested/é-two"), b"two")?;
    fs::write(repo.0.join("nested/one"), b"one")?;
    fs::write(repo.0.join("nested/x中"), b"tail")?;
    // Exactly 512 distinct changes including the two shared prefixes.
    let group = repo.0.join("nested/group");
    fs::create_dir(&group)?;
    for i in 0..507 {
        fs::hard_link(repo.0.join("nested/one"), group.join(format!("f{i}")))?;
    }
    repo.git(&["add", "nested"], early)?;
    repo.git(&["commit", "-qm", "paths"], early)?;
    let paths = repo.git(&["rev-parse", "HEAD"], early)?;
    for version in [1, 2] {
        repo.git(
            &[
                "-c",
                &format!("commitGraph.changedPathsVersion={version}"),
                "commit-graph",
                "write",
                "--reachable",
                "--changed-paths",
            ],
            early,
        )?;
        let image = Graph::encode_layer(&store, &[Id::parse(paths.as_bytes())?], None, true, Some(version))?
            .ok_or("no filters")?;
        let expected = fs::read(&single)?;
        assert_eq!(expected.iter().zip(&image.bytes).position(|(a, b)| a != b), None, "Bloom version {version}");
        assert_eq!(expected.len(), image.bytes.len());
        // A decreasing offset makes later slices overlap earlier filters.
        // A valid graph checksum cannot authorize copying that table.
        let mut damaged = expected.clone();
        let chunk = damaged
            .get(8..)
            .ok_or("header")?
            .as_chunks::<12>()
            .0
            .iter()
            .find(|c| c.starts_with(b"BIDX"))
            .ok_or("BIDX")?;
        let offset = usize::try_from(u64::from_be_bytes(*chunk.last_chunk().ok_or("chunk offset")?))?;
        damaged.get_mut(offset..).and_then(|b| b.get_mut(4..8)).ok_or("second filter")?.fill(0);
        let (body, tail) = damaged.split_at_mut(expected.len() - H::LEN);
        let mut hash = H::File::default();
        hash.update(body);
        tail.copy_from_slice(hash.finish().as_bytes());
        let prior = Graph::<H>::parse(damaged).ok_or("missing graph")?;
        assert!(prior.verify_checksums());
        let rebuilt = Graph::encode_layer_with_budget(
            &store,
            &[Id::parse(paths.as_bytes())?],
            None,
            true,
            Some(BloomWrite { prior: Some(&prior), ..BloomWrite::new(version) }),
        )?
        .ok_or("no rebuilt graph")?;
        assert_eq!(expected, rebuilt.bytes);
        fs::remove_file(&single)?;
        fs::write(&single, image.bytes)?;
        repo.git(&["commit-graph", "verify"], early)?;
        let graph = Graph::<H>::open(&objects).ok_or("cannot open Bloom graph")?;
        let mut history = History::with_graph(&store, Overrides::default(), Some(graph));
        for name in ["nested", "nested/one", "nested/x中", "nested/group/f506", "not-present"] {
            let expected = repo.git(&["rev-list", "HEAD", "--", name], early)?;
            let options = Options { paths: vec![name.as_bytes().to_vec()], ..Default::default() };
            let actual =
                history.walk(&[Id::parse(paths.as_bytes())?], options)?.collect::<fori_core::Result<Vec<_>>>()?;
            assert_eq!(actual.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"), expected);
        }
        fs::remove_file(&single)?;
    }
    let mut prior_graph = None;
    let mut known = std::collections::HashSet::new();
    for limit in [0, 2, 1] {
        repo.git(
            &["commit-graph", "write", "--reachable", "--changed-paths", &format!("--max-new-filters={limit}")],
            early,
        )?;
        let bytes = Graph::encode_layer_with_budget(
            &store,
            &[Id::parse(paths.as_bytes())?],
            None,
            true,
            Some(BloomWrite { limit: Some(limit), prior: prior_graph.as_ref(), ..BloomWrite::new(1) }),
        )?
        .ok_or("missing limited graph")?
        .bytes;
        let expected = fs::read(&single)?;
        assert_eq!(expected.len(), bytes.len());
        assert_eq!(expected.iter().zip(&bytes).position(|(a, b)| a != b), None, "limit {limit}");
        let graph = Graph::<H>::parse(bytes).ok_or("invalid limited graph")?;
        let prior = known.len();
        known.extend(graph.commit_ids().filter(|&id| graph.filter(id).is_some()));
        assert_eq!(known.len(), prior + limit);
        prior_graph = Some(graph);
    }
    fs::remove_file(&single)?;
    repo.git(&["update-ref", "HEAD", &root], early)?;
    repo.git(&["commit-graph", "write", "--reachable", "--split=no-merge"], early)?;
    let base = Graph::open(&objects).ok_or("missing base")?;
    repo.git(&["update-ref", "HEAD", &tip], early)?;
    repo.git(&["commit-graph", "write", "--reachable", "--split=no-merge"], early)?;
    let bytes =
        Graph::encode_layer(&store, &[Id::parse(tip.as_bytes())?], Some(&base), true, None)?.ok_or("empty tip")?.bytes;
    let chain = Graph::<H>::open(&objects).ok_or("missing chain")?;
    let id = chain.layer_ids().last().ok_or("no tip")?;
    let path = objects.join(format!("info/commit-graphs/graph-{id}.graph"));
    assert_eq!(fs::read(&path)?, bytes);
    fs::remove_file(&path)?;
    fs::write(path, bytes)?;
    repo.git(&["commit-graph", "verify"], early)?;
    let graph = Graph::<H>::open(&objects).ok_or("cannot reopen chain")?;
    let mut history = History::with_graph(&store, Overrides::default(), Some(graph));
    let actual =
        history.walk(&[Id::parse(tip.as_bytes())?], Options::default())?.collect::<fori_core::Result<Vec<_>>>()?;
    assert_eq!(
        actual.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"),
        repo.git(&["rev-list", "HEAD"], early)?
    );
    Ok(())
}

#[test]
fn split_children_share_an_octopus_base_without_changing_graph_bytes() -> Test {
    fn check<H: HashKind>(corrected: bool) -> Test {
        let format = H::FORMAT.name();
        let dir = std::env::temp_dir().join(format!("fori-split-{format}-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let repo = Fixture(dir);
        let early = "@1000000000 +0000";
        let late = "@4000000000 +0000";
        repo.git(&["init", "-q", "-b", "main", &format!("--object-format={format}"), "--ref-format=files"], early)?;
        repo.git(&["config", "commitGraph.generationVersion", if corrected { "2" } else { "1" }], early)?;
        repo.git(&["config", "commitGraph.changedPathsVersion", "1"], early)?;
        let tree = repo.git(&["write-tree"], early)?;
        let mut parents = Vec::new();
        for i in 0..5 {
            parents.push(repo.git(&["commit-tree", &tree, "-m", &i.to_string()], late)?);
        }
        let mut args = vec!["commit-tree", &tree, "-m", "merge"];
        for parent in &parents {
            args.extend(["-p", parent]);
        }
        let merge = repo.git(&args, early)?;
        repo.git(&["update-ref", "HEAD", &merge], early)?;
        let write = ["commit-graph", "write", "--reachable", "--split=no-merge", "--changed-paths"];
        repo.git(&write, early)?;
        let objects = repo.0.join(".git/objects");
        let store = ObjectStore::<H>::open(&objects, &Default::default())?;
        let base = Graph::open(&objects).ok_or("missing base")?;
        let mut tips = Vec::new();
        for i in 0..5 {
            let child = repo.git(&["commit-tree", &tree, "-m", &i.to_string(), "-p", &merge], early)?;
            repo.git(&["update-ref", &format!("refs/heads/tip{i}"), &child], early)?;
            tips.push(Id::parse(child.as_bytes())?);
        }
        let image = Graph::encode_layer(&store, &tips, Some(&base), corrected, Some(1))?.ok_or("children")?;
        repo.git(&write, early)?;
        let graph = Graph::<H>::open(&objects).ok_or("chain")?;
        assert_eq!(graph.layer_count(), 2);
        let id = graph.layer_ids().last().ok_or("tip")?;
        assert_eq!(fs::read(objects.join(format!("info/commit-graphs/graph-{id}.graph")))?, image.bytes);
        graph.verify_commits(&store, false)?;
        graph.verify_commits(&store, true)?;
        let checked = Graph::<H>::check_files(&store, &objects, true)?;
        assert!(checked.complete && checked.checksums_match);
        assert_eq!(checked.checked_commits, tips.len());
        assert!(checked.problem.is_none() && checked.invalid_parent.is_none());
        repo.git(&["commit-graph", "verify"], early)?;
        Ok(())
    }
    check::<Sha1>(false)?;
    check::<Sha256>(true)
}

#[test]
fn sha1() -> Test {
    compare::<Sha1>("files")
}
#[test]
fn sha256() -> Test {
    compare::<Sha256>("reftable")
}
