//! `git revert` and `git cherry-pick`. Ported from builtin/revert.c.
//!
//! Copyright (c) 2007 Johannes E. Schindelin
//!
//! Based on git-revert.sh, which is
//!
//! Copyright (c) 2005 Linus Torvalds
//! Copyright (c) 2005 Junio C Hamano

use crate::branch::remove_branch_state;
use crate::cstdlib::strtol;
use crate::environment::WARN_ON_AUTO_COMMENT_CHAR;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_cleanup, opt_noop_noarg, opt_strvec};
use crate::repository::{Repository, the_repository};
use crate::rerere::{RERERE_AUTOUPDATE, RERERE_NOAUTOUPDATE, opt_rerere_autoupdate};
use crate::revision::{RevInfo, SetupRevisionOpt, setup_revisions};
use crate::run_command::run_auto_maintenance;
use crate::sequencer::{
    ReplayAction, ReplayOpts, get_cleanup_mode, sequencer_continue, sequencer_pick_revisions, sequencer_remove_state,
    sequencer_rollback, sequencer_skip,
};
use crate::usage::b;
use std::cell::{Cell, RefCell};

const REVERT_USAGE: &[&str] = &[
    "git revert [--[no-]edit] [-n] [-m <parent-number>] [-s] [-S[<keyid>]] <commit>...",
    "git revert (--continue | --skip | --abort | --quit)",
];

