//! Register an existing or freshly cloned working repository. The index splice is prepared
//! before publishing either configuration file or the new manifest blob.
use super::{foreach, mapping, options, sync, url};
use crate::{
    Context, ExitStatus,
    config::{self, Matcher, Outcome, Request},
    effects::index::{self, Action, LockedIndex, Updates},
    effects::submodule::Registration,
    output_error, revision,
    stage::Snapshot,
};
use fori_core::{Error, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_repo::{Hooks, Ignore, Repository};
use fori_work::checkout::Worktree;
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

struct Add<'a> {
    path: &'a [u8],
    name: &'a [u8],
    url: &'a [u8],
    branch: Option<&'a [u8]>,
    force: bool,
    quiet: bool,
    clone: crate::clone::modules::Policy,
    references: crate::clone::modules::References,
}

pub(super) struct Options<'a> {
    pub name: Option<&'a [u8]>,
    pub branch: Option<&'a [u8]>,
    pub quiet: bool,
    pub force: bool,
    pub clone: crate::clone::modules::Policy,
    pub references: crate::clone::modules::References,
}

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString], mut quiet: bool) -> Result<ExitStatus> {
    let mut iter = args.iter().map(|s| s.as_bytes()).peekable();
    let (mut name, mut branch, mut force) = (None, None, false);
    let mut clone = crate::clone::modules::Policy::default();
    let mut storage = b"files".as_slice();
    let (mut refs, mut depth) = (None, None);
    let mut references = crate::clone::modules::References::default();
    while let Some(&arg) = iter.peek() {
        match arg {
            b"--" => {
                iter.next();
                break;
            }
            b"-q" | b"--quiet" => quiet = true,
            b"-f" | b"--force" => force = true,
            b"--progress" => clone.progress = true,
            b"--dissociate" => references.dissociate = true,
            [b'-', b'b', value @ ..] if !value.is_empty() => branch = Some(value),
            a if a.starts_with(b"-") => {
                let mut pair = a.splitn(2, |&c| c == b'=');
                let key = pair.next().unwrap_or_default();
                let value = match pair.next() {
                    Some(value) => value,
                    None => {
                        iter.next();
                        let Some(&value) = iter.peek().filter(|v| !v.is_empty()) else { return options::usage() };
                        value
                    }
                };
                match key {
                    b"-b" | b"--branch" => branch = Some(value),
                    b"--name" => name = Some(value),
                    b"--reference" => references.paths = vec![OsStr::from_bytes(value).into()],
                    b"--ref-format" | b"--ref-storage-format" => refs = Some(value),
                    b"--object-storage-format" => storage = value,
                    b"--depth" => depth = Some(value),
                    _ => return options::usage(),
                }
            }
            _ => break,
        }
        iter.next();
    }
    let Some(url) = iter.next().filter(|v| !v.is_empty()) else { return options::usage() };
    if let Some(raw) = depth {
        let Some(n) = options::integer("option `depth'", raw) else { return Ok(ExitStatus::Usage) };
        clone.depth = std::num::NonZeroU32::new(n.max(0) as u32);
    }
    let explicit = iter.next();
    if iter.next().is_some() {
        eprint!("{USAGE}");
        return Ok(ExitStatus::Usage);
    }
    clone.refs = refs.map(options::refs).transpose()?;
    super::check_object_storage(storage)?;
    Options { name, branch, force, quiet, clone, references }.register(ctx, url, explicit)
}

pub(super) const USAGE: &str = "usage: git submodule add [<options>] [--] <repository> [<path>]

    -b, --[no-]branch <branch>
                          branch of repository to add as submodule
    -f, --[no-]force      allow adding an otherwise ignored submodule path
    -q, --[no-]quiet      print only error messages
    --[no-]progress       force cloning progress
    --[no-]reference <repository>
                          reference repository
    --[no-]ref-storage-format <format>
                          specify the reference storage format to use
    --[no-]object-storage-format <format>
                          specify the object storage format to use
    --[no-]dissociate     borrow the objects from reference repositories
    --[no-]name <name>    sets the submodule's name to the given string instead of defaulting to its path
    --[no-]depth <n>      depth for shallow clones\n\n";

