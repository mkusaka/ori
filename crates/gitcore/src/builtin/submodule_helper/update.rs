//! `git submodule--helper update`.

use super::*;
use crate::refs::repo_resolve_gitlink_ref;
use crate::run_command::{ParallelTasks, RunProcessParallelOpts, run_processes_parallel};
use crate::thread_utils::online_cpus;

/// The options, which hold for all submodules and are passed on to nested ones.
struct UpdateData {
    prefix: Prefix,
    super_prefix: OptString,
    /// `Unspecified` if none was given on the command line.
    update_default: SubmoduleUpdateStrategy,
    references: Vec<Vec<u8>>,
    filter_spec: Option<Vec<u8>>,
    object_storage_format: ObjectStorageFormat,
    ref_storage_format: RefStorageFormat,
    depth: i32,
    max_jobs: i32,
    single_branch: i32,
    recommend_shallow: i32,
    require_init: bool,
    force: bool,
    quiet: bool,
    nofetch: bool,
    remote: bool,
    progress: bool,
    dissociate: bool,
    init: bool,
    warn_if_uninitialized: bool,
    recursive: bool,
}

struct UpdateCloneData {
    sm_path: Vec<u8>,
    oid: ObjectId,
    just_cloned: bool,
}

/// The state of the submodule that is being updated.
struct SubmoduleUpdate<'a> {
    ud: &'a UpdateData,
    sm_path: &'a [u8],
    displaypath: Vec<u8>,
    oid: ObjectId,
    /// Null if it has just been cloned.
    suboid: ObjectId,
    just_cloned: bool,
    update_strategy: SubmoduleUpdateStrategy,
}

struct SubmoduleUpdateClone<'a> {
    /// index into `list`, the list of submodules to look into for cloning
    current: usize,
    list: Vec<CeRef>,
    /// configuration parameters which are passed on to the children
    update_data: &'a UpdateData,
    /// to be consumed by [`update_submodule`]
    update_clone: Vec<UpdateCloneData>,
    /// If we want to stop as fast as possible and return an error
    quickstop: bool,
    /// failed clones to be retried again
    failed_clones: Vec<CeRef>,
}

fn determine_submodule_update_strategy(
    r: &'static Repository,
    just_cloned: bool,
    path: &[u8],
    update: &SubmoduleUpdateStrategy,
) -> Result<SubmoduleUpdateStrategy, i32> {
    // NEEDSWORK: audit and ensure that update_submodule() has right
    // to assume that submodule_from_path() above will always succeed.
    let Some(sub) = submodule_from_path(r, None, path) else {
        BUG!("update_submodule assumes a submodule exists at path ({})", b(path));
    };
    let out = if *update != SubmoduleUpdateStrategy::Unspecified {
        update.clone()
    } else if let Some(val) = submodule_config_string(r, &sub.name, "update") {
        match parse_submodule_update_strategy(&val) {
            SubmoduleUpdateStrategy::Unspecified => {
                return Err(die_message!(
                    "Invalid update mode '{}' configured for submodule path '{}'",
                    b(&val),
                    b(path)
                ));
            }
            strategy => strategy,
        }
    } else {
        match &sub.update_strategy {
            SubmoduleUpdateStrategy::Unspecified => SubmoduleUpdateStrategy::Checkout,
            SubmoduleUpdateStrategy::Command(_) => BUG!("how did we read update = !command from .gitmodules?"),
            strategy => strategy.clone(),
        }
    };
    Ok(match out {
        SubmoduleUpdateStrategy::Merge | SubmoduleUpdateStrategy::Rebase | SubmoduleUpdateStrategy::None
            if just_cloned =>
        {
            SubmoduleUpdateStrategy::Checkout
        }
        out => out,
    })
}

