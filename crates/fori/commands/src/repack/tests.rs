//! Run a second collector to completion while this repack is paused. No
//! scheduling guesses, external debugger or production failpoints.
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Phase {
    Refresh,
    Planned,
    Published,
    Verified,
    Bitmap,
    Archived,
    Retiring,
}

thread_local! {
    static PAUSE: Cell<Option<(Phase, &'static [&'static str])>> = const { Cell::new(None) };
    static REPEATS: Cell<u32> = const { Cell::new(0) };
    static AFTER_INDEX: Cell<Option<&'static str>> = const { Cell::new(None) };
}

pub(crate) fn command(root: &Path) -> Command {
    let git = std::env::var_os("FORI_GIT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../.work/upstream-install/bin/git"));
    let mut cmd = Command::new(git);
    cmd.current_dir(root).env("HOME", root).env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1").args(
        [
            "-c",
            "user.name=Test",
            "-c",
            "user.email=t@example.org",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "core.ignorecase=false",
        ],
    );
    cmd
}

pub(crate) fn git(root: &Path, args: &[&str]) -> Vec<u8> {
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

pub(crate) fn pause(phase: Phase, root: Option<&Path>) {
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
        let unpublished = matches!(at, Phase::Refresh | Phase::Planned);
        // A later attempt reproduces the output of an earlier one and installs none.
        let replayed = REPEATS.get() > 0 && at == Phase::Verified;
        let keeps = if at == Phase::Planned && REPEATS.get() > 0 { 0 } else { keeps };
        assert!(matches!(at, Phase::Bitmap | Phase::Archived) || replayed || keeps == usize::from(!unpublished));
        git(root, args);
        git(root, &["fsck", "--full"]);
        if let Some(left) = REPEATS.get().checked_sub(1) {
            REPEATS.set(left);
            PAUSE.set(Some((at, args)));
        }
    }
}