impl Options<'_> {
    pub(super) fn register(self, ctx: &mut Context<'_>, url: &[u8], explicit: Option<&[u8]>) -> Result<ExitStatus> {
        let Self { name, branch, force, quiet, mut clone, references } = self;
        if !(url.starts_with(b"/") || url.starts_with(b"./") || url.starts_with(b"../") || url.contains(&b':')) {
            return Err(Error::invalid(format!(
                "repo URL: '{}' must be absolute or begin with ./|../",
                String::from_utf8_lossy(url)
            )));
        }
        let inferred;
        let path = match explicit {
            Some(path) => path,
            None => {
                inferred = crate::clone::guess(url, false, false)?;
                inferred.as_os_str().as_bytes()
            }
        };
        // Use the same repository-relative spelling for the gitlink, manifest and gitdir.
        let prefix = &ctx.repo.layout.prefix;
        if !prefix.is_empty() && (url.starts_with(b"./") || url.starts_with(b"../")) {
            return Err(Error::invalid("Relative path can only be used from the toplevel of the working tree"));
        }
        if path.starts_with(b"/") {
            return Err(Error::unsupported("absolute submodule mapping"));
        }
        let normalized = revision::prefix_path(prefix, path)?;
        let path = normalized.as_slice();
        if path.contains(&b':')
            && (explicit.is_none()
                || !mapping::literal_colon(path)
                || !(url.starts_with(b"/") || url.starts_with(b"./") || url.starts_with(b"../")))
            || name.is_some_and(|n| n.contains(&b':') && n != path)
        {
            return Err(Error::unsupported("submodule add path normalization"));
        }
        let name = name.unwrap_or(path);
        if name.is_empty() {
            return Err(Error::invalid("'' is not a valid submodule name"));
        }
        mapping::validate(name)?;
        mapping::validate(path)?;
        clone.single = clone.depth.is_some();
        let opts = Add { path, name, url, branch, force, quiet, clone, references };
        match ctx.repo.layout.format {
            Format::Sha1 => opts.execute::<Sha1>(ctx),
            Format::Sha256 => opts.execute::<Sha256>(ctx),
        }
    }
}

fn pair(bytes: &mut Vec<u8>, name: &str, field: &str, value: &[u8]) -> Result<()> {
    let key = format!("submodule.{name}.{field}");
    let req =
        Request::Pair { key: key.as_bytes(), value: Some(value), matcher: Matcher::Any, all: false, append: false };
    let mut next = Vec::new();
    if config::edit::rewrite(bytes, req, &mut next)? != Outcome::Changed {
        return Err(Error::unsupported("existing submodule configuration"));
    }
    *bytes = next;
    Ok(())
}

// Snapshot every populated gitfile before moving the enclosing directory.
fn backlinks<H: HashKind>(
    repo: Repository,
    root: &std::path::Path,
    destination: &std::path::Path,
    depth: u8,
    edits: &mut std::collections::BTreeMap<std::path::PathBuf, sync::Edits>,
    pointers: &mut Vec<(crate::effects::gitlink::Backlink, Repository, std::path::PathBuf)>,
) -> Result<()> {
    use super::children::{Check, Child};
    let admin = &repo.layout.git_dir;
    if depth >= 32
        || admin == &root.join(".git")
        || ["worktrees", "config.worktree"]
            .iter()
            .any(|name| !admin.join(name).symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound))
    {
        return Err(Error::unsupported("deep, embedded or shared nested submodule move"));
    }
    let changes = vec![(b"core.worktree".to_vec(), crate::rev_parse::relative(admin, destination))];
    if edits.insert(admin.join("config"), changes).is_some() {
        return Err(Error::invalid("overlapping submodule repositories"));
    }
    let pin = crate::effects::gitlink::Backlink::capture(&repo)?;
    if admin.join("modules").try_exists().map_err(|e| Error::io("inspect", admin, e))? {
        let manifest = mapping::read(root)?.ok_or_else(|| Error::unsupported("missing nested manifest"))?;
        let snapshot = Snapshot::<H>::read(&repo.layout.index_file)?;
        let modules: std::collections::BTreeMap<_, _> = mapping::by_path(&manifest)?.into_iter().collect();
        for (path, module) in modules {
            if !snapshot.index.cursor().get(path, 0)?.is_some_and(|entry| entry.mode == 0o160000) {
                return Err(Error::unsupported("untracked nested mapping"));
            }
            if let Some(dir) = foreach::populated(&repo, root, path, module.name)? {
                let child = Child::open(&dir, H::FORMAT, &[], Check::Exclusive)?.repo;
                backlinks::<H>(child, &dir, &destination.join(OsStr::from_bytes(path)), depth + 1, edits, pointers)?;
            }
        }
    }
    pointers.push((pin, repo, destination.to_owned()));
    Ok(())
}

