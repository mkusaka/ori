//! `git push`. Ported from builtin/push.c.

use crate::advice::{Advice, advice_enabled};
use crate::color::{GIT_COLOR_RED, GIT_COLOR_RESET, GitColorbool, color_parse, git_config_colorbool, want_color_fd};
use crate::config::{KeyValueInfo, config_error_nonbool, git_config_bool, repo_config};
use crate::cstdlib::StrCase;
use crate::environment::{BranchTrack, PushDefault, git_default_config};
use crate::gettext::translated;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_ipversion, opt_string_list, opt_verbosity};
use crate::path::file_exists;
use crate::pkt_line::packet_trace_identity;
use crate::refspec::{Refspec, RefspecItem};
use crate::remote::{
    BranchRef, PushCasOption, RefPtr, RemoteRef, add_remote_or_group, branch_get, count_refspec_match, get_local_heads,
    pushremote_get, remote_for_branch, remote_get,
};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, run_command};
use crate::send_pack::PushCert;
use crate::stdio::exit;
use crate::string_list::StringList;
use crate::submodule::SubmoduleRecurseMode;
use crate::submodule_config::parse_push_recurse_submodules_arg;
use crate::trace2;
use crate::transport::*;
use crate::usage::b;
use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

const USAGE: &[&str] = &["git push [<options>] [<repository> [<refspec>...]]"];

/// What the configuration and the options set.
struct Push {
    use_color: Cell<GitColorbool>,
    color_reset: RefCell<Vec<u8>>,
    color_error: RefCell<Vec<u8>>,
    thin: Cell<bool>,
    deleterefs: Cell<bool>,
    receivepack: RefCell<OptString>,
    verbosity: Cell<i32>,
    progress: Cell<Option<bool>>,
    recurse_submodules: Cell<SubmoduleRecurseMode>,
    family: Cell<TransportFamily>,
    cas: RefCell<PushCasOption>,
    /// `TRANSPORT_PUSH_*`
    flags: Cell<u32>,
    push_options_config: RefCell<StringList>,
}

impl Default for Push {
    fn default() -> Self {
        Push {
            use_color: Cell::default(),
            color_reset: RefCell::new(GIT_COLOR_RESET.to_vec()),
            color_error: RefCell::new(GIT_COLOR_RED.to_vec()),
            thin: Cell::new(true),
            deleterefs: Cell::default(),
            receivepack: RefCell::default(),
            verbosity: Cell::default(),
            progress: Cell::default(),
            recurse_submodules: Cell::new(SubmoduleRecurseMode::Default),
            family: Cell::new(TransportFamily::All),
            cas: RefCell::default(),
            flags: Cell::default(),
            push_options_config: RefCell::default(),
        }
    }
}

fn refspec_append_mapped(refspec: &mut Refspec, ref_: &[u8], remote: RemoteRef, matched: &RefPtr) {
    let push = remote.push.borrow();
    if !push.items.is_empty() {
        let mut query = RefspecItem { src: Some(matched.name.clone()), ..Default::default() };
        if push.find_match(&mut query)
            && let (Some(src), Some(dst)) = (&query.src, &query.dst)
        {
            refspec.append(&xstrfmt!("{}{}:{}", if query.force { "+" } else { "" }, b(src), b(dst)));
            return;
        }
    }

    if the_repository().cfg().push_default.get() == PushDefault::Upstream
        && let Some(branch_name) = matched.name.strip_prefix(b"refs/heads/")
        && let Some(branch) = branch_get(Some(branch_name))
        && let [RefspecItem { src: Some(src), .. }] = branch.merge.borrow().as_slice()
    {
        refspec.append(&xstrfmt!("{}:{}", b(ref_), b(src)));
        return;
    }

    refspec.append(ref_);
}

fn set_refspecs(rs: &mut Refspec, refs: &[Vec<u8>], deleterefs: bool, remote: RemoteRef) {
    let local_refs = OnceCell::new();
    let mut refs = refs.iter();
    while let Some(ref_) = refs.next() {
        if ref_ == b"tag" {
            let Some(tag) = refs.next() else { die!("tag shorthand without <tag>") };
            rs.append(&xstrfmt!("{}refs/tags/{}", if deleterefs { ":" } else { "" }, b(tag)));
        } else if deleterefs {
            if ref_.contains(&b':') || ref_.is_empty() {
                die!("--delete only accepts plain target ref names");
            }
            rs.append(&xstrfmt!(":{}", b(ref_)));
        } else if ref_.contains(&b':') {
            rs.append(ref_);
        } else {
            // Does "ref_" uniquely name our ref?
            match count_refspec_match(ref_, local_refs.get_or_init(get_local_heads)) {
                (1, Some(matched)) => refspec_append_mapped(rs, ref_, remote, &matched),
                _ => rs.append(ref_),
            }
        }
    }
}

