//! `git submodule--helper add`.

use super::*;
use crate::dir::{git_url_basename, strip_dir_trailing_slashes};
use crate::path::normalize_path;
use crate::pathspec::PATHSPEC_PREFER_CWD;
use crate::refs::repo_resolve_gitlink_ref;
use crate::run_command::pipe_command;
use crate::wildmatch::wildmatch;

struct AddData {
    branch: OptString,
    reference_path: OptString,
    sm_path: Vec<u8>,
    sm_name: Vec<u8>,
    repo: Vec<u8>,
    realrepo: Vec<u8>,
    object_storage_format: ObjectStorageFormat,
    ref_storage_format: RefStorageFormat,
    depth: i32,
    force: bool,
    quiet: bool,
    progress: bool,
    dissociate: bool,
}

fn append_fetch_remotes(msg: &mut Vec<u8>, git_dir_path: &[u8]) {
    let mut cp_remote = ChildProcess { git_cmd: true, ..Default::default() };
    cp_remote.env(xstrfmt!("GIT_DIR={}", b(git_dir_path))).env("GIT_WORK_TREE=.");
    cp_remote.args(["remote", "-v"]);
    let mut sb_remote_out = Vec::new();
    if capture_command(&mut cp_remote, &mut sb_remote_out, 0) == 0 {
        for line in sb_remote_out.split(|&c| c == b'\n').filter_map(|line| line.strip_suffix(b" (fetch)")) {
            addf!(*msg, "  {}\n", b(line));
        }
    }
}

fn add_submodule(add_data: &AddData) {
    let sm_path = add_data.sm_path.as_slice();
    // perhaps the path already exists and is already a git repo, else clone it
    if is_directory(sm_path) {
        if !is_nonbare_repository_dir(sm_path) {
            die!("'{}' already exists and is not a valid git repo", b(sm_path));
        }
        printf!(_("Adding existing repo at '{}' to the index\n"), b(sm_path));
        return;
    }

    let submod_gitdir = submodule_name_to_gitdir(the_repository(), &add_data.sm_name);
    if is_directory(&submod_gitdir) {
        if !add_data.force {
            let mut msg =
                xstrfmt!(_("A git directory for '{}' is found locally with remote(s):\n"), b(&add_data.sm_name));
            append_fetch_remotes(&mut msg, &submod_gitdir);
            addf!(
                msg,
                _("If you want to reuse this local git directory instead of cloning again from\n\
                 \x20 {}\n\
                 use the '--force' option. If the local git directory is not the correct repo\n\
                 or you are unsure what this means choose another name with the '--name' option."),
                b(&add_data.realrepo)
            );
            die!("{}", b(&msg));
        }
        printf!(_("Reactivating local git directory for submodule '{}'\n"), b(&add_data.sm_name));
    }

    clone_submodule(&mut ModuleCloneData {
        path: add_data.sm_path.clone(),
        name: add_data.sm_name.clone(),
        url: add_data.realrepo.clone(),
        reference: add_data.reference_path.iter().cloned().collect(),
        depth: add_data.depth.max(0),
        filter_spec: None,
        ref_storage_format: add_data.ref_storage_format,
        object_storage_format: add_data.object_storage_format,
        quiet: add_data.quiet,
        progress: add_data.progress,
        dissociate: add_data.dissociate,
        require_init: false,
        single_branch: -1,
    });

    // NOTE: we only get here if add_data->force is true, so
    // passing --force to checkout is reasonable.
    let mut cp = git_in_submodule(sm_path);
    cp.args(["checkout", "-f", "-q"]);
    if let Some(branch) = &add_data.branch {
        cp.arg("-B").arg(branch).arg(xstrfmt!("origin/{}", b(branch)));
    }
    if run_command(&mut cp) != 0 {
        die!("unable to checkout submodule '{}'", b(sm_path));
    }
}

fn die_unless_writing_gitmodules_ok() {
    if !is_writing_gitmodules_ok() {
        die!("please make sure that the .gitmodules file is in the working tree");
    }
}

