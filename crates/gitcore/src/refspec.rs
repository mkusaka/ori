//! Refspecs. Ported from refspec.c.

use crate::hash::HashAlgo;
use crate::hex::get_oid_hex;
use crate::refs::{REFNAME_ALLOW_ONELEVEL, REFNAME_REFSPEC_PATTERN, check_refname_format, expand_ref_prefix};
use crate::remote::RefList;
use crate::strbuf::until_nul;
use crate::usage::b;

pub const TAG_REFSPEC: &str = "refs/tags/*:refs/tags/*";

/// The parsed interpretation of a refspec.
///
/// `src` and `dst` are the two sides, including `*` characters if present. If
/// there is only one side, it is `src`. A side that exists but is empty is `""`.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct RefspecItem {
    /// Forces updates (starts with a `+`).
    pub force: bool,
    /// The sides have a `*`.
    pub pattern: bool,
    pub matching: bool,
    pub exact_sha1: bool,
    /// Starts with a `^`.
    pub negative: bool,
    pub src: Option<Vec<u8>>,
    pub dst: Option<Vec<u8>>,
    pub raw: Vec<u8>,
}

impl RefspecItem {
    /// `refspec_item_init_fetch()`: returns `None` if the refspec is invalid.
    pub fn parse_fetch(refspec: &[u8], algo: HashAlgo) -> Option<RefspecItem> {
        RefspecItem::parse(refspec, algo, true)
    }

    /// `refspec_item_init_push()`
    pub fn parse_push(refspec: &[u8], algo: HashAlgo) -> Option<RefspecItem> {
        RefspecItem::parse(refspec, algo, false)
    }

    fn parse(refspec: &[u8], algo: HashAlgo, fetch: bool) -> Option<RefspecItem> {
        let mut item = RefspecItem { raw: refspec.to_vec(), ..Default::default() };
        let mut lhs = refspec;
        if let Some(rest) = lhs.strip_prefix(b"+") {
            item.force = true;
            lhs = rest;
        } else if let Some(rest) = lhs.strip_prefix(b"^") {
            item.negative = true;
            lhs = rest;
        }
        let mut rhs = None;
        if let Some(colon) = lhs.iter().rposition(|c| *c == b':') {
            // Negative refspecs only have one side.
            if item.negative {
                return None;
            }
            // Before going on, special case ":" (or "+:") as a refspec for
            // pushing matching refs.
            if !fetch && lhs == b":" {
                item.matching = true;
                return Some(item);
            }
            rhs = Some(&lhs[colon + 1..]);
            lhs = &lhs[..colon];
        }

        item.pattern = lhs.contains(&b'*');
        match rhs {
            Some(rhs) if rhs.contains(&b'*') != item.pattern => return None,
            None if item.pattern && !item.negative && fetch => return None,
            _ => {}
        }
        let src = if lhs == b"@" { b"HEAD" } else { lhs };
        let flags = REFNAME_ALLOW_ONELEVEL | if item.pattern { REFNAME_REFSPEC_PATTERN } else { 0 };
        let is_oid = lhs.len() == algo.hexsz() && get_oid_hex(src, algo).is_some();
        let valid = if item.negative {
            // The only side indicates a ref (or pattern of refs) to exclude from
            // other matches. Matching an exact hash is not supported.
            !src.is_empty() && !is_oid && check_refname_format(src, flags)
        } else if fetch {
            // An empty source means "HEAD", and an empty destination "do not
            // store".
            item.exact_sha1 = is_oid;
            (src.is_empty() || is_oid || check_refname_format(src, flags))
                && rhs.is_none_or(|dst| dst.is_empty() || check_refname_format(dst, flags))
        } else {
            // An empty source means delete. When wildcarded, it must be a valid
            // looking ref. Otherwise, it must be an extended SHA-1, but there is
            // no existing way to validate this. The destination may be missing,
            // but then the source must be a valid looking ref.
            (src.is_empty() || !item.pattern || check_refname_format(src, flags))
                && check_refname_format(rhs.unwrap_or(src), flags)
        };
        item.src = Some(src.to_vec());
        item.dst = rhs.map(<[u8]>::to_vec);
        valid.then_some(item)
    }

    fn matches(&self, name: &[u8]) -> bool {
        let src = self.src.as_deref().unwrap_or_default();
        if self.pattern { match_refname_with_pattern(src, name, None).is_some() } else { src == name }
    }
}

/// A list of refspecs, either for fetching or for pushing.
#[derive(Clone, Debug)]
pub struct Refspec {
    pub items: Vec<RefspecItem>,
    pub hash_algo: HashAlgo,
    pub fetch: bool,
}

impl Refspec {
    /// `refspec_init_fetch()`
    pub fn new_fetch(hash_algo: HashAlgo) -> Refspec {
        Refspec { items: Vec::new(), hash_algo, fetch: true }
    }