const CHERRY_PICK_USAGE: &[&str] = &[
    "git cherry-pick [--edit] [-n] [-m <parent-number>] [-s] [-x] [--ff]\n                [-S[<keyid>]] <commit>...",
    "git cherry-pick (--continue | --skip | --abort | --quit)",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyAction {
    /// output errors and stop in the middle of a cherry-pick
    Stop,
    /// skip with a notice message
    Drop,
    /// keep recording as empty commits
    Keep,
}

fn verify_opt_compatible(me: &str, base_opt: &str, opts: &[(&str, bool)]) {
    if let Some((this_opt, _)) = opts.iter().find(|(_, given)| *given) {
        die!("{}: {} cannot be used with {}", me, this_opt, base_opt);
    }
}

fn run_sequencer(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, opts: &mut ReplayOpts) -> i32 {
    let r = the_repository();
    let picking = opts.action == ReplayAction::Pick;
    let usage = if picking { CHERRY_PICK_USAGE } else { REVERT_USAGE };
    let me = opts.action.name();

    let cmd = Cell::new(0);
    let cleanup_arg = RefCell::new(None);
    let bools = [const { Cell::new(0) }; 8];
    let [no_commit, signoff, record_origin, allow_ff, allow_empty, allow_empty_message, keep_redundant, reference] =
        &bools;
    reference.set(i32::from(opts.commit_use_reference));
    let edit = Cell::new(-1);
    let mainline = Cell::new(0);
    let rerere_auto = Cell::new(0);
    // The outer option tells whether the options are given at all.
    let strategy: RefCell<Option<Option<Vec<u8>>>> = RefCell::new(None);
    let gpg_sign: RefCell<Option<Option<Vec<u8>>>> = RefCell::new(None);
    let xopts = RefCell::new(Vec::new());
    let empty_opt = Cell::new(None);

    let mut options = vec![
        opt_cmdmode(0, "quit", &cmd, "end revert or cherry-pick sequence", i32::from(b'q')),
        opt_cmdmode(0, "continue", &cmd, "resume revert or cherry-pick sequence", i32::from(b'c')),
        opt_cmdmode(0, "abort", &cmd, "cancel revert or cherry-pick sequence", i32::from(b'a')),
        opt_cmdmode(0, "skip", &cmd, "skip current commit and continue", i32::from(b's')),
        opt_cleanup(&cleanup_arg),
        opt_bool(b'n', "no-commit", no_commit, "don't automatically commit"),
        opt_bool(b'e', "edit", &edit, "edit the commit message"),
        opt_noop_noarg(b'r', ""),
        opt_bool(b's', "signoff", signoff, "add a Signed-off-by trailer"),
        opt_callback(b'm', "mainline", "parent-number", "select mainline parent", |_, arg, unset| {
            if unset {
                mainline.set(0);
                return 0;
            }
            let arg = arg.unwrap_or_default();
            let (value, len) = strtol(arg);
            // The cast truncates like the assignment to an int in C.
            mainline.set(value as i32);
            if len != arg.len() || mainline.get() <= 0 {
                return error!("option `{}' expects a number greater than zero", "mainline");
            }
            0
        }),
        opt_rerere_autoupdate(&rerere_auto),
        opt_callback(0, "strategy", "strategy", "merge strategy", |_, arg, _| {
            *strategy.borrow_mut() = Some(arg.map(<[u8]>::to_vec));
            0
        }),
        opt_strvec(b'X', "strategy-option", &xopts, "option", "option for merge strategy"),
        opt_callback(b'S', "gpg-sign", "key-id", "GPG sign commit", |_, arg, unset| {
            *gpg_sign.borrow_mut() = Some(if unset { None } else { Some(arg.unwrap_or_default().to_vec()) });
            0
        })
        .flags(PARSE_OPT_OPTARG),
    ];
    if picking {
        options.extend([
            opt_bool(b'x', "", record_origin, "append commit name"),
            opt_bool(0, "ff", allow_ff, "allow fast-forward"),
            opt_bool(0, "allow-empty", allow_empty, "preserve initially empty commits"),
            opt_bool(0, "allow-empty-message", allow_empty_message, "allow commits with empty messages"),
            opt_bool(0, "keep-redundant-commits", keep_redundant, "deprecated: use --empty=keep instead"),
            opt_callback(0, "empty", "(stop|drop|keep)", "how to handle commits that become empty", |_, arg, _| {
                let arg = arg.unwrap_or_default();
                empty_opt.set(Some(match arg {
                    b"stop" => EmptyAction::Stop,
                    b"drop" => EmptyAction::Drop,
                    b"keep" => EmptyAction::Keep,
                    _ => return error!("invalid value for '{}': '{}'", "--empty", b(arg)),
                }));
                0
            })
            .flags(PARSE_OPT_NONEG),
        ]);
    } else {
        options.push(opt_bool(0, "reference", reference, "use the 'reference' format to refer to commits"));
    }

    parse_options(&mut args, prefix, &options, usage, PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT);

    r.settings_mut().command_requires_full_index = false;

    // Options that are not given keep what the configuration says.
    opts.no_commit |= no_commit.get() != 0;
    opts.signoff |= signoff.get() != 0;
    opts.record_origin |= record_origin.get() != 0;
    opts.allow_ff |= allow_ff.get() != 0;
    opts.allow_empty |= allow_empty.get() != 0;
    opts.allow_empty_message |= allow_empty_message.get() != 0;
    opts.commit_use_reference = reference.get() != 0;
    opts.edit = (edit.get() >= 0).then_some(edit.get() != 0);
    opts.mainline = mainline.get();
    opts.allow_rerere_auto = rerere_auto.get().cast_unsigned();
    opts.xopts.extend(xopts.take());

    if picking {
        opts.drop_redundant_commits = empty_opt.get() == Some(EmptyAction::Drop);
        opts.keep_redundant_commits = keep_redundant.get() != 0 || empty_opt.get() == Some(EmptyAction::Keep);
    }

    // implies allow_empty
    opts.allow_empty |= opts.keep_redundant_commits;

    if let Some(cleanup_arg) = cleanup_arg.borrow().as_deref() {
        opts.default_msg_cleanup = get_cleanup_mode(Some(cleanup_arg), true);
        opts.explicit_cleanup = true;
    }

    // Check for incompatible command line arguments
    let cmd = u8::try_from(cmd.get()).unwrap_or(0);
    if cmd != 0 {
        let this_operation = match cmd {
            b'q' => "--quit",
            b'c' => "--continue",
            b's' => "--skip",
            _ => "--abort",
        };

        verify_opt_compatible(
            me,
            this_operation,
            &[
                ("--no-commit", opts.no_commit),
                ("--signoff", opts.signoff),
                ("--mainline", opts.mainline != 0),
                // Upstream looks at the strategy before it has set it.
                ("--strategy", opts.strategy.is_some()),
                ("--strategy-option", !opts.xopts.is_empty()),
                ("-x", opts.record_origin),
                ("--ff", opts.allow_ff),
                ("--rerere-autoupdate", opts.allow_rerere_auto == RERERE_AUTOUPDATE),
                ("--no-rerere-autoupdate", opts.allow_rerere_auto == RERERE_NOAUTOUPDATE),
                ("--keep-redundant-commits", opts.keep_redundant_commits),
                ("--empty", empty_opt.get().is_some()),
            ],
        );
    }

    if opts.strategy.is_none() {
        opts.strategy = opts.default_strategy.take();
    }

    if opts.allow_ff {
        verify_opt_compatible(
            me,
            "--ff",
            &[
                ("--signoff", opts.signoff),
                ("--no-commit", opts.no_commit),
                ("-x", opts.record_origin),
                ("--edit", opts.edit == Some(true)),
            ],
        );
    }

    if cmd == 0 {
        let mut revs = RevInfo::new(r, None);
        revs.no_walk = true;
        revs.unsorted_input = true;
        if args.len() < 2 {
            usage_with_options(usage, &options);
        }
        if args[1] == b"-" {
            args[1] = b"@{-1}".to_vec();
        }
        let s_r_opt = SetupRevisionOpt { assume_dashdash: true, ..SetupRevisionOpt::default() };
        args = setup_revisions(args, &mut revs, Some(&s_r_opt));
        opts.revs = Some(revs);
    }

    if args.len() > 1 {
        usage_with_options(usage, &options);
    }

    if let Some(gpg_sign) = gpg_sign.take() {
        opts.gpg_sign = gpg_sign;
    }
    if let Some(strategy) = strategy.take() {
        opts.strategy = strategy;
    }

    let ret = match cmd {
        b'q' => {
            let ret = sequencer_remove_state(opts.action);
            if ret == 0 {
                remove_branch_state(r, 0);
            }
            return ret;
        }
        b'a' => return sequencer_rollback(r, opts),
        b'c' => sequencer_continue(r, opts),
        b's' => sequencer_skip(r, opts),
        _ => sequencer_pick_revisions(r, opts),
    };
    if ret == 0 {
        run_auto_maintenance(r, opts.quiet);
    }
    ret
}

fn run(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, action: ReplayAction) -> i32 {
    WARN_ON_AUTO_COMMENT_CHAR.set(true);
    let mut opts = ReplayOpts::new(action);
    opts.init_config();
    let res = run_sequencer(args, prefix, &mut opts);
    if res < 0 {
        if action == ReplayAction::Revert {
            die!("revert failed");
        }
        die!("cherry-pick failed");
    }
    res
}

pub fn cmd_revert(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    run(args, prefix, ReplayAction::Revert)
}

pub fn cmd_cherry_pick(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    run(args, prefix, ReplayAction::Pick)
}
