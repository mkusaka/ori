//! Bootstrap a repository without assuming a discoverable HEAD or parent repository.
use crate::{ExitStatus, config, effects};
use fori_core::{Error, Format, Result, Sha1, Sha256};
use fori_refs::RefName;
use fori_repo::{Config, RefStorage, Scope, Source};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(crate) struct Origin<'a> {
    pub name: &'a [u8],
    pub url: &'a [u8],
    pub fetch: Option<&'a [u8]>,
    pub no_tags: bool,
    pub mirror: bool,
    pub active: &'a [OsString],
}

#[derive(Default)]
pub(crate) struct Options<'a> {
    pub origin: Option<Origin<'a>>,
    pub overrides: &'a [OsString],
    pub bare: bool,
    pub quiet: bool,
    pub branch: Option<&'a [u8]>,
    pub hash: Option<Format>,
    pub refs: Option<RefStorage>,
    pub ref_uri: Option<Vec<u8>>,
    pub object_storage: Option<&'a [u8]>,
    pub template: Option<&'a Path>,
    pub separate: Option<&'a Path>,
    pub shared: Option<&'a [u8]>,
    pub git_dir: Option<PathBuf>,
    pub worktree: Option<PathBuf>,
}

fn path(value: &[u8]) -> &Path {
    Path::new(OsStr::from_bytes(value))
}
fn hash(value: &[u8]) -> Result<Format> {
    Format::from_name(value)
        .ok_or_else(|| Error::invalid(format!("unknown hash algorithm '{}'", String::from_utf8_lossy(value))))
}
pub(crate) fn object_storage(value: &[u8]) -> Result<&[u8]> {
    if value == b"files" || value.starts_with(b"files://") {
        Ok(value)
    } else {
        Err(Error::invalid(format!(
            "unknown object storage format specified via command line: '{}'",
            String::from_utf8_lossy(value)
        )))
    }
}

pub(crate) fn storage(value: &[u8]) -> Result<RefStorage> {
    match value {
        b"files" => Ok(RefStorage::Files),
        b"reftable" => Ok(RefStorage::Reftable),
        _ if value.windows(3).any(|part| part == b"://") => Err(Error::unsupported("reference storage URI")),
        _ => Err(Error::invalid(format!(
            "unknown ref storage format specified via command line: '{}'",
            String::from_utf8_lossy(value)
        ))),
    }
}

fn storage_spec(value: &[u8]) -> Result<(RefStorage, Option<Vec<u8>>)> {
    let scheme = value.windows(3).position(|p| p == b"://");
    Ok((storage(&value[..scheme.unwrap_or(value.len())])?, scheme.map(|_| value.to_vec())))
}

impl Options<'_> {
    pub(crate) fn set_storage(&mut self, value: &[u8]) -> Result<()> {
        let (refs, uri) = storage_spec(value)?;
        self.refs = Some(refs);
        self.ref_uri = uri;
        Ok(())
    }

    pub(crate) fn storage_env(&mut self) -> Result<()> {
        if self.refs.is_none()
            && let Some(value) = env::var_os("GIT_REF_STORAGE_FORMAT").or_else(|| env::var_os("GIT_REFERENCE_BACKEND"))
        {
            self.set_storage(value.as_bytes())?;
        }
        Ok(())
    }
}

pub(crate) fn default_storage(config: &Config) -> Result<(RefStorage, Option<Vec<u8>>)> {
    let configured = config.get("init.defaultrefstorageformat").or_else(|| config.get("init.defaultrefformat"));
    let configured = configured.filter(|v| valid_default(v, "ref storage format", storage_spec));
    for key in ["GIT_DEFAULT_REF_STORAGE_FORMAT", "GIT_DEFAULT_REF_FORMAT"] {
        if let Some(value) = env::var_os(key) {
            return storage_spec(value.as_bytes()).map_err(|e| match e.reason() {
                fori_core::Reason::Invalid(_) => Error::invalid(format!(
                    "unknown ref storage format specified via {key}: '{}'",
                    value.to_string_lossy()
                )),
                _ => e,
            });
        }
    }
    storage_spec(configured.unwrap_or(if config.boolean("feature.experimental", false)? {
        b"reftable"
    } else {
        b"files"
    }))
}

fn valid_default<'a, T>(value: &'a [u8], kind: &str, parse: impl FnOnce(&'a [u8]) -> Result<T>) -> bool {
    if let Err(e) = parse(value)
        && matches!(e.reason(), fori_core::Reason::Invalid(_))
    {
        eprintln!("warning: unknown {kind} '{}'", String::from_utf8_lossy(value));
        return false;
    }
    true
}

