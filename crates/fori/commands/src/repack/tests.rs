//! Run a second collector to completion while this repack is paused. No
//! scheduling guesses, external debugger or production failpoints.
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Phase {
    Planned,
    Published,
    Verified,
    Bitmap,
    Archived,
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
        // A repack which reproduces its input installs no pack, and so holds no keep there.
        assert!(matches!(at, Phase::Bitmap | Phase::Archived) || keeps == usize::from(at != Phase::Planned));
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
fn verify_bitmap_coverage() -> Result<(), Box<dyn std::error::Error>> {
    verify_coverage(false)
}

#[test]
fn verify_cruft_coverage() -> Result<(), Box<dyn std::error::Error>> {
    verify_coverage(true)
}

fn verify_coverage(cruft: bool) -> Result<(), Box<dyn std::error::Error>> {
    use std::fs;
    let temp = crate::effects::claim::Claimed::scratch(None)?;
    {
        let root = temp.path().join(if cruft { "cruft" } else { "bitmap" });
        fs::create_dir(&root)?;
        git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
        git(&root, &["commit", "--allow-empty", "-qm", "live"]);
        git(&root, &["repack", "-ad"]);
        fs::write(root.join("payload"), b"unreachable payload\n")?;
        let blob = String::from_utf8(git(&root, &["hash-object", "-w", "payload"]))?;
        let packs = root.join(".git/objects/pack");
        let ordinary = fs::read_dir(&packs)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "pack"))
            .ok_or("ordinary pack")?;
        let args: &[&str] = if cruft {
            git(&root, &["repack", "-d", "--cruft"]);
            &["repack", "-d", "--cruft", "--combine-cruft-below-size=1"]
        } else {
            git(&root, &["update-ref", "refs/tags/blob", blob.trim()]);
            git(&root, &["repack", "-d"]);
            git(&root, &["update-ref", "-d", "refs/tags/blob"]);
            &["repack", "--write-midx", "--write-bitmap-index"]
        };
        let pack = fs::read_dir(&packs)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p != &ordinary && p.extension().is_some_and(|e| e == "pack"))
            .ok_or("coverage pack")?;
        let mut data = fs::read(&pack)?;
        let last_body_byte = data.len() - 21;
        data[last_body_byte] ^= 1;
        let replacement = packs.join("replacement");
        fs::write(&replacement, data)?;
        fs::rename(replacement, pack)?;
        let argv =
            ["-C".into(), root.into_os_string()].into_iter().chain(args.iter().map(Into::into)).collect::<Vec<_>>();
        let error = crate::options::dispatch(&argv, &mut std::io::sink()).expect_err("unread corrupt pack member");
        assert!(error.to_string().contains("bad packed object CRC"), "{args:?}: {error}");
    }
    Ok(())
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

// A sequence that starts while the replacements are checked may name objects the old packs hold.
#[test]
fn gc_rechecks_retention_before_retiring() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-retention-test-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(&root, &["commit", "--allow-empty", "-qm", "base"]);
    git(&root, &["repack", "-adn"]);
    let old = std::fs::read_dir(root.join(".git/objects/pack"))?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|ext| ext == "pack"))
        .expect("source");
    git(&root, &["commit", "--allow-empty", "-qm", "tip"]);
    PAUSE.set(Some((Phase::Verified, &["-c", "alias.start=!mkdir .git/sequencer", "start"])));
    let result = crate::options::dispatch(
        &["-C".into(), root.clone().into_os_string(), "gc".into(), "--quiet".into()],
        &mut std::io::sink(),
    );
    assert!(PAUSE.take().is_none() && result.is_err(), "{result:?}");
    assert!(old.exists());
    std::fs::remove_dir_all(root)?;
    Ok(())
}

// A bitmap replaced after planning is not the one whose pack was rewritten.
#[test]
fn keeps_a_replaced_bitmap() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-bitmap-test-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(&root, &["commit", "--allow-empty", "-qm", "base"]);
    git(&root, &["repack", "-adbq"]);
    const ARGS: &[&str] =
        &["-c", "alias.swap=!cd .git/objects/pack && f=$(echo *.bitmap) && cp $f copy && mv -f copy $f", "swap"];
    PAUSE.set(Some((Phase::Bitmap, ARGS)));
    let result = crate::options::dispatch(
        &["-C".into(), root.clone().into_os_string(), "repack".into(), "-adq".into(), "--no-write-bitmap-index".into()],
        &mut std::io::sink(),
    );
    assert!(PAUSE.take().is_none() && result.is_ok(), "{result:?}");
    let packs = std::fs::read_dir(root.join(".git/objects/pack"))?;
    assert!(packs.flatten().any(|file| file.path().extension().is_some_and(|ext| ext == "bitmap")));
    std::fs::remove_dir_all(root)?;
    Ok(())
}

// A boundary which appears while the expired objects are archived may hide what they are reachable from.
#[test]
fn gc_rechecks_the_layout_after_archiving() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("fori-archive-test-{}", std::process::id()));
    std::fs::create_dir(&root)?;
    git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(&root, &["commit", "--allow-empty", "-qm", "base"]);
    std::fs::write(root.join("unreachable"), b"expired")?;
    let id = String::from_utf8(git(&root, &["hash-object", "-w", "unreachable"]))?;
    let (dir, name) = id.trim_end().split_at(2);
    let loose = root.join(".git/objects").join(dir).join(name);
    let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    std::fs::File::open(&loose)?.set_modified(old)?;
    PAUSE.set(Some((Phase::Archived, &["-c", "alias.cut=!git rev-parse HEAD >.git/shallow", "cut"])));
    let archive = format!("--expire-to={}/pack", root.display());
    let args = ["gc", "--quiet", "--cruft", "--prune=1.day.ago", &archive];
    let args: Vec<_> = ["-C".into(), root.clone().into_os_string()].into_iter().chain(args.map(Into::into)).collect();
    let result = crate::options::dispatch(&args, &mut std::io::sink());
    assert!(PAUSE.take().is_none() && result.is_err(), "{result:?}");
    assert!(loose.exists());
    std::fs::remove_dir_all(root)?;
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