    /// `refspec_init_push()`
    pub fn new_push(hash_algo: HashAlgo) -> Refspec {
        Refspec { items: Vec::new(), hash_algo, fetch: false }
    }

    pub fn append(&mut self, refspec: &[u8]) {
        let refspec = until_nul(refspec);
        let Some(item) = RefspecItem::parse(refspec, self.hash_algo, self.fetch) else {
            die!("invalid refspec '{}'", b(refspec));
        };
        self.items.push(item);
    }

    /// `refspec_appendn()`
    pub fn append_all<T: AsRef<[u8]>>(&mut self, refspecs: impl IntoIterator<Item = T>) {
        for refspec in refspecs {
            self.append(refspec.as_ref());
        }
    }

    /// Determines what `<prefix>` values to pass to the peer in ref-prefix
    /// lines (see gitprotocol-v2(5)).
    pub fn ref_prefixes(&self, ref_prefixes: &mut Vec<Vec<u8>>) {
        for item in self.items.iter().filter(|item| !item.negative) {
            let prefix = match (&item.src, &item.dst) {
                (_, Some(dst)) if !self.fetch => dst,
                (Some(src), _) if !item.exact_sha1 => src,
                // Pushes can have an explicit destination like "foo:bar", or
                // can implicitly use the src for both ("foo" is the same as
                // "foo:foo").
                _ => continue,
            };
            if item.pattern {
                ref_prefixes.push(prefix.split(|c| *c == b'*').next().unwrap_or_default().to_vec());
            } else {
                expand_ref_prefix(ref_prefixes, prefix);
            }
        }
    }

    /// `refname_matches_negative_refspec_item()`
    pub fn matches_negative_item(&self, refname: &[u8]) -> bool {
        self.items.iter().any(|item| item.negative && item.matches(refname))
    }

    /// Checks whether the queried ref matches any negative refspec. If so,
    /// then we should ultimately treat this as not matching the query at all.
    ///
    /// Note that negative refspecs always match the source, but the query item
    /// uses the destination. To handle this, we apply pattern refspecs in
    /// reverse to figure out if the query source matches any of the negative
    /// refspecs.
    fn find_negative_match(&self, needle: &[u8]) -> bool {
        let mut reversed = Vec::new();
        for refspec in self.items.iter().filter(|refspec| !refspec.negative) {
            // Note the reversal of src and dst.
            match &refspec.src {
                Some(src) if refspec.pattern => {
                    let key = refspec.dst.as_ref().unwrap_or(src);
                    reversed.extend(match_refname_with_pattern(key, needle, Some(src)));
                }
                // For the special matching refspec, any query should match.
                _ if refspec.matching => reversed.push(needle.to_vec()),
                None => BUG!("refspec->src should not be null here"),
                Some(src) if needle == src => reversed.push(src.clone()),
                Some(_) => {}
            }
        }
        reversed.iter().any(|name| self.matches_negative_item(name))
    }

    /// The refspecs that match `needle`, each with what it is mapped to.
    fn matching_items(&self, needle: &[u8], find_src: bool) -> impl Iterator<Item = (&RefspecItem, Vec<u8>)> {
        self.items.iter().filter(|refspec| !refspec.negative).filter_map(move |refspec| {
            let (src, dst) = (refspec.src.as_deref().unwrap_or_default(), refspec.dst.as_deref()?);
            let (key, value) = if find_src { (dst, src) } else { (src, dst) };
            let result = if refspec.pattern {
                match_refname_with_pattern(key, needle, Some(value))?
            } else {
                (needle == key).then(|| value.to_vec())?
            };
            Some((refspec, result))
        })
    }

    /// `refspec_find_all_matches()`: queries for either the source or the
    /// destination that is given.
    pub fn find_all_matches(&self, query: &RefspecItem) -> Vec<Vec<u8>> {
        let (needle, find_src) = query_needle(query, "refspec_find_all_matches");
        if self.find_negative_match(needle) {
            return Vec::new();
        }
        self.matching_items(needle, find_src).map(|(_, result)| result).collect()
    }

    /// `refspec_find_match()`: fills in the missing side of the query from the
    /// first match. Returns false without one, or if a negative refspec matches.
    pub fn find_match(&self, query: &mut RefspecItem) -> bool {
        let (needle, find_src) = query_needle(query, "refspec_find_match");
        if self.find_negative_match(needle) {
            return false;
        }
        let Some((refspec, result)) = self.matching_items(needle, find_src).next() else { return false };
        *(if find_src { &mut query.src } else { &mut query.dst }) = Some(result);
        query.force = refspec.force;
        true
    }

    /// `apply_refspecs()`: the destination for the given name.
    pub fn apply(&self, name: &[u8]) -> Option<Vec<u8>> {
        let mut query = RefspecItem { src: Some(name.to_vec()), ..Default::default() };
        if self.find_match(&mut query) { query.dst } else { None }
    }
}

