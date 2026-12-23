//! The configuration of submodules in `.gitmodules`. Ported from
//! submodule-config.c.
//!
//! The submodule config cache allows to read submodule
//! configurations/information from specified revisions. Internally
//! information is lazily read into a cache that is used to avoid
//! unnecessary parsing of the same .gitmodules files. Lookups can be done by
//! submodule path or name.

use crate::config::*;
use crate::cstdlib::c_str;
use crate::dir::{starts_with_dot_dot_slash, starts_with_dot_slash};
use crate::hash::ObjectId;
use crate::object::{ObjectType, s_isdir, s_isgitlink};
use crate::object_name::repo_get_oid;
use crate::parse::git_parse_maybe_bool;
use crate::parse_options::{Opt, opt_callback};
use crate::path::{file_exists, looks_like_command_line_option, repo_worktree_path};
use crate::repository::Repository;
use crate::submodule::{
    SubmoduleRecurseMode, SubmoduleUpdateStrategy, is_gitmodules_unmerged, is_tree_submodule_active,
    parse_submodule_update_strategy,
};
use crate::thread_utils::online_cpus;
use crate::tree_walk::{TreeDesc, fill_tree_descriptor};
use crate::url::url_decode;
use crate::urlmatch::url_normalize;
use crate::usage::b;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

pub const GITMODULES_FILE: &[u8] = b".gitmodules";
pub const GITMODULES_INDEX: &[u8] = b":.gitmodules";
pub const GITMODULES_HEAD: &[u8] = b"HEAD:.gitmodules";

/// Submodule entry containing the information about a certain submodule
/// in a certain revision. It is returned by the lookup functions.
#[derive(Clone, Debug)]
pub struct Submodule {
    pub path: Option<Vec<u8>>,
    pub name: Vec<u8>,
    pub url: Option<Vec<u8>>,
    pub fetch_recurse: SubmoduleRecurseMode,
    pub ignore: Option<Vec<u8>>,
    pub branch: Option<Vec<u8>>,
    pub update_strategy: SubmoduleUpdateStrategy,
    /// the object id of the responsible .gitmodules file
    pub gitmodules_oid: ObjectId,
    pub recommend_shallow: Option<bool>,
}

impl Submodule {
    pub(crate) fn new(name: &[u8], gitmodules_oid: &ObjectId) -> Submodule {
        Submodule {
            path: None,
            name: name.to_vec(),
            url: None,
            fetch_recurse: SubmoduleRecurseMode::None,
            ignore: None,
            branch: None,
            update_strategy: SubmoduleUpdateStrategy::Unspecified,
            gitmodules_oid: *gitmodules_oid,
            recommend_shallow: None,
        }
    }

    /// The path of a submodule that was looked up by it.
    pub fn path(&self) -> &[u8] {
        self.path.as_deref().unwrap_or_else(|| BUG!("submodule '{}' has no path", b(&self.name)))
    }
}

/// `struct submodule_cache`: entries by the blob of the .gitmodules file, the
/// null ID for the work tree, and the name or path of the submodule.
#[derive(Default)]
pub struct SubmoduleCache {
    for_name: RefCell<HashMap<(ObjectId, Vec<u8>), Rc<Submodule>>>,
    /// The names of submodules by path.
    for_path: RefCell<HashMap<(ObjectId, Vec<u8>), Vec<u8>>>,
    gitmodules_read: Cell<bool>,
}

#[derive(Clone, Copy)]
enum LookupType {
    Name,
    Path,
}

impl SubmoduleCache {
    /// `submodule_free()`
    pub fn clear(&self) {
        self.for_name.borrow_mut().clear();
        self.for_path.borrow_mut().clear();
        self.gitmodules_read.set(false);
    }

    fn lookup(&self, gitmodules_oid: &ObjectId, key: &[u8], lookup_type: LookupType) -> Option<Rc<Submodule>> {
        let mut key = (*gitmodules_oid, key.to_vec());
        if let LookupType::Path = lookup_type {
            key.1 = self.for_path.borrow().get(&key)?.clone();
        }
        self.for_name.borrow().get(&key).cloned()
    }

    fn update(&self, gitmodules_oid: &ObjectId, name: &[u8], f: impl FnOnce(&mut Submodule)) {
        if let Some(submodule) = self.for_name.borrow_mut().get_mut(&(*gitmodules_oid, name.to_vec())) {
            f(Rc::make_mut(submodule));
        }
    }

