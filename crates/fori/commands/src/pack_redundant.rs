//! Read-only redundant-pack selection. A pack with a private object is
//! mandatory; after that, repeatedly keep the largest remaining cover.
use crate::{Context, ExitStatus, verify_pack};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    io::{self, BufRead, IsTerminal, Read},
    os::unix::ffi::OsStrExt,
    path::PathBuf,
};

#[derive(Default)]
struct Options {
    all: bool,
    alt: bool,
    verbose: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, mut args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut enabled = false;
    while let Some((word, rest)) = args.split_first() {
        match word.as_bytes() {
            b"--all" => opts.all = true,
            b"--alt-odb" => opts.alt = true,
            b"--verbose" => opts.verbose = true,
            b"--i-still-use-this" => enabled = true,
            b"--" => {
                args = rest;
                break;
            }
            word if word.starts_with(b"-") => {
                eprintln!("usage: git pack-redundant [--verbose] [--alt-odb] (--all | <pack-filename>...)");
                return Ok(ExitStatus::Usage);
            }
            _ => break,
        }
        args = rest;
    }
    if !enabled {
        eprintln!(
            "'git pack-redundant' will be removed soon.\nIf you need a replacement:\n\n- Read https://git-scm.com/docs/BreakingChanges.html.\n\n- Check what others on the mailing list suggest as a replacement:\n  https://lore.kernel.org/git/?q=git%20pack-redundant\n\n- Send an email to <git@vger.kernel.org> asking for help, only if\n  suggestions by others do not work for you.\n"
        );
        return Err(Error::invalid("refusing to run without --i-still-use-this"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => scan::<Sha1>(ctx, opts, args),
        Format::Sha256 => scan::<Sha256>(ctx, opts, args),
    }
}

struct Pack<H: HashKind> {
    name: PathBuf,
    ids: Vec<Id<H>>,
    size: u64,
    kept: bool,
}
fn scan<H: HashKind>(ctx: &mut Context<'_>, opts: Options, args: &[OsString]) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut inventory = Vec::new();
    for (pos, root) in store.dirs().enumerate() {
        if pos != 0 && !opts.alt && !opts.verbose {
            break;
        }
        let dir = root.join("pack");
        let entries = match fs::read_dir(&dir) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("read", &dir, e)),
        };
        for entry in entries {
            let pack = entry.map_err(|e| Error::io("read", &dir, e))?.path();
            if pack.extension().is_none_or(|e| e != "pack") || !pack.with_extension("idx").is_file() {
                continue;
            }
            let meta = pack.symlink_metadata().map_err(|e| Error::io("stat", &pack, e))?;
            if !meta.is_file() {
                return Err(Error::refused("pack-redundant: nonregular local pack"));
            }
            inventory.push((pos, pack, meta.modified().ok(), meta.len()));
        }
    }
    inventory.sort_by_key(|(pos, _, time, _)| (*pos, std::cmp::Reverse(*time)));
    let mut selected = HashSet::new();
    if !opts.all {
        for arg in args {
            let needle = arg.as_bytes();
            if needle.len() < 40 {
                return Err(Error::invalid(format!("Bad pack filename: {}", arg.to_string_lossy())));
            }
            let row = inventory
                .iter()
                .position(|(_, path, _, _)| path.as_os_str().as_bytes().windows(needle.len()).any(|s| s == needle))
                .ok_or_else(|| Error::invalid(format!("Filename {} not found in packed_git", arg.to_string_lossy())))?;
            selected.insert(row);
        }
    }
    let mut packs = Vec::new();
    let mut alternate = HashSet::new();
    let mut alt_count = 0;
    for (n, (pos, path, _, size)) in inventory.into_iter().enumerate() {
        if !opts.all && !selected.contains(&n) {
            continue;
        }
        let idx = verify_pack::index::<H>(&path)?;
        idx.verify_checksum()?;
        let ids = (0..idx.count()).map(|i| idx.id(i)).collect::<Result<Vec<_>>>()?;
        if pos != 0 {
            alternate.extend(ids);
            alt_count += 1;
            continue;
        }
        let name = path.strip_prefix(&ctx.cwd).unwrap_or(&path).to_path_buf();
        let bytes = name.as_os_str().as_bytes();
        if bytes.contains(&b'\n') || bytes.contains(&b'\r') {
            return Err(Error::refused("pack-redundant: newline in pack path"));
        }
        let idx_path = path.with_extension("idx");
        let size = size.saturating_add(idx_path.metadata().map_err(|e| Error::io("stat", &idx_path, e))?.len());
        packs.push(Pack { name, ids, size, kept: false });
    }
    if packs.is_empty() {
        return Err(Error::invalid("Zero packs found!"));
    }
    let mut ignore = HashSet::new();
    let mut input = io::stdin().lock();
    if !input.is_terminal() {
        let mut line = Vec::new();
        loop {
            line.clear();
            if input.by_ref().take(65).read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
                break;
            }
            let id = line
                .get(..H::LEN * 2)
                .and_then(|s| Id::<H>::parse(s).ok())
                .ok_or_else(|| Error::invalid(format!("Bad object ID on stdin: {}", String::from_utf8_lossy(&line))))?;
            ignore.insert(id);
        }
    }
    let mut counts = HashMap::new();
    for pack in &packs {
        for id in &pack.ids {
            if !ignore.contains(id) && (!opts.alt || !alternate.contains(id)) {
                *counts.entry(*id).or_insert(0usize) += 1;
            }
        }
    }
    let mut missing: HashSet<_> = counts.keys().filter(|id| !alternate.contains(*id)).copied().collect();
    let unique = missing.len();
    let mut kept = Vec::new();
    if packs.len() > 1 {
        for (n, pack) in packs.iter_mut().enumerate().rev() {
            if pack.ids.iter().any(|id| counts.get(id) == Some(&1)) {
                for id in &pack.ids {
                    missing.remove(id);
                }
                pack.kept = true;
                kept.push(n);
            }
        }
    }
    let mut candidates: Vec<_> = packs.iter().enumerate().filter(|(_, pack)| !pack.kept).collect();
    while !missing.is_empty() {
        candidates.sort_by_cached_key(|(_, pack)| {
            (pack.ids.iter().filter(|id| missing.contains(*id)).count(), pack.ids.len())
        });
        let Some((n, pack)) = candidates.pop() else { return Err(Error::corrupt("incomplete pack cover")) };
        for id in &pack.ids {
            missing.remove(id);
        }
        kept.insert(0, n);
    }
    for &n in &kept {
        if let Some(pack) = packs.get_mut(n) {
            pack.kept = true;
        }
    }
    if opts.verbose {
        eprintln!("There are {alt_count} packs available in alt-odbs.\nThe smallest (bytewise) set of packs is:");
        let mut occurrences = HashMap::new();
        let mut duplicate = 0u64;
        let mut bytes = 0u64;
        for pack in kept.iter().filter_map(|&i| packs.get(i)) {
            eprintln!("\t{}", pack.name.display());
            bytes = bytes.saturating_add(pack.size);
            for id in &pack.ids {
                let previous = occurrences.entry(id).or_insert(0u64);
                duplicate = duplicate.saturating_add(*previous);
                *previous += 1;
            }
        }
        eprintln!(
            "containing {duplicate} duplicate objects with a total size of {}kb.\nA total of {unique} unique objects were considered.\nRedundant packs (with indexes):",
            bytes / 1024
        );
    }
    let mut bytes = 0u64;
    for pack in packs.iter().filter(|p| !p.kept) {
        ctx.line(pack.name.with_extension("idx").as_os_str().as_bytes())?;
        ctx.line(pack.name.as_os_str().as_bytes())?;
        bytes = bytes.saturating_add(pack.size);
    }
    if opts.verbose {
        eprintln!("{}MB of redundant packs in total.", bytes / (1024 * 1024));
    }
    Ok(ExitStatus::Success)
}
