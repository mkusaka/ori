//! Lists of strings with optional data. Ported from string-list.c.
//!
//! `util` is typed; `free_util` and the dup/nodup distinction disappear
//! because items own both parts. Functions documented as "sorted" use the
//! same binary search as C, so they find the same item among duplicates.

use crate::ctype::isspace;
use std::cmp::Ordering;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StringListItem<T = ()> {
    pub string: Vec<u8>,
    pub util: Option<T>,
}

pub type CompareStringsFn = fn(&[u8], &[u8]) -> Ordering;

#[derive(Clone, Debug)]
pub struct StringList<T = ()> {
    pub items: Vec<StringListItem<T>>,
    /// `None` compares like `strcmp()`.
    pub cmp: Option<CompareStringsFn>,
}

impl<T> Default for StringList<T> {
    fn default() -> Self {
        StringList { items: Vec::new(), cmp: None }
    }
}

/// Trim whitespace around each piece before adding it.
pub const STRING_LIST_SPLIT_TRIM: u32 = 1 << 0;
/// Omit empty pieces.
pub const STRING_LIST_SPLIT_NONEMPTY: u32 = 1 << 1;

impl<T> StringList<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_cmp(cmp: CompareStringsFn) -> Self {
        StringList { items: Vec::new(), cmp: Some(cmp) }
    }

    /// `list->nr`.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, StringListItem<T>> {
        self.items.iter()
    }

    pub fn strings(&self) -> impl Iterator<Item = &[u8]> {
        self.items.iter().map(|i| i.string.as_slice())
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    fn compare(&self) -> CompareStringsFn {
        self.cmp.unwrap_or(|a, b| a.cmp(b))
    }

    /// `string_list_find_insert_index()`: `Ok` holds the index of a match,
    /// `Err` the index where the string would be inserted. Sorted lists only.
    pub fn find_insert_index(&self, string: &[u8]) -> Result<usize, usize> {
        let cmp = self.compare();
        let (mut left, mut right) = (0, self.items.len());
        while left < right {
            let middle = left + (right - left) / 2;
            match cmp(string, &self.items[middle].string) {
                Ordering::Less => right = middle,
                Ordering::Greater => left = middle + 1,
                Ordering::Equal => return Ok(middle),
            }
        }
        Err(right)
    }

    /// Returns the existing item if there is one. Sorted lists only.
    pub fn insert(&mut self, string: impl AsRef<[u8]> + Into<Vec<u8>>) -> &mut StringListItem<T> {
        let index = match self.find_insert_index(string.as_ref()) {
            Ok(i) => i,
            Err(i) => {
                self.items.insert(i, StringListItem { string: string.into(), util: None });
                i
            }
        };
        &mut self.items[index]
    }

    /// Sorted lists only.
    pub fn remove(&mut self, string: &[u8]) -> Option<StringListItem<T>> {
        self.find_insert_index(string).ok().map(|i| self.items.remove(i))
    }

    /// Sorted lists only.
    pub fn has_string(&self, string: &[u8]) -> bool {
        self.find_insert_index(string).is_ok()
    }

    /// Sorted lists only.
    pub fn lookup(&self, string: &[u8]) -> Option<&StringListItem<T>> {
        self.find_insert_index(string).ok().map(|i| &self.items[i])
    }

    /// Sorted lists only.
    pub fn lookup_mut(&mut self, string: &[u8]) -> Option<&mut StringListItem<T>> {
        self.find_insert_index(string).ok().map(|i| &mut self.items[i])
    }

    /// Keeps the first of equal neighbours.
    pub fn remove_duplicates(&mut self) {
        let cmp = self.compare();
        self.items.dedup_by(|cur, kept| cmp(&kept.string, &cur.string).is_eq());
    }

    /// `for_each_string_list()`: stops at the first non-zero result.
    pub fn for_each(&mut self, mut f: impl FnMut(&mut StringListItem<T>) -> i32) -> i32 {
        self.items.iter_mut().map(&mut f).find(|&ret| ret != 0).unwrap_or(0)
    }

    /// `filter_string_list()`: keeps the items `want` accepts.
    pub fn filter(&mut self, want: impl FnMut(&mut StringListItem<T>) -> bool) {
        self.items.retain_mut(want);
    }

    pub fn remove_empty_items(&mut self) {
        self.filter(|item| !item.string.is_empty());
    }

    pub fn setlen(&mut self, nr: usize) {
        if nr > self.items.len() {
            BUG!("cannot grow a string_list with setlen");
        }
        self.items.truncate(nr);
    }

    pub fn append(&mut self, string: impl Into<Vec<u8>>) -> &mut StringListItem<T> {
        self.items.push(StringListItem { string: string.into(), util: None });
        self.items.last_mut().expect("an item was just added")
    }

    /// Upstream leaves the order of equal items unspecified; here it is kept.
    pub fn sort(&mut self) {
        let cmp = self.compare();
        self.items.sort_by(|a, b| cmp(&a.string, &b.string));
    }

    pub fn sort_u(&mut self) {
        self.sort();
        self.remove_duplicates();
    }

    fn unsorted_index(&self, string: &[u8]) -> Option<usize> {
        let cmp = self.compare();
        self.items.iter().position(|i| cmp(string, &i.string).is_eq())
    }

    pub fn unsorted_lookup(&self, string: &[u8]) -> Option<&StringListItem<T>> {
        self.unsorted_index(string).map(|i| &self.items[i])
    }

    pub fn unsorted_lookup_mut(&mut self, string: &[u8]) -> Option<&mut StringListItem<T>> {
        self.unsorted_index(string).map(|i| &mut self.items[i])
    }

    pub fn unsorted_has_string(&self, string: &[u8]) -> bool {
        self.unsorted_index(string).is_some()
    }

    /// Moves the last item into the hole.
    pub fn unsorted_delete_item(&mut self, i: usize) -> StringListItem<T> {
        self.items.swap_remove(i)
    }

    pub fn unsorted_remove(&mut self, string: &[u8]) {
        if let Some(i) = self.unsorted_index(string) {
            self.unsorted_delete_item(i);
        }
    }

    /// `string_list_split()` and `string_list_split_in_place()`: `delim` is a
    /// set of bytes, `maxsplit` the most splits to make (`None` is -1).
    /// Returns the number of items added.
    pub fn split(&mut self, string: &[u8], delim: &[u8], maxsplit: Option<usize>) -> usize {
        self.split_f(string, delim, maxsplit, 0)
    }

    /// [`Self::split`] with `STRING_LIST_SPLIT_*` flags.
    pub fn split_f(&mut self, string: &[u8], delim: &[u8], maxsplit: Option<usize>, flags: u32) -> usize {
        let mut count = 0;
        let mut p = string;
        loop {
            if flags & STRING_LIST_SPLIT_TRIM != 0 {
                p = &p[p.iter().take_while(|&&c| isspace(c)).count()..];
            }
            let end = match maxsplit {
                Some(max) if max <= count => None,
                _ => p.iter().position(|c| delim.contains(c)),
            };
            let mut piece = &p[..end.unwrap_or(p.len())];
            if flags & STRING_LIST_SPLIT_TRIM != 0 {
                while let [head @ .., c] = piece
                    && isspace(*c)
                {
                    piece = head;
                }
            }
            if flags & STRING_LIST_SPLIT_NONEMPTY == 0 || !piece.is_empty() {
                self.append(piece);
                count += 1;
            }
            match end {
                Some(end) => p = &p[end + 1..],
                None => return count,
            }
        }
    }
}

