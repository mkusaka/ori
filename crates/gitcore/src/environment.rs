//! Process-wide configuration values. Ported from environment.c.

use crate::config::*;
use crate::parse::{git_env_bool, git_parse_maybe_bool_text};
use crate::repository::{Repository, the_repository};
use crate::usage::b;
use crate::wrapper::getenv;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

pub const LOCAL_REPO_ENV: [&str; 15] = [
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// A global that upstream declares as a plain C variable.
macro_rules! global {
    ($name:ident, $atomic:ident, $ty:ty) => {
        pub struct $name($atomic);
        impl $name {
            pub const fn new(v: $ty) -> $name {
                $name($atomic::new(v))
            }
            pub fn get(&self) -> $ty {
                self.0.load(Relaxed)
            }
            pub fn set(&self, v: $ty) {
                self.0.store(v, Relaxed);
            }
        }
    };
}
global!(Flag, AtomicBool, bool);
global!(Int, AtomicI32, i32);
global!(Uint, AtomicU32, u32);
global!(Ulong, AtomicU64, u64);

/// A string-valued global.
pub struct Text(Mutex<Option<Vec<u8>>>);
impl Text {
    pub const fn new() -> Text {
        Text(Mutex::new(None))
    }
    pub fn get(&self) -> Option<Vec<u8>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn set(&self, v: Option<Vec<u8>>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }
}
impl Default for Text {
    fn default() -> Text {
        Text::new()
    }
}

pub static MINIMUM_ABBREV: Int = Int::new(4);
/// -1 means automatic.
pub static DEFAULT_ABBREV: Int = Int::new(-1);
pub static ASSUME_UNCHANGED: Flag = Flag::new(false);
pub static GIT_COMMIT_ENCODING: Text = Text::new();
pub static GIT_LOG_OUTPUT_ENCODING: Text = Text::new();
/// -1 means unset.
pub static FSYNC_OBJECT_FILES: Int = Int::new(-1);
pub static USE_FSYNC: Int = Int::new(-1);
pub static FSYNC_METHOD: Int =
    Int::new(if cfg!(target_os = "macos") { FSYNC_METHOD_WRITEOUT_ONLY } else { FSYNC_METHOD_FSYNC });
pub static FSYNC_COMPONENTS: Uint = Uint::new(FSYNC_COMPONENTS_DEFAULT);
pub static AUTO_CRLF: Int = Int::new(AUTO_CRLF_FALSE);
pub static CORE_EOL: Int = Int::new(EOL_UNSET);
pub static GLOBAL_CONV_FLAGS_EOL: Uint = Uint::new(CONV_EOL_RNDTRP_WARN);
pub static CHECK_ROUNDTRIP_ENCODING: Text = Text::new();
pub static GRAFTS_KEEP_TRUE_PARENTS: Flag = Flag::new(false);
pub static PACK_SIZE_LIMIT_CFG: Ulong = Ulong::new(0);
static COMMENT_LINE_STR: Text = Text::new();
pub static AUTO_COMMENT_LINE_CHAR: Flag = Flag::new(false);
pub static WARN_ON_AUTO_COMMENT_CHAR: Flag = Flag::new(false);
pub static PAGER_USE_COLOR: Flag = Flag::new(true);
pub static GIT_ATTR_TREE: Text = Text::new();
static PACK_COMPRESSION_SEEN: Flag = Flag::new(false);
static ZLIB_COMPRESSION_SEEN: Flag = Flag::new(false);

pub const FSYNC_METHOD_FSYNC: i32 = 0;
pub const FSYNC_METHOD_WRITEOUT_ONLY: i32 = 1;
pub const FSYNC_METHOD_BATCH: i32 = 2;

pub const FSYNC_COMPONENT_NONE: u32 = 0;
pub const FSYNC_COMPONENT_LOOSE_OBJECT: u32 = 1 << 0;
pub const FSYNC_COMPONENT_PACK: u32 = 1 << 1;
pub const FSYNC_COMPONENT_PACK_METADATA: u32 = 1 << 2;
pub const FSYNC_COMPONENT_COMMIT_GRAPH: u32 = 1 << 3;
pub const FSYNC_COMPONENT_INDEX: u32 = 1 << 4;
pub const FSYNC_COMPONENT_REFERENCE: u32 = 1 << 5;
pub const FSYNC_COMPONENT_OBJECT_MAP: u32 = 1 << 6;
const FSYNC_COMPONENTS_OBJECTS: u32 = FSYNC_COMPONENT_LOOSE_OBJECT | FSYNC_COMPONENT_PACK;
const FSYNC_COMPONENTS_DERIVED_METADATA: u32 = FSYNC_COMPONENT_PACK_METADATA | FSYNC_COMPONENT_COMMIT_GRAPH;
pub const FSYNC_COMPONENTS_DEFAULT: u32 = FSYNC_COMPONENT_PACK | FSYNC_COMPONENTS_DERIVED_METADATA;
const FSYNC_COMPONENTS_PLATFORM_DEFAULT: u32 = FSYNC_COMPONENTS_DEFAULT;
const FSYNC_COMPONENTS_COMMITTED: u32 = FSYNC_COMPONENTS_OBJECTS | FSYNC_COMPONENT_REFERENCE;
const FSYNC_COMPONENTS_ADDED: u32 = FSYNC_COMPONENTS_COMMITTED | FSYNC_COMPONENT_INDEX;
const FSYNC_COMPONENTS_ALL: u32 = (1 << 7) - 1;

pub const AUTO_CRLF_FALSE: i32 = 0;
pub const AUTO_CRLF_TRUE: i32 = 1;
pub const AUTO_CRLF_INPUT: i32 = -1;

pub const EOL_UNSET: i32 = 0;
pub const EOL_CRLF: i32 = 1;
pub const EOL_LF: i32 = 2;
pub const EOL_NATIVE: i32 = EOL_LF;

pub const CONV_EOL_RNDTRP_DIE: u32 = 1 << 0;
pub const CONV_EOL_RNDTRP_WARN: u32 = 1 << 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PushDefault {
    Nothing,
    Matching,
    Simple,
    Upstream,
    Current,
    #[default]
    Unspecified,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RebaseSetup {
    #[default]
    Never,
    Local,
    Remote,
    Always,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BranchTrack {
    Unspecified,
    Never,
    Remote,
    Always,
    Explicit,
    Override,
    Inherit,
    Simple,
}

pub const Z_DEFAULT_COMPRESSION: i32 = -1;
pub const Z_BEST_SPEED: i32 = 1;
pub const Z_BEST_COMPRESSION: i32 = 9;

/// `struct repo_config_values`; only meaningful for `the_repository()`.
pub struct RepoConfigValues {
    pub attributes_file: RefCell<Option<Vec<u8>>>,
    pub excludes_file: RefCell<Option<Vec<u8>>>,
    pub editor_program: RefCell<Option<Vec<u8>>>,
    pub pager_program: RefCell<Option<Vec<u8>>>,
    pub askpass_program: RefCell<Option<Vec<u8>>>,
    pub apply_default_whitespace: RefCell<Option<Vec<u8>>>,
    pub apply_default_ignorewhitespace: RefCell<Option<Vec<u8>>>,
    pub push_default: Cell<PushDefault>,
    pub autorebase: Cell<RebaseSetup>,
    /// `core.createObject=rename`.
    pub object_creation_uses_renames: Cell<bool>,
    pub apply_sparse_checkout: Cell<bool>,
    pub trust_ctime: Cell<bool>,
    pub check_stat: Cell<bool>,
    pub zlib_compression_level: Cell<i32>,
    pub pack_compression_level: Cell<i32>,
    /// `None` until probed.
    pub precomposed_unicode: Cell<Option<bool>>,
    pub core_sparse_checkout_cone: Cell<bool>,
    pub warn_on_object_refname_ambiguity: Cell<bool>,
    pub protect_hfs: Cell<bool>,
    pub protect_ntfs: Cell<bool>,
    pub ignore_case: Cell<bool>,
    pub trust_executable_bit: Cell<bool>,
    pub has_symlinks: Cell<bool>,
    pub use_nanosec: Cell<bool>,
    pub max_ce_namelen: Cell<u32>,
    pub sparse_expect_files_outside_of_patterns: Cell<bool>,
    pub branch_track: Cell<BranchTrack>,
}

const PROTECT_HFS_DEFAULT: bool = cfg!(target_os = "macos");
const PROTECT_NTFS_DEFAULT: bool = true;

impl Default for RepoConfigValues {
    fn default() -> RepoConfigValues {
        RepoConfigValues {
            attributes_file: RefCell::default(),
            excludes_file: RefCell::default(),
            editor_program: RefCell::default(),
            pager_program: RefCell::default(),
            askpass_program: RefCell::default(),
            apply_default_whitespace: RefCell::default(),
            apply_default_ignorewhitespace: RefCell::default(),
            push_default: Cell::default(),
            autorebase: Cell::default(),
            object_creation_uses_renames: Cell::new(false),
            apply_sparse_checkout: Cell::new(false),
            trust_ctime: Cell::new(true),
            check_stat: Cell::new(true),
            zlib_compression_level: Cell::new(Z_BEST_SPEED),
            pack_compression_level: Cell::new(Z_DEFAULT_COMPRESSION),
            precomposed_unicode: Cell::new(None),
            core_sparse_checkout_cone: Cell::new(false),
            warn_on_object_refname_ambiguity: Cell::new(true),
            protect_hfs: Cell::new(PROTECT_HFS_DEFAULT),
            protect_ntfs: Cell::new(PROTECT_NTFS_DEFAULT),
            ignore_case: Cell::new(false),
            trust_executable_bit: Cell::new(true),
            has_symlinks: Cell::new(true),
            use_nanosec: Cell::new(false),
            max_ce_namelen: Cell::new(i32::MAX as u32 / 2 - 1024),
            sparse_expect_files_outside_of_patterns: Cell::new(false),
            branch_track: Cell::new(BranchTrack::Remote),
        }
    }
}

impl RepoConfigValues {
    pub(crate) fn reset(&self) {
        let fresh = RepoConfigValues::default();
        macro_rules! copy {
            ($($f:ident)*) => { $(self.$f.swap(&fresh.$f);)* };
        }
        copy!(attributes_file excludes_file editor_program pager_program askpass_program
            apply_default_whitespace apply_default_ignorewhitespace push_default autorebase
            object_creation_uses_renames apply_sparse_checkout trust_ctime check_stat
            zlib_compression_level pack_compression_level precomposed_unicode
            core_sparse_checkout_cone warn_on_object_refname_ambiguity protect_hfs protect_ntfs
            ignore_case trust_executable_bit has_symlinks use_nanosec max_ce_namelen
            sparse_expect_files_outside_of_patterns branch_track);
    }
}

impl Repository {
    /// `repo_config_values()`.
    pub fn cfg(&self) -> &RepoConfigValues {
        if !self.is_the_repository() {
            BUG!("trying to read config from wrong repository instance");
        }
        if !self.is_initialized() {
            BUG!("config values from uninitialized repository");
        }
        &self.config_values
    }

    pub fn protect_ntfs(&self) -> bool {
        if self.is_initialized() { self.cfg().protect_ntfs.get() } else { PROTECT_NTFS_DEFAULT }
    }

    pub fn protect_hfs(&self) -> bool {
        if self.is_initialized() { self.cfg().protect_hfs.get() } else { PROTECT_HFS_DEFAULT }
    }

    pub fn ignore_case(&self) -> bool {
        self.is_initialized() && self.cfg().ignore_case.get()
    }

    pub fn trust_executable_bit(&self) -> bool {
        !self.is_initialized() || self.cfg().trust_executable_bit.get()
    }

    pub fn has_symlinks(&self) -> bool {
        !self.is_initialized() || self.cfg().has_symlinks.get()
    }

    pub fn excludes_file(&self) -> Option<Vec<u8>> {
        let mut f = self.cfg().excludes_file.borrow_mut();
        if f.is_none() {
            *f = crate::path::xdg_config_home("ignore");
        }
        f.clone()
    }
}

/// `fspathcmp()` and friends honour `core.ignoreCase`. Ported from dir.c.
pub fn fspatheq(a: &[u8], b: &[u8]) -> bool {
    if the_repository().ignore_case() { a.eq_ignore_ascii_case(b) } else { a == b }
}

pub fn fspathcmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    if the_repository().ignore_case() {
        a.iter().map(u8::to_ascii_lowercase).cmp(b.iter().map(u8::to_ascii_lowercase))
    } else {
        a.cmp(b)
    }
}

pub fn fspathncmp(a: &[u8], b: &[u8], count: usize) -> std::cmp::Ordering {
    fspathcmp(&a[..a.len().min(count)], &b[..b.len().min(count)])
}

/// `comment_line_str`.
pub fn comment_line_str() -> Vec<u8> {
    COMMENT_LINE_STR.get().unwrap_or_else(|| b"#".to_vec())
}

pub fn set_comment_line_str(s: Option<&[u8]>) {
    COMMENT_LINE_STR.set(s.map(<[u8]>::to_vec));
}

pub fn get_git_namespace() -> &'static [u8] {
    static NAMESPACE: OnceLock<Vec<u8>> = OnceLock::new();
    NAMESPACE.get_or_init(|| {
        let raw = getenv("GIT_NAMESPACE").unwrap_or_default();
        if raw.is_empty() {
            return raw;
        }
        let mut buf = Vec::new();
        for part in raw.split(|&c| c == b'/').filter(|p| !p.is_empty()) {
            addf!(&mut buf, "refs/namespaces/{}/", b(part));
        }
        crate::strbuf::trim_trailing_dir_sep(&mut buf);
        if !crate::refs::check_refname_format(&buf, 0) {
            die!("bad git namespace path \"{}\"", b(&raw));
        }
        buf.push(b'/');
        buf
    })
}

pub fn strip_namespace(namespaced_ref: &[u8]) -> Option<&[u8]> {
    namespaced_ref.strip_prefix(get_git_namespace())
}

pub fn get_commit_output_encoding() -> Vec<u8> {
    GIT_COMMIT_ENCODING.get().unwrap_or_else(|| b"UTF-8".to_vec())
}

pub fn get_log_output_encoding() -> Vec<u8> {
    GIT_LOG_OUTPUT_ENCODING.get().unwrap_or_else(get_commit_output_encoding)
}

pub fn use_optional_locks() -> bool {
    git_env_bool("GIT_OPTIONAL_LOCKS", true)
}

pub fn print_sha1_ellipsis() -> bool {
    static CACHED: OnceLock<bool> = OnceLock::new();
    *CACHED.get_or_init(|| getenv("GIT_PRINT_SHA1_ELLIPSIS").is_some_and(|v| v.eq_ignore_ascii_case(b"yes")))
}

fn parse_fsync_components(var: &[u8], value: &[u8]) -> u32 {
    const NAMES: [(&str, u32); 11] = [
        ("loose-object", FSYNC_COMPONENT_LOOSE_OBJECT),
        ("pack", FSYNC_COMPONENT_PACK),
        ("pack-metadata", FSYNC_COMPONENT_PACK_METADATA),
        ("commit-graph", FSYNC_COMPONENT_COMMIT_GRAPH),
        ("index", FSYNC_COMPONENT_INDEX),
        ("objects", FSYNC_COMPONENTS_OBJECTS),
        ("reference", FSYNC_COMPONENT_REFERENCE),
        ("derived-metadata", FSYNC_COMPONENTS_DERIVED_METADATA),
        ("committed", FSYNC_COMPONENTS_COMMITTED),
        ("added", FSYNC_COMPONENTS_ADDED),
        ("all", FSYNC_COMPONENTS_ALL),
    ];
    let mut current = FSYNC_COMPONENTS_PLATFORM_DEFAULT;
    let (mut positive, mut negative) = (0, 0);
    let mut string = value;
    loop {
        let blanks = string.iter().take_while(|c| b", \t\n\r".contains(c)).count();
        string = &string[blanks..];
        let end = string.iter().position(|&c| c == b',').unwrap_or(string.len());
        let mut name = &string[..end];
        // As upstream, "none" only counts at the end of the list.
        if string == b"none" {
            current = FSYNC_COMPONENT_NONE;
            string = &string[end..];
            continue;
        }
        let negated = name.first() == Some(&b'-');
        if negated {
            name = &name[1..];
            if name.is_empty() {
                warning!("invalid value for variable {}", b(var));
            }
        }
        if name.is_empty() {
            break;
        }
        let mut found = false;
        // Prefixes match, too; upstream compares only `len` bytes.
        for (_, bits) in NAMES.iter().filter(|(n, _)| n.as_bytes().starts_with(name)) {
            found = true;
            *(if negated { &mut negative } else { &mut positive }) |= bits;
        }
        if !found {
            warning!("ignoring unknown core.fsync component '{}'", b(name));
        }
        string = &string[end..];
    }
    (current & !negative) | positive
}

fn bad_zlib_level(level: i32) -> ! {
    die!("bad zlib compression level {}", level)
}

fn compression_level(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo, bad: fn(i32) -> !) -> i32 {
    let level = git_config_int(var, value, kvi);
    if level == -1 {
        return Z_DEFAULT_COMPRESSION;
    }
    if !(0..=Z_BEST_COMPRESSION).contains(&level) {
        bad(level);
    }
    level
}

fn set_text(dest: &Text, var: &[u8], value: Option<&[u8]>) -> i32 {
    let mut v = None;
    let ret = git_config_string(&mut v, var, value);
    dest.set(v);
    ret
}

fn set_string(dest: &RefCell<Option<Vec<u8>>>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let mut v = None;
    let ret = git_config_string(&mut v, var, value);
    *dest.borrow_mut() = v;
    ret
}

fn set_pathname(dest: &RefCell<Option<Vec<u8>>>, var: &[u8], value: Option<&[u8]>) -> i32 {
    let mut v = None;
    let ret = git_config_pathname(&mut v, var, value);
    *dest.borrow_mut() = v;
    ret
}

pub fn git_default_core_config(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    let repo = the_repository();
    let cfg = repo.cfg();
    let flag = || git_config_bool(var, value);
    match var {
        b"core.filemode" => cfg.trust_executable_bit.set(flag()),
        b"core.trustctime" => cfg.trust_ctime.set(flag()),
        b"core.checkstat" => {
            let Some(v) = value else { return config_error_nonbool(var) };
            if v.eq_ignore_ascii_case(b"default") {
                cfg.check_stat.set(true);
            } else if v.eq_ignore_ascii_case(b"minimal") {
                cfg.check_stat.set(false);
            } else {
                return error!("invalid value for '{}': '{}'", b(var), b(v));
            }
        }
        b"core.quotepath" => crate::quote::QUOTE_PATH_FULLY.store(flag(), Relaxed),
        b"core.symlinks" => cfg.has_symlinks.set(flag()),
        b"core.ignorecase" => cfg.ignore_case.set(flag()),
        b"core.attributesfile" => return set_pathname(&cfg.attributes_file, var, value),
        b"core.bare" => repo.bare_cfg.set(Some(flag())),
        b"core.ignorestat" => ASSUME_UNCHANGED.set(flag()),
        b"core.abbrev" => {
            let Some(v) = value else { return config_error_nonbool(var) };
            if v.eq_ignore_ascii_case(b"auto") {
                DEFAULT_ABBREV.set(-1);
            } else if git_parse_maybe_bool_text(value) == Some(false) {
                DEFAULT_ABBREV.set(crate::hash::MAX_HEXSZ as i32);
            } else {
                let abbrev = git_config_int(var, value, kvi);
                if abbrev < MINIMUM_ABBREV.get() {
                    return error!("abbrev length out of range: {}", abbrev);
                }
                DEFAULT_ABBREV.set(abbrev);
            }
        }
        b"core.disambiguate" => return crate::object_name::set_disambiguate_hint_config(var, value),
        b"core.loosecompression" => {
            cfg.zlib_compression_level.set(compression_level(var, value, kvi, bad_zlib_level));
            ZLIB_COMPRESSION_SEEN.set(true);
        }
        b"core.compression" => {
            let level = compression_level(var, value, kvi, bad_zlib_level);
            if !ZLIB_COMPRESSION_SEEN.get() {
                cfg.zlib_compression_level.set(level);
            }
            if !PACK_COMPRESSION_SEEN.get() {
                cfg.pack_compression_level.set(level);
            }
        }
        b"core.autocrlf" => {
            if value.is_some_and(|v| v.eq_ignore_ascii_case(b"input")) {
                AUTO_CRLF.set(AUTO_CRLF_INPUT);
            } else {
                AUTO_CRLF.set(if flag() { AUTO_CRLF_TRUE } else { AUTO_CRLF_FALSE });
            }
        }
        b"core.safecrlf" => {
            GLOBAL_CONV_FLAGS_EOL.set(if value.is_some_and(|v| v.eq_ignore_ascii_case(b"warn")) {
                CONV_EOL_RNDTRP_WARN
            } else if flag() {
                CONV_EOL_RNDTRP_DIE
            } else {
                0
            });
        }
        b"core.eol" => CORE_EOL.set(match value.map(<[u8]>::to_ascii_lowercase).as_deref() {
            Some(b"lf") => EOL_LF,
            Some(b"crlf") => EOL_CRLF,
            Some(b"native") => EOL_NATIVE,
            _ => EOL_UNSET,
        }),
        b"core.checkroundtripencoding" => return set_text(&CHECK_ROUNDTRIP_ENCODING, var, value),
        b"core.editor" => return set_string(&cfg.editor_program, var, value),
        b"core.commentchar" | b"core.commentstring" => {
            let Some(v) = value else { return config_error_nonbool(var) };
            if v.eq_ignore_ascii_case(b"auto") {
                AUTO_COMMENT_LINE_CHAR.set(true);
                set_comment_line_str(None);
            } else if v.is_empty() {
                return error!("{} must have at least one character", b(var));
            } else {
                if v.contains(&b'\n') {
                    return error!("{} cannot contain newline", b(var));
                }
                set_comment_line_str(Some(v));
                AUTO_COMMENT_LINE_CHAR.set(false);
            }
        }
        b"core.askpass" => return set_string(&cfg.askpass_program, var, value),
        b"core.excludesfile" => return set_pathname(&cfg.excludes_file, var, value),
        b"core.whitespace" => {
            let Some(v) = value else { return config_error_nonbool(var) };
            crate::ws::set_whitespace_rule_cfg(crate::ws::parse_whitespace_rule(v));
        }
        b"core.fsync" => {
            let Some(v) = value else { return config_error_nonbool(var) };
            FSYNC_COMPONENTS.set(parse_fsync_components(var, v));
        }
        b"core.fsyncmethod" => {
            let Some(v) = value else { return config_error_nonbool(var) };
            match v {
                b"fsync" => FSYNC_METHOD.set(FSYNC_METHOD_FSYNC),
                b"writeout-only" => FSYNC_METHOD.set(FSYNC_METHOD_WRITEOUT_ONLY),
                b"batch" => FSYNC_METHOD.set(FSYNC_METHOD_BATCH),
                _ => warning!("ignoring unknown core.fsyncMethod value '{}'", b(v)),
            }
        }
        b"core.fsyncobjectfiles" => {
            if FSYNC_OBJECT_FILES.get() < 0 {
                warning!("core.fsyncObjectFiles is deprecated; use core.fsync instead");
            }
            FSYNC_OBJECT_FILES.set(i32::from(flag()));
        }
        b"core.lockfilepid" => crate::lockfile::LOCKFILE_PID_ENABLED.store(flag(), Relaxed),
        b"core.createobject" => {
            let Some(v) = value else { return config_error_nonbool(var) };
            match v {
                b"rename" => cfg.object_creation_uses_renames.set(true),
                b"link" => cfg.object_creation_uses_renames.set(false),
                _ => die!("invalid mode for object creation: {}", b(v)),
            }
        }
        b"core.sparsecheckout" => cfg.apply_sparse_checkout.set(flag()),
        b"core.sparsecheckoutcone" => cfg.core_sparse_checkout_cone.set(flag()),
        b"core.precomposeunicode" => cfg.precomposed_unicode.set(Some(flag())),
        b"core.protecthfs" => cfg.protect_hfs.set(flag()),
        b"core.protectntfs" => cfg.protect_ntfs.set(flag()),
        b"core.usenanosec" => cfg.use_nanosec.set(flag()),
        _ => {}
    }
    0
}

fn git_default_branch_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    let cfg = the_repository().cfg();
    match var {
        b"branch.autosetupmerge" => cfg.branch_track.set(match value {
            Some(b"always") => BranchTrack::Always,
            Some(b"inherit") => BranchTrack::Inherit,
            Some(b"simple") => BranchTrack::Simple,
            _ if git_config_bool(var, value) => BranchTrack::Remote,
            _ => BranchTrack::Never,
        }),
        b"branch.autosetuprebase" => cfg.autorebase.set(match value {
            None => return config_error_nonbool(var),
            Some(b"never") => RebaseSetup::Never,
            Some(b"local") => RebaseSetup::Local,
            Some(b"remote") => RebaseSetup::Remote,
            Some(b"always") => RebaseSetup::Always,
            Some(_) => return error!("malformed value for {}", b(var)),
        }),
        _ => {}
    }
    0
}

