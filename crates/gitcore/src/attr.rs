//! Git attributes. See gitattributes(5) for the file syntax. Ported from
//! attr.c.
//!
//! An [`AttrCheck`] names the attributes to query, keeps the files that were
//! read for the last path, and receives the results.

use crate::abspath::is_dir_sep;
use crate::cstdlib::c_str;
use crate::dir::{
    PATTERN_FLAG_MUSTBEDIR, PATTERN_FLAG_NEGATIVE, PATTERN_FLAG_NODIR, match_basename, match_pathname,
    parse_path_pattern, path_in_cone_mode_sparse_checkout,
};
use crate::environment::GIT_ATTR_TREE;
use crate::hash::ObjectId;
use crate::object::{ObjectType, S_IFGITLINK, canon_mode};
use crate::object_name::repo_get_oid_treeish;
use crate::parse::git_env_bool;
use crate::path::repo_git_path;
use crate::quote::unquote_c_style;
use crate::read_cache::IndexState;
use crate::refs::repo_resolve_gitlink_ref;
use crate::repository::the_repository;
use crate::setup::have_repository;
use crate::stdio::Stream;
use crate::tree_walk::get_tree_entry;
use crate::usage::b;
use crate::utf8::UTF8_BOM;
use crate::wrapper::{fstat, getenv, lstat, open, open_nofollow, s_isdir, warn_on_fopen_errors};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

pub const ATTRIBUTE_MACRO_PREFIX: &[u8] = b"[attr]";
pub const GITATTRIBUTES_FILE: &[u8] = b".gitattributes";
pub const INFOATTRIBUTES_FILE: &[u8] = b"info/attributes";
pub const GIT_ATTR_SOURCE_ENVIRONMENT: &str = "GIT_ATTR_SOURCE";

/// The maximum line length for a gitattributes file. If the line exceeds this
/// length we will ignore it.
pub const ATTR_MAX_LINE_LENGTH: usize = 2048;

/// The maximum size of the gitattributes file. If the file exceeds this size
/// we will ignore it.
pub const ATTR_MAX_FILE_SIZE: usize = 100 * 1024 * 1024;

/// `struct git_attr`: an attribute name, interned for the life of the process.
#[derive(Debug)]
pub struct GitAttr {
    nr: usize,
    name: Box<[u8]>,
}

pub type AttrRef = &'static GitAttr;

impl GitAttr {
    /// `git_attr_name()`
    pub fn name(&self) -> &[u8] {
        &self.name
    }
}

impl PartialEq for GitAttr {
    fn eq(&self, other: &GitAttr) -> bool {
        self.nr == other.nr
    }
}

/// The value of an attribute for a path. `ATTR_UNSET()`, which includes
/// `!attr`, is [`AttrValue::Unset`]; `-attr` is [`AttrValue::False`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum AttrValue {
    #[default]
    Unset,
    True,
    False,
    Value(Arc<[u8]>),
}

impl AttrValue {
    /// The string of `attr=string`.
    pub fn value(&self) -> Option<&[u8]> {
        if let AttrValue::Value(v) = self { Some(v) } else { None }
    }

    /// The value for code that does not tell the special values apart from
    /// strings.
    pub fn as_c_str(&self) -> Option<&[u8]> {
        match self {
            AttrValue::Unset => None,
            AttrValue::True => Some(b"(builtin)true"),
            AttrValue::False => Some(b""),
            AttrValue::Value(v) => Some(v),
        }
    }
}

/// The global dictionary of all interned attributes, shared between threads.
#[derive(Default)]
struct Dictionary {
    by_name: HashMap<&'static [u8], AttrRef>,
    by_nr: Vec<AttrRef>,
}

static DICTIONARY: LazyLock<Mutex<Dictionary>> = LazyLock::new(Mutex::default);

