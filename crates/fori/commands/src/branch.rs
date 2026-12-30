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
    pub(crate) columns: Option<crate::column::Mode>,
}

impl List {
    // Check after filter resolution: --no-points-at clears selection, not earlier errors.
    pub(super) fn check_action<H: HashKind>(
        &self,
        ctx: &mut Context<'_>,
        filtered: bool,
    ) -> Result<Option<ExitStatus>> {
        let list = self.list || filtered || self.forked.is_some();
        if self.current {
            if list {
                return usage_error().map(Some);
            }
            let name = revision::head::<H>(&ctx.repo.layout)?.name;
            if let Some(branch) = name.strip_prefix(b"refs/heads/") {
                ctx.line(branch)?;
            }
            return Ok(Some(ExitStatus::Success));
        }
        if !self.patterns.is_empty() && !list {
            return Err(Error::unsupported("branch creation"));
        }
        Ok(None)
    }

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

    pub(crate) fn needs_commit(&self) -> bool {
        self.verbose != 0
    }

    pub(crate) fn minimum(&self) -> Option<usize> {
        if self.custom { None } else { self.abbrev }
    }

    fn fork<H: HashKind>(
        &mut self,
        config: &fori_repo::Config,
        store: &dyn RefStore<H>,
        specs: &[&[u8]],
        tracking: &[for_each_ref::tracking::Tracking<'_>],
    ) -> Result<()> {
        let mut exact = std::collections::BTreeSet::new();
        let mut patterns = Vec::new();
        for &spec in specs {
            if spec.iter().any(|b| b"*?[\\".contains(b)) {
                patterns.push(Pattern::new(spec, true, false));
            } else if let Some(name) = for_each_ref::tracking::dwim_target(config, store, spec)?
                && (name.starts_with(b"refs/heads/") || name.starts_with(b"refs/remotes/"))
            {
                exact.insert(name);
            } else {
                return Err(Error::invalid(format!(
                    "'{}' is not a valid branch or pattern",
                    String::from_utf8_lossy(spec)
                )));
            }
        }
        let allowed = self.forked.get_or_insert_default();
        for t in tracking {
            let short = t
                .target
                .strip_prefix(b"refs/remotes/")
                .or_else(|| t.target.strip_prefix(b"refs/heads/"))
                .unwrap_or(&t.target);
            if exact.contains(&t.target) || (!short.is_empty() && patterns.iter().any(|p| p.matches(short))) {
                allowed.insert(t.branch.to_vec());
            }
        }
        Ok(())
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

fn column_option(arg: &[u8]) -> Option<&[u8]> {
    match arg {
        b"--column" => Some(b"always"),
        b"--no-column" => Some(b"never"),
        _ => arg.strip_prefix(b"--column="),
    }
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
    // Resolve prefixes before routing. Values can themselves spell writer switches.
    let mut args = std::borrow::Cow::Borrowed(args);
    let mut positional = false;
    let mut listing = false;
    let mut action = false;
    let mut skip = false;
    for index in 0..args.len() {
        if skip {
            skip = false;
            continue;
        }
        let arg = args[index].as_bytes();
        if matches!(arg, b"--" | b"--end-of-options") {
            positional |= index + 1 < args.len();
            break;
        }
        let Some(long) = arg.strip_prefix(b"--") else {
            if let Some(flags) = arg.strip_prefix(b"-") {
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
                            action = true;
                            skip = i + 1 == flags.len();
                            break;
                        }
                        b't' => {
                            if change::short_track(&flags[i + 1..]).is_none() {
                                return change::invalid_track();
                            }
                            break;
                        }
                        b'd' | b'D' | b'm' | b'M' | b'c' | b'C' => action = true,
                        b'l' | b'a' | b'r' => listing = true,
                        b'v' | b'q' | b'f' | b'i' => (),
                        _ => {
                            eprintln!("error: unknown switch `{}'", char::from(flag));
                            return usage_error();
                        }
                    }
                }
            } else {
                positional = true;
            }
            continue;
        };
        let Some((name, enabled)) = long_option(long)? else { return usage_error() };
        let mut parts = long.splitn(2, |&c| c == b'=');
        let key = parts.next().unwrap_or_default();
        let value = parts.next();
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
        skip = takes_word && value.is_none();
        match name {
            b"delete"
            | b"move"
            | b"copy"
            | b"edit-description"
            | b"unset-upstream"
            | b"set-upstream-to"
            | b"delete-merged"
            | b"dry-run"
            | b"recurse-submodules" => action |= enabled,
            b"quiet" | b"verbose" | b"track" | b"force" | b"create-reflog" | b"set-upstream" | b"column" => (),
            _ => listing = true,
        }
        let neg = if enabled { "" } else { "no-" };
        if value.is_some() && !takes_word && !(enabled && matches!(name, b"track" | b"color" | b"abbrev" | b"column")) {
            eprintln!("error: option `{neg}{}' takes no value", String::from_utf8_lossy(name));
            return Ok(ExitStatus::Usage);
        }
        if name == b"track" && value.is_some_and(|v| !matches!(v, b"direct" | b"inherit")) {
            return change::invalid_track();
        }
        if key.len() != name.len() + neg.len() {
            let expanded = [b"--".as_slice(), neg.as_bytes(), name, &long[key.len()..]].concat();
            args.to_mut()[index] = std::os::unix::ffi::OsStringExt::from_vec(expanded);
        }
    }
    if action || positional && !listing {
        return change::run(ctx, &args, columns);
    }
    list(ctx, &args, columns, forwarded)
}

