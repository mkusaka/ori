//! `git pull`. Ported from builtin/pull.c.
//!
//! Based on git-pull.sh by Junio C Hamano
//!
//! Fetch one or more remote refs and merge it/them into the current HEAD.

use std::cell::{Cell, RefCell};

use crate::advice::{die_conclude_merge, die_ff_impossible, die_resolve_conflict};
use crate::commit::{lookup_commit, lookup_commit_reference, verify_merge_signature};
use crate::commit_reach::{get_octopus_merge_bases, reduce_heads, repo_is_descendant_of};
use crate::config::{git_config_bool, repo_config};
use crate::environment::git_default_config;
use crate::hash::ObjectId;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::merge::checkout_fast_forward;
use crate::object_name::repo_get_oid;
use crate::parse::git_parse_maybe_bool;
use crate::parse_options::*;
use crate::parse_options_cb::*;
use crate::path::file_exists;
use crate::rebase::{RebaseType, rebase_parse_value};
use crate::refs::{ActionOnErr, get_main_ref_store};
use crate::refspec::RefspecItem;
use crate::remote::{branch_get, branch_get_upstream, for_each_remote, remote_for_branch, remote_get};
use crate::repository::{Repository, git_path_fetch_head, git_path_merge_head, the_repository};
use crate::run_command::{ChildProcess, capture_command, run_command};
use crate::sequencer::get_cleanup_mode;
use crate::stdio::exit;
use crate::strbuf;
use crate::submodule::{SubmoduleRecurseMode, submodule_touches_in_range};
use crate::submodule_config::opt_fetch_recurse_submodules;
use crate::usage::b;
use crate::wrapper::{getenv, setenv, xfopen_read};
use crate::wt_status::require_clean_work_tree;

const USAGE: &[&str] = &["git pull [<options>] [<repository> [<refspec>...]]"];

/// An option that is handed on as it was given.
type Passed = RefCell<OptString>;
type PassedList = RefCell<Vec<Vec<u8>>>;

#[derive(Default)]
struct Pull {
    // Shared options
    verbosity: Cell<i32>,
    progress: Passed,
    recurse_submodules_cli: Cell<SubmoduleRecurseMode>,
    recurse_submodules: Cell<SubmoduleRecurseMode>,

    // Options passed to git-merge or git-rebase
    /// Unknown until the configuration has been read.
    rebase: Cell<Option<RebaseType>>,
    diffstat: Passed,
    log: Passed,
    signoff: Passed,
    squash: Passed,
    commit: Passed,
    edit: Passed,
    cleanup: Passed,
    ff: Passed,
    verify_signatures: Passed,
    verify: Passed,
    autostash: Cell<Option<bool>>,
    config_rebase_autostash: Cell<bool>,
    config_pull_autostash: Cell<Option<bool>>,
    skip_trust_check: Cell<bool>,
    strategies: PassedList,
    strategy_opts: PassedList,
    gpg_sign: Passed,
    allow_unrelated_histories: Cell<i32>,

    // Options passed to git-fetch
    all: Passed,
    append: Passed,
    upload_pack: Passed,
    force: Cell<i32>,
    tags: Passed,
    prune: Passed,
    max_children: Passed,
    dry_run: Cell<bool>,
    keep: Passed,
    depth: Passed,
    unshallow: Passed,
    update_shallow: Passed,
    refmap: Passed,
    ipv4: Passed,
    ipv6: Passed,
    show_forced_updates: Cell<Option<bool>>,
    set_upstream: Passed,
    fetch: PassedList,
}

/// Parses the value of `--rebase`. If value is a invalid value, reports it,
/// which is up to the caller.
fn parse_config_rebase(key: &[u8], value: Option<&[u8]>) -> Result<RebaseType, Vec<u8>> {
    match rebase_parse_value(value) {
        RebaseType::Invalid => Err(xstrfmt!("invalid value for '{}': '{}'", b(key), b(value.unwrap_or(b"(null)")))),
        value => Ok(value),
    }
}

fn parse_config_rebase_or_die(key: &[u8], value: Option<&[u8]>) -> RebaseType {
    parse_config_rebase(key, value).unwrap_or_else(|err| die!("{}", b(&err)))
}

/// Sets the GIT_REFLOG_ACTION environment variable to the concatenation of args.
fn set_reflog_message(args: &[Vec<u8>]) {
    setenv("GIT_REFLOG_ACTION", &args.join(&b' '));
}

