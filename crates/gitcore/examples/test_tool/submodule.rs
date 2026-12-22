//! `test-tool submodule`, `submodule-config` and `submodule-nested-repo-config`,
//! and more commands that call functions of submodule.c.

use gitcore::config::repo_config;
use gitcore::diff::*;
use gitcore::diffcore::{DIRTY_SUBMODULE_MODIFIED, DIRTY_SUBMODULE_UNTRACKED};
use gitcore::repository::{Repository, the_repository};
use gitcore::setup::{setup_git_directory, setup_work_tree};
use gitcore::submodule::*;
use gitcore::submodule_config::*;
use gitcore::tree_diff::diff_tree_oid;
use gitcore::usage::b;
use gitcore::{die, eprintf, object_name, printf, stdio, strbuf};

fn check_submodule(check: fn(&[u8]) -> bool) -> i32 {
    let mut line = Vec::new();
    while strbuf::getline(&mut line, &mut stdio::stdin()) {
        if check(&line) {
            printf!("{}\n", b(&line));
        }
    }
    0
}

/// `test-tool submodule-config`
fn config(repo: &'static Repository, args: &[Vec<u8>]) -> i32 {
    let by_name = args.first().is_some_and(|arg| arg == b"--name");
    for pair in args[usize::from(by_name)..].chunks(2) {
        let commit = (!pair[0].is_empty()).then(|| match object_name::repo_get_oid(repo, &pair[0]) {
            Some(oid) => oid,
            None => die!("Commit not found."),
        });
        let lookup = if by_name { submodule_from_name } else { submodule_from_path };
        let Some(submodule) = lookup(repo, commit.as_ref(), &pair[1]) else {
            eprintf!("Submodule not found.\n");
            return 1;
        };
        let path = b(submodule.path.as_deref().unwrap_or(b"(null)"));
        printf!("Submodule name: '{}' for path '{}'\n", b(&submodule.name), path);
    }
    0
}

fn flag(value: bool) -> i32 {
    i32::from(!value)
}

pub fn cmd_submodule(args: &mut Vec<Vec<u8>>) -> i32 {
    let (command, rest) = (args[1].clone(), &args[2..]);
    match &command[..] {
        b"check-name" => return check_submodule(check_submodule_name),
        b"check-url" => return check_submodule(check_submodule_url),
        _ => {}
    }
    let repo = the_repository();
    setup_git_directory(repo);
    if repo.work_tree().is_some() {
        setup_work_tree(repo);
    }
    let arg = |i: usize| rest[i].as_slice();
    let commit = |i: usize| (!arg(i).is_empty()).then(|| arg(i));
    match &command[..] {
        b"is-active" => return flag(is_submodule_active(repo, arg(0))),
        b"config-list" => return print_config_from_gitmodules(repo, arg(0)),
        b"config-set" => return config_set_in_gitmodules_file_gently(repo, arg(0), Some(arg(1))),
        b"config-unset" => return config_set_in_gitmodules_file_gently(repo, arg(0), None),
        b"config-writeable" => return if is_writing_gitmodules_ok() { 0 } else { -1 },
        b"config" => return config(repo, rest),
        b"nested-config" => {
            let Some(subrepo) = Repository::submodule_init(repo, arg(0), None) else {
                eprintf!("Submodule not found.\n");
                return 1;
            };
            print_config_from_gitmodules(subrepo, arg(1));
        }
        // git submodule absorbgitdirs <path>
        b"absorb" => absorb_git_dir_into_superproject(arg(0), None),
        // git rev-parse --show-superproject-working-tree
        b"superproject" => {
            if let Some(dir) = get_superproject_working_tree(repo) {
                printf!("{}\n", b(&dir));
            }
        }
        // The state of the work tree in `git status --porcelain=2`
        b"modified" => {
            let dirty = is_submodule_modified(arg(0), false);
            let is = |flag, c| if dirty & flag != 0 { c } else { '.' };
            printf!("{}{}\n", is(DIRTY_SUBMODULE_MODIFIED, 'M'), is(DIRTY_SUBMODULE_UNTRACKED, 'U'));
        }
        // Whether git rm <path> refuses
        b"bad-to-remove" => {
            let flags = SUBMODULE_REMOVAL_DIE_ON_ERROR | SUBMODULE_REMOVAL_IGNORE_IGNORED_UNTRACKED;
            return bad_to_remove_submodule(arg(0), flags);
        }
        // What git checkout --recurse-submodules does to one that changed
        b"move-head" => {
            let force = if rest.len() > 3 { SUBMODULE_MOVE_HEAD_FORCE } else { 0 };
            // Only what is there already is checked first.
            let checked = commit(1).is_none()
                || submodule_move_head(arg(0), None, commit(1), commit(2), force | SUBMODULE_MOVE_HEAD_DRY_RUN) == 0;
            return flag(checked && submodule_move_head(arg(0), None, commit(1), commit(2), force) == 0);
        }
        // git diff-tree -p -r <options> <old> <new>
        b"diff-tree" => {
            repo_config(Some(repo), &mut git_diff_basic_config);
            let mut opt = DiffOptions::new(repo);
            opt.flags.recursive = true;
            let (mut options, trees) = (rest[..rest.len() - 2].to_vec(), &rest[rest.len() - 2..]);
            while !options.is_empty() {
                let used = diff_opt_parse(&mut opt, &mut options, 0, None);
                options.drain(..used);
            }
            opt.output_format |= DIFF_FORMAT_PATCH;
            diff_setup_done(&mut opt);
            let tree = |i: usize| object_name::repo_get_oid_treeish(repo, &trees[i]);
            diff_tree_oid(tree(0).as_ref(), tree(1).as_ref(), b"", &mut opt);
            diffcore_std(&mut opt);
            diff_flush(&mut opt);
        }
        // git mv and git rm on .gitmodules
        b"rename" => return flag(update_path_in_gitmodules(arg(0), arg(1)) == 0),
        b"remove" => return flag(remove_path_from_gitmodules(arg(0)) == 0),
        // git fetch --recurse-submodules=<mode> without anything new
        b"fetch" => {
            return fetch_submodules(
                repo,
                &FetchSubmodulesOpts {
                    options: &[],
                    prefix: b"",
                    command_line_option: parse_fetch_recurse_submodules_arg(b"--recurse-submodules", Some(arg(0))),
                    default_option: SubmoduleRecurseMode::Default,
                    quiet: false,
                    max_parallel_jobs: 1,
                },
            );
        }
        _ => die!("unknown command"),
    }
    0
}
