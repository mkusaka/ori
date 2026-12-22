//! Temporary object directories, advertised to sub-processes with
//! `GIT_OBJECT_DIRECTORY` and `GIT_ALTERNATE_OBJECT_DIRECTORIES`, whose objects
//! are then either migrated into the main object directory or removed. Ported
//! from tmp-objdir.c.

use crate::abspath::{absolute_path, is_absolute_path};
use crate::chdir_notify;
use crate::dir::read_dir;
use crate::loose::loose_object_idx_merge;
use crate::object_file::{FOF_SKIP_COLLISION_CHECK, finalize_object_file};
use crate::odb::source::OdbSource;
use crate::odb::source_files::OdbFilesDir;
use crate::path::adjust_shared_perm;
use crate::quote::quote_c_style;
use crate::repository::Repository;
use crate::strbuf;
use crate::usage::{b, errno, set_errno};
use crate::wrapper::{getenv, git_mkdtemp, lstat, mkdir, rmdir, s_isdir, stat, unlink};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};

/// Changes with the current directory if it is relative.
type SharedPath = Arc<Mutex<Vec<u8>>>;

/// Dropping it without [`TmpObjdir::destroy`] or [`TmpObjdir::migrate`] leaves
/// the cleanup to the end of the process.
pub struct TmpObjdir {
    repo: &'static Repository,
    path: SharedPath,
    chdir_id: Option<usize>,
    env: Vec<Vec<u8>>,
    /// The temporary and the original primary directory.
    dirs: Option<(&'static OdbFilesDir, &'static OdbFilesDir)>,
    will_destroy: bool,
}

/// Allow only one tmp_objdir at a time in a running process, which simplifies
/// our atexit cleanup routines. It's doubtful callers will ever need
/// more than one, and we can expand later if so. You can have many such
/// tmp_objdirs simultaneously in many processes, of course.
static THE_TMP_OBJDIR: Mutex<Option<SharedPath>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn remove_tmp_objdir() {
    let path = lock(&THE_TMP_OBJDIR).take();
    if let Some(path) = path {
        let path = lock(&path).clone();
        remove_dir_recursively(&path, false);
    }
}

/// `remove_dir_recursively()` of dir.c, without the flags that are not used
/// here and without its protection of the original current directory.
fn remove_dir_recursively(path: &[u8], keep_toplevel: bool) -> i32 {
    let gone = || errno() == libc::ENOENT;
    let Some(entries) = read_dir(path) else {
        return match errno() {
            libc::ENOENT if !keep_toplevel => 0,
            // An empty dir could be removable even if it is unreadable
            libc::EACCES if !keep_toplevel => rmdir(path),
            _ => -1,
        };
    };
    for entry in entries {
        let mut child = path.to_vec();
        strbuf::complete(&mut child, b'/');
        child.extend_from_slice(&entry.name);
        let removed = match lstat(&child) {
            None => gone(),
            Some(st) if s_isdir(st.st_mode) => remove_dir_recursively(&child, false) == 0,
            Some(_) => unlink(&child) == 0 || gone(),
        };
        if !removed {
            return -1;
        }
    }
    if keep_toplevel || rmdir(path) == 0 || gone() { 0 } else { -1 }
}

/// Puts the new value at the end of a list, separated by ':' (which is what
/// separates values in `GIT_ALTERNATE_OBJECT_DIRECTORIES`).
fn env_append(env: &mut Vec<Vec<u8>>, key: &str, val: &[u8]) {
    // Avoid quoting if it's not necessary, for maximum compatibility
    // with older parsers which don't understand the quoting.
    let mut val = val.to_vec();
    if val.first() == Some(&b'"') || val.contains(&b':') {
        let mut quoted = b"\"".to_vec();
        quote_c_style(&val, &mut quoted, crate::quote::CQUOTE_NODQ);
        quoted.push(b'"');
        val = quoted;
    }
    env.push(match getenv(key) {
        None => xstrfmt!("{}={}", key, b(&val)),
        Some(old) => xstrfmt!("{}={}:{}", key, b(&old), b(&val)),
    });
}