/// If pull.ff is unset, returns None. If pull.ff is "true", returns "--ff". If
/// pull.ff is "false", returns "--no-ff". If pull.ff is "only", returns
/// "--ff-only". Otherwise, if pull.ff is set to an invalid value, die with an
/// error.
fn config_get_ff() -> OptString {
    let value = the_repository().config_get_value("pull.ff")?;
    let option = match git_parse_maybe_bool(value.as_deref()) {
        Some(false) => "--no-ff",
        Some(true) => "--ff",
        None => match value.as_deref() {
            Some(b"only") => "--ff-only",
            value => die!("invalid value for '{}': '{}'", "pull.ff", b(value.unwrap_or_default())),
        },
    };
    Some(option.into())
}

/// Returns the default configured value for `--rebase`. It first looks for the
/// value of "branch.$curr_branch.rebase", where $curr_branch is the current
/// branch, and if HEAD is detached or the configuration key does not exist,
/// looks for the value of "pull.rebase".
fn config_get_rebase() -> Option<RebaseType> {
    let repo = the_repository();
    if let Some(curr_branch) = branch_get(Some(b"HEAD"))
        && let key = xstrfmt!("branch.{}.rebase", b(&curr_branch.name))
        && let Some(value) = repo.config_get_value(&key)
    {
        return Some(parse_config_rebase_or_die(&key, value.as_deref()));
    }
    let value = repo.config_get_value("pull.rebase")?;
    Some(parse_config_rebase_or_die(b"pull.rebase", value.as_deref()))
}

/// Appends merge candidates from FETCH_HEAD that are not marked not-for-merge.
fn get_merge_heads() -> Vec<ObjectId> {
    let repo = the_repository();
    let mut fp = xfopen_read(git_path_fetch_head(repo));
    let mut merge_heads = Vec::new();
    let mut line = Vec::new();
    while strbuf::getline_lf(&mut line, &mut fp) {
        // An invalid line does not start with an object ID.
        if let Some((oid, rest)) = parse_oid_hex(&line, repo.hash_algo())
            && !rest.starts_with(b"\tnot-for-merge\t")
        {
            merge_heads.push(oid);
        }
    }
    merge_heads
}

/// Derives the remote-tracking branch from the remote and refspec.
///
/// FIXME: The current implementation assumes the default mapping of
/// `refs/heads/<branch_name>` to `refs/remotes/<remote_name>/<branch_name>`.
fn get_tracking_branch(remote: &[u8], refspec: &[u8]) -> Option<Vec<u8>> {
    let Some(spec) = RefspecItem::parse_fetch(refspec, the_repository().hash_algo()) else {
        die!("invalid refspec '{}'", b(refspec));
    };
    let src = spec.src.as_deref().unwrap_or_default();
    let src = if src.is_empty() || src == b"HEAD" {
        b"HEAD"
    } else if let Some(branch) = src.strip_prefix(b"heads/").or_else(|| src.strip_prefix(b"refs/heads/")) {
        branch
    } else if [&b"refs/"[..], b"tags/", b"remotes/"].iter().any(|prefix| src.starts_with(prefix)) {
        b""
    } else {
        src
    };
    if src.is_empty() {
        None
    } else if remote == b"." {
        Some(xstrfmt!("refs/heads/{}", b(src)))
    } else {
        Some(xstrfmt!("refs/remotes/{}/{}", b(remote), b(src)))
    }
}

/// Returns remote's upstream branch for the current branch. If remote is None,
/// the current branch's configured default remote is used. Returns None if
/// `remote` does not name a valid remote, HEAD does not point to a branch,
/// remote is not the branch's configured remote or the branch does not have any
/// configured upstream branch.
fn get_upstream_branch(remote: Option<&[u8]>) -> Option<Vec<u8>> {
    let remote = remote_get(remote)?;
    let curr_branch = branch_get(Some(b"HEAD"))?;
    if remote_for_branch(Some(curr_branch)).0 != remote.name {
        return None;
    }
    branch_get_upstream(Some(curr_branch)).ok()
}

/// Given the repo and refspec, finds the point at which the current branch
/// forked from its remote-tracking branch.
fn get_rebase_fork_point(repo: Option<&[u8]>, refspec: Option<&[u8]>) -> Option<ObjectId> {
    let curr_branch = branch_get(Some(b"HEAD"))?;
    let remote_branch = match refspec {
        Some(refspec) => get_tracking_branch(repo.unwrap_or_default(), refspec),
        None => get_upstream_branch(repo),
    }?;

    let mut cp = ChildProcess { no_stdin: true, no_stderr: true, git_cmd: true, ..Default::default() };
    cp.args(["merge-base", "--fork-point"]).arg(&remote_branch).arg(curr_branch.name);
    let mut out = Vec::new();
    if capture_command(&mut cp, &mut out, 64) != 0 {
        return None;
    }
    get_oid_hex(&out, the_repository().hash_algo())
}

