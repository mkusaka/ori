//! What is common to the ways of repacking. Ported from repack.c.

use crate::hash::HashAlgo;
use crate::list_objects_filter_options::ListObjectsFilterOptions;
use crate::midx::{clear_incremental_midx_files, clear_midx_file};
use crate::packfile::{PackedGit, repo_packs, unlink_pack_path};
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command};
use crate::stdio::Stream;
use crate::strbuf::getdelim;
use crate::string_list::{StringList, StringListItem};
use crate::tempfile::{Tempfile, register_tempfile};
use crate::usage::{b, errno};
use crate::wrapper::{chmod, stat, unlink};

/// `struct pack_objects_args`
#[derive(Clone, Debug)]
pub struct PackObjectsArgs {
    pub window: Option<Vec<u8>>,
    pub window_memory: Option<Vec<u8>>,
    pub depth: Option<Vec<u8>>,
    pub threads: Option<Vec<u8>>,
    pub max_pack_size: u64,
    pub no_reuse_delta: bool,
    pub no_reuse_object: bool,
    pub quiet: bool,
    pub local: bool,
    pub name_hash_version: i32,
    pub path_walk: bool,
    pub delta_base_offset: bool,
    /// `None` if it is not decided.
    pub pack_kept_objects: Option<bool>,
    pub filter_options: ListObjectsFilterOptions,
}

impl Default for PackObjectsArgs {
    /// `PACK_OBJECTS_ARGS_INIT`
    fn default() -> PackObjectsArgs {
        PackObjectsArgs {
            window: None,
            window_memory: None,
            depth: None,
            threads: None,
            max_pack_size: 0,
            no_reuse_delta: false,
            no_reuse_object: false,
            quiet: false,
            local: false,
            name_hash_version: 0,
            path_walk: false,
            delta_base_offset: true,
            pack_kept_objects: None,
            filter_options: ListObjectsFilterOptions::default(),
        }
    }
}

pub fn prepare_pack_objects(cmd: &mut ChildProcess, args: &PackObjectsArgs, out: &[u8]) {
    cmd.arg("pack-objects");
    for (name, value) in [
        ("--window=", &args.window),
        ("--window-memory=", &args.window_memory),
        ("--depth=", &args.depth),
        ("--threads=", &args.threads),
    ] {
        if let Some(value) = value {
            cmd.arg([name.as_bytes(), value].concat());
        }
    }
    if args.max_pack_size != 0 {
        cmd.arg(format!("--max-pack-size={}", args.max_pack_size));
    }
    if args.no_reuse_delta {
        cmd.arg("--no-reuse-delta");
    }
    if args.no_reuse_object {
        cmd.arg("--no-reuse-object");
    }
    if args.name_hash_version != 0 {
        cmd.arg(format!("--name-hash-version={}", args.name_hash_version));
    }
    if args.path_walk {
        cmd.arg("--path-walk");
    }
    if args.local {
        cmd.arg("--local");
    }
    if args.quiet {
        cmd.arg("--quiet");
    }
    if args.delta_base_offset {
        cmd.arg("--delta-base-offset");
    }
    if args.pack_kept_objects == Some(false) {
        cmd.arg("--honor-pack-keep");
    }
    cmd.arg(out);
    cmd.git_cmd = true;
    cmd.out = -1;
}

/// The name of a pack without the extension.
pub(crate) fn pack_stem(p: &PackedGit) -> &[u8] {
    let base = p.basename();
    base.strip_suffix(b".pack").unwrap_or(base)
}

pub fn repack_remove_redundant_pack(
    repo: &'static Repository,
    dir_name: &[u8],
    base_name: &[u8],
    wrote_incremental_midx: bool,
) {
    let pack_name = [base_name, b".pack"].concat();
    let dir = repo.objects().source().files().primary();
    if let Some(m) = dir.packed.get_multi_pack_index()
        && dir.local
        && m.contains_pack(&pack_name)
    {
        clear_midx_file(repo);
        if !wrote_incremental_midx {
            clear_incremental_midx_files(repo, None);
        }
    }
    unlink_pack_path(&[dir_name, b"/", &pack_name].concat(), true);
}

/// `struct write_pack_opts`
#[derive(Clone, Copy, Debug)]
pub struct WritePackOpts<'a> {
    pub po_args: &'a PackObjectsArgs,
    pub destination: &'a [u8],
    pub packdir: &'a [u8],
    pub packtmp: &'a [u8],
}

