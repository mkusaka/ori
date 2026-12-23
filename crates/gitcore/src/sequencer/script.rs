//! Generates the todo list of a rebase.

use super::*;
use crate::commit::RevSortOrder;
use crate::log_tree::{get_name_decoration, load_branch_decorations};
use crate::pretty::pretty_print_commit;
use crate::revision::{BOTTOM, PATCHSAME};
use crate::utf8::utf8_width;
use std::collections::{HashMap, HashSet};

/// Leaves room for the suffix ".lock" and for some more.
const GIT_MAX_LABEL_LENGTH: i32 = 255 - 5 - 16;

struct LabelState {
    commit2label: HashMap<ObjectId, Vec<u8>>,
    labels: HashSet<Vec<u8>>,
    max_label_length: i32,
}

impl LabelState {
    fn label_oid(&mut self, oid: &ObjectId, label: Option<&[u8]>) -> Vec<u8> {
        if let Some(label) = self.commit2label.get(oid) {
            return label.clone();
        }

        // For "uninteresting" commits, i.e. commits that are not to be
        // rebased, and which can therefore not be labeled, we use a unique
        // abbreviation of the commit name. This is slightly more complicated
        // than calling repo_find_unique_abbrev() because we also need to make
        // sure that the abbreviation does not conflict with any other
        // label.
        //
        // We disallow "interesting" commits to be labeled by a string that
        // is a valid full-length hash, to ensure that we always can find an
        // abbreviation for any uninteresting commit's names that does not
        // clash with any other label.
        let algo = the_repository().hash_algo();
        let abbrev = || repo_find_unique_abbrev(the_repository(), oid, DEFAULT_ABBREV.get()).into_bytes();
        let label = if let Some(label) = label {
            let mut buf = self.sanitize(label);
            if buf.is_empty() {
                buf = [b"rev-", &abbrev()[..]].concat();
            }

            if (buf.len() == algo.hexsz() && get_oid_hex(&buf, algo).is_some())
                || buf == b"#"
                || self.labels.contains(&buf)
            {
                // If the label already exists, or if the label is a
                // valid full OID, or the label is a '#' (which we use
                // as a separator between merge heads and oneline), we
                // append a dash and a number to make it unique.
                let len = buf.len();
                for i in 2.. {
                    buf.truncate(len);
                    addf!(buf, "-{}", i);
                    if !self.labels.contains(&buf) {
                        break;
                    }
                }
            }
            buf
        } else {
            // We may need to extend the abbreviated hash so that there is
            // no conflicting label.
            let p = abbrev();
            if self.labels.contains(&p) {
                let hex = oid.to_string().into_bytes();
                let len = (p.len() + 1..hex.len()).find(|&len| !self.labels.contains(&hex[..len]));
                hex[..len.unwrap_or(hex.len())].to_vec()
            } else {
                p
            }
        };

        self.labels.insert(label.clone());
        self.commit2label.insert(*oid, label.clone());
        label
    }

    /// Sanitize labels by replacing non-alpha-numeric characters
    /// (including white-space ones) by dashes, as they might be
    /// illegal in file names (and hence in ref names).
    ///
    /// Note that we retain non-ASCII UTF-8 characters (identified
    /// via the most significant bit). They should be all acceptable
    /// in file names.
    ///
    /// As we will use the labels as names of (loose) refs, it is
    /// vital that the name not be longer than the maximum component
    /// size of the file system (`NAME_MAX`). We are careful to
    /// truncate the label accordingly, allowing for the `.lock`
    /// suffix and for the label to be UTF-8 encoded (i.e. we avoid
    /// truncating in the middle of a character).
    fn sanitize(&self, mut label: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut label_is_utf8 = true; // start with this assumption
        let max_len = self.max_label_length as isize as usize;
        while let Some((&c, rest)) = label.split_first()
            && buf.len() + 1 < max_len
        {
            if c.is_ascii_alphanumeric() || (!label_is_utf8 && c & 0x80 != 0) {
                buf.push(c);
            } else if c & 0x80 != 0 {
                let mut p = label;
                if utf8_width(&mut p).is_some() {
                    let len = label.len() - p.len();
                    if buf.len() + len > max_len {
                        break;
                    }
                    buf.extend_from_slice(&label[..len]);
                    label = p;
                    continue;
                }
                label_is_utf8 = false;
                buf.push(c);
            } else if buf.last().is_some_and(|&c| c != b'-') {
                // avoid leading dash and double-dashes
                buf.push(b'-');
            }
            label = rest;
        }
        buf
    }
}

fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Create a label from the commit message
fn label_from_message(oneline: &[u8]) -> &[u8] {
    if let Some(rest) = oneline.strip_prefix(b"# Merge ")
        && let mut quoted = rest.splitn(3, |&c| c == b'\'').skip(1)
        && let (Some(label), Some(_)) = (quoted.next(), quoted.next())
    {
        return label;
    }
    if let Some(rest) = oneline.strip_prefix(b"# Merge pull request ")
        && let Some(from) = position(rest, b" from ")
    {
        return &rest[from + b" from ".len()..];
    }
    oneline
}

