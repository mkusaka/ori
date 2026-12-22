//! Checks of the format of objects, and walking what they refer to. Ported from
//! fsck.c.

use crate::alloc::{CommitRef, ObjectRef, TagRef, TreeRef};
use crate::attr::{ATTR_MAX_FILE_SIZE, ATTR_MAX_LINE_LENGTH};
use crate::commit::list_iter;
use crate::config::{
    ConfigErrorAction, ConfigOrigin, ConfigScope, KeyValueInfo, ParseOptions, config_error_nonbool,
    git_config_from_mem, git_config_pathname, parse_config_key,
};
use crate::date::{Timestamp, date_overflows};
use crate::environment::git_default_config;
use crate::hash::ObjectId;
use crate::hex::parse_oid_hex;
use crate::object::{ObjectType, S_IFDIR, S_IFGITLINK, S_IFLNK, S_IFMT, S_IFREG, s_isdir, s_isgitlink};
use crate::oidset::{self, OidMap, OidSet};
use crate::packfile::is_promisor_object;
use crate::parse::git_parse_size_t;
use crate::path::{
    is_ntfs_dotgit, is_ntfs_dotgitattributes, is_ntfs_dotgitignore, is_ntfs_dotgitmodules, is_ntfs_dotmailmap,
    looks_like_command_line_option,
};
use crate::refs::{FsckRefReporter, check_refname_format};
use crate::repository::Repository;
use crate::string_list::StringList;
use crate::tree_walk::{TREE_DESC_RAW_MODES, TreeDesc};
use crate::url::url_decode;
use crate::urlmatch::url_normalize;
use crate::usage::b;
use crate::utf8::{
    is_hfs_dotgit, is_hfs_dotgitattributes, is_hfs_dotgitignore, is_hfs_dotgitmodules, is_hfs_dotmailmap,
};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// `enum fsck_msg_type`. Only errors and warnings are passed to callbacks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsckMsgType {
    Ignore,
    Info,
    Fatal,
    Error,
    Warn,
}

macro_rules! msg_ids {
    ($($type_:ident { $($id:ident)* })*) => {
        /// `enum fsck_msg_id`. The variants spell the names that are shown, but
        /// for the first letter.
        ///
        /// Documentation/fsck-msgids.adoc documents these; when
        /// modifying this list in any way, make sure to keep the
        /// two in sync.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum FsckMsgId {
            $($($id,)*)*
        }
        const MSG_ID_INFO: &[(FsckMsgId, &str, FsckMsgType)] =
            &[$($((FsckMsgId::$id, stringify!($id), FsckMsgType::$type_),)*)*];
    };
}

msg_ids! {
    Fatal { NulInHeader UnterminatedHeader }
    Error {
        BadHeaderContinuation BadDate BadDateOverflow BadEmail BadGpgsig BadHeadTarget BadName BadObjectSha1
        BadPackedRefEntry BadPackedRefHeader BadParentSha1 BadReferentName BadRefContent BadRefFiletype BadRefName
        BadRefOid BadTimezone BadTree BadTreeSha1 BadType DuplicateEntries GitattributesBlob GitattributesLarge
        GitattributesLineLength GitattributesMissing GitmodulesBlob GitmodulesLarge GitmodulesMissing GitmodulesName
        GitmodulesPath GitmodulesSymlink GitmodulesUpdate GitmodulesUrl MissingAuthor MissingCommitter MissingEmail
        MissingNameBeforeEmail MissingObject MissingSpaceBeforeDate MissingSpaceBeforeEmail MissingTag MissingTagEntry
        MissingTree MissingType MissingTypeEntry MultipleAuthors PackedRefEntryNotTerminated PackedRefUnsorted
        TreeNotSorted UnknownType ZeroPaddedDate
    }
    Warn {
        BadReftableTableName EmptyName FullPathname HasDot HasDotdot HasDotgit LargePathname NullSha1 NulInCommit
        ZeroPaddedFilemode
    }
    // infos (reported as warnings, but ignored by default)
    Info {
        BadFilemode BadTagName EmptyPackedRefsFile GitattributesSymlink GitignoreSymlink GitmodulesParse MailmapSymlink
        MissingTaggerEntry RefMissingNewline SymlinkRef SymrefTargetIsNotARef TrailingRefContent
    }
    // ignored (elevated when requested)
    Ignore { ExtraHeaderEntry }
}

use FsckMsgId as Msg;

static MAX_TREE_ENTRY_LEN: AtomicUsize = AtomicUsize::new(4096);

/// The name as it is shown and configured.
fn camelcased(id: usize) -> String {
    let (first, rest) = MSG_ID_INFO[id].1.split_at(1);
    first.to_ascii_lowercase() + rest
}

/// `text` is in lower case.
fn parse_msg_id(text: &[u8]) -> Option<usize> {
    MSG_ID_INFO.iter().position(|(_, name, _)| name.to_ascii_lowercase().as_bytes() == text)
}

pub fn list_config_fsck_msg_ids(list: &mut StringList, prefix: &str) {
    for i in 0..MSG_ID_INFO.len() {
        list.append(format!("{prefix}.{}", camelcased(i)));
    }
}

fn parse_msg_type(str: &[u8]) -> FsckMsgType {
    match str {
        b"error" => FsckMsgType::Error,
        b"warn" => FsckMsgType::Warn,
        b"ignore" => FsckMsgType::Ignore,
        _ => die!("Unknown fsck message type: '{}'", b(str)),
    }
}

/// Dies if the ID is known, but the type is not.
pub fn is_valid_msg_type(msg_id: &[u8], msg_type: &[u8]) -> bool {
    parse_msg_id(msg_id).inspect(|_| _ = parse_msg_type(msg_type)).is_some()
}

/// What a report is about: `struct fsck_object_report` or `struct
/// fsck_ref_report`.
#[derive(Clone, Copy, Debug)]
pub enum FsckReport<'a> {
    /// The name is absent if the caller did not know it.
    Object {
        oid: Option<&'a ObjectId>,
        type_: ObjectType,
    },
    Ref {
        path: &'a [u8],
    },
}