pub(super) fn after_index(path: &Path) {
    let Some(action) = AFTER_INDEX.take() else { return };
    let dir = path.parent().expect("pack directory");
    match action {
        "keep" => std::fs::write(path.with_extension("keep"), b"late").expect("mark old pack"),
        "catalog" => std::fs::write(dir.join("multi-pack-index.lock"), b"pending").expect("lock MIDX"),
        "source" => {
            let copy = dir.join("copy");
            std::fs::copy(path, &copy).expect("copy source");
            std::fs::rename(copy, path).expect("replace source");
        }
        "ages" => {
            let table = path.with_extension("mtimes");
            // Another pack is retired first: wait for the one with ages.
            let Ok(bytes) = std::fs::read(&table) else { return AFTER_INDEX.set(Some("ages")) };
            let copy = dir.join("copy");
            std::fs::write(&copy, bytes).expect("copy ages");
            std::fs::rename(copy, table).expect("replace ages");
        }
        "time" => std::fs::File::open(path)
            .and_then(|pack| pack.set_modified(std::time::SystemTime::now()))
            .expect("refresh source"),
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
fn gc_replans_when_a_peer_replaces_its_source() -> Result<(), Box<dyn std::error::Error>> {
    let root = crate::effects::claim::Claimed::scratch(None)?;
    let root = root.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(root, &["commit", "-qm", "initial", "--allow-empty"]);
    git(root, &["repack", "-ad"]);
    let old = super::catalogs::<fori_core::Sha1>(&root.join(".git/objects/pack"))?.pop().expect("source pack");
    git(root, &["commit", "-qm", "later", "--allow-empty"]);
    let tip = git(root, &["rev-parse", "HEAD"]);
    // A peer stages an old file while the first plan is pending. That object
    // came after the loose horizon, so no later attempt may expire it.
    const STAGE: &str = "alias.peer=!git repack -adq && id=$(echo late | git hash-object -w --stdin) \
        && touch -t 200001010000 .git/objects/$(echo $id | cut -c1-2)/$(echo $id | cut -c3-)";
    PAUSE.set(Some((Phase::Planned, &["-c", STAGE, "peer"])));
    let result = gc(root);
    assert!(PAUSE.take().is_none() && !old.path.exists(), "peer did not retire the original source");
    assert_eq!(result?, crate::ExitStatus::Success);
    assert_eq!(git(root, &["rev-parse", "HEAD"]), tip);
    // The id of "late\n".
    git(root, &["cat-file", "-e", "7f39ac4c6e16534411f5d94b2c7b32c8d12e0dd2"]);
    git(root, &["fsck", "--full", "--strict"]);
    Ok(())
}

fn gc(root: &Path) -> fori_core::Result<crate::ExitStatus> {
    crate::options::dispatch(
        &["-C".into(), root.as_os_str().to_owned(), "gc".into(), "--quiet".into(), "--no-detach".into()],
        &mut std::io::sink(),
    )
}

#[test]
fn gc_only_packs_loose_objects_while_peers_keep_repacking() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(root, &["commit", "-qm", "initial", "--allow-empty"]);
    git(root, &["repack", "-ad"]);
    git(root, &["commit", "-qm", "later", "--allow-empty"]);
    const CHURN: &str = "alias.peer=!git commit -qm peer --allow-empty && git repack -adq";
    PAUSE.set(Some((Phase::Planned, &["-c", CHURN, "peer"])));
    REPEATS.set(2);
    // Expired and unreachable: only a collection that goes on to expire touches it.
    std::fs::write(root.join("stale"), "stale\n")?;
    let loose = String::from_utf8(git(root, &["hash-object", "-w", "stale"]))?;
    let (prefix, suffix) = loose.trim_end().split_at(2);
    let copy = root.join(".git/objects").join(prefix).join(suffix);
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800);
    std::fs::File::open(&copy)?.set_times(std::fs::FileTimes::new().set_modified(past))?;
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    assert!(PAUSE.take().is_none() && REPEATS.get() == 0, "gc stopped replanning early");
    // The fallback publishes a pack and removes no copy.
    assert!(copy.exists());
    git(root, &["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]
fn gc_falls_back_when_its_sources_keep_changing_before_it_runs() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(root, &["commit", "-qm", "initial", "--allow-empty"]);
    git(root, &["repack", "-ad"]);
    git(root, &["commit", "-qm", "later", "--allow-empty"]);
    const CHURN: &str = "alias.peer=!git commit -qm peer --allow-empty && git repack -adq";
    PAUSE.set(Some((Phase::Refresh, &["-c", CHURN, "peer"])));
    REPEATS.set(2);
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    assert!(PAUSE.take().is_none() && REPEATS.get() == 0, "gc stopped replanning early");
    git(root, &["fsck", "--full", "--strict"]);
    Ok(())
}

/// A repository with an expired unreachable commit, its tree and blob, and an
/// expired blob that no peer touches.
struct Expired {
    fixture: crate::effects::claim::Claimed,
    commit: String,
    tree: String,
    blob: String,
    other: String,
}

impl Expired {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let fixture = crate::effects::claim::Claimed::scratch(None)?;
        let root = fixture.path();
        git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
        git(root, &["commit", "-qm", "initial", "--allow-empty"]);
        let line = |args: &[&str]| -> Result<String, std::string::FromUtf8Error> {
            Ok(String::from_utf8(git(root, args))?.trim_end().to_owned())
        };
        std::fs::write(root.join("payload"), "payload\n")?;
        let blob = line(&["hash-object", "-w", "payload"])?;
        git(root, &["update-index", "--add", "--cacheinfo", &format!("100644,{blob},file")]);
        let tree = line(&["write-tree"])?;
        let commit = line(&["commit-tree", "-m", "dangling", &tree])?;
        git(root, &["update-index", "--force-remove", "file"]);
        std::fs::write(root.join("payload"), "other\n")?;
        let other = line(&["hash-object", "-w", "payload"])?;
        let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800);
        for id in [&commit, &tree, &blob, &other] {
            set_modified(root, id, past)?;
        }
        Ok(Self { fixture, commit, tree, blob, other })
    }

    fn prune(&self, point: &'static str, peer: impl FnOnce(&Path) + 'static) -> fori_core::Result<crate::ExitStatus> {
        let root = self.fixture.path().to_owned();
        crate::prune::PEERS.with_borrow_mut(|peers| peers.push((point, Box::new(move || peer(&root)))));
        let result = crate::options::dispatch(
            &["-C".into(), self.fixture.path().as_os_str().to_owned(), "prune".into(), "--expire=2.weeks.ago".into()],
            &mut std::io::sink(),
        );
        assert!(crate::prune::PEERS.with_borrow(Vec::is_empty), "prune did not reach {point}");
        result
    }

    fn has(&self, id: &str) -> bool {
        loose(self.fixture.path(), id).exists()
    }
}

