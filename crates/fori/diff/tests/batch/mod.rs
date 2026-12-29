use super::*;
mod cache;
mod checkout;
mod parallel;
mod recursive;
mod scenarios;
use std::{fmt::Write, path::PathBuf, process::Command};

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn run(&self, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
        self.status(args, input, true)
    }
    fn status(&self, args: &[&str], input: &[u8], success: bool) -> Result<Vec<u8>> {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let mut cmd =
            Command::new(git.canonicalize().map_err(|e| Error::io("set FORI_GIT to built upstream git", git, e))?);
        cmd.current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "maintenance.auto=false", "-c", "gc.auto=0"])
            .args(args);
        let out = fori_core::child::capture(cmd, input)?;
        assert_eq!(out.status.success(), success, "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        if !success {
            return Ok(out.stderr);
        }
        Ok(out.stdout)
    }
}

fn make<H: HashKind>(
    db: &mut Memory<H>,
    stream: &mut Vec<u8>,
    seed: &mut u64,
    moves: &[(char, char, u8)],
    directory: u8,
) -> Result<Id<H>> {
    let mut tree = Vec::new();
    stream.extend_from_slice(
        b"commit refs/heads/triples\ncommitter T <t@example.org> 1000000000 +0000\ndata 1\nx\ndeleteall\n",
    );
    for (name, mode) in [("d", 0o100644), ("f", 0o100644), ("g", 0o100755), ("link", 0o120000), ("raw", 0o100644)] {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let choice = *seed >> 61;
        if choice == 0 {
            continue;
        }
        let mode = if name == "g" && choice.is_multiple_of(2) { 0o100644 } else { mode };
        let mode = if name == "link" && choice > 4 { 0o100644 } else { mode };
        let nested = name == "d" && choice > 3;
        let file = if nested { "d/child" } else { name };
        let data = match (name, choice) {
            ("g", 1) => "a b\n".to_owned(),
            ("g", 2) => "a\tb\n".to_owned(),
            ("g", 3) => "a b\r\n".to_owned(),
            ("g", 4) => "a b  \n".to_owned(),
            ("g", 5) => "ab\n".to_owned(),
            _ => format!("{name}{}{}\n", if name == "raw" { "\0" } else { " " }, choice),
        };
        stream.extend_from_slice(format!("M {mode:o} inline {file}\ndata {}\n{data}\n", data.len()).as_bytes());
        let item = db.add(mode, data.into_bytes())?;
        let item = if nested { Item { mode: DIRECTORY, id: db.tree(&[(b"child", item)])? } } else { item };
        append_entry(&mut tree, TreeEntry { name: name.as_bytes(), item })?;
    }
    let dir = if directory == 1 { "to" } else { "src" };
    let mut children = Vec::new();
    for child in ["a", "b", "c"].into_iter().take(if directory == 2 { 3 } else { 2 }) {
        let data = format!("directory child {child}\n");
        stream.extend_from_slice(format!("M 100644 inline {dir}/{child}\ndata {}\n{data}\n", data.len()).as_bytes());
        children.push((child.as_bytes(), db.add(0o100644, data.into_bytes())?));
    }
    let subtree = Item { mode: DIRECTORY, id: db.tree(&children)? };
    append_entry(&mut tree, TreeEntry { name: dir.as_bytes(), item: subtree })?;
    for (path, origin, edit) in moves {
        let name = format!("z{path}");
        let data = format!(
            "{origin} alpha original\n{origin} beta original\nedit: {edit}\n{origin} gamma original\n{origin} end\n"
        );
        stream.extend_from_slice(format!("M 100644 inline {name}\ndata {}\n{data}\n", data.len()).as_bytes());
        let item = db.add(0o100644, data.into_bytes())?;
        append_entry(&mut tree, TreeEntry { name: name.as_bytes(), item })?;
    }
    stream.push(b'\n');
    Ok(db.add(DIRECTORY, tree)?.id)
}

