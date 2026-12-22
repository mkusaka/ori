//! Parsing of `--filter=<filter-spec>`. Ported from
//! list-objects-filter-options.c.

use crate::config::repo_config_set;
use crate::object::ObjectType;
use crate::parse::git_parse_ulong;
use crate::parse_options::{Opt, opt_callback};
use crate::promisor_remote::{repo_promisor_remote_find, repo_promisor_remote_reinit};
use crate::repository::the_repository;
use crate::setup::upgrade_repository_format;
use crate::strbuf::addstr_urlencode;
use crate::url::url_percent_decode;
use crate::usage::b;
use std::cell::RefCell;

/// `enum list_objects_filter_choice`, with the parsed values from within the
/// filter-spec.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum ListObjectsFilterChoice {
    #[default]
    Disabled,
    BlobNone,
    BlobLimit(u64),
    /// The depth from which on trees and blobs are excluded.
    TreeDepth(u64),
    SparseOid(Vec<u8>),
    ObjectType(ObjectType),
    Combine(Vec<ListObjectsFilterOptions>),
    Auto,
}

impl ListObjectsFilterChoice {
    /// `list_object_filter_config_name()`: a configuration key suitable for
    /// describing the filter.
    pub fn config_name(&self) -> &'static str {
        match self {
            ListObjectsFilterChoice::Disabled => {
                BUG!("list_object_filter_config_name: invalid argument '0'")
            }
            ListObjectsFilterChoice::Auto => "auto",
            ListObjectsFilterChoice::BlobNone => "blob:none",
            ListObjectsFilterChoice::BlobLimit(_) => "blob:limit",
            ListObjectsFilterChoice::TreeDepth(_) => "tree",
            ListObjectsFilterChoice::SparseOid(_) => "sparse:oid",
            ListObjectsFilterChoice::ObjectType(_) => "object:type",
            ListObjectsFilterChoice::Combine(_) => "combine",
        }
    }
}

/// `struct list_objects_filter_options`
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct ListObjectsFilterOptions {
    /// The raw argument value given on the command line or protocol request.
    /// (The part after the "--keyword=".)  For commands that launch filtering
    /// sub-processes, or for communication over the network, don't use this
    /// value; use the result of [`ListObjectsFilterOptions::expand_spec`]
    /// instead.
    filter_spec: Vec<u8>,
    /// The filtering algorithm to use, determined by parsing the filter-spec.
    pub choice: ListObjectsFilterChoice,
    /// Choice is `Disabled` because "--no-filter" was requested.
    pub no_filter: bool,
    /// Is `Auto` a valid option?
    pub allow_auto_filter: bool,
}

const RESERVED_NON_WS: &[u8] = b"~`!@#$^&*()[]{}\\;'\",<>?";

/// `*c <= ' '` of a char, which is signed for all supported C compilers but
/// those on ARM Linux.
fn is_reserved(c: u8) -> bool {
    c as i8 <= b' ' as i8 || RESERVED_NON_WS.contains(&c)
}

fn has_reserved_character(sub_spec: &[u8]) -> Result<(), Vec<u8>> {
    match sub_spec.iter().find(|&&c| is_reserved(c)) {
        Some(c) => Err(xstrfmt!("must escape char in sub-filter-spec: '{}'", b(&[*c]))),
        None => Ok(()),
    }
}

fn parse_combine_subfilter(subspec: &[u8]) -> Result<ListObjectsFilterOptions, Vec<u8>> {
    let mut sub = ListObjectsFilterOptions::default();
    let decoded = url_percent_decode(subspec);
    has_reserved_character(subspec)?;
    sub.gently_parse(&decoded)?;
    if sub.choice == ListObjectsFilterChoice::Auto {
        return Err(b"an 'auto' filter cannot be combined".to_vec());
    }
    Ok(sub)
}

fn parse_combine_filter(arg: &[u8]) -> Result<ListObjectsFilterChoice, Vec<u8>> {
    if arg.is_empty() {
        return Err(b"expected something after combine:".to_vec());
    }
    let subs = arg.split(|&c| c == b'+').filter(|sub| !sub.is_empty());
    Ok(ListObjectsFilterChoice::Combine(subs.map(parse_combine_subfilter).collect::<Result<_, _>>()?))
}