/// Reports errors either for objects or refs.
pub type FsckErrorFn = fn(&FsckOptions, &FsckReport<'_>, FsckMsgType, FsckMsgId, &[u8]) -> i32;

/// Called by [`fsck_walk`] with the expected type of the object, or
/// [`ObjectType::Any`]. Returns
///     0   everything OK
///     <0  error signaled and abort
///     >0  error signaled and do not abort
pub type FsckWalkFn<'a> = dyn FnMut(Option<ObjectRef>, ObjectType, &mut FsckOptions) -> i32 + 'a;

/// `struct fsck_options`
pub struct FsckOptions {
    pub repo: &'static Repository,
    pub error_func: FsckErrorFn,
    pub strict: bool,
    pub verbose: bool,
    /// By message ID, once any was changed.
    msg_type: Option<Vec<FsckMsgType>>,
    pub skip_oids: OidSet,
    pub gitmodules_found: OidSet,
    pub gitmodules_done: OidSet,
    pub gitattributes_found: OidSet,
    pub gitattributes_done: OidSet,
    /// Human-readable names for each object, if enabled.
    object_names: Option<OidMap<Vec<u8>>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FsckOptionsType {
    Default,
    Strict,
    MissingGitmodules,
    Refs,
}

impl FsckOptions {
    /// `fsck_options_init()`
    pub fn new(repo: &'static Repository, type_: FsckOptionsType) -> FsckOptions {
        FsckOptions {
            repo,
            error_func: match type_ {
                FsckOptionsType::Default | FsckOptionsType::Strict => fsck_objects_error_function,
                FsckOptionsType::MissingGitmodules => fsck_objects_error_cb_print_missing_gitmodules,
                FsckOptionsType::Refs => fsck_refs_error_function,
            },
            strict: matches!(type_, FsckOptionsType::Strict | FsckOptionsType::MissingGitmodules),
            verbose: false,
            msg_type: None,
            skip_oids: OidSet::default(),
            gitmodules_found: OidSet::default(),
            gitmodules_done: OidSet::default(),
            gitattributes_found: OidSet::default(),
            gitattributes_done: OidSet::default(),
            object_names: None,
        }
    }

    /// `fsck_msg_type()`
    fn msg_type(&self, msg_id: usize) -> FsckMsgType {
        if let Some(msg_type) = &self.msg_type {
            return msg_type[msg_id];
        }
        match MSG_ID_INFO[msg_id].2 {
            FsckMsgType::Warn if self.strict => FsckMsgType::Error,
            msg_type => msg_type,
        }
    }

    fn set_msg_type_by_index(&mut self, msg_id: usize, msg_type: FsckMsgType) {
        let mut types =
            self.msg_type.take().unwrap_or_else(|| (0..MSG_ID_INFO.len()).map(|i| self.msg_type(i)).collect());
        types[msg_id] = msg_type;
        self.msg_type = Some(types);
    }

    /// `fsck_set_msg_type_from_ids()`
    pub fn set_msg_type_from_ids(&mut self, msg_id: FsckMsgId, msg_type: FsckMsgType) {
        self.set_msg_type_by_index(msg_id as usize, msg_type);
    }

    /// `fsck_set_msg_type()`
    pub fn set_msg_type(&mut self, msg_id_str: &[u8], mut msg_type_str: &[u8]) {
        let Some(msg_id) = parse_msg_id(msg_id_str) else { die!("Unhandled message id: {}", b(msg_id_str)) };
        if MSG_ID_INFO[msg_id].0 == Msg::LargePathname
            && let Some(colon) = msg_type_str.iter().position(|&c| c == b':')
        {
            let len = &msg_type_str[colon + 1..];
            msg_type_str = &msg_type_str[..colon];
            let len = git_parse_size_t(len).unwrap_or_else(|| die!("unable to parse max tree entry len: {}", b(len)));
            MAX_TREE_ENTRY_LEN.store(len, Relaxed);
        }
        let msg_type = parse_msg_type(msg_type_str);
        if msg_type != FsckMsgType::Error && MSG_ID_INFO[msg_id].2 == FsckMsgType::Fatal {
            die!("Cannot demote {} to {}", b(msg_id_str), b(msg_type_str));
        }
        self.set_msg_type_by_index(msg_id, msg_type);
    }

    /// `fsck_set_msg_types()`: takes a list like `badTree=ignore,skiplist=path`.
    pub fn set_msg_types(&mut self, values: &[u8]) {
        for value in values.split(|c| b" ,|".contains(c)).filter(|value| !value.is_empty()) {
            let equal = value.iter().position(|c| b"=:".contains(c));
            let key = value[..equal.unwrap_or(value.len())].to_ascii_lowercase();
            let arg = equal.map(|equal| &value[equal + 1..]);
            if key == b"skiplist" {
                let Some(path) = arg else { die!("skiplist requires a path") };
                oidset::parse_file(&mut self.skip_oids, path, self.repo.hash_algo(), |_| true);
                continue;
            }
            let Some(arg) = arg else { die!("Missing '=': '{}'", b(&key)) };
            self.set_msg_type(&key, arg);
        }
    }

    fn vreport(&self, report: &FsckReport<'_>, msg_id: FsckMsgId, message: &[u8]) -> i32 {
        let msg_type = match self.msg_type(msg_id as usize) {
            FsckMsgType::Ignore => return 0,
            FsckMsgType::Fatal => FsckMsgType::Error,
            FsckMsgType::Info => FsckMsgType::Warn,
            msg_type => msg_type,
        };
        let message = xstrfmt!("{}: {}", camelcased(msg_id as usize), b(message));
        (self.error_func)(self, report, msg_type, msg_id, &message)
    }

    fn report(&self, oid: Option<&ObjectId>, type_: ObjectType, msg_id: FsckMsgId, message: impl AsRef<[u8]>) -> i32 {
        if oid.is_some_and(|oid| self.skip_oids.contains(oid)) {
            return 0;
        }
        self.vreport(&FsckReport::Object { oid, type_ }, msg_id, message.as_ref())
    }

    /// `fsck_enable_object_names()`: without it, the other functions about names
    /// do nothing.
    pub fn enable_object_names(&mut self) {
        self.object_names.get_or_insert_default();
    }

    /// `fsck_get_object_name()`
    pub fn object_name(&self, oid: &ObjectId) -> Option<&[u8]> {
        self.object_names.as_ref()?.get(oid).map(Vec::as_slice)
    }

    /// `fsck_put_object_name()`: seeds initial names (e.g. from refnames), which
    /// are extended while walking trees etc. The first name is kept.
    pub fn put_object_name(&mut self, oid: &ObjectId, name: impl FnOnce() -> Vec<u8>) {
        if let Some(names) = &mut self.object_names {
            names.entry(*oid).or_insert_with(name);
        }
    }

    /// `fsck_describe_object()`: the object name combined with the
    /// human-readable one, if any.
    pub fn describe_object(&self, oid: &ObjectId) -> Vec<u8> {
        match self.object_name(oid) {
            Some(name) => xstrfmt!("{} ({})", oid, b(name)),
            None => xstrfmt!("{}", oid),
        }
    }

    /// `fsck_has_queued_checks()`: whether [`fsck_finish`] has anything to do.
    pub fn has_queued_checks(&self) -> bool {
        self.gitmodules_found != self.gitmodules_done || self.gitattributes_found != self.gitattributes_done
    }
}

impl FsckRefReporter for FsckOptions {
    fn verbose(&self) -> bool {
        self.verbose
    }

    fn report_ref(&mut self, path: &[u8], id: FsckMsgId, message: &[u8]) -> i32 {
        self.vreport(&FsckReport::Ref { path }, id, message)
    }
}

fn walk_tree(tree: TreeRef, options: &mut FsckOptions, walk: &mut FsckWalkFn<'_>) -> i32 {
    let repo = options.repo;
    if tree.parse(repo) != 0 {
        return -1;
    }
    let name = options.object_name(&tree.object.oid).map(<[u8]>::to_vec);
    let buffer = tree.buffer().unwrap_or_default();
    let Some(mut desc) = TreeDesc::new_gently(tree.object.oid.algo(), &buffer, 0) else { return -1 };
    let mut res = 0;
    while let Some(entry) = desc.next_entry_gently() {
        if s_isgitlink(entry.mode) {
            continue;
        }
        let type_ = match entry.mode & S_IFMT {
            S_IFDIR => ObjectType::Tree,
            S_IFREG | S_IFLNK => ObjectType::Blob,
            _ => {
                error!(
                    "in tree {}: entry {} has bad mode {:06o}",
                    b(&options.describe_object(&tree.object.oid)),
                    b(entry.path),
                    entry.mode
                );
                return -1;
            }
        };
        let obj = repo.lookup_object_by_type(&entry.oid, type_);
        if let (Some(name), true) = (&name, obj.is_some()) {
            let slash = if type_ == ObjectType::Tree { "/" } else { "" };
            options.put_object_name(&entry.oid, || xstrfmt!("{}{}{}", b(name), b(entry.path), slash));
        }
        let result = walk(obj, type_, options);
        if result < 0 {
            return result;
        }
        if res == 0 {
            res = result;
        }
    }
    res
}

/// Splits `<prefix>^` or `<prefix>~<generation>`; the generation is 0 if there is
/// none, e.g. for a non-first parent `HEAD^2`.
fn split_generation(name: &[u8]) -> (&[u8], i32) {
    if let Some(prefix) = name.strip_suffix(b"^") {
        return (prefix, 1);
    }
    let digits = name.iter().rev().take_while(|c| c.is_ascii_digit()).count();
    let (prefix, generation) = name.split_at(name.len() - digits);
    match prefix.strip_suffix(b"~") {
        Some(prefix) if digits > 0 => {
            let value = |n: i32, c: &u8| n.wrapping_mul(10).wrapping_add(i32::from(c - b'0'));
            (prefix, generation.iter().fold(0, value))
        }
        _ => (prefix, 0),
    }
}

fn walk_commit(commit: CommitRef, options: &mut FsckOptions, walk: &mut FsckWalkFn<'_>) -> i32 {
    let repo = options.repo;
    if commit.parse(repo) != 0 {
        return -1;
    }
    let name = options.object_name(&commit.object.oid).map(<[u8]>::to_vec);
    let tree = commit.tree(repo);
    if let (Some(name), Some(tree)) = (&name, tree) {
        options.put_object_name(&tree.object.oid, || xstrfmt!("{}:", b(name)));
    }
    let mut res = walk(tree.map(TreeRef::obj), ObjectType::Tree, options);
    if res < 0 {
        return res;
    }
    for (i, parent) in list_iter(commit.parents()).enumerate() {
        if let Some(name) = &name {
            options.put_object_name(&parent.object.oid, || match split_generation(name) {
                _ if i > 0 => xstrfmt!("{}^{}", b(name), i + 1),
                (prefix, generation) if generation > 0 => xstrfmt!("{}~{}", b(prefix), generation.wrapping_add(1)),
                _ => xstrfmt!("{}^", b(name)),
            });
        }
        let result = walk(Some(parent.obj()), ObjectType::Commit, options);
        if result < 0 {
            return result;
        }
        if res == 0 {
            res = result;
        }
    }
    res
}

fn walk_tag(tag: TagRef, options: &mut FsckOptions, walk: &mut FsckWalkFn<'_>) -> i32 {
    if tag.parse(options.repo) != 0 {
        return -1;
    }
    let tagged = tag.tagged();
    if let (Some(name), Some(tagged)) = (options.object_name(&tag.object.oid).map(<[u8]>::to_vec), tagged) {
        options.put_object_name(&tagged.oid, || name);
    }
    walk(tagged, ObjectType::Any, options)
}

/// Descends in all linked child objects. Returns
///     -1  error in processing the object
///     <0  return value of the callback, which lead to an abort
///     >0  return value of the first signaled error >0 (in the case of no other errors)
///     0   everything OK
pub fn fsck_walk(obj: Option<ObjectRef>, options: &mut FsckOptions, walk: &mut FsckWalkFn<'_>) -> i32 {
    let Some(obj) = obj else { return -1 };
    if obj.type_() == ObjectType::None {
        options.repo.parse_object(&obj.oid);
    }
    match obj.type_() {
        ObjectType::Blob => 0,
        ObjectType::Tree => walk_tree(obj.as_tree().expect("a tree"), options, walk),
        ObjectType::Commit => walk_commit(obj.as_commit().expect("a commit"), options, walk),
        ObjectType::Tag => walk_tag(obj.as_tag().expect("a tag"), options, walk),
        _ => error!("Unknown object type for {}", b(&options.describe_object(&obj.oid))),
    }
}

enum TreeOrder {
    Ordered,
    Unordered,
    HasDups,
}

fn is_less_than_slash(c: u8) -> bool {
    0 < c && c < b'/'
}

/// The entries in a tree are ordered in the _path_ order,
/// which means that a directory entry is ordered by adding
/// a slash to the end of it.
///
/// So a directory called "a" is ordered _after_ a file
/// called "a.c", because "a/" sorts after "a.c".
fn verify_ordered<'a>(
    mode1: u32,
    name1: &'a [u8],
    mode2: u32,
    name2: &[u8],
    candidates: &mut Vec<&'a [u8]>,
) -> TreeOrder {
    let len = name1.len().min(name2.len());
    match name1[..len].cmp(&name2[..len]) {
        std::cmp::Ordering::Less => return TreeOrder::Ordered,
        std::cmp::Ordering::Greater => return TreeOrder::Unordered,
        std::cmp::Ordering::Equal => {}
    }
    // Ok, the first <len> characters are the same.
    // Now we need to order the next one, but turn
    // a '\0' into a '/' for a directory entry.
    let next = |name: &[u8], mode| name.get(len).copied().unwrap_or(if s_isdir(mode) { b'/' } else { 0 });
    let (c1, c2) = (next(name1, mode1), next(name2, mode2));
    if name1.len() == name2.len() {
        // git-write-tree used to write out a nonsense tree that has
        // entries with the same name, one blob and one tree.  Make
        // sure we do not have duplicate entries.
        return TreeOrder::HasDups;
    }

    // There can be non-consecutive duplicates due to the implicitly
    // added slash, e.g.:
    //
    //   foo
    //   foo.bar
    //   foo.bar.baz
    //   foo.bar/
    //   foo/
    //
    // Record non-directory candidates (like "foo" and "foo.bar" in
    // the example) on a stack and check directory candidates (like
    // foo/" and "foo.bar/") against that stack.
    if c1 == 0 && is_less_than_slash(c2) {
        candidates.push(name1);
    } else if c2 == b'/' && is_less_than_slash(c1) {
        while let Some(f_name) = candidates.pop() {
            match name2.strip_prefix(f_name) {
                None => {}
                Some([]) => return TreeOrder::HasDups,
                Some(rest) if is_less_than_slash(rest[0]) => {
                    candidates.push(f_name);
                    break;
                }
                Some(_) => {}
            }
        }
    }
    if c1 < c2 { TreeOrder::Ordered } else { TreeOrder::Unordered }
}

fn fsck_tree(tree_oid: &ObjectId, buffer: &[u8], options: &mut FsckOptions) -> i32 {
    let report = |options: &FsckOptions, id, message| options.report(Some(tree_oid), ObjectType::Tree, id, message);
    let Some(mut desc) = TreeDesc::new_gently(tree_oid.algo(), buffer, TREE_DESC_RAW_MODES) else {
        return report(options, Msg::BadTree, "cannot be parsed as a tree");
    };
    let mut retval = 0;
    let (mut has_null_sha1, mut has_full_path, mut has_empty_name) = (false, false, false);
    let (mut has_dot, mut has_dotdot, mut has_dotgit) = (false, false, false);
    let (mut has_zero_pad, mut has_bad_modes, mut has_dup_entries) = (false, false, false);
    let (mut not_properly_sorted, mut has_large_name) = (false, false);
    let mut df_dup_candidates = Vec::new();
    let mut previous: Option<(u32, &[u8])> = None;

    while let Some(&entry) = desc.entry() {
        let (mode, name) = (entry.mode, entry.path);
        let is_link = mode & S_IFMT == S_IFLNK;

        has_null_sha1 |= entry.oid.is_null();
        has_full_path |= name.contains(&b'/');
        has_empty_name |= name.is_empty();
        has_dot |= name == b".";
        has_dotdot |= name == b"..";
        has_dotgit |= is_hfs_dotgit(name) || is_ntfs_dotgit(name);
        has_zero_pad |= desc.buffer()[0] == b'0';
        has_large_name |= name.len() > MAX_TREE_ENTRY_LEN.load(Relaxed);

        let gitmodules = |options: &mut FsckOptions| {
            if is_link {
                return report(options, Msg::GitmodulesSymlink, ".gitmodules is a symbolic link");
            }
            options.gitmodules_found.insert(entry.oid);
            0
        };
        if is_hfs_dotgitmodules(name) || is_ntfs_dotgitmodules(name) {
            retval += gitmodules(options);
        }
        if is_hfs_dotgitattributes(name) || is_ntfs_dotgitattributes(name) {
            if is_link {
                retval += report(options, Msg::GitattributesSymlink, ".gitattributes is a symlink");
            } else {
                options.gitattributes_found.insert(entry.oid);
            }
        }
        if is_link {
            if is_hfs_dotgitignore(name) || is_ntfs_dotgitignore(name) {
                retval += report(options, Msg::GitignoreSymlink, ".gitignore is a symlink");
            }
            if is_hfs_dotmailmap(name) || is_ntfs_dotmailmap(name) {
                retval += report(options, Msg::MailmapSymlink, ".mailmap is a symlink");
            }
        }
        for (i, _) in name.iter().enumerate().filter(|&(_, &c)| c == b'\\') {
            let rest = &name[i + 1..];
            has_dotgit |= is_ntfs_dotgit(rest);
            if is_ntfs_dotgitmodules(rest) {
                retval += gitmodules(options);
            }
        }

        if !desc.update_gently() {
            retval += report(options, Msg::BadTree, "cannot be parsed as a tree");
            break;
        }

        const REG_755: u32 = S_IFREG | 0o755;
        const REG_644: u32 = S_IFREG | 0o644;
        // This is nonstandard, but we had a few of these
        // early on when we honored the full set of mode
        // bits..
        const REG_664: u32 = S_IFREG | 0o664;
        match mode {
            REG_755 | REG_644 | S_IFLNK | S_IFDIR | S_IFGITLINK => {}
            REG_664 if !options.strict => {}
            _ => has_bad_modes = true,
        }

        if let Some((o_mode, o_name)) = previous {
            match verify_ordered(o_mode, o_name, mode, name, &mut df_dup_candidates) {
                TreeOrder::Unordered => not_properly_sorted = true,
                TreeOrder::HasDups => has_dup_entries = true,
                TreeOrder::Ordered => {}
            }
        }
        previous = Some((mode, name));
    }

    for (found, id, message) in [
        (has_null_sha1, Msg::NullSha1, "contains entries pointing to null sha1"),
        (has_full_path, Msg::FullPathname, "contains full pathnames"),
        (has_empty_name, Msg::EmptyName, "contains empty pathname"),
        (has_dot, Msg::HasDot, "contains '.'"),
        (has_dotdot, Msg::HasDotdot, "contains '..'"),
        (has_dotgit, Msg::HasDotgit, "contains '.git'"),
        (has_zero_pad, Msg::ZeroPaddedFilemode, "contains zero-padded file modes"),
        (has_bad_modes, Msg::BadFilemode, "contains bad file modes"),
        (has_dup_entries, Msg::DuplicateEntries, "contains duplicate file entries"),
        (not_properly_sorted, Msg::TreeNotSorted, "not properly sorted"),
        (has_large_name, Msg::LargePathname, "contains excessively large pathname"),
    ] {
        if found {
            retval += report(options, id, message);
        }
    }
    retval
}

/// The object whose text is being checked, for reports.
#[derive(Clone, Copy)]
struct Subject<'a> {
    options: &'a FsckOptions,
    oid: Option<&'a ObjectId>,
    type_: ObjectType,
}

