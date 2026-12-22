//! Discovery and setup of repositories. Ported from setup.c.

use crate::abspath::{
    absolute_path, is_absolute_path, is_dir_sep, is_directory, offset_1st_component, prefix_filename, realpath,
    realpath_gently,
};
use crate::chdir_notify::{self, chdir_notify, reparent_relative_path};
use crate::config::*;
use crate::copy::copy_file;
use crate::ctype::{isalnum, isspace};
use crate::dir::{Dir, dir_inside_of, is_inside_dir, read_dir};
use crate::environment::{Flag, Text, fspatheq, fspathncmp, git_default_config, git_default_core_config};
use crate::hash::HashAlgo;
use crate::hex::get_oid_hex_any;
use crate::odb::{ODB_NEW_HONOR_ENV, odb_new};
use crate::parse::{git_env_bool, strtoumax};
use crate::path::*;
use crate::precompose_utf8::{precompose_string_if_needed, probe_utf8_pathname_composition};
use crate::quote::sq_quote_buf_pretty;
use crate::repository::{
    OLD_PERM_EVERYBODY, OLD_PERM_GROUP, ObjectStorageFormat, PERM_EVERYBODY, PERM_GROUP, RefStorageFormat, Repository,
    SetGitdirArgs, leak,
};
use crate::strbuf;
use crate::trace::TRACE_SETUP;
use crate::usage::{b, errno, strerror};
use crate::wrapper::*;

/// `--bare` was given: treat the repository as bare even if it is not.
pub static FORCE_BARE_REPOSITORY: Flag = Flag::new(false);
static HAVE_REPOSITORY: Flag = Flag::new(false);
static ORIGINAL_CWD: Text = Text::new();
/// The directory in which the process was started, until setup is done.
pub static TMP_ORIGINAL_CWD: Text = Text::new();

/// `startup_info->have_repository`.
pub fn have_repository() -> bool {
    HAVE_REPOSITORY.get()
}

/// The directory in which the process was started, relative to the work tree.
/// It must not be removed.
pub fn original_cwd() -> Option<Vec<u8>> {
    ORIGINAL_CWD.get()
}

/// The part of a normalized absolute path that lies inside the work tree,
/// dereferencing symlinks outside of it.
fn abspath_part_inside_repo(repo: &'static Repository, path: &[u8]) -> Option<Vec<u8>> {
    let work_tree = precompose_string_if_needed(repo.work_tree()?);
    let wtlen = work_tree.len();
    let mut off = offset_1st_component(path);
    // Check if the work tree is already the prefix.
    if wtlen <= path.len() && fspathncmp(path, &work_tree, wtlen).is_eq() {
        if path.get(wtlen) == Some(&b'/') {
            return Some(path[wtlen + 1..].to_vec());
        }
        if path[wtlen - 1] == b'/' || path.len() == wtlen {
            return Some(path[wtlen..].to_vec());
        }
        // It might match the beginning of a symlink to the work tree.
        off = wtlen;
    }
    // Check each level that ends in a slash, then the whole path.
    for i in off + 1..path.len() {
        if path[i] == b'/' && fspatheq(&realpath(&path[..i]), &work_tree) {
            return Some(path[i + 1..].to_vec());
        }
    }
    fspatheq(&realpath(path), &work_tree).then(Vec::new)
}

/// Normalizes `path`, prepending the prefix to relative paths. `None` if it
/// lies outside of the repository. `remaining_prefix` receives how much of
/// the prefix is left at the start of the result.
pub fn prefix_path_gently(
    repo: &'static Repository,
    prefix: Option<&[u8]>,
    mut remaining_prefix: Option<&mut usize>,
    path: &[u8],
) -> Option<Vec<u8>> {
    if is_absolute_path(path) {
        if let Some(r) = remaining_prefix.as_deref_mut() {
            *r = 0;
        }
        let sanitized = normalize_path_len(path, remaining_prefix)?;
        return abspath_part_inside_repo(repo, &sanitized);
    }
    let prefix = prefix.unwrap_or_default();
    if let Some(r) = remaining_prefix.as_deref_mut() {
        *r = prefix.len();
    }
    normalize_path_len(&[prefix, path].concat(), remaining_prefix)
}

pub fn prefix_path(repo: &'static Repository, prefix: Option<&[u8]>, path: &[u8]) -> Vec<u8> {
    prefix_path_gently(repo, prefix, None, path).unwrap_or_else(|| {
        let hint_path = repo.work_tree().unwrap_or_else(|| repo.git_dir());
        die!("'{}' is outside repository at '{}'", b(path), b(&absolute_path(hint_path)))
    })
}

pub fn path_inside_repo(repo: &'static Repository, prefix: Option<&[u8]>, path: &[u8]) -> bool {
    prefix_path_gently(repo, prefix, None, path).is_some()
}

/// Whether `arg` names an existing file, allowing for some pathspec magic.
pub fn check_filename(mut prefix: Option<&[u8]>, mut arg: &[u8]) -> bool {
    if let Some(rest) = arg.strip_prefix(b":/") {
        if rest.is_empty() {
            return true; // The root directory always exists.
        }
        arg = rest;
        prefix = None;
    } else if let Some(rest) = arg.strip_prefix(b":!").or_else(|| arg.strip_prefix(b":^")) {
        if rest.is_empty() {
            return true; // Excluding everything is silly, but allowed.
        }
        arg = rest;
    }
    let path = prefix.map_or_else(|| arg.to_vec(), |p| prefix_filename(Some(p), arg));
    if lstat(&path).is_some() {
        return true;
    }
    if is_missing_file_error(errno()) {
        return false;
    }
    die_errno!("failed to stat '{}'", b(&path))
}

fn die_verify_filename(r: &'static Repository, prefix: Option<&[u8]>, arg: &[u8], diagnose_misspelt_rev: bool) -> ! {
    if !diagnose_misspelt_rev {
        die!(
            "{}: no such path in the working tree.\nUse 'git <command> -- <path>...' to specify paths that do not exist locally.",
            b(arg)
        );
    }
    // Saying "'(icase)foo' does not exist in the index" when the user gave us
    // ":(icase)foo" is just stupid: leave pathspec magic alone.
    if !(arg.first() == Some(&b':') && !arg.get(1).is_some_and(|&c| isalnum(c))) {
        crate::object_name::maybe_die_on_misspelt_object_name(r, arg, prefix);
    }
    die!(
        "ambiguous argument '{}': unknown revision or path not in the working tree.\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'",
        b(arg)
    )
}

/// Whether an argument that is no file looks sufficiently like a pathspec.
fn looks_like_pathspec(arg: &[u8]) -> bool {
    // A backslash is special for globs, too, but by itself does not cause any
    // increase in the match; it only hides the next character.
    let mut escaped = false;
    for &c in arg {
        if escaped {
            escaped = false;
        } else if crate::ctype::is_glob_special(c) {
            if c != b'\\' {
                return true;
            }
            escaped = true;
        }
    }
    arg.starts_with(b":(")
}

/// Dies unless `arg` is a plausible path. `diagnose_misspelt_rev` is set for
/// the first argument that is no revision, which may be a typo.
pub fn verify_filename(repo: &'static Repository, prefix: Option<&[u8]>, arg: &[u8], diagnose_misspelt_rev: bool) {
    if arg.first() == Some(&b'-') {
        die!("option '{}' must come before non-option arguments", b(arg));
    }
    if looks_like_pathspec(arg) || check_filename(prefix, arg) {
        return;
    }
    die_verify_filename(repo, prefix, arg, diagnose_misspelt_rev);
}

/// The opposite: without `--`, a revision must not also be a file name.
pub fn verify_non_filename(repo: &'static Repository, prefix: Option<&[u8]>, arg: &[u8]) {
    if !is_inside_work_tree(repo) || is_inside_git_dir(repo) {
        return;
    }
    if arg.first() == Some(&b'-') || !check_filename(prefix, arg) {
        return;
    }
    die!(
        "ambiguous argument '{}': both revision and filename\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'",
        b(arg)
    );
}

/// The common directory of `gitdir`, and whether it may be another one.
pub fn get_common_dir(gitdir: &[u8]) -> (Vec<u8>, bool) {
    match getenv("GIT_COMMON_DIR") {
        Some(dir) => (dir, true),
        None => get_common_dir_noenv(gitdir),
    }
}

pub fn get_common_dir_noenv(gitdir: &[u8]) -> (Vec<u8>, bool) {
    let path = xstrfmt!("{}/commondir", b(gitdir));
    if !file_exists(&path) {
        return (gitdir.to_vec(), false);
    }
    let mut data = Vec::new();
    if strbuf::read_file(&mut data, &path) <= 0 {
        die_errno!("failed to read {}", b(&path));
    }
    while matches!(data.last(), Some(b'\n' | b'\r')) {
        data.pop();
    }
    let dir = if is_absolute_path(&data) { data } else { xstrfmt!("{}/{}", b(gitdir), b(&data)) };
    (realpath(&dir), true)
}

fn valid_headref(path: &[u8]) -> bool {
    let Some(st) = lstat(path) else { return false };
    if s_islnk(st.st_mode) {
        return strbuf::readlink(path).is_some_and(|target| target.starts_with(b"refs/"));
    }
    let fd = open(path, libc::O_RDONLY, 0);
    if fd < 0 {
        return false;
    }
    let mut buffer = [0u8; 255];
    let len = read_in_full(fd, &mut buffer);
    close(fd);
    let Ok(len) = usize::try_from(len) else { return false };
    let buffer = &buffer[..len];
    if let Some(refname) = buffer.strip_prefix(b"ref:") {
        let blanks = refname.iter().take_while(|&&c| isspace(c)).count();
        if refname[blanks..].starts_with(b"refs/") {
            return true;
        }
    }
    // Is this a detached HEAD?
    get_oid_hex_any(buffer).is_some()
}

