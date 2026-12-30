//! Map parents before children and retain the original tips across rewrites.
use crate::effects::claim::Claimed;
use crate::{
    Context, ExitStatus, diff_tree,
    effects::refs,
    output_error, ranges,
    stage::Snapshot,
    working::{LockedIndex, Updates},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_history::{Commit, Options, Order};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore, Target};
use std::{collections::BTreeSet, ffi::OsString, os::unix::ffi::OsStrExt, time::Instant};
mod state;
mod tags;
use std::{ffi::OsStr, io::Write, process::Command};

struct Filter<'a> {
    force: bool,
    scratch: Option<std::path::PathBuf>,
    prune: bool,
    branches: Vec<&'a [u8]>,
    all: bool,
    paths: Option<fori_repo::Pathspec>,
    subdir: Option<&'a [u8]>,
    state: Option<RefName<'a>>,
    tags: Option<&'a OsStr>,
    scripts: Vec<(&'static str, &'a OsStr)>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut filter = Filter {
        force: false,
        scratch: None,
        prune: false,
        branches: Vec::new(),
        all: false,
        paths: None,
        subdir: None,
        state: None,
        tags: None,
        scripts: Vec::new(),
    };
    let mut literal = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            option @ (b"--env-filter" | b"--tree-filter" | b"--index-filter" | b"--msg-filter" | b"--parent-filter"
            | b"--commit-filter")
                if !literal =>
            {
                let key = match option {
                    b"--env-filter" => "env_filter",
                    b"--tree-filter" => "tree_filter",
                    b"--index-filter" => "index_filter",
                    b"--msg-filter" => "msg_filter",
                    b"--parent-filter" => "parent_filter",
                    _ => "commit_filter",
                };
                filter.scripts.push((key, args.next().ok_or_else(|| Error::invalid("missing filter script"))?));
            }
            b"-f" | b"--force" if !literal => filter.force = true,
            b"-d" if !literal => {
                let path = ctx.cwd.join(args.next().ok_or_else(|| Error::invalid("missing scratch directory"))?);
                let parent = path.parent().ok_or_else(|| Error::refused("filter scratch directory"))?;
                let parent = parent.canonicalize().map_err(|e| Error::io("resolve scratch parent", parent, e))?;
                if ctx.root()?.parent() != Some(parent.as_path()) {
                    return Err(Error::refused("filter scratch directory must be a sibling of the worktree"));
                }
                filter.scratch =
                    Some(parent.join(path.file_name().ok_or_else(|| Error::refused("filter scratch name"))?));
            }
            b"--prune-empty" if !literal => filter.prune = true,
            b"--remap-to-ancestor" if !literal => (),
            b"--all" if literal => filter.all = true,
            b"--" if !literal => literal = true,
            b"--" => {
                filter.paths = Some(ctx.repo.config.pathspec(b"", args.as_slice())?);
                break;
            }
            b"--tag-name-filter" if !literal => {
                filter.tags = Some(args.next().ok_or_else(|| Error::invalid("missing tag filter"))?)
            }
            b"--state-branch" if !literal => {
                let name = RefName::new(args.next().ok_or_else(|| Error::invalid("missing state branch"))?.as_bytes())?;
                if !name.is_branch_slot() && !name.as_bytes().starts_with(b"refs/")
                    || name.as_bytes().starts_with(b"refs/original/")
                    || name.as_bytes().starts_with(b"refs/tags/")
                {
                    return Err(Error::invalid("invalid state branch"));
                }
                filter.state = Some(name);
            }
            b"--subdirectory-filter" if !literal => {
                let path = args.next().ok_or_else(|| Error::invalid("missing subdirectory"))?.as_bytes();
                fori_core::RepoPath::new(path)?;
                filter.subdir = Some(path);
            }
            name if literal && name.starts_with(b":") => {
                let mut paths = vec![arg.clone()];
                paths.extend(args.cloned());
                filter.paths = Some(ctx.repo.config.pathspec(b"", &paths)?);
                break;
            }
            name if !name.starts_with(b"-") => filter.branches.push(name),
            option if !literal && option.starts_with(b"-") => {
                return Err(Error::refused_option("filter-branch", option));
            }
            _ => return Err(Error::refused("filter-branch: expected one branch")),
        }
    }
    if filter.scratch.is_some() && filter.scripts.is_empty() {
        return Err(Error::refused("explicit scratch directory without shell filters"));
    }
    if filter.paths.as_ref().is_some_and(|spec| {
        spec.needs_attributes() || filter.subdir.is_some() || filter.state.is_some() || !filter.scripts.is_empty()
    }) {
        return Err(Error::refused("filter-branch combined path filters"));
    }
    if filter.all
        && (!filter.branches.is_empty()
            || filter.prune
            || filter.paths.is_some()
            || filter.subdir.is_some()
            || filter.tags.is_some()
            || filter.state.is_some()
            || !filter.scripts.is_empty()
            || ctx.repo.local_env("GIT_REPLACE_REF_BASE").is_some())
    {
        return Err(Error::refused("filter-branch --all with additional transformations"));
    }
    if !filter.all && filter.branches.is_empty() {
        filter.branches.push(b"HEAD");
    }
    if filter.prune && filter.scripts.iter().any(|(k, _)| *k == "commit_filter") {
        return Err(Error::invalid("Cannot set --prune-empty and --commit-filter at the same time"));
    }
    if filter.subdir.is_some() && !filter.scripts.is_empty() {
        return Err(Error::refused("subdirectory with shell filters"));
    }
    // Do not silently bypass the destructive rewrite warning and grace
    // period. Only handle invocations that explicitly suppress it.
    if !["FILTER_BRANCH_SQUELCH_WARNING", "GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
    {
        return Err(Error::refused("filter-branch without FILTER_BRANCH_SQUELCH_WARNING"));
    }
    let layout = &ctx.repo.layout;
    if !layout.prefix.is_empty() {
        return Err(Error::refused("filter-branch outside the worktree root"));
    }
    if layout.common_dir.join("shallow").exists() {
        return Err(Error::refused("filter-branch in a shallow repository"));
    }
    if layout.common_dir.join("info/grafts").exists() {
        return Err(Error::refused("filter-branch with info/grafts"));
    }
    if layout.partial_clone.is_some() {
        return Err(Error::refused("filter-branch with extensions.partialClone"));
    }
    if ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::refused("filter-branch with core.sparseCheckout"));
    }
    if ctx.repo.config.get("i18n.commitencoding").is_some() {
        return Err(Error::refused("filter-branch with i18n.commitEncoding"));
    }
    match layout.format {
        Format::Sha1 => rewrite::<Sha1>(ctx, filter),
        Format::Sha256 => rewrite::<Sha256>(ctx, filter),
    }
}