/// Attribute names beginning with "builtin_" are reserved for built in
/// attribute values.
fn attr_name_reserved(name: &[u8]) -> bool {
    name.starts_with(b"builtin_")
}

/// Attribute names cannot begin with '-' and must consist of characters from
/// [-A-Za-z0-9_.].
fn attr_name_valid(name: &[u8]) -> bool {
    !name.is_empty() && name[0] != b'-' && name.iter().all(|&c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
}

fn report_invalid_attr(name: &[u8], src: &[u8], lineno: usize) {
    eprintf!("{}: {}:{}\n", tr!("{} is not a valid attribute name", b(name)), b(src), lineno);
}

/// The attribute of that name; `None` if the name is not valid.
pub fn git_attr(name: &[u8]) -> Option<AttrRef> {
    if !attr_name_valid(name) {
        return None;
    }
    let mut dict = DICTIONARY.lock().unwrap();
    if let Some(attr) = dict.by_name.get(name) {
        return Some(attr);
    }
    let attr: AttrRef = Box::leak(Box::new(GitAttr { nr: dict.by_nr.len(), name: name.into() }));
    dict.by_name.insert(&attr.name, attr);
    dict.by_nr.push(attr);
    Some(attr)
}

const BLANK: &[u8] = b" \t\r\n";

fn blank_len(s: &[u8]) -> usize {
    s.iter().take_while(|c| BLANK.contains(c)).count()
}

fn word_len(s: &[u8]) -> usize {
    s.iter().position(|c| BLANK.contains(c)).unwrap_or(s.len())
}

/// Flags of the functions that read attribute files.
pub const READ_ATTR_MACRO_OK: u32 = 1 << 0;
pub const READ_ATTR_NOFOLLOW: u32 = 1 << 1;

#[derive(Debug)]
pub struct AttrState {
    pub attr: AttrRef,
    pub setto: AttrValue,
}

#[derive(Debug)]
pub enum MatchKind {
    Macro(AttrRef),
    Pattern { pattern: Vec<u8>, flags: u32, nowildcardlen: usize },
}

/// `struct match_attr`: a line of an attributes file.
#[derive(Debug)]
pub struct MatchAttr {
    pub kind: MatchKind,
    pub states: Vec<AttrState>,
}

/// Parses a state ("attr", "-attr", "!attr", or "attr=value") at the start of
/// `cp`, and returns it with the rest after the following blanks.
fn parse_attr<'a>(src: &[u8], lineno: usize, cp: &'a [u8]) -> Option<((&'a [u8], AttrValue), &'a [u8])> {
    let ep = word_len(cp);
    let word = &cp[..ep];
    let equals = word.iter().position(|&c| c == b'=');
    let mut name = &word[..equals.unwrap_or(ep)];
    let mut tail = cp;
    let mut prefix = None;
    if let Some(&c @ (b'-' | b'!')) = cp.first() {
        prefix = Some(c);
        tail = &cp[1..];
        // "=" may follow immediately.
        name = name.get(1..).unwrap_or_default();
    }
    if !attr_name_valid(name) || attr_name_reserved(tail) {
        report_invalid_attr(name, src, lineno);
        return None;
    }
    let value = match (prefix, equals) {
        (Some(b'-'), _) => AttrValue::False,
        (Some(_), _) => AttrValue::Unset,
        (None, None) => AttrValue::True,
        (None, Some(eq)) => AttrValue::Value(word[eq + 1..].into()),
    };
    Some(((name, value), &cp[ep + blank_len(&cp[ep..])..]))
}

pub fn parse_attr_line(line: &[u8], src: &[u8], lineno: usize, flags: u32) -> Option<MatchAttr> {
    let line = c_str(line);
    let cp = &line[blank_len(line)..];
    if cp.is_empty() || cp[0] == b'#' {
        return None;
    }
    if line.len() >= ATTR_MAX_LINE_LENGTH {
        warning!("ignoring overly long attributes line {}", lineno);
        return None;
    }

    // `name` extends beyond the first word if that is not quoted.
    let unquoted = if cp[0] == b'"' { unquote_c_style(cp) } else { None };
    let (mut name, mut namelen, states) = match &unquoted {
        Some((pattern, rest)) => (&pattern[..], pattern.len(), *rest),
        None => (cp, word_len(cp), &cp[word_len(cp)..]),
    };

    let is_macro = ATTRIBUTE_MACRO_PREFIX.len() < namelen && name.starts_with(ATTRIBUTE_MACRO_PREFIX);
    if is_macro {
        if flags & READ_ATTR_MACRO_OK == 0 {
            eprintf_ln!("{}", tr!("{} not allowed: {}:{}", b(c_str(name)), b(src), lineno));
            return None;
        }
        name = c_str(&name[ATTRIBUTE_MACRO_PREFIX.len()..]);
        name = &name[blank_len(name)..];
        namelen = word_len(name);
        if !attr_name_valid(&name[..namelen]) || attr_name_reserved(name) {
            report_invalid_attr(&name[..namelen], src, lineno);
            return None;
        }
    }

    let mut rest = &states[blank_len(states)..];
    let mut parsed = Vec::new();
    while !rest.is_empty() {
        let (state, next) = parse_attr(src, lineno, rest)?;
        parsed.push(state);
        rest = next;
    }

    let kind = if is_macro {
        MatchKind::Macro(git_attr(&name[..namelen])?)
    } else {
        let (pattern, flags, nowildcardlen) = parse_path_pattern(c_str(&name[..namelen]));
        if flags & PATTERN_FLAG_NEGATIVE != 0 {
            warning!("Negative patterns are ignored in git attributes\nUse '\\!' for literal leading exclamation.");
            return None;
        }
        MatchKind::Pattern { pattern: pattern.to_vec(), flags, nowildcardlen }
    };
    // Attributes are interned only once the whole line is known to be valid.
    let states = parsed.into_iter().map(|(name, setto)| Some(AttrState { attr: git_attr(name)?, setto }));
    Some(MatchAttr { kind, states: states.collect::<Option<_>>()? })
}

/// Like info/exclude and .gitignore, the attribute information can come from
/// many places.
///
/// (1) .gitattributes file of the same directory;
/// (2) .gitattributes file of the parent directory if (1) does not have
///      any match; this goes recursively upwards, just like .gitignore.
/// (3) $GIT_DIR/info/attributes, which overrides both of the above.
///
/// In the same file, later entries override the earlier match, so the last
/// frame is the one of info/attributes, and the frames and their lines are
/// scanned backwards to find the first match.
#[derive(Default)]
struct AttrStack {
    /// The directory; `None` for the files outside of the work tree.
    origin: Option<Vec<u8>>,
    attrs: Vec<MatchAttr>,
}

pub struct AttrCheckItem {
    pub attr: AttrRef,
    pub value: AttrValue,
}

#[derive(Default)]
struct AllAttrsItem {
    /// `None` until determined.
    value: Option<AttrValue>,
    /// The definition of the attribute as a macro in the current stack: the
    /// indexes of the frame and the line.
    macro_: Option<(usize, usize)>,
}

/// `struct attr_check`
#[derive(Default)]
pub struct AttrCheck {
    pub items: Vec<AttrCheckItem>,
    all_attrs: Vec<AllAttrsItem>,
    /// Bottom first.
    stack: Vec<AttrStack>,
    generation: u64,
}

impl AttrCheck {
    /// `attr_check_alloc()`
    pub fn new() -> AttrCheck {
        AttrCheck::default()
    }

    /// `attr_check_initl()`
    pub fn initl(names: &[&str]) -> AttrCheck {
        let mut check = AttrCheck::new();
        for name in names {
            let attr = git_attr(name.as_bytes());
            check.append(attr.unwrap_or_else(|| BUG!("{}: not a valid attribute name", name)));
        }
        check
    }

    /// `attr_check_dup()`: a check of the same attributes.
    pub fn dup(&self) -> AttrCheck {
        let items = self.items.iter().map(|i| AttrCheckItem { attr: i.attr, value: i.value.clone() });
        AttrCheck { items: items.collect(), ..AttrCheck::default() }
    }

    /// `attr_check_append()`
    pub fn append(&mut self, attr: AttrRef) -> &mut AttrCheckItem {
        self.items.push(AttrCheckItem { attr, value: AttrValue::Unset });
        self.items.last_mut().expect("just added")
    }

    /// `attr_check_reset()`
    pub fn reset(&mut self) {
        self.items.clear();
    }

    /// `attr_check_clear()`
    pub fn clear(&mut self) {
        *self = AttrCheck::default();
    }
}

/// A `static struct attr_check *` of a function, to be used as a thread local.
pub struct StaticAttrCheck {
    names: &'static [&'static str],
    /// Taken out while in use.
    check: RefCell<Option<AttrCheck>>,
}

