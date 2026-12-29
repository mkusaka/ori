use crate::{Context, ExitStatus, output_error, pack_objects, ranges, revision};
use fori_core::{Error, FileMode, Format, HashKind, Id, Lock, ObjectKind, Result};
use fori_history::Commit;
use fori_odb::PackOptions;
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
};

struct Selection<H: HashKind> {
    refs: Vec<(Vec<u8>, Id<H>)>,
    tips: Vec<Id<H>>,
    exclude: Vec<Id<H>>,
}
impl<H: HashKind> Selection<H> {
    fn add(&mut self, ctx: &Context<'_>, name: &[u8]) -> Result<()> {
        let rev = revision::resolve::<H>(ctx, name)?;
        self.tips.push(rev.id);
        if name == b"HEAD" {
            self.refs.push((name.to_vec(), rev.id));
        } else if let Some(name) = rev.name {
            self.refs.push((name, rev.id));
        }
        Ok(())
    }
    fn parse(ctx: &Context<'_>, args: &[OsString]) -> Result<Self> {
        let mut result = Self { refs: Vec::new(), tips: Vec::new(), exclude: Vec::new() };
        for arg in args {
            match arg.as_bytes() {
                flag @ (b"--all" | b"--branches" | b"--tags") => {
                    let prefix = match flag {
                        b"--branches" => b"refs/heads/".as_slice(),
                        b"--tags" => b"refs/tags/",
                        _ => b"refs/",
                    };
                    ranges::ref_pages(revision::refs::<H>(&ctx.repo.layout)?.as_ref(), prefix, |page| {
                        for row in page.rows() {
                            result.refs.push((row.name.to_vec(), row.id));
                            result.tips.push(row.id);
                        }
                        Ok(())
                    })?;
                    if flag == b"--all"
                        && let Some(id) = revision::head::<H>(&ctx.repo.layout)?.id
                    {
                        result.refs.push((b"HEAD".to_vec(), id));
                        result.tips.push(id);
                    }
                }
                [b'-', ..] => return Err(Error::unsupported("bundle revision option")),
                [b'^', name @ ..] => result.exclude.push(revision::resolve::<H>(ctx, name)?.id),
                name if let Some(at) = name.windows(2).position(|p| p == b"..") => {
                    let (from, tail) = name.split_at(at);
                    let to = tail.strip_prefix(b"..").ok_or_else(|| Error::invalid("bad bundle range"))?;
                    if to.starts_with(b".") {
                        return Err(Error::unsupported("symmetric bundle range"));
                    }
                    result.exclude.push(revision::resolve::<H>(ctx, if from.is_empty() { b"HEAD" } else { from })?.id);
                    result.add(ctx, if to.is_empty() { b"HEAD" } else { to })?;
                }
                name => result.add(ctx, name)?,
            }
        }
        Ok(result)
    }
}
pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    path: &OsStr,
    args: &[OsString],
    version: Option<u8>,
) -> Result<ExitStatus> {
    let format = ctx.repo.layout.format;
    let version = version.unwrap_or(if format == Format::Sha1 { 2 } else { 3 });
    if version == 2 && format != Format::Sha1 {
        return Err(Error::invalid("cannot write a v2 bundle using SHA-256"));
    }
    let selection = Selection::<H>::parse(ctx, args)?;
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let mut seen = HashSet::new();
    let bases = pack_objects::closure(&store, &mut history, &selection.exclude, &mut seen)?;
    let mut names = HashSet::new();
    let mut refs = Vec::new();
    for (name, id) in selection.refs {
        if seen.contains(&id) || !names.insert(name.clone()) {
            continue;
        }
        refs.extend_from_slice(id.hex().as_bytes());
        refs.push(b' ');
        refs.extend_from_slice(&name);
        refs.push(b'\n');
    }
    if refs.is_empty() {
        return Err(Error::invalid("Refusing to create empty bundle."));
    }
    let ids = pack_objects::closure(&store, &mut history, &selection.tips, &mut seen)?;
    let mut header = format!("# v{version} git bundle\n").into_bytes();
    if version == 3 {
        writeln!(header, "@object-format={}", format.name()).map_err(output_error)?;
    }
    if !bases.is_empty() {
        // A cut is a parent of a selected commit, not necessarily the
        // exclusion tip itself (the two sides may have diverged).
        let mut excluded: HashSet<_> = bases.iter().copied().collect();
        let mut reader = store.reader();
        let mut buf = Vec::new();
        let mut cut = Vec::new();
        for id in &ids {
            if reader.header(id)?.0 == ObjectKind::Commit {
                reader.read(id, &mut buf)?;
                for parent in Commit::<H>::parse(&buf)?.parents() {
                    if excluded.remove(&parent) {
                        cut.push(parent);
                    }
                }
            }
        }
        for id in cut {
            reader.read(&id, &mut buf)?;
            let commit = Commit::<H>::parse(&buf)?;
            let line = commit.message().trim_ascii_start().split(|&b| b == b'\n').next().unwrap_or_default();
            write!(header, "-{id} ").map_err(output_error)?;
            header.extend_from_slice(line);
            header.push(b'\n');
        }
    }
    header.extend_from_slice(&refs);
    header.push(b'\n');
    let storage = ctx.storage()?;
    let opts = PackOptions {
        thin: true,
        delta_base_offset: true,
        compression: storage.pack_compression,
        threads: storage.pack_threads.unwrap_or(0),
        window: usize::try_from(ctx.repo.config.integer("pack.window", 10)?)
            .map_err(|_| Error::invalid("pack.window"))?,
        depth: usize::try_from(ctx.repo.config.integer("pack.depth", 50)?).map_err(|_| Error::invalid("pack.depth"))?,
        ..Default::default()
    };
    if path == "-" {
        ctx.out.write_all(&header).map_err(output_error)?;
        store.write_pack(&ids, &bases, &opts, &mut ctx.out)?;
    } else {
        let mut lock = Lock::take(&ctx.cwd.join(path), FileMode::Normal)?;
        lock.write_all(&header).map_err(output_error)?;
        store.write_pack(&ids, &bases, &opts, &mut lock)?;
        lock.commit()?;
    }
    Ok(ExitStatus::Success)
}
