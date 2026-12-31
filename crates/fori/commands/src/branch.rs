//! A bare name without --list goes to the branch mutation driver.
pub(super) mod change;
use crate::{Context, ExitStatus, for_each_ref, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore};
use fori_repo::Pattern;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default, Clone, Copy, PartialEq)]
enum Scope {
    #[default]
    Local,
    Remote,
    Both,
}

#[derive(Default)]
pub(crate) struct List {
    pub(crate) colour: crate::colour::Palette,
    scope: Scope,
    list: bool,
    current: bool,
    patterns: Vec<Pattern>,
    verbose: u8,
    custom: bool,
    abbrev: Option<usize>,
    forked: Option<std::collections::BTreeSet<Vec<u8>>>,
    fork_warnings: std::collections::BTreeMap<Vec<u8>, Vec<Vec<u8>>>,
    pub(crate) warned: std::collections::BTreeSet<Vec<u8>>,
    pub(crate) columns: Option<crate::column::Mode>,
}

impl List {
    /// The built-in non-verbose format never asks for an ambiguous short
    /// refname, so it need not enumerate unrelated tags or remote branches.
    pub(crate) fn plain_prefix(&self) -> &'static [u8] {
        match (self.custom, self.verbose, self.scope) {
            (false, 0, Scope::Local) => b"refs/heads/",
            (false, 0, Scope::Remote) => b"refs/remotes/",
            _ => b"refs/",
        }
    }

    pub(crate) fn accepts(&self, name: &[u8]) -> bool {
        let short = if let Some(branch) = name.strip_prefix(b"refs/heads/") {
            if self.scope == Scope::Remote {
                return false;
            }
            branch
        } else if let Some(remote) = name.strip_prefix(b"refs/remotes/") {
            if self.scope == Scope::Local {
                return false;
            }
            remote
        } else if name == b"HEAD" && self.scope != Scope::Remote {
            name
        } else {
            return false;
        };
        if let Some(allowed) = &self.forked
            && (!name.starts_with(b"refs/heads/") || !allowed.contains(short))
        {
            return false;
        }
        self.patterns.is_empty() || self.patterns.iter().any(|p| p.matches(short))
    }

    // Git applies name patterns before it asks for the branch's upstream.
    pub(crate) fn fork_warnings(&self, short: &[u8]) -> Option<&[Vec<u8>]> {
        let warnings = self.fork_warnings.get(short)?;
        (self.scope != Scope::Remote && (self.patterns.is_empty() || self.patterns.iter().any(|p| p.matches(short))))
            .then_some(warnings)
    }

    pub(crate) fn needs_commit(&self) -> bool {
        self.verbose != 0
    }

    pub(crate) fn minimum(&self) -> Option<usize> {
        if self.custom { None } else { self.abbrev }
    }

    fn fork(&mut self, forks: &Forks<'_>, tracking: &[for_each_ref::tracking::Tracking<'_>]) {
        let allowed = self.forked.get_or_insert_default();
        for t in tracking {
            if !t.dangling.is_empty() {
                self.fork_warnings.insert(t.branch.to_vec(), t.dangling.clone());
            }
            let short = t
                .target
                .strip_prefix(b"refs/remotes/")
                .or_else(|| t.target.strip_prefix(b"refs/heads/"))
                .unwrap_or(&t.target);
            if forks.exact.contains(&t.target) || (!short.is_empty() && forks.patterns.iter().any(|p| p.matches(short)))
            {
                allowed.insert(t.branch.to_vec());
            }
        }
    }

    pub(crate) fn template(&self) -> Option<&'static [u8]> {
        if self.custom {
            return None;
        }
        Some(match self.verbose {
            0=>b"",
            1=>b"%(objectname:short) %(if)%(upstream:track)%(then)%(upstream:track) %(end)%(subject)",
            _=>b"%(objectname:short) %(if)%(HEAD)%(then)%(else)%(if)%(worktreepath)%(then)(%(worktreepath)) %(end)%(end)%(if)%(upstream)%(then)[%(upstream:short)%(if)%(upstream:track)%(then): %(upstream:track,nobracket)%(end)] %(end)%(subject)",
        })
    }

    fn display<'a>(&self, name: &'a [u8]) -> &'a [u8] {
        if let Some(short) = name.strip_prefix(b"refs/heads/") {
            return short;
        }
        let prefix = if self.scope == Scope::Both { b"refs/".as_slice() } else { b"refs/remotes/" };
        name.strip_prefix(prefix).unwrap_or(name)
    }

    pub(crate) fn width(&self, name: &[u8]) -> usize {
        if self.verbose == 0 || self.custom {
            return 0;
        }
        let bytes = self.display(name);
        std::str::from_utf8(bytes).map_or(bytes.len(), |s| s.chars().count())
    }

    pub(crate) fn upstream_colour(&self) -> Option<(&[u8], &[u8])> {
        (!self.custom && self.colour.enabled())
            .then(|| (self.colour.slot("upstream", b"\x1b[34m"), self.colour.slot("reset", b"\x1b[m")))
    }

    pub(crate) fn prefix(&self, name: &[u8], symref: &[u8], marker: u8, width: usize, out: &mut Vec<u8>) -> bool {
        if self.custom {
            return true;
        }
        out.extend_from_slice(&[marker, b' ']);
        if self.colour.enabled() {
            out.extend_from_slice(match marker {
                b'*' => self.colour.slot("current", b"\x1b[32m"),
                b'+' => self.colour.slot("worktree", b"\x1b[36m"),
                _ if name.starts_with(b"refs/remotes/") => self.colour.slot("remote", b"\x1b[31m"),
                _ => self.colour.slot("local", b""),
            });
        }
        out.extend_from_slice(self.display(name));
        if self.verbose != 0 {
            out.extend(std::iter::repeat_n(b' ', width.saturating_sub(self.width(name))));
        }
        out.extend_from_slice(self.colour.slot("reset", b"\x1b[m"));
        // Ref-filter renders the arrow with the same ambiguity rules as %(symref:short).
        if !symref.is_empty() && (self.verbose == 0 || name.starts_with(b"refs/remotes/")) {
            return false;
        }
        if self.verbose != 0 {
            out.push(b' ');
        }
        self.verbose != 0
    }
}

