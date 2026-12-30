pub(crate) mod groups;
use crate::{Context, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Graph, History, Overrides, Peel};
use fori_odb::ObjectStore;
use fori_refs::{Next, Query, RefPage, RefStore};
use fori_repo::Config;
use std::{io::ErrorKind, path::Path};

pub(crate) fn ref_pages<H: HashKind>(
    store: &dyn RefStore<H>,
    prefix: &[u8],
    mut consume: impl FnMut(&mut RefPage<H>) -> Result<()>,
) -> Result<()> {
    let mut page = RefPage::default();
    let mut cursor = Vec::new();
    loop {
        let after = (!cursor.is_empty()).then_some(cursor.as_slice());
        let next = store.read_batch(Query::Prefix { prefix, after }, &mut page)?;
        if next == Next::More {
            let last = page.rows().next_back().ok_or_else(|| Error::corrupt("empty reference page"))?;
            if last.name <= cursor.as_slice() {
                return Err(Error::corrupt("unordered reference pages"));
            }
            cursor.clear();
            cursor.extend_from_slice(last.name);
        }
        consume(&mut page)?;
        if next == Next::Done {
            return Ok(());
        }
    }
}

pub(crate) fn optional(path: &Path) -> Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(data) => Ok(data),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(Error::io("read", path, e)),
    }
}

#[derive(Clone, Copy, Default)]
enum Access {
    #[default]
    Strict,
    Replay,
    Display,
}

impl Access {
    fn refs<H: HashKind>(self, ctx: &Context<'_>) -> Result<Box<dyn RefStore<H>>> {
        match self {
            Self::Strict | Self::Replay => revision::refs(&ctx.repo.layout),
            Self::Display => revision::display_refs(&ctx.repo.layout),
        }
    }
}

pub(crate) fn replacements<H: HashKind>(ctx: &Context<'_>) -> Result<Overrides<H>> {
    replacements_with(ctx, Access::Strict)
}

fn replacements_with<H: HashKind>(ctx: &Context<'_>, access: Access) -> Result<Overrides<H>> {
    if !use_replacements(ctx)? {
        return Ok(Overrides::default());
    }
    let [overrides] = read_replacements(ctx, access.refs::<H>(ctx)?.as_ref())?;
    Ok(overrides)
}

fn use_replacements(ctx: &Context<'_>) -> Result<bool> {
    Ok(ctx.repo.config.boolean("core.usereplacerefs", true)? && ctx.repo.local_env("GIT_NO_REPLACE_OBJECTS").is_none())
}

pub(crate) fn display_replacements<H: HashKind>(ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<Overrides<H>> {
    if !use_replacements(ctx)? {
        return Ok(Overrides::default());
    }
    let [overrides] = read_replacements(ctx, refs)?;
    Ok(overrides)
}

// The walk owns its overrides. A separate body reader must see the same ref snapshot.
pub(crate) fn walk_and_body_replacements<H: HashKind>(ctx: &Context<'_>) -> Result<[Overrides<H>; 2]> {
    if !use_replacements(ctx)? {
        return Ok(Default::default());
    }
    read_replacements(ctx, Access::Strict.refs::<H>(ctx)?.as_ref())
}

fn read_replacements<H: HashKind, const N: usize>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
) -> Result<[Overrides<H>; N]> {
    let mut overrides = std::array::from_fn(|_| Overrides::default());
    let base = ctx.repo.local_env("GIT_REPLACE_REF_BASE");
    let prefix = base.as_deref().map(std::os::unix::ffi::OsStrExt::as_bytes).unwrap_or(b"refs/replace/");
    ref_pages(refs, prefix, |page| {
        for row in page.rows() {
            if let Some(id) = row.name.strip_prefix(prefix).and_then(Id::from_hex) {
                for table in &mut overrides {
                    table.replace(id, row.id);
                }
            }
        }
        Ok(())
    })?;
    Ok(overrides)
}

pub(crate) fn read_grafts<H: HashKind>(ctx: &Context<'_>, overrides: &mut Overrides<H>) -> Result<()> {
    read_grafts_from(&ctx.repo.layout.common_dir, overrides, Some(&ctx.repo.config))
}

fn read_grafts_from<H: HashKind>(dir: &Path, overrides: &mut Overrides<H>, config: Option<&Config>) -> Result<()> {
    let path = dir.join("info/grafts");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    // Opening an empty graft file is enough to trigger Git's advice.
    advise_grafts(config)?;
    overrides.read_grafts(&bytes, |_| eprintln!("error: bad graft data"));
    Ok(())
}