/// Whether `suspect` looks like a git directory: there has to be a proper
/// `HEAD`, `refs/`, and `objects/` unless `GIT_OBJECT_DIRECTORY` is set.
pub fn is_git_directory(suspect: &[u8]) -> bool {
    let mut path = suspect.to_vec();
    strbuf::complete(&mut path, b'/');
    path.extend_from_slice(b"HEAD");
    if !valid_headref(&path) {
        return false;
    }
    let (common, _) = get_common_dir(suspect);
    let objects = getenv("GIT_OBJECT_DIRECTORY").unwrap_or_else(|| [&common[..], b"/objects"].concat());
    access(&objects, libc::X_OK) == 0 && access(&[&common[..], b"/refs"].concat(), libc::X_OK) == 0
}

/// Whether `path` is the root of a non-bare repository or a submodule. Read
/// errors count as yes to avoid disrupting repositories.
pub fn is_nonbare_repository_dir(path: &[u8]) -> bool {
    let mut path = path.to_vec();
    strbuf::complete(&mut path, b'/');
    path.extend_from_slice(b".git");
    match read_gitfile_gently(&path) {
        Ok(_) | Err(GitfileError::OpenFailed | GitfileError::ReadFailed) => true,
        Err(_) => is_git_directory(&path),
    }
}

pub fn is_inside_git_dir(repo: &'static Repository) -> bool {
    is_inside_dir(&realpath(repo.git_dir()))
}

pub fn is_inside_work_tree(repo: &'static Repository) -> bool {
    repo.work_tree().is_some_and(|w| is_inside_dir(&realpath(w)))
}

/// Changes to the top of the work tree or dies.
pub fn setup_work_tree(repo: &'static Repository) {
    if repo.worktree_config_is_bogus.get() {
        die!("unable to set up work tree using invalid config");
    }
    if !repo.work_tree().is_some_and(chdir_notify) {
        die!("this operation must be run in a work tree");
    }
    // Later git processes must find the work tree if it was given relative
    // to the old directory.
    if getenv("GIT_WORK_TREE").is_some() {
        setenv("GIT_WORK_TREE", b".");
    }
}

fn setup_original_cwd(repo: &'static Repository) {
    let Some(tmp) = TMP_ORIGINAL_CWD.get() else { return };
    TMP_ORIGINAL_CWD.set(None);
    ORIGINAL_CWD.set(None);
    let Some(cwd) = realpath_gently(&tmp) else {
        crate::trace2::data_string("setup", Some(repo), "realpath-path", &tmp);
        crate::trace2::data_string("setup", Some(repo), "realpath-failure", strerror(errno()).as_bytes());
        return;
    };
    // The directory is only protected inside the work tree, whose root is
    // never removed anyway.
    let Some(worktree) = repo.work_tree() else { return };
    if let Some(offset) = dir_inside_of(&cwd, worktree)
        && offset < cwd.len()
    {
        // Precompose it like the prefix so that built up paths will match.
        ORIGINAL_CWD.set(Some(precompose_string_if_needed(&cwd[offset..])));
    }
}

pub const GIT_REPO_VERSION: i32 = 0;
pub const GIT_REPO_VERSION_READ: i32 = 1;

/// `struct repository_format`: the settings Git needs before it can decide
/// whether it understands a repository.
#[derive(Clone, Debug)]
pub struct RepositoryFormat {
    /// -1 if there is no version.
    pub version: i32,
    pub precious_objects: bool,
    pub partial_clone: Option<Vec<u8>>,
    pub worktree_config: bool,
    pub relative_worktrees: bool,
    pub submodule_path_cfg: bool,
    pub is_bare: Option<bool>,
    pub hash_algo: HashAlgo,
    pub compat_hash_algo: Option<HashAlgo>,
    pub ref_storage_format: RefStorageFormat,
    pub ref_storage_payload: Option<Vec<u8>>,
    pub object_storage_format: ObjectStorageFormat,
    pub object_storage_payload: Option<Vec<u8>>,
    pub work_tree: Option<Vec<u8>>,
    pub unknown_extensions: Vec<Vec<u8>>,
    pub v1_only_extensions: Vec<Vec<u8>>,
}

impl Default for RepositoryFormat {
    fn default() -> RepositoryFormat {
        RepositoryFormat {
            version: -1,
            precious_objects: false,
            partial_clone: None,
            worktree_config: false,
            relative_worktrees: false,
            submodule_path_cfg: false,
            is_bare: None,
            hash_algo: HashAlgo::Sha1,
            compat_hash_algo: None,
            ref_storage_format: RefStorageFormat::Files,
            ref_storage_payload: None,
            object_storage_format: ObjectStorageFormat::Files,
            object_storage_payload: None,
            work_tree: None,
            unknown_extensions: Vec::new(),
            v1_only_extensions: Vec::new(),
        }
    }
}

enum Extension {
    Ok,
    Unknown,
    Error,
}

impl RepositoryFormat {
    fn read_worktree_config(&mut self, var: &[u8], value: Option<&[u8]>) -> i32 {
        if var == b"core.bare" {
            self.is_bare = Some(git_config_bool(var, value));
        } else if var == b"core.worktree" {
            let Some(value) = value else { return config_error_nonbool(var) };
            self.work_tree = Some(value.to_vec());
        }
        0
    }

    /// Extensions that are respected even in version 0 repositories for
    /// historical compatibility. Do not add new ones.
    fn handle_extension_v0(&mut self, var: &[u8], value: Option<&[u8]>, ext: &[u8]) -> Extension {
        match ext {
            b"noop" => {}
            b"preciousobjects" => self.precious_objects = git_config_bool(var, value),
            b"partialclone" => {
                let Some(value) = value else {
                    config_error_nonbool(var);
                    return Extension::Error;
                };
                self.partial_clone = Some(value.to_vec());
            }
            b"worktreeconfig" => self.worktree_config = git_config_bool(var, value),
            _ => return Extension::Unknown,
        }
        Extension::Ok
    }

    fn handle_extension(&mut self, var: &[u8], value: Option<&[u8]>, ext: &[u8]) -> Extension {
        let invalid = |value: &[u8]| {
            let name = b(ext);
            error!("invalid value for 'extensions.{}': '{}'", name, b(value));
            Extension::Error
        };
        match ext {
            b"noop-v1" => return Extension::Ok,
            b"relativeworktrees" => {
                self.relative_worktrees = git_config_bool(var, value);
                return Extension::Ok;
            }
            b"submodulepathconfig" => {
                self.submodule_path_cfg = git_config_bool(var, value);
                return Extension::Ok;
            }
            b"objectformat" | b"compatobjectformat" | b"refstorage" | b"objectstorage" => {}
            _ => return Extension::Unknown,
        }
        let Some(value) = value else {
            config_error_nonbool(var);
            return Extension::Error;
        };
        match ext {
            b"objectformat" => {
                let Some(algo) = HashAlgo::by_name(value) else { return invalid(value) };
                self.hash_algo = algo;
            }
            b"compatobjectformat" => {
                let Some(algo) = HashAlgo::by_name(value) else { return invalid(value) };
                if self.v1_only_extensions.iter().any(|e| e == ext) {
                    let old = self.compat_hash_algo.map_or("unknown", HashAlgo::name);
                    error!("'extensions.compatobjectformat' already specified as '{}'", old);
                    return Extension::Error;
                }
                self.compat_hash_algo = Some(algo);
            }
            b"refstorage" => {
                let (format, payload) = RefStorageFormat::by_uri(value);
                self.ref_storage_payload = payload;
                if format == RefStorageFormat::Unknown {
                    return invalid(value);
                }
                self.ref_storage_format = format;
            }
            _ => {
                let (format, payload) = ObjectStorageFormat::by_uri(value);
                self.object_storage_payload = payload;
                if format == ObjectStorageFormat::Unknown {
                    return invalid(value);
                }
                self.object_storage_format = format;
            }
        }
        Extension::Ok
    }

    fn check(&mut self, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        if var == b"core.repositoryformatversion" {
            self.version = git_config_int(var, value, kvi);
        } else if let Some(ext) = var.strip_prefix(b"extensions.") {
            match self.handle_extension_v0(var, value, ext) {
                Extension::Error => return -1,
                Extension::Ok => return 0,
                Extension::Unknown => {}
            }
            match self.handle_extension(var, value, ext) {
                Extension::Error => return -1,
                Extension::Ok => self.v1_only_extensions.push(ext.to_vec()),
                Extension::Unknown => self.unknown_extensions.push(ext.to_vec()),
            }
            return 0;
        }
        self.read_worktree_config(var, value)
    }

    /// `read_repository_format()`: reads a config file and returns the
    /// version, which is -1 if there is none.
    pub fn read(&mut self, path: &[u8]) -> i32 {
        *self = RepositoryFormat::default();
        git_config_from_file(&mut |var, value, kvi| self.check(var, value, kvi), path);
        if self.version == -1 {
            *self = RepositoryFormat::default();
        }
        self.version
    }

    /// `verify_repository_format()`.
    pub fn verify(&self) -> Result<(), Vec<u8>> {
        if self.version > GIT_REPO_VERSION_READ {
            return Err(xstrfmt!("Expected git repo version <= {}, found {}", GIT_REPO_VERSION_READ, self.version));
        }
        let list = |one: &str, many: &str, names: &[Vec<u8>]| {
            let mut err = (if names.len() == 1 { one } else { many }).as_bytes().to_vec();
            names.iter().for_each(|n| addf!(&mut err, "\n\t{}", b(n)));
            err
        };
        if self.version >= 1 && !self.unknown_extensions.is_empty() {
            return Err(list(
                "unknown repository extension found:",
                "unknown repository extensions found:",
                &self.unknown_extensions,
            ));
        }
        if self.version == 0 && !self.v1_only_extensions.is_empty() {
            return Err(list(
                "repo version is 0, but v1-only extension found:",
                "repo version is 0, but v1-only extensions found:",
                &self.v1_only_extensions,
            ));
        }
        Ok(())
    }

