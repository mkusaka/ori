use crate::{
    Context, ExitStatus, effects,
    transfer::{
        self,
        config::{self, Remote},
        map::{Entry, Listing, Plan, Tags},
        receive,
        refspec::Spec,
        updates::{self, Action, Decided, Publication, RemoteHead},
    },
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_net::{endpoint::Endpoint, process::Family};
use fori_refs::{Change, Edit, Follow, RefName};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    sync::{Arc, Mutex},
};

pub(crate) mod long;
use long::Command::Fetch;
pub(crate) mod submodules;
use submodules::Mode;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Integration {
    #[default]
    None,
    ProtectGitlinks,
    MergeGitlinks,
    Apply,
    Merge,
    Rebase,
}

// The publication lock also orders the receipt fragments of a grouped pull.
type Batch = Arc<Mutex<Option<Vec<u8>>>>;

#[derive(Clone, Default)]
struct Options {
    batch: Option<Batch>,
    no_auto_gc: bool,
    upload: Option<OsString>,
    family: Option<Family>,
    server: Vec<Vec<u8>>,
    recursion: Option<Mode>,
    integrate: Integration,
    strict_children: bool,
    default_mode: Option<Mode>,
    jobs: Option<usize>,
    restrict: Vec<Vec<u8>>,
    include: Vec<Vec<u8>>,
    prefix: Vec<u8>,
    depth: Option<fori_net::protocol::Depth>,
    atomic: bool,
    filter: Option<fori_net::protocol::BlobFilter>,
    no_filter: bool,
    auto_filter: bool,
    existing_promises: bool,
    write_graph: bool,
    refetch: bool,
    register: bool,
    keep: bool,
    dry_run: bool,
    tags: Tags,
    force: bool,
    skip_forced_check: bool,
    warn_forced: bool,
    prune: Option<bool>,
    prune_tags: Option<bool>,
    prefetch: bool,
    prefetch_explicit: bool,
    upstream_head: Option<Vec<u8>>,
    refmap: bool,
    empty_refmap: bool,
    porcelain: bool,
    compact: bool,
    quiet: bool,
    verbose: u8,
    progress: Option<bool>,
    no_head: bool,
    append: bool,
    no_recurse: bool,
    update_shallow: bool,
    update_head: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    for (source, key, value) in ctx.repo.config.entries() {
        config::check_branch_default(source, key, value)?;
    }
    if let Some(status) = long::completion(Fetch, ctx.out, args)? {
        return Ok(status);
    }
    execute(ctx, args, &action(b"fetch", args), false, Integration::None, None)
}

pub(crate) fn action(command: &[u8], args: &[OsString]) -> Vec<u8> {
    if let Some(action) = std::env::var_os("GIT_REFLOG_ACTION") {
        return action.as_bytes().to_vec();
    }
    let mut action = command.to_vec();
    for arg in args {
        action.push(b' ');
        let value = arg.as_bytes();
        if value.starts_with(b"http://") || value.starts_with(b"https://") {
            action.extend_from_slice(&transfer::anonymize(value));
        } else {
            action.extend_from_slice(value);
        }
    }
    action
}

pub(crate) fn preflight_recursion(ctx: &Context<'_>, requested: Option<bool>) -> Result<()> {
    let mut enabled = true; // On-demand unless disabled by configuration or options.
    for (_, key, value) in ctx.repo.config.entries() {
        match key {
            b"fetch.recursesubmodules" if value == Some(b"on-demand") => enabled = true,
            b"fetch.recursesubmodules" | b"submodule.recurse" => enabled = fori_repo::config_boolean(value)?,
            _ => (),
        }
    }
    if !requested.unwrap_or(enabled) || ctx.repo.layout.worktree.is_none() {
        return Ok(());
    }
    // A fetched commit can name a child absent from today's index. The
    // retained repository can still need an on-demand fetch in that case.
    let modules = ctx.repo.layout.common_dir.join("modules");
    if modules.try_exists().map_err(|e| Error::io("inspect", &modules, e))? {
        return Err(Error::unsupported("fetch with retained submodule repositories"));
    }
    use crate::submodule::children::require_unpopulated;
    let reason = "fetch with populated submodule";
    match ctx.repo.layout.format {
        Format::Sha1 => require_unpopulated::<Sha1>(ctx, reason),
        Format::Sha256 => require_unpopulated::<Sha256>(ctx, reason),
    }
}

#[derive(Default)]
pub(crate) struct PullFetch<H: HashKind> {
    pub(crate) deferred: Option<submodules::Pending<H>>,
    pub(crate) receipt: Option<Vec<u8>>,
}

pub(crate) fn run_as<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    action: &[u8],
    integrate: Integration,
    pull: &mut PullFetch<H>,
) -> Result<ExitStatus> {
    fori_core::trace::builtin("fetch", args);
    pull.receipt = Some(Vec::new());
    let opts = Options { integrate, strict_children: true, ..Default::default() };
    fori_core::trace::with_packet_identity("fetch", || execute_for(ctx, args, action, true, opts, pull))
}

fn execute(
    ctx: &mut Context<'_>,
    args: &[OsString],
    action: &[u8],
    inherited: bool,
    integrate: Integration,
    batch: Option<Batch>,
) -> Result<ExitStatus> {
    let opts = Options { integrate, batch, ..Default::default() };
    match ctx.repo.layout.format {
        Format::Sha1 => execute_for::<Sha1>(ctx, args, action, inherited, opts, &mut PullFetch::default()),
        Format::Sha256 => execute_for::<Sha256>(ctx, args, action, inherited, opts, &mut PullFetch::default()),
    }
}

