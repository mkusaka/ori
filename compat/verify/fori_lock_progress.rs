//! A finite lock waiter facing arbitrary lock occupancy by other processes.
use verus_temporal_logic::{defs::*, rules::*};
use vstd::prelude::*;

verus! {
pub enum Wait { Pending(nat), Acquired, TimedOut }
pub struct State { pub wait: Wait, pub busy: bool }

pub open spec fn attempt() -> ActionPred<State> {
    |s: State, t: State| s.wait is Pending && t.busy == s.busy && if !s.busy {
        t.wait == Wait::Acquired
    } else if s.wait->Pending_0 == 0 {
        t.wait == Wait::TimedOut
    } else {
        t.wait is Pending && t.wait->Pending_0 < s.wait->Pending_0
    }
}
pub open spec fn next() -> ActionPred<State> {
    |s: State, t: State| t.wait == s.wait || attempt()(s, t)
}
pub open spec fn spec() -> TempPred<State> {
    always(lift_action(next())).and(weak_fairness(attempt()))
}
pub open spec fn waiting_at(n: nat) -> StatePred<State> { |s: State| s.wait == Wait::Pending(n) }
pub open spec fn waiting(n: nat) -> TempPred<State> { lift_state(waiting_at(n)) }
pub open spec fn done() -> StatePred<State> { |s: State| !(s.wait is Pending) }
pub open spec fn lower() -> spec_fn(nat, nat) -> bool { |d: nat, n: nat| d < n }
pub open spec fn ranks() -> spec_fn(nat) -> TempPred<State> { |d: nat| waiting(d) }
pub open spec fn progress(n: nat) -> TempPred<State> {
    lift_state(done()).or(tla_exists(|d: nat| lift_state(|_: State| lower()(d, n)).and(ranks()(d))))
}

proof fn each_turn(n: nat)
    ensures spec().entails(waiting(n).leads_to(progress(n))),
{
    let after = |s: State| done()(s) || (s.wait is Pending && s.wait->Pending_0 < n);
    assert forall |s: State, t: State| waiting_at(n)(s) && #[trigger] next()(s, t)
        && attempt()(s, t) implies after(t) by {};
    assert forall |s: State| #[trigger] waiting_at(n)(s) implies enabled(attempt())(s) by {
        let wait = if !s.busy { Wait::Acquired }
            else if n == 0 { Wait::TimedOut } else { Wait::Pending((n - 1) as nat) };
        assert(attempt()(s, State { wait, busy: s.busy }));
    };
    wf1(spec(), next(), attempt(), waiting_at(n), after);
    let smaller = |d: nat| lift_state(|_: State| lower()(d, n)).and(ranks()(d));
    assert forall |e: Execution<State>| lift_state(after).satisfied_by(e)
        implies #[trigger] progress(n).satisfied_by(e) by {
        if !done()(e.head()) {
            let d = e.head().wait->Pending_0;
            assert(smaller(d).satisfied_by(e));
            assert(exists|d: nat| #[trigger] smaller(d).satisfied_by(e));
            assert(tla_exists(smaller).satisfied_by(e));
        }
    };
    leads_to_weaken(spec(), waiting(n), lift_state(after), waiting(n), progress(n));
}

pub proof fn finite_wait_ends(n: nat)
    ensures spec().entails(ranks()(n).leads_to(lift_state(done()))),
{
    assert forall |r: nat| #![trigger ranks()(r)] spec().entails(ranks()(r).leads_to(progress(r))) by {
        each_turn(r);
    };
    well_founded_by_rank(lower(), |r: nat| r);
    leads_to_lattice(spec(), lower(), ranks(), lift_state(done()));
}

pub proof fn continuously_free_lock_is_acquired()
    ensures spec().entails(lift_state(|s: State| s.wait is Pending).and(
        always(lift_state(|s: State| !s.busy))).leads_to(lift_state(|s: State| s.wait == Wait::Acquired))),
{
    let pending = |s: State| s.wait is Pending && !s.busy;
    let acquired = |s: State| s.wait == Wait::Acquired;
    let free = always(lift_state(|s: State| !s.busy));
    let free_next = |s: State, t: State| next()(s, t) && !s.busy && !t.busy;
    let env = spec().and(free);
    assert(env.entails(always(lift_action(free_next)))) by {
        assert forall |e: Execution<State>| #[trigger] env.satisfied_by(e) implies
            always(lift_action(free_next)).satisfied_by(e) by {
            assert forall |i: nat| #[trigger] lift_action(free_next).satisfied_by(e.suffix(i)) by {
                assert(lift_action(next()).satisfied_by(e.suffix(i)));
                assert(lift_state(|s: State| !s.busy).satisfied_by(e.suffix(i)));
                assert(lift_state(|s: State| !s.busy).satisfied_by(e.suffix(i + 1)));
            };
        };
    }
    assert forall |s: State| #[trigger] pending(s) implies enabled(attempt())(s) by {
        assert(attempt()(s, State { wait: Wait::Acquired, busy: false }));
    };
    wf1(env, free_next, attempt(), pending, acquired);
    let p = lift_state(|s: State| s.wait is Pending).and(free);
    always_p_is_stable(lift_action(next()));
    always_p_is_stable(lift_state(|s: State| !s.busy));
    leads_to_is_stable(always(lift_state(enabled(attempt()))), lift_action(attempt()));
    assert forall |e: Execution<State>| spec().satisfied_by(e) implies
        #[trigger] p.leads_to(lift_state(acquired)).satisfied_by(e) by {
        assert(stable(always(lift_action(next()))).satisfied_by(e));
        assert(stable(weak_fairness(attempt())).satisfied_by(e));
        assert forall |i: nat| #[trigger] p.satisfied_by(e.suffix(i)) implies
            eventually(lift_state(acquired)).satisfied_by(e.suffix(i)) by {
            assert(always(lift_action(next())).satisfied_by(e.suffix(i)));
            assert(weak_fairness(attempt()).satisfied_by(e.suffix(i)));
            let tail = e.suffix(i);
            execution_equality(tail, tail.suffix(0));
            assert(free.satisfied_by(tail));
            assert(lift_state(|s: State| !s.busy).satisfied_by(tail));
            assert(env.satisfied_by(tail));
            assert(lift_state(pending).satisfied_by(tail));
            assert(env.implies(lift_state(pending).leads_to(lift_state(acquired))).satisfied_by(tail));
            assert(lift_state(pending).implies(eventually(lift_state(acquired))).satisfied_by(tail));
        };
    };
}
}
