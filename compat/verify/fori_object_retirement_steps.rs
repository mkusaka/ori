//! One object (possibly a transitive dependency), two writers and two collectors.
//! Prune moves an unreachable loose copy aside, looks again and only then
//! removes it; a copy left aside is given its name back by a later collector.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/prune_packed/decision.rs"]
mod age;
#[path = "../../crates/fori/commands/src/prune/race.rs"]
mod race;
#[path = "../../crates/fori/commands/src/repack/retirement.rs"]
mod retirement;
#[path = "../../crates/fori/odb/src/write/freshen.rs"]
mod freshen;
use vstd::prelude::*;

verus! {
enum Root { Ref, Index, Reflog, Worktree }
enum Writer { Fori, Git }
enum Copy { Loose, Packed }
enum Event {
    Clock(int), Open(Writer, Copy), Touch(Writer), Confirm(Writer), Release(Writer),
    PublishRoot(Root), ReadRoot(Root), InstallLoose,
    ReadCandidate, CompareLoose, MoveAside, CompareAside, UnlinkAside, Restore,
    InstallPack, InstallIndex, CompareDuplicate(nat), UnlinkDuplicate(nat),
    CompareOldIndex, HideOldIndex, CompareOldPack, UnlinkOldPack, RestoreOldIndex,
    StopPrune, StopRepack,
}

struct State {
    now: int, cutoff: int,
    loose: bool, loose_stamp: int,
    old_pack: bool, old_index: bool, old_stamp: int,
    new_pack: bool, new_index: bool,
    found: Map<Writer, Copy>, renewed: Map<Writer, int>, using: Map<Writer, int>,
    roots: Set<Root>, marked: bool,
    plan: Option<int>, loose_checked: Option<int>,
    aside: bool, aside_stamp: int, aside_checked: bool,
    duplicate: Option<nat>, old_index_checked: bool, old_pack_checked: bool,
    pruning: bool, repacking: bool,
}

spec fn start(loose: bool, packed: bool) -> State {
    State { now: 20, cutoff: 10, loose, loose_stamp: 1, old_pack: packed, old_index: packed,
        old_stamp: 1, new_pack: false, new_index: false, found: Map::empty(), renewed: Map::empty(),
        using: Map::empty(), roots: Set::empty(), marked: false, plan: None, loose_checked: None,
        aside: false, aside_stamp: 0, aside_checked: false,
        duplicate: None, old_index_checked: false, old_pack_checked: false, pruning: true, repacking: true }
}

spec fn available(s: State) -> bool { s.loose || s.old_index || s.new_index }
// Readable now, or complete under the private name that a collector restores.
spec fn kept(s: State) -> bool { available(s) || s.aside }
spec fn searchable(s: State, copy: Copy) -> bool { if copy is Loose { s.loose } else { s.old_index } }
spec fn still_named(s: State, copy: Copy) -> bool { if copy is Loose { s.loose } else { s.old_pack } }
spec fn recent(s: State, w: Writer, grace: int) -> bool {
    s.using.dom().contains(w) && 0 <= s.now - s.using[w] < grace
}
spec fn needed(s: State, grace: int) -> bool {
    !s.roots.is_empty() || exists|w: Writer| #[trigger] recent(s,w,grace)
}

// Writes/installs are final syscall effects. A complete private file is a
// premise of install, not stronger behavior ascribed to rename or link.
spec fn next(s: State, e: Event) -> State {
    match e {
        Event::Clock(t) if t >= s.now => State { now: t, ..s },
        Event::Open(w,c) if !s.found.dom().contains(w) && searchable(s,c) =>
            State { found: s.found.insert(w,c), ..s },
        // fori renews through its open descriptor, also after a move.
        Event::Touch(Writer::Fori) if s.found.dom().contains(Writer::Fori)
            && !s.renewed.dom().contains(Writer::Fori) && s.found[Writer::Fori] is Loose
            && !s.loose && s.aside =>
            State { renewed: s.renewed.insert(Writer::Fori,s.now), aside_stamp: s.now, ..s },
        Event::Touch(w) if s.found.dom().contains(w) && !s.renewed.dom().contains(w)
            && still_named(s,s.found[w]) => {
            let touched = State { renewed: s.renewed.insert(w,s.now), ..s };
            if s.found[w] is Loose { State { loose_stamp: s.now, ..touched } }
            else { State { old_stamp: s.now, ..touched } }
        },
        Event::Confirm(w) if s.renewed.dom().contains(w) && searchable(s,s.found[w]) =>
            State { using: s.using.insert(w,s.renewed[w]), ..s },
        Event::Release(w) => State { using: s.using.remove(w), ..s },
        Event::PublishRoot(root) if available(s) => State { roots: s.roots.insert(root), ..s },
        Event::ReadRoot(root) if s.pruning && s.roots.contains(root) && s.loose_checked is None =>
            State { marked: true, ..s },
        Event::InstallLoose if !s.loose => State { loose: true, loose_stamp: s.now, ..s },
        Event::ReadCandidate if s.pruning && s.loose && s.loose_stamp <= s.cutoff =>
            State { plan: Some(s.loose_stamp), ..s },
        Event::CompareLoose if s.pruning && s.loose && !s.marked && s.plan == Some(s.loose_stamp) =>
            State { loose_checked: s.plan, ..s },
        Event::MoveAside if s.pruning && s.loose && !s.aside && s.loose_checked is Some =>
            State { loose: false, loose_checked: None, aside: true, aside_stamp: s.loose_stamp, ..s },
        Event::CompareAside if s.pruning && s.aside && s.plan == Some(s.aside_stamp) =>
            State { aside_checked: true, ..s },
        Event::UnlinkAside if s.pruning && s.aside && s.aside_checked =>
            State { aside: false, aside_checked: false, ..s },
        // The same collector after a failed second look, or a later one.
        Event::Restore if s.aside && !s.loose =>
            State { loose: true, loose_stamp: s.aside_stamp, aside: false, aside_checked: false, ..s },
        Event::InstallPack if s.repacking => State { new_pack: true, ..s },
        Event::InstallIndex if s.repacking && s.new_pack => State { new_index: true, ..s },
        Event::CompareDuplicate(w) if s.pruning && w < 4 && s.loose && s.new_index =>
            State { duplicate: Some(w), ..s },
        Event::UnlinkDuplicate(w) if s.pruning && s.duplicate == Some(w) =>
            State { loose: false, duplicate: None, ..s },
        Event::CompareOldIndex if s.repacking && s.old_index && s.new_index =>
            State { old_index_checked: true, ..s },
        Event::HideOldIndex if s.repacking && s.old_index_checked => State { old_index: false, ..s },
        Event::CompareOldPack if s.repacking && !s.old_index && s.new_index =>
            State { old_pack_checked: true, ..s },
        Event::UnlinkOldPack if s.repacking && s.old_pack_checked => State { old_pack: false, ..s },
        Event::RestoreOldIndex if s.repacking && s.old_pack =>
            State { old_index: true, old_pack_checked: false, ..s },
        Event::StopPrune => State { pruning: false, ..s },
        Event::StopRepack => State { repacking: false, ..s },
        _ => s,
    }
}

// A confirmed writer keeps a copy that no pending removal can take.
spec fn holds(s: State, w: Writer) -> bool {
    ||| s.new_index
    ||| s.found[w] is Packed && s.old_index
    ||| s.found[w] is Loose && s.loose && s.loose_stamp >= s.using[w]
    ||| s.found[w] is Loose && s.aside && s.aside_stamp >= s.using[w] && !s.aside_checked
}
spec fn inv(s: State) -> bool {
    &&& s.cutoff < 20 <= s.now
    &&& (s.loose_checked is Some ==> s.loose_checked->Some_0 <= s.cutoff)
    &&& (s.plan is Some ==> s.plan->Some_0 <= s.cutoff)
    &&& (s.aside_checked ==> s.aside && s.plan is Some)
    &&& (s.old_index ==> s.old_pack)
    &&& (s.new_index ==> s.new_pack)
    &&& (s.duplicate is Some || s.old_index_checked || s.old_pack_checked ==> s.new_index)
    &&& (s.old_pack_checked ==> !s.old_index)
    &&& (s.marked ==> s.loose_checked is None)
    &&& s.loose_stamp <= s.now
    &&& s.aside_stamp <= s.now
    &&& forall|w: Writer| #[trigger] s.renewed.dom().contains(w) ==>
        s.found.dom().contains(w) && 20 <= s.renewed[w] <= s.now
        && (s.found[w] is Loose && !s.new_index ==>
            (s.loose ==> s.loose_stamp >= s.renewed[w])
            && (!s.loose && s.aside ==> s.aside_stamp >= s.renewed[w]))
    &&& forall|w: Writer| #[trigger] s.using.dom().contains(w) ==>
        s.renewed.dom().contains(w) && s.using[w] == s.renewed[w] && holds(s,w)
}
proof fn initial(loose: bool, packed: bool)
    ensures inv(start(loose, packed)),
{}
proof fn inductive(s: State, e: Event)
    requires inv(s),
    ensures inv(next(s,e)),
{
    let t = next(s,e);
    assert forall|w: Writer| #[trigger] t.using.dom().contains(w) implies holds(t,w) by {
        if s.using.dom().contains(w) {
            assert(s.renewed.dom().contains(w));
        } else {
            assert(t.renewed.dom().contains(w));
        }
    };
}