fn loose(root: &Path, id: &str) -> PathBuf {
    let (prefix, suffix) = id.split_at(2);
    root.join(".git/objects").join(prefix).join(suffix)
}

fn set_modified(root: &Path, id: &str, time: std::time::SystemTime) -> std::io::Result<()> {
    std::fs::File::open(loose(root, id))?.set_times(std::fs::FileTimes::new().set_modified(time))
}

const OLD_TIME: u64 = 946_684_800;

/// A collected repository with one more object, unreachable, in a pack of its
/// own that was last used at `time`. The later commit makes gc write a new pack.
fn packed_unreachable(
    time: std::time::SystemTime,
) -> Result<(crate::effects::claim::Claimed, PathBuf, String), Box<dyn std::error::Error>> {
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(root, &["commit", "-qm", "initial", "--allow-empty"]);
    git(root, &["repack", "-adq"]);
    git(root, &["commit", "-qm", "later", "--allow-empty"]);
    std::fs::write(root.join("payload"), "reused\n")?;
    let id = String::from_utf8(git(root, &["hash-object", "-w", "payload"]))?.trim_end().to_owned();
    const PACK: &str =
        "alias.pack-one=!git hash-object payload | git pack-objects -q .git/objects/pack/pack && git prune-packed";
    let name = String::from_utf8(git(root, &["-c", PACK, "pack-one"]))?;
    let pack = root.join(format!(".git/objects/pack/pack-{}.pack", name.trim_end()));
    assert!(pack.exists() && !loose(root, &id).exists());
    std::fs::File::open(&pack)?.set_times(std::fs::FileTimes::new().set_modified(time))?;
    Ok((fixture, pack, id))
}

const REUSE: &str = "alias.peer=!git hash-object -w payload >/dev/null";

#[test]
fn gc_retires_a_refreshed_pack_that_drops_nothing() -> Result<(), Box<dyn std::error::Error>> {
    // Before the sources are copied, and after the replacements are checked.
    for phase in [Phase::Planned, Phase::Verified] {
        gc_retires_a_pack_refreshed_at(phase)?;
    }
    Ok(())
}

fn gc_retires_a_pack_refreshed_at(phase: Phase) -> Result<(), Box<dyn std::error::Error>> {
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(root, &["commit", "-qm", "initial", "--allow-empty"]);
    git(root, &["repack", "-adq"]);
    let old = super::catalogs::<fori_core::Sha1>(&root.join(".git/objects/pack"))?.pop().expect("source pack");
    git(root, &["commit", "-qm", "later", "--allow-empty"]);
    // Every pack is refreshed, and again on each further attempt.
    const TOUCH: &str = "alias.peer=!sleep 1 && touch .git/objects/pack/*.pack";
    PAUSE.set(Some((phase, &["-c", TOUCH, "peer"])));
    REPEATS.set(9);
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    PAUSE.set(None);
    assert!(REPEATS.replace(0) < 9, "gc did not reach the refresh");
    assert!(!old.path.exists(), "refreshed source was kept");
    git(root, &["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]
fn gc_keeps_an_expired_object_that_a_writer_uses_again() -> Result<(), Box<dyn std::error::Error>> {
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(OLD_TIME);
    // Before the sources are checked, after the replacements are, and last of all.
    for phase in [Phase::Planned, Phase::Verified, Phase::Retiring] {
        let (fixture, _, id) = packed_unreachable(past)?;
        let root = fixture.path();
        PAUSE.set(Some((phase, &["-c", REUSE, "peer"])));
        assert_eq!(gc(root)?, crate::ExitStatus::Success);
        assert!(PAUSE.take().is_none(), "gc did not reach {phase:?}");
        git(root, &["cat-file", "-e", &id]);
        git(root, &["fsck", "--full", "--strict"]);
    }
    // Nobody asks for it: it goes.
    let (fixture, pack, id) = packed_unreachable(past)?;
    let root = fixture.path();
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    assert!(!pack.exists() && !command(root).args(["cat-file", "-e", &id]).status()?.success());
    Ok(())
}

#[test]
fn gc_carries_a_younger_age_into_the_cruft_pack() -> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now();
    let (fixture, _, id) = packed_unreachable(now - std::time::Duration::from_secs(3 * 86400))?;
    let root = fixture.path();
    let reused = now.duration_since(std::time::UNIX_EPOCH)?.as_secs();
    PAUSE.set(Some((Phase::Verified, &["-c", REUSE, "peer"])));
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    let age = || -> Result<u64, Box<dyn std::error::Error>> {
        let table = std::fs::read_dir(root.join(".git/objects/pack"))?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|ext| ext == "mtimes"))
            .expect("cruft ages");
        let bytes = std::fs::read(table)?;
        Ok(u32::from_be_bytes(bytes[12..16].try_into()?).into())
    };
    assert!(PAUSE.take().is_none());
    git(root, &["cat-file", "-e", &id]);
    assert!(age()? >= reused, "the cruft pack kept the age from before the reuse");
    Ok(())
}