fn execute_for<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    action: &[u8],
    inherited: bool,
    mut opts: Options,
    pull: &mut PullFetch<H>,
) -> Result<ExitStatus> {
    let mut probe = false;
    let mut set_upstream = false;
    let mut depth = None;
    let mut deepen = 0;
    let mut unshallow = false;
    let mut all = None;
    let mut many = false;
    let mut refmap = Vec::new();
    let mut write_graph = None;
    let mut show_forced = None;
    let mut stdin = false;
    let mut positional = Vec::new();
    let mut since = None;
    let mut exclusions = Vec::new();
    let mut options = true;
    use fori_net::protocol::Depth;
    let mut argv = args.iter().map(|s| s.as_bytes());
    let mut cluster: &[u8] = &[];
    loop {
        let (opt, enabled, value) = if cluster.is_empty() {
            let Some(arg) = argv.next() else { break };
            if !options || !arg.starts_with(b"-") || arg == b"-" {
                positional.push(arg);
                continue;
            }
            if matches!(arg, b"--" | b"--end-of-options") {
                options = false;
                continue;
            }
            if let Some(raw) = arg.strip_prefix(b"--") {
                // Pull has its own option namespace and must not inherit fetch-only abbreviations.
                let Some(flag) = long::parse(Fetch, raw, &mut argv, !opts.strict_children)? else {
                    return crate::help::usage_error(b"fetch");
                };
                (flag.name, flag.enabled, flag.value.unwrap_or_default())
            } else {
                cluster = &arg[1..];
                if long::short_typo(Fetch, cluster) {
                    return Ok(ExitStatus::Code(129));
                }
                continue;
            }
        } else {
            let (flag, tail) = cluster.split_at(1);
            cluster = tail;
            let value = if !matches!(flag, b"o" | b"j") {
                b"".as_slice()
            } else if !cluster.is_empty() {
                std::mem::take(&mut cluster)
            } else if let Some(value) = argv.next() {
                value
            } else {
                eprintln!("error: switch `{}' requires a value", char::from(flag[0]));
                return crate::help::usage_error(b"fetch");
            };
            (flag, true, value)
        };
        match opt {
            b"--depth" => depth = enabled.then_some(value),
            b"--unshallow" => unshallow = true,
            b"--shallow-since" => since = enabled.then_some(value),
            b"--shallow-exclude" if enabled => exclusions.push(value),
            b"--shallow-exclude" => exclusions.clear(),
            b"--refetch" => opts.refetch = true,
            b"--refmap" => {
                opts.empty_refmap = value.is_empty() && (!opts.refmap || opts.empty_refmap);
                opts.refmap = true;
                refmap.push(explicit_spec::<H>(value)?);
            }
            b"--server-option" if !enabled => opts.server.clear(),
            b"o" | b"--server-option" => opts.server.push(value.to_vec()),
            b"--jobs" if !enabled => opts.jobs = Some(0),
            b"--deepen" if !enabled => deepen = 0,
            b"j" | b"--jobs" | b"--deepen" => {
                let label = match opt {
                    b"j" => "switch `j'",
                    b"--jobs" => "option `jobs'",
                    _ => "option `deepen'",
                };
                let Ok(n) = fori_repo::config_integer(value) else {
                    let expected = if value.is_empty() {
                        "a numerical value"
                    } else {
                        "an integer value with an optional k/m/g suffix"
                    };
                    eprintln!("error: {label} expects {expected}");
                    return crate::help::usage_error(b"fetch");
                };
                let Ok(n) = i32::try_from(n) else {
                    eprintln!("error: value {n} for {label} not in range [-2147483648,2147483647]");
                    return crate::help::usage_error(b"fetch");
                };
                if opt == b"--deepen" {
                    deepen = n;
                } else {
                    opts.jobs = usize::try_from(n).ok();
                }
            }
            b"--upload-pack" => opts.upload = enabled.then(|| OsStr::from_bytes(value).to_owned()),
            b"--filter" if !enabled => {
                opts.filter = None;
                opts.no_filter = true;
                opts.auto_filter = false;
            }
            b"--filter" => {
                if opts.auto_filter || value == b"auto" && opts.filter.is_some() {
                    return Err(Error::invalid("an 'auto' filter is incompatible with any other filter"));
                }
                opts.auto_filter = value == b"auto";
                if !opts.auto_filter {
                    let next = receive::blob_filter(value)?;
                    opts.filter = Some(match opts.filter {
                        Some(filter) => filter.combine(next)?,
                        None => next,
                    });
                }
            }
            b"4" | b"--ipv4" => opts.family = Some(Family::V4),
            b"6" | b"--ipv6" => opts.family = Some(Family::V6),
            b"k" | b"--keep" => opts.keep = enabled,
            b"--prefetch" => opts.prefetch = enabled,
            b"--update-shallow" => opts.update_shallow = enabled,
            b"--update-head-ok" | b"u" => opts.update_head = enabled,
            b"--set-upstream" => set_upstream = enabled,
            b"--prune-tags" | b"P" => opts.prune_tags = Some(enabled),
            b"--atomic" => opts.atomic = enabled,
            b"--stdin" => stdin = enabled,
            b"--dry-run" => opts.dry_run = enabled,
            b"n" => opts.tags = Tags::None,
            b"--negotiate-only" => probe = enabled,
            b"--negotiation-include" if enabled => opts.include.push(value.to_vec()),
            b"--negotiation-include" => opts.include.clear(),
            b"--negotiation-restrict" | b"--negotiation-tip" if enabled => opts.restrict.push(value.to_vec()),
            b"--negotiation-restrict" | b"--negotiation-tip" => opts.restrict.clear(),
            b"--tags" | b"t" => opts.tags = if enabled { Tags::All } else { Tags::None },
            b"--force" | b"f" => opts.force = enabled,
            b"--prune" | b"p" => opts.prune = Some(enabled),
            b"--porcelain" => opts.porcelain = enabled,
            b"--append" | b"a" => opts.append = enabled,
            b"--write-fetch-head" => opts.no_head = !enabled,
            b"--all" => all = Some(enabled),
            b"m" | b"--multiple" => many = enabled,
            b"--show-forced-updates" => show_forced = Some(enabled),
            b"--write-commit-graph" => write_graph = Some(enabled),
            b"--auto-maintenance" | b"--auto-gc" => opts.no_auto_gc = !enabled,
            b"--recurse-submodules" => {
                opts.recursion = Some(if enabled { Mode::parse(Some(value))? } else { Mode::No })
            }
            b"--recurse-submodules-default" => {
                opts.default_mode = Some(if enabled { Mode::parse(Some(value))? } else { Mode::No })
            }
            b"--submodule-prefix" => opts.prefix = value.to_vec(),
            b"--progress" => opts.progress = Some(enabled),
            b"--verbose" | b"v" if enabled => {
                // transport_set_verbosity caps the direct request at three.
                opts.verbose = (opts.verbose + 1).min(3);
                opts.quiet = false;
            }
            b"--quiet" | b"q" | b"--verbose" => {
                opts.quiet = enabled;
                opts.verbose = 0;
            }
            [flag] if flag.is_ascii_graphic() && *flag != b'h' => {
                eprintln!("error: unknown switch `{}'", char::from(*flag));
                return crate::help::usage_error(b"fetch");
            }
            _ => return Err(Error::unsupported("fetch option")),
        }
    }
    if probe {
        if matches!(opts.recursion, Some(Mode::Yes | Mode::Demand)) {
            return Err(Error::invalid(
                "options '--negotiate-only' and '--recurse-submodules' cannot be used together",
            ));
        }
        if opts.integrate != Integration::None {
            return Err(Error::unsupported("combined negotiation-only options"));
        }
        opts.recursion = Some(Mode::No);
    }
    if opts.porcelain && matches!(opts.recursion, Some(Mode::Yes | Mode::Demand)) {
        return Err(Error::invalid("options '--porcelain' and '--recurse-submodules' cannot be used together"));
    }
    if deepen < 0 {
        return Err(Error::invalid("negative depth in --deepen is not supported"));
    }
    if deepen != 0 && depth.is_some() {
        return Err(Error::invalid("options '--deepen' and '--depth' cannot be used together"));
    }
    if unshallow {
        if depth.is_some() || deepen != 0 {
            return Err(Error::invalid("options '--depth' and '--unshallow' cannot be used together"));
        }
        // Reject before opening the service: a failed contact can clear FETCH_HEAD.
        if !ctx.repo.layout.common_dir.join("shallow").try_exists().map_err(|e| Error::io("stat", "shallow", e))? {
            return Err(Error::invalid("--unshallow on a complete repository does not make sense"));
        }
    }
    // Only the positive decimal prefix is checked before choosing a transport.
    if let Some(raw) = depth {
        let digits = depth_digits(raw);
        if !digits.iter().take_while(|c| c.is_ascii_digit()).any(|&c| c != b'0') {
            return Err(Error::invalid(format!("depth {} is not a positive number", String::from_utf8_lossy(raw))));
        }
    }
    let layout = &ctx.repo.layout;
    let config = &ctx.repo.config;
    opts.no_recurse = opts.recursion == Some(Mode::No) || opts.porcelain;
    opts.configure(config)?;
    opts.write_graph = write_graph.unwrap_or(config.boolean("fetch.writecommitgraph", false)?);
    if opts.append
        && !opts.dry_run
        && let Some(receipt) = &mut pull.receipt
    {
        // An append includes only the receipt that preceded this contact.
        match crate::bounded::fetch_head(ctx) {
            Ok(data) => *receipt = data,
            Err(error) if error.is_not_found() => (),
            Err(error) => return Err(error),
        }
    }
    // Even an empty remote group can truncate FETCH_HEAD before starting a transfer.
    transfer::negotiate::Algorithm::parse(ctx)?;
    // Validate once per dispatch, not once per candidate in the group preview.
    config::check_services(config, Some(layout))?;
    let head = crate::revision::head::<H>(layout)?.name;
    let resolve = |name| config::remote_for_head(config, Some((layout, &head)), name);
    let all = all.unwrap_or(positional.is_empty() && config.boolean("fetch.all", false)?);
    let group = |name: &[u8]| -> Result<Vec<&[u8]>> {
        let mut members = Vec::new();
        for (_, key, value) in config.entries() {
            if key.strip_prefix(b"remotes.") == Some(name) {
                let list = value.ok_or_else(|| {
                    Error::invalid(format!("missing value for 'remotes.{}'", String::from_utf8_lossy(name)))
                })?;
                members.extend(list.split(|b| matches!(b, b' ' | b'\t' | b'\n')).filter(|v| !v.is_empty()));
            }
        }
        Ok(members)
    };
    let mut selected_group = None;
    if !all
        && !many
        && let Some(name) = positional.first()
    {
        let members = group(name)?;
        if members.len() > 1 {
            if positional.len() != 1 {
                return Err(Error::invalid("fetching a group and specifying refspecs does not make sense"));
            }
            selected_group = Some(members);
            many = true;
        }
    }
    let missing_probe_remote = || Error::invalid("must supply remote when using --negotiate-only");
    if all || many && !positional.is_empty() {
        if all && !positional.is_empty() {
            return Err(Error::invalid(if positional.len() == 1 {
                "fetch --all does not take a repository argument"
            } else {
                "fetch --all does not make sense with refspecs"
            }));
        }
        let mut require_legacy = std::collections::BTreeSet::new();
        let mut selected = if all {
            config::fetch_all_names(config)?
        } else if let Some(members) = selected_group {
            members
        } else {
            let known = config::names(config);
            let mut selected = Vec::new();
            for name in positional.drain(..) {
                let members = group(name)?;
                if !members.is_empty() {
                    selected.extend(members);
                } else {
                    // Explicit --multiple operands must be configured remotes,
                    // including nicknames resolved from remotes/ or branches/.
                    if !known.contains(name) {
                        require_legacy.insert(name);
                    }
                    selected.push(name);
                }
            }
            selected
        };
        selected.dedup();
        let mut remotes = Vec::new();
        for name in selected {
            let remote = resolve(Some(name))?.ok_or_else(|| Error::invalid("no remote configured"))?;
            if require_legacy.contains(name) && !remote.configured(config) {
                return Err(Error::invalid(format!(
                    "no such remote or remote group: {}",
                    String::from_utf8_lossy(name)
                )));
            }
            if name.starts_with(b"-") {
                return Err(Error::invalid("invalid remote name"));
            }
            // Reject unsupported transports before fetch_many clears the shared receipt.
            let vcs = config::vcs_url(config, remote.name, &remote.url)?;
            let endpoint = transfer::check_remote_url(config, remote.name, vcs.as_deref().unwrap_or(&remote.url))?;
            if remote.service(config, b".uploadpack")?.is_some() {
                match endpoint {
                    Endpoint::Helper { .. } => return Err(Error::unsupported("custom service with remote helper")),
                    Endpoint::Http | Endpoint::Https => return Err(Error::unsupported("custom HTTP upload service")),
                    _ => (),
                }
            }
            if let Some(value) = remote.field(config, b".partialclonefilter")?.last()
                && *value != b"auto"
            {
                receive::blob_filter(value)?;
            }
            remotes.push(name);
        }
        if all && let [name] = remotes.as_slice() {
            positional.push(*name);
        } else if probe {
            // A probe never dispatches fetch_multiple or clears its shared receipt.
            return Err(missing_probe_remote());
        } else {
            let names: Vec<OsString> =
                remotes.iter().map(|name| std::ffi::OsStr::from_bytes(name).to_owned()).collect();
            // Multiple fetches reread config without forwarding the display override.
            forced_updates(config, &mut opts, None)?;
            if !opts.no_recurse {
                opts.recursion = opts.forward_recursion(config);
                opts.no_recurse = opts.recursion == Some(Mode::No);
            }
            return multiple(ctx, &opts, &names, stdin, inherited.then_some(action), &mut pull.receipt);
        }
    }
    let mut rest = positional.into_iter();
    let remote = match rest.next() {
        Some(b"") => None,
        other => resolve(other)?,
    };
    let Some(remote) = remote else {
        if probe {
            return Err(missing_probe_remote());
        }
        // No default remote: Git dispatches an empty fetch_multiple.
        forced_updates(config, &mut opts, show_forced)?;
        return multiple(ctx, &opts, &[], stdin, inherited.then_some(action), &mut pull.receipt);
    };
    // --all with one eligible remote and --multiple without operands both
    // use fetch_one. Only this path prepares the caller's transport options.
    if let Some(raw) = depth {
        opts.depth = Some(Depth::Absolute(fetch_depth(raw)?));
    } else if unshallow {
        opts.depth = Some(Depth::Unshallow);
    } else {
        opts.depth = std::num::NonZeroU32::new(deepen as u32).map(Depth::Relative);
    }
    if probe {
        opts.negotiation_defaults(config, &remote)?;
        if opts.restrict.is_empty() {
            return Err(Error::invalid("--negotiate-only needs one or more --negotiation-restrict=*"));
        }
        let tips: Vec<_> = opts.restrict.iter().map(Vec::as_slice).collect();
        let include: Vec<_> = opts.include.iter().map(Vec::as_slice).collect();
        let Some(output) = transfer::negotiate::only::<H>(ctx, &tips, &include, || opts.open_fetch(ctx, &remote))?
        else {
            return Ok(ExitStatus::Negative);
        };
        ctx.out.write_all(&output).map_err(crate::output_error)?;
        return Ok(ExitStatus::Success);
    }
    if since.is_some() || !exclusions.is_empty() {
        if opts.depth.is_some() {
            return Err(Error::invalid("incompatible depth options"));
        }
        opts.depth = Some(transfer::shallow::revisions(since, &exclusions)?);
    }
    forced_updates(config, &mut opts, show_forced)?;
    // Only a single-remote dispatch owns this request. Neither fetch_multiple
    // nor submodule workers inherit the caller's branch.
    opts.upstream_head = set_upstream.then_some(head);
    if set_upstream && !remote.configured(config) {
        // The upstream stores the original argument, not its insteadOf replacement.
        let sensitive = match Endpoint::parse_user(remote.name)? {
            Endpoint::Local(_) => false,
            Endpoint::External { .. } | Endpoint::Helper { .. } => true,
            _ => transfer::anonymize(remote.name) != remote.name || remote.name.contains(&b'?'),
        };
        if sensitive || remote.name.iter().any(u8::is_ascii_control) {
            return Err(Error::unsupported("setting upstream from a sensitive remote address"));
        }
    }
    remote_policy(ctx, &remote, &mut opts)?;
    // The two arguments `tag NAME` are one explicit, updating refspec.
    let mut expanded = Vec::new();
    let mut specs = if rest.as_slice().contains(&b"tag".as_slice()) {
        while let Some(arg) = rest.next() {
            expanded.push(if arg == b"tag" {
                let name = rest.next().ok_or_else(|| Error::invalid("You need to specify a tag name."))?;
                std::borrow::Cow::Owned([b"refs/tags/".as_slice(), name, b":refs/tags/", name].concat())
            } else {
                std::borrow::Cow::Borrowed(arg)
            });
        }
        expanded.iter().map(|s| explicit_spec::<H>(s)).collect::<Result<Vec<_>>>()?
    } else {
        rest.map(explicit_spec::<H>).collect::<Result<Vec<_>>>()?
    };
    let mut configured = if refmap.is_empty() {
        remote.field(config, b".fetch")?.into_iter().map(explicit_spec::<H>).collect::<Result<Vec<_>>>()?
    } else {
        refmap
    };
    // fetch_one adds the tag mapping before reading stdin. A named remote's
    // mapping is opportunistic with explicit input; a literal URL's is primary.
    if specs.is_empty() && opts.prune_tags == Some(true) {
        let tag = Spec::fetch(b"refs/tags/*:refs/tags/*")?;
        if !remote.configured(config) {
            specs.push(tag);
        } else if !opts.refmap {
            configured.push(tag);
        }
    }
    let mut input = Vec::new();
    if stdin {
        const LIMIT: u64 = 64 * 1024 * 1024;
        io::stdin().lock().take(LIMIT + 1).read_to_end(&mut input).map_err(|e| Error::io("read", "stdin", e))?;
        if input.len() as u64 > LIMIT {
            return Err(Error::unsupported("fetch refspec input over 64 MiB"));
        }
        // fetch_one uses strbuf_getline_lf: a blank record selects HEAD, whereas
        // no records can enable the remote's configured mappings and pruning.
        for line in input.split_inclusive(|&c| c == b'\n') {
            specs.push(explicit_spec::<H>(line.strip_suffix(b"\n").unwrap_or(line))?);
        }
    }
    let (explicit_maps, config_maps);
    if opts.prefetch {
        // do_fetch decides whether to follow HEAD before filtering refspecs.
        opts.prefetch_explicit = !specs.is_empty();
        explicit_maps = prefetch(&specs);
        specs = explicit_maps.iter().map(|v| explicit_spec::<H>(v)).collect::<Result<_>>()?;
        // Git filters remote.fetch, not the separate --refmap override.
        if !opts.refmap {
            config_maps = prefetch(&configured);
            configured = config_maps.iter().map(|v| explicit_spec::<H>(v)).collect::<Result<_>>()?;
        }
    }
    let maintenance = maintenance_options(ctx, &opts)?;
    let upload = opts.service(config, &remote)?;
    let server = transfer::server::Options::select(config, remote.name, &opts.server)?;
    let follow = opts.follow_head::<H>(ctx, &remote, &specs, &configured)?;
    let observed = updates::fetch_tracking(&*effects::refs::store::<H>(ctx)?, &specs, &configured, opts.tags)?;
    let Some(peer) = transfer::contact(
        config,
        transfer::setup_dir(&ctx.repo.layout, &ctx.cwd),
        (remote.name, &remote.url),
        upload,
        opts.family,
        None,
        transfer::Request::Fetch(
            transfer::Controls {
                verbose: opts.verbose,
                quiet: opts.quiet,
                progress: opts.progress,
                depth: opts.depth.as_ref(),
                atomic: false,
            },
            opts.tags.may_follow(&specs, &configured),
        ),
    )?
    else {
        let error = Error::invalid(transfer::INITIAL_CONTACT);
        return failed_transfer::<H>(ctx, &opts, error);
    };
    let mut peer = server.apply(peer)?;
    automatic_filter(config, &mut opts, &mut peer)?;
    let request = Request { action, opts, remote: &remote, specs, configured, observed, follow };
    let mut output = Vec::new();
    let status = fetch::<H>(ctx, request, peer, &mut output, pull)?;
    if pull.deferred.is_some() {
        return Ok(status);
    }
    ctx.out.write_all(&output).map_err(crate::output_error)?;
    if status == ExitStatus::Success {
        maintain(ctx, maintenance);
    }
    Ok(status)
}

