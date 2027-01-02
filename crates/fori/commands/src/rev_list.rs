mod bisection;
mod connectivity;
mod filter;
pub(crate) use filter::each_filter;
mod marks;
pub(crate) use connectivity::FetchCheck;
pub(super) use connectivity::alternate_refs;
mod incremental;
pub(crate) mod input;
mod missing;
mod objects;
mod omitted;
mod preflight;
mod promisor;
use crate::{
    Context, ExitStatus, output_error, ranges,
    revision::{self, number},
};
use fori_core::{Error, Format, HashKind, RepoPath, Result, Sha1, Sha256};
use fori_history::{Options, Order};
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[derive(Default)]
pub(crate) struct Listing<'a> {
    pub(crate) walk: Options,
    anchors: Vec<&'a [u8]>,
    pub(crate) no_walk: Option<bool>,
    pub(crate) revs: Vec<&'a [u8]>,
    input_revs: std::ops::Range<usize>,
    ignore_missing_input: bool,
    explicit_paths: bool,
    pub(crate) path_args: &'a [OsString],
    pub(crate) count: bool,
    pub(crate) sides: bool,
    graph: bool,
    graph_colour: Option<bool>,
    pub(crate) objects: bool,
    edge_hint: bool,
    aggressive: bool,
    nul: bool,
    in_order: bool,
    verify: bool,
    unpacked: bool,
    exclude_kept: bool,
    cherry_pick: bool,
    cherry_mark: bool,
    simplify_by_decoration: bool,
    only_left: Option<bool>,
    boundary: bool,
    selection: Option<filter::Rules>,
    filter_provided: bool,
    print_omitted: bool,
    exclude_promisor: bool,
    missing: objects::Missing,
    fetch_missing: bool,
    missing_only: bool,
    no_names: bool,
    bitmap: bool,
    test_bitmap: bool,
    disk_usage: bool,
    human: bool,
    quiet: bool,
    progress: Option<&'a [u8]>,
    header: Option<crate::log::Encoding>,
    pub(crate) search: Option<crate::log::MessageFilter>,
    pretty: Option<crate::pretty::Format>,
    no_commit_header: bool,
    parents: bool,
    timestamp: bool,
    abbrev_commit: bool,
    abbrev: Option<usize>,
    children: bool,
    pub(crate) patterns: Option<std::sync::Arc<fori_repo::Pathspec>>,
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

pub(crate) fn walk_limit<'a>(
    opts: &mut Options,
    arg: &'a [u8],
    args: &mut impl Iterator<Item = &'a [u8]>,
) -> Result<bool> {
    let mut parts = arg.splitn(2, |&b| b == b'=');
    let key = parts.next().unwrap_or_default();
    let mut value = || parts.next().or_else(|| args.next()).ok_or_else(|| Error::invalid("missing limit"));
    match arg {
        b"--merges" => opts.parents.min = 2,
        b"--no-merges" => opts.parents.max = Some(1),
        b"--no-min-parents" => opts.parents.min = 0,
        b"--no-max-parents" => opts.parents.max = None,
        b"-n" => opts.max_count = limit(value()?)?,
        [b'-', b'n', n @ ..] => opts.max_count = limit(n)?,
        [b'-', n @ ..] if n.first().is_some_and(u8::is_ascii_digit) => opts.max_count = limit(n)?,
        _ => match key {
            b"--max-count" => opts.max_count = limit(value()?)?,
            b"--skip" => opts.skip = limit(value()?)?.unwrap_or_default(),
            b"--min-parents" => opts.parents.min = limit(value()?)?.unwrap_or_default(),
            b"--max-parents" => opts.parents.max = limit(value()?)?,
            b"--since" | b"--after" => opts.since = Some(time(value()?)?),
            b"--since-as-filter" => opts.since_as_filter = Some(time(value()?)?),
            b"--until" | b"--before" => opts.until = Some(time(value()?)?),
            b"--max-age" => opts.since = Some(number(value()?)? as u64),
            b"--min-age" => opts.until = Some(number(value()?)? as u64),
            _ => return Ok(false),
        },
    }
    Ok(true)
}

pub(crate) fn time(value: &[u8]) -> Result<u64> {
    let invalid = || Error::unsupported("revision date format");
    let text = std::str::from_utf8(value).map_err(|_| invalid())?;
    if !text.is_empty()
        && let Ok(date) = fori_repo::parse_date(text)
    {
        return date.split_once(' ').and_then(|(n, _)| n.parse().ok()).ok_or_else(invalid);
    }
    approximate(text, false)
}

// Like date.c:approxidate_careful, use the local clock only after strict parsing failed.
pub(crate) fn approximate(text: &str, author: bool) -> Result<u64> {
    let invalid = || Error::unsupported("revision date format");
    let lower = text.trim().to_ascii_lowercase();
    let text = lower.as_str();
    if let Some(seconds) = text.strip_prefix('@') {
        return seconds.parse().map_err(|_| invalid());
    }
    if !text.starts_with('+')
        && let Ok(seconds) = text.parse::<u64>()
    {
        return (seconds >= 100_000_000).then_some(seconds).ok_or_else(invalid);
    }
    if let Ok(stamp) = text.parse::<jiff::Timestamp>() {
        return stamp.as_second().try_into().map_err(|_| invalid());
    }
    let now = jiff::Timestamp::from_second(crate::for_each_ref::object::date_now()).map_err(|_| invalid())?;
    if text == "now" {
        return now.as_second().try_into().map_err(|_| invalid());
    }
    let mut words = text.split(['.', ' ']);
    if let (Some(amount), Some(unit), Some("ago") | None, None) =
        (words.next(), words.next(), words.next(), words.next())
        && let Some(amount) = if amount == "last" { Some(1) } else { amount.parse::<u32>().ok() }
        && let unit = unit.trim_end_matches('s')
        && (matches!(unit, "month" | "year") || fori_repo::unit_seconds(unit.as_bytes()).is_some())
    {
        if matches!(unit, "month" | "year") {
            let zone = fori_repo::local_zone();
            let local = now.to_zoned_datetime(zone.clone()).datetime();
            // Normalize overflow like mktime (March 31 minus a month can land in March).
            let months = i64::from(amount) * if unit == "year" { 12 } else { 1 };
            let span = jiff::Span::new().try_months(months).map_err(|_| invalid())?;
            let first = local.with().day(1).build().map_err(|_| invalid())?;
            let then = first
                .checked_sub(span)
                .and_then(|day| day.checked_add(jiff::Span::new().days(local.day() - 1)))
                .and_then(|date| date.to_zoned_datetime(zone))
                .map_err(|_| invalid())?;
            return then.timestamp().as_second().try_into().map_err(|_| invalid());
        }
        let seconds = fori_repo::unit_seconds(unit.as_bytes()).ok_or_else(invalid)?;
        let age = u64::from(amount).checked_mul(seconds).ok_or_else(invalid)?;
        return u64::try_from(now.as_second()).ok().and_then(|n| n.checked_sub(age)).ok_or_else(invalid);
    }
    let zone = fori_repo::local_zone();
    let current = now.to_zoned_datetime(zone.clone()).datetime();
    let weekday = |name: &str| {
        ["sunday", "monday", "tuesday", "wednesday", "thursday", "friday", "saturday"]
            .iter()
            .position(|day| name.len() >= 3 && day.starts_with(name))
    };
    if weekday(text).is_some() && author {
        return Err(Error::invalid("invalid date format"));
    }
    let offset = |s: &str| matches!(s.as_bytes(), [b'+' | b'-', digits @ ..] if digits.len() == 4 && digits.iter().all(u8::is_ascii_digit));
    let local = if let Ok(day) = text.parse::<jiff::civil::Date>()
        && text.len() == 10
    {
        day.to_datetime(current.time())
    } else if let Ok(date) = text.parse::<jiff::civil::DateTime>() {
        date
    } else if weekday(text).is_some() || offset(text) {
        current
    } else {
        let mut day = None;
        let mut clock = None;
        let mut words = text.split(|c: char| c == '.' || c.is_ascii_whitespace()).filter(|s| !s.is_empty());
        while let Some(word) = words.next() {
            match word {
                "at" => continue,
                "today" => day = Some(0),
                "yesterday" => day = Some(1),
                "last" => {
                    let target = weekday(words.next().ok_or_else(invalid)?).ok_or_else(invalid)? as i64;
                    let today = i64::from(current.weekday().to_sunday_zero_offset());
                    day = Some((today - target - 1).rem_euclid(7) + 1);
                }
                "midnight" => clock = Some(jiff::civil::time(0, 0, 0, 0)),
                "noon" => clock = Some(jiff::civil::time(12, 0, 0, 0)),
                "tea" => clock = Some(jiff::civil::time(17, 0, 0, 0)),
                s if s.contains(':') => clock = Some(s.parse::<jiff::civil::Time>().map_err(|_| invalid())?),
                s if clock.is_some() && offset(s) => (),
                _ => return Err(invalid()),
            }
        }
        if day.is_none() && clock.is_none() {
            return Err(invalid());
        }
        let clock = clock.unwrap_or_else(|| if text == "today" { jiff::civil::Time::MIN } else { current.time() });
        let days = day.unwrap_or_else(|| i64::from(clock.hour() > current.hour() && !text.contains(':')));
        current.date().to_datetime(clock).checked_sub(jiff::Span::new().days(days)).map_err(|_| invalid())?
    };
    let stamp = local.to_zoned_datetime(zone).map_err(|_| invalid())?.timestamp();
    stamp.as_second().try_into().map_err(|_| invalid())
}

