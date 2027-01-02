pub(crate) mod groups;
use crate::{Context, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Graph, History, Overrides, Peel};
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
    Quiet,
    Display,
}

impl Access {
    fn refs<H: HashKind>(self, ctx: &Context<'_>) -> Result<Box<dyn RefStore<H>>> {
        match self {
            Self::Strict | Self::Replay | Self::Quiet => revision::refs(&ctx.repo.layout),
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
    read_shallow_from(&dir.join("shallow"), overrides)
}

pub(super) fn read_shallow_from<H: HashKind>(path: &Path, overrides: &mut Overrides<H>) -> Result<()> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::io("read", path, e)),
    };
    shallow_boundaries(file, path, overrides)
}

fn shallow_boundaries<H: HashKind>(
    mut file: impl std::io::Read,
    path: &Path,
    overrides: &mut Overrides<H>,
) -> Result<()> {
    // Leave room for EOF after a single SHA-256 line. No size stat or heap
    // buffer on this path; a short read alone does not imply EOF.
    let mut buf = [0; 66];
    let mut used = 0;
    while let Some(rest) = buf.get_mut(used..).filter(|s| !s.is_empty()) {
        match file.read(rest) {
            Ok(0) if used == 0 => return Ok(()),
            Ok(0) => return overrides.read_shallow(buf.get(..used).unwrap_or_default()),
            Ok(n) => used += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::io("read", path, e)),
        }
    }
    let mut bytes = buf.to_vec();
    file.read_to_end(&mut bytes).map_err(|e| Error::io("read", path, e))?;
    overrides.read_shallow(&bytes)
}

#[test]
fn shallow_reads_wait_for_eof_before_installing_boundaries() -> Result<()> {
    use fori_core::{Sha1, Sha256};
    use std::io::Read;
    fn check<H: HashKind>() -> Result<()> {
        let path = Path::new("shallow");
        let mut overrides = Overrides::<H>::default();
        shallow_boundaries(&b""[..], path, &mut overrides)?;
        assert!(overrides.allows_graph());
        let a = Id::<H>::parse(&vec![b'a'; 2 * H::LEN])?;
        let b = Id::<H>::parse(&vec![b'b'; 2 * H::LEN])?;
        let line = format!("{a}\n");
        let pair = format!("{a}\n{b}\n");
        for data in [line.as_bytes(), pair.as_bytes()] {
            for cut in 0..=data.len() {
                let (first, rest) = data.split_at(cut);
                let mut overrides = Overrides::default();
                shallow_boundaries(first.chain(rest), path, &mut overrides)?;
                assert_eq!(overrides.parents(a), Some([].as_slice()));
                assert_eq!(overrides.parents(b).is_some(), data.len() == pair.len());
            }
        }
        assert!(shallow_boundaries(line.as_bytes().chain(&b"bad\n"[..]), path, &mut overrides).is_err());
        Ok(())
    }
    check::<Sha1>()?;
    check::<Sha256>()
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
    history_with_overrides(ctx, store, overrides)
}

pub(super) fn history_with_overrides<'a, H: HashKind>(
    ctx: &Context<'_>,
    store: &'a ObjectStore<H>,
    overrides: Overrides<H>,
) -> Result<History<'a, H>> {
    let graph = commit_graph(ctx, &overrides)?;
    let mut history = History::with_graph(store, overrides, graph);
    if history.graph().is_some() {
        history.set_changed_paths(changed_paths_version(ctx)?);
    }
    Ok(history)
}

pub(super) fn changed_paths_version(ctx: &Context<'_>) -> Result<i64> {
    let config = &ctx.repo.config;
    let read = config.boolean("commitgraph.readchangedpaths", true)?;
    config.integer("commitgraph.changedpathsversion", if read { -1 } else { 0 })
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
            && let Some(id) = wt.resolve_head(refs)?.and_then(|head| head.id)
        {
            visit(&wt.head, id)?;
        }
    }
    Ok(())
}

impl<H: HashKind> Range<H> {
    // Walk the selected rows once. Object listings need the named ID, not just
    // the commit or cached peel used by ordinary range consumers.
    pub(super) fn group(
        &mut self,
        ctx: &Context<'_>,
        arg: &[u8],
        mut visit: impl FnMut(&mut Self, Id<H>, Option<(&[u8], &[u8], Id<H>)>) -> Result<()>,
    ) -> Result<bool> {
        let Some(group) = groups::Group::parse(arg) else { return Ok(false) };
        let exclusions = std::mem::take(&mut self.exclusions);
        let refs = self.access.refs::<H>(ctx)?;
        group.visit(ctx, &*refs, exclusions, matches!(self.access, Access::Display), |name, id, row| {
            let info = row.map(|row| {
                let peeled = if let fori_refs::Peel::Peeled(peeled) = row.peel { peeled } else { id };
                (name, group.prefix, peeled)
            });
            visit(self, id, info)
        })?;
        Ok(true)
    }
}

