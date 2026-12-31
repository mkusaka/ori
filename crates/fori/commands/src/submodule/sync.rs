//! A recursive sync may inspect many manifests. Prepare replacements in
//! memory and lock every config before publishing the first one.
use super::children::{Check, Child};
use super::{foreach, url};
use crate::{Context, effects::submodule::Configs, prune_packed::Stamp, rev_parse, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub(crate) type Edits = Vec<(Vec<u8>, Vec<u8>)>;

pub(super) struct Inputs {
    files: super::fresh::Parent,
    branch: Vec<u8>,
}

impl Inputs {
    pub(super) fn capture(ctx: &Context<'_>) -> Result<Self> {
        let mut inputs = Self::configuration(&ctx.repo.layout)?;
        inputs.files.watch(ctx.root()?.join(".gitmodules"))?;
        Ok(inputs)
    }

    pub(super) fn configuration(layout: &fori_repo::Layout) -> Result<Self> {
        Ok(Self { files: super::fresh::Parent::configuration(layout)?, branch: url::branch(layout)? })
    }

    fn check(&self, layout: &fori_repo::Layout) -> Result<()> {
        self.files.check_layout(layout)?;
        // The selected remote depends on the branch, not its current tip.
        if url::branch(layout)? != self.branch {
            return Err(Error::invalid("branch changed during submodule sync"));
        }
        Ok(())
    }
}

// Sync never writes the index. Keep its mapping inputs, not stat data or
// unrelated staged files. A collapsed directory stands for its hidden links.
#[derive(PartialEq)]
struct Binding {
    path: Vec<u8>,
    stage: u8,
    mode: u32,
    id: Vec<u8>,
    flags: fori_index::Flags,
}

pub(super) struct Bindings {
    file: PathBuf,
    format: Format,
    stamp: Option<Stamp>,
    target: Option<Vec<u8>>,
    entries: Vec<Binding>,
}

impl Bindings {
    fn capture<H: HashKind>(file: &Path, snapshot: &Snapshot<H>, target: Option<&[u8]>) -> Result<Self> {
        let stamp = snapshot.metadata.as_ref().map(Stamp::from_metadata);
        let mut entries = Vec::new();
        for slot in snapshot.index.slots() {
            let e = snapshot.index.entry(slot)?;
            let relevant = match target {
                Some(path) => e.path == path || (e.mode == 0o040000 && path.starts_with(e.path)),
                None => matches!(e.mode, 0o160000 | 0o040000),
            };
            if relevant || e.path == b".gitmodules" {
                entries.push(Binding {
                    path: e.path.to_vec(),
                    stage: e.stage,
                    mode: e.mode,
                    id: e.id.as_bytes().to_vec(),
                    flags: e.flags,
                });
            }
        }
        if Stamp::get(file)? != stamp {
            return Err(Error::invalid("index changed while reading submodule mapping"));
        }
        Ok(Self { file: file.to_owned(), format: H::FORMAT, stamp, target: target.map(<[u8]>::to_vec), entries })
    }

    fn read(file: &Path, format: Format, target: Option<&[u8]>) -> Result<Self> {
        match format {
            Format::Sha1 => Self::capture(file, &Snapshot::<Sha1>::read_for_lookup(file)?, target),
            Format::Sha256 => Self::capture(file, &Snapshot::<Sha256>::read_for_lookup(file)?, target),
        }
    }

    fn check(&self) -> Result<()> {
        if Stamp::get(&self.file)? != self.stamp
            && Self::read(&self.file, self.format, self.target.as_deref())?.entries != self.entries
        {
            return Err(Error::invalid("staged submodule mapping changed during sync"));
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) indexes: Vec<Bindings>,
    pub(super) children: Vec<(fori_repo::Layout, Inputs)>,
    pub(super) unpopulated: Vec<PathBuf>,
    pub(super) edits: BTreeMap<PathBuf, Edits>,
    pub messages: Vec<u8>,
    pub super_prefix: Vec<u8>,
    pub quiet: bool,
    pub recursive: bool,
}

impl Plan {
    pub(super) fn watch_mapping(&mut self, layout: &fori_repo::Layout, path: &[u8]) -> Result<()> {
        self.indexes.push(Bindings::read(&layout.index_file, layout.format, Some(path))?);
        Ok(())
    }

    pub(super) fn add<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        path: &[u8],
        name: &[u8],
        raw: &[u8],
        base: Option<&[u8]>,
        depth: u8,
    ) -> Result<()> {
        if depth >= 32 {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let root = ctx.root()?;
        let value = if let Some(base) = base
            && (raw.starts_with(b"../") || raw.starts_with(b"./"))
        {
            url::relative(base, raw)?
        } else {
            url::resolve(ctx, raw)?.into_owned()
        };
        let key = [b"submodule.".as_slice(), name, b".url"].concat();
        let dir = super::mapping::directory(root, path)?;
        if !self.quiet {
            self.messages.extend_from_slice(b"Synchronizing submodule url for '");
            self.messages.extend_from_slice(&self.super_prefix);
            self.messages.extend_from_slice(&rev_parse::relative(&ctx.cwd, &dir));
            self.messages.extend_from_slice(b"'\n");
        }
        let edits = self.edits.entry(ctx.repo.layout.common_dir.join("config")).or_default();
        if foreach::populated(&ctx.repo, root, path, name)?.is_none() {
            self.unpopulated.push(dir);
            edits.push((key, value));
            return Ok(());
        }
        let session = Child::open(&dir, H::FORMAT, &ctx.overrides, Check::Exclusive)?;
        let mut sink = std::io::sink();
        let child = session.context(ctx.cwd.clone(), &mut sink);
        let inputs = if self.recursive { Inputs::capture(&child)? } else { Inputs::configuration(&child.repo.layout)? };
        let remote = url::remote_for_branch(&child.repo, &inputs.branch)?;
        if remote.is_empty() || remote.iter().any(u8::is_ascii_control) {
            return Err(Error::invalid("invalid submodule remote"));
        }
        let remote_key = [b"remote.".as_slice(), remote, b".url"].concat();
        let mut child_url = Vec::new();
        if (raw.starts_with(b"../") || raw.starts_with(b"./"))
            && !value.starts_with(b"/")
            && !value.split(|&b| b == b'/').next().is_some_and(|s| s.contains(&b':'))
        {
            for _ in path.split(|&b| b == b'/') {
                child_url.extend_from_slice(b"../");
            }
        }
        child_url.extend_from_slice(&value);
        edits.push((key, value));
        self.edits.entry(child.repo.layout.git_dir.join("config")).or_default().push((remote_key, child_url.clone()));
        if self.recursive {
            self.visit::<H>(&child, &[], Some(&child_url), depth + 1)?;
        }
        self.children.push((child.repo.layout, inputs));
        Ok(())
    }

    pub(super) fn snapshot<H: HashKind>(&mut self, ctx: &Context<'_>) -> Result<Snapshot<H>> {
        let file = &ctx.repo.layout.index_file;
        let snapshot = Snapshot::<H>::read(file)?;
        self.indexes.push(Bindings::capture(file, &snapshot, None)?);
        Ok(crate::sparse_checkout::expand_snapshot(ctx, snapshot)?.0)
    }

    pub(super) fn visit<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        paths: &[std::ffi::OsString],
        base: Option<&[u8]>,
        depth: u8,
    ) -> Result<bool> {
        let snapshot = self.snapshot::<H>(ctx)?;
        let manifest = super::mapping::load(ctx, &snapshot)?;
        let modules = super::mapping::by_path(&manifest)?;
        let mut selection = super::Selection::new(ctx, paths)?;
        let Some(slots) = selection.gitlinks(&snapshot.index, paths)? else { return Ok(false) };
        for slot in slots {
            let e = snapshot.index.entry(slot)?;
            if e.stage != 0 {
                return Err(Error::unsupported("sync unmerged submodule"));
            }
            let Some(module) = modules.get(e.path) else { continue };
            if selection.active(ctx, module.name, e.path)? {
                self.add::<H>(ctx, e.path, module.name, module.url.unwrap_or_default(), base, depth)?;
            }
        }
        Ok(true)
    }

    pub(super) fn prepare_init(&self, ctx: &Context<'_>, parent: Option<Inputs>) -> Result<Configs> {
        let timeout = fori_refs::LockTimeout::from_millis(ctx.repo.config.integer("core.configlocktimeout", 1000)?)?;
        let configs = Configs::init(&self.edits, timeout)?;
        self.check(ctx, parent)?;
        Ok(configs)
    }

    pub(super) fn prepare(&self, ctx: &Context<'_>, parent: Option<Inputs>) -> Result<Configs> {
        let configs = Configs::sync(&self.edits)?;
        self.check(ctx, parent)?;
        Ok(configs)
    }

    fn check(&self, ctx: &Context<'_>, parent: Option<Inputs>) -> Result<()> {
        for index in &self.indexes {
            index.check()?;
        }
        for (layout, inputs) in &self.children {
            inputs.check(layout)?;
        }
        for dir in &self.unpopulated {
            match dir.join(".git").symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Ok(meta) if meta.is_dir() && fori_repo::Repository::resolve_child_git_dir(dir)?.is_none() => {}
                _ => return Err(Error::invalid("submodule populated during sync")),
            }
        }
        if let Some(inputs) = parent {
            inputs.check(&ctx.repo.layout)?;
        }
        Ok(())
    }
}

pub(crate) fn read(file: &Path) -> Result<(Vec<u8>, fs::Permissions)> {
    use rustix::fs::{Mode, OFlags, open};
    let fd = open(file, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK, Mode::empty())
        .map_err(|e| Error::io("open", file, e.into()))?;
    let input = fs::File::from(fd);
    let meta = input.metadata().map_err(|e| Error::io("inspect", file, e))?;
    if !meta.is_file() {
        return Err(Error::invalid("expected regular repository config"));
    }
    let mut data = Vec::new();
    const LIMIT: u64 = 16 * 1024 * 1024;
    if input.take(LIMIT + 1).read_to_end(&mut data).map_err(|e| Error::io("read", file, e))? as u64 > LIMIT {
        return Err(Error::invalid("oversized repository config"));
    }
    Ok((data, meta.permissions()))
}