    /// Returns false, with `nongit_ok` set, if Git does not understand the
    /// repository and the caller can do without one.
    fn read_and_verify(&mut self, gitdir: &[u8], nongit_ok: Option<&mut i32>) -> bool {
        let (common, has_common) = get_common_dir(gitdir);
        self.read(&xstrfmt!("{}/config", b(&common)));
        // For historical use in git-init, a missing config is silently fine.
        if self.version < 0 {
            return true;
        }
        if let Err(err) = self.verify() {
            let Some(nongit_ok) = nongit_ok else { die!("{}", b(&err)) };
            warning!("{}", b(&err));
            *nongit_ok = -1;
            return false;
        }
        self.unknown_extensions.clear();
        self.v1_only_extensions.clear();
        let mut has_common = has_common;
        if self.worktree_config {
            // Pick up core.bare and core.worktree from the per-worktree file.
            let path = xstrfmt!("{}/config.worktree", b(gitdir));
            git_config_from_file(&mut |var, value, _| self.read_worktree_config(var, value), &path);
            has_common = false;
        }
        if FORCE_BARE_REPOSITORY.get() {
            self.is_bare = Some(true);
            self.work_tree = None;
        } else if has_common {
            // In a linked worktree the shared config must not dictate
            // bareness, and core.worktree is to be ignored.
            self.is_bare = None;
            self.work_tree = None;
        }
        true
    }
}

/// Returns 1 if the version was raised, 0 if there was no need, and a
/// negative value on error.
pub fn upgrade_repository_format(repo: &'static Repository, target_version: i32) -> i32 {
    let mut format = RepositoryFormat::default();
    format.read(&repo_common_path(repo, "config"));
    if format.version >= target_version {
        return 0;
    }
    if let Err(err) = format.verify() {
        return error!("cannot upgrade repository format from {} to {}: {}", format.version, target_version, b(&err));
    }
    if format.version == 0
        && let Some(ext) = format.unknown_extensions.first()
    {
        return error!("cannot upgrade repository format: unknown extension {}", b(ext));
    }
    repo_config_set(repo, b"core.repositoryformatversion", Some(target_version.to_string().as_bytes()));
    1
}

/// Writes the formats of a new or, with `reinit`, a changed repository to its
/// configuration. `hash_algo` is `None` if it is not known yet.
pub fn initialize_repository_version(
    repo: &'static Repository,
    hash_algo: Option<HashAlgo>,
    ref_storage_format: RefStorageFormat,
    object_storage_format: ObjectStorageFormat,
    reinit: bool,
) {
    use crate::config::{repo_config_set, repo_config_set_gently};
    let ref_payload = repo.ref_storage_payload.get();
    let object_payload = repo.object_storage_payload.get();
    // The version is 1 when the format of the references is unknown. This is on
    // purpose so that git-clone can add the correct object format. It adjusts
    // the version once it has learned about the format of the remote.
    let mut target_version = 0;
    if hash_algo != Some(HashAlgo::Sha1)
        || ref_storage_format != RefStorageFormat::Files
        || ref_payload.is_some()
        || object_storage_format != ObjectStorageFormat::Files
        || object_payload.is_some()
    {
        target_version = 1;
    }
    let set_extension = |key: &str, value: Option<Vec<u8>>| {
        if let Some(value) = value {
            repo_config_set(repo, key.as_bytes(), Some(&value));
        } else if reinit {
            repo_config_set_gently(repo, key.as_bytes(), None);
        }
    };
    let uri = |name: &str, payload: Option<&[u8]>, default: bool| match payload {
        Some(payload) => Some(xstrfmt!("{}://{}", name, b(payload))),
        None => (!default).then(|| name.as_bytes().to_vec()),
    };
    let hash_name = hash_algo.filter(|a| *a != HashAlgo::Sha1).map(|a| a.name().as_bytes().to_vec());
    set_extension("extensions.objectformat", hash_name);
    let default = ref_storage_format == RefStorageFormat::Files;
    set_extension("extensions.refstorage", uri(ref_storage_format.name(), ref_payload, default));
    let default = object_storage_format == ObjectStorageFormat::Files;
    set_extension("extensions.objectstorage", uri(object_storage_format.name(), object_payload, default));
    if reinit {
        let mut format = RepositoryFormat::default();
        format.read(&crate::path::repo_common_path(repo, "config"));
        if !format.v1_only_extensions.is_empty() {
            target_version = 1;
        }
    }
    if repo.config_get_bool("init.defaultsubmodulepathconfig") == Some(true) {
        // This extension requires at least version 1.
        target_version = 1;
        repo_config_set(repo, b"extensions.submodulepathconfig", Some(b"true"));
    }
    repo_config_set(repo, b"core.repositoryformatversion", Some(&xstrfmt!("{}", target_version)));
}

/// `READ_GITFILE_ERR_*`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GitfileError {
    StatFailed,
    NotAFile,
    OpenFailed,
    ReadFailed,
    InvalidFormat,
    NoPath,
    NotARepo,
    TooLarge,
    Missing,
    IsADir,
}

/// Dies for errors that callers must not ignore.
pub fn read_gitfile_error_die(error: GitfileError, path: &[u8]) {
    match error {
        GitfileError::NotAFile | GitfileError::StatFailed | GitfileError::Missing | GitfileError::IsADir => {}
        GitfileError::OpenFailed => die_errno!("error opening '{}'", b(path)),
        GitfileError::TooLarge => die!("too large to be a .git file: '{}'", b(path)),
        GitfileError::ReadFailed => die!("error reading {}", b(path)),
        GitfileError::InvalidFormat => die!("invalid gitfile format: {}", b(path)),
        GitfileError::NoPath => die!("no path in gitfile: {}", b(path)),
        GitfileError::NotARepo => die!("gitfile does not point to a valid repository: {}", b(path)),
    }
}

/// The git directory a `.git` file points at.
pub fn read_gitfile_gently(path: &[u8]) -> Result<Vec<u8>, GitfileError> {
    let mut dir = read_gitfile_raw(path)?;
    if !is_absolute_path(&dir)
        && let Some(slash) = path.iter().rposition(|&c| c == b'/')
    {
        dir = [&path[..=slash], &dir].concat();
    }
    if !is_git_directory(&dir) {
        return Err(GitfileError::NotARepo);
    }
    Ok(realpath(&dir))
}

/// Like [`read_gitfile_gently`], but dies for most errors.
pub fn read_gitfile(path: &[u8]) -> Option<Vec<u8>> {
    read_gitfile_gently(path).map_err(|e| read_gitfile_error_die(e, path)).ok()
}

/// The path after `gitdir: `, neither resolved nor validated.
pub fn read_gitfile_raw(path: &[u8]) -> Result<Vec<u8>, GitfileError> {
    const MAX_FILE_SIZE: i64 = 1 << 20;
    let Some(st) = stat(path) else {
        return Err(if matches!(errno(), libc::ENOENT | libc::ENOTDIR) {
            GitfileError::Missing
        } else {
            GitfileError::StatFailed
        });
    };
    if s_isdir(st.st_mode) {
        return Err(GitfileError::IsADir);
    }
    if !s_isreg(st.st_mode) {
        return Err(GitfileError::NotAFile);
    }
    if st.st_size > MAX_FILE_SIZE {
        return Err(GitfileError::TooLarge);
    }
    let fd = open(path, libc::O_RDONLY, 0);
    if fd < 0 {
        return Err(GitfileError::OpenFailed);
    }
    let mut buf = vec![0; st.st_size as usize];
    let len = read_in_full(fd, &mut buf);
    close(fd);
    if len != st.st_size as isize {
        return Err(GitfileError::ReadFailed);
    }
    // As a C string would, the path ends at the first NUL.
    let Some(dir) = buf.strip_prefix(b"gitdir: ") else { return Err(GitfileError::InvalidFormat) };
    let end = dir.iter().rposition(|c| !matches!(c, b'\n' | b'\r')).map_or(0, |i| i + 1);
    if end == 0 {
        return Err(GitfileError::NoPath);
    }
    let dir = &dir[..end];
    Ok(dir[..dir.iter().position(|&c| c == 0).unwrap_or(end)].to_vec())
}

/// `suspect` if it is a git directory, or what it points at as a gitfile.
pub fn resolve_gitdir_gently(suspect: &[u8]) -> Result<Vec<u8>, GitfileError> {
    if is_git_directory(suspect) {
        return Ok(suspect.to_vec());
    }
    read_gitfile_gently(suspect)
}

fn apply_gitdir_and_environment(repo: &'static Repository, path: &[u8]) {
    let (commondir, graft_file, index_file) =
        (getenv("GIT_COMMON_DIR"), getenv("GIT_GRAFT_FILE"), getenv("GIT_INDEX_FILE"));
    repo.set_gitdir(
        path,
        &SetGitdirArgs {
            commondir: commondir.as_deref(),
            graft_file: graft_file.as_deref(),
            index_file: index_file.as_deref(),
            disable_ref_updates: getenv("GIT_QUARANTINE_PATH").is_some(),
        },
    );
}

fn apply_and_export_relative_gitdir(repo: &'static Repository, path: &[u8], make_realpath: bool) {
    let path = if make_realpath { realpath(path) } else { path.to_vec() };
    apply_gitdir_and_environment(repo, &path);
    setenv("GIT_DIR", &path);
    if !is_absolute_path(&path) {
        chdir_notify::register(move |old_cwd, new_cwd| {
            let path = reparent_relative_path(old_cwd, new_cwd, repo.git_dir());
            trace_printf_key!(&TRACE_SETUP, "setup: move $GIT_DIR to '{}'", b(&path));
            apply_gitdir_and_environment(repo, &path);
            setenv("GIT_DIR", &path);
        });
    }
}

/// What was found, before any global state is changed.
#[derive(Default)]
struct RepoDiscovery {
    format: RepositoryFormat,
    gitdir: Option<Vec<u8>>,
    worktree: Option<Vec<u8>>,
    prefix: Option<Vec<u8>>,
}

impl RepoDiscovery {
    fn set_gitdir(&mut self, gitdir: &[u8], make_realpath: bool) {
        self.gitdir = Some(if make_realpath { realpath(gitdir) } else { gitdir.to_vec() });
    }