impl StaticAttrCheck {
    pub const fn new(names: &'static [&'static str]) -> StaticAttrCheck {
        StaticAttrCheck { names, check: RefCell::new(None) }
    }

    /// Looks up the attributes of a path.
    pub fn check<const N: usize>(&self, istate: Option<&IndexState>, path: &[u8]) -> [AttrValue; N] {
        let mut check = self.check.take().unwrap_or_else(|| AttrCheck::initl(self.names));
        git_check_attr(istate, path, &mut check);
        let values = std::array::from_fn(|i| check.items[i].value.clone());
        self.check.replace(Some(check));
        values
    }

    pub fn reset(&self) {
        self.check.replace(None);
    }
}

const BUILTIN_ATTR: [&[u8]; 1] = [b"[attr]binary -diff -merge -text"];

impl AttrStack {
    fn handle_line(&mut self, line: &[u8], src: &[u8], lineno: usize, flags: u32) {
        self.attrs.extend(parse_attr_line(line, src, lineno, flags));
    }
}

/// Where attributes are read from first.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum GitAttrDirection {
    Checkin,
    Checkout,
    Index,
}

static DIRECTION: AtomicU8 = AtomicU8::new(GitAttrDirection::Checkin as u8);
/// Incremented to discard the files that all [`AttrCheck`]s have read.
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn direction() -> GitAttrDirection {
    match DIRECTION.load(Relaxed) {
        0 => GitAttrDirection::Checkin,
        1 => GitAttrDirection::Checkout,
        _ => GitAttrDirection::Index,
    }
}