fn die_push_simple(upstream: &[u8], remote: RemoteRef) -> ! {
    // There's no point in using shorten_unambiguous_ref() here, as the
    // ambiguity would be on the remote side, not what we have locally. Plus,
    // this is supposed to be the simple mode. If the user is doing something
    // crazy like setting upstream to a non-branch, we should probably be
    // showing them the big ugly fully qualified ref.
    let short_upstream = upstream.strip_prefix(b"refs/heads/").unwrap_or(upstream);
    let cfg = the_repository().cfg();
    // Don't show advice for people who explicitly set push.default.
    let advice_pushdefault_maybe = if cfg.push_default.get() == PushDefault::Unspecified {
        tr!("\nTo choose either option permanently, see push.default in 'git help config'.\n")
    } else {
        tr!("")
    };
    let advice_automergesimple_maybe = if cfg.branch_track.get() != BranchTrack::Simple {
        tr!("\nTo avoid automatically configuring an upstream branch when its name\n\
             won't match the local branch, see option 'simple' of branch.autoSetupMerge\n\
             in 'git help config'.\n")
    } else {
        tr!("")
    };
    die!(
        "The upstream branch of your current branch does not match\n\
         the name of your current branch.  To push to the upstream branch\n\
         on the remote, use\n\
         \n\
         \x20   git push {0} HEAD:{1}\n\
         \n\
         To push to the branch of the same name on the remote, use\n\
         \n\
         \x20   git push {0} HEAD\n\
         {2}{3}",
        b(remote.name),
        b(short_upstream),
        advice_pushdefault_maybe,
        advice_automergesimple_maybe
    );
}

fn get_upstream_ref(flags: u32, branch: BranchRef, remote_name: &[u8]) -> Vec<u8> {
    let auto_upstream = flags & TRANSPORT_PUSH_AUTO_UPSTREAM != 0;
    let merge = branch.merge.borrow();
    if merge.is_empty() && auto_upstream {
        // If missing, assume same; set_upstream will be defined later.
        return branch.refname.to_vec();
    }
    if merge.is_empty() || branch.remote_name.borrow().is_none() {
        die!(
            "The current branch {0} has no upstream branch.\n\
             To push the current branch and set the remote as upstream, use\n\
             \n\
             \x20   git push --set-upstream {1} {0}\n{2}",
            b(branch.name),
            b(remote_name),
            if auto_upstream {
                tr!("")
            } else {
                tr!("\nTo have this happen automatically for branches without a tracking\n\
                     upstream, see 'push.autoSetupRemote' in 'git help config'.\n")
            }
        );
    }
    let [merge] = merge.as_slice() else {
        die!("The current branch {} has multiple upstream branches, refusing to push.", b(branch.name));
    };
    merge.src.clone().unwrap_or_default()
}

fn setup_default_push_refspecs(rs: &mut Refspec, flags: &mut u32, remote: RemoteRef) {
    let push_default = the_repository().cfg().push_default.get();
    match push_default {
        PushDefault::Matching => {
            rs.append(b":");
            return;
        }
        PushDefault::Nothing => {
            die!("You didn't specify any refspecs to push, and push.default is \"nothing\".")
        }
        _ => {}
    }

    let Some(branch) = branch_get(None) else {
        die!(
            "You are not currently on a branch.\n\
             To push the history leading to the current (detached HEAD)\n\
             state now, use\n\
             \n\
             \x20   git push {} HEAD:<name-of-remote-branch>\n",
            b(remote.name)
        );
    };

    let mut dst = branch.refname.to_vec();
    let same_remote = remote.name == remote_for_branch(Some(branch)).0;
    match push_default {
        PushDefault::Upstream => {
            if !same_remote {
                die!(
                    "You are pushing to remote '{}', which is not the upstream of\n\
                     your current branch '{}', without telling me what to push\n\
                     to update which remote branch.",
                    b(remote.name),
                    b(branch.name)
                );
            }
            dst = get_upstream_ref(*flags, branch, remote.name);
        }
        PushDefault::Current => {}
        _ => {
            if same_remote {
                let upstream = get_upstream_ref(*flags, branch, remote.name);
                if upstream != branch.refname {
                    die_push_simple(&upstream, remote);
                }
            }
        }
    }

    // This is a default push - if auto-upstream is enabled and there is no
    // upstream defined, then set it (with options 'simple', 'upstream', and
    // 'current').
    if *flags & TRANSPORT_PUSH_AUTO_UPSTREAM != 0 && branch.merge.borrow().is_empty() {
        *flags |= TRANSPORT_PUSH_SET_UPSTREAM;
    }

    rs.append(&xstrfmt!("{}:{}", b(branch.refname), b(&dst)));
}

