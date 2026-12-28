# ori

A Rust port of the Git client, version 2.98.0. It reads and writes the same
repositories, speaks the same protocols and takes the same options as Git, and
runs on macOS and Linux. It neither contains nor calls the C implementation.

> **Under verification, not a release.** The port is still being compared with
> upstream Git. There is no finished version, no published binary and no promise
> of support yet. Do not use it for repositories of which you have no other copy.

* [docs/PORTING.md](docs/PORTING.md): how the port corresponds to the C sources
  and how it is tested
* [docs/porting-map.tsv](docs/porting-map.tsv): the Rust module of each C file
* [docs/unverified.md](docs/unverified.md): what is not verified
* [compat/results](compat/results): results of comparisons with upstream
* [docs/PLAN.md](docs/PLAN.md): what comes next

Build and install:

    cargo build --release
    PO_DIR=<git sources>/po sh compat/install.sh target/release <prefix>

`PO_DIR` is optional and installs upstream's translations.

## Tests

Every push and every pull request runs the tests of the crates on Linux and macOS,
and the official tests of Git 2.98.0 on Linux ([ci.yml](.github/workflows/ci.yml)).
The whole comparison with upstream is started by hand, on Linux
([linux-full.yml](.github/workflows/linux-full.yml)) and on macOS
([macos-full.yml](.github/workflows/macos-full.yml)); the official tests on macOS run
on a machine of the project. The proofs ([docs/verification.md](docs/verification.md))
run whole by hand, and on a push where it can affect them
([proofs.yml](.github/workflows/proofs.yml)).

Some differences from upstream are on purpose; that list and its test cases are not
part of this repository. Commit names in documents and records from before the
publication are those of the unpublished history.

## Licence

GPL-2.0-only. ori is derived from Git and distributed under the GNU General Public
License, version 2 and no other version ([LICENSE](LICENSE)). [NOTICES](NOTICES)
has the note that Git puts before its licence, and the notices of the files that came
to Git under other terms.