impl Subject<'_> {
    fn report(&self, id: FsckMsgId, message: impl AsRef<[u8]>) -> i32 {
        self.options.report(self.oid, self.type_, id, message)
    }

    /// Confirms that the headers of a commit or tag object end in a reasonable
    /// way, either with the usual "\n\n" separator, or at least with a trailing
    /// newline on the final header line. The callers rely on every header line
    /// being terminated.
    fn verify_headers(&self, buffer: &[u8]) -> i32 {
        for (i, &c) in buffer.iter().enumerate() {
            if c == 0 {
                return self.report(Msg::NulInHeader, format!("unterminated header: NUL at offset {i}"));
            }
            if c == b'\n' && buffer.get(i + 1) == Some(&b'\n') {
                return 0;
            }
        }
        // We did not find double-LF that separates the header
        // and the body.  Not having a body is not a crime but
        // we do want to see the terminating LF for the last header
        // line.
        if buffer.last() == Some(&b'\n') {
            return 0;
        }
        self.report(Msg::UnterminatedHeader, "unterminated header")
    }

    /// Checks the rest of an "author", "committer" or "tagger" line, and moves on
    /// to the next one.
    fn fsck_ident(&self, buffer: &mut &[u8]) -> i32 {
        let Some(nl) = buffer.iter().position(|&c| c == b'\n') else {
            BUG!("verify_headers() should have made sure we have a newline");
        };
        let (line, rest) = buffer.split_at(nl + 1);
        *buffer = rest;

        // The newline at the end stops every search.
        let find = |from: usize, stop: &[u8]| from + line[from..].iter().position(|c| stop.contains(c)).unwrap_or(0);
        if line[0] == b'<' {
            return self
                .report(Msg::MissingNameBeforeEmail, "invalid author/committer line - missing space before email");
        }
        let mut p = find(0, b"\n><");
        match line[p] {
            b'\n' => return self.report(Msg::MissingEmail, "invalid author/committer line - missing email"),
            b'>' => return self.report(Msg::BadName, "invalid author/committer line - bad name"),
            _ => {} // end of name, beginning of email
        }
        if line[p - 1] != b' ' {
            return self
                .report(Msg::MissingSpaceBeforeEmail, "invalid author/committer line - missing space before email");
        }
        p = find(p + 1, b"<\n>");
        if line[p] != b'>' {
            return self.report(Msg::BadEmail, "invalid author/committer line - bad email");
        }
        p += 1;
        if line[p] != b' ' {
            return self
                .report(Msg::MissingSpaceBeforeDate, "invalid author/committer line - missing space before date");
        }
        p += 1;
        // Skip linear whitespace but not newlines, and then confirm that we
        // found a digit. We _could_ be even more strict here,
        // as we really expect only a single space, but since we have
        // traditionally allowed extra whitespace, we'll continue to do so.
        while matches!(line[p], b' ' | b'\t') {
            p += 1;
        }
        let bad_date = || self.report(Msg::BadDate, "invalid author/committer line - bad date");
        if !line[p].is_ascii_digit() {
            return bad_date();
        }
        if line[p] == b'0' && line[p + 1] != b' ' {
            return self.report(Msg::ZeroPaddedDate, "invalid author/committer line - zero-padded date");
        }
        let digits = line[p..].iter().take_while(|c| c.is_ascii_digit()).count();
        // Upstream has room for 23 digits; any number that does not fit is an
        // overflow.
        let timestamp = std::str::from_utf8(&line[p..p + digits]).ok().and_then(|s| s.parse::<Timestamp>().ok());
        if timestamp.is_none_or(date_overflows) {
            return self.report(Msg::BadDateOverflow, "invalid author/committer line - date causes integer overflow");
        }
        p += digits;
        if line[p] != b' ' {
            return bad_date();
        }
        match &line[p + 1..] {
            [b'+' | b'-', tz @ .., b'\n'] if tz.len() == 4 && tz.iter().all(u8::is_ascii_digit) => 0,
            _ => self.report(Msg::BadTimezone, "invalid author/committer line - bad time zone"),
        }
    }

    /// Checks the object name at the end of a header line, and moves on to the
    /// next line. An error means to stop.
    ///
    /// If a malformed name is configured to be ignored, upstream continues at an
    /// undefined place; this continues at the next line.
    fn object_name_line(&self, buffer: &mut &[u8], id: FsckMsgId, header: &str) -> Result<Option<ObjectId>, i32> {
        let parsed = parse_oid_hex(buffer, self.options.repo.hash_algo());
        if let Some((oid, [b'\n', rest @ ..])) = parsed {
            *buffer = rest;
            return Ok(Some(oid));
        }
        match self.report(id, format!("invalid '{header}' line format - bad sha1")) {
            0 => {}
            err => return Err(err),
        }
        *buffer = match parsed {
            Some((_, rest)) => rest.get(1..).unwrap_or_default(),
            None => next_line(buffer).unwrap_or_default(),
        };
        Ok(parsed.map(|(oid, _)| oid))
    }

    fn fsck_commit(&self, data: &[u8]) -> Result<(), i32> {
        // verify_headers() may have found the end of the headers, or there is
        // nothing to go on with.
        if self.verify_headers(data) != 0 {
            return Err(-1);
        }
        let check = |err| if err == 0 { Ok(()) } else { Err(err) };
        let mut buffer = data;
        if !skip_prefix(&mut buffer, b"tree ") {
            return Err(self.report(Msg::MissingTree, "invalid format - expected 'tree' line"));
        }
        self.object_name_line(&mut buffer, Msg::BadTreeSha1, "tree")?;
        while skip_prefix(&mut buffer, b"parent ") {
            self.object_name_line(&mut buffer, Msg::BadParentSha1, "parent")?;
        }
        let mut author_count = 0;
        while skip_prefix(&mut buffer, b"author ") {
            author_count += 1;
            check(self.fsck_ident(&mut buffer))?;
        }
        if author_count < 1 {
            check(self.report(Msg::MissingAuthor, "invalid format - expected 'author' line"))?;
        } else if author_count > 1 {
            check(self.report(Msg::MultipleAuthors, "invalid format - multiple 'author' lines"))?;
        }
        if !skip_prefix(&mut buffer, b"committer ") {
            return Err(self.report(Msg::MissingCommitter, "invalid format - expected 'committer' line"));
        }
        check(self.fsck_ident(&mut buffer))?;
        if data.contains(&0) {
            check(self.report(Msg::NulInCommit, "NUL byte in the commit object body"))?;
        }
        Ok(())
    }

    fn fsck_tag(&self, mut buffer: &[u8], tagged: &mut TaggedObject) -> Result<(), i32> {
        let check = |err| if err == 0 { Ok(()) } else { Err(err) };
        check(self.verify_headers(buffer))?;

        if !skip_prefix(&mut buffer, b"object ") {
            return Err(self.report(Msg::MissingObject, "invalid format - expected 'object' line"));
        }
        tagged.oid = self.object_name_line(&mut buffer, Msg::BadObjectSha1, "object")?;

        if !skip_prefix(&mut buffer, b"type ") {
            return Err(self.report(Msg::MissingTypeEntry, "invalid format - expected 'type' line"));
        }
        let Some(rest) = next_line(buffer) else {
            return Err(self.report(Msg::MissingType, "invalid format - unexpected end after 'type' line"));
        };
        tagged.type_ = ObjectType::from_name(&buffer[..buffer.len() - rest.len() - 1]);
        if tagged.type_.is_none() {
            check(self.report(Msg::BadType, "invalid 'type' value"))?;
        }
        buffer = rest;

        if !skip_prefix(&mut buffer, b"tag ") {
            return Err(self.report(Msg::MissingTagEntry, "invalid format - expected 'tag' line"));
        }
        let Some(rest) = next_line(buffer) else {
            return Err(self.report(Msg::MissingTag, "invalid format - unexpected end after 'type' line"));
        };
        let name = &buffer[..buffer.len() - rest.len() - 1];
        if !check_refname_format(&[b"refs/tags/", name].concat(), 0) {
            check(self.report(Msg::BadTagName, xstrfmt!("invalid 'tag' name: {}", b(name))))?;
        }
        buffer = rest;

        let mut ret = 0;
        if skip_prefix(&mut buffer, b"tagger ") {
            ret = self.fsck_ident(&mut buffer);
        } else {
            // early tags do not contain 'tagger' lines; warn only
            check(self.report(Msg::MissingTaggerEntry, "invalid format - expected 'tagger' line"))?;
        }

        if skip_prefix(&mut buffer, b"gpgsig ") || skip_prefix(&mut buffer, b"gpgsig-sha256 ") {
            let Some(rest) = next_line(buffer) else {
                let message = "invalid format - unexpected end after 'gpgsig' or 'gpgsig-sha256' line";
                return Err(self.report(Msg::BadGpgsig, message));
            };
            buffer = rest;
            while buffer.starts_with(b" ") {
                let Some(rest) = next_line(buffer) else {
                    let message = "invalid format - unexpected end in 'gpgsig' or 'gpgsig-sha256' continuation line";
                    return Err(self.report(Msg::BadHeaderContinuation, message));
                };
                buffer = rest;
            }
        }

        if !buffer.is_empty() && buffer[0] != b'\n' {
            // The verify_headers() check will allow
            // e.g. "[...]tagger <tagger>\nsome
            // garbage\n\nmessage" to pass, thinking "some
            // garbage" could be a custom header. E.g. "mktag"
            // doesn't want any unknown headers.
            ret = self.report(Msg::ExtraHeaderEntry, "invalid format - extra header(s) after 'tagger'");
        }
        check(ret)
    }
}

