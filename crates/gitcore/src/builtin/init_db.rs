//! `git init`. Ported from builtin/init-db.c.
//!
//! GIT - The information manager from hell
//!
//! Copyright (C) Linus Torvalds, 2005

use crate::abspath::{absolute_path, is_absolute_path, realpath};
use crate::config::git_config_perm;
use crate::hash::HashAlgo;
use crate::parse_options::*;
use crate::path::{ScldError, safe_create_leading_directories};
use crate::repository::{PERM_GROUP, Repository, the_repository};
use crate::setup::{
    CreateRepository, FORCE_BARE_REPOSITORY, create_object_database, create_reference_database, create_repository,
    get_common_dir, read_gitfile_gently,
};
use crate::usage::{b, set_errno};
use crate::wrapper::{access, chdir, getenv, mkdir, setenv, xgetcwd};
use std::cell::{Cell, RefCell};

/// Whether the repository is likely bare.
fn guess_repository_type(git_dir: &[u8]) -> bool {
    // "GIT_DIR=. git init" is always bare.
    // "GIT_DIR=`pwd` git init" too.
    if git_dir == b"." || git_dir == xgetcwd() {
        return true;
    }
    // "GIT_DIR=.git or GIT_DIR=something/.git is usually not.
    // Otherwise it is often bare.  At this point
    // we are just guessing.
    git_dir != b".git" && !git_dir.ends_with(b"/.git")
}