// No confirmed reuse is lost, whatever the expiry plan had observed.
proof fn reused_copy(s: State, w: Writer)
    requires inv(s), s.using.dom().contains(w),
    ensures kept(s),
{
    assert(s.renewed.dom().contains(w));
    assert(holds(s,w));
}

// The last kept copy goes only at the removal of the checked moved file.
proof fn last_copy(s: State, e: Event)
    requires inv(s), kept(s),
    ensures !kept(next(s,e)) ==> e is UnlinkAside && s.aside_checked,
{}

proof fn renewed_after_last_look() {
    let p = next(next(start(true,false), Event::ReadCandidate), Event::CompareLoose);
    let w = next(next(next(p, Event::Open(Writer::Git,Copy::Loose)),
        Event::Touch(Writer::Git)), Event::Confirm(Writer::Git));
    let r = next(w, Event::PublishRoot(Root::Ref));
    let s = next(next(next(r, Event::MoveAside), Event::CompareAside), Event::UnlinkAside);
    assert(!s.aside_checked && s.aside && s.roots.contains(Root::Ref));
    let back = next(next(s, Event::StopPrune), Event::Restore);
    assert(available(back));
}

// Publishing a root without naming the object for reuse renews nothing.
proof fn direct_root_does_not_renew() {
    let p = next(next(start(true,false), Event::ReadCandidate), Event::CompareLoose);
    let r = next(p, Event::PublishRoot(Root::Index));
    let lost = next(next(next(r, Event::MoveAside), Event::CompareAside), Event::UnlinkAside);
    assert(!lost.roots.is_empty() && !kept(lost) && lost.loose_stamp <= lost.cutoff);
}

