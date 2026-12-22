//! Settings from the environment and the system and global configuration.
//! Ported from trace2/tr2_sysenv.c.

use crate::config::{config_error_nonbool, read_very_early_config};
use crate::wrapper::getenv;
use std::sync::{Mutex, MutexGuard};

#[derive(Clone, Copy)]
pub enum Var {
    CfgParam,
    EnvVars,
    DstDebug,
    Normal,
    NormalBrief,
    Event,
    EventBrief,
    EventNesting,
    Perf,
    PerfBrief,
    MaxFiles,
}

/// Environment variable and configuration key, in the order of [`Var`].
const NAMES: [(&str, &str); 11] = [
    ("GIT_TRACE2_CONFIG_PARAMS", "trace2.configparams"),
    ("GIT_TRACE2_ENV_VARS", "trace2.envvars"),
    ("GIT_TRACE2_DST_DEBUG", "trace2.destinationdebug"),
    ("GIT_TRACE2", "trace2.normaltarget"),
    ("GIT_TRACE2_BRIEF", "trace2.normalbrief"),
    ("GIT_TRACE2_EVENT", "trace2.eventtarget"),
    ("GIT_TRACE2_EVENT_BRIEF", "trace2.eventbrief"),
    ("GIT_TRACE2_EVENT_NESTING", "trace2.eventnesting"),
    ("GIT_TRACE2_PERF", "trace2.perftarget"),
    ("GIT_TRACE2_PERF_BRIEF", "trace2.perfbrief"),
    ("GIT_TRACE2_MAX_FILES", "trace2.maxfiles"),
];

struct Entry {
    value: Option<Vec<u8>>,
    getenv_called: bool,
}

static SETTINGS: Mutex<[Entry; NAMES.len()]> =
    Mutex::new([const { Entry { value: None, getenv_called: false } }; NAMES.len()]);

fn settings() -> MutexGuard<'static, [Entry; NAMES.len()]> {
    SETTINGS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Loads the defaults of the administrator and those of the user.
pub fn load() {
    read_very_early_config(&mut |key, value, _| {
        let Some(k) = NAMES.iter().position(|(_, name)| name.as_bytes() == key) else { return 0 };
        match value {
            None => config_error_nonbool(key),
            Some(value) => {
                settings()[k].value = Some(value.to_vec());
                0
            }
        }
    });
}

/// The value of a setting; the environment has precedence.
pub fn get(var: Var) -> Option<Vec<u8>> {
    let entry = &mut settings()[var as usize];
    if !entry.getenv_called {
        if let Some(v) = getenv(NAMES[var as usize].0).filter(|v| !v.is_empty()) {
            entry.value = Some(v);
        }
        entry.getenv_called = true;
    }
    entry.value.clone()
}

/// The name to use in messages.
pub fn display_name(var: Var) -> &'static str {
    NAMES[var as usize].0
}
