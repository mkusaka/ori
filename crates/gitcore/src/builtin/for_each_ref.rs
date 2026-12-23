//! `git for-each-ref`. Ported from builtin/for-each-ref.c and for-each-ref.h.

use crate::color::GitColorbool;
use crate::color::parse_color_option;
use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::parse_options::*;
use crate::parse_options_cb::{opt_color, opt_contains, opt_no_contains, parse_opt_object_name};
use crate::ref_filter::*;
use crate::repository::{Repository, the_repository};
use crate::stdio::stdin;
use crate::strbuf;
use crate::string_list::StringList;
use std::cell::{Cell, RefCell};

/// `COMMON_USAGE_FOR_EACH_REF`: the usage that git-for-each-ref(1) and
/// git-refs-list(1) have in common.
#[macro_export]
macro_rules! common_usage_for_each_ref {
    () => {
        "[--count=<count>] [--shell|--perl|--python|--tcl]
                         [(--sort=<key>)...] [--format=<format>]
                         [--include-root-refs] [--points-at=<object>]
                         [--merged[=<object>]] [--no-merged[=<object>]]
                         [--contains[=<object>]] [--no-contains[=<object>]]
                         [(--exclude=<pattern>)...] [--start-after=<marker>]
                         [ --stdin | (<pattern>...)]"
    };
}

/// The core logic for for-each-ref and its clones.
pub fn for_each_ref_core(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    repo: &'static Repository,
    usage: &[&str],
) -> i32 {
    let sorting_options: RefCell<StringList> = RefCell::default();
    let (icase, include_root_refs, from_stdin) = (Cell::new(false), Cell::new(false), Cell::new(false));
    let filter = RefCell::new(RefFilter::default());
    let points_at = RefCell::default();
    let start_after: RefCell<OptString> = RefCell::default();
    let (quote_style, omit_empty, max_count) = (Cell::new(QUOTE_NONE), Cell::new(false), Cell::new(0i32));
    let format_arg: RefCell<OptString> = RefCell::default();
    let use_color = Cell::new(GitColorbool::Unknown);

    let opts = [
        opt_bit(b's', "shell", &quote_style, "quote placeholders suitably for shells", QUOTE_SHELL),
        opt_bit(b'p', "perl", &quote_style, "quote placeholders suitably for perl", QUOTE_PERL),
        opt_bit(0, "python", &quote_style, "quote placeholders suitably for python", QUOTE_PYTHON),
        opt_bit(0, "tcl", &quote_style, "quote placeholders suitably for Tcl", QUOTE_TCL),
        opt_bool(0, "omit-empty", &omit_empty, "do not output a newline after empty formatted refs"),
        opt_group(""),
        opt_integer(0, "count", &max_count, "show only <n> matched refs"),
        opt_string(0, "format", &format_arg, "format", "format to use for the output"),
        opt_string(0, "start-after", &start_after, "marker", "start iteration after the provided marker"),
        opt_color(&use_color, "respect format colors", parse_color_option),
        opt_ref_filter_exclude(&filter),
        opt_ref_sort(&sorting_options),
        opt_callback(0, "points-at", "object", "print only refs which points at the given object", |_, arg, unset| {
            parse_opt_object_name(&points_at, arg, unset)
        }),
        opt_merged(&filter, "print only refs that are merged"),
        opt_no_merged(&filter, "print only refs that are not merged"),
        opt_contains("print only refs which contain the commit", |arg| add_with_commit(&filter, arg)),
        opt_no_contains("print only refs which don't contain the commit", |arg| add_no_commit(&filter, arg)),
        opt_bool(0, "ignore-case", &icase, "sorting and filtering are case insensitive"),
        opt_bool(0, "stdin", &from_stdin, "read reference patterns from stdin"),
        opt_bool(0, "include-root-refs", &include_root_refs, "also include root refs"),
    ];

    repo_config(Some(repo), &mut |var, value, kvi| git_default_config(var, value, kvi));

    // Set default (refname) sorting
    sorting_options.borrow_mut().append("refname");

    parse_options(&mut args, prefix, &opts, usage, 0);
    let mut format = RefFormat {
        format: format_arg.take().unwrap_or_else(|| b"%(objectname) %(objecttype)\t%(refname)".to_vec()),
        quote_style: quote_style.get(),
        use_color: use_color.get(),
        max_count: max_count.get(),
        omit_empty: omit_empty.get(),
        ..RefFormat::default()
    };
    if format.max_count < 0 {
        error!("invalid --count argument: `{}'", format.max_count);
        usage_with_options(usage, &opts);
    }
    if format.quote_style.count_ones() > 1 {
        error!("more than one quoting style?");
        usage_with_options(usage, &opts);
    }
    if verify_ref_format(&mut format) != 0 {
        usage_with_options(usage, &opts);
    }

    let sorting_options = sorting_options.borrow();
    let start_after = start_after.take();
    if start_after.is_some() && sorting_options.len() > 1 {
        die!("cannot use --start-after with custom sort options");
    }

    let mut sorting = ref_sorting_options(&sorting_options);
    ref_sorting_set_sort_flags_all(&mut sorting, REF_SORTING_ICASE, icase.get());
    let filter = &mut *filter.borrow_mut();
    filter.points_at = points_at.take();
    filter.ignore_case = icase.get();

    if from_stdin.get() {
        if !args.is_empty() {
            die!("unknown arguments supplied with --stdin");
        }
        let mut line = Vec::new();
        while strbuf::getline(&mut line, &mut stdin()) {
            filter.name_patterns.push(strbuf::until_nul(&line).to_vec());
        }
    } else {
        filter.name_patterns = args;
    }

    if start_after.is_some() && !filter.name_patterns.is_empty() {
        die!("cannot use --start-after with patterns");
    }
    filter.start_after = start_after;

    let mut flags = FILTER_REFS_REGULAR;
    if include_root_refs.get() {
        flags |= FILTER_REFS_ROOT_REFS | FILTER_REFS_DETACHED_HEAD;
    }

    filter.match_as_path = true;
    filter_and_format_refs(filter, flags, &sorting, &format);
    0
}

pub fn cmd_for_each_ref(args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, repo: Option<&'static Repository>) -> i32 {
    let usage = [concat!("git for-each-ref ", common_usage_for_each_ref!())];
    for_each_ref_core(args, prefix, repo.unwrap_or_else(the_repository), &usage)
}