    fn lookup_or_create_by_name(&self, gitmodules_oid: &ObjectId, name: &[u8]) -> Rc<Submodule> {
        let mut for_name = self.for_name.borrow_mut();
        let entry = for_name.entry((*gitmodules_oid, name.to_vec()));
        entry.or_insert_with(|| Rc::new(Submodule::new(name, gitmodules_oid))).clone()
    }

    fn set_path(&self, submodule: &Submodule, path: &[u8]) {
        let oid = submodule.gitmodules_oid;
        let mut for_path = self.for_path.borrow_mut();
        if let Some(old) = &submodule.path {
            for_path.remove(&(oid, old.clone()));
        }
        for_path.insert((oid, path.to_vec()), submodule.name.clone());
        self.update(&oid, &submodule.name, |submodule| submodule.path = Some(path.to_vec()));
    }
}

/// Is the name syntactically acceptable as a submodule "name"
/// (e.g., that may be found in the subsection of a .gitmodules file)?
pub fn check_submodule_name(name: &[u8]) -> bool {
    // Look for '..' as a path component. Check is_xplatform_dir_sep() as
    // separators rather than is_dir_sep(), because we want the name rules
    // to be consistent across platforms.
    !name.is_empty() && name.split(|&c| c == b'/' || c == b'\\').all(|component| component != b"..")
}

fn submodule_url_is_relative(url: &[u8]) -> bool {
    starts_with_dot_slash(url) || starts_with_dot_dot_slash(url)
}

/// Count directory components that a relative submodule URL should chop
/// from the remote_url it is to be resolved against.
///
/// In other words, this counts "../" components at the start of a
/// submodule URL.
///
/// Returns the number of directory components to chop and the url after all
/// leading "./" and "../" components.
fn count_leading_dotdots(mut url: &[u8]) -> (usize, &[u8]) {
    let mut result = 0;
    loop {
        if starts_with_dot_dot_slash(url) {
            result += 1;
            url = &url[3..];
        } else if starts_with_dot_slash(url) {
            url = &url[2..];
        } else {
            return (result, url);
        }
    }
}

/// Check whether a transport is implemented by git-remote-curl.
///
/// If it is, returns the URL that would be passed to git-remote-curl.
///
/// Examples:
///   http::https://example.com/repo.git -> https://example.com/repo.git
///   https://example.com/repo.git -> https://example.com/repo.git
///   git://example.com/repo.git -> None
///
/// This is for use in checking for previously exploitable bugs that
/// required a submodule URL to be passed to git-remote-curl.
fn url_to_curl_url(url: &[u8]) -> Option<&[u8]> {
    // We don't need to check for case-aliases, "http.exe", and so
    // on because in the default configuration, is_transport_allowed
    // prevents URLs with those schemes from being cloned
    // automatically.
    let explicit: [&[u8]; 4] = [b"http::", b"https::", b"ftp::", b"ftps::"];
    let implied: [&[u8]; 4] = [b"http://", b"https://", b"ftp://", b"ftps://"];
    let explicit = explicit.iter().find_map(|prefix| url.strip_prefix(*prefix));
    explicit.or_else(|| implied.iter().any(|prefix| url.starts_with(prefix)).then_some(url))
}

/// Only up to an encoded NUL, as upstream.
fn decodes_to_newline(url: &[u8]) -> bool {
    c_str(&url_decode(url)).contains(&b'\n')
}

/// Is the URL valid per RFC3986?
pub fn check_submodule_url(url: &[u8]) -> bool {
    if looks_like_command_line_option(url) {
        return false;
    }
    if submodule_url_is_relative(url) || url.starts_with(b"git://") {
        // This could be appended to an http URL and url-decoded;
        // check for malicious characters.
        if decodes_to_newline(url) {
            return false;
        }
        // URLs which escape their root via "../" can overwrite
        // the host field and previous components, resolving to
        // URLs like https::example.com/submodule.git and
        // https:///example.com/submodule.git that were
        // susceptible to CVE-2020-11008.
        let (dotdots, next) = count_leading_dotdots(url);
        return dotdots == 0 || !matches!(next.first(), Some(b':' | b'/'));
    }
    if let Some(curl_url) = url_to_curl_url(url) {
        return url_normalize(curl_url).is_ok_and(|normalized| !decodes_to_newline(&normalized.url));
    }
    true
}

