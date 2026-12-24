//! Linked worktrees. Ported from worktree.c.

use crate::abspath::{
    absolute_path, is_absolute_path, is_directory, realpath, realpath_forgiving_gently, realpath_gently,
};
use crate::config::{ConfigSet, repo_config_set_gently, repo_config_set_in_file_gently};
use crate::environment::fspatheq;
use crate::gettext::Translated;
use crate::hash::{HashAlgo, ObjectId};
use crate::path::{file_exists, relative_path, repo_common_path, worktree_git_path};
use crate::refs::{
    REF_ISSYMREF, RefWorktreeType, Reference, get_main_ref_store, get_worktree_ref_store, parse_worktree_ref,
};
use crate::repository::Repository;
use crate::setup::{GitfileError, RepositoryFormat, is_git_directory, read_gitfile_gently, read_gitfile_raw};
use crate::strbuf::{read_file, rtrim, trim, until_nul};
use crate::usage::{b, errno, strerror};
use crate::wrapper::{close, open, read_in_full_or_error, stat, write_file_buf};
use crate::wt_status::{WtStatusState, wt_status_check_bisect, wt_status_check_rebase};
use std::cell::OnceCell;

pub struct Worktree {
    /// The repository this worktree belongs to.
    pub repo: &'static Repository,
    pub path: Vec<u8>,
    /// `None` for the main worktree.
    pub id: Option<Vec<u8>>,
    /// `None` if HEAD is broken or detached.
    pub head_ref: Option<Vec<u8>>,
    pub head_oid: ObjectId,
    pub is_detached: bool,
    pub is_bare: bool,
    /// Whether `path` is the worktree of `repo`.
    pub is_current: bool,
    lock_reason: OnceCell<Option<Vec<u8>>>,
    prune_reason: OnceCell<Option<Vec<u8>>>,
}

pub const WT_VALIDATE_WORKTREE_MISSING_OK: u32 = 1 << 0;

/// Receives whether the problem could not be repaired, the path and a message.
pub type WorktreeRepairFn<'a> = dyn FnMut(bool, &[u8], Translated) + 'a;

fn strip_dot_git(path: &mut Vec<u8>) {
    if path.ends_with(b"/.git") {
        path.truncate(path.len() - 5);
    }
}

/// The part after the last directory separator.
fn basename(path: &[u8]) -> Option<&[u8]> {
    path.iter().rposition(|&c| c == b'/').map(|i| &path[i + 1..])
}

fn common_worktree_path(repo: &Repository, id: &[u8], rel: &[u8]) -> Vec<u8> {
    repo_common_path(repo, [b"worktrees/", id, rel].concat())
}

impl Worktree {
    fn new(repo: &'static Repository, path: Vec<u8>, id: Option<Vec<u8>>) -> Worktree {
        Worktree {
            repo,
            path,
            id,
            head_ref: None,
            // Not known yet while `git init` moves the repository.
            head_oid: repo.hash_algo_opt().unwrap_or(HashAlgo::Sha1).null_oid(),
            is_detached: false,
            is_bare: false,
            is_current: false,
            lock_reason: OnceCell::new(),
            prune_reason: OnceCell::new(),
        }
    }

    fn add_head_info(&mut self) {
        let Ok(r) = get_worktree_ref_store(self).resolve_ref_unsafe(b"HEAD", 0) else { return };
        self.head_oid = r.oid;
        if r.flags & REF_ISSYMREF != 0 {
            self.head_ref = Some(r.name);
        } else {
            self.is_detached = true;
        }
    }

    fn compute_is_current(&self) -> bool {
        fspatheq(&absolute_path(self.repo.git_dir()), &absolute_path(&self.git_dir()))
    }

    /// `get_worktree_git_dir()`
    pub fn git_dir(&self) -> Vec<u8> {
        match &self.id {
            None => self.repo.common_dir().to_vec(),
            Some(id) => common_worktree_path(self.repo, id, b""),
        }
    }