fn compare<H: HashKind>(count: usize) -> Result<()> {
    let path = std::env::temp_dir().join(format!("fori-merge-{}-{}", std::process::id(), H::LEN));
    std::fs::create_dir(&path).map_err(|e| Error::io("create fixture", &path, e))?;
    let repo = Repo(path);
    repo.run(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())], b"")?;
    let mut db = Memory::default();
    // Reproducible but independent streams for the two object formats.
    let initial_seed = if H::LEN == 20 { 120u64 } else { 947u64 };
    let mut seed = initial_seed;
    let mut stream = Vec::new();
    let mut requests = String::new();
    let mut cases = Vec::<[Id<H>; 3]>::new();
    for n in 0..count {
        let base = ('a', 'a', 0);
        let changed = ('a', 'a', 2);
        let moved = ('b', 'a', 1);
        let mut scenario: [&[(char, char, u8)]; 3] = match n % 8 {
            0 => [&[base], &[moved], &[changed]],
            1 => [&[base], &[moved], &[]],
            2 => [&[base], &[('b', 'a', 0)], &[]],
            3 => [&[base], &[moved], &[('c', 'a', 2)]],
            4 => [&[base], &[moved], &[('b', 'a', 2)]],
            5 => [&[base], &[moved], &[changed, ('b', 'x', 3)]],
            6 => [&[base, ('c', 'c', 0)], &[moved, ('c', 'c', 0)], &[base, ('b', 'c', 2)]],
            _ => [&[base], &[('b', 'a', 0)], &[changed]],
        };
        if seed & 256 != 0 {
            scenario.swap(1, 2);
        }
        let [base, left, right] = scenario;
        let (a, b) = if seed & 128 == 0 { (1, 2) } else { (2, 1) };
        let mut next = |moves: &[(char, char, u8)], dir| make(&mut db, &mut stream, &mut seed, moves, dir);
        let roots = [next(base, 0)?, next(left, a)?, next(right, b)?];
        let [base, a, b] = roots;
        writeln!(requests, "{base} -- {a} {b}").map_err(|_| Error::invalid("request"))?;
        cases.push(roots);
    }
    let distinct = cases.iter().collect::<std::collections::BTreeSet<_>>().len();
    assert_eq!(count, distinct);
    eprintln!(
        "{}: {distinct} distinct pseudorandom triples (LCG seed {initial_seed}, randomized file and directory move sides, modes, D/F, symlinks, binary and whitespace edits)",
        H::FORMAT.name()
    );
    repo.run(&["fast-import", "--quiet"], &stream)?;
    use fori_diff::merge::{DirectoryRenames as Dir, Renames};
    use fori_diff::text::{
        Whitespace,
        merge::{Favor, Style},
    };
    let default = Options::default();
    let filter = std::env::var("FORI_MERGE_CASE").unwrap_or_default();
    let mut checked = false;
    for (config, setting) in [
        ("", default),
        ("-Xno-renames", Options { renames: None, ..default }),
        ("merge.renames=false", Options { renames: None, ..default }),
        ("merge.renameLimit=1", Options { renames: Some(Renames { limit: 1, ..Renames::default() }), ..default }),
        (
            "merge.directoryRenames=true",
            Options { renames: Some(Renames { directories: Dir::Apply, ..Renames::default() }), ..default },
        ),
        (
            "merge.directoryRenames=false",
            Options { renames: Some(Renames { directories: Dir::Disabled, ..Renames::default() }), ..default },
        ),
        ("-Xfind-renames=95%", Options { renames: Some(Renames { minimum: 57000, ..Renames::default() }), ..default }),
        ("-Xours", Options { favor: Favor::Ours, ..default }),
        ("-Xtheirs", Options { favor: Favor::Theirs, ..default }),
        ("merge.conflictStyle=diff3", Options { style: Style::Diff3, ..default }),
        ("merge.conflictStyle=zdiff3", Options { style: Style::ZDiff3, ..default }),
        ("-Xignore-space-change", Options { whitespace: Whitespace::IgnoreChange, ..default }),
        ("-Xignore-all-space", Options { whitespace: Whitespace::IgnoreAll, ..default }),
        ("-Xignore-space-at-eol", Options { whitespace: Whitespace::IgnoreSpaceAtEol, ..default }),
        ("-Xignore-cr-at-eol", Options { whitespace: Whitespace::IgnoreCrAtEol, ..default }),
        ("-Xsubtree", Options { subtree: Some(b""), ..default }),
        ("-Xsubtree=src", Options { subtree: Some(b"src"), ..default }),
        ("-Xrenormalize", Options { renormalize: true, ..default }),
    ] {
        if !config.contains(&filter) {
            continue;
        }
        checked = true;
        if setting.renormalize {
            let path = repo.0.join(".git/info/attributes");
            std::fs::write(&path, b"g text eol=lf\n").map_err(|e| Error::io("attributes", &path, e))?;
        }
        let mut args = vec![];
        if config.starts_with("merge.") {
            args.extend(["-c", config]);
        }
        args.extend(["merge-tree", "--stdin", "-z", "--write-tree", "--messages"]);
        if config.starts_with("-X") {
            args.push(config);
        }
        let bytes = repo.run(&args, requests.as_bytes())?;
        let mut fields = bytes.split(|&b| b == 0);
        for (n, roots) in cases.iter().copied().enumerate() {
            let hex = roots.map(|id| id.hex());
            let options = Options { labels: hex.each_ref().map(|v| v.as_bytes()), ..setting };
            let result = fori_diff::merge::trees(&db, roots, &options)?;
            checkout::verify(&db, roots[1], &result)?;
            check(&mut fields, result, n)?;
        }
        assert_eq!(fields.collect::<Vec<_>>(), [b"".as_slice()]);
        eprintln!("{count} {} triples ({config}) matched git merge-tree", H::FORMAT.name());
    }
    assert!(checked && count > 0, "no matching merge cases");
    Ok(())
}