pub(crate) fn run(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    explicit(ctx, args, None, None)
}

pub(super) fn invalid_worktree() -> Error {
    Error::invalid(
        "GIT_WORK_TREE (or --work-tree=<directory>) not allowed without specifying GIT_DIR (or --git-dir=<directory>)",
    )
}

pub(super) fn explicit(
    ctx: &mut crate::Standalone<'_>,
    args: &[OsString],
    dir: Option<&Path>,
    tree: Option<&Path>,
) -> Result<ExitStatus> {
    let (cwd, config, out) = (&ctx.cwd, &ctx.config, &mut ctx.out);
    let mut options = Options { overrides: &ctx.overrides, ..Options::default() };
    let mut args = args.iter().map(|s| s.as_bytes());
    let mut destination = None;
    let (mut hash_name, mut ref_name, mut object_name) = (None, None, None);
    let mut parse = true;
    const LONG: &[&[u8]] = &[
        b"--quiet",
        b"--bare",
        b"--shared",
        b"--initial-branch",
        b"--object-format",
        b"--ref-storage-format",
        b"--ref-format",
        b"--object-storage-format",
        b"--template",
        b"--separate-git-dir",
    ];
    while let Some(arg) = args.next() {
        if !parse || !arg.starts_with(b"-") || arg == b"-" {
            if destination.replace(arg).is_some() {
                return Ok(ExitStatus::Usage);
            }
            continue;
        }
        if let [b'-', short @ ..] = arg
            && !short.starts_with(b"-")
        {
            let mut rest = short;
            while let Some(tail) = rest.strip_prefix(b"q") {
                options.quiet = true;
                rest = tail;
            }
            match rest {
                b"" => (),
                b"b" => {
                    options.branch = args.next();
                    if options.branch.is_none() {
                        eprintln!("error: switch `b' requires a value");
                        return Ok(ExitStatus::Usage);
                    }
                }
                [b'b', name @ ..] => options.branch = Some(name),
                _ => return Err(Error::unsupported("init option")),
            }
            continue;
        }
        let (key, value) = crate::options::long_spelling(arg, LONG)?;
        let mut required = || value.or_else(|| args.next()).ok_or_else(|| Error::invalid("option needs a value"));
        match key {
            b"--" | b"--end-of-options" if value.is_none() => parse = false,
            b"--quiet" | b"--no-quiet" if value.is_none() => options.quiet = key == b"--quiet",
            b"--bare" | b"--no-bare" if value.is_none() => options.bare = key == b"--bare",
            b"--shared" => options.shared = Some(value.unwrap_or(b"group")),
            b"--initial-branch" => options.branch = Some(required()?),
            b"--no-initial-branch" if value.is_none() => options.branch = None,
            b"--object-format" => hash_name = Some(required()?),
            b"--ref-storage-format" | b"--ref-format" => ref_name = Some(required()?),
            b"--object-storage-format" => object_name = Some(required()?),
            b"--no-object-format" if value.is_none() => hash_name = None,
            b"--no-ref-storage-format" | b"--no-ref-format" if value.is_none() => ref_name = None,
            b"--no-object-storage-format" if value.is_none() => object_name = None,
            b"--template" => options.template = Some(path(required()?)),
            b"--no-template" if value.is_none() => options.template = None,
            b"--separate-git-dir" => options.separate = Some(path(required()?)),
            b"--no-separate-git-dir" if value.is_none() => options.separate = None,
            _ => return Err(Error::unsupported("init option")),
        }
    }
    options.hash = hash_name.map(hash).transpose()?;
    if let Some(name) = ref_name {
        options.set_storage(name)?;
    }
    options.object_storage = object_name.map(object_storage).transpose()?;
    let mut root = destination.map_or_else(|| cwd.to_owned(), |name| cwd.join(path(name)));
    if options.bare && options.separate.is_some() {
        return Err(Error::invalid("options '--separate-git-dir' and '--bare' cannot be used together"));
    }
    if options.bare && tree.is_some() {
        return Err(invalid_worktree());
    }
    // Git builtin/init-db.c sets GIT_DIR to the new cwd for `init --bare
    // <dir>`. Without a destination it leaves an explicit GIT_DIR intact.
    if let Some(dir) = dir.filter(|_| !options.bare || destination.is_none()) {
        let git = root.join(dir);
        if options.bare || (tree.is_none() && !git.ends_with(".git")) {
            options.bare = true;
            root = git;
        } else {
            let worktree = match tree {
                Some(path) => root.join(path),
                None => git.parent().ok_or_else(|| Error::invalid("missing worktree"))?.to_owned(),
            };
            root = worktree.canonicalize().map_err(|e| Error::io("resolve work tree", &worktree, e))?;
            if root.join(".git") != git && git.canonicalize().ok() != Some(root.join(".git")) {
                options.worktree = Some(root.clone());
                options.git_dir = Some(git);
            }
        }
    }
    options.storage_env()?;
    let (git, existing, _) = options.create(cwd, &root, config)?;
    if !options.quiet {
        let description = if existing { "Reinitialized existing" } else { "Initialized empty" };
        writeln!(out, "{description} Git repository in {}/", git.display()).map_err(crate::output_error)?;
    }
    Ok(ExitStatus::Success)
}

