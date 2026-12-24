//! The upstream and the push destination of a branch.

use super::{
    BranchRef, RemoteOrigin, RemoteRef, RemoteState, get_main_ref_store, pushremote_for_branch, read_config,
    remotes_remote_get,
};
use crate::advice::{Advice, advice_enabled};
use crate::commit::{clear_commit_marks, lookup_commit_reference};
use crate::cstdlib::StrCase;
use crate::environment::PushDefault;
use crate::refs::refname_match;
use crate::repository::{Repository, the_repository};
use crate::revision::{ALL_REV_FLAGS, RevInfo, SYMMETRIC_LEFT, setup_revisions};
use crate::strmap::StrMap;
use crate::usage::b;

/// A name, or the message that tells why there is none.
type NameOrError = Result<Vec<u8>, Vec<u8>>;

/// Returns true if the given branch has merge configuration given.
pub fn branch_has_merge_config(branch: Option<BranchRef>) -> bool {
    branch.is_some_and(|branch| branch.set_merge.get())
}

pub fn branch_merge_matches(branch: Option<BranchRef>, i: usize, refname: &[u8]) -> bool {
    branch.is_some_and(|branch| {
        let merge = branch.merge.borrow();
        merge.get(i).is_some_and(|m| refname_match(m.src.as_deref().unwrap_or_default(), refname) != 0)
    })
}

fn no_branch() -> NameOrError {
    Err(tr!("HEAD does not point to a branch").0)
}

/// Returns the fully-qualified refname of the tracking branch for `branch`.
/// I.e., what "branch@{upstream}" would give you.
pub fn branch_get_upstream(branch: Option<BranchRef>) -> NameOrError {
    let Some(branch) = branch else { return no_branch() };
    let merge = branch.merge.borrow();
    let Some(merge) = merge.first() else {
        // no merge config; is it because the user didn't define any, or because
        // it is not a real branch, and get_branch auto-vivified it?
        return Err(if get_main_ref_store(the_repository()).ref_exists(branch.refname) {
            xstrfmt!(_("no upstream configured for branch '{}'"), b(branch.name))
        } else {
            xstrfmt!(_("no such branch: '{}'"), b(branch.name))
        });
    };
    merge.dst.clone().ok_or_else(|| {
        let src = merge.src.as_deref().unwrap_or_default();
        xstrfmt!(_("upstream branch '{}' not stored as a remote-tracking branch"), b(src))
    })
}

/// The configured remote that has the same single push URL as an unconfigured
/// one, if there is exactly one.
pub fn repo_remote_for_push_tracking(repo: &'static Repository, remote: RemoteRef) -> RemoteRef {
    if remote.origin.get() != RemoteOrigin::Unconfigured {
        return remote;
    }
    let push_urls = remote.push_urls();
    let [check_url] = push_urls.as_slice() else { return remote };
    let mut first_match = None;
    for candidate in repo.remote_state.remotes.borrow().iter().copied() {
        if std::ptr::eq(candidate, remote)
            || !candidate.is_configured(false)
            || !candidate.push_urls().contains(check_url)
        {
            continue;
        }
        if first_match.is_some() {
            return remote;
        }
        first_match = Some(candidate);
    }
    first_match.unwrap_or(remote)
}

fn tracking_for_push_dest(repo: &'static Repository, remote: RemoteRef, refname: &[u8]) -> NameOrError {
    let remote = repo_remote_for_push_tracking(repo, remote);
    let tracking = remote.fetch.borrow().apply(refname);
    tracking.ok_or_else(|| {
        let name = b(remote.name);
        xstrfmt!(_("push destination '{}' on remote '{}' has no local tracking branch"), b(refname), name)
    })
}

fn branch_get_push_simple(
    repo: &'static Repository,
    state: &RemoteState,
    remote: RemoteRef,
    branch: BranchRef,
) -> NameOrError {
    let mut up = None;
    if remote.name == state.remote_for_branch(Some(branch)).0 {
        up = Some(branch_get_upstream(Some(branch))?);
    }
    let cur = tracking_for_push_dest(repo, remote, branch.refname)?;
    if up.is_some_and(|up| up != cur) {
        return Err(tr!("cannot resolve 'simple' push to a single destination").0);
    }
    Ok(cur)
}

fn branch_get_push_1(repo: &'static Repository, state: &RemoteState, branch: BranchRef) -> NameOrError {
    let (remote_name, _) = state.pushremote_for_branch(Some(branch));
    let Some(remote) = remotes_remote_get(repo, Some(&remote_name)) else {
        return Err(xstrfmt!(_("branch '{}' has no remote for pushing"), b(branch.name)));
    };
    if !remote.push.borrow().items.is_empty() {
        let Some(dst) = remote.push.borrow().apply(branch.refname) else {
            let name = b(remote.name);
            return Err(xstrfmt!(_("push refspecs for '{}' do not include '{}'"), name, b(branch.name)));
        };
        return tracking_for_push_dest(repo, remote, &dst);
    }
    if remote.mirror.get() {
        return tracking_for_push_dest(repo, remote, branch.refname);
    }
    match repo.cfg().push_default.get() {
        PushDefault::Nothing => Err(tr!("push has no destination (push.default is 'nothing')").0),
        PushDefault::Matching | PushDefault::Current => tracking_for_push_dest(repo, remote, branch.refname),
        PushDefault::Upstream => branch_get_upstream(Some(branch)),
        PushDefault::Unspecified | PushDefault::Simple => branch_get_push_simple(repo, state, remote, branch),
    }
}