pub(crate) fn move_link<H: HashKind>(
    ctx: &Context<'_>,
    base: Snapshot<H>,
    mut edits: Updates<H>,
    links: &[(Vec<u8>, Vec<u8>)],
    rename: impl FnOnce() -> Result<Vec<(Vec<u8>, fori_index::StatData)>>,
) -> Result<ExitStatus> {
    use super::children::{Check, Child};
    use crate::effects::submodule::{Configs, Manifest};
    let root = ctx.root()?;
    if ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::unsupported("sparse submodule move"));
    }
    let original = mapping::contents(root)?;
    let before = original.as_ref().map_or(&[][..], |(bytes, _)| bytes.as_slice());
    let cfg = mapping::parse(before)?;
    let modules = mapping::by_path(&cfg)?;
    let mut cursor = base.index.cursor();
    let manifest = cursor.get(b".gitmodules", 0)?;
    if manifest.is_some() != original.is_some() {
        return Err(Error::unsupported("missing or untracked .gitmodules"));
    }
    if let Some(entry) = manifest
        && entry.id != hash_object::<H>(ObjectKind::Blob, before)?
    {
        return Err(Error::invalid("Please stage your changes to .gitmodules or stash them to proceed"));
    }
    let tree = Worktree::open(root, &ctx.repo.config)?;
    let mut changes = std::collections::BTreeMap::new();
    let mut after = before.to_vec();
    let mut pointers = Vec::new();
    let mut relocations = Vec::new();
    let mut refresh = Vec::new();
    let mut missing = Vec::new();
    let mut cleaner = crate::cleaner(&ctx.repo, &base.index)?;
    if manifest.is_some_and(|m| m.mode != 0o100644)
        || manifest.is_some_and(|e| e.flags.skip_worktree || e.flags.assume_valid || e.flags.intent_to_add)
        || cleaner.would_convert(b".gitmodules")?
    {
        return Err(Error::unsupported("modified or special submodule move"));
    }
    index::preflight_racy(&base, &mut cleaner)?;
    drop(cleaner);
    for (from, dest) in links {
        let (from, dest) = (from.as_slice(), dest.as_slice());
        let destination = root.join(OsStr::from_bytes(dest));
        if dest.starts_with(b"-") || cursor.get(dest, 0)?.is_some() || !base.index.directory(dest).is_empty() {
            return Err(Error::unsupported("option-like or overlapping submodule move"));
        }
        mapping::validate(dest)?;
        let link = cursor.get(from, 0)?.ok_or_else(|| Error::invalid("missing gitlink"))?;
        if link.flags.skip_worktree || link.flags.assume_valid || link.flags.intent_to_add {
            return Err(Error::unsupported("special submodule move"));
        }
        edits.push(from, Action::Remove);
        let mut flags = link.flags;
        flags.fsmonitor_valid = false;
        edits.push(dest, Action::Stage(0, link.id, link.mode, link.stat, flags));
        let module = modules.get(from);
        if module.is_none() && modules.contains_key(dest) {
            // A directory/file conflict can leave an empty gitlink at a temporary name.
            let source = RepoPath::new(from)?;
            if links.len() != 1 || !tree.inspect_removals(source, |_, _| false)? {
                return Err(Error::unsupported("unmapped gitlink"));
            }
            let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, edits)?;
            checked.publish_paths(ctx, || {
                if !tree.inspect_removals(source, |_, _| false)? {
                    return Err(Error::invalid("gitlink directory changed"));
                }
                let stats = rename()?;
                eprintln!(
                    "warning: Could not find section in .gitmodules where path={}",
                    String::from_utf8_lossy(from)
                );
                Ok(stats)
            })?;
            return Ok(ExitStatus::Success);
        };
        if modules.contains_key(dest) {
            return Err(Error::invalid("destination already mapped"));
        }
        let dir = foreach::populated(&ctx.repo, root, from, module.map_or(from, |m| m.name))?
            .ok_or_else(|| Error::unsupported("unpopulated gitlink"))?;
        let child = Child::open(&dir, H::FORMAT, &ctx.overrides, Check::Exclusive)?.repo;
        let admin = &child.layout.git_dir;
        let embedded = *admin == dir.join(".git");
        if embedded {
            if child.config.raw("core.worktree").is_some()
                || ["modules", "worktrees", "config.worktree", "objects/info/alternates"].iter().any(|path| {
                    !admin.join(path).symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                })
            {
                return Err(Error::unsupported("embedded repository with nested or external storage"));
            }
        } else {
            // Atomic gitfile replacement changes the containing directory mtime.
            // Carry forward a matching cache field, never bless a stale one.
            if tree.stat(RepoPath::new(from)?)?.is_some_and(|s| s.stat.mtime == link.stat.mtime) {
                refresh.push((dest, link.stat));
            }
            backlinks::<H>(child, &dir, &destination, 0, &mut changes, &mut pointers)?;
        }
        if let Some(module) = module {
            let name = std::str::from_utf8(module.name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
            pair(&mut after, name, "path", dest)?;
        } else if original.is_some() {
            missing.push(from);
        }
    }
    if after != before {
        mapping::by_path(&mapping::parse(&after)?)?;
        let blob = hash_object::<H>(ObjectKind::Blob, &after)?;
        edits.push(b".gitmodules", Action::Stage(0, blob, 0o100644, Default::default(), Default::default()));
    }
    let objects = ctx.objects::<H>()?;
    let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, edits)?;
    let manifest = original
        .as_ref()
        .filter(|_| after != before)
        .map(|(_, mode)| Manifest::prepare(root, before, mode.clone(), &after))
        .transpose()?;
    let config = Configs::sync(&changes)?;
    for (pin, child, destination) in &pointers {
        let source = child.layout.worktree.as_deref().ok_or_else(|| Error::invalid("missing worktree"))?;
        let admin = &child.layout.git_dir;
        if crate::rev_parse::relative(source, admin) != crate::rev_parse::relative(destination, admin) {
            relocations.push(pin.relocated(child, destination)?);
        }
    }
    let mut moved = false;
    checked
        .publish_paths(ctx, || {
            for (pin, child, _) in &pointers {
                pin.verify(child)?;
            }
            if manifest.is_some() {
                objects.write(ObjectKind::Blob, &after)?;
            }
            let mut stats = rename()?;
            moved = true;
            for write in relocations {
                write()?;
            }
            config.publish()?;
            for (dest, mut cached) in refresh {
                if let Some(actual) = tree.stat(RepoPath::new(dest)?)? {
                    cached.mtime = actual.stat.mtime;
                    stats.push((dest.to_vec(), cached));
                }
            }
            for from in missing {
                eprintln!(
                    "warning: Could not find section in .gitmodules where path={}",
                    String::from_utf8_lossy(from)
                );
            }
            let Some(manifest) = manifest else {
                return Ok(stats);
            };
            manifest.publish()?;
            let actual =
                tree.stat(RepoPath::new(b".gitmodules")?)?.ok_or_else(|| Error::invalid("missing .gitmodules"))?;
            stats.push((b".gitmodules".to_vec(), actual.stat));
            Ok(stats)
        })
        .inspect_err(|_| {
            if moved {
                for (_, dest) in links {
                    eprintln!(
                        "error: submodule worktree moved to '{}'; check .gitmodules and the index",
                        String::from_utf8_lossy(dest)
                    );
                }
            }
        })?;
    Ok(ExitStatus::Success)
}