    /// `is_main_worktree()`
    pub fn is_main(&self) -> bool {
        self.id.is_none()
    }

    /// `worktree_lock_reason()`: why the worktree is locked; empty if no reason
    /// was given and `None` if it is not locked.
    pub fn lock_reason(&self) -> Option<&[u8]> {
        let id = self.id.as_deref()?;
        let read = || {
            let path = worktree_git_path(self.repo, Some(id), "locked");
            if !file_exists(&path) {
                return None;
            }
            let mut reason = Vec::new();
            if read_file(&mut reason, &path) < 0 {
                die_errno!("failed to read '{}'", b(&path));
            }
            trim(&mut reason);
            Some(until_nul(&reason).to_vec())
        };
        self.lock_reason.get_or_init(read).as_deref()
    }

    /// `worktree_prune_reason()`: why the worktree should be pruned, if so.
    pub fn prune_reason(&self, expire: u64) -> Option<&[u8]> {
        let id = self.id.as_deref()?;
        let read = || should_prune_worktree(self.repo, id, expire).err();
        self.prune_reason.get_or_init(read).as_deref()
    }

    /// `validate_worktree()`: checks that the worktree and the repository point
    /// at each other.
    pub fn validate(&self, flags: u32) -> Result<(), Vec<u8>> {
        let wt_path = [self.path.as_slice(), b"/.git"].concat();
        let Some(id) = &self.id else {
            // If a .git file pointed to the repository it would be impossible
            // to know where the worktree is from another one.
            if is_directory(&wt_path) {
                return Ok(());
            }
            return Err(xstrfmt!(_("'{}' at main working tree is not the repository directory"), b(&wt_path)));
        };
        // Make sure "gitdir" file points to a real .git file and that file
        // points back here.
        if !is_absolute_path(&self.path) {
            return Err(xstrfmt!(
                _("'{}' file does not contain absolute path to the working tree location"),
                b(&common_worktree_path(self.repo, id, b"/gitdir"))
            ));
        }
        if flags & WT_VALIDATE_WORKTREE_MISSING_OK != 0 && !file_exists(&self.path) {
            return Ok(());
        }
        if !file_exists(&wt_path) {
            return Err(xstrfmt!(_("'{}' does not exist"), b(&wt_path)));
        }
        let path = read_gitfile_gently(&wt_path)
            .map_err(|err| xstrfmt!(_("'{}' is not a .git file, error code {}"), b(&wt_path), err as i32 + 1))?;
        let admin_dir = self.git_dir();
        if !fspatheq(&path, &realpath(&admin_dir)) {
            return Err(xstrfmt!(_("'{}' does not point back to '{}'"), b(&self.path), b(&admin_dir)));
        }
        Ok(())
    }

    /// `update_worktree_location()`
    pub fn update_location(&mut self, path: &[u8], use_relative_paths: bool) {
        let Some(id) = &self.id else { BUG!("can't relocate main worktree") };
        let gitdir = realpath(&common_worktree_path(self.repo, id, b"/gitdir"));
        let path = realpath(path);
        if !fspatheq(&self.path, &path) {
            let dotgit = [path.as_slice(), b"/.git"].concat();
            write_worktree_linking_files(self.repo, &dotgit, &gitdir, use_relative_paths);
            self.path = path;
        }
    }

    /// `is_worktree_being_rebased()`: whether the branch `target` is rebased
    /// here.
    pub fn is_being_rebased(&self, target: &[u8]) -> bool {
        let mut state = WtStatusState::default();
        wt_status_check_rebase(self, &mut state)
            && (state.rebase_in_progress || state.rebase_interactive_in_progress)
            && state.branch.is_some()
            && state.branch.as_deref() == target.strip_prefix(b"refs/heads/")
    }

    /// `is_worktree_being_bisected()`
    pub fn is_being_bisected(&self, target: &[u8]) -> bool {
        let mut state = WtStatusState::default();
        wt_status_check_bisect(self, &mut state)
            && state.bisecting_from.is_some()
            && state.bisecting_from.as_deref() == target.strip_prefix(b"refs/heads/")
    }