    // The numbers in the following functions refer to the cases listed in
    // upstream t1510-repo-setup.sh.
    fn explicit_gitdir(&mut self, gitdirenv: &[u8], cwd: &[u8], nongit_ok: Option<&mut i32>) {
        if libc::PATH_MAX as usize - 40 < gitdirenv.len() {
            die!("'$GIT_DIR' too big");
        }
        let gitdirenv = read_gitfile(gitdirenv).unwrap_or_else(|| gitdirenv.to_vec());
        if !is_git_directory(&gitdirenv) {
            let Some(nongit_ok) = nongit_ok else { die!("not a git repository: '{}'", b(&gitdirenv)) };
            *nongit_ok = 1;
            return;
        }
        if !self.format.read_and_verify(&gitdirenv, nongit_ok) {
            return;
        }
        let worktree = if let Some(env) = getenv("GIT_WORK_TREE") {
            // #3, #7, #11, #15, #19, #23, #27, #31. The variable overrides
            // core.worktree, which then does not conflict with core.bare.
            self.format.work_tree = None;
            realpath(&env)
        } else if self.format.is_bare == Some(true) {
            return self.set_gitdir(&gitdirenv, false); // #18, #26
        } else if let Some(work_tree) = &self.format.work_tree {
            // #6, #14
            if is_absolute_path(work_tree) {
                realpath(work_tree)
            } else {
                if chdir(&gitdirenv) != 0 {
                    die_errno!("cannot chdir to '{}'", b(&gitdirenv));
                }
                if chdir(work_tree) != 0 {
                    die_errno!("cannot chdir to '{}'", b(work_tree));
                }
                let core_worktree = xgetcwd();
                if chdir(cwd) != 0 {
                    die_errno!("cannot come back to cwd");
                }
                realpath(&core_worktree)
            }
        } else if !git_env_bool("GIT_IMPLICIT_WORK_TREE", true) {
            return self.set_gitdir(&gitdirenv, false); // #16d
        } else {
            realpath(b".") // #2, #10
        };
        self.worktree = Some(worktree.clone());
        if cwd == worktree {
            return self.set_gitdir(&gitdirenv, false);
        }
        if let Some(offset) = dir_inside_of(cwd, &worktree) {
            self.set_gitdir(&gitdirenv, true);
            if chdir(&worktree) != 0 {
                die_errno!("cannot chdir to '{}'", b(&worktree));
            }
            self.prefix = Some([&cwd[offset..], b"/"].concat());
            return;
        }
        // The current directory is outside of the work tree.
        self.set_gitdir(&gitdirenv, false);
    }

    fn implicit_gitdir(&mut self, gitdir: &[u8], cwd: &[u8], mut offset: usize, mut nongit_ok: Option<&mut i32>) {
        if !self.format.read_and_verify(gitdir, nongit_ok.as_deref_mut()) {
            return;
        }
        // --work-tree is set without --git-dir; use the discovered one.
        if getenv("GIT_WORK_TREE").is_some() || self.format.work_tree.is_some() {
            let gitdir =
                if offset != cwd.len() && !is_absolute_path(gitdir) { realpath(gitdir) } else { gitdir.to_vec() };
            if chdir(cwd) != 0 {
                die_errno!("cannot come back to cwd");
            }
            return self.explicit_gitdir(&gitdir, cwd, nongit_ok);
        }
        // #16.2, #17.2, #20.2, #21.2, #24, #25, #28, #29
        if self.format.is_bare == Some(true) {
            self.set_gitdir(gitdir, offset != cwd.len());
            if chdir(cwd) != 0 {
                die_errno!("cannot come back to cwd");
            }
            return;
        }
        // #0, #1, #5, #8, #9, #12, #13
        self.worktree = Some(realpath(b"."));
        if gitdir != b".git" {
            self.set_gitdir(gitdir, false);
        }
        if offset >= cwd.len() {
            return;
        }
        // Make "offset" point past the '/' (already the case for root dirs).
        if offset != offset_1st_component(cwd) {
            offset += 1;
        }
        self.prefix = Some([&cwd[offset..], b"/"].concat());
    }

    /// #16.1, #17.1, #20.1, #21.1, #22.1
    fn bare_gitdir(&mut self, cwd: &[u8], offset: usize, mut nongit_ok: Option<&mut i32>) {
        if !self.format.read_and_verify(b".", nongit_ok.as_deref_mut()) {
            return;
        }
        setenv("GIT_IMPLICIT_WORK_TREE", b"0");
        let come_back = || {
            if chdir(cwd) != 0 {
                die_errno!("cannot come back to cwd");
            }
        };
        // --work-tree is set without --git-dir; use the discovered one.
        if getenv("GIT_WORK_TREE").is_some() || self.format.work_tree.is_some() {
            let gitdir = if offset == cwd.len() { b"." } else { &cwd[..offset] };
            come_back();
            return self.explicit_gitdir(gitdir, cwd, nongit_ok);
        }
        if offset != cwd.len() {
            come_back();
            let root_len = offset_1st_component(cwd);
            self.set_gitdir(&cwd[..offset.max(root_len)], false);
        } else {
            self.set_gitdir(b".", false);
        }
    }

    fn run(&mut self, mut nongit_ok: Option<&mut i32>) {
        // Assume that we are in a repository until we know better.
        if let Some(n) = nongit_ok.as_deref_mut() {
            *n = 0;
        }
        let Some(cwd) = getcwd() else { die_errno!("Unable to read current working directory") };
        let mut dir = cwd.clone();
        let mut gitdir = Vec::new();
        let mut report = Vec::new();
        let result = repo_discovery_find_dir(&mut dir, &mut gitdir, &mut report, true);
        let enter = || {
            if dir.len() < cwd.len() && chdir(&dir) != 0 {
                die!("cannot change to '{}'", b(&dir));
            }
        };
        match result {
            DiscoveryResult::Explicit => return self.explicit_gitdir(&gitdir, &cwd, nongit_ok),
            DiscoveryResult::Discovered => {
                enter();
                return self.implicit_gitdir(&gitdir, &cwd, dir.len(), nongit_ok);
            }
            DiscoveryResult::Bare => {
                enter();
                return self.bare_gitdir(&cwd, dir.len(), nongit_ok);
            }
            DiscoveryResult::InvalidGitfile | DiscoveryResult::InvalidFormat | DiscoveryResult::CwdFailure => {
                BUG!("unhandled repo_discovery_find_dir() result")
            }
            _ => {}
        }
        if let Some(n) = nongit_ok {
            *n = 1;
            return;
        }
        match result {
            DiscoveryResult::HitMountPoint => die!(
                "not a git repository (or any parent up to mount point {})\nStopping at filesystem boundary (GIT_DISCOVERY_ACROSS_FILESYSTEM not set).",
                b(&dir)
            ),
            DiscoveryResult::InvalidOwnership => die_dubious_ownership(&dir, report),
            DiscoveryResult::DisallowedBare => die!(
                "cannot use bare repository '{}' (safe.bareRepository is '{}')",
                b(&dir),
                if bare_repositories_allowed() { "all" } else { "explicit" }
            ),
            _ => die!("not a git repository (or any of the parent directories): .git"),
        }
    }
}

fn get_device_or_die(path: &[u8]) -> libc::dev_t {
    stat(path).unwrap_or_else(|| die_errno!("failed to stat '{}'", b(path))).st_dev
}

/// The entries of `GIT_CEILING_DIRECTORIES`. An empty entry turns off
/// canonicalization of those after it.
fn ceiling_directories(env: &[u8]) -> Vec<Vec<u8>> {
    let mut empty_entry_found = false;
    env.split(|&c| c == b':')
        .filter_map(|ceil| {
            if ceil.is_empty() {
                empty_entry_found = true;
                None
            } else if !is_absolute_path(ceil) {
                None
            } else if empty_entry_found {
                Some(ceil.to_vec())
            } else {
                realpath_gently(ceil)
            }
        })
        .collect()
}

/// `path_allowlist_apply()`: updates `matches` for one entry of a list of
/// allowed paths; an empty entry resets the list.
pub fn path_allowlist_apply(
    allowed: Option<&[u8]>,
    target_path: &[u8],
    matches: &mut bool,
    allow_path: impl FnOnce(&[u8]) -> bool,
) {
    let Some(allowed) = allowed.filter(|a| !a.is_empty()) else {
        *matches = false;
        return;
    };
    if allowed == b"*" {
        *matches = true;
        return;
    }
    if !allow_path(allowed) {
        return;
    }
    // Paths may be missing: the configuration may be shared by machines.
    let Some(normalized) = realpath_gently(allowed) else { return };
    if normalized.ends_with(b"/*") {
        let len = normalized.len();
        if fspathncmp(&normalized, target_path, len - 1).is_eq() {
            *matches = true;
        }
    } else if fspatheq(target_path, &normalized) {
        *matches = true;
    }
}

/// The same for a configuration value of the type `pathname`.
pub fn path_allowlist_config_apply(
    key: &[u8],
    value: Option<&[u8]>,
    target_path: &[u8],
    matches: &mut bool,
    allow_path: impl FnOnce(&[u8]) -> bool,
) {
    if value.is_none_or(|v| v.is_empty() || v == b"*") {
        return path_allowlist_apply(value, target_path, matches, allow_path);
    }
    let mut allowed = None;
    if git_config_pathname(&mut allowed, key, value) == 0 && allowed.is_some() {
        path_allowlist_apply(allowed.as_deref(), target_path, matches, allow_path);
    }
}

fn is_path_owned_by_current_user(path: &[u8]) -> bool {
    const ROOT_UID: u32 = 0;
    let Some(st) = lstat(path) else { return false };
    // SAFETY: always succeeds.
    let mut euid = unsafe { libc::geteuid() };
    if euid == ROOT_UID {
        if st.st_uid == ROOT_UID {
            return true;
        }
        if let Some(id) = getenv("SUDO_UID").filter(|v| !v.is_empty()) {
            let (n, used) = strtoumax(&id, 10);
            if used == id.len() && n != u64::MAX {
                euid = n as u32;
            }
        }
    }
    st.st_uid == euid
}

