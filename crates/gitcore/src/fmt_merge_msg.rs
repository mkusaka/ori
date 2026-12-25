//! The messages of merge commits. Ported from fmt-merge-msg.c.

use crate::alloc::CommitRef;
use crate::branch::read_branch_desc;
use crate::commit::{clear_commit_marks, list_iter, lookup_commit, lookup_commit_or_die};
use crate::commit_reach::reduce_heads;
use crate::config::{BoolOrInt, KeyValueInfo, config_error_nonbool, git_config_bool, git_config_bool_or_int};
use crate::cstdlib::c_str;
use crate::ctype::isspace;
use crate::diff_merges::diff_merges_suppress;
use crate::environment::comment_line_str;
use crate::environment::git_default_config;
use crate::gpg_interface::{PayloadType, SignatureCheck, parse_signature};
use crate::hash::ObjectId;
use crate::hex::{get_oid_hex, parse_oid_hex};
use crate::ident::{IDENT_NO_DATE, git_author_info, git_committer_info};
use crate::object::ObjectType;
use crate::object_name::repo_peel_to_type;
use crate::pretty::{CmitFmt, PrettyPrintContext, repo_format_commit_message};
use crate::qsort::qsort_by_key;
use crate::refs::{RESOLVE_REF_READING, get_main_ref_store};
use crate::repository::{Repository, the_repository};
use crate::revision::{ADDED, RevInfo, SEEN, SHOWN, TREESAME, UNINTERESTING, setup_revisions};
use crate::strbuf::{add_commented_lines, complete_line, ltrim};
use crate::string_list::{StringList, StringListItem};
use crate::tag::deref_tag;
use crate::usage::b;
use crate::wildmatch::{WM_PATHNAME, wildmatch};

pub const DEFAULT_MERGE_LOG_LEN: i32 = 20;

/// `struct fmt_merge_msg_opts`
#[derive(Default)]
pub struct FmtMergeMsgOpts {
    pub add_title: bool,
    pub credit_people: bool,
    pub shortlog_len: i32,
    pub into_name: Option<Vec<u8>>,
}

/// What `fmt_merge_msg_config()` stores, partly in global variables.
#[derive(Default)]
pub struct FmtMergeMsgConfig {
    /// `merge.log`, if configured
    pub merge_log: Option<i32>,
    use_branch_desc: bool,
    /// `merge.suppressDest`, if configured
    suppress_dest_patterns: Option<Vec<Vec<u8>>>,
}

impl FmtMergeMsgConfig {
    /// `fmt_merge_msg_config()`, including the default configuration.
    pub fn config(&mut self, key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
        match key {
            b"merge.log" | b"merge.summary" => {
                self.merge_log = Some(match git_config_bool_or_int(key, value, kvi) {
                    BoolOrInt::Int(len) if len < 0 => {
                        return error!("{}: negative length {}", b(key), b(value.unwrap_or_default()));
                    }
                    BoolOrInt::Bool(true) => DEFAULT_MERGE_LOG_LEN,
                    len => len.as_int(),
                });
            }
            b"merge.branchdesc" => self.use_branch_desc = git_config_bool(key, value),
            b"merge.suppressdest" => {
                let Some(value) = value else { return config_error_nonbool(key) };
                let patterns = self.suppress_dest_patterns.get_or_insert_default();
                if value.is_empty() {
                    patterns.clear();
                } else {
                    patterns.push(value.to_vec());
                }
            }
            _ => return git_default_config(key, value, kvi),
        }
        0
    }

    /// See if dest_branch matches with any glob pattern on the
    /// suppress_dest_patterns list.
    ///
    /// We may want to also allow negative matches e.g. ":!glob" like we do
    /// for pathspec, but for now, let's keep it simple and stupid.
    fn dest_suppressed(&self, dest_branch: &[u8]) -> bool {
        match &self.suppress_dest_patterns {
            Some(patterns) => patterns.iter().any(|pattern| wildmatch(pattern, dest_branch, WM_PATHNAME)),
            None => matches!(dest_branch, b"main" | b"master"),
        }
    }
}

/// merge data per repository where the merged tips came from
#[derive(Default)]
struct SrcData {
    name: Vec<u8>,
    branch: Vec<Vec<u8>>,
    tag: Vec<Vec<u8>>,
    r_branch: Vec<Vec<u8>>,
    generic: Vec<Vec<u8>>,
    /// 1: HEAD, 2: others
    head_status: u32,
}

struct Origin {
    name: Vec<u8>,
    oid: ObjectId,
    is_local_branch: bool,
}

struct MergeParent {
    given: ObjectId,
    commit: ObjectId,
}

struct Message<'a> {
    r: &'static Repository,
    config: &'a FmtMergeMsgConfig,
    opts: &'a FmtMergeMsgOpts,
    srcs: Vec<SrcData>,
    origins: Vec<Origin>,
}

