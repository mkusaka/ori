use super::{Options, image::Image, parse::Patch};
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
) -> Result<Option<Merged>> {
    if !opts.three || patch.new.is_none() || patch.hunks.is_empty() && patch.binary.is_none() {
        return Ok(None);
    }
    let mut base = Vec::new();
    if patch.old.is_some() {
        let Some((prefix, _)) = patch.index else { return Ok(None) };
        if prefix.len() < 4 || prefix.len() > 2 * H::LEN {
            return Ok(None);
        }
        let Prefix::One(id) = store.find_prefix(prefix)? else { return Ok(None) };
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
                return Ok(None);
            }
        }
        let errors = image.errors;
        (image.finish(), errors)
    };
    let Some(ours) = ours else {
        // A modify/delete conflict has no stage two. Keep the incoming
        // version in the worktree so the user can resolve it explicitly.
        return Ok(Some(Merged {
            data: incoming.clone(),
            sides: Sides { incoming, addition: false, conflict: Some((base, None)) },
            errors,
        }));
    };
    let settings = Settings {
        base: b"base",
        ours: if opts.mail_subject.is_some() { b"HEAD" } else { b"ours" },
        theirs: opts.mail_subject.as_deref().unwrap_or(b"theirs"),
        style: opts.style,
        favor: opts.favor,
        ..Settings::low_level()
    };
    let result = if base == ours {
        fori_diff::text::merge::Outcome { data: incoming.clone(), ..Default::default() }
    } else if base == incoming || ours == incoming {
        fori_diff::text::merge::Outcome { data: ours.to_vec(), ..Default::default() }
    } else {
        Merger::default().merge(&base, ours, &incoming, settings)
    };
    let conflict = (result.conflicts != 0).then(|| (base, Some(ours.to_vec())));
    if !opts.quiet {
        let name = String::from_utf8_lossy(patch.name()?);
        let status = if conflict.is_some() { "with conflicts" } else { "cleanly" };
        eprintln!("Applied patch to '{name}' {status}.");
    }
    Ok(Some(Merged { data: result.data, sides: Sides { incoming, addition: patch.old.is_none(), conflict }, errors }))
}