/// Explains why the remote or `match_push_refs()` rejected updates.
fn advise_rejected(reject_reasons: u32) {
    let advices = [
        (
            REJECT_NON_FF_HEAD,
            Advice::PushNonFfCurrent,
            "Updates were rejected because the tip of your current branch is behind\n\
             its remote counterpart. If you want to integrate the remote changes,\n\
             use 'git pull' before pushing again.\n\
             See the 'Note about fast-forwards' in 'git push --help' for details.",
        ),
        (
            REJECT_NON_FF_OTHER,
            Advice::PushNonFfMatching,
            "Updates were rejected because a pushed branch tip is behind its remote\n\
             counterpart. If you want to integrate the remote changes, use 'git pull'\n\
             before pushing again.\n\
             See the 'Note about fast-forwards' in 'git push --help' for details.",
        ),
        (
            REJECT_ALREADY_EXISTS,
            Advice::PushAlreadyExists,
            "Updates were rejected because the tag already exists in the remote.",
        ),
        (
            REJECT_FETCH_FIRST,
            Advice::PushFetchFirst,
            "Updates were rejected because the remote contains work that you do not\n\
             have locally. This is usually caused by another repository pushing to\n\
             the same ref. If you want to integrate the remote changes, use\n\
             'git pull' before pushing again.\n\
             See the 'Note about fast-forwards' in 'git push --help' for details.",
        ),
        (
            REJECT_NEEDS_FORCE,
            Advice::PushNeedsForce,
            "You cannot update a remote ref that points at a non-commit object,\n\
             or update a remote ref to make it point at a non-commit object,\n\
             without using the '--force' option.\n",
        ),
        (
            REJECT_REF_NEEDS_UPDATE,
            Advice::PushRefNeedsUpdate,
            "Updates were rejected because the tip of the remote-tracking branch has\n\
             been updated since the last checkout. If you want to integrate the\n\
             remote changes, use 'git pull' before pushing again.\n\
             See the 'Note about fast-forwards' in 'git push --help' for details.",
        ),
    ];
    let Some((_, advice, message)) = advices.into_iter().find(|(reason, ..)| reject_reasons & reason != 0) else {
        return;
    };
    if advice_enabled(advice) && advice_enabled(Advice::PushUpdateRejected) {
        advise!("{}", translated(message));
    }
}

impl Push {
    fn set_flags(&self, set: u32, clear: u32) {
        self.flags.set(self.flags.get() & !clear | set);
    }

    fn set_flag(&self, flag: u32, on: bool) {
        self.set_flags(if on { flag } else { 0 }, flag);
    }

    fn set_push_cert(&self, cert: PushCert) {
        self.set_flag(TRANSPORT_PUSH_CERT_ALWAYS, matches!(cert, PushCert::Always));
        self.set_flag(TRANSPORT_PUSH_CERT_IF_ASKED, matches!(cert, PushCert::IfAsked));
    }

    fn color(&self, color: &RefCell<Vec<u8>>) -> Vec<u8> {
        if want_color_fd(2, self.use_color.get(), || false) { color.borrow().clone() } else { Vec::new() }
    }

