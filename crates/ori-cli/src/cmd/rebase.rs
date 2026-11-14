use std::fs;
use std::process::Command;

use ori_core::commit::head_branch;
use ori_core::config::{Config, write_lockfile};
use ori_core::ident::{Identity, IdentityRole, build_identity};
use ori_core::merge::{self, MergeOptions};
use ori_core::object::typed::Commit;
use ori_core::refs::{ExpectedValue, RefChange, RefValue};
use ori_core::repo::Repository;
use ori_core::sequencer::{SequencerState, StateLayout, TodoAction, TodoItem, TodoList};
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs, ParsedOption};

pub(super) const USAGE: &str = "usage: git rebase [-i] [options] [--exec <cmd>] [--onto <newbase> | --keep-base] [<upstream> [<branch>]]\n   or: git rebase [-i] [options] [--exec <cmd>] [--onto <newbase>] --root [<branch>]\n   or: git rebase --continue | --abort | --skip | --edit-todo";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(
        None,
        "onto",
        "revision",
        true,
        "rebase onto given branch instead of upstream",
    ),
    Opt::boolean(
        None,
        "keep-base",
        true,
        "use the merge-base of upstream and branch as the current base",
    ),
    Opt::boolean(None, "no-verify", false, "allow pre-rebase hook to run"),
    Opt::boolean(None, "verify", false, "opposite of --no-verify"),
    Opt::boolean(Some('q'), "quiet", true, "be quiet. implies --no-stat"),
    Opt::boolean(
        Some('v'),
        "verbose",
        true,
        "display a diffstat of what changed upstream",
    ),
    Opt::boolean(
        Some('n'),
        "no-stat",
        false,
        "do not show diffstat of what changed upstream",
    ),
    Opt::boolean(None, "stat", false, "opposite of --no-stat"),
    Opt::string_list(None, "trailer", "trailer", true, "add custom trailer(s)"),
    Opt::boolean(
        None,
        "signoff",
        true,
        "add a Signed-off-by trailer to each commit",
    ),
    Opt::boolean(
        None,
        "committer-date-is-author-date",
        true,
        "make committer date match author date",
    ),
    Opt::boolean(
        None,
        "reset-author-date",
        true,
        "ignore author date and use current date",
    ),
    Opt::boolean(
        None,
        "ignore-date",
        false,
        "ignore author date and use current date",
    ),
    Opt::new(
        Some('C'),
        None,
        OptionKind::Integer {
            unit_suffixes: false,
        },
        false,
        Some("n"),
        "passed to 'git apply'",
    ),
    Opt::boolean(
        None,
        "ignore-whitespace",
        true,
        "ignore changes in whitespace",
    ),
    Opt::string(None, "whitespace", "action", false, "passed to 'git apply'").hidden(),
    Opt::boolean(None, "keep-empty", true, "keep commits that start empty"),
    Opt::boolean(
        Some('f'),
        "force-rebase",
        true,
        "cherry-pick all commits, even if unchanged",
    ),
    Opt::boolean(
        None,
        "no-ff",
        false,
        "cherry-pick all commits, even if unchanged",
    ),
    Opt::boolean(None, "ff", false, "opposite of --no-ff"),
    Opt::boolean(None, "continue", false, "continue"),
    Opt::boolean(None, "skip", false, "skip current patch and continue"),
    Opt::boolean(
        None,
        "abort",
        false,
        "abort and check out the original branch",
    ),
    Opt::boolean(None, "quit", false, "abort but keep HEAD where it is"),
    Opt::boolean(
        None,
        "edit-todo",
        false,
        "edit the todo list during an interactive rebase",
    ),
    Opt::boolean(
        None,
        "show-current-patch",
        false,
        "show the patch file being applied or merged",
    ),
    Opt::boolean(None, "apply", false, "use apply strategies to rebase"),
    Opt::boolean(
        Some('m'),
        "merge",
        false,
        "use merging strategies to rebase",
    ),
    Opt::boolean(
        Some('i'),
        "interactive",
        false,
        "let the user edit the list of commits to rebase",
    ),
    Opt::boolean(
        None,
        "rerere-autoupdate",
        true,
        "update the index with reused conflict resolution if possible",
    ),
    Opt::string(
        None,
        "empty",
        "drop|keep|stop",
        false,
        "how to handle commits that become empty",
    ),
    Opt::boolean(
        None,
        "autosquash",
        true,
        "move commits that begin with squash!/fixup! under -i",
    ),
    Opt::boolean(
        None,
        "update-refs",
        true,
        "update branches that point to commits being rebased",
    ),
    Opt::optional(Some('S'), "gpg-sign", "key-id", true, "GPG-sign commits"),
    Opt::boolean(
        None,
        "autostash",
        true,
        "automatically stash/stash pop before and after",
    ),
    Opt::string_list(
        Some('x'),
        "exec",
        "exec",
        true,
        "add exec lines after each commit of the editable list",
    ),
    Opt::optional(
        Some('r'),
        "rebase-merges",
        "mode",
        true,
        "try to rebase merges instead of skipping them",
    ),
    Opt::boolean(
        None,
        "fork-point",
        true,
        "use 'merge-base --fork-point' to refine upstream",
    ),
    Opt::string(
        Some('s'),
        "strategy",
        "strategy",
        true,
        "use the given merge strategy",
    ),
    Opt::string_list(
        Some('X'),
        "strategy-option",
        "option",
        true,
        "pass the argument through to the strategy",
    ),
    Opt::boolean(
        None,
        "root",
        true,
        "rebase all reachable commits up to the root(s)",
    ),
    Opt::boolean(
        None,
        "reschedule-failed-exec",
        true,
        "automatically re-schedule any `exec` that fails",
    ),
    Opt::boolean(
        None,
        "reapply-cherry-picks",
        true,
        "apply all changes, even those already present upstream",
    ),
];

pub fn run(args: ParsedArgs) -> Result<()> {
    if args.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let is_control_operation = ["continue", "skip", "abort", "quit", "edit-todo"]
        .iter()
        .any(|name| args.is_set(name));
    if is_control_operation || args.is_set("apply") || args.value("whitespace").is_some() {
        return run_rebase(args, &repo);
    }
    let config = Config::read_all(Some(&repo))?;
    let autostash = args.boolean("autostash").unwrap_or_else(|| {
        config
            .value("rebase.autostash")
            .is_some_and(ori_core::config::is_true)
    });
    if !autostash {
        return run_rebase(args, &repo);
    }
    let status = repo.status_snapshot("all", false)?;
    let dirty = status
        .items
        .iter()
        .any(|item| !item.untracked && (item.index_status != ' ' || item.worktree_status != ' '));
    if !dirty {
        return run_rebase(args, &repo);
    }
    let mut stash_args = ParsedArgs::default();
    stash_args.options.push(ParsedOption {
        name: "message".to_owned(),
        value: Some("autostash".into()),
        negated: false,
    });
    let (stash, _) = super::stash::create_stash(&repo, &stash_args, false)?;
    println!("Created autostash: {}", short_oid(stash));
    let head = repo.resolve_ref("HEAD")?;
    super::dispatch(
        "reset",
        &["--hard".into(), "--quiet".into(), head.to_hex().into()],
    )?;

    let result = run_rebase(args, &repo);
    let defer_error =
        matches!(&result, Err(Error::Exit(_, message)) if message == "error: nothing to do\n");
    if let Err(error) = &result
        && !defer_error
    {
        let message = error.to_string();
        if !message.is_empty() {
            eprint!("{message}");
            if !message.ends_with('\n') {
                eprintln!();
            }
        }
    }
    match super::stash::apply_autostash(&repo, stash) {
        Ok(true) => eprintln!("Applied autostash."),
        Ok(false) => eprintln!(
            "Your local changes are stashed, however applying them\nresulted in conflicts.  You can either resolve the conflicts\nand then discard the stash with \"git stash drop\", or, if you\ndo not want to resolve them now, run \"git reset --hard\" and\napply the local changes later by running \"git stash pop\"."
        ),
        Err(error) => return Err(error),
    }
    if defer_error && let Err(error) = &result {
        let message = error.to_string();
        eprint!("{message}");
        if !message.ends_with('\n') {
            eprintln!();
        }
    }
    match result {
        Ok(()) => Ok(()),
        Err(error) => Err(Error::Exit(error.exit_code(), String::new())),
    }
}