#[test]
fn a_refreshed_pack_is_the_same_only_with_the_same_bytes() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{FileExt, PermissionsExt};
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(OLD_TIME);
    let (fixture, path, _) = packed_unreachable(past)?;
    let dir = fixture.path().join(".git/objects/pack");
    let open = || -> Result<_, Box<dyn std::error::Error>> {
        Ok(super::catalogs::<fori_core::Sha1>(&dir)?.into_iter().find(|pack| pack.path == path).expect("pack"))
    };
    let pack = open()?;
    std::fs::File::open(&path)?.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now()))?;
    assert!(pack.unchanged() && !pack.same_age(), "refreshed");

    // The same file and length, other bytes.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
    let pack = open()?;
    let file = std::fs::File::options().write(true).open(&path)?;
    let len = file.metadata()?.len();
    file.write_all_at(&[0; 20], len - 20)?;
    assert!(!pack.unchanged(), "other bytes");

    let (_other, path, _) = packed_unreachable(past)?;
    let dir = path.parent().expect("pack directory").to_owned();
    let open = || -> Result<_, Box<dyn std::error::Error>> {
        Ok(super::catalogs::<fori_core::Sha1>(&dir)?.into_iter().find(|pack| pack.path == path).expect("pack"))
    };
    let pack = open()?;
    let bytes = std::fs::read(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
    std::fs::write(&path, [bytes.as_slice(), b"x"].concat())?;
    assert!(!pack.unchanged(), "longer");

    std::fs::write(&path, &bytes)?;
    let pack = open()?;
    let copy = path.with_extension("copy");
    std::fs::write(&copy, &bytes)?;
    std::fs::rename(copy, &path)?;
    assert!(!pack.unchanged(), "another inode");
    Ok(())
}

// An expiry walks nothing, so a pack that a writer has just used again has to stay.
#[test]
fn multi_pack_index_expiry_keeps_a_refreshed_pack() -> Result<(), Box<dyn std::error::Error>> {
    for refresh in [false, true] {
        let fixture = crate::effects::claim::Claimed::scratch(None)?;
        let root = fixture.path();
        git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
        git(root, &["commit", "-qm", "initial", "--allow-empty"]);
        git(root, &["repack", "-adq"]);
        let old = super::catalogs::<fori_core::Sha1>(&root.join(".git/objects/pack"))?.pop().expect("first").path;
        let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(OLD_TIME);
        std::fs::File::open(&old)?.set_modified(past)?;
        git(root, &["commit", "-qm", "later", "--allow-empty"]);
        git(root, &["repack", "-aq"]);
        git(root, &["multi-pack-index", "write"]);
        AFTER_INDEX.set(refresh.then_some("time"));
        crate::options::dispatch(
            &["-C".into(), root.as_os_str().to_owned(), "multi-pack-index".into(), "expire".into()],
            &mut std::io::sink(),
        )?;
        assert!(AFTER_INDEX.take().is_none(), "nothing was retired");
        assert_eq!(old.exists(), refresh);
        git(root, &["fsck", "--full", "--strict"]);
    }
    Ok(())
}

