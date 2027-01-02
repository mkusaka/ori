#![forbid(unsafe_code)]
use fori_core::{HashKind, Id, Sha1, Sha256};
use fori_refs::{
    Change, Edit, Expected, Files, Follow, LogPolicy, Phase, RefName, RefStore, Target, Transaction, TransactionHook,
};
use std::{fs, path::PathBuf, process::Command};

#[cfg(unix)]
#[path = "support/lifecycle.rs"]
mod lifecycle;
#[cfg(unix)]
#[path = "support/drop.rs"]
mod log_drop;
#[cfg(unix)]
#[path = "support/loose_prefix.rs"]
mod loose_prefix;
#[cfg(unix)]
#[path = "support/rewrite.rs"]
mod rewrite;
#[cfg(unix)]
#[path = "support/transactions.rs"]
mod transactions;

type Test = Result<(), Box<dyn std::error::Error>>;

fn listing<H: HashKind>(store: &dyn RefStore<H>, prefix: &[u8], ids: bool) -> fori_core::Result<Vec<u8>> {
    use fori_refs::{Next, Query, RefPage};
    let mut page = RefPage::default();
    let mut after = None;
    let mut out = Vec::new();
    loop {
        let next = store.read_batch(Query::Prefix { prefix, after: after.as_deref() }, &mut page)?;
        for row in page.rows() {
            out.extend_from_slice(row.name);
            if ids {
                out.push(b' ');
                out.extend_from_slice(row.id.hex().as_bytes());
            }
            out.push(b'\n');
        }
        if next == Next::Done {
            return Ok(out);
        }
        after =
            Some(page.rows().next_back().ok_or_else(|| fori_core::Error::invalid("empty continuation"))?.name.to_vec());
    }
}
struct Repo(PathBuf);
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
impl Repo {
    fn command(&self, args: &[&str]) -> Command {
        let git = std::env::var_os("FORI_GIT").map(PathBuf::from).unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git")
        });
        assert!(git.is_file(), "set FORI_GIT to upstream git");
        let mut cmd = Command::new(git);
        cmd.current_dir(&self.0)
            .env("HOME", &self.0)
            .env("GIT_AUTHOR_DATE", "1700000000 +0000")
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "user.email=test@example.org",
                "-c",
                "user.name=Test",
            ])
            .args(args);
        cmd
    }
    fn git(&self, args: &[&str]) -> Vec<u8> {
        let output = self.command(args).output().expect("run upstream");
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        output.stdout
    }
}

#[derive(Default)]
struct Recorder(Vec<u8>);
impl TransactionHook for Recorder {
    fn run(&mut self, phase: Phase, lines: &[u8]) -> fori_core::Result<()> {
        self.0.extend_from_slice(match phase {
            Phase::Preparing => b"preparing\n",
            Phase::Prepared => b"prepared\n",
            Phase::Aborted => b"aborted\n",
            Phase::Committed => b"committed\n",
        });
        self.0.extend_from_slice(lines);
        Ok(())
    }
}

#[cfg(unix)]
fn fixture(algo: &str, tables: bool, suffix: &str) -> std::io::Result<Repo> {
    let path = std::env::temp_dir().join(format!("fori-writes-{}-{algo}-{tables}-{suffix}", std::process::id()));
    fs::create_dir(&path)?;
    let repo = Repo(path);
    repo.git(&[
        "init",
        "-b",
        "main",
        if tables { "--ref-format=reftable" } else { "--ref-format=files" },
        &format!("--object-format={algo}"),
    ]);
    repo.git(&["commit", "--allow-empty", "-m", "first"]);
    repo.git(&["branch", "side"]);
    repo.git(&["pack-refs", "--all"]);
    repo.git(&["commit", "--allow-empty", "-m", "second"]);
    Ok(repo)
}

#[test]
fn atomic_delete_checks_old_values_after_all_reservations() -> Test {
    let repo = fixture("sha1", false, "old-value-barrier")?;
    let dir = repo.0.join(".git");
    let store = Files::<Sha1>::new(&dir, &dir);
    let side = RefName::new(b"refs/heads/side")?;
    let main = RefName::new(b"refs/heads/main")?;
    let old = store.resolve(side)?.id.ok_or("missing side")?;
    let new = store.resolve(main)?.id.ok_or("missing main")?;
    let edits = [
        Edit { name: side, expected: Expected::Id(new), change: Change::Delete, follow: Follow::NoDeref, message: b"" },
        Edit { name: main, expected: Expected::Id(new), change: Change::Verify, follow: Follow::NoDeref, message: b"" },
    ];
    let prepare = || {
        store.prepare(Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Existing,
            hook: None,
        })
    };
    for path in ["refs/heads/main.lock", "packed-refs.lock"] {
        let peer = dir.join(path);
        fs::write(&peer, b"peer")?;
        let Err(error) = prepare() else { panic!("accepted a busy reservation") };
        assert!(matches!(error.reason(), fori_core::Reason::Locked(path) if path == &peer));
        assert_eq!(fs::read(&peer)?, b"peer");
        fs::remove_file(peer)?;
    }
    let Err(error) = prepare() else { panic!("accepted a stale expectation") };
    assert!(error.to_string().contains("but expected"));
    assert_eq!(store.resolve(side)?.id, Some(old));
    assert_eq!(store.resolve(main)?.id, Some(new));
    Ok(())
}