impl SubmoduleUpdateClone<'_> {
    fn next_submodule_warn_missing(&self, out: &mut Vec<u8>, displaypath: &[u8]) {
        // Only mention uninitialized submodules when their
        // paths have been specified.
        if self.update_data.warn_if_uninitialized {
            addf!(*out, "{}\n", tr!("Submodule path '{}' not initialized", b(displaypath)));
            addf!(*out, "{}\n", tr!("Maybe you want to use 'update --init'?"));
        }
    }

    /// Determine whether 'ce' needs to be cloned. If so, prepare the 'child' to
    /// run the clone. Returns whether 'ce' needs to be cloned.
    fn prepare_to_clone_next_submodule(&mut self, ce: &CeRef, child: &mut ChildProcess, out: &mut Vec<u8>) -> bool {
        let repo = the_repository();
        let ud = self.update_data;
        let displaypath = get_submodule_displaypath(ce.name(), ud.prefix, ud.super_prefix.as_deref());

        if ce.stage() != 0 {
            addf!(*out, "{}\n", tr!("Skipping unmerged submodule {}", b(&displaypath)));
            return false;
        }

        let Some(sub) = submodule_from_path(repo, None, ce.name()) else {
            self.next_submodule_warn_missing(out, &displaypath);
            return false;
        };

        // On the command line, only other strategies than `None` can be chosen.
        let update_type = submodule_config_string(repo, &sub.name, "update")
            .map_or_else(|| sub.update_strategy.clone(), |value| parse_submodule_update_strategy(&value));
        if ud.update_default == SubmoduleUpdateStrategy::Unspecified && update_type == SubmoduleUpdateStrategy::None {
            addf!(*out, "{}\n", tr!("Skipping submodule '{}'", b(&displaypath)));
            return false;
        }

        // Check if the submodule has been initialized.
        if !is_submodule_active(repo, ce.name()) {
            self.next_submodule_warn_missing(out, &displaypath);
            return false;
        }

        let url = submodule_config_string(repo, &sub.name, "url").or_else(|| match &sub.url {
            Some(url) if url_is_relative(url) => Some(resolve_relative_url(url, None, false)),
            url => url.clone(),
        });
        let Some(url) = url else { die!("cannot clone submodule '{}' without a URL", b(&sub.name)) };

        let needs_cloning = !file_exists(&[ce.name(), b"/.git"].concat());
        let sm_path = sub.path.clone().unwrap_or_default();
        self.update_clone.push(UpdateCloneData { sm_path: sm_path.clone(), oid: ce.oid(), just_cloned: needs_cloning });
        if !needs_cloning {
            return false;
        }

        child.git_cmd = true;
        child.no_stdin = true;
        child.stdout_to_stderr = true;
        child.err = -1;
        child.args(["submodule--helper", "clone"]);
        if ud.progress {
            child.arg("--progress");
        }
        if ud.quiet {
            child.arg("--quiet");
        }
        if let Some(prefix) = ud.prefix {
            child.arg("--prefix").arg(prefix);
        }
        if ud.recommend_shallow != 0 && sub.recommend_shallow == Some(true) {
            child.arg("--depth=1");
        } else if ud.depth != 0 {
            child.arg(xstrfmt!("--depth={}", ud.depth));
        }
        if let Some(spec) = &ud.filter_spec {
            child.arg(xstrfmt!("--filter={}", b(spec)));
        }
        if ud.require_init {
            child.arg("--require-init");
        }
        push_storage_formats(&mut child.args, ud.ref_storage_format, ud.object_storage_format);
        child.arg("--path").arg(&sm_path);
        child.arg("--name").arg(&sub.name);
        child.arg("--url").arg(&url);
        for item in &ud.references {
            child.arg("--reference").arg(item);
        }
        if ud.dissociate {
            child.arg("--dissociate");
        }
        child.args(single_branch_arg(ud.single_branch));
        true
    }
}

impl ParallelTasks for SubmoduleUpdateClone<'_> {
    /// The value of `current` for the submodule.
    type Task = usize;

    fn get_next_task(&mut self, child: &mut ChildProcess, out: Option<&mut Vec<u8>>) -> Option<usize> {
        let mut unused = Vec::new();
        let err = out.unwrap_or(&mut unused);
        while let Some(ce) = self.list.get(self.current).cloned() {
            let idx = self.current;
            self.current += 1;
            if self.prepare_to_clone_next_submodule(&ce, child, err) {
                return Some(idx);
            }
        }

        // The loop above tried cloning each submodule once, now try the
        // stragglers again, which we can imagine as an extension of the
        // entry list.
        let ce = self.failed_clones.get(self.current - self.list.len())?.clone();
        let idx = self.current;
        self.current += 1;
        if !self.prepare_to_clone_next_submodule(&ce, child, err) {
            err.extend_from_slice(b"BUG: submodule considered for cloning, doesn't need cloning any more?\n");
            return None;
        }
        Some(idx)
    }

    fn start_failure(&mut self, _out: Option<&mut Vec<u8>>, _task: &mut usize) -> i32 {
        self.quickstop = true;
        1
    }

    fn task_finished(&mut self, result: i32, out: Option<&mut Vec<u8>>, idx: &mut usize) -> i32 {
        if result == 0 {
            return 0;
        }
        let mut unused = Vec::new();
        let err = out.unwrap_or(&mut unused);
        if let Some(ce) = self.list.get(*idx) {
            addf!(*err, "{}\n", tr!("Failed to clone '{}'. Retry scheduled", b(ce.name())));
            self.failed_clones.push(ce.clone());
            return 0;
        }
        let ce = &self.failed_clones[*idx - self.list.len()];
        addf!(*err, "{}\n", tr!("Failed to clone '{}' a second time, aborting", b(ce.name())));
        self.quickstop = true;
        1
    }
}

