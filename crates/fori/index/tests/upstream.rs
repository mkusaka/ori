#![forbid(unsafe_code)]
use fori_core::{HashKind, Sha1, Sha256};
use fori_index::{Image, Index, Timestamp};
use std::{fs, path::PathBuf, process::Command};

struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn git(&self, args: &[&str]) -> Vec<u8> {
        self.input(args, &[])
    }
    fn input(&self, args: &[&str], input: &[u8]) -> Vec<u8> {
        let output = self.run(args, input);
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    }
    fn run(&self, args: &[&str], input: &[u8]) -> std::process::Output {
        use std::{io::Write, process::Stdio};
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let mut child = Command::new(git)
            .current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("set FORI_GIT to upstream git");
        child.stdin.take().expect("pipe").write_all(input).expect("git stdin");
        child.wait_with_output().expect("git output")
    }
}
fn check<H: HashKind>() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("fori-index-{}-{}", std::process::id(), H::FORMAT.name()));
    fs::create_dir(&path)?;
    let repo = Repo(path);
    repo.git(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())]);
    for i in 0..140 {
        fs::write(repo.0.join(format!("prefix-{i:04}")), b"data")?;
    }
    repo.git(&["add", "."]);
    let file = repo.0.join(".git/index");
    for version in [2, 3, 4] {
        if version == 3 {
            repo.git(&["update-index", "--skip-worktree", "prefix-0001"]);
        }
        repo.git(&["update-index", &format!("--index-version={version}")]);
        let index = Image::<H>::open(fs::read(&file)?, Timestamp { sec: 1, nsec: 0 }, true)?;
        assert_eq!(index.version(), version);
        convert::<H>(&repo, &index, if version == 4 { 2 } else { 4 }, 1)?;
        assert_eq!(index.racy().len(), 140);
        let mut names = Vec::new();
        for s in index.slots() {
            assert_eq!(index.slot(s.index()), Some(s));
            let path = index.path(s)?;
            assert_eq!(index.entry(s)?.path, path);
            names.extend_from_slice(path);
            names.push(0);
        }
        assert_eq!(names, repo.git(&["ls-files", "-z"]));
        assert_eq!(index.len(), 140);
        let mut cursor = index.cursor();
        for i in 0..140 {
            assert_eq!(cursor.advance()?.map(|e| e.path), Some(format!("prefix-{i:04}").as_bytes()));
        }
        assert_eq!(cursor.get(b"prefix-0128", 0)?.map(|e| e.mode), Some(0o100644));
        let list = ["ls-files", "--stage", "--debug", "-v"];
        let before = repo.git(&list);
        index.verify_checksum()?;
        let mut wrong = index.original_bytes().to_vec();
        *wrong.last_mut().ok_or("missing trailer")? ^= 1;
        fs::write(&file, &wrong)?;
        let read = Image::<H>::open(wrong, Timestamp::default(), false)?;
        assert_ne!(read.checksum(), index.checksum());
        assert_eq!(before, repo.git(&list));
        assert_eq!(read.entry(read.slot(0).ok_or("slot")?)?, index.entry(index.slot(0).ok_or("slot")?)?);
        assert!(read.verify_checksum().is_err());
        assert!(!repo.run(&["fsck"], &[]).status.success());
        fs::write(&file, index.original_bytes())?;
        let mut bytes = Vec::new();
        index.rewrite(false, &mut bytes)?;
        assert_eq!(bytes, fs::read(&file)?);
        fs::write(&file, bytes)?;
        assert_eq!(before, repo.git(&list));
        repo.git(&["fsck"]);
        repo.git(&["write-tree"]);
        let original = fs::read(&file)?;
        edits::<H>(&repo, &file)?;
        eprintln!(
            "{} v{version}: borrowed paths, lookup, byte roundtrip, 24 seeded update-index edits, H::File checksum, TREE, ls-files --stage --debug -v, fsck, write-tree matched",
            H::FORMAT.name()
        );
        fs::write(&file, original)?;
    }
    special::<H>(&repo)?;
    repo.git(&["sparse-checkout", "disable"]);
    large::<H>(&repo)?;
    conflicts::<H>(&repo)?;
    unresolve::<H>(&repo)?;
    eprintln!(
        "{}: matched stages 1/2/3, D/F, resolve-undo, unmerged write-tree failure; intent, assume-valid, skip-worktree, skipHash, split expansion, sparse, UNTR, FSMN and 10000 common-prefix v4 entries with IEOT/EOIE passed",
        H::FORMAT.name()
    );
    Ok(())
}
fn convert<H: HashKind>(
    repo: &Repo,
    index: &Index<H>,
    version: u32,
    threads: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = repo.0.join(".git/index");
    let original = fs::read(&path)?;
    assert!(index.splice(&[], &Default::default())?.with_version(5).is_err());
    let mut encoded = Vec::new();
    let plan = index.splice(&[], &Default::default())?.with_version(version)?;
    let offsets = plan.write_with_offsets(None, &mut encoded)?;
    assert_eq!(offsets.len(), index.len());
    repo.git(&[
        "-c",
        &format!("index.threads={threads}"),
        "update-index",
        &format!("--index-version={version}"),
        "--force-write-index",
    ]);
    let expected = fs::read(&path)?;
    assert!(expected == encoded, "index v{} -> {version}, {threads} threads", index.version());
    fs::write(path, original)?;
    Ok(())
}
fn large<H: HashKind>(repo: &Repo) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    repo.git(&["read-tree", "--empty"]);
    let id = fori_core::hash_object::<H>(fori_core::ObjectKind::Blob, b"data")?;
    let mut input = Vec::new();
    let prefix = "long-common-component/".repeat(12);
    for i in 0..10000 {
        writeln!(input, "100644 {}\t{prefix}{i:05}", id.hex().as_str())?;
    }
    repo.input(&["-c", "index.version=4", "update-index", "--index-info"], &input);
    repo.git(&["-c", "index.threads=2", "update-index", "--index-version=4", "--force-write-index"]);
    let index = roundtrip::<H>(repo, None)?;
    assert_eq!(index.len(), 10000);
    assert!(index.extension(b"IEOT").is_some());
    assert!(index.extension(b"EOIE").is_some());
    assert_eq!(index.version(), 4);
    let file = repo.0.join(".git/index");
    fs::write(&file, index.as_bytes())?;
    convert::<H>(repo, &index, 2, 2)?;
    let removed = format!("{prefix}00017");
    repo.git(&["-c", "index.threads=2", "update-index", "--force-remove", &removed]);
    let expected = repo.git(&["ls-files", "--stage", "-z"]);
    let reference = Index::<H>::parse(fs::read(&file)?)?;
    let edits = [fori_index::Edit::Remove(removed.as_bytes())];
    let plan = index.splice(&edits, &Default::default())?;
    let mut changed = Vec::new();
    let offsets = plan.write_with_offsets(None, &mut changed)?;
    let rebuilt = Index::<H>::parse(changed)?;
    rebuilt.verify_checksum()?;
    assert_eq!(rebuilt.extension(b"EOIE"), reference.extension(b"EOIE"));
    assert_eq!(rebuilt.extension(b"IEOT"), reference.extension(b"IEOT"));
    assert_eq!(offsets.len(), 9999);
    assert!(rebuilt.as_bytes() == reference.as_bytes());
    fs::write(&file, rebuilt.as_bytes())?;
    assert!(expected == repo.git(&["-c", "index.threads=2", "ls-files", "--stage", "-z"]));
    let mut c = index.cursor();
    for pos in [0, 63, 64, 9999] {
        assert!(c.get(format!("{prefix}{pos:05}").as_bytes(), 0)?.is_some());
    }
    Ok(())
}
fn conflicts<H: HashKind>(repo: &Repo) -> Result<(), Box<dyn std::error::Error>> {
    use fori_index::{Edit, Entry};
    repo.git(&["read-tree", "--empty"]);
    let id = fori_core::hash_object::<H>(fori_core::ObjectKind::Blob, b"data")?;
    let line = |name: &str, stage: u8| format!("100644 {} {stage}\t{name}\n", id.hex().as_str());
    repo.input(&["update-index", "--index-info"], line("a", 2).as_bytes());
    let file = repo.0.join(".git/index");
    let base = Index::<H>::parse(fs::read(&file)?)?;
    let put = |path: &'static [u8], stage| {
        Edit::Put(Entry { path, stage, id, mode: 0o100644, flags: Default::default(), stat: Default::default() })
    };
    let mut out = Vec::new();
    assert!(
        Index::<H>::empty()
            .splice(&[put(b"a", 0), put(b"a/b", 0)], &Default::default())
            .and_then(|p| p.write(None, &mut out))
            .is_err()
    );
    assert!(out.is_empty());
    base.splice(&[put(b"a/b", 3), put(b"conflict", 1), put(b"conflict", 2), put(b"conflict", 3)], &Default::default())?
        .write(None, &mut out)?;
    repo.input(
        &["update-index", "--index-info"],
        [line("a/b", 3), line("conflict", 1), line("conflict", 2), line("conflict", 3)].concat().as_bytes(),
    );
    let actual = Index::<H>::parse(fs::read(&file)?)?;
    let mut copy = Vec::new();
    actual.rewrite(false, &mut copy)?;
    assert_eq!(copy, actual.as_bytes());
    let list = ["ls-files", "--stage", "--debug", "-v"];
    let expected = repo.git(&list);
    let status = repo.run(&["write-tree"], &[]).status;
    assert!(!status.success());
    fs::write(&file, copy)?;
    assert_eq!(expected, repo.git(&list));
    repo.git(&["fsck"]);
    assert_eq!(repo.run(&["write-tree"], &[]).status, status);
    fs::write(&file, out)?;
    assert_eq!(expected, repo.git(&list));
    repo.git(&["fsck"]);
    let mut cursor = actual.cursor();
    assert_eq!(cursor.directory(b"a")?, 1..2);
    let mut replace = put(b"conflict", 2);
    if let Edit::Put(ref mut e) = replace {
        e.mode = 0o100755;
    }
    let mut partial = Vec::new();
    actual.splice(&[replace], &Default::default())?.write(None, &mut partial)?;
    repo.input(&["update-index", "--index-info"], format!("100755 {} 2\tconflict\n", id.hex().as_str()).as_bytes());
    let expected = repo.git(&list);
    fs::write(&file, &partial)?;
    assert_eq!(repo.git(&list), expected);
    let actual = Index::<H>::parse(partial)?;
    repo.git(&["update-index", "--add", "--cacheinfo", &format!("100644,{},conflict", id.hex().as_str())]);
    let expected = repo.git(&["ls-files", "--resolve-undo"]);
    assert!(!expected.is_empty());
    let mut resolved = Vec::new();
    actual.splice(&[put(b"conflict", 0)], &Default::default())?.write(None, &mut resolved)?;
    fs::write(&file, &resolved)?;
    assert_eq!(expected, repo.git(&["ls-files", "--resolve-undo"]));
    let with_undo = Index::<H>::parse(resolved)?;
    let mut rows = with_undo.resolve_undo();
    let reuc = rows.next().ok_or("missing conflict")??;
    assert_eq!(reuc.path, b"conflict");
    assert_eq!(reuc.stages, [Some((0o100644, id)), Some((0o100755, id)), Some((0o100644, id))]);
    assert!(rows.next().is_none());
    let mut cleared = Vec::new();
    with_undo.splice(&[], &Default::default())?.discard_undo().write(None, &mut cleared)?;
    assert!(Index::<H>::parse(cleared)?.extension(b"REUC").is_none());
    let mut emptied = Vec::new();
    let removals = [Edit::Remove(b"a"), Edit::Remove(b"a/b"), Edit::Remove(b"conflict")];
    with_undo.splice(&removals, &Default::default())?.discard_undo().write(None, &mut emptied)?;
    repo.git(&["read-tree", "--empty"]);
    let list = ["ls-files", "--stage", "--resolve-undo", "-z"];
    let expected = repo.git(&list);
    assert!(expected.is_empty());
    fs::write(&file, emptied)?;
    assert_eq!(repo.git(&list), expected);
    Ok(())
}
fn unresolve<H: HashKind>(repo: &Repo) -> Result<(), Box<dyn std::error::Error>> {
    use fori_index::{Edit, Entry};
    use std::io::Write;
    repo.git(&["read-tree", "--empty"]);
    let file = repo.0.join(".git/index");
    let mut input = Vec::new();
    let ids =
        [repo.input(&["hash-object", "-w", "--stdin"], b"x"), repo.input(&["hash-object", "-w", "--stdin"], b"y")];
    for path in ["a", "b", "c"] {
        for (stage, id) in (1..=2).zip(&ids) {
            writeln!(input, "100644 {} {stage}\t{path}", std::str::from_utf8(id)?.trim())?;
        }
    }
    repo.input(&["update-index", "--index-info"], &input);
    for path in ["a", "b", "c"] {
        repo.git(&["update-index", "--add", "--cacheinfo", "100644", std::str::from_utf8(&ids[0])?.trim(), path]);
    }
    // Consume a middle record, then both ends, including the empty REUC header.
    for (path, remaining) in [("b", 2), ("a", 1), ("c", 0)] {
        let before = Index::<H>::parse(fs::read(&file)?)?;
        let mut edits = Vec::new();
        for saved in before.resolve_undo() {
            let saved = saved?;
            if saved.path == path.as_bytes() {
                for (stage, pair) in (1..=3).zip(saved.stages) {
                    if let Some((mode, id)) = pair {
                        edits.push(Edit::Put(Entry {
                            path: saved.path,
                            stage,
                            id,
                            mode,
                            flags: Default::default(),
                            stat: Default::default(),
                        }));
                    }
                }
            }
        }
        assert_eq!(edits.len(), 2);
        repo.git(&["update-index", "--unresolve", path]);
        let expected = fs::read(&file)?;
        let mut encoded = Vec::new();
        before.splice(&edits, &Default::default())?.consume_undo().write(None, &mut encoded)?;
        assert_eq!(encoded, expected);
        fs::write(&file, encoded)?;
        assert_eq!(repo.git(&["ls-files", "--resolve-undo", "-z"]).iter().filter(|&&b| b == 0).count(), 2 * remaining);
    }
    Ok(())
}
fn roundtrip<H: HashKind>(repo: &Repo, tag: Option<&[u8; 4]>) -> Result<Index<H>, Box<dyn std::error::Error>> {
    let path = repo.0.join(".git/index");
    let index = Index::<H>::parse(fs::read(&path)?)?;
    if let Some(t) = tag {
        assert!(index.extension(t).is_some(), "{t:?}");
    }
    let list = ["ls-files", "--stage", "--debug", "-v"];
    let before = repo.git(&list);
    let mut out = Vec::new();
    index.rewrite(index.checksum().is_null(), &mut out)?;
    assert_eq!(out, index.as_bytes());
    let tree = repo.git(&["write-tree"]);
    fs::write(&path, out)?;
    assert_eq!(before, repo.git(&list));
    repo.git(&["fsck"]);
    assert_eq!(tree, repo.git(&["write-tree"]));
    Ok(index)
}
fn untracked<H: HashKind>(repo: &Repo) -> Result<(), Box<dyn std::error::Error>> {
    use fori_index::{Edit, UntrackedBuilder};
    let file = repo.0.join(".git/index");
    let original = fs::read(&file)?;
    for dir in ["cache/one", "cache/two"] {
        fs::create_dir_all(repo.0.join(dir))?;
        fs::write(repo.0.join(dir).join("tracked"), b"x")?;
        fs::write(repo.0.join(dir).join(".gitignore"), b"ignored\n")?;
        fs::write(repo.0.join(dir).join("other"), b"x")?;
    }
    repo.git(&["add", "cache/one/tracked", "cache/two/tracked"]);
    repo.git(&["update-index", "--force-untracked-cache"]);
    repo.git(&["-c", "core.untrackedCache=true", "status", "--porcelain"]);
    let base = Index::<H>::parse(fs::read(&file)?)?;
    let cache = base.untracked()?.ok_or("missing cache")?;
    let parent = cache.child(0, b"cache").ok_or("missing cache parent")?;
    let sibling = cache.child(parent, b"two").ok_or("missing sibling")?;
    assert_eq!(cache.children(parent).count(), 2);
    let other = cache.directories.get(sibling).ok_or("missing sibling record")?;
    assert!(other.stat.is_some() && other.ignore.is_some() && other.names().any(|s| s == b"other"));
    let mut unsafe_names = UntrackedBuilder::new(cache.header)?;
    let root = *cache.directories.first().ok_or("missing cache root")?;
    for name in [b"../escape\0".as_slice(), b"/absolute\0", b"..\0", b".\0", b"no-terminator"] {
        assert!(
            unsafe_names
                .push(fori_index::UntrackedDir { stat: Some(Default::default()), untracked: name, ..root })
                .is_err()
        );
    }
    let mut builder = UntrackedBuilder::new(cache.header)?;
    for dir in &cache.directories {
        builder.push(*dir)?;
    }
    let payload = builder.finish()?;
    assert_eq!(base.extension(b"UNTR"), Some(payload.as_slice()));
    let mut cleared = Vec::new();
    base.splice(&[], &Default::default())?.with_untracked(None)?.write(None, &mut cleared)?;
    let plain = Index::<H>::parse(cleared)?;
    assert!(plain.untracked()?.is_none());
    let mut installed = Vec::new();
    plain.splice(&[], &Default::default())?.with_untracked(Some(&payload))?.write(None, &mut installed)?;
    assert_eq!(Index::<H>::parse(installed)?.extension(b"UNTR"), Some(payload.as_slice()));
    for n in 0..payload.len() {
        assert!(base.splice(&[], &Default::default())?.with_untracked(payload.get(..n)).is_err());
    }
    for path in ["cache/one/other", "cache/one/tracked"] {
        fs::write(repo.0.join(path), b"updated")?;
        repo.git(&["add", path]);
        let reference = Index::<H>::parse(fs::read(&file)?)?;
        let staged = reference.cursor().get(path.as_bytes(), 0)?.ok_or("missing staged path")?;
        let mut out = Vec::new();
        base.splice(&[Edit::Put(staged)], &Default::default())?.write(None, &mut out)?;
        let result = Index::<H>::parse(out)?;
        assert_eq!(result.extension(b"UNTR"), reference.extension(b"UNTR"), "{path}");
        assert_eq!(result.untracked()?.ok_or("no cache")?.directories.get(sibling), Some(other));
        fs::write(&file, base.as_bytes())?;
    }
    repo.git(&["update-index", "--force-remove", "cache/one/tracked"]);
    let reference = Index::<H>::parse(fs::read(&file)?)?;
    let expected = repo.git(&["status", "--porcelain"]);
    let mut out = Vec::new();
    base.splice(&[Edit::Remove(b"cache/one/tracked")], &Default::default())?.write(None, &mut out)?;
    let result = Index::<H>::parse(out)?;
    assert_eq!(result.extension(b"UNTR"), reference.extension(b"UNTR"));
    let after = result.untracked()?.ok_or("untracked cache discarded")?;
    assert_eq!(after.directories.get(sibling), Some(other));
    assert!(after.directories.get(parent).is_some_and(|d| d.stat.is_none()));
    fs::write(&file, result.as_bytes())?;
    assert_eq!(repo.git(&["status", "--porcelain"]), expected);
    fs::remove_dir_all(repo.0.join("cache"))?;
    fs::write(&file, original)?;
    Ok(())
}
fn special<H: HashKind>(repo: &Repo) -> Result<(), Box<dyn std::error::Error>> {
    repo.git(&["update-index", "--assume-unchanged", "prefix-0002"]);
    fs::write(repo.0.join("intent"), b"later")?;
    repo.git(&["add", "-N", "intent"]);
    let index = roundtrip::<H>(repo, None)?;
    assert!(index.cursor().get(b"intent", 0)?.is_some_and(|e| e.flags.intent_to_add));
    assert!(index.cursor().get(b"prefix-0002", 0)?.is_some_and(|e| e.flags.assume_valid));
    repo.git(&["update-index", "--force-remove", "intent"]);
    repo.git(&["update-index", "--split-index"]);
    repo.git(&["update-index", "--force-remove", "prefix-0012"]);
    repo.git(&["update-index", "--chmod=+x", "prefix-0033"]);
    fs::write(repo.0.join("extra"), b"added")?;
    repo.git(&["add", "extra"]);
    let split = roundtrip::<H>(repo, Some(b"link"))?;
    let base_id = split.shared_id()?.ok_or("missing base")?;
    let base = Index::<H>::parse(fs::read(repo.0.join(format!(".git/sharedindex.{}", base_id.hex().as_str())))?)?;
    let expanded = split.expand_split(&base)?;
    assert!(Image::<H>::open(split.as_bytes().to_vec(), Timestamp::default(), false).is_err());
    let image = Image::<H>::open_with(split.as_bytes().to_vec(), Timestamp::default(), false, |id| {
        assert_eq!(id, base_id);
        Ok(base.as_bytes().to_vec())
    })?;
    let for_diff = Image::<H>::open_for_diff_with(split.as_bytes().to_vec(), |id| {
        assert_eq!(id, base_id);
        Ok(base.as_bytes().to_vec())
    })?;
    assert_eq!(for_diff.as_bytes(), expanded.as_bytes());
    assert_eq!(for_diff.shared_base().map(Index::checksum), Some(base_id));
    assert_eq!(image.original_bytes(), split.as_bytes());
    assert_eq!(image.as_bytes(), expanded.as_bytes());
    assert_eq!(image.slots().len(), expanded.len());
    let listing = ["ls-files", "--stage", "-v"];
    let before = repo.git(&listing);
    for percent in [100, 20, 0] {
        let write = expanded.split_write(Some(&base), percent)?;
        assert_eq!(write.base.is_some(), percent == 0);
        if let Some(shared) = &write.base {
            shared.verify_checksum()?;
            fs::write(repo.0.join(format!(".git/sharedindex.{}", shared.checksum())), shared.as_bytes())?;
        }
        let delta = Index::<H>::parse(write.delta)?;
        delta.verify_checksum()?;
        let logical = delta.expand_split(write.base.as_ref().unwrap_or(&base))?;
        assert_eq!(logical.as_bytes(), expanded.as_bytes());
        fs::write(repo.0.join(".git/index"), delta.as_bytes())?;
        assert_eq!(repo.git(&listing), before);
    }
    repo.git(&["update-index", "--no-split-index"]);
    let list = ["ls-files", "--stage", "--debug", "-v"];
    let expected = repo.git(&list);
    fs::write(repo.0.join(".git/index"), expanded.as_bytes())?;
    assert_eq!(repo.git(&list), expected);
    fs::write(repo.0.join(".git/index"), split.as_bytes())?;
    repo.git(&["update-index", "--no-split-index"]);
    untracked::<H>(repo)?;
    repo.git(&["update-index", "--force-untracked-cache"]);
    repo.git(&["status", "--porcelain"]);
    let untracked = roundtrip::<H>(repo, Some(b"UNTR"))?;
    let mut invalidated = Vec::new();
    untracked.splice(&[fori_index::Edit::Remove(b"extra")], &Default::default())?.write(None, &mut invalidated)?;
    fs::write(repo.0.join(".git/index"), invalidated)?;
    let status = repo.git(&["status", "--porcelain"]);
    assert!(String::from_utf8_lossy(&status).contains("?? extra"));
    roundtrip::<H>(repo, Some(b"UNTR"))?;
    repo.git(&["update-index", "--no-untracked-cache"]);
    repo.git(&["config", "core.fsmonitor", ".git/monitor"]);
    fs::write(repo.0.join(".git/monitor"), b"#!/bin/sh\nprintf 'token\\000prefix-0004\\000'\n")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(repo.0.join(".git/monitor"), fs::Permissions::from_mode(0o755))?;
    }
    repo.git(&["update-index", "--fsmonitor"]);
    repo.git(&["status", "--porcelain"]);
    let index = roundtrip::<H>(repo, Some(b"FSMN"))?;
    let image = Image::<H>::open(index.as_bytes().to_vec(), Timestamp::default(), false)?;
    let view = image.monitor().ok_or("missing monitor")?;
    assert_eq!(view.version(), 2);
    assert_eq!(view.token(), b"token");
    let other = Image::<H>::open(index.as_bytes().to_vec(), Timestamp::default(), false)?;
    assert!(!view.valid(other.slot(0).ok_or("missing monitor slot")?));
    for s in image.slots() {
        assert_eq!(view.valid(s), image.entry(s)?.flags.fsmonitor_valid);
    }
    // A new answer, no ordinary edits. Existing dirty slots remain dirty
    // unless separately checked; the names span several bitmap words.
    let mut update = image.monitor_update(Some(b"second"))?;
    assert!(update.checked(other.slot(0).ok_or("missing slot")?).is_err());
    assert!(other.splice(&[], &Default::default())?.with_monitor(&update).is_err());
    for slot in image.slots() {
        if view.valid(slot) && !matches!(image.path(slot)?, b"prefix-0063" | b"prefix-0129") {
            update.checked(slot)?;
        }
    }
    let mut observed = Vec::new();
    image.splice(&[], &Default::default())?.with_monitor(&update)?.write(None, &mut observed)?;
    fs::write(repo.0.join(".git/monitor"), b"#!/bin/sh\nprintf 'second\\000prefix-0063\\000prefix-0129\\000'\n")?;
    repo.git(&["update-index", "--force-write-index"]);
    let git = Index::<H>::parse(fs::read(repo.0.join(".git/index"))?)?;
    let ours = Image::<H>::open(observed, Timestamp::default(), false)?;
    assert_eq!(ours.extension(b"FSMN"), git.extension(b"FSMN"));
    let mut disabled = Vec::new();
    ours.splice(&[], &Default::default())?.with_monitor(&ours.monitor_update(None)?)?.write(None, &mut disabled)?;
    assert!(Index::<H>::parse(disabled)?.extension(b"FSMN").is_none());
    let mut out = Vec::new();
    let mut cursor = index.cursor();
    let mut dirty = cursor.get(b"prefix-0005", 0)?.ok_or("missing tracked file")?;
    dirty.flags.fsmonitor_valid = false;
    index
        .splice(&[fori_index::Edit::Remove(b"prefix-0000"), fori_index::Edit::Put(dirty)], &Default::default())?
        .write(None, &mut out)?;
    let next = Index::<H>::parse(out)?;
    assert_eq!(
        next.cursor().get(b"prefix-0004", 0)?.map(|e| e.flags),
        index.cursor().get(b"prefix-0004", 0)?.map(|e| e.flags)
    );
    assert!(next.cursor().get(b"prefix-0005", 0)?.is_some_and(|e| !e.flags.fsmonitor_valid));
    assert!(next.cursor().get(b"prefix-0006", 0)?.is_some_and(|e| e.flags.fsmonitor_valid));
    let file = repo.0.join(".git/index");
    fs::write(&file, index.as_bytes())?;
    fs::write(repo.0.join(".git/monitor"), b"#!/bin/sh\nprintf 'token\\000'\n")?;
    repo.git(&[
        "update-index",
        "--force-remove",
        "prefix-0000",
        "--cacheinfo",
        &format!("100644,{},prefix-0005", dirty.id.hex().as_str()),
    ]);
    let reference = Index::<H>::parse(fs::read(&file)?)?;
    assert_eq!(next.extension(b"FSMN"), reference.extension(b"FSMN"));
    let listed = repo.git(&["ls-files", "-f"]);
    fs::write(&file, next.as_bytes())?;
    assert_eq!(repo.git(&["ls-files", "-f"]), listed);
    repo.git(&["config", "--unset", "core.fsmonitor"]);
    repo.git(&["update-index", "--no-fsmonitor"]);
    repo.git(&["config", "index.skipHash", "true"]);
    repo.git(&["update-index", "--force-write-index"]);
    assert!(roundtrip::<H>(repo, None)?.checksum().is_null());
    repo.git(&["config", "index.skipHash", "false"]);
    for dir in ["kept", "excluded"] {
        fs::create_dir(repo.0.join(dir))?;
        fs::write(repo.0.join(dir).join("file"), b"data")?;
    }
    repo.git(&["add", "kept", "excluded"]);
    repo.git(&["-c", "user.name=Tester", "-c", "user.email=test@example.org", "commit", "-qm", "initial"]);
    repo.git(&["sparse-checkout", "set", "--sparse-index", "--cone", "kept"]);
    let sparse = roundtrip::<H>(repo, Some(b"sdir"))?;
    let original = sparse.cursor().get(b"kept/file", 0)?.ok_or("missing included file")?;
    for name in [b"excluded".as_slice(), b"excluded/new", b"kept/file/new", b"kept"] {
        assert!(sparse.check_sparse_addition(name).is_err());
        let put = fori_index::Edit::Put(fori_index::Entry { path: name, ..original });
        assert!(sparse.splice(&[put], &Default::default()).is_err());
    }
    let put = fori_index::Edit::Put(fori_index::Entry { path: b"kept/new", ..original });
    let mut added = Vec::new();
    sparse.splice(&[put], &Default::default())?.write(None, &mut added)?;
    fs::write(&file, added)?;
    let physical = repo.git(&["ls-files", "--sparse"]);
    let mut paths = physical.split(|&b| b == b'\n');
    assert!(paths.any(|p| p == b"excluded/"));
    assert!(paths.any(|p| p == b"kept/new"));
    Ok(())
}
fn edits<H: HashKind>(repo: &Repo, file: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    use fori_index::{Edit, Entry};
    let mut candidate = fs::read(file)?;
    let mut seed = 13u32;
    let id = fori_core::hash_object::<H>(fori_core::ObjectKind::Blob, b"data")?;
    let mut random = seed;
    let names: Vec<_> = (0..16)
        .map(|_| {
            random = random.wrapping_mul(1103515245).wrapping_add(12345);
            format!("random-{}{}", (random >> 16) % 5, if random & 1 == 0 { "/sub" } else { "" })
        })
        .collect();
    for name in [
        "prefix-0003/sub",
        "prefix-0003",
        "prefix-0020",
        "prefix-0000",
        "prefix-0200",
        "new/sub",
        "new/another",
        "prefix-0030",
    ]
    .into_iter()
    .chain(names.iter().map(String::as_str))
    {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let index = Index::<H>::parse(candidate)?;
        candidate = Vec::new();
        let edit = if seed % 4 == 1 {
            repo.git(&["update-index", "--force-remove", "--", name]);
            Edit::Remove(name.as_bytes())
        } else {
            let mode = if seed & 0x100 == 0 { 0o100644 } else { 0o100755 };
            repo.git(&[
                "update-index",
                "--add",
                "--replace",
                "--cacheinfo",
                &format!("{mode:o},{},{name}", id.hex().as_str()),
            ]);
            Edit::Put(Entry {
                path: name.as_bytes(),
                stage: 0,
                id,
                mode,
                flags: Default::default(),
                stat: Default::default(),
            })
        };
        index.splice(&[edit], &Default::default())?.write(None, &mut candidate)?;
        let upstream = Index::<H>::parse(fs::read(file)?)?;
        let result = Index::<H>::parse(candidate.clone())?;
        assert_eq!(result.extension(b"TREE"), upstream.extension(b"TREE"), "{name}");
        assert_eq!(result.len(), upstream.len());
        use fori_core::FileDigest;
        let mut checksum = H::File::default();
        let (body, trailer) =
            candidate.split_at_checked(candidate.len().checked_sub(H::LEN).ok_or("checksum")?).ok_or("body")?;
        checksum.update(body);
        assert_eq!(checksum.finish().as_bytes(), trailer);
        let (mut left, mut right) = (result.cursor(), upstream.cursor());
        while let Some(entry) = left.advance()? {
            assert_eq!(Some(entry), right.advance()?, "{name}");
        }
    }
    let list = ["ls-files", "--stage", "--debug", "-v"];
    let expected = repo.git(&list);
    let tree = repo.git(&["write-tree"]);
    fs::write(file, candidate)?;
    assert_eq!(repo.git(&list), expected);
    assert_eq!(repo.git(&["write-tree"]), tree);
    repo.git(&["fsck"]);
    Ok(())
}
#[test]
fn versions() -> Result<(), Box<dyn std::error::Error>> {
    check::<Sha1>()?;
    check::<Sha256>()
}