// As with --exec-path, derive the installation prefix from this binary.
// A template can install executable hooks: never search PATH or the source
// repository for it. Unpacked builds can supply GIT_TEMPLATE_DIR.
fn installed_template() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let bin = exe.parent()?;
    if !bin.ends_with("bin") {
        return None;
    }
    let template = bin.parent()?.join("share/git-core/templates");
    template.is_dir().then_some(template)
}

// Finish discovery before creating the repository. Store names rather than
// DirEntry: retaining an entry can keep its parent directory open.
fn template_entries(source: &Path) -> Result<Vec<(PathBuf, fs::FileType)>> {
    let limit = || Error::unsupported("template exceeds directory traversal budget");
    let mut work = 65_536usize;
    let mut bytes = 16usize << 20;
    let mut entries = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let dir = source.join(&relative);
        let depth = relative.components().count();
        for entry in fs::read_dir(&dir).map_err(|e| Error::io("read template", &dir, e))? {
            work = work.checked_sub(1).ok_or_else(limit)?;
            let entry = entry.map_err(|e| Error::io("read template", &dir, e))?;
            let name = entry.file_name();
            if name.as_bytes().starts_with(b".") {
                continue;
            }
            let path = relative.join(name);
            bytes = bytes.checked_sub(path.as_os_str().len()).ok_or_else(limit)?;
            let kind = entry.file_type().map_err(|e| Error::io("stat", entry.path(), e))?;
            if kind.is_dir() {
                if depth >= 128 {
                    return Err(limit());
                }
                pending.push(path.clone());
            }
            entries.push((path, kind));
        }
    }
    Ok(entries)
}

fn shared(value: &[u8]) -> Result<i32> {
    match value {
        b"umask" | b"false" | b"0" => Ok(0),
        b"group" | b"true" | b"yes" | b"on" | b"1" => Ok(0o660),
        b"no" | b"off" | b"" => Ok(0),
        b"all" | b"world" | b"everybody" | b"2" => Ok(0o664),
        _ => std::str::from_utf8(value)
            .ok()
            .and_then(|s| i32::from_str_radix(s, 8).ok())
            .filter(|m| m & 0o600 == 0o600)
            .map(|m| -(m & 0o666))
            .ok_or_else(|| Error::invalid("invalid shared mode")),
    }
}

pub(crate) mod linked;
#[cfg(target_os = "macos")]
use effects::bootstrap::probe_composition;
use effects::bootstrap::{PendingClone, copy_template, directory, separate_existing, write_new};
pub(crate) use effects::bootstrap::{adjust, adjusted};
pub(crate) fn existing_config(git: &Path) -> Result<Config> {
    let file = git.join("config");
    let mut config = Config::default();
    if file.is_symlink() {
        return Err(Error::unsupported("symbolic config during init"));
    }
    match fs::read(&file) {
        Ok(data) => config.parse(Source { scope: Scope::Local, file: Some(file) }, &data)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(Error::io("read", file, e)),
    }
    if config.raw("extensions.compatobjectformat").is_some() {
        return Err(Error::unsupported("repository extension: compatObjectFormat"));
    }
    Ok(config)
}

// Git refs.c:repo_default_branch_name, also used for unborn clone HEAD.
pub(crate) fn default_branch(config: &Config) -> Vec<u8> {
    env::var_os("GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME")
        .filter(|s| !s.is_empty())
        .map_or_else(|| config.get("init.defaultbranch").unwrap_or(b"master").to_vec(), |s| s.as_bytes().to_vec())
}