    fn push_with_options(&self, mut transport: Transport, rs: &mut Refspec, flags: u32) -> bool {
        let anon_url = transport_anonymize_url(&transport.url);
        let verbosity = self.verbosity.get();
        transport.set_verbosity(verbosity, self.progress.get());
        transport.family = self.family.get();

        if let Some(receivepack) = self.receivepack.borrow().as_deref() {
            transport.set_option(TRANS_OPT_RECEIVEPACK, Some(receivepack));
        }
        transport.set_option(TRANS_OPT_THIN, self.thin.get().then_some(b"yes"));

        let cas = self.cas.borrow();
        if !cas.is_empty() {
            let Some(options) = transport.smart_options() else {
                die!("underlying transport does not support --{} option", "force-with-lease");
            };
            options.cas = Some(Rc::new(cas.clone()));
        }

        if verbosity > 0 {
            eprintf!(_("Pushing to {}\n"), b(&anon_url));
        }
        let repo = the_repository();
        trace2::region_enter("push", "transport_push", Some(repo));
        let (mut err, reject_reasons) = transport.push(repo, rs, flags);
        trace2::region_leave("push", "transport_push", Some(repo));
        if err != 0 {
            eprintf!("{}", b(&self.color(&self.color_error)));
            error!("failed to push some refs to '{}'", b(&anon_url));
            eprintf!("{}", b(&self.color(&self.color_reset)));
        }

        err |= transport.disconnect();
        if err == 0 {
            return true;
        }
        advise_rejected(reject_reasons);
        false
    }

    fn do_push(&self, mut rs: Refspec, mut flags: u32, push_options: &StringList, remote: RemoteRef) -> i32 {
        if !push_options.is_empty() {
            flags |= TRANSPORT_PUSH_OPTIONS;
        }

        if rs.items.is_empty() && flags & TRANSPORT_PUSH_ALL == 0 {
            if !remote.push.borrow().items.is_empty() {
                rs = remote.push.borrow().clone();
            } else if flags & TRANSPORT_PUSH_MIRROR == 0 {
                setup_default_push_refspecs(&mut rs, &mut flags, remote);
            }
        }
        let mut errs = 0;
        let urls = remote.push_urls().clone();
        for url in &urls {
            let mut transport = Transport::new(remote, Some(url));
            if flags & TRANSPORT_PUSH_OPTIONS != 0 {
                transport.push_options = Some(push_options.clone());
            }
            if !self.push_with_options(transport, &mut rs, flags) {
                errs = 1;
            }
        }
        errs
    }

    fn option_parse_recurse_submodules(&self, long_name: &[u8], arg: Option<&[u8]>, unset: bool) -> i32 {
        let mode = &self.recurse_submodules;
        if unset {
            mode.set(SubmoduleRecurseMode::Off);
        } else if arg != Some(b"only-is-on-demand") {
            mode.set(parse_push_recurse_submodules_arg(long_name, arg));
        } else if mode.get() == SubmoduleRecurseMode::Only {
            warning!("recursing into submodule with push.recurseSubmodules=only; using on-demand instead");
            mode.set(SubmoduleRecurseMode::OnDemand);
        }
        0
    }

    fn config(&self, k: &[u8], v: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        match k {
            b"push.followtags" => {
                self.set_flag(TRANSPORT_PUSH_FOLLOW_TAGS, git_config_bool(k, v));
                return 0;
            }
            b"push.autosetupremote" => {
                if git_config_bool(k, v) {
                    self.set_flag(TRANSPORT_PUSH_AUTO_UPSTREAM, true);
                }
                return 0;
            }
            b"push.gpgsign" => match PushCert::parse(v) {
                Some(cert) => self.set_push_cert(cert),
                None => return error!("invalid value for '{}'", b(k)),
            },
            b"push.recursesubmodules" => self.recurse_submodules.set(parse_push_recurse_submodules_arg(k, v)),
            b"submodule.recurse" => self.recurse_submodules.set(if git_config_bool(k, v) {
                SubmoduleRecurseMode::OnDemand
            } else {
                SubmoduleRecurseMode::Off
            }),
            b"push.pushoption" => return parse_transport_option(k, v, &mut self.push_options_config.borrow_mut()),
            b"color.push" => {
                self.use_color.set(git_config_colorbool(Some(k), v, git_config_bool));
                return 0;
            }
            b"push.useforceifincludes" => {
                self.set_flag(TRANSPORT_PUSH_FORCE_IF_INCLUDES, git_config_bool(k, v));
                return 0;
            }
            _ => {
                if let Some(slot_name) = k.strip_prefix(b"color.push.") {
                    let slot = match slot_name {
                        name if name.strcaseeq(b"reset") => &self.color_reset,
                        name if name.strcaseeq(b"error") => &self.color_error,
                        _ => return 0,
                    };
                    let Some(v) = v else { return config_error_nonbool(k) };
                    let Some(color) = color_parse(v) else { return -1 };
                    *slot.borrow_mut() = color;
                    return 0;
                }
            }
        }
        git_default_config(k, v, kvi)
    }