fn check<'a, H: HashKind>(
    fields: &mut impl Iterator<Item = &'a [u8]>,
    result: fori_diff::merge::Merged<H>,
    n: usize,
) -> Result<()> {
    let clean = fields.next();
    let tree = fields.next();
    let stages: Vec<_> = fields.by_ref().take_while(|s| !s.is_empty()).collect();
    let mut messages = vec![];
    while let Some(size) = fields.next().filter(|s| !s.is_empty()) {
        let paths = match size {
            b"1" => 1,
            b"2" => 2,
            b"3" => 3,
            b"4" => 4,
            b"5" => 5,
            _ => return Err(Error::invalid("unexpected message path count")),
        };
        let paths: Vec<_> = fields.by_ref().take(paths).map(<[u8]>::to_vec).collect();
        messages.push((fields.next(), paths));
        fields.next();
    }
    let plan = result.plan;
    let is_clean = plan.clean();
    let mut actual = vec![];
    for (path, items) in plan.conflicts {
        for (i, slot) in items.iter().enumerate() {
            if let Some(item) = slot {
                let mut line = format!("{:06o} {} {}\t", item.mode, item.id, i + 1).into_bytes();
                line.extend_from_slice(&path);
                actual.push(line);
            }
        }
    }
    let kinds: Vec<_> = plan
        .messages
        .into_iter()
        .map(|msg| {
            let kind: &[u8] = match msg.kind {
                Kind::AutoMerging => b"Auto-merging",
                Kind::Contents => b"CONFLICT (contents)",
                Kind::Binary => b"CONFLICT (binary)",
                Kind::ModifyDelete => b"CONFLICT (modify/delete)",
                Kind::FileDirectory => b"CONFLICT (file/directory)",
                Kind::DistinctModes => b"CONFLICT (distinct modes)",
                Kind::RenameRename => b"CONFLICT (rename/rename)",
                Kind::RenameCollision => b"CONFLICT (rename involved in collision)",
                Kind::RenameDelete { .. } => b"CONFLICT (rename/delete)",
                Kind::DirectorySuggested => b"CONFLICT (directory rename suggested)",
                Kind::DirectoryApplied => b"Path updated due to directory rename",
                Kind::DirectorySkipped => b"Directory rename skipped since directory was renamed on both sides",
                Kind::DirectoryBlocked => b"CONFLICT (file in way of directory rename)",
                Kind::DirectoryCollision => b"CONFLICT(directory rename collision)",
                Kind::DirectorySplit => b"CONFLICT(directory rename unclear split)",
                Kind::SubmoduleFastForward => b"Fast forwarding submodule",
                Kind::SubmoduleNotInitialized => b"CONFLICT (submodule not initialized)",
                Kind::SubmoduleNoBase => b"CONFLICT (submodule lacks merge base)",
                Kind::SubmoduleMissingHistory => b"CONFLICT (submodule history not available)",
                Kind::SubmoduleRewind => b"CONFLICT (submodule may have rewinds)",
                Kind::SubmoduleResolution => b"CONFLICT (submodule with possible resolution)",
                Kind::SubmoduleConflict => b"CONFLICT (submodule)",
            };
            (Some(kind), msg.paths)
        })
        .collect();
    if actual != stages || kinds != messages || clean != Some(if is_clean { b"1".as_slice() } else { b"0".as_slice() })
    {
        eprintln!("case {n} expected {:?} actual {}", tree.map(String::from_utf8_lossy), result.root);
        for line in &stages {
            eprintln!("git {}", String::from_utf8_lossy(line));
        }
        for line in &actual {
            eprintln!("fori {}", String::from_utf8_lossy(line));
        }
        for (kind, paths) in &messages {
            eprintln!(
                "git {:?} {:?}",
                kind.map(String::from_utf8_lossy),
                paths.iter().map(|v| String::from_utf8_lossy(v)).collect::<Vec<_>>()
            );
        }
        for (kind, paths) in &kinds {
            eprintln!(
                "fori {:?} {:?}",
                kind.map(String::from_utf8_lossy),
                paths.iter().map(|v| String::from_utf8_lossy(v)).collect::<Vec<_>>()
            );
        }
        return Err(Error::invalid("merge records mismatch"));
    }

    if tree != Some(result.root.hex().as_bytes()) {
        return Err(Error::invalid(format!(
            "tree mismatch at case {n}: {} vs {:?}",
            result.root,
            tree.map(String::from_utf8_lossy)
        )));
    }
    Ok(())
}

#[test]
fn tree_batch() -> Result<()> {
    let n = std::env::var("FORI_MERGE_TRIPLES").ok().and_then(|s| s.parse().ok()).unwrap_or(64);
    compare::<Sha1>(n)?;
    compare::<Sha256>(n)?;
    eprintln!(
        "checked each Git result: status, root id, ordered mode/id/stage/path entries and message kind/path vectors; replayed checkout delta"
    );
    Ok(())
}
