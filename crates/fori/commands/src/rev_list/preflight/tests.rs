use super::{OsString, Preflight};
use std::os::unix::ffi::OsStringExt;

#[test]
fn count_and_revision_lists_stay_on_the_unexpanded_route() {
    let args = ["--count", "HEAD", "^other", "--", "--stdin", "--quiet", "--disk-usage=bad"].map(OsString::from);
    let flags = Preflight::scan(&args);
    assert_eq!(flags.end, 3);
    assert!(flags.count);
    assert!(!flags.special);
    assert!(!flags.filter && !flags.stdin && !flags.quiet && flags.bad_disk_format.is_none());
    for arg in [
        "--all",
        "-3",
        "--max-count=1",
        "--objects",
        "--objects-edge",
        "--ignore-missing",
        "--no-walk",
        "--date=iso",
        "--color",
        "--formatting",
        "--count=x",
    ] {
        assert!(!Preflight::scan(&[arg.into()]).special, "{arg}");
    }
}

#[test]
fn expansion_distinguishes_bound_keys_prefixes_and_exact_options() {
    for arg in [
        "--oneline",
        "--oneline=x",
        "--pretty",
        "--pretty=raw",
        "--format=%s",
        "--grep=--stdin",
        "--committer=x",
        "--author=x",
        "--no-abbrev-commit",
        "--abbrev=10",
        "--missing=print",
        "--missing-only",
        "--filter=blob:none",
        "--no-filter",
        "--header",
        "--children",
        "--parents",
        "--timestamp",
        "--verify-objects",
        "--cherry",
        "--boundary",
        "--default",
        "--quiet",
        "-z",
        "--disk-usage=human",
        "--use-bitmap-index",
        "--test-bitmap",
        "--connectivity-check=incremental",
        "--connectivity-check=full",
    ] {
        let args = [arg.into(), "HEAD".into()];
        let flags = Preflight::scan(&args);
        assert!(flags.special, "{arg}");
        assert!(!flags.stdin);
        assert_eq!(flags.oneline, arg == "--oneline");
        assert_eq!(flags.filter, matches!(arg, "--filter=blob:none" | "--no-filter"));
    }
}

#[test]
fn graph_and_walk_modes_use_the_last_setting_before_paths() {
    for graph in ["--graph", "--no-graph"] {
        for walk in ["--do-walk", "--no-walk", "--no-walk=sorted", "--no-walk=unsorted"] {
            let args = ["--no-walk", "--graph", "--do-walk", "--no-graph", graph, walk, "--", "--graph", "--do-walk"]
                .map(OsString::from);
            let flags = Preflight::scan(&args);
            assert_eq!(flags.graph, graph == "--graph");
            assert_eq!(flags.no_walk, walk != "--do-walk");
        }
    }
}

#[test]
fn connectivity_dispatch_requires_explicit_objects_and_quiet() {
    for mode in ["full", "incremental", "unknown", ""] {
        for objects in ["--objects", "--objects-edge", "--objects-edge-aggressive", "HEAD"] {
            for quiet in ["--quiet", "HEAD"] {
                let mut args = [objects.into(), format!("--connectivity-check={mode}").into(), quiet.into()];
                for _ in 0..3 {
                    let flags = Preflight::scan(&args);
                    assert_eq!(flags.connectivity, objects == "--objects" && quiet == "--quiet");
                    assert_eq!(flags.edges, objects.starts_with("--objects-edge"));
                    assert_eq!(flags.full, mode == "full");
                    assert_eq!(flags.incremental, mode == "incremental");
                    args.rotate_left(1);
                }
            }
        }
    }
}

#[test]
fn dispatch_retains_the_first_disk_error_without_raising_it_early() {
    let args = [
        OsString::from_vec(b"--disk-usage=\xff".to_vec()),
        "--disk-usage=human".into(),
        "--disk-usage=bad".into(),
        "-g".into(),
        "--bisect-vars".into(),
        "--connectivity-check=full".into(),
        "--connectivity-check=incremental".into(),
    ];
    let flags = Preflight::scan(&args);
    assert!(flags.reflog && flags.bisect && flags.full && flags.incremental);
    assert!(flags.human && flags.disk_usage);
    assert_eq!(flags.bad_disk_format, Some(b"\xff".as_slice()));
}