fn validate_apply_context_options(args: &ParsedArgs, repo: &Repository) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let rebase_merges = args.boolean("rebase-merges").unwrap_or_else(|| {
        config
            .value("rebase.rebaseMerges")
            .is_some_and(ori_core::config::is_true)
    });
    let update_refs = args.boolean("update-refs").unwrap_or_else(|| {
        config
            .value("rebase.updateRefs")
            .is_some_and(ori_core::config::is_true)
    });
    let incompatible = [
        (args.is_set("merge"), "--merge"),
        (args.value("strategy").is_some(), "--strategy"),
        (
            !args.values("strategy-option").is_empty(),
            "--strategy-option",
        ),
        (args.is_set("autosquash"), "--autosquash"),
        (args.is_set("keep-empty"), "--keep-empty"),
        (args.is_set("interactive"), "--interactive"),
        (!args.values("exec").is_empty(), "--exec"),
        (args.boolean("keep-empty") == Some(false), "--no-keep-empty"),
        (args.value("empty").is_some(), "--empty"),
        (
            args.boolean("reapply-cherry-picks").is_some(),
            "--reapply-cherry-picks",
        ),
        (rebase_merges, "--rebase-merges; use --no-rebase-merges"),
        (update_refs, "--update-refs; use --no-update-refs"),
    ];
    if let Some((_, option)) = incompatible.iter().find(|(set, _)| *set) {
        return Err(Error::fatal(format!(
            "--apply is incompatible with {option}"
        )));
    }
    Ok(())
}