/// Changes where attributes are read from, for the whole process. Must not be
/// called while another thread could be querying attributes.
pub fn git_attr_set_direction(new_direction: GitAttrDirection) {
    if the_repository().is_bare() && new_direction != GitAttrDirection::Index {
        BUG!("non-INDEX attr direction in a bare repo");
    }
    if new_direction != direction() {
        GENERATION.fetch_add(1, Relaxed);
    }
    DIRECTION.store(new_direction as u8, Relaxed);
}

fn read_attr_from_file(path: &[u8], flags: u32) -> Option<AttrStack> {
    let fd = if flags & READ_ATTR_NOFOLLOW != 0 {
        open_nofollow(path, libc::O_RDONLY)
    } else {
        open(path, libc::O_RDONLY, 0)
    };
    if fd < 0 {
        warn_on_fopen_errors(path);
        return None;
    }
    let mut fp = Stream::from_fd(fd);
    let Some(st) = fstat(fd) else {
        warning_errno!("cannot fstat gitattributes file '{}'", b(path));
        return None;
    };
    if st.st_size as u64 >= ATTR_MAX_FILE_SIZE as u64 {
        warning!("ignoring overly large gitattributes file '{}'", b(path));
        return None;
    }
    let mut res = AttrStack::default();
    let mut buf = Vec::new();
    let mut lineno = 0;
    while crate::strbuf::getline(&mut buf, &mut fp) {
        let mut line = &buf[..];
        if lineno == 0 {
            line = line.strip_prefix(UTF8_BOM).unwrap_or(line);
        }
        lineno += 1;
        res.handle_line(line, path, lineno, flags);
    }
    Some(res)
}

