//! F232: one loose object, one reuse and publication, one prune sweep.
#![feature(proc_macro_hygiene)]
#[path = "../../crates/fori/commands/src/prune_packed/decision.rs"]
mod eligibility;
#[path = "../../crates/fori/commands/src/prune/race.rs"]
mod race;
#[path = "../../crates/fori/odb/src/write/freshen.rs"]
mod freshen;

use vstd::prelude::*;

verus! {
enum Writer { Idle, Found, Renewed, Ready }
enum Event { Tick(int), Find, Renew, Confirm, Publish, Plan, Roots, Check, Unlink }

struct State {
    clock: int,
    cutoff: int,
    mtime: int,
    present: bool,
    writer: Writer,
    fresh_at: Option<int>,
    referenced: bool,
    plan: Option<int>,
    scanned: bool,
    marked: bool,
    checked: Option<int>,
    late: bool,
}

spec fn start(clock: int, cutoff: int, mtime: int) -> State {
    State { clock, cutoff, mtime, present: true, writer: Writer::Idle, fresh_at: None,
        referenced: false, plan: None, scanned: false, marked: false, checked: None, late: false }
}

// The full filesystem stamp is stronger than the mtime projected here.
// Model futimens on a detached descriptor as success without a named refresh.
spec fn next(s: State, event: Event) -> State {
    match event {
        Event::Tick(t) if t >= s.clock => State { clock: t, ..s },
        Event::Find if s.present && s.writer is Idle => State { writer: Writer::Found, ..s },
        Event::Renew if s.writer is Found => {
            if s.present {
                State { writer: Writer::Renewed, fresh_at: Some(s.clock), mtime: s.clock, ..s }
            } else {
                State { writer: Writer::Renewed, ..s }
            }
        },
        Event::Confirm if s.writer is Renewed && s.present => State { writer: Writer::Ready, ..s },
        Event::Publish if s.writer is Ready => State { referenced: true, ..s },
        Event::Plan if s.present && s.plan is None && s.mtime <= s.cutoff => State { plan: Some(s.mtime), ..s },
        Event::Roots if !s.scanned => State { scanned: true, marked: s.referenced, ..s },
        Event::Check if s.scanned && !s.marked && s.present && s.checked is None && s.plan == Some(s.mtime) => {
            State { checked: Some(s.mtime), ..s }
        },
        // This is a separate namespace operation, not compare-and-unlink.
        Event::Unlink if s.present && s.checked is Some => {
            State { present: false, late: s.checked != Some(s.mtime), ..s }
        },
        _ => s,
    }
}

spec fn sound(s: State) -> bool {
    &&& (s.plan is Some ==> s.plan->Some_0 <= s.cutoff)
    &&& (s.checked is Some ==> s.checked == s.plan && s.scanned && !s.marked)
    &&& (s.marked ==> s.scanned && s.present && s.checked is None)
    &&& (!s.present ==> s.checked is Some && s.late == (s.checked != Some(s.mtime)))
    &&& (s.fresh_at is Some ==> s.mtime == s.fresh_at->Some_0)
    &&& ((s.writer is Ready || s.writer is Renewed && s.present) ==> s.fresh_at is Some)
    &&& (s.referenced ==> s.writer is Ready)
}

proof fn interleaving(s: State, event: Event)
    requires sound(s),
    ensures sound(next(s, event)),
{}

proof fn initial(clock: int, cutoff: int, mtime: int)
    ensures sound(start(clock, cutoff, mtime)),
{}

proof fn protection(s: State)
    requires sound(s),
    ensures
        s.marked ==> s.present,
        (s.writer is Ready || s.referenced) && s.fresh_at is Some && s.fresh_at->Some_0 > s.cutoff
            ==> s.present || s.late,
{}

proof fn expired_generation_cannot_pass_check(s: State)
    requires sound(s), s.checked is None, s.mtime > s.cutoff,
    ensures next(s, Event::Check).checked is None,
{}

proof fn window_even_with_grace() {
    let a = next(start(20, 10, 1), Event::Plan);
    let b = next(next(a, Event::Roots), Event::Check);
    let c = next(next(next(b, Event::Find), Event::Renew), Event::Confirm);
    let d = next(next(c, Event::Publish), Event::Unlink);
    assert(d.referenced && !d.present && d.late && d.fresh_at == Some(20));
}

proof fn immediate_expiry_without_a_late_stamp_change() {
    let a = next(next(next(start(20, 20, 1), Event::Find), Event::Renew), Event::Confirm);
    let b = next(next(next(a, Event::Plan), Event::Roots), Event::Check);
    let c = next(next(b, Event::Publish), Event::Unlink);
    assert(c.referenced && !c.present && !c.late);
}

fn age(mtime: i64, cutoff: u64) -> (r: bool)
    ensures r == (mtime <= cutoff),
{
    eligibility::old(mtime, cutoff)
}

fn reuse(renewed: bool, named: bool) -> (r: bool)
    ensures r == (renewed && named),
{
    freshen::reused(renewed, || -> (r: bool) ensures r == named { named })
}

fn dispatch(stamp: Result<(), u8>, unlink: Result<(), u8>) -> (r: Result<(), u8>)
    ensures r == if stamp is Ok { unlink } else { stamp },
{
    race::after_stamp(stamp, || -> (r: Result<(), u8>) ensures r == unlink { unlink })
}
}
