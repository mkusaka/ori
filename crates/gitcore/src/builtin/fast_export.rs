//! `git fast-export`. Ported from builtin/fast-export.c.
//!
//! Copyright (C) 2007 Johannes E. Schindelin

use crate::alloc::{CommitRef, ObjectRef, TagRef};
use crate::blob::lookup_blob;
use crate::commit::{find_commit_header, list_count, list_iter, lookup_commit};
use crate::commit_slab::CommitSlab;
use crate::config::repo_config;
use crate::cstdlib::{StrCase, c_str, strtoumax};
use crate::decorate::Decoration;
use crate::diff::*;
use crate::diffcore::DiffQueue;
use crate::environment::git_default_config;
use crate::gpg_interface::{SignMode, get_signature_format, parse_sign_mode, parse_signed_buffer};
use crate::hash::ObjectId;
use crate::hex::get_oid_hex;
use crate::ident::split_ident_line;
use crate::object::{ObjectType, s_isgitlink};
use crate::object_file::check_object_signature;
use crate::parse::git_parse_maybe_bool;
use crate::parse_options::*;
use crate::parse_options_cb::opt_strvec;
use crate::qsort::qsort_by;
use crate::quote::quote_c_style;
use crate::refs::repo_dwim_ref;
use crate::refspec::Refspec;
use crate::repository::{Repository, the_repository};
use crate::revision::{RevInfo, SHOWN, TREESAME, UNINTERESTING, setup_revisions};
use crate::stdio::{self, Stream};
use crate::string_list::StringList;
use crate::tree_diff::{diff_root_tree_oid, diff_tree_oid};
use crate::usage::b;
use crate::utf8::reencode_string;
use crate::wrapper::{fopen_for_writing, stat, xfopen_read};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

const FAST_EXPORT_USAGE: &[&str] = &["git fast-export [<options>] [<revision-range>] [[--] <path>...]"];

#[derive(Clone, Copy)]
enum TagOfFilteredMode {
    Abort,
    Drop,
    Rewrite,
}

#[derive(Clone, Copy)]
enum ReencodeMode {
    Abort,
    Yes,
    No,
}

/// One cache of X->Y, so that we can repeatedly replace the same anonymized
/// string with another, and the counter of the function that generates them.
#[derive(Default)]
struct AnonymizedMap {
    map: RefCell<HashMap<Vec<u8>, Rc<[u8]>>>,
    counter: Cell<u32>,
}

/// The static variables of upstream's file.
struct FastExport {
    repo: &'static Repository,
    progress: Cell<i32>,
    signed_tag_mode: Cell<SignMode>,
    signed_commit_mode: Cell<SignMode>,
    tag_of_filtered_mode: Cell<TagOfFilteredMode>,
    reencode_mode: Cell<ReencodeMode>,
    fake_missing_tagger: Cell<bool>,
    use_done_feature: Cell<bool>,
    no_data: Cell<bool>,
    full_tree: Cell<bool>,
    reference_excluded_commits: Cell<bool>,
    show_original_ids: Cell<bool>,
    mark_tags: Cell<bool>,
    anonymize: Cell<bool>,
    extra_refs: RefCell<StringList<ObjectRef>>,
    tag_refs: RefCell<StringList<ObjectRef>>,
    idnums: RefCell<Decoration<u32>>,
    last_idnum: Cell<u32>,
    shown_objects: Cell<i32>,
    paths_of_changed_objects: RefCell<StringList>,

    anonymized_seeds: RefCell<HashMap<Vec<u8>, Rc<[u8]>>>,
    anon_paths: AnonymizedMap,
    anon_oids: AnonymizedMap,
    anon_refs: AnonymizedMap,
    anon_idents: AnonymizedMap,
    anon_tags: AnonymizedMap,
    anon_blobs: Cell<i32>,
    anon_messages: Cell<i32>,
}

fn parse_opt_sign_mode(val: &Cell<SignMode>, opt: &Opt<'_>, arg: Option<&[u8]>, unset: bool) -> i32 {
    if unset {
        return 0;
    }
    let arg = arg.unwrap_or_default();
    match parse_sign_mode(arg) {
        None | Some((SignMode::StripIfInvalid | SignMode::SignIfInvalid | SignMode::AbortIfInvalid, _)) => {
            error!("unknown {} mode: {}", b(opt.long()), b(arg))
        }
        Some((mode, _)) => {
            val.set(mode);
            0
        }
    }
}

fn parse_opt_tag_of_filtered_mode(val: &Cell<TagOfFilteredMode>, arg: Option<&[u8]>, unset: bool) -> i32 {
    val.set(match arg.unwrap_or_default() {
        _ if unset => TagOfFilteredMode::Abort,
        b"abort" => TagOfFilteredMode::Abort,
        b"drop" => TagOfFilteredMode::Drop,
        b"rewrite" => TagOfFilteredMode::Rewrite,
        arg => return error!("unknown tag-of-filtered mode: {}", b(arg)),
    });
    0
}

fn parse_opt_reencode_mode(val: &Cell<ReencodeMode>, arg: Option<&[u8]>, unset: bool) -> i32 {
    val.set(match arg.unwrap_or_default() {
        _ if unset => ReencodeMode::Abort,
        arg => match git_parse_maybe_bool(Some(arg)) {
            Some(false) => ReencodeMode::No,
            Some(true) => ReencodeMode::Yes,
            None if arg.strcaseeq(b"abort") => ReencodeMode::Abort,
            None => return error!("unknown reencoding mode: {}", b(arg)),
        },
    });
    0
}