/// `tmp_objdir_create()`: installs a new directory as the primary write target;
/// fails with errno set.
pub fn create(r: &'static Repository, prefix: &str, will_destroy: bool) -> Option<TmpObjdir> {
    static INSTALLED_HANDLERS: AtomicBool = AtomicBool::new(false);
    if lock(&THE_TMP_OBJDIR).is_some() {
        BUG!("only one tmp_objdir can be used at a time");
    }
    // Use a string starting with tmp_ so that the builtin/prune.c code
    // can recognize any stale objdirs left behind by a crash and delete
    // them.
    let object_dir = r.objects().source_path();
    let mut path = xstrfmt!("{}/tmp_objdir-{}-XXXXXX", b(object_dir), prefix);
    if !git_mkdtemp(&mut path) {
        return None;
    }
    let shared: SharedPath = Arc::new(Mutex::new(path.clone()));
    let chdir_id = (!is_absolute_path(&path)).then(|| {
        let shared = shared.clone();
        chdir_notify::register(move |old_cwd, new_cwd| {
            let mut path = lock(&shared);
            *path = chdir_notify::reparent_relative_path(old_cwd, new_cwd, &path);
        })
    });
    let mut t = TmpObjdir { repo: r, path: shared.clone(), chdir_id, env: Vec::new(), dirs: None, will_destroy };
    *lock(&THE_TMP_OBJDIR) = Some(shared);
    if !INSTALLED_HANDLERS.swap(true, SeqCst) {
        crate::stdio::atexit(remove_tmp_objdir);
    }

    if mkdir(&xstrfmt!("{}/pack", b(&path)), 0o777) != 0 {
        let saved_errno = errno();
        t.destroy();
        set_errno(saved_errno);
        return None;
    }

    env_append(&mut t.env, "GIT_ALTERNATE_OBJECT_DIRECTORIES", &absolute_path(object_dir));
    let abspath = absolute_path(&path);
    t.env.push(xstrfmt!("GIT_OBJECT_DIRECTORY={}", b(&abspath)));
    t.env.push(xstrfmt!("GIT_QUARANTINE_PATH={}", b(&abspath)));

    // Make a new primary source and link the old primary source in as an
    // alternate. Disable ref updates while a temporary source is active,
    // since the objects in the database may roll back.
    let files = r.objects().source().files();
    let temp_dir = OdbFilesDir::new(r.objects(), &path, false);
    temp_dir.loose.will_destroy.set(will_destroy);
    t.dirs = Some((temp_dir, files.primary()));
    files.push_primary(temp_dir);
    r.disable_ref_updates.set(true);
    Some(t)
}

/// Make sure we copy packfiles and their associated metafiles in the correct
/// order.
fn pack_copy_priority(name: &[u8]) -> i32 {
    if !name.starts_with(b"pack") {
        return 0;
    }
    let suffixes: [&[u8]; 4] = [b".keep", b".pack", b".rev", b".idx"];
    suffixes.iter().position(|s| name.ends_with(s)).map_or(5, |i| i as i32 + 1)
}

fn migrate_one(r: &'static Repository, src: &[u8], dst: &[u8], flags: u32) -> i32 {
    let Some(st) = stat(src) else { return -1 };
    if s_isdir(st.st_mode) {
        if mkdir(dst, 0o777) == 0 {
            if adjust_shared_perm(r, dst) != 0 {
                return -1;
            }
        } else if errno() != libc::EEXIST {
            return -1;
        }
        return migrate_paths(r, src, dst, flags);
    }
    finalize_object_file(r, src, dst, flags)
}

fn migrate_paths(r: &'static Repository, src: &[u8], dst: &[u8], flags: u32) -> i32 {
    let Some(dir) = read_dir(src) else { return -1 };
    let mut names: Vec<Vec<u8>> = dir.map(|e| e.name).filter(|name| name[0] != b'.').collect();
    names.sort_by_key(|name| pack_copy_priority(name));
    let mut ret = 0;
    for name in names {
        let (src, dst) = (xstrfmt!("{}/{}", b(src), b(&name)), xstrfmt!("{}/{}", b(dst), b(&name)));
        ret |= if name == b"loose-object-idx" {
            loose_object_idx_merge(r, &src, &dst)
        } else {
            let is_loose_object_shard = name.len() == 2 && name.iter().all(u8::is_ascii_hexdigit);
            migrate_one(r, &src, &dst, if is_loose_object_shard { flags | FOF_SKIP_COLLISION_CHECK } else { flags })
        };
    }
    ret
}

impl TmpObjdir {
    /// `tmp_objdir_restore_source()`: restores the primary source that was
    /// replaced by [`create`].
    fn restore_source(&mut self) {
        let Some((temp_dir, orig_dir)) = self.dirs.take() else { return };
        let files = self.repo.objects().source().files();
        let dirs = files.dirs();
        if !std::ptr::eq(dirs[0], temp_dir) {
            BUG!("expected {} as primary object store; found {}", b(temp_dir.abspath()), b(dirs[0].abspath()));
        }
        if !dirs.get(1).is_some_and(|dir| std::ptr::eq(*dir, orig_dir)) {
            BUG!("we expect the old primary object store to be the first alternate");
        }
        self.repo.disable_ref_updates.set(false);
        files.pop_primary();
        temp_dir.loose.close();
        temp_dir.packed.close();
    }

    /// `tmp_objdir_destroy()`: discards any objects it contains.
    pub fn destroy(mut self) -> i32 {
        lock(&THE_TMP_OBJDIR).take();
        self.restore_source();
        let err = remove_dir_recursively(&lock(&self.path), false);
        if let Some(id) = self.chdir_id {
            chdir_notify::unregister(id);
        }
        err
    }

    /// `tmp_objdir_discard_objects()`: removes all objects, while leaving the
    /// directory around so more objects can be added.
    pub fn discard_objects(&self) {
        remove_dir_recursively(&lock(&self.path), true);
    }

    /// `tmp_objdir_migrate()`: moves the objects into the main object database
    /// and removes the temporary directory.
    pub fn migrate(mut self) -> i32 {
        if self.dirs.is_some() && self.will_destroy {
            BUG!("migrating an ODB that was marked for destruction");
        }
        self.restore_source();
        let src = lock(&self.path).clone();
        let ret = migrate_paths(self.repo, &src, self.repo.objects().source_path(), 0);
        self.destroy();
        ret
    }

    /// `tmp_objdir_env()`: lets child programs make use of the directory.
    pub fn env(&self) -> &[Vec<u8>] {
        &self.env
    }
}
