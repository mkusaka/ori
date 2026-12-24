//! Commits grouped by author. Ported from the parts of builtin/shortlog.c that
//! shortlog.h declares.

use crate::alloc::CommitRef;
use crate::cstdlib::StrCase;
use crate::ctype::isspace;
use crate::date::DateMode;
use crate::diff::DiffOptions;
use crate::environment::get_log_output_encoding;
use crate::ident::split_ident_line;
use crate::mailmap::Mailmap;
use crate::pretty::{
    CmitFmt, PrettyPrintContext, format_subject, pretty_print_commit, repo_format_commit_message, repo_logmsg_reencode,
};
use crate::repository::the_repository;
use crate::string_list::StringList;
use crate::trailer::TrailerIterator;
use crate::utf8::add_wrapped_text;
use std::collections::HashSet;

pub const DEFAULT_WRAPLEN: i32 = 76;
pub const DEFAULT_INDENT1: i32 = 6;
pub const DEFAULT_INDENT2: i32 = 9;

pub const SHORTLOG_GROUP_AUTHOR: u32 = 1 << 0;
pub const SHORTLOG_GROUP_COMMITTER: u32 = 1 << 1;
pub const SHORTLOG_GROUP_TRAILER: u32 = 1 << 2;
pub const SHORTLOG_GROUP_FORMAT: u32 = 1 << 3;

/// What is known about one group: the number of commits, and unless `--summary`
/// is in use their subjects
#[derive(Default)]
struct Records {
    count: usize,
    onelines: Vec<Vec<u8>>,
}

/// `struct shortlog`
pub struct Shortlog {
    list: StringList<Records>,
    pub summary: bool,
    pub wrap_lines: bool,
    pub sort_by_number: bool,
    pub wrap: i32,
    pub in1: i32,
    pub in2: i32,
    pub user_format: bool,
    pub abbrev: i32,
    pub date_mode: DateMode,
    /// `SHORTLOG_GROUP_*`
    pub groups: u32,
    pub trailers: Vec<Vec<u8>>,
    pub format: Vec<Vec<u8>>,
    pub email: bool,
    mailmap: Mailmap,
}

impl Shortlog {
    /// `shortlog_init()`
    pub fn new() -> Shortlog {
        let mut mailmap = Mailmap::default();
        mailmap.read(the_repository());
        Shortlog {
            list: StringList::new(),
            summary: false,
            wrap_lines: false,
            sort_by_number: false,
            wrap: DEFAULT_WRAPLEN,
            in1: DEFAULT_INDENT1,
            in2: DEFAULT_INDENT2,
            user_format: false,
            abbrev: 0,
            date_mode: DateMode::default(),
            groups: 0,
            trailers: Vec::new(),
            format: Vec::new(),
            email: false,
            mailmap,
        }
    }

    /// `shortlog_finish_setup()`
    pub fn finish_setup(&mut self) {
        let formats: [(u32, &[u8], &[u8]); 2] =
            [(SHORTLOG_GROUP_AUTHOR, b"%aN <%aE>", b"%aN"), (SHORTLOG_GROUP_COMMITTER, b"%cN <%cE>", b"%cN")];
        for (group, with_email, name) in formats {
            if self.groups & group != 0 {
                self.format.push(if self.email { with_email } else { name }.to_vec());
            }
        }
    }

    pub(crate) fn insert_one_record(&mut self, ident: &[u8], mut oneline: &[u8]) {
        let records = self.list.insert(ident).util.get_or_insert_default();
        records.count += 1;
        if self.summary {
            return;
        }

        // Skip any leading whitespace, including any blank lines.
        oneline = &oneline[oneline.iter().take_while(|&&c| isspace(c)).count()..];
        let eol = oneline.iter().position(|&c| c == b'\n').unwrap_or(oneline.len());
        if oneline.starts_with(b"[PATCH")
            && let Some(eob) = oneline[..eol].iter().position(|&c| c == b']')
        {
            oneline = &oneline[eob + 1..];
        }
        oneline = &oneline[oneline.iter().take_while(|&&c| isspace(c) && c != b'\n').count()..];
        let mut subject = Vec::new();
        format_subject(Some(&mut subject), oneline, b" ");
        records.onelines.push(subject);
    }

