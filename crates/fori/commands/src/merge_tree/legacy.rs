//! Report the three-tree comparison without writing objects or staging conflicts.
use crate::{
    Context, ExitStatus, checkout_index, merge, output_error, ranges, revision,
    stage::{Snapshot, Store},
};
use fori_core::{Error, HashKind, Id, RepoPath, Result};
use fori_diff::{
    DIRECTORY, Item, ReadTrees, TreeIter,
    merge::MergeDriver,
    text::{
        self,
        merge::{Driver, Favor, Settings},
    },
};
use std::collections::BTreeMap;

pub(super) fn report<H: HashKind>(ctx: &mut Context<'_>, names: [&[u8]; 3]) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let resolve = |name| revision::tree(&objects, revision::resolve::<H>(ctx, name)?.id, &mut Vec::new());
    let roots = [Some(resolve(names[0])?), Some(resolve(names[1])?), Some(resolve(names[2])?)];
    let trees = Store(&objects).materialize(ctx)?;
    let replacements = ranges::replacements(ctx)?;
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut cleaner = fori_work::Cleaner::with_blobs(
        &ctx.repo,
        &snapshot.index,
        checkout_index::blobs(&objects, "expected attribute blob"),
    )?;
    let config = &ctx.repo.config;
    let mut differ = text::Workspace::default();
    let mut merger = text::merge::Merger::default();
    let out = &mut ctx.out;
    let mut body = Vec::new();
    let load = |item: Option<Item<H>>| -> Result<Vec<u8>> {
        let mut data = Vec::new();
        if let Some(item) = item {
            merge::read_blob(&objects, replacements.resolve(item.id)?, &mut data)?;
        }
        Ok(data)
    };
    walk(&trees, roots, &mut Vec::new(), 0, &mut |path, [base, ours, theirs], resolved| {
        let old = load(ours)?;
        let new = if resolved {
            load(theirs)?
        } else if let (Some(_), Some(_)) = (ours, theirs) {
            let attrs = cleaner.checkout_attributes(path)?;
            let attrs = merge::selection(&attrs, config, None)?;
            let mut settings =
                Settings { ours: b".our", theirs: b".their", marker_size: attrs.marker_size, ..Settings::low_level() };
            match attrs.driver {
                MergeDriver::Text => (),
                MergeDriver::Binary => settings.driver = Driver::Binary,
                MergeDriver::Union => settings.favor = Favor::Union,
                _ => return Err(Error::unsupported("legacy merge driver")),
            }
            let result = merger.merge(&load(base)?, &old, &load(theirs)?, settings);
            if result.binary && result.conflicts != 0 {
                eprintln!("warning: Cannot merge binary files: {} (.our vs. .their)", String::from_utf8_lossy(path));
            }
            result.data
        } else if base.is_none() {
            load(ours.or(theirs))?
        } else {
            Vec::new()
        };
        let heading = if resolved {
            "merged"
        } else {
            match (base.is_some(), ours.is_some(), theirs.is_some()) {
                (false, false, _) => "added in remote",
                (false, true, true) => "added in both",
                (false, true, false) => "added in local",
                (true, true, true) => "changed in both",
                (true, false, true) => "removed in local",
                (true, true, false) => "removed in remote",
                (true, false, false) => "removed in both",
            }
        };
        writeln!(out, "{heading}").map_err(output_error)?;
        let rows = if resolved {
            [("result", theirs), ("our", ours), ("their", None)]
        } else {
            [("base", base), ("our", ours), ("their", theirs)]
        };
        for (label, item) in rows {
            if let Some(item) = item {
                write!(out, "  {label:6} {:o} {} ", item.mode, item.id).map_err(output_error)?;
                out.write_all(path).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
            }
        }
        body.clear();
        let diff = text::Options { indent_heuristic: false, ..Default::default() };
        differ.unified(
            &old,
            &new,
            text::Unified { diff, driver: "", force_text: true, ..Default::default() },
            &mut body,
        )?;
        out.write_all(&body).map_err(output_error)
    })?;
    Ok(ExitStatus::Success)
}

fn walk<H: HashKind>(
    store: &impl ReadTrees<H>,
    roots: [Option<Id<H>>; 3],
    path: &mut Vec<u8>,
    depth: usize,
    emit: &mut impl FnMut(&[u8], [Option<Item<H>>; 3], bool) -> Result<()>,
) -> Result<()> {
    if depth == 128 {
        return Err(Error::unsupported("deep merge-tree comparison"));
    }
    if roots[1] == roots[2] || roots[0] == roots[2] {
        return Ok(());
    }
    let mut entries = BTreeMap::new();
    let mut raw = Vec::new();
    for (side, root) in roots.into_iter().enumerate() {
        if let Some(root) = root {
            raw.clear();
            store.read_tree(root, &mut raw)?;
            for entry in TreeIter::<H>::new(&raw) {
                let entry = entry?;
                let row = entries.entry(entry.name.to_vec()).or_insert([None; 3]);
                *row.get_mut(side).ok_or_else(|| Error::corrupt("invalid merge-tree side"))? = Some(entry.item);
            }
        }
    }
    let mut entries: Vec<_> = entries.into_iter().collect();
    entries.sort_by(|(a, aa), (b, bb)| {
        let tail =
            |items: &[Option<Item<H>>; 3]| if items.iter().flatten().all(|e| e.mode == DIRECTORY) { b'/' } else { 0 };
        a.iter().copied().chain([tail(aa)]).cmp(b.iter().copied().chain([tail(bb)]))
    });
    let len = path.len();
    for (name, items) in entries {
        let [base, ours, theirs] = items;
        if ours == theirs || base == theirs {
            continue;
        }
        path.extend_from_slice(&name);
        RepoPath::new(path)?;
        if base.is_some() && base == ours && theirs.is_some_and(|e| e.mode != DIRECTORY) {
            emit(path, items, true)?;
        } else {
            let dirs = items.map(|e| e.filter(|e| e.mode == DIRECTORY).map(|e| e.id));
            if dirs.iter().any(Option::is_some) {
                path.push(b'/');
                walk(store, dirs, path, depth + 1, emit)?;
                path.pop();
            }
            let files = items.map(|e| e.filter(|e| e.mode != DIRECTORY));
            if files.iter().any(Option::is_some) {
                emit(path, files, false)?;
            }
        }
        path.truncate(len);
    }
    Ok(())
}