fn automatic_filter(config: &fori_repo::Config, opts: &mut Options, peer: &mut transfer::source::Peer) -> Result<()> {
    if opts.auto_filter {
        let offered = match peer {
            transfer::source::Peer::Wire(wire) => transfer::promisor::negotiate(config, wire, None)?,
            _ => None,
        };
        opts.filter = Some(transfer::promisor::automatic(offered)?);
    }
    Ok(())
}

fn forced_updates(config: &fori_repo::Config, opts: &mut Options, show_forced: Option<bool>) -> Result<()> {
    opts.skip_forced_check = !show_forced.unwrap_or(config.boolean("fetch.showforcedupdates", true)?);
    opts.warn_forced = opts.skip_forced_check
        && config.boolean("advice.fetchshowforcedupdates", true)?
        && std::env::var_os("GIT_ADVICE")
            .map(|value| fori_repo::config_boolean(Some(value.as_bytes())))
            .transpose()?
            .unwrap_or(true);
    Ok(())
}

impl Options {
    fn plan<'a, H: HashKind>(
        &self,
        list: &'a Listing<H>,
        remote: &Remote<'_>,
        specs: &[Spec<'a>],
        configured: &[Spec<'a>],
        store: &fori_odb::ObjectStore<H>,
        session: &mut transfer::source::Download<H>,
    ) -> Result<Plan<'a, H>> {
        // Prefetch still contacts the peer and applies the tag policy, but
        // never falls back to an implicit HEAD after filtering the refspecs.
        let head;
        let specs = if !self.prefetch && specs.is_empty() && configured.is_empty() && remote.merge.is_empty() {
            head = [Spec::fetch(b"HEAD")?];
            &head[..]
        } else {
            specs
        };
        let plan = Plan::select(list, remote, specs, configured, self.tags, Some(store))?;
        if plan.follow_tags
            && let transfer::source::Download::Wire(wire) = session
        {
            wire.request_tags();
        }
        Ok(plan)
    }

    fn tag_session<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        remote: &Remote<'_>,
        store: &fori_odb::ObjectStore<H>,
        ids: &[Id<H>],
    ) -> Result<Option<transfer::source::Download<H>>> {
        // Deepening bypasses the quick local check, but the tag exchange has no depth.
        if self.depth.is_none() {
            let mut present = Vec::new();
            store.probe(ids, &mut present)?;
            if !present.contains(&false) {
                return Ok(None);
            }
        }
        // The first advertisement already selected these IDs. Legacy peers
        // still need to drain theirs before accepting a fetch request.
        self.open_fetch(ctx, remote)?.download_ids::<H>().map(Some).map_err(transfer::transport_error)
    }

    fn service<'a>(&'a self, config: &'a fori_repo::Config, remote: &Remote<'_>) -> Result<Option<&'a OsStr>> {
        match self.upload.as_deref() {
            Some(program) => Ok(Some(program)),
            None => remote.service(config, b".uploadpack"),
        }
    }

    fn by_id<H: HashKind>(&self, specs: &[Spec<'_>]) -> bool {
        self.tags == Tags::None
            && self.prune != Some(true)
            && !specs.is_empty()
            && specs.iter().all(|spec| Id::<H>::from_hex(spec.source).is_some())
    }

    fn open_fetch(&self, ctx: &Context<'_>, remote: &Remote<'_>) -> Result<transfer::source::Peer> {
        let config = &ctx.repo.config;
        let server = transfer::server::Options::select(config, remote.name, &self.server)?;
        let cwd = transfer::setup_dir(&ctx.repo.layout, &ctx.cwd);
        let upload = self.service(config, remote)?;
        server.apply(transfer::open_named(config, cwd, remote, upload, self.family, None)?)
    }

    fn follow_head<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        remote: &Remote<'_>,
        specs: &[Spec<'_>],
        configured: &[Spec<'_>],
    ) -> Result<Option<RemoteHead<H>>> {
        if self.prefetch_explicit || !specs.is_empty() || configured.is_empty() || self.refmap {
            return Ok(None);
        }
        RemoteHead::plan(ctx, remote.name, self.quiet, self.dry_run)
    }

    fn negotiation_defaults(&mut self, config: &fori_repo::Config, remote: &Remote<'_>) -> Result<()> {
        if self.restrict.is_empty() {
            self.restrict = remote.field(config, b".negotiationrestrict")?.into_iter().map(<[u8]>::to_vec).collect();
        }
        if self.include.is_empty() {
            self.include = remote.field(config, b".negotiationinclude")?.into_iter().map(<[u8]>::to_vec).collect();
        }
        Ok(())
    }
}

fn depth_digits(raw: &[u8]) -> &[u8] {
    let value = raw.trim_ascii_start();
    value.strip_prefix(b"+").unwrap_or(value)
}

fn fetch_depth(raw: &[u8]) -> Result<std::num::NonZeroU32> {
    let digits = depth_digits(raw);
    let base = if digits.starts_with(b"0") { 8 } else { 10 };
    std::str::from_utf8(digits)
        .ok()
        .and_then(|value| u32::from_str_radix(value, base).ok())
        .filter(|&n| n <= i32::MAX as u32)
        .and_then(std::num::NonZeroU32::new)
        .ok_or_else(|| Error::invalid(format!("transport: invalid depth option '{}'", String::from_utf8_lossy(raw))))
}

fn explicit_spec<H: HashKind>(raw: &[u8]) -> Result<Spec<'_>> {
    Spec::fetch_in(raw, Some(H::FORMAT)).map_err(|_| transfer::refspec::invalid(raw))
}