fn warn_skipped_cherry_pick(r: &'static Repository, commit: CommitRef, flags: u32) {
    if flags & TODO_LIST_WARN_SKIPPED_CHERRY_PICKS != 0 {
        warning!("skipped previously applied commit {}", short_commit_name(r, commit));
    }
}

fn advise_skipped_cherry_picks() {
    advise_if_enabled!(Advice::SkippedCherryPicks, "use --reapply-cherry-picks to include skipped commits");
}

fn make_script_with_merges(pp: &mut PrettyPrintContext<'_>, revs: &mut RevInfo, out: &mut Vec<u8>, flags: u32) {
    let keep_empty = flags & TODO_LIST_KEEP_EMPTY != 0;
    let rebase_cousins = flags & TODO_LIST_REBASE_COUSINS != 0;
    let root_with_onto = flags & TODO_LIST_ROOT_WITH_ONTO != 0;
    let mut skipped_commit = false;
    let mut commits = Vec::new();
    let mut tips = Vec::new();
    let mut commit2todo = HashMap::<ObjectId, Vec<u8>>::new();
    let mut interesting = HashSet::new();
    let mut child_seen = HashSet::new();
    let mut shown = HashSet::new();
    let mut state = LabelState {
        commit2label: HashMap::new(),
        labels: HashSet::new(),
        max_label_length: the_repository().config_get_int("rebase.maxlabellength").unwrap_or(GIT_MAX_LABEL_LENGTH),
    };

    let [cmd_pick, cmd_label, cmd_reset, cmd_merge] =
        if flags & TODO_LIST_ABBREVIATE_CMDS != 0 { ["p", "l", "t", "m"] } else { ["pick", "label", "reset", "merge"] };

    load_branch_decorations();

    if let Some(rev) = revs.cmdline.first()
        && rev.flags & BOTTOM != 0
        && let Some(item) = rev.item
    {
        state.commit2label.insert(item.oid, b"onto".to_vec());
        state.labels.insert(b"onto".to_vec());
    }

    // First phase:
    // - get onelines for all commits
    // - gather all branch tips (i.e. 2nd or later parents of merges)
    // - label all branch tips
    while let Some(commit) = revs.get_revision() {
        let oid = commit.object.oid;
        commits.push(commit);
        interesting.insert(oid);

        let is_empty = is_original_commit_empty(commit) != 0;
        if !is_empty && commit.object.flags() & PATCHSAME != 0 {
            warn_skipped_cherry_pick(the_repository(), commit, flags);
            skipped_commit = true;
            continue;
        }
        if is_empty && !keep_empty {
            continue;
        }

        let mut oneline = Vec::new();
        pretty_print_commit(pp, commit, &mut oneline);

        let to_merge: Vec<_> = list_iter(commit.parents()).skip(1).collect();
        let mut buf = Vec::new();
        if to_merge.is_empty() {
            // non-merge commit: easy case
            addf!(buf, "{} {} {}", cmd_pick, oid, b(&oneline));
            if is_empty {
                addf!(buf, " {} empty", b(&comment_line_str()));
            }
            commit2todo.insert(oid, buf);
            continue;
        }

        addf!(buf, "{} -C {}", cmd_merge, oid);

        // label the tips of merged branches
        for parent in to_merge {
            let decorations = get_name_decoration(parent.obj());
            let label = decorations
                .first()
                .and_then(|decoration| decoration.name.strip_prefix(b"refs/heads/"))
                .unwrap_or_else(|| label_from_message(&oneline));

            let oid = &parent.object.oid;
            buf.push(b' ');

            if interesting.contains(oid) {
                tips.push(parent);
                buf.extend_from_slice(&state.label_oid(oid, Some(label)));
            } else {
                buf.extend_from_slice(&state.label_oid(oid, None));
            }
        }
        buf.push(b' ');
        buf.extend_from_slice(&oneline);
        commit2todo.insert(oid, buf);
    }
    if skipped_commit {
        advise_skipped_cherry_picks();
    }

    // Second phase:
    // - label branch points
    // - add HEAD to the branch tips
    for commit in &commits {
        for parent in list_iter(commit.parents()) {
            let oid = parent.object.oid;
            // Upstream labels a commit when it sees the second child.
            if interesting.contains(&oid) && !child_seen.insert(oid) {
                state.label_oid(&oid, Some(b"branch-point"));
            }
        }
    }
    // Add HEAD as implicit "tip of branch"
    tips.extend(commits.last());

    // Third phase: output the todo list. This is a bit tricky, as we
    // want to avoid jumping back and forth between revisions. To
    // accomplish that goal, we walk backwards from the branch tips,
    // gathering commits not yet shown, reversing the list on the fly,
    // then outputting that list (labeling revisions as needed).
    addf!(*out, "{} onto\n", cmd_label);
    for tip in tips {
        if shown.contains(&tip.object.oid) {
            continue;
        }
        if let Some(label) = state.commit2label.get(&tip.object.oid) {
            addf!(*out, "\n{} Branch {}\n", b(&comment_line_str()), b(label));
        } else {
            out.push(b'\n');
        }

        let mut list = Vec::new();
        let mut commit = Some(tip);
        while let Some(c) = commit
            && interesting.contains(&c.object.oid)
            && !shown.contains(&c.object.oid)
        {
            list.push(c.object.oid);
            commit = list_iter(c.parents()).next();
        }

        if let Some(commit) = commit {
            let oid = &commit.object.oid;
            let to = match state.commit2label.get(oid) {
                Some(label) => Some(label.clone()),
                None => (!rebase_cousins).then(|| state.label_oid(oid, None)),
            };
            match to {
                Some(to) if to != b"onto" => {
                    let mut oneline = Vec::new();
                    pretty_print_commit(pp, commit, &mut oneline);
                    addf!(*out, "{} {} {}\n", cmd_reset, b(&to), b(&oneline));
                }
                _ => addf!(*out, "{} onto\n", cmd_reset),
            }
        } else {
            addf!(*out, "{} {}\n", cmd_reset, if rebase_cousins || root_with_onto { "onto" } else { "[new root]" });
        }

        for oid in list.into_iter().rev() {
            // only show if not already upstream
            if let Some(todo) = commit2todo.get(&oid) {
                addf!(*out, "{}\n", b(todo));
            }
            if let Some(label) = state.commit2label.get(&oid) {
                addf!(*out, "{} {}\n", cmd_label, b(label));
            }
            shown.insert(oid);
        }
    }
}