/// The octopus merge base of curr_head, merge_head and fork_point.
fn get_octopus_merge_base(
    curr_head: &ObjectId,
    merge_head: &ObjectId,
    fork_point: Option<&ObjectId>,
) -> Option<ObjectId> {
    let commits: Vec<_> = fork_point
        .into_iter()
        .chain([merge_head, curr_head])
        .filter_map(|oid| lookup_commit_reference(the_repository(), oid))
        .collect();
    let Some(bases) = get_octopus_merge_bases(&commits) else { exit(128) };
    reduce_heads(&bases).first().map(|commit| commit.object.oid)
}

/// Given the current HEAD oid, the merge head returned from git-fetch and the
/// fork point calculated by [`get_rebase_fork_point`], computes the
/// `<upstream>` argument to use for the upcoming git-rebase invocation;
/// `<newbase>` is the merge head.
fn get_rebase_upstream(curr_head: &ObjectId, merge_head: &ObjectId, fork_point: Option<ObjectId>) -> ObjectId {
    let merge_base = get_octopus_merge_base(curr_head, merge_head, fork_point.as_ref());
    fork_point.filter(|fork_point| merge_base != Some(*fork_point)).unwrap_or(*merge_head)
}

fn get_can_ff(orig_head: &ObjectId, merge_heads: &[ObjectId]) -> bool {
    let repo = the_repository();
    let [orig_merge_head] = merge_heads else { return false };
    let Some(head) = lookup_commit_reference(repo, orig_head) else { return false };
    let Some(merge_head) = lookup_commit_reference(repo, orig_merge_head) else { return false };
    repo_is_descendant_of(repo, merge_head, &[head]).unwrap_or_else(|| exit(128))
}

/// Is orig_head a descendant of _all_ merge_heads?
/// Unfortunately is_descendant_of() cannot be used as it asks
/// if orig_head is a descendant of at least one of them.
fn already_up_to_date(orig_head: &ObjectId, merge_heads: &[ObjectId]) -> bool {
    let repo = the_repository();
    let Some(ours) = lookup_commit_reference(repo, orig_head) else { return false };
    merge_heads.iter().all(|oid| {
        lookup_commit_reference(repo, oid)
            .is_some_and(|theirs| repo_is_descendant_of(repo, ours, &[theirs]).unwrap_or_else(|| exit(128)))
    })
}

fn show_advice_pull_non_ff() {
    advise!(
        "You have divergent branches and need to specify how to reconcile them.\n\
         You can do so by running one of the following commands sometime before\n\
         your next pull:\n\
         \n\
         \x20 git config pull.rebase false  # merge\n\
         \x20 git config pull.rebase true   # rebase\n\
         \x20 git config pull.ff only       # fast-forward only\n\
         \n\
         You can replace \"git config\" with \"git config --global\" to set a default\n\
         preference for all repositories. You can also pass --rebase, --no-rebase,\n\
         or --ff-only on the command line to override the configured default per\n\
         invocation.\n"
    );
}

impl Pull {
    /// Read config variables.
    fn config(&self, var: &[u8], value: Option<&[u8]>) -> bool {
        match var {
            // run_rebase() also reads this option. The reason we handle it here is
            // that when pull.rebase is true, a fast-forward may occur without
            // invoking run_rebase(). We need to ensure that autostash is set even
            // in the fast-forward case.
            //
            // run_merge() handles merge.autostash, so we don't handle it here.
            b"rebase.autostash" => self.config_rebase_autostash.set(git_config_bool(var, value)),
            b"pull.autostash" => self.config_pull_autostash.set(Some(git_config_bool(var, value))),
            b"submodule.recurse" => self.recurse_submodules.set(if git_config_bool(var, value) {
                SubmoduleRecurseMode::On
            } else {
                SubmoduleRecurseMode::Off
            }),
            b"gpg.mintrustlevel" => {
                self.skip_trust_check.set(true);
                return false;
            }
            _ => return false,
        }
        true
    }

    /// Whether to rebase, once this is known.
    fn rebases(&self) -> bool {
        self.rebase.get().is_some_and(|rebase| rebase != RebaseType::False)
    }

    fn ff_only(&self) -> bool {
        self.ff.borrow().as_deref() == Some(b"--ff-only")
    }

    fn recurses(&self) -> bool {
        matches!(self.recurse_submodules.get(), SubmoduleRecurseMode::On | SubmoduleRecurseMode::OnDemand)
    }

