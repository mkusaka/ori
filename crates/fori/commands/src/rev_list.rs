mod bisection;
mod connectivity;
pub(crate) use connectivity::FetchCheck;
mod incremental;
pub(crate) mod input;
mod objects;
use crate::{
    Context, ExitStatus,
    cat_file::Filter,
    output_error, ranges,
    revision::{self, number},
};
use fori_core::{Error, Format, HashKind, RepoPath, Result, Sha1, Sha256};
use fori_history::{Options, Order};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
pub(crate) struct Listing<'a> {
    pub(crate) walk: Options,
    pub(crate) no_walk: Option<bool>,
    pub(crate) revs: Vec<&'a [u8]>,
    pub(crate) count: bool,
    pub(crate) sides: bool,
    pub(crate) objects: bool,
    selection: Option<Filter>,
    missing: objects::Missing,
    missing_only: bool,
    no_names: bool,
    quiet: bool,
    header: Option<crate::log::Encoding>,
    parents: bool,
    abbrev_commit: bool,
    abbrev: Option<usize>,
    children: bool,
    patterns: Option<std::sync::Arc<fori_repo::Pathspec>>,
}

// Revision limits are signed int options. Any negative ceiling is
// unlimited; negative skip and minimum-parent counts have no effect.
fn limit(value: &[u8]) -> Result<Option<usize>> {
    let n = std::str::from_utf8(value)
        .ok()
        .and_then(|s| s.parse::<i32>().ok())
        .ok_or_else(|| Error::invalid(format!("'{}': not an integer", String::from_utf8_lossy(value))))?;
    Ok(usize::try_from(n).ok())
}

pub(crate) fn time(value: &[u8]) -> Result<u64> {
    let invalid = || Error::unsupported("revision date format");
    let text = std::str::from_utf8(value).map_err(|_| invalid())?;
    if let Some(seconds) = text.strip_prefix('@') {
        return seconds.parse().map_err(|_| invalid());
    }
    if let Ok(seconds) = text.parse::<u64>() {
        return (seconds >= 100_000_000).then_some(seconds).ok_or_else(invalid);
    }
    if let Ok(stamp) = text.parse::<jiff::Timestamp>() {
        return stamp.as_second().try_into().map_err(|_| invalid());
    }
    let now = jiff::Timestamp::now();
    if text == "now" {
        return now.as_second().try_into().map_err(|_| invalid());
    }
    let mut words = text.split(['.', ' ']);
    if let (Some(amount), Some(unit), Some("ago"), None) = (words.next(), words.next(), words.next(), words.next()) {
        let seconds = fori_repo::unit_seconds(unit.trim_end_matches('s').as_bytes()).ok_or_else(invalid)?;
        let age = amount.parse::<u64>().ok().and_then(|n| n.checked_mul(seconds)).ok_or_else(invalid)?;
        return u64::try_from(now.as_second()).ok().and_then(|n| n.checked_sub(age)).ok_or_else(invalid);
    }
    let zone = jiff::tz::TimeZone::try_system().map_err(|_| invalid())?;
    let local = if let Ok(day) = text.parse::<jiff::civil::Date>()
        && text.len() == 10
    {
        day.to_datetime(now.to_zoned_datetime(zone.clone()).time())
    } else {
        text.parse::<jiff::civil::DateTime>().map_err(|_| invalid())?
    };
    let stamp = local.to_zoned_datetime(zone).map_err(|_| invalid())?.timestamp();
    stamp.as_second().try_into().map_err(|_| invalid())
}

impl<'a> Listing<'a> {
    pub(crate) fn parse(ctx: &Context<'_>, args: &'a [OsString]) -> Result<Self> {
        Self::parse_log(ctx, args, false)
    }