fn clean<H: HashKind>(ctx: &mut Context<'_>, all: bool, base: &Snapshot<H>) -> Result<bool> {
    // git-sh-setup's require_clean_work_tree checks the two layers
    // independently, even when the worktree matches HEAD again.
    let head = if all { checkout_tree::<H>(ctx, &ctx.objects()?)?.to_string() } else { "HEAD".to_owned() };
    let mut changed = |args: &[&str]| -> Result<bool> {
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        Ok(diff_tree::capture_diff(ctx, &args, &mut Vec::new())? != ExitStatus::Success)
    };
    let unstaged = changed(&["--quiet", "--ignore-submodules", "--"])?;
    let staged = changed(&["--cached", "--quiet", "--ignore-submodules", &head, "--"])?;
    if unstaged || staged {
        report_conflicts(ctx, base)?;
    }
    if unstaged {
        eprintln!("Cannot rewrite branches: You have unstaged changes.");
    }
    if staged {
        if unstaged {
            eprintln!("Additionally, your index contains uncommitted changes.");
        } else {
            eprintln!("Cannot rewrite branches: Your index contains uncommitted changes.");
        }
    }
    Ok(!unstaged && !staged)
}

// The quiet refresh in require_clean_work_tree still reports unmerged paths.
fn report_conflicts<H: HashKind>(ctx: &mut Context<'_>, base: &Snapshot<H>) -> Result<()> {
    let mut previous = None;
    for slot in base.index.conflicts() {
        let path = base.index.path(slot)?;
        if previous != Some(path) {
            ctx.out.write_all(path).map_err(output_error)?;
            ctx.line(b": needs merge")?;
            previous = Some(path);
        }
    }
    Ok(())
}

// A clean index can still have an invalid cache tree after a staged change
// was undone. Bind the payload to this snapshot, not the earlier clean check.
// Replacement trees affect checkout contents, not the tree ID encoded in a commit.
fn checkout_tree<H: HashKind>(ctx: &Context<'_>, objects: &fori_odb::ObjectStore<H>) -> Result<Id<H>> {
    let head = crate::revision::head::<H>(&ctx.repo.layout)?.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
    ranges::replacements(ctx)?.resolve(crate::revision::tree(objects, head, &mut Vec::new())?)
}