/// Returns the tracking branch that corresponds to the ref we would push to
/// given a bare `git push` while `branch` is checked out.
pub fn branch_get_push(branch: Option<BranchRef>) -> NameOrError {
    let repo = the_repository();
    let state = read_config(repo, false);
    state.die_on_missing_branch(branch);
    let Some(branch) = branch else { return no_branch() };
    if let Some(known) = branch.push_tracking_ref.borrow().clone() {
        return Ok(known);
    }
    let found = branch_get_push_1(repo, state, branch)?;
    *branch.push_tracking_ref.borrow_mut() = Some(found.clone());
    Ok(found)
}

/// For the `--ahead-behind` option.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AheadBehindFlags {
    #[default]
    Unspecified = -1,
    /// just eq/neq reporting
    Quick = 0,
    /// traditional a/b reporting
    Full = 1,
}

/// How a branch relates to the one it is compared with.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct TrackingStat {
    pub differs: bool,
    /// The commits on each side, for `AheadBehindFlags::Full`.
    pub ours: u32,
    pub theirs: u32,
}

/// Computes the commit ahead/behind values for the pair branch_name, base.
///
/// `AheadBehindFlags::Quick` skips the (potentially expensive) a/b computation.
///
/// Returns `None` if the numbers could not be filled in (e.g., ref does not
/// exist).
fn stat_branch_pair(branch_name: &[u8], base: &[u8], abf: AheadBehindFlags) -> Option<TrackingStat> {
    let repo = the_repository();
    let store = get_main_ref_store(repo);
    // Cannot stat if what we used to build on no longer exists
    let theirs = lookup_commit_reference(repo, &store.read_ref(base)?)?;
    let ours = lookup_commit_reference(repo, &store.read_ref(branch_name)?)?;

    // are we the same?
    if ours.object.oid == theirs.object.oid {
        return Some(TrackingStat::default());
    }
    match abf {
        AheadBehindFlags::Quick => return Some(TrackingStat { differs: true, ..Default::default() }),
        AheadBehindFlags::Full => {}
        AheadBehindFlags::Unspecified => BUG!("stat_branch_pair: invalid abf '{}'", abf as i32),
    }

    // Run "rev-list --left-right ours...theirs" internally...
    let range = xstrfmt!("{}...{}", ours.object.oid, theirs.object.oid);
    let argv = vec![Vec::new(), b"--left-right".to_vec(), range, b"--".to_vec()];
    let mut revs = RevInfo::new(repo, None);
    setup_revisions(argv, &mut revs, None);
    if !revs.prepare_walk() {
        die!("revision walk setup failed");
    }

    // ... and count the commits on each side.
    let mut stat = TrackingStat { differs: true, ..Default::default() };
    while let Some(c) = revs.get_revision() {
        if c.object.has(SYMMETRIC_LEFT) {
            stat.ours += 1;
        } else {
            stat.theirs += 1;
        }
    }

    // clear object flags smudged by the above traversal
    clear_commit_marks(ours, ALL_REV_FLAGS);
    clear_commit_marks(theirs, ALL_REV_FLAGS);
    Some(stat)
}

/// Looks up the tracking branch for the given branch and if present, optionally
/// computes the commit ahead/behind values for the pair.
///
/// If `for_push` is true, the tracking branch refers to the push branch,
/// otherwise it refers to the upstream branch.
///
/// Returns the name of the tracking branch, and the numbers unless they could
/// not be filled in (e.g., no upstream defined, or ref does not exist).
pub fn stat_tracking_info(
    branch: BranchRef,
    for_push: bool,
    abf: AheadBehindFlags,
) -> (Option<Vec<u8>>, Option<TrackingStat>) {
    // Cannot stat unless we are marked to build on top of somebody else.
    let base = if for_push { branch_get_push(Some(branch)) } else { branch_get_upstream(Some(branch)) }.ok();
    let stat = base.as_deref().and_then(|base| stat_branch_pair(branch.refname, base, abf));
    (base, stat)
}

/// Which advice to add to a comparison.
#[derive(Clone, Copy, Default)]
struct EnableAdvice {
    pull: bool,
    push: bool,
    divergence: bool,
}