fn parse_opt_anonymize_map(map: &RefCell<HashMap<Vec<u8>, Rc<[u8]>>>, arg: Option<&[u8]>, unset: bool) -> i32 {
    bug_on_opt_neg(unset);
    let arg = arg.unwrap_or_default();
    let (key, value) = match arg.iter().position(|&c| c == b':') {
        Some(delim) => (&arg[..delim], &arg[delim + 1..]),
        None => (arg, arg),
    };
    if key.is_empty() || value.is_empty() {
        return error!("--anonymize-map token cannot be empty");
    }
    map.borrow_mut().insert(key.to_vec(), value.into());
    0
}

fn find(s: &[u8], needle: &[u8]) -> Option<usize> {
    s.windows(needle.len()).position(|w| w == needle)
}

/// `strchrnul(s + from, '\n') - s`
fn end_of_line(s: &[u8], from: usize) -> usize {
    s[from..].iter().position(|&c| c == b'\n').map_or(s.len(), |i| from + i)
}

/// Where the subslice begins in `s`.
fn offset_in(s: &[u8], sub: &[u8]) -> usize {
    sub.as_ptr() as usize - s.as_ptr() as usize
}

/// A line of a marks file.
pub struct MarkLine {
    pub mark: u64,
    line: Vec<u8>,
    /// Where the object name begins.
    hex: usize,
}

impl MarkLine {
    /// Upstream reads into a buffer of 512 bytes. `None` at the end; dies if
    /// this is not a mark that is followed by a space.
    pub fn read(f: &mut Stream) -> Option<MarkLine> {
        let mut line = Vec::new();
        if !f.read_until(b'\n', &mut line) {
            return None;
        }
        line.truncate(511);
        let text = c_str(&line);
        if !(text.starts_with(b":") && text.ends_with(b"\n")) {
            die!("corrupt mark line: {}", b(text));
        }
        line.pop();
        let (mark, len) = strtoumax(&line[1..]);
        let line = MarkLine { mark, line, hex: len + 2 };
        if mark == 0 || len == 0 || line.line.get(len + 1) != Some(&b' ') {
            line.corrupt();
        }
        Some(line)
    }

    pub fn hex(&self) -> &[u8] {
        &self.line[self.hex..]
    }

    pub fn corrupt(&self) -> ! {
        die!("corrupt mark line: {}", b(&self.line))
    }
}

fn rewrite_commit(mut p: CommitRef) -> Option<CommitRef> {
    loop {
        if list_count(p.parents()) > 1 || p.obj().has(UNINTERESTING) || !p.obj().has(TREESAME) {
            return Some(p);
        }
        p = list_iter(p.parents()).next()?;
    }
}

/// `print_path_1()`
fn print_path_1(path: &[u8]) {
    let mut quoted = Vec::new();
    if quote_c_style(path, &mut quoted, 0) {
        printf!("{}", b(&quoted));
    } else if path.contains(&b' ') {
        printf!("\"{}\"", b(path));
    } else {
        printf!("{}", b(path));
    }
}

/// `find_commit_multiline_header()`: similar to `find_commit_header()`, except
/// that it handles multi-line headers, rather than simply returning the first
/// line of the header. Returns the value without the ' ' line continuation
/// markers, and where the line feed is that immediately follows it.
fn find_commit_multiline_header(buf: &[u8], from: usize, key: &str) -> Option<(Vec<u8>, usize)> {
    let first = find_commit_header(buf.get(from..)?, key)?;
    let mut eol = offset_in(buf, first) + first.len();
    let mut val = first.to_vec();
    while buf[eol..].starts_with(b"\n ") {
        let bol = eol + 2;
        eol = end_of_line(buf, bol);
        val.push(b'\n');
        val.extend_from_slice(&buf[bol..eol]);
    }
    Some((val, eol))
}