fn read_attr_from_buf(buf: &[u8], path: &[u8], flags: u32) -> Option<AttrStack> {
    if buf.len() >= ATTR_MAX_FILE_SIZE {
        warning!("ignoring overly large gitattributes blob '{}'", b(path));
        return None;
    }
    let mut res = AttrStack::default();
    for (i, line) in c_str(buf).split(|&c| c == b'\n').enumerate() {
        res.handle_line(line, path, i + 1, flags);
    }
    Some(res)
}

fn read_attr_from_blob(istate: &IndexState, tree_oid: &ObjectId, path: &[u8], flags: u32) -> Option<AttrStack> {
    let (oid, _) = get_tree_entry(istate.repo, tree_oid, path)?;
    let (type_, buf) = istate.repo.objects().read_object(&oid)?;
    if type_ != ObjectType::Blob {
        return None;
    }
    read_attr_from_buf(&buf, path, flags)
}

fn read_attr_from_index(istate: Option<&IndexState>, path: &[u8], flags: u32) -> Option<AttrStack> {
    let istate = istate?;
    // A path outside of the cone may be inside a sparse directory, which is
    // then the entry before the position where the path would be inserted. In
    // that case, read the file from the tree of the sparse directory.
    if !path_in_cone_mode_sparse_checkout(path, istate)
        && let Err(pos) = istate.name_pos_sparse(path)
        && pos > 0
    {
        let ce = istate.ce(pos - 1);
        if ce.is_sparse_dir()
            && let Some(relative_path) = path.strip_prefix(ce.name())
        {
            return read_attr_from_blob(istate, &ce.oid(), relative_path, flags);
        }
    }
    read_attr_from_buf(&istate.read_blob_data(path)?, path, flags)
}

fn read_attr(istate: Option<&IndexState>, tree_oid: Option<&ObjectId>, path: &[u8], flags: u32) -> AttrStack {
    let direction = direction();
    let res = if direction == GitAttrDirection::Index {
        read_attr_from_index(istate, path, flags)
    } else if let Some(tree_oid) = tree_oid {
        let Some(istate) = istate else { BUG!("an attribute source needs an index") };
        read_attr_from_blob(istate, tree_oid, path, flags)
    } else if the_repository().is_bare() {
        None
    } else if direction == GitAttrDirection::Checkout {
        read_attr_from_index(istate, path, flags).or_else(|| read_attr_from_file(path, flags))
    } else {
        // There may be no checked out .gitattributes file, but one in the
        // index: the work tree can be sparse.
        read_attr_from_file(path, flags).or_else(|| read_attr_from_index(istate, path, flags))
    };
    res.unwrap_or_default()
}

pub fn git_attr_system_file() -> &'static [u8] {
    static SYSTEM_WIDE: OnceLock<Vec<u8>> = OnceLock::new();
    SYSTEM_WIDE.get_or_init(|| crate::exec_cmd::system_path(b"etc/gitattributes"))
}

pub fn git_attr_global_file() -> Option<Vec<u8>> {
    let mut file = the_repository().cfg().attributes_file.borrow_mut();
    if file.is_none() {
        *file = crate::path::xdg_config_home("attributes");
    }
    file.clone()
}

pub fn git_attr_system_is_enabled() -> bool {
    !git_env_bool("GIT_ATTR_NOSYSTEM", false)
}

