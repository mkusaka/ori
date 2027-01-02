//! Choose object format from the advertisement, install objects, then publish
//! names. Checkout is separate so a failed checkout leaves a usable repository.
use crate::transfer::source::Peer;
use crate::{
    Context, ExitStatus, config,
    effects::refs,
    init, switch,
    transfer::{
        self,
        config::Remote,
        local,
        map::{Listing, Plan, Tags},
        receive,
        refspec::Spec,
    },
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_net::endpoint::Endpoint;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore, Target};
use fori_repo::{Config, Repository};
use std::{
    cell::Cell,
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Options<'a> {
    init: init::Options<'a>,
    origin: Option<&'a [u8]>,
    branch: Option<&'a [u8]>,
    revision: Option<Spec<'a>>,
    mirror: bool,
    filter: Option<fori_net::protocol::BlobFilter>,
    auto_filter: bool,
    reject_shallow: bool,
    active: Vec<OsString>,
    jobs: Option<usize>,
    remote_submodules: bool,
    shallow_submodules: bool,
    also_filter: Option<bool>,
    single: bool,
    depth: Option<fori_net::protocol::Depth>,
    no_checkout: bool,
    sparse: bool,
    no_tags: bool,
    local: Option<bool>,
    verbose: u8,
    progress: Option<bool>,
    copy: bool,
    shared: bool,
    bundle_uri: Option<&'a [u8]>,
    settings: Vec<(&'a [u8], &'a [u8])>,
    advertised: Vec<(Vec<u8>, Vec<u8>)>,
    dissociate: bool,
    borrowed: bool,
    alternates: Vec<PathBuf>,
    family: Option<fori_net::process::Family>,
    upload: Option<&'a OsStr>,
    server: Vec<Vec<u8>>,
}

pub(crate) mod bundles;
mod connectivity;
mod long;
pub(crate) mod modules;
mod recursive;
mod reference;
pub(crate) use reference::inherited;

fn storage_error(kind: &str, value: &[u8], error: Error) -> Error {
    if matches!(error.reason(), fori_core::Reason::Invalid(_)) {
        Error::invalid(format!("unknown {kind} storage format '{}'", String::from_utf8_lossy(value)))
    } else {
        error
    }
}

fn path(bytes: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(bytes))
}
enum LocalSource {
    Repository { git: PathBuf, worktree: Option<PathBuf> },
    Bundle(PathBuf),
}

// builtin/clone.c:get_repo_path_1: repositories precede bundles, and the
// optional suffix is for discovery only, not part of the stored origin URL.
fn local_source(cwd: &Path, dir: &Path) -> Result<Option<LocalSource>> {
    let suffixed = |suffix: &str| {
        let mut name = dir.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    use std::io::{ErrorKind, Read};
    let mut file = false;
    for root in [dir, &suffixed(".git")] {
        let meta = match root.metadata() {
            Ok(meta) => meta,
            Err(e)
                if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidFilename) =>
            {
                continue;
            }
            Err(e) => return Err(Error::io("stat", root, e)),
        };
        if meta.is_dir() {
            if let Some(git) = Repository::resolve_git_dir(cwd, &root.join(".git"))? {
                return Ok(Some(LocalSource::Repository { git, worktree: Some(root.to_owned()) }));
            }
        } else if meta.is_file() {
            // An unrelated file must not shadow a suffixed repository or bundle.
            file |= root == dir;
            let mut prefix = [0; 8];
            if meta.len() <= 8 {
                continue;
            }
            fs::File::open(root)
                .and_then(|mut f| f.read_exact(&mut prefix))
                .map_err(|e| Error::io("read gitfile signature", root, e))?;
            if &prefix != b"gitdir: " {
                continue;
            }
        } else {
            return Err(Error::invalid("not a regular clone source"));
        }
        if let Some(git) = Repository::resolve_git_dir(cwd, root)? {
            return Ok(Some(LocalSource::Repository { git, worktree: None }));
        }
    }
    let archive = suffixed(".bundle");
    if archive.is_file() {
        return Ok(Some(LocalSource::Bundle(archive)));
    }
    Ok(file.then(|| LocalSource::Bundle(dir.to_owned())))
}

pub(crate) fn guess(url: &[u8], bare: bool, bundle: bool) -> Result<PathBuf> {
    // Git dir.c:git_url_basename strips userinfo only in the authority.
    let mut url = url.windows(3).position(|v| v == b"://").and_then(|i| url.get(i + 3..)).unwrap_or(url);
    let authority = url.split(|&b| b == b'/').next().unwrap_or_default();
    if let Some(at) = authority.iter().rposition(|&b| b == b'@') {
        url = url.get(at + 1..).unwrap_or_default();
    }
    while let Some((&end, rest)) = url.split_last()
        && (end == b'/' || end.is_ascii_whitespace())
    {
        url = rest;
    }
    if let Some(parent) = url.strip_suffix(b"/.git")
        && !parent.is_empty()
    {
        url = parent;
        while let Some(rest) = url.strip_suffix(b"/") {
            url = rest;
        }
    }
    if !url.contains(&b'/')
        && let Some(colon) = url.iter().rposition(|&b| b == b':')
        && let Some((host, port)) = url.split_at_checked(colon)
        && port.iter().skip(1).all(u8::is_ascii_digit)
    {
        url = host;
    }
    let name = url.rsplit(|&b| b == b'/' || b == b':').next().unwrap_or_default();
    let suffix = if bundle { b".bundle".as_slice() } else { b".git" };
    let name = name.strip_suffix(suffix).unwrap_or(name);
    if name.is_empty() {
        return Err(Error::invalid("cannot guess clone directory"));
    }
    let mut dir = Vec::new();
    let mut space = false;
    for &byte in name.iter().chain(if bare { b".git".as_slice() } else { b"" }) {
        if byte <= b' ' {
            space = !dir.is_empty();
        } else {
            if space {
                dir.push(b' ');
                space = false;
            }
            dir.push(byte);
        }
    }
    if matches!(dir.as_slice(), b"" | b"." | b"..") {
        return Err(Error::invalid("cannot guess clone directory"));
    }
    Ok(path(&dir).to_owned())
}

pub(crate) fn run(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [arg] = args
        && let Some(all) = long::completion(arg.as_bytes())
    {
        return long::complete(ctx.out, all);
    }
    run_at(ctx, args, None, false)
}

fn run_at(
    ctx: &mut crate::Standalone<'_>,
    args: &[OsString],
    public: Option<&Path>,
    child: bool,
) -> Result<ExitStatus> {
    let Some((format, request, peer)) = prepare(&ctx.cwd, &mut ctx.config, &ctx.overrides, args, public, child)? else {
        return crate::help::usage_error(b"clone");
    };
    match format {
        Format::Sha1 => recursive::create::<Sha1>(request, peer, ctx.out),
        Format::Sha256 => recursive::create::<Sha256>(request, peer, ctx.out),
    }
}