fn git_default_push_config(var: &[u8], value: Option<&[u8]>) -> i32 {
    if var == b"push.default" {
        the_repository().cfg().push_default.set(match value {
            None => return config_error_nonbool(var),
            Some(b"nothing") => PushDefault::Nothing,
            Some(b"matching") => PushDefault::Matching,
            Some(b"simple") => PushDefault::Simple,
            Some(b"upstream" | b"tracking") => PushDefault::Upstream,
            Some(b"current") => PushDefault::Current,
            Some(v) => {
                error!("malformed value for {}: {}", b(var), b(v));
                return error!("must be one of nothing, matching, simple, upstream or current");
            }
        });
    }
    0
}

pub fn git_default_config(var: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    let cfg = the_repository().cfg();
    let section = var.split(|&c| c == b'.').next().unwrap_or(b"");
    match section {
        b"core" => return git_default_core_config(var, value, kvi),
        b"user" | b"author" | b"committer" => return crate::ident::git_ident_config(var, value),
        b"i18n" => {
            return match var {
                b"i18n.commitencoding" => set_text(&GIT_COMMIT_ENCODING, var, value),
                b"i18n.logoutputencoding" => set_text(&GIT_LOG_OUTPUT_ENCODING, var, value),
                _ => 0,
            };
        }
        b"branch" => return git_default_branch_config(var, value),
        b"push" => return git_default_push_config(var, value),
        b"attr" => return if var == b"attr.tree" { set_text(&GIT_ATTR_TREE, var, value) } else { 0 },
        b"advice" => return crate::advice::git_default_advice_config(var, value),
        _ if var.starts_with(b"color.advice") => return crate::advice::git_default_advice_config(var, value),
        _ => {}
    }
    match var {
        b"pager.color" | b"color.pager" => PAGER_USE_COLOR.set(git_config_bool(var, value)),
        b"pack.packsizelimit" => PACK_SIZE_LIMIT_CFG.set(git_config_ulong(var, value, kvi)),
        b"pack.compression" => {
            cfg.pack_compression_level
                .set(compression_level(var, value, kvi, |level| die!("bad pack compression level {}", level)));
            PACK_COMPRESSION_SEEN.set(true);
        }
        b"sparse.expectfilesoutsideofpatterns" => {
            cfg.sparse_expect_files_outside_of_patterns.set(git_config_bool(var, value));
        }
        b"index.maxpathlen" => {
            let max = git_config_ulong(var, value, kvi);
            if max > i32::MAX as u64 {
                return error!("value for '{}' exceeds maximum of {}", b(var), i32::MAX);
            }
            cfg.max_ce_namelen.set(max as u32);
        }
        _ => {}
    }
    0
}