fn run_rebase(args: ParsedArgs, repo: &Repository) -> Result<()> {
    if args.is_set("apply")
        && fs::metadata(repo.git_dir.join("rebased-patches"))
            .is_ok_and(|metadata| metadata.permissions().readonly())
    {
        return Err(Error::fatal("cannot write rebase patches file"));
    }
    let mode_count = ["continue", "skip", "abort", "quit", "edit-todo"]
        .iter()
        .filter(|n| args.is_set(n))
        .count();
    if mode_count > 1 {
        return Err(Error::Usage(format!("{USAGE}\n")));
    }
    if args.is_set("continue") {
        return continue_rebase(repo);
    }
    if args.is_set("skip") {
        return skip_rebase(repo);
    }
    if args.is_set("abort") {
        return abort_rebase(repo);
    }
    if args.is_set("quit") {
        return quit_rebase(repo);
    }
    if args.is_set("edit-todo") {
        return edit_todo(repo);
    }
    if args.value("C").is_some() {
        validate_apply_context_options(&args, repo)?;
    }
    for command in args.values("exec") {
        let command = command.to_string_lossy();
        if command.trim().is_empty() {
            return Err(Error::fatal("empty exec command"));
        }
        if command.contains('\n') || command.contains('\r') {
            return Err(Error::fatal("exec commands cannot contain newlines"));
        }
    }
    if let Some(strategy) = args.value("strategy")
        && !matches!(strategy.to_string_lossy().as_ref(), "ort" | "recursive")
    {
        return Err(Error::fatal(format!(
            "unknown strategy '{}': not supported by ori",
            strategy.to_string_lossy()
        )));
    }
    let mut strategy_validation = MergeOptions::default();
    for option in args.values("strategy-option") {
        strategy_validation.apply_strategy_option(&option.to_string_lossy())?;
    }
    if args.value("whitespace").is_some() {
        return Err(Error::fatal(
            "the apply rebase backend is not supported by this build",
        ));
    }
    if args.is_set("show-current-patch") {
        let current = fs::read_to_string(repo.git_dir.join("REBASE_HEAD"))
            .map_err(|_| Error::fatal("no rebase in progress"))?;
        let oid = ObjectId::from_hex(repo.hash, current.trim())?;
        let patch = ori_core::sequencer::commit_patch(repo, oid)?;
        use std::io::Write;
        std::io::stdout().lock().write_all(&patch)?;
        return Ok(());
    }
    if repo.git_dir.join("rebase-merge").exists() || repo.git_dir.join("rebase-apply").exists() {
        return Err(Error::fatal("A rebase is already in progress."));
    }
    let autostash_enabled = match args.boolean("autostash") {
        Some(enabled) => enabled,
        None => Config::read_all(Some(repo))?
            .value("rebase.autostash")
            .is_some_and(ori_core::config::is_true),
    };
    if !autostash_enabled {
        let status = repo.status_snapshot("all", false)?;
        if status.items.iter().any(|item| {
            !item.untracked && (item.index_status != ' ' || item.worktree_status != ' ')
        }) {
            return Err(Error::Exit(1, "error: cannot rebase: You have unstaged changes.\nerror: Please commit or stash them.\n".to_owned()));
        }
    }
    let config = Config::read_all(Some(repo))?;
    if args.is_set("interactive")
        && let Some(format) = config.value("rebase.instructionFormat")
        && !format.is_empty()
        && !format.contains('%')
        && super::history_commands::resolve_pretty_format(repo, format).is_err()
    {
        return Err(Error::fatal(format!("invalid --pretty format: # {format}")));
    }
    let invocation_head = repo.resolve_ref("HEAD")?;
    let invocation_upstream = if args.is_set("root") {
        None
    } else {
        args.arguments
            .first()
            .and_then(|arg| arg.to_str())
            .map(|upstream| resolve_rebase_revision(repo, upstream, invocation_head))
            .transpose()?
    };
    let invocation_onto = args
        .value("onto")
        .map(|value| resolve_rebase_revision(repo, &value.to_string_lossy(), invocation_head))
        .transpose()?;
    let mut head = invocation_head;
    let mut branch = head_branch(repo).unwrap_or_else(|| "detached HEAD".into());
    if !args.is_set("root")
        && let Some(branch_arg) = args.arguments.get(1).and_then(|arg| arg.to_str())
    {
        let branch_ref = if let Some(name) = branch_arg.strip_prefix("refs/heads/") {
            let full_name = format!("refs/heads/{name}");
            repo.ref_exists(&full_name)?.then_some(full_name)
        } else if branch_arg.starts_with("refs/") {
            None
        } else {
            let full_name = format!("refs/heads/{branch_arg}");
            repo.ref_exists(&full_name)?.then_some(full_name)
        };
        let branch_name = branch_ref
            .as_deref()
            .and_then(|name| name.strip_prefix("refs/heads/"));
        let branch_head = resolve(repo, branch_arg)?;
        let current_branch = head_branch(repo);
        if head != branch_head || current_branch.as_deref() != branch_name {
            let current_tree = ori_core::revision::read_commit(repo, head)?.tree;
            let branch_tree = ori_core::revision::read_commit(repo, branch_head)?.tree;
            if current_tree != branch_tree {
                let result = merge::merge_tree_ids(
                    repo,
                    current_tree,
                    current_tree,
                    branch_tree,
                    &MergeOptions {
                        allow_unrelated_histories: true,
                        ..MergeOptions::default()
                    },
                )?;
                apply_rebase_result(repo, &result)?;
            }
            if let Some(branch_ref) = &branch_ref {
                repo.set_symbolic_head(branch_ref)?;
            } else {
                repo.set_detached_head(branch_head)?;
            }
        }
        head = branch_head;
        branch = branch_name.unwrap_or("detached HEAD").to_owned();
    }
    if args.is_set("root") && args.is_set("fork-point") {
        return Err(Error::fatal(
            "--root and --fork-point cannot be used together",
        ));
    }
    if args.is_set("keep-base") && (args.value("onto").is_some() || args.is_set("root")) {
        return Err(Error::fatal(
            "--keep-base and --onto/--root cannot be used together",
        ));
    }
    let (upstream, newbase, root, hook_upstream) = if args.is_set("root") {
        (
            None,
            args.value("onto")
                .map(|v| resolve_rebase_revision(repo, &v.to_string_lossy(), head))
                .transpose()?,
            true,
            None,
        )
    } else {
        let configured_upstream = if args.arguments.is_empty() && branch != "detached HEAD" {
            config
                .value(&format!("branch.{branch}.merge"))
                .map(str::to_owned)
        } else {
            None
        };
        let upstream_arg = args
            .arguments
            .first()
            .and_then(|s| s.to_str())
            .or(configured_upstream.as_deref())
            .ok_or_else(|| Error::fatal("No upstream configured for branch"))?;
        let upstream = if let Some(upstream) = invocation_upstream {
            upstream
        } else {
            resolve_rebase_revision(repo, upstream_arg, head)?
        };
        let default_onto = if args.is_set("keep-base") {
            require_single_merge_base(repo, &[head, upstream])?
        } else {
            upstream
        };
        let onto = invocation_onto.unwrap_or(default_onto);
        (
            Some(upstream),
            Some(onto),
            false,
            Some(upstream_arg.to_owned()),
        )
    };
    if let Some(upstream) = hook_upstream.as_deref() {
        run_pre_rebase_hook(
            repo,
            &args,
            upstream,
            args.arguments
                .get(1)
                .map(|branch| branch.to_string_lossy())
                .as_deref()
                .unwrap_or(""),
        )?;
    }
    let onto = newbase.unwrap_or_else(|| ObjectId::null(repo.hash));
    let rebase_boundary =
        if let (Some(upstream), Some(upstream_name)) = (upstream, hook_upstream.as_deref()) {
            let fork_point_enabled = args.boolean("fork-point").unwrap_or_else(|| {
                config
                    .value("rebase.forkPoint")
                    .map(ori_core::config::is_true)
                    .unwrap_or(args.arguments.is_empty())
            });
            if fork_point_enabled {
                find_fork_point(repo, upstream_name, head)?.unwrap_or(upstream)
            } else {
                upstream
            }
        } else {
            upstream.unwrap_or(onto)
        };
    let commits = collect_commits(repo, head, Some(rebase_boundary), root)?;
    let reapply_cherry_picks = args
        .boolean("reapply-cherry-picks")
        .unwrap_or(args.is_set("keep-base"));
    let commits_to_replay = if reapply_cherry_picks
        || root
        || (!args.is_set("interactive") && args.values("exec").is_empty())
    {
        commits.clone()
    } else {
        omit_cherry_picks_already_upstream(repo, &commits, upstream)?
    };
    let rebase_merges = args.boolean("rebase-merges").unwrap_or_else(|| {
        config
            .value("rebase.rebaseMerges")
            .is_some_and(ori_core::config::is_true)
    });
    let update_refs = args.boolean("update-refs").unwrap_or_else(|| {
        config
            .value("rebase.updateRefs")
            .is_some_and(ori_core::config::is_true)
    });
    let force_rebase = args.is_set("no-ff") || args.is_set("force-rebase");
    let rewrites_todo = rebase_merges
        || update_refs
        || args.is_set("interactive")
        || !args.values("exec").is_empty()
        || args.is_set("autosquash")
        || args.is_set("signoff")
        || args.is_set("committer-date-is-author-date")
        || args.is_set("ignore-date")
        || args.is_set("reset-author-date");
    if !force_rebase && !rewrites_todo && commits_form_linear_chain(repo, onto, head, &commits)? {
        return Ok(());
    }
    let onto_tree = if root && newbase.is_none() {
        repo.write_object(&ori_core::object::GitObject {
            kind: ori_core::object::ObjectKind::Tree,
            data: Vec::new(),
        })?
    } else {
        ori_core::revision::read_commit(repo, onto)?.tree
    };
    let current_tree = ori_core::revision::read_commit(repo, head)?.tree;
    if current_tree != onto_tree {
        let result = merge::merge_tree_ids(
            repo,
            current_tree,
            current_tree,
            onto_tree,
            &MergeOptions {
                allow_unrelated_histories: true,
                ..MergeOptions::default()
            },
        )?;
        apply_rebase_result(repo, &result)?;
    }
    if !commits.is_empty() || force_rebase {
        let committer = identity(&config, IdentityRole::Committer)?;
        repo.log_head_rebase(
            head,
            onto,
            &committer,
            &format!("rebase (start): checkout {}", short_oid(onto)),
        )?;
    }
    repo.set_detached_head(onto)?;
    write_lockfile(
        &repo.git_dir.join("ORIG_HEAD"),
        format!("{head}\n").as_bytes(),
    )?;
    let mut items = if rebase_merges {
        generate_rebase_merges(repo, head, (!root).then_some(rebase_boundary), onto)?
    } else {
        commits_to_replay
            .iter()
            .map(|oid| {
                let commit = ori_core::revision::read_commit(repo, *oid)?;
                Ok(TodoItem {
                    action: TodoAction::Pick,
                    commit: Some(*oid),
                    commit_text: None,
                    arguments: Vec::new(),
                    comment: Some(subject(&commit.message).into_bytes()),
                })
            })
            .collect::<Result<Vec<_>>>()?
    };
    let execs = args.values("exec");
    let autosquash_enabled = args.boolean("autosquash").unwrap_or_else(|| {
        args.is_set("interactive")
            && config
                .value("rebase.autoSquash")
                .is_some_and(ori_core::config::is_true)
    });
    if autosquash_enabled {
        autosquash(&mut items, repo)?;
    }
    if !execs.is_empty() {
        let mut with_execs = Vec::new();
        let mut index = 0;
        while index < items.len() {
            let item = items[index].clone();
            let creates_commit = matches!(
                item.action,
                TodoAction::Pick
                    | TodoAction::Reword
                    | TodoAction::Edit
                    | TodoAction::Squash
                    | TodoAction::Fixup
                    | TodoAction::Merge
            );
            with_execs.push(item);
            index += 1;
            let follows_fold = items
                .get(index)
                .is_some_and(|next| matches!(next.action, TodoAction::Squash | TodoAction::Fixup));
            if creates_commit && !follows_fold {
                for command in &execs {
                    with_execs.push(TodoItem {
                        action: TodoAction::Exec,
                        commit: None,
                        commit_text: None,
                        arguments: command.to_string_lossy().as_bytes().to_vec(),
                        comment: None,
                    });
                }
            }
        }
        items = with_execs;
    }
    if update_refs {
        append_update_ref_todo(repo, &mut items, &commits, branch.as_str())?;
    }
    let mut todo = TodoList::default();
    todo.items = items;
    let todo_len = todo.items.len();
    let mut state = SequencerState {
        todo,
        done: TodoList::default(),
        head: Some(head),
        onto: Some(onto),
        original_head: Some(head),
        head_name: Some(if branch == "detached HEAD" {
            "detached HEAD".into()
        } else {
            format!("refs/heads/{branch}")
        }),
        interactive: args.is_set("interactive") || !execs.is_empty(),
        quiet: args.is_set("quiet"),
        committer_date_is_author_date: args.is_set("committer-date-is-author-date"),
        ignore_date: args.is_set("ignore-date") || args.is_set("reset-author-date"),
        signoff: args.is_set("signoff"),
        trailers: args
            .values("trailer")
            .into_iter()
            .map(|trailer| trailer.to_string_lossy().as_bytes().to_vec())
            .collect(),
        empty_mode: Some(args.value("empty").map_or_else(
            || {
                config
                    .value("rebase.empty")
                    .unwrap_or(if args.is_set("interactive") {
                        "stop"
                    } else {
                        "drop"
                    })
                    .to_owned()
            },
            |value| value.to_string_lossy().into_owned(),
        )),
        keep_empty: args.boolean("keep-empty").unwrap_or(true),
        reschedule_failed_exec: args.boolean("reschedule-failed-exec").unwrap_or_else(|| {
            config
                .value("rebase.rescheduleFailedExec")
                .is_some_and(ori_core::config::is_true)
        }),
        reapply_cherry_picks,
        force_rebase,
        force_rewrite: force_rebase && onto != rebase_boundary,
        abbreviate_commands: config
            .value("rebase.abbreviateCommands")
            .is_some_and(ori_core::config::is_true),
        strategy: args
            .value("strategy")
            .map(|value| value.to_string_lossy().into_owned()),
        strategy_options: args
            .values("strategy-option")
            .into_iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect(),
        end: todo_len,
        ..SequencerState::default()
    };
    match state.empty_mode.as_deref() {
        Some("ask") => state.empty_mode = Some("stop".to_owned()),
        Some("drop" | "keep" | "stop") => {}
        Some(other) => return Err(Error::fatal(format!("invalid value for --empty: {other}"))),
        None => {}
    }
    state.write(repo, StateLayout::RebaseMerge)?;
    if args.is_set("interactive") {
        if let Err(error) = invoke_sequence_editor(repo) {
            abort_rebase(repo)?;
            return Err(error);
        }
        state = SequencerState::read_rebase_merge(repo)?;
        state.todo.resolve_commits(repo)?;
        state.end = state.done.items.len() + state.todo.items.len();
        if state.todo.items.is_empty() {
            abort_rebase(repo)?;
            return Err(Error::Exit(1, "error: nothing to do\n".to_owned()));
        }
    }
    let result = run_todo(repo, state);
    if result.is_ok() {
        remove_rebase_state(repo)?;
    }
    result
}

