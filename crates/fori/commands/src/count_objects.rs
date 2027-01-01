use crate::{Context, ExitStatus};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_odb::PackIndex;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};

#[derive(Default)]
struct Options {
    verbose: bool,
    human: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    for (i, arg) in args.iter().enumerate() {
        match arg.as_bytes() {
            b"--verbose" => opts.verbose = true,
            b"--no-verbose" => opts.verbose = false,
            b"--human-readable" => opts.human = true,
            b"--no-human-readable" => opts.human = false,
            b"--" if i + 1 == args.len() => break,
            [b'-', flags @ ..] if !flags.is_empty() => {
                for flag in flags {
                    match flag {
                        b'v' => opts.verbose = true,
                        b'H' => opts.human = true,
                        _ => return Ok(ExitStatus::Usage),
                    }
                }
            }
            _ => return Ok(ExitStatus::Usage),
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => count::<Sha1>(ctx, opts),
        Format::Sha256 => count::<Sha256>(ctx, opts),
    }
}

// A short index cannot be opened. Git diagnoses it at each attempted
// duplicate lookup and once more when totaling local packs.
enum Index<H: HashKind> {
    Ready(Box<PackIndex<H>>),
    Short { path: PathBuf, local: bool },
}

#[derive(Default)]
struct Counts<'a> {
    base: Option<&'a Path>,
    loose: u64,
    loose_bytes: u128,
    packed: u128,
    packs: u64,
    pack_bytes: u128,
    duplicate: u64,
    garbage: u64,
    garbage_bytes: u128,
}

impl Counts<'_> {
    fn garbage(&mut self, path: &Path, why: &str) {
        self.garbage += 1;
        if let Ok(meta) = fs::metadata(path) {
            self.garbage_bytes += u128::from(meta.len());
        }
        let display = self.base.and_then(|base| path.strip_prefix(base).ok()).unwrap_or(path);
        let _ = writeln!(io::stderr().lock(), "warning: {why}: {}", display.display());
    }

    fn linked_garbage(&mut self, dir: &Path) {
        // Entries without ignore_garbage in Git path.c:common_list.
        const NAMES: &[&str] = &[
            "branches",
            "common",
            "hooks",
            "info",
            "info/sparse-checkout",
            "logs/refs/bisect",
            "logs/refs/rewritten",
            "logs/refs/worktree",
            "lost-found",
            "objects",
            "refs",
            "refs/bisect",
            "refs/rewritten",
            "refs/worktree",
            "remotes",
            "worktrees",
            "rr-cache",
            "svn",
            "config",
            "packed-refs",
            "shallow",
        ];
        for name in NAMES {
            let path = dir.join(name);
            if path.exists() {
                self.garbage(&path, "garbage found");
            }
        }
    }

    fn packs<H: HashKind>(&mut self, root: &Path, local: bool, indexes: &mut Vec<Index<H>>) -> Result<()> {
        let dir = root.join("pack");
        let Some(entries) = directory(&dir)? else { return Ok(()) };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| Error::io("read", &dir, e))?;
            let name = entry.file_name();
            let bytes = name.as_bytes();
            if matches!(bytes, b"multi-pack-index" | b"multi-pack-index.d")
                || (bytes.starts_with(b"multi-pack-index") && (bytes.ends_with(b".bitmap") || bytes.ends_with(b".rev")))
            {
                continue;
            }
            let path = entry.path();
            match path.extension().map(OsStr::as_bytes) {
                Some(b"idx" | b"pack" | b"rev" | b"bitmap" | b"keep" | b"promisor" | b"mtimes") => files.push(path),
                _ => self.garbage(&path, "garbage found"),
            }
        }
        files.sort_unstable_by(|a, b| a.file_stem().cmp(&b.file_stem()));
        for group in files.chunk_by(|a, b| a.file_stem() == b.file_stem()) {
            let member = |ext: &str| group.iter().find(|p| p.extension() == Some(OsStr::new(ext)));
            let (pack, idx) = match (member("pack"), member("idx")) {
                (Some(pack), Some(idx)) => (pack, idx),
                pair => {
                    let why = match pair {
                        (Some(_), _) => "no corresponding .idx",
                        (_, Some(_)) => "no corresponding .pack",
                        _ => "no corresponding .idx or .pack",
                    };
                    for path in group {
                        self.garbage(path, why);
                    }
                    continue;
                }
            };
            let Ok(meta) = fs::metadata(pack) else { continue };
            let Ok(index_meta) = fs::metadata(idx) else { continue };
            if !meta.is_file() || !index_meta.is_file() {
                continue;
            }
            if index_meta.len() < (256 * 4 + 2 * H::LEN) as u64 {
                let path = self.base.and_then(|base| idx.strip_prefix(base).ok()).unwrap_or(idx);
                indexes.push(Index::Short { path: path.to_owned(), local });
                continue;
            }
            let Ok(data) = fori_odb::read_pack_index(idx) else { continue };
            let len = data.len();
            let index = match PackIndex::<H>::parse(pack.clone(), data) {
                Ok(index) => index,
                Err(err) => {
                    let _ = writeln!(io::stderr().lock(), "error: {}: {err}", idx.display());
                    continue;
                }
            };
            if local {
                self.packs += 1;
                self.packed += index.count() as u128;
                self.pack_bytes += u128::from(meta.len()) + len as u128;
            }
            indexes.push(Index::Ready(Box::new(index)));
        }
        Ok(())
    }
}

