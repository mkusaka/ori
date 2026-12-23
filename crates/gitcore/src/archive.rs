//! Archives of trees. Ported from archive.c.

pub mod archive_tar;
pub mod archive_zip;

use crate::abspath::prefix_filename;
use crate::alloc::{CommitRef, TreeRef};
use crate::attr::{AttrValue, GitAttrDirection, StaticAttrCheck, git_attr_set_direction};
use crate::commit::lookup_commit_reference_gently;
use crate::config::repo_config;
use crate::convert::{CheckoutMetadata, convert_to_working_tree};
use crate::credential::now;
use crate::cstdlib::strtol;
use crate::date::approxidate;
use crate::dir::match_pathspec;
use crate::environment::{DEFAULT_ABBREV, git_default_config};
use crate::git_zlib::Z_DEFAULT_COMPRESSION;
use crate::hash::ObjectId;
use crate::object::{ObjectType, S_IFLNK, S_IFMT, S_IFREG, canon_mode, s_isdir, s_isgitlink};
use crate::object_name::repo_get_oid;
use crate::parse_options::*;
use crate::parse_options_cb::opt_verbose;
use crate::path::relative_path;
use crate::pathspec::{PATHSPEC_PREFER_CWD, Pathspec, parse_pathspec};
use crate::pretty::{PrettyPrintContext, repo_format_commit_message};
use crate::quote::unquote_c_style;
use crate::refs::repo_dwim_ref;
use crate::repository::{Repository, the_repository};
use crate::setup::{have_repository, setup_git_directory};
use crate::stdio::exit;
use crate::strbuf;
use crate::tree::{ReadTree, parse_tree_indirect, read_tree};
use crate::tree_walk::TreeDesc;
use crate::unpack_trees::{UnpackTreesOptions, oneway_merge, unpack_trees};
use crate::usage::b;
use crate::wrapper::stat;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const ARCHIVE_USAGE: &[&str] = &[
    "git archive [<options>] <tree-ish> [<path>...]",
    "git archive --list",
    "git archive --remote <repo> [--exec <cmd>] [<options>] <tree-ish> [<path>...]",
    "git archive --remote <repo> [--exec <cmd>] --list",
];

fn s_isreg(mode: u32) -> bool {
    mode & S_IFMT == S_IFREG
}

fn s_islnk(mode: u32) -> bool {
    mode & S_IFMT == S_IFLNK
}

/// A file that is not part of the tree.
pub struct ExtraFile {
    path: Vec<u8>,
    base: Option<Vec<u8>>,
    mode: u32,
    size: usize,
    /// `None` to read the file later.
    content: Option<Vec<u8>>,
}

/// `struct archiver_args`
pub struct ArchiverArgs {
    pub repo: &'static Repository,
    pub refname: Option<Vec<u8>>,
    pub prefix: Option<&'static [u8]>,
    /// What the names in the archive start with. `None` if the current entry
    /// is not related to a file.
    pub base: Option<Vec<u8>>,
    pub tree: TreeRef,
    pub commit_oid: Option<ObjectId>,
    pub commit: Option<CommitRef>,
    pub time: u64,
    pub pathspec: Pathspec,
    pub verbose: bool,
    pub compression_level: i32,
    pub extra_files: Vec<ExtraFile>,
    /// How often `$Format$` may still use %(describe).
    describe_invocations: Cell<u32>,
}

impl ArchiverArgs {
    fn base(&self) -> &[u8] {
        self.base.as_deref().unwrap_or_default()
    }
}

pub const ARCHIVER_WANT_COMPRESSION_LEVELS: u32 = 1;
pub const ARCHIVER_REMOTE: u32 = 2;
pub const ARCHIVER_HIGH_COMPRESSION_LEVELS: u32 = 4;

/// `struct archiver`
pub struct Archiver {
    pub name: Vec<u8>,
    pub write_archive: fn(&Archiver, &mut ArchiverArgs) -> i32,
    pub flags: u32,
    pub filter_command: Option<Vec<u8>>,
}

/// `write_archive_entry_fn_t`: gets the name in the archive, the mode, the
/// content, which is missing for directories and for a blob that is to be
/// streamed, and the size.
pub type WriteArchiveEntryFn<'a> = dyn FnMut(&ArchiverArgs, &ObjectId, &[u8], u32, Option<&[u8]>, usize) -> i32 + 'a;