fn prepare<'a>(
    cwd: &'a Path,
    config: &'a mut Config,
    overrides: &'a [OsString],
    args: &'a [OsString],
    public: Option<&Path>,
    child: bool,
) -> Result<Option<(Format, Request<'a>, Source)>> {
    let mut opts = Options::default();
    let mut reject_shallow = None;
    let mut single = None;
    let mut revision = None;
    let mut jobs = -1;
    let mut ref_storage = None;
    let mut object_storage = None;
    let mut depth = None;
    let mut since = None;
    let mut exclusions = Vec::new();
    let mut required_refs = Vec::new();
    let mut optional_refs = Vec::new();
    let mut args = args.iter().map(|s| s.as_bytes());
    // Options can follow the source URL until -- or --end-of-options.
    let mut operands = Vec::with_capacity(2);
    let mut short: &[u8] = &[];
    loop {
        let (key, value) = if !short.is_empty() {
            let (key, rest) = short.split_at(1);
            short = rest;
            (key, None)
        } else {
            let Some(arg) = args.next() else { break };
            match arg {
                b"--" | b"--end-of-options" => break,
                [b'-', b'-', ..] => {
                    let mut split = arg.splitn(2, |&b| b == b'=');
                    let Some(key) = long::resolve(split.next().unwrap_or_default())? else { return Ok(None) };
                    (key, split.next())
                }
                [b'-', rest @ ..] if !rest.is_empty() => {
                    if long::typo(rest) {
                        eprintln!("error: use two dashes for a long clone option");
                        return Ok(None);
                    }
                    short = rest;
                    continue;
                }
                _ => {
                    if operands.len() == 2 {
                        return Ok(None);
                    }
                    operands.push(arg);
                    continue;
                }
            }
        };
        // A value-taking switch ends its cluster and owns the entire suffix, including '='.
        macro_rules! required {
            () => {
                if !short.is_empty() {
                    std::mem::take(&mut short)
                } else if let Some(raw) = value.or_else(|| args.next()) {
                    raw
                } else {
                    eprintln!("error: clone option requires a value");
                    return Ok(None);
                }
            };
        }
        match key {
            b"o" | b"--origin" => opts.origin = Some(required!()),
            b"b" | b"--branch" => opts.branch = Some(required!()),
            b"--revision" => revision = Some(required!()),
            b"--template" => opts.init.template = Some(path(required!())),
            b"j" | b"--jobs" => {
                let Some(n) = fori_repo::config_integer(required!()).ok().and_then(|n| i32::try_from(n).ok()) else {
                    eprintln!("error: invalid number of clone jobs");
                    return Ok(None);
                };
                jobs = n;
            }
            b"--dissociate" if value.is_none() => opts.dissociate = true,
            b"--no-dissociate" if value.is_none() => opts.dissociate = false,
            b"--config" | b"c" => {
                let setting = required!();
                let mut fields = setting.splitn(2, |&b| b == b'=');
                let name = fields.next().unwrap_or_default();
                let value = fields.next().unwrap_or(b"true");
                let key = name.to_ascii_lowercase();
                if (key == b"http.proxy" || key.starts_with(b"remote.") && key.ends_with(b".proxy"))
                    && value.contains(&b'@')
                {
                    return Err(Error::unsupported("clone proxy credentials"));
                }
                if key == b"http.proxy" {
                    transfer::http::validate_proxy(value)?;
                }
                // Local clone settings must not grant trust to the source or change the planned layout.
                match key.as_slice() {
                    b"core.worktree"
                    | b"core.bare"
                    | b"core.repositoryformatversion"
                    | b"safe.directory"
                    | b"safe.barerepository"
                    | b"include.path" => return Err(Error::unsupported("clone repository configuration")),
                    key if key.starts_with(b"extensions.") || key.starts_with(b"includeif.") => {
                        return Err(Error::unsupported("clone repository configuration"));
                    }
                    _ => (),
                }
                opts.settings.push((name, value));
            }
            b"--bundle-uri" => opts.bundle_uri = Some(required!()),
            b"--reference" => required_refs.push(path(required!())),
            b"--reference-if-able" => optional_refs.push(path(required!())),
            b"--separate-git-dir" => opts.init.separate = Some(path(required!())),
            b"--filter" => {
                let raw = required!();
                if opts.auto_filter || raw == b"auto" && opts.filter.is_some() {
                    return Err(Error::invalid("an 'auto' filter is incompatible with any other filter"));
                }
                if raw == b"auto" {
                    opts.auto_filter = true;
                    continue;
                }
                let filter = receive::blob_filter(raw)?;
                opts.filter = Some(match opts.filter {
                    Some(previous) => previous.combine(filter)?,
                    None => filter,
                });
            }
            b"--depth" => depth = Some(required!()),
            b"--shallow-since" => since = Some(required!()),
            b"--shallow-exclude" => exclusions.push(required!()),
            b"--upload-pack" | b"u" => opts.upload = Some(OsStr::from_bytes(required!())),
            b"--server-option" => opts.server.push(required!().to_vec()),
            b"--ref-storage-format" | b"--ref-format" => ref_storage = Some(required!()),
            b"--object-storage-format" => object_storage = Some(required!()),
            b"--recurse-submodules" | b"--recursive" => {
                opts.active.push(OsStr::from_bytes(value.unwrap_or(b".")).to_owned());
            }
            _ if value.is_some() => {
                eprintln!("error: unexpected clone option value");
                return Ok(None);
            }
            b"--no-ref-storage-format" | b"--no-ref-format" => ref_storage = None,
            b"--no-object-storage-format" => object_storage = None,
            b"--bare" | b"--naked" => opts.init.bare = true,
            b"--no-bare" | b"--no-naked" => opts.init.bare = false,
            b"--mirror" | b"--no-mirror" => opts.mirror = key == b"--mirror",
            b"--no-depth" => depth = None,
            b"--no-shallow-since" => since = None,
            b"--no-shallow-exclude" => exclusions.clear(),
            b"--no-reference" => required_refs.clear(),
            b"--no-reference-if-able" => optional_refs.clear(),
            b"--no-filter" => {
                opts.filter = None;
                opts.auto_filter = false;
            }
            b"--no-config" => opts.settings.clear(),
            b"--no-template" => opts.init.template = None,
            b"--no-separate-git-dir" => opts.init.separate = None,
            b"--no-upload-pack" => opts.upload = None,
            b"--no-jobs" => jobs = 0,
            b"--no-branch" => opts.branch = None,
            b"--no-revision" => revision = None,
            b"--no-origin" => opts.origin = None,
            b"--no-server-option" => opts.server.clear(),
            b"--no-bundle-uri" => opts.bundle_uri = None,
            b"--progress" | b"--no-progress" => opts.progress = Some(key == b"--progress"),
            b"--no-quiet" | b"--no-verbose" => {
                opts.init.quiet = false;
                opts.verbose = 0;
            }
            b"q" | b"--quiet" => {
                opts.init.quiet = true;
                opts.verbose = 0;
            }
            b"v" | b"--verbose" => {
                opts.init.quiet = false;
                opts.verbose = (opts.verbose + 1).min(3);
            }
            b"4" | b"--ipv4" => opts.family = Some(fori_net::process::Family::V4),
            b"6" | b"--ipv6" => opts.family = Some(fori_net::process::Family::V6),
            b"n" | b"--no-checkout" => opts.no_checkout = true,
            b"--checkout" | b"--no-no-checkout" => opts.no_checkout = false,
            b"--sparse" => opts.sparse = true,
            b"--no-sparse" => opts.sparse = false,
            b"--single-branch" => single = Some(true),
            b"--no-single-branch" => single = Some(false),
            b"--tags" | b"--no-tags" => opts.no_tags = key == b"--no-tags",
            b"l" | b"--local" => opts.local = Some(true),
            b"--no-local" => opts.local = Some(false),
            b"--shallow-submodules" | b"--no-shallow-submodules" => {
                opts.shallow_submodules = key == b"--shallow-submodules"
            }
            b"--remote-submodules" => opts.remote_submodules = true,
            b"--no-remote-submodules" => opts.remote_submodules = false,
            b"--also-filter-submodules" => opts.also_filter = Some(true),
            b"--no-also-filter-submodules" => opts.also_filter = Some(false),
            b"--no-recurse-submodules" | b"--no-recursive" => opts.active.clear(),
            b"--reject-shallow" => reject_shallow = Some(true),
            b"--no-reject-shallow" => reject_shallow = Some(false),
            b"--hardlinks" | b"--no-no-hardlinks" => opts.copy = false,
            b"--no-hardlinks" => opts.copy = true,
            b"s" | b"--shared" => opts.shared = true,
            b"--no-shared" => opts.shared = false,
            _ => {
                eprintln!("error: unknown clone option");
                return Ok(None);
            }
        }
    }
    // Git derives the implied settings from the final mirror flag, not each occurrence.
    if opts.mirror {
        opts.init.bare = true;
        opts.no_tags = true;
    }
    if !opts.settings.is_empty() {
        let mut settings = Vec::new();
        for &(name, value) in &opts.settings {
            settings.push(OsStr::from_bytes(&[name, b"=", value].concat()).to_owned());
        }
        settings.extend_from_slice(overrides);
        *config = Config::standalone(cwd, &settings)?;
    }
    for (source, key, value) in config.entries() {
        if matches!(key, b"branch.autosetuprebase" | b"branch.autosetupmerge") {
            transfer::config::check_branch_default(source, key, value)?;
        }
    }
    let recursive = !opts.active.is_empty();
    if recursive {
        if jobs != -1 {
            opts.jobs = Some(usize::try_from(jobs).map_err(|_| Error::unsupported("negative recursive clone jobs"))?);
        }
        if !required_refs.is_empty() && !optional_refs.is_empty() {
            return Err(Error::invalid(
                "clone --recursive is not compatible with both --reference and --reference-if-able",
            ));
        }
        opts.active.sort_unstable();
        opts.active.dedup();
        if config.pathspec(b"", &opts.active)?.needs_attributes() {
            return Err(Error::unsupported("attribute submodule.active pathspec"));
        }
    }
    opts.reject_shallow = reject_shallow.unwrap_or(config.boolean("clone.rejectshallow", false)?);
    let mut args = operands.into_iter().chain(args);
    let Some(raw) = args.next() else { return Ok(None) };
    if let Some(value) = ref_storage {
        opts.init.set_storage(value).map_err(|e| storage_error("ref", value, e))?;
    }
    if let Some(value) = object_storage {
        opts.init.object_storage = Some(init::object_storage(value).map_err(|e| storage_error("object", value, e))?);
    }
    opts.init.storage_env()?;
    if opts.init.refs.is_none() {
        let (refs, uri) = init::default_storage(config)?;
        opts.init.refs = Some(refs);
        opts.init.ref_uri = uri;
    }
    if opts.init.ref_uri.is_some()
        && (recursive
            || opts.sparse
            || !opts.settings.is_empty()
            || opts.bundle_uri.is_some()
            || opts.init.separate.is_some()
            || std::env::var_os("GIT_REF_STORAGE_FORMAT")
                .or_else(|| std::env::var_os("GIT_REFERENCE_BACKEND"))
                .is_some_and(|v| Some(v.as_bytes()) != opts.init.ref_uri.as_deref()))
    {
        return Err(Error::unsupported("combined alternate reference clone"));
    }
    let candidate = cwd.join(path(raw));
    let source =
        if raw.is_empty() || raw.windows(3).any(|w| w == b"://") { None } else { local_source(cwd, &candidate)? };
    let display = match args.next() {
        Some(value) => path(value).to_owned(),
        None => guess(raw, opts.init.bare, matches!(source, Some(LocalSource::Bundle(_))))?,
    };
    let dest = cwd.join(&display);
    if args.next().is_some() {
        return Ok(None);
    }
    // Scalar values replace earlier values; exclusions accumulate until explicitly cleared.
    let by_revision = since.is_some() || !exclusions.is_empty();
    if depth.is_some() || by_revision {
        if opts.bundle_uri.is_some() {
            return Err(Error::invalid(
                "options '--bundle-uri' and '--depth/--shallow-since/--shallow-exclude' cannot be used together",
            ));
        }
        opts.depth = Some(if let Some(value) = depth {
            fori_net::protocol::Depth::Absolute(transfer::shallow::number(value)?)
        } else {
            transfer::shallow::revisions(since, &exclusions)?
        });
    }
    if opts.auto_filter && (opts.bundle_uri.is_some() || recursive) {
        return Err(Error::unsupported("automatic filter with bundle or recursive clone"));
    }
    if opts.bundle_uri.is_some() && (opts.filter.is_some() || opts.mirror) {
        return Err(Error::unsupported("bundle URI with depth, filter or mirror"));
    }
    if let Some(raw) = revision {
        if opts.branch.is_some() {
            return Err(Error::invalid("options '--revision' and '--branch' cannot be used together"));
        }
        if opts.mirror {
            return Err(Error::invalid("options '--revision' and '--mirror' cannot be used together"));
        }
        let spec = Spec::fetch(raw)
            .map_err(|_| Error::invalid(format!("invalid refspec '{}'", String::from_utf8_lossy(raw))))?;
        if spec.destination.is_some() || spec.wildcard() || spec.mode == transfer::refspec::Mode::Exclude {
            return Err(Error::unsupported("clone revision must have one source and no destination"));
        }
        opts.revision = Some(spec);
    } else {
        opts.single = single.unwrap_or(opts.depth.is_some());
    }
    if opts.also_filter == Some(true) && (!recursive || opts.filter.is_none()) {
        return Err(Error::invalid("--also-filter-submodules requires --filter and --recurse-submodules"));
    }
    if opts.init.bare && opts.init.separate.is_some() {
        return Err(Error::invalid("options '--bare' and '--separate-git-dir' cannot be used together"));
    }
    if opts.sparse
        && (opts.init.bare
            || recursive
            || std::env::var_os("GIT_INDEX_FILE").is_some()
            || std::env::var_os("GIT_WORK_TREE").is_some())
    {
        return Err(Error::unsupported("combined sparse clone options or external index/worktree"));
    }
    if dest.is_symlink()
        || dest.exists()
            && (!dest.is_dir() || fs::read_dir(&dest).map_err(|e| Error::io("inspect", &dest, e))?.next().is_some())
    {
        return Err(Error::invalid(format!(
            "destination path '{}' already exists and is not an empty directory.",
            display.display()
        )));
    }
    // A recursive clone initializes child repositories in-process, before
    // discover_child can isolate their paths. Never reuse a caller's index,
    // object directory or other repository-local overrides at that stage.
    if recursive
        && crate::rev_parse::LOCAL_ENV.split(|&b| b == b'\n').any(|name| {
            !matches!(name, b"" | b"GIT_CONFIG_PARAMETERS" | b"GIT_CONFIG_COUNT" | b"GIT_PREFIX")
                && std::env::var_os(OsStr::from_bytes(name)).is_some()
        })
    {
        return Err(Error::unsupported("recursive clone with repository-local environment"));
    }
    // Git builtin/clone.c: GIT_WORK_TREE makes the destination the
    // administrative directory, without installing a .git pointer file.
    if !opts.init.bare
        && let Some(value) = std::env::var_os("GIT_WORK_TREE")
    {
        let worktree = cwd.join(&value);
        if worktree.exists() || worktree.is_symlink() {
            return Err(Error::invalid(format!("working tree '{}' already exists.", value.to_string_lossy())));
        }
        if opts.init.separate.is_some()
            || recursive
            || dest.exists()
            || dest.starts_with(&worktree)
            || worktree.starts_with(&dest)
        {
            return Err(Error::unsupported("combined clone destinations with GIT_WORK_TREE"));
        }
        opts.init.git_dir = Some(dest.clone());
        opts.init.worktree = Some(worktree);
    }
    let object_env =
        std::env::var_os("GIT_OBJECT_STORAGE_FORMAT").or_else(|| std::env::var_os("GIT_DEFAULT_OBJECT_STORAGE_FORMAT"));
    let storage = opts
        .init
        .object_storage
        .or_else(|| object_env.as_deref().map(OsStrExt::as_bytes))
        .or_else(|| config.get("init.defaultobjectstorageformat"));
    let custom_storage = Repository::object_payload(storage.unwrap_or(b"files"))?.is_some();
    let mut fallback = false;
    let name = opts.origin.or_else(|| config.get("clone.defaultremotename")).unwrap_or(b"origin");

    crate::remote::validate(name)?;
    // Clone takes a repository, never a remote nickname. Apply insteadOf to
    // the spelling that will be recorded, not to a relative filesystem path.
    let original = if source.is_some() { candidate.as_os_str().as_bytes() } else { raw };
    if source.is_none() && !raw.contains(&b':') && transfer::config::vcs_url(config, name, raw)?.is_none() {
        return Err(Error::invalid(format!("repository '{}' does not exist", String::from_utf8_lossy(raw))));
    }
    let rewritten = transfer::config::rewrite(config, original, b".insteadof")?;
    let mut url = rewritten.as_deref().unwrap_or(original).to_vec();
    let mut local = None;
    let server = transfer::server::Options::select(config, name, &opts.server)?;
    let mut direct = None;
    let mut bundle = None;
    let vcs = transfer::config::vcs_url(config, name, &url)?;
    let transport = vcs.as_deref().unwrap_or(&url);
    let endpoint = Endpoint::parse_user(transport)?;
    let helper = matches!(endpoint, Endpoint::Helper { .. });
    if child && matches!(endpoint, Endpoint::Helper { .. } | Endpoint::External { .. }) {
        return Err(Error::invalid("submodule cannot start remote helper"));
    }
    if helper {
        transfer::check_url(config, transport)?;
    }
    // Refuse an invalid repository route before contacting an independent bundle server.
    if opts.bundle_uri.is_some() && matches!(endpoint, Endpoint::Http | Endpoint::Https) {
        transfer::check_remote_url(config, name, &url)?;
    }
    let daemon = matches!(endpoint, Endpoint::Git(_));
    if daemon {
        // Check transport policy before announcing the clone.
        transfer::check_url(config, &url)?;
    }
    // Git collects required references first, then optional ones, then source alternates.
    let mut references = Vec::new();
    for (names, optional) in [(required_refs, false), (optional_refs, true)] {
        if recursive && !names.is_empty() {
            opts.settings.push((b"submodule.alternatelocation", b"superproject"));
            opts.settings.push((b"submodule.alternateerrorstrategy", if optional { b"info" } else { b"die" }));
        }
        for name in names {
            if let Some(root) = reference::locate(cwd, name, optional)? {
                references.push((name, root));
            }
        }
    }
    if let Endpoint::Local(dir) = endpoint {
        let dir = cwd.join(dir);
        let source = if rewritten.is_some() { local_source(cwd, &dir)? } else { source };
        url = dir.as_os_str().as_bytes().to_vec();
        if let Some(LocalSource::Bundle(archive)) = source {
            transfer::check_url(config, &url)?;
            bundle = Some(archive);
        } else if opts.local != Some(false)
            && let Some(LocalSource::Repository { git: source, worktree }) = source
        {
            if opts.auto_filter {
                return Err(Error::invalid("--filter=auto requires a negotiated promisor; use --no-local"));
            }
            // Local clone checks ownership of the source git directory,
            // not its worktree. Resolve a gitfile without probing parents.
            // Keep the unsuffixed spelling for the remote URL.
            let inherited = opts.init.separate.is_some() && std::env::var_os("GIT_DIR").is_some();
            if inherited
                && ["GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_INDEX_FILE"]
                    .iter()
                    .any(|name| std::env::var_os(name).is_some())
            {
                return Err(Error::unsupported("separate clone with repository path overrides"));
            }
            let source_args = reference::protected(cwd, config, overrides);
            let repo = if let Some(root) = worktree.filter(|_| inherited) {
                // A submodule helper's GIT_DIR describes the caller, not the clone source.
                Repository::discover_child(&root, &source_args)?
            } else if opts.init.ref_uri.is_some() {
                let repo = Repository::discover_before_init(
                    &source,
                    &fori_repo::DiscoverOptions { overrides: &source_args, ..Default::default() },
                )?;
                if repo.layout.ref_payload.is_some() {
                    return Err(Error::unsupported("alternate reference clone source"));
                }
                repo
            } else if inherited {
                // Bare sources have no child worktree to discover.
                Repository::discover_with(
                    &source,
                    &fori_repo::DiscoverOptions {
                        git_dir: Some(&source),
                        overrides: &source_args,
                        ..Default::default()
                    },
                )?
            } else {
                Repository::discover(&source, &source_args)?
            };
            let layout = &repo.layout;
            let root = source.canonicalize().map_err(|e| Error::io("resolve", &source, e))?;
            if layout.git_dir != root {
                return Err(Error::invalid("not a local repository"));
            }
            if layout.partial_clone.is_some() || !layout.alternates.is_empty() {
                return Err(Error::unsupported("local clone of partial or environment alternate database"));
            }
            // Git builtin/clone.c: non-default stores must transfer through
            // the service, never hardlink the discovery marker directory.
            if custom_storage || layout.objects_dir != layout.common_dir.join("objects") {
                if opts.local == Some(true) {
                    return Err(Error::invalid("cannot perform local clone with non-default object storage format"));
                }
                fallback = true;
            } else if layout.common_dir.join("shallow").try_exists().map_err(|e| Error::io("stat", "shallow", e))? {
                if opts.reject_shallow {
                    return Err(Error::invalid("source repository is shallow, reject to clone."));
                }
                if opts.local == Some(true) {
                    eprintln!("warning: source repository is shallow, ignoring --local");
                }
            } else {
                opts.depth = None;
                local = Some(layout.objects_dir.clone());
                if opts.shared {
                    // A shared clone records the user's absolute spelling,
                    // while explicit --reference entries use real paths.
                    opts.alternates.push(if layout.git_dir == layout.common_dir {
                        source.join("objects")
                    } else {
                        layout.objects_dir.clone()
                    });
                } else {
                    reference::inherited(&layout.objects_dir, &mut opts.alternates)?;
                }
                // A borrowed store needs the reachable closure; without one, preserve normal local copy checks.
                if opts.dissociate && (!references.is_empty() || !opts.alternates.is_empty()) {
                    opts.borrowed = !opts.alternates.is_empty();
                    opts.alternates.clear();
                    local = None;
                }
                // No service process is necessary for an ordinary local
                // copy. Leave filtered advertisements and custom protocol
                // or upload-pack behavior to the requested service.
                if local.is_some()
                    && opts.upload.is_none()
                    && server.empty()
                    && opts.filter.is_none()
                    && std::env::var_os("GIT_NAMESPACE").is_none()
                    && std::env::var_os("GIT_TEST_PROTOCOL_VERSION").is_none()
                    && config.raw("protocol.version").is_none()
                    && !repo
                        .config
                        .entries()
                        .any(|(_, k, _)| k.starts_with(b"uploadpack.") || k == b"transfer.hiderefs")
                {
                    transfer::check_url(config, &url)?;
                    direct = Some(repo.layout);
                }
            }
        }
    }
    if opts.depth.is_some() && depth.is_some() && by_revision {
        return Err(Error::invalid("deepen and deepen-since (or deepen-not) cannot be used together"));
    }
    if opts.init.ref_uri.is_some() && direct.is_none() {
        return Err(Error::unsupported("alternate reference clone through a service"));
    }
    let remote = Remote::new(name, url);
    if opts.revision.is_some() && !remote.field(config, b".fetch")?.is_empty() {
        return Err(Error::unsupported("clone revision with additional fetch mappings"));
    }
    let seed =
        opts.bundle_uri.map(|uri| bundles::prepare(config, cwd, uri, &dest)).transpose()?.flatten().map(Box::new);
    if !opts.init.quiet {
        eprintln!(
            "Cloning into {}'{}'...",
            if opts.init.bare { "bare repository " } else { "" },
            public.unwrap_or(&display).display()
        );
    }
    if local.is_some() {
        for (option, present) in [
            ("--depth", depth.is_some()),
            ("--shallow-since", since.is_some()),
            ("--shallow-exclude", !exclusions.is_empty()),
            ("--filter", opts.filter.is_some()),
        ] {
            if present {
                eprintln!("warning: {option} is ignored in local clones; use file:// instead.");
            }
        }
    }
    if fallback {
        eprintln!("warning: falling back to non-local clone because of non-default object storage format");
    }
    let (format, peer) = if let Some(layout) = direct {
        (layout.format, Source::Local(Box::new(layout)))
    } else if let Some(path) = bundle {
        // Never fall through to upload-pack if the chosen bundle is invalid or replaced.
        let peer = Peer::Bundle(crate::bundle::Source::open(&path)?);
        (peer.format(), Source::Remote(Box::new(peer)))
    } else {
        let mut peer = transfer::contact(
            config,
            cwd,
            (name, &remote.url),
            opts.upload,
            opts.family,
            None,
            transfer::Request::Clone {
                controls: transfer::Controls {
                    verbose: opts.verbose,
                    quiet: opts.init.quiet,
                    progress: opts.progress,
                    depth: opts.depth.as_ref(),
                    atomic: false,
                },
                snapshot: if !helper {
                    None
                } else if let Some(spec) = opts.revision {
                    Some(transfer::Snapshot::Revision { source: spec.source, bare: opts.init.bare })
                } else if !opts.single {
                    Some(transfer::Snapshot::All {
                        config,
                        bare: opts.init.bare,
                        // A mirror selects tags through refs/* even with implicit --no-tags.
                        skip_tags: !opts.mirror
                            && opts.no_tags
                            && opts.branch.is_none()
                            && remote.field(config, b".fetch")?.is_empty(),
                    })
                } else if remote.field(config, b".fetch")?.is_empty() {
                    Some(transfer::Snapshot::Single {
                        config,
                        bare: opts.init.bare,
                        name: opts.branch,
                        no_tags: opts.no_tags,
                    })
                } else {
                    None
                },
            },
        )?
        .ok_or_else(|| Error::invalid(transfer::INITIAL_CONTACT))?;
        if let Peer::Wire(wire) = &mut peer {
            let offered = transfer::promisor::negotiate(config, wire, Some((name, &mut opts.advertised)))?;
            if opts.auto_filter {
                opts.filter = Some(transfer::promisor::automatic(offered)?);
            }
        }
        if matches!(peer, Peer::Helper(_)) && opts.filter.is_some() {
            return Err(Error::unsupported("filtered batch helper clone"));
        }
        let peer = server.apply(peer)?;
        (peer.format(), Source::Remote(Box::new(peer)))
    };
    if opts.auto_filter && opts.filter.is_none() {
        return Err(Error::invalid("--filter=auto requires a negotiated promisor"));
    }
    if !references.is_empty() {
        if local.is_none() && !opts.dissociate {
            if config.raw("core.alternaterefscommand").is_some()
                || config.get("core.alternaterefsprefixes").is_some_and(|s| s.iter().any(|b| b"*?[".contains(b)))
            {
                return Err(Error::unsupported("clone reference with custom enumeration"));
            }
            if let Some(filter) = opts.filter
                && (opts.depth.is_some()
                    || filter.omits_trees()
                    || !matches!(&peer, Source::Remote(remote) if matches!(**remote, Peer::Wire(_))))
            {
                return Err(Error::unsupported("filtered reference requires a full-history wire clone with trees"));
            }
        }
        let source_args = reference::protected(cwd, config, overrides);
        let mut dirs = Vec::new();
        for (name, root) in references {
            // A helper or concurrent writer could have redirected the reference during discovery.
            let dir = root.join("objects");
            if reference::resolve(cwd, &source_args, name, false, format)?.as_ref() != Some(&dir) {
                return Err(Error::invalid("clone reference changed during discovery"));
            }
            if opts.dissociate {
                opts.borrowed = true;
            } else {
                dirs.push(dir);
            }
        }
        opts.alternates.splice(..0, dirs);
    }
    // An insteadOf rule selects the transport, not the URL recorded in
    // the new repository. A local path still needs its absolute spelling.
    let original = (original != remote.url).then(|| original.to_vec());
    let request = Request { cwd, config, dest, local, opts, remote, original, overrides, seed };
    Ok(Some((format, request, peer)))
}