/// `strstr()`
fn find(text: &[u8], needle: &[u8]) -> Option<usize> {
    text.windows(needle.len()).position(|w| w == needle)
}

impl Message<'_> {
    /// Returns false for a line that cannot be parsed.
    fn handle_line(&mut self, line: &[u8], merge_parents: &[MergeParent]) -> bool {
        let hexsz = self.r.hash_algo().hexsz();
        if line.len() < hexsz + 3 || line[hexsz] != b'\t' {
            return false;
        }
        if line[hexsz + 1..].starts_with(b"not-for-merge") {
            return true;
        }
        if line[hexsz + 1] != b'\t' {
            return false;
        }
        let Some(oid) = get_oid_hex(line, self.r.hash_algo()) else { return false };

        if !merge_parents.iter().any(|parent| parent.given == oid) {
            return true; // subsumed by other parents
        }

        // At this point, line points at the beginning of comment e.g.
        // "branch 'frotz' of git://that/repository.git".
        // Find the repository name and point it with src.
        let line = &line[hexsz + 2..];
        let (line, src, pulling_head) = match find(line, b" of ") {
            Some(i) => (&line[..i], &line[i + 4..], false),
            None => (line, line, true),
        };

        let i = self.srcs.iter().position(|data| data.name == src).unwrap_or_else(|| {
            self.srcs.push(SrcData { name: src.to_vec(), ..Default::default() });
            self.srcs.len() - 1
        });
        let src_data = &mut self.srcs[i];

        let mut is_local_branch = false;
        let origin = if pulling_head {
            src
        } else if let Some(origin) = line.strip_prefix(b"branch ") {
            is_local_branch = true;
            src_data.branch.push(origin.to_vec());
            origin
        } else if let Some(tag_name) = line.strip_prefix(b"tag ") {
            src_data.tag.push(tag_name.to_vec());
            line
        } else if let Some(origin) = line.strip_prefix(b"remote-tracking branch ") {
            src_data.r_branch.push(origin.to_vec());
            origin
        } else {
            src_data.generic.push(line.to_vec());
            src
        };
        src_data.head_status |= if pulling_head { 1 } else { 2 };

        let name = if src == b"." || src == origin {
            origin.strip_prefix(b"'").and_then(|name| name.strip_suffix(b"'")).unwrap_or(origin).to_vec()
        } else {
            xstrfmt!("{} of {}", b(origin), b(src))
        };
        self.origins.push(Origin { name, oid, is_local_branch: is_local_branch && src == b"." });
        true
    }

    fn add_title(&self, out: &mut Vec<u8>, current_branch: &[u8]) {
        out.extend_from_slice(b"Merge ");
        for (i, src_data) in self.srcs.iter().enumerate() {
            if i > 0 {
                out.extend_from_slice(b"; ");
            }

            if src_data.head_status == 1 {
                out.extend_from_slice(&src_data.name);
                continue;
            }
            let mut subsep: &[u8] = b"";
            if src_data.head_status == 3 {
                subsep = b", ";
                out.extend_from_slice(b"HEAD");
            }
            for (singular, plural, list) in [
                ("branch ", "branches ", &src_data.branch),
                ("remote-tracking branch ", "remote-tracking branches ", &src_data.r_branch),
                ("tag ", "tags ", &src_data.tag),
                ("commit ", "commits ", &src_data.generic),
            ] {
                if !list.is_empty() {
                    out.extend_from_slice(subsep);
                    subsep = b", ";
                    print_joined(singular, plural, list, out);
                }
            }
            if src_data.name != b"." {
                addf!(*out, " of {}", b(&src_data.name));
            }
        }

        if !self.config.dest_suppressed(current_branch) {
            addf!(*out, " into {}", b(current_branch));
        }
        out.push(b'\n');
    }

    fn add_sigs(&self, out: &mut Vec<u8>) {
        let comment = comment_line_str();
        let (mut tag_number, mut first_tag) = (0, &[][..]);
        let mut tagbuf = Vec::new();

        for origin in &self.origins {
            let Some((ObjectType::Tag, mut buf)) = self.r.objects().read_object(&origin.oid) else { continue };

            let mut sig = Vec::new();
            // Otherwise it is merely annotated.
            if let Some((payload, signature)) = parse_signature(&buf) {
                sig = signature.to_vec();
                buf = payload;
                let mut sigc =
                    SignatureCheck { payload: buf.clone(), payload_type: PayloadType::Tag, ..Default::default() };
                let good = sigc.check(&sig);
                match &sigc.output {
                    None if !good => sig.extend_from_slice(b"gpg verification failed.\n"),
                    output => sig.extend_from_slice(c_str(output.as_deref().unwrap_or_default())),
                }
            }

            tag_number += 1;
            if tag_number == 1 {
                first_tag = &origin.name;
            } else {
                if tag_number == 2 {
                    let mut tagline = b"\n".to_vec();
                    add_commented_lines(&mut tagline, first_tag, &comment);
                    tagbuf.splice(0..0, tagline);
                }
                tagbuf.push(b'\n');
                add_commented_lines(&mut tagbuf, &origin.name, &comment);
            }
            fmt_tag_signature(&mut tagbuf, &sig, &buf, &comment);
        }
        if !tagbuf.is_empty() {
            out.push(b'\n');
            out.extend_from_slice(&tagbuf);
        }
    }

    fn shortlog(&self, origin: &Origin, head: CommitRef, rev: &mut RevInfo, out: &mut Vec<u8>) {
        const FLAGS: u32 = UNINTERESTING | TREESAME | SEEN | SHOWN | ADDED;
        let r = self.r;
        let (credit, limit) = (self.opts.credit_people, self.opts.shortlog_len);
        let (mut subjects, mut count) = (Vec::new(), 0);
        let (mut authors, mut committers) = (StringList::new(), StringList::new());

        let hex = origin.oid.to_string();
        let Some(branch) = deref_tag(r, r.parse_object(&origin.oid), Some(hex.as_bytes())) else { return };
        let Some(branch_commit) = branch.as_commit() else { return };

        setup_revisions(Vec::new(), rev, None);
        rev.add_pending_object(Some(branch), &origin.name);
        rev.add_pending_object(Some(head.obj()), b"^HEAD");
        head.object.set_flags(UNINTERESTING);
        if !rev.prepare_walk() {
            die!(raw "revision walk setup failed");
        }
        while let Some(commit) = rev.get_revision() {
            if list_iter(commit.parents()).nth(1).is_some() {
                // do not list a merge but count committer
                if credit {
                    record_person(r, "\ncommitter ", &mut committers, commit);
                }
                continue;
            }
            if count == 0 && credit {
                // the 'tip' committer
                record_person(r, "\ncommitter ", &mut committers, commit);
            }
            if credit {
                record_person(r, "\nauthor ", &mut authors, commit);
            }
            count += 1;
            if subjects.len() as i32 > limit {
                continue;
            }

            let mut sb = Vec::new();
            repo_format_commit_message(r, commit, b"%s", &mut sb, &PrettyPrintContext::default());
            ltrim(&mut sb);
            subjects.push(if sb.is_empty() { commit.object.oid.to_string().into_bytes() } else { sb });
        }

        if credit {
            credit_people(out, &mut authors, "By", &git_author_info(IDENT_NO_DATE));
            credit_people(out, &mut committers, "Via", &git_committer_info(IDENT_NO_DATE));
        }
        if count > limit {
            addf!(*out, "\n* {}: ({} commits)\n", b(&origin.name), count);
        } else {
            addf!(*out, "\n* {}:\n", b(&origin.name));
        }

        if origin.is_local_branch && self.config.use_branch_desc {
            add_branch_desc(out, &origin.name);
        }

        for (i, subject) in subjects.iter().enumerate() {
            if i as i32 >= limit {
                out.extend_from_slice(b"  ...\n");
            } else {
                addf!(*out, "  {}\n", b(subject));
            }
        }

        clear_commit_marks(branch_commit, FLAGS);
        clear_commit_marks(head, FLAGS);
        rev.commits.set(None);
        rev.pending.clear();
    }
}

