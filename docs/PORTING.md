# Porting rules

Base: Git v2.98.0, commit `dec13ab65fd1479d0d70a320aeac692fd289dcf2`.
Upstream C is the specification. Port the algorithm, control flow, state
transitions and ordering of the C code; do not infer behaviour from tests.

## Layout

* One upstream C file maps to one module with the same name in
  `crates/gitcore/src` (`-` becomes `_`; directories stay directories).
  Commands live in `builtin/<command>.rs` as `cmd_<command>`.
* `docs/porting-map.tsv` records upstream file, Rust module and status.
* `crates/ori` only contains the `git` executable.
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

## Unported behaviour

Code paths that are not ported yet must `die!("not ported: ...")`. Never
return success, skip a check, or approximate the result. A test that expects
failure does not count as passing because of such an error.

## Verification

* `compat/upstream/build.sh` builds the reference; `compat/harness/run.py`
  runs the unmodified upstream tests against either implementation.
* `cargo test` and `cargo clippy --all-targets` stay clean.
