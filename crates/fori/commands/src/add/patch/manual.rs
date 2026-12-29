//! With --no-auto-advance, jumping back to a file can undo an earlier
//! choice. Keep only the diff, IDs and observed metadata until the user quits.
use super::{Context, HashKind, Pieces, Selection, Step, answer, output_error};
use fori_core::{Error, Id, ObjectKind, Result, hash_object};
use std::io::BufRead;

pub(super) struct Pending<'a, H: HashKind> {
    pub path: &'a [u8],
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
    mut files: Vec<Pending<'a, H>>,
    input: &mut impl BufRead,
) -> Result<Vec<Selection<'a>>> {
    let store = ctx.objects::<H>()?;
    let mut old = Vec::new();
    let mut pos = 0usize;
    let count = files.len();
    'files: while let Some(file) = files.get_mut(pos) {
        ctx.out.write_all(&file.header).map_err(output_error)?;
        loop {
            match file.pieces.ask(ctx.out, input)? {
                Step::Quit => break 'files,
                Step::Done => {
                    pos = if file.pieces.backwards {
                        pos.checked_sub(1).unwrap_or_else(|| count.saturating_sub(1))
                    } else if pos.saturating_add(1) < count {
                        pos.saturating_add(1)
                    } else {
                        0
                    };
                    break;
                }
                Step::Edit(mut draft) => {
                    old.clear();
                    if let Some(id) = file.old {
                        store.read(&id, &mut old)?;
                    }
                    loop {
                        draft = crate::config::editor::edit(ctx, "addp-hunk-edit.diff", &draft)?;
                        if draft.is_empty() || file.pieces.edited(&old, &draft)? {
                            break;
                        }
                        if answer(
                            ctx.out,
                            input,
                            b"Your edited hunk does not apply. Edit again (saying \"no\" discards!) [y/n]? ",
                        )? != b'y'
                        {
                            break;
                        }
                    }
                }
            }
        }
    }
    ctx.out.write_all(b"\n").map_err(output_error)?;
    let mut selected = Vec::new();
    for file in files {
        if !file.pieces.any_selected() {
            continue;
        }
        old.clear();
        if let Some(id) = file.old {
            store.read(&id, &mut old)?;
        }
        let chosen = file.pieces.assemble()?;
        let data = crate::apply::selected(&old, &chosen, false, true)?
            .ok_or_else(|| Error::invalid("patch does not apply"))?;
        let mode = if file.pieces.mode_selected() || file.old.is_none() || file.work_mode == 0 && data.is_empty() {
            file.work_mode
        } else {
            file.mode
        };
        let stat = if mode == file.work_mode && hash_object::<H>(ObjectKind::Blob, &data)? == file.new {
            file.stat
        } else {
            Default::default()
        };
        selected.push(Selection { path: file.path, mode, data, stat });
    }
    Ok(selected)
}