thread_local! {
    static ARCHIVERS: RefCell<Vec<Rc<Archiver>>> = const { RefCell::new(Vec::new()) };
    static CHECK: StaticAttrCheck = const { StaticAttrCheck::new(&["export-ignore", "export-subst"]) };
}

pub fn register_archiver(ar: Archiver) {
    ARCHIVERS.with_borrow_mut(|archivers| archivers.push(Rc::new(ar)));
}

pub fn init_archivers() {
    archive_tar::init_tar_archiver();
    archive_zip::init_zip_archiver();
}

fn format_subst(commit: CommitRef, mut src: &[u8], describe_invocations: &Cell<u32>) -> Vec<u8> {
    const START: &[u8] = b"$Format:";
    let ctx = PrettyPrintContext {
        abbrev: DEFAULT_ABBREV.get(),
        describe_max_invocations: Some(describe_invocations),
        ..PrettyPrintContext::default()
    };
    let mut buf = Vec::new();
    while let Some(start) = src.windows(START.len()).position(|w| w == START) {
        let rest = &src[start + START.len()..];
        let Some(len) = rest.iter().position(|&c| c == b'$') else { break };
        buf.extend_from_slice(&src[..start]);
        // A format ends at a NUL, as in C.
        let format = rest[..len].split(|&c| c == 0).next().unwrap_or_default();
        repo_format_commit_message(the_repository(), commit, format, &mut buf, &ctx);
        src = &rest[len + 1..];
    }
    buf.extend_from_slice(src);
    buf
}

fn object_file_to_archive(
    args: &ArchiverArgs,
    path: &[u8],
    oid: &ObjectId,
    mode: u32,
    export_subst: bool,
) -> Option<Vec<u8>> {
    let treeish = args.commit_oid.unwrap_or(args.tree.object.oid);
    let meta = CheckoutMetadata::new(args.refname.as_deref(), Some(&treeish), Some(oid));
    let (_, mut buffer) = the_repository().objects().read_object(oid)?;
    if s_isreg(mode) {
        let path = &path[args.base().len()..];
        if let Some(converted) = convert_to_working_tree(Some(&args.repo.index()), path, &buffer, Some(&meta)) {
            buffer = converted;
        }
        if let Some(commit) = args.commit.filter(|_| export_subst) {
            buffer = format_subst(commit, &buffer, &args.describe_invocations);
        }
    }
    Some(buffer)
}

/// A directory that is written once it is known not to be empty.
struct Directory {
    oid: ObjectId,
    baselen: usize,
    mode: u32,
    /// Ends in a slash.
    path: Vec<u8>,
}

struct ArchiverContext<'a, 'b> {
    args: &'a ArchiverArgs,
    write_entry: &'a mut WriteArchiveEntryFn<'b>,
    /// `bottom` is the last one.
    directories: Vec<Directory>,
}

/// Whether the path has `export-ignore` and `export-subst`.
fn get_archive_attrs(args: &ArchiverArgs, path: &[u8]) -> [bool; 2] {
    let values: [AttrValue; 2] = CHECK.with(|check| check.check(Some(&args.repo.index()), path));
    values.map(|value| matches!(value, AttrValue::True))
}