    pub(crate) fn parse_log(ctx: &Context<'_>, args: &'a [OsString], attributes: bool) -> Result<Self> {
        let prefix = &ctx.repo.layout.prefix;
        let explicit = args.iter().any(|a| a == "--");
        let mut first_path = None;
        let mut list = Self::default();
        let opts = &mut list.walk;
        let mut args = args.iter().map(|s| s.as_bytes());
        while let Some(arg) = args.next() {
            match arg {
                b"--" => break,
                b"--count" => list.count = true,
                b"--objects" => list.objects = true,
                b"--no-object-names" => list.no_names = true,
                b"--object-names" => list.no_names = false,
                b"--left-right" => list.sides = true,
                b"--reverse" => opts.reverse = true,
                b"--no-walk" | b"--no-walk=sorted" => list.no_walk = Some(true),
                b"--no-walk=unsorted" => list.no_walk = Some(false),
                b"--do-walk" => list.no_walk = None,
                b"--topo-order" => opts.order = Order::Topo,
                b"--date-order" => opts.order = Order::Date,
                b"--author-date-order" => opts.order = Order::AuthorDate,
                b"--first-parent" => opts.first_parent = true,
                b"--full-history" => opts.full_history = true,
                b"--simplify-merges" => opts.simplify_merges = true,
                b"--ancestry-path" => opts.ancestry_path = true,
                b"--merges" => opts.parents.min = 2,
                b"--no-merges" => opts.parents.max = Some(1),
                b"--no-min-parents" => opts.parents.min = 0,
                b"--no-max-parents" => opts.parents.max = None,
                b"-n" | b"--max-count" | b"--skip" | b"--min-parents" | b"--max-parents" => {
                    let n = limit(args.next().ok_or_else(|| Error::invalid("missing count"))?)?;
                    match arg {
                        b"--skip" => opts.skip = n.unwrap_or_default(),
                        b"--min-parents" => opts.parents.min = n.unwrap_or_default(),
                        b"--max-parents" => opts.parents.max = n,
                        _ => opts.max_count = n,
                    }
                }
                [b'-', b'n', n @ ..] => opts.max_count = limit(n)?,
                [b'-', n @ ..] if n.first().is_some_and(u8::is_ascii_digit) => opts.max_count = limit(n)?,
                _ if arg.starts_with(b"--") && arg.contains(&b'=') => {
                    let mut pair = arg.splitn(2, |&b| b == b'=');
                    let key = pair.next().unwrap_or_default();
                    let value = pair.next().unwrap_or_default();
                    match key {
                        b"--branches" | b"--tags" | b"--remotes" | b"--glob" | b"--exclude" | b"--exclude-hidden" => {
                            list.revs.push(arg)
                        }
                        b"--max-count" => opts.max_count = limit(value)?,
                        b"--skip" => opts.skip = limit(value)?.unwrap_or_default(),
                        b"--min-parents" => opts.parents.min = limit(value)?.unwrap_or_default(),
                        b"--max-parents" => opts.parents.max = limit(value)?,
                        b"--since" | b"--after" => opts.since = Some(time(value)?),
                        b"--until" | b"--before" => opts.until = Some(time(value)?),
                        b"--max-age" => opts.since = Some(number(value)? as u64),
                        b"--min-age" => opts.until = Some(number(value)? as u64),
                        _ => return Err(Error::unsupported("rev-list option")),
                    }
                }
                _ if !explicit
                    && (arg.starts_with(b":(")
                        || arg.iter().any(|&c| b"*?[".contains(&c))
                            && !arg.starts_with(b"-")
                            && !arg.contains(&b':')
                            && !(arg.ends_with(b"}") && arg.windows(2).any(|w| matches!(w, b"^{" | b"@{")))) =>
                {
                    first_path = Some(arg);
                    break;
                }
                _ if !explicit
                    && ctx.repo.layout.worktree.is_some()
                    && !arg.starts_with(b"-")
                    && ctx.cwd.join(OsStr::from_bytes(arg)).symlink_metadata().is_ok() =>
                {
                    let resolved = match ctx.repo.layout.format {
                        Format::Sha1 => revision::resolve::<Sha1>(ctx, arg).is_ok(),
                        Format::Sha256 => revision::resolve::<Sha256>(ctx, arg).is_ok(),
                    };
                    if resolved {
                        return Err(Error::invalid("ambiguous argument: both revision and filename"));
                    }
                    first_path = Some(arg);
                    break;
                }
                _ => list.revs.push(arg),
            }
        }
        let paths = first_path.into_iter().chain(args);
        if paths.clone().any(|path| path.starts_with(b":") || path.iter().any(|b| b"*?[\\".contains(b))) {
            let args: Vec<_> = paths.map(|p| OsStr::from_bytes(p).to_owned()).collect();
            let spec = fori_repo::Pathspec::parse(prefix, &args)?;
            if spec.needs_attributes() && (!attributes || ctx.repo.layout.worktree.is_none()) {
                return Err(Error::unsupported("history attribute pathspec"));
            }
            list.patterns = Some(std::sync::Arc::new(spec));
            return Ok(list);
        }
        for path in paths {
            if !explicit
                && (path.starts_with(b"-") || ctx.cwd.join(OsStr::from_bytes(path)).symlink_metadata().is_err())
            {
                return Err(Error::invalid("expected an existing path after revision"));
            }
            if path.is_empty() {
                return Err(Error::invalid("empty pathspec"));
            }
            let full = if path.starts_with(b"/") {
                let relative = crate::ls_files::within(ctx.root()?, std::path::Path::new(OsStr::from_bytes(path)))?;
                revision::prefix_path(b"", relative.as_os_str().as_bytes())?
            } else {
                revision::prefix_path(prefix, path)?
            };
            if !full.is_empty() {
                RepoPath::new(&full)?;
            }
            opts.paths.push(full);
        }
        Ok(list)
    }