fn run_pre_rebase_hook(
    repo: &Repository,
    args: &ParsedArgs,
    upstream: &str,
    branch: &str,
) -> Result<()> {
    let should_run = args
        .options
        .iter()
        .rev()
        .find_map(|option| match option.name.as_str() {
            "no-verify" => Some(false),
            "verify" => Some(true),
            _ => None,
        })
        .unwrap_or(true);
    if !should_run {
        return Ok(());
    }
    let hook = repo.git_dir.join("hooks/pre-rebase");
    if !hook.is_file() {
        return Ok(());
    }
    let status = Command::new(hook)
        .arg(upstream)
        .arg(branch)
        .current_dir(
            repo.worktree
                .as_deref()
                .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?,
        )
        .status()?;
    if !status.success() {
        return Err(Error::Exit(1, String::new()));
    }
    Ok(())
}

fn run_todo(repo: &Repository, mut state: SequencerState) -> Result<()> {
    let mut processed = state.done.items.len();
    while !state.todo.items.is_empty() {
        let item = state.todo.items.remove(0);
        if !state.quiet {
            use std::io::Write;
            let _ = write!(
                std::io::stderr().lock(),
                "Rebasing ({}/{})\r",
                processed + 1,
                state.end.max(processed + 1)
            );
        }
        match item.action {
            TodoAction::Drop => {
                processed += 1;
                state.done.items.push(item);
                state.write(repo, StateLayout::RebaseMerge)?;
                continue;
            }
            TodoAction::Break => {
                state.done.items.push(item);
                state.write(repo, StateLayout::RebaseMerge)?;
                return Err(Error::Exit(0, String::new()));
            }
            TodoAction::Exec => {
                let command = String::from_utf8_lossy(&item.arguments).into_owned();
                let root = repo
                    .worktree
                    .as_deref()
                    .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
                let status = Command::new("sh")
                    .arg("-c")
                    .arg(&command)
                    .current_dir(root)
                    .status()?;
                if !status.success() {
                    if state.reschedule_failed_exec {
                        state.todo.items.insert(0, item);
                    } else {
                        state.done.items.push(item);
                    }
                    state.write(repo, StateLayout::RebaseMerge)?;
                    return Err(Error::Exit(
                        1,
                        format!("warning: execution failed: {command}\n"),
                    ));
                }
                state.done.items.push(item);
                state.write(repo, StateLayout::RebaseMerge)?;
                continue;
            }
            TodoAction::Label => {
                let label = String::from_utf8_lossy(&item.arguments).trim().to_owned();
                let refname = format!("refs/rewritten/{label}");
                if label.is_empty() || !ori_core::refs::valid_refname(&refname, false, false) {
                    return Err(Error::fatal(format!("'{label}' is not a valid label name")));
                }
                let oid = repo.resolve_ref("HEAD")?;
                repo.apply_ref_transaction(
                    &[RefChange {
                        name: refname,
                        new_value: Some(RefValue::Oid(oid)),
                        expected: ExpectedValue::Any,
                        verify_only: false,
                        no_deref: true,
                        create_reflog: false,
                    }],
                    None,
                )?;
                record_rewritten_label(repo, &label)?;
                state.done.items.push(item);
                state.write(repo, StateLayout::RebaseMerge)?;
                continue;
            }
            TodoAction::Reset => {
                let target = resolve_todo_target(repo, &String::from_utf8_lossy(&item.arguments))?;
                let head = repo.resolve_ref("HEAD")?;
                let from = ori_core::revision::read_commit(repo, head)?.tree;
                let to = ori_core::revision::read_commit(repo, target)?.tree;
                let result = merge::merge_tree_ids(
                    repo,
                    from,
                    from,
                    to,
                    &MergeOptions {
                        allow_unrelated_histories: true,
                        ..MergeOptions::default()
                    },
                )?;
                merge::apply_worktree_updates_preserving_untracked(repo, &result)?;
                repo.set_detached_head(target)?;
                state.done.items.push(item);
                state.write(repo, StateLayout::RebaseMerge)?;
                continue;
            }
            TodoAction::UpdateRef => {
                let name = String::from_utf8_lossy(&item.arguments).trim().to_owned();
                if !name.starts_with("refs/heads/") {
                    return Err(Error::fatal(format!("invalid update-ref target: {name}")));
                }
                let old = repo.read_ref_value(&name).ok().flatten();
                let expected = match old {
                    Some(RefValue::Oid(oid)) => ExpectedValue::Oid(oid),
                    _ => ExpectedValue::Any,
                };
                repo.apply_ref_transaction(
                    &[RefChange {
                        name,
                        new_value: Some(RefValue::Oid(repo.resolve_ref("HEAD")?)),
                        expected,
                        verify_only: false,
                        no_deref: true,
                        create_reflog: true,
                    }],
                    Some("rebase (update)"),
                )?;
                state.done.items.push(item);
                state.write(repo, StateLayout::RebaseMerge)?;
                continue;
            }
            TodoAction::Merge => {
                run_todo_merge(repo, &mut state, item)?;
                processed += 1;
                continue;
            }
            TodoAction::Pick
            | TodoAction::Reword
            | TodoAction::Edit
            | TodoAction::Squash
            | TodoAction::Fixup => {}
        }
        let oid = item
            .commit
            .ok_or_else(|| Error::fatal("missing commit in rebase todo"))?;
        let source = ori_core::revision::read_commit(repo, oid)?;
        let head = repo.resolve_ref("HEAD")?;
        let head_commit = ori_core::revision::read_commit(repo, head)?;
        let parent_tree = if let Some(parent) = source.parents.first() {
            ori_core::revision::read_commit(repo, *parent)?.tree
        } else {
            repo.write_object(&ori_core::object::GitObject {
                kind: ori_core::object::ObjectKind::Tree,
                data: Vec::new(),
            })?
        };
        let started_empty = source.tree == parent_tree;
        if !state.reapply_cherry_picks && source.tree == head_commit.tree && !started_empty {
            let config = Config::read_all(Some(repo))?;
            if !config
                .value("advice.skippedCherryPicks")
                .is_some_and(|value| !ori_core::config::is_true(value))
            {
                if !state.quiet {
                    eprintln!(
                        "warning: skipped previously applied commit {}",
                        short_oid(oid)
                    );
                }
                eprintln!("hint: use --reapply-cherry-picks to include skipped commits");
                eprintln!(
                    "hint: Disable this message with \"git config set advice.skippedCherryPicks false\""
                );
            }
            state.done.items.push(item);
            processed += 1;
            state.write(repo, StateLayout::RebaseMerge)?;
            continue;
        }
        if !state.force_rebase
            && !state.signoff
            && state.trailers.is_empty()
            && !state.ignore_date
            && !state.committer_date_is_author_date
            && (state.keep_empty || !started_empty)
            && matches!(item.action, TodoAction::Pick | TodoAction::Reword)
            && source.parents.first() == Some(&head)
        {
            let result = merge::merge_tree_ids(
                repo,
                head_commit.tree,
                head_commit.tree,
                source.tree,
                &rebase_merge_options(&state)?,
            )?;
            apply_rebase_result(repo, &result)?;
            repo.set_detached_head(oid)?;
            if item.action == TodoAction::Reword {
                reword_head(repo)?;
            }
            state.done.items.push(item);
            processed += 1;
            state.write(repo, StateLayout::RebaseMerge)?;
            continue;
        }
        let merge_options = rebase_merge_options(&state)?;
        let result = ori_core::sequencer::apply_pick(repo, head, oid, None, &merge_options)?;
        apply_rebase_result(repo, &result)?;
        if !result.is_clean() {
            let config = Config::read_all(Some(repo))?;
            let autoupdate = config
                .value("rerere.autoupdate")
                .is_some_and(ori_core::config::is_true);
            for path in ori_core::rerere::handle_conflicts(repo, autoupdate)? {
                eprintln!("Recorded preimage for '{}'", String::from_utf8_lossy(&path));
            }
        }
        write_lockfile(
            &repo.git_dir.join("AUTO_MERGE"),
            format!("{}\n", result.tree).as_bytes(),
        )?;
        if !result.is_clean() {
            state.current = Some(oid);
            state.message = Some(source.message.clone());
            state.msgnum = processed + 1;
            state.end = state.done.items.len() + state.todo.items.len() + 1;
            state.todo.items.insert(0, item);
            state.write(repo, StateLayout::RebaseMerge)?;
            return Err(Error::Exit(1, String::new()));
        }
        if result.tree == head_commit.tree {
            let empty_mode = state.empty_mode.as_deref().unwrap_or("drop");
            if started_empty && !state.keep_empty || !started_empty && empty_mode != "keep" {
                if !started_empty && empty_mode == "stop" {
                    state.current = Some(oid);
                    state.message = Some(source.message.clone());
                    state.todo.items.insert(0, item);
                    state.write(repo, StateLayout::RebaseMerge)?;
                    return Err(Error::Exit(
                        1,
                        "The previous cherry-pick is now empty, possibly due to conflict resolution.\nIf you wish to commit it anyway, use:\n\n    git commit --allow-empty\n\nOtherwise, please use 'git rebase --skip'\n".to_owned(),
                    ));
                }
                state.done.items.push(item);
                processed += 1;
                state.current = None;
                state.write(repo, StateLayout::RebaseMerge)?;
                continue;
            }
        }
        commit_rebased(repo, &source, result.index.clone(), &item, &state)?;
        let stop_after_commit = item.action == TodoAction::Edit;
        state.done.items.push(item);
        processed += 1;
        state.current = None;
        state.write(repo, StateLayout::RebaseMerge)?;
        if stop_after_commit {
            return Err(Error::Exit(0, String::new()));
        }
    }
    finish(repo, &state)?;
    Ok(())
}