impl Add<'_> {
    fn execute<H: HashKind>(&self, ctx: &mut Context<'_>) -> Result<ExitStatus> {
        let root = ctx.root()?;
        let name = std::str::from_utf8(self.name).map_err(|_| Error::unsupported("non-UTF-8 submodule name"))?;
        let mut registration = Vec::new();
        pair(&mut registration, name, "url", self.url)?;
        mapping::parse(&registration)?;
        let parent = super::fresh::Parent::capture(ctx)?;
        let parent_head = revision::head::<H>(&ctx.repo.layout)?;
        let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let original = mapping::contents(root)?;
        if original.is_none() && base.index.cursor().get(b".gitmodules", 0)?.is_some_and(|e| e.flags.skip_worktree) {
            return Err(Error::invalid("please make sure that the .gitmodules file is in the working tree"));
        }
        let mut manifest = original.as_ref().map(|(data, _)| data.clone()).unwrap_or_default();
        let current = mapping::for_add(&manifest)?;
        let modules = mapping::by_path(&current)?;
        let mut tracked = false;
        let mut reconfigure = false;
        for slot in base.index.slots() {
            let entry = base.index.entry(slot)?;
            // Git's `add` leaves unrelated conflicts and flagged entries alone.
            let special = entry.stage != 0 || entry.flags.intent_to_add || entry.flags.assume_valid;
            if entry.flags.skip_worktree
                || special
                    && (entry.path == b".gitmodules"
                        || entry.path == self.path
                        || entry.path.strip_prefix(self.path).is_some_and(|s| s.starts_with(b"/"))
                        || self.path.strip_prefix(entry.path).is_some_and(|s| s.starts_with(b"/")))
            {
                return Err(Error::unsupported("submodule add with special index entries"));
            }
            if entry.path == b".gitmodules" {
                tracked = true;
                if entry.mode != 0o100644
                    || original.is_none()
                    || entry.id != hash_object::<H>(ObjectKind::Blob, &manifest)?
                {
                    return Err(Error::unsupported("modified .gitmodules"));
                }
            }
            if entry.path == self.path || entry.path.strip_prefix(self.path).is_some_and(|s| s.starts_with(b"/")) {
                if !self.force {
                    return Err(Error::invalid(format!(
                        "'{}' already exists in the index",
                        String::from_utf8_lossy(self.path)
                    )));
                }
                if entry.mode == 0o160000
                    && entry.path == self.path
                    && modules.get(self.path).is_some_and(|m| m.name == self.name)
                {
                    reconfigure = true;
                    continue;
                }
                return Err(Error::unsupported("submodule add index overlap"));
            }
            if self.path.strip_prefix(entry.path).is_some_and(|s| s.starts_with(b"/")) {
                return Err(Error::unsupported("submodule add index overlap"));
            }
        }
        let generated;
        let name = if let Some((&other, _)) = modules.iter().find(|(p, m)| **p != self.path && m.name == self.name) {
            if !self.force {
                return Err(Error::invalid(format!(
                    "submodule name '{name}' already used for path '{}'",
                    String::from_utf8_lossy(other)
                )));
            }
            // A section without a path still occupies a name. Index the names once, not per suffix.
            let names: std::collections::HashSet<_> = current
                .entries()
                .filter_map(|(_, key, _)| key.strip_prefix(b"submodule.")?.rsplitn(2, |&b| b == b'.').nth(1))
                .collect();
            generated = (1..=names.len() + 1)
                .map(|i| format!("{name}{i}"))
                .find(|n| !names.contains(n.as_bytes()))
                .ok_or_else(|| Error::invalid("no available submodule name"))?;
            mapping::validate(generated.as_bytes())?;
            let prefix = format!("submodule.{generated}.");
            if ctx.repo.config.entries().any(|(_, k, _)| k.starts_with(prefix.as_bytes())) {
                return Err(Error::unsupported("existing configuration for generated submodule name"));
            }
            generated.as_str()
        } else {
            name
        };
        let module_name = name.as_bytes();
        let gitdir = mapping::Gitdirs::new(&ctx.repo)?.plan(module_name)?;
        let resolved = url::resolve(ctx, self.url)?;
        // Add tests raw wildmatch patterns, unlike init's pathspec selection.
        let mut covered = false;
        for value in ctx.repo.config.all("submodule.active") {
            let pattern = value.ok_or_else(|| Error::invalid("missing submodule.active pathspec"))?;
            covered |= fori_repo::Pattern::new(pattern, false, false).matches(self.path);
        }
        // A failed final index write can leave a complete first registration on disk.
        let retry = !tracked && modules.contains_key(self.path);
        if !tracked && !retry && original.is_some() {
            // Preserve existing mappings and ignore settings, but do not stage arbitrary local config.
            mapping::parse(&manifest)?;
            if current.entries().any(|(_, key, _)| {
                !key.starts_with(b"submodule.")
                    || !matches!(key.rsplit(|&c| c == b'.').next(), Some(b"path" | b"url" | b"ignore" | b"branch"))
            }) {
                return Err(Error::unsupported("untracked .gitmodules settings"));
            }
        }
        if retry {
            if ctx.repo.config.get(&format!("submodule.{name}.url")) != Some(resolved.as_ref())
                || !ctx.repo.config.boolean(&format!("submodule.{name}.active"), covered)?
            {
                return Err(Error::unsupported("untracked .gitmodules"));
            }
            manifest.clear();
        } else if !reconfigure && modules.contains_key(self.path) {
            return Err(Error::unsupported("existing submodule mapping"));
        }
        let (child, fresh, head) = if let Some(dir) = foreach::populated(&ctx.repo, root, self.path, module_name)? {
            let child = Repository::discover_child(&dir, &ctx.overrides)?;
            if child.layout.format != H::FORMAT {
                return Err(Error::invalid("cannot add a submodule of a different hash algorithm"));
            }
            if child.layout.worktree.as_ref() != Some(&dir)
                || child.layout.common_dir != child.layout.git_dir
                || Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&child.layout.git_dir)
            {
                return Err(Error::unsupported("submodule add layout"));
            }
            let attached = super::children::Location::capture(&child)?.attachment::<H>(&child)?;
            let head = attached.head.id.ok_or_else(|| {
                Error::invalid(format!("'{}' does not have a commit checked out", String::from_utf8_lossy(self.path)))
            })?;
            let inputs = super::fresh::Parent::configuration(&child.layout)?;
            (Some((child, attached, inputs)), None, head)
        } else {
            if retry || reconfigure {
                return Err(Error::unsupported("re-registering an unpopulated submodule"));
            }
            // Unlike update --init, add never adopts a pre-existing empty directory.
            let dir = mapping::directory(root, self.path)?;
            if dir.try_exists().map_err(|e| Error::io("inspect", &dir, e))?
                && dir.read_dir().map_err(|e| Error::io("read", &dir, e))?.next().is_none()
            {
                return Err(Error::invalid(format!(
                    "'{}' already exists and is not a valid git repo",
                    String::from_utf8_lossy(self.path)
                )));
            }
            if self.clone.depth.is_some()
                && (!resolved.starts_with(b"file:///")
                    || self.branch.is_some()
                    || crate::transfer::config::fetch_url(
                        &fori_repo::Config::standalone(&ctx.cwd, &ctx.overrides)?,
                        None,
                        Some(&resolved),
                    )? != resolved.as_ref())
            {
                return Err(Error::unsupported("shallow add requires file transport and default branch"));
            }
            let (plan, head) = super::fresh::Fresh::<H>::for_add(
                ctx,
                self.path,
                (module_name, &gitdir.storage),
                &resolved,
                self.branch,
                self.force && module_name == self.name && self.clone.refs.is_none() && self.clone.depth.is_none(),
            )?;
            if !plan.retained() {
                self.references.check(ctx, self.clone)?;
            }
            (None, Some(plan), head)
        };
        let cfg = &ctx.repo.config;
        let hooks = Hooks::new(&ctx.repo)?;
        if cfg.boolean("core.sparsecheckout", false)?
            || hooks.find("post-index-change").is_some()
            || hooks.configured("post-index-change")?.next().is_some()
        {
            return Err(Error::unsupported("submodule add configuration"));
        }
        let mut cleaner = crate::cleaner(&ctx.repo, &base.index)?;
        if cleaner.would_convert(b".gitmodules")? {
            return Err(Error::unsupported("converted .gitmodules"));
        }
        index::preflight_racy(&base, &mut cleaner)?;
        if !self.force {
            let mut rules = Ignore::open(&ctx.repo)?;
            let mut data = Vec::new();
            let mut parent = b"".as_slice();
            for end in
                self.path.iter().enumerate().filter_map(|(n, b)| (*b == b'/').then_some(n)).chain([self.path.len()])
            {
                let sub = self.path.get(..end).ok_or_else(|| Error::invalid("submodule path"))?;
                let file = if parent.is_empty() { b".gitignore".to_vec() } else { [parent, b"/.gitignore"].concat() };
                if cleaner.read_raw(&file, &mut data)? {
                    rules.push(parent, OsStr::from_bytes(&file).into(), &data);
                }
                if rules.check(sub, true).is_some_and(|m| m.ignored) {
                    use std::io::Write;
                    let advice = cfg.boolean("advice.addignoredfile", true)?;
                    let mut err = std::io::stderr().lock();
                    writeln!(err, "The following paths are ignored by one of your .gitignore files:")
                        .map_err(output_error)?;
                    err.write_all(sub).map_err(output_error)?;
                    writeln!(err).map_err(output_error)?;
                    if advice {
                        writeln!(err, "hint: Use -f if you really want to add them.\nhint: Disable this message with \"git config set --global advice.addIgnoredFile false\"").map_err(output_error)?;
                    }
                    return Ok(ExitStatus::Failure);
                }
                parent = sub;
            }
        }
        drop(cleaner);
        pair(&mut manifest, name, "path", self.path)?;
        pair(&mut manifest, name, "url", self.url)?;
        if let Some(branch) = self.branch {
            pair(&mut manifest, name, "branch", branch)?;
        }
        if retry && original.as_ref().is_none_or(|(bytes, _)| *bytes != manifest) {
            return Err(Error::unsupported("untracked .gitmodules"));
        }
        let parsed = mapping::for_add(&manifest)?;
        let checked = mapping::by_path(&parsed)?;
        if checked.get(self.path).is_none_or(|m| m.name != module_name || m.url != Some(self.url)) {
            return Err(Error::invalid("invalid submodule registration"));
        }
        let config = ctx.repo.layout.common_dir.join("config");
        let saved = sync::read(&config)?;
        let mut local = saved.0.clone();
        if let Some(value) = &gitdir.value {
            pair(&mut local, name, "gitdir", value)?;
        }
        pair(&mut local, name, "url", &resolved)?;
        if !covered {
            pair(&mut local, name, "active", b"true")?;
        }
        let store = ctx.objects::<H>()?;
        let blob = hash_object::<H>(ObjectKind::Blob, &manifest)?;
        let tree = Worktree::open(root, cfg)?;
        let stat = if child.is_some() {
            tree.stat(RepoPath::new(self.path)?)?.ok_or_else(|| Error::invalid("missing submodule directory"))?.stat
        } else {
            Default::default()
        };
        let mut edits = Updates::for_image(&base);
        edits.push(b".gitmodules", Action::Stage(0, blob, 0o100644, Default::default(), Default::default()));
        edits.push(self.path, Action::Stage(0, head, 0o160000, stat, Default::default()));
        let checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, edits)?;
        let retained = fresh.as_ref().is_some_and(|plan| plan.retained());
        let adding = fresh.is_some();
        let check_parent = || {
            if revision::head::<H>(&ctx.repo.layout)? != parent_head
                || Repository::resolve_child_git_dir(root)?.as_ref() != Some(&ctx.repo.layout.git_dir)
            {
                return Err(Error::invalid("superproject changed during registration"));
            }
            Ok(())
        };
        let mut registered = false;
        let mut completed = None;
        checked
            .publish_add(ctx, |check_index| {
                let registration = Registration::prepare(root, &config, saved, original, &local, &manifest)?;
                let mut stats = Vec::with_capacity(2);
                let (repo, attached, inputs) = if let Some(plan) = fresh {
                    parent.check(&ctx.repo)?;
                    registration.check()?;
                    check_parent()?;
                    check_index()?;
                    let attached = plan.attach(ctx, self.quiet, self.branch, self.clone, &self.references)?;
                    let dir = mapping::directory(root, self.path)?;
                    let modules = mapping::directory(&ctx.repo.layout.git_dir, b"modules")?;
                    let admin = mapping::directory(&modules, &gitdir.storage)?;
                    if Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&admin) {
                        return Err(Error::invalid("submodule gitdir changed during registration"));
                    }
                    let repo = super::children::Child::open(
                        &dir,
                        H::FORMAT,
                        &ctx.overrides,
                        super::children::Check::Exclusive,
                    )?
                    .repo;
                    if repo.layout.git_dir != admin {
                        return Err(Error::invalid("submodule changed during attachment"));
                    }
                    let actual = tree
                        .stat(RepoPath::new(self.path)?)?
                        .ok_or_else(|| Error::invalid("missing fresh submodule"))?;
                    stats.push((self.path.to_vec(), actual.stat));
                    let inputs = super::fresh::Parent::configuration(&repo.layout)?;
                    (repo, attached, inputs)
                } else {
                    child.ok_or_else(|| Error::invalid("missing submodule checkout"))?
                };
                let check = move || {
                    check_parent()?;
                    mapping::directory(root, self.path)?;
                    attached.check(&repo)?;
                    inputs.check(&repo)
                };
                check_index()?;
                check()?;
                parent.check(&ctx.repo)?;
                registration.check()?;
                store.write(ObjectKind::Blob, &manifest)?;
                let verify = registration.publish(&local, &manifest, &|| {
                    check_index()?;
                    check()
                })?;
                registered = true;
                let actual =
                    tree.stat(RepoPath::new(b".gitmodules")?)?.ok_or_else(|| Error::invalid("missing .gitmodules"))?;
                stats.push((b".gitmodules".to_vec(), actual.stat));
                let completed = &mut completed;
                Ok((stats, move || {
                    check()?;
                    verify()?;
                    *completed = Some((check, verify));
                    Ok(())
                }))
            })
            .and_then(|()| {
                // The index lock is gone. Check only the two entries we published,
                // not the whole generation: a peer can stage unrelated files.
                let (check, verify) = completed.ok_or_else(|| Error::invalid("missing submodule registration"))?;
                let image = crate::worktree::read_result_index::<H>(&ctx.repo.layout.index_file)?;
                let mut cursor = image.index.cursor();
                for (path, mode, id) in [(self.path, 0o160000, head), (b".gitmodules", 0o100644, blob)] {
                    if !cursor.get(path, 0)?.is_some_and(|entry| entry.mode == mode && entry.id == id) {
                        return Err(Error::invalid("submodule registration changed in index"));
                    }
                }
                check()?;
                verify()
            })
            .inspect_err(|_| {
                if registered {
                    eprintln!("error: published submodule registration; check the index before retrying");
                }
            })?;
        if adding {
            if retained {
                ctx.line(format!("Reactivating local git directory for submodule '{name}'").as_bytes())?;
            }
            return Ok(ExitStatus::Success);
        }
        ctx.out
            .write_all(b"Adding existing repo at '")
            .and_then(|()| ctx.out.write_all(self.path))
            .and_then(|()| ctx.out.write_all(b"' to the index\n"))
            .map_err(output_error)?;
        Ok(ExitStatus::Success)
    }
}
