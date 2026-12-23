//! "git replay" builtin command. Ported from builtin/replay.c.

use crate::commit::RevSortOrder;
use crate::object_name::repo_get_oid_committish;
use crate::parse_options::*;
use crate::refs::{RefValue, get_main_ref_store};
use crate::replay::{ReplayResult, ReplayRevisionsOptions, replay_revisions};
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, setup_revisions};
use crate::stdio::exit;
use crate::usage::b;
use std::cell::{Cell, RefCell};

const REPLAY_USAGE: &[&str] = &["(EXPERIMENTAL!) git replay \
    ([--contained] --onto=<newbase> | --advance=<branch> | --revert=<branch>)\n\
    [--ref=<ref>] [--ref-action=<mode>] [--linearize] <revision-range>"];

/// Whether to update the references instead of printing the updates.
fn parse_ref_action_mode(ref_action: &[u8], source: &str) -> bool {
    match ref_action {
        b"update" => true,
        b"print" => false,
        _ => die!("invalid {} value: '{}'", source, b(ref_action)),
    }
}

fn get_ref_action_mode(repo: &'static Repository, ref_action: Option<&[u8]>) -> bool {
    // Command line option takes precedence
    if let Some(ref_action) = ref_action {
        return parse_ref_action_mode(ref_action, "--ref-action");
    }
    repo.config_get_string_tmp("replay.refAction").is_none_or(|value| parse_ref_action_mode(&value, "replay.refAction"))
}

/// Publishes the updates, or prints them for `git update-ref --stdin`.
pub(super) fn apply_ref_updates(
    repo: &'static Repository,
    result: &ReplayResult,
    reflog_msg: &[u8],
    update: bool,
) -> i32 {
    if !update {
        for u in result {
            printf!("update {} {} {}\n", b(&u.refname), u.new_oid, u.old_oid);
        }
        return 0;
    }
    let mut err = Vec::new();
    let mut transaction = get_main_ref_store(repo).transaction_begin(0);
    for u in result {
        let (new, old) = (RefValue::Oid(&u.new_oid), RefValue::Oid(&u.old_oid));
        if transaction.update(&u.refname, Some(new), Some(old), 0, Some(reflog_msg), &mut err).is_err() {
            return error!("failed to update ref '{}': {}", b(&u.refname), b(&err));
        }
    }
    if transaction.commit(&mut err).is_err() {
        return error!("failed to commit ref transaction: {}", b(&err));
    }
    0
}

pub fn cmd_replay(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let repo = the_repository();
    let string = || RefCell::new(None::<Vec<u8>>);
    let (onto, advance, revert, ref_, ref_action) = (string(), string(), string(), string(), string());
    let contained = Cell::new(false);
    let linearize = Cell::new(false);
    let options = [
        opt_bool(0, "contained", &contained, "update all branches that point at commits in <revision-range>"),
        opt_string(0, "onto", &onto, "revision", "replay onto given commit").flags(PARSE_OPT_NONEG),
        opt_string(0, "advance", &advance, "branch", "make replay advance given branch").flags(PARSE_OPT_NONEG),
        opt_string(0, "revert", &revert, "branch", "revert commits onto given branch").flags(PARSE_OPT_NONEG),
        opt_string(0, "ref", &ref_, "branch", "reference to update with result").flags(PARSE_OPT_NONEG),
        opt_string(0, "ref-action", &ref_action, "mode", "control ref update behavior (update|print)")
            .flags(PARSE_OPT_NONEG),
        opt_bool(0, "linearize", &linearize, "drop merge commits, replaying only non-merge commits"),
    ];
    parse_options(&mut args, prefix, &options, REPLAY_USAGE, PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT);

    let opts = ReplayRevisionsOptions {
        advance: advance.take(),
        onto: onto.take(),
        ref_: ref_.take(),
        revert: revert.take(),
        contained: contained.get(),
        linearize: linearize.get(),
        ..Default::default()
    };
    let (has_onto, has_advance, has_revert) = (opts.onto.is_some(), opts.advance.is_some(), opts.revert.is_some());

    // Exactly one mode must be specified
    if !has_onto && !has_advance && !has_revert {
        error!("exactly one of --onto, --advance, or --revert is required");
        usage_with_options(REPLAY_USAGE, &options);
    }

    die_for_incompatible_opts(&[(has_onto, "--onto"), (has_advance, "--advance"), (has_revert, "--revert")]);
    die_for_incompatible_opts(&[(has_advance, "--advance"), (opts.contained, "--contained")]);
    die_for_incompatible_opts(&[(has_revert, "--revert"), (opts.contained, "--contained")]);
    die_for_incompatible_opts(&[(opts.ref_.is_some(), "--ref"), (opts.contained, "--contained")]);
    die_for_incompatible_opts(&[(opts.linearize, "--linearize"), (opts.contained, "--contained")]);

    // Parse ref action mode from command line or config
    let update = get_ref_action_mode(repo, ref_action.take().as_deref());

    // Cherry-pick/rebase need oldest-first ordering so that each
    // replayed commit can build on its already-replayed parent.
    // Revert needs newest-first ordering (like git revert) to
    // reduce conflicts by peeling off changes from the top.
    let desired_reverse = !has_revert;

    // Set desired values for rev walking options here. If they
    // are changed by some user specified option in setup_revisions()
    // below, we will detect that below and then warn.
    //
    // TODO: In the future we might want to either die(), or allow
    // some options changing these values if we think they could
    // be useful.
    let mut revs = RevInfo::new(repo, prefix);
    revs.reverse = desired_reverse;
    revs.sort_order = RevSortOrder::InGraphOrder;
    revs.topo_order = true;
    revs.simplify_history = false;

    let args = setup_revisions(args, &mut revs, None);
    if let Some(arg) = args.get(1) {
        error!("unrecognized argument: {}", b(arg));
        exit(128);
    }

    // Detect and warn if we override some user specified rev
    // walking options.
    let overridden = [
        (revs.reverse != desired_reverse, "reverse"),
        (revs.sort_order != RevSortOrder::InGraphOrder, "sort_order"),
        (!revs.topo_order, "topo_order"),
        (revs.simplify_history, "simplify_history"),
    ];
    for (_, name) in overridden.iter().filter(|(changed, _)| *changed) {
        warning!("some rev walking options will be overridden as '{}' bit in 'struct rev_info' will be forced", name);
    }
    revs.reverse = desired_reverse;
    revs.sort_order = RevSortOrder::InGraphOrder;
    revs.topo_order = true;
    revs.simplify_history = false;

    let mut result = ReplayResult::new();
    let mut ret = replay_revisions(&mut revs, &opts, &mut result);
    if ret == 0 {
        // Build reflog message
        let reflog_msg = match (&opts.revert, &opts.advance, &opts.onto) {
            (Some(revert), _, _) => [b"replay --revert ", &revert[..]].concat(),
            (_, Some(advance), _) => [b"replay --advance ", &advance[..]].concat(),
            (_, _, onto) => {
                let Some(oid) = onto.as_ref().and_then(|onto| repo_get_oid_committish(repo, onto)) else {
                    BUG!("--onto commit should have been resolved beforehand already")
                };
                format!("replay --onto {oid}").into_bytes()
            }
        };
        ret = apply_ref_updates(repo, &result, &reflog_msg, update);
    }
    if ret < 0 {
        exit(128);
    }
    ret
}
