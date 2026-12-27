# Porting rules

Base: Git v2.98.0, commit `dec13ab65fd1479d0d70a320aeac692fd289dcf2`.
Upstream C is the specification. Port the algorithm, control flow, state
transitions and ordering of the C code; do not infer behaviour from tests.

## Layout

* One upstream C file maps to one module with the same name in
  `crates/gitcore/src` (`-` becomes `_`; directories stay directories).
  Commands live in `builtin/<command>.rs` as `cmd_<command>`.
* `docs/porting-map.tsv` records upstream file, Rust module and status.
* `docs/signal-handlers.tsv` pairs each use of `sigchain_*()`, `atexit()`,
  `signal()`, `sigaction()` and signal masks with the one in Rust.
* `docs/streams.tsv` lists how each stream that is written ends: which calls C
  makes, and which results it looks at.
* `crates/ori` only contains the executables: `git` and the programs that
  upstream does not build into it.
* No Git implementation may be linked, vendored or executed as a fallback.

## Mapping C to Rust

| C | Rust |
| --- | --- |
| `char *`, `struct strbuf` | `&[u8]` / `Vec<u8>` without a trailing NUL |
| `die`, `error`, `warning`, `BUG` (and `_errno`) | macros of the same name |
| `%s` with arbitrary bytes | `{}` with `usage::b(bytes)`, which is lossless |
| `printf`, `fprintf(stderr)` | `printf!`, `eprintf!` |
| `exit()` | `stdio::exit()`; never `std::process::exit` |
| `struct repository *` | `&'static Repository`, fields behind `Cell`/`RefCell`/`OnceCell` |
| `struct object *` and subtypes | `&'static` arena references with `Cell` fields; compared by address |
| `-1` with `errno` | keep `errno` semantics through `usage::errno()`/`set_errno()` |
| tri-state `int` | an enum or `Option<bool>` |

* Repositories and parsed objects live until exit, as they do in C, so
  `&'static` references express the real ownership without `unsafe`.
* Data shared with worker threads must be `Sync`; share the specific part a
  thread needs instead of the whole repository.
* Do not hold a `RefCell` borrow across a callback or a call into another
  subsystem.
* `unsafe` is limited to system calls and needs a `SAFETY` comment.

## Option tables

`parse_options` mirrors parse-options.h. A table is an array of `Opt` values
that borrow the variables they set, in the argument order of the C macros:

```rust
const USAGE: &[&str] = &["git frob [<options>] <path>..."];

let verbose = Cell::new(0i32);
let force = Cell::new(false);
let mode = Cell::new(Mode::Unset); // any Copy + PartialEq type
let message: RefCell<OptString> = RefCell::new(None);
let depth = Cell::new(-1i32);
let options = [
    opt_verbose(&verbose, "be verbose"),
    opt_bool(b'f', "force", &force, "overwrite files"),
    opt_group("Modes"),
    opt_cmdmode(b'l', "list", &mode, "list frobs", Mode::List),
    opt_cmdmode(b'd', "delete", &mode, "delete frobs", Mode::Delete),
    opt_string(b'm', "message", &message, "msg", "message").flags(PARSE_OPT_NONEG),
    opt_callback(0, "depth", "n", "limit depth", |opt, arg, unset| {
        let Some(arg) = arg.filter(|_| !unset) else {
            return error!("{} needs a value", b(opt.long()));
        };
        depth.set(git_parse_int(arg).unwrap_or(0));
        0
    }),
];
parse_options(args, prefix, &options, USAGE, PARSE_OPT_KEEP_DASHDASH);
if args.is_empty() {
    usage_msg_opt(format_args!("no path given"), USAGE, &options);
}
```

| C | Rust |
| --- | --- |
| `argc = parse_options(argc, argv, ...)` | `args` is the remaining `Vec<Vec<u8>>`; `args[0]` is dropped as in C |
| `OPT_END()` | not needed |
| short name `0`, long name or argh `NULL` | `0`, `""` |
| `OPT_X_F(..., flags)`, `.flags`, `.defval`, `.argh` | builder methods, e.g. `opt_x(...).flags(f).defval("HEAD")` |
| `OPT__NAME()` | `opt_name()` |
| `int` flag, tri-state `int` | `Cell<bool>` or `Cell<i32>`, `Cell<Option<bool>>` |
| `char *`, `struct string_list`, `struct strvec` | `RefCell<OptString>`, `RefCell<StringList>`, `RefCell<Vec<Vec<u8>>>` |
| `opt->value` in a callback | a captured variable |
| `PARSE_OPT_CMDMODE` on a callback | `.cmdmode(&var)` |
| `OPT_SET_INT` with an enum | `opt_set`, which cannot be negated |
| `OPT__VERBOSITY`, `OPT_IPVERSION` (two entries) | `let [v, q] = opt_verbosity(&n);`, then list both |
| `OPT_SUBCOMMAND("x", &fn, cmd_x)` | `opt_subcommand("x", &func, cmd_x)` with `func: Cell<Option<FnType>>` |
| `PARSE_OPT_ONE_SHOT` on `argv + i` | `parse_options_one_shot(args, i, ...)` |
| `ctx->argv[0]`, `ctx->argv += n` | `ctx.args()[0]`, `ctx.advance(n)` |
| `parse_options_dup()` | `options.to_vec()` |
| usage `NULL` | an empty slice |