    /// `is_shared_symref()`: whether `symref` of this worktree points at
    /// `target`. Detects this even if HEAD is temporarily detached in the middle
    /// of a rebase or a bisection.
    pub fn is_shared_symref(&self, symref: &[u8], target: &[u8]) -> bool {
        if self.is_bare {
            return false;
        }
        if self.is_detached && symref == b"HEAD" && (self.is_being_rebased(target) || self.is_being_bisected(target)) {
            return true;
        }
        get_worktree_ref_store(self)
            .resolve_ref_unsafe(symref, 0)
            .is_ok_and(|r| r.flags & REF_ISSYMREF != 0 && r.name == target)
    }

    /// `repair_worktree_after_gitdir_move()`
    pub fn repair_after_gitdir_move(&self, old_path: &[u8]) {
        let Some(id) = &self.id else { return };
        let gitdir = realpath(&common_worktree_path(self.repo, id, b"/gitdir"));
        let mut dotgit = Vec::new();
        if read_file(&mut dotgit, &gitdir) < 0 {
            return;
        }
        rtrim(&mut dotgit);
        dotgit.truncate(until_nul(&dotgit).len());
        let is_relative_path = !is_absolute_path(&dotgit);
        if is_relative_path {
            let path = xstrfmt!("{}/worktrees/{}/{}", b(old_path), b(id), b(&dotgit));
            dotgit = realpath_forgiving_gently(&path).unwrap_or_default();
        }
        if file_exists(&dotgit) {
            write_worktree_linking_files(self.repo, &dotgit, &gitdir, is_relative_path);
        }
    }

    /// Repairs `/path/to/worktree/.git` if it is missing, corrupt, or not
    /// pointing at `<repo>/worktrees/<id>`.
    fn repair_gitfile(&self, id: &[u8], f: &mut WorktreeRepairFn<'_>, use_relative_paths: bool) {
        // A missing worktree can't be repaired.
        if !file_exists(&self.path) {
            return;
        }
        if !is_directory(&self.path) {
            f(true, &self.path, tr!("not a directory"));
            return;
        }
        let repo = realpath(&common_worktree_path(self.repo, id, b""));
        let dotgit = [self.path.as_slice(), b"/.git"].concat();
        let gitdir = [repo.as_slice(), b"/gitdir"].concat();
        let repair = match read_gitfile_raw(&dotgit) {
            Err(GitfileError::NotAFile | GitfileError::IsADir) => {
                f(true, &self.path, tr!(".git is not a file"));
                None
            }
            Err(_) => Some(tr!(".git file broken")),
            Ok(contents) => {
                let absolute = is_absolute_path(&contents);
                let backlink = if absolute {
                    contents
                } else {
                    let path = xstrfmt!("{}/{}", b(&self.path), b(&contents));
                    realpath_forgiving_gently(&path).unwrap_or_default()
                };
                if !is_git_directory(&backlink) {
                    Some(tr!(".git file broken"))
                } else if !fspatheq(&backlink, &repo) {
                    Some(tr!(".git file incorrect"))
                } else if use_relative_paths == absolute {
                    Some(tr!(".git file absolute/relative path mismatch"))
                } else {
                    None
                }
            }
        };
        if let Some(repair) = repair {
            f(false, &self.path, repair);
            write_worktree_linking_files(self.repo, &dotgit, &gitdir, use_relative_paths);
        }
    }
}

/// `get_current_worktree()`
pub fn get_current_worktree(repo: &'static Repository) -> Worktree {
    let gitdir = absolute_path(repo.git_dir());
    let id =
        (!fspatheq(&gitdir, &absolute_path(repo.common_dir()))).then(|| basename(&gitdir).unwrap_or_default().to_vec());
    let mut wt = Worktree::new(repo, absolute_path(repo.work_tree().unwrap_or(repo.git_dir())), id);
    wt.is_bare = repo.work_tree().is_none();
    wt.is_current = true;
    wt.add_head_info();
    wt
}

