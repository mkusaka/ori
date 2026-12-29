//! Delta bases must be reachable from every island that can see their target.
use super::{Context, Error, HashKind, HashMap, HashSet, ObjectStore, PackOptions, Result, prune, ranges, revision};

pub(super) fn configure<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, pack: &mut PackOptions) -> Result<()> {
    let cfg = &ctx.repo.config;
    let mut patterns = Vec::new();
    for (_, key, value) in cfg.entries() {
        if key != b"pack.island" {
            continue;
        }
        let raw = value.ok_or_else(|| Error::invalid("missing pack.island pattern"))?;
        let raw = raw.strip_prefix(b"^").unwrap_or(raw);
        // Restrict matches to the common prefix and single capture forms.
        let (prefix, suffix) = if let Some(i) = raw.windows(4).position(|part| part == b"(.*)") {
            (&raw[..i], Some(&raw[i + 4..]))
        } else {
            (raw, None)
        };
        if prefix.iter().chain(suffix.unwrap_or_default()).any(|b| b".^$[](){}*+?|\\".contains(b)) {
            return Err(Error::unsupported("delta island pattern"));
        }
        patterns.push((prefix, suffix));
    }
    let mut roots = HashMap::<Vec<u8>, Vec<_>>::new();
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    ranges::ref_pages(refs.as_ref(), b"refs/", |page| {
        for row in page.rows() {
            for &(prefix, suffix) in patterns.iter().rev() {
                let Some(rest) = row.name.strip_prefix(prefix) else { continue };
                let name = match suffix {
                    None => &[][..],
                    Some([]) => rest,
                    Some(end) => {
                        let Some(i) = rest.windows(end.len()).rposition(|s| s == end) else { continue };
                        &rest[..i]
                    }
                };
                roots.entry(name.to_vec()).or_default().push(row.id);
                break;
            }
        }
        Ok(())
    })?;
    if roots.is_empty() {
        return Ok(());
    }
    let mut masks = HashMap::new();
    for (i, (name, tips)) in roots.into_iter().enumerate() {
        if i >= 63 {
            return Err(Error::unsupported("more than 63 delta islands"));
        }
        let bit = if Some(name.as_slice()) == cfg.get("pack.islandcore") { 1 } else { 2u64 << i };
        for id in prune::mark(store, tips, &mut HashSet::new())? {
            *masks.entry(id.as_bytes().to_vec()).or_insert(0u64) |= bit;
        }
    }
    pack.islands = Some(masks.into());
    Ok(())
}