    /// Pushes "-q" or "-v" switches to match the verbosity level.
    fn push_verbosity(&self, cmd: &mut ChildProcess) {
        let verbosity = self.verbosity.get();
        let switch = if verbosity < 0 { "-q" } else { "-v" };
        cmd.args((0..verbosity.unsigned_abs()).map(|_| switch));
    }

    /// Dies with the appropriate reason for why there are no merge candidates:
    ///
    /// 1. We fetched from a specific remote, and a refspec was given, but it ended
    ///    up not fetching anything. This is usually because the user provided a
    ///    wildcard refspec which had no matches on the remote end.
    ///
    /// 2. We fetched from a non-default remote, but didn't specify a branch to
    ///    merge. We can't use the configured one because it applies to the default
    ///    remote, thus the user must specify the branches to merge.
    ///
    /// 3. We fetched from the branch's or repo's default remote, but:
    ///
    ///    a. We are not on a branch, so there will never be a configured branch to
    ///    merge with.
    ///
    ///    b. We are on a branch, but there is no configured branch to merge with.
    ///
    /// 4. We fetched from the branch's or repo's default remote, but the configured
    ///    branch to merge didn't get fetched. (Either it doesn't exist, or wasn't
    ///    part of the configured fetch refspec.)
    fn die_no_merge_candidates(&self, repo: Option<&[u8]>, has_refspecs: bool) -> ! {
        let specify_branch = || {
            if self.rebases() {
                eprintf!("{}\n", tr!("Please specify which branch you want to rebase against."));
            } else {
                eprintf!("{}\n", tr!("Please specify which branch you want to merge with."));
            }
            eprintf!("{}\n", tr!("See git-pull(1) for details."));
            eprintf!("\n    git pull {} {}\n\n", tr!("<remote>"), tr!("<branch>"));
        };
        let curr_branch = branch_get(Some(b"HEAD"));

        if has_refspecs {
            if self.rebases() {
                eprintf!(
                    "{}\n",
                    tr!("There is no candidate for rebasing against among the refs that you just fetched.")
                );
            } else {
                eprintf!("{}\n", tr!("There are no candidates for merging among the refs that you just fetched."));
            }
            eprintf!(
                "{}\n",
                tr!("Generally this means that you provided a wildcard refspec which had no\n\
                 matches on the remote end.")
            );
            exit(1);
        }
        let Some(curr_branch) = curr_branch else {
            eprintf!("{}\n", tr!("You are not currently on a branch."));
            specify_branch();
            exit(1);
        };
        if let Some(repo) = repo
            && curr_branch.remote_name.borrow().as_deref() != Some(repo)
        {
            eprintf!(
                "{}\n",
                tr!(
                    "You asked to pull from the remote '{}', but did not specify\n\
                 a branch. Because this is not the default configured remote\n\
                 for your current branch, you must specify a branch on the command line.",
                    b(repo)
                )
            );
        } else if let Some(merge) = curr_branch.merge.borrow().first() {
            eprintf!(
                "{}\n",
                tr!(
                    "Your configuration specifies to merge with the ref '{}'\n\
                 from the remote, but no such ref was fetched.",
                    b(merge.src.as_deref().unwrap_or_default())
                )
            );
        } else {
            // Name the remote if the repository only has one.
            let mut remotes = Vec::new();
            for_each_remote(&mut |remote| {
                remotes.push(remote.name);
                0
            });
            let placeholder = tr!("<remote>");
            let remote_name = if let [remote] = remotes[..] { remote } else { &placeholder.0 };

            eprintf!("{}\n", tr!("There is no tracking information for the current branch."));
            specify_branch();
            let line = tr!("If you wish to set tracking information for this branch you can do so with:");
            eprintf!("{}\n", line);
            eprintf!(
                "\n    git branch --set-upstream-to={}/{} {}\n\n",
                b(remote_name),
                tr!("<branch>"),
                b(&curr_branch.name)
            );
        }
        exit(1);
    }

