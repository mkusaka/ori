//! Repacking of the objects that promisor remotes have. Ported from
//! repack-promisor.c.

use crate::odb::{ForEachObjectOptions, ODB_FOR_EACH_OBJECT_PROMISOR_ONLY};
use crate::oidset::OidSet;
use crate::pack_write::write_promisor_file;
use crate::repack::{GeneratedPack, PackObjectsArgs, prepare_pack_objects, read_pack_names};
use crate::repack_geometry::PackGeometry;
use crate::repository::Repository;
use crate::run_command::{ChildProcess, finish_command, start_command};
use crate::stdio::Stream;
use crate::string_list::StringList;
use crate::usage::b;
use crate::wrapper::{close, write_in_full};

fn finish_repacking_promisor_objects(
    repo: &'static Repository,
    cmd: &mut ChildProcess,
    names: &mut StringList<GeneratedPack>,
    packtmp: &[u8],
) {
    read_pack_names(repo.hash_algo(), cmd, &mut |name| {
        // pack-objects creates the .pack and .idx files, but not the
        // .promisor file. Create the .promisor file, which is empty.
        //
        // NEEDSWORK: fetch-pack sometimes generates non-empty
        // .promisor files containing the ref names and associated
        // hashes at the point of generation of the corresponding
        // packfile, but this would not preserve their contents. Maybe
        // concatenate the contents of all .promisor files instead of
        // just creating a new empty file.
        write_promisor_file(&[packtmp, b"-", name, b".promisor"].concat(), []);
        names.append(name).util = Some(GeneratedPack::populate(name, packtmp));
    });
    if finish_command(cmd) != 0 {
        die!("could not finish pack-objects to repack promisor objects");
    }
}

/// The objects of `to_drop` are being removed from the repository, so
/// omit them from the rebuilt promisor pack. Each such object is a
/// promisor object and therefore remains recoverable from the
/// promisor remote.
pub fn repack_promisor_objects(
    repo: &'static Repository,
    args: &PackObjectsArgs,
    names: &mut StringList<GeneratedPack>,
    packtmp: &[u8],
    to_drop: Option<&OidSet>,
) {
    let mut cmd = ChildProcess::new();
    prepare_pack_objects(&mut cmd, args, packtmp);
    cmd.in_ = -1;

    // NEEDSWORK: Giving pack-objects only the OIDs without any ordering
    // hints may result in suboptimal deltas in the resulting pack. See if
    // the OIDs can be sent with fake paths such that pack-objects can use a
    // {type -> existing pack order} ordering when computing deltas instead
    // of a {type -> size} ordering, which may produce better deltas.
    let opts = ForEachObjectOptions { flags: ODB_FOR_EACH_OBJECT_PROMISOR_ONLY, ..Default::default() };
    repo.objects().for_each_object(None, &opts, &mut |oid, _| {
        if to_drop.is_some_and(|to_drop| to_drop.contains(oid)) {
            return 0;
        }
        // The command is started if necessary.
        if cmd.in_ == -1 && start_command(&mut cmd) != 0 {
            die!("could not start pack-objects to repack promisor objects");
        }
        if !write_in_full(cmd.in_, oid.to_string().as_bytes()) || !write_in_full(cmd.in_, b"\n") {
            die!("failed to feed promisor objects to pack-objects");
        }
        0
    });

    if cmd.in_ == -1 {
        // No packed objects; cmd was never started
        return;
    }
    close(cmd.in_);
    finish_repacking_promisor_objects(repo, &mut cmd, names, packtmp);
}

pub fn pack_geometry_repack_promisors(
    repo: &'static Repository,
    args: &PackObjectsArgs,
    geometry: &PackGeometry,
    names: &mut StringList<GeneratedPack>,
    packtmp: &[u8],
) {
    if geometry.promisor_split == 0 {
        return;
    }

    let mut cmd = ChildProcess::new();
    prepare_pack_objects(&mut cmd, args, packtmp);
    cmd.arg("--stdin-packs");
    cmd.in_ = -1;
    if start_command(&mut cmd) != 0 {
        die!("could not start pack-objects to repack promisor packs");
    }

    let mut in_ = Stream::from_fd(cmd.in_);
    let (below, above) = geometry.promisor_pack.split_at(geometry.promisor_split);
    for p in below {
        in_.printf(format_args!("{}\n", b(p.basename())));
    }
    for p in above {
        in_.printf(format_args!("^{}\n", b(p.basename())));
    }
    in_.close();

    finish_repacking_promisor_objects(repo, &mut cmd, names, packtmp);
}