fn continue_rebase(repo: &Repository) -> Result<()> {
    let mut state = SequencerState::read_rebase_merge(repo)?;
    state.todo.resolve_commits(repo)?;
    if let Some(current) = state.current {
        let index = repo.read_index()?;
        if index.entries.iter().any(|entry| entry.stage() != 0) {
            return Err(Error::fatal(
                "You must edit all merge conflicts and then mark them as resolved using git add",
            ));
        }
        let source = ori_core::revision::read_commit(repo, current)?;
        ori_core::rerere::record_resolutions(repo)?;
        commit_rebased(
            repo,
            &source,
            index,
            state.todo.items.first().unwrap_or(&TodoItem {
                action: TodoAction::Pick,
                commit: Some(current),
                commit_text: None,
                arguments: Vec::new(),
                comment: None,
            }),
            &state,
        )?;
        state.current = None;
        if let Some(item) = state.todo.items.first().cloned() {
            state.done.items.push(item);
            state.todo.items.remove(0);
        }
        state.write(repo, StateLayout::RebaseMerge)?;
    }
    run_todo(repo, state)
}

fn skip_rebase(repo: &Repository) -> Result<()> {
    let mut state = SequencerState::read_rebase_merge(repo)?;
    state.todo.resolve_commits(repo)?;
    reset_to(repo, repo.resolve_ref("HEAD")?)?;
    state.current = None;
    if !state.todo.items.is_empty() {
        state.todo.items.remove(0);
    }
    state.write(repo, StateLayout::RebaseMerge)?;
    run_todo(repo, state)
}

fn abort_rebase(repo: &Repository) -> Result<()> {
    let state = SequencerState::read_rebase_merge(repo)?;
    let original = state
        .original_head
        .ok_or_else(|| Error::fatal("No rebase in progress?"))?;
    reset_to(repo, original)?;
    if let Some(name) = state
        .head_name
        .as_deref()
        .and_then(|n| n.strip_prefix("refs/heads/"))
    {
        repo.set_symbolic_head(&format!("refs/heads/{name}"))?;
    }
    fs::remove_file(repo.git_dir.join("AUTO_MERGE")).ok();
    remove_rebase_state(repo)
}
fn quit_rebase(repo: &Repository) -> Result<()> {
    remove_rebase_state(repo)
}
fn edit_todo(repo: &Repository) -> Result<()> {
    invoke_sequence_editor(repo)
}

fn finish(repo: &Repository, state: &SequencerState) -> Result<()> {
    restore_missing_tracked_files(repo)?;
    if state.interactive
        || state
            .done
            .items
            .iter()
            .any(|item| item.action == TodoAction::Merge)
        || !state.done.items.iter().any(|item| {
            matches!(
                item.action,
                TodoAction::Pick
                    | TodoAction::Reword
                    | TodoAction::Edit
                    | TodoAction::Squash
                    | TodoAction::Fixup
                    | TodoAction::Merge
            )
        })
    {
        fs::remove_file(repo.git_dir.join("AUTO_MERGE")).ok();
    }
    let new_head = repo.resolve_ref("HEAD")?;
    if let Some(name) = state
        .head_name
        .as_deref()
        .and_then(|n| n.strip_prefix("refs/heads/"))
    {
        let old = repo
            .read_ref_value(&format!("refs/heads/{name}"))
            .ok()
            .flatten();
        let expected = match old {
            Some(RefValue::Oid(oid)) => ExpectedValue::Oid(oid),
            _ => ExpectedValue::Any,
        };
        if old != Some(RefValue::Oid(new_head)) || state.force_rebase {
            repo.apply_ref_transaction(
                &[RefChange {
                    name: format!("refs/heads/{name}"),
                    new_value: Some(RefValue::Oid(new_head)),
                    expected,
                    verify_only: false,
                    no_deref: true,
                    create_reflog: true,
                }],
                Some("rebase (finish)"),
            )?;
        }
        if state.force_rebase || !state.done.items.is_empty() {
            repo.log_head_rebase(
                new_head,
                new_head,
                &identity(&Config::read_all(Some(repo))?, IdentityRole::Committer)?,
                &format!("rebase (finish): returning to refs/heads/{name}"),
            )?;
        }
        repo.set_symbolic_head(&format!("refs/heads/{name}"))?;
    }
    if !state.quiet {
        let target = state.head_name.as_deref().unwrap_or("detached HEAD");
        eprintln!("Successfully rebased and updated {target}.");
    }
    remove_rebase_state(repo)
}