fn remote_policy(ctx: &Context<'_>, remote: &Remote<'_>, opts: &mut Options) -> Result<()> {
    let config = &ctx.repo.config;
    opts.negotiation_defaults(config, remote)?;
    let configured_filter = remote.field(config, b".partialclonefilter")?.last().copied();
    let promisor = transfer::promisor::registered(ctx, remote.name)?;
    // Git uses the literal URL as the promisor subsection. Never persist userinfo or query credentials.
    if (opts.filter.is_some() || opts.auto_filter)
        && !config::names(config).contains(remote.name)
        && (!transfer::promisor::literal_url(remote.name) || remote.name != remote.url)
    {
        return Err(Error::unsupported("filtered fetch without a safe remote URL"));
    }
    opts.register = (opts.filter.is_some() || opts.auto_filter) && (!promisor || configured_filter.is_none());
    if opts.register && !promisor && !opts.dry_run {
        receive::check_upgrade(config)?;
    }
    if promisor
        && !opts.no_filter
        && opts.filter.is_none()
        && !opts.auto_filter
        && let Some(raw) = configured_filter
    {
        opts.auto_filter = raw == b"auto";
        if !opts.auto_filter {
            opts.filter = Some(receive::blob_filter(raw)?);
        }
    }
    // A secondary promisor can have no default filter. A normal fetch
    // from it must still accept previously promised, unchanged blobs.
    opts.existing_promises = !opts.auto_filter && opts.filter.is_none() && crate::fsck::has_promisor(ctx)?;
    // Subsections are bytes. Dropping a non-UTF-8 remote's explicit false
    // would let a global prune setting delete its tracking refs or tags.
    let mut prune = config.boolean("fetch.prune", false)?;
    let mut prune_tags = config.boolean("fetch.prunetags", false)?;
    let mut tags = Tags::Auto;
    for (_, key, value) in config.entries() {
        let Some(field) = key.strip_prefix(b"remote.").and_then(|rest| rest.strip_prefix(remote.name)) else {
            continue;
        };
        match field {
            b".prune" => prune = config::boolean(key, value)?,
            b".prunetags" => prune_tags = config::boolean(key, value)?,
            // An unrecognized tagOpt leaves the last policy intact.
            b".tagopt" if value == Some(b"--tags") => tags = Tags::All,
            b".tagopt" if value == Some(b"--no-tags") => tags = Tags::None,
            _ => (),
        }
    }
    opts.prune.get_or_insert(prune);
    opts.prune_tags.get_or_insert(prune_tags);
    if opts.tags == Tags::Auto {
        opts.tags = tags;
    }
    Ok(())
}

fn maintenance_options(ctx: &Context<'_>, opts: &Options) -> Result<Option<(bool, bool)>> {
    let config = &ctx.repo.config;
    if opts.no_auto_gc || opts.dry_run || !config.boolean("maintenance.auto", true)? {
        return Ok(None);
    }
    let key = if config.raw("maintenance.autodetach").is_some() { "maintenance.autodetach" } else { "gc.autodetach" };
    Ok(Some((opts.quiet, config.boolean(key, true)?)))
}

fn maintain(ctx: &mut Context<'_>, maintenance: Option<(bool, bool)>) {
    // The transfer has dropped its object readers, pack guards and locks.
    // A housekeeping failure must never make the caller retry the fetch.
    if let Some((quiet, detach)) = maintenance {
        let args = [
            "run".into(),
            "--auto".into(),
            if quiet { "--quiet" } else { "--no-quiet" }.into(),
            if detach { "--detach" } else { "--no-detach" }.into(),
        ];
        fori_core::trace::builtin("maintenance", &args);
        if !matches!(crate::maintenance::run(ctx, &args), Ok(ExitStatus::Success)) {
            eprintln!("warning: automatic maintenance failed");
        }
    }
}

fn multiple(
    ctx: &mut Context<'_>,
    opts: &Options,
    names: &[OsString],
    stdin: bool,
    inherited: Option<&[u8]>,
    receipt: &mut Option<Vec<u8>>,
) -> Result<ExitStatus> {
    if opts.filter.is_some() || opts.auto_filter {
        return Err(Error::invalid("--filter can only be used with the remote configured in extensions.partialclone"));
    }
    if opts.atomic {
        return Err(Error::invalid("--atomic can only be used when fetching from one remote"));
    }
    if stdin {
        return Err(Error::invalid("--stdin can only be used when fetching from one remote"));
    }
    let maintenance = maintenance_options(ctx, opts)?;
    let status = fetch_many(ctx, opts, names, inherited, receipt)?;
    if opts.write_graph {
        match ctx.repo.layout.format {
            Format::Sha1 => write_graph::<Sha1>(ctx, None),
            Format::Sha256 => write_graph::<Sha256>(ctx, None),
        }
    }
    if status == ExitStatus::Success {
        maintain(ctx, maintenance);
    }
    Ok(status)
}

mod parallel;

fn fetch_many(
    ctx: &mut Context<'_>,
    opts: &Options,
    names: &[OsString],
    inherited: Option<&[u8]>,
    receipt: &mut Option<Vec<u8>>,
) -> Result<ExitStatus> {
    if opts.integrate != Integration::None {
        return Err(Error::unsupported("recursive pull from multiple remotes"));
    }
    let jobs = match opts.jobs {
        Some(n) => n,
        None => usize::try_from(ctx.repo.config.integer("fetch.parallel", 1)?)
            .map_err(|_| Error::invalid("fetch.parallel cannot be negative"))?,
    };
    let jobs = match jobs {
        _ if names.len() < 2 => 1,
        0 => std::thread::available_parallelism().map_or(1, usize::from),
        n => n,
    };
    let parallel = jobs > 1;
    if !names.is_empty() {
        match ctx.repo.layout.format {
            Format::Sha1 if submodules::needed::<Sha1>(ctx, opts)? => {
                return submodules::multiple::<Sha1>(ctx, opts, names, inherited, jobs, receipt.as_mut());
            }
            Format::Sha256 if submodules::needed::<Sha256>(ctx, opts)? => {
                return submodules::multiple::<Sha256>(ctx, opts, names, inherited, jobs, receipt.as_mut());
            }
            _ => (),
        }
    }
    if !opts.dry_run && !names.is_empty() {
        match ctx.repo.layout.format {
            Format::Sha1 => crate::clone::bundles::update::<Sha1>(ctx)?,
            Format::Sha256 => crate::clone::bundles::update::<Sha256>(ctx)?,
        }
    }
    // Git builtin/fetch.c:fetch_multiple clears the head once; each
    // child appends and keeps its own reflog action and transaction.
    if !opts.append && !opts.dry_run && !opts.no_head {
        match ctx.repo.layout.format {
            Format::Sha1 => fetch_head::<Sha1>(ctx, &[], b"", false)?,
            Format::Sha256 => fetch_head::<Sha256>(ctx, &[], b"", false)?,
        }
    }
    let child = child_args(opts, parallel);
    if !opts.quiet && !opts.porcelain {
        for name in names {
            ctx.line(&[b"Fetching ".as_slice(), name.as_bytes()].concat())?;
        }
    }
    let batch = Arc::new(Mutex::new(receipt.take()));
    let results = parallel::remotes(ctx, names, jobs, |ctx, name| {
        let batch = Some(batch.clone());
        let mut child = child.clone();
        child.push(name.clone());
        match inherited {
            Some(action) => {
                fori_core::trace::builtin("fetch", &child);
                fori_core::trace::with_packet_identity("fetch", || {
                    execute(ctx, &child, action, true, Integration::None, batch)
                })
            }
            None => execute(ctx, &child, &action(b"fetch", &child), false, Integration::None, batch),
        }
    })?;
    *receipt = batch.lock().map_err(|_| Error::invalid("fetch worker failed"))?.take();
    let mut status = ExitStatus::Success;
    for (i, result) in results {
        let code = match result {
            Ok(ExitStatus::Success) => continue,
            Ok(s) => s.code(),
            Err(error) => {
                eprintln!("fatal: {error}");
                128
            }
        };
        parallel::failure(&names[i], code, parallel);
        status = ExitStatus::Failure;
    }
    Ok(status)
}

fn child_args(opts: &Options, parallel: bool) -> Vec<OsString> {
    let mut child: Vec<OsString> = vec!["--append".into(), "--no-auto-gc".into(), "--no-write-commit-graph".into()];
    for value in &opts.server {
        let mut arg = OsString::from("--server-option=");
        arg.push(OsStr::from_bytes(value));
        child.push(arg);
    }
    forward_options(&mut child, opts);
    if parallel {
        child.push("--end-of-options".into());
    }
    child
}

