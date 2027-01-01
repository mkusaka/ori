use super::{Context, Listing, output_error, ranges};
use crate::patch_id::Upstream;
use crate::pretty::display_parents;
use fori_core::{HashKind, Id, Result};
use fori_history::{Commit, History, Walk};
use fori_odb::ObjectStore;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Marks {
    pub prefixes: Vec<u8>,
    pub deferred: Option<fori_core::Error>,
}

pub(super) fn select<'h, 's, H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    history: &'h mut History<'s, H>,
    list: &mut Listing<'_>,
    range: &ranges::Range<H>,
    left: &HashSet<Id<H>>,
    marks: &mut Marks,
) -> Result<Option<Walk<'h, 's, H>>> {
    let mut skip = std::mem::take(&mut list.walk.skip);
    let mut remaining = list.walk.max_count.take().unwrap_or(usize::MAX);
    let reverse = std::mem::take(&mut list.walk.reverse);
    // Boundary rows name all unshown parents, even for first-parent traversal.
    list.walk.rewrite_parents |= list.boundary && !list.has_paths();
    let mut rows = Vec::new();
    let mut edges = Vec::new();
    let mut parents = Vec::new();
    let mut shown = HashSet::new();
    let mut equal = 0;
    let mut lhs = 0;
    let mut total = 0usize;
    let paths = list.walk.paths.clone();
    let include = |path: &[u8]| {
        if let Some(spec) = &list.patterns {
            return spec.matches(path, None);
        }
        Ok(paths.is_empty()
            || paths.iter().any(|p| path == p || path.strip_prefix(p.as_slice()).is_some_and(|s| s.starts_with(b"/"))))
    };
    let mut comparison = if (list.cherry_pick || list.cherry_mark) && !range.left.is_empty() {
        let [a, b] = range.tips.as_slice() else { return Err(fori_core::Error::unsupported("multiple cherry ranges")) };
        Some((
            (list.only_left != Some(true))
                .then(|| Upstream::filtered(store, history, *a, *b, &paths, Some(&include)))
                .transpose()?,
            (list.only_left != Some(false))
                .then(|| Upstream::filtered(store, history, *b, *a, &paths, Some(&include)))
                .transpose()?,
        ))
    } else {
        None
    };
    let mut raw = Vec::new();
    let mut scratch = Vec::new();
    let use_walk_boundary = !list.has_paths() || list.exclude_promisor;
    let order = list.walk.order;
    let options = std::mem::take(&mut list.walk);
    let mut walk = if let Some(sorted) = list.no_walk.filter(|_| range.negative.is_empty()) {
        history.tip_walk(&range.tips, options, sorted)?
    } else if list.objects {
        history.excluding_full(&range.tips, &range.negative, options)?
    } else {
        history.excluding(&range.tips, &range.negative, options)?
    };
    let count = list.count && !list.disk_usage;
    let search = list.search.take();
    let plain = crate::pretty::Format::default();
    if list.children && !count {
        walk.prepare_children()?;
    }
    let mut deferred = None;
    while remaining != 0 || comparison.is_some() {
        let Some(id) = walk.next() else { break };
        let id = match id {
            Ok(id) => id,
            Err(err) if list.exclude_promisor && !reverse && !count => {
                deferred = Some(err);
                break;
            }
            Err(err) => return Err(err),
        };
        let side = left.contains(&id);
        if list.only_left.is_some_and(|wanted| side != wanted) {
            continue;
        }
        let mut same = false;
        if let Some((a, b)) = &mut comparison
            && let Some(index) = if side { b } else { a }
        {
            same = index.contains_commit(store, &mut walk, id, &mut parents)?;
        }
        if !(same && list.cherry_pick)
            && let Some(filter) = &search
        {
            store.read(&walk.overrides().resolve(id)?, &mut raw)?;
            let commit = walk.display_commit(id, &raw)?;
            if !filter.matches(&raw, commit.message(), &plain, &mut scratch)? {
                continue;
            }
        }
        if same && list.cherry_pick {
            // Patch-equivalent commits are already shown for boundary purposes.
            if list.boundary {
                shown.insert(id);
            }
            continue;
        }
        if list.quiet && !list.disk_usage {
            walk.discard_topo_parents(id);
            continue;
        }
        if remaining == 0 {
            continue;
        }
        if skip != 0 {
            skip -= 1;
            continue;
        }
        remaining -= 1;
        total += 1;
        let mark = if same {
            equal += 1;
            b'='
        } else if list.sides {
            if side {
                lhs += 1;
                b'<'
            } else {
                b'>'
            }
        } else if list.cherry_mark {
            b'+'
        } else {
            0
        };
        if !count {
            rows.push(id);
            marks.prefixes.push(mark);
        }
        if list.boundary {
            shown.insert(id);
            if walk.rewritten_parents(id, &mut parents)? {
                edges.extend_from_slice(&parents);
            } else {
                store.read(&walk.overrides().resolve(id)?, &mut raw)?;
                edges.extend(display_parents(&Commit::<H>::parse(&raw)?, walk.graft_parents(id)));
            }
        }
        walk.discard_topo_parents(id);
    }
    if list.boundary && deferred.is_none() {
        let sorted = crate::log::boundaries::sort_with(&mut edges, &shown, order, |id, out| {
            if use_walk_boundary || walk.unparsed_boundary(id) {
                return walk.boundary_row(id, out);
            }
            store.read(&walk.overrides().resolve(id)?, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            out.extend(display_parents(&commit, walk.graft_parents(id)));
            Ok(if order == fori_history::Order::AuthorDate { commit.author_time() } else { commit.time })
        });
        // Forward output precedes loading the boundary author dates.
        if let Err(err) = sorted {
            if reverse || count {
                return Err(err);
            }
            deferred = Some(err);
        } else if count {
            total += edges.len();
            if list.sides {
                lhs += edges.iter().filter(|id| left.contains(id)).count();
            }
        } else {
            rows.extend(edges.into_iter().rev());
            marks.prefixes.resize(rows.len(), b'-');
        }
    }
    if count {
        if list.sides {
            write!(ctx.out, "{lhs}\t").map_err(output_error)?;
        }
        write!(ctx.out, "{}", total.saturating_sub(equal + lhs)).map_err(output_error)?;
        if list.cherry_mark {
            write!(ctx.out, "\t{equal}").map_err(output_error)?;
        }
        writeln!(ctx.out).map_err(output_error)?;
        return deferred.map_or(Ok(None), Err);
    }
    if !reverse {
        rows.reverse();
        marks.prefixes.reverse();
    }
    marks.deferred = deferred;
    walk.output_selected(rows);
    Ok(Some(walk))
}
