//! Bootstrap a repository without assuming a discoverable HEAD or parent repository.
use crate::{ExitStatus, config, effects};
use fori_core::{Error, FileMode, Format, Result, Sha1, Sha256, TempFile};
use fori_refs::RefName;
use fori_repo::{Config, RefStorage, Scope, Source};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
};

pub(crate) struct Origin<'a> {
    pub name: &'a [u8],
    pub url: &'a [u8],
    pub fetch: Option<&'a [u8]>,
    pub no_tags: bool,
    pub mirror: bool,
    pub recursive: bool,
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

fn required_storage(refs: Option<RefStorage>) -> Result<Option<RefStorage>> {
    if refs.is_some() {
        return Ok(refs);
    }
    env::var_os("GIT_REF_STORAGE_FORMAT")
        .or_else(|| env::var_os("GIT_REFERENCE_BACKEND"))
        .as_deref()
        .map(|v| storage(v.as_bytes()))
        .transpose()
}

fn default_storage(config: &Config) -> Result<RefStorage> {
    let configured = config.get("init.defaultrefstorageformat").or_else(|| config.get("init.defaultrefformat"));
    let configured = configured.filter(|v| valid_default(v, "ref storage format", storage));
    for key in ["GIT_DEFAULT_REF_STORAGE_FORMAT", "GIT_DEFAULT_REF_FORMAT"] {
        if let Some(value) = env::var_os(key) {
            return storage(value.as_bytes()).map_err(|e| match e.reason() {
                fori_core::Reason::Invalid(_) => Error::invalid(format!(
                    "unknown ref storage format specified via {key}: '{}'",
                    value.to_string_lossy()
                )),
                _ => e,
            });
        }
    }
    storage(configured.unwrap_or(if config.boolean("feature.experimental", false)? { b"reftable" } else { b"files" }))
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

pub(crate) fn clone_storage(config: &Config, refs: Option<RefStorage>) -> Result<RefStorage> {
    required_storage(refs)?.map_or_else(|| default_storage(config), Ok)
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
    let mut parse = true;
    while let Some(arg) = args.next() {
        if !parse || !arg.starts_with(b"-") || arg == b"-" {
            if destination.replace(arg).is_some() {
                return Ok(ExitStatus::Usage);
            }
            continue;
        }
        let mut parts = arg.splitn(2, |b| *b == b'=');
        let key = parts.next().unwrap_or_default();
        let value = parts.next();
        let mut required = || value.or_else(|| args.next()).ok_or_else(|| Error::invalid("option needs a value"));
        match key {
            b"--" if value.is_none() => parse = false,
            b"-q" | b"--quiet" if value.is_none() => options.quiet = true,
            b"--bare" if value.is_none() => options.bare = true,
            b"--shared" => options.shared = Some(value.unwrap_or(b"group")),
            b"--initial-branch" | b"-b" => options.branch = Some(required()?),
            b"--object-format" => options.hash = Some(hash(required()?)?),
            b"--ref-storage-format" | b"--ref-format" => options.refs = Some(storage(required()?)?),
            b"--object-storage-format" => options.object_storage = Some(object_storage(required()?)?),
            b"--template" => options.template = Some(path(required()?)),
            b"--separate-git-dir" => options.separate = Some(path(required()?)),
            _ => return Err(Error::unsupported("init option")),
        }
    }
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
    let (git, existing, _) = options.create(cwd, &root, config)?;
    if !options.quiet {
        let description = if existing { "Reinitialized existing" } else { "Initialized empty" };
        writeln!(out, "{description} Git repository in {}/", git.display()).map_err(crate::output_error)?;
    }
    Ok(ExitStatus::Success)
}

fn directory(dir: &Path) -> Result<()> {
    if dir.is_symlink() {
        return Err(Error::invalid("symbolic link in repository directory"));
    }
    fs::create_dir_all(dir).map_err(|e| Error::io("create directory", dir, e))
}

fn write_new(file: &Path, bytes: &[u8]) -> Result<()> {
    let parent = file.parent().ok_or_else(|| Error::invalid("missing parent directory"))?;
    let mut temp = TempFile::new(parent, FileMode::Normal)?;
    temp.write_all(bytes).map_err(|e| Error::io("write", file, e))?;
    temp.persist_new(file)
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

fn copy_template(source: &Path, dest: &Path, shared: i32, entries: Vec<(PathBuf, fs::FileType)>) -> Result<()> {
    for (path, kind) in entries {
        let from = source.join(&path);
        let to = dest.join(path);
        if from.symlink_metadata().map_err(|e| Error::io("stat", &from, e))?.file_type() != kind {
            return Err(Error::invalid("template changed during init"));
        }
        if kind.is_dir() {
            directory(&to)?;
            adjust(&to, shared)?;
        } else if !to.is_symlink() && !to.try_exists().map_err(|e| Error::io("stat", &to, e))? {
            if kind.is_symlink() {
                let link = fs::read_link(&from).map_err(|e| Error::io("read link", &from, e))?;
                symlink(link, &to).map_err(|e| Error::io("create link", &to, e))?;
            } else if kind.is_file() {
                let mut file = fs::File::open(&from).map_err(|e| Error::io("open", &from, e))?;
                // Git copy.c: only executability comes from the source; creation applies the umask.
                let mode = file.metadata().map_err(|e| Error::io("stat", &from, e))?.permissions().mode();
                let create = if mode & 0o111 == 0 { FileMode::Normal } else { FileMode::Custom(0o777) };
                let parent = to.parent().ok_or_else(|| Error::invalid("missing template parent"))?;
                let mut temp = TempFile::new(parent, create)?;
                io::copy(&mut file, &mut temp).map_err(|e| Error::io("copy template", &from, e))?;
                if shared != 0 {
                    let perms = temp.file().metadata().map_err(|e| Error::io("stat", &to, e))?.permissions();
                    temp.file()
                        .set_permissions(adjusted(perms, shared, false))
                        .map_err(|e| Error::io("chmod", &to, e))?;
                }
                temp.persist_new(&to)?;
            }
        }
    }
    Ok(())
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

pub(super) fn adjust(file: &Path, shared: i32) -> Result<()> {
    if shared == 0 {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(file).map_err(|e| Error::io("stat", file, e))?;
    if metadata.is_symlink() {
        return Err(Error::invalid("symbolic link in shared repository"));
    }
    let permissions = adjusted(metadata.permissions(), shared, metadata.is_dir());
    fs::set_permissions(file, permissions).map_err(|e| Error::io("chmod", file, e))
}

// Git path.c: calc_shared_perm and adjust_shared_perm.
pub(super) fn adjusted(perms: fs::Permissions, shared: i32, directory: bool) -> fs::Permissions {
    let mode = perms.mode();
    let mut grant = shared.unsigned_abs();
    if mode & 0o200 == 0 {
        grant &= !0o222;
    }
    if mode & 0o100 != 0 {
        grant |= (grant & 0o444) >> 2;
    }
    let mut bits = if shared >= 0 { mode | grant } else { (mode & !0o777) | grant };
    if directory {
        bits |= (bits & 0o444) >> 2;
        if bits & 0o060 != 0 {
            bits |= 0o2000;
        }
    }
    fs::Permissions::from_mode(bits)
}

// Git compat/precompose_utf8.c: probe_utf8_pathname_composition. The
// destination volume, not the operating system, decides normalization.
#[cfg(target_os = "macos")]
fn probe_composition(git: &Path) -> Result<Option<bool>> {
    use std::os::unix::fs::OpenOptionsExt;
    let nfc = git.join("\u{e4}");
    let Ok(file) = fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&nfc) else {
        return Ok(None);
    };
    let accessible = fs::metadata(git.join("a\u{308}")).is_ok_and(|info| info.is_file());
    let own = file.metadata().map_err(|e| Error::io("stat probe", &nfc, e))?;
    let current = fs::symlink_metadata(&nfc).map_err(|e| Error::io("stat probe", &nfc, e))?;
    if own.dev() != current.dev() || own.ino() != current.ino() {
        return Err(Error::invalid("pathname probe replaced"));
    }
    fs::remove_file(&nfc).map_err(|e| Error::io("remove pathname probe", &nfc, e))?;
    Ok(Some(accessible))
}

mod linked;

fn separate_existing(dot: &Path, git: &Path, target: &Path, relative: bool) -> Result<PathBuf> {
    let parent = target.parent().ok_or_else(|| Error::invalid("missing git directory parent"))?;
    let leaf = target.file_name().ok_or_else(|| Error::invalid("invalid separate git directory"))?;
    directory(parent)?;
    let target = parent.canonicalize().map_err(|e| Error::io("resolve", parent, e))?.join(leaf);
    if target == git {
        return Ok(target);
    }
    if target.is_symlink() || target.try_exists().map_err(|e| Error::io("stat", &target, e))? || target.starts_with(git)
    {
        return Err(Error::invalid("separate git directory already exists or overlaps source"));
    }
    let linked = linked::Links::plan(git, &target, relative)?;
    let mut link = fori_core::Lock::take(dot, FileMode::Normal)?;
    link.write_all(&[b"gitdir: ".as_slice(), target.as_os_str().as_bytes(), b"\n"].concat())
        .map_err(|e| Error::io("write gitfile", dot, e))?;
    let link = link.close()?;
    linked.relocate(|| {
        fs::rename(git, &target).map_err(|e| Error::io("move git directory", &target, e))?;
        if let Err(e) = link.commit() {
            fs::rename(&target, git).map_err(|e| Error::io("restore git directory", git, e))?;
            return Err(e);
        }
        Ok(())
    })?;
    Ok(target)
}

fn existing_config(git: &Path) -> Result<Config> {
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
    Ok(config)
}

/// Only clean up directories and gitfiles we created exclusively.
/// Never remove a pre-existing path or a concurrent replacement.
pub(crate) struct PendingClone {
    path: PathBuf,
    identity: fs::Metadata,
}

impl PendingClone {
    fn create(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io("create parent", parent, e))?;
        }
        fs::create_dir(path).map_err(|e| Error::io("create clone directory", path, e))?;
        let identity = fs::symlink_metadata(path).map_err(|e| Error::io("stat", path, e))?;
        if !identity.is_dir() {
            return Err(Error::invalid("clone directory replaced"));
        }
        Ok(Self { path: path.to_owned(), identity })
    }

    pub(crate) fn keep(mut self) {
        self.path.clear();
    }
}

impl Drop for PendingClone {
    fn drop(&mut self) {
        if !self.path.as_os_str().is_empty()
            && let Ok(info) = fs::symlink_metadata(&self.path)
            && info.dev() == self.identity.dev()
            && info.ino() == self.identity.ino()
        {
            if info.is_dir() && self.identity.is_dir() {
                let _ = fs::remove_dir_all(&self.path);
            } else if info.is_file() && self.identity.is_file() {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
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
        if self.origin.is_none() && !self.bare && (dot.is_file() || dot.join("HEAD").is_file()) {
            let repo = fori_repo::Repository::discover_with(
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
        // A true default requires both format v1 and the new gitdir mapping;
        // do not create a legacy repository or partially reinitialize one.
        if config.boolean("init.defaultsubmodulepathconfig", false)?
            || old.boolean("init.defaultsubmodulepathconfig", false)?
        {
            return Err(Error::unsupported("submodule path configuration extension"));
        }
        let configured = |cfg: &Config| cfg.raw("core.sharedrepository").map(|v| shared(v.unwrap_or(b"group")));
        let explicit = self.shared.map(shared).transpose()?;
        let inherited = configured(&old).or_else(|| configured(config)).transpose()?.unwrap_or(0);
        let template_mode = explicit.unwrap_or(inherited);
        let mut shared = template_mode;
        let hash_env = env::var_os("GIT_DEFAULT_HASH");
        // Git setup.c: explicit storage overrides apply even on reinit;
        // environment defaults only apply to newly created repositories.
        let requested = required_storage(self.refs)?;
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
        let refs = if existing {
            storage(old.get("extensions.refstorage").unwrap_or(b"files"))?
        } else if let Some(refs) = requested {
            refs
        } else {
            default_storage(config)?
        };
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
                if template.boolean("init.defaultsubmodulepathconfig", false)?
                    || template.boolean("extensions.submodulepathconfig", false)?
                {
                    return Err(Error::unsupported("submodule path configuration extension"));
                }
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
        match refs {
            RefStorage::Files => {
                for dir in ["refs/heads", "refs/tags"] {
                    let name = git.join(dir);
                    directory(&name)?;
                    adjust(&name, shared)?;
                }
            }
            RefStorage::Reftable if !existing => {
                directory(&git.join("reftable"))?;
                write_new(&git.join("reftable/tables.list"), b"")?;
                write_new(&git.join("refs/heads"), b"this repository uses the reftable format\n")?;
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
                ("extensions.refstorage", refs == RefStorage::Files),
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
                && payload.is_none()
                && !existing_config(&git)?.entries().any(|(_, key, _)| {
                    key.strip_prefix(b"extensions.").is_some_and(|ext| {
                        !matches!(ext, b"noop" | b"preciousobjects" | b"partialclone" | b"worktreeconfig")
                    })
                })
            {
                set(b"core.repositoryformatversion", b"0")?;
            }
        } else {
            if format == Format::Sha256 && self.origin.is_none() {
                set(b"extensions.objectformat", b"sha256")?;
            }
            if refs == RefStorage::Reftable {
                set(b"extensions.refstorage", b"reftable")?;
            }
            if let Some(format) = objects.filter(|_| payload.is_some()) {
                set(b"extensions.objectstorage", format)?;
            }
            set(
                b"core.repositoryformatversion",
                if format == Format::Sha1 && refs == RefStorage::Files && payload.is_none() { b"0" } else { b"1" },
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
                if origin.recursive {
                    set(b"submodule.active", b".")?;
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
                    Format::Sha1 => effects::refs::initialize::<Sha1>(&git, refs, head)?,
                    Format::Sha256 => effects::refs::initialize::<Sha256>(&git, refs, head)?,
                }
            }
            if refs == RefStorage::Reftable {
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
            // A pre-existing empty worktree isn't owned by the cleanup
            // guard. Record the gitfile's identity before publishing it.
            let mut temp = TempFile::new(root, FileMode::Normal)?;
            temp.write_all(&[b"gitdir: ".as_slice(), git.as_os_str().as_bytes(), b"\n"].concat())
                .map_err(|e| Error::io("write gitfile", &dot, e))?;
            if self.origin.is_some() {
                let identity = temp.file().metadata().map_err(|e| Error::io("stat", &dot, e))?;
                pending.push(PendingClone { path: dot.clone(), identity });
            }
            temp.persist_new(&dot)?;
        }
        Ok((display.unwrap_or(git), existing, pending))
    }
}