// A writer can use the pack again while gc writes the loose copies.
#[test]
fn gc_copies_again_when_the_pack_is_refreshed_meanwhile() -> Result<(), Box<dyn std::error::Error>> {
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(OLD_TIME);
    let (fixture, pack, id) = packed_unreachable(past)?;
    let root = fixture.path();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(1000);
    PAUSE.set(Some((Phase::Retiring, &["-c", REUSE, "peer"])));
    crate::prune::PEERS.with_borrow_mut(|peers| {
        let refresh = move || std::fs::File::open(pack).and_then(|file| file.set_modified(later)).expect("refresh");
        peers.push(("copied", Box::new(refresh)));
    });
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    assert!(PAUSE.take().is_none() && crate::prune::PEERS.with_borrow(Vec::is_empty));
    let seconds = |time: std::time::SystemTime| time.duration_since(std::time::UNIX_EPOCH).map(|age| age.as_secs());
    assert_eq!(seconds(std::fs::metadata(loose(root, &id))?.modified()?)?, seconds(later)?);
    Ok(())
}

// A read that drops a victim shows that writers are at work: read once more.
#[test]
fn prune_reads_again_after_a_read_that_dropped_a_victim() -> Result<(), Box<dyn std::error::Error>> {
    let r = Expired::new()?;
    let (commit, entry) = (r.commit.clone(), format!("100644,{},file", r.other));
    let both = move |root: &Path| {
        drop(git(root, &["update-index", "--add", "--cacheinfo", &entry]));
        drop(git(root, &["update-ref", "refs/tags/peer", &commit]));
    };
    assert_eq!(r.prune("read", both)?, crate::ExitStatus::Success);
    assert!(r.has(&r.other) && r.has(&r.commit) && r.has(&r.tree) && r.has(&r.blob));
    Ok(())
}

// The loose copy is the last good one: a packed copy has to decode before it goes.
#[test]
fn prune_packed_needs_a_good_replacement_and_no_marker() -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::{FileExt, PermissionsExt};
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    std::fs::write(root.join("payload"), "kept twice\n".repeat(20))?;
    let id = String::from_utf8(git(root, &["hash-object", "-w", "payload"]))?.trim_end().to_owned();
    const PACK: &str = "alias.pack-one=!git hash-object payload | git pack-objects -q .git/objects/pack/pack";
    let name = String::from_utf8(git(root, &["-c", PACK, "pack-one"]))?;
    let pack = root.join(format!(".git/objects/pack/pack-{}.pack", name.trim_end()));
    let run = || {
        crate::options::dispatch(
            &["-C".into(), root.as_os_str().to_owned(), "prune-packed".into()],
            &mut std::io::sink(),
        )
    };
    let copy = loose(root, &id);
    // Old enough that no reachability decides about it.
    set_modified(root, &id, std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(OLD_TIME))?;
    let marker = copy.with_extension("keep");
    std::fs::write(&marker, "")?;
    run()?;
    assert!(copy.exists(), "marked");
    std::fs::remove_file(marker)?;

    std::fs::set_permissions(&pack, std::fs::Permissions::from_mode(0o644))?;
    let file = std::fs::File::options().read(true).write(true).open(&pack)?;
    let at = file.metadata()?.len() - 22;
    let mut byte = [0];
    file.read_exact_at(&mut byte, at)?;
    file.write_all_at(&[!byte[0]], at)?;
    assert!(run().is_err(), "corrupt packed copy");
    assert!(copy.exists());
    file.write_all_at(&byte, at)?;
    run()?;
    assert!(!copy.exists(), "good packed copy");
    Ok(())
}

// A source is inspected twice before its pack goes: both must see one file.
#[test]
fn a_replaced_source_is_not_the_inspected_one() -> Result<(), Box<dyn std::error::Error>> {
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(OLD_TIME);
    let (fixture, path, _) = packed_unreachable(past)?;
    let pack = super::catalogs::<fori_core::Sha1>(&fixture.path().join(".git/objects/pack"))?
        .into_iter()
        .find(|pack| pack.path == path)
        .expect("pack");
    pack.catalog.prepare_repack_source()?;
    let copy = path.with_extension("copy");
    std::fs::copy(&path, &copy)?;
    std::fs::rename(copy, &path)?;
    assert!(pack.catalog.verify_repack_source().is_err(), "second inspection");
    pack.catalog.verify_contents()?;
    assert!(!pack.catalog.repack_source_checked(), "check of another file");
    Ok(())
}