fn name_and_item_from_var(var: &[u8]) -> Option<(&[u8], &[u8])> {
    let (subsection, key) = parse_config_key(var, b"submodule")?;
    let name = subsection?;
    if !check_submodule_name(name) {
        warning!("ignoring suspicious submodule name: {}", b(name));
        return None;
    }
    Some((name, key))
}

fn parse_fetch_recurse(opt: &[u8], arg: Option<&[u8]>, die_on_error: bool) -> SubmoduleRecurseMode {
    match git_parse_maybe_bool(arg) {
        Some(true) => SubmoduleRecurseMode::On,
        Some(false) => SubmoduleRecurseMode::Off,
        None if arg == Some(b"on-demand") => SubmoduleRecurseMode::OnDemand,
        // Please update $__git_fetch_recurse_submodules in
        // git-completion.bash when you add new options.
        None if die_on_error => die!("bad {} argument: {}", b(opt), b(arg.unwrap_or_default())),
        None => SubmoduleRecurseMode::Error,
    }
}

pub fn parse_submodule_fetchjobs(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    match git_config_int(var, value, kvi) {
        ..0 => die!("negative values not allowed for submodule.fetchJobs"),
        0 => online_cpus(),
        fetchjobs => fetchjobs,
    }
}

pub fn parse_fetch_recurse_submodules_arg(opt: &[u8], arg: Option<&[u8]>) -> SubmoduleRecurseMode {
    parse_fetch_recurse(opt, arg, true)
}

/// An option with `option_fetch_parse_recurse_submodules()` as callback.
pub fn opt_fetch_recurse_submodules<'a>(
    long_name: &'a str,
    v: &'a Cell<SubmoduleRecurseMode>,
    help: &'a str,
) -> Opt<'a> {
    opt_callback(0, long_name, "on-demand", help, move |_, arg, unset| {
        v.set(match arg {
            _ if unset => SubmoduleRecurseMode::Off,
            Some(_) => parse_fetch_recurse_submodules_arg(long_name.as_bytes(), arg),
            None => SubmoduleRecurseMode::On,
        });
        0
    })
}

pub fn parse_update_recurse_submodules_arg(opt: &[u8], arg: Option<&[u8]>) -> SubmoduleRecurseMode {
    match git_parse_maybe_bool(arg) {
        Some(true) => SubmoduleRecurseMode::On,
        Some(false) => SubmoduleRecurseMode::Off,
        None => die!("bad {} argument: {}", b(opt), b(arg.unwrap_or_default())),
    }
}

pub fn parse_push_recurse_submodules_arg(opt: &[u8], arg: Option<&[u8]>) -> SubmoduleRecurseMode {
    match (git_parse_maybe_bool(arg), arg.unwrap_or_default()) {
        (Some(false), _) => SubmoduleRecurseMode::Off,
        (None, b"on-demand") => SubmoduleRecurseMode::OnDemand,
        (None, b"check") => SubmoduleRecurseMode::Check,
        (None, b"only") => SubmoduleRecurseMode::Only,
        // There's no simple "on" value when pushing
        //
        // Please update $__git_push_recurse_submodules in
        // git-completion.bash when you add new modes.
        (_, arg) => die!("bad {} argument: {}", b(opt), b(arg)),
    }
}

fn warn_multiple_config(treeish_name: Option<&ObjectId>, name: &[u8], option: &[u8]) {
    let commit_string = treeish_name.map_or_else(|| "WORKTREE".into(), ObjectId::to_string);
    warning!(
        "{}:.gitmodules, multiple configurations found for 'submodule.{}.{}'. Skipping second one!",
        commit_string,
        b(name),
        b(option)
    );
}

fn warn_command_line_option(var: &[u8], value: &[u8]) {
    warning!("ignoring '{}' which may be interpreted as a command-line option: {}", b(var), b(value));
}

struct ParseConfigParameter<'a> {
    cache: &'a SubmoduleCache,
    treeish_name: Option<&'a ObjectId>,
    gitmodules_oid: &'a ObjectId,
    overwrite: bool,
}