impl ListObjectsFilterOptions {
    fn parse_choice(&self, arg: &[u8]) -> Result<ListObjectsFilterChoice, Vec<u8>> {
        use ListObjectsFilterChoice::*;
        if arg == b"auto" {
            if !self.allow_auto_filter {
                return Err(b"'auto' filter not supported by this command".to_vec());
            }
            return Ok(Auto);
        }
        if arg == b"blob:none" {
            return Ok(BlobNone);
        }
        if let Some(v0) = arg.strip_prefix(b"blob:limit=") {
            if let Some(limit) = git_parse_ulong(v0) {
                return Ok(BlobLimit(limit));
            }
        } else if let Some(v0) = arg.strip_prefix(b"tree:") {
            return git_parse_ulong(v0).map(TreeDepth).ok_or_else(|| b"expected 'tree:<depth>'".to_vec());
        } else if let Some(v0) = arg.strip_prefix(b"sparse:oid=") {
            return Ok(SparseOid(v0.to_vec()));
        } else if arg.starts_with(b"sparse:path=") {
            return Err(b"sparse:path filters support has been dropped".to_vec());
        } else if let Some(v0) = arg.strip_prefix(b"object:type=") {
            return crate::object::ObjectType::from_name(v0)
                .map(ObjectType)
                .ok_or_else(|| xstrfmt!("'{}' for 'object:type=<type>' is not a valid object type", b(v0)));
        } else if let Some(v0) = arg.strip_prefix(b"combine:") {
            return parse_combine_filter(v0);
        }
        // Please update _git_fetch() in git-completion.bash when you add new
        // filters
        Err(xstrfmt!("invalid filter-spec '{}'", b(arg)))
    }

    /// `gently_parse_list_objects_filter()`: parses the value of the argument to
    /// the "filter" keyword. On the command line this looks like
    /// `--filter=<arg>` and in the pack protocol as `"filter" SP <arg>`. Fails
    /// with a message.
    pub fn gently_parse(&mut self, arg: &[u8]) -> Result<(), Vec<u8>> {
        if self.choice != ListObjectsFilterChoice::Disabled {
            BUG!("filter_options already populated");
        }
        self.choice = self.parse_choice(arg)?;
        Ok(())
    }

    fn append_urlencode(&mut self, raw: &[u8]) {
        let orig_len = self.filter_spec.len();
        let allow_unencoded = |c| !is_reserved(c) && c != b'%' && c != b'+';
        addstr_urlencode(&mut self.filter_spec, raw, allow_unencoded);
        trace_printf!("Add to combine filter-spec: {}\n", b(&self.filter_spec[orig_len..]));
    }

    /// Changes `self` into an equivalent `Combine` filter. Does not do anything
    /// if it already is one.
    fn transform_to_combine_type(&mut self) {
        if matches!(self.choice, ListObjectsFilterChoice::Combine(_)) {
            return;
        }
        let mut sub = std::mem::take(self);
        self.filter_spec = b"combine:".to_vec();
        self.append_urlencode(sub.spec());
        // We don't need the filter_spec strings for subfilter specs, only the
        // top level.
        sub.filter_spec = Vec::new();
        self.choice = ListObjectsFilterChoice::Combine(vec![sub]);
    }

    /// `list_objects_filter_die_if_populated()`
    pub fn die_if_populated(&self) {
        if self.choice != ListObjectsFilterChoice::Disabled {
            die!("multiple filter-specs cannot be combined");
        }
    }

    /// `parse_list_objects_filter()`: parses the filter spec string given by arg
    /// and either (1) simply places the result in `self` if it is not yet
    /// populated or (2) combines it with the filter already in `self`. In the
    /// case of (2), the filter specs are combined as if specified with
    /// 'combine:'.
    ///
    /// Dies and prints a user-facing message if an error occurs.
    pub fn parse(&mut self, arg: &[u8]) {
        if self.choice == ListObjectsFilterChoice::Disabled {
            self.gently_parse(arg).unwrap_or_else(|err| die!("{}", b(&err)));
            self.filter_spec.extend_from_slice(arg);
            return;
        }
        if self.choice == ListObjectsFilterChoice::Auto {
            die!("an 'auto' filter is incompatible with any other filter");
        }
        // Make this a combine spec so we can trivially add subspecs to it.
        self.transform_to_combine_type();
        let mut sub = ListObjectsFilterOptions::default();
        sub.gently_parse(arg).unwrap_or_else(|err| die!("{}", b(&err)));
        if let ListObjectsFilterChoice::Combine(subs) = &mut self.choice {
            subs.push(sub);
        }
        self.filter_spec.push(b'+');
        self.append_urlencode(arg);
    }

    /// `list_objects_filter_spec()`: the filter spec more or less in the form as
    /// the user entered it, for user-facing messages.
    pub fn spec(&self) -> &[u8] {
        if self.filter_spec.is_empty() {
            BUG!("no filter_spec available for this filter");
        }
        &self.filter_spec
    }