Options apply from left to right and may share a variable. To store into plain
struct fields, use `Cell::from_mut(&mut opts.field)` and `drop(options)` before
reading them. Never keep a `RefCell` borrow alive while parsing.

## Locks

Dropping a `LockFile` or `Tempfile` keeps the file until exit, as losing the
pointer does in C. Every return between taking a lock and committing it needs
`rollback()`; where C has a `goto cleanup`, put the body into an inner function
that borrows the lock.

## Messages

`die!`, `error!`, `warning!`, `usagef!`, `advise!` and their variants translate
their format, as `die(_("..."))` does. If upstream has no `_()` there, write
`die!(raw "...")`. Output is translated where upstream does it, never elsewhere:
`printf!(_("..."), args)` for `printf(_("..."), args)`, likewise in the other
macros that take a format; `tr!("...", args)` where a text is needed, `trn!` for
`Q_()`, and `gettext()` or `translated()` for text from tables that are marked
with `N_()`. The literal has to be upstream's, with `{}` for each conversion: a
message that is put together from parts has no translation. `printf_ln(_("x"))`
adds the end of the line, so it is `printf!("{}\n", tr!("x"))` here, and
`eprintf_ln!(_("x"))` for standard error: `_("x\n")` finds nothing.
`die!(Q_(n, "...", "..."), args)` reports one of two messages, and
`die!(_(TEXT))` one from a constant.
`compat/check_translations.py --source <upstream's source>` compares the marks. It
also fails for every message of an error, a warning or advice that the Rust
files of a C file do not have: port the check, or explain in
`compat/translations.tsv` why it is not needed.
It cannot see whether text from a table is translated where it is printed:
`compat/diff/run.py --locale de_DE.UTF-8` compares the output of all cases in
another language.

trace2 records the C format of every error, "%d" and all. The macros only know
the text around the arguments, so `gitmacros/src/formats.rs` has the formats
that are not "%s" for each of them; the macros look them up when they are
expanded. After a change of messages, run
`compat/check_error_formats.py --source <upstream's source> --write`. It fails
for messages that upstream does not have, unless `compat/error_formats.tsv`
tells why. Call `set_c_format()` before the report if C puts the format
together at run time, and use `report!()` where another function or thread
reports the message.

## Shell scripts

* Scripts that carry out Git operations themselves are ported to Rust:
  `git-merge-resolve`, `git-merge-octopus`, `git-merge-one-file` and
  `git-submodule`.
* Files whose interface is to be sourced or evaluated by a shell are shipped
  as upstream has them and run on this implementation's commands:
  `git-sh-setup`, `git-sh-i18n`, `git-mergetool--lib` and `mergetools/`,
  `git-filter-branch` and the like. They are not counted as ported code.

## Generated tables

`command_list.rs` is the counterpart of command-list.h. After changing the
base version, run:

```
python3 compat/generate_command_list.py <upstream source> crates/gitcore/src/command_list.rs
```

## Order

What upstream does in the order of a hash table is done in the same order. Use
`OidSet`, `OidMap`, `KhOidMap`, `StrMap`, `StrSet`, or `Khash` and `hashmap::HashMap`
below them, with the same initial size, insertions and removals as in C; do not
sort, and use the maps of the standard library only for lookups.
`docs/iteration-order.tsv` lists the places.

Where C sorts with `QSORT()` and the comparison does not tell all elements apart,
use `crate::qsort`, which calls `qsort()` of the C library, with the elements in
the same initial order: that of macOS is not stable. `QSORT_S()`,
`string_list_sort()` and `STABLE_QSORT()` are stable: use `slice::sort_by()`.
If the comparison is no order for some input (a < b < c < a), use
`crate::qsort::merge_sort_by()` for them, which makes the comparisons of C:
`slice::sort_by()` gives another result, or panics.

A loop over a directory does its work where C does it: inside the loop, with the
directory open, unless C itself collects the names first. Use
`crate::dir::read_dir()`, which returns the names as C sees them.
`docs/directory-loops.tsv` lists the loops.