fn skip_prefix(buffer: &mut &[u8], prefix: &[u8]) -> bool {
    buffer.strip_prefix(prefix).inspect(|rest| *buffer = rest).is_some()
}

/// What follows the next newline, if there is one.
fn next_line(buffer: &[u8]) -> Option<&[u8]> {
    buffer.iter().position(|&c| c == b'\n').map(|nl| &buffer[nl + 1..])
}

/// What a tag points to, as far as it could be parsed.
#[derive(Clone, Copy, Default, Debug)]
pub struct TaggedObject {
    pub oid: Option<ObjectId>,
    pub type_: Option<ObjectType>,
}

/// Checks a tag, and passes info about it back to the caller. This is exposed
/// [`fsck_object`] internals for git-mktag(1).
pub fn fsck_tag_standalone(oid: Option<&ObjectId>, buffer: &[u8], options: &FsckOptions) -> (i32, TaggedObject) {
    let mut tagged = TaggedObject::default();
    let subject = Subject { options, oid, type_: ObjectType::Tag };
    let ret = subject.fsck_tag(buffer, &mut tagged).err().unwrap_or(0);
    (ret, tagged)
}

// The following belong to submodule-config.c and submodule.c.

fn is_xplatform_dir_sep(c: u8) -> bool {
    c == b'/' || c == b'\\'
}