fn bootstrap_attr_stack(istate: Option<&IndexState>, tree_oid: Option<&ObjectId>, stack: &mut Vec<AttrStack>) {
    if !stack.is_empty() {
        return;
    }
    let flags = READ_ATTR_MACRO_OK;

    // builtin frame
    let mut builtin = AttrStack::default();
    for (i, line) in BUILTIN_ATTR.iter().enumerate() {
        builtin.handle_line(line, b"[builtin]", i + 1, flags);
    }
    stack.push(builtin);

    // system-wide frame
    if git_attr_system_is_enabled() {
        stack.extend(read_attr_from_file(git_attr_system_file(), flags));
    }

    // home directory
    if let Some(file) = git_attr_global_file() {
        stack.extend(read_attr_from_file(&file, flags));
    }

    // root directory
    let root = read_attr(istate, tree_oid, GITATTRIBUTES_FILE, flags | READ_ATTR_NOFOLLOW);
    stack.push(AttrStack { origin: Some(Vec::new()), ..root });

    // info frame
    let info = have_repository()
        .then(|| read_attr_from_file(&repo_git_path(the_repository(), INFOATTRIBUTES_FILE), flags))
        .flatten();
    stack.push(info.unwrap_or_default());
}

fn prepare_attr_stack(
    istate: Option<&IndexState>,
    tree_oid: Option<&ObjectId>,
    path: &[u8],
    dirlen: usize,
    stack: &mut Vec<AttrStack>,
) {
    // At the bottom of the attribute stack is the built-in set of attribute
    // definitions, followed by the contents of $(prefix)/etc/gitattributes and
    // a file specified by core.attributesfile. Then, contents from
    // .gitattributes files from directories closer to the root to the ones in
    // deeper directories are pushed to the stack. Finally, at the very top of
    // the stack we always keep the contents of $GIT_DIR/info/attributes.
    bootstrap_attr_stack(istate, tree_oid, stack);
    let info = stack.pop().expect("the info frame");

    // Pop the ones from directories that are not the prefix of the path we are
    // checking. The root one always stays.
    let mut len = loop {
        let Some(origin) = stack.last().and_then(|s| s.origin.as_ref()) else { BUG!("no root attributes") };
        let n = origin.len();
        if n <= dirlen && path.starts_with(origin) && (n == 0 || path[n] == b'/') {
            break n;
        }
        stack.pop();
    };

    // Build up to the directory 'path' is in.
    while len < dirlen {
        if is_dir_sep(path[len]) {
            len += 1;
        }
        while len < dirlen && !is_dir_sep(path[len]) {
            len += 1;
        }
        let origin = path[..len].to_vec();
        let file = [&origin, &b"/"[..], GITATTRIBUTES_FILE].concat();
        let next = read_attr(istate, tree_oid, &file, READ_ATTR_NOFOLLOW);
        stack.push(AttrStack { origin: Some(origin), ..next });
    }
    stack.push(info);
}

fn path_matches(
    pathname: &[u8],
    basename_offset: usize,
    pattern: &[u8],
    flags: u32,
    nowildcardlen: usize,
    base: &[u8],
) -> bool {
    let isdir = pathname.last() == Some(&b'/');
    if flags & PATTERN_FLAG_MUSTBEDIR != 0 && !isdir {
        return false;
    }
    let pathname = &pathname[..pathname.len() - usize::from(isdir)];
    if flags & PATTERN_FLAG_NODIR != 0 {
        return match_basename(&pathname[basename_offset..], pattern, nowildcardlen, flags);
    }
    match_pathname(pathname, base, pattern, nowildcardlen)
}

/// Returns how many attributes are still to be determined.
fn fill_one(stack: &[AttrStack], all_attrs: &mut [AllAttrsItem], a: &MatchAttr, mut rem: usize) -> usize {
    let mut todo: Vec<&AttrState> = a.states.iter().collect();
    while rem > 0
        && let Some(state) = todo.pop()
    {
        let item = &mut all_attrs[state.attr.nr];
        if item.value.is_some() {
            continue;
        }
        item.value = Some(state.setto.clone());
        rem -= 1;
        if state.setto == AttrValue::True
            && let Some((frame, line)) = item.macro_
        {
            todo.extend(&stack[frame].attrs[line].states);
        }
    }
    rem
}