fn refresh<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    base: Snapshot<H>,
    undo: bool,
) -> Result<()> {
    crate::effects::index::check_write_config(ctx)?;
    let head = crate::revision::head::<H>(&ctx.repo.layout)?.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
    let tree = crate::revision::tree(objects, head, &mut Vec::new())?;
    let trees = crate::stage::Store(objects).materialize(ctx)?;
    let changed = || Error::invalid("index no longer matches HEAD during filter-branch");
    let mut slots = base.index.slots();
    let payload = crate::read_tree::unpack(&trees, Some(tree), |path, item| {
        let entry = base.index.entry(slots.next().ok_or_else(changed)?)?;
        if entry.stage != 0 || entry.path != path || entry.id != item.id || entry.mode != item.mode {
            return Err(changed());
        }
        Ok(())
    })?;
    if slots.next().is_some() {
        return Err(changed());
    }
    if !base.index.racy().is_empty() {
        let mut cleaner = fori_work::Cleaner::new(&ctx.repo, &base.index)?;
        crate::effects::index::preflight_racy(&base, &mut cleaner)?;
    }
    let mut updates = Updates::for_image(&base);
    // read-tree -u -m HEAD also advances the index timestamp when the
    // entries and cache tree are identical. The next add observes this.
    updates.force_write = true;
    updates.updated_workdir = true;
    updates.discard_undo = undo;
    let mut checked = LockedIndex::after_preflight(ctx, base)?.check(ctx, updates)?;
    checked.prime(ctx, &payload)?;
    checked.publish(ctx)
}

fn check_commit<H: HashKind>(commit: &Commit<'_, H>) -> Result<()> {
    if commit.headers().any(|h| {
        ![b"tree".as_slice(), b"parent", b"author", b"committer", b"gpgsig", b"gpgsig-sha256"]
            .iter()
            .any(|key| h.value(key).is_some())
    }) || commit.message().contains(&0)
    {
        return Err(Error::refused("filter-branch: nonstandard commit headers or NUL in message"));
    }
    Ok(())
}

impl Filter<'_> {
    fn apply<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        dir: &Claimed,
        id: Id<H>,
        commit: &Commit<'_, H>,
        parents: &[(Id<H>, Id<H>)],
    ) -> Result<Option<Id<H>>> {
        let work = dir.checkout()?;
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(include_str!("filter_branch/filters.sh"))
            .current_dir(work.path())
            .env("FORI", std::env::current_exe().map_err(|e| Error::io("resolve executable", "fori", e))?)
            .env("GIT_DIR", &ctx.repo.layout.git_dir)
            .env("GIT_WORK_TREE", work.path())
            .env("GIT_INDEX_FILE", dir.path().join("index"))
            .env("workdir", dir.path())
            .env("GIT_COMMIT", id.to_string())
            .env("tree", commit.tree.to_string())
            .env("prune", if self.prune { "yes" } else { "" })
            .env("EMPTY_TREE", hash_object::<H>(ObjectKind::Tree, b"")?.to_string())
            .env("parentstr", parents.iter().map(|(p, _)| format!("-p {p}")).collect::<Vec<_>>().join(" "))
            .env("msg_filter", "cat");
        for key in ["tree_filter", "index_filter", "env_filter", "parent_filter", "commit_filter"] {
            cmd.env_remove(key);
        }
        cmd.envs(self.scripts.iter().copied());
        for role in ["author", "committer"] {
            let ident = commit
                .headers()
                .find_map(|h| h.value(role.as_bytes()))
                .ok_or_else(|| Error::corrupt("missing identity"))?;
            for (key, value) in ["NAME", "EMAIL", "DATE"].into_iter().zip(crate::commit::author_environment(ident)?) {
                cmd.env(format!("GIT_{}_{key}", role.to_ascii_uppercase()), value);
            }
        }
        let out = fori_core::child::capture(cmd, commit.message())?;
        std::io::stderr().write_all(&out.stderr).map_err(output_error)?;
        if !out.status.success() {
            return Err(Error::invalid("commit filtering failed"));
        }
        let value = out.stdout.trim_ascii();
        let result = if value.is_empty() {
            None
        } else {
            Some(Id::from_hex(value).ok_or_else(|| Error::invalid("expected a single filtered commit"))?)
        };
        let path = dir.path().join("map").join(id.to_string());
        crate::effects::bootstrap::write_new(&path, &out.stdout)?;
        Ok(result)
    }
}

// Check the whole plan after user filters, before consuming any old backups.
// Each publication still checks its own expectation under the backend lock.
fn check_edit<H: HashKind>(refs: &dyn RefStore<H>, edit: &Edit<'_, H>) -> Result<()> {
    match (edit.expected, refs.read(edit.name)?) {
        (Expected::Direct(old), Some(Target::Direct(id, _))) if old == id => Ok(()),
        (Expected::Missing, None) => Ok(()),
        _ => Err(Error::invalid(format!(
            "reference changed during filter-branch: {}",
            String::from_utf8_lossy(edit.name.as_bytes())
        ))),
    }
}