// Between the proof and the unlink a peer can take the replacement away, say
// that it is a cruft pack, or use the loose copy again.
#[test]
fn prune_packed_looks_again_right_before_the_unlink() -> Result<(), Box<dyn std::error::Error>> {
    let past = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(OLD_TIME);
    for peer in ["none", "pack", "cruft", "copy"] {
        let fixture = crate::effects::claim::Claimed::scratch(None)?;
        let root = fixture.path();
        git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
        std::fs::write(root.join("payload"), "packed\n")?;
        let id = String::from_utf8(git(root, &["hash-object", "-w", "payload"]))?.trim_end().to_owned();
        const PACK: &str = "alias.pack-one=!git hash-object payload | git pack-objects -q .git/objects/pack/pack";
        let name = String::from_utf8(git(root, &["-c", PACK, "pack-one"]))?;
        let pack = root.join(format!(".git/objects/pack/pack-{}.pack", name.trim_end()));
        set_modified(root, &id, past)?;
        let copy = loose(root, &id);
        let (gone, used) = (pack.clone(), copy.clone());
        crate::prune::PEERS.with_borrow_mut(|peers| {
            let act = move || {
                let done = match peer {
                    "pack" => std::fs::remove_file(gone),
                    "cruft" => std::fs::write(gone.with_extension("mtimes"), b""),
                    "copy" => {
                        std::fs::File::open(used).and_then(|file| file.set_modified(std::time::SystemTime::now()))
                    }
                    _ => Ok(()),
                };
                done.expect("peer");
            };
            peers.push(("proved", Box::new(act)));
        });
        crate::options::dispatch(
            &["-C".into(), root.as_os_str().to_owned(), "prune-packed".into()],
            &mut std::io::sink(),
        )?;
        assert!(crate::prune::PEERS.with_borrow(Vec::is_empty));
        assert_eq!(copy.exists(), peer != "none", "{peer}");
    }
    Ok(())
}

// A peer that rewrote the ages of a cruft pack knows more than this plan.
#[test]
fn gc_keeps_a_cruft_pack_whose_ages_a_peer_rewrote() -> Result<(), Box<dyn std::error::Error>> {
    let now = std::time::SystemTime::now() - std::time::Duration::from_secs(86400);
    let (fixture, _, _) = packed_unreachable(now)?;
    let root = fixture.path();
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    let dir = root.join(".git/objects/pack");
    let find = || -> std::io::Result<Vec<PathBuf>> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "mtimes") {
                found.push(path.with_extension("pack"));
            }
        }
        Ok(found)
    };
    let cruft = find()?.pop().expect("cruft pack");
    // One more unreachable object makes the next cruft pack another one.
    std::fs::write(root.join("payload"), "second\n")?;
    git(root, &["hash-object", "-w", "payload"]);
    AFTER_INDEX.set(Some("ages"));
    assert_eq!(gc(root)?, crate::ExitStatus::Success);
    assert!(AFTER_INDEX.take().is_none(), "the cruft pack was not retired");
    assert!(cruft.exists() && cruft.with_extension("mtimes").exists() && cruft.with_extension("idx").exists());
    Ok(())
}

#[test]
fn prune_replans_around_what_a_peer_makes_reachable() -> Result<(), Box<dyn std::error::Error>> {
    let r = Expired::new()?;
    let id = r.commit.clone();
    assert_eq!(
        r.prune("planned", move |root| drop(git(root, &["update-ref", "refs/tags/peer", &id])))?,
        crate::ExitStatus::Success
    );
    assert!(r.has(&r.commit) && r.has(&r.tree) && r.has(&r.blob) && !r.has(&r.other), "ref");

    // While the roots are being read, and after.
    for point in ["planned", "read"] {
        let r = Expired::new()?;
        let entry = format!("100644,{},file", r.blob);
        let add = move |root: &Path| drop(git(root, &["update-index", "--add", "--cacheinfo", &entry]));
        assert_eq!(r.prune(point, add)?, crate::ExitStatus::Success);
        assert!(r.has(&r.blob) && !r.has(&r.commit) && !r.has(&r.other), "index entry at {point}");
    }

    let r = Expired::new()?;
    let id = r.commit.clone();
    let add = move |root: &Path| drop(git(root, &["worktree", "add", "-q", "--detach", "linked", &id]));
    assert_eq!(r.prune("planned", add)?, crate::ExitStatus::Success);
    assert!(r.has(&r.commit) && r.has(&r.blob) && !r.has(&r.other), "worktree");

    // Added while the roots were read, at a commit whose tree is already live.
    let r = Expired::new()?;
    let root = r.fixture.path();
    let old = String::from_utf8(git(root, &["commit-tree", "-m", "old", "HEAD^{tree}"]))?.trim_end().to_owned();
    set_modified(root, &old, std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800))?;
    let id = old.clone();
    let add = move |root: &Path| drop(git(root, &["worktree", "add", "-q", "--detach", "linked", &id]));
    assert_eq!(r.prune("read", add)?, crate::ExitStatus::Success);
    assert!(r.has(&old) && !r.has(&r.other), "worktree added during the read");

    // A writer that reuses an object refreshes its time: keep it and what it names.
    let r = Expired::new()?;
    let id = r.tree.clone();
    let touch = move |root: &Path| set_modified(root, &id, std::time::SystemTime::now()).expect("rewrite tree");
    assert_eq!(r.prune("settled", touch)?, crate::ExitStatus::Success);
    assert!(r.has(&r.tree) && r.has(&r.blob) && !r.has(&r.commit) && !r.has(&r.other), "rewritten");
    Ok(())
}