fn print_joined(singular: &str, plural: &str, list: &[Vec<u8>], out: &mut Vec<u8>) {
    match list {
        [] => (),
        [item] => addf!(*out, "{}{}", singular, b(item)),
        [items @ .., last] => {
            out.extend_from_slice(plural.as_bytes());
            out.extend_from_slice(&items.join(&b", "[..]));
            addf!(*out, " and {}", b(last));
        }
    }
}

fn add_branch_desc(out: &mut Vec<u8>, name: &[u8]) {
    let Some(desc) = read_branch_desc(name) else { return };
    for line in c_str(&desc).split_inclusive(|&c| c == b'\n') {
        addf!(*out, "  : {}", b(line));
    }
    complete_line(out);
}

/// Counts the name in the header `field`.
fn record_person(r: &'static Repository, field: &str, people: &mut StringList<i32>, commit: CommitRef) {
    let buffer = commit.buffer(r);
    let buffer = c_str(&buffer);
    let Some(start) = find(buffer, field.as_bytes()) else { return };
    let name = &buffer[start + field.len()..];
    // Without an address, white space at the end counts.
    let name = match name.iter().position(|&c| c == b'<') {
        Some(end) => &name[..name[..end].iter().rposition(|&c| !isspace(c)).map_or(0, |i| i + 1)],
        None => name,
    };
    if name.is_empty() {
        return;
    }
    *people.insert(name).util.get_or_insert(0) += 1;
}