/// What upstream sees of a string after splitting it in place and trimming the
/// items: it ends after the first one.
pub fn split_in_place_head<'a, T>(string: &'a [u8], items: &StringList<T>) -> &'a [u8] {
    let start = string.iter().take_while(|&&c| isspace(c)).count();
    &string[..start + items.iter().next().map_or(0, |item| item.string.len())]
}

impl<'a, T> IntoIterator for &'a StringList<T> {
    type Item = &'a StringListItem<T>;
    type IntoIter = std::slice::Iter<'a, StringListItem<T>>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// The cases of t/unit-tests/u-string-list.c. Upstream runs the split cases
/// for the copying and the in-place variant, which are one function here.
#[cfg(test)]
mod tests {
    use super::*;

    fn list(strings: &[&str]) -> StringList {
        let mut l = StringList::new();
        for s in strings {
            l.append(*s);
        }
        l
    }

    fn check(l: &StringList, expected: &[&str]) {
        let got: Vec<_> = l.strings().map(|s| std::str::from_utf8(s).unwrap()).collect();
        assert_eq!(got, expected);
    }

    fn split_f(data: &str, delim: &str, max: Option<usize>, flags: u32, expected: &[&str]) {
        let mut l = StringList::new();
        assert_eq!(l.split_f(data.as_bytes(), delim.as_bytes(), max, flags), expected.len());
        check(&l, expected);
    }