    /// Runs one `git push` for each remote.
    fn push_multiple(&self, list: &StringList, push_options: &StringList, tags: bool, refspecs: &[Vec<u8>]) -> i32 {
        let flags = self.flags.get();
        let mut argv = vec![b"push".to_vec()];
        for (flag, arg) in [
            (TRANSPORT_PUSH_FORCE, "--force"),
            (TRANSPORT_PUSH_DRY_RUN, "--dry-run"),
            (TRANSPORT_PUSH_PORCELAIN, "--porcelain"),
            (TRANSPORT_PUSH_PRUNE, "--prune"),
            (TRANSPORT_PUSH_NO_HOOK, "--no-verify"),
            (TRANSPORT_PUSH_FOLLOW_TAGS, "--follow-tags"),
            (TRANSPORT_PUSH_SET_UPSTREAM, "--set-upstream"),
            (TRANSPORT_PUSH_FORCE_IF_INCLUDES, "--force-if-includes"),
            (TRANSPORT_PUSH_ALL, "--all"),
            (TRANSPORT_PUSH_MIRROR, "--mirror"),
        ] {
            if flags & flag != 0 {
                argv.push(arg.into());
            }
        }
        let mut push = |arg: &str| argv.push(arg.into());

        if flags & TRANSPORT_PUSH_CERT_ALWAYS != 0 {
            push("--signed=yes");
        } else if flags & TRANSPORT_PUSH_CERT_IF_ASKED != 0 {
            push("--signed=if-asked");
        }
        if !self.thin.get() {
            push("--no-thin");
        }
        if self.deleterefs.get() {
            push("--delete");
        }
        if let Some(receivepack) = self.receivepack.borrow().as_deref() {
            argv.push(xstrfmt!("--receive-pack={}", b(receivepack)));
        }
        let mut push = |arg: &str| argv.push(arg.into());
        let verbosity = self.verbosity.get();
        if verbosity >= 2 {
            push("-v");
        }
        if verbosity >= 1 {
            push("-v");
        } else if verbosity < 0 {
            push("-q");
        }
        match self.progress.get() {
            Some(true) => push("--progress"),
            Some(false) => push("--no-progress"),
            None => {}
        }
        match self.family.get() {
            TransportFamily::Ipv4 => push("--ipv4"),
            TransportFamily::Ipv6 => push("--ipv6"),
            TransportFamily::All => {}
        }
        match self.recurse_submodules.get() {
            SubmoduleRecurseMode::Check => push("--recurse-submodules=check"),
            SubmoduleRecurseMode::OnDemand => push("--recurse-submodules=on-demand"),
            SubmoduleRecurseMode::Only => push("--recurse-submodules=only"),
            SubmoduleRecurseMode::Off => push("--recurse-submodules=no"),
            _ => {}
        }
        if tags {
            push("--tags");
        }
        argv.extend(push_options.strings().map(|option| xstrfmt!("--push-option={}", b(option))));
        for entry in &self.cas.borrow().entry {
            argv.push(if entry.use_tracking {
                xstrfmt!("--force-with-lease={}", b(&entry.refname))
            } else if !entry.expect.is_null() {
                xstrfmt!("--force-with-lease={}:{}", b(&entry.refname), entry.expect)
            } else {
                b"--force-with-lease".to_vec()
            });
        }

        let mut result = 0;
        for name in list.strings() {
            let mut cmd = ChildProcess { git_cmd: true, ..Default::default() };
            cmd.args.extend_from_slice(&argv);
            cmd.args.push(name.to_vec());
            cmd.args.extend_from_slice(refspecs);
            if verbosity >= 0 {
                printf!(_("Pushing to {}\n"), b(name));
            }
            if run_command(&mut cmd) != 0 {
                error!("could not push to {}", b(name));
                result = 1;
            }
        }
        result
    }
}

