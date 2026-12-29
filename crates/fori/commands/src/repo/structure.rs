//! Count objects reachable from refs, not every object retained by the ODB.
//! Tree and blob visits are deduplicated across revisions and paths.
mod table;
use crate::{Context, ExitStatus, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::{Commit, Tag};
use fori_odb::ObjectStore;
use std::{
    collections::{HashSet, VecDeque},
    io::Write,
};

#[derive(Default)]
struct Maximum<H: HashKind> {
    id: Option<Id<H>>,
    value: u64,
}
impl<H: HashKind> Maximum<H> {
    fn see(&mut self, id: Id<H>, value: u64) {
        if self.id.is_none() || self.value < value {
            self.id = Some(id);
            self.value = value;
        }
    }
}
#[derive(Default)]
struct Objects<H: HashKind> {
    count: u64,
    inflated: u64,
    disk: u64,
    largest: Maximum<H>,
}
#[derive(Default)]
struct Stats<H: HashKind> {
    branches: u64,
    tags: u64,
    remotes: u64,
    others: u64,
    commits: Objects<H>,
    trees: Objects<H>,
    blobs: Objects<H>,
    annotations: Objects<H>,
    parents: Maximum<H>,
    entries: Maximum<H>,
}
fn add(target: &mut u64, value: u64) -> Result<()> {
    *target = target.checked_add(value).ok_or_else(|| Error::invalid("repository statistics overflow"))?;
    Ok(())
}
impl<H: HashKind> Objects<H> {
    fn record(&mut self, store: &ObjectStore<H>, id: Id<H>, size: u64) -> Result<()> {
        add(&mut self.count, 1)?;
        add(&mut self.inflated, size)?;
        add(&mut self.disk, store.storage(&id)?.0)?;
        self.largest.see(id, size);
        Ok(())
    }
}

pub(super) fn run<'a>(ctx: &mut Context<'_>, mut args: impl Iterator<Item = &'a [u8]>) -> Result<ExitStatus> {
    let mut format = b"table".as_slice();
    let mut progress = false;
    while let Some(arg) = args.next() {
        match arg {
            b"--progress" => progress = true,
            b"--no-progress" => progress = false,
            b"-z" => format = b"nul",
            b"-h" => {
                ctx.out.write_all(b"usage: git repo structure [--format=(table|lines|nul) | -z] [--progress]\n\n    --format <format>     output format\n    -z                    synonym for --format=nul\n    --[no-]progress       show progress\n\n").map_err(output_error)?;
                return Ok(ExitStatus::Success);
            }
            a if a == b"--format" || a.starts_with(b"--format=") => {
                let Some(v) = a.strip_prefix(b"--format=").or_else(|| args.next()) else {
                    return Ok(ExitStatus::Usage);
                };
                if !matches!(v, b"table" | b"lines" | b"nul") {
                    return Err(Error::invalid(format!("invalid format '{}'", String::from_utf8_lossy(v))));
                }
                format = v;
            }
            _ => return Err(Error::unsupported("repo structure option")),
        }
    }
    let progress = progress && std::env::var_os("GIT_PROGRESS_DELAY").is_some_and(|v| v == "0");
    match ctx.repo.layout.format {
        Format::Sha1 => Stats::<Sha1>::collect(ctx)?.print(ctx, format, progress),
        Format::Sha256 => Stats::<Sha256>::collect(ctx)?.print(ctx, format, progress),
    }
}