// builtin/fetch.c:add_options_to_argv publishes this exact order in child reflogs.
fn forward_options(child: &mut Vec<OsString>, opts: &Options) {
    for (enabled, flag) in [
        (opts.dry_run, "--dry-run"),
        (opts.prune == Some(true), "--prune"),
        (opts.prune == Some(false), "--no-prune"),
        (opts.prune_tags == Some(true), "--prune-tags"),
        (opts.prune_tags == Some(false), "--no-prune-tags"),
        (opts.update_head, "--update-head-ok"),
        (opts.force, "--force"),
        (opts.keep, "--keep"),
        (opts.recursion == Some(Mode::Yes), "--recurse-submodules"),
        (opts.recursion == Some(Mode::No) || opts.porcelain, "--no-recurse-submodules"),
        (opts.recursion == Some(Mode::Demand), "--recurse-submodules=on-demand"),
        (opts.tags == Tags::All, "--tags"),
        (opts.tags == Tags::None, "--no-tags"),
        (opts.verbose >= 2, "-v"),
        (opts.verbose >= 1, "-v"),
        (opts.quiet, "-q"),
        (matches!(opts.family, Some(Family::V4)), "--ipv4"),
        (matches!(opts.family, Some(Family::V6)), "--ipv6"),
        (opts.no_head, "--no-write-fetch-head"),
        (opts.porcelain, "--porcelain"),
    ] {
        if enabled {
            child.push(flag.into());
        }
    }
}

fn prefetch(specs: &[Spec<'_>]) -> Vec<Vec<u8>> {
    specs
        .iter()
        .filter_map(|s| {
            if s.mode == transfer::refspec::Mode::Exclude {
                return Some([b"^".as_slice(), s.source].concat());
            }
            let dst = s.destination?;
            if s.source.starts_with(b"refs/tags/") {
                return None;
            }
            Some([b"+".as_slice(), s.source, b":refs/prefetch/", dst.strip_prefix(b"refs/").unwrap_or(dst)].concat())
        })
        .collect()
}

struct Request<'a, H: HashKind> {
    follow: Option<RemoteHead<H>>,
    observed: std::collections::HashMap<Vec<u8>, Id<H>>,
    action: &'a [u8],
    opts: Options,
    remote: &'a Remote<'a>,
    specs: Vec<Spec<'a>>,
    configured: Vec<Spec<'a>>,
}

// Legacy fetch-pack diagnoses sought names in sorted order, not refspec order.
fn refused_ids<H: HashKind>(
    list: &Listing<H>,
    store: &fori_odb::ObjectStore<H>,
    ids: impl Iterator<Item = Id<H>>,
    depth: bool,
) -> Result<bool> {
    let mut raw: Vec<_> = ids.collect();
    if raw.is_empty() {
        return Ok(false);
    }
    let advertised: std::collections::HashSet<_> = list.advertised().map(|(_, id)| id).collect();
    raw.retain(|id| !advertised.contains(id));
    raw.sort_unstable();
    let mut present = Vec::new();
    store.probe(&raw, &mut present)?;
    let mut refused = false;
    for (id, found) in raw.into_iter().zip(present) {
        if !found || depth {
            eprintln!("error: {}", receive::unadvertised(id));
            refused = true;
        }
    }
    Ok(refused)
}