fn format_branch_comparison(
    sb: &mut Vec<u8>,
    stat: TrackingStat,
    branch_name: &[u8],
    push_target: Option<(&[u8], &[u8])>,
    abf: AheadBehindFlags,
    enable: EnableAdvice,
) {
    let name = b(branch_name);
    let TrackingStat { differs, ours, theirs } = stat;
    let hints = || advice_enabled(Advice::StatusHints);
    if !differs {
        addf!(*sb, _("Your branch is up to date with '{}'.\n"), name);
    } else if abf == AheadBehindFlags::Quick {
        addf!(*sb, _("Your branch and '{}' refer to different commits.\n"), name);
        if enable.push && hints() {
            addf!(*sb, _("  (use \"{}\" for details)\n"), "git status --ahead-behind");
        }
    } else if theirs == 0 {
        let line = trn!(
            u64::from(ours),
            "Your branch is ahead of '{}' by {} commit.\n",
            "Your branch is ahead of '{}' by {} commits.\n",
            name,
            ours
        );
        addf!(*sb, "{}", line);
        if enable.push && hints() {
            addf!(*sb, _("  (use \"git push\" to publish your local commits)\n"));
        }
    } else if ours == 0 {
        let line = trn!(
            u64::from(theirs),
            "Your branch is behind '{}' by {} commit, and can be fast-forwarded.\n",
            "Your branch is behind '{}' by {} commits, and can be fast-forwarded.\n",
            name,
            theirs
        );
        addf!(*sb, "{}", line);
        if enable.pull && hints() {
            match push_target {
                Some((remote, branch)) => {
                    addf!(*sb, _("  (use \"git pull {} {}\" to update your local branch)\n"), b(remote), b(branch));
                }
                None => addf!(*sb, _("  (use \"git pull\" to update your local branch)\n")),
            }
        }
    } else {
        let lines = trn!(
            u64::from(ours + theirs),
            "Your branch and '{}' have diverged,\n\
             and have {} and {} different commit each, respectively.\n",
            "Your branch and '{}' have diverged,\n\
             and have {} and {} different commits each, respectively.\n",
            name,
            ours,
            theirs
        );
        addf!(*sb, "{}", lines);
        if enable.divergence && hints() {
            match push_target {
                Some((remote, branch)) => addf!(
                    *sb,
                    _("  (use \"git pull {} {}\" if you want to integrate the remote branch with yours)\n"),
                    b(remote),
                    b(branch)
                ),
                None => {
                    addf!(*sb, _("  (use \"git pull\" if you want to integrate the remote branch with yours)\n"));
                }
            }
        }
    }
}

fn resolve_compare_branch(branch: BranchRef, name: &[u8]) -> Option<Vec<u8>> {
    if name.strcaseeq(b"@{upstream}") {
        branch_get_upstream(Some(branch)).ok()
    } else if name.strcaseeq(b"@{push}") {
        branch_get_push(Some(branch)).ok()
    } else {
        warning!(
            "ignoring value '{}' for status.compareBranches, only @{{upstream}} and @{{push}} are supported",
            b(name)
        );
        None
    }
}

/// Returns true when there is anything to report, otherwise false.
pub fn format_tracking_info(
    branch: BranchRef,
    sb: &mut Vec<u8>,
    abf: AheadBehindFlags,
    show_divergence_advice: bool,
) -> bool {
    let repo = the_repository();
    let compare = repo.config_get_string("status.comparebranches").unwrap_or_else(|| b"@{upstream}".to_vec());
    let upstream_ref = branch_get_upstream(Some(branch)).ok();
    let push_ref = branch_get_push(Some(branch)).ok();
    let mut processed_refs: StrMap<()> = StrMap::new();
    let mut reported = false;

    for name in compare.split(|c| *c == b' ').filter(|name| !name.is_empty()) {
        let Some(full_ref) = resolve_compare_branch(branch, name) else { continue };
        if processed_refs.put(&full_ref, ()).is_some() {
            continue;
        }
        let short_ref = get_main_ref_store(repo).shorten_unambiguous_ref(&full_ref, false);
        let is_upstream = upstream_ref.as_ref() == Some(&full_ref);
        let is_push = push_ref.as_ref() == Some(&full_ref) || is_upstream && push_ref.is_none();

        let Some(stat) = stat_branch_pair(branch.refname, &full_ref, abf) else {
            if is_upstream {
                addf!(*sb, _("Your branch is based on '{}', but the upstream is gone.\n"), b(&short_ref));
                if advice_enabled(Advice::StatusHints) {
                    addf!(*sb, _("  (use \"git branch --unset-upstream\" to fixup)\n"));
                }
                reported = true;
            }
            continue;
        };
        if reported {
            sb.push(b'\n');
        }

        let mut enable =
            EnableAdvice { pull: is_upstream, push: is_push, divergence: show_divergence_advice && is_upstream };
        let push_remote = pushremote_for_branch(Some(branch)).0;
        let mut push_target = None;
        if is_push && !is_upstream {
            let push_branch = full_ref.strip_prefix(b"refs/remotes/");
            let push_branch = push_branch.and_then(|name| name.strip_prefix(push_remote.as_slice()));
            push_target = push_branch.and_then(|name| name.strip_prefix(b"/")).map(|name| (&push_remote[..], name));
            enable.pull |= push_target.is_some();
        }
        format_branch_comparison(sb, stat, &short_ref, push_target, abf, enable);
        reported = true;
    }
    reported
}
