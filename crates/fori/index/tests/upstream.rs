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
    eprintln!(
        "{}: matched stages 1/2/3, D/F, resolve-undo, unmerged write-tree failure; intent, assume-valid, skip-worktree, skipHash, split expansion, sparse, UNTR, FSMN and 10000 common-prefix v4 entries with IEOT/EOIE passed",
        H::FORMAT.name()
    );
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
    assert!(Index::<H>::empty().write(&[put(b"a", 0), put(b"a/b", 0)], &Default::default(), &mut out).is_err());
    assert!(out.is_empty());
    base.write(
        &[put(b"a/b", 3), put(b"conflict", 1), put(b"conflict", 2), put(b"conflict", 3)],
        &Default::default(),
        &mut out,
    )?;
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
    actual.write(&[replace], &Default::default(), &mut partial)?;
    repo.input(&["update-index", "--index-info"], format!("100755 {} 2\tconflict\n", id.hex().as_str()).as_bytes());
    let expected = repo.git(&list);
    fs::write(&file, &partial)?;
    assert_eq!(repo.git(&list), expected);
    let actual = Index::<H>::parse(partial)?;
    repo.git(&["update-index", "--add", "--cacheinfo", &format!("100644,{},conflict", id.hex().as_str())]);
    let expected = repo.git(&["ls-files", "--resolve-undo"]);
    assert!(!expected.is_empty());
    let mut resolved = Vec::new();
    actual.write(&[put(b"conflict", 0)], &Default::default(), &mut resolved)?;
    fs::write(&file, resolved)?;
    assert_eq!(expected, repo.git(&["ls-files", "--resolve-undo"]));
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
    index.write(
        &[],
        &fori_index::WriteOptions { skip_hash: index.checksum().is_null(), ..Default::default() },
        &mut out,
    )?;
    assert_eq!(out, index.as_bytes());
    let tree = repo.git(&["write-tree"]);
    fs::write(&path, out)?;
    assert_eq!(before, repo.git(&list));
    repo.git(&["fsck"]);
    assert_eq!(tree, repo.git(&["write-tree"]));
    Ok(index)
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
    assert_eq!(image.original_bytes(), split.as_bytes());
    assert_eq!(image.as_bytes(), expanded.as_bytes());
    assert_eq!(image.slots().len(), expanded.len());
    repo.git(&["update-index", "--no-split-index"]);
    let list = ["ls-files", "--stage", "--debug", "-v"];
    let expected = repo.git(&list);
    fs::write(repo.0.join(".git/index"), expanded.as_bytes())?;
    assert_eq!(repo.git(&list), expected);
    fs::write(repo.0.join(".git/index"), split.as_bytes())?;
    repo.git(&["update-index", "--no-split-index"]);
    repo.git(&["update-index", "--force-untracked-cache"]);
    repo.git(&["status", "--porcelain"]);
    let untracked = roundtrip::<H>(repo, Some(b"UNTR"))?;
    let mut invalidated = Vec::new();
    untracked.write(&[fori_index::Edit::Remove(b"extra")], &Default::default(), &mut invalidated)?;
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
    for s in image.slots() {
        assert_eq!(view.valid(s), image.entry(s)?.flags.fsmonitor_valid);
    }
    let mut out = Vec::new();
    let mut cursor = index.cursor();
    let mut dirty = cursor.get(b"prefix-0005", 0)?.ok_or("missing tracked file")?;
    dirty.flags.fsmonitor_valid = false;
    index.write(
        &[fori_index::Edit::Remove(b"prefix-0000"), fori_index::Edit::Put(dirty)],
        &Default::default(),
        &mut out,
    )?;
    let next = Index::<H>::parse(out)?;
    assert_eq!(
        next.cursor().get(b"prefix-0004", 0)?.map(|e| e.flags),
        index.cursor().get(b"prefix-0004", 0)?.map(|e| e.flags)
    );
    assert!(next.cursor().get(b"prefix-0005", 0)?.is_some_and(|e| !e.flags.fsmonitor_valid));
    assert!(next.cursor().get(b"prefix-0006", 0)?.is_some_and(|e| e.flags.fsmonitor_valid));
    fs::write(repo.0.join(".git/index"), next.as_bytes())?;
    repo.git(&["ls-files", "-f"]);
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
    roundtrip::<H>(repo, Some(b"sdir"))?;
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
        index.write(&[edit], &Default::default(), &mut candidate)?;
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