Upstream replaces functions of the system with macros and with the files of
`compat/`, and not the same ones on macOS and Linux. Call the functions of
`wrapper.rs` and the like instead of `libc` and of `std::fs`, `std::net` and
`std::process`, which differ in their retries, limits, flags and errors.
Where C calls `strcasecmp()`, use `strcaseeq()` or `strcasecmp()` of `cstdlib.rs`,
which depend on the locale, and not `eq_ignore_ascii_case()`, which is for
comparisons with `tolower()` of `sane-ctype.h`.
`docs/platform-functions.tsv` lists the functions.

A structure that upstream starts with zeros (`= { 0 }`, `memset()`) must not be
made with the constructor that stands for its init function, and the other way
round: `DiffOptions::new()` is `repo_diff_setup()`, `DiffOptions::zeroed()` is
`{ 0 }`. `docs/initial-values.tsv` lists the structures.

## Unported behaviour

Code paths that are not ported yet must `die!("not ported: ...")`. Never
return success, skip a check, or approximate the result. A test that expects
failure does not count as passing because of such an error.

## Verification

* `compat/upstream/build.sh` builds the reference; `compat/harness/run.py`
  runs the unmodified upstream tests against either implementation.
  With `--tmp /tmp/g`, or a path as short, it also runs those that need GPG:
  the socket of gpg-agent does not fit into the path of a run below `.work`.
  They are not in the manifest; compare with a run of upstream.
* `compat/harness/terminal.py` runs the tests that need a terminal, which upstream skips on macOS, with both
  programs and compares them (`compat/manifest/tty.tsv`; `compat/harness/tty.patch` is what it changes).
* `compat/harness/test_tool_diff.py` compares the `test_tool` example with
  upstream's `test-tool` (`cargo build --examples` first).
* `cargo test` and `cargo clippy --all-targets` stay clean.
* `compat/diff/run.py` compares commands, output and repository files between
  the two implementations for the cases in `compat/diff/cases`. `--results DIR` keeps
  every result and which builds were compared, and goes on after an interruption.
  A line with `known:` must differ exactly as in `<name>.known`, or on Linux as in
  `<name>.linux.known` if the line is there.
  `--again 3` tells whether upstream varies by itself: only then may a case be
  changed or filtered. `--record-known` writes the exact results of `known:`
  lines (made on macOS; the text of `errno` and of the build differs elsewhere).
* `compat/wire/run.py --build` runs ori and upstream at the two ends of all transports, also with
  conversations that are cut or damaged, and upstream's scripts with such pairs. It records the
  commit and the hashes of the binaries, and goes on after an interruption.
* `ORI_WORK/withheld` can have more rules and cases for the harnesses that are not in
  the repository (`compat/local.py`). Records are kept without the paths of the machine.
* `compat/harness/report.py` ends with 1 if there is anything to look at.
* `compat/exhaustion.py FILE -- COMMAND` records whether the machine had processes left while the
  command ran, and fails if not: two sides that cannot fork are equal. A final run of a comparison or of
  the Rust tests needs it, such as `compat/exhaustion.py .work/runs/nextest -- cargo nextest run`.
  `compat/harness/run.py` does the same by itself, and `report.py` lists the scripts concerned.
* `compat/audit/controls/run.py` shows which mistakes the harnesses find; run
  it after a change of a harness. See `docs/harness-audit.md`.
* `compat/audit/evidence.py` says which cases, fault runs and tests execute each fsync, rename, lock and
  removal of the common C files; `compat/audit/evidence-common.tsv` has the result, and the reason for
  each place that none reaches.
* `compat/interop/interop.py` changes repositories with both implementations in
  turns and compares everything with upstream alone, for the workflows in
  `compat/interop/workflows` and the variants of `compat/interop/matrix.tsv`;
  `compat/interop/self_test.py` tests that harness.
* [verification.md](verification.md) lists the properties to be proved, and what
  has been proved. After a change to an `unsafe` block run
  `compat/verify/unsafe_inventory.py`.
* `compat/state/run.py` runs the unmodified upstream tests with both and
  compares the repositories after each test, all processes, their exit status
  and output; `compat/state/compare.py` shows the differences and
  `compat/state/self_test.py` tests that each kind is found. git-gui, git-citool
  and gitk are left out on both sides, because they open windows; the other programs that
  only one side has are in the summary (see `compat/state/run.py`).
* `compat/state` and `compat/faults` run on macOS and on Linux. What sees the programs
  differs: on Linux `compat/state` puts its library first into the ELF files and replaces
  `write()` and `read()` within glibc, since stdio does not call them through a table;
  `compat/faults` gets the system calls from the kernel (seccomp, Linux 5.19 or later).
* Never run a `*.setup` script by hand inside a checkout: it creates commits,
  branches and tags in whatever repository it finds. Use
  `d=$(mktemp -d) && cd "$d" && sh /absolute/path`.