    /// Runs git-fetch, returning its exit status. `args` are the repository and
    /// refspecs to fetch, if they are provided.
    fn run_fetch(&self, args: &[Vec<u8>]) -> i32 {
        let mut cmd = ChildProcess { git_cmd: true, close_odb: Some(the_repository()), ..Default::default() };
        cmd.args(["fetch", "--update-head-ok"]);

        // Shared options
        self.push_verbosity(&mut cmd);
        cmd.args(&*self.progress.borrow());

        // Options passed to git-fetch
        for option in [&self.all, &self.append, &self.upload_pack] {
            cmd.args(&*option.borrow());
        }
        cmd.args((0..self.force.get()).map(|_| "-f"));
        for option in [&self.tags, &self.prune] {
            cmd.args(&*option.borrow());
        }
        match self.recurse_submodules_cli.get() {
            SubmoduleRecurseMode::Default => {}
            SubmoduleRecurseMode::On => _ = cmd.arg("--recurse-submodules=on"),
            SubmoduleRecurseMode::Off => _ = cmd.arg("--recurse-submodules=no"),
            SubmoduleRecurseMode::OnDemand => _ = cmd.arg("--recurse-submodules=on-demand"),
            _ => BUG!("submodule recursion option not understood"),
        }
        cmd.args(&*self.max_children.borrow());
        if self.dry_run.get() {
            cmd.arg("--dry-run");
        }
        let passed = [&self.keep, &self.depth, &self.unshallow, &self.update_shallow, &self.refmap, &self.ipv4];
        for option in passed.into_iter().chain([&self.ipv6]) {
            cmd.args(&*option.borrow());
        }
        match self.show_forced_updates.get() {
            Some(true) => _ = cmd.arg("--show-forced-updates"),
            Some(false) => _ = cmd.arg("--no-show-forced-updates"),
            None => {}
        }
        cmd.args(&*self.set_upstream.borrow());
        cmd.args(&*self.fetch.borrow());
        cmd.args(args);
        run_command(&mut cmd)
    }

    /// "Pulls into void" by branching off merge_head.
    fn pull_into_void(&self, merge_head: &ObjectId, curr_head: &ObjectId) -> i32 {
        let repo = the_repository();
        if self.verify_signatures.borrow().is_some() {
            let Some(commit) = lookup_commit(repo, merge_head) else {
                die!("unable to access commit {}", merge_head);
            };
            verify_merge_signature(commit, self.verbosity.get(), !self.skip_trust_check.get());
        }

        // Two-way merge: we treat the index as based on an empty tree,
        // and try to fast-forward to HEAD. This ensures we will not lose
        // index/worktree changes that the user already made on the unborn
        // branch.
        if checkout_fast_forward(repo, repo.hash_algo().empty_tree(), merge_head, false) != 0 {
            return 1;
        }
        let refs = get_main_ref_store(repo);
        let updated = refs.update_ref(Some(b"initial pull"), b"HEAD", merge_head, Some(curr_head), 0, ActionOnErr::Die);
        i32::from(updated != 0)
    }

    fn update_submodules(&self, how: &str) -> i32 {
        let mut cp = ChildProcess { git_cmd: true, no_stdin: true, ..Default::default() };
        cp.args(["submodule", "update", "--recursive", how]);
        self.push_verbosity(&mut cp);
        run_command(&mut cp)
    }

    fn push_autostash(&self, cmd: &mut ChildProcess) {
        match self.autostash.get() {
            Some(false) => _ = cmd.arg("--no-autostash"),
            Some(true) => _ = cmd.arg("--autostash"),
            None => {}
        }
    }

    /// Runs git-merge, returning its exit status.
    fn run_merge(&self) -> i32 {
        let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
        cmd.arg("merge");

        // Shared options
        self.push_verbosity(&mut cmd);

        // Options passed to git-merge
        let passed = [&self.progress, &self.diffstat, &self.log, &self.signoff, &self.squash, &self.commit, &self.edit];
        for option in passed {
            cmd.args(&*option.borrow());
        }
        if let Some(cleanup) = &*self.cleanup.borrow() {
            cmd.arg(xstrfmt!("--cleanup={}", b(cleanup)));
        }
        for option in [&self.ff, &self.verify, &self.verify_signatures] {
            cmd.args(&*option.borrow());
        }
        cmd.args(&*self.strategies.borrow());
        cmd.args(&*self.strategy_opts.borrow());
        cmd.args(&*self.gpg_sign.borrow());
        self.push_autostash(&mut cmd);
        if self.allow_unrelated_histories.get() > 0 {
            cmd.arg("--allow-unrelated-histories");
        }
        cmd.arg("FETCH_HEAD");
        run_command(&mut cmd)
    }

