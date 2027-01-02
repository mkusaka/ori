//! Four distinct regular files with edited bytes owed to the user.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/work/src/checkout/order.rs"]
mod order;
use vstd::prelude::*;

verus! {
enum Path { Edit, Empty, Draft, Output }
struct Leaf {
    path: Path, saved: bool, verified: bool, checked_output: bool,
    durable_path: bool, durable_saved: bool,
}
struct Checkout { leaves: Seq<Leaf>, index_ready: bool, published: bool, stopped: bool }
enum FileCall { Save, ReadSaved, Create, Write, ReadOutput, UnlinkOutput, Restore, FlushPath, FlushSaved }
enum Call { File(int, FileCall), WriteIndex, RenameIndex, Stop }

spec fn start() -> Checkout {
    Checkout { leaves: Seq::new(4, |_: int| Leaf { path: Path::Edit, saved: false,
        verified: false, checked_output: false, durable_path: true, durable_saved: false }),
        index_ready: false, published: false, stopped: false }
}

spec fn file(s: Leaf, e: FileCall) -> Leaf {
    match e {
        FileCall::Save if s.path is Edit && !s.saved => Leaf { path: Path::Empty, saved: true, ..s },
        FileCall::ReadSaved if s.saved => Leaf { verified: true, ..s },
        FileCall::Create if s.path is Empty && s.verified => Leaf { path: Path::Draft, ..s },
        FileCall::Write if s.path is Draft => Leaf { path: Path::Output, ..s },
        FileCall::ReadOutput if s.path is Output => Leaf { checked_output: true, ..s },
        FileCall::UnlinkOutput if s.checked_output =>
            Leaf { path: Path::Empty, checked_output: false, ..s },
        FileCall::Restore if s.saved && s.path is Empty =>
            Leaf { path: Path::Edit, saved: false, verified: false, ..s },
        FileCall::FlushPath => Leaf { durable_path: s.path is Edit, ..s },
        FileCall::FlushSaved => Leaf { durable_saved: s.saved, ..s },
        _ => s,
    }
}

spec fn output_ready(s: Checkout) -> bool {
    forall|i: int| 0 <= i < 4 ==> #[trigger] s.leaves[i].path is Output
}
spec fn next(s: Checkout, e: Call) -> Checkout {
    if s.stopped { s }
    else { match e {
        Call::File(i,e) if 0 <= i < 4 && !s.published => {
            let leaves = s.leaves.update(i, file(s.leaves[i], e));
            Checkout { leaves, index_ready: false, ..s }
        },
        Call::WriteIndex if output_ready(s) => Checkout { index_ready: true, ..s },
        Call::RenameIndex if s.index_ready => Checkout { published: true, ..s },
        Call::Stop => Checkout { stopped: true, ..s },
        _ => s,
    } }
}

spec fn owes(s: Leaf) -> bool {
    (s.path is Edit || s.saved)
        && (s.verified ==> s.saved) && (s.checked_output ==> s.path is Output && s.saved)
}
spec fn inv(s: Checkout) -> bool {
    s.leaves.len() == 4 && (forall|i: int| 0 <= i < 4 ==> #[trigger] owes(s.leaves[i]))
        && (s.index_ready || s.published ==> output_ready(s))
}
proof fn initial()
    ensures inv(start()),
{
    assert forall|i: int| 0 <= i < 4 implies #[trigger] owes(start().leaves[i]) by {};
}
proof fn interleaving(s: Checkout, e: Call)
    requires inv(s),
    ensures inv(next(s,e)),
{
    let t = next(s,e);
    assert forall|i: int| 0 <= i < 4 implies #[trigger] owes(t.leaves[i]) by {
        assert(owes(s.leaves[i]));
    };
}

// Initial edited data is durable. Each directory independently replays or
// loses its post-flush changes; same-directory atomic recovery is not assumed
// for this cross-directory rename. Output bytes never satisfy this obligation.
spec fn recovered_edit(l: Leaf, keep_path: bool, keep_saved: bool) -> bool {
    (if keep_path { l.path is Edit } else { l.durable_path })
        || (if keep_saved { l.saved } else { l.durable_saved })
}
proof fn cross_directory_loss() {
    let after = next(start(), Call::File(0, FileCall::Save));
    let stopped = next(after, Call::Stop);
    assert(owes(stopped.leaves[0]));
    assert(!recovered_edit(stopped.leaves[0], true, false));
}

fn release_admission(local: bool, published: bool, opened: bool, deletion: bool) -> (r: bool)
    ensures r == ((!local || published) && (opened || (published && deletion))),
{
    order::release(local, published, opened, deletion)
}
}
