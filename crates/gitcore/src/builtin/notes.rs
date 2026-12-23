//! Builtin "git notes". Ported from builtin/notes.c.
//!
//! Copyright (c) 2010 Johan Herland <johan@herland.net>
//!
//! Based on git-notes.sh by Johannes Schindelin,
//! and builtin/tag.c by Kristian Høgsberg and Carlos Rica.

use crate::commit::{list_iter, lookup_commit_reference};
use crate::config::{git_die_config, repo_config};
use crate::editor::launch_editor;
use crate::environment::{comment_line_str, git_default_config};
use crate::exec_cmd::execv_git_cmd;
use crate::hash::ObjectId;
use crate::notes::*;
use crate::notes_merge::{NOTES_MERGE_WORKTREE, NotesMergeOptions};
use crate::notes_utils::{NotesMergeStrategy, NotesRewriteCfg, commit_notes, commit_subject};
use crate::object::ObjectType;
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::path::repo_git_path;
use crate::refs::{ActionOnErr, REF_NO_DEREF, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::stdio::{self, puts, stdin};
use crate::strbuf;
use crate::string_list::{STRING_LIST_SPLIT_TRIM, StringList, split_in_place_head};
use crate::usage::{b, die_message_fmt};
use crate::worktree::{find_shared_symref, get_worktrees};
use crate::wrapper::{close, setenv, unlink_or_warn, xopen};
use crate::write_or_die::write_or_die;
use std::cell::{Cell, RefCell};

const NOTES_USAGE: &[&str] = &[
    "git notes [--ref <notes-ref>] [list [<object>]]",
    "git notes [--ref <notes-ref>] add [-f] [--allow-empty] [--[no-]separator|--separator=<paragraph-break>] [--[no-]stripspace] [-m <msg> | -F <file> | (-c | -C) <object>] [<object>] [-e]",
    "git notes [--ref <notes-ref>] copy [-f] <from-object> <to-object>",
    "git notes [--ref <notes-ref>] append [--allow-empty] [--[no-]separator|--separator=<paragraph-break>] [--[no-]stripspace] [-m <msg> | -F <file> | (-c | -C) <object>] [<object>] [-e]",
    "git notes [--ref <notes-ref>] edit [--allow-empty] [<object>]",
    "git notes [--ref <notes-ref>] show [<object>]",
    "git notes [--ref <notes-ref>] merge [-v | -q] [-s <strategy>] <notes-ref>",
    "git notes merge --commit [-v | -q]",
    "git notes merge --abort [-v | -q]",
    "git notes [--ref <notes-ref>] remove [<object>...]",
    "git notes [--ref <notes-ref>] prune [-n] [-v]",
    "git notes [--ref <notes-ref>] get-ref",
];
const LIST_USAGE: &[&str] = &["git notes [list [<object>]]"];
const ADD_USAGE: &[&str] = &["git notes add [<options>] [<object>]"];
const COPY_USAGE: &[&str] =
    &["git notes copy [<options>] <from-object> <to-object>", "git notes copy --stdin [<from-object> <to-object>]..."];
const APPEND_USAGE: &[&str] = &["git notes append [<options>] [<object>]"];
const EDIT_USAGE: &[&str] = &["git notes edit [<object>]"];
const SHOW_USAGE: &[&str] = &["git notes show [<object>]"];
const MERGE_USAGE: &[&str] = &[
    "git notes merge [<options>] <notes-ref>",
    "git notes merge --commit [<options>]",
    "git notes merge --abort [<options>]",
];
const REMOVE_USAGE: &[&str] = &["git notes remove [<object>]"];
const PRUNE_USAGE: &[&str] = &["git notes prune [<options>]"];
const GET_REF_USAGE: &[&str] = &["git notes get-ref"];

const NOTE_TEMPLATE: &[u8] = b"Write/edit the notes for the following object:";

type Args = Vec<Vec<u8>>;
type Prefix = Option<&'static [u8]>;

/// `struct note_msg`
struct NoteMsg {
    stripspace: bool,
    buf: Vec<u8>,
}

/// `struct note_data`: the contents of the note, and the options for them.
struct NoteData {
    use_editor: Cell<bool>,
    stripspace: Cell<Option<bool>>,
    /// Goes between paragraphs.
    separator: RefCell<Option<Vec<u8>>>,
    messages: RefCell<Vec<NoteMsg>>,
    edit_path: Option<Vec<u8>>,
    buf: Vec<u8>,
}

fn get_oid_or_die(name: &[u8]) -> ObjectId {
    repo_get_oid(the_repository(), name).unwrap_or_else(|| die!("failed to resolve '{}' as a valid ref.", b(name)))
}

fn write_commented_object(fd: i32, object: &ObjectId) {
    // Invoke "git show --stat --no-notes $object"
    let mut show = ChildProcess::new();
    show.args(["show", "--stat", "--no-notes", &object.to_string()]);
    show.no_stdin = true;
    show.out = -1;
    show.err = 0;
    show.git_cmd = true;
    if start_command(&mut show) != 0 {
        die!("unable to start 'show' for object '{}'", object);
    }
    let mut buf = Vec::new();
    if strbuf::read(&mut buf, show.out, 0) < 0 {
        die_errno!("could not read 'show' output");
    }
    let mut commented = Vec::new();
    strbuf::add_commented_lines(&mut commented, &buf, &comment_line_str());
    write_or_die(fd, &commented);
    if finish_command(&mut show) != 0 {
        die!("failed to finish 'show' for object '{}'", object);
    }
}

impl NoteData {
    fn new() -> NoteData {
        NoteData {
            use_editor: Cell::new(false),
            stripspace: Cell::new(None),
            separator: RefCell::new(Some(b"\n".to_vec())),
            messages: RefCell::default(),
            edit_path: None,
            buf: Vec::new(),
        }
    }

    fn has_messages(&self) -> bool {
        !self.messages.borrow().is_empty()
    }

    fn push(&self, stripspace: bool, buf: Vec<u8>) -> i32 {
        self.messages.borrow_mut().push(NoteMsg { stripspace, buf });
        0
    }

    fn parse_file(&self, arg: &[u8]) -> i32 {
        let mut buf = Vec::new();
        if arg == b"-" {
            if strbuf::read(&mut buf, 0, 1024) < 0 {
                die_errno!("cannot read '{}'", b(arg));
            }
        } else if strbuf::read_file(&mut buf, arg) < 0 {
            die_errno!("could not open or read '{}'", b(arg));
        }
        self.push(true, buf)
    }

    fn parse_reuse(&self, arg: &[u8]) -> i32 {
        match the_repository().objects().read_object(&get_oid_or_die(arg)) {
            None => die!("failed to read object '{}'.", b(arg)),
            Some((ObjectType::Blob, buf)) => self.push(false, buf),
            Some(_) => die!("cannot read note data from non-blob object '{}'.", b(arg)),
        }
    }

    /// The options that "add", "append" and "edit" share, in groups because
    /// their order differs.
    fn options(&self) -> ([Opt<'_>; 3], Opt<'_>, Opt<'_>, [Opt<'_>; 2]) {
        let arg = |arg: Option<&[u8]>, unset| bug_on_opt_neg_noarg(unset, arg).to_vec();
        (
            [
                opt_callback(b'm', "message", "message", "note contents as a string", move |_, a, unset| {
                    self.push(true, arg(a, unset))
                })
                .flags(PARSE_OPT_NONEG),
                opt_callback(b'F', "file", "file", "note contents in a file", move |_, a, unset| {
                    self.parse_file(&arg(a, unset))
                })
                .flags(PARSE_OPT_NONEG),
                opt_callback(
                    b'c',
                    "reedit-message",
                    "object",
                    "reuse and edit specified note object",
                    move |_, a, unset| {
                        self.use_editor.set(true);
                        self.parse_reuse(&arg(a, unset))
                    },
                )
                .flags(PARSE_OPT_NONEG),
            ],
            opt_bool(b'e', "edit", &self.use_editor, "edit note message in editor"),
            opt_callback(b'C', "reuse-message", "object", "reuse specified note object", move |_, a, unset| {
                self.parse_reuse(&arg(a, unset))
            })
            .flags(PARSE_OPT_NONEG),
            [
                opt_callback(
                    0,
                    "separator",
                    "<paragraph-break>",
                    "insert <paragraph-break> between paragraphs",
                    |_, a, unset| {
                        self.separator.replace((!unset).then(|| a.unwrap_or(b"\n").to_vec()));
                        0
                    },
                )
                .flags(PARSE_OPT_OPTARG),
                opt_bool(0, "stripspace", &self.stripspace, "remove unnecessary whitespace"),
            ],
        )
    }

    fn append_separator(&self, message: &mut Vec<u8>) {
        if let Some(separator) = &*self.separator.borrow() {
            message.extend_from_slice(separator);
            if !separator.ends_with(b"\n") {
                message.push(b'\n');
            }
        }
    }

    fn concat_messages(&mut self) {
        let mut buf = std::mem::take(&mut self.buf);
        for msg in &*self.messages.borrow() {
            if !buf.is_empty() {
                self.append_separator(&mut buf);
            }
            buf.extend_from_slice(&msg.buf);
            if self.stripspace.get().unwrap_or(msg.stripspace) {
                strbuf::stripspace(&mut buf, None);
            }
        }
        self.buf = buf;
    }

    /// `prepare_note_data()`: lets the user edit the note if asked to, or if
    /// there is none yet.
    fn prepare(&mut self, object: &ObjectId, old_note: Option<&ObjectId>) {
        if !self.use_editor.get() && self.has_messages() {
            return;
        }
        // write the template message before editing:
        let path = repo_git_path(the_repository(), "NOTES_EDITMSG");
        let fd = xopen(&path, libc::O_CREAT | libc::O_TRUNC | libc::O_WRONLY, 0o600);
        if self.has_messages() {
            write_or_die(fd, &self.buf);
        } else if let Some((_, old)) = old_note.and_then(|oid| the_repository().objects().read_object(oid)) {
            write_or_die(fd, &old);
        }

        let comment = comment_line_str();
        let mut buf = b"\n".to_vec();
        for lines in [b"\n", NOTE_TEMPLATE, b"\n"] {
            strbuf::add_commented_lines(&mut buf, lines, &comment);
        }
        write_or_die(fd, &buf);
        write_commented_object(fd, object);
        close(fd);

        self.buf.clear();
        if launch_editor(&path, Some(&mut self.buf), &[]) != 0 {
            die!("please supply the note contents using either -m or -F option");
        }
        if self.stripspace.get() != Some(false) {
            strbuf::stripspace(&mut self.buf, Some(&comment));
        }
        self.edit_path = Some(path);
    }

    /// `write_note_data()`
    fn write(&self) -> ObjectId {
        the_repository().objects().write_object(&self.buf, ObjectType::Blob).unwrap_or_else(|| {
            let status = die_message_fmt(format_args!("unable to write note object"));
            if let Some(path) = &self.edit_path {
                die_message_fmt(format_args!("the note contents have been left in {}", b(path)));
            }
            stdio::exit(status)
        })
    }

    /// `free_note_data()`: only called on success, so that the contents are not
    /// lost otherwise.
    fn cleanup(&self) {
        if let Some(path) = &self.edit_path {
            unlink_or_warn(path);
        }
    }
}

fn too_many_arguments(usage: &[&str], options: &[Opt<'_>]) -> ! {
    error!("too many arguments");
    usage_with_options(usage, options)
}

fn notes_copy_from_stdin(force: bool, rewrite_cmd: Option<&[u8]>) -> i32 {
    enum To {
        Rewrite(NotesRewriteCfg),
        Tree(NotesTree),
    }
    const MSG: &[u8] = b"Notes added by 'git notes copy'";
    let r = the_repository();
    let mut to = match rewrite_cmd {
        Some(cmd) => match NotesRewriteCfg::new(cmd) {
            Some(c) => To::Rewrite(c),
            None => return 0,
        },
        None => To::Tree(NotesTree::new(None, None, NOTES_INIT_WRITABLE)),
    };

    let mut ret = 0;
    let mut buf = Vec::new();
    while strbuf::getdelim(&mut buf, &mut stdin(), b'\n') {
        let mut split = StringList::<()>::new();
        let line = strbuf::until_nul(&buf);
        split.split_f(line, b" ", None, STRING_LIST_SPLIT_TRIM);
        let mut names = split.strings();
        let (Some(from), Some(dest)) = (names.next(), names.next()) else {
            die!("malformed input line: '{}'.", b(split_in_place_head(line, &split)));
        };
        let (from_obj, to_obj) = (get_oid_or_die(from), get_oid_or_die(dest));
        let ok = match &mut to {
            To::Rewrite(c) => c.copy_note(&from_obj, &to_obj),
            To::Tree(t) => t.copy(&from_obj, &to_obj, force, Some(combine_notes_overwrite)) == 0,
        };
        if !ok {
            error!("failed to copy notes from '{}' to '{}'", b(from), b(dest));
            ret = 1;
        }
    }

    match to {
        To::Rewrite(c) => c.finish(r, MSG),
        To::Tree(mut t) => commit_notes(r, &mut t, MSG),
    }
    ret
}

fn init_notes_check(subcommand: &[u8], flags: u32) -> NotesTree {
    let t = NotesTree::new(None, None, flags);
    if !t.ref_().starts_with(b"refs/notes/") {
        die!("refusing to {} notes in {} (outside of refs/notes/)", b(subcommand), b(t.ref_()));
    }
    t
}

fn list(mut args: Args, prefix: Prefix) -> i32 {
    if !args.is_empty() {
        parse_options(&mut args, prefix, &[], LIST_USAGE, 0);
    }
    if args.len() > 1 {
        too_many_arguments(LIST_USAGE, &[]);
    }

    let mut t = init_notes_check(b"list", 0);
    let Some(name) = args.first() else {
        return t.for_each(0, &mut |object, note, _| {
            printf!("{} {}\n", note, object);
            0
        });
    };
    let object = get_oid_or_die(name);
    match t.get(&object) {
        Some(note) => {
            puts(note.to_string());
            0
        }
        None => error!("no note found for object {}.", object),
    }
}

fn add(mut args: Args, prefix: Prefix) -> i32 {
    let (force, allow_empty) = (Cell::new(0), Cell::new(false));
    let mut d = NoteData::new();
    let (contents, edit, reuse, format) = d.options();
    let mut options = Vec::from(contents);
    options.extend([
        edit,
        reuse,
        opt_bool(0, "allow-empty", &allow_empty, "allow storing empty note"),
        opt_force(&force, "replace existing notes", PARSE_OPT_NOCOMPLETE),
    ]);
    options.extend(format);

    parse_options(&mut args, prefix, &options, ADD_USAGE, PARSE_OPT_KEEP_ARGV0);
    if args.len() > 2 {
        too_many_arguments(ADD_USAGE, &options);
    }
    drop(options);

    if d.has_messages() {
        d.concat_messages();
    }

    let object = get_oid_or_die(args.get(1).map_or(b"HEAD", Vec::as_slice));
    let mut t = init_notes_check(b"add", NOTES_INIT_WRITABLE);
    let note = t.get(&object);

    if note.is_some() {
        if force.get() == 0 {
            if d.has_messages() {
                return error!(
                    "Cannot add notes. Found existing notes for object {}. Use '-f' to overwrite existing notes",
                    object
                );
            }
            // Redirect to "edit" subcommand.
            //
            // We only end up here if none of -m/-F/-c/-C or -f are
            // given. The original args are therefore still in
            // args[0..2].
            args[0] = b"edit".to_vec();
            return append_edit(args, prefix);
        }
        eprintf!("Overwriting existing notes for object {}\n", object);
    }

    d.prepare(&object, note.as_ref());
    if !d.buf.is_empty() || allow_empty.get() {
        if t.add(&object, &d.write(), Some(combine_notes_overwrite)) != 0 {
            BUG!("combine_notes_overwrite failed");
        }
        commit_notes(the_repository(), &mut t, b"Notes added by 'git notes add'");
    } else {
        eprintf!("Removing note for object {}\n", object);
        t.remove(&object);
        commit_notes(the_repository(), &mut t, b"Notes removed by 'git notes add'");
    }
    d.cleanup();
    0
}

fn copy(mut args: Args, prefix: Prefix) -> i32 {
    let (force, from_stdin) = (Cell::new(0), Cell::new(false));
    let rewrite_cmd: RefCell<OptString> = RefCell::default();
    let options = [
        opt_force(&force, "replace existing notes", PARSE_OPT_NOCOMPLETE),
        opt_bool(0, "stdin", &from_stdin, "read objects from stdin"),
        opt_string(0, "for-rewrite", &rewrite_cmd, "command", "load rewriting config for <command> (implies --stdin)"),
    ];
    parse_options(&mut args, prefix, &options, COPY_USAGE, 0);

    let rewrite_cmd = rewrite_cmd.borrow().clone();
    if from_stdin.get() || rewrite_cmd.is_some() {
        if !args.is_empty() {
            too_many_arguments(COPY_USAGE, &options);
        }
        return notes_copy_from_stdin(force.get() != 0, rewrite_cmd.as_deref());
    }
    if args.is_empty() {
        error!("too few arguments");
        usage_with_options(COPY_USAGE, &options);
    }
    if args.len() > 2 {
        too_many_arguments(COPY_USAGE, &options);
    }

    let from_obj = get_oid_or_die(&args[0]);
    let object = get_oid_or_die(args.get(1).map_or(b"HEAD", Vec::as_slice));
    let mut t = init_notes_check(b"copy", NOTES_INIT_WRITABLE);

    if t.get(&object).is_some() {
        if force.get() == 0 {
            return error!(
                "Cannot copy notes. Found existing notes for object {}. Use '-f' to overwrite existing notes",
                object
            );
        }
        eprintf!("Overwriting existing notes for object {}\n", object);
    }

    let Some(from_note) = t.get(&from_obj) else {
        return error!("missing notes on source object {}. Cannot copy.", from_obj);
    };
    if t.add(&object, &from_note, Some(combine_notes_overwrite)) != 0 {
        BUG!("combine_notes_overwrite failed");
    }
    commit_notes(the_repository(), &mut t, b"Notes added by 'git notes copy'");
    0
}

fn append_edit(mut args: Args, prefix: Prefix) -> i32 {
    let allow_empty = Cell::new(false);
    let mut d = NoteData::new();
    let (contents, edit_option, reuse, format) = d.options();
    let mut options = Vec::from(contents);
    options.extend([reuse, edit_option, opt_bool(0, "allow-empty", &allow_empty, "allow storing empty note")]);
    options.extend(format);
    let edit = args[0] == b"edit";
    let usage = if edit { EDIT_USAGE } else { APPEND_USAGE };

    parse_options(&mut args, prefix, &options, usage, PARSE_OPT_KEEP_ARGV0);
    if args.len() > 2 {
        too_many_arguments(usage, &options);
    }
    drop(options);

    if d.has_messages() {
        d.concat_messages();
        if edit {
            eprintf!(
                "The -m/-F/-c/-C options have been deprecated for the 'edit' subcommand.\n\
                 Please use 'git notes add -f -m/-F/-c/-C' instead.\n"
            );
        }
    }

    let r = the_repository();
    let object = get_oid_or_die(args.get(1).map_or(b"HEAD", Vec::as_slice));
    let mut t = init_notes_check(&args[0], NOTES_INIT_WRITABLE);
    let note = t.get(&object);

    d.prepare(&object, note.as_ref().filter(|_| edit));

    if let Some(note) = note.filter(|_| !edit) {
        // Append buf to previous note contents
        let Some((_, mut buf)) = r.objects().read_object(&note) else { die!("unable to read {}", note) };
        if !d.buf.is_empty() && !buf.is_empty() {
            d.append_separator(&mut buf);
        }
        d.buf.splice(0..0, buf);
    }

    let verb = if !d.buf.is_empty() || allow_empty.get() {
        if t.add(&object, &d.write(), Some(combine_notes_overwrite)) != 0 {
            BUG!("combine_notes_overwrite failed");
        }
        "added"
    } else {
        eprintf!("Removing note for object {}\n", object);
        t.remove(&object);
        "removed"
    };
    let name = if edit { "edit" } else { "append" };
    commit_notes(r, &mut t, format!("Notes {verb} by 'git notes {name}'").as_bytes());
    d.cleanup();
    0
}

fn show(mut args: Args, prefix: Prefix) -> i32 {
    parse_options(&mut args, prefix, &[], SHOW_USAGE, 0);
    if args.len() > 1 {
        too_many_arguments(SHOW_USAGE, &[]);
    }
    let object = get_oid_or_die(args.first().map_or(b"HEAD", Vec::as_slice));
    match init_notes_check(b"show", 0).get(&object) {
        Some(note) => execv_git_cmd(&["show", &note.to_string()]),
        None => error!("no note found for object {}.", object),
    }
}

fn merge_abort(o: &NotesMergeOptions) -> i32 {
    let mut ret = 0;

    // Remove .git/NOTES_MERGE_PARTIAL and .git/NOTES_MERGE_REF, and
    // .git/NOTES_MERGE_WORKTREE.
    let refs = get_main_ref_store(the_repository());
    if refs.delete_ref(None, b"NOTES_MERGE_PARTIAL", None, 0) != 0 {
        ret = error!("failed to delete ref NOTES_MERGE_PARTIAL");
    }
    if refs.delete_ref(None, b"NOTES_MERGE_REF", None, REF_NO_DEREF) != 0 {
        ret = error!("failed to delete ref NOTES_MERGE_REF");
    }
    if o.abort() != 0 {
        ret = error!("failed to remove 'git notes merge' worktree");
    }
    ret
}

fn merge_commit(o: &mut NotesMergeOptions) -> i32 {
    // Read partial merge result from .git/NOTES_MERGE_PARTIAL,
    // and target notes ref from .git/NOTES_MERGE_REF.
    let r = the_repository();
    let Some(oid) = repo_get_oid(r, b"NOTES_MERGE_PARTIAL") else { die!("failed to read ref NOTES_MERGE_PARTIAL") };
    let Some(partial) = lookup_commit_reference(r, &oid) else {
        die!("could not find commit from NOTES_MERGE_PARTIAL.");
    };
    if partial.parse(r) != 0 {
        die!("could not parse commit from NOTES_MERGE_PARTIAL.");
    }
    let parent_oid = list_iter(partial.parents()).next().map(|parent| parent.object.oid);

    let mut t = NotesTree::new(Some(b"NOTES_MERGE_PARTIAL"), Some(combine_notes_overwrite), 0);

    let refs = get_main_ref_store(r);
    let Ok(local_ref) = refs.resolve_ref_unsafe(b"NOTES_MERGE_REF", 0) else {
        die!("failed to resolve NOTES_MERGE_REF")
    };
    o.local_ref = local_ref.name;

    let oid = o.commit(&mut t, partial);

    // Reuse existing commit message in reflog message
    let msg = [b"notes: ", commit_subject(r, partial).as_slice()].concat();
    refs.update_ref(Some(&msg), &o.local_ref, &oid, parent_oid.as_ref(), 0, ActionOnErr::Die);
    merge_abort(o)
}

fn config_notes_strategy(key: &str) -> Option<NotesMergeStrategy> {
    let r = the_repository();
    let value = r.config_get_string(key)?;
    Some(NotesMergeStrategy::parse(&value).unwrap_or_else(|| {
        git_die_config(r, key.as_bytes(), Some(format_args!("unknown notes merge strategy {}", b(&value))))
    }))
}

fn merge(mut args: Args, prefix: Prefix) -> i32 {
    let r = the_repository();
    let (do_commit, do_abort, verbosity) = (Cell::new(false), Cell::new(false), Cell::new(0));
    let strategy: RefCell<OptString> = RefCell::default();
    let [verbose, quiet] = opt_verbosity(&verbosity);
    let options = [
        opt_group("General options"),
        verbose,
        quiet,
        opt_group("Merge options"),
        opt_string(
            b's',
            "strategy",
            &strategy,
            "strategy",
            "resolve notes conflicts using the given strategy (manual/ours/theirs/union/cat_sort_uniq)",
        ),
        opt_group("Committing unmerged notes"),
        opt_bool(0, "commit", &do_commit, "finalize notes merge by committing unmerged notes").flags(PARSE_OPT_NONEG),
        opt_group("Aborting notes merge resolution"),
        opt_bool(0, "abort", &do_abort, "abort notes merge").flags(PARSE_OPT_NONEG),
    ];
    parse_options(&mut args, prefix, &options, MERGE_USAGE, 0);

    let strategy = strategy.borrow().clone();
    let (do_commit, do_abort) = (do_commit.get(), do_abort.get());
    let do_merge = strategy.is_some() || !do_commit && !do_abort;
    if u8::from(do_merge) + u8::from(do_commit) + u8::from(do_abort) != 1 {
        error!("cannot mix --commit, --abort or -s/--strategy");
        usage_with_options(MERGE_USAGE, &options);
    }
    if do_merge && args.len() != 1 {
        error!("must specify a notes ref to merge");
        usage_with_options(MERGE_USAGE, &options);
    } else if !do_merge && !args.is_empty() {
        too_many_arguments(MERGE_USAGE, &options);
    }

    let mut o = NotesMergeOptions::new(r);
    o.verbosity += verbosity.get();
    if do_abort {
        return merge_abort(&o);
    }
    if do_commit {
        return merge_commit(&mut o);
    }

    let notes_ref = default_notes_ref(r);
    o.local_ref = notes_ref.clone();
    o.remote_ref = args.swap_remove(0);
    expand_loose_notes_ref(&mut o.remote_ref);

    let mut t = init_notes_check(b"merge", NOTES_INIT_WRITABLE);

    o.strategy = if let Some(strategy) = &strategy {
        NotesMergeStrategy::parse(strategy).unwrap_or_else(|| {
            error!("unknown -s/--strategy: {}", b(strategy));
            usage_with_options(MERGE_USAGE, &options)
        })
    } else {
        let Some(short_ref) = notes_ref.strip_prefix(b"refs/notes/") else {
            BUG!("local ref {} is outside of refs/notes/", b(&notes_ref));
        };
        // Names that are not UTF-8 cannot be configured by a `&str` key.
        std::str::from_utf8(short_ref)
            .ok()
            .and_then(|short_ref| config_notes_strategy(&format!("notes.{short_ref}.mergeStrategy")))
            .or_else(|| config_notes_strategy("notes.mergeStrategy"))
            .unwrap_or_default()
    };

    let msg = [b"notes: Merged notes from ", o.remote_ref.as_slice(), b" into ", &notes_ref].concat();
    o.commit_msg = msg[b"notes: ".len()..].to_vec();

    let (result, result_oid) = o.merge(&mut t);

    let refs = get_main_ref_store(r);
    if result >= 0 {
        // Merge resulted (trivially) in result_oid:
        // Update default notes ref with new commit
        refs.update_ref(Some(&msg), &notes_ref, &result_oid, None, 0, ActionOnErr::Die);
        return 0;
    }

    // Merge has unresolved conflicts:
    // Update .git/NOTES_MERGE_PARTIAL with partial merge result
    refs.update_ref(Some(&msg), b"NOTES_MERGE_PARTIAL", &result_oid, None, 0, ActionOnErr::Die);
    // Store ref-to-be-updated into .git/NOTES_MERGE_REF
    if let Some(wt) = find_shared_symref(&get_worktrees(r), b"NOTES_MERGE_REF", &notes_ref) {
        die!("a notes merge into {} is already in-progress at {}", b(&notes_ref), b(&wt.path));
    }
    if refs.update_symref(b"NOTES_MERGE_REF", &notes_ref, None) != 0 {
        die!("failed to store link to current notes ref ({})", b(&notes_ref));
    }
    eprintf!(
        "Automatic notes merge failed. Fix conflicts in {} and commit the result with 'git notes merge --commit', \
         or abort the merge with 'git notes merge --abort'.\n",
        b(&repo_git_path(r, NOTES_MERGE_WORKTREE))
    );
    1 // return non-zero on conflicts
}

fn remove_one_note(t: &mut NotesTree, name: &[u8], ignore_missing: bool) -> bool {
    let Some(oid) = repo_get_oid(the_repository(), name) else {
        error!("Failed to resolve '{}' as a valid ref.", b(name));
        return false;
    };
    let removed = t.remove(&oid);
    if removed {
        eprintf!("Removing note for object {}\n", b(name));
    } else {
        eprintf!("Object {} has no note\n", b(name));
    }
    removed || ignore_missing
}

fn remove(mut args: Args, prefix: Prefix) -> i32 {
    let (ignore_missing, from_stdin) = (Cell::new(false), Cell::new(false));
    let options = [
        opt_bit(0, "ignore-missing", &ignore_missing, "attempt to remove non-existent note is not an error", true),
        opt_bool(0, "stdin", &from_stdin, "read object names from the standard input"),
    ];
    parse_options(&mut args, prefix, &options, REMOVE_USAGE, 0);

    let mut t = init_notes_check(b"remove", NOTES_INIT_WRITABLE);
    if args.is_empty() && !from_stdin.get() {
        args.push(b"HEAD".to_vec());
    }
    let mut ok = true;
    for name in &args {
        ok &= remove_one_note(&mut t, name, ignore_missing.get());
    }
    if from_stdin.get() {
        let mut line = Vec::new();
        while strbuf::getwholeline(&mut line, &mut stdin(), b'\n') {
            strbuf::rtrim(&mut line);
            ok &= remove_one_note(&mut t, strbuf::until_nul(&line), ignore_missing.get());
        }
    }
    if ok {
        commit_notes(the_repository(), &mut t, b"Notes removed by 'git notes remove'");
    }
    i32::from(!ok)
}

fn prune(mut args: Args, prefix: Prefix) -> i32 {
    let (show_only, verbose) = (Cell::new(false), Cell::new(0));
    let options = [opt_dry_run(&show_only, "do not remove, show only"), opt_verbose(&verbose, "report pruned notes")];
    parse_options(&mut args, prefix, &options, PRUNE_USAGE, 0);
    if !args.is_empty() {
        too_many_arguments(PRUNE_USAGE, &options);
    }

    let mut t = init_notes_check(b"prune", NOTES_INIT_WRITABLE);
    let mut flags = if verbose.get() != 0 { NOTES_PRUNE_VERBOSE } else { 0 };
    if show_only.get() {
        flags |= NOTES_PRUNE_VERBOSE | NOTES_PRUNE_DRYRUN;
    }
    t.prune(flags);
    if !show_only.get() {
        commit_notes(the_repository(), &mut t, b"Notes removed by 'git notes prune'");
    }
    0
}

fn get_ref(mut args: Args, prefix: Prefix) -> i32 {
    parse_options(&mut args, prefix, &[], GET_REF_USAGE, 0);
    if !args.is_empty() {
        too_many_arguments(GET_REF_USAGE, &[]);
    }
    puts(default_notes_ref(the_repository()));
    0
}

pub fn cmd_notes(mut args: Args, prefix: Prefix, _repo: Option<&'static Repository>) -> i32 {
    let override_notes_ref: RefCell<OptString> = RefCell::default();
    let subcommand: Cell<Option<fn(Args, Prefix) -> i32>> = Cell::new(None);
    let options = [
        opt_string(0, "ref", &override_notes_ref, "notes-ref", "use notes from <notes-ref>"),
        opt_subcommand("list", &subcommand, list as fn(Args, Prefix) -> i32),
        opt_subcommand("add", &subcommand, add),
        opt_subcommand("copy", &subcommand, copy),
        opt_subcommand("append", &subcommand, append_edit),
        opt_subcommand("edit", &subcommand, append_edit),
        opt_subcommand("show", &subcommand, show),
        opt_subcommand("merge", &subcommand, merge),
        opt_subcommand("remove", &subcommand, remove),
        opt_subcommand("prune", &subcommand, prune),
        opt_subcommand("get-ref", &subcommand, get_ref),
    ];

    repo_config(Some(the_repository()), &mut git_default_config);
    parse_options(&mut args, prefix, &options, NOTES_USAGE, PARSE_OPT_SUBCOMMAND_OPTIONAL);
    if subcommand.get().is_none()
        && let Some(name) = args.first()
    {
        error!("unknown subcommand: `{}'", b(name));
        usage_with_options(NOTES_USAGE, &options);
    }

    if let Some(ref_) = &*override_notes_ref.borrow() {
        let mut ref_ = ref_.clone();
        expand_notes_ref(&mut ref_);
        setenv(GIT_NOTES_REF_ENVIRONMENT, &ref_);
    }

    i32::from(subcommand.get().unwrap_or(list)(args, prefix) != 0)
}
