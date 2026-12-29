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
}

fn git(root: &Path, args: &[&str]) -> Vec<u8> {
    let git = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let output = Command::new(git)
        .current_dir(root)
        .env("HOME", root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.org",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .output()
        .expect("run upstream git");
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    output.stdout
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
