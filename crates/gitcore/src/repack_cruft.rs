//! Writing packs of unreachable objects. Ported from repack-cruft.c.

use crate::packfile::repo_packs;
use crate::repack::{
    ExistingPacks, GeneratedPack, WritePackOpts, finish_pack_objects_cmd, pack_stem, prepare_pack_objects,
};
use crate::run_command::{ChildProcess, start_command};
use crate::stdio::Stream;
use crate::string_list::StringList;
use crate::usage::b;

fn combine_small_cruft_packs(in_: &mut Stream, combine_cruft_below_size: u64, existing: &mut ExistingPacks) {
    for p in repo_packs(existing.repo) {
        if !(p.is_cruft.get() && p.pack_local.get()) || !existing.cruft_packs.has_string(pack_stem(p)) {
            continue;
        }
        if (p.pack_size.get() as u64) < combine_cruft_below_size {
            in_.printf(format_args!("-{}\n", b(p.basename())));
        } else {
            existing.retain_cruft(p);
            in_.printf(format_args!("{}\n", b(p.basename())));
        }
    }
    for name in existing.non_kept_packs.strings() {
        in_.printf(format_args!("-{}.pack\n", b(name)));
    }
}

pub fn write_cruft_pack(
    opts: &WritePackOpts<'_>,
    cruft_expiration: Option<&[u8]>,
    combine_cruft_below_size: u64,
    names: &mut StringList<GeneratedPack>,
    existing: &mut ExistingPacks,
) -> i32 {
    let mut cmd = ChildProcess::new();
    let pack_prefix = opts.pack_prefix();

    prepare_pack_objects(&mut cmd, opts.po_args, opts.destination);
    cmd.arg("--cruft");
    if let Some(expiration) = cruft_expiration {
        cmd.arg([b"--cruft-expiration=", expiration].concat());
    }
    cmd.arg("--non-empty");
    cmd.in_ = -1;

    let ret = start_command(&mut cmd);
    if ret != 0 {
        return ret;
    }

    // names has a confusing double use: it both provides the list
    // of just-written new packs, and accepts the name of the cruft
    // pack we are writing.
    //
    // By the time it is read here, it contains only the pack(s)
    // that were just written, which is exactly the set of packs we
    // want to consider kept.
    //
    // If `--expire-to` is given, the double-use served by `names`
    // ensures that the pack written to `--expire-to` excludes any
    // objects contained in the cruft pack.
    let mut in_ = Stream::from_fd(cmd.in_);
    for name in names.strings() {
        in_.printf(format_args!("{}-{}.pack\n", b(pack_prefix), b(name)));
    }
    if combine_cruft_below_size != 0 && cruft_expiration.is_none() {
        combine_small_cruft_packs(&mut in_, combine_cruft_below_size, existing);
    } else {
        for name in existing.non_kept_packs.strings().chain(existing.cruft_packs.strings()) {
            in_.printf(format_args!("-{}.pack\n", b(name)));
        }
    }
    for name in existing.kept_packs.strings() {
        in_.printf(format_args!("{}.pack\n", b(name)));
    }
    in_.close();

    finish_pack_objects_cmd(existing.repo.hash_algo(), opts, &mut cmd, names)
}