fn gates(old: bool, rooted: bool, same: bool, renewed: bool, named: bool, unchanged: bool)
    -> (r: (bool, bool, Result<(), u8>, bool))
    ensures r == (old || rooted, renewed && named, if same { Ok(()) } else { Err(1u8) }, unchanged),
{
    let removed = race::moved(unchanged,
        || -> (r: bool) ensures r { true }, || -> (r: bool) ensures !r { false });
    let candidate = age::candidate(if old { 1 } else { 2 }, 1,
        || -> (r: bool) ensures r == rooted { rooted });
    let reused = freshen::reused(renewed, || -> (r: bool) ensures r == named { named });
    let remove = race::after_stamp(if same { Ok(()) } else { Err(1u8) },
        || -> (r: Result<(), u8>) ensures r == Ok(()) { Ok(()) });
    (candidate, reused, remove, removed)
}

fn retire(current: bool, index_absent: bool, bitmap_absent: bool) -> (r: Result<bool, u8>)
    ensures r == Ok(current && index_absent && bitmap_absent),
{
    retirement::unpublished(current,
        || -> (r: Result<bool, u8>) ensures r == Ok(index_absent) { Ok(index_absent) },
        || -> (r: Result<bool, u8>) ensures r == Ok(bitmap_absent) { Ok(bitmap_absent) })
}
}
