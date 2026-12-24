//! `git multi-pack-index`. Ported from builtin/multi-pack-index.c.

use crate::abspath::realpath;
use crate::config::{git_config_bool, repo_config};
use crate::environment::git_default_config;
use crate::midx::*;
use crate::midx_write::*;
use crate::odb::source_packed::OdbSourcePacked;
use crate::pager::isatty;
use crate::parse_options::*;
use crate::parse_options_cb::parse_options_concat;
use crate::replace_object::disable_replace_refs;
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use crate::strbuf;
use crate::string_list::StringList;
use crate::trace2;
use crate::usage::b;
use std::cell::{Cell, RefCell};

const WRITE_USAGE: &str = "git multi-pack-index [<options>] write [--preferred-pack=<pack>]\n  \
     [--[no-]bitmap] [--[no-]incremental] [--[no-]stdin-packs]\n  \
     [--refs-snapshot=<path>] [--[no-]write-chain-file]\n  \
     [--base=<checksum>]";
const COMPACT_USAGE: &str = "git multi-pack-index [<options>] compact [--[no-]incremental]\n  \
     [--[no-]bitmap] [--base=<checksum>] [--[no-]write-chain-file]\n  \
     <from> <to>";
const VERIFY_USAGE: &str = "git multi-pack-index [<options>] verify";
const EXPIRE_USAGE: &str = "git multi-pack-index [<options>] expire";
const REPACK_USAGE: &str = "git multi-pack-index [<options>] repack [--batch-size=<size>]";
const USAGE: &[&str] = &[WRITE_USAGE, COMPACT_USAGE, VERIFY_USAGE, EXPIRE_USAGE, REPACK_USAGE];

/// `struct opts_multi_pack_index`
#[derive(Default)]
struct Opts {
    object_dir: RefCell<Vec<u8>>,
    preferred_pack: RefCell<OptString>,
    incremental_base: RefCell<OptString>,
    refs_snapshot: RefCell<OptString>,
    batch_size: Cell<u64>,
    flags: Cell<u32>,
    stdin_packs: Cell<bool>,
}

type SubcommandFn = fn(Vec<Vec<u8>>, Option<&'static [u8]>, &Opts) -> i32;

impl Opts {
    fn common(&self) -> [Opt<'_>; 2] {
        [
            opt_callback(
                0,
                "object-dir",
                "directory",
                "object directory containing set of packfile and pack-index pairs",
                |_, arg, unset| {
                    *self.object_dir.borrow_mut() = match arg {
                        Some(arg) if !unset => realpath(arg),
                        _ => the_repository().objects().source_path().to_vec(),
                    };
                    0
                },
            ),
            opt_bit(0, "progress", &self.flags, "force progress reporting", MIDX_PROGRESS),
        ]
    }

    fn base(&self) -> Opt<'_> {
        opt_string(0, "base", &self.incremental_base, "checksum", "base MIDX for incremental writes")
    }

    fn bitmap(&self) -> Opt<'_> {
        opt_bit(0, "bitmap", &self.flags, "write multi-pack bitmap", MIDX_WRITE_BITMAP | MIDX_WRITE_REV_INDEX)
    }

    fn incremental(&self) -> Opt<'_> {
        opt_bit(0, "incremental", &self.flags, "write a new incremental MIDX", MIDX_WRITE_INCREMENTAL)
    }

    fn write_chain_file(&self) -> Opt<'_> {
        let help = "write the multi-pack-index chain file";
        opt_negbit(0, "write-chain-file", &self.flags, help, MIDX_WRITE_NO_CHAIN)
    }

    /// The start of each subcommand: parses the common options and its own.
    fn parse<'a>(
        &'a self,
        args: &mut Vec<Vec<u8>>,
        prefix: Option<&'static [u8]>,
        options: &[Opt<'a>],
        usage: &[&str],
    ) -> Vec<Opt<'a>> {
        let options = parse_options_concat(&self.common(), options);
        trace2::cmd_mode(&args[0]);
        if isatty(2) {
            self.flags.set(self.flags.get() | MIDX_PROGRESS);
        }
        parse_options(args, prefix, &options, usage, 0);
        options
    }

    fn has(&self, flags: u32) -> bool {
        self.flags.get() & flags != 0
    }

    fn source(&self) -> &'static OdbSourcePacked {
        let object_dir = self.object_dir.borrow();
        match the_repository().objects().source().files().find_dir(&object_dir) {
            Some(dir) => dir.packed,
            None => die!("object directory is not an alternate of the current repository: '{}'", b(&*object_dir)),
        }
    }

    fn write_config(&self) {
        repo_config(Some(the_repository()), &mut |var, value, _| {
            let flag = match var {
                b"pack.writebitmaphashcache" => MIDX_WRITE_BITMAP_HASH_CACHE,
                b"pack.writebitmaplookuptable" => MIDX_WRITE_BITMAP_LOOKUP_TABLE,
                // We should never make a fall-back call to 'git_default_config', since
                // this was already called in 'cmd_multi_pack_index()'.
                _ => return 0,
            };
            let flags = self.flags.get() & !flag;
            self.flags.set(if git_config_bool(var, value) { flags | flag } else { flags });
            0
        });
    }
}

fn read_packs_from_stdin() -> StringList {
    let mut to = StringList::new();
    let mut buf = Vec::new();
    while strbuf::getline(&mut buf, &mut stdin()) {
        to.append(strbuf::until_nul(&buf));
    }
    to.sort();
    to
}

