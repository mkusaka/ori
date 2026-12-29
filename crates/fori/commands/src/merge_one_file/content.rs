use super::*;
use crate::unpack_file::temporary_name;
use fori_core::{FileMode, Reason, TempFile};
use fori_diff::text::merge::{Merger, Settings, Style};
use std::io::Write;

pub(super) fn merge<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    name: &[u8],
    ancestor: Option<Item<H>>,
    ours: Item<H>,
    theirs: Item<H>,
) -> Result<ExitStatus> {
    let label = String::from_utf8_lossy(name);
    for (mode, reason) in [(0o120000, "symbolic link changes"), (0o160000, "conflicting submodule changes")] {
        if ours.mode == mode || theirs.mode == mode {
            eprintln!("ERROR: {label}: Not merging {reason}.");
            return Ok(ExitStatus::Failure);
        }
    }
    let style = match ctx.repo.config.get("merge.conflictstyle") {
        None | Some(b"merge") => Style::Merge,
        Some(b"diff3") => Style::Diff3,
        Some(b"zdiff3") => Style::ZDiff3,
        _ => return Err(Error::unsupported("merge conflict style")),
    };
    let path = RepoPath::new(name)?;
    let tree = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let before = tree.stat(path)?;
    let mut cursor = base.index.cursor();
    let stage = cursor.get(name, 2)?;
    let mode = stage.map_or(ours.mode, |e| e.mode);
    if !matches!(mode, 0o100644 | 0o100755) {
        return Err(Error::unsupported("one-file stage two type"));
    }
    let store = ctx.objects::<H>()?;
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut data = [Vec::new(), Vec::new(), Vec::new()];
    let mut missing_empty = false;
    for (id, body) in [ours.id, theirs.id, ancestor.map_or(empty, |a| a.id)].into_iter().zip(&mut data) {
        match store.read(&id, body) {
            Ok(ObjectKind::Blob) => (),
            Ok(_) => return Err(Error::invalid("expected merge blob")),
            Err(e) if id == empty && ancestor.is_none() && matches!(e.reason(), Reason::Missing(_)) => {
                missing_empty = true
            }
            Err(e) => return Err(e),
        }
        if body.iter().take(8000).any(|&b| b == 0) {
            return Err(Error::unsupported("binary one-file merge"));
        }
    }
    let [left, right, old] = data;
    let labels = [temporary_name()?, temporary_name()?, temporary_name()?];
    let [a, b, c] = &labels;
    let settings =
        Settings { ours: a.as_bytes(), theirs: b.as_bytes(), base: c.as_bytes(), style, ..Default::default() };
    let (body, conflict) = if missing_empty {
        (left, true)
    } else {
        let outcome = Merger::default().merge_file(&old, &left, &right, settings)?;
        (outcome.data, outcome.conflicts != 0 || ancestor.is_none())
    };
    let announce = |ctx: &mut Context<'_>| -> Result<()> {
        if ancestor.is_some() {
            super::announce(ctx, b"Auto-merging ", name)?;
        } else {
            writeln!(ctx.out, "Added {label} in both, but differently.").map_err(output_error)?;
        }
        if missing_empty {
            eprintln!("fatal: unable to read blob object {empty}\nerror: Could not stat : No such file or directory");
        }
        Ok(())
    };
    if stage.is_none() {
        let tracked =
            cursor.get(name, 0)?.is_some() || cursor.get(name, 1)?.is_some() || cursor.get(name, 3)?.is_some();
        // checkout-index --stage=2 fails after the script has prepared the
        // three files. Preserve them for inspection without replacing a path.
        let root = ctx.root()?;
        for (file, bytes) in labels.iter().zip([&body, &right, &old]).take(if missing_empty { 2 } else { 3 }) {
            let mut temp = TempFile::new(root, FileMode::Private)?;
            temp.write_all(bytes).map_err(|e| Error::io("write", temp.path(), e))?;
            temp.persist_new(&root.join(file))?;
        }
        announce(ctx)?;
        let reason = if tracked { "does not exist at stage 2" } else { "is not in the cache" };
        eprintln!("git checkout-index: {label} {reason}");
        return Ok(ExitStatus::Failure);
    }
    let id = hash_object::<H>(ObjectKind::Blob, &body)?;
    let state = PathState {
        path,
        trees: Trees::One,
        index: Some(ours),
        target: Some(Item { id, mode }),
        disk: if before.is_some() { Disk::Modified } else { Disk::Missing },
    };
    let Decision::Ready(plan) = plan([state], Mode::Discard)? else {
        return Err(Error::invalid("one-file checkout refused"));
    };
    let failed = conflict || ours.mode != theirs.mode;
    let edit = || {
        if tree.stat(path)? != before {
            return Err(Error::invalid("merge destination changed"));
        }
        if !failed {
            store.write(ObjectKind::Blob, &body)?;
        }
        let mut body = Some(body);
        let stats =
            tree.execute(&plan, |_| Ok(vec![body.take().ok_or_else(|| Error::invalid("unexpected checkout batch"))?]))?;
        Ok(stats.into_iter().map(|stat| (name.to_vec(), stat)).collect())
    };
    if failed {
        let _held = LockedIndex::reserve(ctx, &base)?;
        edit()?;
    } else {
        let mut updates = Updates::for_image(&base);
        updates.push(name, Action::Stage(0, id, mode, Default::default(), Default::default()));
        LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?.publish_paths(ctx, edit)?;
    }
    announce(ctx)?;
    if failed {
        let mut msg = String::new();
        if conflict {
            msg.push_str("content conflict");
        }
        if ours.mode != theirs.mode {
            if conflict {
                msg.push_str(", ");
            }
            let prior = ancestor.map(|a| format!("{:o}", a.mode)).unwrap_or_default();
            msg.push_str(&format!("permissions conflict: {prior}->{:o},{:o}", ours.mode, theirs.mode));
        }
        eprintln!("ERROR: {msg} in {label}");
        return Ok(ExitStatus::Failure);
    }
    Ok(ExitStatus::Success)
}
