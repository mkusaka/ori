use super::{Repo, Test, fixture};
use fori_core::{HashKind, Id, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, LogPolicy, RefName, RefStore, Reftable};
use std::{collections::BTreeMap, fs};

const ACTOR: &[u8] = b"Test <test@example.org> 1700000000 +0000";

fn image(repo: &Repo) -> std::io::Result<BTreeMap<String, Vec<u8>>> {
    fs::read_dir(repo.0.join(".git/reftable"))?
        .map(|file| {
            let file = file?;
            Ok((file.file_name().into_string().expect("table name"), fs::read(file.path())?))
        })
        .collect()
}

fn members(repo: &Repo) -> std::io::Result<Vec<(String, Vec<u8>)>> {
    let mut files = image(repo)?;
    let list = files.remove("tables.list").expect("manifest");
    let mut stack = Vec::new();
    for name in std::str::from_utf8(&list).expect("manifest names").lines() {
        let (range, _) = name.rsplit_once('-').expect("salted table");
        stack.push((range.to_owned(), files.remove(name).expect("listed once")));
    }
    assert!(files.is_empty(), "unlisted members or locks: {:?}", files.keys());
    Ok(stack)
}

fn edits<'a, H: HashKind>(
    branch: &'a str,
    backup: &'a str,
    old: Id<H>,
    new: Option<Id<H>>,
) -> fori_core::Result<[Edit<'a, H>; 2]> {
    Ok([
        Edit {
            name: RefName::new(branch.as_bytes())?,
            expected: Expected::Direct(old),
            change: new.map_or(Change::Delete, Change::Set),
            follow: Follow::NoDeref,
            message: if new.is_some() { b"filter-branch: rewrite" } else { b"filter-branch: delete" },
        },
        Edit {
            name: RefName::new(backup.as_bytes())?,
            expected: Expected::Missing,
            change: Change::Set(old),
            follow: Follow::NoDeref,
            message: b"filter-branch: backup",
        },
    ])
}

fn compare<H: HashKind>(algo: &str, branch: &str, delete: bool, logs: LogPolicy, auto: bool) -> Test {
    let git = fixture(algo, true, "rewrite-git")?;
    let ours = fixture(algo, true, "rewrite-ours")?;
    let backup = format!("refs/original/{branch}");
    let old = Id::<H>::parse(git.git(&["rev-parse", branch]).trim_ascii())?;
    let new = if delete {
        None
    } else {
        Some(Id::parse(
            git.git(&["rev-parse", if branch == "refs/heads/main" { "side" } else { "main" }]).trim_ascii(),
        )?)
    };
    let [rewrite, save] = edits(branch, &backup, old, new)?;
    let setting = match logs {
        LogPolicy::Normal => "core.logAllRefUpdates=true",
        LogPolicy::Existing => "core.logAllRefUpdates=false",
        LogPolicy::Always => "core.logAllRefUpdates=always",
    };
    let mut topology = Vec::new();
    for edit in [rewrite, save] {
        let mut cmd =
            git.command(&["-c", setting, "update-ref", "--no-deref", "-m", std::str::from_utf8(edit.message)?]);
        cmd.env("GIT_TEST_REFTABLE_AUTOCOMPACTION", if auto { "1" } else { "0" });
        let name = std::str::from_utf8(edit.name.as_bytes())?;
        if let Change::Set(id) = edit.change {
            cmd.args([name, &id.to_string()]);
        } else {
            cmd.args(["-d", name]);
        }
        cmd.arg(if edit.name == rewrite.name { old } else { Id::null() }.to_string());
        let output = cmd.output()?;
        assert!(output.status.success(), "{output:?}");
        topology.push(members(&git)?.into_iter().map(|(range, _)| range).collect::<Vec<_>>());
    }
    let store = Reftable::new(ours.0.join(".git")).with_auto_compaction(auto);
    store.rewrite_with_backup(rewrite, save, ACTOR, logs)?;
    for args in [
        &["show-ref", "--head"][..],
        &["reflog", "list"],
        &["reflog", "show", "--all", "--format=%gD:%H:%gs"],
        &["refs", "verify"],
        &["fsck", "--full", "--strict"],
    ] {
        assert_eq!(ours.git(args), git.git(args), "{algo} {args:?}");
    }
    let expected = members(&git)?;
    let actual = members(&ours)?;
    assert_eq!(actual.len(), expected.len(), "{topology:?}");
    for ((a, bytes), (b, control)) in actual.iter().zip(&expected) {
        assert_eq!(a, b, "{topology:?}");
        let offset = bytes.iter().zip(control).take_while(|(x, y)| x == y).count();
        assert!(
            bytes == control,
            "{algo} {branch} {delete} {logs:?} {a} byte {offset}: {} vs {}",
            bytes.len(),
            control.len()
        );
    }
    eprintln!("{algo} {branch} delete={delete} {logs:?} auto={auto} {topology:?}");
    let committed = image(&ours)?;
    assert!(store.rewrite_with_backup(rewrite, save, ACTOR, logs).is_err());
    assert_eq!(image(&ours)?, committed);
    Ok(())
}