fn cmd_multi_pack_index_write(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, opts: &Opts) -> i32 {
    const USAGE: &[&str] = &[WRITE_USAGE];
    let options = [
        opt_string(
            0,
            "preferred-pack",
            &opts.preferred_pack,
            "preferred-pack",
            "pack for reuse when computing a multi-pack bitmap",
        ),
        opts.bitmap(),
        opts.base(),
        opts.incremental(),
        opts.write_chain_file(),
        opt_bool(0, "stdin-packs", &opts.stdin_packs, "write multi-pack index containing only given indexes"),
        opt_filename(0, "refs-snapshot", &opts.refs_snapshot, "refs snapshot for selecting bitmap commits"),
    ];

    opts.flags.set(opts.flags.get() | MIDX_WRITE_BITMAP_HASH_CACHE);
    opts.write_config();

    let options = opts.parse(&mut args, prefix, &options, USAGE);
    if !args.is_empty() {
        usage_with_options(USAGE, &options);
    }
    if opts.has(MIDX_WRITE_NO_CHAIN) && !opts.has(MIDX_WRITE_INCREMENTAL) {
        error!("cannot use {} without {}", "--no-write-chain-file", "--incremental");
        usage_with_options(USAGE, &options);
    }
    if opts.incremental_base.borrow().is_some() && !opts.has(MIDX_WRITE_NO_CHAIN) {
        error!("cannot use --base without --no-write-chain-file");
        usage_with_options(USAGE, &options);
    }

    let source = opts.source();
    let (preferred_pack, refs_snapshot) = (opts.preferred_pack.borrow(), opts.refs_snapshot.borrow());
    let (preferred_pack, refs_snapshot) = (preferred_pack.as_deref(), refs_snapshot.as_deref());
    if opts.stdin_packs.get() {
        let packs = read_packs_from_stdin();
        let base = opts.incremental_base.borrow();
        let flags = opts.flags.get();
        return write_midx_file_only(source, Some(&packs), preferred_pack, refs_snapshot, base.as_deref(), flags);
    }
    write_midx_file(source, preferred_pack, refs_snapshot, opts.flags.get())
}

fn cmd_multi_pack_index_compact(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, opts: &Opts) -> i32 {
    const USAGE: &[&str] = &[COMPACT_USAGE];
    let options = [opts.base(), opts.bitmap(), opts.incremental(), opts.write_chain_file()];

    opts.write_config();

    let options = opts.parse(&mut args, prefix, &options, USAGE);
    let [from, to] = &args[..] else { usage_with_options(USAGE, &options) };
    if opts.has(MIDX_WRITE_NO_CHAIN) && !opts.has(MIDX_WRITE_INCREMENTAL) {
        error!("cannot use {} without {}", "--no-write-chain-file", "--incremental");
        usage_with_options(USAGE, &options);
    }

    let source = opts.source();
    let m = source.get_multi_pack_index();
    let layers = || std::iter::successors(m.as_ref(), |cur| cur.base_midx.as_ref());
    let find = |checksum: &[u8]| {
        let position = layers().position(|cur| cur.checksum().to_string().as_bytes() == checksum);
        position.unwrap_or_else(|| die!("could not find MIDX: {}", b(checksum)))
    };
    let (from_pos, to_pos) = (find(from), find(to));
    if from_pos == to_pos {
        die!("MIDX compaction endpoints must be unique");
    }
    if from_pos < to_pos {
        die!("MIDX {} must be an ancestor of {}", b(from), b(to));
    }
    let layer = |pos| layers().nth(pos).expect("found above");
    let base = opts.incremental_base.borrow();
    write_midx_file_compact(source, layer(from_pos), layer(to_pos), base.as_deref(), opts.flags.get())
}

fn cmd_multi_pack_index_verify(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, opts: &Opts) -> i32 {
    let options = opts.parse(&mut args, prefix, &[], &[VERIFY_USAGE]);
    if !args.is_empty() {
        usage_with_options(&[VERIFY_USAGE], &options);
    }
    i32::from(!verify_midx_file(opts.source(), opts.flags.get()))
}

fn cmd_multi_pack_index_expire(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, opts: &Opts) -> i32 {
    let options = opts.parse(&mut args, prefix, &[], &[EXPIRE_USAGE]);
    if !args.is_empty() {
        usage_with_options(&[EXPIRE_USAGE], &options);
    }
    expire_midx_packs(opts.source(), opts.flags.get())
}

fn cmd_multi_pack_index_repack(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, opts: &Opts) -> i32 {
    let options = [opt_unsigned(
        0,
        "batch-size",
        &opts.batch_size,
        "during repack, collect pack-files of smaller size into a batch that is larger than this size",
    )];
    let options = opts.parse(&mut args, prefix, &options, &[REPACK_USAGE]);
    if !args.is_empty() {
        usage_with_options(&[REPACK_USAGE], &options);
    }
    midx_repack(opts.source(), opts.batch_size.get(), opts.flags.get())
}

pub fn cmd_multi_pack_index(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let opts = Opts::default();
    let func: Cell<Option<SubcommandFn>> = Cell::new(None);
    let subcommands = [
        opt_subcommand("repack", &func, cmd_multi_pack_index_repack as SubcommandFn),
        opt_subcommand("write", &func, cmd_multi_pack_index_write),
        opt_subcommand("compact", &func, cmd_multi_pack_index_compact),
        opt_subcommand("verify", &func, cmd_multi_pack_index_verify),
        opt_subcommand("expire", &func, cmd_multi_pack_index_expire),
    ];
    let options = parse_options_concat(&subcommands, &opts.common());

    disable_replace_refs();
    repo_config(Some(the_repository()), &mut git_default_config);
    if the_repository().has_git_dir() {
        *opts.object_dir.borrow_mut() = the_repository().objects().source_path().to_vec();
    }

    parse_options(&mut args, prefix, &options, USAGE, 0);
    let Some(func) = func.get() else { BUG!("no subcommand was selected") };
    func(args, prefix, &opts)
}
