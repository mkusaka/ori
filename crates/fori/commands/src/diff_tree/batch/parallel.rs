//! Only ordinary patches are independent. Drivers can have side effects;
//! pickaxe, stats and moved-line detection may need the entire queue.
use super::{Batches, Names, Options, Queue, Render};
use fori_core::{Error, HashKind, Result};

pub(super) fn workers<H: HashKind>(q: &Queue<H>, opts: &Options) -> usize {
    if q.pairs.len() < 256
        || !opts.anchors.is_empty()
        || opts.irreversible
        || !opts.patch
        || opts.quiet
        || opts.check
        || opts.names != Names::None
        || opts.summary()
        || opts.drivers.is_some()
        || opts.pickaxe.is_some()
        || opts.break_rewrites
        || opts.functions
        || !opts.ignored.is_empty()
        || opts.words.is_some()
        || opts.colour.enabled()
        || opts.moved.active()
        || opts.source.is_some()
        || opts.destination.is_some()
        || !opts.submodule_prefix.is_empty()
        || q.pairs.iter().any(|p| p.status == b'U' || p.old.mode == 0o160000 || p.new.mode == 0o160000)
    {
        return 1;
    }
    // Bound simultaneous object pages and scratch workspaces. Never split
    // a pack-ordered page across two readers.
    fori_core::threads((q.pairs.len() / 128).min(4))
}

pub(super) fn render<H: HashKind>(
    batches: &mut Batches<'_, H>,
    q: &Queue<H>,
    opts: &Options,
    out: &mut Render,
    workers: usize,
) -> Result<bool> {
    let size = q.pairs.len().div_ceil(64).div_ceil(workers).saturating_mul(64);
    let mut chunks = q.pairs.chunks(size);
    let Some(first) = chunks.next() else { return Ok(false) };
    // The full options include command-owned driver state. Workers receive
    // only the immutable settings needed to emit a plain patch.
    let (unified, prefixes, reverse) = (opts.unified, opts.prefixes, opts.reverse);
    let (full_index, binary_level, big_file_threshold) = (opts.full_index, opts.binary_level, opts.big_file_threshold);
    let (store, minimum, high, display) = (batches.store, batches.minimum, batches.high, batches.display_only);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for pairs in chunks {
            handles.push(
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        let mut local = Batches::new(store, minimum, high);
                        local.display_only = display;
                        let options = Options {
                            patch: true,
                            unified,
                            prefixes,
                            reverse,
                            full_index,
                            binary_level,
                            big_file_threshold,
                            ..Options::default()
                        };
                        let mut page = Render::default();
                        let changed = local.pairs(q, pairs, &options, &mut page, None)?;
                        Ok::<_, Error>((changed, page.patch))
                    })
                    .map_err(|e| Error::io("start diff worker", "diff", e))?,
            );
        }
        let mut changed = batches.pairs(q, first, opts, out, None)?;
        for handle in handles {
            let (hit, patch) = handle.join().map_err(|_| Error::invalid("diff worker failed"))??;
            out.patch.extend_from_slice(&patch);
            changed |= hit;
        }
        Ok(changed)
    })
}