#[cfg(unix)]
#[test]
fn raw_descendants_include_dangling_names_and_skip_only_exact_removals() -> Test {
    use std::collections::BTreeSet;
    for tables in [false, true] {
        let repo = fixture("sha1", tables, "descendants")?;
        let dir = repo.0.join(".git");
        let store: Box<dyn RefStore<Sha1>> =
            if tables { Box::new(fori_refs::Reftable::new(&dir)) } else { Box::new(Files::new(&dir, &dir)) };
        let area = RefName::new(b"refs/tags/area")?;
        let nested = RefName::new(b"refs/tags/area/sub")?;
        let other = RefName::new(b"refs/tags/other")?;
        let names = [other, nested, area, area];
        repo.git(&["tag", "area-two"]);
        repo.git(&["tag", "area/first"]);
        repo.git(&["tag", "area/sub/packed"]);
        repo.git(&["pack-refs", "--all"]);
        repo.git(&["symbolic-ref", "refs/tags/other/dangling", "refs/heads/missing"]);
        let mut removed = BTreeSet::new();
        assert_eq!(store.first_descendant(&names, &removed)?.as_deref(), Some(b"refs/tags/area/first".as_slice()));
        removed.insert(b"refs/tags/area/first".as_slice());
        removed.insert(nested.as_bytes());
        assert_eq!(store.first_descendant(&names, &removed)?.as_deref(), Some(b"refs/tags/area/sub/packed".as_slice()));
        repo.git(&["update-ref", "-d", "refs/tags/area/sub/packed"]);
        assert_eq!(store.first_descendant(&names, &removed)?.as_deref(), Some(b"refs/tags/other/dangling".as_slice()));
        repo.git(&["symbolic-ref", "--delete", "refs/tags/other/dangling"]);
        assert_eq!(store.first_descendant(&names, &removed)?, None);
        if !tables {
            let link = dir.join("refs/tags/other/link");
            fs::create_dir_all(dir.join("refs/tags/other"))?;
            std::os::unix::fs::symlink("refs/heads/missing", &link)?;
            assert_eq!(store.first_descendant(&names, &removed)?.as_deref(), Some(b"refs/tags/other/link".as_slice()));
            fs::remove_file(link)?;
        }
        repo.git(&["worktree", "add", "-q", "--detach", "linked"]);
        let linked = dir.join("worktrees/linked");
        let peer: Box<dyn RefStore<Sha1>> = if tables {
            Box::new(fori_refs::Reftable::with_common_dir(linked, &dir))
        } else {
            Box::new(Files::new(linked, &dir))
        };
        let local = RefName::new(b"refs/worktree/area")?;
        repo.git(&["update-ref", "refs/worktree/area/main", "HEAD"]);
        assert_eq!(peer.first_descendant(&[local], &removed)?, None);
        repo.git(&["-C", "linked", "update-ref", "refs/worktree/area/peer", "HEAD"]);
        assert_eq!(peer.first_descendant(&[local], &removed)?.as_deref(), Some(b"refs/worktree/area/peer".as_slice()));
        assert_eq!(store.first_descendant(&[local], &removed)?.as_deref(), Some(b"refs/worktree/area/main".as_slice()));
        assert_eq!(
            peer.first_descendant(&[area], &BTreeSet::new())?.as_deref(),
            Some(b"refs/tags/area/first".as_slice())
        );
        repo.git(&["fsck", "--strict"]);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn files_auto_pack_threshold() -> Test {
    let repo = fixture("sha1", false, "auto-pack")?;
    repo.git(&["pack-refs", "--all"]);
    let dir = repo.0.join(".git");
    let store = Files::<Sha1>::new(&dir, &dir);
    let oid = repo.git(&["rev-parse", "HEAD"]);
    let first = dir.join("refs/heads/auto-0");
    fs::create_dir_all(dir.join("refs/heads"))?;
    for i in 0..15 {
        fs::write(dir.join(format!("refs/heads/auto-{i}")), &oid)?;
    }
    let needed = || repo.command(&["maintenance", "is-needed", "--auto", "--task=pack-refs"]).status();
    assert_eq!(needed()?.code(), Some(1));
    assert!(!store.pack_required(|_| true)?);
    store.pack_selected(true, true, |_| true, |_| Ok(None))?;
    assert!(first.is_file());
    fs::write(dir.join("refs/heads/auto-15"), &oid)?;
    assert!(!store.pack_required(|name| name != b"refs/heads/auto-15")?);
    assert_eq!(needed()?.code(), Some(0));
    assert!(store.pack_required(|_| true)?);
    assert!(first.is_file());
    store.pack_selected(true, true, |_| true, |_| Ok(None))?;
    assert!(!first.exists());
    assert_eq!(repo.git(&["rev-parse", "auto-0"]), oid);
    Ok(())
}

#[cfg(unix)]
#[test]
fn reftable_auto_pack_threshold() -> Test {
    let repo = fixture("sha256", true, "auto-pack")?;
    repo.git(&["pack-refs", "--all"]);
    let dir = repo.0.join(".git");
    let store = fori_refs::Reftable::<Sha256>::new(&dir);
    let path = dir.join("reftable/tables.list");
    for (name, expected) in [("refs/tags/a", false), ("refs/tags/b", true)] {
        let status =
            repo.command(&["update-ref", name, "HEAD"]).env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "0").status()?;
        assert!(status.success());
        let before = fs::read(&path)?;
        let needed = repo.command(&["maintenance", "is-needed", "--auto", "--task=pack-refs"]).status()?;
        assert_eq!(needed.code(), Some(i32::from(!expected)));
        assert_eq!(store.optimize_required()?, expected);
        assert_eq!(fs::read(&path)?, before);
        store.optimize(true)?;
        assert_eq!(fs::read(&path)? != before, expected);
        assert_eq!(repo.git(&["rev-parse", name]), repo.git(&["rev-parse", "HEAD"]));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn reftable_compaction_uses_strict_physical_weights() -> Test {
    let repo = fixture("sha1", true, "geometry")?;
    // Reproduce a parent checkout's size boundary without a path-dependent compressed clone log.
    for (first, factor, expected) in [(501, 2, true), (502, 2, true), (503, 2, false), (503, 4, true)] {
        let root = format!("stack-{first}-{factor}");
        repo.git(&["init", "-b", "main", "--object-format=sha1", "--ref-format=reftable", &root]);
        let oid = repo.git(&["-C", &root, "hash-object", "-w", "--stdin"]);
        let id = std::str::from_utf8(oid.trim_ascii())?;
        let long = format!("refs/tags/{}/{}", "a".repeat(180), "b".repeat(first - 342));
        let short = format!("refs/tags/{}", "z".repeat(162));
        repo.git(&["-C", &root, "update-ref", &long, id]);
        repo.git(&["-C", &root, "pack-refs", "--all"]);
        let status = repo
            .command(&["-C", &root, "update-ref", &short, id])
            .env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "0")
            .status()?;
        assert!(status.success());
        let git = repo.0.join(&root).join(".git");
        let dir = git.join("reftable");
        let list = dir.join("tables.list");
        let before = fs::read_to_string(&list)?;
        let sizes =
            before.lines().map(|name| fs::metadata(dir.join(name)).map(|m| m.len())).collect::<Result<Vec<_>, _>>()?;
        assert_eq!(sizes, [first as u64, 297]);
        let store = fori_refs::Reftable::<Sha1>::new(git).with_geometric_factor(factor);
        repo.git(&["-C", &root, "config", "reftable.geometricFactor", &factor.to_string()]);
        let needed = repo.command(&["-C", &root, "maintenance", "is-needed", "--auto", "--task=pack-refs"]).status()?;
        assert_eq!(needed.code(), Some(i32::from(!expected)));
        assert_eq!(store.optimize_required()?, expected);
        store.optimize(true)?;
        assert_eq!(fs::read_to_string(list)?.lines().count(), if expected { 1 } else { 2 });
        for name in [&long, &short] {
            assert_eq!(repo.git(&["-C", &root, "rev-parse", name]), oid);
        }
        repo.git(&["-C", &root, "fsck", "--full", "--strict"]);
    }
    Ok(())
}

#[test]
fn failed_stack_open_is_empty_only_for_display() -> Test {
    let repo = fixture("sha1", true, "damaged-display")?;
    let root = repo.0.join(".git");
    let list = root.join("reftable/tables.list");
    let bytes = fs::read(&list)?;
    let head = RefName::new(b"HEAD")?;
    let backend = || fori_refs::Reftable::<Sha1>::new(&root);
    let id = backend().resolve(head)?.id.ok_or("missing fixture HEAD")?;
    let edits = [Edit {
        name: RefName::new(b"refs/heads/unpublished")?,
        change: Change::Set(id),
        expected: Expected::Missing,
        follow: Follow::Dereference,
        message: b"test",
    }];
    let transaction = || Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: None,
    };
    for damaged in [
        [bytes.as_slice(), b"missing.ref\n"].concat(),
        [bytes.as_slice(), b"../bad.ref\n"].concat(),
        [bytes.as_slice(), b"\xff.ref\n"].concat(),
        bytes.strip_suffix(b"\n").ok_or("unterminated fixture")?.to_vec(),
    ] {
        fs::write(&list, &damaged)?;
        let display = backend().for_display()?;
        assert!(display.resolve(head)?.id.is_none());
        assert!(display.prepare(transaction()).is_err());
        assert!(backend().verify(std::path::Path::new(""), |_| {}).is_err());
        assert!(backend().prepare(transaction()).is_err());
        assert!(backend().optimize(false).is_err());
        assert!(backend().optimize_required().is_err());
        assert_eq!(fs::read(&list)?, damaged);
        assert!(!list.with_extension("list.lock").exists());
    }
    fs::write(&list, bytes)?;
    assert_eq!(backend().resolve(head)?.id, Some(id));
    Ok(())
}

#[cfg(unix)]
#[test]
fn pinned_display_keeps_indexed_layers_after_compaction() -> Test {
    use std::{io::Write, process::Stdio};
    let repo = fixture("sha256", true, "pinned-display")?;
    let root = repo.0.join(".git");
    let dir = root.join("reftable");
    let list = dir.join("tables.list");
    let id = repo.git(&["rev-parse", "main"]);
    let tip = std::str::from_utf8(id.trim_ascii())?;
    let mut child = repo
        .command(&["-c", "reftable.blockSize=256", "update-ref", "--stdin"])
        .env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().ok_or("missing transaction input")?;
    for i in 0..10 {
        writeln!(input, "start\ncreate refs/heads/seed{i} {tip}\ncommit")?;
    }
    writeln!(input, "start")?;
    for i in 0..130 {
        writeln!(input, "create refs/heads/topic-{i:03} {tip}")?;
    }
    writeln!(input, "commit")?;
    drop(input);
    assert!(child.wait()?.success());
    let stack = fs::read_to_string(&list)?;
    assert!(stack.lines().count() > 10);
    let table = fs::read(dir.join(stack.lines().last().ok_or("missing indexed layer")?))?;
    let footer = table.last_chunk::<44>().ok_or("short footer")?;
    assert_ne!(footer.first_chunk::<8>(), Some(&[0; 8]));
    let display = fori_refs::Reftable::<Sha256>::new(&root).for_display()?;
    let expected = repo.git(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads/"]);
    assert_eq!(listing(&display, b"refs/heads/", true)?, expected);
    repo.git(&["update-ref", "-d", "refs/heads/topic-129"]);
    repo.git(&["pack-refs", "--all"]);
    assert!(stack.lines().all(|name| !dir.join(name).exists()));
    assert_eq!(listing(&display, b"refs/heads/", true)?, expected);
    let last = RefName::new(b"refs/heads/topic-129")?;
    assert_eq!(display.resolve(last)?.id, Some(Id::parse(tip.as_bytes())?));
    assert!(fori_refs::Reftable::<Sha256>::new(&root).read(last)?.is_none());
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn reftable_readers_and_compaction_reject_redirected_inputs() -> Test {
    use std::os::unix::fs::symlink;
    let repo = fixture("sha1", true, "redirected-stack")?;
    let root = repo.0.join(".git");
    let dir = root.join("reftable");
    let list = dir.join("tables.list");
    let status = repo.command(&["branch", "extra"]).env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "0").status()?;
    assert!(status.success());
    let names = fs::read_to_string(&list)?;
    assert!(names.lines().count() >= 2);
    let backend = || fori_refs::Reftable::<Sha1>::new(&root);
    let before = listing(&backend(), b"refs/heads/", true)?;
    let image = table_image(&[&dir], None)?;
    let peer = repo.0.join("held");
    for path in [&list, &dir.join(names.lines().next().ok_or("missing table")?)] {
        // The redirect leads to valid bytes, not to a parse error or missing file.
        fs::rename(path, &peer)?;
        symlink(&peer, path)?;
        assert!(backend().resolve(RefName::new(b"HEAD")?).is_err());
        assert!(listing(&backend(), b"refs/heads/", true).is_err());
        assert!(backend().for_display().is_err());
        assert!(backend().optimize_required().is_err());
        assert!(backend().pack_refs().is_err());
        assert!(!dir.join("tables.list.lock").exists());
        assert_eq!(fs::read_link(path)?, peer);
        fs::rename(&peer, path)?;
        assert_eq!(table_image(&[&dir], None)?, image);
        assert_eq!(listing(&backend(), b"refs/heads/", true)?, before);
    }
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]
fn only_a_selected_worktree_accepts_qualified_updates() -> Test {
    let repo = fixture("sha1", false, "qualified-update")?;
    repo.git(&["worktree", "add", "linked"]);
    let common = repo.0.join(".git");
    let id = Id::<Sha1>::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let publish = |store: Files<Sha1>, name: &[u8]| -> fori_core::Result<()> {
        let edits = [Edit {
            name: RefName::new(name)?,
            change: Change::Set(id),
            expected: Expected::Missing,
            follow: Follow::Dereference,
            message: b"",
        }];
        let committer = b"Test <test@example.org> 1700000000 +0000";
        store.prepare(Transaction { edits: &edits, committer, logs: LogPolicy::Normal, hook: None })?.commit()
    };
    let store = || Files::<Sha1>::new(&common, &common);
    assert!(publish(store(), b"worktrees/linked/refs/bisect/one").is_err());
    assert!(publish(store().with_linked_worktree(b"linked"), b"worktrees/other/refs/bisect/one").is_err());
    assert!(!common.join("worktrees/other").exists() && !common.join("worktrees/linked/refs/bisect").exists());
    publish(store().with_linked_worktree(b"linked"), b"worktrees/linked/refs/bisect/one")?;
    assert_eq!(repo.git(&["-C", "linked", "rev-parse", "refs/bisect/one"]).trim_ascii(), id.hex().as_bytes());
    Ok(())
}

#[test]
fn display_lookup_skips_only_an_unrequested_broken_head() -> Test {
    let repo = fixture("sha1", true, "broken-head")?;
    repo.git(&["worktree", "add", "linked"]);
    repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/sentinel"]);
    repo.git(&["pack-refs", "--all"]);
    let root = repo.0.join(".git");
    let shared = root.join("reftable");
    let private = root.join("worktrees/linked");
    let store = || fori_refs::Reftable::<Sha1>::with_common_dir(&private, &root);
    let head = RefName::new(b"HEAD")?;
    let main = RefName::new(b"main-worktree/HEAD")?;
    let branch = RefName::new(b"refs/heads/linked")?;
    let tip = store().resolve(head)?.id.ok_or("missing linked tip")?;
    let file = shared.join(fs::read_to_string(shared.join("tables.list"))?.trim());
    let original = fs::read(&file)?;
    let target = b"refs/heads/main";
    let start = original.windows(target.len()).position(|s| s == target).ok_or("missing HEAD target")?;
    let mut damaged = original.clone();
    damaged[start] = b'.';
    fs::write(&file, &damaged)?;
    let display = store().for_display()?;
    assert!(display.read(main).is_err());
    assert_eq!(display.resolve(head)?.id, Some(tip));
    assert_eq!(display.resolve(branch)?.id, Some(tip));
    assert!(display.read(RefName::new(b"refs/heads/missing")?)?.is_none());
    assert!(store().resolve(branch).is_err());
    let common = fori_refs::Reftable::<Sha1>::new(&root);
    assert!(common.verify(std::path::Path::new(""), |_| {}).is_err());
    assert!(listing(&store(), b"refs/heads/", false).is_err());
    assert!(listing(&display, b"refs/heads/", false).is_err());
    let mut page = fori_refs::RefPage::default();
    assert!(display.read_batch(fori_refs::Query::Candidates(&[branch]), &mut page).is_err());
    let edit = Edit {
        name: branch,
        change: Change::Set(tip),
        expected: Expected::Id(tip),
        follow: Follow::NoDeref,
        message: b"must not publish",
    };
    assert!(
        common
            .prepare(Transaction {
                edits: &[edit],
                committer: b"Test <test@example.org> 1700000000 +0000",
                logs: LogPolicy::Normal,
                hook: None,
            })
            .is_err()
    );
    assert!(!shared.join("tables.list.lock").exists());
    assert_eq!(fs::read(&file)?, damaged);
    // A bad string length is a framing error, even for an unrelated HEAD.
    damaged[start - 1] = 127;
    fs::write(&file, &damaged)?;
    assert!(store().for_display()?.read(branch).is_err());
    // A broken non-HEAD symref is not covered by the display exception.
    let mut damaged = original.clone();
    let other = b"refs/heads/sentinel";
    let pos = original.windows(other.len()).position(|s| s == other).ok_or("missing alias target")?;
    damaged[pos] = b'.';
    fs::write(&file, damaged)?;
    assert!(store().for_display()?.read(branch).is_err());
    fs::write(&file, original)?;
    assert_eq!(store().resolve(head)?.id, Some(tip));
    Ok(())
}

#[test]
fn geometric_compaction_keeps_locked_base_and_combines_free_suffix() -> Test {
    let repo = fixture("sha1", true, "suffix-lock")?;
    repo.git(&["pack-refs", "--all"]);
    let root = repo.0.join(".git");
    let stack = root.join("reftable");
    let list = stack.join("tables.list");
    let base = fs::read_to_string(&list)?;
    let lock = stack.join(format!("{}.lock", base.trim_end()));
    fs::write(&lock, b"foreign")?;
    for name in ["refs/heads/one", "refs/heads/two"] {
        let status =
            repo.command(&["update-ref", name, "HEAD"]).env("GIT_TEST_REFTABLE_AUTOCOMPACTION", "0").status()?;
        assert!(status.success());
    }
    let store = fori_refs::Reftable::<Sha1>::new(&root);
    let before = fs::read_to_string(&list)?;
    assert_eq!(before.lines().count(), 3);
    assert!(store.optimize(false).is_err());
    assert_eq!(fs::read_to_string(&list)?, before);
    store.optimize(true)?;
    let after = fs::read_to_string(&list)?;
    assert!(after.starts_with(&base));
    assert_eq!(after.lines().count(), 2);
    assert_eq!(fs::read(lock)?, b"foreign");
    for name in ["refs/heads/one", "refs/heads/two"] {
        assert_eq!(repo.git(&["rev-parse", name]), repo.git(&["rev-parse", "HEAD"]));
    }
    Ok(())
}

#[test]
fn initial_packed_rechecks_loose_peers_after_prepared() -> Test {
    struct Peer<'a>(&'a Repo, usize);
    impl TransactionHook for Peer<'_> {
        fn run(&mut self, phase: Phase, _: &[u8]) -> fori_core::Result<()> {
            if phase == Phase::Prepared {
                self.1 += 1;
                if self.1 == 2 {
                    let dir = self.0.0.join(".git");
                    assert!(dir.join("packed-refs.lock").exists());
                    assert!(dir.join("packed-refs.new").exists());
                    self.0.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
                }
            }
            Ok(())
        }
    }
    for algo in ["sha1", "sha256"] {
        let repo = Repo(std::env::temp_dir().join(format!("fori-initial-peer-{algo}-{}", std::process::id())));
        fs::create_dir(&repo.0)?;
        repo.git(&["init", &format!("--object-format={algo}"), "--ref-format=files", "-b", "main"]);
        repo.git(&["commit", "--allow-empty", "-m", "first"]);
        repo.git(&["commit", "--allow-empty", "-m", "second"]);
        let old = repo.git(&["rev-parse", "HEAD^"]);
        let tip = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["checkout", "--detach"]);
        repo.git(&["branch", "-D", "main"]);
        let dir = repo.0.join(".git");
        let mut peer = Peer(&repo, 0);
        let result = if algo == "sha1" {
            initial::<Sha1>(&dir, &old, &mut peer)
        } else {
            initial::<Sha256>(&dir, &old, &mut peer)
        };
        assert_eq!(peer.1, 2);
        assert_eq!(fs::read(dir.join("refs/remotes/origin/main"))?, tip);
        assert!(!dir.join("packed-refs").exists(), "packed a hidden stale tip under the peer");
        assert_eq!(result.unwrap_err().to_string(), "initial reference store is not empty");
        assert!(!dir.join("packed-refs.lock").exists());
        assert!(!dir.join("packed-refs.new").exists());
        repo.git(&["fsck", "--full", "--strict"]);
    }
    Ok(())
}