fn refusals<H: HashKind>(algo: &str) -> Test {
    let repo = fixture(algo, true, "rewrite-refusal")?;
    let dir = repo.0.join(".git");
    let store = Reftable::<H>::new(&dir);
    let branch = "refs/heads/main";
    let backup = "refs/original/refs/heads/main";
    let old = Id::parse(repo.git(&["rev-parse", branch]).trim_ascii())?;
    let new = Id::parse(repo.git(&["rev-parse", "side"]).trim_ascii())?;
    let [rewrite, save] = edits(branch, backup, old, Some(new))?;
    let refuse = |backend: &Reftable<H>, change, create, actor: &[u8]| -> Test {
        let before = image(&repo)?;
        let err = backend.rewrite_with_backup(change, create, actor, LogPolicy::Normal).expect_err("unsafe rewrite");
        assert!(!err.is_ref_published());
        assert_eq!(before, image(&repo)?);
        Ok(())
    };
    let linked = Reftable::with_common_dir(&dir, repo.0.join("other"));
    refuse(&linked, rewrite, save, ACTOR)?;
    refuse(&store, rewrite, save, b"bad\nactor")?;
    for change in [
        Edit { expected: Expected::Id(old), ..rewrite },
        Edit { follow: Follow::Dereference, ..rewrite },
        Edit { change: Change::Set(old), ..rewrite },
        Edit { change: Change::Set(Id::null()), ..rewrite },
        Edit { change: Change::Symbolic(save.name), ..rewrite },
    ] {
        refuse(&store, change, save, ACTOR)?;
    }
    for create in [
        Edit { expected: Expected::Any, ..save },
        Edit { follow: Follow::Dereference, ..save },
        Edit { change: Change::Set(new), ..save },
        Edit { name: rewrite.name, ..save },
        Edit { name: RefName::new(b"refs/original/refs/heads/other")?, ..save },
        Edit { message: b"bad\0message", ..save },
    ] {
        refuse(&store, rewrite, create, ACTOR)?;
    }
    let guard = dir.join("reftable/tables.list.lock");
    fs::write(&guard, b"peer")?;
    refuse(&store, rewrite, save, ACTOR)?;
    fs::remove_file(guard)?;
    // Prime the cache, then install competing values through a separate writer.
    assert_eq!(store.resolve(rewrite.name)?.id, Some(old));
    repo.git(&["update-ref", backup, "side"]);
    refuse(&store, rewrite, save, ACTOR)?;
    repo.git(&["symbolic-ref", backup, "refs/heads/unborn"]);
    refuse(&store, rewrite, save, ACTOR)?;
    repo.git(&["symbolic-ref", "--delete", backup]);
    repo.git(&["update-ref", "refs/original/refs/heads", "side"]);
    refuse(&store, rewrite, save, ACTOR)?;
    repo.git(&["update-ref", "-d", "refs/original/refs/heads"]);
    repo.git(&["update-ref", branch, "side"]);
    refuse(&store, rewrite, save, ACTOR)?;
    repo.git(&["update-ref", "refs/heads/peer", &old.to_string()]);
    repo.git(&["symbolic-ref", branch, "refs/heads/peer"]);
    refuse(&store, rewrite, save, ACTOR)?;
    refuse(&store, Edit { change: Change::Delete, ..rewrite }, save, ACTOR)?;
    repo.git(&["refs", "verify"]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn direct_writers_reject_replaced_cached_inputs() -> Test {
    for operation in ["rewrite", "expire", "drop", "stash", "absent"] {
        let repo = fixture("sha1", true, &format!("direct-{operation}"))?;
        let git = repo.0.join(".git");
        let dir = git.join("reftable");
        let list = dir.join("tables.list");
        let store = Reftable::<Sha1>::new(&git);
        let branch = "refs/heads/side";
        if operation == "stash" {
            repo.git(&["update-ref", "--create-reflog", "refs/stash", "side"]);
        }
        let target = match operation {
            "stash" => "refs/stash",
            "absent" => "refs/heads/added",
            _ => branch,
        };
        let name = RefName::new(target.as_bytes())?;
        repo.git(&["pack-refs", "--all"]);
        let original = fs::read_to_string(&list)?;
        let old = store.resolve(RefName::new(branch.as_bytes())?)?.id.ok_or("missing side")?;
        let cached = store.reflog(name)?;
        repo.git(&["update-ref", target, "main"]);
        repo.git(&["pack-refs", "--all"]);
        let latest = fs::read_to_string(&list)?;
        assert_eq!((original.lines().count(), latest.lines().count()), (1, 1));
        fs::rename(dir.join(latest.trim_end()), dir.join(original.trim_end()))?;
        fs::write(&list, original)?;
        let expected = super::table_image(&[&dir], None)?;
        let current = repo.git(&["rev-parse", target]);
        assert_ne!(Id::parse(current.trim_ascii())?, old);
        let result = match operation {
            "rewrite" => {
                let [edit, backup] = edits(branch, "refs/original/refs/heads/side", old, None)?;
                store.rewrite_with_backup(edit, backup, ACTOR, LogPolicy::Normal)
            }
            "stash" => store.prune_log_update(name, cached.stash_cut(0)?, true),
            "drop" => store.prune_log(name, fori_refs::LogCut::Drop, false),
            _ => store.prune_log(name, fori_refs::LogCut::All, true),
        };
        assert!(result.is_err(), "accepted stale {operation}");
        assert_eq!(super::table_image(&[&dir], None)?, expected);
        assert!(!dir.join("tables.list.lock").exists());
        assert_eq!(repo.git(&["rev-parse", target]), current);
        repo.git(&["fsck", "--full", "--strict"]);
    }
    Ok(())
}

#[test]
fn rewrite_refusals_preserve_the_entire_stack() -> Test {
    refusals::<Sha1>("sha1")?;
    refusals::<Sha256>("sha256")
}

#[test]
fn rewrite_matches_sequential_git_tables() -> Test {
    for (branch, delete, logs, auto) in [
        ("refs/heads/main", false, LogPolicy::Normal, true),
        ("refs/heads/side", false, LogPolicy::Always, true),
        ("refs/heads/side", true, LogPolicy::Existing, true),
        ("refs/heads/main", false, LogPolicy::Always, false),
        ("refs/heads/side", true, LogPolicy::Normal, false),
    ] {
        compare::<Sha1>("sha1", branch, delete, logs, auto)?;
        compare::<Sha256>("sha256", branch, delete, logs, auto)?;
    }
    Ok(())
}