/// Parse a config item from .gitmodules.
///
/// This does not handle submodule-related configuration from the main
/// config store (.git/config, etc).  Callers are responsible for
/// checking for overrides in the main config store when appropriate.
fn parse_config(var: &[u8], value: Option<&[u8]>, me: &ParseConfigParameter<'_>) -> i32 {
    // this also ensures that we only parse submodule entries
    let Some((name, item)) = name_and_item_from_var(var) else { return 0 };
    let submodule = me.cache.lookup_or_create_by_name(me.gitmodules_oid, name);

    let is_set = match item {
        b"path" => submodule.path.is_some(),
        b"fetchrecursesubmodules" => submodule.fetch_recurse != SubmoduleRecurseMode::None,
        b"ignore" => submodule.ignore.is_some(),
        b"url" => submodule.url.is_some(),
        b"update" => submodule.update_strategy != SubmoduleUpdateStrategy::Unspecified,
        b"shallow" => submodule.recommend_shallow.is_some(),
        b"branch" => submodule.branch.is_some(),
        _ => return 0,
    };
    let needs_value = !matches!(item, b"fetchrecursesubmodules" | b"shallow");
    if needs_value && value.is_none() {
        return config_error_nonbool(var);
    }
    let string = value.unwrap_or_default();
    if matches!(item, b"path" | b"url") && looks_like_command_line_option(string) {
        warn_command_line_option(var, string);
        return 0;
    }
    if !me.overwrite && is_set {
        warn_multiple_config(me.treeish_name, &submodule.name, item);
        return 0;
    }

    let update = |f: &dyn Fn(&mut Submodule)| me.cache.update(me.gitmodules_oid, name, f);
    match item {
        b"path" => me.cache.set_path(&submodule, string),
        b"fetchrecursesubmodules" => {
            // when parsing worktree configurations we can die early
            let fetch_recurse = parse_fetch_recurse(var, value, me.gitmodules_oid.is_null());
            update(&|submodule| submodule.fetch_recurse = fetch_recurse);
        }
        b"ignore" => {
            if matches!(string, b"untracked" | b"dirty" | b"all" | b"none") {
                update(&|submodule| submodule.ignore = Some(string.to_vec()));
            } else {
                warning!("Invalid parameter '{}' for config option 'submodule.{}.ignore'", b(string), b(name));
            }
        }
        b"url" => update(&|submodule| submodule.url = Some(string.to_vec())),
        b"update" => match parse_submodule_update_strategy(string) {
            SubmoduleUpdateStrategy::Unspecified | SubmoduleUpdateStrategy::Command(_) => {
                die!("invalid value for '{}'", b(var))
            }
            strategy => update(&|submodule| submodule.update_strategy = strategy.clone()),
        },
        b"shallow" => {
            let shallow = git_config_bool(var, value);
            update(&|submodule| submodule.recommend_shallow = Some(shallow));
        }
        _ => update(&|submodule| submodule.branch = Some(string.to_vec())),
    }
    0
}

/// The name of the .gitmodules file in the tree-ish, and its blob if there is
/// one.
fn gitmodule_oid_from_commit(
    repo: &'static Repository,
    treeish_name: Option<&ObjectId>,
) -> Option<(Vec<u8>, ObjectId)> {
    let Some(treeish_name) = treeish_name.filter(|oid| !oid.is_null()) else {
        return Some((Vec::new(), repo.hash_algo().null_oid()));
    };
    let rev = xstrfmt!("{}:.gitmodules", treeish_name);
    repo_get_oid(repo, &rev).map(|oid| (rev, oid))
}

/// This does a lookup of a submodule configuration by name or by path
/// (key) with on-demand reading of the appropriate .gitmodules from
/// revisions.
fn config_from(
    repo: &'static Repository,
    treeish_name: Option<&ObjectId>,
    key: &[u8],
    lookup_type: LookupType,
) -> Option<Rc<Submodule>> {
    repo_read_gitmodules(repo, true);
    let cache = &repo.submodule_cache;
    let (rev, oid) = gitmodule_oid_from_commit(repo, treeish_name)?;
    let submodule = cache.lookup(&oid, key, lookup_type);
    if submodule.is_some() {
        return submodule;
    }
    let (_, config) = repo.objects().read_object(&oid).filter(|(type_, _)| *type_ == ObjectType::Blob)?;

    // fill the submodule config into the cache
    let parameter = ParseConfigParameter { cache, treeish_name, gitmodules_oid: &oid, overwrite: false };
    git_config_from_mem(
        &mut |var, value, _| parse_config(var, value, &parameter),
        ConfigOrigin::SubmoduleBlob,
        &rev,
        &config,
        ConfigScope::Unknown,
        ParseOptions::default(),
    );
    cache.lookup(&oid, key, lookup_type)
}