/// `check_submodule_name()`
fn is_valid_submodule_name(name: &[u8]) -> bool {
    // Disallow empty names, and '..' as a path component. We want the name rules
    // to be consistent across platforms.
    !name.is_empty() && !name.split(|&c| is_xplatform_dir_sep(c)).any(|part| part == b"..")
}

/// `count_leading_dotdots()`: also returns what follows them.
fn count_leading_dotdots(mut url: &[u8]) -> (usize, &[u8]) {
    let mut result = 0;
    loop {
        match url {
            [b'.', b'.', c, rest @ ..] if is_xplatform_dir_sep(*c) => {
                result += 1;
                url = rest;
            }
            [b'.', c, rest @ ..] if is_xplatform_dir_sep(*c) => url = rest,
            _ => return (result, url),
        }
    }
}

/// `url_to_curl_url()`: the URL that a transport helper would pass to curl.
fn url_to_curl_url(url: &[u8]) -> Option<&[u8]> {
    // We don't need to check for case-aliases, "http.exe", and so
    // on because in the default configuration, is_transport_allowed
    // prevents URLs with those schemes from being cloned
    // automatically.
    [&b"http"[..], b"https", b"ftp", b"ftps"].into_iter().find_map(|scheme| {
        let rest = url.strip_prefix(scheme)?;
        rest.strip_prefix(b"::").or_else(|| rest.starts_with(b"://").then_some(url))
    })
}