fn is_tip_reachable(path: &[u8], oid: &ObjectId) -> bool {
    let mut cp = git_in_submodule(path);
    cp.no_stderr = true;
    cp.args(["rev-list", "-n", "1"]).arg(oid.to_string()).args(["--not", "--all"]);
    let mut rev = Vec::new();
    capture_command(&mut cp, &mut rev, 0) == 0 && rev.is_empty()
}

fn fetch_in_submodule(module_path: &[u8], depth: i32, quiet: bool, oid: Option<&ObjectId>) -> i32 {
    let mut cp = git_in_submodule(module_path);
    cp.arg("fetch");
    if quiet {
        cp.arg("--quiet");
    }
    if depth != 0 {
        cp.arg(xstrfmt!("--depth={}", depth));
    }
    if let Some(oid) = oid {
        match get_default_remote_submodule(module_path) {
            Ok(remote) => cp.arg(remote).arg(oid.to_string()),
            Err(code) => return code,
        };
    }
    run_command(&mut cp)
}

fn remote_submodule_branch(path: &[u8]) -> Result<Vec<u8>, i32> {
    let Some(sub) = submodule_from_path(the_repository(), None, path) else {
        return Err(die_message!("could not initialize submodule at path '{}'", b(path)));
    };
    let branch = submodule_config_string(the_repository(), &sub.name, "branch").or_else(|| sub.branch.clone());
    match branch {
        None => Ok(b"HEAD".to_vec()),
        Some(branch) if branch != b"." => Ok(branch),
        Some(_) => {
            let Ok(head) = get_main_ref_store(the_repository()).resolve_ref_unsafe(b"HEAD", 0) else {
                return Err(die_message!("No such ref: {}", "HEAD"));
            };
            // detached HEAD
            if head.name == b"HEAD" {
                return Err(die_message!(
                    "Submodule ({}) branch configured to inherit branch from superproject, \
                     but the superproject is not on any branch",
                    b(&sub.name)
                ));
            }
            match head.name.strip_prefix(b"refs/heads/") {
                Some(name) => Ok(name.to_vec()),
                None => Err(die_message!("Expecting a full ref name, got {}", b(&head.name))),
            }
        }
    }
}

fn ensure_core_worktree(path: &[u8]) -> Result<(), i32> {
    let Some(subrepo) = Repository::submodule_init(the_repository(), path, None) else {
        return Err(die_message!("could not get a repository handle for submodule '{}'", b(path)));
    };
    if subrepo.config_get_string("core.worktree").is_some() {
        let cfg_file = repo_git_path(subrepo, "config");
        let work_tree = absolute_path(path);
        let rel_path = relative_path(&work_tree, Some(subrepo.git_dir()));
        repo_config_set_in_file(the_repository(), &cfg_file, b"core.worktree", Some(&rel_path));
    }
    Ok(())
}

