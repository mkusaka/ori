//! Delta bases must be reachable from every island that can see their target.
use super::{Context, Error, HashKind, HashMap, HashSet, ObjectStore, PackOptions, Result, prune, ranges, revision};
use regex::bytes::{Regex, RegexBuilder};

// Git uses anchored POSIX EREs. Only translate forms with the same greedy
// captures here; in particular, do not interpret alternation as first-match.
fn pattern(raw: &[u8]) -> Result<Regex> {
    let mut rest = raw.strip_prefix(b"^").unwrap_or(raw);
    let mut expression = String::from("^");
    let mut groups = 0;
    while let Some((&byte, tail)) = rest.split_first() {
        if let Some(group) = ["(.*)", "([^/]+)", "([^/]*)"].into_iter().find(|s| rest.starts_with(s.as_bytes())) {
            groups += 1;
            if groups > 14 {
                return Err(Error::unsupported("too many delta island captures"));
            }
            expression.push_str(group);
            rest = &rest[group.len()..];
        } else if rest == b"$" {
            expression.push('$');
            break;
        } else if let Some(end) = rest.strip_prefix(b"\\.") {
            expression.push_str(r"\.");
            rest = end;
        } else {
            if b".^$[](){}*+?|\\".contains(&byte) {
                return Err(Error::unsupported("delta island pattern"));
            }
            if byte.is_ascii() {
                expression.push(char::from(byte));
            } else {
                expression.push_str(&format!("\\x{byte:02x}"));
            }
            rest = tail;
        }
    }
    RegexBuilder::new(&expression).unicode(false).build().map_err(|_| Error::unsupported("delta island pattern"))
}

fn island(patterns: &[Regex], name: &[u8]) -> Option<Vec<u8>> {
    let captures = patterns.iter().rev().find_map(|re| re.captures(name))?;
    let mut key = Vec::new();
    for group in captures.iter().skip(1).flatten() {
        if !key.is_empty() {
            key.push(b'-');
        }
        key.extend_from_slice(group.as_bytes());
    }
    Some(key)
}

pub(crate) fn configure<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, pack: &mut PackOptions) -> Result<()> {
    let cfg = &ctx.repo.config;
    let mut patterns = Vec::new();
    for (_, key, value) in cfg.entries() {
        if key == b"pack.island" {
            patterns.push(pattern(value.ok_or_else(|| Error::invalid("missing pack.island pattern"))?)?);
        }
    }
    let mut roots = std::collections::BTreeMap::<Vec<u8>, Vec<_>>::new();
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    ranges::ref_pages(refs.as_ref(), b"refs/", |page| {
        for row in page.rows() {
            if let Some(key) = island(&patterns, row.name) {
                roots.entry(key).or_default().push(row.id);
            }
        }
        Ok(())
    })?;
    if roots.is_empty() {
        return Ok(());
    }
    // Aliases of the same tip set need only one traversal and mask bit.
    // Compare exact sets, not a fingerprint, before sharing reachability.
    let mut unique = std::collections::BTreeMap::new();
    let core = cfg.get("pack.islandcore");
    for (name, mut tips) in roots {
        tips.sort_unstable();
        tips.dedup();
        *unique.entry(tips).or_insert(false) |= Some(name.as_slice()) == core;
    }
    if unique.len() > 63 {
        return Err(Error::unsupported("more than 63 delta islands"));
    }
    let mut masks = HashMap::new();
    for (i, (tips, core)) in unique.into_iter().enumerate() {
        let bit = if core { 1 } else { 2u64 << i };
        for id in prune::mark(store, tips, &mut HashSet::new())? {
            *masks.entry(id.as_bytes().to_vec()).or_insert(0u64) |= bit;
        }
    }
    pack.islands = Some(masks.into());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn island_keys_follow_git_captures() -> Result<()> {
        let patterns = [pattern(b"refs/heads/")?, pattern(br"^refs/heads/([^/]+)/(.*)/v\.1$")?];
        assert_eq!(island(&patterns, b"refs/heads/a/b/c/v.1"), Some(b"a-b/c".to_vec()));
        assert_eq!(island(&patterns, b"refs/heads/a/b/vX1"), Some(Vec::new()));
        assert_eq!(island(&patterns, b"refs/heads/a/b/v.10"), Some(Vec::new()));
        assert_eq!(island(&patterns, b"other/refs/heads/a/b/v.1"), None);
        assert_eq!(island(&[pattern(b"refs/\xff/(.*)")?], b"refs/\xff/\xfe"), Some(vec![0xfe]));
        assert!(pattern(b"refs/(one|two)").is_err());
        Ok(())
    }
}