/// `check_submodule_url()`
fn is_valid_submodule_url(url: &[u8]) -> bool {
    if looks_like_command_line_option(url) {
        return false;
    }
    let has_nl = |url: &[u8]| url_decode(url).iter().take_while(|&&c| c != 0).any(|&c| c == b'\n');
    let is_relative = matches!(url, [b'.', c, ..] | [b'.', b'.', c, ..] if is_xplatform_dir_sep(*c));
    if is_relative || url.starts_with(b"git://") {
        // This could be appended to an http URL and url-decoded;
        // check for malicious characters.
        if has_nl(url) {
            return false;
        }
        // URLs which escape their root via "../" can overwrite
        // the host field and previous components, resolving to
        // URLs like https::example.com/submodule.git and
        // https:///example.com/submodule.git that were
        // susceptible to CVE-2020-11008.
        let (count, next) = count_leading_dotdots(url);
        count == 0 || !matches!(next.first(), Some(b':' | b'/'))
    } else if let Some(curl_url) = url_to_curl_url(url) {
        url_normalize(curl_url).is_ok_and(|normalized| !has_nl(&normalized.url))
    } else {
        true
    }
}

/// Whether `parse_submodule_update_type()` returns `SM_UPDATE_COMMAND`.
fn is_submodule_update_command(value: &[u8]) -> bool {
    value.starts_with(b"!")
}