fn list(
    ctx: &mut Context<'_>,
    args: &[OsString],
    mut columns: crate::refs::Columns,
    mut forwarded: Vec<OsString>,
) -> Result<ExitStatus> {
    let mut opts = List { colour: ctx.colour("branch")?, ..Default::default() };
    let mut forks = Vec::new();
    let mut patterns = Vec::new();
    let mut ignore_case = false;
    let mut args = args.iter();
    let mut options = true;
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        if !options || !bytes.starts_with(b"-") {
            patterns.push(bytes);
            continue;
        }
        let mut parts = bytes.splitn(2, |&b| b == b'=');
        let key = parts.next().unwrap_or_default();
        let value = parts.next();
        match bytes {
            b"--" | b"--end-of-options" => options = false,
            b"--show-current" | b"--no-show-current" => opts.current = bytes == b"--show-current",
            b"--list" | b"--no-list" => opts.list = bytes == b"--list",
            b"--no-sort" | b"--no-points-at" | b"--omit-empty" | b"--no-omit-empty" => forwarded.push(arg.clone()),
            b"--no-format" => {
                opts.custom = false;
                forwarded.push(arg.clone());
            }
            b"--ignore-case" | b"--no-ignore-case" => ignore_case = bytes == b"--ignore-case",
            b"--quiet"
            | b"--track"
            | b"--no-track"
            | b"--track=direct"
            | b"--track=inherit"
            | b"--force"
            | b"--create-reflog"
            | b"--set-upstream"
            | b"--no-quiet"
            | b"--no-force"
            | b"--no-create-reflog"
            | b"--no-recurse-submodules"
            | b"--no-dry-run"
            | b"--no-delete"
            | b"--no-move"
            | b"--no-copy"
            | b"--no-edit-description"
            | b"--no-set-upstream-to"
            | b"--no-set-upstream"
            | b"--no-unset-upstream" => (),
            b"--abbrev" => opts.abbrev = None,
            b"--no-abbrev" => opts.abbrev = Some(usize::MAX),
            _ if let Some(style) = column_option(bytes) => {
                if !columns.option(style) {
                    return Ok(ExitStatus::Usage);
                }
            }
            _ if key == b"--abbrev" => {
                let Some(width) = crate::show_ref::Abbrev::parse(value.unwrap_or_default()) else {
                    eprintln!("error: option `abbrev' expects a numerical value");
                    return Ok(ExitStatus::Usage);
                };
                opts.abbrev = width.minimum();
            }
            _ if key == b"--forked" => {
                let Some(value) = value.or_else(|| args.next().map(|a| a.as_bytes())) else {
                    eprintln!("error: option `forked' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                forks.push(value);
            }
            b"--all" => opts.scope = Scope::Both,
            b"--remotes" => opts.scope = Scope::Remote,
            b"--verbose" => opts.verbose = opts.verbose.saturating_add(1),
            b"--no-verbose" => opts.verbose = 0,
            b"--no-color" => opts.colour = opts.colour.force(false),
            _ if key == b"--color" => {
                opts.colour = match for_each_ref::colour_option(opts.colour, value.unwrap_or(b"always")) {
                    Ok(colour) => colour,
                    Err(message) => {
                        eprintln!("error: {message}");
                        return Ok(ExitStatus::Usage);
                    }
                };
            }
            _ if bytes.starts_with(b"--") => {
                let key = match key {
                    b"--with" => b"--contains".as_slice(),
                    b"--without" => b"--no-contains",
                    _ => key,
                };
                let required = match key {
                    b"--format" => {
                        opts.custom = true;
                        true
                    }
                    b"--sort" | b"--points-at" => true,
                    b"--merged" | b"--no-merged" | b"--contains" | b"--no-contains" => false,
                    _ => return Err(Error::unsupported("branch option")),
                };
                let value = match value.or_else(|| args.next().map(|a| a.as_bytes())) {
                    Some(value) => value,
                    None if !required => b"HEAD",
                    None => {
                        eprintln!(
                            "error: option `{}' requires a value",
                            String::from_utf8_lossy(key.strip_prefix(b"--").unwrap_or(key))
                        );
                        return Ok(ExitStatus::Usage);
                    }
                };
                forwarded.push(std::ffi::OsStr::from_bytes(key).to_owned());
                forwarded.push(std::ffi::OsStr::from_bytes(value).to_owned());
            }
            [b'-', flags @ ..] if !flags.is_empty() => {
                for flag in flags {
                    match flag {
                        b't' => break,
                        b'a' => opts.scope = Scope::Both,
                        b'r' => opts.scope = Scope::Remote,
                        b'v' => opts.verbose = opts.verbose.saturating_add(1),
                        b'l' => opts.list = true,
                        b'i' => ignore_case = true,
                        b'q' | b'f' => (),
                        _ => return Err(Error::unsupported("branch option")),
                    }
                }
            }
            _ => return Err(Error::unsupported("branch operation")),
        }
    }
    if !forks.is_empty() {
        fn select<H: HashKind>(ctx: &Context<'_>, opts: &mut List, forks: &[&[u8]]) -> Result<()> {
            let refs = revision::refs::<H>(&ctx.repo.layout)?;
            let tracking = for_each_ref::tracking::branches(&ctx.repo.config, &*refs)?;
            opts.fork(&ctx.repo.config, &*refs, forks, &tracking)
        }
        match ctx.repo.layout.format {
            Format::Sha1 => select::<Sha1>(ctx, &mut opts, &forks)?,
            Format::Sha256 => select::<Sha256>(ctx, &mut opts, &forks)?,
        }
    }
    if ignore_case {
        forwarded.push(OsString::from("--ignore-case"));
    }
    opts.patterns = patterns.into_iter().map(|p| Pattern::new(p, false, ignore_case)).collect();
    if opts.current {
        // Current-branch display validates filter targets, but never renders or sorts rows.
        forwarded.extend([OsString::from("--no-sort"), OsString::from("--no-format")]);
    }
    opts.columns = columns.finish((opts.verbose != 0).then_some("--verbose"))?;
    for_each_ref::branches(ctx, &forwarded, &opts)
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