pub(super) fn usage(out: &mut dyn std::io::Write) -> Result<ExitStatus> {
    let synopsis = crate::help::reserved_usage(b"branch").ok_or_else(|| Error::invalid("missing branch usage"))?;
    writeln!(
        out,
        "{synopsis}\n
Generic options
    -v, --[no-]verbose    show hash and subject, give twice for upstream branch
    -q, --[no-]quiet      suppress informational messages
    -t, --[no-]track[=(direct|inherit)]
                          set branch tracking configuration
    -u, --[no-]set-upstream-to <upstream>
                          change the upstream info
    --[no-]unset-upstream unset the upstream info
    --[no-]color[=<when>] use colored output
    -r, --remotes         act on remote-tracking branches
    --contains <commit>   print only branches that contain the commit
    --no-contains <commit>
                          print only branches that don't contain the commit
    --[no-]abbrev[=<n>]   use <n> digits to display object names

Specific git-branch actions:
    -a, --all             list both remote-tracking and local branches
    -d, --[no-]delete     delete fully merged branch
    -D                    delete branch (even if not merged)
    -m, --[no-]move       move/rename a branch and its reflog
    -M                    move/rename a branch, even if target exists
    --[no-]omit-empty     do not output a newline after empty formatted refs
    -c, --[no-]copy       copy a branch and its reflog
    -C                    copy a branch, even if target exists
    -l, --[no-]list       list branch names
    --[no-]show-current   show current branch name
    --[no-]create-reflog  create the branch's reflog
    --[no-]edit-description
                          edit the description for the branch
    --delete-merged <pattern>
                          delete merged branches whose upstream matches <pattern> (repeatable)
    --[no-]dry-run        with --delete-merged, only print which branches would be deleted
    -f, --[no-]force      force creation, move/rename, deletion
    --merged <commit>     print only branches that are merged
    --no-merged <commit>  print only branches that are not merged
    --forked <branch>     print only branches whose upstream matches <branch> (repeatable)
    --[no-]column[=<style>]
                          list branches in columns
    --[no-]sort <key>     field name to sort on
    --[no-]points-at <object>
                          print only branches of the object
    -i, --[no-]ignore-case
                          sorting and filtering are case insensitive
    --[no-]recurse-submodules
                          recurse through submodules
    --[no-]format <format>
                          format to use for the output\n"
    )
    .map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

pub(crate) fn previous_index(input: &[u8]) -> Option<usize> {
    let digits = input.strip_prefix(b"@{-")?.strip_suffix(b"}")?;
    std::str::from_utf8(digits.trim_ascii_start()).ok()?.parse::<usize>().ok()?.checked_sub(1)
}

fn push_mark(input: &[u8]) -> Option<&[u8]> {
    let (branch, selector) = input.split_at(input.iter().rposition(|&b| b == b'@')?);
    (selector.eq_ignore_ascii_case(b"@{p}") || selector.eq_ignore_ascii_case(b"@{push}")).then_some(branch)
}

// A mark outside the requested namespace does not consume the operand.
// Git keeps looking with the rejected mark still part of the branch name.
fn branch_marks(input: &[u8]) -> impl Iterator<Item = (&[u8], bool, &[u8])> {
    input.iter().enumerate().take_while(|&(_, &c)| c != b':').filter_map(move |(i, &c)| {
        if c != b'@' {
            return None;
        }
        for (mark, push) in [(b"@{u}".as_slice(), false), (b"@{p}", true), (b"@{upstream}", false), (b"@{push}", true)]
        {
            if let Some((selector, suffix)) = input[i..].split_at_checked(mark.len())
                && selector.eq_ignore_ascii_case(mark)
            {
                return Some((&input[..i], push, suffix));
            }
        }
        None
    })
}

fn mark_branch<'a, H: HashKind>(store: &dyn RefStore<H>, name: &'a [u8]) -> Result<std::borrow::Cow<'a, [u8]>> {
    if !matches!(name, b"" | b"HEAD") {
        return Ok(std::borrow::Cow::Borrowed(name));
    }
    let head = store.resolve(RefName::new(b"HEAD")?)?;
    let branch =
        head.name.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("HEAD does not point to a branch"))?;
    Ok(std::borrow::Cow::Owned(branch.to_vec()))
}

