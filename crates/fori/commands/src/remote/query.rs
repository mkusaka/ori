use crate::{
    Context, ExitStatus,
    effects::refs,
    output_error, ranges,
    transfer::{
        self, config,
        map::Listing,
        refspec::{Mode, Spec},
    },
};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::collections::BTreeMap;

pub(super) fn run<'a>(ctx: &mut Context<'_>, op: &[u8], args: impl Iterator<Item = &'a [u8]>) -> Result<ExitStatus> {
    let prune = op == b"prune";
    let mut dry = false;
    let mut names = Vec::new();
    let mut options = true;
    for arg in args {
        match arg {
            b"--" if options => options = false,
            b"-n" if options => dry = true,
            b"--dry-run" if options && prune => dry = true,
            [b'-', ..] if options => return Ok(ExitStatus::Usage),
            _ => names.push(arg),
        }
    }
    if names.is_empty() {
        return if prune { Ok(ExitStatus::Usage) } else { super::show(ctx, false) };
    }
    if prune && names.len() > 1 {
        return Err(Error::unsupported("pruning multiple remotes"));
    }
    let mut output = Vec::new();
    for name in names {
        match ctx.repo.layout.format {
            Format::Sha1 => query::<Sha1>(ctx, name, prune, dry, &mut output)?,
            Format::Sha256 => query::<Sha256>(ctx, name, prune, dry, &mut output)?,
        }
    }
    ctx.out.write_all(&output).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

