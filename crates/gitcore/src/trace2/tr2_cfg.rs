//! Events for selected settings and variables. Ported from trace2/tr2_cfg.c.

use super::tr2_sysenv::{self, Var};
use super::{At, def_param_at};
use crate::config::{KeyValueInfo, read_early_config};
use crate::repository::the_repository;
use crate::string_list::{STRING_LIST_SPLIT_TRIM, StringList};
use crate::wildmatch::{WM_CASEFOLD, wildmatch};
use crate::wrapper::getenv;
use std::sync::OnceLock;

fn load_list(var: Var) -> StringList {
    let mut list = StringList::new();
    if let Some(v) = tr2_sysenv::get(var).filter(|v| !v.is_empty()) {
        list.split_f(&v, b",", None, STRING_LIST_SPLIT_TRIM);
    }
    list
}

/// The keys of interest, which may be patterns.
fn patterns() -> &'static StringList {
    static PATTERNS: OnceLock<StringList> = OnceLock::new();
    PATTERNS.get_or_init(|| load_list(Var::CfgParam))
}

fn emit_if_matching(at: At, key: &[u8], value: Option<&[u8]>, kvi: &KeyValueInfo) -> i32 {
    if patterns().strings().any(|p| wildmatch(p, key, WM_CASEFOLD)) {
        def_param_at(at, key, value, kvi);
    }
    0
}

pub fn list_config(at: At) {
    if !patterns().is_empty() {
        read_early_config(Some(the_repository()), &mut |key, value, kvi| emit_if_matching(at, key, value, kvi));
    }
}

pub fn list_env_vars(at: At) {
    let kvi = KeyValueInfo::from_param();
    for name in load_list(Var::EnvVars).strings() {
        let value = std::str::from_utf8(name).ok().and_then(getenv).filter(|v| !v.is_empty());
        if let Some(value) = value {
            def_param_at(at, name, Some(&value), &kvi);
        }
    }
}

pub fn set(at: At, key: &[u8], value: Option<&[u8]>) {
    emit_if_matching(at, key, value, &KeyValueInfo::default());
}