    /// Returns the identity as it is shown, unless `line` has none.
    pub(crate) fn parse_ident(&self, line: &[u8]) -> Option<Vec<u8>> {
        let ident = split_ident_line(line)?;
        let (mut mail, mut name) = (ident.mail, ident.name);
        self.mailmap.map_user(&mut mail, &mut name);
        Some(if self.email { [name, b" <", mail, b">"].concat() } else { name.to_vec() })
    }

    fn insert_records_from_trailers(
        &mut self,
        dups: &mut HashSet<Vec<u8>>,
        commit: CommitRef,
        ctx: &PrettyPrintContext<'_>,
        oneline: &[u8],
    ) {
        if self.trailers.is_empty() {
            return;
        }

        // Using repo_format_commit_message("%B") would be simpler here, but
        // this saves us copying the message.
        let (commit_buffer, _) = repo_logmsg_reencode(the_repository(), commit, ctx.output_encoding.as_deref());
        let Some(body) = commit_buffer.windows(2).position(|w| w == b"\n\n") else { return };

        let mut iter = TrailerIterator::new(&commit_buffer[body..]);
        while iter.advance() {
            if !self.trailers.iter().any(|t| t.strcaseeq(&iter.key)) {
                continue;
            }
            let value = self.parse_ident(&iter.val).unwrap_or_else(|| iter.val.clone());
            if dups.insert(value.clone()) {
                self.insert_one_record(&value, oneline);
            }
        }
    }

    fn needs_dedup(&self) -> bool {
        self.groups.count_ones() > 1 || self.format.len() > 1 || !self.trailers.is_empty()
    }

    fn insert_records_from_format(
        &mut self,
        dups: &mut HashSet<Vec<u8>>,
        commit: CommitRef,
        ctx: &PrettyPrintContext<'_>,
        oneline: &[u8],
    ) {
        for i in 0..self.format.len() {
            let mut buf = Vec::new();
            repo_format_commit_message(the_repository(), commit, &self.format[i], &mut buf, ctx);
            if !self.needs_dedup() || dups.insert(buf.clone()) {
                self.insert_one_record(&buf, oneline);
            }
        }
    }

    /// `shortlog_add_commit()`
    pub fn add_commit(&mut self, commit: CommitRef) {
        let mut ctx = PrettyPrintContext {
            fmt: CmitFmt::Userformat,
            abbrev: self.abbrev,
            date_mode: self.date_mode.clone(),
            output_encoding: Some(get_log_output_encoding()),
            ..Default::default()
        };

        let mut oneline = Vec::new();
        if !self.summary {
            if self.user_format {
                pretty_print_commit(&mut ctx, commit, &mut oneline);
            } else {
                repo_format_commit_message(the_repository(), commit, b"%s", &mut oneline, &ctx);
            }
        }
        if oneline.is_empty() {
            oneline = b"<none>".to_vec();
        }

        let mut dups = HashSet::new();
        self.insert_records_from_trailers(&mut dups, commit, &ctx, &oneline);
        self.insert_records_from_format(&mut dups, commit, &ctx, &oneline);
    }

    /// `shortlog_output()`: writes to the file of `opt`.
    pub fn output(self, opt: &DiffOptions) {
        let mut groups: Vec<(Vec<u8>, Records)> =
            self.list.items.into_iter().map(|item| (item.string, item.util.unwrap_or_default())).collect();
        if self.sort_by_number {
            groups.sort_by_key(|(_, records)| std::cmp::Reverse(records.count));
        }
        for (ident, records) in groups {
            let mut sb = Vec::new();
            if self.summary {
                addf!(sb, "{:6}\t", records.count);
                sb.extend_from_slice(&ident);
                sb.push(b'\n');
            } else {
                sb.extend_from_slice(&ident);
                addf!(sb, " ({}):\n", records.count);
                for msg in records.onelines.iter().rev() {
                    if self.wrap_lines {
                        add_wrapped_text(&mut sb, msg, self.in1, self.in2, self.wrap);
                    } else {
                        sb.extend_from_slice(b"      ");
                        sb.extend_from_slice(msg);
                    }
                    sb.push(b'\n');
                }
                sb.push(b'\n');
            }
            opt.out().write(&sb);
        }
    }
}

impl Default for Shortlog {
    fn default() -> Self {
        Self::new()
    }
}