/// In a secondary worktree with extensions.worktreeConfig, a core.bare=true
/// setting in `$commondir/config.worktree` gets overlooked. Check it manually.
fn is_main_worktree_bare(repo: &Repository) -> bool {
    let mut cs = ConfigSet::new();
    cs.add_file(&[repo.common_dir(), b"/config.worktree"].concat());
    cs.get_bool("core.bare").unwrap_or(false)
}

fn get_main_worktree(repo: &'static Repository, skip_reading_head: bool) -> Worktree {
    let mut path = realpath(repo.common_dir());
    strip_dot_git(&mut path);
    let mut wt = Worktree::new(repo, path, None);
    wt.is_current = wt.compute_is_current();
    // If we are in the main worktree, all of its configuration was already
    // consulted.
    wt.is_bare = repo.bare_cfg.get() == Some(true) || repo.is_bare() || (!wt.is_current && is_main_worktree_bare(repo));
    if !skip_reading_head {
        wt.add_head_info();
    }
    wt
}

/// `None` if there is no such worktree.
pub fn get_linked_worktree(repo: &'static Repository, id: &[u8], skip_reading_head: bool) -> Option<Worktree> {
    let dir = common_worktree_path(repo, id, b"/");
    let mut path = Vec::new();
    if read_file(&mut path, &[dir.as_slice(), b"gitdir"].concat()) <= 0 {
        // Invalid gitdir file.
        return None;
    }
    rtrim(&mut path);
    strip_dot_git(&mut path);
    path.truncate(until_nul(&path).len());
    if !is_absolute_path(&path) {
        path = realpath_forgiving_gently(&[dir, path].concat()).unwrap_or_default();
    }
    let mut wt = Worktree::new(repo, path, Some(id.to_vec()));
    wt.is_current = wt.compute_is_current();
    if !skip_reading_head {
        wt.add_head_info();
    }
    Some(wt)
}

fn get_worktrees_internal(repo: &'static Repository, skip_reading_head: bool) -> Vec<Worktree> {
    let mut list = vec![get_main_worktree(repo, skip_reading_head)];
    if let Some(dir) = crate::dir::read_dir(&[repo.common_dir(), b"/worktrees"].concat()) {
        list.extend(dir.filter_map(|d| get_linked_worktree(repo, &d.name, skip_reading_head)));
    }
    list
}

/// All worktrees; the first one is the main worktree.
pub fn get_worktrees(repo: &'static Repository) -> Vec<Worktree> {
    get_worktrees_internal(repo, false)
}

/// Avoids touching the reference stores, which may be corrupt.
pub fn get_worktrees_without_reading_head(repo: &'static Repository) -> Vec<Worktree> {
    get_worktrees_internal(repo, true)
}

fn find_worktree_by_suffix<'a>(list: &'a [Worktree], suffix: &[u8]) -> Option<&'a Worktree> {
    if suffix.is_empty() {
        return None;
    }
    let mut found = list.iter().filter(|wt| {
        // The suffix must start at a directory boundary.
        wt.path
            .len()
            .checked_sub(suffix.len())
            .is_some_and(|start| (start == 0 || wt.path[start - 1] == b'/') && fspatheq(suffix, &wt.path[start..]))
    });
    found.next().filter(|_| found.next().is_none())
}

/// Finds a worktree by a unique suffix of its path, or else by its path.
pub fn find_worktree<'a>(list: &'a [Worktree], prefix: Option<&[u8]>, arg: &[u8]) -> Option<&'a Worktree> {
    find_worktree_by_suffix(list, arg)
        .or_else(|| find_worktree_by_path(list, &crate::abspath::prefix_filename(prefix, arg)))
}

pub fn find_worktree_by_path<'a>(list: &'a [Worktree], path: &[u8]) -> Option<&'a Worktree> {
    let path = realpath_gently(path)?;
    list.iter().find(|wt| realpath_gently(&wt.path).is_some_and(|p| fspatheq(&path, &p)))
}