impl ArchiverContext<'_, '_> {
    fn write_archive_entry(&mut self, oid: &ObjectId, base: &[u8], filename: &[u8], mode: u32) -> ReadTree {
        let args = self.args;
        let done = |err: i32, mode: u32| match err {
            0 if s_isdir(mode) => ReadTree::Recurse,
            0 => ReadTree::Continue,
            _ => ReadTree::Stop,
        };
        let is_dir = s_isdir(mode) || s_isgitlink(mode);
        let mut path = [args.base(), base, filename].concat();
        if is_dir {
            path.push(b'/');
        }
        let path_without_prefix = &path[args.base().len()..];
        let mut export_subst = false;
        if !s_isdir(mode) {
            let [ignore, subst] = get_archive_attrs(args, path_without_prefix);
            if ignore {
                return ReadTree::Continue;
            }
            export_subst = subst;
        }
        if args.prefix.is_some() {
            let rel = relative_path(path_without_prefix, args.prefix);
            // We don't add an entry for the current working
            // directory when we are at the root; skip it also when
            // we're in a subdirectory or submodule.  Skip entries
            // higher up as well.
            if *rel == *b"./" || rel.starts_with(b"../") {
                return done(0, mode);
            }
            path = [args.base(), &rel].concat();
        }
        if args.verbose {
            eprintf!("{}\n", b(&path));
        }
        if is_dir {
            return done((self.write_entry)(args, oid, &path, mode, None, 0), mode);
        }
        // Stream it?
        if s_isreg(mode)
            && !export_subst
            && let Some((ObjectType::Blob, size)) = args.repo.objects().object_info(oid)
            && size as u64 > the_repository().big_file_threshold()
        {
            return done((self.write_entry)(args, oid, &path, mode, None, size), mode);
        }
        let Some(buffer) = object_file_to_archive(args, &path, oid, mode, export_subst) else {
            return done(error!("cannot read '{}'", oid), mode);
        };
        done((self.write_entry)(args, oid, &path, mode, Some(&buffer), buffer.len()), mode)
    }

    /// Writes the directories that lead to an entry; false on error.
    fn write_directories(&mut self) -> bool {
        std::mem::take(&mut self.directories).iter().all(|d| {
            let (base, filename) = d.path[..d.path.len() - 1].split_at(d.baselen);
            self.write_archive_entry(&d.oid, base, filename, d.mode) == ReadTree::Recurse
        })
    }

    fn queue_or_write_archive_entry(&mut self, oid: &ObjectId, base: &[u8], filename: &[u8], mode: u32) -> ReadTree {
        while self.directories.pop_if(|d| !base.starts_with(&d.path)).is_some() {}
        if s_isdir(mode) {
            let path = [base, filename, b"/"].concat();
            if get_archive_attrs(self.args, &path)[0] {
                return ReadTree::Continue;
            }
            self.directories.push(Directory { oid: *oid, baselen: base.len(), mode, path });
            return ReadTree::Recurse;
        }
        if !self.write_directories() {
            return ReadTree::Stop;
        }
        self.write_archive_entry(oid, base, filename, mode)
    }
}