fn fsck_gitmodules(subject: &Subject<'_>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let Some((Some(name), key)) = parse_config_key(var, b"submodule") else { return 0 };
    let mut ret = 0;
    if !is_valid_submodule_name(name) {
        ret |= subject.report(Msg::GitmodulesName, xstrfmt!("disallowed submodule name: {}", b(name)));
    }
    let Some(value) = value else { return ret };
    ret | match key {
        b"url" if !is_valid_submodule_url(value) => {
            subject.report(Msg::GitmodulesUrl, xstrfmt!("disallowed submodule url: {}", b(value)))
        }
        b"path" if looks_like_command_line_option(value) => {
            subject.report(Msg::GitmodulesPath, xstrfmt!("disallowed submodule path: {}", b(value)))
        }
        b"update" if is_submodule_update_command(value) => {
            subject.report(Msg::GitmodulesUpdate, xstrfmt!("disallowed submodule update setting: {}", b(value)))
        }
        _ => 0,
    }
}

fn fsck_blob(oid: &ObjectId, buf: Option<&[u8]>, options: &mut FsckOptions) -> i32 {
    if options.skip_oids.contains(oid) {
        return 0;
    }
    let mut ret = 0;
    // A missing buffer is a sign that the caller found the
    // blob too gigantic to load into memory. Let's just consider
    // that an error.
    if options.gitmodules_found.contains(oid) {
        options.gitmodules_done.insert(*oid);
        let subject = Subject { options, oid: Some(oid), type_: ObjectType::Blob };
        let Some(buf) = buf else {
            return subject.report(Msg::GitmodulesLarge, ".gitmodules too large to parse");
        };
        let config_opts = ParseOptions { error_action: Some(ConfigErrorAction::Silent), ..Default::default() };
        let mut check = |var: &[u8], value: Option<&[u8]>, _: &KeyValueInfo| {
            ret |= fsck_gitmodules(&subject, var, value);
            0
        };
        if git_config_from_mem(&mut check, ConfigOrigin::Blob, b".gitmodules", buf, ConfigScope::Unknown, config_opts)
            != 0
        {
            ret |= subject.report(Msg::GitmodulesParse, "could not parse gitmodules blob");
        }
    }

    if options.gitattributes_found.contains(oid) {
        options.gitattributes_done.insert(*oid);
        let subject = Subject { options, oid: Some(oid), type_: ObjectType::Blob };
        let Some(buf) = buf.filter(|buf| buf.len() <= ATTR_MAX_FILE_SIZE) else {
            return subject.report(Msg::GitattributesLarge, ".gitattributes too large to parse");
        };
        let text = buf.split(|&c| c == 0).next().unwrap_or_default();
        if text.split(|&c| c == b'\n').any(|line| line.len() >= ATTR_MAX_LINE_LENGTH) {
            ret |= subject.report(Msg::GitattributesLineLength, ".gitattributes has too long lines to parse");
        }
    }
    ret
}

