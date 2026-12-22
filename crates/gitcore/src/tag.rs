//! Annotated tags. Ported from tag.c.

use crate::alloc::{ObjectRef, TagRef};
use crate::blob::lookup_blob;
use crate::commit::lookup_commit;
use crate::gpg_interface::{GPG_VERIFY_OMIT_STATUS, GPG_VERIFY_VERBOSE, PayloadType, SignatureCheck, parse_signature};
use crate::hash::ObjectId;
use crate::hex::parse_oid_hex;
use crate::object::{Object, ObjectType};
use crate::parse::strtoumax;
use crate::repository::{Repository, leak};
use crate::tree::lookup_tree;
use crate::usage::b;
use crate::wrapper::write_in_full;
use std::cell::Cell;

#[repr(C)]
pub struct Tag {
    pub object: Object,
    pub(crate) body: TagBody,
}

#[derive(Default)]
pub struct TagBody {
    tagged: Cell<Option<ObjectRef>>,
    tag: Cell<Option<&'static [u8]>>,
    date: Cell<u64>,
}

impl Tag {
    pub fn tagged(&self) -> Option<ObjectRef> {
        self.body.tagged.get()
    }

    pub fn set_tagged(&self, obj: Option<ObjectRef>) {
        self.body.tagged.set(obj);
    }

    /// The name; `None` before parsing.
    pub fn tag(&self) -> Option<&'static [u8]> {
        self.body.tag.get()
    }

    pub fn set_tag(&self, name: Option<&[u8]>) {
        self.body.tag.set(name.map(|n| leak(n.to_vec())));
    }

    pub fn date(&self) -> u64 {
        self.body.date.get()
    }

    pub fn set_date(&self, date: u64) {
        self.body.date.set(date);
    }
}

pub fn lookup_tag(r: &'static Repository, oid: &ObjectId) -> Option<TagRef> {
    match r.lookup_object(oid) {
        None => Some(r.parsed_objects.create(|a| a.alloc_tag_node(oid).obj()).as_tag().expect("new tag")),
        Some(obj) => obj.as_type(ObjectType::Tag, false)?.as_tag(),
    }
}

fn parse_tag_date(buf: &[u8]) -> u64 {
    let after = |buf: &[u8], c| buf.iter().position(|&x| x == c).map(|i| i + 1).filter(|&i| i < buf.len());
    let Some(gt) = after(buf, b'>') else { return 0 };
    if after(&buf[gt..], b'\n').is_none() {
        return 0;
    }
    strtoumax(&buf[gt..], 10).0
}

impl TagRef {
    /// `parse_tag_buffer()`
    pub fn parse_buffer(self, r: &'static Repository, data: &[u8]) -> i32 {
        if self.object.parsed() {
            return 0;
        }
        // Presumably left over from a previous failed parse;
        // clear it out in preparation for re-parsing (we'll probably
        // hit the same error, which lets us tell our current caller
        // about the problem).
        self.set_tag(None);

        if data.len() < r.hash_algo().hexsz() + 24 {
            return -1;
        }
        let object = data.strip_prefix(b"object ").and_then(|hex| parse_oid_hex(hex, r.hash_algo()));
        let Some((oid, [b'\n', rest @ ..])) = object else { return -1 };
        let Some((ty, rest)) = rest.strip_prefix(b"type ").and_then(split_line).filter(|(ty, _)| ty.len() < 20) else {
            return -1;
        };
        let tagged = match ty {
            b"blob" => lookup_blob(r, &oid).map(|o| o.obj()),
            b"tree" => lookup_tree(r, &oid).map(|o| o.obj()),
            b"commit" => lookup_commit(r, &oid).map(|o| o.obj()),
            b"tag" => lookup_tag(r, &oid).map(|o| o.obj()),
            _ => return error!("unknown tag type '{}' in {}", b(ty), self.object.oid),
        };
        self.set_tagged(tagged);
        if tagged.is_none() {
            return error!("bad tag pointer to {} in {}", oid, self.object.oid);
        }
        let Some((name, rest)) = rest.strip_prefix(b"tag ").and_then(split_line) else { return -1 };
        self.set_tag(Some(name));
        self.set_date(if rest.len() > 7 && rest.starts_with(b"tagger ") { parse_tag_date(rest) } else { 0 });
        self.object.set_parsed(true);
        0
    }