fn add_people_count(out: &mut Vec<u8>, people: &StringList<i32>) {
    let count = |person: &StringListItem<i32>| person.util.unwrap_or(0);
    match &people.items[..] {
        [] => (),
        [one] => out.extend_from_slice(&one.string),
        [one, two] => {
            addf!(*out, "{} ({}) and {} ({})", b(&one.string), count(one), b(&two.string), count(two));
        }
        [one, ..] => addf!(*out, "{} ({}) and others", b(&one.string), count(one)),
    }
}

fn credit_people(out: &mut Vec<u8>, them: &mut StringList<i32>, label: &str, me: &[u8]) {
    qsort_by_key(&mut them.items, |person| std::cmp::Reverse(person.util));
    match &them.items[..] {
        [] => return,
        [one] if me.strip_prefix(&one.string[..]).is_some_and(|rest| rest.starts_with(b" <")) => return,
        _ => (),
    }
    addf!(*out, "\n{} {} ", b(&comment_line_str()), label);
    add_people_count(out, them);
}

fn fmt_tag_signature(tagbuf: &mut Vec<u8>, sig: &[u8], buf: &[u8], comment: &[u8]) {
    if let Some(end) = find(c_str(buf), b"\n\n") {
        tagbuf.extend_from_slice(&buf[end + 2..]);
    }
    complete_line(tagbuf);
    if !sig.is_empty() {
        tagbuf.push(b'\n');
        add_commented_lines(tagbuf, sig, comment);
    }
}

fn find_merge_parents(r: &'static Repository, input: &[u8], head: &ObjectId) -> Vec<MergeParent> {
    let (mut parents, mut result) = (Vec::new(), Vec::<MergeParent>::new());
    for line in input.split(|&c| c == b'\n') {
        let Some((oid, rest)) = parse_oid_hex(line, r.hash_algo()) else { continue };
        if !rest.starts_with(b"\t\t") {
            continue; // skip not-for-merge
        }
        // Do not use get_merge_parent() here; we do not have
        // "name" here and we do not want to contaminate its
        // util field yet.
        let Some(obj) = r.parse_object(&oid) else { continue };
        let Some(parent) =
            repo_peel_to_type(r, None, Some(obj), ObjectType::Commit).and_then(|parent| parent.as_commit())
        else {
            continue;
        };
        parents.push(parent);
        let (given, commit) = (obj.oid, parent.object.oid);
        if !result.iter().any(|item| item.given == given && item.commit == commit) {
            result.push(MergeParent { given, commit });
        }
    }
    parents.extend(lookup_commit(r, head));
    // Each has been put in front of the others.
    parents.reverse();
    let used = reduce_heads(&parents);
    result.retain(|item| used.iter().any(|commit| commit.object.oid == item.commit));
    result
}

/// `fmt_merge_msg()`: adds the message for the lines of `input`, which are like
/// those of FETCH_HEAD.
pub fn fmt_merge_msg(input: &[u8], out: &mut Vec<u8>, opts: &FmtMergeMsgOpts, config: &FmtMergeMsgConfig) {
    let r = the_repository();
    // Upstream does not get past a NUL.
    let input = c_str(input);

    // learn the commit that we merge into and the current branch name
    let Ok(head) = get_main_ref_store(r).resolve_ref_unsafe(b"HEAD", RESOLVE_REF_READING) else {
        die!("No current branch");
    };
    let current_branch = match &opts.into_name {
        Some(name) => name,
        None => head.name.strip_prefix(b"refs/heads/").unwrap_or(&head.name),
    };

    let merge_parents = find_merge_parents(r, input, &head.oid);

    let mut message = Message { r, config, opts, srcs: Vec::new(), origins: Vec::new() };
    for (i, line) in input.split_inclusive(|&c| c == b'\n').enumerate() {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        if !message.handle_line(line, &merge_parents) {
            die!("error in line {}: {}", i + 1, b(line));
        }
    }

    if opts.add_title && !message.srcs.is_empty() {
        message.add_title(out, current_branch);
    }

    if !message.origins.is_empty() {
        message.add_sigs(out);
    }

    if opts.shortlog_len != 0 {
        let head = lookup_commit_or_die(&head.oid, b"HEAD");
        let mut rev = RevInfo::new(r, None);
        rev.commit_format = CmitFmt::Oneline;
        diff_merges_suppress(&mut rev);
        rev.limited = true;

        complete_line(out);

        for origin in &message.origins {
            message.shortlog(origin, head, &mut rev, out);
        }
    }

    complete_line(out);
}