    /// Runs git-rebase with the appropriate arguments and returns its exit status.
    fn run_rebase(&self, newbase: &ObjectId, upstream: &ObjectId) -> i32 {
        let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
        cmd.arg("rebase");

        // Shared options
        self.push_verbosity(&mut cmd);

        // Options passed to git-rebase
        match self.rebase.get() {
            Some(RebaseType::Merges) => _ = cmd.arg("--rebase-merges"),
            Some(RebaseType::Interactive) => _ = cmd.arg("--interactive"),
            _ => {}
        }
        cmd.args(&*self.diffstat.borrow());
        cmd.args(&*self.strategies.borrow());
        cmd.args(&*self.strategy_opts.borrow());
        cmd.args(&*self.gpg_sign.borrow());
        cmd.args(&*self.signoff.borrow());
        self.push_autostash(&mut cmd);
        if self.verify_signatures.borrow().as_deref() == Some(b"--verify-signatures") {
            warning!("ignoring --verify-signatures for rebase");
        }

        cmd.arg("--onto").arg(newbase.to_string()).arg(upstream.to_string());
        run_command(&mut cmd)
    }

    /// Without the part that both commands share, which is
    /// [`fetch_options`](Self::fetch_options).
    fn merge_options(&self) -> Vec<Opt<'_>> {
        let noarg = PARSE_OPT_NOARG;
        let mut options = Vec::from(opt_verbosity(&self.verbosity));
        options.extend([
            opt_passthru(0, "progress", &self.progress, "", "force progress reporting", noarg),
            opt_fetch_recurse_submodules(
                "recurse-submodules",
                &self.recurse_submodules_cli,
                "control for recursive fetching of submodules",
            )
            .flags(PARSE_OPT_OPTARG),
            // Options passed to git-merge or git-rebase
            opt_group("Options related to merging"),
            opt_callback(
                b'r',
                "rebase",
                "(false|true|merges|interactive)",
                "incorporate changes by rebasing rather than merging",
                |_, arg, unset| {
                    let value = match arg {
                        Some(arg) => parse_config_rebase(b"--rebase", Some(arg)),
                        None => Ok(if unset { RebaseType::False } else { RebaseType::True }),
                    };
                    match value {
                        Ok(value) => self.rebase.set(Some(value)),
                        Err(err) => return error!("{}", b(&err)),
                    }
                    0
                },
            )
            .flags(PARSE_OPT_OPTARG),
            opt_passthru(
                b'n',
                "",
                &self.diffstat,
                "",
                "do not show a diffstat at the end of the merge",
                noarg | PARSE_OPT_NONEG,
            ),
            opt_passthru(0, "stat", &self.diffstat, "", "show a diffstat at the end of the merge", noarg),
            opt_passthru(0, "summary", &self.diffstat, "", "(synonym to --stat)", noarg | PARSE_OPT_HIDDEN),
            opt_passthru(
                0,
                "compact-summary",
                &self.diffstat,
                "",
                "show a compact-summary at the end of the merge",
                noarg,
            ),
            opt_passthru(
                0,
                "log",
                &self.log,
                "n",
                "add (at most <n>) entries from shortlog to merge commit message",
                PARSE_OPT_OPTARG,
            ),
            opt_passthru(0, "signoff", &self.signoff, "", "add a Signed-off-by trailer", PARSE_OPT_OPTARG),
            opt_passthru(0, "squash", &self.squash, "", "create a single commit instead of doing a merge", noarg),
            opt_passthru(0, "commit", &self.commit, "", "perform a commit if the merge succeeds (default)", noarg),
            opt_passthru(0, "edit", &self.edit, "", "edit message before committing", noarg),
            opt_cleanup(&self.cleanup),
            opt_passthru(0, "ff", &self.ff, "", "allow fast-forward", noarg),
            opt_passthru(0, "ff-only", &self.ff, "", "abort if fast-forward is not possible", noarg | PARSE_OPT_NONEG),
            opt_passthru(0, "verify", &self.verify, "", "control use of pre-merge-commit and commit-msg hooks", noarg),
            opt_passthru(
                0,
                "verify-signatures",
                &self.verify_signatures,
                "",
                "verify that the named commit has a valid GPG signature",
                noarg,
            ),
            opt_bool(0, "autostash", &self.autostash, "automatically stash/stash pop before and after"),
            opt_passthru_argv(b's', "strategy", &self.strategies, "strategy", "merge strategy to use", 0),
            opt_passthru_argv(
                b'X',
                "strategy-option",
                &self.strategy_opts,
                "option=value",
                "option for selected merge strategy",
                0,
            ),
            opt_passthru(b'S', "gpg-sign", &self.gpg_sign, "key-id", "GPG sign commit", PARSE_OPT_OPTARG),
            opt_set_int(
                0,
                "allow-unrelated-histories",
                &self.allow_unrelated_histories,
                "allow merging unrelated histories",
                1,
            ),
        ]);
        options
    }

    /// Options passed to git-fetch
    fn fetch_options(&self) -> Vec<Opt<'_>> {
        let noarg = PARSE_OPT_NOARG;
        vec![
            opt_group("Options related to fetching"),
            opt_passthru(0, "all", &self.all, "", "fetch from all remotes", noarg),
            opt_passthru(b'a', "append", &self.append, "", "append to .git/FETCH_HEAD instead of overwriting", noarg),
            opt_passthru(0, "upload-pack", &self.upload_pack, "path", "path to upload pack on remote end", 0),
            opt_force(&self.force, "force overwrite of local branch", 0),
            opt_passthru(b't', "tags", &self.tags, "", "fetch all tags and associated objects", noarg),
            opt_passthru(b'p', "prune", &self.prune, "", "prune remote-tracking branches no longer on remote", noarg),
            opt_passthru(
                b'j',
                "jobs",
                &self.max_children,
                "n",
                "number of submodules pulled in parallel",
                PARSE_OPT_OPTARG,
            ),
            opt_bool(0, "dry-run", &self.dry_run, "dry run"),
            opt_passthru(b'k', "keep", &self.keep, "", "keep downloaded pack", noarg),
            opt_passthru(0, "depth", &self.depth, "depth", "deepen history of shallow clone", 0),
            opt_passthru_argv(
                0,
                "shallow-since",
                &self.fetch,
                "time",
                "deepen history of shallow repository based on time",
                0,
            ),
            opt_passthru_argv(
                0,
                "shallow-exclude",
                &self.fetch,
                "ref",
                "deepen history of shallow clone, excluding ref",
                0,
            ),
            opt_passthru_argv(0, "deepen", &self.fetch, "n", "deepen history of shallow clone", 0),
            opt_passthru(
                0,
                "unshallow",
                &self.unshallow,
                "",
                "convert to a complete repository",
                PARSE_OPT_NONEG | noarg,
            ),
            opt_passthru(0, "update-shallow", &self.update_shallow, "", "accept refs that update .git/shallow", noarg),
            opt_passthru(0, "refmap", &self.refmap, "refmap", "specify fetch refmap", PARSE_OPT_NONEG),
            opt_passthru_argv(b'o', "server-option", &self.fetch, "server-specific", "option to transmit", 0),
            opt_passthru(b'4', "ipv4", &self.ipv4, "", "use IPv4 addresses only", noarg),
            opt_passthru(b'6', "ipv6", &self.ipv6, "", "use IPv6 addresses only", noarg),
            opt_passthru_argv(
                0,
                "negotiation-restrict",
                &self.fetch,
                "revision",
                "report that we have only objects reachable from this object",
                0,
            ),
            opt_alias(0, "negotiation-tip", "negotiation-restrict"),
            opt_passthru_argv(
                0,
                "negotiation-include",
                &self.fetch,
                "revision",
                "ensure this ref is always sent as a negotiation have",
                0,
            ),
            opt_bool(
                0,
                "show-forced-updates",
                &self.show_forced_updates,
                "check for forced-updates on all updated branches",
            ),
            opt_passthru(0, "set-upstream", &self.set_upstream, "", "set upstream for git pull/fetch", noarg),
        ]
    }

    /// Completes the options with the configuration.
    /// Returns whether nobody said if to rebase.
    fn configure(&self) -> bool {
        if self.autostash.get().is_none() {
            self.autostash.set(self.config_pull_autostash.get());
        }
        if self.recurse_submodules_cli.get() != SubmoduleRecurseMode::Default {
            self.recurse_submodules.set(self.recurse_submodules_cli.get());
        }
        if let Some(cleanup) = self.cleanup.borrow().as_deref() {
            // this only checks the validity of cleanup; we don't need
            // a valid value for use_editor
            get_cleanup_mode(Some(cleanup), false);
        }

        if self.ff.borrow().is_none() {
            *self.ff.borrow_mut() = config_get_ff();
            // A subtle point: ff was set on the line above via
            // reading from config.  rebase, in contrast, is set
            // before this point via command line options.  The setting
            // of rebase via reading from config (using
            // config_get_rebase()) does not happen until later.  We
            // are relying on the next if-condition happening before
            // the config_get_rebase() call so that an explicit
            // "--rebase" can override a config setting of
            // pull.ff=only.
            if self.rebase.get().is_some() && self.ff_only() {
                *self.ff.borrow_mut() = Some(b"--ff".to_vec());
            }
        }

        if self.rebase.get().is_some() {
            return false;
        }
        let configured = config_get_rebase();
        self.rebase.set(Some(configured.unwrap_or(RebaseType::False)));
        configured.is_none()
    }
}