#[test]
fn prune_waits_for_a_pending_reference() -> Result<(), Box<dyn std::error::Error>> {
    let r = Expired::new()?;
    let id = r.commit.clone();
    let prepare = move |root: &Path| {
        let lock = root.join(".git/refs/tags/peer.lock");
        std::fs::write(&lock, format!("{id}\n")).expect("prepare reference");
        let published = lock.with_extension("");
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            std::fs::rename(lock, published).expect("publish reference");
        });
    };
    assert_eq!(r.prune("planned", prepare)?, crate::ExitStatus::Success);
    assert!(r.has(&r.commit) && r.has(&r.tree) && !r.has(&r.other));

    // One that stays pending stops the removal.
    let r = Expired::new()?;
    let stuck = |root: &Path| std::fs::write(root.join(".git/refs/tags/peer.lock"), "").expect("hold reference");
    assert!(r.prune("planned", stuck).is_err());
    assert!(r.has(&r.commit) && r.has(&r.other));
    Ok(())
}

#[test]
fn prune_waits_for_a_pack_to_get_its_index() -> Result<(), Box<dyn std::error::Error>> {
    let r = Expired::new()?;
    let root = r.fixture.path();
    git(root, &["repack", "-adq"]);
    let idx = super::catalogs::<fori_core::Sha1>(&root.join(".git/objects/pack"))?
        .pop()
        .expect("pack")
        .path
        .with_extension("idx");
    let aside = idx.with_extension("later");
    std::fs::rename(&idx, &aside)?;
    let install = move |_: &Path| {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            std::fs::rename(aside, idx).expect("install index");
        });
    };
    assert_eq!(r.prune("scanned", install)?, crate::ExitStatus::Success);
    assert!(!r.has(&r.other));
    Ok(())
}

#[test]
fn retention_reads_registrations_that_change_under_the_scan() -> Result<(), Box<dyn std::error::Error>> {
    use crate::fsck::RACE;
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path().to_owned();
    git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(&root, &["commit", "-qm", "initial", "--allow-empty"]);
    git(&root, &["worktree", "add", "-q", "--detach", "linked"]);
    git(&root.join("linked"), &["commit", "-qm", "linked only", "--allow-empty"]);
    let tree = String::from_utf8(git(&root, &["rev-parse", "HEAD^{tree}"]))?;
    let dangling = String::from_utf8(git(&root, &["commit-tree", "-m", "added late", tree.trim_end()]))?;
    let head = |dir: &Path| -> Result<fori_core::Id<fori_core::Sha1>, Box<dyn std::error::Error>> {
        Ok(fori_core::Id::parse(git(dir, &["rev-parse", "HEAD"]).trim_ascii_end())?)
    };
    let mut out = std::io::sink();
    let ctx = crate::Context {
        repo: fori_repo::Repository::discover(&root, &[])?,
        out: &mut out,
        cwd: root.clone(),
        optional_locks: false,
        overrides: Vec::new(),
        git_dir: None,
        storage: Default::default(),
        author_env: None,
        paging: false,
    };
    let objects = ctx.objects::<fori_core::Sha1>()?;

    // Gone while it is scanned and back as the same directory, as a new
    // registration that reuses the inode would be.
    let registration = root.join(".git/worktrees/linked");
    let away = root.join(".git/retired");
    let (from, to) = (registration.clone(), away.clone());
    RACE.with_borrow_mut(|race| {
        race.push_back(Box::new(|| ()));
        race.push_back(Box::new(move || std::fs::rename(from, to).expect("retire registration")));
        race.push_back(Box::new(move || std::fs::rename(away, registration).expect("restore registration")));
    });
    let roots = crate::prune::roots(&ctx, &objects)?;
    assert!(roots.contains(&head(&root.join("linked"))?), "reappeared worktree was not read");

    // Added after every listed worktree was scanned.
    let (dir, id) = (root.clone(), dangling.trim_end().to_owned());
    RACE.with_borrow_mut(|race| {
        race.push_back(Box::new(|| ()));
        race.push_back(Box::new(|| ()));
        race.push_back(Box::new(move || {
            git(&dir, &["worktree", "add", "-q", "--detach", "added", &id]);
        }));
    });
    let roots = crate::prune::roots(&ctx, &objects)?;
    assert!(roots.contains(&fori_core::Id::parse(dangling.trim_end().as_bytes())?), "added worktree was not read");
    Ok(())
}