pub(super) fn dots(arg: &[u8]) -> Option<(&[u8], &[u8], bool)> {
    let (left, tail) = arg.split_at(memchr::memmem::find(arg, b"..")?);
    let right = tail.strip_prefix(b"..")?;
    Some((left, right.strip_prefix(b".").unwrap_or(right), right.starts_with(b".")))
}

pub(super) fn parent_range(arg: &[u8]) -> Result<Option<(&[u8], usize)>> {
    let Some(at) = arg.iter().rposition(|&b| b == b'^') else { return Ok(None) };
    let (name, suffix) = arg.split_at(at);
    let Some(digits) = suffix.strip_prefix(b"^-") else { return Ok(None) };
    if revision::message_search(arg) && !digits.iter().all(u8::is_ascii_digit) {
        return Ok(None);
    }
    let n = if digits.is_empty() { 1 } else { revision::number(digits)? };
    Ok(Some((name, n.checked_sub(1).ok_or_else(|| Error::invalid("invalid parent number"))?)))
}

pub(crate) fn commit<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, arg: &[u8]) -> Result<Id<H>> {
    pending(ctx, store, arg, Access::Strict)?.require_commit()
}

// A pending tree or blob is valid in a listing but has no commit to walk.
// Keep the named ID for diagnostics, even if the kind came from peeling a tag.
pub(super) struct Tip<H: HashKind> {
    pub named: Id<H>,
    pub target: Id<H>,
    kind: ObjectKind,
}

type Endpoints<'a, H> = [(&'a [u8], Tip<H>, bool); 2];

impl<H: HashKind> Tip<H> {
    fn commit(id: Id<H>) -> Self {
        Self { named: id, target: id, kind: ObjectKind::Commit }
    }

    fn peel(store: &ObjectStore<H>, named: Id<H>) -> Result<Self> {
        let (target, kind) = fori_history::peel(store, named, Peel::Tags, &mut Vec::new())?;
        Ok(Self { named, target, kind })
    }

    fn commit_id(&self) -> Option<Id<H>> {
        (self.kind == ObjectKind::Commit).then_some(self.target)
    }

    fn require_commit(&self) -> Result<Id<H>> {
        self.commit_id().ok_or_else(|| Error::invalid("expected commit"))
    }
}

fn pending<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, arg: &[u8], access: Access) -> Result<Tip<H>> {
    if let Some(pattern) = arg.strip_prefix(b":/") {
        return revision::search(ctx, store, None, pattern).map(Tip::commit);
    }
    let name = if arg.is_empty() { b"HEAD" } else { arg };
    let rev = if matches!(access, Access::Display) {
        revision::display_commit(ctx, name, store)?
    } else {
        revision::resolve_as(ctx, name, revision::ambiguity::Hint::Committish, false)?
    };
    let tip = Tip::peel(store, rev.id)?;
    if matches!(access, Access::Strict | Access::Replay) {
        tip.require_commit()?;
    }
    Ok(tip)
}

pub(crate) fn display_commit<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, arg: &[u8]) -> Result<Id<H>> {
    pending(ctx, store, arg, Access::Display)?.require_commit()
}

pub(crate) fn display_tip<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    arg: &[u8],
) -> Result<Id<H>> {
    walk_with(ctx, store, history, arg, Access::Display)?.require_commit()
}

// Reuse the walk's pinned reader and interned parents for first-parent offsets.
fn walk_with<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    arg: &[u8],
    access: Access,
) -> Result<Tip<H>> {
    // Like log, keep the ordinary HEAD header and first body on one pack window.
    if matches!(access, Access::Display)
        && arg == b"HEAD"
        && let Some(id) = revision::initial_head(ctx, &*revision::display_refs::<H>(&ctx.repo.layout)?)?.id
    {
        if history.tip_kind(id)? == ObjectKind::Commit {
            return Ok(Tip::commit(id));
        }
        return Tip::peel(store, id);
    }
    if let Some(at) = arg.iter().position(|&c| c == b'~') {
        let (base, rest) = arg.split_at(at);
        if !base.contains(&b':')
            && let Some(digits) = rest.strip_prefix(b"~")
            && digits.iter().all(u8::is_ascii_digit)
        {
            let n = if digits.is_empty() { 1 } else { revision::number(digits)? };
            let id = pending(ctx, store, base, access)?.require_commit()?;
            let mut pos = history.position(id)?;
            for _ in 0..n {
                pos = *history.get(pos)?.parents.first().ok_or_else(|| Error::invalid("missing revision parent"))?;
            }
            return history.id(pos).map(Tip::commit);
        }
    }
    pending(ctx, store, arg, access)
}