pub(super) fn resolves(ctx: &Context<'_>, arg: &[u8]) -> Result<bool> {
    let result = match ctx.repo.layout.format {
        Format::Sha1 => revision::resolve::<Sha1>(ctx, arg).map(|_| ()),
        Format::Sha256 => revision::resolve::<Sha256>(ctx, arg).map(|_| ()),
    };
    match result {
        Ok(()) => Ok(true),
        Err(error) if revision::is_missing(&error) => Ok(false),
        Err(error) => Err(error),
    }
}

impl<'a> Listing<'a> {
    pub(crate) fn parse(ctx: &Context<'_>, args: &'a [OsString]) -> Result<Self> {
        Self::parse_log(ctx, args, false)
    }

    pub(crate) fn parse_log(ctx: &Context<'_>, args: &'a [OsString], attributes: bool) -> Result<Self> {
        let mut list = Self { explicit_paths: args.iter().any(|a| a == "--"), ..Self::default() };
        list.parse_args(ctx, args, attributes, 0..0)?;
        Ok(list)
    }

    fn parse_args(
        &mut self,
        ctx: &Context<'_>,
        args: &'a [OsString],
        attributes: bool,
        input: std::ops::Range<usize>,
    ) -> Result<()> {
        let prefix = &ctx.repo.layout.prefix;
        let explicit = self.explicit_paths;
        let mut first_path = None;
        let mut remove_empty = false;
        let list = self;
        let opts = &mut list.walk;
        let original = args;
        let total = args.len();
        let mut args = args.iter().map(|s| s.as_bytes());
        while let Some(arg) = args.next() {
            // stdin revisions are never filenames. The input reader already
            // validated pseudo-options and split off its explicit pathspec.
            if input.contains(&(total - args.len() - 1)) && !arg.starts_with(b"--no-walk") && arg != b"--do-walk" {
                if list.input_revs.is_empty() {
                    list.input_revs.start = list.revs.len();
                }
                list.revs.push(arg);
                list.input_revs.end = list.revs.len();
                continue;
            }
            let name = arg.strip_prefix(b"^").unwrap_or(arg);
            match arg {
                b"--" => break,
                b"--count" => list.count = true,
                b"--remove-empty" => remove_empty = true,
                b"--objects" => list.objects = true,
                b"--objects-edge" | b"--objects-edge-aggressive" => {
                    list.objects = true;
                    list.edge_hint = true;
                    list.aggressive |= arg == b"--objects-edge-aggressive";
                }
                b"--no-object-names" => list.no_names = true,
                b"--object-names" => list.no_names = false,
                b"--left-right" => list.sides = true,
                b"--reverse" => opts.reverse = !opts.reverse,
                b"--graph" | b"--no-graph" => list.graph = arg == b"--graph",
                b"--no-walk" | b"--no-walk=sorted" => list.no_walk = Some(true),
                b"--no-walk=unsorted" => list.no_walk = Some(false),
                b"--do-walk" => list.no_walk = None,
                b"--topo-order" => opts.order = Order::Topo,
                b"--date-order" => opts.order = Order::Date,
                b"--author-date-order" => opts.order = Order::AuthorDate,
                b"--first-parent" => opts.first_parent = true,
                b"--exclude-first-parent-only" => opts.exclude_first_parent = true,
                b"--maximal-only" => opts.maximal_only = true,
                b"--full-history" => opts.full_history = true,
                b"--show-pulls" => opts.show_pulls = true,
                b"--sparse" | b"--dense" => opts.sparse = arg == b"--sparse",
                b"--simplify-merges" => opts.simplify_merges = true,
                b"--ancestry-path" => opts.ancestry_path = true,
                _ if let Some(name) = arg.strip_prefix(b"--ancestry-path=") => {
                    opts.ancestry_path = true;
                    list.anchors.push(name);
                }
                _ if walk_limit(opts, arg, &mut args)? => (),
                _ if let Some(mode) = arg.strip_prefix(b"--date=") => crate::diff_tree::date_mode(mode)?,
                _ if arg.starts_with(b"--") && arg.contains(&b'=') => {
                    let mut pair = arg.splitn(2, |&b| b == b'=');
                    let key = pair.next().unwrap_or_default();
                    match key {
                        b"--branches" | b"--tags" | b"--remotes" | b"--glob" | b"--exclude" | b"--exclude-hidden" => {
                            list.revs.push(arg)
                        }
                        _ => return Err(Error::unsupported("rev-list option")),
                    }
                }
                _ if !explicit && revision::message_search(arg) && !arg.starts_with(b"-") => {
                    let file = crate::rev_parse::is_filename(ctx, arg, false)?;
                    // Glob punctuation is also ordinary ERE syntax. Only a failed
                    // lookup may fall back to a wildcard pathspec.
                    if file || arg.iter().any(|c| b"*?[".contains(c)) && ranges::dots(arg).is_none() {
                        let name = arg
                            .strip_suffix(b"^!")
                            .or_else(|| arg.strip_suffix(b"^@"))
                            .or(ranges::parent_range(arg)?.map(|(name, _)| name))
                            .unwrap_or(arg);
                        if !resolves(ctx, name)? {
                            first_path = Some(arg);
                            break;
                        }
                        if file {
                            return Err(revision::ambiguous_argument(arg, "both revision and filename"));
                        }
                    }
                    list.revs.push(arg);
                }
                _ if !explicit
                    && (arg.starts_with(b":")
                        && crate::rev_parse::is_path(ctx, arg, false)
                        && !resolves(ctx, arg)?
                        || !arg.starts_with(b"-")
                            && !arg.contains(&b':')
                            && crate::rev_parse::looks_like_pathspec(arg)
                            && !(arg.ends_with(b"}") && arg.windows(2).any(|w| matches!(w, b"^{" | b"@{")))) =>
                {
                    first_path = Some(arg);
                    break;
                }
                _ if !explicit
                    && ctx.repo.layout.worktree.is_some()
                    && !arg.starts_with(b"-")
                    && !name.is_empty()
                    && crate::rev_parse::is_filename(ctx, name, false)? =>
                {
                    let resolved = resolves(ctx, name)?;
                    if resolved {
                        return Err(revision::ambiguous_argument(name, "both revision and filename"));
                    }
                    if name != arg {
                        list.revs.push(arg);
                        continue;
                    }
                    first_path = Some(arg);
                    break;
                }
                _ => list.revs.push(arg),
            }
        }
        list.path_args = &original[total - args.len() - usize::from(first_path.is_some())..];
        if first_path.is_some() {
            crate::rev_parse::verify_paths(ctx, args.clone())?;
        }
        let paths = first_path.into_iter().chain(args);
        if remove_empty && paths.clone().next().is_some() {
            return Err(Error::unsupported("--remove-empty with path limiting"));
        }
        if paths.clone().next().is_some() && ctx.repo.config.pathspec_defaults.icase()?
            || paths.clone().any(|path| path.starts_with(b":") || path.iter().any(|b| b"*?[\\".contains(b)))
        {
            let args: Vec<_> = paths.map(|p| OsStr::from_bytes(p).to_owned()).collect();
            let spec = ctx.repo.config.pathspec(prefix, &args)?;
            if spec.needs_attributes() && (!attributes || ctx.repo.layout.worktree.is_none()) {
                return Err(Error::unsupported("history attribute pathspec"));
            }
            list.patterns = Some(std::sync::Arc::new(spec));
            return Ok(());
        }
        for path in paths {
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
        Ok(())
    }

    pub(crate) fn bind_anchors<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        store: &fori_odb::ObjectStore<H>,
        history: &mut fori_history::History<'_, H>,
    ) -> Result<()> {
        for name in &self.anchors {
            let id = ranges::display_tip(ctx, store, history, name)?;
            self.walk.ancestry_anchors.push(history.position(id)?);
        }
        Ok(())
    }

    pub(super) fn range_error(&self, index: usize, arg: &[u8], err: Error) -> Error {
        // `show` takes what it does not know as an object name.
        if arg.starts_with(b"-") {
            return Error::unsupported("revision option");
        }
        if (arg.ends_with(b"^!") || arg.ends_with(b"^@") || ranges::parent_range(arg).is_ok_and(|p| p.is_some()))
            && matches!(err.reason(), fori_core::Reason::Invalid(msg) if msg == "expected commit")
        {
            return self.invalid_revision(index, arg);
        }
        if revision::is_missing(&err) {
            return self.invalid_revision(index, arg);
        }
        if self.missing != objects::Missing::Error
            && !self.exclude_promisor
            && matches!(err.reason(), fori_core::Reason::Missing(_))
            && let Some((_, _, symmetric)) = ranges::dots(arg)
            && !ranges::object_path(arg)
            && !revision::message_search(arg)
        {
            let kind = if symmetric { "symmetric difference expression" } else { "revision range" };
            return Error::invalid(format!("Invalid {kind} {}", String::from_utf8_lossy(arg)));
        }
        if self.exclude_promisor
            && arg.windows(3).any(|w| w == b"...")
            && let fori_core::Reason::Missing(id) = err.reason()
        {
            eprintln!("error: Could not read {id}\nerror: could not parse commit {id}");
            return self.invalid_revision(index, arg);
        }
        err
    }