fn query<H: HashKind>(ctx: &Context<'_>, name: &[u8], prune: bool, dry: bool, out: &mut Vec<u8>) -> Result<()> {
    let cfg = &ctx.repo.config;
    let remote = config::fetch_remote(cfg, Some(&ctx.repo.layout), Some(name))?;
    let specs = remote.field(cfg, b".fetch")?.into_iter().map(Spec::fetch).collect::<Result<Vec<_>>>()?;
    let store = refs::store::<H>(ctx)?;
    let listing = if prune || !dry {
        let peer = transfer::open_remote(cfg, transfer::setup_dir(&ctx.repo.layout, &ctx.cwd), &remote)?;
        let (list, session) = Listing::<H>::read(peer)?;
        session.finish().map_err(transfer::transport_error)?;
        Some(list)
    } else {
        None
    };
    let bare_mirror = ctx.repo.layout.worktree.is_none()
        && matches!(std::fs::symlink_metadata(ctx.repo.layout.common_dir.join("worktrees")), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    let mut stale = listing
        .as_ref()
        .map(|list| list.stale(&*store, &specs, transfer::map::Prune::Remote { bare_mirror }))
        .transpose()?
        .unwrap_or_default();
    fn short(name: &[u8]) -> &[u8] {
        name.strip_prefix(b"refs/heads/").unwrap_or(name)
    }
    stale.sort_by(|a, b| short(&a.0).cmp(short(&b.0)).then(a.0.cmp(&b.0)));
    let url = transfer::anonymize(&remote.url);
    if prune {
        if stale.is_empty() {
            return Ok(());
        }
        let mut edits = Vec::new();
        out.extend_from_slice(&[b"Pruning ".as_slice(), name, b"\nURL: ", &url, b"\n"].concat());
        for (dst, id) in &stale {
            edits.push(Edit {
                name: RefName::qualified(dst)?,
                change: Change::Delete,
                expected: Expected::Id(*id),
                follow: Follow::NoDeref,
                message: b"remote: prune",
            });
            out.extend_from_slice(if dry { b" * [would prune] " } else { b" * [pruned] " });
            out.extend_from_slice(dst.strip_prefix(b"refs/remotes/").unwrap_or(dst));
            out.push(b'\n');
        }
        transfer::map::dangling(&*store, &stale, dry, b" ", out)?;
        if !dry {
            refs::publish(ctx, &*store, &edits, false)?;
        }
        return Ok(());
    }
    out.extend_from_slice(&[b"* remote ".as_slice(), name, b"\n  Fetch URL: ", &url, b"\n"].concat());
    for push in remote.push_urls(cfg)? {
        out.extend_from_slice(b"  Push  URL: ");
        out.extend_from_slice(&transfer::anonymize(&push));
        out.push(b'\n');
    }
    out.extend_from_slice(b"  HEAD branch");
    let mut branches = BTreeMap::new();
    if let Some(list) = &listing {
        let heads: Vec<_> = list.head_branches().map(short).collect();
        match heads.as_slice() {
            [] => out.extend_from_slice(b": (unknown)"),
            [head] => {
                out.extend_from_slice(b": ");
                out.extend_from_slice(head);
            }
            _ => {
                out.extend_from_slice(b" (remote HEAD is ambiguous, may be one of the following):");
                for head in heads {
                    out.extend_from_slice(b"\n    ");
                    out.extend_from_slice(head);
                }
            }
        }
        for (src, _) in list.advertised() {
            let Some(short) = src.strip_prefix(b"refs/heads/") else { continue };
            for spec in &specs {
                let Some(dst) = spec.mapped(src)? else { continue };
                let status = if specs.iter().any(|s| s.mode == Mode::Exclude && s.matches(src)) {
                    b"skipped".to_vec()
                } else if store.read(RefName::qualified(&dst)?)?.is_some() {
                    b"tracked".to_vec()
                } else {
                    [b"new (next fetch will store in remotes/".as_slice(), name, b")"].concat()
                };
                branches.insert(short.to_vec(), status);
                break;
            }
        }
        for (dst, _) in stale {
            branches.insert(short(&dst).to_vec(), b"stale (use 'git remote prune' to remove)".to_vec());
        }
    } else {
        out.extend_from_slice(b": (not queried)");
        ranges::ref_pages(&*store, b"refs/", |page| {
            for row in page.rows().filter(|row| row.symbolic.is_none()) {
                for spec in &specs {
                    let Some(source) = spec.destination else { continue };
                    let inverse = Spec { source, destination: Some(spec.source), mode: Mode::Normal };
                    if let Some(src) = inverse.mapped(row.name)? {
                        branches.insert(src.strip_prefix(b"refs/heads/").unwrap_or(&src).to_vec(), Vec::new());
                    }
                }
            }
            Ok(())
        })?;
    }
    out.push(b'\n');
    if !branches.is_empty() {
        out.extend_from_slice(if branches.len() == 1 { b"  Remote branch:" } else { b"  Remote branches:" });
        if dry {
            out.extend_from_slice(b" (status not queried)");
        }
        out.push(b'\n');
        let width = branches.keys().map(Vec::len).max().unwrap_or_default();
        for (branch, status) in branches {
            out.extend_from_slice(b"    ");
            out.extend_from_slice(&branch);
            if !dry {
                out.resize(out.len() + width + 1 - branch.len(), b' ');
                out.extend_from_slice(&status);
            }
            out.push(b'\n');
        }
    }
    let mut pulls = BTreeMap::new();
    for (_, key, value) in cfg.entries() {
        if value == Some(name)
            && let Some(local) = key.strip_prefix(b"branch.").and_then(|s| s.strip_suffix(b".remote"))
        {
            let merges = cfg
                .branch_values(local, b".merge")
                .flatten()
                .flat_map(|v| v.split(|b| b.is_ascii_whitespace()))
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>();
            if !merges.is_empty() {
                pulls.insert(local, merges);
            }
        }
    }
    if !pulls.is_empty() {
        out.extend_from_slice(if pulls.len() == 1 {
            b"  Local branch configured for 'git pull':\n"
        } else {
            b"  Local branches configured for 'git pull':\n"
        });
        let rebase = |local: &[u8]| {
            cfg.branch_values(local, b".rebase")
                .next_back()
                .flatten()
                .is_some_and(|v| matches!(v, b"true" | b"1" | b"merges" | b"interactive"))
        };
        let width =
            pulls.keys().map(|s| s.len()).max().unwrap_or_default() + usize::from(pulls.keys().any(|s| rebase(s)));
        for (local, merges) in pulls {
            for (i, src) in merges.into_iter().enumerate() {
                let label = if i == 0 { local } else { b"" };
                out.extend_from_slice(b"    ");
                out.extend_from_slice(label);
                out.resize(out.len() + width - label.len() - usize::from(rebase(local)), b' ');
                out.extend_from_slice(if i != 0 {
                    b"    and with remote "
                } else if rebase(local) {
                    b" rebases onto remote "
                } else {
                    b" merges with remote "
                });
                out.extend_from_slice(src.strip_prefix(b"refs/heads/").unwrap_or(src));
                out.push(b'\n');
            }
        }
    }
    pushes(ctx, &remote, listing.as_ref(), out)
}

fn pushes<H: HashKind>(
    ctx: &Context<'_>,
    remote: &config::Remote<'_>,
    list: Option<&Listing<H>>,
    out: &mut Vec<u8>,
) -> Result<()> {
    let cfg = &ctx.repo.config;
    if let Some(value) = remote.field(cfg, b".mirror")?.last()
        && fori_repo::config_boolean(Some(value))?
    {
        out.extend_from_slice(b"  Local refs will be mirrored by 'git push'\n");
        return Ok(());
    }
    let mut specs = remote.field(cfg, b".push")?;
    if specs.is_empty() {
        specs.push(b":");
    }
    let mut rows = Vec::new();
    let store = refs::store::<H>(ctx)?;
    let advertised = list.into_iter().flat_map(Listing::advertised).collect();
    let mut plan = transfer::send::Plan::<H>::default();
    let mut patterns = transfer::send::Patterns::default();
    let objects = ctx.objects::<H>()?;
    let mut graph = ranges::history(ctx, &objects)?;
    for raw in specs {
        let force = raw.starts_with(b"+");
        let spec = raw.strip_prefix(b"+").or_else(|| raw.strip_prefix(b"^")).unwrap_or(raw);
        if list.is_some() {
            if !patterns.parse::<H>(raw)?
                && let Some(source) = plan.source(ctx, &*store, raw)?
            {
                plan.expand(ctx, &*store, &advertised, source, None)?;
            }
        } else if spec == b":" {
            rows.push((b"(matching)".as_slice(), b"(matching)".as_slice(), force, None));
        } else {
            let mut parts = spec.splitn(2, |&b| b == b':');
            let src = parts.next().unwrap_or_default();
            rows.push((if src.is_empty() { b"(delete)" } else { src }, parts.next().unwrap_or(src), force, None));
        }
    }
    plan.select(&*store, &patterns, false)?;
    plan.patterns(&*store, &advertised, &patterns, false)?;
    plan.exclude(&patterns);
    for row in &plan.rows {
        let src = plan.name(&row.source)?;
        let dst = plan.name(&row.dest)?;
        rows.push((
            if src.is_empty() { b"(delete)" } else { src.strip_prefix(b"refs/heads/").unwrap_or(src) },
            dst.strip_prefix(b"refs/heads/").unwrap_or(dst),
            row.force,
            Some((row.id, advertised.get(dst).copied())),
        ));
    }
    if rows.is_empty() {
        return Ok(());
    }
    rows.sort_by_key(|r| (r.0, r.1));
    out.extend_from_slice(if rows.len() == 1 {
        b"  Local ref configured for 'git push'"
    } else {
        b"  Local refs configured for 'git push'"
    });
    if list.is_none() {
        out.extend_from_slice(b" (status not queried)");
    }
    out.extend_from_slice(b":\n");
    let left = rows.iter().map(|r| r.0.len()).max().unwrap_or_default();
    let right = rows.iter().map(|r| r.1.len()).max().unwrap_or_default();
    for (src, dst, force, pair) in rows {
        out.extend_from_slice(b"    ");
        let delete = pair.is_some_and(|(id, _)| id.is_null());
        let label = if delete { b"(none)".as_slice() } else { src };
        out.extend_from_slice(label);
        out.resize(out.len() + left - label.len(), b' ');
        out.extend_from_slice(if force { b" forces to " } else { b" pushes to " });
        out.extend_from_slice(dst);
        if let Some((local, old)) = pair {
            out.resize(out.len() + right - dst.len(), b' ');
            out.extend_from_slice(match old {
                _ if delete => b" (delete)",
                None => b" (create)",
                Some(id) if id == local => b" (up to date)",
                Some(id) if objects.header(&id).is_ok() && graph.is_ancestor(id, local)? => b" (fast-forwardable)",
                _ => b" (local out of date)",
            });
        }
        out.push(b'\n');
    }
    Ok(())
}
