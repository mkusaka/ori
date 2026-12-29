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
pub use curl::{curl, curl_info};

#[derive(Clone, Copy)]
pub enum ChildClass<'a> {
    Named(&'a str),
    Hook { name: &'a str, shell: bool },
}

impl<'a> From<&'a str> for ChildClass<'a> {
    fn from(name: &'a str) -> Self {
        Self::Named(name)
    }
}

pub enum Event<'a> {
    Builtin(&'a str, &'a [OsString]),
    Mode(&'a str),
    Parallel(usize),
    Region { category: &'a str, label: &'a str, leaving: bool, detail: Option<Detail<'a>> },
    Data { category: &'a str, key: &'a str, value: &'a str },
    ChildStart { id: usize, class: ChildClass<'a>, command: &'a mut Command },
    ChildExit { id: usize, pid: i64, code: i32, start: Instant },
}

type Sink = fn(Event<'_>);
type Encoding = fn(&str, &[u8], &[u8], &[u8]);
static ENCODING: OnceLock<Encoding> = OnceLock::new();

pub fn install_encoding(send: Encoding) {
    let _ = ENCODING.set(send);
}

pub fn encoding(context: &str, path: &[u8], label: &[u8], bytes: &[u8]) {
    if let Some(send) = ENCODING.get() {
        send(context, path, label, bytes);
    }
}

type Packet = fn(bool, &[u8]);
static PACKET: OnceLock<Packet> = OnceLock::new();
static PACK: OnceLock<fn(&[u8])> = OnceLock::new();

pub fn install_pack(send: fn(&[u8])) {
    let _ = PACK.set(send);
}

pub fn pack(bytes: &[u8]) {
    if let Some(send) = PACK.get() {
        send(bytes);
    }
}
type Refs = fn(std::fmt::Arguments<'_>);
static REFS: OnceLock<Refs> = OnceLock::new();

pub fn install_refs(send: Refs) {
    let _ = REFS.set(send);
}

pub fn refs_sink() -> Option<Refs> {
    REFS.get().copied()
}
static ADVERTISED: OnceLock<String> = OnceLock::new();

pub fn install_packet(send: Packet) {
    let _ = PACKET.set(send);
}

pub fn packet_sink() -> Option<Packet> {
    PACKET.get().copied()
}

thread_local! {
    static IDENTITY: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

pub fn packet_identity() -> Option<&'static str> {
    IDENTITY.get()
}

/// A command such as pull can dispatch fetch in the same process.
pub fn with_packet_identity<T>(name: &'static str, run: impl FnOnce() -> T) -> T {
    if packet_sink().is_none() {
        return run();
    }
    let previous = IDENTITY.replace(Some(name));
    let result = run();
    IDENTITY.set(previous);
    result
}

pub fn advertise(sid: String) {
    if !sid.is_empty() && sid.bytes().all(|b| b.is_ascii_graphic()) {
        let _ = ADVERTISED.set(sid);
    }
}

pub fn advertised_sid() -> Option<&'static str> {
    ADVERTISED.get().map(String::as_str)
}

/// Collect locally during traversal; merge once, never lock per tree.
#[derive(Default)]
pub struct Bloom {
    pub missing: usize,
    pub maybe: usize,
    pub negative: usize,
    pub false_positive: usize,
}
static BLOOM: OnceLock<fn(&Bloom)> = OnceLock::new();
type Metrics = fn(&str, &str, &[(&str, u64)]);
static METRICS: OnceLock<Metrics> = OnceLock::new();

/// Check before collecting optional diagnostics which require extra I/O.
pub fn wants_metrics() -> bool {
    METRICS.get().is_some()
}

pub fn install_metrics(send: Metrics) {
    let _ = METRICS.set(send);
}

/// A Trace2 data_json object, without any raw JSON from callers.
pub fn metrics(category: &str, key: &str, values: &[(&str, u64)]) {
    if let Some(send) = METRICS.get() {
        send(category, key, values);
    }
}

pub fn install_bloom(send: fn(&Bloom)) {
    let _ = BLOOM.set(send);
}

pub fn bloom() -> Option<Bloom> {
    BLOOM.get().map(|_| Bloom::default())
}

impl Drop for Bloom {
    fn drop(&mut self) {
        if (self.missing != 0 || self.maybe != 0 || self.negative != 0)
            && let Some(send) = BLOOM.get()
        {
            send(self);
        }
    }
}

type Counts = std::collections::BTreeMap<(&'static str, &'static str), u64>;
static COUNTS: std::sync::Mutex<Counts> = std::sync::Mutex::new(Counts::new());

pub fn count(category: &'static str, name: &'static str) {
    if SINK.get().is_some()
        && let Ok(mut counts) = COUNTS.lock()
    {
        let entry = counts.entry((category, name)).or_default();
        *entry = entry.saturating_add(1);
    }
}

pub fn take_counts() -> Counts {
    COUNTS.lock().map(|mut counts| std::mem::take(&mut *counts)).unwrap_or_default()
}

pub fn mode(name: &str) {
    emit(Event::Mode(name));
}

pub fn number(category: &str, key: &str, value: impl std::fmt::Display) {
    if let Some(send) = SINK.get() {
        send(Event::Data { category, key, value: &value.to_string() });
    }
}

pub fn data(category: &str, key: &str, value: &str) {
    emit(Event::Data { category, key, value });
}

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

#[derive(Clone, Copy)]
pub enum Detail<'a> {
    Path(&'a std::path::Path),
    Number(usize),
}

/// Regions are scoped to the calling thread, including early returns.
#[must_use]
pub struct Region<'a> {
    labels: Option<(&'a str, &'a str)>,
    detail: Option<Detail<'a>>,
    thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

pub fn region<'a>(category: &'a str, label: &'a str) -> Region<'a> {
    region_detail(category, label, None)
}

pub fn region_path<'a>(category: &'a str, label: &'a str, path: Option<&'a std::path::Path>) -> Region<'a> {
    region_detail(category, label, path.map(Detail::Path))
}

pub fn region_detail<'a>(category: &'a str, label: &'a str, detail: Option<Detail<'a>>) -> Region<'a> {
    let labels = SINK.get().map(|send| {
        send(Event::Region { category, label, detail, leaving: false });
        (category, label)
    });
    Region { labels, detail, thread: std::marker::PhantomData }
}

impl Drop for Region<'_> {
    fn drop(&mut self) {
        if let Some((category, label)) = self.labels {
            emit(Event::Region { category, label, detail: self.detail, leaving: true });
        }
    }
}

#[must_use]
pub struct Child(Option<(usize, Instant)>);

impl Child {
    /// Call just before spawn, after preparing the child environment.
    pub fn start<'a>(command: &mut Command, class: impl Into<ChildClass<'a>>) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self(SINK.get().map(|send| {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let start = Instant::now();
            send(Event::ChildStart { id, class: class.into(), command });
            (id, start)
        }))
    }

    pub fn finish(self, pid: Option<u32>, code: i32) {
        if let Some((id, start)) = self.0 {
            emit(Event::ChildExit { id, pid: pid.map_or(-1, i64::from), code, start });
        }
    }
}
