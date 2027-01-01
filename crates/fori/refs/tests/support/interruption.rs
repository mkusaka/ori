#![forbid(unsafe_code)]
use crate::{Change, Edit, Expected, Files, Follow, LogPolicy, RefName, RefStore, Reftable, Transaction};
use fori_core::{HashKind, Sha1, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

type Test = Result<(), Box<dyn std::error::Error>>;
static REMAINING: AtomicUsize = AtomicUsize::new(0);

pub(super) fn checkpoint() {
    if REMAINING.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)) == Ok(1) {
        // Signal cleanup, not Rust unwinding: no transaction destructor can finish the batch.
        fori_core::broken_pipe();
    }
}

fn batch<H: HashKind>(tables: bool) -> Test {
    let files = Files::<H>::new(".git", ".git").with_fsync(true);
    let table = Reftable::<H>::new(".git").with_fsync(true);
    let store: &dyn RefStore<H> = if tables { &table } else { &files };
    let head = RefName::new(b"HEAD")?;
    let side = RefName::new(b"refs/heads/side")?;
    let id = store.resolve(side)?.id.ok_or("missing branch")?;
    let old = store.resolve(head)?.id.ok_or("missing HEAD")?;
    let edits = [
        Edit {
            name: head,
            change: Change::Set(id),
            expected: Expected::Id(old),
            follow: Follow::Dereference,
            message: b"move",
        },
        Edit {
            name: side,
            change: Change::Delete,
            expected: Expected::Id(id),
            follow: Follow::Dereference,
            message: b"remove",
        },
    ];
    store
        .prepare(Transaction {
            edits: &edits,
            logs: LogPolicy::Normal,
            committer: b"Test <test@example.org> 1700000000 +0000",
            hook: None,
        })?
        .commit()?;
    if tables {
        table.pack_refs()?;
    } else {
        files.pack_refs(|_| Ok(None))?;
    }
    Ok(())
}

#[test]
fn child() -> Test {
    let Ok(stop) = std::env::var("FORI_REFS_STOP") else {
        return Ok(());
    };
    REMAINING.store(stop.parse()?, Ordering::Relaxed);
    let tables = Path::new(".git/reftable").is_dir();
    if std::env::var("FORI_REFS_HASH")? == "sha1" { batch::<Sha1>(tables) } else { batch::<Sha256>(tables) }
}

struct Sandbox(PathBuf);
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    let context =
        |path: &Path, err: std::io::Error| std::io::Error::new(err.kind(), format!("{}: {err}", path.display()));
    fs::create_dir(to).map_err(|e| context(to, e))?;
    for item in fs::read_dir(from).map_err(|e| context(from, e))? {
        let item = item.map_err(|e| context(from, e))?;
        let target = to.join(item.file_name());
        let source = item.path();
        if item.file_type().map_err(|e| context(&source, e))?.is_dir() {
            copy(&source, &target)?;
        } else {
            fs::copy(&source, &target).map_err(|e| context(&source, e))?;
        }
    }
    Ok(())
}
fn check(algo: &str, format: &str) -> Test {
    let root = std::env::temp_dir().join(format!("fori-interrupt-{}-{algo}-{format}", std::process::id()));
    fs::create_dir(&root)?;
    let _sandbox = Sandbox(root.clone());
    let pristine = root.join("base");
    fs::create_dir(&pristine)?;
    let git = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    assert!(git.is_file(), "set FORI_GIT to upstream git");
    let run = |cwd: &Path, args: &[&str]| -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let out = Command::new(&git)
            .current_dir(cwd)
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args([
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.org",
            ])
            .args(args)
            .output()
            .map_err(|e| format!("upstream {args:?}: {e}"))?;
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        Ok(out.stdout)
    };
    run(&pristine, &["init", "-b", "main", &format!("--object-format={algo}"), &format!("--ref-format={format}")])?;
    run(&pristine, &["commit", "--allow-empty", "-m", "first"])?;
    run(&pristine, &["branch", "side"])?;
    run(&pristine, &["pack-refs", "--all"])?;
    run(&pristine, &["commit", "--allow-empty", "-m", "second"])?;
    if format == "files" {
        run(&pristine, &["update-ref", "refs/heads/side", "HEAD"])?;
        run(&pristine, &["commit", "--allow-empty", "-m", "third"])?;
    }
    let old = run(&pristine, &["rev-parse", "HEAD"])?;
    let side = run(&pristine, &["rev-parse", "refs/heads/side"])?;
    assert_ne!(old, side);
    for stop in 1..=24 {
        let cwd = root.join(stop.to_string());
        copy(&pristine, &cwd).map_err(|e| format!("copy {algo} {format} at {stop}: {e}"))?;
        let output = Command::new(std::env::current_exe()?)
            .current_dir(&cwd)
            .env("FORI_REFS_STOP", stop.to_string())
            .env("FORI_REFS_HASH", algo)
            .args(["--exact", "interruption::child"])
            .output()
            .map_err(|e| format!("child {algo} {format} at {stop}: {e}"))?;
        if output.status.success() {
            assert!(stop > 2);
            eprintln!(
                "{algo}-{format}: upstream observed correct state and continued after {} publication stops",
                stop - 1
            );
            return Ok(());
        }
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(output.status.signal(), Some(13), "{output:?}");
        let files = format == "files";
        let moved = stop >= if files { 3 } else { 2 };
        let removed = stop >= if files { 6 } else { 2 };
        // The old packed side must never reappear during the two-phase deletion.
        let mut expected = if moved { side.clone() } else { old.clone() };
        if !removed {
            expected.extend_from_slice(&side);
        }
        assert_eq!(
            run(&cwd, &["for-each-ref", "--sort=refname", "--format=%(objectname)"])?,
            expected,
            "{algo}-{format} publication {stop}"
        );
        run(&cwd, &["update-ref", "refs/heads/recovered", "HEAD"])?;
        run(&cwd, &["refs", "verify"])?;
        run(&cwd, &["fsck"])?;
    }
    Err("did not finish publication sequence".into())
}

#[test]
fn upstream_recovers_after_each_publication() -> Test {
    for format in ["files", "reftable"] {
        for algo in ["sha1", "sha256"] {
            check(algo, format)?;
        }
    }
    Ok(())
}