    pub(crate) fn has_paths(&self) -> bool {
        self.patterns.is_some() || !self.walk.paths.is_empty()
    }

    pub(crate) fn attribute_index<H: HashKind>(&self, ctx: &Context<'_>) -> Result<Option<crate::stage::Snapshot<H>>> {
        self.patterns
            .as_ref()
            .filter(|spec| spec.needs_attributes())
            .map(|_| crate::stage::Snapshot::read(&ctx.repo.layout.index_file))
            .transpose()
    }

    pub(crate) fn filter_log<'s, H: HashKind>(
        &self,
        history: &mut fori_history::History<'s, H>,
        store: &'s fori_odb::ObjectStore<H>,
        repo: &'s fori_repo::Repository,
        index: Option<&'s crate::stage::Snapshot<H>>,
    ) -> Result<()> {
        let (Some(index), Some(spec)) = (index, self.patterns.clone()) else {
            self.filter(history, store);
            return Ok(());
        };
        // Pathspec attributes come from the current checkout, not the
        // historical tree. Resolve even when its parent is no longer present.
        let mut source = fori_work::Cleaner::with_blobs(repo, &index.index, |id, buf| store.read(id, buf).map(|_| ()))?;
        history.filter_trees_with_prefixes(spec.literal_prefixes(), move |old, new| {
            let mut hit = false;
            fori_diff::tree_to_tree(&crate::stage::Store(store), old, Some(new), |change| {
                if !hit {
                    let attrs = source.checkout_attributes(change.path)?;
                    hit = spec.matches(change.path, Some(&attrs))?;
                }
                Ok(())
            })?;
            Ok(hit)
        });
        Ok(())
    }

    pub(crate) fn filter<'s, H: HashKind>(
        &self,
        history: &mut fori_history::History<'s, H>,
        store: &'s fori_odb::ObjectStore<H>,
    ) {
        if let Some(spec) = self.patterns.clone() {
            history.filter_trees_with_prefixes(spec.literal_prefixes(), move |old, new| {
                let mut hit = false;
                fori_diff::tree_to_tree(&crate::stage::Store(store), old, Some(new), |change| {
                    hit = hit || spec.matches(change.path, None)?;
                    Ok(())
                })?;
                Ok(hit)
            });
        }
    }
}