const INIT_DB_USAGE: &[&str] = &["git init [-q | --quiet] [--bare] [--template=<template-directory>]
         [--separate-git-dir <git-dir>] [--object-format=<format>]
         [--ref-storage-format=<format>] [--object-storage-format=<format>]
         [-b <branch-name> | --initial-branch=<branch-name>]
         [--shared[=<permissions>]] [<directory>]"];

/// If you want to, you can share the DB area with any number of branches.
/// That has advantages: you can save space by sharing all the SHA1 objects.
/// On the other hand, it might just make lookup slower and messier. You
/// be the judge.  The default case is to have one DB per managed directory.
pub fn cmd_init_db(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let template_dir: RefCell<OptString> = RefCell::default();
    let real_git_dir: RefCell<OptString> = RefCell::default();
    let initial_branch: RefCell<OptString> = RefCell::default();
    let object_format: RefCell<OptString> = RefCell::default();
    let ref_storage_format: RefCell<OptString> = RefCell::default();
    let object_storage_format: RefCell<OptString> = RefCell::default();
    let bare = Cell::new(if FORCE_BARE_REPOSITORY.get() { 1 } else { -1 });
    let shared = Cell::new(None);
    let quiet = Cell::new(false);
    let options = [
        opt_string(0, "template", &template_dir, "template-directory", "directory from which templates will be used"),
        opt_set_int(0, "bare", &bare, "create a bare repository", 1),
        opt_callback(
            0,
            "shared",
            "permissions",
            "specify that the git repository is to be shared amongst several users",
            |_, arg, _| {
                shared.set(Some(arg.map_or(PERM_GROUP, |arg| git_config_perm(b"arg", Some(arg)))));
                0
            },
        )
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_NONEG),
        opt_bool(b'q', "quiet", &quiet, "be quiet"),
        opt_string(0, "separate-git-dir", &real_git_dir, "gitdir", "separate git dir from working tree"),
        opt_string(b'b', "initial-branch", &initial_branch, "name", "override the name of the initial branch"),
        opt_string(0, "object-format", &object_format, "hash", "specify the hash algorithm to use"),
        opt_string(
            0,
            "ref-storage-format",
            &ref_storage_format,
            "format",
            "specify the reference storage format to use",
        ),
        opt_alias(0, "ref-format", "ref-storage-format").flags(PARSE_OPT_HIDDEN),
        opt_string(
            0,
            "object-storage-format",
            &object_storage_format,
            "format",
            "specify the object storage format to use",
        ),
    ];
    parse_options(&mut args, prefix, &options, INIT_DB_USAGE, 0);
    drop(options);
    let mut real_git_dir = real_git_dir.into_inner();
    let mut template_dir = template_dir.into_inner();

    if real_git_dir.is_some() && bare.get() == 1 {
        die!("options '{}' and '{}' cannot be used together", "--separate-git-dir", "--bare");
    }
    if let Some(dir) = real_git_dir.as_mut().filter(|dir| !is_absolute_path(dir)) {
        *dir = realpath(dir);
    }
    if let Some(dir) = template_dir.as_mut().filter(|dir| !dir.is_empty() && !is_absolute_path(dir)) {
        *dir = absolute_path(dir);
    }

    if let [dir] = &args[..] {
        if chdir(dir) < 0 {
            match safe_create_leading_directories(None, dir) {
                Ok(()) | Err(ScldError::Perms) => {}
                Err(err) => {
                    if matches!(err, ScldError::Exists) {
                        set_errno(libc::EEXIST);
                    }
                    die_errno!("cannot mkdir {}", b(dir));
                }
            }
            if mkdir(dir, 0o777) < 0 {
                die_errno!("cannot mkdir {}", b(dir));
            }
            if chdir(dir) < 0 {
                die_errno!("cannot chdir to {}", b(dir));
            }
        }
    } else if !args.is_empty() {
        usagef!("{}", INIT_DB_USAGE[0]);
    }
    if bare.get() == 1 && (!args.is_empty() || getenv("GIT_DIR").is_none()) {
        setenv("GIT_DIR", &xgetcwd());
    }

    let hash = object_format
        .into_inner()
        .map(|name| HashAlgo::by_name(&name).unwrap_or_else(|| die!("unknown hash algorithm '{}'", b(&name))));

    // GIT_WORK_TREE makes sense only in conjunction with GIT_DIR
    // without --bare.  Catch the error early.
    let git_dir = getenv("GIT_DIR");
    let mut work_tree = getenv("GIT_WORK_TREE");
    if (git_dir.is_none() || bare.get() == 1) && work_tree.is_some() {
        die!(
            "{} (or --work-tree=<directory>) not allowed without specifying {} (or --git-dir=<directory>)",
            "GIT_WORK_TREE",
            "GIT_DIR"
        );
    }

    // Set up the default .git directory contents
    let mut git_dir = git_dir.unwrap_or_else(|| b".git".to_vec());

    // When --separate-git-dir is used inside a linked worktree, take
    // care to ensure that the common .git/ directory is relocated, not
    // the worktree-specific .git/worktrees/<id>/ directory.
    if real_git_dir.is_some()
        && let Ok(gitfile) = read_gitfile_gently(&git_dir)
        && let (common_dir, true) = get_common_dir(&gitfile)
    {
        let mainwt = common_dir.strip_suffix(b"/.git").unwrap_or(&common_dir);
        if chdir(mainwt) < 0 {
            die_errno!("cannot chdir to {}", b(mainwt));
        }
        git_dir = common_dir;
    }

    let bare = if bare.get() < 0 { guess_repository_type(&git_dir) } else { bare.get() != 0 };
    if !bare {
        let work_tree = work_tree.get_or_insert_with(|| match git_dir.iter().rposition(|&c| c == b'/') {
            Some(slash) => realpath(&git_dir[..slash]),
            None => xgetcwd(),
        });
        if access(work_tree, libc::X_OK) != 0 {
            die_errno!("Cannot access work tree '{}'", b(work_tree));
        }
    } else if real_git_dir.is_some() {
        die!("--separate-git-dir incompatible with bare repository");
    }

    let repo = the_repository();
    let reinit = create_repository(
        repo,
        &CreateRepository {
            git_dir: &git_dir,
            real_git_dir: real_git_dir.as_deref(),
            worktree: work_tree.as_deref(),
            template_dir: template_dir.as_deref(),
            hash,
            ref_storage_format_uri: ref_storage_format.into_inner().as_deref(),
            object_storage_format_uri: object_storage_format.into_inner().as_deref(),
            init_shared_repository: shared.get(),
            reinit_ok: true,
        },
    );
    create_reference_database(repo, initial_branch.into_inner().as_deref(), quiet.get());
    create_object_database(repo, &[]);

    if !quiet.get() {
        let full_git_dir = repo.git_dir();
        let slash = if full_git_dir.is_empty() || full_git_dir.ends_with(b"/") { "" } else { "/" };
        let dir = b(full_git_dir);
        let text = match (reinit, repo.shared_repository() != 0) {
            (true, true) => tr!("Reinitialized existing shared Git repository in {}{}\n", dir, slash),
            (true, false) => tr!("Reinitialized existing Git repository in {}{}\n", dir, slash),
            (false, true) => tr!("Initialized empty shared Git repository in {}{}\n", dir, slash),
            (false, false) => tr!("Initialized empty Git repository in {}{}\n", dir, slash),
        };
        printf!("{}", text);
    }
    0
}