    fn invalid_revision(&self, index: usize, arg: &[u8]) -> Error {
        if self.explicit_paths || self.input_revs.contains(&index) || arg.starts_with(b"^") {
            return Error::invalid(format!("bad revision '{}'", String::from_utf8_lossy(arg)));
        }
        revision::unknown_argument(arg)
    }

    fn marked(&self) -> bool {
        self.cherry_pick || self.cherry_mark || self.only_left.is_some() || self.boundary
    }

    fn unrestricted_count(&self, indexed: bool) -> bool {
        self.count
            && !self.marked()
            && !indexed
            && !self.disk_usage
            && !self.objects
            && !self.unpacked
            && !self.sides
            && !self.quiet
            && !self.has_paths()
            && self.anchors.is_empty()
            && self.search.is_none()
            && self.no_walk.is_none()
            && self.missing == objects::Missing::Error
            && self.walk == (Options { reverse: self.walk.reverse, ..Default::default() })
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
        filter_attributes(history, store, spec, repo, index)
    }

    pub(crate) fn filter<'s, H: HashKind>(
        &self,
        history: &mut fori_history::History<'s, H>,
        store: &'s fori_odb::ObjectStore<H>,
    ) {
        if let Some(spec) = self.patterns.clone() {
            filter_paths(history, store, spec);
        }
    }
}

pub(crate) fn filter_attributes<'s, H: HashKind>(
    history: &mut fori_history::History<'s, H>,
    store: &'s fori_odb::ObjectStore<H>,
    spec: std::sync::Arc<fori_repo::Pathspec>,
    repo: &'s fori_repo::Repository,
    index: &'s crate::stage::Snapshot<H>,
) -> Result<()> {
    // Pathspec attributes come from the current checkout, not the historical tree.
    let mut source = fori_work::Cleaner::with_blobs(repo, &index.index, |id, buf| store.read(id, buf).map(drop))?;
    history.filter_trees_with_prefixes(spec.literal_prefixes(), move |old, new| {
        let mut hit = false;
        fori_diff::tree_to_tree(&crate::stage::Store(store), old, Some(new), |change| {
            if !hit {
                let attrs = source.checkout_attributes(change.path)?;
                hit = spec.matches_entry(change.path, change.gitlink(), Some(&attrs))?;
            }
            Ok(())
        })?;
        Ok(hit)
    });
    Ok(())
}

pub(crate) fn filter_paths<'s, H: HashKind>(
    history: &mut fori_history::History<'s, H>,
    store: &'s fori_odb::ObjectStore<H>,
    spec: std::sync::Arc<fori_repo::Pathspec>,
) {
    let trees = crate::show::Trees::new(store);
    history.filter_trees_with_prefixes(spec.literal_prefixes(), move |old, new| {
        let mut hit = false;
        let walked = fori_diff::tree_to_tree(&trees, old, Some(new), |change| {
            hit = spec.matches_entry(change.path, change.gitlink(), None)?;
            // As Git's quick tree diff, stop at the first path that counts.
            if hit { Err(fori_core::Error::invalid("path matched")) } else { Ok(()) }
        });
        if !hit {
            walked?;
        }
        Ok(hit)
    });
}

// A detached glob can itself look like a walk flag, even `--`. Bind it
// before scanning for options such as --stdin that have side effects.
fn bind_options(ctx: &Context<'_>, args: &[OsString]) -> Result<Vec<OsString>> {
    let mut bound = Vec::with_capacity(args.len());
    let mut words = args.iter();
    let mut literal = false;
    while let Some(arg) = words.next() {
        if literal && arg != "--" && arg.as_bytes().starts_with(b"-") {
            bound.push(input::dashed(ctx, arg.as_bytes())?);
        } else if arg == "--end-of-options" {
            literal = true;
        } else if preflight::detached(arg.as_bytes()) {
            let value = words
                .next()
                .ok_or_else(|| Error::invalid(format!("Option '{}' requires a value", arg.to_string_lossy())))?;
            let mut option = arg.clone();
            option.push("=");
            option.push(value);
            bound.push(option);
        } else if arg == "--default" {
            bound.push(arg.clone());
            bound.extend(words.next().cloned());
        } else if let Some(option) = crate::log::rename_option(arg.as_bytes(), || words.next().map(|s| s.as_bytes())) {
            // rev-list validates diff tuning options but never renders the patch.
            option?;
        } else {
            bound.push(arg.clone());
            if arg == "--" {
                bound.extend(words.cloned());
                break;
            }
        }
    }
    Ok(bound)
}

// Git 2.98 builtin/rev-list.c: rev_list_usage (also printed for path-only input).
pub(super) const USAGE: &str = "usage: git rev-list [<options>] <commit>... [--] [<path>...]

  limiting output:
    --max-count=<n>
    --max-age=<epoch>
    --min-age=<epoch>
    --sparse
    --no-merges
    --min-parents=<n>
    --no-min-parents
    --max-parents=<n>
    --no-max-parents
    --remove-empty
    --all
    --branches
    --tags
    --remotes
    --stdin
    --exclude-hidden=[fetch|receive|uploadpack]
    --quiet
  ordering output:
    --topo-order
    --date-order
    --reverse
  formatting output:
    --parents
    --children
    --objects | --objects-edge
    --disk-usage[=human]
    --unpacked
    --header | --pretty
    --[no-]object-names
    --abbrev=<n> | --no-abbrev
    --abbrev-commit
    --left-right
    --count
    -z
  special purpose:
    --bisect
    --bisect-vars
    --bisect-all";

pub(super) fn usage_error() -> Result<ExitStatus> {
    use std::io::Write;
    writeln!(std::io::stderr().lock(), "{USAGE}").map_err(output_error)?;
    Ok(ExitStatus::Usage)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run_with_boundary(ctx, args, None)
}

