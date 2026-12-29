//! Run a second collector to completion while this repack is paused. No
//! scheduling guesses, external debugger or production failpoints.
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase {
    Planned,
    Published,
    Retiring,
}

thread_local! {
    static PAUSE: Cell<Option<(Phase, &'static [&'static str])>> = const { Cell::new(None) };
    static AFTER_INDEX: Cell<Option<&'static str>> = const { Cell::new(None) };
}

fn command(root: &Path) -> Command {
    let git = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let mut cmd = Command::new(git);
    cmd.current_dir(root).env("HOME", root).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").args(
        ["-c", "user.name=Test", "-c", "user.email=t@example.org", "-c", "maintenance.auto=false", "-c", "gc.auto=0"],
    );
    cmd
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let output = command(root).args(args).output().expect("run upstream git");
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    output.stdout
}

#[test]
fn reuse_git_and_native_anchors() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::Write;
    use std::process::Stdio;
    let root = std::env::temp_dir().join(format!("fori-anchor-test-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    let mut import = command(&root).args(["fast-import", "--quiet"]).stdin(Stdio::piped()).spawn()?;
    {
        let mut stream = std::io::BufWriter::new(import.stdin.take().expect("fast-import input"));
        for n in 0..3000 {
            writeln!(stream, "commit refs/heads/main\ncommitter A <a@b> {} +0000\ndata 1\nx\n", 1100000000 + n)?;
        }
    }
    assert!(import.wait()?.success());
    git(&root, &["repack", "-adbn"]);
    for round in 0..2 {
        let packs = super::catalogs::<fori_core::Sha1>(&root.join(".git/objects/pack"))?;
        let pack = packs.first().expect("packed history");
        let index = &pack.catalog;
        let ids = (0..index.count()).map(|row| index.id(row)).collect::<fori_core::Result<Vec<_>>>()?;
        let remap = |id| ids.binary_search(&id).ok().map(|i| ids.len() - 1 - i);
        let (pos, bits) =
            index.bitmap_anchor(&pack.path.with_extension("bitmap"), remap, ids.len()).expect("usable anchor");
        let tip = ids.iter().rev().nth(pos).expect("anchor commit").hex();
        let mut expected =
            String::from_utf8(git(&root, &["rev-list", "--objects", "--no-object-names", tip.as_str()]))?
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>();
        expected.sort_unstable();
        let actual = ids
            .iter()
            .zip(bits.iter().rev())
            .filter(|(_, bit)| **bit != 0)
            .map(|(id, _)| id.hex().as_str().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        if round == 0 {
            git(&root, &["tag", "-am", "new", "tip", "HEAD"]);
            crate::options::dispatch(
                &["-C".into(), root.clone().into_os_string(), "repack".into(), "-adbn".into()],
                &mut std::io::sink(),
            )?;
            git(&root, &["rev-list", "--test-bitmap", "HEAD"]);
        }
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

pub(super) fn pause(phase: Phase, root: Option<&Path>) {
    if let Some((at, args)) = PAUSE.get()
        && phase == at
    {
        PAUSE.set(None);
        let root = root.expect("non-bare fixture");
        let packs = root.join(".git/objects/pack");
        let keeps = std::fs::read_dir(packs)
            .expect("read fixture packs")
            .map(|entry| entry.expect("read fixture pack"))
            .filter(|file| file.path().extension().is_some_and(|ext| ext == "keep"))
            .count();
        assert_eq!(keeps, usize::from(at != Phase::Planned));
        git(root, args);
        git(root, &["fsck", "--full"]);
    }
}

pub(super) fn after_index(path: &Path) {
    let Some(action) = AFTER_INDEX.take() else { return };
    let dir = path.parent().expect("pack directory");
    match action {
        "keep" => std::fs::write(path.with_extension("keep"), b"late").expect("mark old pack"),
        "catalog" => std::fs::write(dir.join("multi-pack-index.lock"), b"pending").expect("lock MIDX"),
        _ => {
            let index = std::fs::read_dir(dir)
                .expect("packs")
                .flatten()
                .map(|e| e.path())
                .find(|p| p.extension().is_some_and(|ext| ext == "idx"))
                .expect("replacement index");
            let copy = dir.join("copy");
            std::fs::copy(&index, &copy).expect("copy replacement");
            std::fs::rename(copy, index).expect("change index identity");
        }
    }
}

#[test]
fn recheck_between_unlinks() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-retire-test-{}", std::process::id()));
    for action in ["keep", "catalog", "replacement"] {
        std::fs::create_dir(&root)?;
        git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
        git(&root, &["commit", "--allow-empty", "-qm", "base"]);
        git(&root, &["repack", "-adn"]);
        let old = std::fs::read_dir(root.join(".git/objects/pack"))?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|ext| ext == "pack"))
            .expect("source");
        let bytes = std::fs::read(&old)?;
        git(&root, &["commit", "--allow-empty", "-qm", "tip"]);
        AFTER_INDEX.set(Some(action));
        let result = crate::options::dispatch(
            &["-C".into(), root.clone().into_os_string(), "repack".into(), "-adn".into()],
            &mut std::io::sink(),
        );
        assert!(AFTER_INDEX.take().is_none(), "missed {action}: {result:?}");
        assert_eq!(result.is_err(), action == "replacement");
        assert!(!old.with_extension("idx").exists());
        assert_eq!(std::fs::read(old)?, bytes);
        git(&root, &["fsck", "--full"]);
        std::fs::remove_dir_all(&root)?;
    }
    Ok(())
}

#[test]
fn additive_gc_preserves_peer_advertisement() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-advertise-test-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(&root, &["commit", "--allow-empty", "-qm", "base"]);
    std::fs::create_dir(root.join(".git/sequencer"))?;
    PAUSE.set(Some((Phase::Planned, &["update-server-info"])));
    let result = crate::options::dispatch(
        &["-C".into(), root.clone().into_os_string(), "gc".into(), "--quiet".into()],
        &mut std::io::sink(),
    );
    assert!(PAUSE.take().is_none() && result.is_err(), "{result:?}");
    assert_eq!(std::fs::read(root.join(".git/objects/info/packs"))?, b"\n");
    git(&root, &["fsck", "--full", "--strict"]);
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn interleaved_collectors() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-repack-test-{}", std::process::id()));
    for phase in [Phase::Planned, Phase::Published, Phase::Retiring] {
        for cmd in [&["repack", "-ad"][..], &["gc", "--no-detach"], &["prune-packed"]] {
            std::fs::create_dir(&root)?;
            git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
            for name in ["base", "tip"] {
                std::fs::write(root.join("a"), name)?;
                git(&root, &["add", "a"]);
                git(&root, &["commit", "-qm", name]);
                if name == "base" {
                    git(&root, &["repack", "-adbn"]);
                }
            }
            let inventory = ["cat-file", "--batch-all-objects", "--batch-check=%(objectname)"];
            let before = git(&root, &inventory);
            PAUSE.set(Some((phase, cmd)));
            let result = crate::options::dispatch(
                &["-C".into(), root.clone().into_os_string(), "repack".into(), "-adn".into()],
                &mut std::io::sink(),
            );
            assert!(PAUSE.take().is_none(), "missed {phase:?} {cmd:?}: {result:?}");
            git(&root, &["fsck", "--full"]);
            assert_eq!(before, git(&root, &inventory), "{phase:?} {cmd:?}");
            if phase == Phase::Planned && cmd[0] != "prune-packed" {
                assert!(result.is_err(), "did not reject changed sources");
            } else {
                assert_eq!(result?, crate::ExitStatus::Success);
            }
            std::fs::remove_dir_all(&root)?;
        }
    }
    Ok(())
}
