//! Names are numbered in emission order, independently for each namespace.
use super::{HashKind, Id};
use std::collections::HashMap;

type Map = HashMap<Vec<u8>, Vec<u8>>;

#[derive(Default)]
pub(super) struct Anonymous {
    pub seeds: Map,
    paths: Map,
    refs: Map,
    identities: Map,
    tags: Map,
    objects: Map,
    commits: usize,
    blobs: usize,
}

fn token<'a>(seeds: &'a Map, map: &'a mut Map, key: &[u8], generate: impl FnOnce(usize) -> String) -> &'a [u8] {
    if let Some(value) = seeds.get(key) {
        return value;
    }
    let n = map.len();
    map.entry(key.to_vec()).or_insert_with(|| generate(n).into_bytes())
}

impl Anonymous {
    pub(super) fn path(&mut self, path: &[u8], reference: bool) -> Vec<u8> {
        let prefix = if reference {
            [b"refs/heads/".as_slice(), b"refs/tags/", b"refs/remotes/", b"refs/"]
                .into_iter()
                .find(|p| path.starts_with(p))
                .unwrap_or_default()
        } else {
            b""
        };
        let mut out = prefix.to_vec();
        let (map, label) = if reference { (&mut self.refs, "ref") } else { (&mut self.paths, "path") };
        for (i, component) in path.strip_prefix(prefix).unwrap_or(path).split(|&b| b == b'/').enumerate() {
            if i != 0 {
                out.push(b'/');
            }
            out.extend_from_slice(token(&self.seeds, map, component, |n| format!("{label}{n}")));
        }
        out
    }

    pub(super) fn identity(&mut self, value: &[u8]) -> Vec<u8> {
        let person = crate::pretty::Person::parse(value, b"");
        let mut date = person.date.split(|&c| c == b' ');
        if !date.next().is_some_and(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit))
            || !matches!(date.next(), Some([b'+' | b'-', digits @ ..]) if digits.len() == 4 && digits.iter().all(u8::is_ascii_digit))
            || date.next().is_some()
        {
            return b"Malformed Ident <malformed@example.com> 0 -0000".to_vec();
        }
        let key = value.split(|&b| b == b'>').next().unwrap_or_default();
        let ident = token(&self.seeds, &mut self.identities, key, |n| format!("User {n} <user{n}@example.com>"));
        [ident, b" ", person.date].concat()
    }

    pub(super) fn oid<H: HashKind>(&mut self, id: Id<H>) -> &[u8] {
        let key = id.hex();
        token(&self.seeds, &mut self.objects, key.as_bytes(), |n| {
            format!("{:0width$x}", n + 1, width = key.as_bytes().len())
        })
    }

    pub(super) fn tag(&mut self, message: &[u8]) -> Vec<u8> {
        token(&self.seeds, &mut self.tags, message, |n| format!("tag message {n}")).to_vec()
    }

    pub(super) fn blob(&mut self) -> String {
        let n = self.blobs;
        self.blobs += 1;
        format!("anonymous blob {n}")
    }

    pub(super) fn message(&mut self) -> String {
        let n = self.commits;
        self.commits += 1;
        format!("subject {n}\n\nbody\n")
    }
}
