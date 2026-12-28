//! Ignore files, as in dir.c: the last pattern that matches decides, the deepest file first.
use crate::wildmatch::*;
use std::{collections::HashMap, os::unix::ffi::OsStrExt, path::Path};
struct Rule { pat: Vec<u8>, not: bool, dir: bool, base: bool, plain: usize }
struct List(Vec<Rule>);
pub struct Rules { fixed: [List; 2], dirs: HashMap<Vec<u8>, List>, shut: HashMap<Vec<u8>, bool>, fold: u32 }
/// macOS may keep names in another form of Unicode than Git (core.precomposeUnicode).
pub fn composed(p: &[u8]) -> Vec<u8> {
    use unicode_normalization::UnicodeNormalization;
    if !cfg!(target_os = "macos") || p.is_ascii() { return p.to_vec() }
    std::str::from_utf8(p).map_or_else(|_| p.to_vec(), |s| s.nfc().collect::<String>().into_bytes())
}
impl List {
    fn new(mut d: &[u8]) -> List {
        d = d.strip_prefix(b"\xef\xbb\xbf").unwrap_or(d); let mut v = vec![];
        for l in d.split(|b| *b == b'\n') {
            let l = l.strip_suffix(b"\r").unwrap_or(l); if l.is_empty() || l[0] == b'#' { continue }
            // spaces at the end do not count unless they are quoted
            let (mut end, mut i) = (0, 0); while i < l.len() { if l[i] == b'\\' { i += 1; end = (i + 1).min(l.len()) } else if l[i] != b' ' { end = i + 1 } i += 1 }
            let mut p = &l[..end]; let not = p.first() == Some(&b'!'); if not { p = &p[1..] }
            let dir = p.last() == Some(&b'/'); if dir { p = &p[..p.len() - 1] }
            let base = !p.contains(&b'/'); let p = if base { p } else { p.strip_prefix(b"/").unwrap_or(p) };
            v.push(Rule { plain: p.iter().position(|c| b"*?[\\".contains(c)).unwrap_or(p.len()), pat: p.to_vec(), not, dir, base });
        }
        List(v)
    }
    fn find(&self, rel: &[u8], isdir: bool, fold: u32) -> Option<bool> {
        let name = rel.rsplit(|b| *b == b'/').next().unwrap(); let eq = |a: &[u8], b: &[u8]| if fold != 0 { a.eq_ignore_ascii_case(b) } else { a == b };
        self.0.iter().rev().find(|r| (!r.dir || isdir) && if r.base { if r.plain == r.pat.len() { eq(&r.pat, name) } else { wildmatch(&r.pat, name, fold) } }
            else if r.plain == r.pat.len() { eq(&r.pat, rel) } else { rel.len() >= r.plain && eq(&r.pat[..r.plain], &rel[..r.plain]) && { let k = r.plain.saturating_sub(1); wildmatch(&r.pat[k..], &rel[k..], fold | WM_PATHNAME) } }).map(|r| !r.not)
    }
}
impl Rules {
    /// The rules that hold everywhere, and a sign that changes with them.
    pub fn new(common: &Path) -> (Rules, String) {
        use std::os::unix::fs::MetadataExt;
        let user = std::env::var_os("XDG_CONFIG_HOME").filter(|x| !x.is_empty()).map(|x| Path::new(&x).join("git/ignore")).or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config/git/ignore")));
        let mut sign = String::new(); let mut get = |p: Option<std::path::PathBuf>| { let p = p.unwrap_or_default(); if let Ok(m) = std::fs::metadata(&p) { sign += &format!("{}.{}.{}.{}-", m.ino(), m.size(), m.ctime(), m.ctime_nsec()) } else { sign.push_str("0-") } List::new(&std::fs::read(p).unwrap_or_default()) };
        let fixed = [get(Some(common.join("info/exclude"))), get(user)];
        (Rules { fixed, dirs: HashMap::new(), shut: HashMap::new(), fold: if cfg!(target_os = "macos") { WM_CASEFOLD } else { 0 } }, sign)
    }
    fn one(&mut self, work: &Path, p: &[u8], isdir: bool) -> bool {
        let mut end = p.iter().rposition(|b| *b == b'/').map_or(0, |z| z + 1);
        loop {
            let d = &p[..end];
            if !self.dirs.contains_key(d) { let f = work.join(std::ffi::OsStr::from_bytes(d)).join(".gitignore"); let l = if f.is_symlink() { vec![] } else { std::fs::read(f).unwrap_or_default() }; self.dirs.insert(d.to_vec(), List::new(&l)); }
            if let Some(x) = self.dirs[d].find(&p[end..], isdir, self.fold) { return x }
            if end == 0 { break } end = p[..end - 1].iter().rposition(|b| *b == b'/').map_or(0, |z| z + 1);
        }
        self.fixed.iter().find_map(|l| l.find(p, isdir, self.fold)).unwrap_or(false)
    }
    /// What is below an ignored directory is ignored whatever the rules say.
    pub fn ignored(&mut self, work: &Path, p: &[u8], isdir: bool) -> bool {
        for i in (0..p.len()).filter(|i| p[*i] == b'/') { let x = match self.shut.get(&p[..i]) { Some(x) => *x, None => { let x = self.one(work, &p[..i], true); self.shut.insert(p[..i].to_vec(), x); x } }; if x { return true } }
        self.one(work, p, isdir)
    }
}