/// Whether the worktree, the git directory and the gitfile belong to the
/// user, or `safe.directory` exempts the repository.
fn ensure_valid_ownership(gitfile: Option<&[u8]>, worktree: Option<&[u8]>, gitdir: Option<&[u8]>) -> bool {
    if !git_env_bool("GIT_TEST_ASSUME_DIFFERENT_OWNER", false)
        && [gitfile, worktree, gitdir].into_iter().flatten().all(is_path_owned_by_current_user)
    {
        return true;
    }
    // The path is unsafe if it cannot be normalized for the comparison.
    let Some(path) = worktree.or(gitdir).and_then(realpath_gently) else { return false };
    let mut is_safe = false;
    git_protected_config(&mut |key, value, _| {
        if key == b"safe.directory" {
            path_allowlist_config_apply(key, value, &path, &mut is_safe, |allowed| {
                // Relative paths make little sense, except for ".", which
                // means the top level of any repository.
                let ok = is_absolute_path(allowed) || allowed == b".";
                if !ok {
                    warning!("{} '{}' not absolute", b(key), b(allowed));
                }
                ok
            });
        }
        0
    });
    is_safe
}

fn die_dubious_ownership(path: &[u8], mut report: Vec<u8>) -> ! {
    strbuf::complete(&mut report, b'\n');
    let mut quoted = Vec::new();
    sq_quote_buf_pretty(&mut quoted, path);
    die!(
        "detected dubious ownership in repository at '{}'\n{}To add an exception for this directory, call:\n\n\tgit config --global --add safe.directory {}",
        b(path),
        b(&report),
        b(&quoted)
    )
}

pub fn die_upon_dubious_ownership(gitfile: Option<&[u8]>, worktree: Option<&[u8]>, gitdir: Option<&[u8]>) {
    if !ensure_valid_ownership(gitfile, worktree, gitdir) {
        die_dubious_ownership(gitfile.or(gitdir).unwrap_or_default(), Vec::new());
    }
}

/// `safe.bareRepository`.
fn bare_repositories_allowed() -> bool {
    let mut allowed = true;
    git_protected_config(&mut |key, value, _| {
        if !key.eq_ignore_ascii_case(b"safe.bareRepository") {
            return 0;
        }
        match value {
            None => return config_error_nonbool(key),
            Some(b"explicit") => allowed = false,
            Some(b"all") => allowed = true,
            Some(_) => return -1,
        }
        0
    });
    allowed
}