pub fn write_archive_entries(args: &mut ArchiverArgs, write_entry: &mut WriteArchiveEntryFn<'_>) -> i32 {
    if args.base().ends_with(b"/") {
        // Only one trailing slash.
        let base = args.base();
        let len = base.iter().rposition(|&c| c != b'/').map_or(1, |i| i + 2);
        if args.verbose {
            eprintf!("{}\n", b(&base[..len]));
        }
        let err = write_entry(args, &args.tree.object.oid, &base[..len], 0o40777, None, 0);
        if err != 0 {
            return err;
        }
    }

    let mut context = ArchiverContext { args, write_entry: &mut *write_entry, directories: Vec::new() };
    let mut err = read_tree(args.repo, args.tree, &args.pathspec, &mut |oid, base, filename, mode| {
        context.queue_or_write_archive_entry(oid, base, filename, mode)
    });

    let algo = the_repository().hash_algo();
    // Like upstream, writes these even after an error in the tree.
    for (i, info) in std::mem::take(&mut args.extra_files).iter().enumerate() {
        let mut hash = [0; 32];
        hash[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
        let fake_oid = ObjectId::from_raw(&hash, algo);
        let mode = canon_mode(info.mode);
        if let Some(content) = &info.content {
            args.base = None;
            err = write_entry(args, &fake_oid, &info.path, mode, Some(content), info.size);
        } else {
            let base = info.base.clone().unwrap_or_default();
            let name = info.path.rsplit(|&c| c == b'/').next().unwrap_or_default();
            let path_in_archive = [&base[..], name].concat();
            args.base = Some(base);
            let mut content = Vec::new();
            err = if strbuf::read_file(&mut content, &info.path) < 0 {
                error_errno!("cannot read '{}'", b(&info.path))
            } else {
                write_entry(args, &fake_oid, &path_in_archive, mode, Some(&content), content.len())
            };
        }
        if err != 0 {
            break;
        }
    }
    err
}

fn lookup_archiver(name: &[u8]) -> Option<Rc<Archiver>> {
    ARCHIVERS.with_borrow(|archivers| archivers.iter().find(|ar| ar.name == name).cloned())
}

struct Paths {
    repo: &'static Repository,
    prefix: Option<&'static [u8]>,
    tree: TreeRef,
}

impl Paths {
    fn path_exists(&self, path: &[u8]) -> bool {
        let mut pathspec = parse_pathspec(0, PATHSPEC_PREFER_CWD, self.prefix, &[path]);
        pathspec.recursive = true;
        let mut reject_outside = |_: &ObjectId, base: &mut Vec<u8>, filename: &[u8], mode: u32| {
            if s_isdir(mode) {
                return ReadTree::Recurse;
            }
            let outside = relative_path(&[base, filename].concat(), self.prefix).starts_with(b"../");
            if outside { ReadTree::Stop } else { ReadTree::Continue }
        };
        if self.prefix.is_some() && read_tree(self.repo, self.tree, &pathspec, &mut reject_outside) != 0 {
            die!("pathspec '{}' matches files outside the current directory", b(path));
        }
        let index = self.repo.index();
        let mut reject_entry = |_: &ObjectId, base: &mut Vec<u8>, filename: &[u8], mode: u32| {
            if s_isdir(mode) && match_pathspec(Some(&index), &pathspec, &[base, filename].concat(), 0, None, true) == 0
            {
                ReadTree::Recurse
            } else {
                ReadTree::Stop
            }
        };
        read_tree(self.repo, self.tree, &pathspec, &mut reject_entry) != 0
    }

    fn parse_pathspec_arg(&self, args: &[Vec<u8>]) -> Pathspec {
        // must be consistent with parse_pathspec in path_exists()
        // Also if pathspec patterns are dependent, we're in big
        // trouble as we test each one separately
        let mut pathspec = parse_pathspec(0, PATHSPEC_PREFER_CWD, self.prefix, args);
        pathspec.recursive = true;
        for path in args {
            if !path.is_empty() && !self.path_exists(path) {
                die!("pathspec '{}' did not match any files", b(path));
            }
        }
        pathspec
    }
}

/// What the tree-ish on the command line means.
struct Treeish {
    refname: Option<Vec<u8>>,
    tree: TreeRef,
    commit: Option<CommitRef>,
    time: u64,
}

fn parse_treeish_arg(
    name: &[u8],
    repo: &'static Repository,
    options: &ArchiveOptions,
    remote: bool,
    remote_allow_unreachable: bool,
) -> Treeish {
    let r = the_repository();
    let refname = |name: &[u8]| repo_dwim_ref(r, name, false).1.map(|(_, name)| name);
    // Remotes are only allowed to fetch actual refs
    let refname = if remote && !remote_allow_unreachable {
        let name = name.split(|&c| c == b':').next().unwrap_or_default();
        Some(refname(name).unwrap_or_else(|| die!("no such ref: {}", b(name))))
    } else {
        refname(name)
    };
    let Some(oid) = repo_get_oid(r, name) else { die!("not a valid object name: {}", b(name)) };
    let commit = lookup_commit_reference_gently(repo, &oid, true);
    let mut time = commit.map_or_else(now, |commit| commit.date());
    if let Some(mtime) = &options.mtime_option {
        time = approxidate(mtime);
    }
    let Some(tree) = parse_tree_indirect(r, &oid) else { die!("not a tree object: {}", oid) };

    // Setup index and instruct attr to read index only
    if !options.worktree_attributes {
        let index = repo.index();
        let mut opts = UnpackTreesOptions::new(index.clone());
        opts.index_only = true;
        opts.dst_index = Some(index);
        opts.func = Some(Box::new(oneway_merge));
        let buffer = tree.buffer().unwrap_or_default();
        if unpack_trees(&[TreeDesc::new(tree.object.oid.algo(), &buffer)], &opts) != 0 {
            die!("failed to unpack tree object {}", tree.object.oid);
        }
        git_attr_set_direction(GitAttrDirection::Index);
    }
    Treeish { refname, tree, commit, time }
}

fn add_file(prefix: Option<&[u8]>, base: Option<Vec<u8>>, arg: &[u8]) -> ExtraFile {
    ExtraFile { path: prefix_filename(prefix, arg), base, mode: 0, size: 0, content: None }
}

fn add_virtual_file(prefix: Option<&[u8]>, base: Option<Vec<u8>>, arg: &[u8]) -> ExtraFile {
    let mut unquoted = Vec::new();
    let mut colon = arg.iter().position(|&c| c == b':');
    if arg.first() == Some(&b'"') {
        let Some((name, rest)) = unquote_c_style(arg) else { die!("unclosed quote: '{}'", b(arg)) };
        unquoted = name;
        colon = rest.starts_with(b":").then_some(arg.len() - rest.len());
    }
    let Some(colon) = colon else { die!("missing colon: '{}'", b(arg)) };
    if colon == 0 {
        die!("empty file name: '{}'", b(arg));
    }
    let mut path = if unquoted.is_empty() { arg[..colon].to_vec() } else { unquoted };
    if prefix.is_some() {
        path = prefix_filename(prefix, &path);
    }
    let content = arg[colon + 1..].to_vec();
    ExtraFile { path, base, mode: 0o100644, size: content.len(), content: Some(content) }
}

/// What [`parse_archive_args`] does not store in the arguments of the archiver.
struct ArchiveOptions {
    ar: Rc<Archiver>,
    base: Vec<u8>,
    mtime_option: Option<Vec<u8>>,
    verbose: bool,
    worktree_attributes: bool,
    compression_level: i32,
    extra_files: Vec<ExtraFile>,
}

/// Leaves the tree-ish and the paths in `args`.
fn parse_archive_args(
    args: &mut Vec<Vec<u8>>,
    prefix: Option<&[u8]>,
    name_hint: Option<&[u8]>,
    is_remote: bool,
) -> ArchiveOptions {
    let string = || RefCell::<OptString>::new(None);
    let (format, base, remote, exec, output, mtime_option) =
        (string(), string(), string(), string(), string(), string());
    let compression_level = Cell::new(-1);
    let (verbose, list, worktree_attributes) = (Cell::new(0i32), Cell::new(false), Cell::new(false));
    let extra_files = RefCell::new(Vec::new());
    let add_file_cb = |add: fn(Option<&[u8]>, Option<Vec<u8>>, &[u8]) -> ExtraFile| {
        let (extra_files, base) = (&extra_files, &base);
        move |_: &Opt<'_>, arg: Option<&[u8]>, unset: bool| {
            if unset {
                extra_files.borrow_mut().clear();
                return 0;
            }
            let Some(arg) = arg else { return -1 };
            let info = add(prefix, base.borrow().clone(), arg);
            extra_files.borrow_mut().push(info);
            0
        }
    };
    let number_callback = |_: &Opt<'_>, arg: Option<&[u8]>, unset: bool| {
        bug_on_opt_neg(unset);
        compression_level.set(strtol(arg.unwrap_or_default()).0 as i32);
        0
    };
    let opts = [
        opt_group(""),
        opt_string(0, "format", &format, "fmt", "archive format"),
        opt_string(0, "prefix", &base, "prefix", "prepend prefix to each pathname in the archive"),
        opt_callback(0, "add-file", "file", "add untracked file to archive", add_file_cb(add_file)),
        opt_callback(
            0,
            "add-virtual-file",
            "path:content",
            "add untracked file to archive",
            add_file_cb(add_virtual_file),
        ),
        opt_string(b'o', "output", &output, "file", "write the archive to this file"),
        opt_bool(0, "worktree-attributes", &worktree_attributes, "read .gitattributes in working directory"),
        opt_verbose(&verbose, "report archived files on stderr"),
        opt_string(0, "mtime", &mtime_option, "time", "set modification time of archive entries")
            .flags(PARSE_OPT_NONEG),
        opt_number_callback("set compression level", number_callback),
        opt_group(""),
        opt_bool(b'l', "list", &list, "list supported archive formats"),
        opt_group(""),
        opt_string(0, "remote", &remote, "repo", "retrieve the archive from remote repository <repo>"),
        opt_string(0, "exec", &exec, "command", "path to the remote git-upload-archive command"),
    ];
    parse_options(args, None, &opts, ARCHIVE_USAGE, 0);

    if remote.borrow().is_some() {
        die!("Unexpected option --remote");
    }
    if exec.borrow().is_some() {
        die!("the option '{}' requires '{}'", "--exec", "--remote");
    }
    if output.borrow().is_some() {
        die!("Unexpected option --output");
    }
    let mut files = extra_files.take();
    for info in files.iter_mut().filter(|info| info.content.is_none()) {
        if is_remote {
            die!("options '{}' and '{}' cannot be used together", "--add-file", "--remote");
        }
        let Some(st) = stat(&info.path) else { die!("File not found: {}", b(&info.path)) };
        info.mode = st.st_mode.into();
        if !s_isreg(info.mode) {
            die!("Not a regular file: {}", b(&info.path));
        }
    }

    if list.get() {
        if let Some(arg) = args.first() {
            die!("extra command line parameter '{}'", b(arg));
        }
        for ar in ARCHIVERS.with_borrow(Clone::clone) {
            if !is_remote || ar.flags & ARCHIVER_REMOTE != 0 {
                printf!("{}\n", b(&ar.name));
            }
        }
        exit(0);
    }

    let format =
        format.take().or_else(|| name_hint.and_then(archive_format_from_filename)).unwrap_or_else(|| b"tar".to_vec());
    // We need at least one parameter -- tree-ish
    if args.is_empty() {
        usage_with_options(ARCHIVE_USAGE, &opts);
    }
    let Some(ar) = lookup_archiver(&format).filter(|ar| !is_remote || ar.flags & ARCHIVER_REMOTE != 0) else {
        die!("Unknown archive format '{}'", b(&format));
    };
    let level = compression_level.get();
    if level != -1 {
        let levels_ok = ar.flags & ARCHIVER_WANT_COMPRESSION_LEVELS != 0;
        let high_ok = ar.flags & ARCHIVER_HIGH_COMPRESSION_LEVELS != 0;
        if !levels_ok || (level > 9 && !high_ok) {
            die!("Argument not supported for format '{}': -{}", b(&format), level);
        }
    }
    ArchiveOptions {
        ar,
        base: base.take().unwrap_or_default(),
        mtime_option: mtime_option.take(),
        verbose: verbose.get() != 0,
        worktree_attributes: worktree_attributes.get(),
        compression_level: if level == -1 { Z_DEFAULT_COMPRESSION } else { level },
        extra_files: files,
    }
}

