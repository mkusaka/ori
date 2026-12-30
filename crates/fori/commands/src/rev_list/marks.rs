use super::{Context, ExitStatus, Listing, output_error, ranges, revision};
use crate::patch_id::Upstream;
use fori_core::{HashKind, Id, Result};
use fori_history::{Commit, History};
use fori_odb::ObjectStore;
use std::collections::HashSet;

pub(super) fn show<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    mut list: Listing<'_>,
    range: &ranges::Range<H>,
    left: &HashSet<Id<H>>,
) -> Result<ExitStatus> {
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
            Upstream::filtered(store, history, *a, *b, &paths, Some(&include))?,
            Upstream::filtered(store, history, *b, *a, &paths, Some(&include))?,
        ))
    } else {
        None
    };
    let mut raw = Vec::new();
    let mut scratch = Vec::new();
    let use_walk_boundary = !list.has_paths() || list.exclude_promisor;
    let order = list.walk.order;
    let mut walk = history.excluding(&range.tips, &range.negative, list.walk)?;
    if list.children && !list.count {
        walk.prepare_children()?;
    }
    let mut deferred = None;
    while remaining != 0 || comparison.is_some() {
        let Some(id) = walk.next() else { break };
        let id = match id {
            Ok(id) => id,
            Err(err) if list.exclude_promisor && !reverse && !list.count => {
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
        if let Some((a, b)) = &mut comparison {
            store.read(&id, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            if commit.parents().nth(1).is_none() {
                let base = commit.parents().next().map(|p| revision::tree(store, p, &mut scratch)).transpose()?;
                same = if side { b } else { a }.contains(store, base, commit.tree)?;
            }
        }
        if same && list.cherry_pick {
            // Patch-equivalent commits are already shown for boundary purposes.
            if list.boundary {
                shown.insert(id);
            }
            continue;
        }
        if list.quiet || remaining == 0 {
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
        if !list.count {
            rows.push((id, mark));
        }
        if list.boundary {
            shown.insert(id);
            if walk.rewritten_parents(id, &mut parents)? {
                edges.extend_from_slice(&parents);
            } else {
                store.read(&id, &mut raw)?;
                edges.extend(Commit::<H>::parse(&raw)?.parents());
            }
        }
    }
    if list.boundary && deferred.is_none() {
        let sorted = if use_walk_boundary {
            crate::log::boundaries::sort_with(&mut edges, &shown, order, |id, out| walk.boundary_row(id, out))
        } else {
            crate::log::boundaries::sort(store, &mut edges, &shown, false)
        };
        // Forward output precedes loading the boundary author dates.
        if let Err(err) = sorted {
            if reverse || list.count {
                return Err(err);
            }
            deferred = Some(err);
        } else if list.count {
            total += edges.len();
            if list.sides {
                lhs += edges.iter().filter(|id| left.contains(id)).count();
            }
        } else {
            rows.extend(edges.into_iter().rev().map(|id| (id, b'-')));
        }
    }
    if list.count {
        if list.sides {
            write!(ctx.out, "{lhs}\t").map_err(output_error)?;
        }
        write!(ctx.out, "{}", total.saturating_sub(equal + lhs)).map_err(output_error)?;
        if list.cherry_mark {
            write!(ctx.out, "\t{equal}").map_err(output_error)?;
        }
        writeln!(ctx.out).map_err(output_error)?;
    } else {
        if reverse {
            rows.reverse();
        }
        for (id, mark) in rows {
            if mark != 0 && !list.nul {
                ctx.out.write_all(&[mark]).map_err(output_error)?;
            }
            ctx.out.write_all(id.hex().as_bytes()).map_err(output_error)?;
            if list.nul && mark == b'-' {
                ctx.out.write_all(b"\0boundary=yes").map_err(output_error)?;
            }
            if list.parents || list.children {
                if list.children {
                    walk.child_ids(id, &mut parents)?;
                } else if mark == b'-' && use_walk_boundary {
                    walk.boundary_row(id, &mut parents)?;
                } else {
                    walk.rewritten_parents(id, &mut parents)?;
                }
                for related in &parents {
                    write!(ctx.out, " {related}").map_err(output_error)?;
                }
            }
            ctx.out.write_all(if list.nul { b"\0" } else { b"\n" }).map_err(output_error)?;
        }
    }
    deferred.map_or(Ok(ExitStatus::Success), Err)
}