// A detached glob can itself look like a walk flag, even `--`. Bind it
// before scanning for options such as --stdin that have side effects.
fn bind_options<'a>(ctx: &Context<'_>, args: &'a [OsString]) -> Result<std::borrow::Cow<'a, [OsString]>> {
    if !args.iter().take_while(|a| *a != "--").any(|a| a == "--glob" || a == "--end-of-options") {
        return Ok(std::borrow::Cow::Borrowed(args));
    }
    let mut bound = Vec::with_capacity(args.len());
    let mut words = args.iter();
    let mut literal = false;
    while let Some(arg) = words.next() {
        if literal && arg != "--" && arg.as_bytes().starts_with(b"-") {
            bound.push(input::dashed(ctx, arg.as_bytes())?);
        } else if arg == "--end-of-options" {
            literal = true;
        } else if arg == "--glob" {
            let value = words.next().ok_or_else(|| Error::invalid("Option '--glob' requires a value"))?;
            let mut option = OsString::from("--glob=");
            option.push(value);
            bound.push(option);
        } else {
            bound.push(arg.clone());
            if arg == "--" {
                bound.extend(words.cloned());
                break;
            }
        }
    }
    Ok(std::borrow::Cow::Owned(bound))
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let single = match args {
        [arg] => Some(arg.as_bytes()),
        _ => None,
    };
    let bound = bind_options(ctx, args)?;
    let args = bound.as_ref();
    let flags = args.iter().take_while(|a| a.as_bytes() != b"--");
    if flags.clone().any(|arg| matches!(arg.as_bytes(), b"--bisect" | b"--bisect-all" | b"--bisect-vars")) {
        return match ctx.repo.layout.format {
            Format::Sha1 => bisection::run::<Sha1>(ctx, args),
            Format::Sha256 => bisection::run::<Sha256>(ctx, args),
        };
    }
    let incremental = flags.clone().any(|arg| arg == "--connectivity-check=incremental");
    if incremental && flags.clone().any(|arg| arg == "--connectivity-check=full") {
        return Err(Error::unsupported("mixed connectivity modes"));
    }
    let checking = incremental || flags.clone().any(|arg| arg == "--connectivity-check=full" || arg == "--quiet");
    let connectivity = flags.clone().any(|arg| arg.as_bytes().starts_with(b"--connectivity-check="))
        && ["--objects", "--quiet"].iter().all(|key| flags.clone().any(|s| s == key));
    if flags.clone().any(|arg| arg == "--exclude-promisor-objects") {
        if !connectivity {
            return Err(Error::unsupported("promisor exclusion outside quiet connectivity check"));
        }
        match ctx.repo.layout.format {
            Format::Sha1 => connectivity::no_promisors::<Sha1>(ctx)?,
            Format::Sha256 => connectivity::no_promisors::<Sha256>(ctx)?,
        }
    }
    if connectivity {
        return match ctx.repo.layout.format {
            Format::Sha1 => connectivity::check::<Sha1>(ctx, args),
            Format::Sha256 => connectivity::check::<Sha256>(ctx, args),
        };
    }
    // A bitmap is optional for counts. For listings it can change both
    // traversal order and whether object names appear.
    let bitmap = flags.clone().any(|a| a == "--use-bitmap-index");
    if bitmap && !flags.clone().any(|a| a == "--count") {
        return Err(Error::unsupported("bitmap traversal output"));
    }
    if let Some(arg) = flags.clone().find(|a| matches!(a.as_bytes(), b"--maximal-only" | b"--default")) {
        return Err(Error::refused_option("rev-list", arg.as_bytes()));
    }
    let mut quiet = false;
    let mut stdin = false;
    let mut input_paths = Vec::new();
    let mut expanded = Vec::new();
    // Without --filter-provided-objects explicit tips must be exempt; do not
    // change the ordinary walk (or consume stdin) for that case yet.
    let filtered = flags.clone().any(|a| a == "--filter-provided-objects");
    let mut selection = None;
    let mut missing = objects::Missing::Error;
    let missing_only = flags.clone().any(|s| s == "--missing-only");
    if missing_only && flags.clone().any(|s| matches!(s.as_bytes(), b"--count" | b"--disk-usage")) {
        return Err(Error::invalid("--missing-only and count or disk usage cannot be used together"));
    }
    if filtered && (flags.clone().any(|a| a == "--stdin") || !flags.clone().any(|a| a == "--objects")) {
        return Err(Error::unsupported("filtered revision input"));
    }
    let header = flags.clone().any(|arg| arg == "--header");
    let parents = flags.clone().any(|arg| arg == "--parents");
    let children = flags.clone().any(|arg| arg == "--children");
    if children && parents {
        return Err(Error::invalid("options '--parents' and '--children' cannot be used together"));
    }
    let mut abbrev_commit = false;
    let mut abbrev = None;
    let special = bitmap
        || header
        || flags.clone().any(|a| a.as_bytes().starts_with(b"--abbrev") || a.as_bytes().starts_with(b"--no-abbrev"))
        || children
        || parents
        || incremental
        || missing_only
        || filtered
        || flags.clone().any(|a| a.as_bytes().starts_with(b"--missing="))
        || flags.clone().any(|a| matches!(a.as_bytes(), b"--stdin" | b"--quiet" | b"--connectivity-check=full"));
    let args = if special {
        for arg in flags.clone() {
            match arg.as_bytes() {
                b"--stdin" => {
                    if stdin {
                        return Err(Error::invalid("duplicate --stdin"));
                    }
                    stdin = true;
                    input_paths = input::read(ctx, &mut expanded)?;
                }
                b"--header" | b"--parents" | b"--children" | b"--filter-provided-objects" | b"--use-bitmap-index" => (),
                b"--abbrev-commit" => abbrev_commit = true,
                b"--no-abbrev-commit" => abbrev_commit = false,
                b"--no-abbrev" => abbrev = Some(usize::MAX),
                b"--abbrev" => abbrev = None,
                value if value.starts_with(b"--abbrev=") => {
                    let value = value.strip_prefix(b"--abbrev=").unwrap_or_default();
                    abbrev = Some(revision::number(value)?.max(4));
                }
                b"--missing-only" => (),
                b"--missing=error" => missing = objects::Missing::Error,
                b"--missing=allow-any" => missing = objects::Missing::Allow,
                b"--missing=print" => missing = objects::Missing::Print,
                b"--missing=print-info" => missing = objects::Missing::Info,
                arg if filtered && arg.starts_with(b"--filter=") => {
                    let spec = arg.strip_prefix(b"--filter=").unwrap_or_default();
                    if selection.is_some()
                        || !(spec == b"blob:none"
                            || spec.starts_with(b"blob:limit=")
                            || spec.starts_with(b"object:type="))
                    {
                        return Err(Error::unsupported("rev-list object filter"));
                    }
                    selection = Filter::parse(spec)?;
                }
                b"--quiet" => quiet = true,
                b"--connectivity-check=full" | b"--connectivity-check=incremental" => (),
                _ => expanded.push(arg.clone()),
            }
        }
        expanded.extend(args.iter().skip(flags.count()).cloned());
        input::append_paths(&mut expanded, &input_paths);
        expanded.as_slice()
    } else {
        args
    };
    if args
        .iter()
        .take_while(|s| *s != "--")
        .any(|s| s.as_bytes().strip_prefix(b"--").and_then(|rest| rest.first()).is_some_and(u8::is_ascii_digit))
    {
        return Ok(ExitStatus::Usage);
    }
    let mut list = Listing::parse(ctx, args)?;
    if list.revs.contains(&b"--ignore-missing".as_slice()) {
        if list.objects || incremental || checking || stdin {
            return Err(Error::refused("rev-list --ignore-missing with object, connectivity or stdin traversal"));
        }
        if list.revs.iter().all(|&arg| arg == b"--ignore-missing") {
            return Ok(ExitStatus::Usage);
        }
    }
    if (header || parents) && (list.objects || incremental) {
        return Err(Error::refused("rev-list --header or --parents with object traversal"));
    }
    if parents
        && (list.has_paths()
            || list.walk.simplify_merges
            || ctx.repo.layout.common_dir.join("shallow").exists()
            || ctx.repo.layout.common_dir.join("info/grafts").exists())
    {
        return Err(Error::refused("rev-list --parents with rewritten ancestry"));
    }
    if children
        && (list.has_paths()
            || list.objects
            || checking
            || list.sides
            || header
            || list.walk.reverse
            || list.walk.skip != 0
            || list.walk.simplify_merges
            || list.walk.first_parent
            || list.no_walk.is_some()
            || missing != objects::Missing::Error)
    {
        return Err(Error::unsupported("rev-list --children with modified ancestry or output"));
    }
    list.children = children && !list.count;
    list.parents = parents;
    list.abbrev_commit = abbrev_commit;
    list.abbrev = abbrev;
    if header {
        let config = &ctx.repo.config;
        let encoding =
            config.get("i18n.logoutputencoding").or_else(|| config.get("i18n.commitencoding")).unwrap_or(b"UTF-8");
        list.header = Some(crate::log::Encoding::parse(encoding)?);
    }
    if missing_only && !matches!(missing, objects::Missing::Print | objects::Missing::Info) {
        return Err(Error::invalid("--missing-only requires --missing=print or --missing=print-info"));
    }
    list.missing_only = missing_only;
    list.quiet = quiet || missing_only;
    list.selection = selection;
    if missing != objects::Missing::Error
        && (!list.objects
            || list.count
            || list.sides
            || list.has_paths()
            || filtered
            || list.walk.order != Order::Default)
    {
        return Err(Error::unsupported("missing object walk options"));
    }
    list.missing = missing;
    if list.revs.is_empty() && !stdin {
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => show::<Sha1>(ctx, list, checking, incremental, single),
        Format::Sha256 => show::<Sha256>(ctx, list, checking, incremental, single),
    }
}