fn restore_missing_tracked_files(repo: &Repository) -> Result<()> {
    let Some(root) = repo.worktree.as_deref() else {
        return Ok(());
    };
    let symlinks = Config::read_all(Some(repo))?
        .value("core.symlinks")
        .is_none_or(ori_core::config::is_true);
    for entry in repo
        .read_index()?
        .entries
        .into_iter()
        .filter(|entry| entry.stage() == 0 && !entry.flags.skip_worktree)
    {
        if entry.mode & 0o170000 == 0o160000 {
            continue;
        }
        let path = ori_core::worktree::worktree_path(root, &entry.path);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if metadata.is_dir() && fs::read_dir(&path)?.next().is_none() {
                    fs::remove_dir(&path)?;
                } else {
                    continue;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let object = repo.read_object(&entry.oid)?;
        if object.kind == ori_core::object::ObjectKind::Blob {
            ori_core::worktree::checkout_blob(&path, &entry, &object.data, symlinks, false)?;
        }
    }
    Ok(())
}

fn rebase_merge_options(state: &SequencerState) -> Result<MergeOptions> {
    let mut options = MergeOptions::default();
    for option in &state.strategy_options {
        options.apply_strategy_option(option)?;
    }
    Ok(options)
}

fn run_todo_merge(repo: &Repository, state: &mut SequencerState, item: TodoItem) -> Result<()> {
    let words = String::from_utf8_lossy(&item.arguments)
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let edit_message = words.first().is_some_and(|word| word == "-c");
    let targets_at = if words
        .first()
        .is_some_and(|word| word == "-C" || word == "-c")
    {
        2
    } else {
        0
    };
    let targets = words[targets_at..]
        .iter()
        .map(|name| resolve_todo_target(repo, name))
        .collect::<Result<Vec<_>>>()?;
    if targets.is_empty() {
        return Err(Error::fatal("merge requires at least one revision"));
    }
    let head = repo.resolve_ref("HEAD")?;
    let source = item
        .commit
        .map(|oid| ori_core::revision::read_commit(repo, oid))
        .transpose()?;
    let mut result = None;
    for target in &targets {
        let merged = merge::merge_commits(repo, head, *target, &rebase_merge_options(state)?)?;
        apply_rebase_result(repo, &merged)?;
        result = Some(merged);
        if !result.as_ref().is_some_and(|result| result.is_clean()) {
            if let Some(source_oid) = item.commit {
                state.current = Some(source_oid);
                state.message = source.as_ref().map(|commit| commit.message.clone());
            }
            state.todo.items.insert(0, item);
            state.write(repo, StateLayout::RebaseMerge)?;
            return Err(Error::Exit(1, String::new()));
        }
    }
    let result = result.ok_or_else(|| Error::fatal("merge produced no result"))?;
    let config = Config::read_all(Some(repo))?;
    let author = source.as_ref().map_or_else(
        || identity(&config, IdentityRole::Author),
        |commit| Ok(commit.author.clone()),
    )?;
    let committer = identity(&config, IdentityRole::Committer)?;
    let mut message = source.map_or_else(|| b"Merge commit\n".to_vec(), |commit| commit.message);
    if edit_message {
        let edit_path = repo.git_dir.join("COMMIT_EDITMSG");
        write_lockfile(&edit_path, &message)?;
        super::commit::run_editor(&config, &edit_path)?;
        message = super::commit::clean_message(
            &fs::read(edit_path)?,
            "strip",
            true,
            config.value("core.commentchar").unwrap_or("#"),
        );
    }
    let mut parents = vec![head];
    parents.extend(targets);
    repo.commit_index(
        &result.index,
        parents,
        author,
        committer,
        Vec::new(),
        message,
        "rebase (merge)",
    )?;
    state.done.items.push(item);
    state.current = None;
    state.write(repo, StateLayout::RebaseMerge).map(|_| ())
}

fn resolve_todo_target(repo: &Repository, text: &str) -> Result<ObjectId> {
    let text = text.trim();
    if text.starts_with("refs/rewritten/") {
        return resolve(repo, text);
    }
    let labels_path = repo.git_dir.join("rebase-merge/rewritten-list");
    if fs::read_to_string(labels_path).is_ok_and(|labels| labels.lines().any(|label| label == text))
    {
        return resolve(repo, &format!("refs/rewritten/{text}"));
    }
    resolve(repo, text)
}

fn record_rewritten_label(repo: &Repository, label: &str) -> Result<()> {
    let path = repo.git_dir.join("rebase-merge/rewritten-list");
    let mut labels = fs::read(&path).unwrap_or_default();
    if !labels.is_empty() && !labels.ends_with(b"\n") {
        labels.push(b'\n');
    }
    labels.extend_from_slice(label.as_bytes());
    labels.push(b'\n');
    write_lockfile(&path, &labels)
}

fn commit_rebased(
    repo: &Repository,
    source: &Commit,
    index: ori_core::index::Index,
    item: &TodoItem,
    state: &SequencerState,
) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let mut committer = identity(&config, IdentityRole::Committer)?;
    let head = repo.resolve_ref("HEAD")?;
    let mut message = source.message.clone();
    let mut author = source.author.clone();
    let mut parents = vec![head];
    match item.action {
        TodoAction::Fixup | TodoAction::Squash => {
            let previous = ori_core::revision::read_commit(repo, head)?;
            parents = previous.parents.clone();
            author = previous.author.clone();
            let fixup_mode = String::from_utf8_lossy(&item.arguments)
                .split_ascii_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned();
            if item.action == TodoAction::Fixup && (fixup_mode == "-C" || fixup_mode == "-c") {
                message = source.message.clone();
                if fixup_mode == "-c" {
                    let edit_path = repo.git_dir.join("COMMIT_EDITMSG");
                    write_lockfile(&edit_path, &message)?;
                    super::commit::run_editor(&config, &edit_path)?;
                    message = super::commit::clean_message(
                        &fs::read(edit_path)?,
                        "strip",
                        true,
                        config.value("core.commentchar").unwrap_or("#"),
                    );
                }
            } else if item.action == TodoAction::Squash {
                message = previous.message.clone();
                let source_body = if subject(&source.message).starts_with("squash! ") {
                    source
                        .message
                        .iter()
                        .position(|byte| *byte == b'\n')
                        .map(|newline| &source.message[newline + 1..])
                        .unwrap_or_default()
                } else {
                    &source.message
                };
                let source_body = trim_message_newlines(source_body);
                if !source_body.is_empty() {
                    let existing_message = trim_message_newlines(&message);
                    let mut combined = existing_message.to_vec();
                    combined.extend_from_slice(b"\n\n");
                    combined.extend_from_slice(source_body);
                    message = combined;
                }
            } else {
                message = previous.message;
            }
        }
        _ => {}
    }
    if state.ignore_date {
        author.date = committer.date;
    }
    if state.committer_date_is_author_date {
        committer.date = author.date;
    }
    if state.signoff {
        let signoff = format!(
            "Signed-off-by: {} <{}>",
            String::from_utf8_lossy(&committer.name),
            String::from_utf8_lossy(&committer.email)
        );
        append_trailer(&mut message, signoff.as_bytes());
    }
    for trailer in &state.trailers {
        append_trailer(&mut message, trailer);
    }
    if state.force_rewrite
        && parents == source.parents
        && author == source.author
        && committer == source.committer
        && message == source.message
        && repo.write_tree_from_index(&index, false)? == source.tree
    {
        committer.date.timestamp = committer.date.timestamp.saturating_add(1);
    }
    repo.commit_index(
        &index,
        parents,
        author,
        committer,
        Vec::new(),
        message,
        "rebase",
    )?;
    if item.action == TodoAction::Reword {
        reword_head(repo)?;
    }
    Ok(())
}

/// Like Git, a reword picks the commit first and then amends its message,
/// so the editor sees a clean tree with HEAD at the picked commit.
fn reword_head(repo: &Repository) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let head = repo.resolve_ref("HEAD")?;
    let commit = ori_core::revision::read_commit(repo, head)?;
    let edit_path = repo.git_dir.join("COMMIT_EDITMSG");
    write_lockfile(&edit_path, &commit.message)?;
    super::commit::run_editor(&config, &edit_path)?;
    let message = super::commit::clean_message(
        &fs::read(&edit_path)?,
        "strip",
        true,
        config.value("core.commentchar").unwrap_or("#"),
    );
    if message.iter().all(u8::is_ascii_whitespace) {
        return Err(Error::Exit(
            1,
            "Aborting commit due to empty commit message.\n".into(),
        ));
    }
    repo.commit_index(
        &repo.read_index()?,
        commit.parents,
        commit.author,
        identity(&config, IdentityRole::Committer)?,
        Vec::new(),
        message,
        "rebase (reword)",
    )?;
    Ok(())
}

fn commits_form_linear_chain(
    repo: &Repository,
    boundary: ObjectId,
    head: ObjectId,
    commits: &[ObjectId],
) -> Result<bool> {
    let mut expected_parent = boundary;
    for oid in commits {
        let commit = ori_core::revision::read_commit(repo, *oid)?;
        if commit.parents.as_slice() != [expected_parent] {
            return Ok(false);
        }
        expected_parent = *oid;
    }
    Ok(expected_parent == head)
}

fn omit_cherry_picks_already_upstream(
    repo: &Repository,
    commits: &[ObjectId],
    upstream: Option<ObjectId>,
) -> Result<Vec<ObjectId>> {
    let Some(upstream) = upstream else {
        return Ok(commits.to_vec());
    };
    let upstream_commits = ori_core::revision::reachable_commits(repo, &[upstream], false)?;
    let mut upstream_changes = Vec::new();
    for oid in upstream_commits.keys() {
        let changes = commit_change_signature(repo, *oid)?;
        if !changes.is_empty() {
            upstream_changes.push(changes);
        }
    }
    let mut replay = Vec::new();
    for oid in commits {
        let changes = commit_change_signature(repo, *oid)?;
        if changes.is_empty() || !upstream_changes.contains(&changes) {
            replay.push(*oid);
        }
    }
    Ok(replay)
}