pub(crate) fn mark_target<'a, 'b, H: HashKind>(
    mappings: &'b mut for_each_ref::Selectors<'a>,
    tracking: &'b [for_each_ref::tracking::Tracking<'a>],
    store: &dyn RefStore<H>,
    short: &[u8],
    push: bool,
) -> Result<&'b [u8]> {
    if let Some(row) = for_each_ref::tracking::find(tracking, short) {
        mappings.register(row.remote);
    }
    let upstream = || change::upstream_target(tracking, store, short);
    if push { mappings.target(short, upstream) } else { upstream() }
}

#[derive(Default)]
struct Forks<'a> {
    push: Option<for_each_ref::Selectors<'a>>,
    exact: std::collections::BTreeSet<Vec<u8>>,
    patterns: Vec<Pattern>,
}

impl<'a> Forks<'a> {
    fn add<H: HashKind>(
        &mut self,
        repo: &'a fori_repo::Repository,
        store: &dyn RefStore<H>,
        tracking: &[for_each_ref::tracking::Tracking<'a>],
        spec: &[u8],
        warned: Option<&mut std::collections::BTreeSet<Vec<u8>>>,
    ) -> Result<()> {
        if spec.iter().any(|b| b"*?[\\".contains(b)) {
            self.patterns.push(Pattern::new(spec, true, false));
            return Ok(());
        }
        let invalid =
            || Error::invalid(format!("'{}' is not a valid branch or pattern", String::from_utf8_lossy(spec)));
        // Substitute branch shorthand before DWIM: a literal refs/heads/@ is not HEAD.
        let mark = branch_marks(spec).next();
        let branch = mark.map_or(spec, |(name, _, _)| name);
        if branch.contains(&b':') {
            return Err(invalid());
        }
        let previous;
        let name = if branch == b"@" {
            b"HEAD".as_slice()
        } else if let Some(index) = previous_index(branch) {
            previous = crate::refs::previous_in(store, index)?.ok_or_else(invalid)?;
            &previous
        } else {
            branch
        };
        let name = if let Some((_, push, suffix)) = mark {
            let mappings = match &mut self.push {
                Some(mappings) => mappings,
                None => self.push.insert(for_each_ref::Selectors::read(repo)?),
            };
            let branch = if name == b"@" { b"HEAD" } else { name };
            let short = mark_branch(store, branch)?;
            // A selector consults its owner even if the listing later filters it out.
            if let Some(seen) = warned
                && let Some(row) = for_each_ref::tracking::find(tracking, &short)
            {
                row.warn_once(seen);
            }
            let target = mark_target(mappings, tracking, store, &short, push)?;
            if !suffix.is_empty() {
                return Err(invalid());
            }
            for_each_ref::tracking::short_name(store, target)?
        } else {
            name
        };
        let full = for_each_ref::tracking::dwim_target(&repo.config, store, name)?
            .filter(|name| name.starts_with(b"refs/heads/") || name.starts_with(b"refs/remotes/"))
            .ok_or_else(invalid)?;
        self.exact.insert(full);
        Ok(())
    }
}

fn usage_error() -> Result<ExitStatus> {
    usage(&mut std::io::stderr().lock())?;
    Ok(ExitStatus::Usage)
}

// Git reports the last two matching options in declaration order.
const FLAGS: &[&[u8]] = &[
    b"verbose",
    b"quiet",
    b"track",
    b"set-upstream",
    b"set-upstream-to",
    b"unset-upstream",
    b"color",
    b"remotes",
    b"contains",
    b"with",
    b"without",
    b"abbrev",
    b"all",
    b"delete",
    b"move",
    b"omit-empty",
    b"copy",
    b"list",
    b"show-current",
    b"create-reflog",
    b"edit-description",
    b"delete-merged",
    b"dry-run",
    b"force",
    b"merged",
    b"forked",
    b"column",
    b"sort",
    b"points-at",
    b"ignore-case",
    b"recurse-submodules",
    b"format",
];

fn negatable(key: &[u8]) -> bool {
    !matches!(key, b"remotes" | b"all" | b"with" | b"without" | b"delete-merged" | b"forked")
}

fn long_option(long: &[u8]) -> Result<Option<(&'static [u8], bool)>> {
    let key = long.split(|&c| c == b'=').next().unwrap_or_default();
    let negative = key.strip_prefix(b"no-");
    let prefix = negative.unwrap_or(key);
    // Exact matches such as --delete take priority over longer names.
    if let Some(&name) = FLAGS.iter().find(|&&name| name == prefix && (negative.is_none() || negatable(name))) {
        return Ok(Some((name, negative.is_none())));
    }
    if negative.is_some() {
        let names: Vec<_> = FLAGS.iter().copied().filter(|name| negatable(name)).collect();
        return crate::options::long_option(long, &names);
    }
    crate::options::long_option(long, FLAGS)
}

pub(super) fn colour_slot(slot: &[u8]) -> bool {
    matches!(slot, b"reset" | b"plain" | b"remote" | b"local" | b"current" | b"upstream" | b"worktree")
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut columns = crate::refs::Columns::default();
    let mut forwarded = Vec::new();
    for (index, (source, key, value)) in ctx.repo.config.entries().enumerate() {
        match key {
            b"column.ui" | b"column.branch" => columns.configure(ctx, index, source, key, value)?,
            b"branch.sort" => {
                let value = crate::refs::required(ctx, index, source, key, value)?;
                forwarded.push(OsString::from("--sort"));
                forwarded.push(std::ffi::OsStr::from_bytes(value).to_owned());
            }
            b"submodule.recurse" | b"submodule.propagatebranches" => {
                crate::transfer::config::boolean(key, value)?;
            }
            b"color.ui" | b"color.branch" => crate::refs::color_setting(key, value)?,
            _ if key.strip_prefix(b"color.branch.").is_some_and(colour_slot) => {
                let value = crate::refs::required(ctx, index, source, key, value)?;
                if crate::colour::parse(value).is_err() {
                    eprintln!("error: invalid color value: {}", String::from_utf8_lossy(value));
                    return Err(crate::refs::config_error(ctx, index, source, key));
                }
            }
            _ => crate::refs::default_entry(ctx, index, source, key, value)?,
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => parse::<Sha1>(ctx, args, columns, forwarded),
        Format::Sha256 => parse::<Sha256>(ctx, args, columns, forwarded),
    }
}

fn parse<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    mut columns: crate::refs::Columns,
    mut forwarded: Vec<OsString>,
) -> Result<ExitStatus> {
    use change::tracking::Mode;
    use for_each_ref::Test;
    let mut opts = List { colour: ctx.colour("branch")?, ..Default::default() };
    let mut write = change::Options::default();
    let mut filters = for_each_ref::RefFilters::<H>::default();
    let mut forks = Forks::default();
    let mut fork_refs = None;
    let mut ignore_case = false;
    let mut legacy = false;
    // Uppercase action bits survive both --no-force and the lowercase action reset.
    let (mut delete, mut rename, mut copy) = (false, false, false);
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        if matches!(arg, b"--" | b"--end-of-options") {
            write.names.extend(args);
            break;
        }
        let Some(long) = arg.strip_prefix(b"--") else {
            if let Some(flags) = arg.strip_prefix(b"-").filter(|flags| !flags.is_empty()) {
                if flags.len() >= 3
                    && !matches!(flags[0], b't' | b'u')
                    && (flags.starts_with(b"no-") || FLAGS.iter().any(|name| name.starts_with(flags)))
                {
                    eprintln!("error: did you mean `--{}` (with two dashes)?", String::from_utf8_lossy(flags));
                    return Ok(ExitStatus::Usage);
                }
                for (i, &flag) in flags.iter().enumerate() {
                    match flag {
                        b'h' => return usage(ctx.out),
                        b'u' => {
                            let target = if i + 1 == flags.len() { args.next() } else { Some(&flags[i + 1..]) };
                            let Some(target) = target else {
                                eprintln!("error: switch `u' requires a value");
                                return Ok(ExitStatus::Usage);
                            };
                            write.upstream = Some(target);
                            break;
                        }
                        b't' => {
                            let Some(mode) = change::short_track(&flags[i + 1..]) else {
                                return change::invalid_track();
                            };
                            write.track = mode;
                            legacy = false;
                            break;
                        }
                        b'd' => write.delete = true,
                        b'D' => delete = true,
                        b'm' => write.rename = true,
                        b'M' => rename = true,
                        b'c' => write.copy = true,
                        b'C' => copy = true,
                        b'l' => opts.list = true,
                        b'a' => opts.scope = Scope::Both,
                        b'r' => opts.scope = Scope::Remote,
                        b'v' => opts.verbose = opts.verbose.saturating_add(1),
                        b'q' => write.quiet = true,
                        b'f' => write.force = true,
                        b'i' => ignore_case = true,
                        _ => {
                            eprintln!("error: unknown switch `{}'", char::from(flag));
                            return usage_error();
                        }
                    }
                }
            } else {
                write.names.push(arg);
            }
            continue;
        };
        let Some((name, enabled)) = long_option(long)? else { return usage_error() };
        let value = long.splitn(2, |&c| c == b'=').nth(1);
        let takes_word = matches!(name, b"contains" | b"merged")
            || enabled
                && matches!(
                    name,
                    b"with"
                        | b"without"
                        | b"set-upstream-to"
                        | b"forked"
                        | b"delete-merged"
                        | b"format"
                        | b"sort"
                        | b"points-at"
                );
        let neg = if enabled { "" } else { "no-" };
        if value.is_some() && !takes_word && !(enabled && matches!(name, b"track" | b"color" | b"abbrev" | b"column")) {
            eprintln!("error: option `{neg}{}' takes no value", String::from_utf8_lossy(name));
            return Ok(ExitStatus::Usage);
        }
        let word = if takes_word {
            match value.or_else(|| args.next()) {
                Some(word) => word,
                None if matches!(name, b"contains" | b"merged" | b"with" | b"without") => b"HEAD",
                None => {
                    eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(name));
                    return Ok(ExitStatus::Usage);
                }
            }
        } else {
            b""
        };
        match name {
            b"show-current" => opts.current = enabled,
            b"list" => opts.list = enabled,
            b"ignore-case" => ignore_case = enabled,
            b"quiet" => write.quiet = enabled,
            b"force" => write.force = enabled,
            b"delete" => write.delete = enabled,
            b"copy" => write.copy = enabled,
            b"move" => write.rename = enabled,
            b"delete-merged" => write.merged.push(word),
            b"dry-run" => write.dry = enabled,
            b"edit-description" => write.describe = enabled,
            b"create-reflog" => write.log = enabled,
            b"set-upstream-to" => write.upstream = enabled.then_some(word),
            b"unset-upstream" => write.unset = enabled,
            b"set-upstream" => {
                legacy = enabled;
                write.track = Mode::None;
            }
            b"recurse-submodules" => write.recurse = Some(enabled),
            b"track" => {
                legacy = false;
                write.track = match (enabled, value) {
                    (false, _) => Mode::None,
                    (_, None | Some(b"direct")) => Mode::Direct,
                    (_, Some(b"inherit")) => Mode::Inherit,
                    _ => return change::invalid_track(),
                };
            }
            b"abbrev" if !enabled => opts.abbrev = Some(usize::MAX),
            b"abbrev" if value.is_none() => opts.abbrev = None,
            b"column" => {
                let style = if enabled { value.unwrap_or(b"always") } else { b"never" };
                if !columns.option(style) {
                    return Ok(ExitStatus::Usage);
                }
            }
            b"abbrev" => {
                let Some(width) = crate::show_ref::Abbrev::parse(value.unwrap_or_default()) else {
                    eprintln!("error: option `abbrev' expects a numerical value");
                    return Ok(ExitStatus::Usage);
                };
                opts.abbrev = width.minimum();
            }
            b"forked" => {
                if fork_refs.is_none() {
                    let refs = revision::refs::<H>(&ctx.repo.layout)?;
                    let tracking = for_each_ref::tracking::branches(&ctx.repo.config, &*refs)?;
                    fork_refs = Some((refs, tracking));
                }
                if let Some((refs, tracking)) = &fork_refs {
                    forks.add(&ctx.repo, &**refs, tracking, word, Some(&mut opts.warned))?;
                }
            }
            b"all" => opts.scope = Scope::Both,
            b"remotes" => opts.scope = Scope::Remote,
            b"verbose" => opts.verbose = if enabled { opts.verbose.saturating_add(1) } else { 0 },
            b"color" if !enabled => opts.colour = opts.colour.force(false),
            b"color" => {
                opts.colour = match for_each_ref::colour_option(opts.colour, value.unwrap_or(b"always")) {
                    Ok(colour) => colour,
                    Err(message) => {
                        eprintln!("error: {message}");
                        return Ok(ExitStatus::Usage);
                    }
                };
            }
            b"format" | b"sort" | b"omit-empty" => {
                if name == b"format" {
                    opts.custom = enabled;
                }
                forwarded.push(format!("--{neg}{}", String::from_utf8_lossy(name)).into());
                if takes_word {
                    forwarded.push(std::ffi::OsStr::from_bytes(word).to_owned());
                }
            }
            b"points-at" if !enabled => filters.points.clear(),
            _ => {
                let test = match (name, enabled) {
                    (b"contains" | b"with", true) => Test::Contains,
                    (b"contains" | b"without", _) => Test::Missing,
                    (b"merged", true) => Test::Merged,
                    (b"merged", false) => Test::Unmerged,
                    (b"points-at", _) => Test::Point,
                    _ => return Err(Error::unsupported("branch option")),
                };
                if !filters.add(ctx, test, word)? {
                    return Ok(ExitStatus::Usage);
                }
            }
        }
    }
    if let Some((_, tracking)) = fork_refs {
        opts.fork(&forks, &tracking);
    }
    write.delete |= delete;
    write.rename |= rename;
    write.copy |= copy;
    write.force |= delete || rename || copy;
    let actions = write.actions();
    let listing = opts.list || opts.forked.is_some() || filters.list_option().is_some();
    if actions + usize::from(listing) + usize::from(opts.current) > 1 {
        return usage_error();
    }
    let create = actions == 0 && !listing && !opts.current && !write.names.is_empty();
    if write.dry && write.merged.is_empty() {
        return Err(Error::invalid("--dry-run requires --delete-merged"));
    }
    if write.recurse == Some(true) {
        if !ctx.repo.config.boolean("submodule.propagatebranches", false)? {
            return Err(Error::invalid(
                "branch with --recurse-submodules can only be used if submodule.propagateBranches is enabled",
            ));
        }
        if !create {
            return Err(Error::invalid("--recurse-submodules can only be used to create branches"));
        }
    }
    opts.columns = columns.finish((opts.verbose != 0).then_some("--verbose"))?;
    if create && opts.scope != Scope::Local {
        return Err(Error::invalid(
            "the -a, and -r, options to 'git branch' do not take a branch name.\nDid you mean to use: -a|-r --list <pattern>?",
        ));
    }
    if write.delete && opts.scope == Scope::Both && !write.names.is_empty() {
        return Err(Error::invalid("cannot use -a with -d"));
    }
    if create && legacy {
        return Err(Error::invalid(
            "the '--set-upstream' option is no longer supported. Please use '--track' or '--set-upstream-to' instead",
        ));
    }
    if create || actions != 0 {
        // Only ordinary deletion takes its namespace from the listing scope.
        write.remote = write.delete && opts.scope == Scope::Remote;
        return change::run::<H>(ctx, &write);
    }
    if opts.current {
        let name = revision::head::<H>(&ctx.repo.layout)?.name;
        if let Some(branch) = name.strip_prefix(b"refs/heads/") {
            ctx.line(branch)?;
        }
        return Ok(ExitStatus::Success);
    }
    if ignore_case {
        forwarded.push(OsString::from("--ignore-case"));
    }
    opts.patterns = write.names.into_iter().map(|p| Pattern::new(p, false, ignore_case)).collect();
    for_each_ref::branches(ctx, &forwarded, &opts, filters)
}

