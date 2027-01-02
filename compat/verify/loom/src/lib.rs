#![forbid(unsafe_code)]
#![cfg(test)]

use loom::{
    sync::{Arc, atomic::AtomicBool},
    thread,
};

#[path = "../../../../crates/fori/watch/src/macos/overflow.rs"]
mod overflow;

#[test]
fn gap_is_sticky() {
    let mut model = loom::model::Builder::new();
    model.max_threads = 2;
    model.max_permutations = None;
    model.max_duration = None;
    model.preemption_bound = None;
    model.checkpoint_file = None;
    model.check(|| {
        let lost = Arc::new(AtomicBool::new(false));
        let callback = Arc::clone(&lost);
        let producer = thread::spawn(move || overflow::mark(&callback));
        let first = overflow::seen(&lost);
        let second = overflow::seen(&lost);
        assert!(!first || second, "observed overflow was forgotten");
        producer.join().unwrap();
        assert!(overflow::seen(&lost), "completed overflow was forgotten");
    });
}