/// `sequencer_make_script()`: adds the commits that `argv` selects to `out`.
pub fn sequencer_make_script(r: &'static Repository, out: &mut Vec<u8>, argv: Vec<Vec<u8>>, flags: u32) -> i32 {
    let keep_empty = flags & TODO_LIST_KEEP_EMPTY != 0;
    let insn = if flags & TODO_LIST_ABBREVIATE_CMDS != 0 { "p" } else { "pick" };
    let rebase_merges = flags & TODO_LIST_REBASE_MERGES != 0;

    let mut revs = RevInfo::new(r, None);
    revs.verbose_header = true;
    if !rebase_merges {
        revs.max_parents = 1;
    }
    revs.cherry_mark = flags & TODO_LIST_REAPPLY_CHERRY_PICKS == 0;
    revs.limited = true;
    revs.reverse = true;
    revs.right_only = true;
    revs.sort_order = RevSortOrder::InGraphOrder;
    revs.topo_order = true;

    let mut format = the_repository()
        .config_get_string("rebase.instructionFormat")
        .filter(|format| !format.is_empty())
        .unwrap_or_else(|| b"# %s".to_vec());
    if format[0] != b'#' {
        format.splice(..0, *b"# ");
    }

    get_commit_format(Some(&format), &mut revs);
    let mut pp = PrettyPrintContext {
        fmt: revs.commit_format,
        output_encoding: Some(get_log_output_encoding()),
        ..PrettyPrintContext::default()
    };

    if setup_revisions(argv, &mut revs, None).len() > 1 {
        return error!("make_script: unhandled options");
    }

    if !revs.prepare_walk() {
        return error!("make_script: error preparing revisions");
    }

    if rebase_merges {
        make_script_with_merges(&mut pp, &mut revs, out, flags);
        return 0;
    }

    let mut skipped_commit = false;
    while let Some(commit) = revs.get_revision() {
        let is_empty = is_original_commit_empty(commit) != 0;

        if !is_empty && commit.object.flags() & PATCHSAME != 0 {
            warn_skipped_cherry_pick(r, commit, flags);
            skipped_commit = true;
            continue;
        }
        if is_empty && !keep_empty {
            continue;
        }
        addf!(*out, "{} {} ", insn, commit.object.oid);
        pretty_print_commit(&mut pp, commit, out);
        if is_empty {
            addf!(*out, " {} empty", b(&comment_line_str()));
        }
        out.push(b'\n');
    }
    if skipped_commit {
        advise_skipped_cherry_picks();
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(max_label_length: i32) -> LabelState {
        LabelState { commit2label: HashMap::new(), labels: HashSet::new(), max_label_length }
    }

    #[test]
    fn labels() {
        assert_eq!(label_from_message(b"# Merge branch 'a b' into 'c'"), b"a b");
        assert_eq!(label_from_message(b"# Merge pull request #1 from x/y"), b"x/y");
        assert_eq!(label_from_message(b"# Merge 'a"), b"# Merge 'a");
        assert_eq!(state(100).sanitize(b"# Merge  a/b!"), b"Merge-a-b-");
        assert_eq!(state(100).sanitize("é\u{3042}".as_bytes()), "é\u{3042}".as_bytes());
        assert_eq!(state(100).sanitize(b"a\xffb\xfe"), b"a\xffb\xfe");
        assert_eq!(state(4).sanitize(b"abcdef"), b"abc");
    }
}