fn initial<H: HashKind>(dir: &std::path::Path, hex: &[u8], hook: &mut dyn TransactionHook) -> fori_core::Result<()> {
    let files = Files::<H>::new(dir, dir);
    let edits = [Edit {
        name: RefName::new(b"refs/remotes/origin/main")?,
        change: Change::Set(Id::parse(hex.trim_ascii())?),
        expected: Expected::Missing,
        follow: Follow::NoDeref,
        message: b"",
    }];
    let tx = Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1 +0000",
        logs: LogPolicy::Existing,
        hook: Some(hook),
    };
    files.initialize_packed(tx, |_| Ok(None))
}

#[cfg(unix)]
#[test]
fn initial_packed_checks_raw_occupants_before_staging() -> Test {
    use std::os::unix::fs::{MetadataExt, symlink};
    struct Probe(Vec<Phase>);
    impl TransactionHook for Probe {
        fn run(&mut self, phase: Phase, _: &[u8]) -> fori_core::Result<()> {
            self.0.push(phase);
            Ok(())
        }
    }
    let repo = Repo(std::env::temp_dir().join(format!("fori-initial-raw-{}", std::process::id())));
    let dir = &repo.0;
    fs::create_dir(dir)?;
    let files = Files::<Sha1>::new(dir, dir);
    assert!(!files.initial_refs_present()?);
    fs::write(dir.join("HEAD"), b"ref: refs/heads/main\n")?;
    fs::create_dir_all(dir.join("refs/heads/empty"))?;
    fs::write(dir.join("refs/heads/.keep"), b"")?;
    assert!(!files.initial_refs_present()?);
    let id = b"1111111111111111111111111111111111111111";
    for (name, content) in [
        ("refs/heads/other", id.as_slice()),
        ("refs/heads/broken", b"bad"),
        ("refs/heads/dangling", b"ref: refs/heads/unborn\n"),
        ("refs/heads/active.lock", b""),
        ("refs/heads/link", b""),
        ("packed-refs", b"# pack-refs with: sorted\n"),
    ] {
        let path = dir.join(name);
        let link = name.ends_with("/link");
        if link {
            symlink("refs/heads/unborn", &path)?;
        } else {
            fs::write(&path, content)?;
        }
        let before = path.symlink_metadata()?;
        assert!(files.initial_refs_present()?, "{name}");
        let mut probe = Probe(Vec::new());
        let err = initial::<Sha1>(dir, id, &mut probe).unwrap_err();
        assert_eq!(err.to_string(), "initial reference store is not empty");
        assert_eq!(probe.0, [Phase::Preparing, Phase::Prepared]);
        assert!(!dir.join("packed-refs.lock").exists());
        assert!(!dir.join("packed-refs.new").exists());
        assert_eq!(dir.join("packed-refs").exists(), name == "packed-refs");
        assert_eq!(path.symlink_metadata()?.ino(), before.ino());
        if link {
            assert_eq!(path.read_link()?, PathBuf::from("refs/heads/unborn"));
        } else {
            assert_eq!(fs::read(&path)?, content);
        }
        fs::remove_file(path)?;
        assert!(!files.initial_refs_present()?);
    }
    let mut probe = Probe(Vec::new());
    initial::<Sha1>(dir, id, &mut probe)?;
    assert_eq!(probe.0, [Phase::Preparing, Phase::Prepared, Phase::Preparing, Phase::Prepared]);
    assert_eq!(files.resolve(RefName::new(b"refs/remotes/origin/main")?)?.id, Some(Id::parse(id)?));
    assert!(files.initial_refs_present()?);
    assert!(!dir.join("packed-refs.lock").exists());
    assert!(!dir.join("packed-refs.new").exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn initial_packed_reports_displaced_guards_after_failure() -> Test {
    use std::os::unix::fs::MetadataExt;
    struct Replace {
        path: PathBuf,
        inode: Option<u64>,
    }
    impl TransactionHook for Replace {
        fn run(&mut self, phase: Phase, _: &[u8]) -> fori_core::Result<()> {
            if phase == Phase::Prepared && self.path.with_extension("new").exists() {
                let peer = self.path.with_extension("peer");
                fs::copy(&self.path, &peer).expect("copy draft");
                self.inode = Some(peer.metadata().expect("stat peer").ino());
                fs::rename(peer, &self.path).expect("replace draft");
            }
            Ok(())
        }
    }
    let repo = Repo(std::env::temp_dir().join(format!("fori-initial-guard-{}", std::process::id())));
    let dir = &repo.0;
    fs::create_dir(dir)?;
    let files = Files::<Sha1>::new(dir, dir);
    for (name, other) in [("packed-refs.lock", "packed-refs.new"), ("packed-refs.new", "packed-refs.lock")] {
        let path = dir.join(name);
        let mut peer = Replace { path: path.clone(), inode: None };
        let result = initial::<Sha1>(dir, &[b'1'; 40], &mut peer);
        assert!(result.is_err());
        assert!(files.initial_refs_present()?);
        assert!(!dir.join("packed-refs").exists());
        assert!(!dir.join(other).exists());
        assert_eq!(Some(path.metadata()?.ino()), peer.inode);
        fs::remove_file(path)?;
        assert!(!files.initial_refs_present()?);
    }
    Ok(())
}

#[test]
fn initial_packed_veto_leaves_no_loose_or_packed_references() -> Test {
    struct Probe<'a> {
        dir: &'a std::path::Path,
        seen: Vec<Phase>,
        veto: bool,
    }
    impl TransactionHook for Probe<'_> {
        fn run(&mut self, phase: Phase, input: &[u8]) -> fori_core::Result<()> {
            assert!(input.ends_with(b" refs/remotes/origin/main\n"));
            assert!(!self.dir.join("refs/remotes").exists());
            assert!(!self.dir.join("packed-refs").exists());
            assert_eq!(self.dir.join("packed-refs.lock").exists(), self.seen.len() >= 2);
            self.seen.push(phase);
            if self.veto && self.seen.len() == 4 {
                return Err(fori_core::Error::invalid("packed veto"));
            }
            Ok(())
        }
    }
    let repo = Repo(std::env::temp_dir().join(format!("fori-initial-{}", std::process::id())));
    fs::create_dir(&repo.0)?;
    repo.git(&["init", "--object-format=sha1", "--ref-format=files", "-b", "main"]);
    let dir = repo.0.join(".git");
    let files = Files::<Sha1>::new(&dir, &dir);
    let name = RefName::new(b"refs/remotes/origin/main")?;
    let tree = String::from_utf8(repo.git(&["write-tree"]))?;
    let id = Id::parse(repo.git(&["commit-tree", "-m", "first", tree.trim()]).trim_ascii())?;
    let edits =
        [Edit { name, change: Change::Set(id), expected: Expected::Missing, follow: Follow::NoDeref, message: b"" }];
    for veto in [true, false] {
        let mut probe = Probe { dir: &dir, seen: Vec::new(), veto };
        let tx = Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1 +0000",
            logs: LogPolicy::Existing,
            hook: Some(&mut probe),
        };
        let result = files.initialize_packed(tx, |_| Ok(None));
        let mut expected = vec![Phase::Preparing, Phase::Prepared, Phase::Preparing, Phase::Prepared];
        if veto {
            expected.push(Phase::Aborted);
            assert!(result.is_err());
        } else {
            result?;
        }
        assert_eq!(probe.seen, expected);
        assert!(!dir.join("packed-refs.lock").exists());
        assert!(!dir.join("refs/remotes").exists());
        assert_eq!(files.resolve(name)?.id, (!veto).then_some(id));
        assert_eq!(files.initial_refs_present()?, !veto);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn relocation_veto_preserves_only_existing_parents() -> Test {
    struct Veto(bool);
    impl TransactionHook for Veto {
        fn run(&mut self, phase: Phase, _: &[u8]) -> fori_core::Result<()> {
            if matches!(phase, Phase::Prepared) {
                self.0 = true;
                return Err(fori_core::Error::invalid("veto"));
            }
            Ok(())
        }
    }
    let repo = fixture("sha1", false, "relocation-veto")?;
    repo.git(&["update-ref", "refs/remotes/old/main", "HEAD"]);
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let source = RefName::new(b"refs/remotes/old/main")?;
    let dest = RefName::new(b"refs/remotes/next/nested/main")?;
    let parent = root.join("refs/remotes/next");
    fs::create_dir(&parent)?;
    let id = store.resolve(source)?.id.ok_or("missing test ref")?;
    let edits = [
        Edit {
            name: source,
            expected: Expected::Id(id),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"",
        },
        Edit {
            name: dest,
            expected: Expected::Missing,
            change: Change::Set(id),
            follow: Follow::NoDeref,
            message: b"rename",
        },
    ];
    let mut veto = Veto(false);
    let tx = Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: Some(&mut veto),
    };
    assert!(store.prepare_relocation(tx, fori_refs::Relocation::Transaction).is_err());
    assert!(veto.0);
    assert!(parent.is_dir());
    assert!(!parent.join("nested").try_exists()?);
    assert_eq!(store.resolve(source)?.id, Some(id));
    Ok(())
}

#[cfg(unix)]
#[test]
fn collapsing_branch_keeps_source_if_sibling_arrives_under_lock() -> Test {
    let repo = fixture("sha1", false, "collapse-race")?;
    repo.git(&["branch", "topic/old"]);
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let source = RefName::new(b"refs/heads/topic/old")?;
    let dest = RefName::new(b"refs/heads/topic")?;
    let id = store.resolve(source)?.id.ok_or("missing test ref")?;
    let log = root.join("logs/refs/heads/topic/old");
    let before = fs::read(&log)?;
    let edits = [
        Edit {
            name: source,
            expected: Expected::Id(id),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"rename",
        },
        Edit {
            name: dest,
            expected: Expected::Missing,
            change: Change::Set(id),
            follow: Follow::NoDeref,
            message: b"rename",
        },
    ];
    let tx = Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: None,
    };
    let prepared = store.prepare_relocation(tx, fori_refs::Relocation::Branch)?;
    let sibling = root.join("refs/heads/topic/new");
    assert!(root.join("refs/heads/topic.lock").try_exists()?);
    fs::write(&sibling, format!("{id}\n"))?;
    assert!(prepared.commit().is_err());
    assert_eq!(store.resolve(source)?.id, Some(id));
    assert_eq!(fs::read(&log)?, before);
    assert_eq!(fs::read_to_string(sibling)?, format!("{id}\n"));
    assert!(!root.join("refs/heads/topic.lock").try_exists()?);
    Ok(())
}