pub(super) fn graft_advice(ctx: &Context<'_>) -> Result<()> {
    advise_grafts(Some(&ctx.repo.config))
}

fn advise_grafts(config: Option<&Config>) -> Result<()> {
    if config.map_or(Ok(true), |c| c.boolean("advice.graftfiledeprecated", true))?
        && std::env::var_os("GIT_ADVICE")
            .map(|s| fori_repo::config_boolean(Some(s.as_encoded_bytes())))
            .transpose()?
            .unwrap_or(true)
    {
        eprintln!(
            "hint: Support for <GIT_DIR>/info/grafts is deprecated\nhint: and will be removed in a future Git version.\nhint:\nhint: Please use \"git replace --convert-graft-file\"\nhint: to convert the grafts into replace refs.\nhint:\nhint: Turn this message off by running\nhint: \"git config set advice.graftFileDeprecated false\""
        );
    }
    Ok(())
}

pub(crate) fn history<'a, H: HashKind>(ctx: &Context<'_>, store: &'a ObjectStore<H>) -> Result<History<'a, H>> {
    history_with(ctx, store, replacements(ctx)?)
}

pub(crate) fn display_history<'a, H: HashKind>(ctx: &Context<'_>, store: &'a ObjectStore<H>) -> Result<History<'a, H>> {
    history_with(ctx, store, display_overrides(ctx)?)
}

pub(super) fn display_overrides<H: HashKind>(ctx: &Context<'_>) -> Result<Overrides<H>> {
    replacements_with(ctx, Access::Display)
}

pub(super) fn read_ancestry<H: HashKind>(ctx: &Context<'_>, overrides: &mut Overrides<H>) -> Result<()> {
    read_ancestry_from(&ctx.repo.layout.common_dir, overrides, Some(&ctx.repo.config))
}

// Commands that do not load Git's default advice configuration (ls-remote)
// still apply the same graft and shallow ancestry as ordinary history walks.
pub(super) fn read_ancestry_from<H: HashKind>(
    dir: &Path,
    overrides: &mut Overrides<H>,
    config: Option<&Config>,
) -> Result<()> {
    read_grafts_from(dir, overrides, config)?;
    let shallow = optional(&dir.join("shallow"))?;
    if !shallow.is_empty() {
        overrides.read_shallow(&shallow)?;
    }
    Ok(())
}

pub(super) fn commit_graph<H: HashKind>(ctx: &Context<'_>, overrides: &Overrides<H>) -> Result<Option<Graph<H>>> {
    if !overrides.allows_graph() || !ctx.repo.config.boolean("core.commitgraph", true)? {
        return Ok(None);
    }
    Ok(Graph::open_for_walk_with_warnings(&ctx.repo.layout.objects_dir, |message| eprintln!("{message}")))
}

pub(crate) fn history_with<'a, H: HashKind>(
    ctx: &Context<'_>,
    store: &'a ObjectStore<H>,
    mut overrides: Overrides<H>,
) -> Result<History<'a, H>> {
    read_ancestry(ctx, &mut overrides)?;
    let graph = commit_graph(ctx, &overrides)?;
    let mut history = History::with_graph(store, overrides, graph);
    if history.graph().is_some() {
        let config = &ctx.repo.config;
        let read = config.boolean("commitgraph.readchangedpaths", true)?;
        history.set_changed_paths(config.integer("commitgraph.changedpathsversion", if read { -1 } else { 0 })?);
    }
    Ok(history)
}

pub(super) fn peel<H: HashKind>(store: &ObjectStore<H>, id: Id<H>, buf: &mut Vec<u8>) -> Result<Option<Id<H>>> {
    let (id, kind) = fori_history::peel(store, id, Peel::Tags, buf)?;
    Ok((kind == ObjectKind::Commit).then_some(id))
}