#[test]
fn expiry_with_nothing_due_ignores_a_locked_table_list() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--ref-format=reftable"]);
    git(root, &["commit", "-qm", "initial", "--allow-empty"]);
    std::fs::write(root.join(".git/reftable/tables.list.lock"), "")?;
    let status = crate::options::dispatch(
        &["-C".into(), root.as_os_str().to_owned(), "reflog".into(), "expire".into(), "--all".into()],
        &mut std::io::sink(),
    )?;
    assert_eq!(status, crate::ExitStatus::Success);
    Ok(())
}

#[test]
fn prune_packed_leaves_the_shared_fanout() -> Result<(), Box<dyn std::error::Error>> {
    let fixture = crate::effects::claim::Claimed::scratch(None)?;
    let root = fixture.path();
    git(root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
    git(root, &["commit", "-qm", "initial", "--allow-empty"]);
    let tip = String::from_utf8(git(root, &["rev-parse", "HEAD"]))?;
    let (prefix, suffix) = tip.trim_ascii_end().split_at(2);
    let fanout = root.join(".git/objects").join(prefix);
    assert_eq!(std::fs::read_dir(&fanout)?.count(), 1);
    git(root, &["pack-objects", "--all", ".git/objects/pack/pack"]);
    let status = crate::options::dispatch(
        &["-C".into(), root.as_os_str().to_owned(), "prune-packed".into()],
        &mut std::io::sink(),
    )?;
    assert_eq!(status, crate::ExitStatus::Success);
    assert!(!fanout.join(suffix).exists() && fanout.is_dir());
    git(root, &["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]

fn duplicate_receipt_requires_unchanged_roots() -> Result<(), Box<dyn std::error::Error>> {
    let temp = crate::effects::claim::Claimed::scratch(None)?;
    for changed in [false, true] {
        let root = temp.path().join(if changed { "changed" } else { "unchanged" });
        std::fs::create_dir(&root)?;
        git(&root, &["init", "-q", "-b", "main", "--object-format=sha1"]);
        git(&root, &["config", "core.ignorecase", "false"]);
        git(&root, &["commit", "--allow-empty", "-qm", "base"]);
        git(&root, &["repack", "-adn"]);
        std::fs::write(root.join("payload"), b"young packed duplicate")?;
        let blob = String::from_utf8(git(&root, &["hash-object", "-w", "payload"]))?;
        let blob = blob.trim();
        git(&root, &["-c", "core.logAllRefUpdates=false", "update-ref", "refs/tags/young", blob]);
        let loose = root.join(".git/objects").join(&blob[..2]).join(&blob[2..]);
        assert!(loose.is_file());
        if changed {
            PAUSE.set(Some((Phase::Verified, &["update-ref", "-d", "refs/tags/young"])));
        }
        crate::options::dispatch(
            &["-C".into(), root.clone().into_os_string(), "repack".into(), "-adn".into()],
            &mut std::io::sink(),
        )?;
        assert_eq!(loose.is_file(), changed);
        git(&root, &["cat-file", "-e", blob]);
    }
    Ok(())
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
    for action in ["keep", "catalog", "replacement", "source"] {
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
        // The pack stays, so it stays indexed.
        assert!(old.with_extension("idx").exists() && !old.with_extension("idx-retiring").exists());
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