fn directory(dir: &Path) -> Result<Option<fs::ReadDir>> {
    match fs::read_dir(dir) {
        Ok(entries) => Ok(Some(entries)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("read directory", dir, e)),
    }
}

// Pass even malformed names to the caller: count-objects reports them but prune must leave them alone.
pub(super) fn loose_files<H: HashKind>(
    root: &Path,
    mut visit: impl FnMut(&Path, Option<Id<H>>) -> Result<()>,
) -> Result<()> {
    loose_entries::<H>(root, |path, id, _| visit(path, id).map(|()| false)).map(|_| ())
}

/// Visit loose files with their directory-entry inode until one visit returns true.
pub(super) fn loose_entries<H: HashKind>(
    root: &Path,
    mut visit: impl FnMut(&Path, Option<Id<H>>, u64) -> Result<bool>,
) -> Result<bool> {
    use std::os::unix::fs::DirEntryExt;
    let mut path = PathBuf::from(root);
    let mut hex = Vec::with_capacity(H::LEN * 2);
    for byte in 0u8..=255 {
        let prefix = format!("{byte:02x}");
        path.push(&prefix);
        hex.clear();
        hex.extend_from_slice(prefix.as_bytes());
        if let Some(entries) = directory(&path)? {
            for entry in entries {
                let entry = entry.map_err(|e| Error::io("read", &path, e))?;
                let name = entry.file_name();
                let id = if name.len() == H::LEN * 2 - 2 {
                    hex.truncate(2);
                    hex.extend_from_slice(name.as_bytes());
                    Id::from_hex(&hex)
                } else {
                    None
                };
                path.push(name);
                if visit(&path, id, entry.ino())? {
                    return Ok(true);
                }
                path.pop();
            }
        }
        path.pop();
    }
    Ok(false)
}

