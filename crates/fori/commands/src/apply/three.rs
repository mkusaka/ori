use super::{Options, image::Image, mail::Review, parse::Patch};
use fori_core::{Error, HashKind, ObjectKind, Result};
use fori_diff::text::merge::{Merger, Settings};
use fori_odb::{ObjectStore, Prefix};

// A clean three-way still stores the reconstructed patch side. Conflicted
// paths additionally need the two original sides for stages one and two.
pub(super) struct Sides {
    pub incoming: Vec<u8>,
    pub addition: bool,
    pub conflict: Option<(Vec<u8>, Option<Vec<u8>>)>,
}
pub(super) struct Merged {
    pub data: Vec<u8>,
    pub sides: Sides,
    pub errors: usize,
}
pub(super) fn attempt<H: HashKind>(
    store: &ObjectStore<H>,
    patch: &Patch<'_>,
    ours: Option<&[u8]>,
    opts: &Options,
    plan: &mut super::Plan,
) -> Result<Option<Merged>> {
    use std::io::Write;
    let notes = &mut plan.notes;
    if !opts.three
        || patch.new.is_none()
        || patch.old != patch.new
            && !patch.copy
            && patch.hunks.is_empty()
            && patch.binary.is_none()
            && !(patch.old.is_none() && opts.mail_subject.is_some())
    {
        return Ok(None);
    }
    let mut base = Vec::new();
    if patch.old.is_some() {
        let prefix = patch.index.map_or(&[][..], |(prefix, _)| prefix);
        let found = if (4..=2 * H::LEN).contains(&prefix.len()) { store.find_prefix(prefix)? } else { Prefix::None };
        let Prefix::One(id) = found else {
            if !opts.quiet {
                notes.extend_from_slice(b"error: repository lacks the necessary blob to perform 3-way merge.\n");
            }
            return Ok(None);
        };
        if store.read(&id, &mut base)? != ObjectKind::Blob {
            return Err(Error::invalid("three-way base is not a blob"));
        }
    }
    let (incoming, errors) = if let Some(binary) = &patch.binary {
        let Some(data) = binary.apply(Some(store), patch, &base)? else { return Ok(None) };
        (data, 0)
    } else {
        let mut image = Image::new(&base);
        for h in &patch.hunks {
            if !image.apply(h, &opts.rules)? {
                if opts.mail_subject.is_some() {
                    plan.rejected_base = true;
                    let path = String::from_utf8_lossy(patch.name()?);
                    writeln!(notes, "error: patch failed: {path}:{}\nerror: {path}: patch does not apply", h.old)
                        .map_err(crate::output_error)?;
                    notes.extend_from_slice(
                        b"error: Did you hand edit your patch?\nIt does not apply to blobs recorded in its index.\n",
                    );
                }
                return Ok(None);
            }
        }
        let errors = image.errors;
        (image.finish(), errors)
    };
    let Some(ours) = ours else {
        plan.progress.paths.insert(patch.name()?.to_vec(), Review::Deleted);
        // A modify/delete conflict has no stage two. Keep the incoming
        // version in the worktree so the user can resolve it explicitly.
        return Ok(Some(Merged {
            data: incoming.clone(),
            sides: Sides { incoming, addition: false, conflict: Some((base, None)) },
            errors,
        }));
    };
    let settings = Settings {
        base: if opts.mail_subject.is_some() { b"constructed fake ancestor" } else { b"base" },
        ours: if opts.mail_subject.is_some() { b"HEAD" } else { b"ours" },
        theirs: opts.mail_subject.as_deref().unwrap_or(b"theirs"),
        style: opts.style,
        favor: opts.favor,
        marker_size: opts.marker_size,
        ..Settings::low_level()
    };
    let result = if base == ours {
        fori_diff::text::merge::Outcome { data: incoming.clone(), ..Default::default() }
    } else if base == incoming || ours == incoming {
        fori_diff::text::merge::Outcome { data: ours.to_vec(), ..Default::default() }
    } else {
        Merger::default().merge(&base, ours, &incoming, settings)
    };
    if opts.mail_subject.is_some() {
        let review = match (patch.old.is_none(), result.conflicts != 0) {
            (true, _) if ours == incoming => None,
            (true, true) => Some(Review::AddConflict),
            (true, false) => Some(Review::AddMerged),
            (false, _) if base == ours => None,
            (false, true) => Some(Review::ContentConflict),
            (false, false) if base != incoming && ours != incoming => Some(Review::Merged),
            _ => Some(Review::Modified),
        };
        if let Some(review) = review {
            plan.progress.paths.insert(patch.name()?.to_vec(), review);
        }
    }
    let conflict = (result.conflicts != 0).then(|| (base, Some(ours.to_vec())));
    if !opts.quiet {
        let name = String::from_utf8_lossy(patch.name()?);
        let status = if conflict.is_some() { "with conflicts" } else { "cleanly" };
        writeln!(notes, "Applied patch to '{name}' {status}.").map_err(crate::output_error)?;
    }
    Ok(Some(Merged { data: result.data, sides: Sides { incoming, addition: patch.old.is_none(), conflict }, errors }))
}