fn branch_advice(config: &Config) -> Result<()> {
    if config.raw("init.defaultbranch").is_some()
        || env::var_os("GIT_TEST_DEFAULT_INITIAL_BRANCH_NAME").is_some_and(|name| !name.is_empty())
        || !config.boolean("advice.defaultbranchname", true)?
    {
        return Ok(());
    }
    if let Some(value) = env::var_os("GIT_ADVICE")
        && !fori_repo::config_boolean(Some(value.as_bytes()))?
    {
        return Ok(());
    }
    let palette = crate::colour::Palette::configured(config, "advice", false)?;
    let start = String::from_utf8_lossy(palette.slot("hint", b"\x1b[33m"));
    let end = String::from_utf8_lossy(palette.reset());
    // Git refs.c:default_branch_name_advice and advice.c:vadvise.
    for line in [
        " Using 'master' as the name for the initial branch. This default branch name",
        " will change to \"main\" in Git 3.0. To configure the initial branch name",
        " to use in all of your new repositories, which will suppress this warning,",
        " call:",
        "",
        " \tgit config --global init.defaultBranch <name>",
        "",
        " Names commonly chosen instead of 'master' are 'main', 'trunk' and",
        " 'development'. The just-created branch can be renamed via this command:",
        "",
        " \tgit branch -m <name>",
    ] {
        eprintln!("{start}hint:{line}{end}");
    }
    if config.raw("advice.defaultbranchname").is_none() {
        eprintln!(
            "{start}hint:{end}\n{start}hint: Disable this message with \"git config set --global advice.defaultBranchName false\"{end}"
        );
    }
    Ok(())
}