fn fetch<H: HashKind>(
    ctx: &Context<'_>,
    request: Request<'_, H>,
    peer: transfer::source::Peer,
    out: &mut Vec<u8>,
    pull: &mut PullFetch<H>,
) -> Result<ExitStatus> {
    // An override without explicit sources is a map error, never a default
    // fetch (or prune) in a staged submodule transaction.
    let missing_sources = request.opts.refmap && request.specs.is_empty();
    if !missing_sources && submodules::needed::<H>(ctx, &request.opts)? {
        return submodules::fetch::<H>(ctx, request, peer, out, pull);
    }
    let Request { action, opts, remote, specs, configured, observed, mut follow } = request;
    let refs = effects::refs::store::<H>(ctx)?;
    let store = ctx.objects::<H>()?;
    let mut haves = receive::Haves::resolve(ctx, &store, &opts.restrict, &opts.include)?;
    let (list, mut session) = match peer {
        transfer::source::Peer::Wire(peer) if peer.is_v2() && opts.by_id::<H>(&specs) => {
            let session = peer.by_id::<H>().map_err(transfer::transport_error)?;
            (Listing::default(), transfer::source::Download::Wire(session))
        }
        mut peer => {
            transfer::server::fetch_prefixes::<H>(
                &mut peer,
                &specs,
                &configured,
                &remote.merge,
                opts.tags != Tags::None,
                follow.is_some(),
            )
            .map_err(transfer::transport_error)?;
            let _region = fori_core::trace::region("fetch", "remote_refs");
            match Listing::<H>::read(peer) {
                Ok(listing) => listing,
                Err(error) if wire_failure(&error) => return failed_transfer::<H>(ctx, &opts, error),
                Err(error) => return Err(error),
            }
        }
    };
    let shallow =
        ctx.repo.layout.common_dir.join("shallow").try_exists().map_err(|e| Error::io("stat", "shallow", e))?;
    if matches!(session, transfer::source::Download::Helper(_))
        && (shallow || opts.filter.is_some() || opts.existing_promises)
    {
        return Err(Error::unsupported("helper fetch into shallow or filtered repository"));
    }
    if (opts.depth.is_some() || shallow) && !session.supports_depth() {
        return Err(Error::unsupported("server lacks v2 shallow support"));
    }
    if matches!(opts.depth, Some(fori_net::protocol::Depth::Unshallow)) && !shallow {
        return Err(Error::invalid("--unshallow on a complete repository"));
    }
    let mut options = receive::options::<H>(ctx, opts.keep)?;
    options.refetch = opts.refetch;
    options.existing_promises = opts.existing_promises;
    options.explicit_keep(opts.keep);
    if opts.update_shallow {
        options.update_shallow();
    }
    if let Some(filter) = opts.filter {
        options.filter = filter;
        if !session.supports_filter() {
            eprintln!("warning: filtering not recognized by server, ignoring");
        }
        options.promisor(Vec::new());
        options.protect_local = receive::Omissions::parse(filter)?.keeps_history();
    }
    let selection = if missing_sources {
        Err(Error::invalid("--refmap option is only meaningful with command-line refspec(s)"))
    } else {
        opts.plan(&list, remote, &specs, &configured, &store, &mut session)
    };
    // Git opens FETCH_HEAD before constructing and checking the ref map.
    // Never truncate it for a preflight refusal of an unsupported operation.
    let map_error = |err: Error| {
        if matches!(err.reason(), fori_core::Reason::Invalid(_))
            && !opts.append
            && !opts.dry_run
            && !opts.no_head
            && let Err(open) = fetch_head::<H>(ctx, &[], &remote.url, false)
        {
            return open;
        }
        err
    };
    let plan = selection.map_err(map_error)?;
    let mut rows =
        updates::prepare(ctx, &*refs, &plan, &observed, None, opts.force, opts.update_head).map_err(map_error)?;
    updates::check_tracking(&rows)?;
    let connectivity = if opts.depth.is_none() && opts.filter.is_none() && !opts.existing_promises && !rows.is_empty() {
        crate::rev_list::FetchCheck::prepare(ctx, &*refs)?
    } else {
        None
    };
    // Git odb/source-inmemory.c: an empty tree is already available to
    // FETCH_HEAD. Do not materialize it just because it was named by ID.
    let empty_tree = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
    let stale = stale_refs(ctx, &*refs, &list, &opts, &specs, &configured, None)?;
    if let Some(policy) = &mut follow {
        policy.plan_prune(remote.name, &stale)?;
    }
    let prune_widths = prune_widths(ctx, &store, &opts, &stale, &rows)?;
    let mut deletions = Vec::with_capacity(stale.len());
    let mut displayed = false;
    for (name, _) in &stale {
        let name = RefName::qualified(name)?;
        deletions.push(Edit {
            name,
            change: Change::Delete,
            expected: updates::expected(&observed, name.as_bytes()),
            follow: Follow::NoDeref,
            message: b"fetch: prune",
        });
    }
    // A prepared deletion can still abort: report_prune() runs after it commits, or for a dry run.
    // A graph row is not proof that the commit still exists after an alternate changes.
    if (opts.existing_promises || opts.filter.is_some()) && !opts.refetch {
        let history = crate::ranges::history(ctx, &store)?;
        if let Some(graph) = history.graph() {
            let mut links = Vec::new();
            let checked = crate::ranges::ref_pages(&*refs, b"refs/", |page| {
                for row in page.rows() {
                    links.clear();
                    if graph.repack_links(row.id, &mut links) && !store.stored(&row.id)? {
                        return Err(Error::invalid(format!(
                            "You are attempting to fetch {}, which is in the commit graph file but not in the object database. Use 'git fetch --refetch' to repair it.",
                            row.id
                        )));
                    }
                }
                Ok(())
            });
            if let Err(error) = checked {
                return failed_transfer::<H>(ctx, &opts, error);
            }
        }
    }
    if opts.batch.is_none() && !opts.dry_run {
        crate::clone::bundles::update::<H>(ctx)?;
    }
    if opts.register && !opts.dry_run {
        receive::register(ctx, remote.name, options.filter, opts.auto_filter)?;
    }
    let write_head = !opts.dry_run && !opts.no_head;
    let defer_clear = write_head && !opts.append && updates::prunes_branch(&deletions);
    let prune_receipt = || {
        if defer_clear {
            fetch_head::<H>(ctx, &[], &remote.url, false)?;
        }
        Ok(())
    };
    // Ordinary pruning has its own transaction, before pack negotiation.
    if !opts.atomic && !opts.dry_run && !deletions.is_empty() {
        if matches!(session, transfer::source::Download::Helper(_)) {
            return Err(Error::unsupported("helper pruning requires atomic fetch"));
        }
        if write_head && !opts.append && !defer_clear {
            fetch_head::<H>(ctx, &[], &remote.url, false)?;
        }
        updates::publish_tracking_with(ctx, &*refs, &deletions, &[], prune_receipt)?;
        displayed = report_prune(out, &opts, &remote.url, &*refs, &stale, &prune_widths)?;
        deletions.clear();
    }
    // Legacy servers must explicitly allow requests by object ID. Only
    // advertised tips count; a peeled tag line is not a ref in its own right.
    if matches!(&session, transfer::source::Download::Wire(peer) if !peer.allows_unadvertised()) {
        let raw = rows
            .iter()
            .filter(|row| Id::<H>::from_hex(row.source) == Some(row.new) && !row.virtual_tree(empty_tree))
            .map(|row| row.new);
        if refused_ids(&list, &store, raw, opts.depth.is_some())? {
            session.finish().map_err(transfer::transport_error)?;
            if write_head && !opts.append {
                fetch_head::<H>(ctx, &[], &remote.url, false)?;
            }
            return Ok(ExitStatus::Failure);
        }
    }
    let bundle = matches!(session, transfer::source::Download::Bundle(_));
    let installed = match receive::try_fetch(
        &options,
        (session, Some(&list)),
        opts.depth.clone(),
        &*refs,
        &store,
        (&mut rows, empty_tree),
        &haves,
    ) {
        Ok(receive::Receipt::Success(pack)) => pack,
        Ok(receive::Receipt::Shallow(pack, rejected)) => {
            rows.retain(|row| {
                if rejected.binary_search(&row.new).is_err() {
                    return true;
                }
                let name = row.dest.map_or(row.source, |dest| dest.as_bytes());
                eprintln!(
                    "warning: rejected {} because shallow roots are not allowed to be updated",
                    String::from_utf8_lossy(name)
                );
                false
            });
            pack
        }
        Err(error) if !bundle && wire_failure(&error) => return failed_transfer::<H>(ctx, &opts, error),
        Err(error) if !bundle || matches!(error.reason(), fori_core::Reason::Unsupported(_)) => return Err(error),
        failure => {
            if let Err(error) | Ok(receive::Receipt::Incomplete(error)) = failure {
                eprintln!("error: {error}");
            }
            // builtin/fetch.c:do_fetch finishes a non-atomic transaction even
            // when unbundle or connectivity failed before the first update.
            if write_head && !opts.append {
                fetch_head::<H>(ctx, &[], &remote.url, false)?;
            }
            if opts.atomic {
                ctx.hook(effects::hooks::Hook::Reference(fori_refs::Phase::Aborted, b""))?;
            } else {
                effects::refs::publish(ctx, &*refs, &[], false)?;
            }
            return Ok(ExitStatus::Failure);
        }
    };
    let backfill;
    let mut tag_pack = None;
    if plan.follow_tags {
        let active = if specs.is_empty() { &configured } else { &specs };
        backfill = plan.backfill(&list, active, &store)?;
        let extra = updates::prepare(ctx, &*refs, &backfill, &observed, None, false, opts.update_head)?;
        updates::check_tracking(&extra)?;
        if !extra.is_empty() {
            let ids: Vec<_> = extra.iter().map(|r| r.new).collect();
            if let Some(session) = opts.tag_session(ctx, remote, &store, &ids)? {
                options.deepen_backfill = opts.depth.is_some();
                // The first pack is verified, but its destination refs are not published yet.
                haves.backfill(&store, &rows, empty_tree)?;
                tag_pack = receive::fetch_with_haves(&options, session, None, &*refs, &store, ids.into_iter(), &haves)?;
            }
            rows.extend(extra);
        }
    }
    if let Some(check) = connectivity {
        let tips = rows.iter().filter(|row| !row.virtual_tree(empty_tree)).map(|row| row.new).collect();
        check.verify(ctx, &store, tips)?;
    }
    let mut rows = updates::decide(ctx, &store, rows, empty_tree, opts.skip_forced_check, None)?;
    let mut rejected = rows.iter().any(|r| r.action == Action::Reject);
    let mut conflicts = std::collections::HashSet::new();
    let widths = display_widths(ctx, &store, &opts, &rows)?;
    // Two remotes can select the same tag. Keep both receipts, but only
    // install it once. A different value must still fail the original CAS.
    let mut publication =
        opts.batch.as_ref().map(|lock| lock.lock()).transpose().map_err(|_| Error::invalid("fetch worker failed"))?;
    let receipt = publication.as_deref_mut().unwrap_or(&mut pull.receipt);
    // A rejected atomic plan never reaches the locked prune callback.
    let clear_on_prepare = opts.atomic && defer_clear && !rejected;
    if write_head && !clear_on_prepare && !(opts.atomic && opts.append) {
        if opts.atomic {
            fetch_head::<H>(ctx, &[], &remote.url, opts.append)?;
        } else {
            fetch_head_with_tracking(ctx, &rows, &remote.url, opts.append, &[], receipt.as_mut())?;
        }
    }
    if opts.batch.is_some() {
        let current = effects::refs::store::<H>(ctx)?;
        for row in &mut rows {
            if let Some(name) = row.dest
                && row.action == Action::New
                && matches!(current.read(name)?, Some(fori_refs::Target::Direct(id, _)) if id == row.new)
            {
                row.action = Action::Same;
            }
        }
    }
    // Protect the packs through FETCH_HEAD, but release before reference hooks as Git does.
    drop((installed, tag_pack));
    if !(rejected && opts.atomic) {
        // The transaction owns all attempted edits, including failures,
        // for all hook phases. Never replay a rejected or uncertain batch.
        let mode = if opts.dry_run {
            Publication::DryRun
        } else if opts.atomic {
            Publication::Atomic { update_head: opts.update_head }
        } else {
            Publication::Each { update_head: opts.update_head }
        };
        let locked = match updates::publish(ctx, &*refs, action, &rows, &deletions, mode, prune_receipt) {
            Ok(paths) => {
                if !deletions.is_empty() {
                    displayed = report_prune(out, &opts, &remote.url, &*refs, &stale, &prune_widths)?;
                }
                paths
            }
            Err(error) if opts.atomic => {
                // REF_TRANSACTION_ERROR_NAME_CONFLICT aborts the entire atomic fetch.
                if matches!(error.reason(), fori_core::Reason::Invalid(msg) if msg.contains(" exists; cannot create '"))
                {
                    report(out, &opts, &rows, &remote.url, displayed, &widths, &conflicts);
                    eprintln!("error: {error}");
                    return Ok(ExitStatus::Code(254));
                }
                let fori_core::Reason::Locked(path) = error.reason() else { return Err(error) };
                vec![fori_refs::Rejection::Locked(path.clone())]
            }
            Err(error) => return Err(error),
        };
        let mut advised = false;
        let mut case_advised = false;
        for failure in locked {
            let path = match failure {
                fori_refs::Rejection::NameConflict(name) => {
                    if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
                        let destinations = rows.iter().filter_map(|row| row.dest.map(|d| d.as_bytes()));
                        if destinations.clone().any(|other| other != name && other.eq_ignore_ascii_case(&name)) {
                            if !case_advised {
                                eprintln!(
                                    "error: You're on a case-insensitive filesystem, and the remote has references that differ only in casing. The files backend cannot store both."
                                );
                                case_advised = true;
                            }
                        } else if let Some(child) = destinations.clone().find(|other| {
                            other.get(name.len()) == Some(&b'/') && other[..name.len()].eq_ignore_ascii_case(&name)
                        }) {
                            if destinations.take_while(|&d| d != name).any(|d| d == child) {
                                let target = String::from_utf8_lossy(&name);
                                let dir = ctx
                                    .repo
                                    .layout
                                    .common_dir
                                    .strip_prefix(&ctx.cwd)
                                    .unwrap_or(&ctx.repo.layout.common_dir);
                                let dir = if dir.as_os_str().is_empty() { std::path::Path::new(".") } else { dir };
                                eprintln!(
                                    "error: cannot lock ref '{target}': there is a non-empty directory '{}/{target}' blocking reference '{target}'",
                                    dir.display()
                                );
                            } else {
                                eprintln!(
                                    "error: cannot process '{}' and '{}' at the same time",
                                    String::from_utf8_lossy(&child[..name.len()]),
                                    String::from_utf8_lossy(child)
                                );
                            }
                        }
                    }
                    if !advised {
                        eprintln!(
                            "error: some local refs could not be updated; try running\n 'git remote prune {}' to remove any old, conflicting branches",
                            String::from_utf8_lossy(&transfer::anonymize(remote.name))
                        );
                        advised = true;
                    }
                    if !rows.iter().any(|r| r.dest.is_some_and(|d| d.as_bytes() == name)) {
                        return Err(Error::invalid("unexpected rejected reference"));
                    }
                    conflicts.insert(name);
                    rejected = true;
                    continue;
                }
                fori_refs::Rejection::Locked(path) => path,
            };
            let name = path
                .strip_prefix(&ctx.repo.layout.common_dir)
                .ok()
                .and_then(|p| p.as_os_str().as_bytes().strip_suffix(b".lock"))
                .ok_or_else(|| Error::invalid("unexpected rejected reference path"))?;
            // Git refs/files-backend.c: lock error, and lockfile.c: stale lock advice.
            eprintln!(
                "error: cannot lock ref '{}': Unable to create '{}': File exists.\n\nAnother git process seems to be running in this repository, or the lock file may be stale",
                String::from_utf8_lossy(name),
                path.display()
            );
            if opts.atomic {
                // REF_TRANSACTION_ERROR_CREATE_EXISTS: report planned rows without appending them.
                report(out, &opts, &rows, &remote.url, displayed, &widths, &conflicts);
                return Ok(ExitStatus::Code(253));
            }
            let row = rows
                .iter_mut()
                .find(|r| r.dest.is_some_and(|d| d.as_bytes() == name))
                .ok_or_else(|| Error::invalid("unexpected rejected reference"))?;
            row.action = Action::Reject;
            rejected = true;
        }
        if write_head && opts.atomic {
            // A non-appending atomic fetch already cleared FETCH_HEAD before commit.
            fetch_head_with_tracking(ctx, &rows, &remote.url, true, &[], receipt.as_mut())?;
        }
    }
    if !(opts.atomic && rejected)
        && set_upstream(ctx, &opts, remote.name, &rows)?
        && let Some(follow) = follow
        && let Some(head) = list.unique_head()
    {
        follow.apply(ctx, &*refs, remote.name, head, opts.dry_run, out)?;
    }
    report(out, &opts, &rows, &remote.url, displayed, &widths, &conflicts);
    if opts.write_graph {
        graph_for_updates(ctx, &store, &rows);
    }
    Ok(if rejected { ExitStatus::Failure } else { ExitStatus::Success })
}