// Other HEADs are scoped refs in the common repository. Their checkout
// directories need not be mounted for either the tip or the log to exist.
pub(crate) fn other_heads<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    mut visit: impl FnMut(&[u8], Id<H>) -> Result<()>,
) -> Result<()> {
    let layout = &ctx.repo.layout;
    let directory = layout.common_dir.join("worktrees");
    if layout.git_dir == layout.common_dir
        && !directory.try_exists().map_err(|e| Error::io("inspect", &directory, e))?
    {
        return Ok(());
    }
    for wt in crate::worktree::registrations(ctx)? {
        if wt.dir != layout.git_dir
            && let Some(id) = refs.resolve(fori_refs::RefName::new(&wt.head)?)?.id
        {
            visit(&wt.head, id)?;
        }
    }
    Ok(())
}

fn refs<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    prefix: &[u8],
    glob: Option<&[u8]>,
    access: Access,
    exclusions: &groups::Exclusions,
    mut labels: Option<&mut std::collections::HashMap<Id<H>, Vec<u8>>>,
) -> Result<Vec<Id<H>>> {
    let pattern = glob.map(|g| groups::pattern(prefix, g));
    let refs = access.refs::<H>(ctx)?;
    let mut tips = Vec::new();
    let mut buf = Vec::new();
    ref_pages(refs.as_ref(), prefix, |page| {
        for row in page.rows() {
            let name = if prefix == b"refs/" { row.name } else { row.name.strip_prefix(prefix).unwrap_or(row.name) };
            if pattern.as_ref().is_some_and(|p| !p.matches(row.name)) || exclusions.excludes(name) {
                continue;
            }
            let id = if let fori_refs::Peel::Peeled(id) = row.peel { id } else { row.id };
            if let Some(commit) = peel(store, id, &mut buf)? {
                if let Some(labels) = &mut labels {
                    labels.entry(commit).or_insert_with(|| row.name.strip_prefix(prefix).unwrap_or(row.name).to_vec());
                }
                tips.push(commit);
            } else if matches!(access, Access::Replay) {
                return Err(Error::invalid(format!("{}: expected a commit", String::from_utf8_lossy(row.name))));
            }
        }
        Ok(())
    })?;
    if prefix == b"refs/"
        && glob.is_none()
        && !exclusions.excludes(b"HEAD")
        && let Some(id) = refs.resolve(fori_refs::RefName::new(b"HEAD")?)?.id
    {
        tips.push(id);
    }
    if prefix == b"refs/" && glob.is_none() && matches!(access, Access::Display) {
        other_heads(ctx, &*refs, |name, id| {
            if !exclusions.excludes(name) {
                tips.push(id);
            }
            Ok(())
        })?;
    }
    Ok(tips)
}

pub(super) fn parent_range(arg: &[u8]) -> Result<Option<(&[u8], usize)>> {
    let Some(at) = arg.iter().rposition(|&b| b == b'^') else { return Ok(None) };
    let (name, suffix) = arg.split_at(at);
    let Some(digits) = suffix.strip_prefix(b"^-") else { return Ok(None) };
    let n = if digits.is_empty() { 1 } else { revision::number(digits)? };
    Ok(Some((name, n.checked_sub(1).ok_or_else(|| Error::invalid("invalid parent number"))?)))
}

pub(crate) fn commit<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, arg: &[u8]) -> Result<Id<H>> {
    let mut buf = Vec::new();
    if let Some(text) = arg.strip_prefix(b":/") {
        if text.iter().any(|b| b"!^$.*[\\".contains(b)) {
            return Err(Error::unsupported("revision message pattern"));
        }
        let tips = refs(ctx, store, b"refs/", None, Access::Strict, &groups::Exclusions::default(), None)?;
        let mut history = history(ctx, store)?;
        let mut walk = history.walk(&tips, Default::default())?;
        let mut page = fori_history::Page::default();
        let mut limit = 1;
        while walk.read_page(fori_history::Need::Bodies, limit, &mut page)? {
            for (id, body) in page.bodies() {
                if text.is_empty() || Commit::<H>::parse(body)?.message().windows(text.len()).any(|w| w == text) {
                    return Ok(id);
                }
            }
            limit = 32;
        }
        return Err(Error::invalid("no matching commit"));
    }
    let rev = revision::resolve_as(
        ctx,
        if arg.is_empty() { b"HEAD" } else { arg },
        revision::ambiguity::Hint::Committish,
        false,
    )?;
    peel(store, rev.id, &mut buf)?.ok_or_else(|| Error::invalid("expected commit"))
}

