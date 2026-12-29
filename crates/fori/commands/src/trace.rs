//! Command-owned Trace2 streams. Keep the observations private until we
//! know that the driver has not refused this invocation.
use fori_core::trace::target;

use fori_core::{FileDigest, HashKind, Sha1, trace::Event};
use fori_repo::{Config, Layout, Pattern, Scope};
use jiff::Timestamp;
use std::{
    env,
    ffi::{OsStr, OsString},
    fmt::Write,
    os::unix::ffi::OsStrExt,
    sync::{Mutex, OnceLock},
    time::Instant,
};

static ACTIVE: OnceLock<Mutex<Session>> = OnceLock::new();

fn with(f: impl FnOnce(&mut Session)) {
    if let Some(active) = ACTIVE.get()
        && let Ok(mut session) = active.lock()
    {
        f(&mut session);
    }
}

fn setting(config: &Config, var: &str, key: &str) -> Option<String> {
    env::var(var).ok().or_else(|| {
        config.raw(key)?;
        config
            .entries()
            .rev()
            .find(|(src, k, _)| matches!(src.scope, Scope::System | Scope::Global) && *k == key.as_bytes())
            .and_then(|(_, _, v)| v.map(|b| String::from_utf8_lossy(b).into_owned()))
    })
}

fn enabled(value: &str) -> bool {
    !["", "0", "false", "no", "off"].iter().any(|v| value.eq_ignore_ascii_case(v))
}

#[derive(Default)]
struct Stream {
    target: String,
    brief: bool,
    lines: Vec<String>,
}

impl Stream {
    fn new(cfg: &Config, var: &str, key: &str, brief_var: &str, brief_key: &str) -> Self {
        let Some(target) = setting(cfg, var, key).filter(|s| enabled(s)) else { return Self::default() };
        let brief = setting(cfg, brief_var, brief_key).is_some_and(|s| enabled(&s));
        Self { target, brief, lines: Vec::new() }
    }
    fn on(&self) -> bool {
        !self.target.is_empty()
    }
}

struct Session {
    normal: Stream,
    perf: Stream,
    event: Stream,
    setup: Stream,
    legacy: Stream,
    performance: Stream,
    sid: String,
    hierarchy: String,
    start: Instant,
    limit: usize,
    nesting: usize,
    debug: bool,
    redact: bool,
}

fn sid() -> String {
    let parent = env::var("GIT_TRACE2_PARENT_SID").unwrap_or_default();
    let host = fori_repo::hostname().map_or_else(
        || "Localhost".to_owned(),
        |host| {
            let mut digest = <Sha1 as HashKind>::File::default();
            digest.update(host.as_bytes());
            format!("H{:.8}", digest.finish().to_string())
        },
    );
    let stamp = Timestamp::now().strftime("%Y%m%dT%H%M%S%.6fZ").to_string();
    let sep = if parent.is_empty() { "" } else { "/" };
    format!("{parent}{sep}{stamp}-{host}-P{:08x}", std::process::id())
}

fn json(text: &str) -> String {
    let mut result = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' | '"' => {
                result.push('\\');
                result.push(c);
            }
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            '\t' => result.push_str("\\t"),
            c if c < ' ' => {
                let _ = write!(result, "\\u{:04x}", u32::from(c));
            }
            _ => result.push(c),
        }
    }
    result.push('"');
    result
}

fn redact(text: &str) -> String {
    let mut out = String::new();
    let mut tail = text;
    while let Some((before, rest)) = tail.split_once("://") {
        out.push_str(before);
        out.push_str("://");
        let authority = rest.split(['/', '?', '#', ' ', '\t', '\n']).next().unwrap_or_default();
        if let Some((info, _)) = authority.rsplit_once('@')
            && let Some((user, _)) = info.split_once(':')
        {
            out.push_str(user);
            out.push_str(":<REDACTED>");
            tail = rest.strip_prefix(info).unwrap_or(rest);
        } else {
            tail = rest;
        }
    }
    out.push_str(tail);
    out
}