// builtin/fetch.c skips remote HEAD follow-up on ambiguous sources and detached HEAD.
fn set_upstream<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options,
    remote: &[u8],
    rows: &[Decided<'_, H>],
) -> Result<bool> {
    let Some(head) = opts.upstream_head.as_deref() else { return Ok(true) };
    // Only ref_map entries without a peer_ref compete, not opportunistic mappings.
    let mut sources = rows.iter().filter(|row| row.dest.is_none());
    let Some(row) = sources.next() else {
        eprintln!(
            "warning: no source branch found;\nyou need to specify exactly one branch with the --set-upstream option"
        );
        return Ok(true);
    };
    if sources.next().is_some() {
        eprintln!("warning: multiple branches detected, incompatible with --set-upstream");
        return Ok(false);
    }
    let source = row.source;
    let Some(branch) = head.strip_prefix(b"refs/heads/") else {
        eprintln!(
            "warning: could not set upstream of HEAD to '{}' from '{}' when it does not point to any branch.",
            String::from_utf8_lossy(source.strip_prefix(b"refs/heads/").unwrap_or(source)),
            String::from_utf8_lossy(&transfer::anonymize(remote))
        );
        return Ok(false);
    };
    if source != b"HEAD" && !source.starts_with(b"refs/heads/") {
        if source.starts_with(b"refs/remotes/") {
            eprintln!("warning: not setting upstream for a remote remote-tracking branch");
        } else if source.starts_with(b"refs/tags/") {
            eprintln!("warning: not setting upstream for a remote tag");
        } else {
            eprintln!("warning: unknown branch type");
        }
        return Ok(true);
    }
    if opts.dry_run {
        return Ok(true);
    }
    // Never retarget this operation to a branch checked out during transfer.
    if crate::revision::head::<H>(&ctx.repo.layout)?.name != head {
        return Err(Error::invalid("HEAD changed before setting upstream"));
    }
    if let Err(error) = config::set_upstream(ctx, branch, remote, source) {
        if !matches!(error.reason(), fori_core::Reason::Locked(_)) {
            return Err(error);
        }
        let path = ctx.repo.layout.common_dir.join("config");
        eprintln!(
            "error: could not lock config file {}: File exists",
            path.strip_prefix(&ctx.cwd).unwrap_or(&path).display()
        );
        eprintln!("error: unable to write upstream branch configuration");
    }
    Ok(true)
}

fn graph_for_updates<H: HashKind>(ctx: &Context<'_>, store: &fori_odb::ObjectStore<H>, rows: &[Decided<'_, H>]) {
    let mut scratch = Vec::new();
    let mut tips = Vec::new();
    for row in rows {
        if row.old == Some(row.new) || row.new.is_null() {
            continue;
        }
        if let Ok((id, fori_core::ObjectKind::Commit)) =
            fori_history::peel(store, row.new, fori_history::Peel::Tags, &mut scratch)
        {
            tips.push(id);
        }
    }
    tips.sort_unstable();
    tips.dedup();
    write_graph(ctx, Some(&tips));
}

// This is advisory, even when the graph writer cannot handle the layout.
// Returning Unsupported here could replay a published fetch.
fn write_graph<H: HashKind>(ctx: &Context<'_>, tips: Option<&[Id<H>]>) {
    match crate::commit_graph::after_fetch(ctx, tips, false) {
        Ok(ExitStatus::Success) => (),
        Ok(_) => eprintln!("warning: failed to write commit-graph"),
        Err(err) => eprintln!("warning: failed to write commit-graph: {err}"),
    }
}

fn porcelain<H: HashKind>(out: &mut Vec<u8>, flag: u8, old: Id<H>, new: Id<H>, dst: &[u8]) {
    for part in [&[flag, b' '][..], old.hex().as_bytes(), b" ", new.hex().as_bytes(), b" ", dst, b"\n"] {
        out.extend_from_slice(part);
    }
}

fn pretty_ref(name: &[u8]) -> &[u8] {
    name.strip_prefix(b"refs/remotes/")
        .or_else(|| name.strip_prefix(b"refs/heads/"))
        .or_else(|| name.strip_prefix(b"refs/tags/"))
        .unwrap_or(name)
}

impl Options {
    // An implicit on-demand default is not an explicit child override.
    fn forward_recursion(&self, config: &fori_repo::Config) -> Option<Mode> {
        self.recursion.or_else(|| {
            if config.raw("fetch.recursesubmodules").is_some() || config.raw("submodule.recurse").is_some() {
                self.default_mode
            } else {
                None
            }
        })
    }

    // builtin/fetch.c validates each declaration, even if a later one or the CLI
    // overrides it. Waiting for a worker can lose the previous FETCH_HEAD.
    fn configure(&mut self, config: &fori_repo::Config) -> Result<()> {
        let mut mode = self.default_mode.unwrap_or(Mode::Demand);
        self.compact = false;
        for (source, key, value) in config.entries() {
            match key {
                b"fetch.recursesubmodules" => mode = Mode::parse(value)?,
                b"submodule.recurse" => mode = if config::boolean(key, value)? { Mode::Yes } else { Mode::No },
                b"fetch.all" | b"fetch.prune" | b"fetch.prunetags" | b"fetch.showforcedupdates" => {
                    config::boolean(key, value)?;
                }
                b"fetch.parallel" | b"submodule.fetchjobs" => {
                    let raw = value.unwrap_or_default();
                    let invalid = |why: &str| {
                        Error::invalid(format!(
                            "bad numeric config value '{}' for '{}': {why}",
                            String::from_utf8_lossy(raw),
                            String::from_utf8_lossy(key)
                        ))
                    };
                    let n = fori_repo::config_integer(raw).map_err(|_| invalid("invalid unit"))?;
                    let n = i32::try_from(n).map_err(|_| invalid("out of range"))?;
                    if n < 0 {
                        return Err(Error::invalid(if key == b"fetch.parallel" {
                            "fetch.parallel cannot be negative"
                        } else {
                            "negative values not allowed for submodule.fetchJobs"
                        }));
                    }
                }
                b"fetch.output" => {
                    let Some(value) = value else {
                        eprintln!("error: missing value for 'fetch.output'");
                        let origin =
                            if source.scope == fori_repo::Scope::Command { "command-line config" } else { "config" };
                        return Err(Error::invalid(format!("unable to parse 'fetch.output' from {origin}")));
                    };
                    self.compact = value.eq_ignore_ascii_case(b"compact");
                    if !self.compact && !value.eq_ignore_ascii_case(b"full") {
                        return Err(Error::invalid(format!(
                            "invalid value for 'fetch.output': '{}'",
                            String::from_utf8_lossy(value)
                        )));
                    }
                }
                // In-process submodule fetches do not pass through run().
                _ => config::check_branch_default(source, key, value)?,
            }
        }
        self.default_mode = Some(mode);
        Ok(())
    }
}

// Git builtin/fetch.c: prefer the suffix, and only replace whole path components.
fn abbreviate(name: &[u8], part: &[u8]) -> Option<Vec<u8>> {
    if part.is_empty() {
        return None;
    }
    let start = if name.ends_with(part) {
        name.len() - part.len()
    } else {
        name.windows(part.len()).position(|s| s == part)?
    };
    let end = start + part.len();
    if start > 0 && name[start - 1] != b'/' || end < name.len() && name[end] != b'/' {
        return None;
    }
    Some([&name[..start], b"*", &name[end..]].concat())
}

fn display_url(mut url: &[u8]) -> &[u8] {
    while let Some(shorter) = url.strip_suffix(b"/") {
        url = shorter;
    }
    if url.len() > 5 { url.strip_suffix(b".git").unwrap_or(url) } else { url }
}

#[derive(Default)]
struct PruneWidths {
    summary: usize,
    source: usize,
}