impl Options<'_> {
    pub(crate) fn create(
        &self,
        cwd: &Path,
        root: &Path,
        config: &Config,
    ) -> Result<(PathBuf, bool, Vec<PendingClone>)> {
        if self.bare && self.separate.is_some() {
            return Err(Error::invalid("--bare and --separate-git-dir are incompatible"));
        }
        let mut dot =
            self.git_dir.clone().unwrap_or_else(|| if self.bare { root.to_owned() } else { root.join(".git") });
        let mut display = None;
        let mut relative = false;
        let target = self.separate.map(|dir| cwd.join(dir));
        let mut git = target.clone().unwrap_or_else(|| dot.clone());
        let mut moving = None;
        if dot.is_symlink() || git.is_symlink() {
            return Err(Error::unsupported("init through a symbolic git directory"));
        }
        // Standalone init can address a bare repository as a worktree or vice versa.
        if !self.bare && root.join("HEAD").is_file() && root.join("objects").is_dir() {
            existing_config(root)?;
        }
        if (self.bare || target.is_some()) && (git.join(".git").is_file() || git.join(".git/HEAD").is_file()) {
            fori_repo::Repository::discover_with(
                &git,
                &fori_repo::DiscoverOptions {
                    git_dir: Some(&git.join(".git")),
                    worktree: Some(&git),
                    overrides: self.overrides,
                },
            )?;
        }
        if target.is_some() && dot.exists() {
            existing_config(&git)?;
        }
        if self.origin.is_none() && !self.bare && (dot.is_file() || dot.join("HEAD").is_file()) {
            let repo = fori_repo::Repository::discover_before_init(
                root,
                // Command-line includeIf.onbranch cannot be evaluated by
                // standalone discovery until the destination HEAD is known.
                &fori_repo::DiscoverOptions { git_dir: Some(&dot), worktree: Some(root), overrides: self.overrides },
            )?;
            let worktree = root.canonicalize().map_err(|e| Error::io("resolve", root, e))?;
            let layout = repo.layout;
            if layout.worktree.as_ref() != Some(&worktree) {
                return Err(Error::invalid("incorrect init worktree"));
            }
            if layout.common_dir != layout.git_dir {
                if target.is_some() && repo.config.boolean("core.bare", false)? {
                    return Err(Error::invalid("--separate-git-dir incompatible with bare repository"));
                }
                if target.is_some() && !layout.common_dir.ends_with(".git") {
                    return Err(Error::unsupported("moving an already separate gitdir from a linked worktree"));
                }
                display = Some(layout.git_dir);
                dot = layout.common_dir.clone();
            }
            relative = repo.config.boolean("worktree.userelativepaths", false)?;
            git = layout.common_dir;
            moving = target;
        } else if target.is_some() && dot.exists() {
            return Err(Error::invalid("invalid existing git directory"));
        }
        let existing = git.join("HEAD").try_exists().map_err(|e| Error::io("stat", &git, e))?;
        // A reinit keeps its HEAD and ignores the initial branch option.
        let default;
        let branch = if existing {
            b"master".as_slice()
        } else if let Some(name) = self.branch {
            name
        } else {
            default = default_branch(config);
            &default
        };
        let full = [b"refs/heads/".as_slice(), branch].concat();
        let head = RefName::qualified(&full)
            .map_err(|_| Error::invalid(format!("invalid branch name: {}", String::from_utf8_lossy(branch))))?;
        let old = existing_config(&git)?;
        const PATHS: &str = "init.defaultsubmodulepathconfig";
        let mut gitdirs = old.boolean(PATHS, config.boolean(PATHS, false)?)?;
        // Recorded gitdirs would still name the old location.
        if moving.is_some()
            && (gitdirs || old.boolean("extensions.submodulepathconfig", false)?)
            && git.join("modules").symlink_metadata().is_ok()
        {
            return Err(Error::unsupported("moving a repository with configured submodule gitdirs"));
        }
        let configured = |cfg: &Config| cfg.raw("core.sharedrepository").map(|v| shared(v.unwrap_or(b"group")));
        let explicit = self.shared.map(shared).transpose()?;
        let inherited = configured(&old).or_else(|| configured(config)).transpose()?.unwrap_or(0);
        let template_mode = explicit.unwrap_or(inherited);
        let mut shared = template_mode;
        let hash_env = env::var_os("GIT_DEFAULT_HASH");
        // Git setup.c: explicit storage overrides apply even on reinit;
        // environment defaults only apply to newly created repositories.
        let requested = self.refs;
        let object_env = env::var_os("GIT_OBJECT_STORAGE_FORMAT");
        let object_default = env::var_os("GIT_DEFAULT_OBJECT_STORAGE_FORMAT");
        let object_config = config
            .get("init.defaultobjectstorageformat")
            .filter(|v| valid_default(v, "object storage format", object_storage));
        let objects = self.object_storage.or_else(|| object_env.as_deref().map(OsStrExt::as_bytes)).or_else(|| {
            if existing {
                old.get("extensions.objectstorage")
            } else {
                object_default.as_deref().map(OsStrExt::as_bytes).or(object_config)
            }
        });
        let payload = fori_repo::Repository::object_payload(objects.unwrap_or(b"files"))?;
        if existing
            && payload
                != fori_repo::Repository::object_payload(old.get("extensions.objectstorage").unwrap_or(b"files"))?
        {
            return Err(Error::invalid("attempt to reinitialize repository with different object storage payload"));
        }
        let format = if existing {
            hash(old.get("extensions.objectformat").unwrap_or(b"sha1"))?
        } else if let Some(format) = self.hash {
            format
        } else {
            let configured =
                config.get("init.defaultobjectformat").filter(|v| valid_default(v, "hash algorithm", hash));
            hash(hash_env.as_deref().map(OsStrExt::as_bytes).or(configured).unwrap_or(b"sha1"))?
        };
        let (refs, uri) = if existing {
            storage_spec(old.get("extensions.refstorage").unwrap_or(b"files"))?
        } else if let Some(refs) = requested {
            (refs, self.ref_uri.clone())
        } else {
            default_storage(config)?
        };
        if existing && requested.is_some() && self.ref_uri != uri {
            return Err(Error::invalid("attempt to reinitialize repository with different reference storage payload"));
        }
        let uri = uri.as_deref();
        if self.hash.is_some_and(|h| h != format) {
            return Err(Error::invalid("attempt to reinitialize repository with different hash"));
        }
        if requested.is_some_and(|r| r != refs) {
            return Err(Error::invalid("attempt to reinitialize repository with different reference storage format"));
        }
        if !existing && self.origin.is_none() && !self.quiet && self.branch.is_none() {
            branch_advice(config)?;
        }
        if existing && let Some(branch) = self.branch {
            eprintln!("warning: re-init: ignored --initial-branch={}", String::from_utf8_lossy(branch));
        }
        let template = self
            .template
            .map(Path::to_owned)
            .or_else(|| env::var_os("GIT_TEMPLATE_DIR").map(PathBuf::from))
            .or(config.path("init.templatedir")?)
            .or_else(installed_template);
        let mut planned = None;
        if let Some(dir) = &template
            && !dir.as_os_str().is_empty()
            && let Ok(source) = cwd.join(dir).canonicalize()
        {
            if git.starts_with(&source) || source.starts_with(&git) {
                return Err(Error::invalid("overlapping template and repository"));
            }
            if source.join("config").is_symlink() {
                return Err(Error::unsupported("symbolic template config"));
            }
            if source.is_dir() {
                planned = Some((template_entries(&source)?, source.clone()));
            }
            // The template's own config takes effect only after copying, never over a local config.
            if !git.join("config").exists() && source.join("config").is_file() {
                let template = existing_config(&source)?;
                // Git would leave a repository of format 0 that nothing can open.
                if template.boolean("extensions.submodulepathconfig", false)? {
                    return Err(Error::unsupported("template with the submodule path extension"));
                }
                gitdirs = template.boolean(PATHS, gitdirs)?;
                if explicit.is_none() {
                    shared = configured(&template).transpose()?.unwrap_or(inherited);
                }
            }
        }
        let external = if self.origin.is_none() { env::var_os("GIT_OBJECT_DIRECTORY") } else { None };
        if let Some(path) = &external
            && (path.is_empty() || shared != 0 || payload.is_some())
        {
            return Err(Error::unsupported("external object directory with empty path, sharing or storage payload"));
        }
        let mut pending = Vec::new();
        let mut existing_store = false;
        let alternate = if let Some(value) = uri {
            if shared != 0
                || self.separate.is_some()
                || payload.is_some()
                || external.is_some()
                || self.git_dir.is_some()
            {
                return Err(Error::unsupported("combined alternate reference initialization"));
            }
            let raw = value
                .strip_prefix(b"files://")
                .or_else(|| value.strip_prefix(b"reftable://"))
                .ok_or_else(|| Error::invalid("invalid reference URI"))?;
            let dir = path(raw);
            if raw.is_empty()
                || raw.iter().any(u8::is_ascii_control)
                || dir.components().any(|p| matches!(p, std::path::Component::ParentDir))
            {
                return Err(Error::unsupported("unsafe reference storage payload"));
            }
            if !dir.is_absolute()
                && (!raw.iter().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(c))
                    || matches!(
                        raw.to_ascii_lowercase().as_slice(),
                        b"objects"
                            | b"refs"
                            | b"logs"
                            | b"hooks"
                            | b"info"
                            | b"worktrees"
                            | b"modules"
                            | b"reftable"
                            | b"packed-refs"
                            | b"shallow"
                            | b"commondir"
                            | b"gitdir"
                            | b"config"
                            | b"head"
                            | b"index"
                    ))
            {
                return Err(Error::unsupported("reserved reference storage path"));
            }
            let location = git.join(dir);
            if !existing {
                let root = crate::worktree::resolve_root(root)?;
                if git.try_exists().map_err(|e| Error::io("inspect", &git, e))?
                    || location.is_symlink()
                    || (dir.is_absolute()
                        && (crate::worktree::resolve_root(dir)? != dir
                            || location.starts_with(&root)
                            || root.starts_with(&location)))
                {
                    return Err(Error::unsupported("overlapping reference storage initialization"));
                }
                existing_store = location.try_exists().map_err(|e| Error::io("stat", &location, e))?;
                if existing_store
                    && fs::read_dir(&location).map_err(|e| Error::io("inspect", &location, e))?.next().is_some()
                {
                    return Err(Error::invalid("reference storage directory already exists or is not empty"));
                }
                if planned.as_ref().is_some_and(|(entries, _)| {
                    entries.iter().any(|(name, _)| {
                        name.starts_with(dir) || name == Path::new("HEAD") || name.starts_with("refs/heads")
                    })
                }) {
                    return Err(Error::unsupported("template with reference storage"));
                }
            }
            Some(location)
        } else {
            None
        };
        if self.origin.is_some() {
            let fresh = !root.try_exists().map_err(|e| Error::io("stat", root, e))?;
            if fresh {
                pending.push(PendingClone::create(root)?);
            } else if fs::read_dir(root).map_err(|e| Error::io("inspect", root, e))?.next().is_some() {
                return Err(Error::invalid("clone destination no longer empty"));
            }
            if let Some(worktree) = &self.worktree {
                pending.push(PendingClone::create(worktree)?);
            } else if !self.bare && (!fresh || self.separate.is_some()) {
                pending.push(PendingClone::create(&git)?);
            }
        }
        directory(root)?;
        directory(&git)?;
        let git = git.canonicalize().map_err(|e| Error::io("resolve", &git, e))?;
        if let Some(dir) = template
            && !dir.as_os_str().is_empty()
        {
            let source = cwd.join(dir);
            if source.is_dir() {
                let source = source.canonicalize().map_err(|e| Error::io("resolve", &source, e))?;
                if git.starts_with(&source) || source.starts_with(&git) {
                    return Err(Error::invalid("overlapping template and repository"));
                }
                if source.join("config").is_symlink() {
                    return Err(Error::invalid("template config changed during init"));
                }
                let (entries, _) = planned
                    .filter(|(_, root)| root == &source)
                    .ok_or_else(|| Error::invalid("template changed during init"))?;
                copy_template(&source, &git, template_mode, entries)?;
            } else {
                eprintln!("warning: templates not found in {}", source.display());
            }
        }
        // Git keeps an empty objects/ discovery marker for custom storage.
        let mut odb = external.map_or_else(|| git.join("objects"), |dir| root.join(dir));
        if let Some(payload) = payload {
            directory(&odb)?;
            adjust(&odb, shared)?;
            odb = git.clone();
            for part in payload {
                odb.push(part);
                directory(&odb)?;
            }
        }
        for name in [odb.clone(), odb.join("pack"), odb.join("info"), git.join("refs")] {
            directory(&name)?;
            adjust(&name, shared)?;
        }
        let ref_dir = alternate.as_deref().unwrap_or(&git);
        if alternate.is_some() && !existing {
            if self.origin.is_some() {
                // Never give recursive rollback ownership of a caller's empty directory.
                if existing_store {
                    if ref_dir.is_symlink()
                        || fs::read_dir(ref_dir).map_err(|e| Error::io("inspect", ref_dir, e))?.next().is_some()
                    {
                        return Err(Error::invalid("clone reference directory no longer empty"));
                    }
                } else {
                    pending.push(PendingClone::create(ref_dir)?);
                }
            } else {
                directory(ref_dir)?;
            }
            write_new(&git.join("refs/heads"), b"repository uses alternate refs storage\n")?;
        }
        match refs {
            _ if alternate.is_some() && existing => (),
            RefStorage::Files => {
                for dir in ["refs/heads", "refs/tags"] {
                    let name = ref_dir.join(dir);
                    directory(&name)?;
                    adjust(&name, shared)?;
                }
            }
            RefStorage::Reftable if !existing => {
                directory(&ref_dir.join("reftable"))?;
                write_new(&ref_dir.join("reftable/tables.list"), b"")?;
                if alternate.is_none() {
                    write_new(&git.join("refs/heads"), b"this repository uses the reftable format\n")?;
                }
            }
            RefStorage::Reftable => (),
        }
        let file = git.join("config");
        // Config edits preserve the mode of an existing or freshly copied config.
        let new_config = shared != 0 && !file.try_exists().map_err(|e| Error::io("stat", &file, e))?;
        let edit = |key: &[u8], value: Option<&[u8]>| {
            config::edit::apply(
                &file,
                config::Request::Pair { key, value, matcher: config::Matcher::Any, all: true, append: false },
            )
            .map(|_| ())
        };
        let set = |key: &[u8], value: &[u8]| edit(key, Some(value));
        if existing {
            // Git setup.c: remove redundant backend keys before lowering
            // the version. Other v1-only extensions must remain readable.
            let mut removed = false;
            for (key, default) in [
                ("extensions.objectstorage", payload.is_none()),
                ("extensions.refstorage", refs == RefStorage::Files && uri.is_none()),
                ("extensions.objectformat", format == Format::Sha1),
            ] {
                if default && old.raw(key).is_some() {
                    edit(key.as_bytes(), None)?;
                    removed = true;
                }
            }
            if removed
                && format == Format::Sha1
                && refs == RefStorage::Files
                && uri.is_none()
                && payload.is_none()
                && !existing_config(&git)?.entries().any(|(_, key, _)| {
                    key.strip_prefix(b"extensions.").is_some_and(|ext| {
                        !matches!(ext, b"noop" | b"preciousobjects" | b"partialclone" | b"worktreeconfig")
                    })
                })
            {
                set(b"core.repositoryformatversion", b"0")?;
            }
            if gitdirs {
                set(b"extensions.submodulepathconfig", b"true")?;
                set(b"core.repositoryformatversion", b"1")?;
            }
        } else {
            if format == Format::Sha256 && self.origin.is_none() {
                set(b"extensions.objectformat", b"sha256")?;
            }
            if let Some(uri) = uri {
                set(b"extensions.refstorage", uri)?;
            } else if refs == RefStorage::Reftable {
                set(b"extensions.refstorage", b"reftable")?;
            }
            if let Some(format) = objects.filter(|_| payload.is_some()) {
                set(b"extensions.objectstorage", format)?;
            }
            if gitdirs {
                set(b"extensions.submodulepathconfig", b"true")?;
            }
            set(
                b"core.repositoryformatversion",
                if format == Format::Sha1 && refs == RefStorage::Files && payload.is_none() && uri.is_none() && !gitdirs
                {
                    b"0"
                } else {
                    b"1"
                },
            )?;
            set(b"core.filemode", b"true")?;
            set(b"core.bare", if self.bare { b"true" } else { b"false" })?;
            if !self.bare {
                if config.raw("core.logallrefupdates").is_none() && old.raw("core.logallrefupdates").is_none() {
                    set(b"core.logallrefupdates", b"true")?;
                }
                if let Some(worktree) = &self.worktree {
                    let worktree = worktree.canonicalize().map_err(|e| Error::io("resolve worktree", worktree, e))?;
                    set(b"core.worktree", worktree.as_os_str().as_bytes())?;
                }
            }
            if git.join("CoNfIg").exists() {
                set(b"core.ignorecase", b"true")?;
            }
            #[cfg(target_os = "macos")]
            if config.raw("core.precomposeunicode").is_none()
                && old.raw("core.precomposeunicode").is_none()
                && existing_config(&git)?.raw("core.precomposeunicode").is_none()
                && let Some(precompose) = probe_composition(&git)?
            {
                set(b"core.precomposeunicode", if precompose { b"true" } else { b"false" })?;
            }
            // Clone writes the remote before recording the negotiated hash.
            if let Some(origin) = &self.origin {
                for path in origin.active {
                    config::edit::apply(
                        &file,
                        config::Request::Pair {
                            key: b"submodule.active",
                            value: Some(path.as_bytes()),
                            matcher: config::Matcher::Any,
                            all: false,
                            append: true,
                        },
                    )?;
                }
                let field = |suffix: &[u8], value: &[u8]| set(&[b"remote.", origin.name, suffix].concat(), value);
                field(b".url", origin.url)?;
                if origin.no_tags {
                    field(b".tagOpt", b"--no-tags")?;
                }
                if let Some(fetch) = origin.fetch {
                    field(b".fetch", fetch)?;
                }
                if origin.mirror {
                    field(b".mirror", b"true")?;
                }
                if format == Format::Sha256 {
                    set(b"extensions.objectformat", b"sha256")?;
                }
            }
        }
        if shared != 0 {
            let text = match shared {
                0o660 => "1".to_owned(),
                0o664 => "2".to_owned(),
                mode => format!("0{:o}", mode.unsigned_abs()),
            };
            set(b"core.sharedrepository", text.as_bytes())?;
            set(b"receive.denyNonFastforwards", b"true")?;
            if new_config {
                adjust(&file, shared)?;
            }
            adjust(&git, shared)?;
        }
        if !existing {
            // A reftable clone has a discovery placeholder but no HEAD
            // record until after the advertised refs and remote symref.
            if self.origin.is_none() || refs == RefStorage::Files {
                match format {
                    Format::Sha1 => effects::refs::initialize::<Sha1>(ref_dir, refs, head)?,
                    Format::Sha256 => effects::refs::initialize::<Sha256>(ref_dir, refs, head)?,
                }
            }
            if refs == RefStorage::Reftable || alternate.is_some() {
                // HEAD makes the repository discoverable. Publish it only once
                // config selects the right backend and its initial transaction finished.
                write_new(&git.join("HEAD"), b"ref: refs/heads/.invalid\n")?;
            }
            adjust(&git.join("HEAD"), shared)?;
            if refs == RefStorage::Reftable && shared != 0 {
                adjust(&git.join("refs/heads"), shared)?;
                let tables = git.join("reftable");
                adjust(&tables, shared)?;
                for entry in fs::read_dir(&tables).map_err(|e| Error::io("read", &tables, e))? {
                    let entry = entry.map_err(|e| Error::io("read", &tables, e))?;
                    adjust(&entry.path(), shared)?;
                }
            }
        }
        if let Some(target) = moving {
            return Ok((separate_existing(&dot, &git, &target, relative)?, existing, pending));
        }
        if self.separate.is_some() {
            PendingClone::gitfile(root, &git, &dot, self.origin.is_some().then_some(&mut pending))?;
        }
        Ok((display.unwrap_or(git), existing, pending))
    }
}