pub(super) fn alias(name: &OsStr, args: &[OsString], shell: bool) {
    with(|s| {
        let name = name.to_string_lossy();
        let (words, argv) = s.argv(args.iter().map(OsString::as_os_str));
        s.record(
            "alias",
            &format!("alias {name} -> {words}"),
            &format!("alias:{name} argv:[{words}]"),
            &format!("\"alias\":{},\"argv\":{argv}", json(&name)),
            Default::default(),
        );
        if shell {
            s.name("_run_shell_alias_");
        } else if s.legacy.on() {
            s.legacy
                .lines
                .push(format!("{}trace: alias expansion: {name} => {words}\n", legacy_prefix(s.legacy.brief)));
        }
    });
}

pub(super) fn local(config: &Config) {
    with(|s| s.params(config, true));
}

pub(super) fn begin(config: &Config, layout: Option<&Layout>, name: &str) {
    if ACTIVE.get().is_some() {
        with(|s| s.name(name));
        return;
    }
    let normal = Stream::new(config, "GIT_TRACE2", "trace2.normaltarget", "GIT_TRACE2_BRIEF", "trace2.normalbrief");
    let perf = Stream::new(config, "GIT_TRACE2_PERF", "trace2.perftarget", "GIT_TRACE2_PERF_BRIEF", "trace2.perfbrief");
    let event =
        Stream::new(config, "GIT_TRACE2_EVENT", "trace2.eventtarget", "GIT_TRACE2_EVENT_BRIEF", "trace2.eventbrief");
    let legacy = Stream::new(config, "GIT_TRACE", "", "GIT_TRACE_BARE", "");
    let setup = Stream::new(config, "GIT_TRACE_SETUP", "", "GIT_TRACE_BARE", "");
    let performance = Stream::new(config, "GIT_TRACE_PERFORMANCE", "", "GIT_TRACE_BARE", "");
    if !(normal.on() || perf.on() || event.on() || setup.on() || legacy.on() || performance.on()) {
        return;
    }
    let mut s = Session {
        normal,
        perf,
        event,
        setup,
        legacy,
        performance,
        start: Instant::now(),
        sid: sid(),
        hierarchy: env::var("GIT_TRACE2_PARENT_NAME").unwrap_or_default(),
        nesting: setting(config, "GIT_TRACE2_EVENT_NESTING", "trace2.eventnesting")
            .and_then(|v| v.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or(2),
        limit: setting(config, "GIT_TRACE2_MAX_FILES", "trace2.maxfiles")
            .and_then(|v| v.parse().ok())
            .unwrap_or_default(),
        debug: setting(config, "GIT_TRACE2_DST_DEBUG", "trace2.destinationdebug").is_some_and(|s| enabled(&s)),
        redact: env::var("GIT_TRACE2_REDACT").map_or(true, |v| enabled(&v)),
    };
    let (args, argv) = s.argv(env::args_os().collect::<Vec<_>>().iter().map(OsString::as_os_str));
    s.record("version", "version 2.98.0", "2.98.0", r#""evt":"4","exe":"2.98.0""#, Default::default());
    s.record("start", &format!("start {args}"), &args, &format!("\"argv\":{argv}"), s.timed());
    if let Some(layout) = layout {
        s.repository(layout);
    }
    s.name(name);
    s.params(config, false);
    if ACTIVE.set(Mutex::new(s)).is_ok() {
        fori_core::trace::install(|e| with(|s| s.observe(e)));
    }
}

#[derive(Default)]
struct Columns<'a> {
    abs: Option<f64>,
    rel: Option<f64>,
    category: &'a str,
    repo: &'a str,
    nesting: usize,
}

thread_local! {
    static REGIONS: std::cell::RefCell<Vec<Instant>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Session {
    fn timed(&self) -> Columns<'static> {
        Columns { abs: Some(self.start.elapsed().as_secs_f64()), ..Default::default() }
    }

    fn argv<'a>(&self, args: impl Iterator<Item = &'a OsStr>) -> (String, String) {
        let args: Vec<_> = args
            .map(|v| if self.redact { OsString::from(redact(&v.to_string_lossy())) } else { v.to_owned() })
            .collect();
        let bytes = crate::alias::trace_line("", args.iter().map(OsString::as_os_str));
        let words = String::from_utf8_lossy(&bytes).trim_start_matches("trace: : ").trim_end().to_owned();
        let array = args.iter().map(|s| json(&s.to_string_lossy())).collect::<Vec<_>>().join(",");
        (words, format!("[{array}]"))
    }

    #[track_caller]
    fn record(&mut self, kind: &str, normal: &str, perf: &str, fields: &str, cols: Columns<'_>) {
        let now = Timestamp::now();
        let location = std::panic::Location::caller();
        let line = location.line();
        let header = |width| {
            let time = now.to_zoned_datetime(jiff::tz::TimeZone::system());
            format!("{} {:<width$}", time.strftime("%H:%M:%S%.6f"), format!("trace.rs:{line}"))
        };
        if self.normal.on() && !normal.is_empty() {
            let prefix = if self.normal.brief { String::new() } else { header(34) };
            self.normal.lines.push(format!("{prefix}{normal}\n"));
        }
        if self.perf.on() {
            let prefix = if self.perf.brief { String::new() } else { format!("{} | ", header(28)) };
            let depth = self.sid.matches('/').count();
            let time = |t: Option<f64>| t.map_or_else(String::new, |v| format!("{v:.6}"));
            self.perf.lines.push(format!(
                "{prefix}d{depth} | {:24} | {kind:12} | {:3} | {:>9} | {:>9} | {:12.12} | {perf}\n",
                "main",
                cols.repo,
                time(cols.abs),
                time(cols.rel),
                cols.category
            ));
        }
        if self.event.on() && cols.nesting <= self.nesting {
            let mut text = format!(r#"{{"event":"{kind}","sid":{},"thread":"main""#, json(&self.sid));
            if !self.event.brief || matches!(kind, "version" | "atexit") {
                let _ = write!(text, ",\"time\":\"{now:.6}\"");
            }
            if !self.event.brief {
                let _ = write!(text, ",\"file\":\"trace.rs\",\"line\":{line}");
            }
            if let Some(t) = cols.abs
                && matches!(kind, "start" | "exit" | "atexit" | "data")
            {
                let _ = write!(text, ",\"t_abs\":{t:.6}");
            }
            if let Some(t) = cols.rel {
                let _ = write!(text, ",\"t_rel\":{t:.6}");
            }
            let _ = writeln!(text, ",{fields}}}");
            self.event.lines.push(text);
        }
    }

    fn name(&mut self, name: &str) {
        if !self.hierarchy.is_empty() {
            self.hierarchy.push('/');
        }
        self.hierarchy.push_str(name);
        let label = format!("{name} ({})", self.hierarchy);
        self.record(
            "cmd_name",
            &format!("cmd_name {label}"),
            &label,
            &format!("\"name\":{},\"hierarchy\":{}", json(name), json(&self.hierarchy)),
            Default::default(),
        );
    }

    fn params(&mut self, cfg: &Config, local_only: bool) {
        if let Some(keys) = setting(cfg, "GIT_TRACE2_CONFIG_PARAMS", "trace2.configparams") {
            let patterns: Vec<_> = keys.split(',').map(|k| Pattern::new(k.as_bytes(), false, true)).collect();
            for (src, k, v) in cfg.entries().filter(|(_, k, _)| patterns.iter().any(|p| p.matches(k))) {
                if local_only && src.scope != Scope::Local {
                    continue;
                }
                let scope = format!("{:?}", src.scope).to_ascii_lowercase();
                self.param(&scope, &String::from_utf8_lossy(k), v.map(String::from_utf8_lossy).as_deref());
            }
        }
        if !local_only && let Some(keys) = setting(cfg, "GIT_TRACE2_ENV_VARS", "trace2.envvars") {
            for key in keys.split(',').filter(|k| !k.is_empty() && !k.contains('=')) {
                if let Some(v) = env::var_os(key) {
                    self.param("command", key, Some(&v.to_string_lossy()));
                }
            }
        }
    }

    fn param(&mut self, scope: &str, key: &str, value: Option<&str>) {
        let category = format!("scope:{scope}");
        let mut fields = format!("\"scope\":{},\"param\":{}", json(scope), json(key));
        let mut normal = format!("def_param {category} {key}");
        let mut perf = key.to_owned();
        if let Some(v) = value {
            let v = if self.redact { redact(v) } else { v.to_owned() };
            let _ = write!(fields, ",\"value\":{}", json(&v));
            let _ = write!(normal, "={v}");
            let _ = write!(perf, ":{v}");
        }
        self.record("def_param", &normal, &perf, &fields, Columns { category: &category, ..Default::default() });
    }

    fn repository(&mut self, layout: &Layout) {
        if let Some(tree) = &layout.worktree {
            let path = tree.to_string_lossy();
            self.record(
                "def_repo",
                &format!("worktree {path}"),
                &format!("worktree:{path}"),
                &format!("\"repo\":1,\"worktree\":{}", json(&path)),
                Columns { repo: "r1", ..Default::default() },
            );
        }
        if self.setup.on() {
            let root = layout.worktree.as_ref().unwrap_or(&layout.git_dir);
            let relative = |p: &std::path::Path| {
                let v = p.strip_prefix(root).unwrap_or(p);
                if v.as_os_str().is_empty() { ".".into() } else { v.display().to_string() }
            };
            let tree = layout.worktree.as_ref().map_or_else(|| "(null)".into(), |p| p.display().to_string());
            let prefix =
                if layout.prefix.is_empty() { "(null)".into() } else { String::from_utf8_lossy(&layout.prefix) };
            for (key, value) in [
                ("git_dir", relative(&layout.git_dir)),
                ("git_common_dir", relative(&layout.common_dir)),
                ("worktree", tree),
                ("cwd", root.display().to_string()),
                ("prefix", prefix.into_owned()),
            ] {
                self.setup.lines.push(format!("{}setup: {key}: {value}\n", legacy_prefix(self.setup.brief)));
            }
        }
    }

    fn observe(&mut self, event: Event<'_>) {
        match event {
            Event::ChildStart { id, class, command } => {
                if self.normal.on() || self.perf.on() || self.event.on() {
                    command.env("GIT_TRACE2_PARENT_SID", &self.sid).env("GIT_TRACE2_PARENT_NAME", &self.hierarchy);
                }
                let (words, argv) = self.argv(std::iter::once(command.get_program()).chain(command.get_args()));
                if self.legacy.on() {
                    if class == "dashed" {
                        self.legacy.lines.push(format!("{}trace: exec: {words}\n", legacy_prefix(self.legacy.brief)));
                    }
                    self.legacy
                        .lines
                        .push(format!("{}trace: run_command: {words}\n", legacy_prefix(self.legacy.brief)));
                }
                self.record(
                    "child_start",
                    &format!("child_start[{id}] {words}"),
                    &format!("[ch{id}] class:{class} argv:[{words}]"),
                    &format!("\"child_id\":{id},\"child_class\":{},\"use_shell\":false,\"argv\":{argv}", json(class)),
                    self.timed(),
                );
            }
            Event::ChildExit { id, pid, code, start } => {
                let t = start.elapsed().as_secs_f64();
                self.record(
                    "child_exit",
                    &format!("child_exit[{id}] pid:{pid} code:{code} elapsed:{t:.6}"),
                    &format!("[ch{id}] pid:{pid} code:{code}"),
                    &format!("\"child_id\":{id},\"pid\":{pid},\"code\":{code}"),
                    Columns { rel: Some(t), ..self.timed() },
                );
            }
            Event::Mode(mode) => self.record(
                "cmd_mode",
                &format!("cmd_mode {mode}"),
                mode,
                &format!("\"name\":{}", json(mode)),
                Default::default(),
            ),
            Event::Region { category, label, leaving } => REGIONS.with_borrow_mut(|regions| {
                let (kind, rel) = if leaving {
                    ("region_leave", regions.pop().map(|start| start.elapsed().as_secs_f64()))
                } else {
                    ("region_enter", None)
                };
                let nesting = regions.len().saturating_add(1);
                let indent = "..".repeat(regions.len());
                self.record(
                    kind,
                    "",
                    &format!("{indent}label:{label}"),
                    &format!("\"nesting\":{nesting},\"category\":{},\"label\":{}", json(category), json(label)),
                    Columns { category, nesting, rel, ..self.timed() },
                );
                if !leaving {
                    regions.push(Instant::now());
                }
            }),
            Event::Data { category, key, value } => REGIONS.with_borrow(|regions| {
                let nesting = regions.len().saturating_add(1);
                let indent = "..".repeat(regions.len());
                let rel = Some(regions.last().unwrap_or(&self.start).elapsed().as_secs_f64());
                self.record(
                    "data",
                    "",
                    &format!("{indent}{key}:{value}"),
                    &format!(
                        "\"nesting\":{nesting},\"category\":{},\"key\":{},\"value\":{}",
                        json(category),
                        json(key),
                        json(value)
                    ),
                    Columns { category, nesting, rel, ..self.timed() },
                );
            }),
            Event::Parallel(jobs) => {
                if self.legacy.on() {
                    self.legacy.lines.push(format!(
                        "{}run_processes_parallel: preparing to run up to {jobs} tasks\n",
                        legacy_prefix(self.legacy.brief)
                    ));
                }
            }
            Event::Builtin(name, args) => {
                if self.legacy.on() {
                    let words =
                        [OsStr::new("git"), OsStr::new(name)].into_iter().chain(args.iter().map(OsString::as_os_str));
                    let (args, _) = self.argv(words);
                    self.legacy.lines.push(format!("{}trace: built-in: {args}\n", legacy_prefix(self.legacy.brief)));
                }
            }
        }
    }
}

fn legacy_prefix(bare: bool) -> String {
    if bare {
        return String::new();
    }
    let local = Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
    format!("{} {:24}", local.strftime("%H:%M:%S%.6f"), format!("trace.rs:{}", line!()))
}

pub(super) fn finish(code: u8) {
    with(|s| {
        for kind in ["exit", "atexit"] {
            let t = s.start.elapsed().as_secs_f64();
            s.record(
                kind,
                &format!("{kind} elapsed:{t:.6} code:{code}"),
                &format!("code:{code}"),
                &format!("\"code\":{code}"),
                Columns { abs: Some(t), ..Default::default() },
            );
        }
        if s.performance.on() {
            let (args, _) = s.argv(env::args_os().collect::<Vec<_>>().iter().map(OsString::as_os_str));
            s.performance.lines.push(format!(
                "{}performance: {:.9} s: git command: {args}\n",
                legacy_prefix(s.performance.brief),
                s.start.elapsed().as_secs_f64()
            ));
        }
        for stream in [&s.normal, &s.perf, &s.event, &s.setup, &s.legacy, &s.performance] {
            if let Err(e) = target::publish(&stream.target, &s.sid, s.limit, &stream.lines)
                && s.debug
            {
                eprintln!("warning: trace2: {e}");
            }
        }
    });
}
