//! Canonical names and email addresses of people. Ported from mailmap.c.

use crate::ctype::isspace;
use crate::object::ObjectType;
use crate::object_name::repo_get_oid;
use crate::repository::Repository;
use crate::setup::have_repository;
use crate::stdio::Stream;
use crate::strbuf;
use crate::string_list::StringList;
use crate::usage::{b, errno};
use crate::wrapper::{open, open_nofollow};
use std::cmp::Ordering;

/// `struct mailmap_info`: what replaces a name and an email address.
#[derive(Clone, Debug, Default)]
struct MailmapInfo {
    name: Option<Vec<u8>>,
    email: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
struct MailmapEntry {
    /// name and email for the simple mail-only case
    simple: MailmapInfo,
    /// name and email for the complex mail and name matching case
    namemap: StringList<MailmapInfo>,
}

/// Refuse to follow a symbolic link.
pub const MAILMAP_NOFOLLOW: u32 = 1 << 0;

/// The contents of mailmap files, by email address.
#[derive(Clone, Debug)]
pub struct Mailmap {
    map: StringList<MailmapEntry>,
}

/// `strcasecmp()`
fn namemap_cmp(a: &[u8], b: &[u8]) -> Ordering {
    let lower = |s: &[u8]| s.iter().map(u8::to_ascii_lowercase).collect::<Vec<_>>();
    lower(a).cmp(&lower(b))
}

/// Splits a line into the name, the email address and the rest.
#[allow(clippy::type_complexity)]
fn parse_name_and_email(buffer: &[u8], allow_empty_email: bool) -> Option<(Option<&[u8]>, &[u8], &[u8])> {
    let left = buffer.iter().position(|&c| c == b'<')?;
    let right = left + 1 + buffer[left + 1..].iter().position(|&c| c == b'>')?;
    if !allow_empty_email && left + 1 == right {
        return None;
    }
    // remove whitespace from beginning and end of name
    let name = &buffer[..left];
    let start = name.iter().position(|&c| !isspace(c)).unwrap_or(left);
    let end = name.iter().rposition(|&c| !isspace(c)).map_or(start, |end| end + 1);
    Some((Some(&name[start..end]).filter(|n| !n.is_empty()), &buffer[left + 1..right], &buffer[right + 1..]))
}

impl Default for Mailmap {
    fn default() -> Self {
        Mailmap { map: StringList::with_cmp(namemap_cmp) }
    }
}

impl Mailmap {
    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn add_mapping(&mut self, new: MailmapInfo, old_name: Option<&[u8]>, old_email: &[u8]) {
        let item = self.map.insert(old_email);
        let me = item.util.get_or_insert_with(|| MailmapEntry {
            simple: MailmapInfo::default(),
            namemap: StringList::with_cmp(namemap_cmp),
        });
        match old_name {
            None => {
                // Replace current name and new email for simple entry
                me.simple.name = new.name.or(me.simple.name.take());
                me.simple.email = new.email.or(me.simple.email.take());
            }
            Some(old_name) => me.namemap.insert(old_name).util = Some(new),
        }
    }

    fn read_line(&mut self, line: &[u8]) {
        if line.starts_with(b"#") {
            return;
        }
        let Some((name1, email1, rest)) = parse_name_and_email(line, false) else { return };
        let name = name1.map(<[u8]>::to_vec);
        match parse_name_and_email(rest, true) {
            Some((name2, email2, _)) => {
                self.add_mapping(MailmapInfo { name, email: Some(email1.to_vec()) }, name2, email2);
            }
            None => self.add_mapping(MailmapInfo { name, email: None }, None, email1),
        }
    }

    /// `read_mailmap_file()`: returns 0, also if there is no such file.
    pub fn read_file(&mut self, filename: &[u8], flags: u32) -> i32 {
        let fd = if flags & MAILMAP_NOFOLLOW != 0 {
            open_nofollow(filename, libc::O_RDONLY)
        } else {
            open(filename, libc::O_RDONLY, 0)
        };
        if fd < 0 {
            if errno() == libc::ENOENT {
                return 0;
            }
            return error_errno!("unable to open mailmap at {}", b(filename));
        }
        let mut fp = Stream::from_fd(fd);
        let mut line = Vec::new();
        while strbuf::getwholeline(&mut line, &mut fp, b'\n') {
            // Upstream reads up to 1023 bytes at a time.
            for part in line.chunks(1023) {
                self.read_line(part.split(|&c| c == 0).next().unwrap_or_default());
            }
        }
        fp.close();
        0
    }

    /// `read_mailmap_blob()`: returns 0, also if there is no such object.
    pub fn read_blob(&mut self, repo: &'static Repository, name: &[u8]) -> i32 {
        let Some(oid) = repo_get_oid(repo, name) else { return 0 };
        let Some((ty, buf)) = repo.objects().read_object(&oid) else {
            return error!("unable to read mailmap object at {}", b(name));
        };
        if ty != ObjectType::Blob {
            return error!("mailmap is not a blob: {}", b(name));
        }
        let text = buf.split(|&c| c == 0).next().unwrap_or_default();
        text.split(|&c| c == b'\n').for_each(|line| self.read_line(line));
        0
    }

    /// `read_mailmap()`: reads the files and the object that the configuration
    /// tells. Returns 0 if there was no error.
    pub fn read(&mut self, repo: &'static Repository) -> i32 {
        let mailmap_file = repo.config_get_pathname("mailmap.file");
        let mut mailmap_blob = repo.config_get_string("mailmap.blob");
        if mailmap_blob.is_none() && repo.is_bare() {
            mailmap_blob = Some(b"HEAD:.mailmap".to_vec());
        }
        let mut err = 0;
        if !have_repository() || !repo.is_bare() {
            err |= self.read_file(b".mailmap", if have_repository() { MAILMAP_NOFOLLOW } else { 0 });
        }
        if let Some(name) = mailmap_blob.filter(|_| have_repository()) {
            err |= self.read_blob(repo, &name);
        }
        if let Some(file) = mailmap_file {
            err |= self.read_file(&file, 0);
        }
        err
    }

    /// `map_user()`: replaces the email address and the name by the canonical
    /// ones. Returns whether there was an entry.
    pub fn map_user<'a>(&'a self, email: &mut &'a [u8], name: &mut &'a [u8]) -> bool {
        let Some(me) = self.map.lookup(email).and_then(|item| item.util.as_ref()) else { return false };
        // The item may have multiple items, so we'll look up on
        // name too. If the name is not found, we choose the
        // simple entry.
        let mi = me.namemap.lookup(name).and_then(|item| item.util.as_ref()).unwrap_or(&me.simple);
        if let Some(new) = &mi.email {
            *email = new;
        }
        if let Some(new) = &mi.name {
            *name = new;
        }
        mi.name.is_some() || mi.email.is_some()
    }
}
