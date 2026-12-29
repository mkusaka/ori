use crate::{
    Context,
    effects::{hooks::Hook, sequence},
    pretty, ranges,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{Commit, Need, Page};
use fori_odb::ObjectStore;

/// Enumerate only commits brought in by this merge. Render before checkout:
/// a missing body or unavailable encoding must not leave a staged squash.
pub(super) fn message<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    old: Id<H>,
    new: &[Id<H>],
) -> Result<Vec<u8>> {
    let mut graph = ranges::history(ctx, store)?;
    let mut walk = graph.excluding(new, &[old], Default::default())?;
    let mut page = Page::default();
    let mut out = b"Squashed commit of the following:\n".to_vec();
    let format = pretty::Format { date: b"default".to_vec(), ..Default::default() };
    while walk.read_page(Need::Bodies, 256, &mut page)? {
        for (id, raw) in page.bodies() {
            let commit = Commit::<H>::parse(raw)?;
            if commit.parents().nth(1).is_some() {
                continue;
            }
            if commit.headers().any(|h| h.value(b"encoding").is_some()) {
                return Err(Error::unsupported("encoded squash message"));
            }
            let entry = pretty::Entry {
                id,
                commit,
                raw,
                encoding: None,
                store,
                minimum: 0,
                width: None,
                refs: &[],
                notes: &[],
            };
            out.push(b'\n');
            entry.render(&format, &mut out)?;
        }
    }
    Ok(out)
}

pub(super) fn publish(ctx: &mut Context<'_>, text: &[u8], stats: &[u8], action: &[u8]) -> Result<()> {
    ctx.line(b"Squash commit -- not updating HEAD")?;
    sequence::state(ctx, "SQUASH_MSG", text)?;
    ctx.out.write_all(stats).map_err(crate::output_error)?;
    ctx.hook(Hook::PostMerge(true, action))?;
    Ok(())
}