pub(crate) fn detached<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    head: Id<H>,
) -> Result<Vec<u8>> {
    let git = &ctx.repo.layout.git_dir;
    for (marker, source, action) in [
        ("rebase-apply", "rebase-apply/head-name", b"rebasing ".as_slice()),
        ("rebase-merge", "rebase-merge/head-name", b"rebasing "),
        ("BISECT_LOG", "BISECT_START", b"bisect started on "),
    ] {
        if !git.join(marker).exists() {
            continue;
        }
        let path = git.join(source);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io("read branch state", path, e)),
        };
        let name = bytes.trim_ascii_end();
        let mut label = b"(no branch, ".to_vec();
        label.extend_from_slice(action);
        let original = if name == b"detached HEAD" && marker.starts_with("rebase-") {
            crate::ranges::optional(&git.join(marker).join("orig-head"))?
        } else {
            Vec::new()
        };
        let original = Id::<H>::from_hex(original.trim_ascii_end());
        if let Some(id) = original.or_else(|| Id::<H>::from_hex(name)) {
            if original.is_some() {
                label.extend_from_slice(b"detached HEAD ");
            }
            label.extend_from_slice(revision::abbreviated(
                store,
                id,
                &id.hex(),
                revision::minimum(&ctx.repo.config, store)?,
            )?);
        } else if name.is_empty() {
            label.extend_from_slice(b"(null)");
        } else {
            label.extend_from_slice(name.strip_prefix(b"refs/heads/").unwrap_or(name));
        }
        label.push(b')');
        return Ok(label);
    }
    let log = refs.reflog(RefName::new(b"HEAD")?)?;
    for entry in log.entries().rev() {
        let Some(movement) = entry.message.strip_prefix(b"checkout: moving from ") else { continue };
        let Some(split) = movement.windows(4).position(|w| w == b" to ") else { continue };
        let Some(to) = movement.get(split.saturating_add(4)..) else { continue };
        let mut label =
            if entry.new == head { b"(HEAD detached at ".to_vec() } else { b"(HEAD detached from ".to_vec() };
        let mut named = false;
        if let Ok(rev) = revision::resolve::<H>(ctx, to)
            && let Some(name) = rev.name
            && name != b"HEAD"
            && (rev.id == entry.new
                || fori_history::peel(store, rev.id, fori_history::Peel::Tags, &mut Vec::new())?.0 == entry.new)
        {
            label.extend_from_slice(
                name.strip_prefix(b"refs/tags/").or_else(|| name.strip_prefix(b"refs/remotes/")).unwrap_or(&name),
            );
            named = true;
        }
        if !named {
            let hex = entry.new.hex();
            label.extend_from_slice(revision::abbreviated(
                store,
                entry.new,
                &hex,
                revision::minimum(&ctx.repo.config, store)?,
            )?);
        }
        label.push(b')');
        return Ok(label);
    }
    Ok(b"(no branch)".to_vec())
}
