use super::options::Options;
use crate::{Context, revision, signature, verify_signature};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_odb::ObjectStore;

/// Verify reduced tips in request order and stop at the first failure.
pub(super) fn tips<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    opts: &Options<'_>,
    replacements: &fori_history::Overrides<H>,
    ids: &[Id<H>],
) -> Result<()> {
    if !opts.verify_signatures {
        return Ok(());
    }
    for &id in ids {
        tip(ctx, objects, opts, id, replacements.resolve(id)?)?;
    }
    // A verifier can change a replacement ref between planning and publication.
    let current = crate::ranges::replacements(ctx)?;
    for &id in ids {
        if current.resolve(id)? != replacements.resolve(id)? {
            return Err(Error::invalid("merge replacement changed during verification"));
        }
    }
    Ok(())
}

fn tip<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    opts: &Options<'_>,
    id: Id<H>,
    physical: Id<H>,
) -> Result<()> {
    let mut raw = Vec::new();
    if objects.read(&physical, &mut raw)? != ObjectKind::Commit {
        return Err(Error::corrupt("expected commit"));
    }
    let commit = fori_history::Commit::<H>::parse(&raw)?;
    let mut payload = Vec::new();
    let mut armor = Vec::new();
    verify_signature::split_commit(&commit, &raw, &mut payload, &mut armor)?;
    let hex = id.hex();
    let short = revision::abbreviated(objects, id, &hex, revision::minimum(&ctx.repo.config, objects)?)?;
    let label = String::from_utf8_lossy(short);
    let missing = || Error::invalid(format!("Commit {label} does not have a GPG signature."));
    if armor.is_empty() {
        return Err(missing());
    }
    match signature::merge_check(ctx, &payload, &armor, commit.time)? {
        signature::Verdict::Good(signer) => {
            if !opts.quiet {
                ctx.line(&[b"Commit ".as_slice(), short, b" has a good GPG signature by ", &signer].concat())?;
            }
            Ok(())
        }
        signature::Verdict::Untrusted(signer) => Err(Error::invalid(format!(
            "Commit {label} has an untrusted GPG signature, allegedly by {}.",
            String::from_utf8_lossy(&signer)
        ))),
        signature::Verdict::Bad(signer) => Err(Error::invalid(format!(
            "Commit {label} has a bad GPG signature allegedly by {}.",
            String::from_utf8_lossy(&signer)
        ))),
        signature::Verdict::Missing => Err(missing()),
    }
}