/// Blob objects may pass no data, which indicates they are too large
/// to fit in memory. All other types must pass a real buffer.
pub fn fsck_object(obj: ObjectRef, data: Option<&[u8]>, options: &mut FsckOptions) -> i32 {
    fsck_buffer(&obj.oid, obj.type_(), data, options)
}

/// Same as [`fsck_object`], but for when the caller doesn't have an object.
pub fn fsck_buffer(oid: &ObjectId, type_: ObjectType, data: Option<&[u8]>, options: &mut FsckOptions) -> i32 {
    if type_ == ObjectType::Blob {
        return fsck_blob(oid, data, options);
    }
    let buffer = || data.unwrap_or_else(|| BUG!("only blobs can be checked without their contents"));
    let subject = Subject { options, oid: Some(oid), type_ };
    match type_ {
        ObjectType::Tree => fsck_tree(oid, buffer(), options),
        ObjectType::Commit => subject.fsck_commit(buffer()).err().unwrap_or(0),
        ObjectType::Tag => fsck_tag_standalone(Some(oid), buffer(), options).0,
        _ => subject.report(Msg::UnknownType, format!("unknown type '{}' (internal fsck error)", type_ as u8)),
    }
}

fn object_of<'a>(report: &FsckReport<'a>) -> &'a ObjectId {
    match report {
        FsckReport::Object { oid: Some(oid), .. } => oid,
        _ => BUG!("not a report about an object with a name"),
    }
}

pub fn fsck_objects_error_function(
    o: &FsckOptions,
    report: &FsckReport<'_>,
    msg_type: FsckMsgType,
    _msg_id: FsckMsgId,
    message: &[u8],
) -> i32 {
    let object = o.describe_object(object_of(report));
    if msg_type == FsckMsgType::Warn {
        warning!("object {}: {}", b(&object), b(message));
        return 0;
    }
    error!("object {}: {}", b(&object), b(message));
    1
}

pub fn fsck_refs_error_function(
    _options: &FsckOptions,
    report: &FsckReport<'_>,
    msg_type: FsckMsgType,
    _msg_id: FsckMsgId,
    message: &[u8],
) -> i32 {
    let FsckReport::Ref { path } = report else { BUG!("not a report about a reference") };
    if msg_type == FsckMsgType::Warn {
        warning!("{}: {}", b(path), b(message));
        return 0;
    }
    error!("{}: {}", b(path), b(message))
}

/// Prints the names of missing `.gitmodules` blobs, and otherwise is like
/// [`fsck_objects_error_function`].
pub fn fsck_objects_error_cb_print_missing_gitmodules(
    o: &FsckOptions,
    report: &FsckReport<'_>,
    msg_type: FsckMsgType,
    msg_id: FsckMsgId,
    message: &[u8],
) -> i32 {
    if msg_id == Msg::GitmodulesMissing {
        crate::stdio::puts(object_of(report).to_string().as_bytes());
        return 0;
    }
    fsck_objects_error_function(o, report, msg_type, msg_id, message)
}

/// Unlike upstream, which follows its hash table, checks the blobs in the order
/// of their names.
fn fsck_blobs(
    options: &mut FsckOptions,
    sets: fn(&mut FsckOptions) -> (&mut OidSet, &mut OidSet),
    msg_missing: FsckMsgId,
    msg_type: FsckMsgId,
    blob_type: &str,
) -> i32 {
    let mut ret = 0;
    let (found, done) = sets(options);
    let mut oids: Vec<ObjectId> = found.difference(done).copied().collect();
    oids.sort();
    for oid in &oids {
        ret |= match options.repo.objects().read_object(oid) {
            None if is_promisor_object(options.repo, oid) => 0,
            None => {
                let message = format!("unable to read {blob_type} blob");
                options.report(Some(oid), ObjectType::Blob, msg_missing, message)
            }
            Some((ObjectType::Blob, buf)) => fsck_blob(oid, Some(&buf), options),
            Some((type_, _)) => options.report(Some(oid), type_, msg_type, format!("non-blob found at {blob_type}")),
        };
    }
    let (found, done) = sets(options);
    found.clear();
    done.clear();
    ret
}

/// Some fsck checks are context-dependent, and may end up queued; run this
/// after completing all [`fsck_object`] calls in order to resolve any remaining
/// checks.
pub fn fsck_finish(options: &mut FsckOptions) -> i32 {
    fsck_blobs(
        options,
        |o| (&mut o.gitmodules_found, &mut o.gitmodules_done),
        Msg::GitmodulesMissing,
        Msg::GitmodulesBlob,
        ".gitmodules",
    ) | fsck_blobs(
        options,
        |o| (&mut o.gitattributes_found, &mut o.gitattributes_done),
        Msg::GitattributesMissing,
        Msg::GitattributesBlob,
        ".gitattributes",
    )
}

/// Configuration callback for use by fsck-y tools that want to support
/// `fsck.<msg>`, `fsck.skipList` etc.
pub fn git_fsck_config(options: &mut FsckOptions, var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    if var == b"fsck.skiplist" {
        let mut path = None;
        if git_config_pathname(&mut path, var, value) != 0 {
            return -1;
        }
        if let Some(path) = path {
            options.set_msg_types(&[b"skiplist=", &path[..]].concat());
        }
        return 0;
    }
    if let Some(msg_id) = var.strip_prefix(b"fsck.") {
        let Some(value) = value else { return config_error_nonbool(var) };
        options.set_msg_type(msg_id, value);
        return 0;
    }
    git_default_config(var, value, kvi)
}