pub fn cmd_pull(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    let pull = Pull::default();
    if getenv("GIT_REFLOG_ACTION").is_none() {
        set_reflog_message(&args);
    }

    repo_config(Some(r), &mut |var, value, kvi| {
        if pull.config(var, value) { 0 } else { git_default_config(var, value, kvi) }
    });
    if r.has_git_dir() {
        r.settings_mut().command_requires_full_index = false;
    }

    let mut options = pull.merge_options();
    options.extend(pull.fetch_options());
    parse_options(&mut args, prefix, &options, USAGE, 0);
    drop(options);

    let rebase_unspecified = pull.configure();
    let repo = args.first().map(Vec::as_slice);
    let refspec = args.get(1).map(Vec::as_slice);

    if r.read_index_unmerged() != 0 {
        die_resolve_conflict("pull");
    }
    if file_exists(git_path_merge_head(r)) {
        die_conclude_merge();
    }

    let orig_head = repo_get_oid(r, b"HEAD");
    let mut rebase_fork_point = None;
    if pull.rebases() {
        if pull.autostash.get().is_none() {
            pull.autostash.set(Some(pull.config_rebase_autostash.get()));
        }
        if orig_head.is_none() && !r.index().is_unborn() {
            die!("Updating an unborn branch with changes added to the index.");
        }
        if pull.autostash.get() == Some(false) {
            require_clean_work_tree(r, tr!("pull with rebase"), Some(tr!("Please commit or stash them.")), true, false);
        }
        rebase_fork_point = get_rebase_fork_point(repo, refspec).filter(|oid| !oid.is_null());
    }

    if pull.run_fetch(&args) != 0 {
        return 1;
    }
    if pull.dry_run.get() {
        return 0;
    }

    let curr_head = repo_get_oid(r, b"HEAD");
    if let (Some(orig_head), Some(curr_head)) = (&orig_head, &curr_head)
        && orig_head != curr_head
    {
        // The fetch involved updating the current branch.
        //
        // The working tree and the index file are still based on
        // orig_head commit, but we are merging into curr_head.
        // Update the working tree to match curr_head.
        warning!(
            "fetch updated the current branch head.\n\
             fast-forwarding your working tree from\n\
             commit {}.",
            orig_head
        );
        if checkout_fast_forward(r, orig_head, curr_head, false) != 0 {
            die!(
                "Cannot fast-forward your working tree.\n\
                 After making sure that you saved anything precious from\n\
                 $ git diff {}\n\
                 output, run\n\
                 $ git reset --hard\n\
                 to recover.",
                orig_head
            );
        }
    }
    let curr_head = curr_head.unwrap_or_else(|| r.hash_algo().null_oid());

    let merge_heads = get_merge_heads();
    let Some(merge_head) = merge_heads.first() else { pull.die_no_merge_candidates(repo, refspec.is_some()) };

    let Some(orig_head) = orig_head else {
        if merge_heads.len() > 1 {
            die!("Cannot merge multiple branches into empty head.");
        }
        return pull.pull_into_void(merge_head, &curr_head);
    };
    if merge_heads.len() > 1 {
        if pull.rebases() {
            die!("Cannot rebase onto multiple branches.");
        }
        if pull.ff_only() {
            die!("Cannot fast-forward to multiple branches.");
        }
    }

    let can_ff = get_can_ff(&orig_head, &merge_heads);
    let divergent = !can_ff && !already_up_to_date(&orig_head, &merge_heads);

    // ff-only takes precedence over rebase
    if pull.ff_only() {
        if divergent {
            die_ff_impossible();
        }
        pull.rebase.set(Some(RebaseType::False));
    }
    // If no action specified and we can't fast forward, then warn.
    if pull.ff.borrow().is_none() && rebase_unspecified && divergent {
        show_advice_pull_non_ff();
        die!("Need to specify how to reconcile divergent branches.");
    }

    let rebases = pull.rebases();
    let mut ret = if rebases {
        let upstream = get_rebase_upstream(&curr_head, merge_head, rebase_fork_point);
        if pull.recurses() && submodule_touches_in_range(r, &upstream, &curr_head) {
            die!("cannot rebase with locally recorded submodule modifications");
        }
        if can_ff {
            // we can fast-forward this without invoking rebase
            *pull.ff.borrow_mut() = Some(b"--ff-only".to_vec());
            pull.run_merge()
        } else {
            pull.run_rebase(merge_head, &upstream)
        }
    } else {
        pull.run_merge()
    };
    if ret == 0 && pull.recurses() {
        ret = pull.update_submodules(if rebases { "--rebase" } else { "--checkout" });
    }
    ret
}
