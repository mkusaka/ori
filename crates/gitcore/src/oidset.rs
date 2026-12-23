//! Sets of object names. Ported from oidset.c.

use crate::hash::{HashAlgo, ObjectId};
use crate::khash::Khash;
use crate::usage::b;

/// `kh_oid_map_t` and `kh_oid_pos_t`
pub type KhOidMap<V> = Khash<ObjectId, V>;

/// `struct oidset`: iterates in the same order as upstream.
#[derive(Clone, Debug, Default)]
pub struct OidSet(Khash<ObjectId, ()>);

impl OidSet {
    /// `oidset_init()`
    pub fn new(initial_size: usize) -> OidSet {
        let mut set = OidSet::default();
        if initial_size != 0 {
            set.0.resize(initial_size);
        }
        set
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn contains(&self, oid: &ObjectId) -> bool {
        self.0.contains_key(oid)
    }

    /// Unlike `oidset_insert()`, returns whether the name is new.
    pub fn insert(&mut self, oid: ObjectId) -> bool {
        self.0.insert(oid, ()).is_none()
    }

    pub fn remove(&mut self, oid: &ObjectId) -> bool {
        self.0.remove(oid).is_some()
    }

    /// `oidset_clear()`
    pub fn clear(&mut self) {
        *self = OidSet::default();
    }

    pub fn iter(&self) -> impl Iterator<Item = &ObjectId> {
        self.0.keys()
    }
}

/// `oidset_equal()`
impl PartialEq for OidSet {
    fn eq(&self, other: &OidSet) -> bool {
        self.len() == other.len() && self.iter().all(|oid| other.contains(oid))
    }
}

impl Extend<ObjectId> for OidSet {
    fn extend<T: IntoIterator<Item = ObjectId>>(&mut self, oids: T) {
        oids.into_iter().for_each(|oid| _ = self.insert(oid));
    }
}

impl FromIterator<ObjectId> for OidSet {
    fn from_iter<T: IntoIterator<Item = ObjectId>>(oids: T) -> OidSet {
        let mut set = OidSet::default();
        set.extend(oids);
        set
    }
}

/// `oidset_parse_file_carefully()`: reads one name per line, with comments.
/// `tweak` may change a name, or skip it by returning `false`.
pub fn parse_file(set: &mut OidSet, path: &[u8], algo: HashAlgo, mut tweak: impl FnMut(&mut ObjectId) -> bool) {
    let Some(mut fp) = crate::wrapper::fopen_read(path) else {
        die!("could not open object name list: {}", b(path));
    };
    let mut sb = Vec::new();
    while crate::strbuf::getline(&mut sb, &mut fp) {
        parse_line(set, &mut sb, algo, &mut tweak);
    }
    if fp.error() {
        die_errno!("Could not read '{}'", b(path));
    }
}

/// `oidset_parse_buffer_carefully()`
pub fn parse_buffer(set: &mut OidSet, buf: &[u8], algo: HashAlgo, mut tweak: impl FnMut(&mut ObjectId) -> bool) {
    let buf = buf.strip_suffix(b"\n").unwrap_or(buf);
    if buf.is_empty() {
        return;
    }
    for line in buf.split(|&c| c == b'\n') {
        parse_line(set, &mut line.to_vec(), algo, &mut tweak);
    }
}

fn parse_line(set: &mut OidSet, line: &mut Vec<u8>, algo: HashAlgo, tweak: &mut dyn FnMut(&mut ObjectId) -> bool) {
    // Allow trailing comments, leading whitespace (including before comments),
    // and empty or whitespace only lines.
    if let Some(i) = line.iter().position(|&c| c == b'#') {
        line.truncate(i);
    }
    crate::strbuf::trim(line);
    if line.is_empty() {
        return;
    }
    let Some((mut oid, b"")) = crate::hex::parse_oid_hex(line, algo) else {
        die!("invalid object name: {}", b(line));
    };
    if tweak(&mut oid) {
        set.insert(oid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lists() {
        let algo = HashAlgo::Sha1;
        let (t, bl) = (algo.empty_tree(), algo.empty_blob());
        let mut set = OidSet::default();
        parse_buffer(&mut set, format!("# x\n\n  {t} # y\n{bl}").as_bytes(), algo, |_| true);
        assert!(set.len() == 2 && set.contains(t) && set.contains(bl));
        assert!(set.remove(t) && !set.remove(t) && set.iter().eq([bl]));
    }
}
