//! Repacking such that the packs form a geometric progression by the number of
//! objects. Ported from repack-geometry.c.

use crate::packfile::{PackedGit, repo_packs};
use crate::qsort::qsort_by_key;
use crate::repack::{ExistingPacks, PackObjectsArgs, pack_stem, repack_remove_redundant_pack};
use crate::string_list::StringList;
use crate::usage::b;

/// `struct pack_geometry`: the packs by the number of objects; those before the
/// split are to be combined.
#[derive(Default)]
pub struct PackGeometry {
    pub pack: Vec<&'static PackedGit>,
    pub split: usize,
    pub promisor_pack: Vec<&'static PackedGit>,
    pub promisor_split: usize,
    pub midx_layer_threshold: Option<u32>,
    pub midx_tip_rewritten: bool,
    pub split_factor: i32,
}

fn pack_geometry_weight(p: &'static PackedGit) -> u32 {
    if !p.open_pack_index() {
        die!("cannot open index for {}", b(&p.pack_name));
    }
    p.num_objects.get()
}

fn compute_pack_geometry_split(pack: &[&'static PackedGit], split_factor: i32) -> usize {
    if pack.is_empty() {
        return 0;
    }
    // The least weight that is allowed next to `weight`; the check for
    // overflows refuses every product with a negative factor.
    let least = |weight: u32| match weight {
        0 => Some(0),
        _ => u32::try_from(split_factor).ok()?.checked_mul(weight),
    };
    // First, count the number of packs (in descending order of size) which
    // already form a geometric progression.
    let mut i = pack.len() - 1;
    while i > 0 {
        let prev = pack[i - 1];
        let Some(min) = least(pack_geometry_weight(prev)) else {
            die!("pack {} too large to consider in geometric progression", b(&prev.pack_name));
        };
        if pack_geometry_weight(pack[i]) < min {
            break;
        }
        i -= 1;
    }

    let mut split = i;
    if split != 0 {
        // Move the split one to the right, since the top element in the
        // last-compared pair can't be in the progression. Only do this
        // when we split in the middle of the array (otherwise if we got
        // to the end, then the split is in the right place).
        split += 1;
    }

    // Then, anything to the left of 'split' must be in a new pack. But,
    // creating that new pack may cause packs in the heavy half to no longer
    // form a geometric progression.
    //
    // Compute an expected size of the new pack, and then determine how many
    // packs in the heavy half need to be joined into it (if any) to restore
    // the geometric progression.
    let mut total_size: u64 = pack[..split].iter().map(|p| u64::from(pack_geometry_weight(p))).sum();
    for ours in &pack[split..] {
        let min = u32::try_from(total_size).ok().and_then(least);
        let Some(min) = min else { die!("pack {} too large to roll up", b(&ours.pack_name)) };
        if pack_geometry_weight(ours) >= min {
            break;
        }
        split += 1;
        total_size += u64::from(pack_geometry_weight(ours));
    }
    split
}

impl PackGeometry {
    /// `pack_geometry_init()`
    pub fn init(&mut self, existing: &ExistingPacks, args: &PackObjectsArgs) {
        let m = existing.repo.objects().source().files().primary().packed.get_multi_pack_index();
        for p in repo_packs(existing.repo) {
            // When writing MIDX layers incrementally,
            // ignore packs unless they are in the most
            // recent MIDX layer *and* there are at least
            // 'midx_layer_threshold' packs in that layer.
            //
            // Otherwise 'p' is either in an older layer, or
            // the youngest layer does not have enough packs
            // to consider its packs as candidates for
            // repacking. In either of those cases we want
            // to ignore the pack.
            if let (Some(threshold), Some(m)) = (self.midx_layer_threshold, &m)
                && p.multi_pack_index.get()
                && (m.num_packs < threshold || !m.layer_contains_pack(p.basename()))
            {
                continue;
            }

            // When asked to only repack local packfiles we skip
            // over any packfiles that are borrowed from alternate
            // object directories.
            if args.local && !p.pack_local.get() {
                continue;
            }

            // Any pack that has its pack_keep bit set will
            // appear in existing.kept_packs, but
            // this saves us from doing a more expensive
            // check.
            //
            // The pack may be kept via the --keep-pack
            // option; check 'existing.kept_packs' to
            // determine whether to ignore it.
            if args.pack_kept_objects == Some(false)
                && (p.pack_keep.get() || existing.kept_packs.has_string(pack_stem(p)))
            {
                continue;
            }
            if p.is_cruft.get() {
                continue;
            }

            if p.pack_promisor.get() {
                self.promisor_pack.push(p);
            } else {
                self.pack.push(p);
            }
        }
        qsort_by_key(&mut self.pack, |p| pack_geometry_weight(p));
        qsort_by_key(&mut self.promisor_pack, |p| pack_geometry_weight(p));
    }

    /// `pack_geometry_split()`
    pub fn split(&mut self) {
        self.split = compute_pack_geometry_split(&self.pack, self.split_factor);
        self.promisor_split = compute_pack_geometry_split(&self.promisor_pack, self.split_factor);
        // During incremental MIDX/bitmap repacking, any packs
        // included in the rollup are either (a) not MIDX'd, or
        // (b) contained in the tip layer iff it has at least
        // the threshold number of packs.
        //
        // In the latter case, we can safely conclude that the
        // tip of the MIDX chain will be rewritten.
        self.midx_tip_rewritten |= self.pack[..self.split].iter().any(|p| p.multi_pack_index.get());
    }

    /// `pack_geometry_preferred_pack()`: the largest pack above the split line. In
    /// other words, it is the largest pack that does not get rolled up in
    /// the geometric repack.
    pub fn preferred_pack(&self) -> Option<&'static PackedGit> {
        // A pack that is not local would never be included in a
        // multi-pack index. We thus skip over any non-local packs.
        self.pack[self.split..].iter().rev().copied().find(|p| p.pack_local.get())
    }

    /// `pack_geometry_remove_redundant()`
    pub fn remove_redundant<T>(
        &self,
        names: &StringList<T>,
        existing: &ExistingPacks,
        packdir: &[u8],
        wrote_incremental_midx: bool,
    ) {
        for p in self.pack[..self.split].iter().chain(&self.promisor_pack[..self.promisor_split]) {
            if names.has_string(p.hash.get().to_string().as_bytes())
                || p.pack_keep.get()
                || existing.kept_packs.has_string(pack_stem(p))
            {
                continue;
            }
            repack_remove_redundant_pack(existing.repo, packdir, pack_stem(p), wrote_incremental_midx);
        }
    }
}