impl SubmoduleUpdate<'_> {
    fn run_update_command(&self, subforce: bool) -> i32 {
        let mut cp = git_in_submodule(self.sm_path);
        let quiet = self.ud.quiet.then_some("--quiet");
        match &self.update_strategy {
            SubmoduleUpdateStrategy::Checkout => cp.args(["checkout", "-q"]).args(subforce.then_some("-f")),
            SubmoduleUpdateStrategy::Rebase => cp.arg("rebase").args(quiet),
            SubmoduleUpdateStrategy::Merge => cp.arg("merge").args(quiet),
            SubmoduleUpdateStrategy::Command(command) => {
                cp.git_cmd = false;
                cp.use_shell = true;
                cp.arg(command)
            }
            strategy => BUG!("unexpected update strategy type: {:?}", strategy),
        };
        let oid = &self.oid;
        cp.arg(oid.to_string());
        let path = b(&self.displaypath);

        let ret = run_command(&mut cp);
        if ret != 0 {
            return match &self.update_strategy {
                SubmoduleUpdateStrategy::Checkout => {
                    die_message!("Unable to checkout '{}' in submodule path '{}'", oid, path);
                    // use "git checkout"'s
                    ret
                }
                SubmoduleUpdateStrategy::Rebase => {
                    die_message!("Unable to rebase '{}' in submodule path '{}'", oid, path)
                }
                SubmoduleUpdateStrategy::Command(command) => {
                    die_message!("Execution of '{} {}' failed in submodule path '{}'", b(command), oid, path)
                }
                _ => die_message!("Unable to merge '{}' in submodule path '{}'", oid, path),
            };
        }

        if !self.ud.quiet {
            match &self.update_strategy {
                SubmoduleUpdateStrategy::Checkout => printf!(_("Submodule path '{}': checked out '{}'\n"), path, oid),
                SubmoduleUpdateStrategy::Rebase => printf!(_("Submodule path '{}': rebased into '{}'\n"), path, oid),
                SubmoduleUpdateStrategy::Command(command) => {
                    printf!(_("Submodule path '{}': '{} {}'\n"), path, b(command), oid);
                }
                _ => printf!(_("Submodule path '{}': merged in '{}'\n"), path, oid),
            }
        }
        0
    }

    fn run_update_procedure(&self) -> i32 {
        let ud = self.ud;
        let subforce = self.suboid.is_null() || ud.force;
        if !ud.nofetch {
            // Run fetch only if `oid` isn't present or it
            // is not reachable from a ref.
            if !is_tip_reachable(self.sm_path, &self.oid)
                && fetch_in_submodule(self.sm_path, ud.depth, ud.quiet, None) != 0
                && !ud.quiet
            {
                eprintf!(
                    "{}\n",
                    tr!(
                        "Unable to fetch in submodule path '{}'; trying to directly fetch {}:",
                        b(&self.displaypath),
                        self.oid
                    )
                );
            }
            // Now we tried the usual fetch, but `oid` may
            // not be reachable from any of the refs.
            if !is_tip_reachable(self.sm_path, &self.oid)
                && fetch_in_submodule(self.sm_path, ud.depth, ud.quiet, Some(&self.oid)) != 0
            {
                return die_message!(
                    "Fetched in submodule path '{}', but it did not contain {}. Direct fetching of that commit failed.",
                    b(&self.displaypath),
                    self.oid
                );
            }
        }
        self.run_update_command(subforce)
    }

    fn update(&mut self) -> Result<(), i32> {
        let repo = the_repository();
        let ud = self.ud;
        if !validate_submodule_path(self.sm_path) {
            return Err(-1);
        }

        self.update_strategy =
            determine_submodule_update_strategy(repo, self.just_cloned, self.sm_path, &ud.update_default)?;

        if !self.just_cloned {
            self.suboid = repo_resolve_gitlink_ref(repo, self.sm_path, b"HEAD").ok_or_else(|| {
                die_message!("Unable to find current revision in submodule path '{}'", b(&self.displaypath))
            })?;
        }

        if ud.remote {
            let remote_name = get_default_remote_submodule(self.sm_path)?;
            let branch = remote_submodule_branch(self.sm_path)?;
            let remote_ref = xstrfmt!("refs/remotes/{}/{}", b(&remote_name), b(&branch));
            if !ud.nofetch && fetch_in_submodule(self.sm_path, ud.depth, false, None) != 0 {
                return Err(die_message!("Unable to fetch in submodule path '{}'", b(self.sm_path)));
            }
            self.oid = repo_resolve_gitlink_ref(repo, self.sm_path, &remote_ref).ok_or_else(|| {
                die_message!("Unable to find {} revision in submodule path '{}'", b(&remote_ref), b(self.sm_path))
            })?;
        }

        if self.oid != self.suboid || ud.force {
            match self.run_update_procedure() {
                0 => {}
                ret => return Err(ret),
            }
        }

        if ud.recursive {
            let mut cp = git_in_submodule(self.sm_path);
            update_data_to_args(ud, &self.displaypath, &mut cp);
            let ret = run_command(&mut cp);
            if ret != 0 {
                die_message!("Failed to recurse into submodule path '{}'", b(&self.displaypath));
                return Err(ret);
            }
        }
        Ok(())
    }
}