    /// `expand_list_objects_filter_spec()`: translates abbreviated numbers in the
    /// filter's spec into their fully-expanded forms (e.g., "limit:blob=1k"
    /// becomes "limit:blob=1024").
    ///
    /// This form should be used instead of the raw [`Self::spec`] when
    /// communicating with a remote process or subprocess.
    pub fn expand_spec(&mut self) -> &[u8] {
        if let ListObjectsFilterChoice::BlobLimit(limit) = self.choice {
            self.filter_spec = xstrfmt!("blob:limit={}", limit);
        }
        self.spec()
    }

    /// `list_objects_filter_release()`
    pub fn release(&mut self) {
        *self = ListObjectsFilterOptions { allow_auto_filter: self.allow_auto_filter, ..Default::default() };
    }

    /// `list_objects_filter_set_no_filter()`
    pub fn set_no_filter(&mut self) {
        self.release();
        self.no_filter = true;
    }

    /// `partial_clone_get_default_filter_spec()`: takes over the filter that is
    /// configured for the promisor remote, but silently ignores it if it is
    /// invalid.
    pub fn partial_clone_get_default_filter_spec(&mut self, remote: &[u8]) {
        let promisor = repo_promisor_remote_find(the_repository(), Some(remote));
        let filter = promisor.and_then(|promisor| promisor.partial_clone_filter.borrow().clone());
        if let Some(filter) = filter
            && self.gently_parse(&filter).is_ok()
        {
            self.filter_spec.extend(filter);
        }
    }
}

/// Makes `remote` a promisor remote, and records the filter for subsequent
/// fetches from it unless there is one already.
pub fn partial_clone_register(remote: &[u8], filter_options: &mut ListObjectsFilterOptions) {
    let r = the_repository();
    if let Some(promisor) = repo_promisor_remote_find(r, Some(remote)) {
        if promisor.partial_clone_filter.borrow().is_some() {
            return;
        }
    } else {
        if upgrade_repository_format(r, 1) < 0 {
            die!("unable to upgrade repository format to support partial clone");
        }
        repo_config_set(r, &xstrfmt!("remote.{}.promisor", b(remote)), Some(b"true"));
    }
    let filter_name = xstrfmt!("remote.{}.partialclonefilter", b(remote));
    repo_config_set(r, &filter_name, Some(filter_options.expand_spec()));
    // Make sure the config info are reset
    repo_promisor_remote_reinit(r);
}

/// `OPT_PARSE_LIST_OBJECTS_FILTER()`
pub fn opt_parse_list_objects_filter(filter_options: &RefCell<ListObjectsFilterOptions>) -> Opt<'_> {
    opt_callback(0, "filter", "args", "object filtering", move |_, arg, unset| {
        let mut filter_options = filter_options.borrow_mut();
        match arg.filter(|_| !unset) {
            Some(arg) => filter_options.parse(arg),
            None => filter_options.set_no_filter(),
        }
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(spec: &str, allow_auto: bool) -> Result<ListObjectsFilterChoice, String> {
        let mut options = ListObjectsFilterOptions { allow_auto_filter: allow_auto, ..Default::default() };
        let ret = options.gently_parse(spec.as_bytes());
        ret.map(|()| options.choice).map_err(|err| String::from_utf8(err).unwrap())
    }

    #[test]
    fn regular_filters() {
        for auto in [false, true] {
            assert_eq!(parse("blob:none", auto), Ok(ListObjectsFilterChoice::BlobNone));
            assert_eq!(parse("blob:limit=5k", auto), Ok(ListObjectsFilterChoice::BlobLimit(5120)));
            let Ok(ListObjectsFilterChoice::Combine(subs)) = parse("combine:blob:none+tree:0", auto) else {
                panic!("not combined")
            };
            let choices: Vec<_> = subs.into_iter().map(|sub| sub.choice).collect();
            assert_eq!(choices, [ListObjectsFilterChoice::BlobNone, ListObjectsFilterChoice::TreeDepth(0)]);
        }
    }

    #[test]
    fn auto_allowed() {
        assert_eq!(parse("auto", true), Ok(ListObjectsFilterChoice::Auto));
        assert!(!parse("auto", false).unwrap_err().is_empty());
    }

    #[test]
    fn combine_auto_fails() {
        for spec in ["combine:auto+blob:none", "combine:blob:none+auto", "combine:auto+auto"] {
            assert!(!parse(spec, true).unwrap_err().is_empty());
        }
    }

    #[test]
    fn combined_spec() {
        let mut options = ListObjectsFilterOptions::default();
        options.parse(b"blob:limit=1k");
        assert_eq!(options.expand_spec(), b"blob:limit=1024");
        options.parse(b"sparse:oid=main:a b%+");
        assert_eq!(options.spec(), b"combine:blob:limit=1024+sparse:oid=main:a%20b%25%2b");
        options.parse(b"tree:3");
        assert_eq!(options.expand_spec(), b"combine:blob:limit=1024+sparse:oid=main:a%20b%25%2b+tree:3");
    }
}