struct Request<'a> {
    seed: Option<Box<bundles::Seed>>,
    cwd: &'a Path,
    config: &'a Config,
    dest: PathBuf,
    local: Option<PathBuf>,
    opts: Options<'a>,
    remote: Remote<'a>,
    original: Option<Vec<u8>>,
    overrides: &'a [OsString],
}

enum Source {
    Local(Box<fori_repo::Layout>),
    Remote(Box<Peer>),
}

struct Selection<H: HashKind> {
    listing: Listing<H>,
    single: Option<Listing<H>>,
    session: Option<transfer::source::Download<H>>,
    branch: Option<Vec<u8>>,
    revision: Option<Vec<u8>>,
    head: Option<Id<H>>,
    prefix: Vec<u8>,
    mapping: Option<Vec<u8>>,
}

fn select<H: HashKind>(request: &Request<'_>, peer: Source) -> Result<Selection<H>> {
    let config = request.config;
    let opts = &request.opts;
    let remote = &request.remote;
    let (mut listing, session) = match peer {
        Source::Local(layout) => (Listing::<H>::local(&layout)?, None),
        Source::Remote(mut peer) => {
            if let Some(spec) = opts.revision {
                // A raw want has no ref prefix. Ask only for HEAD to learn the server's format.
                let raw = Id::<H>::from_hex(spec.source).is_some();
                transfer::server::fetch_prefixes::<H>(&mut peer, &[spec], &[], &[], false, raw)
                    .map_err(transfer::transport_error)?;
            } else {
                let configured =
                    remote.field(config, b".fetch")?.into_iter().map(Spec::fetch).collect::<Result<Vec<_>>>()?;
                if !configured.is_empty() {
                    transfer::server::fetch_prefixes::<H>(&mut peer, &configured, &[], &[], false, false)
                        .map_err(transfer::transport_error)?;
                }
                transfer::server::clone_prefixes(&mut peer, opts.branch, !opts.no_tags, opts.mirror, opts.single)
                    .map_err(transfer::transport_error)?;
            }
            let (listing, session) = Listing::<H>::read(*peer)?;
            (listing, Some(session))
        }
    };
    if let Some(transfer::source::Download::Bundle(source)) = &session
        && !source.header.prerequisites.is_empty()
    {
        return Err(Error::invalid("Repository lacks these prerequisite commits"));
    }
    // Git guess_remote_head: bundles and detached server HEADs can both
    // lack a symref even though a branch names the advertised commit.
    if opts.revision.is_none() && listing.head.is_none() {
        let remote_head = listing.advertised().find_map(|(name, id)| (name == b"HEAD").then_some(id));
        if let Some(id) = remote_head {
            let matching = listing.advertised().filter_map(|(name, oid)| (oid == id).then_some(name));
            listing.head = transfer::guess_head(config, matching).map(<[u8]>::to_vec);
        }
    }
    if let Some(depth) = &opts.depth
        && !session.as_ref().is_some_and(|s| s.supports_depth_request(depth))
    {
        return Err(Error::unsupported("server lacks required shallow capabilities"));
    }
    if opts.filter.is_some() && !opts.alternates.is_empty() && session.as_ref().is_some_and(|s| s.shallow()) {
        return Err(Error::unsupported("filtered clone reference with shallow source"));
    }
    if opts.reject_shallow && session.as_ref().is_some_and(|s| s.shallow()) {
        return Err(Error::invalid("source repository is shallow, reject to clone."));
    }
    if let Some(spec) = opts.revision {
        // Use fetch's exact ID and shorthand precedence, but never install a destination ref.
        let selected = Plan::select(&listing, remote, &[spec], &[], Tags::None, None).map_err(|_| {
            Error::invalid(format!(
                "Remote revision {} not found in upstream {}",
                String::from_utf8_lossy(spec.source),
                String::from_utf8_lossy(remote.name)
            ))
        })?;
        let [row] = selected.rows.as_slice() else { return Err(Error::invalid("ambiguous clone revision")) };
        let id = row.id;
        if id.is_null() {
            return Err(Error::invalid("null clone revision"));
        }
        if matches!(&session, Some(transfer::source::Download::Wire(wire)) if !wire.allows_unadvertised())
            && !listing.advertised().any(|(_, tip)| tip == id)
        {
            return Err(receive::unadvertised(id));
        }
        let revision = Some(row.source.to_vec());
        listing.head = None;
        return Ok(Selection {
            listing,
            single: None,
            session,
            branch: None,
            revision,
            head: Some(id),
            prefix: Vec::new(),
            mapping: None,
        });
    }
    let find = |name: &[u8]| listing.advertised().find_map(|(key, id)| (key == name).then_some(id));
    // builtin/clone.c: a bundle may advertise branches but no HEAD. Use
    // the local initial branch, checking it out only if it was advertised.
    let mut branch = listing.head.clone().or_else(|| {
        find(b"HEAD").is_none().then(|| [b"refs/heads/".as_slice(), &init::default_branch(config)].concat())
    });
    let mut tag = None;
    if !opts.init.quiet && opts.branch.is_none() && listing.advertised().next().is_none() {
        eprintln!("warning: You appear to have cloned an empty repository.");
    }
    if let Some(short) = opts.branch {
        let full = [b"refs/heads/", short].concat();
        if find(&full).is_some() {
            branch = Some(full);
        } else {
            let full = [b"refs/tags/", short].concat();
            if find(&full).is_none() {
                return Err(Error::invalid(format!(
                    "Remote branch {} not found in upstream {}",
                    String::from_utf8_lossy(short),
                    String::from_utf8_lossy(remote.name)
                )));
            }
            tag = Some(full);
            branch = None;
        }
    }
    let head = branch.as_deref().or(tag.as_deref()).map_or_else(|| find(b"HEAD"), find);
    let short = branch.as_deref().and_then(|n| n.strip_prefix(b"refs/heads/"));
    if branch.is_some() && short.is_none() {
        return Err(Error::invalid("invalid remote HEAD"));
    }
    let bare = opts.init.bare;
    let prefix = if bare { b"refs/heads/".to_vec() } else { [b"refs/remotes/", remote.name, b"/"].concat() };
    let mapping = if opts.mirror {
        Some(b"+refs/*:refs/*".to_vec())
    } else if opts.single
        && let Some(tag) = tag.as_deref()
    {
        Some([b"+".as_slice(), tag, b":", tag].concat())
    } else {
        // A detached single-branch clone has no branch to track on later fetches.
        let suffix = if opts.single { short } else { Some(b"*".as_slice()) };
        suffix.map(|name| [b"+refs/heads/".as_slice(), name, b":", &prefix, name].concat())
    };
    // Local copying bypasses ls-refs. A v2 explicit single branch would
    // not advertise HEAD, unlike v0/v1 even when selecting the same branch.
    if session.is_none()
        && opts.single
        && opts.branch.is_some()
        && matches!(transfer::version(config)?, fori_net::process::Version::V2)
    {
        listing.head = None;
    }
    // The initial selection can be narrower than the persistent mirror refspec.
    let single = opts.single.then(|| {
        let name = branch.as_deref().or(tag.as_deref());
        // A detached helper clone can still have a private destination for HEAD itself.
        let private = matches!(&session, Some(transfer::source::Download::Bundle(s)) if !s.helper_refspecs.is_empty());
        listing.only(name.or_else(|| private.then_some(b"HEAD".as_slice())))
    });
    Ok(Selection { listing, single, session, branch, revision: None, head, prefix, mapping })
}