impl<'a> WritePackOpts<'a> {
    /// `write_pack_opts_pack_prefix()`
    pub fn pack_prefix(&self) -> &'a [u8] {
        let Some(pack_prefix) = self.packtmp.strip_prefix(self.packdir) else {
            die!("pack prefix {} does not begin with objdir {}", b(self.packtmp), b(self.packdir));
        };
        pack_prefix.strip_prefix(b"/").unwrap_or(pack_prefix)
    }

    /// `write_pack_opts_is_local()`
    pub fn is_local(&self) -> bool {
        self.destination.starts_with(self.packdir)
    }
}

/// Calls `f` with each name that pack-objects prints.
pub(crate) fn read_pack_names(algo: HashAlgo, cmd: &ChildProcess, f: &mut dyn FnMut(&[u8])) {
    let mut out = Stream::from_fd(cmd.out);
    let mut line = Vec::new();
    while getdelim(&mut line, &mut out, b'\n') {
        if line.len() != algo.hexsz() {
            die!("repack: Expecting full hex object ID lines only from pack-objects.");
        }
        f(&line);
    }
    out.close();
}

pub fn finish_pack_objects_cmd(
    algo: HashAlgo,
    opts: &WritePackOpts<'_>,
    cmd: &mut ChildProcess,
    names: &mut StringList<GeneratedPack>,
) -> i32 {
    let local = opts.is_local();
    read_pack_names(algo, cmd, &mut |name| {
        // Avoid putting packs written outside of the repository in the
        // list of names.
        if local {
            names.append(name).util = Some(GeneratedPack::populate(name, opts.packtmp));
        }
    });
    finish_command(cmd)
}

const DELETE_PACK: u8 = 1;
const RETAIN_PACK: u8 = 2;

/// `struct existing_packs`: the names of the packs without the extension, with
/// their flags.
pub struct ExistingPacks {
    pub repo: &'static Repository,
    pub kept_packs: StringList,
    pub non_kept_packs: StringList<u8>,
    pub cruft_packs: StringList<u8>,
    /// All packs of the multi-pack index, with the extension.
    pub midx_packs: StringList,
}

fn set_flag(item: &mut StringListItem<u8>, flag: u8) {
    *item.util.get_or_insert(0) |= flag;
}

fn has_flag(item: &StringListItem<u8>, flag: u8) -> bool {
    item.util.is_some_and(|flags| flags & flag != 0)
}

pub fn existing_pack_is_marked_for_deletion(item: &StringListItem<u8>) -> bool {
    has_flag(item, DELETE_PACK)
}

impl ExistingPacks {
    /// `existing_packs_collect()`: adds all packs hex strings (pack-$HASH) to
    /// either `non_kept_packs` or `kept_packs` based on whether each pack has a
    /// corresponding .keep file or not.  Packs without a .keep file are not to be
    /// kept if we are going to pack everything into one file.
    ///
    /// A non-empty `extra_keep` must be sorted and use `fspathcmp()` as its
    /// comparator. Its entries are pack basenames, including the ".pack"
    /// suffix.
    pub fn collect(repo: &'static Repository, extra_keep: &StringList) -> ExistingPacks {
        let mut existing = ExistingPacks {
            repo,
            kept_packs: StringList::new(),
            non_kept_packs: StringList::new(),
            cruft_packs: StringList::new(),
            midx_packs: StringList::new(),
        };
        for p in repo_packs(repo) {
            if p.multi_pack_index.get() {
                existing.midx_packs.append(p.basename());
            }
            if !p.pack_local.get() {
                continue;
            }
            let name = pack_stem(p);
            if p.pack_keep.get() || extra_keep.has_string(p.basename()) {
                existing.kept_packs.append(name);
            } else if p.is_cruft.get() {
                existing.cruft_packs.append(name);
            } else {
                existing.non_kept_packs.append(name);
            }
        }
        existing.kept_packs.sort();
        existing.non_kept_packs.sort();
        existing.cruft_packs.sort();
        existing.midx_packs.sort();
        existing
    }

    /// `existing_packs_has_non_kept()`
    pub fn has_non_kept(&self) -> bool {
        !self.non_kept_packs.is_empty() || !self.cruft_packs.is_empty()
    }

    /// `existing_packs_retain_cruft()`
    pub fn retain_cruft(&mut self, cruft: &PackedGit) {
        match self.cruft_packs.lookup_mut(pack_stem(cruft)) {
            Some(item) => set_flag(item, RETAIN_PACK),
            None => BUG!("could not find cruft pack '{}'", b(cruft.basename())),
        }
    }