/// Note: This function is private for a reason, the '.gitmodules' file should
/// not be used as a mechanism to retrieve arbitrary configuration stored in
/// the repository.
///
/// Runs the provided config function on the '.gitmodules' file found in the
/// working directory.
fn config_from_gitmodules(f: &mut ConfigFn<'_>, repo: &'static Repository) {
    let Some(file) = repo_worktree_path(repo, GITMODULES_FILE) else { return };
    let mut config_source = GitConfigSource { scope: ConfigScope::Submodule, ..Default::default() };
    if file_exists(&file) {
        config_source.file = Some(file);
    } else {
        let blob = repo_get_oid(repo, GITMODULES_INDEX).or_else(|| repo_get_oid(repo, GITMODULES_HEAD));
        let Some(oid) = blob else { return };
        config_source.blob = Some(oid.to_string().into_bytes());
    }
    config_with_options(f, Some(&config_source), Some(repo), &ConfigOptions::default());
}

fn gitmodules_cb(repo: &'static Repository, var: &[u8], value: Option<&[u8]>) -> i32 {
    let parameter = ParseConfigParameter {
        cache: &repo.submodule_cache,
        treeish_name: None,
        gitmodules_oid: &repo.hash_algo().null_oid(),
        overwrite: true,
    };
    parse_config(var, value, &parameter)
}

pub fn repo_read_gitmodules(repo: &'static Repository, skip_if_read: bool) {
    if repo.submodule_cache.gitmodules_read.get() && skip_if_read {
        return;
    }
    repo.read_index();
    if !is_gitmodules_unmerged(&repo.index()) {
        config_from_gitmodules(&mut |var, value, _| gitmodules_cb(repo, var, value), repo);
    }
    repo.submodule_cache.gitmodules_read.set(true);
}

pub fn gitmodules_config_oid(repo: &'static Repository, commit_oid: &ObjectId) {
    if let Some((rev, oid)) = gitmodule_oid_from_commit(repo, Some(commit_oid)) {
        let mut cb = |var: &[u8], value: Option<&[u8]>, _: &KeyValueInfo| gitmodules_cb(repo, var, value);
        git_config_from_blob_oid(&mut cb, &rev, repo, &oid, ConfigScope::Unknown);
    }
    repo.submodule_cache.gitmodules_read.set(true);
}

/// Same as [`submodule_from_path`] but lookup by name.
pub fn submodule_from_name(
    r: &'static Repository,
    treeish_name: Option<&ObjectId>,
    name: &[u8],
) -> Option<Rc<Submodule>> {
    config_from(r, treeish_name, name, LookupType::Name)
}

/// Given a tree-ish in the superproject and a path, return the submodule that
/// is bound at the path in the named tree. Without a tree-ish, or for a null
/// one, the work tree is consulted.
pub fn submodule_from_path(
    r: &'static Repository,
    treeish_name: Option<&ObjectId>,
    path: &[u8],
) -> Option<Rc<Submodule>> {
    config_from(r, treeish_name, path, LookupType::Path)
}

/// `submodule_from_path(r, NULL, NULL)`: are any submodules configured?
pub fn has_configured_submodules(r: &'static Repository) -> bool {
    repo_read_gitmodules(r, true);
    !r.submodule_cache.for_name.borrow().is_empty()
}

/// Submodule entry that contains relevant information about a
/// submodule in a tree.
pub struct SubmoduleTreeEntry {
    /// The submodule's tree entry: its name in the directory, and the commit.
    pub name: Vec<u8>,
    pub oid: ObjectId,
    /// The repository corresponding to the submodule. `None` if the submodule
    /// has not been updated.
    pub repo: Option<&'static Repository>,
    /// The submodule config in the tree's .gitmodules.
    pub submodule: Option<Rc<Submodule>>,
}