fn stale_refs<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn fori_refs::RefStore<H>,
    list: &Listing<H>,
    opts: &Options,
    specs: &[Spec<'_>],
    configured: &[Spec<'_>],
    planned: Option<&transfer::map::PlannedRefs<H>>,
) -> Result<Vec<(Vec<u8>, Id<H>)>> {
    if opts.prune != Some(true) {
        return Ok(Vec::new());
    }
    let scope = transfer::map::Prune::Fetch {
        explicit: !specs.is_empty() && (configured.is_empty() || opts.empty_refmap),
        empty_refmap: opts.empty_refmap,
    };
    let stale = list.stale_with_plans(refs, if specs.is_empty() { configured } else { specs }, scope, planned)?;
    updates::check_prune(ctx, refs, stale.iter().map(|(name, _)| name.as_slice()))?;
    Ok(stale)
}

fn prune_widths<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    opts: &Options,
    stale: &[(Vec<u8>, Id<H>)],
    rows: &[updates::Mapped<'_, H>],
) -> Result<PruneWidths> {
    if opts.quiet || opts.porcelain || stale.is_empty() {
        return Ok(PruneWidths::default());
    }
    // Git sizes deletion summaries from stale tips, but the source column from the incoming map.
    let ids: Vec<_> = stale.iter().map(|(_, id)| *id).collect();
    let widths = abbreviation_widths(ctx, store, &ids)?;
    Ok(PruneWidths { summary: 2 * widths.into_iter().max().unwrap_or(7) + 3, source: source_width(opts, rows) })
}

fn report_prune<H: HashKind>(
    out: &mut Vec<u8>,
    opts: &Options,
    url: &[u8],
    refs: &dyn fori_refs::RefStore<H>,
    stale: &[(Vec<u8>, Id<H>)],
    widths: &PruneWidths,
) -> Result<bool> {
    if opts.quiet || stale.is_empty() {
        return Ok(false);
    }
    let mut err = io::stderr().lock();
    if !opts.porcelain {
        let _ = writeln!(err, "From {}", String::from_utf8_lossy(display_url(&transfer::anonymize(url))));
    }
    for (name, id) in stale {
        if opts.porcelain {
            porcelain(out, b'-', *id, Id::null(), name);
        } else {
            let _ = writeln!(
                err,
                " - {:<summary$} {:<source$} -> {}",
                "[deleted]",
                "(none)",
                String::from_utf8_lossy(pretty_ref(name)),
                summary = widths.summary,
                source = widths.source
            );
        }
    }
    let mut warnings = Vec::new();
    transfer::map::dangling(refs, stale, opts.dry_run, b"   ", &mut warnings)?;
    let _ = err.write_all(&warnings);
    Ok(!opts.porcelain)
}

#[derive(Default)]
struct DisplayWidths {
    summary: usize,
    abbreviations: Vec<usize>,
}

fn display_widths<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    opts: &Options,
    rows: &[Decided<'_, H>],
) -> Result<DisplayWidths> {
    if opts.quiet || opts.porcelain || !rows.iter().any(|r| opts.verbose != 0 || r.action != Action::Same) {
        return Ok(DisplayWidths::default());
    }
    let ids: Vec<_> = rows
        .iter()
        .flat_map(|r| {
            let old = r.old.filter(|_| matches!(r.action, Action::Advance | Action::Replace));
            [old.unwrap_or_else(Id::null), r.new]
        })
        .collect();
    let abbreviations = abbreviation_widths(ctx, store, &ids)?;
    // Git sizes the column from advertised tips before committing, unless an update was already rejected.
    let summary = if rows.iter().any(|r| r.action == Action::Reject) {
        0
    } else {
        2 * abbreviations.as_chunks::<2>().0.iter().map(|pair| pair[1]).max().unwrap_or(7) + 3
    };
    Ok(DisplayWidths { summary, abbreviations })
}

fn abbreviation_widths<H: HashKind>(
    ctx: &Context<'_>,
    store: &fori_odb::ObjectStore<H>,
    ids: &[Id<H>],
) -> Result<Vec<usize>> {
    let mut abbreviations = vec![0; ids.len()];
    let minimum = match ctx.repo.policies()?.abbrev {
        fori_repo::Abbrev::Auto => crate::revision::auto_minimum(store)?,
        fori_repo::Abbrev::Full => H::LEN * 2,
        fori_repo::Abbrev::Length(n) if n <= H::LEN * 2 => n,
        _ => return Err(Error::invalid("invalid core.abbrev")),
    };
    store.abbreviations(ids, minimum, &mut abbreviations)?;
    Ok(abbreviations)
}

fn source_width<H: HashKind, State>(opts: &Options, rows: &[updates::Update<'_, H, State>]) -> usize {
    // Git builtin/fetch.c:refcol_width excludes long lines and updates
    // without a destination from the width estimate.
    let mut width = 10;
    if !opts.porcelain {
        let columns = std::env::var("COLUMNS").ok().and_then(|v| v.parse::<usize>().ok()).unwrap_or(80);
        let columns = if opts.compact { columns.saturating_mul(2) / 3 } else { columns };
        for row in rows {
            if let Some(dst) = row.dest
                && row.source != b"HEAD"
                && (opts.verbose != 0 || row.old != Some(row.new))
            {
                let len = pretty_ref(row.source).len();
                let local = if opts.compact { 0 } else { pretty_ref(dst.as_bytes()).len() };
                if 25 + len + local < columns {
                    width = width.max(len);
                }
            }
        }
    }
    width
}

fn report<H: HashKind>(
    out: &mut Vec<u8>,
    opts: &Options,
    rows: &[Decided<'_, H>],
    url: &[u8],
    mut displayed: bool,
    widths: &DisplayWidths,
    conflicts: &std::collections::HashSet<Vec<u8>>,
) {
    if opts.warn_forced {
        // Git builtin/fetch.c: warn_show_forced_updates, even with --quiet.
        eprintln!(
            "warning: fetch normally indicates which branches had a forced update,\nbut that check has been disabled; to re-enable, use '--show-forced-updates'\nflag or run 'git config fetch.showForcedUpdates true'"
        );
    }
    if opts.quiet {
        return;
    }
    let summary_width = widths.summary;
    let mut widths = widths.abbreviations.as_chunks::<2>().0.iter();
    let mut hash_range = String::new();
    let width = source_width(opts, rows);
    for row in rows {
        let abbrev = widths.next();
        if row.action == Action::Same && opts.verbose == 0 || row.dest.is_none() && opts.no_head && !opts.dry_run {
            continue;
        }
        let dst = row.dest.map_or(b"FETCH_HEAD".as_slice(), |name| name.as_bytes());
        let failed = conflicts.contains(dst);
        let flag = if failed { b'!' } else { row.action.flag() };
        if opts.porcelain {
            porcelain(out, flag, row.old.unwrap_or_else(Id::null), row.new, dst);
        } else {
            let mut err = io::stderr().lock();
            if !displayed {
                let _ = writeln!(err, "From {}", String::from_utf8_lossy(display_url(&transfer::anonymize(url))));
                displayed = true;
            }
            let (kind, source) = if let Some(short) = row.source.strip_prefix(b"refs/heads/") {
                ("branch", short)
            } else if let Some(short) = row.source.strip_prefix(b"refs/tags/") {
                ("tag", short)
            } else {
                ("branch", row.source)
            };
            let mut detail = "";
            hash_range.clear();
            let summary = match row.action {
                Action::New if row.dest.is_none() => kind,
                Action::New if row.source.starts_with(b"refs/heads/") => "[new branch]",
                Action::New if kind == "tag" => "[new tag]",
                Action::New => "[new ref]",
                Action::Tag => "[tag update]",
                Action::Same => "[up to date]",
                Action::Reject => {
                    detail = if dst.starts_with(b"refs/tags/") {
                        "  (would clobber existing tag)"
                    } else {
                        "  (non-fast-forward)"
                    };
                    "[rejected]"
                }
                Action::Advance | Action::Replace => {
                    let sep = if row.action == Action::Replace {
                        detail = "  (forced update)";
                        "..."
                    } else {
                        ".."
                    };
                    if let (Some(old), Some([a, b])) = (row.old, abbrev) {
                        use std::fmt::Write;
                        let _ = write!(hash_range, "{:.a$}{sep}{:.b$}", old.hex().as_str(), row.new.hex().as_str());
                    }
                    &hash_range
                }
            };
            if failed {
                detail = "  (unable to update local ref)";
            }
            let dst = pretty_ref(dst);
            let short_source = (opts.compact && source != dst).then(|| abbreviate(source, dst)).flatten();
            let short_dst = (opts.compact && short_source.is_none()).then(|| abbreviate(dst, source)).flatten();
            let source = short_source.as_deref().unwrap_or(source);
            let dst = short_dst.as_deref().unwrap_or(dst);
            let _ = writeln!(
                err,
                " {} {summary:<summary_width$} {:<width$} -> {}{detail}",
                char::from(flag),
                String::from_utf8_lossy(source),
                String::from_utf8_lossy(dst)
            );
        }
    }
}

fn wire_failure(error: &Error) -> bool {
    matches!(error.reason(), fori_core::Reason::Io { .. } | fori_core::Reason::Corrupt(_))
        || matches!(error.reason(), fori_core::Reason::Invalid(message) if message.starts_with("remote error: "))
}

// Git opens FETCH_HEAD before reading the advertisement. A failed wire
// transfer still invalidates yesterday's result; a preflight refusal must not.
fn failed_transfer<H: HashKind>(ctx: &Context<'_>, opts: &Options, error: Error) -> Result<ExitStatus> {
    if !opts.no_head
        && !opts.dry_run
        && !opts.append
        && let Err(open) = fetch_head::<H>(ctx, &[], b"", false)
    {
        if let fori_core::Reason::Io { action, path, source } = open.reason() {
            let path = path.strip_prefix(&ctx.cwd).unwrap_or(path);
            let message = source.to_string();
            let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
            eprintln!("error: cannot {action} '{}': {reason}", path.display());
            return Ok(ExitStatus::Negative);
        }
        return Err(open);
    }
    if matches!(error.reason(), fori_core::Reason::Io { action: "finish upload", .. }) {
        eprintln!("error: {error}");
        return Ok(ExitStatus::Failure);
    }
    Err(error)
}

fn check_receipt_tips<H: HashKind>(ctx: &Context<'_>, rows: &[Decided<'_, H>]) -> Result<()> {
    let tips: Vec<_> = rows.iter().filter(|r| r.entry != Entry::Tracking && r.action != Action::Same).collect();
    if !tips.is_empty() {
        let ids: Vec<_> = tips.iter().map(|r| r.new).collect();
        let mut present = Vec::new();
        ctx.objects::<H>()?.probe(&ids, &mut present)?;
        for (row, found) in tips.into_iter().zip(present) {
            if !found && !row.virtual_tree(fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?) {
                return Err(Error::invalid("fetched object disappeared before FETCH_HEAD publication"));
            }
        }
    }
    Ok(())
}

fn fetch_head<H: HashKind>(ctx: &Context<'_>, rows: &[Decided<'_, H>], url: &[u8], append: bool) -> Result<()> {
    fetch_head_with_tracking(ctx, rows, url, append, &[], None)
}

fn fetch_head_with_tracking<H: HashKind>(
    ctx: &Context<'_>,
    rows: &[Decided<'_, H>],
    url: &[u8],
    append: bool,
    original: &[Decided<'_, H>],
    expected: Option<&mut Vec<u8>>,
) -> Result<()> {
    let file = effects::fetch_head::FetchHead::open(&ctx.repo.layout.git_dir, append)?;
    // A concurrent immediate prune can retire loose tips while opening FETCH_HEAD.
    check_receipt_tips(ctx, original)?;
    check_receipt_tips(ctx, rows)?;
    // Keep the exact bytes submitted by pull, not a later view of the path.
    let mut scratch = Vec::new();
    let recording = expected.is_some();
    let data = expected.unwrap_or(&mut scratch);
    let start = data.len();
    let anonymous = transfer::anonymize(url);
    let url = display_url(&anonymous);
    for row in rows.iter().filter(|r| r.entry != Entry::Tracking) {
        data.extend_from_slice(row.new.hex().as_bytes());
        data.extend_from_slice(if row.entry == Entry::Merge { b"\t\t" } else { b"\tnot-for-merge\t" });
        if row.source != b"HEAD" {
            let (prefix, name) = if let Some(branch) = row.source.strip_prefix(b"refs/heads/") {
                (b"branch ".as_slice(), branch)
            } else if let Some(tag) = row.source.strip_prefix(b"refs/tags/") {
                (b"tag ".as_slice(), tag)
            } else if let Some(tracking) = row.source.strip_prefix(b"refs/remotes/") {
                (b"remote-tracking branch ".as_slice(), tracking)
            } else {
                (b"".as_slice(), row.source)
            };
            data.extend_from_slice(prefix);
            data.push(b'\'');
            data.extend_from_slice(name);
            data.extend_from_slice(b"' of ");
        }
        for &b in url {
            if b == b'\n' {
                data.extend_from_slice(b"\\n");
            } else {
                data.push(b);
            }
        }
        data.push(b'\n');
        if recording && data.len() > 64 << 20 {
            return Err(Error::invalid("input exceeds byte limit"));
        }
    }
    file.publish(&data[start..])
}