#[derive(Default)]
pub(crate) struct Range<H: HashKind> {
    access: Access,
    pub tips: Vec<Id<H>>,
    pub negative: Vec<Id<H>>,
    pub left: Vec<Id<H>>,
    pub(super) pending: Vec<Id<H>>,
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

    // Quiet listings still need strict object and ref readers.
    pub(super) fn quiet() -> Self {
        Self { access: Access::Quiet, ..Default::default() }
    }

    pub(super) fn inverted(&self) -> bool {
        self.inverted
    }

    pub(super) fn side(&mut self, negative: bool) -> &mut Vec<Id<H>> {
        if self.inverted ^ negative { &mut self.negative } else { &mut self.tips }
    }

    fn label(&mut self, id: Id<H>, name: &[u8]) {
        if let Some(labels) = &mut self.labels {
            labels.entry(id).or_insert_with(|| name.to_vec());
        }
    }

    fn named(&mut self, negative: bool, id: Id<H>, name: &[u8]) {
        self.label(id, if name.is_empty() { b"HEAD" } else { name });
        self.pending.push(id);
        self.side(negative).push(id);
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
        self.pending.push(id);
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
        self.add_with_endpoints(ctx, store, history, arg).map(|_| ())
    }

    // Object walks need the actual endpoints, not another guess at whether
    // the dots inside a message or path were a range.
    pub(super) fn add_with_endpoints<'a>(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        arg: &'a [u8],
    ) -> Result<Option<Endpoints<'a, H>>> {
        let mut parts = arg.splitn(2, |&b| b == b'=');
        let key = parts.next().unwrap_or_default();
        let glob = parts.next();
        match key {
            b"--not" if glob.is_none() => {
                self.inverted = !self.inverted;
                return Ok(None);
            }
            b"--alternate-refs" if glob.is_none() => {
                let mut ids = Vec::new();
                crate::rev_list::alternate_refs(ctx, store, &mut ids)?;
                let mut buf = Vec::new();
                for id in ids {
                    if let Some(commit) = peel(store, id, &mut buf)? {
                        self.named(false, commit, b".alternate");
                    }
                }
                return Ok(None);
            }
            b"--reflog" if glob.is_none() => {
                let layout = &ctx.repo.layout;
                let display = matches!(self.access, Access::Display);
                if !display && layout.common_dir.join("worktrees").is_dir() {
                    return Err(Error::unsupported("reflog tips across linked worktrees"));
                }
                let refs = revision::refs::<H>(layout)?;
                let mut seen = std::collections::HashSet::new();
                let mut bytes = Vec::new();
                let mut add = |log: fori_refs::Reflog<H>| -> Result<()> {
                    for entry in log.checked_entries() {
                        let entry = entry?;
                        for id in [entry.old, entry.new] {
                            if id.is_null() || !seen.insert(id) || !store.contains(&id)? {
                                continue;
                            }
                            if let Some(commit) = peel(store, id, &mut bytes)? {
                                self.label(commit, b"");
                                self.pending.push(commit);
                                self.side(false).push(commit);
                            }
                        }
                    }
                    Ok(())
                };
                for name in refs.reflog_names()? {
                    add(refs.reflog(fori_refs::RefName::new(&name)?)?)?;
                }
                if display {
                    for wt in crate::worktree::registrations(ctx)? {
                        if wt.dir == layout.git_dir {
                            continue;
                        }
                        let refs = crate::fsck::worktree_refs::<H>(layout, &wt.dir);
                        let Some(names) = wt.observe_refs(|| refs.reflog_names())? else { continue };
                        for name in names {
                            let key = fori_refs::RefName::new(&name)?;
                            if key.split_scope().0 != fori_refs::Scope::Shared {
                                let Some(log) = wt.observe_refs(|| refs.reflog(key))? else { break };
                                add(log)?;
                            }
                        }
                    }
                }
                return Ok(None);
            }
            b"--exclude" | b"--exclude-hidden" if glob.is_some() => {
                self.exclusions.push(ctx, arg)?;
                return Ok(None);
            }
            _ => (),
        }
        if arg.starts_with(b"-") {
            let mut tips = Vec::new();
            let mut buf = Vec::new();
            let mut last = None;
            if !self.group(ctx, arg, |range, named, row| {
                let Some((name, prefix, id)) = row else {
                    range.label(named, b"HEAD");
                    tips.push(named);
                    return Ok(());
                };
                let commit = match last {
                    Some((previous, commit)) if previous == id => commit,
                    _ => {
                        let commit = peel(store, id, &mut buf)?;
                        if matches!(range.access, Access::Display) {
                            last = Some((id, commit));
                        }
                        commit
                    }
                };
                if let Some(commit) = commit {
                    range.label(commit, groups::ref_name(name, prefix));
                    tips.push(commit);
                } else if matches!(range.access, Access::Replay) {
                    return Err(Error::invalid(format!("{}: expected a commit", String::from_utf8_lossy(name))));
                }
                Ok(())
            })? {
                return Err(Error::unsupported("revision option"));
            }
            self.pending.extend_from_slice(&tips);
            self.side(false).extend(tips);
        } else if let Some((first, last, symmetric)) = dots(arg) {
            let pair = walk_with(ctx, store, history, first, self.access).and_then(|left| {
                let right = if symmetric {
                    walk_with(ctx, store, history, last, self.access)?
                } else {
                    pending(ctx, store, last, self.access)?
                };
                Ok((left, right))
            });
            let (left, right) = match pair {
                Ok(pair) => pair,
                Err(error)
                    if revision::is_missing(&error)
                        && (revision::message_search(arg)
                            || matches!(self.access, Access::Display | Access::Quiet) && object_path(first)) =>
                {
                    // Two dots can also be wildcards or part of a tree path.
                    self.add_one(ctx, store, history, arg)?;
                    return Ok(None);
                }
                Err(error) => return Err(error),
            };
            if symmetric {
                let (Some(a), Some(b)) = (left.commit_id(), right.commit_id()) else {
                    for end in [left, right] {
                        if end.kind != ObjectKind::Commit {
                            eprintln!("error: object {} is a {}, not a commit", end.named, end.kind.name());
                        }
                    }
                    return Err(Error::invalid(format!(
                        "Invalid symmetric difference expression {}",
                        String::from_utf8_lossy(arg)
                    )));
                };
                for base in history.merge_bases(a, &[b])? {
                    if let Some(labels) = &mut self.labels {
                        labels.entry(base).or_insert_with(|| base.to_string().into_bytes());
                    }
                    self.pending.push(base);
                    self.side(true).push(base);
                }
                self.left.push(a);
            }
            if let Some(id) = left.commit_id() {
                self.named(!symmetric, id, first);
            }
            if let Some(id) = right.commit_id() {
                self.named(false, id, last);
            }
            return Ok(Some([(first, left, self.inverted == symmetric), (last, right, self.inverted)]));
        } else if let Some(name) = arg.strip_prefix(b"^") {
            let tip = pending(ctx, store, name, self.access)?;
            if let Some(id) = tip.commit_id() {
                self.named(true, id, name);
            }
        } else if matches!(self.access, Access::Display | Access::Quiet) && object_path(arg) {
            self.add_one(ctx, store, history, arg)?;
        } else if let Some((name, index)) = parent_range(arg)? {
            let tip = commit(ctx, store, name)?;
            let pos = history.position(tip)?;
            let parent =
                *history.get(pos)?.parents.get(index).ok_or_else(|| Error::invalid("invalid parent number"))?;
            self.named(true, history.id(parent)?, name);
            self.named(false, tip, name);
        } else if let Some(name) = arg.strip_suffix(b"^!").or_else(|| arg.strip_suffix(b"^@")) {
            let tip = commit(ctx, store, name)?;
            let exclude = arg.ends_with(b"!");
            let pos = history.position(tip)?;
            for i in 0..history.get(pos)?.parents.len() {
                if let Some(&parent) = history.get(pos)?.parents.get(i) {
                    self.named(exclude, history.id(parent)?, name);
                }
            }
            if exclude {
                self.named(false, tip, name);
            }
        } else {
            self.add_one(ctx, store, history, arg)?;
        }
        Ok(None)
    }

    fn add_one(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        name: &[u8],
    ) -> Result<()> {
        let tip = walk_with(ctx, store, history, name, self.access)?;
        if let Some(id) = tip.commit_id() {
            self.named(false, id, name);
        }
        Ok(())
    }
}

pub(super) fn object_path(arg: &[u8]) -> bool {
    !arg.starts_with(b":/") && revision::split_path(arg).1.is_some()
}
