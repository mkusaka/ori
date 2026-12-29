use super::{Repo, Test, fixture};
use fori_core::{HashKind, Id, Sha1, Sha256};
use fori_refs::{Files, LogCut, RefName, RefStore, Reftable};
use std::fs;

fn push<H: HashKind>(repo: &Repo, label: &str) -> Result<Id<H>, Box<dyn std::error::Error>> {
    fs::write(repo.0.join("tracked"), label)?;
    repo.git(&["add", "tracked"]);
    repo.git(&["stash", "push", "-qm", label]);
    Ok(Id::parse(repo.git(&["rev-parse", "refs/stash"]).trim_ascii())?)
}

fn check<H: HashKind>(algo: &str, tables: bool) -> Test {
    let repo = fixture(algo, tables, "log-cut")?;
    let dir = repo.0.join(".git");
    let store: Box<dyn RefStore<H>> =
        if tables { Box::new(Reftable::<H>::new(&dir)) } else { Box::new(Files::<H>::new(&dir, &dir)) };
    let name = RefName::new(b"refs/stash")?;
    let verify = |ids: &[Id<H>]| -> Test {
        assert_eq!(store.resolve(name)?.id, ids.first().copied());
        let actual = repo.git(&["stash", "list", "--format=%H"]);
        let expected: Vec<u8> = ids.iter().flat_map(|id| format!("{}\n", id.hex().as_str()).into_bytes()).collect();
        assert_eq!(actual, expected);
        Ok(())
    };
    // Pause after selection but before taking either backend's lock. Git
    // finishes a push in the gap, including when we saw just one entry.
    let a = push::<H>(&repo, "A")?;
    let stale_last = store.reflog(name)?.stash_cut(0)?;
    let b = push::<H>(&repo, "B")?;
    let selected = store.reflog(name)?.stash_cut(0)?;
    let third = push::<H>(&repo, "third")?;
    store.prune_log_update(name, selected, true)?;
    verify(&[third, a])?;
    store.prune_log_update(name, stale_last, true)?;
    verify(&[third])?;

    // Same object, same timestamp, different log message: neither stash
    // nor plain reflog deletion may accept a replacement at that position.
    let log = store.reflog(name)?;
    let stale = log.stash_cut(0)?;
    let stale_plain = log.delete_cut(0)?;
    repo.git(&["stash", "clear"]);
    assert!(store.prune_log_update(name, stale, true).is_err());
    repo.git(&["stash", "store", "-m", "replacement", third.hex().as_str()]);
    assert!(store.prune_log(name, stale_plain, false).is_err());
    assert!(store.prune_log_update(name, log.stash_cut(0)?, true).is_err());
    verify(&[third])?;
    let plain = store.reflog(name)?.delete_cut(0)?;
    repo.git(&["stash", "store", "-m", "newer", b.hex().as_str()]);
    store.prune_log_update(name, plain, true)?;
    verify(&[b])?;
    repo.git(&["pack-refs", "--all"]);
    store.prune_log_update(name, store.reflog(name)?.stash_cut(0)?, true)?;
    verify(&[])?;
    assert!(!store.reflog_exists(name)?);
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]
fn expiry_after_last_stash_does_not_recreate_log() -> Test {
    let repo = fixture("sha1", true, "expiry-after-drop")?;
    let store = Reftable::<Sha1>::new(repo.0.join(".git")).with_auto_compaction(false);
    let name = RefName::new(b"refs/stash")?;
    push::<Sha1>(&repo, "original")?;
    assert!(store.reflog_exists(name)?);
    store.prune_log_update(name, store.reflog(name)?.stash_cut(0)?, true)?;
    assert!(!store.reflog_exists(name)?);
    // Resume an expiry that listed the log before the drop, with tombstones still present.
    store.prune_log(name, LogCut::Before(0), false)?;
    assert!(!store.reflog_exists(name)?);
    assert!(!repo.git(&["reflog", "list"]).split(|b| *b == b'\n').any(|line| line == name.as_bytes()));
    Ok(())
}

#[test]
fn selected_log_entry_survives_concurrent_push_and_rejects_replacement() -> Test {
    for tables in [false, true] {
        check::<Sha1>("sha1", tables)?;
        check::<Sha256>("sha256", tables)?;
    }
    Ok(())
}