fn die_if_repo_looks_like_ref(repo: &[u8]) {
    let Some(slash) = repo.iter().position(|&c| c == b'/') else { return };
    let (name, rest) = (&repo[..slash], &repo[slash + 1..]);
    if rest.is_empty() || file_exists(repo) || !remote_get(Some(name)).is_some_and(|remote| remote.is_configured(false))
    {
        return;
    }
    let code = die_message!("'{}' is not a valid push target", b(repo));
    advise_if_enabled!(Advice::PushRepoLooksLikeRef, "Did you mean to use: git push {} {}?", b(name), b(rest));
    exit(code);
}

pub fn cmd_push(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let push = Push::default();
    let flags = &push.flags;
    let tags = Cell::new(false);
    let push_cert = Cell::new(None);
    let repo = RefCell::new(OptString::None);
    let push_options_cmdline = RefCell::new(StringList::new());

    let mut options = opt_verbosity(&push.verbosity).to_vec();
    options.extend([
        opt_string(0, "repo", &repo, "repository", "repository"),
        opt_bit(0, "all", flags, "push all branches", TRANSPORT_PUSH_ALL),
        opt_alias(0, "branches", "all"),
        opt_bit(0, "mirror", flags, "mirror all refs", TRANSPORT_PUSH_MIRROR | TRANSPORT_PUSH_FORCE),
        opt_bool(b'd', "delete", &push.deleterefs, "delete refs"),
        opt_bool(0, "tags", &tags, "push tags (can't be used with --all or --branches or --mirror)"),
        opt_bit(b'n', "dry-run", flags, "dry run", TRANSPORT_PUSH_DRY_RUN),
        opt_bit(0, "porcelain", flags, "machine-readable output", TRANSPORT_PUSH_PORCELAIN),
        opt_bit(b'f', "force", flags, "force updates", TRANSPORT_PUSH_FORCE),
        opt_callback(
            0,
            "force-with-lease",
            "<refname>:<expect>",
            "require old value of ref to be at this value",
            |_, arg, unset| push.cas.borrow_mut().parse(arg, unset),
        )
        .flags(PARSE_OPT_OPTARG | PARSE_OPT_LITERAL_ARGHELP),
        opt_bit(
            0,
            TRANS_OPT_FORCE_IF_INCLUDES,
            flags,
            "require remote updates to be integrated locally",
            TRANSPORT_PUSH_FORCE_IF_INCLUDES,
        ),
        opt_callback(
            0,
            "recurse-submodules",
            "(check|on-demand|no)",
            "control recursive pushing of submodules",
            |opt, arg, unset| push.option_parse_recurse_submodules(opt.long(), arg, unset),
        ),
        opt_bool(0, "thin", &push.thin, "use thin pack").flags(PARSE_OPT_NOCOMPLETE),
        opt_string(0, "receive-pack", &push.receivepack, "receive-pack", "receive pack program"),
        opt_string(0, "exec", &push.receivepack, "receive-pack", "receive pack program"),
        opt_bit(b'u', "set-upstream", flags, "set upstream for git pull/status", TRANSPORT_PUSH_SET_UPSTREAM),
        opt_bool(0, "progress", &push.progress, "force progress reporting"),
        opt_bit(0, "prune", flags, "prune locally removed refs", TRANSPORT_PUSH_PRUNE),
        opt_bit(0, "no-verify", flags, "bypass pre-push hook", TRANSPORT_PUSH_NO_HOOK),
        opt_bit(0, "follow-tags", flags, "push missing but relevant tags", TRANSPORT_PUSH_FOLLOW_TAGS),
        opt_callback(0, "signed", "(yes|no|if-asked)", "GPG sign the push", |_, arg, unset| {
            push_cert.set(Some(PushCert::parse_option("signed", arg, unset)));
            0
        })
        .flags(PARSE_OPT_OPTARG),
        opt_bit(0, "atomic", flags, "request atomic transaction on remote side", TRANSPORT_PUSH_ATOMIC),
        opt_string_list(b'o', "push-option", &push_options_cmdline, "server-specific", "option to transmit"),
    ]);
    options.extend(opt_ipversion(&push.family, TransportFamily::Ipv4, TransportFamily::Ipv6));

    packet_trace_identity(b"push");
    repo_config(Some(the_repository()), &mut |k, v, kvi| push.config(k, v, kvi));
    parse_options(&mut args, prefix, &options, USAGE, 0);
    let push_options = if push_options_cmdline.borrow().is_empty() {
        push.push_options_config.borrow()
    } else {
        push_options_cmdline.borrow()
    };
    if let Some(cert) = push_cert.get() {
        push.set_push_cert(cert);
    }

    let deleterefs = push.deleterefs.get();
    die_for_incompatible_opts(&[
        (deleterefs, "--delete"),
        (tags.get(), "--tags"),
        (flags.get() & TRANSPORT_PUSH_ALL != 0, "--all/--branches"),
        (flags.get() & TRANSPORT_PUSH_MIRROR != 0, "--mirror"),
    ]);
    if deleterefs && args.len() < 2 {
        die!("--delete doesn't make sense without any refs");
    }

    push.set_flags(
        match push.recurse_submodules.get() {
            SubmoduleRecurseMode::Check => TRANSPORT_RECURSE_SUBMODULES_CHECK,
            SubmoduleRecurseMode::OnDemand => TRANSPORT_RECURSE_SUBMODULES_ON_DEMAND,
            SubmoduleRecurseMode::Only => TRANSPORT_RECURSE_SUBMODULES_ONLY,
            _ => 0,
        },
        0,
    );

    let repo = args.first().cloned().or_else(|| repo.borrow().clone());
    let mut remote_group = StringList::new();
    if let Some(repo) = &repo {
        if !add_remote_or_group(repo, &mut remote_group) {
            // Check the advice up front to avoid the remote lookup when the
            // hint is off. The helper still calls advise_if_enabled!() so the
            // hint carries the standard "disable this message" instructions.
            if advice_enabled(Advice::PushRepoLooksLikeRef) {
                die_if_repo_looks_like_ref(repo);
            }

            // Not a configured remote name or group name. Try treating it as a
            // direct URL or path, for which pushremote_get() creates an
            // anonymous remote.
            let Some(remote) = pushremote_get(Some(repo)) else { die!("bad repository '{}'", b(repo)) };
            remote_group.append(remote.name);
        }
    } else {
        let Some(remote) = pushremote_get(None) else {
            die!(
                "No configured push destination.\n\
                 Either specify the URL from the command-line or configure a remote repository using\n\
                 \n\
                 \x20   git remote add <name> <url>\n\
                 \n\
                 and then push using the remote name\n\
                 \n\
                 \x20   git push <name>\n\
                 \n\
                 To push to multiple remotes at once, configure a remote group using\n\
                 \n\
                 \x20   git config remotes.<groupname> \"<remote1> <remote2>\"\n\
                 \n\
                 and then push using the group name\n\
                 \n\
                 \x20   git push <groupname>\n"
            );
        };
        remote_group.append(remote.name);
    }

    if !push.cas.borrow().is_empty() && flags.get() & TRANSPORT_PUSH_FORCE_IF_INCLUDES != 0 {
        push.cas.borrow_mut().use_force_if_includes = true;
    }
    if push_options.strings().any(|option| option.contains(&b'\n')) {
        die!("push options must not have new line characters");
    }

    let refspecs = args.get(1..).unwrap_or_default();
    let rc = if let [item] = remote_group.items.as_slice() {
        // Single remote (the common case): push directly in this process.
        let Some(remote) = pushremote_get(Some(&item.string)) else {
            die!("no such remote or remote group: {}", b(&item.string));
        };
        let mut flags = flags.get();
        if remote.mirror.get() {
            flags |= TRANSPORT_PUSH_MIRROR | TRANSPORT_PUSH_FORCE;
        }
        if flags & TRANSPORT_PUSH_ALL != 0 && !refspecs.is_empty() {
            die!("--all can't be combined with refspecs");
        }
        if flags & TRANSPORT_PUSH_MIRROR != 0 && !refspecs.is_empty() {
            die!("--mirror can't be combined with refspecs");
        }

        let mut rs = Refspec::new_push(the_repository().hash_algo());
        if tags.get() {
            rs.append(b"refs/tags/*");
        }
        set_refspecs(&mut rs, refspecs, deleterefs, remote);
        push.do_push(rs, flags, &push_options, remote)
    } else {
        // Options that only make sense for a single transport connection are
        // rejected here.
        if flags.get() & TRANSPORT_PUSH_ATOMIC != 0 {
            die!("--atomic can only be used when pushing to one remote");
        }
        push.push_multiple(&remote_group, &push_options, tags.get(), refspecs)
    };
    if rc == -1 {
        usage_with_options(USAGE, &options);
    }
    rc
}