/// Collects the attributes of `path` into `check.all_attrs`.
fn collect_some_attrs(istate: Option<&IndexState>, tree_oid: Option<&ObjectId>, path: &[u8], check: &mut AttrCheck) {
    // A slash at the end does not count.
    let last_slash = path[..path.len().saturating_sub(1)].iter().rposition(|&c| c == b'/');
    let (basename_offset, dirlen) = last_slash.map_or((0, 0), |i| (i + 1, i));

    let generation = GENERATION.load(Relaxed);
    if check.generation != generation {
        check.stack.clear();
        check.generation = generation;
    }
    prepare_attr_stack(istate, tree_oid, path, dirlen, &mut check.stack);

    let AttrCheck { stack, all_attrs, .. } = check;
    all_attrs.clear();
    all_attrs.resize_with(DICTIONARY.lock().unwrap().by_nr.len(), AllAttrsItem::default);

    // Mark the attributes which are macros based on the attribute stack, so
    // that it need not be searched each time a macro is expanded.
    for (f, frame) in stack.iter().enumerate().rev() {
        for (l, ma) in frame.attrs.iter().enumerate().rev() {
            if let MatchKind::Macro(attr) = ma.kind {
                all_attrs[attr.nr].macro_.get_or_insert((f, l));
            }
        }
    }

    let mut rem = all_attrs.len();
    for frame in stack.iter().rev() {
        let base = frame.origin.as_deref().unwrap_or_default();
        for a in frame.attrs.iter().rev() {
            if rem == 0 {
                return;
            }
            if let MatchKind::Pattern { pattern, flags, nowildcardlen } = &a.kind
                && path_matches(path, basename_offset, pattern, *flags, *nowildcardlen, base)
            {
                rem = fill_one(stack, all_attrs, a, rem);
            }
        }
    }
}

static ATTR_SOURCE_NAME: Mutex<Option<Vec<u8>>> = Mutex::new(None);

/// Reads attributes from this tree instead of the work tree; `--attr-source`.
pub fn set_git_attr_source(tree_object_name: &[u8]) {
    *ATTR_SOURCE_NAME.lock().unwrap() = Some(tree_object_name.to_vec());
}

fn compute_default_attr_source() -> Option<ObjectId> {
    let mut ignore_bad_attr_tree = false;
    let name = ATTR_SOURCE_NAME.lock().unwrap().clone().or_else(|| getenv(GIT_ATTR_SOURCE_ENVIRONMENT));
    let name = name.or_else(|| {
        ignore_bad_attr_tree = true;
        GIT_ATTR_TREE.get()
    })?;
    if !have_repository() {
        if !ignore_bad_attr_tree {
            die!("cannot use --attr-source or GIT_ATTR_SOURCE without repo");
        }
        return None;
    }
    let oid = repo_get_oid_treeish(the_repository(), &name);
    if oid.is_none() && !ignore_bad_attr_tree {
        die!("bad --attr-source or GIT_ATTR_SOURCE");
    }
    oid
}

fn default_attr_source() -> Option<&'static ObjectId> {
    static ATTR_SOURCE: OnceLock<Option<ObjectId>> = OnceLock::new();
    ATTR_SOURCE.get_or_init(compute_default_attr_source).as_ref()
}

