#![forbid(unsafe_code)]
use fori_core::{HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_diff::{Intent, trees_for_splice};
use fori_diff::{PublishTrees, Raw, ReadTrees, TreeIter, append_entry, tree_to_tree, trees_from_index};
use fori_index::{Image, Index, WriteOptions};
use std::{cell::Cell, fs, path::PathBuf, process::Command};
struct Repo {
    path: PathBuf,
    writes: Cell<usize>,
    reads: Cell<usize>,
    largest_batch: Cell<usize>,
}
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
impl Repo {
    fn git(&self, args: &[&str]) -> Vec<u8> {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        let output = Command::new(git)
            .current_dir(&self.path)
            .env("HOME", &self.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()
            .expect("set FORI_GIT to upstream git");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    }
}
impl<H: HashKind> ReadTrees<H> for Repo {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.reads.set(self.reads.get() + 1);
        let bytes = self.git(&["cat-file", "tree", id.hex().as_str()]);
        for e in TreeIter::<H>::new(&bytes) {
            append_entry(out, e?)?;
        }
        assert_eq!(*out, bytes);
        Ok(())
    }
}
impl<H: HashKind> PublishTrees<H> for Repo {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        self.largest_batch.set(self.largest_batch.get().max(ids.len()));
        for id in ids {
            let hex = id.hex();
            let (dir, name) = hex.as_str().split_at(2);
            if !self.path.join(".git/objects").join(dir).join(name).is_file() {
                return Err(id.missing());
            }
        }
        Ok(())
    }
    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        self.writes.set(self.writes.get() + 1);
        hash_object(ObjectKind::Tree, data)
    }
}
fn image<H: HashKind>(bytes: Vec<u8>) -> Result<Image<H>> {
    Image::open(bytes, Default::default(), false)
}
fn installed<H: HashKind>(index: &Index<H>, payload: &[u8], skip_hash: bool) -> Result<Vec<u8>> {
    let plan = index.splice(&[], &WriteOptions { skip_hash, ..Default::default() })?;
    let mut bytes = Vec::new();
    plan.write(Some(payload), &mut bytes)?;
    Ok(bytes)
}
fn compare<H: HashKind>() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let path = std::env::temp_dir().join(format!("fori-diff-{}-{}", std::process::id(), H::FORMAT.name()));
    fs::create_dir(&path)?;
    let repo = Repo { path, writes: Cell::new(0), reads: Cell::new(0), largest_batch: Cell::new(0) };
    repo.git(&["init", "-q", &format!("--object-format={}", H::FORMAT.name())]);
    let p = &repo.path;
    fs::create_dir(p.join("unchanged"))?;
    fs::write(p.join("unchanged/sub"), b"same")?;
    fs::write(p.join("a"), b"before")?;
    fs::write(p.join("a.txt"), b"before")?;
    repo.git(&["add", "."]);
    let initial = Index::<H>::parse(fs::read(p.join(".git/index"))?)?;
    let (root, payload) = trees_for_splice(&repo, &initial.splice(&[], &Default::default())?)?;
    assert!(repo.largest_batch.get() >= 2);
    let old = Id::<H>::parse(repo.git(&["write-tree"]).trim_ascii())?;
    assert_eq!(root, old);
    let bytes = installed(&initial, &payload, false)?;
    assert_eq!(bytes, fs::read(p.join(".git/index"))?);
    fs::write(p.join(".git/index"), bytes)?;
    assert_eq!(Id::<H>::parse(repo.git(&["write-tree"]).trim_ascii())?, old);
    repo.writes.set(0);
    fs::remove_file(p.join("a"))?;
    fs::create_dir(p.join("a"))?;
    fs::write(p.join("a/é\t\n"), b"after")?;
    fs::write(p.join("a.txt"), b"after")?;
    repo.git(&["add", "-A", "--", "a", "a.txt"]);
    let index = image::<H>(fs::read(p.join(".git/index"))?)?;
    let new = Id::<H>::parse(repo.git(&["write-tree"]).trim_ascii())?;
    let mut staged = Vec::new();
    fori_diff::staged(&repo, Some(old), &index, Intent::Hide, |change| {
        Raw { nul: true, quote_path: true }.append(&mut staged, change)
    })?;
    assert_eq!(staged, repo.git(&["diff-index", "--cached", "--raw", "-z", old.hex().as_str()]));
    assert_eq!(repo.reads.get(), 1, "only the HEAD root, not the cached sibling");
    let (built, payload) = trees_for_splice(&repo, &index.splice(&[], &Default::default())?)?;
    assert_eq!(built, new);
    assert_eq!(repo.writes.get(), 2);
    let cached = image::<H>(fs::read(p.join(".git/index"))?)?;
    assert_eq!(cached.extension(b"TREE"), Some(payload.as_slice()));
    let bytes = installed(&index, &payload, false)?;
    assert_eq!(bytes, cached.as_bytes());
    assert_eq!(installed(&cached, &payload, false)?, bytes);
    assert!(Index::<H>::parse(installed(&cached, &payload, true)?)?.checksum().is_null());
    assert_eq!(trees_from_index(&repo, &cached)?, new);
    assert_eq!(repo.writes.get(), 2);
    repo.reads.set(0);
    let mut unchanged = Vec::new();
    let raw = Raw { nul: true, quote_path: true };
    tree_to_tree(&repo, Some(new), Some(new), |e| raw.append(&mut unchanged, e))?;
    fori_diff::staged(&repo, Some(new), &cached, Intent::Show, |e| raw.append(&mut unchanged, e))?;
    assert!(unchanged.is_empty());
    assert_eq!(repo.reads.get(), 0);
    assert_eq!(repo.writes.get(), 2);
    eprintln!("{}: equal trees and valid TREE comparison: zero reads, zero writes, zero changes", H::FORMAT.name());
    for (a, b) in [(old, new), (new, old)] {
        for (nul, quote_path) in [(true, true), (false, true), (false, false)] {
            let mut out = Vec::new();
            let raw = Raw { nul, quote_path };
            tree_to_tree(&repo, Some(a), Some(b), |change| raw.append(&mut out, change))?;
            let expected = repo.git(&[
                "-c",
                &format!("core.quotePath={quote_path}"),
                "diff-tree",
                "-r",
                "--raw",
                if nul { "-z" } else { "--no-abbrev" },
                a.hex().as_str(),
                b.hex().as_str(),
            ]);
            assert_eq!(String::from_utf8_lossy(&out), String::from_utf8_lossy(&expected));
            assert_eq!(out, expected);
        }
    }
    splice_and_sparse(&repo, old, new)?;
    random_trees(&repo, new)?;
    let writes_before = repo.writes.get();
    let hex = new.hex();
    let (dir, name) = hex.as_str().split_at(2);
    fs::remove_file(p.join(".git/objects").join(dir).join(name))?;
    assert_eq!(trees_from_index(&repo, &cached)?, new);
    assert_eq!(repo.writes.get(), writes_before + 1);
    let id = hash_object::<H>(ObjectKind::Blob, b"after")?;
    let put = |path: &'static [u8], stage| {
        fori_index::Edit::Put(fori_index::Entry {
            path,
            stage,
            id,
            mode: 0o100644,
            flags: Default::default(),
            stat: Default::default(),
        })
    };
    let mut bytes = Vec::new();
    let mut missing = put(b"missing", 0);
    if let fori_index::Edit::Put(ref mut e) = missing {
        e.id = hash_object(ObjectKind::Blob, b"not stored")?;
    }
    Index::<H>::empty().splice(&[missing], &Default::default())?.write(None, &mut bytes)?;
    assert!(trees_from_index(&repo, &Index::<H>::parse(bytes)?).is_err());
    let mut bytes = Vec::new();
    cached
        .splice(&[put(b"a.txt", 1), put(b"a.txt", 2), put(b"a.txt", 3), put(b"z", 2)], &Default::default())?
        .write(None, &mut bytes)?;
    fs::write(p.join(".git/index"), &bytes)?;
    let conflict = image::<H>(bytes)?;
    let mut actual = Vec::new();
    fori_diff::staged(&repo, Some(old), &conflict, Intent::Hide, |change| {
        Raw { nul: true, quote_path: true }.append(&mut actual, change)
    })?;
    let expected = repo.git(&["diff-index", "--cached", "--raw", "-z", old.hex().as_str()]);
    assert_eq!(actual, expected);
    eprintln!(
        "{}: 6 seeded tree pairs with D/F and intent, diff-index --cached --raw -z, diff-tree -r --raw -z, quotePath on/off, unmerged U, byte-identical TREE install and refresh, missing-object checks passed",
        H::FORMAT.name()
    );
    Ok(())
}
fn splice_and_sparse<H: HashKind>(
    repo: &Repo,
    old: Id<H>,
    new: Id<H>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let path = repo.path.join(".git/index");
    repo.git(&[
        "-c",
        "maintenance.auto=false",
        "-c",
        "gc.auto=0",
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.org",
        "commit",
        "-qm",
        "before sparse",
    ]);
    repo.git(&["sparse-checkout", "set", "--sparse-index", "--cone", "unchanged"]);
    let raw = Raw { nul: true, quote_path: true };
    for version in [3, 4] {
        repo.git(&["update-index", &format!("--index-version={version}")]);
        let before = image::<H>(fs::read(&path)?)?;
        assert!(before.extension(b"sdir").is_some());
        assert!(before.cursor().get(b"a/", 0)?.is_some_and(|e| e.flags.skip_worktree));
        let mut bytes = Vec::new();
        fori_diff::staged(repo, Some(old), &before, Intent::Hide, |c| raw.append(&mut bytes, c))?;
        assert_eq!(
            bytes,
            repo.git(&["diff", "--cached", "--no-renames", "--raw", "-z", "--no-abbrev", old.hex().as_str()])
        );
        let mut added = Vec::new();
        fori_diff::staged(repo, None, &before, Intent::Hide, |c| raw.append(&mut added, c))?;
        let mut all = Vec::new();
        tree_to_tree(repo, None, Some(new), |c| raw.append(&mut all, c))?;
        assert_eq!(added, all);
        let mut file = before.cursor().get(b"a.txt", 0)?.ok_or("missing ordinary leaf")?;
        file.mode = 0o100755;
        let edits = [fori_index::Edit::Put(file)];
        let denied = [fori_index::Edit::Remove(b"a/file")];
        assert!(before.splice(&denied, &Default::default()).is_err());
        let plan = before.splice(&edits, &Default::default())?;
        let writes = repo.writes.get();
        let (id, payload) = trees_for_splice(repo, &plan)?;
        assert_eq!(repo.writes.get(), writes + 1);
        let mut candidate = Vec::new();
        plan.write(Some(&payload), &mut candidate)?;
        repo.git(&["update-index", "--chmod=+x", "a.txt"]);
        let expected = repo.git(&["ls-files", "--sparse", "--stage", "-z"]);
        assert_eq!(Id::<H>::parse(repo.git(&["write-tree"]).trim_ascii())?, id);
        let upstream = image::<H>(fs::read(&path)?)?;
        assert_eq!(Some(payload.as_slice()), upstream.extension(b"TREE"));
        fs::write(&path, candidate)?;
        assert_eq!(expected, repo.git(&["ls-files", "--sparse", "--stage", "-z"]));
        assert_eq!(Id::<H>::parse(repo.git(&["write-tree"]).trim_ascii())?, id);
        fs::write(&path, before.as_bytes())?;
    }
    repo.git(&["sparse-checkout", "disable"]);
    Ok(())
}
fn random_trees<H: HashKind>(repo: &Repo, mut old: Id<H>) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut seed = 0x7138_279au32;
    let raw = Raw { nul: true, quote_path: true };
    for _ in 0..6 {
        for name in ["d", "d.txt", "d0", "e"] {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let p = repo.path.join(name);
            if p.is_dir() {
                fs::remove_dir_all(&p)?;
            } else if p.exists() {
                fs::remove_file(&p)?;
            }
            match seed >> 30 {
                0 => (),
                1 => fs::write(p, seed.to_be_bytes())?,
                _ => {
                    fs::create_dir(&p)?;
                    for i in 0..(seed % 5 + 1) {
                        fs::write(p.join(format!("file-{i}")), (seed ^ i).to_be_bytes())?;
                    }
                }
            }
        }
        repo.git(&["add", "-A"]);
        let intent = format!("intent-{seed}");
        fs::write(repo.path.join(&intent), b"later")?;
        repo.git(&["add", "-N", &intent]);
        let index = image::<H>(fs::read(repo.path.join(".git/index"))?)?;
        let mut staged = Vec::new();
        fori_diff::staged(repo, Some(old), &index, Intent::Show, |e| raw.append(&mut staged, e))?;
        assert_eq!(staged, repo.git(&["diff-index", "--cached", "--raw", "-z", old.hex().as_str()]));
        staged.clear();
        fori_diff::staged(repo, Some(old), &index, Intent::Hide, |e| raw.append(&mut staged, e))?;
        assert_eq!(
            staged,
            repo.git(&["diff", "--cached", "--raw", "--no-renames", "--no-abbrev", "-z", old.hex().as_str()])
        );
        let new = Id::<H>::parse(repo.git(&["write-tree"]).trim_ascii())?;
        let (built, payload) = trees_for_splice(repo, &index.splice(&[], &Default::default())?)?;
        assert_eq!(built, new);
        let updated = Index::<H>::parse(fs::read(repo.path.join(".git/index"))?)?;
        assert_eq!(updated.extension(b"TREE"), Some(payload.as_slice()));
        let mut trees = Vec::new();
        tree_to_tree(repo, Some(old), Some(new), |e| raw.append(&mut trees, e))?;
        assert_eq!(trees, repo.git(&["diff-tree", "-r", "--raw", "-z", old.hex().as_str(), new.hex().as_str()]));
        old = new;
    }
    Ok(())
}
#[test]
fn upstream() -> std::result::Result<(), Box<dyn std::error::Error>> {
    compare::<Sha1>()?;
    compare::<Sha256>()
}