// A missing exact slot does not mean its namespace is available. In particular,
// a hooked branch update can commit before the backup transaction starts.
fn check_namespace<'a, H: HashKind>(
    refs: &dyn RefStore<H>,
    names: impl Iterator<Item = RefName<'a>>,
    removed: &BTreeSet<&[u8]>,
) -> Result<()> {
    let conflict =
        |key: &[u8]| Error::invalid(format!("filter-branch reference conflict: {}", String::from_utf8_lossy(key)));
    let planned: BTreeSet<_> = names.filter(|n| n.as_bytes().starts_with(b"refs/")).collect();
    let mut parents = BTreeSet::new();
    for name in &planned {
        let path = name.as_bytes();
        for slash in memchr::memchr_iter(b'/', path).skip(1) {
            let parent = path.get(..slash).ok_or_else(|| Error::invalid("invalid reference prefix"))?;
            if let Ok(key) = RefName::qualified(parent) {
                if planned.contains(&key) {
                    return Err(conflict(parent));
                }
                if !removed.contains(parent) {
                    parents.insert(key);
                }
            }
        }
    }
    let parents: Vec<_> = parents.into_iter().collect();
    for (key, present) in parents.iter().zip(refs.present(&parents)?) {
        if present {
            return Err(conflict(key.as_bytes()));
        }
    }
    // Keep independent namespaces separate so checking backups and tags never
    // forces the files backend to walk unrelated branch or remote directories.
    let names: Vec<_> = planned.into_iter().collect();
    let namespace = |name: &RefName<'a>| name.as_bytes().split(|&b| b == b'/').nth(1);
    for group in names.chunk_by(|a, b| namespace(a) == namespace(b)) {
        if let Some(child) = refs.first_descendant(group, removed)? {
            return Err(conflict(&child));
        }
    }
    Ok(())
}

