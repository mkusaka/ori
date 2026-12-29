//! Borrowed observations from the command and its workers. The CLI installs
//! a process-wide sink only when a destination is enabled.
use std::{
    ffi::OsString,
    process::Command,
    sync::{
        OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

mod curl;
pub mod target;
pub use curl::curl;

pub enum Event<'a> {
    Builtin(&'a str, &'a [OsString]),
    Mode(&'a str),
    Parallel(usize),
    Region { category: &'a str, label: &'a str, leaving: bool },
    Data { category: &'a str, key: &'a str, value: &'a str },
    ChildStart { id: usize, class: &'a str, command: &'a mut Command },
    ChildExit { id: usize, pid: i64, code: i32, start: Instant },
}

type Sink = fn(Event<'_>);
static SINK: OnceLock<Sink> = OnceLock::new();

pub fn install(sink: Sink) {
    let _ = SINK.set(sink);
}

pub fn emit(event: Event<'_>) {
    if let Some(send) = SINK.get() {
        send(event);
    }
}

pub fn builtin(name: &str, args: &[OsString]) {
    emit(Event::Builtin(name, args));
}

pub fn parallel(jobs: usize) {
    emit(Event::Parallel(jobs));
}

/// Regions are scoped to the calling thread, including early returns.
#[must_use]
pub struct Region<'a> {
    labels: Option<(&'a str, &'a str)>,
    thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub fn region<'a>(category: &'a str, label: &'a str) -> Region<'a> {
    let labels = SINK.get().map(|send| {
        send(Event::Region { category, label, leaving: false });
        (category, label)
    });
    Region { labels, thread: std::marker::PhantomData }
}

impl Drop for Region<'_> {
    fn drop(&mut self) {
        if let Some((category, label)) = self.labels {
            emit(Event::Region { category, label, leaving: true });
        }
    }
}

#[must_use]
pub struct Child(Option<(usize, Instant)>);

impl Child {
    /// Call just before spawn, after preparing the child environment.
    pub fn start(command: &mut Command, class: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self(SINK.get().map(|send| {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let start = Instant::now();
            send(Event::ChildStart { id, class, command });
            (id, start)
        }))
    }

    pub fn finish(self, pid: Option<u32>, code: i32) {
        if let Some((id, start)) = self.0 {
            emit(Event::ChildExit { id, pid: pid.map_or(-1, i64::from), code, start });
        }
    }
}