pub(crate) fn display_commit<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, arg: &[u8]) -> Result<Id<H>> {
    if arg.starts_with(b":/") {
        return commit(ctx, store, arg);
    }
    let rev = revision::display_commit(ctx, if arg.is_empty() { b"HEAD" } else { arg }, store)?;
    peel(store, rev.id, &mut Vec::new())?.ok_or_else(|| Error::invalid("expected commit"))
}

/// Reuse the walk's pinned reader and interned parents for first-parent
/// offsets. Resolving the suffix in a separate session would read the
/// pack indexes twice, then expand the same commits again in merge-base.
pub(crate) fn walk_tip<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    arg: &[u8],
) -> Result<Id<H>> {
    walk_with(ctx, store, history, arg, Access::Strict)
}

pub(crate) fn display_tip<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    arg: &[u8],
) -> Result<Id<H>> {
    walk_with(ctx, store, history, arg, Access::Display)
}

fn walk_with<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    arg: &[u8],
    access: Access,
) -> Result<Id<H>> {
    // Like log, keep the ordinary HEAD header and first body on one pack window.
    if matches!(access, Access::Display)
        && arg == b"HEAD"
        && let Some(id) = revision::initial_head(ctx, &*revision::display_refs::<H>(&ctx.repo.layout)?)?.id
    {
        if history.tip_kind(id)? == ObjectKind::Commit {
            return Ok(id);
        }
        return peel(store, id, &mut Vec::new())?.ok_or_else(|| Error::invalid("expected commit"));
    }
    let resolve = |name: &[u8]| match access {
        Access::Strict | Access::Replay => commit(ctx, store, name),
        Access::Display => display_commit(ctx, store, name),
    };
    if let Some(at) = arg.iter().position(|&c| c == b'~') {
        let (base, rest) = arg.split_at(at);
        if !base.contains(&b':')
            && let Some(digits) = rest.strip_prefix(b"~")
            && digits.iter().all(u8::is_ascii_digit)
        {
            let n = if digits.is_empty() { 1 } else { revision::number(digits)? };
            let id = resolve(base)?;
            let mut pos = history.position(id)?;
            for _ in 0..n {
                pos = *history.get(pos)?.parents.first().ok_or_else(|| Error::invalid("missing revision parent"))?;
            }
            return history.id(pos);
        }
    }
    resolve(arg)
}

#[derive(Default)]
pub(crate) struct Range<H: HashKind> {
    access: Access,
    pub tips: Vec<Id<H>>,
    pub negative: Vec<Id<H>>,
    pub left: Vec<Id<H>>,
    pub labels: Option<std::collections::HashMap<Id<H>, Vec<u8>>>,
    inverted: bool,
    pub(crate) exclusions: groups::Exclusions,
}

impl<H: HashKind> Range<H> {
    // Unlike a listing, replay must reject the entire group before applying its first commit.
    pub(crate) fn replay() -> Self {
        Self { access: Access::Replay, ..Default::default() }
    }

    pub(crate) fn display() -> Self {
        Self { access: Access::Display, ..Default::default() }
    }

    pub(crate) fn references(&self, ctx: &Context<'_>) -> Result<Box<dyn RefStore<H>>> {
        self.access.refs(ctx)
    }

    pub(super) fn side(&mut self, negative: bool) -> &mut Vec<Id<H>> {
        if self.inverted ^ negative { &mut self.negative } else { &mut self.tips }
    }

    /// An ID-only rev-list can use a cached commit even after its object
    /// disappeared. Never take this path for connectivity or object walks,
    /// or for users of `add` which may act on the resolved IDs.
    pub(crate) fn add_display_tip(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        arg: &[u8],
    ) -> Result<()> {
        let Err(err) = self.add(ctx, store, history, arg) else { return Ok(()) };
        let fori_core::Reason::Missing(oid) = err.reason() else { return Err(err) };
        if arg.starts_with(b"-")
            || arg.windows(2).any(|w| w == b"..")
            || arg.iter().any(|b| matches!(b, b'^' | b'~' | b':'))
        {
            return Err(err);
        }
        let Some(id) = Id::<H>::from_hex(oid.as_bytes()) else { return Err(err) };
        if !history.graph().is_some_and(Graph::verify_checksums)
            || !revision::resolve::<H>(ctx, arg).is_ok_and(|rev| rev.id == id)
        {
            return Err(err);
        }
        let pos = history.position(id)?;
        if history.get(pos).is_err() {
            return Err(err);
        }
        if let Some(value) = ctx.repo.local_env("GIT_COMMIT_GRAPH_PARANOIA")
            && fori_repo::config_boolean(Some(value.as_encoded_bytes()))?
        {
            return Err(Error::invalid(format!("bad object {}", String::from_utf8_lossy(arg))));
        }
        self.side(false).push(id);
        Ok(())
    }