// Compare the immediate links too: resolving to the same commit on another branch
// does not authorize checkout or a post-checkout hook for the selected HEAD.
fn verify_head<H: HashKind>(refs: &dyn RefStore<H>, branch: Option<&[u8]>, tip: Option<Id<H>>) -> Result<()> {
    let head = RefName::new(b"HEAD")?;
    let name = if let Some(full) = branch {
        if !matches!(refs.read(head)?, Some(Target::Symbolic(target)) if target == full) {
            return Err(Error::invalid("HEAD changed during clone"));
        }
        RefName::qualified(full)?
    } else {
        head
    };
    match (refs.read(name)?, tip) {
        (Some(Target::Direct(id, _)), Some(expected)) if id == expected => Ok(()),
        (None, None) if branch.is_some() => Ok(()),
        _ => Err(Error::invalid("selected tip changed during clone")),
    }
}

// Release the download and publication frames before entering checkout.
struct Checkout<'a, H: HashKind> {
    ctx: Context<'a>,
    refs: Box<dyn RefStore<H>>,
    branch: Option<Vec<u8>>,
    store: fori_odb::ObjectStore<H>,
    id: Id<H>,
    url: Vec<u8>,
}

fn create<H: HashKind>(
    request: Request<'_>,
    peer: Source,
    out: &mut dyn Write,
    public: &Path,
    public_git: Option<&Path>,
    disputed: &Cell<bool>,
) -> Result<ExitStatus> {
    let opts = &request.opts;
    let recursive = !opts.active.is_empty();
    let quiet = opts.init.quiet;
    let also_filter = opts.also_filter.unwrap_or(request.config.boolean("clone.filtersubmodules", false)?);
    let policy = modules::Policy {
        jobs: opts.jobs,
        depth: opts.shallow_submodules.then_some(std::num::NonZeroU32::MIN),
        remote: opts.remote_submodules,
        progress: false,
        single: opts.single,
        refs: opts.init.refs,
        filter: opts.filter.filter(|_| also_filter),
    };
    let Some(checkout) = download::<H>(request, peer, out, disputed)? else {
        return Ok(ExitStatus::Success);
    };
    let Checkout { mut ctx, store, refs, branch, id, url } = *checkout;
    let first_checkout = fori_core::trace::region("clone", "first_checkout");
    let verify = || verify_head(&*refs, branch.as_deref(), Some(id)).inspect_err(|_| disputed.set(true));
    let tree = crate::revision::tree(&store, id, &mut Vec::new())?;
    let checked_out = switch::clone_checkout(&ctx, &store, tree, &verify).inspect_err(|error| {
        if matches!(error.reason(), fori_core::Reason::Locked(_)) {
            disputed.set(true);
        }
    })?;
    if !checked_out {
        disputed.set(true);
        return Ok(ExitStatus::Failure);
    }
    // Filters and post-index-change can run after the last pre-write check.
    verify()?;
    // builtin/clone.c:checkout retains the hook's actual nonzero code.
    let old = Id::<H>::null().hex();
    let (_, code) =
        ctx.hook_status(crate::effects::hooks::Hook::PostCheckout(old.as_str(), id.hex().as_str(), true))?;
    drop(first_checkout);
    if code != 0 {
        return Ok(ExitStatus::Code(code));
    }
    if !recursive {
        return Ok(ExitStatus::Success);
    }
    let staged = ctx.repo.layout.common_dir.clone();
    let actual = if let Some(git) = public_git {
        git.to_owned()
    } else {
        match (public.parent().map(Path::canonicalize), public.file_name()) {
            (Some(Ok(parent)), Some(name)) => parent.join(name).join(".git"),
            _ => return Err(Error::invalid("clone destination changed")),
        }
    };
    modules::populate::<H>(&mut ctx, &url, quiet, 0, policy, public, (&staged, &actual))
}