/// The worktree whose `symref` points at `target`.
pub fn find_shared_symref<'a>(worktrees: &'a [Worktree], symref: &[u8], target: &[u8]) -> Option<&'a Worktree> {
    worktrees.iter().find(|wt| wt.is_shared_symref(symref, target))
}

/// Whether the submodule has, or may have, linked worktrees.
pub fn submodule_uses_worktrees(repo: &'static Repository, path: &[u8]) -> bool {
    let Some(gitdir) = crate::submodule::submodule_to_gitdir(repo, path) else { return false };
    // The environment is that of the superproject.
    let dir = crate::setup::get_common_dir_noenv(&gitdir).0;
    let mut format = RepositoryFormat::default();
    format.read(&[dir.as_slice(), b"/config"].concat());
    if format.verify().is_err() {
        return true;
    }
    crate::dir::read_dir(&[dir.as_slice(), b"/worktrees"].concat()).is_some_and(|mut d| d.next().is_some())
}

/// `strbuf_worktree_ref()`: the name of a reference of another worktree as seen
/// from the current one.
pub fn worktree_ref(wt: Option<&Worktree>, refname: &[u8]) -> Vec<u8> {
    match wt {
        Some(wt) if !wt.is_current && parse_worktree_ref(refname).0 == RefWorktreeType::Current => match &wt.id {
            None => [b"main-worktree/", refname].concat(),
            Some(id) => [b"worktrees/", id.as_slice(), b"/", refname].concat(),
        },
        _ => refname.to_vec(),
    }
}

/// Calls `f` for the HEAD of each other worktree.
pub fn other_head_refs(repo: &'static Repository, f: &mut dyn FnMut(&Reference<'_>) -> i32) -> i32 {
    for wt in get_worktrees(repo).iter().filter(|wt| !wt.is_current) {
        let ret = get_main_ref_store(repo).call_for_ref(&worktree_ref(Some(wt), b"HEAD"), f);
        if ret != 0 {
            return ret;
        }
    }
    0
}

/// Repairs the `.git` files of all linked worktrees.
pub fn repair_worktrees(repo: &'static Repository, f: &mut WorktreeRepairFn<'_>, use_relative_paths: bool) {
    for wt in get_worktrees_internal(repo, true) {
        if let Some(id) = &wt.id {
            wt.repair_gitfile(id, f, use_relative_paths);
        }
    }
}

pub fn repair_worktrees_after_gitdir_move(repo: &'static Repository, old_path: &[u8]) {
    for wt in get_worktrees_internal(repo, true) {
        wt.repair_after_gitdir_move(old_path);
    }
}

fn is_main_worktree_path(repo: &Repository, path: &[u8]) -> bool {
    let mut target = realpath(path);
    strip_dot_git(&mut target);
    let mut maindir = realpath(repo.common_dir());
    strip_dot_git(&mut maindir);
    fspatheq(&maindir, &target)
}

/// If both the main and the linked worktree have been moved, then the file
/// `/path/to/worktree/.git` won't point into the repository. Infers the
/// directory by extracting the id from it and checking if
/// `<repo>/worktrees/<id>` exists.
fn infer_backlink(repo: &Repository, gitfile: &[u8]) -> Option<Vec<u8>> {
    let mut actual = Vec::new();
    if read_file(&mut actual, gitfile) < 0 || !actual.starts_with(b"gitdir:") {
        return None;
    }
    trim(&mut actual);
    let id = basename(until_nul(&actual)).filter(|id| !id.is_empty())?;
    Some(common_worktree_path(repo, id, b"")).filter(|p| is_directory(p))
}