fn rewrite<H: HashKind>(ctx: &mut Context<'_>, filter: Filter<'_>) -> Result<ExitStatus> {
    let refs = refs::store::<H>(ctx)?;
    let head_ref = RefName::new(b"HEAD")?;
    let original_head = refs.read(head_ref)?;
    let head = fori_refs::Resolved::follow(head_ref, original_head.clone(), |name| refs.read(name))?;
    // Pin the index before either clean check. A later read might adopt a peer's staged files.
    let base =
        ctx.repo.layout.worktree.as_ref().map(|_| Snapshot::<H>::read(&ctx.repo.layout.index_file)).transpose()?;
    if let Some(base) = &base
        && !clean(ctx, filter.all, base)?
    {
        return Ok(ExitStatus::Failure);
    }
    let mut targets = Vec::new();
    let mut tips = Vec::new();
    let mut negative = Vec::new();
    let objects = ctx.objects::<H>()?;
    if filter.all {
        let replacements = ranges::replacements(ctx)?;
        let mut buf = Vec::new();
        ranges::ref_pages(&*refs, b"refs/", |page| {
            for row in page.rows() {
                if row.symbolic.is_some() {
                    return Err(Error::refused("filter-branch --all symbolic target"));
                }
                if row.name.starts_with(b"refs/original/") {
                    continue;
                }
                if let Some(raw) = row.name.strip_prefix(b"refs/replace/") {
                    let original = Id::parse(raw)?;
                    if objects.header(&original)?.0 != ObjectKind::Tree
                        || objects.header(&row.id)?.0 != ObjectKind::Tree
                    {
                        return Err(Error::refused("filter-branch --all non-tree replacement"));
                    }
                    replacements.resolve(original)?;
                }
                let (id, kind) = fori_history::peel(&objects, row.id, fori_history::Peel::Tags, &mut buf)?;
                if kind != ObjectKind::Commit {
                    if row.name.starts_with(b"refs/heads/") {
                        return Err(Error::refused("filter-branch --all non-commit branch"));
                    }
                    eprintln!("WARNING: not rewriting '{}' (not a committish)", String::from_utf8_lossy(row.name));
                    continue;
                }
                tips.push(id);
            }
            Ok(())
        })?;
        if tips.is_empty() {
            return Err(Error::invalid("Found nothing to rewrite"));
        }
    }
    for &target in &filter.branches {
        let target = if let Some(pos) = target.windows(2).position(|v| v == b"..") {
            let (left, rest) = target.split_at(pos);
            let right = rest.strip_prefix(b"..").ok_or_else(|| Error::invalid("invalid range"))?;
            if right.starts_with(b".") || filter.subdir.is_some() && filter.state.is_none() {
                return Err(Error::refused("filter-branch revision range"));
            }
            negative.push(crate::revision::resolve::<H>(ctx, if left.is_empty() { b"HEAD" } else { left })?.id);
            if right.is_empty() { b"HEAD".as_slice() } else { right }
        } else {
            target
        };
        let name = match target {
            b"HEAD" => head.name.clone(),
            full if full.starts_with(b"refs/") => full.to_vec(),
            short => {
                if refs.resolve(RefName::qualified(&[b"refs/tags/".as_slice(), short].concat())?)?.id.is_some() {
                    return Err(Error::refused("filter-branch: ambiguous or tagged target"));
                }
                [b"refs/heads/".as_slice(), short].concat()
            }
        };
        if !name.starts_with(b"refs/heads/") {
            return Err(Error::refused("filter-branch: target outside refs/heads"));
        }
        let branch = RefName::qualified(&name)?;
        let resolved = refs.resolve(branch)?;
        if resolved.name != name {
            return Err(Error::refused("filter-branch: symbolic target"));
        }
        let old = resolved.id.ok_or_else(|| Error::invalid("filter-branch: missing target"))?;
        let backup = [b"refs/original/".as_slice(), &name].concat();
        if !targets.iter().any(|(key, _, _)| key == &name) {
            targets.push((name, backup, old));
            tips.push(old);
        }
    }
    let mut obsolete = Vec::new();
    if filter.force {
        ranges::ref_pages(&*refs, b"refs/original/", |page| {
            for row in page.rows() {
                if row.symbolic.is_some() {
                    return Err(Error::refused("filter-branch: symbolic backup"));
                }
                obsolete.push((row.name.to_vec(), row.id));
            }
            Ok(())
        })?;
    } else {
        let mut page = fori_refs::RefPage::default();
        refs.read_batch(fori_refs::Query::Prefix { prefix: b"refs/original/", after: None }, &mut page)?;
        if page.rows().next().is_some() || page.broken().next().is_some() {
            eprintln!(
                "Cannot create a new backup.\nA previous backup already exists in refs/original/\nForce overwriting the backup with -f"
            );
            return Ok(ExitStatus::Failure);
        }
    }
    ranges::ref_pages(&*refs, b"refs/replace/", |page| {
        if !filter.all && page.rows().next().is_some() {
            Err(Error::refused("filter-branch with refs/replace"))
        } else {
            Ok(())
        }
    })?;
    let mut history = ranges::history(ctx, &objects)?;
    let order = Options { order: Order::Topo, reverse: true, ..Default::default() };
    let ids = history.excluding(&tips, &negative, order)?.collect::<Result<Vec<_>>>()?;
    if tips.iter().any(|tip| !ids.contains(tip)) {
        return Err(Error::refused("filter-branch excluded tip"));
    }
    let may_checkout = !filter.scripts.is_empty() || filter.subdir.is_some() || filter.paths.is_some();
    if let Some(base) = &base
        && (filter.subdir.is_some() || filter.scripts.iter().any(|(k, _)| matches!(*k, "tree_filter" | "index_filter")))
    {
        let mut cursor = base.index.cursor();
        while let Some(entry) = cursor.advance()? {
            if entry.mode == 0o160000 {
                return Err(Error::refused("filter-branch checkout with submodules"));
            }
        }
    }
    if (!filter.scripts.is_empty() || filter.tags.is_some() || filter.state.is_some())
        && base.as_ref().is_some_and(|base| base.index.extension(b"REUC").is_some())
    {
        return Err(Error::refused("filter-branch with resolve-undo"));
    }
    let empty = hash_object::<H>(ObjectKind::Tree, b"")?;
    let mut mapped = state::Map::<H>::new();
    let mut previous = None;
    if let Some(name) = filter.state {
        let resolved = refs.resolve(name)?;
        if resolved.name != name.as_bytes()
            || targets.iter().any(|(key, _, _)| key == &resolved.name)
            || head.name == resolved.name
        {
            return Err(Error::invalid("state branch overlaps target"));
        }
        previous = resolved.id;
        if let Some(id) = previous {
            mapped = state::load(&objects, id)?;
        }
    }
    let original_tags = filter.tags.map(|_| tags::snapshot(&*refs)).transpose()?.unwrap_or_default();
    let mut pending = Vec::new();
    let mut raw = Vec::new();
    let mut progress = Vec::new();
    let start = Instant::now();
    let mut samples = Vec::new();
    let scratch = if filter.scripts.is_empty() {
        None
    } else {
        for id in &ids {
            objects.read(id, &mut raw)?;
            check_commit(&Commit::<H>::parse(&raw)?)?;
        }
        let dir = if let Some(path) = &filter.scratch {
            let mut listing = Vec::new();
            ranges::ref_pages(&*refs, b"refs/", |page| {
                for row in page.rows() {
                    write!(listing, "{} {}\t", row.id, objects.header(&row.id)?.0.name())
                        .map_err(crate::output_error)?;
                    listing.extend_from_slice(row.name);
                    listing.push(b'\n');
                }
                Ok(())
            })?;
            let mut dir = Claimed::create(path.parent().ok_or_else(|| Error::invalid("missing scratch parent"))?)?;
            crate::effects::bootstrap::write_new(&dir.path().join("backup-refs"), &listing)?;
            // Never remove a caller-owned directory, even under --force.
            dir.move_to(path)?;
            dir
        } else {
            Claimed::scratch(ctx.repo.layout.worktree.as_deref())?
        };
        crate::effects::bootstrap::directory(&dir.path().join("map"))?;
        for (from, pair) in &mapped {
            let bytes = pair.map_or_else(String::new, |(to, _)| format!("{to}\n"));
            crate::effects::bootstrap::write_new(&dir.path().join("map").join(from.to_string()), bytes.as_bytes())?;
        }
        Some(dir)
    };
    for &id in &ids {
        if mapped.contains_key(&id) {
            samples.push((id, start.elapsed().as_secs()));
            continue;
        }
        if objects.read(&id, &mut raw)? != ObjectKind::Commit {
            return Err(Error::corrupt("non-commit in history"));
        }
        let commit = Commit::<H>::parse(&raw)?;
        check_commit(&commit)?;
        let parents = commit.parents().collect::<Vec<_>>();
        let mut updated = Vec::new();
        for parent in &parents {
            let prior = match mapped.get(parent) {
                Some(value) => *value,
                None if !negative.is_empty() => {
                    Some((*parent, crate::revision::tree(&objects, *parent, &mut Vec::new())?))
                }
                None => return Err(Error::refused("filter-branch: incomplete history")),
            };
            if let Some(pair) = prior
                && !updated.contains(&pair)
            {
                updated.push(pair);
            }
        }
        if let Some(spec) = &filter.paths {
            let mut unchanged = None;
            for parent in parents.iter().copied().map(Some).chain(parents.is_empty().then_some(None)) {
                let prior = parent.map(|p| crate::revision::tree(&objects, p, &mut Vec::new())).transpose()?;
                let mut changed = false;
                fori_diff::tree_to_tree(&crate::stage::Store(&objects), prior, Some(commit.tree), |change| {
                    changed |= spec.matches(change.path, None)?;
                    Ok(())
                })?;
                if !changed {
                    unchanged =
                        Some(parent.and_then(|p| mapped.get(&p).copied().unwrap_or_else(|| prior.map(|t| (p, t)))));
                    break;
                }
            }
            if let Some(prior) = unchanged {
                mapped.insert(id, prior);
                continue;
            }
        }
        let mut tree = commit.tree;
        if let Some(path) = filter.subdir {
            let mut buf = Vec::new();
            for part in path.split(|&b| b == b'/') {
                if objects.read(&tree, &mut buf)? != ObjectKind::Tree {
                    return Err(Error::corrupt("expected directory tree"));
                }
                let child = fori_diff::TreeIter::<H>::new(&buf)
                    .find(|e| e.as_ref().is_ok_and(|e| e.name == part) || e.is_err())
                    .transpose()?;
                let Some(child) = child.filter(|e| e.item.mode == 0o040000) else {
                    tree = empty;
                    break;
                };
                tree = child.item.id;
            }
        }
        if filter.subdir.is_some() {
            if let Some(&same) = updated.iter().find(|pair| pair.1 == tree) {
                mapped.insert(id, Some(same));
                continue;
            }
            if updated.is_empty() && tree == empty {
                mapped.insert(id, None);
                continue;
            }
        }
        let prune = filter.prune;
        let result = if let Some(dir) = &scratch {
            let new = filter.apply(ctx, dir, id, &commit, &updated)?;
            if let Some(new) = new {
                if objects.read(&new, &mut raw)? != ObjectKind::Commit {
                    return Err(Error::invalid("expected filtered commit"));
                }
                Some((new, Commit::<H>::parse(&raw)?.tree))
            } else {
                None
            }
        } else if prune && updated.is_empty() && tree == empty {
            None
        } else if prune
            && let [pair] = updated.as_slice()
            && pair.1 == tree
        {
            Some(*pair)
        } else if tree == commit.tree
            && commit.signatures().next().is_none()
            && parents.iter().copied().eq(updated.iter().map(|pair| pair.0))
        {
            Some((id, tree))
        } else {
            let ident = |key: &[u8]| {
                commit.headers().find_map(|h| h.value(key)).ok_or_else(|| Error::corrupt("missing identity"))
            };
            let parents = updated.into_iter().map(|p| p.0).collect::<Vec<_>>();
            let bytes =
                fori_history::encode_commit(tree, &parents, ident(b"author")?, ident(b"committer")?, commit.message());
            let new = hash_object::<H>(ObjectKind::Commit, &bytes)?;
            pending.push(bytes);
            Some((new, tree))
        };
        mapped.insert(id, result);
        samples.push((id, start.elapsed().as_secs()));
    }
    // A non-identity map needs namespace-specific updates (including annotated tags).
    if filter.all && tips.iter().any(|tip| mapped.get(tip).and_then(|pair| *pair).map(|p| p.0) != Some(*tip)) {
        return Err(Error::refused("filter-branch --all would change a selected reference"));
    }
    let mut next = 0usize;
    let mut timing = String::new();
    for (i, &(id, elapsed)) in samples.iter().enumerate() {
        let n = i + 1;
        if n > next {
            let left = (samples.len() - n) as u64;
            let remain = left.saturating_mul(elapsed) / (n as u64);
            next = if elapsed == 0 { n } else { n.saturating_add(n / usize::try_from(elapsed).unwrap_or(usize::MAX)) };
            timing = format!("({n}/{}) ({elapsed} seconds passed, remaining {remain} predicted)", samples.len());
        }
        progress.extend_from_slice(format!("\rRewrite {id} {timing}    ").as_bytes());
    }
    progress.push(b'\n');
    let mut checkout = None;
    let mut edits = Vec::new();
    for (key, id) in &obsolete {
        edits.push(Edit {
            name: RefName::qualified(key)?,
            change: Change::Delete,
            expected: Expected::Direct(*id),
            follow: Follow::NoDeref,
            message: b"",
        });
    }
    let mut rewrites = Vec::new();
    for (name, backup, old) in &targets {
        let new = mapped.get(old).ok_or_else(|| Error::corrupt("missing rewrite"))?.map(|p| p.0);
        let label = String::from_utf8_lossy(name);
        if new == Some(*old) {
            eprintln!("WARNING: Ref '{label}' is unchanged");
            continue;
        }
        if new.is_none() && (*name == head.name || filter.subdir.is_some() || !filter.prune) {
            return Err(Error::invalid("no commits remain for target"));
        }
        if *name == head.name && may_checkout && base.is_some() {
            checkout = new;
        }
        let action = if new.is_some() { "rewritten" } else { "deleted" };
        writeln!(progress, "Ref '{label}' was {action}").map_err(output_error)?;
        let branch = Edit {
            name: RefName::qualified(name)?,
            change: new.map_or(Change::Delete, Change::Set),
            expected: Expected::Direct(*old),
            follow: Follow::NoDeref,
            message: if new.is_some() { b"filter-branch: rewrite" } else { b"filter-branch: delete" },
        };
        let backup = Edit {
            name: RefName::qualified(backup)?,
            change: Change::Set(*old),
            expected: Expected::Missing,
            follow: Follow::NoDeref,
            message: b"filter-branch: backup",
        };
        rewrites.push((branch, backup, *old));
    }
    let tags = if let Some(script) = filter.tags {
        tags::rewrite(ctx, &original_tags, &objects, script, &mapped, &mut progress)?
    } else {
        Default::default()
    };
    for (key, id) in &tags {
        let name = RefName::qualified(key)?;
        let expected = original_tags.get(key).copied().map_or(Expected::Missing, Expected::Direct);
        edits.push(Edit { name, change: Change::Set(*id), expected, follow: Follow::NoDeref, message: b"" });
    }
    if let Some(name) = filter.state {
        let id = state::save(ctx, &objects, previous, &mapped)?;
        edits.push(Edit {
            name,
            change: Change::Set(id),
            expected: previous.map_or(Expected::Missing, Expected::Direct),
            follow: Follow::NoDeref,
            message: b"",
        });
    }
    let changed = !edits.is_empty() || !rewrites.is_empty();
    // The final read-tree -u -m HEAD drops resolve-undo even when the
    // selected ref is unchanged. Never hold the index across ref hooks.
    let check_checkout = |expected| -> Result<()> {
        let live = refs::store::<H>(ctx)?;
        let raw = live.read(head_ref)?;
        if raw != original_head {
            return Err(Error::invalid("HEAD changed during filter-branch"));
        }
        let current = fori_refs::Resolved::follow(head_ref, raw, |name| live.read(name))?;
        if current.name != head.name || current.id != expected {
            return Err(Error::invalid("HEAD changed during filter-branch"));
        }
        if base.as_ref().is_some_and(|base| !base.unchanged(&ctx.repo.layout.index_file)) {
            return Err(Error::invalid("index changed during filter-branch"));
        }
        Ok(())
    };
    let undo = base.as_ref().is_some_and(|base| base.index.extension(b"REUC").is_some());
    if changed {
        if undo {
            return Err(Error::refused("filter-branch ref rewrite with resolve-undo (REUC)"));
        }
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        let hooked = hooks.find("reference-transaction").is_some()
            || hooks.configured("reference-transaction")?.next().is_some();
        let (dir, common) = ctx.repo.layout.ref_dirs();
        if hooked
            || dir != common
            || !filter.scripts.is_empty()
            || filter.tags.is_some()
            || !obsolete.is_empty()
            || edits.len() + rewrites.len() > 1
        {
            let live = refs::store::<H>(ctx)?;
            for edit in &edits {
                check_edit(&*live, edit)?;
            }
            let mut removed: BTreeSet<_> = obsolete.iter().map(|(key, _)| key.as_slice()).collect();
            for (branch, backup, _) in &rewrites {
                check_edit(&*live, branch)?;
                if !removed.contains(backup.name.as_bytes()) {
                    check_edit(&*live, backup)?;
                }
                if branch.change == Change::Delete {
                    removed.insert(branch.name.as_bytes());
                }
            }
            let creates = edits.iter().filter(|edit| edit.expected == Expected::Missing).map(|edit| edit.name);
            check_namespace(&*live, creates.chain(rewrites.iter().map(|(_, backup, _)| backup.name)), &removed)?;
        }
        let actor = ctx.repo.config.committer()?;
        refs::log_policy(ctx)?;
        for bytes in pending {
            objects.write(ObjectKind::Commit, &bytes)?;
        }
        check_checkout(head.id)?;
        let publish = |batch: &[Edit<'_, H>]| refs::publish_as(ctx, &*refs, batch, &actor);
        let (removals, remaining) = edits.split_at(obsolete.len());
        for edit in removals {
            publish(std::slice::from_ref(edit))?;
        }
        for (branch, backup, old) in rewrites {
            if !hooked {
                if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
                    // Files publish in edit order after preparing both CAS checks.
                    publish(&[backup, branch])?;
                    continue;
                }
                if dir == common {
                    // Keep Git's two update indices, but expose them in one manifest.
                    refs::rewrite_with_backup(ctx, branch, backup, &actor)?;
                    continue;
                }
            }
            // Hooks and linked stacks still require separate transactions.
            // Save the original before either can become visible, even on a kill.
            if refs.read(backup.name)?.is_some() {
                return Err(Error::invalid("filter-branch backup already exists"));
            }
            let recovery = Claimed::create(&ctx.repo.layout.common_dir)?;
            let path = recovery.path().join("filter-branch-original");
            let record = [old.hex().as_bytes(), b" ", branch.name.as_bytes(), b"\n"].concat();
            crate::effects::bootstrap::write_new(&path, &record)?;
            if let Err(err) = publish(&[branch]).and_then(|()| publish(&[backup])) {
                let current = refs.read(branch.name);
                let saved = refs.read(backup.name);
                let original = |target: &Result<Option<fori_refs::Target<H>>>| matches!(target, Ok(Some(fori_refs::Target::Direct(id, _))) if *id == old);
                if !original(&current) && !original(&saved) {
                    // A late table error can follow publication. Finish only a
                    // missing backup, never replay hooks or hide the first error.
                    let rewritten = match (branch.change, current) {
                        (Change::Set(want), Ok(Some(fori_refs::Target::Direct(id, _)))) => want == id,
                        (Change::Delete, Ok(None)) => true,
                        _ => false,
                    };
                    if rewritten
                        && !hooked
                        && matches!(err.reason(), fori_core::Reason::Io { .. })
                        && matches!(saved, Ok(None))
                    {
                        match publish(&[backup]) {
                            Ok(()) => return Err(err),
                            Err(retry) => eprintln!("Could not recover backup: {retry}"),
                        }
                    }
                    eprintln!(
                        "Original {}: {old} (saved in {})",
                        String::from_utf8_lossy(branch.name.as_bytes()),
                        path.display()
                    );
                    recovery.retain();
                }
                return Err(err);
            }
        }
        for edit in remaining {
            publish(std::slice::from_ref(edit))?;
        }
    }
    if let Some(id) = checkout {
        // A committed hook can change HEAD or stage files after the ref update.
        check_checkout(Some(id))?;
        let status = crate::read_tree::guarded_update(ctx, OsStr::new(&id.to_string()), &|| check_checkout(Some(id)))?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    } else if !changed {
        check_checkout(head.id)?;
        if let Some(base) = base {
            refresh(ctx, &objects, base, undo)?;
        }
    }
    ctx.out.write_all(&progress).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