/// Whether a bare repository is part of a non-bare one: its `.git` directory
/// or the one of a secondary worktree or submodule.
fn is_implicit_bare_repo(path: &[u8]) -> bool {
    let contains = |needle: &[u8]| path.windows(needle.len()).any(|w| w == needle);
    ends_with_path_components(path, b".git") || contains(b"/.git/worktrees/") || contains(b"/.git/modules/")
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DiscoveryResult {
    Explicit,
    Discovered,
    Bare,
    HitCeiling,
    HitMountPoint,
    InvalidGitfile,
    InvalidOwnership,
    DisallowedBare,
    InvalidFormat,
    CwdFailure,
}

impl DiscoveryResult {
    pub fn found(self) -> bool {
        matches!(self, DiscoveryResult::Explicit | DiscoveryResult::Discovered | DiscoveryResult::Bare)
    }
}

/// Searches `dir` and its parents without changing any global state. `dir`
/// ends up as the directory where the search ended. `gitdir` may be relative
/// to it.
fn repo_discovery_find_dir(
    dir: &mut Vec<u8>,
    gitdir: &mut Vec<u8>,
    _report: &mut Vec<u8>,
    die_on_error: bool,
) -> DiscoveryResult {
    // With an explicit GIT_DIR there is nothing to discover, but the
    // repository is still validated later.
    if let Some(env) = getenv("GIT_DIR") {
        gitdir.extend_from_slice(&env);
        return DiscoveryResult::Explicit;
    }
    let mut min_offset = offset_1st_component(dir);
    let ceil_offset = getenv("GIT_CEILING_DIRECTORIES")
        .and_then(|env| longest_ancestor_length(dir, &ceiling_directories(&env)))
        .map_or(min_offset as isize - 2, |n| n as isize);
    if min_offset > 0 && min_offset == dir.len() && !is_dir_sep(dir[min_offset - 1]) {
        dir.push(b'/');
        min_offset += 1;
    }
    // Test in the following order (relative to the dir): .git as a file, .git
    // as a directory, the directory itself (bare), then the same for the
    // parent directory, and so on.
    let one_filesystem = !git_env_bool("GIT_DISCOVERY_ACROSS_FILESYSTEM", false);
    let current_device = if one_filesystem { get_device_or_die(dir) } else { 0 };
    loop {
        let offset = dir.len();
        if offset > min_offset {
            dir.push(b'/');
        }
        dir.extend_from_slice(b".git");
        // The value to report, the directory itself and the gitfile.
        let mut found: Option<(Vec<u8>, Vec<u8>, Option<Vec<u8>>)> = None;
        match read_gitfile_gently(dir) {
            Ok(target) => found = Some((target.clone(), target, Some(dir.clone()))),
            Err(GitfileError::Missing) => {}
            Err(GitfileError::IsADir) => {
                if is_git_directory(dir) {
                    found = Some((b".git".to_vec(), dir.clone(), None));
                }
            }
            Err(_) if !die_on_error => return DiscoveryResult::InvalidGitfile,
            Err(GitfileError::StatFailed) => die!("error reading '{}'", b(dir)),
            Err(GitfileError::NotAFile) => die!("not a regular file: '{}'", b(dir)),
            Err(e) => read_gitfile_error_die(e, dir),
        }
        dir.truncate(offset);
        if let Some((value, candidate, gitfile)) = found {
            if !ensure_valid_ownership(gitfile.as_deref(), Some(dir), Some(&candidate)) {
                return DiscoveryResult::InvalidOwnership;
            }
            gitdir.extend_from_slice(&value);
            return DiscoveryResult::Discovered;
        }
        if is_git_directory(dir) {
            crate::trace2::data_string("setup", None, "implicit-bare-repository", &*dir);
            if !bare_repositories_allowed() && !is_implicit_bare_repo(dir) {
                return DiscoveryResult::DisallowedBare;
            }
            if !ensure_valid_ownership(None, None, Some(dir)) {
                return DiscoveryResult::InvalidOwnership;
            }
            gitdir.push(b'.');
            return DiscoveryResult::Bare;
        }
        if offset <= min_offset {
            return DiscoveryResult::HitCeiling;
        }
        let mut offset = offset as isize - 1;
        while offset > ceil_offset && !is_dir_sep(dir[offset as usize]) {
            offset -= 1;
        }
        if offset <= ceil_offset {
            return DiscoveryResult::HitCeiling;
        }
        dir.truncate((offset as usize).max(min_offset));
        if one_filesystem && current_device != get_device_or_die(dir) {
            return DiscoveryResult::HitMountPoint;
        }
    }
}

/// Finds the common and the git directory without setting anything up. They
/// are only given for a result that is [`DiscoveryResult::found`].
pub fn discover_git_directory_reason() -> (DiscoveryResult, Vec<u8>, Vec<u8>) {
    let failed = |result| (result, Vec::new(), Vec::new());
    let Some(mut dir) = getcwd() else { return failed(DiscoveryResult::CwdFailure) };
    let cwd_len = dir.len();
    let mut gitdir = Vec::new();
    let result = repo_discovery_find_dir(&mut dir, &mut gitdir, &mut Vec::new(), false);
    if !result.found() {
        return failed(result);
    }
    // It is relative to dir; make it absolute if that is not the current
    // directory.
    if dir.len() < cwd_len && !is_absolute_path(&gitdir) {
        // Avoid a trailing "/.".
        gitdir = if gitdir == b"." { dir } else { [&dir[..], b"/", &gitdir].concat() };
    }
    let (commondir, _) = get_common_dir(&gitdir);
    let mut candidate = RepositoryFormat::default();
    candidate.read(&xstrfmt!("{}/config", b(&commondir)));
    if let Err(err) = candidate.verify() {
        warning!("ignoring git dir '{}': {}", b(&gitdir), b(&err));
        return failed(DiscoveryResult::InvalidFormat);
    }
    (result, commondir, gitdir)
}

/// The common and the git directory.
pub fn discover_git_directory() -> Option<(Vec<u8>, Vec<u8>)> {
    let (result, commondir, gitdir) = discover_git_directory_reason();
    result.found().then_some((commondir, gitdir))
}

pub fn apply_repository_format(
    repo: &'static Repository,
    format: &RepositoryFormat,
    honor_env: bool,
) -> Result<(), Vec<u8>> {
    format.verify()?;
    if format.is_bare == Some(true) && format.work_tree.is_some() {
        // #22.2, #30
        warning!("core.bare and core.worktree do not make sense");
        repo.worktree_config_is_bogus.set(true);
    }
    if honor_env && let Some(file) = getenv("GIT_SHALLOW_FILE") {
        repo.alternate_shallow_file.set(Some(leak(file)));
    }
    repo.bare_cfg.set(format.is_bare);
    repo.set_hash_algo(format.hash_algo);
    repo.set_compat_hash_algo(format.compat_hash_algo);
    repo.set_ref_storage_format(format.ref_storage_format, format.ref_storage_payload.as_deref());
    repo.set_object_storage_format(format.object_storage_format, format.object_storage_payload.as_deref());
    repo.repository_format_worktree_config.set(format.worktree_config);
    repo.repository_format_submodule_path_cfg.set(format.submodule_path_cfg);
    repo.repository_format_relative_worktrees.set(format.relative_worktrees);
    repo.repository_format_partial_clone.set(format.partial_clone.clone().map(leak));
    repo.repository_format_precious_objects.set(format.precious_objects);
    Ok(())
}

/// Require the exact path instead of trying suffixes like `.git`.
pub const ENTER_REPO_STRICT: u32 = 1 << 0;
/// Do not check who owns the repository.
pub const ENTER_REPO_ANY_OWNER_OK: u32 = 1 << 1;

/// Changes into a repository given by the other side of a connection.
pub fn enter_repo(repo: &'static Repository, path: &[u8], flags: u32) -> Option<Vec<u8>> {
    let check_owner = |gitfile: Option<&[u8]>, dir: &[u8]| {
        if flags & ENTER_REPO_ANY_OWNER_OK == 0 {
            die_upon_dubious_ownership(gitfile, None, Some(dir));
        }
    };
    let mut validated_path;
    let dir = if flags & ENTER_REPO_STRICT == 0 {
        let mut len = path.len();
        while len > 1 && path[len - 1] == b'/' {
            len -= 1;
        }
        // A sanity check on untrusted input.
        if libc::PATH_MAX as usize <= len {
            return None;
        }
        validated_path = path[..len].to_vec();
        let mut used_path = validated_path.clone();
        if used_path.first() == Some(&b'~') {
            used_path = interpolate_path(&used_path, false)?;
        }
        let suffix = ["/.git", "", ".git/.git", ".git"].into_iter().find(|suffix| {
            let candidate = [&used_path[..], suffix.as_bytes()].concat();
            stat(&candidate)
                .is_some_and(|st| s_isreg(st.st_mode) || (s_isdir(st.st_mode) && is_git_directory(&candidate)))
        })?;
        used_path.extend_from_slice(suffix.as_bytes());
        validated_path.extend_from_slice(suffix.as_bytes());
        let gitfile = read_gitfile(&used_path);
        check_owner(gitfile.as_deref(), &used_path);
        gitfile.unwrap_or(used_path)
    } else {
        let gitfile = read_gitfile(path);
        check_owner(gitfile.as_deref(), path);
        validated_path = gitfile.unwrap_or_else(|| path.to_vec());
        validated_path.clone()
    };
    if chdir(&dir) != 0 || !is_git_directory(b".") {
        return None;
    }
    apply_and_export_relative_gitdir(repo, b".", false);
    let mut format = RepositoryFormat::default();
    format.read_and_verify(b".", None);
    if let Err(err) = apply_repository_format(repo, &format, true) {
        die!("{}", b(&err));
    }
    repo.set_objects(odb_new(repo, ODB_NEW_HONOR_ENV));
    HAVE_REPOSITORY.set(true);
    Some(validated_path)
}

/// Works only before a work tree was used; for git-clone, not for flipping
/// between work trees.
pub(crate) fn set_git_work_tree(repo: &'static Repository, new_work_tree: &[u8]) {
    if repo.worktree_initialized.replace(true) {
        let new_work_tree = realpath(new_work_tree);
        let old = repo.work_tree().unwrap_or_default();
        if new_work_tree != old {
            die!(
                "internal error: work tree has already been set\nCurrent worktree: {}\nNew worktree: {}",
                b(old),
                b(&new_work_tree)
            );
        }
        return;
    }
    repo.set_worktree(new_work_tree);
}

/// Sets up the repository around the current directory and returns the prefix.
/// Without a repository this dies, unless `nongit_ok` is given; it is then set
/// to a nonzero value.
pub fn setup_git_directory_gently(repo: &'static Repository, mut nongit_ok: Option<&mut i32>) -> Option<&'static [u8]> {
    let mut discovery = RepoDiscovery::default();
    // An incomplete configuration may have been read before; later queries
    // must see the one of the repository.
    repo.config_clear();
    discovery.run(nongit_ok.as_deref_mut());
    let have_repository = nongit_ok.is_none_or(|n| *n == 0);
    HAVE_REPOSITORY.set(have_repository);

    // Bogus values of GIT_DIR are allowed for now.
    if have_repository || getenv("GIT_DIR").is_some() {
        if let Some(worktree) = &discovery.worktree {
            set_git_work_tree(repo, worktree);
        }
        match &discovery.gitdir {
            Some(gitdir) => apply_and_export_relative_gitdir(repo, gitdir, false),
            None => apply_gitdir_and_environment(repo, &getenv("GIT_DIR").unwrap_or_else(|| b".git".to_vec())),
        }
        if have_repository {
            let format = &mut discovery.format;
            // The environment overrides the repository's extensions.
            if let Some(uri) = getenv("GIT_REF_STORAGE_FORMAT").or_else(|| getenv("GIT_REFERENCE_BACKEND")) {
                (format.ref_storage_format, format.ref_storage_payload) = RefStorageFormat::by_uri(&uri);
                if format.ref_storage_format == RefStorageFormat::Unknown {
                    die!("unknown ref storage format: '{}'", b(&uri));
                }
            }
            if let Some(uri) = getenv("GIT_OBJECT_STORAGE_FORMAT") {
                (format.object_storage_format, format.object_storage_payload) = ObjectStorageFormat::by_uri(&uri);
                if format.object_storage_format == ObjectStorageFormat::Unknown {
                    die!("unknown object storage format: '{}'", b(&uri));
                }
            }
            if let Err(err) = apply_repository_format(repo, format, true) {
                die!("{}", b(&err));
            }
            repo.set_objects(odb_new(repo, ODB_NEW_HONOR_ENV));
        }
    }
    // This looks at the configuration of the repository found above.
    let prefix = discovery.prefix.map(|p| leak(precompose_string_if_needed(&p)));
    repo.prefix.set(prefix);
    setenv("GIT_PREFIX", prefix.unwrap_or_default());
    setup_original_cwd(repo);
    prefix
}

pub fn setup_git_directory(repo: &'static Repository) -> Option<&'static [u8]> {
    setup_git_directory_gently(repo, None)
}

/// Opens missing standard file descriptors to /dev/null.
pub fn sanitize_stdfds() {
    let mut fd = xopen(b"/dev/null", libc::O_RDWR, 0);
    while fd < 2 {
        // SAFETY: duplicates a descriptor that is open.
        fd = unsafe { libc::dup(fd) };
        if fd < 0 {
            die_errno!("dup failed");
        }
    }
    if fd > 2 {
        close(fd);
    }
}

/// Continues in a child in a new session. Fails only by dying.
pub fn daemonize() {
    // SAFETY: the process has no other threads at this point, so that the
    // child may go on normally.
    let (parent_pid, child_pid) = unsafe { (libc::getpid(), libc::fork()) };
    match child_pid {
        0 => {
            // SAFETY: always succeeds.
            let pid = unsafe { libc::getpid() };
            crate::tempfile::reassign_tempfile_ownership(parent_pid, pid);
        }
        -1 => die_errno!("fork failed"),
        _ => {
            // Leave the temporary files to the child.
            crate::tempfile::reassign_tempfile_ownership(parent_pid, child_pid);
            crate::stdio::exit(0);
        }
    }
    // SAFETY: no memory is involved.
    if unsafe { libc::setsid() } == -1 {
        die_errno!("setsid failed");
    }
    (0..3).for_each(|fd| _ = close(fd));
    sanitize_stdfds();
}

/// The directory whose contents new repositories start with. It may be empty,
/// which means none.
pub fn get_template_dir(option_template: Option<&[u8]>) -> Vec<u8> {
    if let Some(dir) = option_template {
        return dir.to_vec();
    }
    if let Some(dir) = getenv("GIT_TEMPLATE_DIR") {
        return dir;
    }
    let mut configured = None;
    git_protected_config(&mut |key, value, _| {
        if key == b"init.templatedir" {
            configured = None;
            if value.is_some() {
                let mut path = None;
                if git_config_pathname(&mut path, key, value) == 0 {
                    configured = path.or_else(|| value.map(<[u8]>::to_vec));
                }
            }
        }
        0
    });
    configured.unwrap_or_else(|| crate::exec_cmd::system_path(b"share/git-core/templates"))
}

/// `path` and `template_path` end in a slash.
fn copy_templates_1(repo: &'static Repository, path: &[u8], template_path: &[u8], dir: Dir) {
    // Note: if ".git/hooks" file exists in the repository being
    // re-initialized, /etc/core-git/templates/hooks/update would
    // cause "git init" to fail here.  I think this is sane but
    // it means that the set of templates we ship by default, along
    // with the way the namespace under .git/ is organized, should
    // be really carefully chosen.
    safe_create_dir(repo, path, true);
    for de in dir {
        if de.name.starts_with(b".") {
            continue;
        }
        let mut path = [path, &de.name].concat();
        let mut template_path = [template_path, &de.name].concat();
        let exists = lstat(&path).is_some();
        if !exists && errno() != libc::ENOENT {
            die_errno!("cannot stat '{}'", b(&path));
        }
        let Some(st_template) = lstat(&template_path) else {
            die_errno!("cannot stat template '{}'", b(&template_path));
        };

        if s_isdir(st_template.st_mode) {
            let Some(subdir) = read_dir(&template_path) else {
                die_errno!("cannot opendir '{}'", b(&template_path));
            };
            path.push(b'/');
            template_path.push(b'/');
            copy_templates_1(repo, &path, &template_path, subdir);
        } else if exists {
        } else if s_islnk(st_template.st_mode) {
            let Some(lnk) = strbuf::readlink(&template_path) else {
                die_errno!("cannot readlink '{}'", b(&template_path));
            };
            if symlink(&lnk, &path) != 0 {
                die_errno!("cannot symlink '{}' '{}'", b(&lnk), b(&path));
            }
        } else if s_isreg(st_template.st_mode) {
            if !copy_file(repo, &path, &template_path, u32::from(st_template.st_mode)) {
                die_errno!("cannot copy '{}' to '{}'", b(&template_path), b(&path));
            }
        } else {
            error!("ignoring template {}", b(&template_path));
        }
    }
}

fn copy_templates(repo: &'static Repository, option_template: Option<&[u8]>) {
    let template_dir = get_template_dir(option_template);
    if template_dir.is_empty() {
        return;
    }
    let mut template_path = template_dir.clone();
    strbuf::complete(&mut template_path, b'/');
    let Some(dir) = read_dir(&template_path) else {
        warning!("templates not found in {}", b(&template_dir));
        return;
    };

    // Make sure that template is from the correct vintage
    let mut template_format = RepositoryFormat::default();
    template_format.read(&[&template_path[..], b"config"].concat());

    // No mention of version at all is OK, but anything else should be
    // verified.
    if template_format.version >= 0
        && let Err(err) = template_format.verify()
    {
        warning!("not copying templates from '{}': {}", b(&template_dir), b(&err));
        return;
    }

    let mut path = repo.common_dir().to_vec();
    strbuf::complete(&mut path, b'/');
    copy_templates_1(repo, &path, &template_path, dir);
}

/// If the git_dir is not directly inside the working tree, then git will not
/// find it by default, and we need to set the worktree explicitly.
fn needs_work_tree_config(git_dir: &[u8], work_tree: &[u8]) -> bool {
    !(work_tree == b"/" && git_dir == b"/.git" || git_dir.strip_prefix(work_tree) == Some(b"/.git"))
}

/// The format of a repository without a hash algorithm is only used by a clone
/// that does not know the one of the remote repository yet.
pub fn initialize_repository_version(
    repo: &'static Repository,
    hash_algo: Option<HashAlgo>,
    ref_storage_format: RefStorageFormat,
    object_storage_format: ObjectStorageFormat,
    reinit: bool,
) {
    let mut target_version = GIT_REPO_VERSION;
    let ref_payload = repo.ref_storage_payload.get();
    let object_payload = repo.object_storage_payload.get();

    // Note that we initialize the repository version to 1 when the ref
    // storage format is unknown. This is on purpose so that we can add the
    // correct object format to the config during git-clone(1). The format
    // version will get adjusted by git-clone(1) once it has learned about
    // the remote repository's format.
    if hash_algo != Some(HashAlgo::Sha1)
        || ref_storage_format != RefStorageFormat::Files
        || ref_payload.is_some()
        || object_storage_format != ObjectStorageFormat::Files
        || object_payload.is_some()
    {
        target_version = GIT_REPO_VERSION_READ;
    }

    let set_extension = |key: &[u8], value: Option<Vec<u8>>| match value {
        Some(value) => repo_config_set(repo, key, Some(&value)),
        None if reinit => _ = repo_config_set_gently(repo, key, None),
        None => {}
    };
    let with_payload = |name: &str, payload: Option<&[u8]>, default: bool| match payload {
        Some(payload) => Some(xstrfmt!("{}://{}", name, b(payload))),
        None => (!default).then(|| name.as_bytes().to_vec()),
    };
    let hash = hash_algo.filter(|&algo| algo != HashAlgo::Sha1);
    set_extension(b"extensions.objectformat", hash.map(|algo| algo.name().as_bytes().to_vec()));
    let is_files = ref_storage_format == RefStorageFormat::Files;
    set_extension(b"extensions.refstorage", with_payload(ref_storage_format.name(), ref_payload, is_files));
    let is_files = object_storage_format == ObjectStorageFormat::Files;
    set_extension(b"extensions.objectstorage", with_payload(object_storage_format.name(), object_payload, is_files));

    if reinit {
        let mut repo_fmt = RepositoryFormat::default();
        repo_fmt.read(&repo_common_path(repo, "config"));
        if !repo_fmt.v1_only_extensions.is_empty() {
            target_version = GIT_REPO_VERSION_READ;
        }
    }

    if repo.config_get_bool("init.defaultsubmodulepathconfig").unwrap_or(false) {
        // extensions.submodulepathconfig requires at least version 1
        target_version = target_version.max(1);
        repo_config_set(repo, b"extensions.submodulepathconfig", Some(b"true"));
    }

    repo_config_set(repo, b"core.repositoryformatversion", Some(target_version.to_string().as_bytes()));
}

fn is_reinit(repo: &'static Repository) -> bool {
    let head = repo_git_path(repo, "HEAD");
    access(&head, libc::R_OK) == 0 || strbuf::readlink(&head).is_some()
}

pub fn create_reference_database(repo: &'static Repository, initial_branch: Option<&[u8]>, _quiet: bool) {
    let reinit = is_reinit(repo);
    if reinit && initial_branch.is_some() {
        warning!("re-init: ignored --initial-branch={}", b(initial_branch.unwrap_or_default()));
    }
    die!("not ported: creating the reference database");
}

/// Returns whether the repository existed before.
fn create_default_files(
    repo: &'static Repository,
    template_path: Option<&[u8]>,
    original_git_dir: &[u8],
    fmt: &RepositoryFormat,
    init_shared_repository: Option<i32>,
) -> bool {
    let work_tree = repo.work_tree();
    let set = |key: &str, value: &[u8]| repo_config_set(repo, key.as_bytes(), Some(value));

    // First copy the templates -- we might have the default
    // config file there, in which case we would want to read
    // from it after installing.
    //
    // Before reading that config, we also need to clear out any cached
    // values (since we've just potentially changed what's available on
    // disk).
    copy_templates(repo, template_path);
    repo.config_clear();
    repo.reset_shared_repository();
    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));

    let reinit = is_reinit(repo);

    // We must make sure command-line options continue to override any
    // values we might have just re-read from the config.
    if let Some(shared) = init_shared_repository {
        repo.set_shared_repository(shared);
    }
    repo.bare_cfg.set(Some(work_tree.is_none()));

    // We would have created the above under user's umask -- under
    // shared-repository settings, we would need to fix them up.
    if repo.shared_repository() != 0 {
        adjust_shared_perm(repo, repo.git_dir());
    }

    initialize_repository_version(repo, Some(fmt.hash_algo), fmt.ref_storage_format, fmt.object_storage_format, reinit);

    // Check filemode trustability
    let path = repo_git_path(repo, "config");
    let filemode = lstat(&path).is_none_or(|st1| {
        let mode = st1.st_mode;
        let trusted = chmod(&path, u32::from(mode ^ libc::S_IXUSR)) == 0
            && lstat(&path).is_some_and(|st2| st2.st_mode != mode)
            && chmod(&path, u32::from(mode)) == 0;
        trusted && (reinit || mode & libc::S_IXUSR == 0)
    });
    set("core.filemode", if filemode { b"true" } else { b"false" });

    if repo.is_bare() {
        set("core.bare", b"true");
    } else {
        set("core.bare", b"false");
        // allow template config file to override the default
        if repo.config_get_string_tmp("core.logallrefupdates").is_none() {
            set("core.logallrefupdates", b"true");
        }
        let work_tree = work_tree.unwrap_or_default();
        if needs_work_tree_config(original_git_dir, work_tree) {
            set("core.worktree", work_tree);
        }
    }

    if !reinit {
        // Check if symlink is supported in the work tree
        let mut path = repo_git_path(repo, "tXXXXXX");
        let fd = git_mkstemps_mode(&mut path, 0, 0o600);
        if fd < 0 {
            die_errno!("Unable to create temporary file '{}'", b(&path));
        }
        if close(fd) == 0
            && unlink(&path) == 0
            && symlink(b"testing", &path) == 0
            && lstat(&path).is_some_and(|st| s_islnk(st.st_mode))
        {
            unlink(&path); // good
        } else {
            set("core.symlinks", b"false");
        }

        // Check if the filesystem is case-insensitive
        if access(&repo_git_path(repo, "CoNfIg"), libc::F_OK) == 0 {
            set("core.ignorecase", b"true");
        }
        probe_utf8_pathname_composition();
    }
    reinit
}

pub fn create_object_database(repo: &'static Repository, alternates: &[Vec<u8>]) {
    // Create the "objects" directory in the common directory. This is done
    // so that the repository can be discovered regardless of the backend
    // used.
    //
    // Note that we only do this in case the object directory wasn't
    // overwritten via an environment variable. If it _is_ being overridden
    // then we skip this step, as the repository won't be discoverable
    // anyway without the environment variable.
    if getenv("GIT_OBJECT_DIRECTORY").is_none() {
        safe_create_dir(repo, &repo_common_path(repo, "objects"), true);
    }
    repo.set_objects(odb_new(repo, ODB_NEW_HONOR_ENV));
    if repo.objects().source().create_on_disk(alternates) < 0 {
        die!("failed creating object database");
    }
}

fn separate_git_dir(_repo: &'static Repository, git_dir: &[u8], git_link: &[u8]) {
    if let Some(st) = stat(git_link) {
        let src = match st.st_mode {
            mode if s_isreg(mode) => read_gitfile(git_link).unwrap_or_default(),
            mode if s_isdir(mode) => git_link.to_vec(),
            mode => die!("unable to handle file type {}", mode),
        };
        if is_directory(&[&src[..], b"/worktrees"].concat()) {
            die!("not ported: repairing worktrees after moving the repository");
        }
        if rename(&src, git_dir) != 0 {
            die_errno!("unable to move {} to {}", b(&src), b(git_dir));
        }
    }
    write_file_buf(git_link, &xstrfmt!("gitdir: {}\n", b(git_dir)));
}

/// A storage format from the command line, the environment or the configuration.
type Format<F> = (F, Option<Vec<u8>>);

#[derive(Default)]
struct DefaultFormatConfig {
    hash: Option<HashAlgo>,
    ref_storage: Option<Format<RefStorageFormat>>,
    object_storage: Option<Format<ObjectStorageFormat>>,
}

impl DefaultFormatConfig {
    fn read(&mut self, key: &[u8], value: Option<&[u8]>) -> i32 {
        let text = match key {
            b"init.defaultobjectformat"
            | b"init.defaultrefstorageformat"
            | b"init.defaultrefformat"
            | b"init.defaultobjectstorageformat" => match value {
                Some(value) => value,
                None => return config_error_nonbool(key),
            },
            // Enable the reftable format when "features.experimental" is enabled.
            // "init.defaultRefStorageFormat" takes precedence over this setting.
            b"feature.experimental" => {
                if self.ref_storage.is_none() && git_config_bool(key, value) {
                    self.ref_storage = Some((RefStorageFormat::Reftable, None));
                }
                return 0;
            }
            _ => return 0,
        };
        match key {
            b"init.defaultobjectformat" => {
                self.hash = HashAlgo::by_name(text);
                if self.hash.is_none() {
                    warning!("unknown hash algorithm '{}'", b(text));
                }
            }
            b"init.defaultobjectstorageformat" => {
                let format = ObjectStorageFormat::by_uri(text);
                self.object_storage = (format.0 != ObjectStorageFormat::Unknown).then_some(format);
                if self.object_storage.is_none() {
                    warning!("unknown object storage format '{}'", b(text));
                }
            }
            _ => {
                let format = RefStorageFormat::by_uri(text);
                self.ref_storage = (format.0 != RefStorageFormat::Unknown).then_some(format);
                if self.ref_storage.is_none() {
                    warning!("unknown ref storage format '{}'", b(text));
                }
            }
        }
        0
    }
}

/// Finds the storage format in the order of preference: the command line,
/// `env`, the existing repository, `default_env`, the configuration, and
/// finally the files format.
fn choose_format<F: Copy + PartialEq + Default>(
    kind: &str,
    by_uri: fn(&[u8]) -> Format<F>,
    option: Option<&[u8]>,
    env: &[&str],
    existing: Option<Format<F>>,
    default_env: &[&str],
    configured: Option<Format<F>>,
    files: F,
) -> Format<F> {
    let check = |uri: &[u8], place: &str| {
        let format = by_uri(uri);
        if format.0 == F::default() {
            die!("unknown {} storage format specified via {}: '{}'", kind, place, b(uri));
        }
        format
    };
    let from_env = |names: &[&str]| names.iter().find_map(|name| getenv(name).map(|uri| check(&uri, name)));
    option
        .map(|uri| check(uri, "command line"))
        .or_else(|| from_env(env))
        .or(existing)
        .or_else(|| from_env(default_env))
        .or(configured)
        .unwrap_or((files, None))
}

fn repository_format_configure(
    repo_fmt: &mut RepositoryFormat,
    hash: Option<HashAlgo>,
    ref_storage_format_uri: Option<&[u8]>,
    object_storage_format_uri: Option<&[u8]>,
) {
    let mut cfg = DefaultFormatConfig::default();
    let opts =
        ConfigOptions { respect_includes: true, ignore_repo: true, ignore_worktree: true, ..ConfigOptions::default() };
    config_with_options(&mut |key, value, _| cfg.read(key, value), None, None, &opts);
    let exists = repo_fmt.version >= 0;

    // If the user specified a hash algorithm on the command line, then use
    // that.  Otherwise, if the repository exists, use that algorithm; if
    // not, choose the environment variable or config option in that order,
    // and then fall back to the default.
    //
    // If the repository is already initialized and we pick a different
    // algorithm than the current one, we will reject that below.
    let hash = hash
        .or(exists.then_some(repo_fmt.hash_algo))
        .or_else(|| {
            let env = getenv("GIT_DEFAULT_HASH")?;
            Some(HashAlgo::by_name(&env).unwrap_or_else(|| die!("unknown hash algorithm '{}'", b(&env))))
        })
        .or(cfg.hash)
        .unwrap_or(HashAlgo::Sha1);

    let refs = choose_format(
        "ref",
        RefStorageFormat::by_uri,
        ref_storage_format_uri,
        &["GIT_REF_STORAGE_FORMAT", "GIT_REFERENCE_BACKEND"],
        exists.then(|| (repo_fmt.ref_storage_format, repo_fmt.ref_storage_payload.clone())),
        &["GIT_DEFAULT_REF_STORAGE_FORMAT", "GIT_DEFAULT_REF_FORMAT"],
        cfg.ref_storage,
        RefStorageFormat::Files,
    );
    let objects = choose_format(
        "object",
        ObjectStorageFormat::by_uri,
        object_storage_format_uri,
        &["GIT_OBJECT_STORAGE_FORMAT"],
        exists.then(|| (repo_fmt.object_storage_format, repo_fmt.object_storage_payload.clone())),
        &["GIT_DEFAULT_OBJECT_STORAGE_FORMAT"],
        cfg.object_storage,
        ObjectStorageFormat::Files,
    );

    // If we have a preexisting repository we need to verify that its
    // current storage formats do not change.
    if exists {
        if hash != repo_fmt.hash_algo {
            die!("attempt to reinitialize repository with different hash");
        }
        if refs.0 != repo_fmt.ref_storage_format {
            die!("attempt to reinitialize repository with different reference storage format");
        }
        if refs.1.as_deref().unwrap_or_default() != repo_fmt.ref_storage_payload.as_deref().unwrap_or_default() {
            die!("attempt to reinitialize repository with different reference storage payload");
        }
        if objects.0 != repo_fmt.object_storage_format {
            die!("attempt to reinitialize repository with different object storage format");
        }
        if objects.1.as_deref().unwrap_or_default() != repo_fmt.object_storage_payload.as_deref().unwrap_or_default() {
            die!("attempt to reinitialize repository with different object storage payload");
        }
    }

    repo_fmt.hash_algo = hash;
    (repo_fmt.ref_storage_format, repo_fmt.ref_storage_payload) = refs;
    (repo_fmt.object_storage_format, repo_fmt.object_storage_payload) = objects;
}

/// The arguments of [`create_repository`].
#[derive(Default)]
pub struct CreateRepository<'a> {
    pub git_dir: &'a [u8],
    pub real_git_dir: Option<&'a [u8]>,
    pub worktree: Option<&'a [u8]>,
    pub template_dir: Option<&'a [u8]>,
    pub hash: Option<HashAlgo>,
    pub ref_storage_format_uri: Option<&'a [u8]>,
    pub object_storage_format_uri: Option<&'a [u8]>,
    pub init_shared_repository: Option<i32>,
    /// Whether the repository may exist already.
    pub reinit_ok: bool,
}