fn download<'a, H: HashKind>(
    request: Request<'_>,
    peer: Source,
    out: &'a mut dyn Write,
    disputed: &Cell<bool>,
) -> Result<Option<Box<Checkout<'a, H>>>> {
    let Selection { listing, single, mut session, branch, revision, head, prefix, mapping } =
        select::<H>(&request, peer)?;
    let Request { cwd, config, dest, local, opts, remote, original, overrides, mut seed } = request;
    if opts.bundle_uri.is_none()
        && opts.depth.is_none()
        && opts.filter.is_none()
        && !opts.mirror
        && (remote.url.starts_with(b"http://")
            || remote.url.starts_with(b"https://")
            || remote.url.starts_with(b"file://")
            || remote.url.starts_with(b"git://"))
        && config.boolean("transfer.bundleuri", false)?
        && let Some(transfer::source::Download::Wire(wire)) = session.as_mut()
    {
        let lines = wire.advertised_bundles().map_err(transfer::transport_error)?;
        // A local server is not the user: it cannot authorize reads of arbitrary files.
        if !lines.is_empty()
            && !remote.url.starts_with(b"git://")
            && (!remote.url.starts_with(b"file://") || transfer::allowed(config, "file", false)?)
        {
            seed = Some(Box::new(bundles::advertised(config, cwd, &remote.url, &dest, &lines)?));
        }
    }
    let recorded_url = original.as_deref().unwrap_or(&remote.url);
    let bare = opts.init.bare;
    let empty = listing.advertised().next().is_none();
    let short = branch.as_deref().and_then(|n| n.strip_prefix(b"refs/heads/"));
    let selected = single.as_ref().unwrap_or(&listing);
    let tags = if revision.is_none() && !opts.single && (!opts.no_tags || opts.branch.is_some()) {
        Tags::All
    } else {
        Tags::None
    };
    if opts.mirror
        && opts.branch.is_some()
        && let Some((name, _)) = selected.advertised().find(|(name, _)| name.starts_with(b"refs/tags/"))
    {
        return Err(Error::invalid(format!(
            "multiple updates for ref '{}' not allowed",
            String::from_utf8_lossy(name)
        )));
    }
    let mut selections = remote.field(config, b".fetch")?.into_iter().map(Spec::fetch).collect::<Result<Vec<_>>>()?;
    if let Some(spec) = &mapping {
        selections.push(Spec::fetch(spec)?);
    }
    // Publish imported refs with the checked clone mappings, never through the helper's GIT_DIR.
    let helper_specs;
    if let Some(transfer::source::Download::Bundle(source)) = &session {
        if !source.helper_refspecs.is_empty() {
            if selections.len() != usize::from(mapping.is_some()) {
                return Err(Error::unsupported("private helper clone with additional mappings"));
            }
            helper_specs = source.helper_refspecs.clone();
            for spec in &helper_specs {
                selections.push(Spec::fetch(spec)?);
            }
        } else if source.helper_head.is_some() && !opts.single && source.header.refs.len() > 2 {
            selections.push(Spec::fetch(b"refs/heads/*:refs/heads/*")?);
        }
    }
    let plan = if empty || selections.is_empty() {
        Plan::default()
    } else {
        Plan::select(selected, &remote, &[], &selections, tags, None)?
    };
    let origin = init::Origin {
        name: remote.name,
        url: recorded_url,
        fetch: mapping.as_deref().filter(|_| !bare || opts.mirror),
        mirror: opts.mirror,
        active: &opts.active,
        no_tags: opts.no_tags,
    };
    let sticky = !opts.active.is_empty() && config.boolean("submodule.stickyrecursiveclone", false)?;
    let init = init::Options { hash: Some(H::FORMAT), branch: short, origin: Some(origin), ..opts.init };
    // An explicit checkout branch need not be the server's HEAD. Fetch HEAD
    // first when requested, then the mapped tips in advertisement order.
    let wants_head = revision.is_none() && (!opts.single || opts.branch.is_none());
    let remote_head = listing.advertised().find_map(|(name, id)| (wants_head && name == b"HEAD").then_some(id));
    let tips: Vec<_> = remote_head.into_iter().chain(plan.rows.iter().map(|row| row.id)).chain(head).collect();
    // A pre-existing bare directory cannot be removed by the clone cleanup guard.
    if bare
        && dest.exists()
        && let Some(src) = local.as_deref()
    {
        connectivity::check(&fori_odb::ObjectStore::<H>::open(src, &Default::default())?, &tips)?;
    }
    let (git, _, mut pending) = init.create(cwd, &dest, config)?;
    if !opts.settings.is_empty()
        && let Some(origin) = &init.origin
    {
        // Git writes clone settings before the generated remote. In particular,
        // user fetch refspecs must precede the default mapping in config --get-all.
        let fields = [
            (b".url".as_slice(), Some(origin.url)),
            (b".tagOpt", origin.no_tags.then_some(b"--no-tags".as_slice())),
            (b".fetch", origin.fetch),
            (b".mirror", origin.mirror.then_some(b"true".as_slice())),
        ];
        let mut generated = fields
            .into_iter()
            .filter_map(|(suffix, value)| value.map(|v| ([b"remote.", origin.name, suffix].concat(), v)))
            .collect::<Vec<_>>();
        if H::FORMAT == Format::Sha256 {
            generated.push((b"extensions.objectformat".to_vec(), b"sha256"));
        }
        let path = git.join("config");
        for (key, value) in &generated {
            let request = config::Request::Pair {
                key,
                value: None,
                matcher: config::Matcher::Fixed(value),
                all: false,
                append: false,
            };
            if config::edit::apply(&path, request)? != config::Outcome::Changed {
                return Err(Error::invalid("generated remote config changed during clone"));
            }
        }
        for (key, value) in opts.settings.iter().copied().chain(generated.iter().map(|(k, v)| (k.as_slice(), *v))) {
            config::edit::apply(
                &path,
                config::Request::Pair {
                    key,
                    value: Some(value),
                    matcher: config::Matcher::Any,
                    all: false,
                    append: true,
                },
            )?;
        }
    }
    for (key, value) in &opts.advertised {
        config::edit::apply(
            &git.join("config"),
            config::Request::Pair { key, value: Some(value), matcher: config::Matcher::Any, all: false, append: false },
        )?;
    }
    // Cleanup must not remove a repository once another writer owns a ref or config in it.
    let mut keep = || {
        disputed.set(true);
        for directory in pending.drain(..) {
            directory.keep();
        }
    };
    // Only use identity to decide whether failure cleanup is safe. The locked
    // batch compares individual settings so unrelated peer edits can survive.
    let config_path = git.join("config");
    let initial_config = if !bare && short.is_some() {
        crate::prune_packed::Stamp::get(&config_path).inspect_err(|_| keep())?
    } else {
        None
    };
    // This is the private repository just initialized by this operation,
    // not a second discovery of an untrusted source directory.
    let worktree = (!bare).then(|| init.worktree.as_deref().unwrap_or(&dest));
    let options = fori_repo::DiscoverOptions { git_dir: Some(&git), worktree, overrides };
    let repo = if let Some(uri) = &init.ref_uri {
        let repo = Repository::discover_with_ref_dirs(worktree.unwrap_or(&dest), &options)?;
        if repo.config.get("extensions.refstorage") != Some(uri.as_slice())
            || Some(repo.layout.ref_storage) != init.refs
            || repo.layout.ref_payload.as_deref().is_none_or(|dir| git.join(dir) != repo.layout.ref_dirs().1)
        {
            return Err(Error::invalid("clone reference storage changed"));
        }
        repo
    } else {
        Repository::discover_with(worktree.unwrap_or(&dest), &options)?
    };
    let mut ctx = Context {
        repo,
        cwd: init.worktree.clone().unwrap_or(dest),
        out,
        optional_locks: true,
        overrides: overrides.to_vec(),
        git_dir: None,
        storage: Default::default(),
        author_env: None,
        paging: false,
    };
    if ctx.repo.layout.git_dir != git {
        return Err(Error::invalid("unexpected clone repository"));
    }
    crate::trace::local(&ctx.repo.config);
    if sticky {
        config::set_local(&ctx, b"submodule.recurse", Some(b"true"))?;
    }
    if !opts.alternates.is_empty() {
        local::borrow_objects(&opts.alternates, &ctx.repo.layout.objects_dir)?;
    }
    let refs = refs::store::<H>(&ctx)?;
    let store = ctx.objects::<H>()?;
    if opts.bundle_uri.is_some() || seed.is_some() {
        crate::effects::download::Download::prepare_bundles(&ctx.repo.layout.objects_dir)?;
    }
    let seeds = match seed {
        Some(source) => bundles::install(&ctx, *source, &*refs, &store, config, cwd)?,
        None => Vec::new(),
    };
    let accepted = match &session {
        Some(transfer::source::Download::Wire(wire)) => wire
            .accepted_promisors()
            .split(|&b| b == b';')
            .map(|name| {
                opts.advertised
                    .iter()
                    .find_map(|(key, value)| {
                        if value != name {
                            return None;
                        }
                        key.strip_prefix(b"remote.")?.strip_suffix(b".advertisedas")
                    })
                    .unwrap_or(name)
            })
            .collect::<Vec<_>>()
            .join(&b';'),
        _ => Vec::new(),
    };
    if opts.verbose > 1 && local.is_none() && matches!(session, Some(transfer::source::Download::Wire(_))) {
        // Use the final mapping, not another refspec scan for every advertised name.
        let mut names: std::collections::HashSet<_> = plan.rows.iter().map(|row| row.source).collect();
        if let (Some(name), Some(id)) = (&revision, head) {
            receive::report_want(&store, name, &id)?;
        } else if wants_head {
            names.insert(b"HEAD");
        }
        for (name, id) in listing.advertised() {
            if names.contains(name) {
                receive::report_want(&store, name, &id)?;
            }
        }
    }
    let mut options = receive::options::<H>(&ctx, true)?;
    options.clone_source(opts.reject_shallow);
    if let Some(filter) = opts.filter {
        options.filter = filter;
        receive::register(&ctx, remote.name, filter, opts.auto_filter)?;
        if local.is_none() && !session.as_ref().is_some_and(|s| s.supports_filter()) {
            eprintln!("warning: filtering not recognized by server, ignoring");
        }
        let mut marker = Vec::new();
        let mut append = |name: &[u8], id: Id<H>| {
            marker.extend_from_slice(id.hex().as_bytes());
            marker.push(b' ');
            marker.extend_from_slice(name);
            marker.push(b'\n');
        };
        let legacy = matches!(&session, Some(transfer::source::Download::Wire(wire)) if wire.http_legacy());
        let mut sought = std::collections::BTreeMap::new();
        // Legacy remote-http gives fetch-pack symref targets, which are
        // then sorted and deduplicated by name, not by object ID.
        let mut record = |name: &[u8], id: Id<H>| {
            if legacy {
                let target = if name == b"HEAD" { listing.head.as_deref().unwrap_or(name) } else { name };
                sought.insert(target.to_vec(), id);
            } else {
                append(name, id);
            }
        };
        if let (Some(name), Some(id)) = (&revision, head) {
            record(name, id);
        } else {
            let mapped: HashSet<_> = plan.rows.iter().map(|row| row.source).collect();
            for (name, id) in listing.advertised() {
                if mapped.contains(name) || name == b"HEAD" && wants_head {
                    record(name, id);
                }
            }
        }
        for (name, id) in sought {
            append(&name, id);
        }
        options.promisor(marker);
    }
    let installed = if let Some(src) = local.as_deref() {
        if let Some(session) = session {
            session.finish().map_err(transfer::transport_error)?;
        }
        // A shared clone reads the source in place.
        let unchanged = !opts.shared
            && local::clone_objects(src, &ctx.repo.layout.objects_dir, !opts.copy, opts.local == Some(true))?;
        if !init.quiet {
            eprintln!("done.");
        }
        if !unchanged {
            connectivity::check(&store, &tips)?;
        }
        None
    } else {
        let mut session = session.ok_or_else(|| Error::invalid("missing clone service"))?;
        if opts.single
            && let transfer::source::Download::Wire(wire) = &mut session
        {
            wire.request_tags();
        }
        let seeded: std::collections::BTreeMap<_, _> = seeds.iter().flatten().map(|(name, id)| (name, *id)).collect();
        let mut haves = seeded.into_values().collect();
        // On a depth request negotiate::offers enumerates the alternates;
        // their tips must not become connectivity stops.
        if opts.depth.is_none() && !opts.alternates.is_empty() {
            crate::rev_list::alternate_refs(&ctx, &store, &mut haves)?;
        }
        if opts.filter.is_some() && !bare && !opts.no_checkout {
            options.checkout_commit = head.as_ref().map(Id::as_bytes);
        }
        options.promisor_clone = (bare || opts.no_checkout) && opts.depth.is_none();
        options.borrowed = !opts.alternates.is_empty();
        let pack =
            receive::fetch_seeded(&options, session, opts.depth.clone(), &*refs, &store, tips.iter().copied(), haves)
                .map_err(|error| match error.reason() {
                fori_core::Reason::Missing(_) => {
                    Error::invalid(format!("remote did not send all necessary objects: {error}"))
                }
                _ => error,
            })?;
        options.checkout_commit = None;
        options.promisor_clone = false;
        // Receive checks explicit depth through the boundary and filtered
        // clones through the borrowed links. Neither allows a full walk.
        if options.borrowed && opts.depth.is_none() && opts.filter.is_none() {
            connectivity::check(&store, &tips)?;
        }
        options.borrowed = false;
        pack
    };
    if opts.filter.is_some() {
        options.promisor(Vec::new());
    }
    let reconnect = |depth| {
        let peer = transfer::contact(
            config,
            cwd,
            (remote.name, &remote.url),
            opts.upload,
            opts.family,
            depth,
            transfer::Controls::default(),
        )?
        .ok_or_else(|| Error::invalid(transfer::INITIAL_CONTACT))?;
        // Lazy fetches request known IDs, not another clone listing or its server options.
        match peer {
            Peer::Wire(wire) if wire.is_v2() => wire.by_id::<H>().map(transfer::source::Download::Wire),
            peer => peer.list::<H>(|_| Ok(())),
        }
        .map_err(transfer::transport_error)
    };
    let mut edits = Vec::new();
    for row in &plan.rows {
        let dst = row.destination(&plan.destinations).ok_or_else(|| Error::invalid("missing clone destination"))?;
        edits.push(Edit {
            name: RefName::qualified(dst)?,
            change: Change::Set(row.id),
            expected: Expected::Missing,
            follow: Follow::NoDeref,
            message: b"",
        });
    }
    // builtin/clone.c:write_followtags checks the tag object itself, not
    // its peeled target. Unlike fetch it never reconnects to backfill tags.
    if opts.single && !opts.no_tags {
        let mapped: HashSet<_> = edits.iter().map(|edit| edit.name.as_bytes()).collect();
        let tags: Vec<_> = listing
            .advertised()
            .filter(|(name, _)| name.starts_with(b"refs/tags/") && !mapped.contains(name))
            .collect();
        let ids: Vec<_> = tags.iter().map(|&(_, id)| id).collect();
        let mut present = Vec::new();
        store.probe(&ids, &mut present)?;
        for ((name, id), found) in tags.into_iter().zip(present) {
            if found {
                edits.push(Edit {
                    name: RefName::qualified(name)?,
                    change: Change::Set(id),
                    expected: Expected::Missing,
                    follow: Follow::NoDeref,
                    message: b"",
                });
            }
        }
    }
    let checkout = if let Some(tip) = head {
        let (id, kind) = fori_history::peel(&store, tip, fori_history::Peel::Tags, &mut Vec::new())?;
        if let Some(name) = &revision {
            let name = String::from_utf8_lossy(name);
            if kind != ObjectKind::Commit {
                eprintln!("error: object {id} is a {}, not a commit", kind.name());
                return Err(Error::invalid(format!("could not parse {name}")));
            }
            if tip != id {
                eprintln!("warning: {name} {tip} is not a commit!");
            }
        } else if tip != id
            && let Some(tag) = opts.branch
        {
            eprintln!("warning: refs/tags/{} {tip} is not a commit!", String::from_utf8_lossy(tag));
        }
        if kind != ObjectKind::Commit {
            return Err(Error::invalid("clone HEAD is not a commit"));
        }
        Some(id)
    } else {
        None
    };
    // Keep every lazy pack protected until the clone refs are visible.
    let mut checkout_packs = Vec::new();
    if opts.filter.is_some() {
        options.missing_blobs();
        let mut fill = |ids| -> Result<()> {
            // An accepted peer may have omitted these objects from the origin itself.
            if !accepted.is_empty() {
                checkout_packs.extend(transfer::promisor::download_from(&ctx, &store, ids, &accepted)?);
                return Ok(());
            }
            let missing = transfer::promisor::missing(&store, ids)?;
            if let Some(&first) = missing.first() {
                let depth = transfer::promisor::next_depth(first)?;
                let peer = reconnect(Some(depth))?;
                let mut marker = Vec::new();
                if matches!(&peer, transfer::source::Download::Wire(wire) if wire.http_legacy()) {
                    for id in &missing {
                        marker.extend_from_slice(format!("{id} {id}\n").as_bytes());
                    }
                }
                options.promisor(marker);
                checkout_packs.extend(receive::fetch(&options, peer, None, &*refs, &store, missing.into_iter())?);
            }
            Ok(())
        };
        // Initial ref packing peels tags even for bare and no-checkout clones.
        // Authorize only the missing link from a stored tag, never a peer's peeled hint.
        let mut data = Vec::new();
        let mut targets = Vec::new();
        for edit in edits.iter().filter(|edit| edit.name.as_bytes().starts_with(b"refs/tags/")) {
            let Change::Set(id) = edit.change else { continue };
            data.clear();
            if let Err(error) = fori_history::peel_for_cache(&store, id, &mut data) {
                if !matches!(error.reason(), fori_core::Reason::Missing(_)) || data.is_empty() {
                    return Err(error);
                }
                let tag = fori_history::Tag::<H>::parse(&data)?;
                if !matches!(error.reason(), fori_core::Reason::Missing(id) if *id == tag.target.to_string()) {
                    return Err(error);
                }
                if tag.kind == ObjectKind::Blob {
                    targets.push(tag.target);
                }
            }
        }
        if !targets.is_empty() {
            fill(targets.clone())?;
            for id in targets {
                if store.header(&id)?.0 != ObjectKind::Blob {
                    return Err(Error::corrupt("expected tagged blob"));
                }
            }
        }
        // A blob:none request for missing trees can also supply their descendants.
        // Probe each frontier before reconnecting, then batch all checkout blobs.
        let mut trees = Vec::new();
        if !bare
            && !opts.no_checkout
            && let Some(id) = checkout
        {
            trees.push(crate::revision::tree(&store, id, &mut data)?);
        }
        // The initial sparse cone needs every tree for the index, but only root blobs for checkout.
        let sparse_root = trees.first().copied().filter(|_| opts.sparse);
        let mut seen: HashSet<_> = trees.iter().copied().collect();
        let mut blobs = Vec::new();
        while !trees.is_empty() {
            fill(trees.clone())?;
            for id in std::mem::take(&mut trees) {
                if store.read(&id, &mut data)? != ObjectKind::Tree {
                    return Err(Error::corrupt("expected checkout tree"));
                }
                for entry in fori_diff::TreeIter::<H>::new(&data) {
                    let item = entry?.item;
                    match item.mode {
                        0o160000 => (),
                        0o040000 => {
                            if seen.insert(item.id) {
                                trees.push(item.id);
                            }
                        }
                        _ if sparse_root.is_none_or(|root| root == id) => blobs.push(item.id),
                        _ => (),
                    }
                }
            }
        }
        if !blobs.is_empty() {
            fill(blobs)?;
        }
    }
    let mut publish = || -> Result<()> {
        let _region = fori_core::trace::region("clone", "publish_refs");
        let (initial, followed) =
            edits.split_at_checked(plan.rows.len()).ok_or_else(|| Error::invalid("incomplete clone mapping"))?;
        let branch_name = branch.as_deref().map(RefName::qualified).transpose()?;
        // Reftable records the bundle transaction before the advertised
        // refs. Files must still be empty for initialize_packed.
        let seed_first = ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable;
        if seed_first {
            bundles::publish(&ctx, &*refs, &seeds, Default::default())?;
        }
        // A detached tip can have no destination. Git still writes the
        // files backend's packed-refs header before publishing detached HEAD.
        if !initial.is_empty() || (head.is_some() && !seed_first) {
            refs::initialize_refs(&ctx, &*refs, initial, &store).inspect_err(|_| {
                // Files also reject unrelated dangling symrefs, invisible to resolved ref pages.
                if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
                    if !matches!(refs::files::<H>(&ctx).and_then(|f| f.initial_refs_present()), Ok(false)) {
                        keep();
                    }
                    return;
                }
                let names: Vec<_> = initial.iter().map(|edit| edit.name).chain(branch_name).collect();
                if !matches!(refs.present(&names), Ok(found) if !found.contains(&true)) {
                    keep();
                }
            })?;
        }
        if !seed_first {
            bundles::publish(&ctx, &*refs, &seeds, Default::default())?;
        }
        let message = [b"clone: from ".as_slice(), transfer::anonymize(recorded_url).as_ref()].concat();
        let mut create = |edit: Edit<'_, H>| {
            refs::publish(&ctx, &*refs, &[edit], false).inspect_err(|_| {
                if !matches!(refs.read(edit.name), Ok(None)) {
                    keep();
                }
            })
        };
        for edit in followed {
            create(Edit { message: &message, ..*edit })?;
        }
        if !bare
            && let Some(source) = listing.head.as_deref()
            && let Some(target) =
                plan.rows.iter().find(|row| row.source == source).and_then(|row| row.destination(&plan.destinations))
        {
            let name = [prefix.as_slice(), b"HEAD"].concat();
            let target = RefName::qualified(target)?;
            if refs.read(target)?.is_some() {
                let edit = Edit {
                    name: RefName::qualified(&name)?,
                    change: Change::Symbolic(target),
                    expected: Expected::Missing,
                    follow: Follow::NoDeref,
                    message: &message,
                };
                create(edit)?;
            }
        }
        let head_name = RefName::new(b"HEAD")?;
        // Files bootstrap the chosen symref. Reftable starts without a HEAD record.
        let bootstrap = (ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files).then(|| {
            branch.clone().unwrap_or_else(|| [b"refs/heads/".as_slice(), &init::default_branch(config)].concat())
        });
        let mapped = branch_name.and_then(|name| initial.iter().find(|row| row.name == name)).map(|row| row.change);
        let mut update = |edit: Edit<'_, H>, expected: Option<&[u8]>| {
            // Follow::Dereference locks the entire chain. Check its raw links under those
            // locks, not just the resolved ID: a peer can redirect us to another unborn ref.
            let check = || {
                let same_head = match refs.read(head_name)? {
                    Some(Target::Symbolic(name)) => Some(name.as_slice()) == expected,
                    None => expected.is_none(),
                    _ => false,
                };
                if !same_head {
                    return Err(Error::invalid("HEAD changed during clone"));
                }
                if let Some(name) = branch_name {
                    match (refs.read(name)?, mapped) {
                        (None, None) => (),
                        (Some(Target::Direct(id, _)), Some(Change::Set(want))) if id == want => (),
                        _ => return Err(Error::invalid("branch changed during clone")),
                    }
                }
                Ok(())
            };
            refs::publish_with(&ctx, &*refs, &[edit], false, check).inspect_err(|_| {
                if check().is_err() {
                    keep();
                }
            })
        };
        // Git builtin/clone.c:update_head publishes the symbolic HEAD even
        // if the files bootstrap already points at the selected branch.
        if let Some(name) = branch_name {
            let edit = Edit {
                name: head_name,
                change: Change::Symbolic(name),
                expected: Expected::Any,
                follow: Follow::NoDeref,
                message: b"",
            };
            update(edit, bootstrap.as_deref())?;
        }
        if let Some(id) = checkout
            && (!bare || branch.is_none())
        {
            let edit = Edit {
                name: head_name,
                change: Change::Set(id),
                expected: Expected::Any,
                follow: if branch.is_some() { Follow::Dereference } else { Follow::NoDeref },
                message: &message,
            };
            update(edit, branch.as_deref().or(bootstrap.as_deref()))?;
        }
        // Committed hooks can move attached or detached HEAD after the locks are released.
        if !bare && (branch.is_some() || checkout.is_some()) {
            verify_head(&*refs, branch.as_deref(), checkout).inspect_err(|_| keep())?;
        }
        if !bare
            && let Some(short) = short
            && let Some(name) = branch_name
        {
            let full = name.as_bytes();
            transfer::config::with_upstream(&ctx.repo.config, short, remote.name, full, |pairs| {
                // Unlike a user-managed config, this file was created by clone. Never
                // follow a replacement link or recreate a peer's removed configuration.
                let (current, _) = crate::bounded::Budget::new(16 << 20).regular_file(&config_path)?;
                let request =
                    config::Request::Batch { path: &config_path, expected: &ctx.repo.config, pairs, series: None };
                let timeout = ctx.repo.config.integer("core.configlocktimeout", 1000)?;
                crate::effects::config::apply_locked(
                    &config_path,
                    request,
                    timeout,
                    &config_path,
                    None,
                    Some(&current),
                )?;
                Ok(())
            })
            .inspect_err(|error| {
                let lock = config_path.with_extension("lock").symlink_metadata();
                if !matches!(error.reason(), fori_core::Reason::Io { .. })
                    || !initial_config.is_some_and(|stamp| stamp.matches(&config_path))
                    || !matches!(lock, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
                {
                    keep();
                }
            })?;
        }
        Ok(())
    };
    publish()?;
    // Git builtin/clone.c releases transport keeps after refs protect the
    // pack but before post-index-change and post-checkout can observe it.
    drop((installed, checkout_packs, options));
    // Git's dissociating repack also updates the public ref and pack listings.
    if opts.borrowed && ctx.repo.config.boolean("repack.updateserverinfo", true)? {
        crate::update_server_info::run(&mut ctx, &[])?;
    }
    if opts.sparse {
        // As in builtin/clone.c, write worktreeConfig after branch tracking
        // and reload it before the first checkout.
        let status = crate::sparse_checkout::run(&mut ctx, &["set".into(), "--cone".into()])?;
        if status != ExitStatus::Success {
            return Err(Error::invalid("cannot initialize sparse checkout"));
        }
        ctx.repo = Repository::discover_with(
            &ctx.cwd,
            &fori_repo::DiscoverOptions { git_dir: Some(&git), worktree: Some(&ctx.cwd), overrides },
        )?;
    }
    // A checkout failure must leave a usable repository for recovery.
    for directory in pending {
        directory.keep();
    }
    if !bare && !opts.no_checkout && !empty && checkout.is_none() {
        eprintln!("warning: remote HEAD refers to nonexistent ref, unable to checkout");
    }
    if !bare
        && !opts.no_checkout
        && let Some(id) = checkout
    {
        if branch.is_none() && ctx.repo.config.boolean("advice.detachedhead", true)? {
            // Git advice.c:detach_advice, after resolving HEAD to the peeled commit.
            eprintln!(
                "Note: switching to '{}'.\n\nYou are in 'detached HEAD' state. You can look around, make experimental\nchanges and commit them, and you can discard any commits you make in this\nstate without impacting any branches by switching back to a branch.\n\nIf you want to create a new branch to retain commits you create, you may\ndo so (now or later) by using -c with the switch command. Example:\n\n  git switch -c <new-branch-name>\n\nOr undo this operation with:\n\n  git switch -\n\nTurn off this advice by setting config variable advice.detachedHead to false\n",
                id.hex().as_str()
            );
        }
        return Ok(Some(Box::new(Checkout { ctx, store, refs, branch, id, url: remote.url })));
    }
    Ok(None)
}