pub(super) fn run_with_boundary(
    ctx: &mut Context<'_>,
    args: &[OsString],
    shallow: Option<&Path>,
) -> Result<ExitStatus> {
    crate::refs::default_config(ctx)?;
    let single = match args {
        [arg] => Some(arg.as_bytes()),
        _ => None,
    };
    let bound;
    let mut flags = preflight::Preflight::scan(args);
    let args = if flags.bind {
        bound = match bind_options(ctx, args) {
            Ok(args) => args,
            Err(err) => return crate::diff_tree::option_error(err),
        };
        flags = preflight::Preflight::scan(&bound);
        bound.as_slice()
    } else {
        args
    };
    if shallow.is_some() && (flags.connectivity || flags.incremental || flags.full || flags.bisect || flags.reflog) {
        return Err(Error::unsupported("alternate shallow file with special revision walk"));
    }
    if flags.reflog {
        return match ctx.repo.layout.format {
            Format::Sha1 => {
                crate::log::show_reflog(ctx, &*revision::display_refs::<Sha1>(&ctx.repo.layout)?, args, true)
            }
            Format::Sha256 => {
                crate::log::show_reflog(ctx, &*revision::display_refs::<Sha256>(&ctx.repo.layout)?, args, true)
            }
        };
    }
    if flags.graph && flags.no_walk {
        return Err(Error::invalid("options '--no-walk' and '--graph' cannot be used together"));
    }
    // Share log's graph renderer only for explicit revisions and display flags.
    if shallow.is_none()
        && flags.oneline
        && flags.graph
        && args.iter().any(|a| !a.as_bytes().starts_with(b"-"))
        && args.iter().all(|a| matches!(a.as_bytes(), b"--graph" | b"--oneline") || !a.as_bytes().starts_with(b"-"))
    {
        let mut display =
            vec!["--no-decorate".into(), "--no-notes".into(), "--no-show-signature".into(), "--no-color".into()];
        display.extend_from_slice(args);
        return crate::log::run(ctx, &display);
    }
    if flags.bisect {
        return match ctx.repo.layout.format {
            Format::Sha1 => bisection::run::<Sha1>(ctx, args),
            Format::Sha256 => bisection::run::<Sha256>(ctx, args),
        };
    }
    let incremental = flags.incremental;
    if incremental && flags.full {
        return Err(Error::unsupported("mixed connectivity modes"));
    }
    let physical = incremental || flags.full;
    let checking = physical || flags.quiet;
    let exclude_promisor = flags.exclude_promisor;
    if exclude_promisor && !flags.connectivity && flags.stdin {
        promisor::preflight(ctx, args)?;
    }
    if flags.connectivity {
        return match ctx.repo.layout.format {
            Format::Sha1 => connectivity::check::<Sha1>(ctx, args),
            Format::Sha256 => connectivity::check::<Sha256>(ctx, args),
        };
    }
    let bitmap = flags.bitmap;
    let test_bitmap = flags.test_bitmap;
    if let Some(format) = flags.bad_disk_format {
        return Err(Error::invalid(format!(
            "invalid value for '--disk-usage=<format>': '{}', the only allowed format is 'human'",
            String::from_utf8_lossy(format)
        )));
    }
    let disk_usage = flags.disk_usage;
    let mut fallback = None;
    let mut no_commit_header = false;
    if flags.boundary && flags.maximal {
        return Err(Error::invalid("options '--boundary' and '--maximal-only' cannot be used together"));
    }
    let mut quiet = false;
    let mut stdin = false;
    let mut input_paths = Vec::new();
    let mut input_args = 0..0;
    let mut expanded = Vec::new();
    // Expansion sets output modes; the walk parser fills the same listing.
    let mut list = Listing::default();
    let mut selection = None;
    let mut first_filter = None;
    let options = &args[..flags.end];
    for arg in if flags.filter { options } else { &[] } {
        if let Some(spec) = arg.as_bytes().strip_prefix(b"--filter=") {
            if selection.is_some() {
                if let Some(first) = first_filter.take() {
                    filter::trace_part(first);
                }
                filter::trace_part(spec);
            } else {
                first_filter = Some(spec);
            }
            selection.get_or_insert_with(filter::Rules::default).add(ctx, spec)?;
        } else if arg == "--no-filter" {
            selection = None;
        }
    }
    let filtered = selection.is_some();
    let filter_provided = flags.filter_provided;
    let print_omitted = flags.print_omitted;
    let mut missing = objects::Missing::Error;
    let missing_only = flags.missing_only;
    if missing_only && (disk_usage || flags.count) {
        let other = if flags.count { "--count" } else { "--disk-usage" };
        return Err(Error::invalid(format!("options '--missing-only' and '{other}' cannot be used together")));
    }
    if filtered && !flags.objects && !flags.edges {
        return Err(Error::invalid("object filtering requires --objects"));
    }
    let header = flags.header;
    let parents = flags.parents;
    let timestamp = flags.timestamp;
    let children = flags.children;
    if children && parents {
        return Err(Error::invalid("options '--parents' and '--children' cannot be used together"));
    }
    let mut abbrev_commit = false;
    let mut date = None;
    let mut encoding = None;
    let mut colour = None;
    let mut abbrev = None;
    let mut query = crate::log::MessageQuery::default();
    let args = if flags.special {
        let mut words = options.iter();
        while let Some(arg) = words.next() {
            match arg.as_bytes() {
                _ if query.option(arg.as_bytes()) => (),
                b"--pretty" => list.pretty = Some(crate::pretty::Format::default()),
                value
                    if let Some(style) =
                        value.strip_prefix(b"--pretty=").or_else(|| value.strip_prefix(b"--format=")) =>
                {
                    let mut format = crate::pretty::Format::default();
                    format.select(&ctx.repo.config, style)?;
                    if format.custom().is_some() {
                        format.source_disabled = true;
                        format.notes_disabled = true;
                    } else if !matches!(
                        format.style.as_slice(),
                        b"oneline"
                            | b"short"
                            | b"raw"
                            | b"medium"
                            | b"full"
                            | b"fuller"
                            | b"reference"
                            | b"email"
                            | b"mboxrd"
                    ) {
                        return Err(Error::unsupported("rev-list pretty style"));
                    }
                    list.pretty = Some(format);
                }
                value if let Some(mode) = value.strip_prefix(b"--date=") => {
                    crate::diff_tree::date_mode(mode)?;
                    date = Some(mode);
                }
                b"-z" => list.nul = true,
                b"--oneline" => {
                    abbrev_commit = true;
                    list.pretty = Some(crate::pretty::Format { style: b"oneline".to_vec(), ..Default::default() });
                }
                b"--in-commit-order" => list.in_order = true,
                b"--verify-objects" => list.verify = true,
                b"--unpacked" => list.unpacked = true,
                b"--no-kept-objects" => list.exclude_kept = true,
                b"--boundary" => list.boundary = true,
                b"--simplify-by-decoration" => list.simplify_by_decoration = true,
                b"--cherry-pick" => list.cherry_pick = true,
                b"--cherry-mark" => list.cherry_mark = true,
                b"--left-only" | b"--right-only" | b"--cherry" => {
                    let left = arg == "--left-only";
                    if list.only_left.replace(left).is_some_and(|prior| prior != left) {
                        return Err(Error::invalid("incompatible side selection"));
                    }
                    if arg == "--cherry" {
                        list.cherry_mark = true;
                        expanded.push("--no-merges".into());
                    }
                }
                b"--default" => {
                    fallback = Some(words.next().ok_or_else(|| Error::invalid("missing default revision"))?.as_bytes())
                }
                b"--stdin" => {
                    if stdin {
                        return Err(Error::invalid("duplicate --stdin"));
                    }
                    if flags.ignore_missing && (!flags.objects || checking || exclude_promisor) {
                        return Err(Error::refused("rev-list --ignore-missing with stdin traversal"));
                    }
                    stdin = true;
                    let start = expanded.len();
                    input_paths = input::read(ctx, &mut expanded)?;
                    input_args = start..expanded.len();
                }
                b"--header" | b"--parents" | b"--timestamp" | b"--children" | b"--filter-provided-objects" => (),
                b"--use-bitmap-index" | b"--test-bitmap" | b"--disk-usage" | b"--disk-usage=human" => (),
                // rev-list verifies explicit pretty atoms only, not log's signature report.
                b"--show-signature" | b"--no-show-signature" | b"--no-notes" | b"--no-standard-notes" => (),
                value if let Some(name) = value.strip_prefix(b"--encoding=") => encoding = Some(name),
                b"--no-commit-header" => no_commit_header = true,
                b"--commit-header" => no_commit_header = false,
                b"--color" | b"--color=always" => colour = Some(true),
                b"--no-color" | b"--color=never" => colour = Some(false),
                b"--abbrev-commit" => abbrev_commit = true,
                b"--no-abbrev-commit" => abbrev_commit = false,
                b"--no-abbrev" => abbrev = Some(usize::MAX),
                b"--abbrev" => abbrev = None,
                value if let Some(width) = value.strip_prefix(b"--abbrev=") => {
                    abbrev = Some(revision::abbreviation_value(width).max(4) as usize);
                }
                b"--missing-only" | b"--exclude-promisor-objects" => (),
                b"--missing=error" => missing = objects::Missing::Error,
                b"--missing=allow-any" => missing = objects::Missing::Allow,
                b"--missing=allow-promisor" => missing = objects::Missing::Promisor,
                b"--missing=print" => missing = objects::Missing::Print,
                b"--missing=print-info" => missing = objects::Missing::Info,
                b"--no-filter" | b"--filter-print-omitted" => (),
                arg if arg.starts_with(b"--filter=") => (),
                b"--quiet" | b"--no-quiet" => quiet = arg == "--quiet",
                value if let Some(title) = value.strip_prefix(b"--progress=") => list.progress = Some(title),
                b"--connectivity-check=full" | b"--connectivity-check=incremental" => (),
                _ => expanded.push(arg.clone()),
            }
        }
        expanded.extend_from_slice(&args[flags.end..]);
        input::append_paths(&mut expanded, &input_paths);
        expanded.as_slice()
    } else {
        args
    };
    let Some(explicit) = flags.explicit_paths(args) else { return usage_error() };
    list.explicit_paths = explicit;
    list.parse_args(ctx, args, !flags.objects && !flags.edges && !list.verify && !physical, input_args)?;
    if list.patterns.as_ref().is_some_and(|spec| spec.needs_attributes() && spec.has_object_mode()) {
        return Err(Error::unsupported("object-mode pathspec in rev-list history"));
    }
    if list.graph {
        if list.walk.reverse {
            return Err(Error::invalid("options '--reverse' and '--graph' cannot be used together"));
        }
        if list.walk.order == Order::Default {
            list.walk.order = Order::Topo;
        }
        list.walk.rewrite_parents = true;
        list.graph_colour = colour;
    }
    list.walk.simplify_merges |= list.simplify_by_decoration;
    if list.revs.is_empty()
        && let Some(name) = fallback
    {
        list.revs.push(name);
    }
    list.search = query.compile(ctx, false)?;
    if let Some(fmt) = &mut list.pretty {
        // rev-list owns the row prefix, even for built-in pretty formats.
        fmt.body_only = true;
        fmt.tabs = Some(0);
        fmt.date = date.unwrap_or_default().to_vec();
        list.no_commit_header = no_commit_header && fmt.custom().is_some();
        if let Some(enabled) = colour {
            fmt.colour = ctx.colour("diff")?.force(enabled);
        }
    } else if colour.is_some() && !list.graph {
        return Err(Error::unsupported("rev-list colour without pretty"));
    } else if bitmap && disk_usage && date.is_some() {
        return Err(Error::unsupported("rev-list date with bitmap disk usage"));
    }
    // A limited non-count walk cannot use Git's bitmap traversal. Disk
    // usage and counting have separate bitmap paths, so leave those guarded.
    let bitmap_search =
        bitmap && list.search.is_some() && (list.walk.max_count.is_none() || list.count || disk_usage || incremental);
    if (list.search.is_some() || list.pretty.is_some()) && (list.verify || test_bitmap || bitmap_search) {
        return Err(Error::unsupported("modified message or pretty walk"));
    }
    list.objects |= list.verify;
    if list.graph
        && (list.count
            || disk_usage
            || bitmap
            || test_bitmap
            || list.nul
            || missing != objects::Missing::Error
            || list.search.is_some()
            || physical
            || exclude_promisor
            || children
            || quiet
            || list.boundary)
    {
        return Err(Error::unsupported("rev-list graph with this traversal or output mode"));
    }
    list.exclude_kept &= !list.unpacked;
    list.unpacked |= list.exclude_kept;
    if list.unpacked && (list.walk.max_count.is_some() || list.walk.skip != 0 || children || list.no_walk.is_some()) {
        return Err(Error::unsupported("limited unpacked revision walk"));
    }
    if list.verify && (bitmap || test_bitmap || missing != objects::Missing::Error || filtered) {
        return Err(Error::unsupported("filtered object verification"));
    }
    list.in_order &= list.objects && !list.count;
    if list.cherry_mark && list.cherry_pick {
        return Err(Error::invalid("incompatible cherry options"));
    }
    if list.marked()
        && (list.edge_hint
            || list.objects && filtered
            || list.unpacked
            || test_bitmap
            || disk_usage && bitmap
            || physical
                && (list.search.is_some()
                    || list.pretty.is_some()
                    || header
                    || quiet && !list.count
                    || abbrev_commit
                    || timestamp))
    {
        return Err(Error::unsupported("marked revision output with modified walk"));
    }
    if list.nul
        && (header
            || timestamp
            || list.pretty.is_some()
            || bitmap
            || list.sides
            || list.cherry_mark
            || list.edge_hint
            || disk_usage)
    {
        return Err(Error::invalid("-z option used with unsupported option"));
    }
    if list.edge_hint && (bitmap || test_bitmap || incremental || missing != objects::Missing::Error) {
        return Err(Error::unsupported("edge hints with bitmap, incremental or missing object traversal"));
    }
    if list.edge_hint && list.simplify_by_decoration {
        return Err(Error::unsupported("edge hints with decoration simplification"));
    }
    if test_bitmap && (list.revs.len() != 1 || list.has_paths()) {
        return Err(Error::invalid("you must specify exactly one commit to test"));
    }
    if disk_usage && list.count && bitmap {
        return Err(Error::unsupported("combined bitmap count and disk usage"));
    }
    list.test_bitmap = test_bitmap;
    list.objects |= test_bitmap;
    list.disk_usage = disk_usage;
    list.human = flags.human;
    list.bitmap = bitmap
        && list.search.is_none()
        && !print_omitted
        && selection.as_ref().is_none_or(filter::Rules::bitmap)
        && !list.revs.contains(&b"--indexed-objects".as_slice())
        && !disk_usage
        && !list.sides
        && !list.marked()
        && !list.has_paths()
        && list.walk == Options::default()
        && !list.in_order
        && list.no_walk.is_none();
    if test_bitmap && (header || parents || children || abbrev_commit)
        || (list.bitmap || test_bitmap) && (missing != objects::Missing::Error || list.sides || quiet)
        || disk_usage && missing != objects::Missing::Error
    {
        return Err(Error::unsupported("modified bitmap or disk usage walk"));
    }
    // An object walk needs no tips. A hex path after -- is never a fetch request.
    let empty_objects = list.objects
        && !checking
        && !stdin
        && !list.verify
        && fallback.is_none()
        && (!list.has_paths() || args.iter().any(|a| a == "--"))
        && list.revs.iter().all(|&arg| arg == b"--ignore-missing");
    if empty_objects {
        list.revs.clear();
    } else if list.revs.contains(&b"--ignore-missing".as_slice()) {
        list.ignore_missing_input = list.objects && stdin && !exclude_promisor;
        if incremental || checking || !list.ignore_missing_input && (list.objects && !exclude_promisor || stdin) {
            return Err(Error::refused("rev-list --ignore-missing with object, connectivity or stdin traversal"));
        }
        if list.revs.iter().all(|&arg| arg == b"--ignore-missing") {
            return usage_error();
        }
    }
    if (header || parents) && incremental {
        return Err(Error::refused("rev-list --header or --parents with incremental connectivity"));
    }
    if children && list.walk.simplify_merges {
        return Err(Error::invalid("options '--parents' and '--children' cannot be used together"));
    }
    if children && incremental {
        return Err(Error::unsupported("rev-list --children with incremental connectivity"));
    }
    list.children = children;
    list.walk.rewrite_parents = parents || children && list.has_paths();
    list.parents = parents;
    if timestamp && test_bitmap {
        return Err(Error::unsupported("timestamp with alternate revision output"));
    }
    list.timestamp = timestamp;
    list.abbrev_commit = abbrev_commit;
    list.abbrev = abbrev;
    if header || list.pretty.is_some() {
        let config = &ctx.repo.config;
        let encoding = encoding
            .or_else(|| config.get("i18n.logoutputencoding"))
            .or_else(|| config.get("i18n.commitencoding"))
            .unwrap_or(b"UTF-8");
        list.header = Some(crate::log::Encoding::parse(encoding)?);
    }
    if exclude_promisor && missing != objects::Missing::Error {
        return Err(Error::invalid("options '--exclude_promisor_objects' and '--missing' cannot be used together"));
    }
    if missing_only && !matches!(missing, objects::Missing::Print | objects::Missing::Info) {
        return Err(Error::invalid("--missing-only requires --missing=print or --missing=print-info"));
    }
    list.missing_only = missing_only;
    list.quiet = quiet || missing_only;
    list.selection = selection;
    list.filter_provided = filter_provided;
    list.print_omitted = print_omitted;
    let preselect_missing = missing == objects::Missing::Print
        && !list.objects
        && !physical
        && !list.unpacked
        && !list.count
        && !children
        && !list.sides;
    if missing != objects::Missing::Error
        && !preselect_missing
        && (list.sides
            || list.has_paths()
            || (list.walk.order != Order::Default || children) && (list.header.is_some() || list.unpacked)
            || !list.objects
                && (physical || list.cherry_pick || list.cherry_mark || list.only_left.is_some() || list.boundary))
    {
        return Err(Error::unsupported("missing object walk options"));
    }
    if exclude_promisor {
        if bitmap
            || test_bitmap
            || disk_usage
            || incremental
            || list.verify
            || list.unpacked
            || list.cherry_pick
            || list.cherry_mark
            || list.only_left.is_some()
            || list.walk.ancestry_path
            || list.walk.simplify_merges
        {
            return Err(Error::unsupported("modified promisor exclusion walk"));
        }
        list.exclude_promisor = true;
        missing = objects::Missing::Promisor;
    }
    list.missing = missing;
    list.fetch_missing = missing == objects::Missing::Error
        && !checking
        && list.objects
        && !filtered
        && !list.has_paths()
        && crate::fsck::has_promisor(ctx)?;
    if list.revs.is_empty() && !stdin && !empty_objects {
        return usage_error();
    }
    match ctx.repo.layout.format {
        Format::Sha1 => show::<Sha1>(ctx, list, checking, physical, incremental, single, shallow),
        Format::Sha256 => show::<Sha256>(ctx, list, checking, physical, incremental, single, shallow),
    }
}