fn append_signatures_for_header(
    signatures: &mut Vec<(Vec<u8>, &'static str)>,
    buf: &[u8],
    pos: usize,
    header: &str,
    object_hash: &'static str,
) -> usize {
    let mut start = pos;
    while let Some((signature, end)) = find_commit_multiline_header(buf, start + 1, header) {
        signatures.push((signature, object_hash));
        start = end;
    }
    start
}

fn print_signature(signature: &[u8], object_hash: &str) {
    printf!("gpgsig {} {}\ndata {}\n{}\n", object_hash, get_signature_format(signature), signature.len(), b(signature));
}

impl AnonymizedMap {
    fn next(&self) -> u32 {
        self.counter.replace(self.counter.get().wrapping_add(1))
    }
}

impl FastExport {
    /// `anonymize_str()`: the actual generation is farmed out to the generate
    /// function.
    fn anonymize_str(&self, map: &AnonymizedMap, generate: impl Fn(u32) -> String, orig: &[u8]) -> Rc<[u8]> {
        // First check if it's a token the user configured manually...
        if let Some(anon) = self.anonymized_seeds.borrow().get(orig) {
            return anon.clone();
        }
        // ...otherwise check if we've already seen it in this context...
        // ...and finally generate a new mapping if necessary
        let mut known = map.map.borrow_mut();
        if let Some(anon) = known.get(orig) {
            return anon.clone();
        }
        let anon: Rc<[u8]> = generate(map.next()).into_bytes().into();
        known.insert(orig.to_vec(), anon.clone());
        anon
    }

    /// `anonymize_path()`: anonymizes each component of a path individually, so
    /// that paths a/b and a/c will share a common root. Repeated lookups for "a"
    /// yield the same value.
    fn anonymize_path(&self, out: &mut Vec<u8>, path: &[u8], map: &AnonymizedMap, generate: fn(u32) -> String) {
        for part in path.split_inclusive(|&c| c == b'/') {
            let component = part.strip_suffix(b"/").unwrap_or(part);
            out.extend_from_slice(&self.anonymize_str(map, generate, component));
            out.extend_from_slice(&part[component.len()..]);
        }
    }

    fn mark_object(&self, object: ObjectRef, mark: u32) {
        self.idnums.borrow_mut().add(object, mark);
    }

    fn mark_next_object(&self, object: ObjectRef) -> u32 {
        let mark = self.last_idnum.get().wrapping_add(1);
        self.last_idnum.set(mark);
        self.mark_object(object, mark);
        mark
    }

    fn get_object_mark(&self, object: ObjectRef) -> u32 {
        self.idnums.borrow().lookup(object).copied().unwrap_or(0)
    }

    fn show_progress(&self) {
        let progress = self.progress.get();
        if progress == 0 {
            return;
        }
        let counter = self.shown_objects.get().wrapping_add(1);
        self.shown_objects.set(counter);
        if counter.wrapping_rem(progress) == 0 {
            printf!("progress {} objects\n", counter);
        }
    }

    fn export_blob(&self, oid: &ObjectId) {
        if self.no_data.get() || oid.is_null() {
            return;
        }
        let r = self.repo;
        if r.lookup_object(oid).is_some_and(|object| object.has(SHOWN)) {
            return;
        }

        let (buf, object) = if self.anonymize.get() {
            // Ideally we would want some transformation of the blob data here
            // that is unreversible, but would still be the same size and have
            // the same data relationship to other blobs (so that we get the same
            // delta and packing behavior as the original). But the first and last
            // requirements there are probably mutually exclusive, so let's take
            // the easy way out for now, and just generate arbitrary content.
            //
            // There's no need to cache this result, since we already handle blob
            // content caching with marks.
            let counter = self.anon_blobs.replace(self.anon_blobs.get() + 1);
            (format!("anonymous blob {counter}").into_bytes(), lookup_blob(r, oid).map(|blob| blob.obj()))
        } else {
            let Some((ty, buf)) = r.objects().read_object(oid) else { die!("could not read blob {}", oid) };
            if !check_object_signature(r, oid, &buf, ty) {
                die!("oid mismatch in blob {}", oid);
            }
            // Only trees and commits keep their data.
            let object = if ty == ObjectType::Blob {
                lookup_blob(r, oid).map(|blob| {
                    blob.parse_buffer();
                    blob.obj()
                })
            } else {
                r.parse_object_buffer(oid, ty, buf.clone())
            };
            (buf, object)
        };
        let Some(object) = object else { die!("could not read blob {}", oid) };

        let mark = self.mark_next_object(object);
        printf!("blob\nmark :{}\n", mark);
        if self.show_original_ids.get() {
            printf!("original-oid {}\n", oid);
        }
        printf!("data {}\n", buf.len());
        {
            let mut out = stdio::stdout();
            out.write(&buf);
            if out.error() {
                die_errno!("could not write blob '{}'", oid);
            }
        }
        printf!("\n");

        self.show_progress();
        object.set_flags(SHOWN);
    }

    fn print_path(&self, path: &[u8]) {
        if self.anonymize.get() {
            let mut anon = Vec::new();
            self.anonymize_path(&mut anon, path, &self.anon_paths, |n| format!("path{n}"));
            print_path_1(&anon);
        } else {
            print_path_1(path);
        }
    }

    /// The object name as it is printed.
    fn anonymize_oid(&self, oid: &ObjectId) -> String {
        let hex = oid.to_string();
        if !self.anonymize.get() {
            return hex;
        }
        // avoid null oid
        let generate = |n: u32| format!("{:0width$x}", n.wrapping_add(1), width = oid.algo().hexsz());
        String::from_utf8_lossy(&self.anonymize_str(&self.anon_oids, generate, hex.as_bytes())).into_owned()
    }

    fn show_filemodify(&self, queue: &DiffQueue) {
        // Handle files below a directory first, in case they are all deleted
        // and the directory changes to a file or symlink.
        let mut queue = queue.clone();
        qsort_by(&mut queue, |a, b| {
            let (name_a, name_b) = (a.one.path.borrow(), b.one.path.borrow());
            let len = name_a.len().min(name_b.len());
            // Comparing the names will sort 'd' before 'd/e', we want 'd/e' before 'd'.
            //
            // Move 'R'ename entries last so that all references of the file
            // appear in the output before it is renamed (e.g., when a file
            // was copied and renamed in the same commit).
            name_a[..len]
                .cmp(&name_b[..len])
                .then(name_b.len().cmp(&name_a.len()))
                .then((a.status.get() == b'R').cmp(&(b.status.get() == b'R')))
        });

        let mut changed = self.paths_of_changed_objects.borrow_mut();
        for pair in &queue {
            let (ospec, spec) = (&pair.one, &pair.two);
            let (opath, path) = (ospec.path.borrow(), spec.path.borrow());
            let status = pair.status.get();
            match status {
                DIFF_STATUS_DELETED => {
                    printf!("D ");
                    self.print_path(&path);
                    changed.insert(&path[..]);
                    printf!("\n");
                    continue;
                }
                DIFF_STATUS_COPIED | DIFF_STATUS_RENAMED => {
                    // If a change in the file corresponding to ospec->path
                    // has been observed, we cannot trust its contents
                    // because the diff is calculated based on the prior
                    // contents, not the current contents.  So, declare a
                    // copy or rename only if there was no change observed.
                    if !changed.has_string(&opath) {
                        printf!("{} ", char::from(status));
                        self.print_path(&opath);
                        printf!(" ");
                        self.print_path(&path);
                        changed.insert(&path[..]);
                        printf!("\n");

                        if ospec.oid == spec.oid && ospec.mode == spec.mode {
                            continue;
                        }
                    }
                }
                DIFF_STATUS_TYPE_CHANGED | DIFF_STATUS_MODIFIED | DIFF_STATUS_ADDED => {}
                _ => die!("unexpected comparison status '{}' for {}, {}", char::from(status), b(&**opath), b(&**path)),
            }

            // Links refer to objects in another repositories;
            // output the SHA-1 verbatim.
            let (mode, oid) = (spec.mode.get(), spec.oid.get());
            if self.no_data.get() || s_isgitlink(mode) {
                printf!("M {:06o} {} ", mode, self.anonymize_oid(&oid));
            } else {
                let Some(object) = self.repo.lookup_object(&oid) else { BUG!("blob {} was not exported", oid) };
                printf!("M {:06o} :{} ", mode, self.get_object_mark(object));
            }
            self.print_path(&path);
            changed.insert(&path[..]);
            printf!("\n");
        }
    }

    fn anonymize_refname(&self, mut refname: &[u8]) -> Vec<u8> {
        // If any of these prefixes is found, we will leave it intact
        // so that tags remain tags and so forth.
        let mut anon = Vec::new();
        for prefix in [&b"refs/heads/"[..], b"refs/tags/", b"refs/remotes/", b"refs/"] {
            if let Some(rest) = refname.strip_prefix(prefix) {
                anon.extend_from_slice(prefix);
                refname = rest;
                break;
            }
        }
        self.anonymize_path(&mut anon, refname, &self.anon_refs, |n| format!("ref{n}"));
        anon
    }

    /// `anonymize_ident_line()`: our strategy here is to anonymize the names and
    /// email addresses, but keep timestamps intact, as they influence things like
    /// traversal order (and by themselves should not be too revealing).
    fn anonymize_ident_line(&self, line: &[u8]) -> Vec<u8> {
        // skip "committer", "author", "tagger", etc
        let Some(end_of_header) = line.iter().position(|&c| c == b' ') else {
            BUG!("malformed line fed to anonymize_ident_line: {}", b(line));
        };
        let (header, ident) = line.split_at(end_of_header + 1);
        let mut out = header.to_vec();
        match split_ident_line(ident).and_then(|split| Some((split.mail, split.date?))) {
            Some((mail, (date, tz))) => {
                let name_and_mail = &ident[..offset_in(ident, mail) + mail.len()];
                let generate = |n| format!("User {n} <user{n}@example.com>");
                out.extend_from_slice(&self.anonymize_str(&self.anon_idents, generate, name_and_mail));
                out.push(b' ');
                out.extend_from_slice(&ident[offset_in(ident, date)..offset_in(ident, tz) + tz.len()]);
            }
            None => out.extend_from_slice(b"Malformed Ident <malformed@example.com> 0 -0000"),
        }
        out
    }

    fn handle_commit(&self, commit: CommitRef, rev: &mut RevInfo) {
        let r = self.repo;
        let oid = commit.obj().oid;
        let tree_oid =
            |c: CommitRef| c.tree_oid(r).unwrap_or_else(|| die!("unable to read tree of commit {}", c.obj().oid));
        let saved_output_format = std::mem::replace(&mut rev.diffopt.output_format, DIFF_FORMAT_CALLBACK);

        commit.parse_or_die();
        let commit_buffer = commit.buffer(r);
        let buf = c_str(&commit_buffer);

        let Some(author) = find(buf, b"\nauthor ").map(|i| i + 1) else {
            die!("could not find author in commit {}", oid);
        };
        let author_end = end_of_line(buf, author);
        let Some(committer) = find(&buf[author_end..], b"\ncommitter ").map(|i| author_end + i + 1) else {
            die!("could not find committer in commit {}", oid);
        };
        let mut cursor = end_of_line(buf, committer);
        let (mut author, mut committer) = (buf[author..author_end].to_vec(), buf[committer..cursor].to_vec());

        // find_commit_header() and find_commit_multiline_header() get
        // a `+ 1` because the cursor points at the trailing
        // "\n" at the end of the previous line, but they want a
        // pointer to the beginning of the next line.
        let mut encoding = None;
        if cursor < buf.len() {
            encoding = find_commit_header(&buf[cursor + 1..], "encoding");
            if let Some(encoding) = encoding {
                cursor = offset_in(buf, encoding) + encoding.len();
            }
        }
        let mut signatures = Vec::new();
        if cursor < buf.len() {
            let after_sha1 = append_signatures_for_header(&mut signatures, buf, cursor, "gpgsig", "sha1");
            let after_sha256 = append_signatures_for_header(&mut signatures, buf, cursor, "gpgsig-sha256", "sha256");
            cursor = after_sha1.max(after_sha256);
        }
        let message = find(&buf[cursor..], b"\n\n").map_or(&b""[..], |i| &buf[cursor + i + 2..]);

        let first_parent = list_iter(commit.parents()).next();
        match first_parent {
            Some(parent)
                if (self.get_object_mark(parent.obj()) != 0 || self.reference_excluded_commits.get())
                    && !self.full_tree.get() =>
            {
                parent.parse_or_die();
                diff_tree_oid(Some(&tree_oid(parent)), Some(&tree_oid(commit)), b"", &mut rev.diffopt);
            }
            _ => diff_root_tree_oid(&tree_oid(commit), b"", &mut rev.diffopt),
        }

        // Export the referenced blobs, and remember the marks.
        for pair in &rev.diffopt.queue {
            if !s_isgitlink(pair.two.mode.get()) {
                self.export_blob(&pair.two.oid.get());
            }
        }

        let Some(refname) = rev.sources.as_mut().and_then(|sources| sources.at(commit).clone()) else {
            BUG!("commit {} has no source", oid);
        };
        let mut refname = refname.to_vec();
        // FIXME: remove() below for each ref is overall
        // O(N^2).  Compared to a history walk and diffing trees, this is
        // just lost in the noise in practice.  However, theoretically a
        // repo may have enough refs for this to become slow.
        self.extra_refs.borrow_mut().remove(&refname);
        if self.anonymize.get() {
            refname = self.anonymize_refname(&refname);
            committer = self.anonymize_ident_line(&committer);
            author = self.anonymize_ident_line(&author);
        }

        let mark = self.mark_next_object(commit.obj());
        let mut reencoded = None;
        if self.anonymize.get() {
            // We do not even bother to cache commit messages, as they are unlikely
            // to be repeated verbatim, and it is not that interesting when they are.
            let counter = self.anon_messages.replace(self.anon_messages.get() + 1);
            reencoded = Some(format!("subject {counter}\n\nbody\n").into_bytes());
        } else if let Some(encoding) = encoding {
            match self.reencode_mode.get() {
                ReencodeMode::Yes => reencoded = reencode_string(message, b"UTF-8", Some(encoding)),
                ReencodeMode::No => {}
                ReencodeMode::Abort => die!(
                    "encountered commit-specific encoding {} in commit {}; use --reencode=[yes|no] to handle it",
                    b(encoding),
                    oid
                ),
            }
        }
        if first_parent.is_none() {
            printf!("reset {}\n", b(&refname));
        }
        printf!("commit {}\nmark :{}\n", b(&refname), mark);
        if self.show_original_ids.get() {
            printf!("original-oid {}\n", oid);
        }
        printf!("{}\n{}\n", b(&author), b(&committer));
        if !signatures.is_empty() {
            let mode = self.signed_commit_mode.get();
            match mode {
                // Exporting modes
                SignMode::WarnVerbatim | SignMode::Verbatim => {
                    if mode == SignMode::WarnVerbatim {
                        warning!("exporting {} signature(s) for commit {}", signatures.len(), oid);
                    }
                    for (signature, object_hash) in &signatures {
                        print_signature(signature, object_hash);
                    }
                }
                // Stripping modes
                SignMode::WarnStrip => warning!("stripping signature(s) from commit {}", oid),
                SignMode::Strip => {}
                // Aborting modes
                SignMode::Abort => {
                    die!("encountered signed commit {}; use --signed-commits=<mode> to handle it", oid)
                }
                _ => BUG!("invalid signed_commit_mode value {}", mode as i32),
            }
        }
        if let (None, Some(encoding)) = (&reencoded, encoding) {
            printf!("encoding {}\n", b(encoding));
        }
        let message = reencoded.as_deref().map_or(message, c_str);
        printf!("data {}\n{}", message.len(), b(message));

        let mut prefix = "from";
        for parent in list_iter(commit.parents()) {
            let mark = self.get_object_mark(parent.obj());
            if mark != 0 {
                printf!("{} :{}\n", prefix, mark);
            } else if self.reference_excluded_commits.get() {
                printf!("{} {}\n", prefix, self.anonymize_oid(&parent.obj().oid));
            } else {
                continue;
            }
            prefix = "merge";
        }

        if self.full_tree.get() {
            printf!("deleteall\n");
        }
        rev.log_tree_diff_flush();
        self.paths_of_changed_objects.borrow_mut().clear();
        rev.diffopt.output_format = saved_output_format;

        printf!("\n");
        self.show_progress();
    }

    fn handle_tag(&self, name: &[u8], tag: TagRef) {
        let oid = tag.obj().oid;
        let target = |tag: TagRef| tag.tagged().unwrap_or_else(|| BUG!("tag {} was not parsed", tag.obj().oid));
        // Trees have no identifier in fast-export output, thus we have no way
        // to output tags of trees, tags of tags of trees, etc.  Simply omit
        // such tags.
        let mut tagged = target(tag);
        while let Some(nested) = tagged.as_tag() {
            tagged = target(nested);
        }
        if tagged.type_() == ObjectType::Tree {
            warning!("omitting tag {},\nsince tags of trees (or tags of tags of trees, etc.) are not supported.", oid);
            return;
        }

        let Some((_, buf)) = self.repo.objects().read_object(&oid) else { die!("could not read tag {}", oid) };
        let message_begin = find(&buf, b"\n\n").map(|i| i + 2);
        let mut message = message_begin.map(|i| c_str(&buf[i..]).to_vec());
        let tagger = match find(&buf[..message_begin.unwrap_or(buf.len())], b"\ntagger ") {
            None if self.fake_missing_tagger.get() => {
                b"tagger Unspecified Tagger <unspecified-tagger> 0 +0000".to_vec()
            }
            None => Vec::new(),
            Some(i) => {
                let line = c_str(&buf[i + 1..end_of_line(&buf, i + 1)]);
                if self.anonymize.get() { self.anonymize_ident_line(line) } else { line.to_vec() }
            }
        };

        let mut name = name.to_vec();
        if self.anonymize.get() {
            name = self.anonymize_refname(&name);
            message = message.map(|m| self.anonymize_str(&self.anon_tags, |n| format!("tag message {n}"), &m).to_vec());
        }
        let mut message = message.unwrap_or_default();

        // handle signed tags
        let sig_offset = parse_signed_buffer(&message);
        if sig_offset < message.len() {
            let mode = self.signed_tag_mode.get();
            match mode {
                // Exporting modes
                SignMode::WarnVerbatim => warning!("exporting signed tag {}", oid),
                SignMode::Verbatim => {}
                // Stripping modes
                SignMode::WarnStrip | SignMode::Strip => {
                    if mode == SignMode::WarnStrip {
                        warning!("stripping signature from tag {}", oid);
                    }
                    message.truncate(sig_offset);
                }
                // Aborting modes
                SignMode::Abort => die!("encountered signed tag {}; use --signed-tags=<mode> to handle it", oid),
                _ => BUG!("invalid signed_commit_mode value {}", mode as i32),
            }
        }

        // handle tag->tagged having been filtered out due to paths specified
        let tagged = target(tag);
        let null_oid = self.repo.hash_algo().null_oid();
        let mut tagged_mark = self.get_object_mark(tagged);
        if tagged_mark == 0 {
            match self.tag_of_filtered_mode.get() {
                TagOfFilteredMode::Abort => {
                    die!("tag {} tags unexported object; use --tag-of-filtered-object=<mode> to handle it", oid)
                }
                // Ignore this tag altogether
                TagOfFilteredMode::Drop => return,
                TagOfFilteredMode::Rewrite => {
                    if tagged.type_() == ObjectType::Tag && !self.mark_tags.get() {
                        die!("cannot export nested tags unless --mark-tags is specified.");
                    } else if let Some(commit) = tagged.as_commit() {
                        let Some(p) = rewrite_commit(commit) else {
                            printf!("reset {}\nfrom {}\n\n", b(&name), null_oid);
                            return;
                        };
                        tagged_mark = self.get_object_mark(p.obj());
                    }
                    // Otherwise it is either a blob or a tag, without a mark.
                }
            }
        }

        if tagged.type_() == ObjectType::Tag {
            printf!("reset {}\nfrom {}\n\n", b(&name), null_oid);
        }
        printf!("tag {}\n", b(name.strip_prefix(b"refs/tags/").unwrap_or(&name)));
        if self.mark_tags.get() {
            printf!("mark :{}\n", self.mark_next_object(tag.obj()));
        }
        if tagged_mark != 0 {
            printf!("from :{}\n", tagged_mark);
        } else {
            printf!("from {}\n", tagged.oid);
        }
        if self.show_original_ids.get() {
            printf!("original-oid {}\n", oid);
        }
        let eol = if tagger.is_empty() { "" } else { "\n" };
        printf!("{}{}data {}\n{}\n", b(&tagger), eol, message.len(), b(&message));
    }

    /// `get_commit()`: what the argument refers to after peeling tags, which are
    /// remembered for the end. `None` for types that cannot be exported.
    fn get_commit(&self, item: ObjectRef, name: &[u8], full_name: &[u8]) -> Option<ObjectRef> {
        if item.type_() == ObjectType::Commit {
            return Some(item);
        }
        item.as_tag()?;
        // handle nested tags
        let mut object = item;
        while let Some(tag) = object.as_tag() {
            self.repo.parse_object(&tag.obj().oid);
            self.tag_refs.borrow_mut().append(full_name).util = Some(object);
            object = tag.tagged().unwrap_or_else(|| die!("tag {} points nowhere?", b(name)));
        }
        Some(object)
    }

    fn get_tags_and_duplicates(&self, refspecs: &Refspec, revs: &mut RevInfo) {
        for e in revs.cmdline.clone() {
            if e.flags & UNINTERESTING != 0 {
                continue;
            }
            let (1, Some((_, mut full_name))) = repo_dwim_ref(self.repo, &e.name, false) else { continue };
            if !refspecs.items.is_empty()
                && let Some(private) = refspecs.apply(&full_name)
            {
                full_name = private;
            }

            let Some(item) = e.item else { BUG!("missing object for {}", b(&e.name)) };
            let Some(object) = self.get_commit(item, &e.name, &full_name) else {
                warning!("{}: unexpected object of type {}, skipping.", b(&e.name), item.type_().name());
                continue;
            };
            let commit = match object.type_() {
                ObjectType::Blob => {
                    self.export_blob(&object.oid);
                    continue;
                }
                // OBJ_TAG (nested tags) is already handled
                ty => match object.as_commit() {
                    Some(commit) => commit,
                    None => {
                        warning!("tag points to object of unexpected type {}, skipping.", ty.name());
                        continue;
                    }
                },
            };

            // Make sure this ref gets properly updated eventually, whether
            // through a commit or manually at the end.
            if item.type_() != ObjectType::Tag {
                self.extra_refs.borrow_mut().append(&full_name[..]).util = Some(object);
            }
            if let Some(sources) = revs.sources.as_mut() {
                sources.at(commit).get_or_insert_with(|| full_name.into());
            }
        }
        self.extra_refs.borrow_mut().sort_u();
    }

    fn handle_tags_and_duplicates(&self, extras: &StringList<ObjectRef>) {
        let null_oid = self.repo.hash_algo().null_oid();
        for item in extras.iter().rev() {
            let object = item.util.expect("always set");
            if let Some(tag) = object.as_tag() {
                self.handle_tag(&item.string, tag);
                continue;
            }
            let Some(commit) = object.as_commit() else { continue };
            let name = if self.anonymize.get() { self.anonymize_refname(&item.string) } else { item.string.clone() };
            // create refs pointing to already seen commits
            let Some(commit) = rewrite_commit(commit) else {
                // Neither this object nor any of its ancestors touch any
                // relevant paths, so it has been filtered to nothing.  Delete
                // it.
                printf!("reset {}\nfrom {}\n\n", b(&name), null_oid);
                continue;
            };

            let mark = self.get_object_mark(commit.obj());
            if mark == 0 {
                // Getting here means we have a commit which was excluded by a
                // negative refspec (e.g. fast-export ^HEAD HEAD).  If we are
                // referencing excluded commits, set the ref to the exact
                // commit.  Otherwise, the user wants the branch exported but
                // every commit in its history to be deleted, which basically
                // just means deletion of the ref.
                let oid = if self.reference_excluded_commits.get() { commit.obj().oid } else { null_oid };
                printf!("reset {}\nfrom {}\n\n", b(&name), oid);
                continue;
            }
            printf!("reset {}\nfrom :{}\n\n", b(&name), mark);
            self.show_progress();
        }
    }

    fn export_marks(&self, file: &[u8]) {
        let Some(mut f) = fopen_for_writing(file) else {
            die_errno!("unable to open marks file {} for writing.", b(file));
        };
        for (object, mark) in self.idnums.borrow().iter() {
            if object.type_() == ObjectType::Commit {
                f.printf(format_args!(":{} {}\n", mark, object.oid));
                if f.error() {
                    break;
                }
            }
        }
        let failed = f.error();
        if !f.close() || failed {
            error!("unable to write marks file {}.", b(file));
        }
    }

    fn import_marks(&self, input_file: &[u8], check_exists: bool) {
        if check_exists && stat(input_file).is_none() {
            return;
        }
        let r = self.repo;
        let mut f = xfopen_read(input_file);
        while let Some(line) = MarkLine::read(&mut f) {
            let mark = line.mark as u32;
            let oid = get_oid_hex(line.hex(), r.hash_algo());
            let Some(oid) = oid.filter(|_| mark != 0) else { line.corrupt() };

            self.last_idnum.set(self.last_idnum.get().max(mark));

            let Some(ty) = r.objects().object_type(&oid) else { die!("object not found: {}", oid) };
            if ty != ObjectType::Commit {
                // only commits
                continue;
            }
            let Some(commit) = lookup_commit(r, &oid) else { die!("not a commit? can't happen: {}", oid) };
            let object = commit.obj();
            if object.has(SHOWN) {
                error!("object {} already has a mark", oid);
            }
            self.mark_object(object, mark);
            object.set_flags(SHOWN);
        }
    }

    fn handle_deletes(&self, refspecs: &Refspec) {
        for refspec in &refspecs.items {
            if refspec.src.as_ref().is_some_and(|src| !src.is_empty()) {
                continue;
            }
            printf!(
                "reset {}\nfrom {}\n\n",
                b(refspec.dst.as_deref().unwrap_or(b"(null)")),
                self.repo.hash_algo().null_oid()
            );
        }
    }
}

pub fn cmd_fast_export(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let r = the_repository();
    let state = Rc::new(FastExport {
        repo: r,
        progress: Cell::new(0),
        signed_tag_mode: Cell::new(SignMode::Abort),
        signed_commit_mode: Cell::new(SignMode::Strip),
        tag_of_filtered_mode: Cell::new(TagOfFilteredMode::Abort),
        reencode_mode: Cell::new(ReencodeMode::Abort),
        fake_missing_tagger: Cell::default(),
        use_done_feature: Cell::default(),
        no_data: Cell::default(),
        full_tree: Cell::default(),
        reference_excluded_commits: Cell::default(),
        show_original_ids: Cell::default(),
        mark_tags: Cell::default(),
        anonymize: Cell::default(),
        extra_refs: RefCell::default(),
        tag_refs: RefCell::default(),
        idnums: RefCell::default(),
        last_idnum: Cell::default(),
        shown_objects: Cell::default(),
        paths_of_changed_objects: RefCell::default(),
        anonymized_seeds: RefCell::default(),
        anon_paths: AnonymizedMap::default(),
        anon_oids: AnonymizedMap::default(),
        anon_refs: AnonymizedMap::default(),
        anon_idents: AnonymizedMap::default(),
        anon_tags: AnonymizedMap::default(),
        anon_blobs: Cell::default(),
        anon_messages: Cell::default(),
    });
    let s = &*state;
    let (export_filename, import_filename, import_filename_if_exists) =
        (RefCell::new(None), RefCell::new(None), RefCell::new(None));
    let refspecs_list = RefCell::new(Vec::new());
    let options = [
        opt_integer(0, "progress", &s.progress, "show progress after <n> objects"),
        opt_callback(0, "signed-tags", "mode", "select handling of signed tags", |opt, arg, unset| {
            parse_opt_sign_mode(&s.signed_tag_mode, opt, arg, unset)
        }),
        opt_callback(0, "signed-commits", "mode", "select handling of signed commits", |opt, arg, unset| {
            parse_opt_sign_mode(&s.signed_commit_mode, opt, arg, unset)
        }),
        opt_callback(
            0,
            "tag-of-filtered-object",
            "mode",
            "select handling of tags that tag filtered objects",
            |_, arg, unset| parse_opt_tag_of_filtered_mode(&s.tag_of_filtered_mode, arg, unset),
        ),
        opt_callback(
            0,
            "reencode",
            "mode",
            "select handling of commit messages in an alternate encoding",
            |_, arg, unset| parse_opt_reencode_mode(&s.reencode_mode, arg, unset),
        ),
        opt_string(0, "export-marks", &export_filename, "file", "dump marks to this file"),
        opt_string(0, "import-marks", &import_filename, "file", "import marks from this file"),
        opt_string(
            0,
            "import-marks-if-exists",
            &import_filename_if_exists,
            "file",
            "import marks from this file if it exists",
        ),
        opt_bool(0, "fake-missing-tagger", &s.fake_missing_tagger, "fake a tagger when tags lack one"),
        opt_bool(0, "full-tree", &s.full_tree, "output full tree for each commit"),
        opt_bool(0, "use-done-feature", &s.use_done_feature, "use the done feature to terminate the stream"),
        opt_bool(0, "no-data", &s.no_data, "skip output of blob data"),
        opt_strvec(0, "refspec", &refspecs_list, "refspec", "apply refspec to exported refs"),
        opt_bool(0, "anonymize", &s.anonymize, "anonymize output"),
        opt_callback(0, "anonymize-map", "from:to", "convert <from> to <to> in anonymized output", |_, arg, unset| {
            parse_opt_anonymize_map(&s.anonymized_seeds, arg, unset)
        })
        .flags(PARSE_OPT_NONEG),
        opt_bool(
            0,
            "reference-excluded-parents",
            &s.reference_excluded_commits,
            "reference parents which are not in fast-export stream by object id",
        ),
        opt_bool(0, "show-original-ids", &s.show_original_ids, "show original object ids of blobs/commits"),
        opt_bool(0, "mark-tags", &s.mark_tags, "label tags with mark ids"),
    ];

    if args.len() == 1 {
        usage_with_options(FAST_EXPORT_USAGE, &options);
    }

    // we handle encodings
    repo_config(Some(r), &mut git_default_config);

    let mut revs = RevInfo::new(r, prefix);
    revs.topo_order = true;
    revs.sources = Some(CommitSlab::new());
    revs.rewrite_parents = true;
    parse_options(&mut args, prefix, &options, FAST_EXPORT_USAGE, PARSE_OPT_KEEP_ARGV0 | PARSE_OPT_KEEP_UNKNOWN_OPT);
    if setup_revisions(args, &mut revs, None).len() > 1 {
        usage_with_options(FAST_EXPORT_USAGE, &options);
    }

    if !s.anonymized_seeds.borrow().is_empty() && !s.anonymize.get() {
        die!("the option '{}' requires '{}'", "--anonymize-map", "--anonymize");
    }

    let mut refspecs = Refspec::new_fetch(r.hash_algo());
    refspecs.append_all(refspecs_list.take());

    if s.use_done_feature.get() {
        printf!("feature done\n");
    }

    let (import_filename, import_filename_if_exists) = (import_filename.take(), import_filename_if_exists.take());
    if import_filename.is_some() && import_filename_if_exists.is_some() {
        die!("options '{}' and '{}' cannot be used together", "--import-marks", "--import-marks-if-exists");
    }
    if let Some(file) = &import_filename {
        s.import_marks(file, false);
    } else if let Some(file) = &import_filename_if_exists {
        s.import_marks(file, true);
    }
    let lastimportid = s.last_idnum.get();

    if import_filename.is_some() && !revs.prune_data.items.is_empty() {
        s.full_tree.set(true);
    }

    s.get_tags_and_duplicates(&refspecs, &mut revs);

    if !revs.prepare_walk() {
        die!("revision walk setup failed");
    }

    revs.reverse = true;
    let exporter = state.clone();
    revs.diffopt.format_callback = Some(Rc::new(move |queue, _| exporter.show_filemodify(queue)));
    revs.diffopt.flags.recursive = true;

    revs.diffopt.no_free = true;
    while let Some(commit) = revs.get_revision() {
        s.handle_commit(commit, &mut revs);
    }
    revs.diffopt.no_free = false;

    s.handle_tags_and_duplicates(&s.extra_refs.borrow());
    s.handle_tags_and_duplicates(&s.tag_refs.borrow());
    s.handle_deletes(&refspecs);

    if let Some(file) = export_filename.take()
        && lastimportid != s.last_idnum.get()
    {
        s.export_marks(&file);
    }

    if s.use_done_feature.get() {
        printf!("done\n");
    }
    0
}