/// Repairs `<repo>/worktrees/<id>/gitdir` if it is missing, corrupt, or not
/// pointing at the path of the worktree.
pub fn repair_worktree_at_path(
    repo: &'static Repository,
    path: &[u8],
    f: &mut WorktreeRepairFn<'_>,
    use_relative_paths: bool,
) {
    if is_main_worktree_path(repo, path) {
        return;
    }
    let Some(dotgit) = realpath_gently(&[path, b"/.git"].concat()) else {
        f(true, path, tr!("not a valid path"));
        return;
    };
    let mut inferred_backlink = infer_backlink(repo, &dotgit).and_then(|p| realpath_forgiving_gently(&p));
    let mut backlink = match read_gitfile_gently(&dotgit) {
        Ok(contents) => contents,
        Err(GitfileError::NotAFile | GitfileError::IsADir) => {
            f(true, &dotgit, tr!("unable to locate repository; .git is not a file"));
            return;
        }
        // The .git file does not point at a repository but we found a
        // .git/worktrees/<id> in this repository with the same <id>, so make
        // the worktree point at that.
        Err(GitfileError::NotARepo) => match inferred_backlink.take() {
            Some(inferred) => inferred,
            None => {
                f(true, &dotgit, tr!("unable to locate repository; .git file does not reference a repository"));
                return;
            }
        },
        Err(_) => {
            f(true, &dotgit, tr!("unable to locate repository; .git file broken"));
            return;
        }
    };
    // If the .git file points at a valid repository, but we also found a
    // suitable <id> in this one, then the main and linked worktrees were
    // probably copied as a unit rather than moved. The .git file of the copy
    // still points at the original repository. Point it at the copy.
    if let Some(inferred) = inferred_backlink
        && !fspatheq(&backlink, &inferred)
    {
        backlink = inferred;
    }
    let gitdir = [backlink.as_slice(), b"/gitdir"].concat();
    let mut olddotgit = Vec::new();
    let repair = if read_file(&mut olddotgit, &gitdir) < 0 {
        Some(tr!("gitdir unreadable"))
    } else if use_relative_paths == is_absolute_path(&olddotgit) {
        Some(tr!("gitdir absolute/relative path mismatch"))
    } else {
        rtrim(&mut olddotgit);
        olddotgit.truncate(until_nul(&olddotgit).len());
        if !is_absolute_path(&olddotgit) {
            let path = [backlink.as_slice(), b"/", &olddotgit].concat();
            olddotgit = realpath_forgiving_gently(&path).unwrap_or_default();
        }
        (!fspatheq(&olddotgit, &dotgit)).then(|| tr!("gitdir incorrect"))
    };
    if let Some(repair) = repair {
        f(false, &gitdir, repair);
        write_worktree_linking_files(repo, &dotgit, &gitdir, use_relative_paths);
    }
}

/// Decides whether the administrative files of a worktree are no longer needed.
/// The error is the reason to prune them. Otherwise returns the path of the
/// `.git` file, or `None` if the worktree is locked.
pub fn should_prune_worktree(repo: &Repository, id: &[u8], expire: u64) -> Result<Option<Vec<u8>>, Vec<u8>> {
    let repo_path = realpath(&common_worktree_path(repo, id, b""));
    let file = |name: &str| xstrfmt!("{}/{}", b(&repo_path), name);
    if !is_directory(&repo_path) {
        return Err(tr!("not a valid directory").0);
    }
    if file_exists(&file("locked")) {
        return Ok(None);
    }
    let gitdir = file("gitdir");
    let Some(st) = stat(&gitdir) else {
        return Err(tr!("gitdir file does not exist").0);
    };
    let unreadable = || xstrfmt!(_("unable to read gitdir file ({})"), strerror(errno()));
    let fd = open(&gitdir, libc::O_RDONLY, 0);
    if fd < 0 {
        return Err(unreadable());
    }
    let mut path = vec![0; st.st_size as usize];
    let ok = read_in_full_or_error(fd, &mut path);
    close(fd);
    if !ok {
        return Err(unreadable());
    }
    while matches!(path.last(), Some(b'\n' | b'\r')) {
        path.pop();
    }
    if path.is_empty() {
        return Err(tr!("invalid gitdir file").0);
    }
    path.truncate(until_nul(&path).len());
    let dotgit = if is_absolute_path(&path) {
        path
    } else {
        realpath_forgiving_gently(&[repo_path.as_slice(), b"/", &path].concat()).unwrap_or_default()
    };
    if !file_exists(&dotgit) && stat(&file("index")).is_none_or(|st| u64::try_from(st.st_mtime).unwrap_or(0) <= expire)
    {
        return Err(tr!("gitdir file points to non-existent location").0);
    }
    Ok(Some(dotgit))
}