type TreeChange = (Vec<u8>, Option<(u32, ObjectId)>, Option<(u32, ObjectId)>);

fn commit_change_signature(repo: &Repository, oid: ObjectId) -> Result<Vec<TreeChange>> {
    let commit = ori_core::revision::read_commit(repo, oid)?;
    let before_entries = if let Some(parent) = commit.parents.first() {
        repo.read_tree_entries(&parent.to_hex())?
    } else {
        Vec::new()
    };
    let after_entries = repo.read_tree_entries(&commit.tree.to_hex())?;
    let before = before_entries
        .into_iter()
        .map(|entry| (entry.path, (entry.mode, entry.oid)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let after = after_entries
        .into_iter()
        .map(|entry| (entry.path, (entry.mode, entry.oid)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let paths = before
        .keys()
        .chain(after.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    Ok(paths
        .into_iter()
        .filter_map(|path| {
            let old = before.get(&path).copied();
            let new = after.get(&path).copied();
            (old != new).then_some((path, old, new))
        })
        .collect())
}

fn collect_commits(
    repo: &Repository,
    head: ObjectId,
    upstream: Option<ObjectId>,
    root: bool,
) -> Result<Vec<ObjectId>> {
    let excluded = if root {
        std::collections::BTreeSet::new()
    } else {
        ori_core::revision::reachable_commits(
            repo,
            &[upstream.ok_or_else(|| Error::fatal("missing upstream"))?],
            false,
        )?
        .into_keys()
        .collect()
    };
    let mut output = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    fn visit(
        repo: &Repository,
        oid: ObjectId,
        excluded: &std::collections::BTreeSet<ObjectId>,
        seen: &mut std::collections::BTreeSet<ObjectId>,
        output: &mut Vec<ObjectId>,
    ) -> Result<()> {
        if excluded.contains(&oid) || !seen.insert(oid) {
            return Ok(());
        }
        let commit = ori_core::revision::read_commit(repo, oid)?;
        for parent in commit.parents {
            visit(repo, parent, excluded, seen, output)?;
        }
        output.push(oid);
        Ok(())
    }
    visit(repo, head, &excluded, &mut seen, &mut output)?;
    Ok(output)
}
fn append_update_ref_todo(
    repo: &Repository,
    items: &mut Vec<TodoItem>,
    commits: &[ObjectId],
    current_branch: &str,
) -> Result<()> {
    let rebased = commits
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>();
    let mut checked_out = std::collections::BTreeSet::new();
    if current_branch != "detached HEAD" {
        checked_out.insert(format!("refs/heads/{current_branch}"));
    }
    if let Ok(worktrees) = fs::read_dir(repo.common_dir.join("worktrees")) {
        for worktree in worktrees.flatten() {
            if let Ok(head) = fs::read_to_string(worktree.path().join("HEAD"))
                && let Some(reference) = head.trim().strip_prefix("ref: ")
            {
                checked_out.insert(reference.to_owned());
            }
        }
    }
    let mut by_commit = std::collections::BTreeMap::<ObjectId, Vec<String>>::new();
    for (name, oid) in repo.enumerate_refs()? {
        if name.starts_with("refs/heads/") && !checked_out.contains(&name) && rebased.contains(&oid)
        {
            by_commit.entry(oid).or_default().push(name);
        }
    }
    let mut output = Vec::with_capacity(items.len());
    for item in std::mem::take(items) {
        let commit = item.commit;
        output.push(item);
        if let Some(commit) = commit
            && let Some(names) = by_commit.get(&commit)
        {
            for name in names {
                output.push(TodoItem {
                    action: TodoAction::UpdateRef,
                    commit: None,
                    commit_text: None,
                    arguments: name.as_bytes().to_vec(),
                    comment: None,
                });
            }
        }
    }
    *items = output;
    Ok(())
}

fn find_fork_point(
    repo: &Repository,
    upstream_name: &str,
    head: ObjectId,
) -> Result<Option<ObjectId>> {
    let reference = if upstream_name.starts_with("refs/") {
        upstream_name.to_owned()
    } else {
        let branch = format!("refs/heads/{upstream_name}");
        if !repo.ref_exists(&branch)? {
            return Ok(None);
        }
        branch
    };
    let reflog = repo.common_dir.join("logs").join(&reference);
    let Ok(contents) = fs::read(reflog) else {
        return Ok(None);
    };
    let ancestors = ori_core::revision::reachable_commits(repo, &[head], false)?;
    let mut candidates = Vec::new();
    for line in contents.split(|byte| *byte == b'\n').rev() {
        for field in line
            .split(|byte| byte.is_ascii_whitespace())
            .filter(|field| !field.is_empty())
            .take(2)
        {
            let Ok(hex) = std::str::from_utf8(field) else {
                continue;
            };
            let Ok(oid) = ObjectId::from_hex(repo.hash, hex) else {
                continue;
            };
            if ancestors.contains_key(&oid) && !candidates.contains(&oid) {
                candidates.push(oid);
            }
        }
    }
    let mut best = None;
    let mut best_score = 0;
    for candidate in &candidates {
        let reachable = ori_core::revision::reachable_commits(repo, &[*candidate], false)?;
        let score = candidates
            .iter()
            .filter(|other| reachable.contains_key(other))
            .count();
        if score > best_score {
            best = Some(*candidate);
            best_score = score;
        }
    }
    Ok(best)
}

fn generate_rebase_merges(
    repo: &Repository,
    head: ObjectId,
    upstream: Option<ObjectId>,
    _onto: ObjectId,
) -> Result<Vec<TodoItem>> {
    let excluded = if let Some(upstream) = upstream {
        ori_core::revision::reachable_commits(repo, &[upstream], false)?
            .into_keys()
            .collect::<std::collections::BTreeSet<_>>()
    } else {
        std::collections::BTreeSet::new()
    };
    let mut items = vec![TodoItem {
        action: TodoAction::Label,
        commit: None,
        commit_text: None,
        arguments: b"onto".to_vec(),
        comment: None,
    }];
    let mut labels = std::collections::BTreeMap::<ObjectId, String>::new();
    let mut visiting = std::collections::BTreeSet::new();
    fn emit(
        repo: &Repository,
        oid: ObjectId,
        excluded: &std::collections::BTreeSet<ObjectId>,
        labels: &mut std::collections::BTreeMap<ObjectId, String>,
        visiting: &mut std::collections::BTreeSet<ObjectId>,
        items: &mut Vec<TodoItem>,
    ) -> Result<String> {
        if excluded.contains(&oid) {
            return Ok("onto".to_owned());
        }
        if let Some(label) = labels.get(&oid) {
            return Ok(label.clone());
        }
        if !visiting.insert(oid) {
            return Err(Error::fatal("cycle in commit graph during rebase"));
        }
        let commit = ori_core::revision::read_commit(repo, oid)?;
        let parent_labels = commit
            .parents
            .iter()
            .map(|parent| emit(repo, *parent, excluded, labels, visiting, items))
            .collect::<Result<Vec<_>>>()?;
        let label = format!("ori_{}", &oid.to_hex()[..12]);
        if commit.parents.len() > 1 {
            let first = parent_labels.first().map(String::as_str).unwrap_or("onto");
            items.push(TodoItem {
                action: TodoAction::Reset,
                commit: None,
                commit_text: None,
                arguments: first.as_bytes().to_vec(),
                comment: None,
            });
            let mut arguments = format!("-C {oid}");
            for parent in parent_labels.iter().skip(1) {
                arguments.push(' ');
                arguments.push_str(parent);
            }
            items.push(TodoItem {
                action: TodoAction::Merge,
                commit: Some(oid),
                commit_text: None,
                arguments: arguments.into_bytes(),
                comment: Some(subject(&commit.message).into_bytes()),
            });
        } else {
            let parent = parent_labels.first().map(String::as_str).unwrap_or("onto");
            items.push(TodoItem {
                action: TodoAction::Reset,
                commit: None,
                commit_text: None,
                arguments: parent.as_bytes().to_vec(),
                comment: None,
            });
            items.push(TodoItem {
                action: TodoAction::Pick,
                commit: Some(oid),
                commit_text: None,
                arguments: Vec::new(),
                comment: Some(subject(&commit.message).into_bytes()),
            });
        }
        items.push(TodoItem {
            action: TodoAction::Label,
            commit: None,
            commit_text: None,
            arguments: label.as_bytes().to_vec(),
            comment: None,
        });
        visiting.remove(&oid);
        labels.insert(oid, label.clone());
        Ok(label)
    }
    emit(
        repo,
        head,
        &excluded,
        &mut labels,
        &mut visiting,
        &mut items,
    )?;
    Ok(items)
}

fn resolve(repo: &Repository, text: &str) -> Result<ObjectId> {
    ori_core::revision::resolve(repo, &format!("{text}^{{commit}}"))
}

fn require_single_merge_base(repo: &Repository, tips: &[ObjectId]) -> Result<ObjectId> {
    match ori_core::revision::merge_bases(repo, tips)?.as_slice() {
        [base] => Ok(*base),
        [] => Err(Error::fatal("no merge base found")),
        _ => Err(Error::fatal("need exactly one merge base with branch")),
    }
}

fn resolve_rebase_revision(repo: &Repository, text: &str, head: ObjectId) -> Result<ObjectId> {
    if let Some((left, right)) = text.split_once("...") {
        if right.contains("...") {
            return Err(Error::fatal("revision contains more than one '...' range"));
        }
        let left = if left.is_empty() {
            head
        } else {
            resolve(repo, left)?
        };
        let right = if right.is_empty() {
            head
        } else {
            resolve(repo, right)?
        };
        return require_single_merge_base(repo, &[left, right]);
    }
    resolve(repo, text)
}

fn invoke_sequence_editor(repo: &Repository) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let editor = std::env::var("GIT_SEQUENCE_EDITOR")
        .ok()
        .or_else(|| config.value("sequence.editor").map(str::to_owned))
        .or_else(|| std::env::var("GIT_EDITOR").ok())
        .or_else(|| config.value("core.editor").map(str::to_owned))
        .or_else(|| std::env::var("EDITOR").ok())
        .unwrap_or_else(|| ":".into());
    let todo = repo.git_dir.join("rebase-merge/git-rebase-todo");
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\"", editor = editor))
        .arg("sh")
        .arg(&todo)
        .status()?;
    if !status.success() {
        return Err(Error::Exit(
            1,
            format!("error: there was a problem with the editor '{editor}'\n"),
        ));
    }
    Ok(())
}
fn autosquash(items: &mut Vec<TodoItem>, repo: &Repository) -> Result<()> {
    let mut index = 0;
    while index < items.len() {
        let commit = items[index]
            .commit
            .ok_or_else(|| Error::fatal("invalid autosquash todo"))?;
        let message = ori_core::revision::read_commit(repo, commit)?.message;
        let title = subject(&message);
        let (action, target) = if let Some(target) = title.strip_prefix("fixup! ") {
            (TodoAction::Fixup, target)
        } else if let Some(target) = title.strip_prefix("squash! ") {
            (TodoAction::Squash, target)
        } else {
            index += 1;
            continue;
        };
        let target_oid = ori_core::revision::resolve(repo, target).ok();
        let mut target_prefixes = vec![target];
        let mut nested_target = target;
        while let Some(rest) = nested_target
            .strip_prefix("fixup! ")
            .or_else(|| nested_target.strip_prefix("squash! "))
        {
            target_prefixes.push(rest);
            nested_target = rest;
        }
        if let Some(at) = items.iter().take(index).position(|item| {
            item.commit.is_some_and(|oid| {
                target_oid == Some(oid)
                    || ori_core::revision::read_commit(repo, oid).is_ok_and(|c| {
                        let title = subject(&c.message);
                        target_prefixes
                            .iter()
                            .any(|prefix| title.starts_with(prefix))
                    })
            })
        }) {
            let mut item = items.remove(index);
            let at = at.min(items.len());
            item.action = action;
            let mut insert_at = at + 1;
            while insert_at < items.len()
                && matches!(
                    items[insert_at].action,
                    TodoAction::Fixup | TodoAction::Squash
                )
            {
                insert_at += 1;
            }
            items.insert(insert_at, item);
        } else {
            index += 1;
        }
    }
    Ok(())
}
fn apply_rebase_result(repo: &Repository, result: &ori_core::merge::MergeResult) -> Result<()> {
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
    let status = repo.status_snapshot("all", false)?;
    let mut blocked = result
        .worktree_updates
        .iter()
        .filter_map(|update| {
            update.entry.as_ref()?;
            let is_untracked = status
                .items
                .iter()
                .any(|item| item.untracked && item.path == update.path);
            let exists =
                std::fs::symlink_metadata(ori_core::worktree::worktree_path(root, &update.path))
                    .is_ok();
            (is_untracked && exists).then(|| update.path.clone())
        })
        .collect::<Vec<_>>();
    if !blocked.is_empty() {
        blocked.sort();
        blocked.dedup();
        let mut message = String::from(
            "error: The following untracked working tree files would be overwritten by checkout:\n",
        );
        for path in blocked {
            message.push_str(&format!("\t{}\n", String::from_utf8_lossy(&path)));
        }
        message.push_str("Please move or remove them before you switch branches.\nAborting\n");
        return Err(Error::Exit(1, message));
    }
    merge::apply_worktree_updates(repo, result)
}

fn reset_to(repo: &Repository, target: ObjectId) -> Result<()> {
    let current = repo.resolve_ref("HEAD").ok();
    if let Some(current) = current {
        let from = ori_core::revision::read_commit(repo, current)?.tree;
        let to = ori_core::revision::read_commit(repo, target)?.tree;
        let result = merge::merge_tree_ids(
            repo,
            from,
            from,
            to,
            &MergeOptions {
                allow_unrelated_histories: true,
                ..MergeOptions::default()
            },
        )?;
        merge::apply_worktree_updates_preserving_untracked(repo, &result)?;
        let config = Config::read_all(Some(repo))?;
        repo.update_head(
            target,
            &identity(&config, IdentityRole::Committer)?,
            "rebase --abort",
        )?;
    } else {
        repo.set_detached_head(target)?;
    }
    Ok(())
}
fn remove_rebase_state(repo: &Repository) -> Result<()> {
    let labels_path = repo.git_dir.join("rebase-merge/rewritten-list");
    if let Ok(labels) = fs::read_to_string(labels_path) {
        let changes = labels
            .lines()
            .map(|label| RefChange {
                name: format!("refs/rewritten/{label}"),
                new_value: None,
                expected: ExpectedValue::Any,
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            })
            .collect::<Vec<_>>();
        if !changes.is_empty() {
            repo.apply_ref_transaction(&changes, None)?;
        }
    }
    for name in ["rebase-merge", "rebase-apply"] {
        fs::remove_dir_all(repo.git_dir.join(name)).ok();
    }
    fs::remove_file(repo.git_dir.join("REBASE_HEAD")).ok();
    fs::remove_file(repo.git_dir.join("CHERRY_PICK_HEAD")).ok();
    Ok(())
}
fn identity(config: &Config, role: IdentityRole) -> Result<Identity> {
    build_identity(
        role,
        |key| std::env::var(key).ok(),
        |key| config.value(key).map(str::to_owned),
        || std::env::var("HOSTNAME").ok(),
    )
}
fn short_oid(oid: ObjectId) -> String {
    oid.to_hex()[..7].to_owned()
}

fn append_trailer(message: &mut Vec<u8>, trailer: &[u8]) {
    if message
        .split(|byte| *byte == b'\n')
        .any(|line| line == trailer)
    {
        return;
    }
    while message.last() == Some(&b'\n') {
        message.pop();
    }
    if !message.is_empty() {
        message.extend_from_slice(b"\n\n");
    }
    message.extend_from_slice(trailer);
    message.push(b'\n');
}

fn trim_message_newlines(mut message: &[u8]) -> &[u8] {
    while message.first() == Some(&b'\n') {
        message = &message[1..];
    }
    while message.last() == Some(&b'\n') {
        message = &message[..message.len() - 1];
    }
    message
}

fn subject(message: &[u8]) -> String {
    String::from_utf8_lossy(message.split(|b| *b == b'\n').next().unwrap_or_default())
        .trim()
        .to_owned()
}
