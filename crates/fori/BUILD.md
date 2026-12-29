# Building fori

Run `cargo build --locked --release -p fori -p fori-watch` **from this directory**.
Cargo discovers `.cargo/config.toml` from the working directory, not from an
external `--manifest-path`. The native output directory is
`target/$(rustc -vV | awk '/^host:/ {print $2}')/release`. CI also provides
`target/release/fori` and `target/release/fori-watch` as symlinks.

GNU/Linux builds are static PIE. `build.target = "host-tuple"` separates
native target crates from build scripts and proc macros, which stay dynamic.
Stable Cargo applies target rustflags to all profiles, including debug.
macOS keeps its system loader. `RUSTFLAGS` replaces target rustflags; for
Linux interposition tests use `RUSTFLAGS=-Ctarget-feature=-crt-static cargo
build --locked --release --target-dir target-dynamic -p fori` (the CI
composite action's `dynamic: true` input builds both).

A static executable can still need local configuration files, locale data
and matching glibc modules for non-default NSS providers. Test the target
system's account and hostname lookups. SSH runs as a separate program.

## Distribution

The GNU build links the system glibc archive (LGPL-2.1-or-later) and may
include GCC runtime objects under the GCC Runtime Library Exception. Cargo's
package list is not a complete licence inventory. Before distributing a
binary, retain the applicable copyright notices, licence texts and exceptions,
provide corresponding source for the linked library including any changes,
and provide the application source or object files and build instructions
needed to relink with a modified library. Permit modification and reverse
engineering for debugging such modifications. Check these against the exact
toolchain and archives used; CI's configuration and ELF checks are not a
substitute for preparing those materials.