fn move_config_setting(repo: &'static Repository, key: &str, value: Option<&[u8]>, from: &[u8], to: &[u8]) -> i32 {
    if repo_config_set_in_file_gently(repo, Some(to), key.as_bytes(), None, value) != 0 {
        return error!("unable to set {} in '{}'", key, b(to));
    }
    if repo_config_set_in_file_gently(repo, Some(from), key.as_bytes(), None, None) != 0 {
        return error!("unable to unset {} in '{}'", key, b(from));
    }
    0
}

/// Enables per-worktree configuration for the first time.
pub fn init_worktree_config(r: &'static Repository) -> i32 {
    // If the extension is already enabled, we can skip the upgrade.
    if r.repository_format_worktree_config.get() {
        return 0;
    }
    if repo_config_set_gently(r, b"extensions.worktreeConfig", Some(b"true")) != 0 {
        return error!("failed to set extensions.worktreeConfig setting");
    }
    let common_config_file = [r.common_dir(), b"/config"].concat();
    let main_worktree_file = [r.common_dir(), b"/config.worktree"].concat();
    let mut cs = ConfigSet::new();
    cs.add_file(&common_config_file);
    // If core.bare is true, move it to the configuration of the main worktree
    // or it will break all others. If it is false, leave it in place because it
    // could be negating a global core.bare=true.
    if cs.get_bool("core.bare") == Some(true) {
        let res = move_config_setting(r, "core.bare", Some(b"true"), &common_config_file, &main_worktree_file);
        if res != 0 {
            return res;
        }
    }
    // If core.worktree is set, the main worktree is not the parent of the
    // common directory. Relocate that value, too.
    if let Some(value) = cs.get_value("core.worktree") {
        let res = move_config_setting(r, "core.worktree", value.as_deref(), &common_config_file, &main_worktree_file);
        if res != 0 {
            return res;
        }
    }
    // Use the per-worktree configuration for the remaining lifetime of the
    // process.
    r.repository_format_worktree_config.set(true);
    0
}

/// Writes the files that link a worktree and the repository to each other:
/// `dotgit` in the worktree and `gitdir` in `<repo>/worktrees/<id>`.
pub fn write_worktree_linking_files(repo: &'static Repository, dotgit: &[u8], gitdir: &[u8], use_relative_paths: bool) {
    let path = realpath(dotgit.strip_suffix(b"/.git").unwrap_or(dotgit));
    let repo_path = realpath(gitdir.strip_suffix(b"/gitdir").unwrap_or(gitdir));
    if use_relative_paths && !repo.repository_format_relative_worktrees.get() {
        if crate::setup::upgrade_repository_format(repo, 1) < 0 {
            die!("unable to upgrade repository format to support relative worktrees");
        }
        if repo_config_set_gently(repo, b"extensions.relativeWorktrees", Some(b"true")) != 0 {
            die!("unable to set extensions.relativeWorktrees setting");
        }
        repo.repository_format_relative_worktrees.set(true);
    }
    let link = |target: &[u8], from: &[u8]| {
        if use_relative_paths { relative_path(target, Some(from)).into_owned() } else { target.to_vec() }
    };
    write_file_buf(gitdir, &xstrfmt!("{}/.git\n", b(&link(&path, &repo_path))));
    write_file_buf(dotgit, &xstrfmt!("gitdir: {}\n", b(&link(&repo_path, &path))));
}