/// Used internally by [`submodules_of_tree`]. Recurses into `treeish_name`
/// and appends submodule entries to `out`. The submodule cache expects
/// a root-level treeish_name and paths, so keep track of these values
/// with `root_tree` and `prefix`.
fn traverse_tree_submodules(
    r: &'static Repository,
    root_tree: &ObjectId,
    prefix: &[u8],
    treeish_name: &ObjectId,
    out: &mut Vec<SubmoduleTreeEntry>,
) {
    let tree_buf = fill_tree_descriptor(r, Some(treeish_name));
    let mut tree = TreeDesc::new(r.hash_algo(), &tree_buf);
    while let Some(entry) = tree.next_entry() {
        let tree_path = [prefix, entry.path].concat();
        if s_isgitlink(entry.mode) && is_tree_submodule_active(r, Some(root_tree), &tree_path) {
            out.push(SubmoduleTreeEntry {
                name: entry.path.to_vec(),
                oid: entry.oid,
                submodule: submodule_from_path(r, Some(root_tree), &tree_path),
                repo: Repository::submodule_init(r, &tree_path, Some(root_tree)),
            });
        } else if s_isdir(entry.mode) {
            traverse_tree_submodules(r, root_tree, &[&tree_path[..], b"/"].concat(), &entry.oid, out);
        }
    }
}

/// Given a treeish, return all submodules in the tree and its subtrees,
/// but excluding nested submodules. Callers that require nested
/// submodules are expected to recurse into the submodules themselves.
pub fn submodules_of_tree(r: &'static Repository, treeish_name: &ObjectId) -> Vec<SubmoduleTreeEntry> {
    let mut out = Vec::new();
    traverse_tree_submodules(r, treeish_name, b"", treeish_name, &mut out);
    out
}

pub fn print_config_from_gitmodules(repo: &'static Repository, key: &[u8]) -> i32 {
    let Ok((wanted_key, _)) = git_config_parse_key(key) else { return CONFIG_INVALID_KEY };
    let mut print = |var: &[u8], value: Option<&[u8]>, _: &KeyValueInfo| {
        if wanted_key == var {
            printf!("{}\n", b(value.unwrap_or(b"(null)")));
        }
        0
    };
    config_from_gitmodules(&mut print, repo);
    0
}

pub fn config_set_in_gitmodules_file_gently(repo: &'static Repository, key: &[u8], value: Option<&[u8]>) -> i32 {
    let ret = repo_config_set_in_file_gently(repo, Some(GITMODULES_FILE), key, None, value);
    if ret < 0 {
        // Maybe the user already did that, don't error out here
        warning!("Could not update .gitmodules entry {}", b(key));
    }
    ret
}

// Note: these helper functions exist solely to maintain backward
// compatibility with 'fetch' and 'update_clone' storing configuration in
// '.gitmodules'.
//
// New helpers to retrieve arbitrary configuration from the '.gitmodules' file
// should NOT be added.

pub fn fetch_config_from_gitmodules(
    repo: &'static Repository,
    max_children: Option<&Cell<i32>>,
    recurse_submodules: Option<&Cell<SubmoduleRecurseMode>>,
) {
    let mut gitmodules_fetch_config = |var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo| {
        if let (b"submodule.fetchjobs", Some(max_children)) = (var, max_children) {
            max_children.set(parse_submodule_fetchjobs(var, value, kvi));
        } else if let (b"fetch.recursesubmodules", Some(recurse_submodules)) = (var, recurse_submodules) {
            recurse_submodules.set(parse_fetch_recurse_submodules_arg(var, value));
        }
        0
    };
    config_from_gitmodules(&mut gitmodules_fetch_config, repo);
}

pub fn update_clone_config_from_gitmodules(repo: &'static Repository, max_jobs: &Cell<i32>) {
    fetch_config_from_gitmodules(repo, Some(max_jobs), None);
}

/// `repo_config_get_string()` for a key that need not be UTF-8.
pub(crate) fn config_string(repo: &'static Repository, key: &[u8]) -> Option<Vec<u8>> {
    let value = repo.config().get_last(key)?.value.clone();
    Some(value.unwrap_or_else(|| {
        config_error_nonbool(key);
        git_die_config(repo, key, None)
    }))
}

/// The value of `submodule.<name>.<item>` in the main configuration.
pub(crate) fn submodule_config_string(repo: &'static Repository, name: &[u8], item: &str) -> Option<Vec<u8>> {
    config_string(repo, &xstrfmt!("submodule.{}.{}", b(name), item))
}