    /// `existing_packs_mark_for_deletion()`
    pub fn mark_for_deletion<T>(&mut self, names: &StringList<T>) {
        let hexsz = self.repo.hash_algo().hexsz();
        for item in self.non_kept_packs.items.iter_mut().chain(&mut self.cruft_packs.items) {
            let Some(at) = item.string.len().checked_sub(hexsz) else { continue };
            if has_flag(item, RETAIN_PACK) {
                item.util = item.util.map(|flags| flags & !DELETE_PACK);
            } else if !names.has_string(&item.string[at..]) {
                // Mark this pack for deletion, which ensures
                // that this pack won't be included in a MIDX
                // (if `--write-midx` was given) and that we
                // will actually delete this pack (if `-d` was
                // given).
                set_flag(item, DELETE_PACK);
            }
        }
    }

    /// `existing_packs_retain_midx_packs()`: marks every pack that is referenced by
    /// the existing MIDX chain as retained, so that a subsequent call to
    /// [`Self::mark_for_deletion`] will not mark them for deletion.
    ///
    /// This is used when writing an incremental MIDX layer on top of an
    /// existing chain: retained layers continue to reference the same
    /// packs on disk, so those packs must not be unlinked even if the
    /// freshly-written pack supersedes them.
    pub fn retain_midx_packs(&mut self) {
        for name in self.midx_packs.strings() {
            let name = name.strip_suffix(b".pack").unwrap_or(name);
            let name = name.strip_suffix(b".idx").unwrap_or(name);
            for list in [&mut self.non_kept_packs, &mut self.cruft_packs] {
                if let Some(found) = list.lookup_mut(name) {
                    set_flag(found, RETAIN_PACK);
                }
            }
        }
    }

    /// `existing_packs_remove_redundant()`
    pub fn remove_redundant(&self, packdir: &[u8], wrote_incremental_midx: bool) {
        for item in self.non_kept_packs.iter().chain(self.cruft_packs.iter()) {
            if existing_pack_is_marked_for_deletion(item) {
                repack_remove_redundant_pack(self.repo, packdir, &item.string, wrote_incremental_midx);
            }
        }
    }
}

/// The extensions, and whether the file is optional.
const EXTS: [(&str, bool); 6] =
    [(".pack", false), (".rev", true), (".mtimes", true), (".bitmap", true), (".promisor", true), (".idx", false)];

/// `struct generated_pack`: the temporary files of a new pack.
#[derive(Default)]
pub struct GeneratedPack {
    tempfiles: [Option<Tempfile>; EXTS.len()],
}

impl GeneratedPack {
    /// `generated_pack_populate()`
    pub fn populate(name: &[u8], packtmp: &[u8]) -> GeneratedPack {
        GeneratedPack {
            tempfiles: EXTS.map(|(ext, _)| {
                let path = [packtmp, b"-", name, ext.as_bytes()].concat();
                stat(&path).map(|_| register_tempfile(&path))
            }),
        }
    }

    /// `generated_pack_has_ext()`
    pub fn has_ext(&self, ext: &str) -> bool {
        match EXTS.iter().position(|(name, _)| *name == ext) {
            Some(i) => self.tempfiles[i].is_some(),
            None => BUG!("unknown pack extension: '{}'", ext),
        }
    }

    /// `generated_pack_install()`
    pub fn install(&mut self, name: &[u8], packdir: &[u8], packtmp: &[u8]) {
        for (tempfile, (ext, optional)) in self.tempfiles.iter_mut().zip(EXTS) {
            let fname = [packdir, b"/pack-", name, ext.as_bytes()].concat();
            if let Some(mut tempfile) = tempfile.take() {
                if let Some(st) = stat(tempfile.path()) {
                    let mode = st.st_mode & !(libc::S_IWUSR | libc::S_IWGRP | libc::S_IWOTH);
                    chmod(tempfile.path(), u32::from(mode));
                }
                if !tempfile.rename(&fname) {
                    die_errno!("renaming pack to '{}' failed", b(&fname));
                }
            } else if !optional {
                die!("pack-objects did not write a '{}' file for pack {}-{}", ext, b(packtmp), b(name));
            } else if unlink(&fname) < 0 && errno() != libc::ENOENT {
                die_errno!("could not unlink: {}", b(&fname));
            }
        }
    }
}