#[cfg(unix)]
#[test]
fn direct_head_guard_rejects_a_same_tip_checkout() -> Test {
    for tables in [false, true] {
        let repo = fixture("sha1", tables, "direct-guard")?;
        let dir = repo.0.join(".git");
        repo.git(&["branch", "next"]);
        repo.git(&["checkout", "--detach", "-q"]);
        let store: Box<dyn RefStore<Sha1>> =
            if tables { Box::new(fori_refs::Reftable::new(&dir)) } else { Box::new(Files::new(&dir, &dir)) };
        let head = RefName::new(b"HEAD")?;
        let next = RefName::new(b"refs/heads/next")?;
        let tip = store.resolve(head)?.id.ok_or("missing detached HEAD")?;
        let parent = Id::parse(repo.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
        let attach = |expected, follow, hook: &mut Recorder| -> fori_core::Result<()> {
            let edits = [Edit { name: head, expected, change: Change::Symbolic(next), follow, message: b"attach" }];
            store
                .prepare(Transaction {
                    edits: &edits,
                    committer: b"Test <test@example.org> 1700000000 +0000",
                    logs: LogPolicy::Normal,
                    hook: Some(hook),
                })?
                .commit()
        };
        let mut rejected = Recorder::default();
        assert!(attach(Expected::Direct(parent), Follow::NoDeref, &mut rejected).is_err());
        assert!(attach(Expected::Direct(tip), Follow::Dereference, &mut rejected).is_err());
        assert!(matches!(store.read(head)?, Some(Target::Direct(id, _)) if id == tip));
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        let log = || repo.git(&["reflog", "show", "--format=%H:%gs", "HEAD"]);
        let before = log();
        assert!(attach(Expected::Direct(tip), Follow::NoDeref, &mut rejected).is_err());
        assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), b"refs/heads/main\n");
        assert_eq!(log(), before);
        assert!(!rejected.0.split(|&b| b == b'\n').any(|line| line == b"committed"));
        // Ordinary ID comparisons intentionally still accept the symbolic slot.
        let mut resolved = Recorder::default();
        attach(Expected::Id(tip), Follow::NoDeref, &mut resolved)?;
        repo.git(&["checkout", "--detach", "-q"]);
        let mut direct = Recorder::default();
        attach(Expected::Direct(tip), Follow::NoDeref, &mut direct)?;
        assert_eq!(repo.git(&["symbolic-ref", "HEAD"]), b"refs/heads/next\n");
        assert_eq!(direct.0, resolved.0);
        assert!(
            direct.0.starts_with(format!("preparing\n{} ref:refs/heads/next HEAD\n", tip.hex().as_str()).as_bytes())
        );
        repo.git(&["fsck", "--full", "--strict"]);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn linked_reftable_validates_both_stacks_before_publishing_either() -> Test {
    use std::collections::BTreeMap;
    let repo = fixture("sha1", true, "linked-rollback")?;
    repo.git(&["worktree", "add", "-q", "-b", "topic", "linked"]);
    let common = repo.0.join(".git");
    let private = common.join("worktrees/linked");
    let store = fori_refs::Reftable::<Sha1>::with_common_dir(&private, &common).with_auto_compaction(false);
    let head = RefName::new(b"HEAD")?;
    let old = store.resolve(head)?.id.ok_or("missing linked HEAD")?;
    let new = Id::parse(repo.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    let image = || -> std::io::Result<_> {
        let mut files = BTreeMap::new();
        for root in [&private, &common] {
            for entry in fs::read_dir(root.join("reftable"))? {
                let path = entry?.path();
                files.insert(path.clone(), fs::read(path)?);
            }
        }
        Ok(files)
    };
    let before = image()?;
    let logs = || repo.git(&["-C", "linked", "reflog", "show", "--all", "--format=%gD:%H:%gs"]);
    let original = logs();
    // HEAD publishes private first; naming the checked-out branch reverses the order.
    for name in [head, RefName::new(b"refs/heads/topic")?] {
        for (affected, replace_lock) in [(&common, false), (&private, false), (&common, true), (&private, true)] {
            let edits = [Edit {
                name,
                expected: Expected::Id(old),
                change: Change::Set(new),
                follow: Follow::Dereference,
                message: b"linked transaction",
            }];
            let mut hook = Recorder::default();
            let prepared = store.prepare(Transaction {
                edits: &edits,
                committer: b"Test <test@example.org> 1700000000 +0000",
                logs: LogPolicy::Normal,
                hook: Some(&mut hook),
            })?;
            let dir = affected.join("reftable");
            let list = dir.join("tables.list");
            let lock = dir.join("tables.list.lock");
            let saved = repo.0.join("displaced");
            let peer = if replace_lock {
                fs::rename(&lock, &saved)?;
                fs::write(&lock, b"peer")?;
                &lock
            } else {
                let mut changed = fs::read(&list)?;
                changed.push(b'\n');
                fs::write(&list, changed)?;
                &list
            };
            let receipt = fs::read(peer)?;
            assert!(prepared.commit().is_err());
            assert!(!hook.0.split(|&b| b == b'\n').any(|line| line == b"committed"));
            assert_eq!(fs::read(peer)?, receipt);
            if replace_lock {
                fs::remove_file(lock)?;
                fs::remove_file(saved)?;
            } else {
                fs::write(&list, before.get(&list).ok_or("missing original list")?)?;
            }
            assert_eq!(image()?, before);
            assert_eq!(logs(), original);
            assert_eq!(store.resolve(head)?.id, Some(old));
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn linked_reftable_preserves_prepared_generations_and_recovery_links() -> Test {
    use std::os::unix::fs::{MetadataExt, symlink};

    struct SaveDuringPrepare<'a>(&'a std::path::Path, bool);
    impl TransactionHook for SaveDuringPrepare<'_> {
        fn run(&mut self, phase: Phase, _: &[u8]) -> fori_core::Result<()> {
            if phase == Phase::Prepared {
                fs::write(self.0, b"prior.ref\n").map_err(|e| fori_core::Error::io("save list", self.0, e))?;
            }
            self.1 |= phase == Phase::Aborted;
            Ok(())
        }
    }

    fn tx<'a>(edits: &'a [Edit<'a, Sha256>], hook: &'a mut dyn TransactionHook) -> Transaction<'a, Sha256> {
        Transaction {
            edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: Some(hook),
        }
    }

    let repo = fixture("sha256", true, "linked-generations")?;
    repo.git(&["worktree", "add", "-q", "-b", "topic", "linked"]);
    let common = repo.0.join(".git");
    let private = common.join("worktrees/linked");
    let store = fori_refs::Reftable::<Sha256>::with_common_dir(&private, &common);
    let head = RefName::new(b"HEAD")?;
    let old = store.resolve(head)?.id.ok_or("missing linked HEAD")?;
    let new = Id::parse(repo.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    let dirs = [&common, &private].map(|dir| dir.join("reftable"));
    let snapshot = || -> std::io::Result<_> {
        let mut image = std::collections::BTreeMap::new();
        for dir in &dirs {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                let meta = path.symlink_metadata()?;
                image.insert(path.clone(), (meta.ino(), meta.nlink(), fs::read(path)?));
            }
        }
        Ok(image)
    };
    for name in [head, RefName::new(b"refs/heads/topic")?] {
        let edits = [Edit {
            name,
            expected: Expected::Id(old),
            change: Change::Set(new),
            follow: Follow::Dereference,
            message: b"prepared pair",
        }];
        for dir in &dirs {
            let list = &dir.join("tables.list");
            let previous = dir.join("tables.list.prev");
            let before = snapshot()?;
            // No prepare acknowledgement if the hook introduced a recovery file.
            let mut hook = SaveDuringPrepare(&previous, false);
            assert!(store.prepare(tx(&edits, &mut hook)).is_err());
            assert!(hook.1);
            assert_eq!(fs::read(&previous)?, b"prior.ref\n");
            let inode = previous.symlink_metadata()?.ino();
            let mut retry = Recorder::default();
            assert!(store.prepare(tx(&edits, &mut retry)).is_err());
            assert!(!retry.0.split(|&b| b == b'\n').any(|line| line == b"prepared"));
            assert_eq!(previous.symlink_metadata()?.ino(), inode);
            fs::remove_file(&previous)?;
            assert_eq!(snapshot()?, before);

            let mut hook = Recorder::default();
            let prepared = store.prepare(tx(&edits, &mut hook))?;
            symlink("missing", &previous)?;
            assert!(prepared.commit().is_err());
            assert_eq!(fs::read_link(&previous)?, PathBuf::from("missing"));
            fs::remove_file(&previous)?;
            assert_eq!(snapshot()?, before);

            // Same bytes and mtime, but an intervening writer now owns the name.
            let mut hook = Recorder::default();
            let prepared = store.prepare(tx(&edits, &mut hook))?;
            let saved = repo.0.join("displaced");
            fs::rename(list, &saved)?;
            fs::copy(&saved, list)?;
            fs::File::options().write(true).open(list)?.set_modified(saved.metadata()?.modified()?)?;
            let inode = list.metadata()?.ino();
            assert!(prepared.commit().is_err());
            assert_eq!(list.metadata()?.ino(), inode);
            assert_eq!(fs::read(list)?, fs::read(&saved)?);
            assert!(hook.0.split(|&b| b == b'\n').any(|line| line == b"aborted"));
            fs::rename(saved, list)?;
            assert_eq!(snapshot()?, before);
            assert_eq!(store.resolve(head)?.id, Some(old));
        }
    }
    // A later single-stack write is just as dangerous as a second paired move.
    for (dir, key) in dirs.iter().zip([b"refs/heads/fresh".as_slice(), b"refs/bisect/fresh"]) {
        let edit = Edit {
            name: RefName::new(key)?,
            expected: Expected::Missing,
            change: Change::Set(old),
            follow: Follow::NoDeref,
            message: b"single stack",
        };
        let before = snapshot()?;
        let saved = dir.join("tables.list.prev");
        let edits = [edit];
        let mut hook = SaveDuringPrepare(&saved, false);
        assert!(store.prepare(tx(&edits, &mut hook)).is_err());
        assert!(hook.1);
        let mut retry = Recorder::default();
        assert!(store.prepare(tx(&edits, &mut retry)).is_err());
        assert!(!retry.0.split(|&b| b == b'\n').any(|line| line == b"prepared"));
        // A read-only verification must remain available for inspection.
        let verify = [Edit { change: Change::Verify, ..edits[0] }];
        store.prepare(tx(&verify, &mut Recorder::default()))?.commit()?;
        assert!(store.pack_refs().is_err());
        assert_eq!(fs::read(&saved)?, b"prior.ref\n");
        fs::remove_file(&saved)?;
        assert_eq!(snapshot()?, before);

        let mut hook = Recorder::default();
        let prepared = store.prepare(tx(&edits, &mut hook))?;
        symlink("missing", &saved)?;
        assert!(prepared.commit().is_err());
        assert_eq!(fs::read_link(&saved)?, PathBuf::from("missing"));
        assert!(hook.0.split(|&b| b == b'\n').any(|line| line == b"aborted"));
        fs::remove_file(&saved)?;
        assert_eq!(snapshot()?, before);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn linked_reftable_locks_only_stacks_with_updates() -> Test {
    let repo = fixture("sha1", true, "linked-locks")?;
    repo.git(&["worktree", "add", "-q", "-b", "topic", "linked"]);
    let common = repo.0.join(".git");
    let private = common.join("worktrees/linked");
    let store = fori_refs::Reftable::<Sha1>::with_common_dir(&private, &common);
    let id = store.resolve(RefName::new(b"HEAD")?)?.id.ok_or("missing linked HEAD")?;
    let locks = [&common, &private].map(|d| d.join("reftable/tables.list.lock"));
    // With both acquisitions blocked, the first failure identifies the lock
    // order without depending on scheduler timing or an observation window.
    for lock in &locks {
        fs::write(lock, b"foreign")?;
    }
    let edits = [Edit {
        name: RefName::new(b"HEAD")?,
        expected: Expected::Id(id),
        change: Change::Set(Id::parse(repo.git(&["rev-parse", "HEAD^"]).trim_ascii())?),
        follow: Follow::Dereference,
        message: b"move linked HEAD",
    }];
    let attempt = store.prepare(Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: None,
    });
    let err = attempt.err().ok_or("unexpected success with both locks held")?;
    assert!(matches!(err.reason(), fori_core::Reason::Locked(path) if path.starts_with(&private)));
    for lock in &locks {
        assert_eq!(fs::read(lock)?, b"foreign");
        fs::remove_file(lock)?;
    }
    for (name, expected) in [
        ("refs/heads/other", [true, false]),
        ("ORIG_HEAD", [false, true]),
        ("refs/worktree/other", [false, true]),
        ("refs/heads/topic", [true, true]),
        // Same target, but only HEAD is explicit and the branch value is unchanged.
        ("HEAD", [false, true]),
    ] {
        for busy in [false, true] {
            for (lock, needed) in locks.iter().zip(expected) {
                if busy && !needed {
                    fs::write(lock, b"foreign")?;
                }
            }
            let edits = [Edit {
                name: RefName::new(name.as_bytes())?,
                expected: Expected::Any,
                change: Change::Set(id),
                follow: Follow::Dereference,
                message: b"review",
            }];
            let prepared = store.prepare(Transaction {
                edits: &edits,
                committer: b"Test <test@example.org> 1700000000 +0000",
                logs: LogPolicy::Normal,
                hook: None,
            })?;
            for (lock, needed) in locks.iter().zip(expected) {
                assert_eq!(lock.try_exists()?, busy || needed, "{name}: {lock:?}");
            }
            prepared.commit()?;
            for (lock, needed) in locks.iter().zip(expected) {
                if busy && !needed {
                    assert_eq!(fs::read(lock)?, b"foreign");
                    fs::remove_file(lock)?;
                } else {
                    assert!(!lock.try_exists()?);
                }
            }
        }
    }
    Ok(())
}

// Git pads the index blocks of the log section, but not the log blocks before them.
#[test]
fn every_log_is_found_through_unaligned_index_blocks() -> Test {
    fn check<H: HashKind>(algo: &str, count: usize) -> Test {
        let repo = fixture(algo, true, "log-index")?;
        repo.git(&["config", "reftable.blockSize", "256"]);
        let names = (0..count).map(|n| format!("refs/heads/many/b{n:04}")).collect::<Vec<_>>();
        let script = format!(
            "alias.all=!i=0; while [ $i -lt {count} ]; do printf 'create refs/heads/many/b%04d HEAD\\n' $i; i=$((i+1)); done | git update-ref --stdin"
        );
        repo.git(&["-c", &script, "all"]);
        repo.git(&["pack-refs", "--all"]);
        let store = fori_refs::Reftable::<H>::new(repo.0.join(".git"));
        let tip = store.resolve(RefName::new(b"HEAD")?)?.id.ok_or("missing HEAD")?;
        for name in &names {
            assert_eq!(store.reflog_tail_mismatch(RefName::new(name.as_bytes())?, &[tip])?, None, "{algo} {name}");
        }
        Ok(())
    }
    // The top level of the index spans several blocks for 60 logs, not for 600.
    for count in [60, 600] {
        check::<Sha1>("sha1", count)?;
        check::<Sha256>("sha256", count)?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn verification_rejects_a_cached_member_replaced_under_the_same_name() -> Test {
    let repo = fixture("sha256", true, "verify-cache")?;
    repo.git(&["pack-refs", "--all"]);
    let git = repo.0.join(".git");
    let dir = git.join("reftable");
    let list = dir.join("tables.list");
    let original = fs::read_to_string(&list)?;
    let store = fori_refs::Reftable::<Sha256>::new(&git);
    let name = RefName::new(b"refs/heads/side")?;
    let old = store.resolve(name)?.id.ok_or("missing side")?;
    repo.git(&["update-ref", "refs/heads/side", "HEAD"]);
    repo.git(&["pack-refs", "--all"]);
    let changed = fs::read_to_string(&list)?;
    assert_eq!((original.lines().count(), changed.lines().count()), (1, 1));
    fs::rename(dir.join(changed.trim_end()), dir.join(original.trim_end()))?;
    fs::write(&list, &original)?;
    let current = repo.git(&["rev-parse", "side"]);
    assert_ne!(old, Id::parse(current.trim_ascii())?);
    for (change, expected) in
        [(Change::Verify, Expected::Id(old)), (Change::Delete, Expected::Id(old)), (Change::Set(old), Expected::Any)]
    {
        let edits = [Edit { name, expected, change, follow: Follow::NoDeref, message: b"" }];
        let mut hook = Recorder::default();
        let result = store.prepare(Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: Some(&mut hook),
        });
        assert!(result.is_err(), "accepted stale {change:?}");
        drop(result);
        assert!(!hook.0.split(|&b| b == b'\n').any(|s| s == b"prepared"));
        assert!(!dir.join("tables.list.lock").exists());
    }
    assert_eq!(repo.git(&["rev-parse", "side"]), current);
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[cfg(unix)]
fn replace_table_input(path: &std::path::Path, peer: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let stamp = path.metadata()?;
    fs::copy(path, peer)?;
    fs::File::open(peer)?.set_modified(stamp.modified()?)?;
    fs::rename(peer, path)?;
    let replaced = path.metadata()?;
    assert_ne!(replaced.ino(), stamp.ino());
    assert_eq!(replaced.modified()?, stamp.modified()?);
    Ok(())
}

#[cfg(unix)]
fn table_image(
    roots: &[&std::path::Path],
    peer_lock: Option<&std::path::Path>,
) -> std::io::Result<std::collections::BTreeMap<PathBuf, (u64, Vec<u8>)>> {
    use std::os::unix::fs::MetadataExt;
    let mut files = std::collections::BTreeMap::new();
    for root in roots {
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if !path.ends_with("tables.list.lock") || peer_lock == Some(&path) {
                files.insert(path.clone(), (path.metadata()?.ino(), fs::read(path)?));
            }
        }
    }
    Ok(files)
}

#[cfg(unix)]
#[test]
fn prepared_verification_keeps_its_locked_stack() -> Test {
    let names = ["refs/heads/candidate", "refs/bisect/candidate"];
    for change in ["append", "list", "member", "lock", "edit", "unchanged"] {
        for targets in [&names[..0], &names[..1], &names[1..], &names[..]] {
            let repo = fixture("sha1", true, "verify-guard")?;
            repo.git(&["worktree", "add", "-qb", "topic", "linked"]);
            let common = repo.0.join(".git");
            let private = common.join("worktrees/linked");
            let store = fori_refs::Reftable::<Sha1>::with_common_dir(&private, &common);
            let dir = private.join("reftable");
            let list = dir.join("tables.list");
            let guard = dir.join("tables.list.lock");
            let member = dir.join(fs::read_to_string(&list)?.lines().next().ok_or("no private table")?);
            let id = Id::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?;
            let verify = Edit {
                name: RefName::new(b"refs/bisect/absent")?,
                expected: Expected::Missing,
                change: Change::Verify,
                follow: Follow::NoDeref,
                message: b"",
            };
            let mut edits = vec![verify];
            for name in targets {
                edits.push(Edit { name: RefName::new(name.as_bytes())?, change: Change::Set(id), ..verify });
            }
            let mut hook = Recorder::default();
            let prepared = store.prepare(Transaction {
                edits: &edits,
                committer: b"Test <test@example.org> 1700000000 +0000",
                logs: LogPolicy::Normal,
                hook: Some(&mut hook),
            })?;
            let saved = repo.0.join("saved");
            match change {
                "append" => {
                    fs::rename(&guard, &saved)?;
                    repo.git(&["-C", "linked", "update-ref", "refs/bisect/absent", "HEAD"]);
                    fs::rename(&saved, &guard)?;
                }
                "edit" => fs::write(&guard, b"peer")?,
                "unchanged" => (),
                _ => {
                    let path = match change {
                        "lock" => &guard,
                        "list" => &list,
                        _ => &member,
                    };
                    replace_table_input(path, &saved)?;
                }
            }
            let image = || table_image(&[&dir, &common.join("reftable")], (change == "lock").then_some(&guard));
            let before = image()?;
            let result = prepared.commit();
            assert_eq!(result.is_ok(), change == "unchanged", "{change} {targets:?}: {result:?}");
            assert_eq!(hook.0.split(|&b| b == b'\n').any(|s| s == b"committed"), result.is_ok());
            for name in &names {
                let expected = (targets.contains(name) && result.is_ok()).then_some(id);
                assert_eq!(store.resolve(RefName::new(name.as_bytes())?)?.id, expected);
            }
            if result.is_err() {
                assert_eq!(image()?, before);
            }
            assert_eq!(guard.exists(), change == "lock");
            assert!(!common.join("reftable/tables.list.lock").exists());
            repo.git(&["fsck", "--full", "--strict"]);
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn prepared_writers_recheck_inputs_before_installing_a_table() -> Test {
    for operation in ["update", "rename", "copy", "transfer", "log"] {
        for replace in ["member", "list", "none"] {
            let repo = fixture("sha1", true, "write-generation")?;
            let git = repo.0.join(".git");
            let dir = git.join("reftable");
            let list = dir.join("tables.list");
            let store = fori_refs::Reftable::<Sha1>::new(&git);
            let old = RefName::new(b"refs/heads/side")?;
            let new = RefName::new(b"refs/heads/moved")?;
            let id = store.resolve(old)?.id.ok_or("missing side")?;
            let source = Edit {
                name: old,
                expected: Expected::Id(id),
                change: if operation == "copy" { Change::Verify } else { Change::Delete },
                follow: Follow::NoDeref,
                message: b"move",
            };
            let edits = [source, Edit { name: new, expected: Expected::Missing, change: Change::Set(id), ..source }];
            let mut hook = Recorder::default();
            let tx = Transaction {
                edits: if operation == "log" { &[] } else { &edits },
                committer: b"Test <test@example.org> 1700000000 +0000",
                logs: LogPolicy::Normal,
                hook: Some(&mut hook),
            };
            let prepared = match operation {
                "update" => store.prepare(tx)?,
                "log" => store.prepare_log(tx, old, id, id, b"message")?,
                "transfer" => store.prepare_relocation(tx, fori_refs::Relocation::Transaction)?,
                _ => store.prepare_relocation(tx, fori_refs::Relocation::Branch)?,
            };
            if replace != "none" {
                let path = if replace == "list" {
                    list.clone()
                } else {
                    dir.join(fs::read_to_string(&list)?.lines().next().ok_or("no table")?)
                };
                replace_table_input(&path, &repo.0.join("peer"))?;
            }
            let image = || table_image(&[&dir], None);
            let before = image()?;
            let result = prepared.commit();
            let success = replace == "none";
            assert_eq!(result.is_ok(), success, "{operation} {replace}: {result:?}");
            assert!(!dir.join("tables.list.lock").exists());
            if !success {
                assert_eq!(image()?, before);
            }
            if matches!(operation, "copy" | "rename") {
                assert!(hook.0.is_empty());
            } else {
                assert_eq!(hook.0.split(|&b| b == b'\n').any(|s| s == b"committed"), success);
            }
            assert_eq!(store.resolve(old)?.id, (!success || matches!(operation, "copy" | "log")).then_some(id));
            assert_eq!(store.resolve(new)?.id, (success && operation != "log").then_some(id));
            if operation == "log" && success {
                assert_eq!(repo.git(&["reflog", "show", "-1", "--format=%gs", "side"]).trim_ascii(), b"message");
            }
            repo.git(&["fsck", "--full", "--strict"]);
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn replaced_list_lock_cannot_publish_a_prepared_stack() -> Test {
    let repo = fixture("sha1", true, "replaced-list")?;
    let git = repo.0.join(".git");
    let dir = git.join("reftable");
    let list = dir.join("tables.list");
    let lock = dir.join("tables.list.lock");
    let before = fs::read(&list)?;
    let store = fori_refs::Reftable::<Sha1>::new(git);
    let target = RefName::new(b"refs/heads/candidate")?;
    let edits = [Edit {
        name: target,
        expected: Expected::Any,
        change: Change::Set(Id::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?),
        follow: Follow::Dereference,
        message: b"candidate",
    }];
    let mut hook = Recorder::default();
    let prepared = store.prepare(Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: Some(&mut hook),
    })?;
    fs::rename(&lock, dir.join("displaced"))?;
    fs::write(&lock, b"peer")?;
    assert!(prepared.commit().is_err());
    assert_eq!(fs::read(lock)?, b"peer");
    assert_eq!(fs::read(list)?, before);
    assert!(store.resolve(target)?.id.is_none());
    assert!(!hook.0.split(|b| *b == b'\n').any(|line| line == b"committed"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn empty_reftable_transaction_runs_hooks_without_locking_the_stack() -> Test {
    let repo = fixture("sha1", true, "empty-transaction")?;
    let git_dir = repo.0.join(".git");
    let dir = git_dir.join("reftable");
    let store = fori_refs::Reftable::<Sha1>::new(&git_dir);
    let lock = dir.join("tables.list.lock");
    let before = fs::read(dir.join("tables.list"))?;
    for foreign in [false, true] {
        if foreign {
            fs::write(&lock, b"other writer")?;
        }
        let mut hook = Recorder::default();
        let prepared = store.prepare(Transaction {
            edits: &[],
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: Some(&mut hook),
        })?;
        assert_eq!(lock.try_exists()?, foreign);
        prepared.commit()?;
        assert_eq!(hook.0, b"preparing\nprepared\ncommitted\n");
        assert_eq!(fs::read(dir.join("tables.list"))?, before);
        if foreign {
            assert_eq!(fs::read(&lock)?, b"other writer");
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn folding_directory_conflict_is_rejected_before_commit() -> Test {
    let repo = fixture("sha1", false, "folding-directory")?;
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let id = store.resolve(RefName::new(b"HEAD")?)?.id.ok_or("missing test ref")?;
    let parent = RefName::new(b"refs/heads/Foo")?;
    let child = RefName::new(b"refs/heads/foo/bar")?;
    let other = RefName::new(b"refs/heads/other")?;
    let edits = [parent, child, other].map(|name| Edit {
        name,
        expected: Expected::Missing,
        change: Change::Set(id),
        follow: Follow::NoDeref,
        message: b"fetch",
    });
    let tx = Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: None,
    };
    let (prepared, rejected) = store.prepare_partial(tx)?;
    let folds = root.join("refs/heads/Foo").is_dir();
    if folds {
        assert_eq!(rejected, [fori_refs::Rejection::NameConflict(parent.as_bytes().to_vec())]);
    } else {
        assert!(rejected.is_empty());
    }
    assert!(root.join("refs/heads/foo/bar.lock").is_file());
    prepared.commit()?;
    assert_eq!(store.resolve(parent)?.id, (!folds).then_some(id));
    assert_eq!(store.resolve(child)?.id, Some(id));
    assert_eq!(store.resolve(other)?.id, Some(id));
    assert_eq!(root.join("logs/refs/heads/Foo").is_file(), !folds);
    Ok(())
}

#[cfg(unix)]
#[test]
fn branch_alias_moves_the_log_under_one_reference_lock() -> Test {
    let repo = fixture("sha1", false, "alias-move")?;
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    for (old, new, direct) in [
        ("Topic", "topic", false),
        ("caf\u{e9}", "cafe\u{301}", false),
        ("Release", "release", true),
        ("r\u{e9}sum\u{e9}", "re\u{301}sume\u{301}", true),
    ] {
        repo.git(&["branch", old]);
        let src = format!("refs/heads/{old}");
        let dst = format!("refs/heads/{new}");
        let source = RefName::new(src.as_bytes())?;
        let dest = RefName::new(dst.as_bytes())?;
        let id = store.resolve(source)?.id.ok_or("missing source")?;
        let expected = store
            .resolve(dest)?
            .id
            .map_or(Expected::Missing, |id| if direct { Expected::Direct(id) } else { Expected::Id(id) });
        let log = fs::read(root.join("logs").join(&src))?;
        let edits = [
            Edit {
                name: source,
                expected: Expected::Id(id),
                change: Change::Delete,
                follow: Follow::NoDeref,
                message: b"rename",
            },
            Edit { name: dest, expected, change: Change::Set(id), follow: Follow::NoDeref, message: b"rename" },
        ];
        let tx = || Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: None,
        };
        let prepare = || store.prepare_relocation(tx(), fori_refs::Relocation::Branch);
        let prepared = prepare()?;
        assert!(root.join(format!("{dst}.lock")).is_file());
        prepared.abort();
        assert_eq!(fs::read(root.join("logs").join(&src))?, log);
        prepare()?.commit()?;
        for dir in ["refs/heads", "logs/refs/heads"] {
            assert!(fs::read_dir(root.join(dir))?.flatten().any(|entry| entry.file_name() == new));
        }
        let moved = fs::read(root.join("logs").join(&dst))?;
        assert!(moved.starts_with(&log) && moved.ends_with(b"\trename\n"));
        assert_eq!(store.resolve(dest)?.id, Some(id));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn partial_fetch_keeps_locked_rows_in_every_phase() -> Test {
    for case in ["one-locked", "all-locked", "name-conflict", "child-lock"] {
        let both = case == "all-locked";
        let repo = fixture("sha1", false, case)?;
        let root = repo.0.join(".git");
        let store = Files::<Sha1>::new(&root, &root);
        let dir = root.join("refs/remotes/o");
        fs::create_dir_all(&dir)?;
        let main = RefName::new(b"refs/remotes/o/main")?;
        let topic = RefName::new(b"refs/remotes/o/topic")?;
        let id = store.resolve(RefName::new(b"HEAD")?)?.id.ok_or("missing test ref")?;
        let child = dir.join(if case == "child-lock" { "main/random.lock" } else { "main/file" });
        let mut held = if matches!(case, "name-conflict" | "child-lock") {
            fs::create_dir(dir.join("main"))?;
            fs::write(&child, format!("{id}\n"))?;
            Vec::new()
        } else {
            vec![dir.join("main.lock")]
        };
        if both {
            held.push(dir.join("topic.lock"));
        }
        for path in &held {
            fs::write(path, b"other writer")?;
        }
        let edits = [main, topic].map(|name| Edit {
            name,
            expected: Expected::Missing,
            change: Change::Set(id),
            follow: Follow::NoDeref,
            message: b"fetch",
        });
        let mut hook = Recorder::default();
        let tx = Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: Some(&mut hook),
        };
        let (prepared, locked) = store.prepare_partial(tx)?;
        if matches!(case, "name-conflict" | "child-lock") {
            assert_eq!(locked, [fori_refs::Rejection::NameConflict(main.as_bytes().to_vec())]);
            assert_eq!(fs::read_to_string(child)?, format!("{id}\n"));
        } else {
            assert_eq!(locked, held.iter().cloned().map(fori_refs::Rejection::Locked).collect::<Vec<_>>());
        }
        assert!(dir.join("topic.lock").is_file());
        assert!(store.read(topic)?.is_none());
        prepared.commit()?;
        let null = Id::<Sha1>::null();
        let lines = format!("{null} {id} refs/remotes/o/main\n{null} {id} refs/remotes/o/topic\n");
        assert_eq!(hook.0, format!("preparing\n{lines}prepared\n{lines}committed\n{lines}").as_bytes());
        assert!(store.read(main)?.is_none());
        assert_eq!(store.resolve(topic)?.id, (!both).then_some(id));
        for path in held {
            assert_eq!(fs::read(path)?, b"other writer");
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn expiry_keeps_symbolic_and_target_logs_separate() -> Test {
    for tables in [false, true] {
        let repo = fixture("sha1", tables, "alias-log")?;
        repo.git(&["symbolic-ref", "-m", "symbolic", "refs/heads/alias", "refs/heads/main"]);
        let dir = repo.0.join(".git");
        let store: Box<dyn RefStore<Sha1>> =
            if tables { Box::new(fori_refs::Reftable::new(&dir)) } else { Box::new(Files::new(&dir, &dir)) };
        let alias = RefName::new(b"refs/heads/alias")?;
        let main = RefName::new(b"refs/heads/main")?;
        let symbolic = store.reflog(alias)?;
        let direct = store.reflog(main)?;
        assert_eq!(symbolic.entries().next().map(|e| e.message), Some(b"symbolic".as_slice()));
        store.prune_log(alias, fori_refs::LogCut::Before(0), false)?;
        repo.git(&["pack-refs", "--all"]);
        assert!(store.reflog(alias)?.entries().eq(symbolic.entries()));
        assert!(store.reflog(main)?.entries().eq(direct.entries()));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn checked_log_roots() -> Test {
    for tables in [false, true] {
        let repo = fixture("sha1", tables, "log-roots")?;
        let dir = repo.0.join(".git");
        let refs: Box<dyn RefStore<Sha1>> = if tables {
            Box::new(fori_refs::Reftable::new(&dir))
        } else {
            let logs = dir.join("logs/refs/heads");
            fs::copy(logs.join("main"), logs.join("orphan"))?;
            fs::write(logs.join("held.lock"), b"in progress")?;
            Box::new(Files::new(&dir, &dir))
        };
        let names = refs.reflog_names()?;
        assert_eq!([names.join(&b'\n'), vec![b'\n']].concat(), repo.git(&["reflog", "list"]));
        for name in names {
            let name = RefName::new(&name)?;
            assert!(refs.reflog_exists(name)?);
            let log = refs.reflog(name)?;
            let entries = log.checked_entries().collect::<fori_core::Result<Vec<_>>>()?;
            assert!(!entries.is_empty());
            assert!(entries.into_iter().eq(log.entries()));
        }
        if !tables {
            let path = dir.join("logs/refs/heads/orphan");
            let mut bytes = fs::read(&path)?;
            bytes.extend_from_slice(b"damaged\ntruncated");
            fs::write(path, bytes)?;
            let log = refs.reflog(RefName::new(b"refs/heads/orphan")?)?;
            assert_eq!(log.checked_entries().filter(Result::is_err).count(), 2);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn recording_hook(git: &Repo) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let hook = git.0.join(".git/hooks/reference-transaction");
    fs::write(&hook, b"#!/bin/sh\n{ echo \"$1\"; while IFS= read -r line; do echo \"$line\"; done; } >>.git/events\n")?;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))?;
    Ok(hook)
}

#[cfg(unix)]
fn writes<H: HashKind>(algo: &str, tables: bool) -> Test {
    let ours = fixture(algo, tables, "ours")?;
    let git = fixture(algo, tables, "git")?;
    let hook = recording_hook(&git)?;
    let dir = ours.0.join(".git");
    let timeout = fori_refs::LockTimeout::from_millis(1000)?;
    let store = Files::<H>::new(&dir, &dir).with_lock_timeouts(timeout, timeout);
    let stack = fori_refs::Reftable::<H>::new(&dir).with_lock_timeout(timeout);
    if tables {
        let edits = [Edit {
            name: RefName::new(b"refs/heads/notyet")?,
            change: Change::Verify,
            expected: Expected::Missing,
            follow: Follow::Dereference,
            message: b"",
        }];
        let verify = || Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: None,
        };
        let lock = dir.join("reftable/tables.list.lock");
        let held = stack.prepare(verify())?;
        assert!(lock.is_file());
        let immediate = fori_refs::Reftable::<H>::new(&dir).with_lock_timeout(fori_refs::LockTimeout::from_millis(0)?);
        assert!(immediate.prepare(verify()).is_err());
        drop(held);
        assert!(!lock.exists());
        stack.prepare(verify())?.commit()?;
        assert!(!lock.exists());
    }
    if !tables {
        fs::create_dir_all(dir.join("refs/heads/topic/a/old"))?;
        fs::create_dir_all(dir.join("logs/refs/heads/topic/a/old"))?;
    }
    let first = Id::<H>::parse(ours.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    let second = Id::<H>::parse(ours.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let mut recorder = Recorder::default();
    let backend: &dyn RefStore<H> = if tables { &stack } else { &store };
    let list = dir.join("reftable/tables.list");
    let path = if tables { list.clone() } else { dir.join("HEAD") };
    let busy = fori_core::Lock::take(&path, fori_core::FileMode::Normal)?;
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(120));
        drop(busy);
    });
    let update = [Edit {
        name: RefName::new(b"HEAD")?,
        expected: Expected::Id(second),
        change: Change::Set(first),
        follow: Follow::Dereference,
        message: b"discard",
    }];
    let prepared = backend.prepare(Transaction {
        edits: &update,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: None,
    })?;
    release.join().map_err(|_| "release thread failed")?;
    if tables {
        assert_eq!(fs::metadata(dir.join("reftable/tables.list.lock"))?.len(), 0);
        let count = fs::read_to_string(&list)?.lines().count();
        assert_eq!(fs::read_dir(dir.join("reftable"))?.count(), count + 2);
    }
    drop(prepared);
    assert_eq!(backend.resolve(RefName::new(b"HEAD")?)?.id, Some(second));
    let before = fs::read(&list).ok();
    let cleanup = [Edit {
        name: RefName::new(b"AUTO_MERGE")?,
        change: Change::Delete,
        expected: Expected::Any,
        follow: Follow::NoDeref,
        message: b"",
    }];
    backend
        .prepare(Transaction {
            edits: &cleanup,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: Some(&mut recorder),
        })?
        .commit()?;
    git.git(&["update-ref", "--no-deref", "-d", "AUTO_MERGE"]);
    assert_eq!(before, fs::read(&list).ok());
    assert_eq!(recorder.0, fs::read(git.0.join(".git/events"))?);
    let mut edits = vec![
        ("HEAD", Change::Set(first), Expected::Id(second)),
        ("refs/heads/main", Change::Set(second), Expected::Id(first)),
        ("refs/heads/topic/a", Change::Set(second), Expected::Missing),
        ("refs/heads/topic/a", Change::Delete, Expected::Any),
        ("refs/heads/side", Change::Delete, Expected::Any),
    ];
    edits.extend([
        ("HEAD", Change::Set(second), Expected::Any),
        ("refs/heads/main", Change::Set(second), Expected::Any),
    ]);
    for (name, change, expected) in edits {
        let message = "  test\t  this\nnow  ";
        let edit = Edit {
            name: RefName::new(name.as_bytes())?,
            change,
            expected,
            follow: Follow::Dereference,
            message: message.as_bytes(),
        };
        let edits = [edit];
        let tx = Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: Some(&mut recorder),
        };
        if tables {
            stack.prepare(tx)?.commit()?;
        } else {
            store.prepare(tx)?.commit()?;
        }
        if let Change::Set(id) = change
            && expected == Expected::Any
        {
            git.git(&["update-ref", "-m", message, name, id.hex().as_str()]);
        } else if let Change::Set(id) = change {
            let old = if let Expected::Id(id) = expected { id } else { Id::null() };
            git.git(&["update-ref", "-m", message, name, id.hex().as_str(), old.hex().as_str()]);
        } else {
            git.git(&["update-ref", "-d", name]);
        }
        let events = fs::read(git.0.join(".git/events"))?;
        assert_eq!(String::from_utf8_lossy(&recorder.0), String::from_utf8_lossy(&events));
        for args in [&["for-each-ref"][..], &["reflog", "show", "--all", "--format=%H %gs"]] {
            assert_eq!(ours.git(args), git.git(args));
        }
        if tables {
            continue;
        }
        for log in ["logs/HEAD", "logs/refs/heads/main"] {
            assert_eq!(fs::read(dir.join(log))?, fs::read(git.0.join(".git").join(log))?);
        }
    }
    transactions::batches(backend, &git, first, &mut recorder)?;
    transactions::policies(backend, &ours, &git, first, second, &mut recorder)?;
    transactions::refusals(backend, &git, first, recorder)?;
    fs::remove_file(hook)?;
    if tables {
        stack.pack_refs()?;
        assert_eq!(fs::read_to_string(dir.join("reftable/tables.list"))?.lines().count(), 1);
    } else {
        store.pack_refs(|_| Ok(None))?;
        assert!(!dir.join("refs/heads/main").exists());
    }
    git.git(&["pack-refs", "--all"]);
    for args in [&["for-each-ref"][..], &["reflog", "show", "--all", "--format=%H %gs"], &["refs", "verify"], &["fsck"]]
    {
        assert_eq!(ours.git(args), git.git(args));
    }
    transactions::race(backend, &ours, first, second)?;
    let storage = if tables { "reftable" } else { "files" };
    eprintln!(
        "{algo}-{storage}: Git transcript matched for create/update/verify/delete, conflicts, symrefs, no-deref and both hook vetoes; reflogs, packing, refs verify, fsck and concurrent writers passed"
    );
    Ok(())
}
#[cfg(unix)]
#[test]
fn upstream_writes_files_sha1() -> Test {
    writes::<Sha1>("sha1", false)
}
#[cfg(unix)]
#[test]
fn upstream_writes_files_sha256() -> Test {
    writes::<Sha256>("sha256", false)
}
#[cfg(unix)]
#[test]
fn upstream_writes_reftable_sha1() -> Test {
    writes::<Sha1>("sha1", true)
}
#[cfg(unix)]
#[test]
fn upstream_writes_reftable_sha256() -> Test {
    writes::<Sha256>("sha256", true)
}

fn first_table<H: HashKind>(algo: &str) -> Test {
    let path = std::env::temp_dir().join(format!("fori-first-table-{}-{algo}", std::process::id()));
    fs::create_dir(&path)?;
    let repo = Repo(path);
    repo.git(&["init", "-b", "main", "--ref-format=reftable", &format!("--object-format={algo}")]);
    repo.git(&["commit", "--allow-empty", "-m", "first"]);
    let upstream = repo.0.join(".git/reftable");
    let shadow = repo.0.join("shadow/reftable");
    fs::create_dir_all(&shadow)?;
    for file in fs::read_dir(&upstream)? {
        let file = file?;
        fs::copy(file.path(), shadow.join(file.file_name()))?;
    }
    let old = Id::<H>::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    repo.git(&["commit", "--allow-empty", "-m", "second"]);
    let new = Id::<H>::parse(repo.git(&["rev-parse", "HEAD"]).trim_ascii())?;
    let candidate = fori_refs::Reftable::<H>::new(repo.0.join("shadow"));
    let edits = [Edit {
        name: RefName::new(b"HEAD")?,
        change: Change::Set(new),
        expected: Expected::Id(old),
        follow: Follow::Dereference,
        message: b"commit: second",
    }];
    candidate
        .prepare(Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: None,
        })?
        .commit()?;
    let files = |path: &std::path::Path| -> std::io::Result<Vec<Vec<u8>>> {
        fs::read_to_string(path.join("tables.list"))?.lines().map(|name| fs::read(path.join(name))).collect()
    };
    let actual = files(&shadow)?;
    let expected = files(&upstream)?;
    assert_eq!(actual.len(), expected.len());
    for (a, b) in actual.iter().zip(expected) {
        let offset = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        assert!(a == &b, "{algo} table differs at byte {offset}, lengths {} and {}", a.len(), b.len());
    }
    Ok(())
}

#[test]
fn upstream_first_table_bytes() -> Test {
    first_table::<Sha1>("sha1")?;
    first_table::<Sha256>("sha256")
}

fn tables<H: HashKind>(algo: &str) -> Test {
    let path = std::env::temp_dir().join(format!("fori-tables-{}-{algo}", std::process::id()));
    fs::create_dir(&path)?;
    let repo = Repo(path);
    repo.git(&["init", "-b", "main", "--ref-format=reftable", &format!("--object-format={algo}")]);
    let store = fori_refs::Reftable::<H>::new(repo.0.join(".git"));
    let head = RefName::new(b"HEAD")?;
    assert_eq!(store.read(head)?, Some(Target::Symbolic(repo.git(&["symbolic-ref", "HEAD"]).trim_ascii().to_vec())));
    assert!(store.resolve(head)?.id.is_none());
    for args in [
        &["commit", "--allow-empty", "-m", "one"][..],
        &["branch", "side"],
        &["tag", "-a", "v1", "-m", "release"],
        &["commit", "--allow-empty", "-m", "two"],
        &["branch", "-d", "side"],
        &["pack-refs", "--all"],
    ] {
        repo.git(args);
        let actual = listing(&store, b"refs/", true)?;
        assert_eq!(actual, repo.git(&["for-each-ref", "--format=%(refname) %(objectname)"]));
        let mut log = Vec::new();
        for entry in store.reflog(head)?.entries().rev() {
            log.extend_from_slice(entry.new.hex().as_bytes());
            log.push(b' ');
            log.extend_from_slice(entry.message);
            log.push(b'\n');
        }
        assert_eq!(log, repo.git(&["reflog", "--format=%H %gs", "HEAD"]));
    }
    let id = store.resolve(head)?.id.ok_or("missing tip")?;
    repo.git(&["worktree", "add", "-b", "linked-tip", "linked"]);
    let root = repo.0.join(".git");
    let linked = fori_refs::Reftable::<H>::with_common_dir(root.join("worktrees/linked"), &root);
    repo.git(&["-C", "linked", "update-ref", "refs/worktree/local", "HEAD"]);
    assert_eq!(linked.resolve(head)?.id, Some(id));
    assert_eq!(listing(&linked, b"refs/worktree/", false)?, b"refs/worktree/local\n");
    assert!(listing(&store, b"refs/worktree/", false)?.is_empty());
    let first = Id::parse(repo.git(&["rev-parse", "HEAD^"]).trim_ascii())?;
    let edits = [Edit {
        name: head,
        expected: Expected::Id(id),
        change: Change::Set(first),
        follow: Follow::Dereference,
        message: b"linked update",
    }];
    linked
        .prepare(Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: None,
        })?
        .commit()?;
    assert_eq!(repo.git(&["-C", "linked", "rev-parse", "HEAD"]).trim_ascii(), first.hex().as_bytes());
    assert_eq!(repo.git(&["-C", "linked", "reflog", "-1", "--format=%gs"]).trim_ascii(), b"linked update");
    assert_eq!(linked.resolve(RefName::new(b"main-worktree/HEAD")?)?.id, Some(id));
    assert_eq!(store.resolve(RefName::new(b"worktrees/linked/HEAD")?)?.id, Some(first));
    assert_eq!(store.reflog(RefName::new(b"refs/heads/linked-tip")?)?.at_index(0), Some(first));
    assert_eq!(linked.reflog(head)?.at_index(0), Some(first));
    let names: Vec<_> = (0..900).map(|i| format!("refs/heads/batch/{i:04}")).collect();
    let edits = names
        .iter()
        .map(|name| -> fori_core::Result<_> {
            Ok(Edit {
                name: RefName::new(name.as_bytes())?,
                change: Change::Set(id),
                expected: Expected::Missing,
                follow: Follow::Dereference,
                message: b"batch",
            })
        })
        .collect::<fori_core::Result<Vec<_>>>()?;
    store
        .prepare(Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Normal,
            hook: None,
        })?
        .commit()?;
    let tip = format!("{}\n", id.hex().as_str());
    for name in ["refs/heads/batch/0000", "refs/heads/batch/0450", "refs/heads/batch/0899"] {
        assert_eq!(repo.git(&["rev-parse", name]), tip.as_bytes());
        assert_eq!(repo.git(&["reflog", "--format=%H", name]), tip.as_bytes());
    }
    repo.git(&["refs", "verify"]);
    let upstream = repo.git(&["for-each-ref", "--format=%(refname)", "refs/heads/batch"]);
    assert_eq!(upstream, format!("{}\n", names.join("\n")).as_bytes());
    repo.git(&["branch", "another"]);
    repo.git(&["pack-refs", "--all"]);
    assert_eq!(
        listing(&store, b"refs/heads/batch/", true)?,
        repo.git(&["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads/batch/"])
    );
    assert_eq!(store.reflog(RefName::new(b"refs/heads/batch/0899")?)?.at_index(0), Some(id));
    eprintln!(
        "{algo}-reftable: symbolic-ref, ordered for-each-ref, HEAD reflog, linked/common reads and writes, 900-ref indexed batch, Git pack-refs and live stack reload matched"
    );
    Ok(())
}

#[test]
fn upstream_tables() -> Test {
    tables::<Sha1>("sha1")?;
    tables::<Sha256>("sha256")
}

fn compare<H: HashKind>(algo: &str) -> Test {
    let path = std::env::temp_dir().join(format!("fori-files-{}-{algo}", std::process::id()));
    fs::create_dir(&path)?;
    let repo = Repo(path);
    repo.git(&["init", "-b", "main", "--ref-format=files", &format!("--object-format={algo}")]);
    repo.git(&["commit", "--allow-empty", "-m", "first"]);
    repo.git(&["tag", "-a", "v1", "-m", "release"]);
    repo.git(&["branch", "side"]);
    repo.git(&["pack-refs", "--all"]);
    repo.git(&["commit", "--allow-empty", "-m", "second"]);
    repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
    let common = repo.0.join(".git");
    let store = Files::<H>::new(&common, &common);
    let head = RefName::new(b"HEAD")?;
    let log = store.reflog(head)?;
    let mut reflog = Vec::new();
    for entry in log.entries().rev() {
        reflog.extend_from_slice(entry.new.hex().as_bytes());
        reflog.push(b' ');
        reflog.extend_from_slice(entry.message);
        reflog.push(b'\n');
    }
    assert_eq!(reflog, repo.git(&["reflog", "--format=%H %gs", "HEAD"]));
    assert_eq!(log.at_index(1), Some(Id::parse(repo.git(&["rev-parse", "HEAD@{1}"]).trim_ascii())?));
    let latest = log.entries().next_back().ok_or("empty log")?;
    assert_eq!(
        log.at_time(latest.timestamp),
        Some(Id::parse(repo.git(&["rev-parse", &format!("HEAD@{{{}}}", latest.timestamp)]).trim_ascii())?)
    );
    assert_eq!(store.read(head)?, Some(Target::Symbolic(repo.git(&["symbolic-ref", "HEAD"]).trim_ascii().to_vec())));
    let actual = listing(&store, b"refs/", true)?;
    assert_eq!(actual, repo.git(&["for-each-ref", "--format=%(refname) %(objectname)"]));
    repo.git(&["worktree", "add", "linked", "side"]);
    let linked = Files::<H>::new(common.join("worktrees/linked"), &common);
    assert_eq!(
        linked.resolve(head)?.id,
        Some(Id::parse(repo.git(&["-C", "linked", "rev-parse", "HEAD"]).trim_ascii())?)
    );
    let peeled = Id::<H>::parse(repo.git(&["rev-parse", "v1^{}"]).trim_ascii())?;
    assert_eq!(store.resolve(RefName::new(b"refs/tags/v1")?)?.peel, fori_refs::Peel::Peeled(peeled));
    let mut previous = "refs/heads/main".to_owned();
    for i in 1..=5 {
        let next = format!("refs/heads/depth{i}");
        fs::write(common.join(&next), format!("ref: {previous}\n"))?;
        let expected = repo.command(&["rev-parse", "--verify", &next]).output()?;
        let actual = store.resolve(RefName::new(next.as_bytes())?);
        assert_eq!(actual.is_ok(), expected.status.success());
        if let Ok(tip) = actual {
            assert_eq!(tip.id, Some(Id::parse(expected.stdout.trim_ascii())?));
        }
        previous = next;
    }
    fs::write(common.join("refs/heads/dangling"), b"ref: refs/heads/absent\n")?;
    fs::write(common.join("refs/heads/side"), b"broken")?;
    assert!(store.read(RefName::new(b"refs/heads/side")?).is_err());
    assert!(listing(&store, b"refs/heads/side", false)?.is_empty());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("refs/heads/main", common.join("refs/heads/link"))?;
        assert_eq!(store.resolve(RefName::new(b"refs/heads/link")?)?, store.resolve(head)?);
    }
    fs::write(common.join("refs/heads/loop"), b"ref: refs/heads/loop\n")?;
    assert!(store.resolve(RefName::new(b"refs/heads/loop")?).is_err());
    let actual = listing(&store, b"refs/heads/", false)?;
    assert_eq!(actual, repo.git(&["for-each-ref", "--format=%(refname)", "refs/heads/"]));
    eprintln!(
        "{algo}-files: symbolic-ref, ordered for-each-ref, HEAD reflog index/time, linked HEAD, peeled tag, loose overrides, 4/5-hop boundary, symlink lookup and broken/dangling scan matched"
    );
    Ok(())
}

#[test]
fn files_sha1() -> Test {
    compare::<Sha1>("sha1")
}
#[test]
fn files_sha256() -> Test {
    compare::<Sha256>("sha256")
}

#[cfg(unix)]
#[test]
fn deleting_a_packed_ref_keeps_its_loose_directory() -> Test {
    let repo = fixture("sha1", false, "packed-directory")?;
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let name = RefName::new(b"refs/heads/side")?;
    let id = store.resolve(name)?.id.ok_or("missing packed ref")?;
    fs::create_dir(root.join("refs/heads/side"))?;
    let child = root.join("refs/heads/side/child");
    fs::write(&child, id.hex().as_bytes())?;
    let edits =
        [Edit { name, change: Change::Delete, expected: Expected::Id(id), follow: Follow::NoDeref, message: b"" }];
    store
        .prepare(Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Existing,
            hook: None,
        })?
        .commit()?;
    assert_eq!(store.resolve(name)?.id, None);
    assert_eq!(fs::read(child)?, id.hex().as_bytes());
    Ok(())
}

#[cfg(unix)]
#[test]
fn packing_keeps_loose_refs_when_their_coverage_changes() -> Test {
    struct Replace {
        target: PathBuf,
        bytes: Vec<u8>,
        prepared: usize,
    }
    impl TransactionHook for Replace {
        fn run(&mut self, phase: Phase, _: &[u8]) -> fori_core::Result<()> {
            if matches!(phase, Phase::Prepared) {
                self.prepared += 1;
                if self.prepared == 2 {
                    fs::write(&self.target, &self.bytes)
                        .map_err(|e| fori_core::Error::io("change prune coverage", &self.target, e))?;
                }
            }
            Ok(())
        }
    }
    for linked in [false, true] {
        let repo = fixture("sha1", false, if linked { "linked-prune" } else { "packed-prune" })?;
        let root = repo.0.join(".git");
        let store = Files::<Sha1>::new(&root, &root);
        let loose = root.join("refs/heads/main");
        let peer = repo.git(&["rev-parse", "main^"]);
        let target = if linked {
            let target = root.join("referent");
            fs::rename(&loose, &target)?;
            std::os::unix::fs::symlink(&target, &loose)?;
            target
        } else {
            root.join("packed-refs")
        };
        let mut hook = Replace { target, bytes: if linked { peer } else { Vec::new() }, prepared: 0 };
        store.pack_with_hook(true, |key| key == b"refs/heads/main", |_| Ok(None), Some(&mut hook))?;
        assert_eq!(hook.prepared, 2);
        assert!(loose.exists(), "loose ref lost with linked={linked}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn dropping_a_missing_reflog_does_not_take_its_lock() -> Test {
    let repo = fixture("sha1", false, "missing-log-lock")?;
    let root = repo.0.join(".git");
    let lock = root.join("logs/refs/heads/missing.lock");
    fs::write(&lock, b"peer")?;
    let store = Files::<Sha1>::new(&root, &root);
    store.prune_log(RefName::new(b"refs/heads/missing")?, fori_refs::LogCut::Drop, false)?;
    assert_eq!(fs::read(lock)?, b"peer");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_reservation_replaced_by_the_packed_hook_keeps_the_loose_reference() -> Test {
    struct Replace(PathBuf);
    impl TransactionHook for Replace {
        fn run(&mut self, phase: Phase, _: &[u8]) -> fori_core::Result<()> {
            // The packed rewrite reports before the loose file is removed.
            if matches!(phase, Phase::Committed) && self.0.exists() {
                let fail = |e| fori_core::Error::io("replace", &self.0, e);
                fs::remove_file(&self.0).map_err(fail)?;
                fs::write(&self.0, b"peer").map_err(fail)?;
            }
            Ok(())
        }
    }
    let repo = fixture("sha1", false, "replaced-by-hook")?;
    repo.git(&["branch", "gone"]);
    repo.git(&["pack-refs", "--all"]);
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let name = RefName::new(b"refs/heads/gone")?;
    let id = store.resolve(name)?.id.ok_or("missing test ref")?;
    fs::write(root.join("refs/heads/gone"), [id.hex().as_bytes(), b"\n"].concat())?;
    let edits = [Edit { name, change: Change::Delete, expected: Expected::Any, follow: Follow::NoDeref, message: b"" }];
    let mut hook = Replace(root.join("refs/heads/gone.lock"));
    let tx = Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Existing,
        hook: Some(&mut hook),
    };
    assert!(store.prepare(tx)?.commit().is_err());
    assert!(root.join("refs/heads/gone").exists());
    assert_eq!(fs::read(root.join("refs/heads/gone.lock"))?, b"peer");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_replaced_reservation_publishes_and_deletes_nothing() -> Test {
    let repo = fixture("sha1", false, "replaced-reservation")?;
    repo.git(&["branch", "kept"]);
    repo.git(&["branch", "gone"]);
    repo.git(&["pack-refs", "--all"]);
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let main = RefName::new(b"refs/heads/main")?;
    let side = RefName::new(b"refs/heads/kept")?;
    let gone = RefName::new(b"refs/heads/gone")?;
    let old = store.resolve(main)?.id.ok_or("missing test ref")?;
    let tree = String::from_utf8(repo.git(&["write-tree"]))?;
    let new = Id::<Sha1>::parse(repo.git(&["commit-tree", "-m", "next", tree.trim()]).trim_ascii())?;
    let edit = |name, change| Edit { name, change, expected: Expected::Any, follow: Follow::NoDeref, message: b"" };
    let edits = [edit(main, Change::Set(new)), edit(side, Change::Verify), edit(gone, Change::Delete)];
    for lock in ["refs/heads/kept.lock", "refs/heads/gone.lock", "packed-refs.lock"] {
        let tx = Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Existing,
            hook: None,
        };
        let prepared = store.prepare(tx)?;
        let path = root.join(lock);
        fs::remove_file(&path)?;
        fs::write(&path, b"peer")?;
        assert!(prepared.commit().is_err(), "{lock}");
        assert_eq!(fs::read(&path)?, b"peer", "{lock}");
        fs::remove_file(path)?;
        for name in [main, side, gone] {
            assert_eq!(store.resolve(name)?.id, Some(old), "{lock}");
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_forced_rename_keeps_a_reflog_replaced_since_it_was_prepared() -> Test {
    let repo = fixture("sha1", false, "replaced-reflog")?;
    repo.git(&["branch", "old"]);
    repo.git(&["branch", "new"]);
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let old = RefName::new(b"refs/heads/old")?;
    let new = RefName::new(b"refs/heads/new")?;
    let id = store.resolve(old)?.id.ok_or("missing test ref")?;
    let edit =
        |name, change| Edit { name, change, expected: Expected::Any, follow: Follow::NoDeref, message: b"rename" };
    let edits = [
        Edit { expected: Expected::Id(id), ..edit(old, Change::Delete) },
        Edit { expected: Expected::Id(id), ..edit(new, Change::Set(id)) },
    ];
    let tx = Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Existing,
        hook: None,
    };
    let prepared = store.prepare_relocation(tx, fori_refs::Relocation::Branch)?;
    let log = root.join("logs/refs/heads/new");
    fs::remove_file(&log)?;
    fs::write(&log, b"peer")?;
    assert!(prepared.commit().is_err());
    assert_eq!(fs::read(&log)?, b"peer");
    assert_eq!(store.resolve(old)?.id, Some(id));
    Ok(())
}

// An input changed after preparation must stop every publication.
#[cfg(unix)]
#[test]
fn a_rewrite_rechecks_packed_refs_before_publication() -> Test {
    let repo = fixture("sha1", false, "rewrite-packed")?;
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let branch = RefName::new(b"refs/heads/side")?;
    let backup = RefName::new(b"refs/original/refs/heads/side")?;
    let old = store.resolve(branch)?.id.ok_or("missing side")?;
    let new = store.resolve(RefName::new(b"refs/heads/main")?)?.id.ok_or("missing main")?;
    let edits = [
        Edit {
            name: backup,
            expected: Expected::Missing,
            change: Change::Set(old),
            follow: Follow::NoDeref,
            message: b"filter-branch: backup",
        },
        Edit {
            name: branch,
            expected: Expected::Direct(old),
            change: Change::Set(new),
            follow: Follow::NoDeref,
            message: b"filter-branch: rewrite",
        },
    ];
    let prepared = store.prepare(Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: None,
    })?;
    let packed = root.join("packed-refs");
    let bytes = fs::read(&packed)?;
    fs::remove_file(&packed)?;
    fs::write(&packed, bytes)?;
    assert!(prepared.commit().is_err());
    assert_eq!(store.resolve(branch)?.id, Some(old));
    assert_eq!(store.resolve(backup)?.id, None);
    Ok(())
}

// Git's reflog expiry holds <log>.lock: a deletion that rewrites packed refs must not remove a log under it.
#[cfg(unix)]
#[test]
fn deleting_packed_refs_keeps_every_log_if_one_is_locked() -> Test {
    let repo = fixture("sha1", false, "locked-log")?;
    repo.git(&["branch", "other"]);
    repo.git(&["pack-refs", "--all"]);
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let names = [RefName::new(b"refs/heads/other")?, RefName::new(b"refs/heads/side")?];
    let edits = names.map(|name| Edit {
        name,
        change: Change::Delete,
        expected: Expected::Any,
        follow: Follow::NoDeref,
        message: b"",
    });
    let lock = root.join("logs/refs/heads/side.lock");
    fs::write(&lock, b"peer")?;
    let result = store
        .prepare(Transaction {
            edits: &edits,
            committer: b"Test <test@example.org> 1700000000 +0000",
            logs: LogPolicy::Existing,
            hook: None,
        })
        .and_then(|prepared| prepared.commit());
    assert!(result.is_err());
    assert_eq!(fs::read(lock)?, b"peer");
    for name in ["other", "side"] {
        assert!(root.join("logs/refs/heads").join(name).is_file(), "{name}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn reftable_checks_the_target_and_the_implicit_head() -> Test {
    struct Refuse;
    impl TransactionHook for Refuse {
        fn check_target(&self, _: usize, _: &[u8]) -> fori_core::Result<()> {
            Err(fori_core::Error::invalid("not a commit"))
        }
        fn run(&mut self, _: Phase, _: &[u8]) -> fori_core::Result<()> {
            Ok(())
        }
    }
    let repo = fixture("sha1", true, "target-checks")?;
    let root = repo.0.join(".git");
    let store = fori_refs::Reftable::<Sha1>::new(&root);
    let main = RefName::new(b"refs/heads/main")?;
    let old = store.resolve(main)?.id.ok_or("missing main")?;
    let new = store.resolve(RefName::new(b"refs/heads/side")?)?.id.ok_or("missing side")?;
    let set = Edit {
        name: main,
        expected: Expected::Id(old),
        change: Change::Set(new),
        follow: Follow::NoDeref,
        message: b"",
    };
    let head = Edit {
        name: RefName::new(b"HEAD")?,
        expected: Expected::Any,
        change: Change::Verify,
        follow: Follow::NoDeref,
        message: b"",
    };
    let mut refuse = Refuse;
    for (edits, refuse) in [(&[set][..], Some(&mut refuse as &mut dyn TransactionHook)), (&[set, head][..], None)] {
        let result = store
            .prepare(Transaction {
                edits,
                committer: b"Test <test@example.org> 1700000000 +0000",
                logs: LogPolicy::Normal,
                hook: refuse,
            })
            .and_then(|prepared| prepared.commit());
        assert!(result.is_err(), "{}", edits.len());
        assert_eq!(store.resolve(main)?.id, Some(old));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn packing_keeps_a_loose_ref_whose_lock_was_taken_over() -> Test {
    struct Take(PathBuf);
    impl TransactionHook for Take {
        fn run(&mut self, phase: Phase, _: &[u8]) -> fori_core::Result<()> {
            if matches!(phase, Phase::Prepared) && self.0.exists() {
                let fail = |e| fori_core::Error::io("take over", &self.0, e);
                fs::remove_file(&self.0).map_err(fail)?;
                fs::write(&self.0, b"peer").map_err(fail)?;
            }
            Ok(())
        }
    }
    let repo = fixture("sha1", false, "taken-prune-lock")?;
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let mut hook = Take(root.join("refs/heads/main.lock"));
    assert!(store.pack_with_hook(true, |key| key == b"refs/heads/main", |_| Ok(None), Some(&mut hook)).is_err());
    assert!(root.join("refs/heads/main").is_file());
    assert_eq!(fs::read(&hook.0)?, b"peer");
    Ok(())
}

#[cfg(unix)]
#[test]
fn renaming_keeps_a_reflog_reached_through_a_symlinked_directory() -> Test {
    let repo = fixture("sha1", false, "symlinked-log")?;
    repo.git(&["branch", "ns/a"]);
    let root = repo.0.join(".git");
    let store = Files::<Sha1>::new(&root, &root);
    let source = RefName::new(b"refs/heads/ns/a")?;
    let id = store.resolve(source)?.id.ok_or("missing test ref")?;
    let (link, outside) = (root.join("logs/refs/heads/ns"), repo.0.join("outside"));
    fs::rename(&link, &outside)?;
    std::os::unix::fs::symlink(&outside, &link)?;
    let log = fs::read(outside.join("a"))?;
    let edits = [
        Edit {
            name: source,
            expected: Expected::Id(id),
            change: Change::Delete,
            follow: Follow::NoDeref,
            message: b"",
        },
        Edit {
            name: RefName::new(b"refs/heads/next")?,
            expected: Expected::Missing,
            change: Change::Set(id),
            follow: Follow::NoDeref,
            message: b"rename",
        },
    ];
    let tx = Transaction {
        edits: &edits,
        committer: b"Test <test@example.org> 1700000000 +0000",
        logs: LogPolicy::Normal,
        hook: None,
    };
    let result = store.prepare_relocation(tx, fori_refs::Relocation::Branch).and_then(|prepared| prepared.commit());
    assert!(result.is_err());
    assert_eq!(fs::read(outside.join("a"))?, log);
    Ok(())
}