fn update_data_to_args(ud: &UpdateData, displaypath: &[u8], cp: &mut ChildProcess) {
    cp.args(["submodule--helper", "update", "--recursive"]);
    cp.arg(xstrfmt!("--super-prefix={}/", b(displaypath)));
    cp.arg(xstrfmt!("--jobs={}", ud.max_jobs));
    let flags = [
        (ud.quiet, "--quiet"),
        (ud.force, "--force"),
        (ud.init, "--init"),
        (ud.remote, "--remote"),
        (ud.nofetch, "--no-fetch"),
        (ud.dissociate, "--dissociate"),
        (ud.progress, "--progress"),
        (ud.require_init, "--require-init"),
    ];
    cp.args(flags.iter().filter(|(given, _)| *given).map(|(_, flag)| flag));
    if ud.depth != 0 {
        cp.arg(xstrfmt!("--depth={}", ud.depth));
    }
    if ud.update_default != SubmoduleUpdateStrategy::Unspecified {
        cp.arg(xstrfmt!("--{}", ud.update_default.type_name()));
    }
    for item in &ud.references {
        cp.arg("--reference").arg(item);
    }
    push_storage_formats(&mut cp.args, ud.ref_storage_format, ud.object_storage_format);
    if let Some(spec) = &ud.filter_spec {
        cp.arg(xstrfmt!("--filter={}", b(spec)));
    }
    match ud.recommend_shallow {
        0 => drop(cp.arg("--no-recommend-shallow")),
        1 => drop(cp.arg("--recommend-shallow")),
        _ => {}
    }
    cp.args(single_branch_arg(ud.single_branch));
}

fn update_submodule(ud: &UpdateData, ucd: &UpdateCloneData) -> Result<(), i32> {
    // Verify that the submodule path does not contain any
    // symlinks; if it does, it might have been tampered with.
    // TODO: allow exempting it via
    // `safe.submodule.path` or something
    if !validate_submodule_path(&ucd.sm_path) {
        return Err(128);
    }
    ensure_core_worktree(&ucd.sm_path)?;
    SubmoduleUpdate {
        ud,
        sm_path: &ucd.sm_path,
        displaypath: get_submodule_displaypath(&ucd.sm_path, ud.prefix, ud.super_prefix.as_deref()),
        oid: ucd.oid,
        suboid: the_repository().hash_algo().null_oid(),
        just_cloned: ucd.just_cloned,
        update_strategy: SubmoduleUpdateStrategy::Unspecified,
    }
    .update()
}

fn update_submodules(update_data: &UpdateData, list: Vec<CeRef>) -> i32 {
    let opts = RunProcessParallelOpts {
        tr2_category: Some("submodule"),
        tr2_label: Some(b"parallel/update"),
        processes: usize::try_from(update_data.max_jobs).unwrap_or(1),
        ungroup: false,
    };
    let mut suc = SubmoduleUpdateClone {
        current: 0,
        list,
        update_data,
        update_clone: Vec::new(),
        quickstop: false,
        failed_clones: Vec::new(),
    };
    run_processes_parallel(&opts, &mut suc);

    // We saved the output and put it out all at once now.
    // That means:
    // - the listener does not have to interleave their (checkout)
    //   work with our fetching.  The writes involved in a
    //   checkout involve more straightforward sequential I/O.
    // - the listener can avoid doing any work if fetching failed.
    if suc.quickstop {
        return 1;
    }

    let mut ret = 0;
    for ucd in &suc.update_clone {
        if let Err(code) = update_submodule(update_data, ucd) {
            ret = code;
            if ret == 128 {
                break;
            }
        }
    }
    ret
}