fn query_needle<'a>(query: &'a RefspecItem, caller: &str) -> (&'a [u8], bool) {
    match (&query.src, &query.dst) {
        (Some(src), _) => (src, false),
        (None, Some(dst)) => (dst, true),
        (None, None) => BUG!("{}: need either src or dst", caller),
    }
}

/// Removes the refs that a negative refspec matches.
pub fn apply_negative_refspecs(ref_map: &mut RefList, rs: &Refspec) {
    ref_map.retain(|ref_| !rs.matches_negative_item(&ref_.name));
}

pub fn valid_fetch_refspec(refspec: &[u8], algo: HashAlgo) -> bool {
    RefspecItem::parse_fetch(refspec, algo).is_some()
}

/// Matches a globbing refspec pattern. Returns the name mapped by the
/// replacement, which is empty without one, or `None` if it does not match.
pub fn match_refname_with_pattern(pattern: &[u8], refname: &[u8], replacement: Option<&[u8]>) -> Option<Vec<u8>> {
    let Some(kstar) = pattern.iter().position(|c| *c == b'*') else { die!("pattern '{}' has no '*'", b(pattern)) };
    let middle = refname.strip_prefix(&pattern[..kstar])?.strip_suffix(&pattern[kstar + 1..])?;
    let Some(replacement) = replacement else { return Some(Vec::new()) };
    let Some(vstar) = replacement.iter().position(|c| *c == b'*') else {
        die!("replacement '{}' has no '*'", b(replacement));
    };
    Some([&replacement[..vstar], middle, &replacement[vstar + 1..]].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALGO: HashAlgo = HashAlgo::Sha1;

    /// The cases of upstream's t5511.
    #[test]
    fn validity() {
        let fetch = |s: &str| valid_fetch_refspec(s.as_bytes(), ALGO);
        let push = |s: &str| RefspecItem::parse_push(s.as_bytes(), ALGO).is_some();
        let hex = "0".repeat(40);
        let check = |s: &str, push_ok: bool, fetch_ok: bool| {
            assert_eq!((push(s), fetch(s)), (push_ok, fetch_ok), "{s}");
        };
        check("", false, true);
        check(":", true, true);
        check("::", false, false);
        check("+:", true, true);
        check("refs/heads/*:refs/remotes/frotz/*", true, true);
        check("refs/heads/*:refs/remotes/frotz", false, false);
        check("refs/heads:refs/remotes/frotz/*", false, false);
        check("refs/heads/main:refs/remotes/frotz/xyzzy", true, true);
        check("main~1:refs/remotes/frotz/backup", true, false);
        check("HEAD~4:refs/remotes/frotz/new", true, false);
        check("HEAD", true, true);
        check("@", true, true);
        check("refs/heads/ nitfol", false, false);
        check("HEAD:", false, true);
        check("refs/heads/ nitfol:", false, false);
        check(":refs/remotes/frotz/deleteme", true, true);
        check(":refs/remotes/frotz/HEAD to me", false, false);
        check("refs/heads/*/for-linus:refs/remotes/mine/*-blah", true, true);
        check("refs/heads/*/*/for-linus:refs/remotes/mine/*", false, false);
        check("refs/heads/*g*/for-linus:refs/remotes/mine/*", false, false);
        check("refs/heads/*", true, false);
        check(&hex, true, true);
        check(&format!("^{hex}"), false, false);
        check("^refs/heads/*", true, true);
        check("^", false, false);
        check("^a:b", false, false);
    }

    #[test]
    fn mapping() {
        let mut rs = Refspec::new_fetch(ALGO);
        rs.append_all(["+refs/heads/*:refs/remotes/o/*", "refs/tags/v1:refs/tags/x", "^refs/heads/hidden*"]);
        assert_eq!(rs.apply(b"refs/heads/main").as_deref(), Some(&b"refs/remotes/o/main"[..]));
        assert_eq!(rs.apply(b"refs/tags/v1").as_deref(), Some(&b"refs/tags/x"[..]));
        // As in C, negative refspecs are only found through the destination.
        assert!(rs.apply(b"refs/heads/hidden1").is_some());
        assert!(rs.matches_negative_item(b"refs/heads/hidden1"));
        assert_eq!(rs.apply(b"refs/tags/v2"), None);
        let mut query = RefspecItem { dst: Some(b"refs/remotes/o/a/b".to_vec()), ..Default::default() };
        assert!(rs.find_match(&mut query));
        assert_eq!((query.src.as_deref(), query.force), (Some(&b"refs/heads/a/b"[..]), true));
        let query = RefspecItem { dst: Some(b"refs/remotes/o/hidden".to_vec()), ..Default::default() };
        assert!(rs.find_all_matches(&query).is_empty());

        let mut prefixes = Vec::new();
        rs.ref_prefixes(&mut prefixes);
        assert_eq!(prefixes[0], b"refs/heads/");
        assert_eq!((prefixes.len(), prefixes[1].as_slice()), (7, &b"refs/tags/v1"[..]));
    }
}