fn show<H: HashKind>(
    ctx: &mut Context<'_>,
    mut list: Listing<'_>,
    checking: bool,
    physical: bool,
    incremental: bool,
    single: Option<&[u8]>,
    shallow: Option<&Path>,
) -> Result<ExitStatus> {
    let mut store =
        if checking || list.ignore_missing_input { ctx.objects::<H>()? } else { ctx.display_objects::<H>()? };
    // Explicit --missing=error fetches tree contents later, after parsing.
    // Physical connectivity walks must never install a pack.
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
    let boundary = list.exclude_promisor.then(|| promisor::Boundary::load(ctx, &store)).transpose()?;
    let mut overrides = if checking { ranges::replacements(ctx)? } else { ranges::display_overrides(ctx)? };
    if let Some(path) = shallow {
        ranges::read_grafts(ctx, &mut overrides)?;
        if !path.as_os_str().is_empty() {
            ranges::read_shallow_from(&ctx.cwd.join(path), &mut overrides)?;
        }
    } else {
        ranges::read_ancestry(ctx, &mut overrides)?;
    }
    let attribute_index = list.attribute_index::<H>(ctx)?;
    let attribute_repo = attribute_index.as_ref().map(|_| ctx.repo.query_copy());
    let mut history = ranges::history_with_overrides(ctx, &store, overrides)?;
    // Display-only object listings need the commit's tree, not its body.
    // Explicit verification and graph paranoia still read stored objects.
    let graph_rows = (boundary.is_some()
        || (list.missing != objects::Missing::Error || list.objects && !list.verify) && list.header.is_none())
        && !checking
        && history.graph().is_some()
        && !ctx
            .repo
            .local_env("GIT_COMMIT_GRAPH_PARANOIA")
            .map(|v| fori_repo::config_boolean(Some(v.as_bytes())))
            .transpose()?
            .unwrap_or(false);
    if let Some(boundary) = &boundary {
        boundary.tips(&store, &mut list.revs, &list.input_revs)?;
        history.stop_at(graph_rows, |id| {
            use fori_history::WalkBoundary;
            if boundary.contains(&id) {
                return Ok(WalkBoundary::Packed);
            }
            if objects::present(&store, &id)? {
                return Ok(WalkBoundary::Follow);
            }
            if boundary.promised(&store, &id)? {
                return Ok(WalkBoundary::Missing);
            }
            Err(Error::invalid(format!("bad object {id}")))
        });
    }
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
    let mut range = if !checking {
        ranges::Range::display()
    } else if !physical {
        ranges::Range::quiet()
    } else {
        ranges::Range::default()
    };
    if list.simplify_by_decoration {
        let labels = crate::log::revision_labels(ctx, &store, &Default::default(), false, None)?;
        history.simplify_by_decoration(labels.into_keys());
    }
    let filtered = list.selection.is_some();
    let mut report = missing::Report::new(ctx, &list, graph_rows)?;
    let mut objects = if list.objects {
        list.filter(&mut history, &store);
        Some(objects::Objects::prepare(
            ctx,
            &store,
            &mut list,
            &mut range,
            &mut history,
            boundary.as_ref(),
            std::mem::take(&mut report),
        )?)
    } else {
        let mut ignore_missing = false;
        for (index, &arg) in list.revs.iter().enumerate() {
            if arg == b"--indexed-objects" {
                continue;
            }
            if arg == b"--ignore-missing" {
                ignore_missing = true;
                continue;
            }
            // Exempt absent explicit IDs only; resolve names and walk their
            // ancestry normally, so corrupt or dangling refs still fail.
            if ignore_missing
                && let Some(id) = fori_core::Id::<H>::from_hex(arg.strip_prefix(b"^").unwrap_or(arg))
                && !store.contains(&id)?
            {
                continue;
            }
            if range.exclusions.incompatible(arg) {
                return usage_error();
            }
            if list.missing != objects::Missing::Error && !list.exclude_promisor {
                let mut buf = Vec::new();
                let mut add = |range: &mut ranges::Range<H>, id, negative| -> Result<()> {
                    match ranges::peel(&store, id, &mut buf) {
                        Ok(commit) => range.side(negative).extend(commit),
                        Err(err) if report.cached_tip(&history, id, &err)? => range.side(negative).push(id),
                        Err(err) => {
                            report.missing_tip(err, id, range.inverted() ^ negative)?;
                        }
                    }
                    Ok(())
                };
                if arg.starts_with(b"-") {
                    if range.group(ctx, arg, |range, id, _| add(range, id, false))? {
                        continue;
                    }
                } else {
                    let name = arg.strip_prefix(b"^").unwrap_or(arg);
                    if ranges::dots(name).is_none() && !name.iter().any(|b| matches!(b, b'^' | b'~' | b':')) {
                        let rev = if checking {
                            revision::resolve_as(ctx, name, revision::ambiguity::Hint::Committish, false)
                        } else {
                            revision::display_commit(ctx, name, &store)
                        }
                        .map_err(|err| list.range_error(index, arg, err))?;
                        add(&mut range, rev.id, name != arg)?;
                        continue;
                    }
                }
            }
            if list.patterns.is_some() || list.quiet {
                range.add(ctx, &store, &mut history, arg)
            } else {
                range.add_display_tip(ctx, &store, &mut history, arg)
            }
            .map_err(|err| list.range_error(index, arg, err))?;
        }
        None
    };
    let index = if list.bitmap && history.allows_bitmap() || list.test_bitmap {
        let test = if list.test_bitmap {
            let [tip] = range.tips.as_slice() else { return Err(Error::invalid("expected one commit")) };
            Some(*tip)
        } else {
            None
        };
        let direct = match range.tips.as_slice() {
            [id, rest @ ..]
                if rest.iter().all(|other| other == id)
                    && range.negative.is_empty()
                    && !filtered
                    && !list.unpacked
                    && objects.as_ref().is_none_or(|o| o.commits_only()) =>
            {
                Some(*id)
            }
            _ => None,
        };
        let use_midx = ctx.repo.config.boolean("core.multipackindex", true)?;
        let read_ridx = std::env::var_os("GIT_TEST_MIDX_READ_RIDX")
            .map(|value| fori_repo::config_boolean(Some(value.as_bytes())))
            .transpose()?
            .unwrap_or(true);
        let frontier = list.count
            && list.objects
            && !list.quiet
            && !filtered
            && !list.unpacked
            && range.negative.is_empty()
            && test.is_none();
        let index = match fori_history::Bitmap::open(&store, test.or(direct), use_midx, read_ridx, frontier) {
            Ok(index) => index,
            Err(e) if test.is_none() => {
                eprintln!("error: {e}");
                None
            }
            Err(e) => return Err(e),
        };
        if let Some(index) = &index {
            if let Some(tip) = test {
                if !index.indexed() {
                    return Err(Error::invalid(format!("commit '{tip}' doesn't have an indexed bitmap")));
                }
            } else if index.indexed() {
                fori_core::trace::number("bitmap", "bitmap/hits", 1);
                if list.count {
                    ctx.line(index.count(list.objects)?.to_string().as_bytes())?;
                } else {
                    for id in index.reachable(list.objects)? {
                        ctx.line(id.hex().as_bytes())?;
                    }
                }
                return Ok(ExitStatus::Success);
            } else if frontier && let Some(o) = &mut objects {
                let mut trees = Vec::new();
                let commits = index.fill(&range.tips, &store, &mut trees, |id, kind| o.covered(id, kind))?;
                o.roots.extend(trees);
                let count = commits + o.finish(&store, ctx, !checking)?;
                ctx.line(count.to_string().as_bytes())?;
                return Ok(ExitStatus::Success);
            }
        }
        if test.is_some() && index.is_none() {
            return Err(Error::invalid("failed to load bitmap indexes"));
        }
        index
    } else {
        None
    };
    if !list.disk_usage
        && range.negative.is_empty()
        && list.progress.is_none()
        && list.unrestricted_count(index.is_some())
    {
        let history = if !checking && !list.verify { history.for_display() } else { history };
        let total = history.count_reachable(&range.tips, &range.negative)?;
        ctx.line(total.to_string().as_bytes())?;
        return Ok(ExitStatus::Success);
    }
    let count_rows = list.count && !list.verify && !checking;
    let graph = if list.graph {
        let paint = list.graph_colour.map_or_else(|| ctx.colour("diff").map(|c| c.enabled()), Ok)?;
        Some(crate::log::graph::Graph::new(&Default::default(), paint, ctx.repo.config.get("log.graphcolors")))
    } else {
        None
    };
    let attributes = attribute_repo.as_ref().zip(attribute_index.as_ref());
    let output = WalkOutput { objects, report, index, graph_rows, filtered, count_rows, attributes, graph };
    render(ctx, list, &store, history, range, output)
}