    #[test]
    fn split_with_flags() {
        const TRIM: u32 = STRING_LIST_SPLIT_TRIM;
        const NONEMPTY: u32 = STRING_LIST_SPLIT_NONEMPTY;
        split_f("::foo:bar:baz:", ":", None, 0, &["", "", "foo", "bar", "baz", ""]);
        split_f(" foo:bar : baz", ":", None, TRIM, &["foo", "bar", "baz"]);
        split_f("  a  b c  ", " ", Some(1), TRIM, &["a", "b c"]);
        split_f("::foo::bar:baz:", ":", None, NONEMPTY, &["foo", "bar", "baz"]);
        split_f("foo:baz", ":", None, NONEMPTY, &["foo", "baz"]);
        split_f("foo :: : baz", ":", None, NONEMPTY | TRIM, &["foo", "baz"]);
    }

    #[test]
    fn split() {
        split_f("foo:bar:baz", ":", None, 0, &["foo", "bar", "baz"]);
        split_f("foo:bar:baz", ":", Some(0), 0, &["foo:bar:baz"]);
        split_f("foo:bar:baz", ":", Some(1), 0, &["foo", "bar:baz"]);
        split_f("foo:bar:baz", ":", Some(2), 0, &["foo", "bar", "baz"]);
        split_f("foo:bar:", ":", None, 0, &["foo", "bar", ""]);
        split_f("", ":", None, 0, &[""]);
        split_f(":", ":", None, 0, &["", ""]);
    }

    #[test]
    fn split_on_a_set_of_delimiters() {
        let all = ["foo", "", "", "bar", "", "", "baz", "", "", ""];
        split_f("foo:;:bar:;:baz:;:", ":;", None, 0, &all);
        split_f("foo:;:bar:;:baz", ":;", Some(0), 0, &["foo:;:bar:;:baz"]);
        split_f("foo:;:bar:;:baz", ":;", Some(1), 0, &["foo", ";:bar:;:baz"]);
        split_f("foo:;:bar:;:baz", ":;", Some(2), 0, &["foo", "", ":bar:;:baz"]);
        split_f("foo:;:bar:;:", ":;", None, 0, &["foo", "", "", "bar", "", "", ""]);
    }

    #[test]
    fn filter() {
        let cases: [(&[&str], &[&str]); 8] = [
            (&[], &[]),
            (&["no"], &[]),
            (&["yes"], &["yes"]),
            (&["no", "yes"], &["yes"]),
            (&["yes", "no"], &["yes"]),
            (&["y1", "y2"], &["y1", "y2"]),
            (&["y2", "y1"], &["y2", "y1"]),
            (&["x1", "x2"], &[]),
        ];
        for (input, expected) in cases {
            let mut l = list(input);
            l.filter(|i| i.string.starts_with(b"y"));
            check(&l, expected);
        }
    }

    #[test]
    fn has_string() {
        assert!(!list(&[]).has_string(b""));
        let l = list(&["a", "b", "c"]);
        for (s, expected) in [("a", true), ("b", true), ("c", true), ("d", false)] {
            assert_eq!(l.has_string(s.as_bytes()), expected);
        }
    }

