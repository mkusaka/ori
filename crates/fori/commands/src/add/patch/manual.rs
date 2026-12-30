//! With --no-auto-advance, jumping back to a file can undo an earlier
//! choice. Keep only the diff, IDs and observed metadata until the user quits.
use super::{Context, Edit, HashKind, Pieces, Selection, output_error};
use fori_core::{Error, Id, ObjectKind, Result, hash_object};
use std::io::BufRead;

pub(super) struct Pending<'a, H: HashKind> {
    pub create: bool,
    pub notice: Option<super::Binary<H>>,
    pub stage: super::Stage<'a>,
    pub old: Option<Id<H>>,
    pub new: Id<H>,
    pub mode: u32,
    pub work_mode: u32,
    pub stat: fori_index::StatData,
    pub header: Vec<u8>,
    pub pieces: Pieces,
}

pub(super) fn choose<'a, H: HashKind>(
    ctx: &mut Context<'_>,
    mut files: Vec<Option<Pending<'a, H>>>,
    input: &mut impl BufRead,
) -> Result<Vec<Selection<'a, H>>> {
    let store = ctx.objects::<H>()?;
    let mut old = Vec::new();
    let mut pos = 0usize;
    let count = files.len();
    while let Some(slot) = files.get_mut(pos) {
        // A binary file occupies a navigation slot but has no selectable hunks.
        let Some(file) = slot else {
            pos += 1;
            continue;
        };
        ctx.out.write_all(&file.header).map_err(output_error)?;
        let stage = file.stage;
        let source = if file.mode == 0o160000 {
            old = super::gitlink_line(file.old.ok_or_else(|| Error::invalid("missing gitlink base"))?);
            Edit::Stage(&old, stage)
        } else {
            Edit::Manual(&store, file.old, &mut old, stage)
        };
        let Some(next) = file.pieces.visit(ctx, input, source, pos, count)? else {
            break;
        };
        pos = next;
    }
    let mut selected = Vec::new();
    for file in files.into_iter().flatten() {
        if !file.pieces.any_selected() {
            continue;
        }
        if let Some(binary) = file.notice {
            selected.extend(binary.select(&store, file.stage.path, file.stat)?);
            continue;
        }
        old.clear();
        let tip = (file.mode == 0o160000).then_some(file.new);
        if let Some(id) = file.old {
            if tip.is_some() {
                old = super::gitlink_line(id);
            } else {
                store.read(&id, &mut old)?;
            }
        }
        let chosen = file.pieces.assemble()?;
        let Some(data) = file.stage.apply(&old, &chosen, super::Target::Stage(&file.pieces), None)? else { continue };
        let mode = if file.pieces.mode_selected() || file.old.is_none() || file.work_mode == 0 && data.is_empty() {
            file.work_mode
        } else {
            file.mode
        };
        let stat = if tip.is_none() && mode == file.work_mode && hash_object::<H>(ObjectKind::Blob, &data)? == file.new
        {
            file.stat
        } else {
            Default::default()
        };
        Selection { path: file.stage.path, tip, mode, data, stat }.interactive(&mut selected, file.create)?;
    }
    Ok(selected)
}
