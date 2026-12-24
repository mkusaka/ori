//! Commits of notes trees, and copying notes when commits are rewritten.
//! Ported from notes-utils.c.

use crate::alloc::CommitRef;
use crate::commit::{CommitList, commit_tree, list_from, lookup_commit};
use crate::config::{config_error_nonbool, git_config_bool, repo_config};
use crate::cstdlib::StrCase;
use crate::hash::ObjectId;
use crate::notes::*;
use crate::pretty::{PrettyPrintContext, repo_format_commit_message};
use crate::refs::{ActionOnErr, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::strbuf;
use crate::string_list::StringList;
use crate::usage::b;
use crate::wrapper::getenv;

const GIT_NOTES_REWRITE_REF_ENVIRONMENT: &str = "GIT_NOTES_REWRITE_REF";
const GIT_NOTES_REWRITE_MODE_ENVIRONMENT: &str = "GIT_NOTES_REWRITE_MODE";

/// Creates a commit of the notes tree and returns its name. Without `parents`,
/// the commit the reference of the tree points to is the parent, if there is
/// one.
pub fn create_notes_commit(r: &'static Repository, t: &mut NotesTree, parents: CommitList, msg: &[u8]) -> ObjectId {
    let Some(tree_oid) = t.write() else { die!("Failed to write notes tree to database") };

    let parents = parents.or_else(|| {
        // Deduce parent commit from the reference. If it points to nothing,
        // assume root/orphan commit.
        let parent_oid = get_main_ref_store(the_repository()).read_ref(t.ref_())?;
        let Some(parent) = lookup_commit(r, &parent_oid).filter(|parent| parent.parse(r) == 0) else {
            die!("Failed to find/parse commit {}", b(t.ref_()));
        };
        list_from([parent])
    });

    commit_tree(msg, &tree_oid, parents, None, None).unwrap_or_else(|| die!("Failed to commit notes tree to database"))
}

/// Commits the notes tree if it was changed, and updates its reference.
pub fn commit_notes(r: &'static Repository, t: &mut NotesTree, msg: &[u8]) {
    if t.update_ref().is_none_or(<[u8]>::is_empty) {
        die!("Cannot commit uninitialized/unreferenced notes tree");
    }
    if !t.dirty {
        return; // don't have to commit an unchanged tree
    }

    // Prepare commit message and reflog message
    let mut buf = msg.to_vec();
    strbuf::complete_line(&mut buf);

    let commit_oid = create_notes_commit(r, t, None, &buf);
    buf.splice(0..0, *b"notes: ");
    get_main_ref_store(the_repository()).update_ref(Some(&buf), t.ref_(), &commit_oid, None, 0, ActionOnErr::Die);
}

/// `%s` of a commit without surrounding whitespace.
pub(crate) fn commit_subject(r: &'static Repository, commit: CommitRef) -> Vec<u8> {
    let mut msg = Vec::new();
    repo_format_commit_message(r, commit, b"%s", &mut msg, &PrettyPrintContext::default());
    strbuf::trim(&mut msg);
    msg
}

/// `enum notes_merge_strategy`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum NotesMergeStrategy {
    #[default]
    Manual,
    Ours,
    Theirs,
    Union,
    CatSortUniq,
}

impl NotesMergeStrategy {
    /// `parse_notes_merge_strategy()`
    pub fn parse(v: &[u8]) -> Option<NotesMergeStrategy> {
        Some(match v {
            b"manual" => NotesMergeStrategy::Manual,
            b"ours" => NotesMergeStrategy::Ours,
            b"theirs" => NotesMergeStrategy::Theirs,
            b"union" => NotesMergeStrategy::Union,
            b"cat_sort_uniq" => NotesMergeStrategy::CatSortUniq,
            _ => return None,
        })
    }
}

fn parse_combine_notes_fn(v: &[u8]) -> Option<CombineNotesFn> {
    Some(match v {
        v if v.strcaseeq(b"overwrite") => combine_notes_overwrite,
        v if v.strcaseeq(b"ignore") => combine_notes_ignore,
        v if v.strcaseeq(b"concatenate") => combine_notes_concatenate,
        v if v.strcaseeq(b"cat_sort_uniq") => combine_notes_cat_sort_uniq,
        _ => return None,
    })
}

/// `struct notes_rewrite_cfg`: the notes to copy when commits are rewritten.
pub struct NotesRewriteCfg {
    trees: Vec<NotesTree>,
    combine: Option<CombineNotesFn>,
}

impl NotesRewriteCfg {
    /// `init_copy_notes_for_rewrite()`: reads the configuration and environment
    /// for the command `cmd`. `None` if there is nothing to copy.
    pub fn new(cmd: &[u8]) -> Option<NotesRewriteCfg> {
        let mode_env = getenv(GIT_NOTES_REWRITE_MODE_ENVIRONMENT);
        let refs_env = getenv(GIT_NOTES_REWRITE_REF_ENVIRONMENT);
        let mut enabled = true;
        let mut combine: Option<CombineNotesFn> = Some(combine_notes_concatenate);
        let mut refs = StringList::new();
        if let Some(mode) = &mode_env {
            combine = parse_combine_notes_fn(mode);
            if combine.is_none() {
                error!("Bad {} value: '{}'", GIT_NOTES_REWRITE_MODE_ENVIRONMENT, b(mode));
            }
        }
        if let Some(globs) = &refs_env {
            add_refs_from_colon_sep(&mut refs, globs);
        }

        repo_config(Some(the_repository()), &mut |k, v, _| {
            if k.strip_prefix(b"notes.rewrite.") == Some(cmd) {
                enabled = git_config_bool(k, v);
            } else if mode_env.is_none() && k == b"notes.rewritemode" {
                let Some(v) = v else { return config_error_nonbool(k) };
                combine = parse_combine_notes_fn(v);
                if combine.is_none() {
                    error!("Bad notes.rewriteMode value: '{}'", b(v));
                    return 1;
                }
            } else if refs_env.is_none() && k == b"notes.rewriteref" {
                let Some(v) = v else { return config_error_nonbool(k) };
                // note that a refs/ prefix is implied in the
                // underlying for_each_glob_ref
                if v.starts_with(b"refs/notes/") {
                    add_refs_by_glob(&mut refs, v);
                } else {
                    warning!("Refusing to rewrite notes in {} (outside of refs/notes/)", b(v));
                }
            }
            0
        });
        if !enabled || refs.is_empty() {
            return None;
        }
        Some(NotesRewriteCfg { trees: load_notes_trees(&refs, NOTES_INIT_WRITABLE), combine })
    }

    /// `copy_note_for_rewrite()`: false if a note could not be copied.
    pub fn copy_note(&mut self, from: &ObjectId, to: &ObjectId) -> bool {
        let mut ok = true;
        for t in &mut self.trees {
            ok &= t.copy(from, to, true, self.combine) == 0;
        }
        ok
    }

    /// `finish_copy_notes_for_rewrite()`
    pub fn finish(mut self, r: &'static Repository, msg: &[u8]) {
        for t in &mut self.trees {
            commit_notes(r, t, msg);
        }
    }
}