fn count<H: HashKind>(ctx: &mut Context<'_>, opts: Options) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    let base = layout.worktree.as_deref().unwrap_or(&layout.git_dir);
    crate::repack::warn_pins(&layout.objects_dir);
    let mut counts = Counts { base: Some(base), ..Counts::default() };
    let store = ctx.objects::<H>()?;
    if opts.verbose && layout.git_dir != layout.common_dir {
        counts.linked_garbage(&layout.git_dir);
    }
    // Git opens the pack inventory on the first duplicate lookup, or
    // after loose enumeration if there were no objects to look up.
    let mut indexes = Vec::new();
    let load = |counts: &mut Counts<'_>, indexes: &mut Vec<Index<H>>| -> Result<()> {
        for (i, dir) in store.dirs().enumerate() {
            counts.packs::<H>(dir, i == 0, indexes)?;
        }
        Ok(())
    };
    loose_files::<H>(&ctx.repo.layout.objects_dir, |path, id| {
        if let Some(id) = id
            && let Ok(meta) = path.symlink_metadata()
            && meta.is_file()
        {
            counts.loose += 1;
            counts.loose_bytes += u128::from(meta.blocks()) * 512;
            if opts.verbose && counts.loose == 1 {
                load(&mut counts, &mut indexes)?;
            }
            for index in &indexes {
                match index {
                    Index::Ready(index) if index.find(&id)?.is_some() => {
                        counts.duplicate += 1;
                        break;
                    }
                    Index::Short { path, .. } => {
                        let _ = writeln!(io::stderr().lock(), "error: index file {} is too small", path.display());
                    }
                    _ => (),
                }
            }
        } else if opts.verbose {
            counts.garbage(path, "garbage found");
        }
        Ok(())
    })?;
    if opts.verbose && counts.loose == 0 {
        load(&mut counts, &mut indexes)?;
    }
    for index in &indexes {
        if let Index::Short { path, local: true } = index {
            let _ = writeln!(io::stderr().lock(), "error: index file {} is too small", path.display());
        }
    }
    let size = |n| if opts.human { human(n) } else { (n / 1024).to_string() };
    let loose = size(counts.loose_bytes);
    if opts.verbose {
        ctx.line(format!("count: {}\nsize: {loose}\nin-pack: {}\npacks: {}\nsize-pack: {}\nprune-packable: {}\ngarbage: {}\nsize-garbage: {}",
            counts.loose, counts.packed, counts.packs, size(counts.pack_bytes), counts.duplicate, counts.garbage, size(counts.garbage_bytes)).as_bytes())?;
        let high = ctx.repo.config.boolean("core.quotepath", true)?;
        let mut buf = Vec::new();
        for alternate in store.dirs().skip(1) {
            buf.clear();
            buf.extend_from_slice(b"alternate: ");
            fori_diff::quote_path(&mut buf, alternate.as_os_str().as_bytes(), high);
            ctx.line(&buf)?;
        }
    } else {
        let suffix = if opts.human { "" } else { " kilobytes" };
        ctx.line(format!("{} objects, {loose}{suffix}", counts.loose).as_bytes())?;
    }
    Ok(ExitStatus::Success)
}

// Thresholds and integer rounding from Git strbuf.c:humanise_bytes.
pub(super) fn human(bytes: u128) -> String {
    if bytes > 1 << 30 {
        return format!("{}.{:02} GiB", bytes >> 30, (bytes % (1 << 30)) / 10_737_419);
    }
    let (n, shift, unit) = if bytes > 1 << 20 {
        (bytes + 5243, 20, "MiB")
    } else if bytes > 1024 {
        (bytes + 5, 10, "KiB")
    } else if bytes == 1 {
        return "1 byte".into();
    } else {
        return format!("{bytes} bytes");
    };
    format!("{}.{:02} {unit}", n >> shift, ((n % (1 << shift)) * 100) >> shift)
}

#[cfg(test)]
mod tests {
    use super::human;

    #[test]
    fn unit_changes_only_after_the_boundary() {
        for (bytes, text) in [
            (0, "0 bytes"),
            (1, "1 byte"),
            (1024, "1024 bytes"),
            (1025, "1.00 KiB"),
            (1030, "1.01 KiB"),
            (1 << 20, "1024.00 KiB"),
            ((1 << 20) + 1, "1.00 MiB"),
            (1 << 30, "1024.00 MiB"),
            ((1 << 30) + 1, "1.00 GiB"),
        ] {
            assert_eq!(human(bytes), text);
        }
    }
}