fn config_submodule_in_gitmodules(name: &[u8], var: &str, value: &[u8]) -> bool {
    die_unless_writing_gitmodules_ok();
    let key = xstrfmt!("submodule.{}.{}", b(name), var);
    config_set_in_gitmodules_file_gently(the_repository(), &key, Some(value)) == 0
}

fn configure_added_submodule(add_data: &AddData) {
    let (sm_name, sm_path) = (&add_data.sm_name, &add_data.sm_path);
    set_config(&xstrfmt!("submodule.{}.url", b(sm_name)), &add_data.realrepo);

    let mut add_submod = ChildProcess { git_cmd: true, ..Default::default() };
    add_submod.args(["add", "--no-warn-embedded-repo"]);
    if add_data.force {
        add_submod.arg("--force");
    }
    add_submod.arg("--").arg(sm_path);
    if run_command(&mut add_submod) != 0 {
        die!("Failed to add submodule '{}'", b(sm_path));
    }

    let mut add_gitmodules = ChildProcess { git_cmd: true, ..Default::default() };
    add_gitmodules.args(["add", "--force", "--", ".gitmodules"]);
    let registered = config_submodule_in_gitmodules(sm_name, "path", sm_path)
        && config_submodule_in_gitmodules(sm_name, "url", &add_data.repo)
        && add_data.branch.as_ref().is_none_or(|branch| config_submodule_in_gitmodules(sm_name, "branch", branch))
        && run_command(&mut add_gitmodules) == 0;
    if !registered {
        die!("Failed to register submodule '{}'", b(sm_path));
    }

    // NEEDSWORK: In a multi-working-tree world this needs to be
    // set in the per-worktree config.
    //
    // NEEDSWORK: In the longer run, we need to get rid of this
    // pattern of querying "submodule.active" before calling
    // is_submodule_active(), since that function needs to find
    // out the value of "submodule.active" again anyway.
    //
    // If the submodule being added isn't already covered by the
    // current configured pathspec, set the submodule's active flag
    let matched = match the_repository().config_get_string_multi("submodule.active") {
        Ok(Some(values)) => values.iter().any(|pat| wildmatch(pat, sm_path, 0)),
        _ => false,
    };
    if !matched {
        set_config(&xstrfmt!("submodule.{}.active", b(sm_name)), b"true");
    }
}

fn die_on_index_match(path: &[u8], force: bool) {
    let repo = the_repository();
    let ps = parse_pathspec(0, PATHSPEC_PREFER_CWD, None, &[path]);
    repo.read_index_preload(None, 0);
    let istate = repo.index();
    // TODO: audit for interaction with sparse-index.
    istate.ensure_full_index();

    // Since there is only one pathspec, any match is for it.
    let entries = istate.entries();
    let matching =
        entries.iter().find(|ce| match_pathspec(Some(&istate), &ps, ce.name(), 0, None, ce.is_gitlink()) != 0);
    match matching {
        Some(_) if !force => die!("'{}' already exists in the index", b(path)),
        Some(ce) if !ce.is_gitlink() => {
            die!("'{}' already exists in the index and is not a submodule", b(path))
        }
        _ => {}
    }
}

fn die_on_repo_without_commits(path: &[u8]) {
    if is_nonbare_repository_dir(path) && repo_resolve_gitlink_ref(the_repository(), path, b"HEAD").is_none() {
        die!("'{}' does not have a commit checked out", b(path));
    }
}