    #[test]
    fn insert() {
        let cases: [(&[&str], &[&str]); 4] = [
            (&[], &[]),
            (&["b", "a", "a", "b"], &["a", "b"]),
            (&["c", "b", "a", "c", "b"], &["a", "b", "c"]),
            (&["a", "a", "a", ""], &["", "a"]),
        ];
        for (input, expected) in cases {
            let mut l: StringList = StringList::new();
            for s in input {
                l.insert(*s);
            }
            check(&l, expected);
        }
    }

    #[test]
    fn sort() {
        for (input, expected) in
            [(&[][..], &[][..]), (&["b", "", "a"], &["", "a", "b"]), (&["c", "a", "b", "a"], &["a", "a", "b", "c"])]
        {
            let mut l = list(input);
            l.sort();
            check(&l, expected);
        }
    }

    #[test]
    fn remove() {
        let cases: [(&[&str], &str, &[&str]); 5] = [
            (&[], "", &[]),
            (&["a", "a"], "a", &["a"]),
            (&["a", "b", "b", "c"], "c", &["a", "b", "b"]),
            (&["a", "b", "c", "d"], "c", &["a", "b", "d"]),
            (&["a", "b", "c", "d"], "e", &["a", "b", "c", "d"]),
        ];
        for (input, s, expected) in cases {
            let mut l = list(input);
            l.remove(s.as_bytes());
            check(&l, expected);
        }
    }

    #[test]
    fn remove_duplicates() {
        let cases: [(&[&str], &[&str]); 13] = [
            (&[], &[]),
            (&[""], &[""]),
            (&["a"], &["a"]),
            (&["a", "a"], &["a"]),
            (&["a", "a", "a"], &["a"]),
            (&["a", "a", "b"], &["a", "b"]),
            (&["a", "b", "b"], &["a", "b"]),
            (&["a", "b", "c"], &["a", "b", "c"]),
            (&["a", "a", "b", "c"], &["a", "b", "c"]),
            (&["a", "b", "b", "c"], &["a", "b", "c"]),
            (&["a", "b", "c", "c"], &["a", "b", "c"]),
            (&["a", "a", "b", "b", "c", "c"], &["a", "b", "c"]),
            (&["a", "a", "a", "b", "b", "b", "c", "c", "c"], &["a", "b", "c"]),
        ];
        for (input, expected) in cases {
            let mut l = list(input);
            l.remove_duplicates();
            check(&l, expected);
        }
    }

    #[test]
    fn sort_u() {
        let cases: [(&[&str], &[&str]); 4] = [
            (&[], &[]),
            (&["", "", "", ""], &[""]),
            (&["b", "a", "a", ""], &["", "a", "b"]),
            (&["b", "a", "a", "d", "c", "c"], &["a", "b", "c", "d"]),
        ];
        for (input, expected) in cases {
            let mut l = list(input);
            l.sort_u();
            check(&l, expected);
        }
    }

    #[test]
    fn remove_empty_items() {
        for (input, expected) in [(&["", "", ""][..], &[][..]), (&["a", "", "b", ""], &["a", "b"])] {
            let mut l = list(input);
            l.remove_empty_items();
            check(&l, expected);
        }
    }

    #[test]
    fn unsorted_has_string() {
        let l = list(&["b", "d", "a"]);
        for (s, expected) in [("a", true), ("b", true), ("c", false), ("d", true)] {
            assert_eq!(l.unsorted_has_string(s.as_bytes()), expected);
        }
    }

    #[test]
    fn unsorted_delete_item() {
        let cases: [(&[&str], usize, &[&str]); 3] = [
            (&["a", "d", "b", "c"], 1, &["a", "c", "b"]),
            (&[""], 0, &[]),
            (&["a", "d", "c", "b", "d"], 4, &["a", "d", "c", "b"]),
        ];
        for (input, i, expected) in cases {
            let mut l = list(input);
            l.unsorted_delete_item(i);
            check(&l, expected);
        }
    }

    #[test]
    fn insert_keeps_util_and_uses_cmp() {
        let mut l: StringList<i32> = StringList::with_cmp(|a, b| a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()));
        l.insert("Key").util = Some(1);
        assert_eq!(l.insert("kEY").util, Some(1));
        assert_eq!(l.len(), 1);
    }
}