fn show<H: HashKind>(
    ctx: &mut Context<'_>,
    list: Listing<'_>,
    checking: bool,
    incremental: bool,
    single: Option<&[u8]>,
) -> Result<ExitStatus> {
    let mut store = if checking { ctx.objects::<H>()? } else { ctx.display_objects::<H>()? };
    // Only a plain object argument can trigger this fetch: in particular,
    // --missing and physical connectivity walks must never install a pack.
    if let Some(id) = single.and_then(fori_core::Id::<H>::from_hex)
        && crate::submodule::children::partial(&ctx.repo)
    {
        let id = ranges::display_overrides(ctx)?.resolve(id)?;
        if crate::transfer::promisor::ensure(ctx, &store, vec![id])? {
            store = ctx.display_objects()?;
        }
        if matches!(store.header(&id)?.0, fori_core::ObjectKind::Blob | fori_core::ObjectKind::Tree) {
            return Ok(ExitStatus::Success);
        }
    }
    if incremental && let Some(status) = incremental::verify(ctx, &store, &list)? {
        return Ok(status);
    }
    let mut history = if checking { ranges::history(ctx, &store)? } else { ranges::display_history(ctx, &store)? };
    if list.missing == objects::Missing::Error
        && history.graph().is_some()
        && let Some(value) = ctx.repo.local_env("GIT_COMMIT_GRAPH_PARANOIA")
        && fori_repo::config_boolean(Some(value.as_bytes()))?
    {
        history.check_graph_parents(|commit, parent| {
            eprintln!("error: commit {parent} exists in commit-graph but not in the object database");
            Error::invalid(format!("Failed to traverse parents of commit {commit}"))
        });
    }
    let mut range = if checking { ranges::Range::default() } else { ranges::Range::display() };
    let mut objects = if list.objects {
        Some(objects::Objects::prepare(ctx, &store, &list, &mut range, &mut history)?)
    } else {
        let mut ignore_missing = false;
        for &arg in &list.revs {
            if arg == b"--ignore-missing" {
                ignore_missing = true;
                continue;
            }
            if ignore_missing && !arg.starts_with(b"-") {
                // Limit the exemption to an absent explicit object, never
                // missing parents, broken tags, or corrupt object contents.
                let Some(id) = fori_core::Id::<H>::from_hex(arg.strip_prefix(b"^").unwrap_or(arg)) else {
                    return Err(Error::refused("rev-list --ignore-missing with non-ID revisions"));
                };
                if !store.contains(&id)? {
                    continue;
                }
            }
            if arg == b"--alternate-refs" {
                let mut ids = Vec::new();
                connectivity::alternate_refs(ctx, &store, &mut ids)?;
                let mut buf = Vec::new();
                for id in ids {
                    if let Some(commit) = ranges::peel(&store, id, &mut buf)? {
                        range.side(false).push(commit);
                    }
                }
                continue;
            }
            if range.exclusions.incompatible(arg) {
                return Ok(ExitStatus::Usage);
            }
            if list.patterns.is_some() || list.quiet {
                range.add(ctx, &store, &mut history, arg)?;
            } else {
                range.add_display_tip(ctx, &store, &mut history, arg)?;
            }
        }
        None
    };
    let mut left = HashSet::new();
    if list.sides && !range.left.is_empty() {
        for id in history.excluding(
            &range.left,
            &range.negative,
            Options { first_parent: list.walk.first_parent, ..Default::default() },
        )? {
            left.insert(id?);
        }
    }
    let mut total = 0usize;
    let mut left_count = 0usize;
    list.filter(&mut history, &store);
    let minimum = if list.abbrev_commit {
        match list.abbrev {
            Some(width) => width,
            None => revision::minimum(&ctx.repo.config, &store)?,
        }
    } else {
        usize::MAX
    };
    let mut walk = history.excluding(&range.tips, &range.negative, list.walk)?;
    if list.children {
        // A later tip may add another child to an already visited parent.
        // Retain only IDs and link indices, not a vector per commit. Git
        // prepends children, so traverse each linked list newest link first.
        let order = walk.collect::<Result<Vec<_>>>()?;
        let mut heads = std::collections::HashMap::new();
        let mut edges = Vec::new();
        for (index, &id) in order.iter().enumerate() {
            let pos = history.position(id)?;
            for &parent in history.get(pos)?.parents {
                edges.push((index, heads.insert(parent, edges.len())));
            }
        }
        let mut line = Vec::new();
        for &id in &order {
            line.clear();
            let hex = id.hex();
            if minimum < hex.as_bytes().len() {
                line.extend_from_slice(revision::abbreviated(&store, id, &hex, minimum)?);
            } else {
                line.extend_from_slice(hex.as_bytes());
            }
            let mut next = heads.get(&history.position(id)?).copied();
            while let Some(cursor) = next {
                let &(index, prior) = edges.get(cursor).ok_or_else(|| Error::corrupt("child link"))?;
                let child = order.get(index).ok_or_else(|| Error::corrupt("child position"))?;
                line.push(b' ');
                line.extend_from_slice(child.hex().as_bytes());
                next = prior;
            }
            ctx.line(&line)?;
        }
        return Ok(ExitStatus::Success);
    }
    if range.negative.is_empty()
        && let Some(sorted) = list.no_walk
    {
        walk.tips_only(sorted)?;
    }
    if list.missing != objects::Missing::Error {
        walk.collect_missing_parents()?;
    }
    let mut page = fori_history::Page::default();
    let mut abbreviations = store.abbreviation_reader();
    let mut widths = Vec::new();
    let mut bytes = Vec::new();
    let mut limit = if list.count { 256 } else { 1 };
    let verbose = list.header.is_some() || list.parents;
    let need = if list.objects || verbose { fori_history::Need::Bodies } else { fori_history::Need::Ids };
    let mut converted = Vec::new();
    let omit_commits = list.selection.is_some_and(|f| f.excludes(fori_core::ObjectKind::Commit, 0));
    while walk.read_page(need, limit, &mut page)? {
        if let Some(o) = &mut objects {
            for (_, raw) in page.bodies() {
                o.roots.push(fori_history::Commit::<H>::parse(raw)?.tree);
            }
        }
        limit = 256;
        if list.quiet || omit_commits {
            continue;
        }
        if list.count {
            total = total.saturating_add(page.ids().len());
            if list.sides {
                left_count = left_count.saturating_add(page.ids().iter().filter(|&id| left.contains(id)).count());
            }
            continue;
        }
        bytes.clear();
        let mut bodies = page.bodies();
        if minimum < H::LEN * 2 {
            widths.resize(page.ids().len(), 0);
            abbreviations.widths(page.ids(), minimum, &mut widths)?;
        }
        for (index, id) in page.ids().iter().enumerate() {
            if list.sides {
                bytes.push(if left.contains(id) { b'<' } else { b'>' });
            }
            let hex = id.hex();
            let raw = hex.as_bytes();
            let width = widths.get(index).copied().unwrap_or(raw.len());
            bytes.extend_from_slice(raw.get(..width).ok_or_else(|| Error::invalid("invalid abbreviation length"))?);
            if !verbose {
                bytes.push(b'\n');
                continue;
            }
            let (_, raw) = bodies.next().ok_or_else(|| Error::corrupt("missing rev-list commit body"))?;
            let commit = fori_history::Commit::<H>::parse(raw)?;
            if list.parents {
                for parent in commit.parents() {
                    bytes.push(b' ');
                    bytes.extend_from_slice(parent.hex().as_bytes());
                }
            }
            bytes.push(b'\n');
            if let Some(encoding) = &list.header {
                let raw = encoding.convert(commit.encoding(), raw, &mut converted)?;
                let (headers, message) = raw.split_at(memchr::memmem::find(raw, b"\n\n").unwrap_or(raw.len()));
                bytes.extend_from_slice(headers.trim_ascii_end());
                bytes.push(b'\n');
                let mut message = message;
                while let Some(end) = memchr::memchr(b'\n', message) {
                    let (line, rest) = message.split_at(end);
                    if !line.trim_ascii().is_empty() {
                        break;
                    }
                    message = rest.strip_prefix(b"\n").unwrap_or_default();
                }
                if !message.trim_ascii().is_empty() {
                    bytes.push(b'\n');
                    crate::pretty::indent(message, 0, &mut bytes);
                }
                bytes.push(0);
            }
        }
        ctx.out.write_all(&bytes).map_err(output_error)?;
    }
    if let Some(mut o) = objects {
        for &id in walk.missing_parents() {
            o.absent(id, fori_core::ObjectKind::Commit);
        }
        let count = o.finish(&store, ctx)?;
        if !list.quiet {
            total = total.saturating_add(count);
        }
    }
    if list.count {
        if list.sides {
            write!(ctx.out, "{left_count}\t").map_err(output_error)?;
        }
        writeln!(ctx.out, "{}", total.saturating_sub(left_count)).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}