pub(super) fn module_update(mut args: Args, prefix: Prefix, _repo: &'static Repository) -> i32 {
    // The values of `update_default`, for which --no-merge etc. store 0.
    const STRATEGIES: [SubmoduleUpdateStrategy; 4] = [
        SubmoduleUpdateStrategy::Unspecified,
        SubmoduleUpdateStrategy::Checkout,
        SubmoduleUpdateStrategy::Rebase,
        SubmoduleUpdateStrategy::Merge,
    ];
    let repo = the_repository();
    let [super_prefix, ref_storage_format, object_storage_format] = [(); 3].map(|()| RefCell::<OptString>::default());
    let references: RefCell<Vec<Vec<u8>>> = RefCell::default();
    let filter_options: RefCell<ListObjectsFilterOptions> = RefCell::default();
    let [init, remote, recursive, nofetch, dissociate, progress, require_init] = [(); 7].map(|()| Cell::new(false));
    let (force, quiet, depth) = (Cell::new(0), Cell::new(0), Cell::new(0));
    let update_default = Cell::new(0usize);
    let (max_jobs, recommend_shallow, single_branch) = (Cell::new(1), Cell::new(-1), Cell::new(-1));
    let options = [
        opt_super_prefix(&super_prefix),
        opt_force(&force, "force checkout updates", 0),
        opt_bool(b'i', "init", &init, "initialize uninitialized submodules before update"),
        opt_bool(0, "remote", &remote, "use SHA-1 of submodule's remote tracking branch"),
        opt_bool(0, "recursive", &recursive, "traverse submodules recursively"),
        opt_bool(b'N', "no-fetch", &nofetch, "don't fetch new objects from the remote site"),
        opt_set_int(0, "checkout", &update_default, "use the 'checkout' update strategy (default)", 1),
        opt_set_int(b'm', "merge", &update_default, "use the 'merge' update strategy", 3),
        opt_set_int(b'r', "rebase", &update_default, "use the 'rebase' update strategy", 2),
        opt_strvec(0, "reference", &references, "repo", "reference repository"),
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
        opt_bool(0, "dissociate", &dissociate, "use --reference only while cloning"),
        opt_integer(0, "depth", &depth, "create a shallow clone truncated to the specified number of revisions"),
        opt_integer(b'j', "jobs", &max_jobs, "parallel jobs"),
        opt_bool(
            0,
            "recommend-shallow",
            &recommend_shallow,
            "whether the initial clone should follow the shallow recommendation",
        ),
        opt_quiet(&quiet, "don't print cloning progress"),
        opt_bool(0, "progress", &progress, "force cloning progress"),
        opt_bool(0, "require-init", &require_init, "disallow cloning into non-empty directory, implies --init"),
        opt_bool(0, "single-branch", &single_branch, "clone only one branch, HEAD or --branch"),
        opt_parse_list_objects_filter(&filter_options),
    ];
    let usage = ["git submodule [--quiet] update \
                  [--init [--filter=<filter-spec>]] [--remote] \
                  [-N|--no-fetch] [-f|--force] \
                  [--checkout|--merge|--rebase] \
                  [--[no-]recommend-shallow] [--reference <repository>] \
                  [--recursive] [--[no-]single-branch] [--] [<path>...]"];

    update_clone_config_from_gitmodules(repo, &max_jobs);
    repo_config(Some(repo), &mut |var, value, kvi| {
        if var == b"submodule.fetchjobs" {
            max_jobs.set(parse_submodule_fetchjobs(var, value, kvi));
        }
        0
    });
    parse_options(&mut args, prefix, &options, &usage, 0);

    if max_jobs.get() < 0 {
        die!("'{}' cannot be negative", "--jobs");
    }
    let filter_spec = chosen_filter_spec(&filter_options);
    let init = init.get() || require_init.get();
    if filter_spec.is_some() && !init {
        usage_with_options(&usage, &options);
    }

    let mut opt = UpdateData {
        prefix,
        super_prefix: super_prefix.take(),
        update_default: STRATEGIES[update_default.get()].clone(),
        references: references.take(),
        filter_spec,
        ref_storage_format: parse_ref_storage_format(ref_storage_format.take()),
        object_storage_format: parse_object_storage_format(object_storage_format.take()),
        depth: depth.get(),
        max_jobs: if max_jobs.get() == 0 { online_cpus() } else { max_jobs.get() },
        single_branch: single_branch.get(),
        recommend_shallow: recommend_shallow.get(),
        require_init: require_init.get(),
        force: force.get() != 0,
        quiet: quiet.get() != 0,
        nofetch: nofetch.get(),
        remote: remote.get(),
        progress: progress.get(),
        dissociate: dissociate.get(),
        init,
        warn_if_uninitialized: false,
        recursive: recursive.get(),
    };

    let mut pathspec = Pathspec::default();
    let Some(list) = module_list_compute(&args, prefix, &mut pathspec) else { return 1 };
    opt.warn_if_uninitialized = pathspec.nr() != 0;
    if opt.init && init_modules(&args, prefix, opt.super_prefix.as_deref(), opt.quiet) != 0 {
        return 1;
    }
    update_submodules(&opt, list)
}