    /// `parse_tag()`
    pub fn parse(self, r: &'static Repository) -> i32 {
        if self.object.parsed() {
            return 0;
        }
        match r.objects().read_object(&self.object.oid) {
            None => error!("Could not read {}", self.object.oid),
            Some((ObjectType::Tag, data)) => self.parse_buffer(r, &data),
            Some(_) => error!("Object {} not a tag", self.object.oid),
        }
    }

    /// `get_tagged_oid()`
    pub fn tagged_oid(self) -> ObjectId {
        self.tagged().unwrap_or_else(|| die!("bad tag")).oid
    }
}

fn split_line(s: &[u8]) -> Option<(&[u8], &[u8])> {
    s.iter().position(|&c| c == b'\n').map(|nl| (&s[..nl], &s[nl + 1..]))
}

/// `is_promisor_object()` belongs to packfile.c.
fn is_promisor_object(r: &'static Repository, oid: &ObjectId) -> bool {
    crate::promisor_remote::repo_has_promisor_remote(r)
        && die!("not ported: checking whether {} is a promised object", oid)
}

/// `deref_tag()`: follows tags. If that fails, reports an error that mentions
/// `warn`, if given.
pub fn deref_tag(r: &'static Repository, o: Option<ObjectRef>, warn: Option<&[u8]>) -> Option<ObjectRef> {
    let mut o = o;
    let mut last_oid = None;
    while let Some(tag) = o.and_then(ObjectRef::as_tag) {
        last_oid = tag.tagged().map(|t| t.oid);
        o = last_oid.and_then(|oid| r.parse_object(&oid));
    }
    if o.is_none()
        && let Some(warn) = warn
        && !last_oid.is_some_and(|oid| is_promisor_object(r, &oid))
    {
        error!("missing object referenced by '{}'", b(warn));
    }
    o
}

/// `run_gpg_verify()`
fn run_gpg_verify(buf: &[u8], flags: u32) -> bool {
    let Some((payload, signature)) = parse_signature(buf) else {
        if flags & GPG_VERIFY_VERBOSE != 0 {
            // Upstream ignores errors, too.
            let _ = write_in_full(1, buf);
        }
        error!("no signature found");
        return false;
    };
    let mut sigc = SignatureCheck { payload, payload_type: PayloadType::Tag, ..Default::default() };
    let good = sigc.check(signature);
    if flags & GPG_VERIFY_OMIT_STATUS == 0 {
        sigc.print(flags);
    }
    good
}

/// `gpg_verify_tag()`: whether the tag has a good signature. Upstream returns
/// the opposite.
pub fn gpg_verify_tag(r: &'static Repository, oid: &ObjectId, name_to_report: Option<&[u8]>, flags: u32) -> bool {
    let name = name_to_report.map_or_else(|| oid.to_string().into_bytes(), <[u8]>::to_vec);
    match r.objects().object_type(oid) {
        Some(ObjectType::Tag) => {}
        ty => {
            let ty = ty.map_or("(null)", ObjectType::name);
            error!("{}: cannot verify a non-tag object of type {}.", b(&name), ty);
            return false;
        }
    }
    let Some((_, buf)) = r.objects().read_object(oid) else {
        error!("{}: unable to read file.", b(&name));
        return false;
    };
    run_gpg_verify(&buf, flags)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(parse_tag_date(b"tagger A <a@b> 1234 +0100\n\nmsg"), 1234);
        assert_eq!(parse_tag_date(b"tagger A <a@b> 1234 +0100\n"), 0);
        assert_eq!(parse_tag_date(b"tagger A <a@b"), 0);
        assert_eq!(parse_tag_date(b"tagger A <a@b> x\n\n"), 0);
    }
}
