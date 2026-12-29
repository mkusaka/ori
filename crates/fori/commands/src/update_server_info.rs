use crate::{Context, ExitStatus, prune_packed, repack};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut force = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"-f" | b"--force" => force = true,
            b"--no-force" => force = false,
            b"--" if args.len() == 0 => break,
            _ => return Ok(ExitStatus::Usage),
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => update::<Sha1>(ctx, force),
        Format::Sha256 => update::<Sha256>(ctx, force),
    }
}

fn update<H: HashKind>(ctx: &Context<'_>, force: bool) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    let refs = repack::server_refs(ctx, &ctx.objects::<H>()?)?;
    let pack_info = layout.objects_dir.join("info/packs");
    let packs = prune_packed::midx_catalogs::<H>(&layout.objects_dir.join("pack"))?;
    let data = pack_listing(&pack_info, &packs, force)?;
    let info = layout.common_dir.join("info");
    let shared = ctx.storage()?.shared_repository;
    let refs_result = repack::write_info(info.join("refs"), &refs, force, shared);
    let packs_result = repack::write_info(pack_info, &data, force, shared);
    if let Err(e) = fs::remove_file(info.join("rev-cache"))
        && e.kind() != io::ErrorKind::NotFound
    {
        let _ = writeln!(io::stderr(), "warning: cannot remove info/rev-cache: {e}");
    }
    refs_result.and(packs_result)?;
    Ok(ExitStatus::Success)
}

pub(super) fn pack_listing<H: HashKind>(path: &Path, packs: &[prune_packed::Pack<H>], force: bool) -> Result<Vec<u8>> {
    let mut names = Vec::with_capacity(packs.len());
    for pack in packs {
        let name = pack.path.file_name().ok_or_else(|| Error::invalid("missing pack name"))?.as_bytes();
        if name.contains(&b'\n') {
            return Err(Error::invalid("newline in pack name"));
        }
        names.push(name);
    }
    if !force {
        preserve_order(path, &mut names);
    }
    let mut data = Vec::new();
    for name in names {
        data.extend_from_slice(b"P ");
        data.extend_from_slice(name);
        data.push(b'\n');
    }
    data.push(b'\n');
    Ok(data)
}

// Retain advertised packs ahead of newly discovered ones. A removed pack
// invalidates the old ordering. Bound input by the current inventory.
fn preserve_order(path: &Path, names: &mut [&[u8]]) {
    if names.len() < 2 || !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return;
    }
    let Ok(file) = fs::File::open(path) else { return };
    let limit = names.iter().fold(2usize, |n, s| n.saturating_add(s.len()).saturating_add(4));
    let mut prior = Vec::new();
    if file.take(limit as u64).read_to_end(&mut prior).is_err() || prior.len() == limit {
        return;
    }
    let mut ranks = HashMap::new();
    for &name in names.iter() {
        ranks.insert(name, usize::MAX);
    }
    for (i, line) in prior.split(|&b| b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let Some(rank) = line.strip_prefix(b"P ").and_then(|name| ranks.get_mut(name)) else { return };
        *rank = i;
    }
    names.sort_by_key(|name| ranks.get(name).copied());
}