fn builtin_object_mode_attr(istate: Option<&IndexState>, path: &[u8]) -> AttrValue {
    let index_mode = || {
        let istate = istate.unwrap_or_else(|| BUG!("the attribute builtin_objectmode needs an index"));
        istate.name_pos(path).ok().map(|pos| istate.ce(pos).mode())
    };
    let mode = if direction() == GitAttrDirection::Checkin {
        let Some(st) = lstat(path) else { die_errno!("unable to stat '{}'", b(path)) };
        let mut mode = canon_mode(st.st_mode.into());
        if s_isdir(mode as _) {
            // Either a directory or a submodule, in which case it is already
            // indexed as one or has a HEAD.
            match index_mode() {
                Some(m) if m & S_IFGITLINK == S_IFGITLINK => mode = m,
                Some(_) => {}
                None if repo_resolve_gitlink_ref(the_repository(), path, b"HEAD").is_some() => mode = S_IFGITLINK,
                None => {}
            }
        }
        mode
    } else {
        // For checkout and the index, only check for the mode in the index.
        let Some(mode) = index_mode() else { return AttrValue::Unset };
        mode
    };
    if ![0o040000, 0o100644, 0o100755, 0o120000, 0o160000].contains(&mode) {
        BUG!("Unsupported mode 0{:o}", mode);
    }
    AttrValue::Value(format!("{mode:06o}").as_bytes().into())
}

fn compute_builtin_attr(istate: Option<&IndexState>, path: &[u8], attr: AttrRef) -> AttrValue {
    if attr.name() == b"builtin_objectmode" {
        return builtin_object_mode_attr(istate, path);
    }
    AttrValue::Unset
}

/// Looks up the attributes of `check` for `path`, and stores their values in
/// its items.
pub fn git_check_attr(istate: Option<&IndexState>, path: &[u8], check: &mut AttrCheck) {
    collect_some_attrs(istate, default_attr_source(), path, check);
    for item in &mut check.items {
        item.value = match &check.all_attrs[item.attr.nr].value {
            Some(value) => value.clone(),
            None => compute_builtin_attr(istate, path, item.attr),
        };
    }
}

/// Looks up all attributes that are set for `path`; replaces the items of
/// `check`.
pub fn git_all_attrs(istate: Option<&IndexState>, path: &[u8], check: &mut AttrCheck) {
    check.reset();
    collect_some_attrs(istate, default_attr_source(), path, check);
    let dict = DICTIONARY.lock().unwrap();
    let set = check.all_attrs.iter_mut().zip(&dict.by_nr).filter_map(|(item, &attr)| {
        let value = item.value.take().filter(|v| *v != AttrValue::Unset)?;
        Some(AttrCheckItem { attr, value })
    });
    check.items.extend(set);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(line: &str) -> Option<(Option<Vec<u8>>, Vec<(String, AttrValue)>)> {
        let m = parse_attr_line(line.as_bytes(), b"test", 1, READ_ATTR_MACRO_OK)?;
        let pattern = if let MatchKind::Pattern { pattern, .. } = m.kind { Some(pattern) } else { None };
        Some((pattern, m.states.iter().map(|s| (b(s.attr.name()).to_string(), s.setto.clone())).collect()))
    }

    #[test]
    fn lines() {
        let (pattern, s) = states("\"a b\"\ttest -foo !bar baz=qux empty=").unwrap();
        assert_eq!(pattern.unwrap(), b"a b");
        let v = |s: &str| AttrValue::Value(s.as_bytes().into());
        let want = [
            ("test", AttrValue::True),
            ("foo", AttrValue::False),
            ("bar", AttrValue::Unset),
            ("baz", v("qux")),
            ("empty", v("")),
        ];
        assert_eq!(s, want.map(|(n, v)| (n.to_owned(), v)));
        assert_eq!(states("[attr]mac test").unwrap().0, None);
        for bad in ["# x", "", "*.c =x", "*.c builtin_x", "[attr]builtin_x y", "*.c a,b", "*.c --x", "!x y"] {
            assert!(states(bad).is_none(), "{bad}");
        }
        assert!(states(&format!("a {}", "b".repeat(2045))).is_some());
        assert!(states(&format!("a {}", "b".repeat(2046))).is_none());
    }
}