/// Writes the archive that the options in `args` ask for to standard output.
/// Without a format there, the extension of `name_hint` decides.
pub fn write_archive(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    repo: Option<&'static Repository>,
    name_hint: Option<&[u8]>,
    remote: bool,
) -> i32 {
    let r = the_repository();
    let remote_allow_unreachable = r.config_get_bool("uploadarchive.allowunreachable").unwrap_or(false);
    repo_config(Some(r), &mut git_default_config);

    let options = parse_archive_args(&mut args, prefix, name_hint, remote);
    if !have_repository() {
        // We know this will die() with an error, so we could just
        // die ourselves; but its error message will be more specific
        // than what we could write here.
        setup_git_directory(r);
    }
    let repo = repo.unwrap_or(r);

    let treeish = parse_treeish_arg(&args[0], repo, &options, remote, remote_allow_unreachable);
    let pathspec = Paths { repo, prefix, tree: treeish.tree }.parse_pathspec_arg(&args[1..]);
    let ar = options.ar;
    let mut args = ArchiverArgs {
        repo,
        refname: treeish.refname,
        prefix,
        base: Some(options.base),
        tree: treeish.tree,
        commit_oid: treeish.commit.map(|commit| commit.object.oid),
        commit: treeish.commit,
        time: treeish.time,
        pathspec,
        verbose: options.verbose,
        compression_level: options.compression_level,
        extra_files: options.extra_files,
        describe_invocations: Cell::new(1),
    };
    (ar.write_archive)(&ar, &mut args)
}

fn match_extension(filename: &[u8], ext: &[u8]) -> bool {
    // We need 1 character for the '.', and 1 character to ensure that the
    // prefix is non-empty (k.e., we don't match .tar.gz with no actual
    // filename).
    filename.strip_suffix(ext).and_then(|rest| rest.strip_suffix(b".")).is_some_and(|rest| !rest.is_empty())
}

pub fn archive_format_from_filename(filename: &[u8]) -> Option<Vec<u8>> {
    ARCHIVERS.with_borrow(|archivers| {
        archivers.iter().find(|ar| match_extension(filename, &ar.name)).map(|ar| ar.name.clone())
    })
}