    pub(crate) fn add(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        arg: &[u8],
    ) -> Result<()> {
        let mut parts = arg.splitn(2, |&b| b == b'=');
        let key = parts.next().unwrap_or_default();
        let glob = parts.next();
        let prefix: &[u8] = match key {
            b"--not" if glob.is_none() => {
                self.inverted = !self.inverted;
                return Ok(());
            }
            b"--alternate-refs" if glob.is_none() => {
                let mut ids = Vec::new();
                crate::rev_list::alternate_refs(ctx, store, &mut ids)?;
                let mut buf = Vec::new();
                for id in ids {
                    if let Some(commit) = peel(store, id, &mut buf)? {
                        self.side(false).push(commit);
                    }
                }
                return Ok(());
            }
            b"--reflog" if glob.is_none() => {
                if ctx.repo.layout.common_dir.join("worktrees").is_dir() {
                    return Err(Error::unsupported("reflog tips across linked worktrees"));
                }
                let refs = revision::refs::<H>(&ctx.repo.layout)?;
                let mut seen = std::collections::HashSet::new();
                let mut bytes = Vec::new();
                for name in refs.reflog_names()? {
                    let log = refs.reflog(fori_refs::RefName::new(&name)?)?;
                    for entry in log.checked_entries() {
                        let entry = entry?;
                        for id in [entry.old, entry.new] {
                            if id.is_null() || !seen.insert(id) || !store.contains(&id)? {
                                continue;
                            }
                            if let Some(commit) = peel(store, id, &mut bytes)? {
                                self.side(false).push(commit);
                            }
                        }
                    }
                }
                return Ok(());
            }
            b"--exclude" | b"--exclude-hidden" if glob.is_some() => return self.exclusions.push(ctx, arg),
            b"--glob" if glob.is_some() => b"refs/",
            b"--all" if glob.is_none() => b"refs/",
            b"--branches" => b"refs/heads/",
            b"--tags" => b"refs/tags/",
            b"--remotes" => b"refs/remotes/",
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("revision option")),
            _ => b"",
        };
        if !prefix.is_empty() {
            let tips = refs(ctx, store, prefix, glob, self.access, &self.exclusions, self.labels.as_mut())?;
            self.exclusions = groups::Exclusions::default();
            self.side(false).extend(tips);
        } else if let Some(i) = arg.windows(2).position(|w| w == b"..") {
            let (first, rest) = arg.split_at(i);
            let left = walk_tip(ctx, store, history, first)?;
            if let Some(last) = rest.strip_prefix(b"...") {
                let right = walk_tip(ctx, store, history, last)?;
                self.side(true).extend(history.merge_bases(left, &[right])?);
                self.side(false).extend([left, right]);
                self.left.push(left);
            } else {
                self.side(true).push(left);
                self.side(false).push(commit(
                    ctx,
                    store,
                    rest.strip_prefix(b"..").ok_or_else(|| Error::invalid("range"))?,
                )?);
            }
        } else if let Some(name) = arg.strip_prefix(b"^") {
            self.side(true).push(commit(ctx, store, name)?);
        } else if let Some((name, index)) = parent_range(arg)? {
            let tip = commit(ctx, store, name)?;
            let pos = history.position(tip)?;
            let parent =
                *history.get(pos)?.parents.get(index).ok_or_else(|| Error::invalid("invalid parent number"))?;
            self.side(false).push(tip);
            self.side(true).push(history.id(parent)?);
        } else if let Some(name) = arg.strip_suffix(b"^!").or_else(|| arg.strip_suffix(b"^@")) {
            let tip = commit(ctx, store, name)?;
            let exclude = arg.ends_with(b"!");
            if exclude {
                self.side(false).push(tip);
            }
            let pos = history.position(tip)?;
            for i in 0..history.get(pos)?.parents.len() {
                if let Some(&parent) = history.get(pos)?.parents.get(i) {
                    self.side(exclude).push(history.id(parent)?);
                }
            }
        } else {
            let id = walk_with(ctx, store, history, arg, self.access)?;
            self.side(false).push(id);
        }
        Ok(())
    }
}