/// Returns whether the repository existed before.
pub fn create_repository(repo: &'static Repository, args: &CreateRepository<'_>) -> bool {
    let original_git_dir = realpath(args.git_dir);
    repo.clear();
    repo.initialize();

    if let Some(real_git_dir) = args.real_git_dir {
        for dir in [args.git_dir, real_git_dir] {
            if !args.reinit_ok && stat(dir).is_some() {
                die!("{} already exists", b(dir));
            }
        }
        apply_and_export_relative_gitdir(repo, real_git_dir, true);
        separate_git_dir(repo, repo.git_dir(), &original_git_dir);
    } else {
        apply_and_export_relative_gitdir(repo, args.git_dir, true);
    }
    let git_dir = repo.git_dir();

    if let Some(worktree) = args.worktree {
        set_git_work_tree(repo, worktree);
    }

    // Check to see if the repository version is right.
    // Note that a newly created repository does not have
    // config file, so this will not fail.  What we are catching
    // is an attempt to reinitialize new repository with an old tool.
    let mut repo_fmt = RepositoryFormat::default();
    repo_fmt.read_and_verify(git_dir, None);
    repository_format_configure(&mut repo_fmt, args.hash, args.ref_storage_format_uri, args.object_storage_format_uri);
    if let Err(err) = apply_repository_format(repo, &repo_fmt, true) {
        die!("{}", b(&err));
    }

    // This must happen after we have set up the repository format such that
    // we can evaluate includeIf conditions correctly in the case of
    // re-initialization.
    repo_config(Some(repo), &mut |var, value, kvi| git_default_core_config(var, value, kvi));

    if let Some(shared) = args.init_shared_repository {
        repo.set_shared_repository(shared);
    }

    safe_create_dir(repo, git_dir, false);

    let reinit =
        create_default_files(repo, args.template_dir, &original_git_dir, &repo_fmt, args.init_shared_repository);

    let shared = repo.shared_repository();
    if shared != 0 {
        // We do not spell "group" and such, so that
        // the configuration can be read by older version
        // of git. Note, we use octal numbers for new share modes,
        // and compatibility values for PERM_GROUP and
        // PERM_EVERYBODY.
        let value = match shared {
            // force to the mode value
            mode if mode < 0 => format!("0{:o}", -mode),
            PERM_GROUP => OLD_PERM_GROUP.to_string(),
            PERM_EVERYBODY => OLD_PERM_EVERYBODY.to_string(),
            _ => BUG!("invalid value for shared_repository"),
        };
        repo_config_set(repo, b"core.sharedrepository", Some(value.as_bytes()));
        repo_config_set(repo, b"receive.denyNonFastforwards", Some(b"true"));
    }
    reinit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(config: &[(&str, &str)]) -> RepositoryFormat {
        let mut f = RepositoryFormat::default();
        let kvi = KeyValueInfo::from_param();
        for (k, v) in config {
            f.check(k.as_bytes(), Some(v.as_bytes()), &kvi);
        }
        f
    }

    #[test]
    fn repository_formats() {
        let f = format(&[("core.repositoryformatversion", "0"), ("extensions.objectformat", "sha256")]);
        assert_eq!(f.verify().unwrap_err(), b"repo version is 0, but v1-only extension found:\n\tobjectformat");
        let f = format(&[("core.repositoryformatversion", "1"), ("extensions.refstorage", "reftable://x")]);
        assert!(f.verify().is_ok());
        assert_eq!(f.ref_storage_format, RefStorageFormat::Reftable);
        assert_eq!(f.ref_storage_payload.as_deref(), Some(&b"x"[..]));
        let f = format(&[("core.repositoryformatversion", "1"), ("extensions.a", ""), ("extensions.b", "")]);
        assert_eq!(f.verify().unwrap_err(), b"unknown repository extensions found:\n\ta\n\tb");
        let f = format(&[("core.repositoryformatversion", "0"), ("extensions.a", "")]);
        assert!(f.verify().is_ok());
        assert!(format(&[("core.repositoryformatversion", "2")]).verify().is_err());
    }

    #[test]
    fn pathspec_lookalikes() {
        assert!(looks_like_pathspec(b"*.c"));
        assert!(!looks_like_pathspec(b"a\\*b"));
        assert!(looks_like_pathspec(b":(top)x"));
        assert!(!looks_like_pathspec(b"plain"));
    }
}
