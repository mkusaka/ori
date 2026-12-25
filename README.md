# ori

A Rust port of the Git client, version 2.98.0. It reads and writes the same
repositories, speaks the same protocols and takes the same options as Git, and
runs on macOS and Linux. It neither contains nor calls the C implementation.

* [docs/PORTING.md](docs/PORTING.md): how the port corresponds to the C sources
  and how it is tested
* [docs/porting-map.tsv](docs/porting-map.tsv): the Rust module of each C file
* [docs/known-differences.md](docs/known-differences.md): where it differs on
  purpose
* [compat/results](compat/results): results of comparisons with upstream
* [docs/PLAN.md](docs/PLAN.md): what comes next

Build and install:

    cargo build --release
    PO_DIR=<git sources>/po sh compat/install.sh target/release <prefix>

`PO_DIR` is optional and installs upstream's translations.

ori is derived from Git and distributed under the GNU General Public License,
version 2 ([LICENSE](LICENSE)). [NOTICES](NOTICES) has the notices of the files
that came to Git under other terms.