impl<H: HashKind> Stats<H> {
    fn collect(ctx: &Context<'_>) -> Result<Self> {
        if ctx.repo.layout.common_dir.join("shallow").exists()
            || ctx.repo.config.get("extensions.partialclone").is_some()
        {
            return Err(Error::unsupported("repo structure with incomplete history"));
        }
        let store = ctx.objects::<H>()?;
        let mut stats = Self::default();
        let mut tips = Vec::new();
        let mut queue = VecDeque::new();
        let mut seen = HashSet::new();
        let mut data = Vec::new();
        ranges::ref_pages(&*revision::refs::<H>(&ctx.repo.layout)?, b"refs/", |page| {
            for row in page.rows() {
                let group = if row.name.starts_with(b"refs/heads/") {
                    &mut stats.branches
                } else if row.name.starts_with(b"refs/tags/") {
                    &mut stats.tags
                } else if row.name.starts_with(b"refs/remotes/") {
                    &mut stats.remotes
                } else {
                    &mut stats.others
                };
                add(group, 1)?;
                if row.name.starts_with(b"refs/replace/") {
                    return Err(Error::unsupported("repo structure with replacements"));
                }
                let mut id = row.id;
                while seen.insert(id) {
                    match store.header(&id)?.0 {
                        ObjectKind::Tag => {
                            store.read(&id, &mut data)?;
                            stats.annotations.record(&store, id, data.len() as u64)?;
                            id = Tag::<H>::parse(&data)?.target;
                        }
                        ObjectKind::Commit => {
                            tips.push(id);
                            break;
                        }
                        _ => {
                            queue.push_back(id);
                            break;
                        }
                    }
                }
            }
            Ok(())
        })?;
        if !tips.is_empty() {
            let mut history = ranges::history(ctx, &store)?;
            for id in history.walk(&tips, Default::default())? {
                let id = id?;
                store.read(&id, &mut data)?;
                let commit = Commit::<H>::parse(&data)?;
                stats.commits.record(&store, id, data.len() as u64)?;
                stats.parents.see(id, commit.parents().count() as u64);
                if seen.insert(commit.tree) {
                    queue.push_back(commit.tree);
                }
            }
        }
        while let Some(id) = queue.pop_front() {
            let (kind, size) = store.header(&id)?;
            match kind {
                ObjectKind::Blob => stats.blobs.record(&store, id, size)?,
                ObjectKind::Tree => {
                    stats.trees.record(&store, id, size)?;
                    store.read(&id, &mut data)?;
                    let mut count = 0;
                    for entry in fori_diff::TreeIter::<H>::new(&data) {
                        let item = entry?.item;
                        add(&mut count, 1)?;
                        if item.mode != 0o160000 && seen.insert(item.id) {
                            queue.push_back(item.id);
                        }
                    }
                    stats.entries.see(id, count);
                }
                _ => return Err(Error::corrupt("unexpected object in tree")),
            }
        }
        Ok(stats)
    }
    fn objects(&self) -> [(&'static str, &Objects<H>); 4] {
        [("commits", &self.commits), ("trees", &self.trees), ("blobs", &self.blobs), ("tags", &self.annotations)]
    }
    fn refs(&self) -> [(&'static str, u64); 4] {
        [("branches", self.branches), ("tags", self.tags), ("remotes", self.remotes), ("others", self.others)]
    }
    fn print(&self, ctx: &mut Context<'_>, format: &[u8], progress: bool) -> Result<ExitStatus> {
        let mut out = Vec::new();
        if format == b"table" {
            table::render(self, &mut out)?;
        } else {
            let (eq, end) = if format == b"nul" { ('\n', '\0') } else { ('=', '\n') };
            for (name, n) in self.refs() {
                write!(out, "references.{name}.count{eq}{n}{end}").map_err(output_error)?;
            }
            for field in ["count", "inflated_size", "disk_size"] {
                for (name, s) in self.objects() {
                    let n = match field {
                        "count" => s.count,
                        "inflated_size" => s.inflated,
                        _ => s.disk,
                    };
                    write!(out, "objects.{name}.{field}{eq}{n}{end}").map_err(output_error)?;
                }
            }
            let mut largest = |name: &str, field: &str, m: &Maximum<H>| {
                let id = m.id.unwrap_or_else(Id::null);
                write!(out, "objects.{name}.{field}{eq}{}{end}objects.{name}.{field}_oid{eq}{id}{end}", m.value)
                    .map_err(output_error)
            };
            for (name, s) in self.objects() {
                largest(name, "max_size", &s.largest)?;
            }
            largest("commits", "max_parents", &self.parents)?;
            largest("trees", "max_entries", &self.entries)?;
        }
        if progress {
            let refs = self.refs().into_iter().map(|(_, n)| u128::from(n)).sum::<u128>();
            let objects = self.objects().into_iter().map(|(_, o)| u128::from(o.count)).sum::<u128>();
            eprintln!("Counting references: {refs}, done.\nCounting objects: {objects}, done.");
        }
        ctx.out.write_all(&out).map_err(output_error)?;
        Ok(ExitStatus::Success)
    }
}