pub(super) fn module_add(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    let repo = the_repository();
    let [branch, reference_path, ref_storage_format, object_storage_format, sm_name] =
        [(); 5].map(|()| RefCell::<OptString>::default());
    let (force, quiet, depth) = (Cell::new(0), Cell::new(0), Cell::new(-1));
    let (progress, dissociate) = (Cell::new(false), Cell::new(false));
    let options = [
        opt_string(b'b', "branch", &branch, "branch", "branch of repository to add as submodule"),
        opt_force(&force, "allow adding an otherwise ignored submodule path", PARSE_OPT_NOCOMPLETE),
        opt_quiet(&quiet, "print only error messages"),
        opt_bool(0, "progress", &progress, "force cloning progress"),
        opt_string(0, "reference", &reference_path, "repository", "reference repository"),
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
        opt_bool(0, "dissociate", &dissociate, "borrow the objects from reference repositories"),
        opt_string(
            0,
            "name",
            &sm_name,
            "name",
            "sets the submodule's name to the given string instead of defaulting to its path",
        ),
        opt_integer(0, "depth", &depth, "depth for shallow clones"),
    ];
    let usage = ["git submodule add [<options>] [--] <repository> [<path>]"];
    parse_options(&mut args, prefix, &options, &usage, 0);
    die_unless_writing_gitmodules_ok();

    let below_prefix = |path: Vec<u8>| match prefix {
        Some(prefix) if !is_absolute_path(&path) => [prefix, &path].concat(),
        _ => path,
    };
    let (repo_url, sm_path) = match args.as_slice() {
        [repo_url] => (repo_url, None),
        [repo_url, sm_path] => (repo_url, Some(sm_path)),
        _ => usage_with_options(&usage, &options),
    };
    let ref_storage_format = parse_ref_storage_format(ref_storage_format.take());
    let object_storage_format = parse_object_storage_format(object_storage_format.take());
    let sm_path = below_prefix(sm_path.map_or_else(|| git_url_basename(repo_url, false, false), Clone::clone));

    let realrepo = if url_is_relative(repo_url) {
        if prefix.is_some() {
            die!("Relative path can only be used from the toplevel of the working tree");
        }
        // dereference source url relative to parent's url
        resolve_relative_url(repo_url, None, true)
    } else if repo_url.first().is_some_and(|&c| is_dir_sep(c)) || repo_url.contains(&b':') {
        repo_url.clone()
    } else {
        die!("repo URL: '{}' must be absolute or begin with ./|../", b(repo_url));
    };

    // normalize path:
    // multiple //; leading ./; /./; /../;
    let mut sm_path = normalize_path(&sm_path).unwrap_or(sm_path);
    strip_dir_trailing_slashes(&mut sm_path);
    validate_submodule_path_or_die(&sm_path);

    let force = force.get() != 0;
    die_on_index_match(&sm_path, force);
    die_on_repo_without_commits(&sm_path);

    if !force {
        let mut cp = ChildProcess { git_cmd: true, no_stdout: true, ..Default::default() };
        cp.args(["add", "--dry-run", "--ignore-missing", "--no-warn-embedded-repo"]).arg(&sm_path);
        let mut sb = Vec::new();
        let ret = pipe_command(&mut cp, None, None, Some((&mut sb, 0)));
        if ret != 0 {
            strbuf::complete_line(&mut sb);
            eprintf!("{}", b(&sb));
            return ret;
        }
    }

    let mut sm_name = sm_name.take().unwrap_or_else(|| sm_path.clone());
    if let Some(existing) = submodule_from_name(repo, None, &sm_name)
        && let Some(path) = existing.path.as_ref().filter(|&path| *path != sm_path)
    {
        if !force {
            die!("submodule name '{}' already used for path '{}'", b(&sm_name), b(path));
        }
        // --force: build <name><n> until unique
        let mut i = 1;
        sm_name = loop {
            let name = xstrfmt!("{}{}", b(&sm_name), i);
            if submodule_from_name(repo, None, &name).is_none() {
                break name;
            }
            i += 1;
        };
    }
    if !check_submodule_name(&sm_name) {
        die!("'{}' is not a valid submodule name", b(&sm_name));
    }

    if repo.repository_format_submodule_path_cfg.get() {
        create_default_gitdir_config(&sm_name);
    }
    let add_data = AddData {
        branch: branch.take(),
        reference_path: reference_path.take().map(below_prefix),
        sm_path,
        sm_name,
        repo: repo_url.clone(),
        realrepo,
        object_storage_format,
        ref_storage_format,
        depth: depth.get(),
        force,
        quiet: quiet.get() != 0,
        progress: progress.get(),
        dissociate: dissociate.get(),
    };
    add_submodule(&add_data);
    configure_added_submodule(&add_data);
    0
}