struct WalkOutput<'p, 's, H: HashKind> {
    objects: Option<objects::Objects<'p, H>>,
    report: missing::Report<H>,
    index: Option<fori_history::Bitmap<H>>,
    graph_rows: bool,
    filtered: bool,
    count_rows: bool,
    attributes: Option<(&'s fori_repo::Repository, &'s crate::stage::Snapshot<H>)>,
    graph: Option<crate::log::graph::Graph<H>>,
}

// Keep walk pages, formatting and side bookkeeping off the count-only stack.
fn render<'s, H: HashKind>(
    ctx: &mut Context<'_>,
    mut list: Listing<'_>,
    store: &'s fori_odb::ObjectStore<H>,
    mut history: fori_history::History<'s, H>,
    range: ranges::Range<H>,
    output: WalkOutput<'_, 's, H>,
) -> Result<ExitStatus> {
    let WalkOutput { mut objects, mut report, index, graph_rows, filtered, count_rows, attributes, mut graph } = output;
    let started = list.progress.map(|_| std::time::Instant::now());
    let mut traversed = 0usize;
    let collect = index.is_some() || list.disk_usage;
    let mut ids = Vec::new();
    if collect
        && (!list.count || list.disk_usage)
        && let Some(o) = &mut objects
    {
        o.ids = Some(Vec::new());
    }
    let mut left = HashSet::new();
    let marked = list.marked();
    let collected_selection = list.missing == objects::Missing::Print
        && (list.has_paths() || marked || list.walk.simplify_merges)
        && !list.objects
        && !list.children;
    list.walk.discard_parents = !marked && !collected_selection && graph.is_none();
    let custom_mark =
        !list.count && !list.quiet && list.pretty.as_ref().is_some_and(|fmt| fmt.requests(|s| s.starts_with(b"m")));
    if (marked || list.sides || custom_mark) && !range.left.is_empty() {
        let boundary_sides = list.boundary && list.count && list.sides;
        let mut walk = history.excluding(
            &range.left,
            &range.negative,
            Options { first_parent: list.walk.first_parent, rewrite_parents: boundary_sides, ..Default::default() },
        )?;
        // SYMMETRIC_LEFT reaches the immediate parents of a left commit,
        // including an excluded merge base, but does not propagate past it.
        let mut parents = Vec::new();
        if boundary_sides {
            left.extend(&range.left);
        }
        while let Some(id) = walk.next() {
            let id = id?;
            left.insert(id);
            if boundary_sides {
                walk.rewritten_parents(id, &mut parents)?;
                left.extend(parents.iter().take(if list.walk.first_parent { 1 } else { usize::MAX }));
            }
        }
    }
    let mut total = 0usize;
    let mut left_count = 0usize;
    list.bind_anchors(ctx, store, &mut history)?;
    if !range.negative.is_empty() {
        list.walk.start_order = range.pending.iter().map(|&id| history.position(id)).collect::<Result<_>>()?;
    }
    if list.children && list.no_walk.is_some() && range.negative.is_empty() {
        // Git returns before path simplification in a limited no-walk. The
        // object visitor keeps its own pathspec for trees below these tips.
        list.walk.paths.clear();
        list.walk.rewrite_parents = false;
    } else if !list.objects {
        if let Some((repo, index)) = attributes {
            if (list.cherry_mark || list.cherry_pick) && !range.left.is_empty() {
                return Err(Error::unsupported("cherry comparison with attribute pathspec"));
            }
            list.filter_log(&mut history, store, repo, Some(index))?;
        } else {
            list.filter(&mut history, store);
        }
    }
    let first_parent = list.walk.first_parent;
    let visible = if graph.is_some() && (!range.negative.is_empty() || list.has_paths()) {
        let mut full = list.walk.clone();
        full.skip = 0;
        full.max_count = None;
        Some(history.excluding(&range.tips, &range.negative, full)?.collect::<Result<HashSet<_>>>()?)
    } else {
        None
    };
    let mut graph_row = Vec::new();
    let mut graph_parents = Vec::new();
    let mut marks = marks::Marks::default();
    let minimum = if list.abbrev_commit {
        match list.abbrev {
            Some(width) => width,
            None => revision::minimum(&ctx.repo.config, store)?,
        }
    } else {
        usize::MAX
    };
    let search = !marked && list.search.is_some();
    let (mut skip, mut remaining) = if search {
        (std::mem::take(&mut list.walk.skip), list.walk.max_count.take().unwrap_or(usize::MAX))
    } else {
        (0, usize::MAX)
    };
    let collect_gaps = list.missing != objects::Missing::Error && !list.exclude_promisor;
    // A reverse search must finish matching before it can publish even one row.
    let reverse_selected =
        (skip != 0 || remaining != usize::MAX || search && collect_gaps) && std::mem::take(&mut list.walk.reverse);
    let tips_only = list.no_walk.filter(|_| range.negative.is_empty());
    let ordered = collect_gaps && !collected_selection && tips_only.is_none() && list.walk.order != Order::Default;
    let prewalk = ordered || collect_gaps && !collected_selection && list.children;
    let mut reverse_missing = !prewalk && list.walk.reverse && list.missing == objects::Missing::Promisor;
    let rewrite = list.walk.rewrite_parents;
    let missing_selection = |err: Error| {
        if collected_selection && matches!(err.reason(), fori_core::Reason::Missing(_)) {
            Error::unsupported("missing parents or trees in a selected revision walk")
        } else {
            err
        }
    };
    let mut walk = if marked {
        let Some(walk) =
            marks::select(ctx, store, &mut history, &mut list, &range, &left, &mut marks).map_err(missing_selection)?
        else {
            return Ok(ExitStatus::Success);
        };
        walk
    } else if ordered {
        if !graph_rows && history.graph().is_some() {
            return Err(Error::unsupported("ordered missing walk with physical graph checks"));
        }
        history.ordered_with_gaps(&range.tips, &range.negative, list.walk, list.children)?
    } else if let Some(sorted) = tips_only {
        history.tip_walk(&range.tips, list.walk, sorted).map_err(missing_selection)?
    } else if collect_gaps || list.objects {
        history.excluding_full(&range.tips, &range.negative, list.walk).map_err(missing_selection)?
    } else {
        history.excluding(&range.tips, &range.negative, list.walk)?
    };
    if collected_selection && !marked {
        // Do not publish a prefix before discovering that the selection needs absent ancestry.
        let mut selected = (&mut walk).collect::<Result<Vec<_>>>().map_err(missing_selection)?;
        selected.reverse();
        walk.output_selected(selected);
    } else if collect_gaps && !ordered && !collected_selection {
        walk.collect_missing_parents(graph_rows)?;
    }
    if !marked && list.children && (collect_gaps || !list.count && !list.quiet) {
        walk.prepare_children()?;
    }
    // Git transfers the pre-sort missing set to the report before showing commits.
    // In print modes selected gaps then appear as ordinary IDs as well.
    let gaps = prewalk && !walk.missing_parents().is_empty();
    if gaps {
        let out = objects.as_mut().map_or(&mut report, |o| &mut o.report);
        for &id in walk.missing_parents() {
            out.record_tip(id);
        }
    }
    if let Some(o) = &objects {
        for id in &o.edges {
            writeln!(ctx.out, "-{id}").map_err(output_error)?;
        }
    }
    let mut page = fori_history::Page::default();
    let mut abbreviations = store.abbreviation_reader();
    let mut widths = Vec::new();
    let mut bytes = Vec::new();
    let mut packs =
        if list.unpacked { objects::packs(store, list.exclude_kept.then_some("keep"))? } else { Vec::new() };
    // Kept packs suppress commit roots, not shared trees reached from other commits.
    if let Some(o) = &mut objects
        && !list.exclude_kept
    {
        o.packs = std::mem::take(&mut packs);
    }
    let mut limit = if list.count && !list.unpacked && list.search.is_none() && !gaps { 256 } else { 1 };
    let mut grep_line = Vec::new();
    let mut plain = crate::pretty::Format::default();
    let mut labels = std::collections::HashMap::new();
    let mut description = None;
    if !list.count
        && !list.quiet
        && let Some(fmt) = &mut list.pretty
    {
        if fmt.mapped_identities() {
            fmt.map.load(ctx)?;
        }
        if fmt.decorations() {
            labels = crate::log::revision_labels(ctx, store, fmt, true, None)?;
        }
        if let Some(pattern) = fmt.custom() {
            description = crate::describe::Description::prepare(ctx, store, pattern)?;
        }
    }
    if list.header.is_some() && list.pretty.is_none() {
        // --header is the raw body with a NUL terminator, not --pretty's prefix.
        plain.style = b"raw".to_vec();
        plain.body_only = true;
    }
    let message_error = |err: Error| {
        if search
            && collect_gaps
            && let fori_core::Reason::Missing(id) = err.reason()
        {
            return Error::invalid(format!("cannot read commit object {id}"));
        }
        err
    };
    if reverse_selected && let Some(search) = list.search.take() {
        walk.reverse_matching(skip, remaining, |raw| {
            search.matches(raw, fori_history::Commit::<H>::parse(raw)?.message(), &plain, &mut grep_line)
        })
        .map_err(message_error)?;
    }
    let short = match (&list.pretty, list.abbrev) {
        (None, _) => 0,
        (_, Some(n)) => n.min(H::LEN * 2),
        _ => revision::minimum(&ctx.repo.config, store)?,
    };
    let mut rewritten = Vec::new();
    let verbose = list.header.is_some() || list.timestamp && !gaps && !(collect_gaps && graph_rows);
    // Counting needs the tree already recorded by the traversal, not the commit message.
    let need = if list.objects && !graph_rows && !gaps && !count_rows || verbose || list.search.is_some() {
        fori_history::Need::Bodies
    } else {
        fori_history::Need::Ids
    };
    let oneline = list.pretty.as_ref().is_some_and(|fmt| fmt.style == b"oneline");
    let mut formatted = Vec::new();
    let mut converted = Vec::new();
    let mut accepted = Vec::new();
    let parents = |objects: &mut Option<objects::Objects<'_, H>>,
                   report: &mut missing::Report<H>,
                   ids: &[fori_core::Id<H>]|
     -> Result<()> {
        for &id in ids {
            if search {
                return Err(Error::invalid(format!("cannot read commit object {id}")));
            }
            let out = match objects {
                Some(o) if !o.commit(id) => continue,
                Some(o) => &mut o.report,
                None => &mut *report,
            };
            out.link(store, id, fori_core::ObjectKind::Commit, &[])?;
        }
        Ok(())
    };
    let mut checked = if prewalk { walk.missing_parents().len() } else { 0 };
    if search && reverse_selected && !prewalk {
        parents(&mut objects, &mut report, walk.missing_parents())?;
    }
    while remaining != 0 && walk.read_page(need, limit, &mut page).map_err(message_error)? {
        let gap = gaps && page.ids().first().is_some_and(|&id| walk.ordered_gap(id));
        if gap && matches!(list.missing, objects::Missing::Allow | objects::Missing::Promisor) {
            parents(&mut objects, &mut report, page.ids())?;
            continue;
        }
        // Reverse walks discover absent ancestors before emitting their descendants.
        if std::mem::take(&mut reverse_missing) {
            parents(&mut objects, &mut report, walk.missing_parents())?;
            checked = walk.missing_parents().len();
        }
        if let Some(search) = &list.search {
            let (_, raw) = page.bodies().next().ok_or_else(|| Error::corrupt("missing commit body"))?;
            if !search.matches(raw, fori_history::Commit::<H>::parse(raw)?.message(), &plain, &mut grep_line)? {
                continue;
            }
            if skip != 0 {
                skip -= 1;
                continue;
            }
            remaining -= 1;
        }
        if list.unpacked
            && let Some(id) = page.ids().first()
        {
            let mut packed = false;
            for index in objects.as_ref().filter(|_| !list.exclude_kept).map_or(&packs, |o| &o.packs) {
                if index.find(id)?.is_some() {
                    packed = true;
                    break;
                }
            }
            if packed {
                continue;
            }
        }
        if !gap && let Some(o) = &mut objects {
            if need == fori_history::Need::Ids {
                for &id in page.ids() {
                    o.roots.push(walk.commit_tree(id)?);
                }
            }
            for (id, raw) in page.bodies() {
                if list.verify && fori_core::hash_object(fori_core::ObjectKind::Commit, raw)? != id {
                    return Err(Error::corrupt(format!("hash mismatch for commit {id}")));
                }
                o.roots.push(fori_history::Commit::<H>::parse(raw)?.tree);
            }
        }
        if !gaps && !list.in_order && !list.unpacked && list.search.is_none() {
            limit = 256;
        }
        let commits = if filtered && let Some(o) = &mut objects {
            accepted.clear();
            accepted.extend(page.ids().iter().copied().filter(|&id| o.commit(id)));
            accepted.as_slice()
        } else {
            page.ids()
        };
        if list.missing == objects::Missing::Promisor {
            objects.as_mut().map_or(&mut report, |o| &mut o.report).finish_commits(commits);
        }
        if started.is_some() {
            traversed = traversed.saturating_add(commits.len());
        }
        if collect && (!list.quiet || list.disk_usage) {
            ids.extend_from_slice(commits);
            continue;
        }
        if list.quiet {
            continue;
        }
        if list.count {
            total = total.saturating_add(commits.len());
            if list.sides {
                left_count = left_count.saturating_add(commits.iter().filter(|&id| left.contains(id)).count());
            }
            continue;
        }
        bytes.clear();
        let mut bodies = page.bodies();
        if minimum < H::LEN * 2 {
            widths.resize(commits.len(), 0);
            abbreviations.widths(commits, minimum, &mut widths)?;
        }
        for (index, id) in commits.iter().enumerate() {
            let start = bytes.len();
            let mark = if marked {
                marks.prefixes.pop().ok_or_else(|| Error::corrupt("missing revision mark"))?
            } else if list.sides {
                if left.contains(id) { b'<' } else { b'>' }
            } else {
                0
            };
            let body = if verbose {
                // Object filters can discard rows in the middle of a page.
                let (_, raw) =
                    bodies.find(|(oid, _)| oid == id).ok_or_else(|| Error::corrupt("missing rev-list commit body"))?;
                let commit = fori_history::Commit::<H>::parse(raw)?;
                Some((raw, commit))
            } else {
                None
            };
            let untouched = mark == b'-' && walk.unparsed_boundary(*id);
            if list.timestamp {
                let time = match &body {
                    _ if untouched => 0,
                    Some((_, commit)) => commit.time,
                    None if gap => 0,
                    None => walk.commit_row(*id)?.time,
                };
                bytes.extend_from_slice(time.to_string().as_bytes());
                bytes.push(b' ');
            }
            if !list.no_commit_header {
                if list.pretty.is_some() && !oneline {
                    bytes.extend_from_slice(b"commit ");
                }
                if mark != 0 && !list.nul && graph.is_none() {
                    bytes.push(mark);
                }
                let hex = id.hex();
                let raw = hex.as_bytes();
                let width = widths.get(index).copied().unwrap_or(raw.len());
                bytes.extend_from_slice(raw.get(..width).ok_or_else(|| Error::invalid("invalid abbreviation length"))?);
            }
            if list.nul && mark == b'-' {
                bytes.extend_from_slice(b"\0boundary=yes");
            }
            if list.children || !gap && list.parents {
                if list.children {
                    walk.child_ids(*id, &mut rewritten)?;
                } else if mark == b'-' {
                    walk.boundary_row(*id, &mut rewritten)?;
                } else {
                    walk.rewritten_parents(*id, &mut rewritten)?;
                }
                for related in &rewritten {
                    bytes.push(b' ');
                    bytes.extend_from_slice(related.hex().as_bytes());
                }
            }
            if !list.no_commit_header {
                bytes.push(if oneline {
                    b' '
                } else if list.nul {
                    0
                } else {
                    b'\n'
                });
            }
            if let Some((raw, commit)) = body
                && let Some(codec) = &list.header
            {
                // pretty.c uses the side even without a --left-right prefix.
                if custom_mark && let Some(fmt) = &mut list.pretty {
                    fmt.mark = Some(match mark {
                        b'=' | b'-' => mark,
                        _ if left.contains(id) => b'<',
                        _ => b'>',
                    });
                }
                if let Some(description) = &mut description
                    && let Some(fmt) = &mut list.pretty
                {
                    description.render(store, *id, fmt.description.get_or_insert_with(Vec::new))?;
                }
                let fmt = list.pretty.as_ref().unwrap_or(&plain);
                let encoding = commit.encoding();
                let mut fields = crate::log::signatures::Fields::new(ctx, raw);
                let custom = fmt.custom().is_some();
                let raw = codec.pretty_input(custom, encoding, raw, &mut converted)?;
                let entry = crate::pretty::Entry {
                    id: *id,
                    raw,
                    encoding,
                    commit: fori_history::Commit::<H>::parse(raw)?,
                    store,
                    minimum: short,
                    width: None,
                    refs: labels.get(id).map(Vec::as_slice).unwrap_or_default(),
                    notes: &[],
                };
                // Format modifiers must not trim the prefix or a preceding record.
                formatted.clear();
                // --children shows direct edges in the prefix, but %P still
                // describes parents after path simplification.
                if list.children && rewrite && !untouched {
                    walk.rewritten_parents(*id, &mut rewritten)?;
                }
                if let Err(error) = entry.render_fields(
                    fmt,
                    &mut formatted,
                    if rewrite && !untouched { Some(rewritten.as_slice()) } else { walk.graft_parents(*id) },
                    Some(&mut fields),
                    None,
                ) {
                    // Git emits the commit prefix before verifying the pretty fields.
                    ctx.out.write_all(&bytes).map_err(output_error)?;
                    return Err(error);
                }
                if custom {
                    codec.recode_pretty(&mut formatted, 0);
                }
                if oneline || !formatted.is_empty() {
                    bytes.extend_from_slice(&formatted);
                    bytes.push(if list.pretty.is_some() { b'\n' } else { 0 });
                }
            }
            if let Some(graph) = &mut graph {
                if !walk.boundary_parents(*id, &mut graph_parents)? {
                    walk.commit_edges(*id, &mut graph_parents)?;
                }
                if first_parent {
                    graph_parents.truncate(1);
                }
                graph_parents.retain(|p| {
                    visible.as_ref().is_none_or(|ids| ids.contains(p))
                        && list.only_left.is_none_or(|side| left.contains(p) == side)
                });
                if let Some(next) = commits.get(index + 1) {
                    graph.peek(*next, false);
                }
                graph_row.clear();
                graph.draw(
                    *id,
                    &graph_parents,
                    if mark == 0 { b'*' } else { mark },
                    b"",
                    Some(&bytes[start..]),
                    &mut graph_row,
                )?;
                bytes.truncate(start);
                bytes.extend_from_slice(&graph_row);
            }
        }
        ctx.out.write_all(&bytes).map_err(output_error)?;
        if list.in_order
            && let Some(o) = &mut objects
        {
            o.finish(store, ctx, false)?;
        }
    }
    if let Some(error) = marks.deferred {
        return Err(error);
    }
    if list.count && index.is_some() {
        total = ids.len();
    }
    parents(&mut objects, &mut report, &walk.missing_parents()[checked..])?;
    if let Some(mut o) = objects {
        o.validated_literal_trees.extend(walk.take_validated_literal_trees());
        let count = o.finish(store, ctx, count_rows)?;
        traversed = traversed.saturating_add(count);
        o.print_omitted(ctx)?;
        if list.verify {
            o.verify(store)?;
        }
        if let Some(extra) = o.ids {
            ids.extend(extra);
        }
        if !list.quiet {
            total = total.saturating_add(count);
        }
        report = o.report;
    }
    report.print(ctx)?;
    if let Some(index) = index.filter(|_| !list.count || list.test_bitmap) {
        index.finish(&mut ids, store)?;
        if list.test_bitmap {
            eprintln!("OK!");
        } else {
            for id in ids {
                ctx.line(id.hex().as_bytes())?;
            }
        }
    } else if list.disk_usage {
        let mut size = 0u64;
        for id in ids {
            size = size.checked_add(store.storage(&id)?.0).ok_or_else(|| Error::corrupt("disk usage overflow"))?;
        }
        let text = if list.human { crate::count_objects::human(size.into()) } else { size.to_string() };
        if list.count {
            // Disk usage suppresses the normal counting callback.
            ctx.line(if list.cherry_mark { b"0\t0" } else { b"0" })?;
        }
        ctx.line(text.as_bytes())?;
    } else if list.count {
        if list.sides {
            write!(ctx.out, "{left_count}\t").map_err(output_error)?;
        }
        writeln!(ctx.out, "{}", total.saturating_sub(left_count)).map_err(output_error)?;
    }
    if let (Some(title), Some(started)) = (list.progress, started)
        && traversed != 0
        && started.elapsed().as_secs()
            >= std::env::var("GIT_PROGRESS_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(1)
    {
        let mut err = std::io::stderr().lock();
        err.write_all(title).map_err(output_error)?;
        writeln!(err, ": {traversed}, done.").map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}
