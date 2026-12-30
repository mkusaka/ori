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

fn witnessed<H: HashKind>(algo: &str, tables: bool) -> Test {
    let repo = fixture(algo, tables, "witnessed-cut")?;
    let dir = repo.0.join(".git");
    let store: Box<dyn RefStore<H>> =
        if tables { Box::new(Reftable::<H>::new(&dir)) } else { Box::new(Files::<H>::new(&dir, &dir)) };
    let name = RefName::new(b"refs/heads/topic")?;
    repo.git(&["branch", "topic"]);
    repo.git(&["branch", "twin"]);
    let report =
        |cut: LogCut<H>| -> fori_core::Result<_> { Ok(cut.with_witness(store.reflog(name)?, store.read(name)?)) };
    let image = || -> std::io::Result<_> {
        let mut files = std::collections::BTreeMap::new();
        let mut pending = vec![dir.clone()];
        while let Some(path) = pending.pop() {
            for item in fs::read_dir(path)? {
                let item = item?;
                if item.file_type()?.is_dir() {
                    pending.push(item.path());
                } else {
                    files.insert(item.path(), fs::read(item.path())?);
                }
            }
        }
        Ok(files)
    };
    let reject = |cut, update, message: &str| -> Test {
        let before = image()?;
        let result = if update { store.prune_log_update(name, cut, true) } else { store.prune_log(name, cut, false) };
        let error = result.expect_err("stale decision must not be published");
        assert!(!error.is_ref_published());
        assert!(error.to_string().contains(message), "{error}");
        assert_eq!(image()?, before);
        Ok(())
    };

    let append = || -> fori_core::Result<_> {
        let target = store.read(name)?;
        let log = store.reflog_for_edit(name)?;
        Ok(log.delete_cut(0)?.with_append_witness(&log, target))
    };
    let rows = |cut: LogCut<H>| -> fori_core::Result<_> { Ok(cut.with_log_witness(store.reflog_for_edit(name)?)) };
    reject(rows(LogCut::All)?, true, "reflog target")?;

    // A log-only peer changes neither the branch nor the selected entry.
    let tip = repo.git(&["rev-parse", "main"]);
    let tip = std::str::from_utf8(tip.trim_ascii())?;
    let log_only = report(store.reflog(name)?.delete_cut(0)?)?;
    repo.git(&["reflog", "write", "refs/heads/topic", tip, tip, "extra"]);
    reject(log_only, true, "reflog changed")?;
    repo.git(&["reflog", "delete", "topic@{0}"]);

    // Git finishes an append after the command's last read, before the backend takes its lock.
    let expire = report(LogCut::All)?;
    let expire_rows = rows(LogCut::All)?;
    let drop_rows = rows(LogCut::Drop)?;
    let drop_log = report(LogCut::Drop)?;
    let selected = report(store.reflog(name)?.delete_cut(0)?)?;
    let stale = LogCut::Stale { expiry: Box::new(report(LogCut::Before(0))?), broken: Default::default() };
    repo.git(&["update-ref", "-m", "peer", "refs/heads/topic", "side"]);
    for cut in [expire, drop_log, selected, stale, expire_rows, drop_rows] {
        reject(cut, false, "reflog changed")?;
    }

    // The visible rows can be restored byte-for-byte without restoring the tip.
    let remove = report(store.reflog(name)?.delete_cut(0)?)?;
    let original = append()?;
    let keep = rows(LogCut::Before(0))?;
    repo.git(&["update-ref", "-m", "advance", "refs/heads/topic", "main"]);
    repo.git(&["reflog", "delete", "topic@{0}"]);
    reject(remove, true, "reflog target changed")?;
    reject(original, true, "reflog target changed")?;
    store.prune_log(name, keep, false)?;
    assert_eq!(store.resolve(name)?.id, store.resolve(RefName::new(b"refs/heads/main")?)?.id);
    for target in ["refs/heads/main", "refs/heads/twin"] {
        let expire = report(LogCut::All)?;
        let entry = append()?;
        repo.git(&["symbolic-ref", "-m", "redirect", "refs/heads/topic", target]);
        repo.git(&["reflog", "delete", "topic@{0}"]);
        reject(expire, true, "reflog target changed")?;
        reject(entry, true, "reflog target changed")?;
    }
    let drop_log = report(LogCut::Drop)?;
    repo.git(&["update-ref", "--no-deref", "-m", "direct", "refs/heads/topic", "main"]);
    repo.git(&["reflog", "delete", "topic@{0}"]);
    reject(drop_log, false, "reflog target changed")?;

    // An edit to an unselected row matters, even with identical tip, count and selected entry.
    let first = report(store.reflog(name)?.delete_cut(1)?)?;
    let original = append()?;
    let original_rows = rows(LogCut::Drop)?;
    let replaced = store.reflog(name)?.delete_cut(0)?;
    repo.git(&["reflog", "delete", "topic@{0}"]);
    repo.git(&["update-ref", "-m", "replacement", "refs/heads/topic", "side"]);
    repo.git(&["update-ref", "-m", "advance", "refs/heads/topic", "main"]);
    repo.git(&["reflog", "delete", "topic@{0}"]);
    reject(first, true, "reflog changed")?;
    reject(original, true, "reflog changed")?;
    reject(original_rows, false, "reflog changed")?;
    // A fresh report cannot authorize a stale selection made before it.
    reject(report(replaced)?, true, "reflog entry changed")?;

    // Neither a new unrelated generation nor packing invalidates an unchanged report.
    let remove = report(store.reflog(name)?.delete_cut(0)?)?;
    repo.git(&["branch", "unrelated"]);
    repo.git(&["pack-refs", "--all"]);
    store.prune_log_update(name, remove, true)?;
    assert_eq!(store.reflog(name)?.entries().count(), 1);
    assert_eq!(store.resolve(name)?.id, store.resolve(RefName::new(b"refs/heads/main")?)?.id);
    store.prune_log(name, report(LogCut::All)?, false)?;
    assert!(store.reflog_exists(name)?);
    assert_eq!(store.reflog(name)?.entries().count(), 0);
    let disappeared = report(LogCut::All)?;
    let empty = rows(LogCut::All)?;
    store.prune_log(name, report(LogCut::Drop)?, false)?;
    reject(empty, false, "reflog")?;
    assert!(!store.reflog_exists(name)?);
    reject(disappeared, false, "reflog")?;
    assert!(!store.reflog_exists(name)?);

    // Absence is an expectation, not a request to skip the target comparison.
    repo.git(&["branch", "-D", "topic"]);
    repo.git(&["reflog", "write", "refs/heads/topic", tip, tip, "orphan"]);
    assert!(store.read(name)?.is_none());
    let orphan = report(LogCut::All)?;
    store.prune_log_update(name, report(LogCut::Before(0))?, false)?;
    assert!(store.read(name)?.is_none());
    repo.git(&["branch", "topic"]);
    repo.git(&["reflog", "delete", "topic@{0}"]);
    reject(orphan, true, "reflog target changed")?;

    // A suffix ending at the right tip is insufficient if it skips a transition.
    let original = append()?;
    let side = repo.git(&["rev-parse", "side"]);
    let side = std::str::from_utf8(side.trim_ascii())?;
    repo.git(&["reflog", "write", "refs/heads/topic", side, tip, "gap"]);
    reject(original, true, "reflog changed")?;
    repo.git(&["reflog", "delete", "topic@{0}"]);
    let original = append()?;
    repo.git(&["reflog", "write", "refs/heads/topic", tip, side, "no tip update"]);
    reject(original, true, "reflog target changed")?;
    repo.git(&["reflog", "delete", "topic@{0}"]);

    // A repeated selector keeps its first selection, not the peer's new tip.
    repo.git(&["update-ref", "-m", "selected", "refs/heads/topic", side]);
    let original = append()?;
    let stale = LogCut::Stale { expiry: Box::new(append()?), broken: Default::default() };
    let strict_expiry = LogCut::All.with_append_witness(&store.reflog_for_edit(name)?, store.read(name)?);
    repo.git(&["update-ref", "-m", "peer", "refs/heads/topic", tip]);
    reject(stale, true, "cannot combine stale expiry")?;
    reject(strict_expiry, true, "reflog changed")?;
    store.prune_log_update(name, original, true)?;
    assert_eq!(repo.git(&["reflog", "show", "--format=%gs", "topic"]).trim_ascii(), b"peer\norphan");
    assert_eq!(store.resolve(name)?.id, store.resolve(RefName::new(b"refs/heads/main")?)?.id);
    let original = append()?;
    repo.git(&["update-ref", "-m", "next", "refs/heads/topic", side]);
    repo.git(&["update-ref", "-m", "last", "refs/heads/topic", tip]);
    store.prune_log_update(name, original, true)?;
    assert_eq!(repo.git(&["reflog", "show", "--format=%gs", "topic"]).trim_ascii(), b"last\nnext\norphan");
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[test]
fn reported_reflog_and_immediate_target_must_match_under_lock() -> Test {
    for tables in [false, true] {
        witnessed::<Sha1>("sha1", tables)?;
        witnessed::<Sha256>("sha256", tables)?;
    }
    Ok(())
}

#[test]
fn log_only_edits_do_not_open_packed_refs() -> Test {
    let repo = fixture("sha1", false, "log-only")?;
    let dir = repo.0.join(".git");
    let store = Files::<Sha1>::new(&dir, &dir);
    let name = RefName::new(b"refs/heads/side")?;
    let packed = dir.join("packed-refs");
    let saved = dir.join("saved");
    fs::rename(&packed, &saved)?;
    fs::create_dir(&packed)?;
    assert!(store.read(name).is_err());
    let log = store.reflog_for_edit(name)?;
    assert_eq!(log.entries().count(), 1);
    let expire = LogCut::Stale { expiry: Box::new(LogCut::All.with_log_witness(log)), broken: Default::default() };
    store.prune_log(name, expire, false)?;
    let empty = store.reflog_for_edit(name)?;
    assert_eq!(empty.entries().count(), 0);
    store.prune_log(name, LogCut::Drop.with_log_witness(empty), false)?;
    store.prune_log(name, LogCut::Before(0), false)?;
    assert!(!store.reflog_exists(name)?);
    fs::remove_dir(&packed)?;
    fs::rename(saved, packed)?;
    assert!(store.read(name)?.is_some());
    repo.git(&["fsck", "--full", "--strict"]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn edit_reads_reject_redirects_and_nonregular_logs() -> Test {
    use std::os::unix::fs::symlink;
    let repo = fixture("sha1", false, "edit-read")?;
    let dir = repo.0.join(".git");
    let store = Files::<Sha1>::new(&dir, &dir);
    let name = RefName::new(b"refs/heads/main")?;
    let path = dir.join("logs/refs/heads/main");
    let saved = dir.join("saved");
    fs::rename(&path, &saved)?;
    let bytes = fs::read(&saved)?;
    symlink(&saved, &path)?;
    assert_eq!(store.reflog(name)?.entries().count(), 2);
    assert!(store.reflog_for_edit(name).is_err());
    assert!(store.prune_log(name, LogCut::All, false).is_err());
    assert_eq!(fs::read(&saved)?, bytes);
    fs::remove_file(&path)?;
    assert!(std::process::Command::new("mkfifo").arg(&path).status()?.success());
    assert!(store.reflog_for_edit(name).is_err());
    assert!(store.prune_log(name, LogCut::All, false).is_err());
    fs::remove_file(&path)?;
    fs::create_dir(&path)?;
    assert!(store.reflog_for_edit(name).is_err());
    fs::remove_dir(&path)?;
    fs::rename(&saved, &path)?;
    let heads = dir.join("logs/refs/heads");
    fs::rename(&heads, &saved)?;
    symlink(&saved, &heads)?;
    assert!(store.reflog_for_edit(name).is_err());
    fs::remove_file(&heads)?;
    fs::rename(&saved, &heads)?;
    assert_eq!(store.reflog_for_edit(name)?.entries().count(), 2);
    assert!(!dir.join("refs/heads/main.lock").exists());
    assert!(!dir.join("logs/refs/heads/main.lock").exists());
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
