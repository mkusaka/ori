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
Linux interposition tests, use the same flags as the CI action. Disabling
static linking alone can leave direct syscalls invisible to the checkpoints.

```sh
RUSTFLAGS='-C target-feature=-crt-static --cfg rustix_use_libc' \
  cargo build --locked --release --target-dir target-dynamic -p fori
```

The CI action's `mode: interpose` builds just this client. Use a separate
release job when both can build in parallel; `dynamic: true` in release mode
builds both serially.

A static executable can still need local configuration files, locale data
and matching glibc modules for non-default NSS providers. Test the target
system's account and hostname lookups. SSH runs as a separate program.

## Optional ordered static CLI

On native GNU/Linux, with lld, binutils, Valgrind and `FORI_GIT` set to the
pinned Git, run `bash ci/ordered.sh` from here. Use the result under
`target/ordered/<host>/release/fori` only if the command succeeds. Normal
release builds do not train or use an order file.

Generate the order from the current static baseline: mangled names depend
on the compiler, target and build inputs. Checking in a list would pin one
build's names, not its layout on another target. The order digest is part
of Cargo's linker flags. The script checks the baseline and order hashes,
static PIE and hardening, symbol coverage and order in the linked image.
Archive `target/ordered/{inputs.sha256,symbols.txt,variant-flags.txt}` with
the toolchain, linker and Valgrind versions. Training may vary by host;
compare these inputs before claiming a reproducible layout. `show` remains
outside the training set.

## HTTP and TLS siblings

Build and install both executables next to the real `fori` binary:

```sh
cargo build --locked --release -p fori-net --features plain-http --bin fori-http
python3 net/tls/check.py
cargo build --locked --release --manifest-path net/tls/Cargo.toml --target-dir target -p fori-tls
```

`plain-http` selects the HTTP engine, not a cryptography provider. `fori-http`
is GPL-2.0-only: it still uses `fori-net` and `fori-core` (including packet,
trace and file-lock code). It speaks the [pipe protocol](HTTP-PROTOCOL.md)
to a separate [MIT program](net/tls/LICENSE). Only `fori-tls` links ring.
It has its own Cargo workspace and lockfile, no shared project source,
path dependencies or Git protocol parser. Run fmt and clippy separately with
`--manifest-path net/tls/Cargo.toml` as well as on the main workspace.
Do not add a provider to the workspace rustls features. The `http` feature
of `fori-net` additionally builds the provider-neutral trial, not the deployed
TLS program. Use `cargo tree --locked -e normal --prefix none -p fori` to
check that neither hyper nor rustls is in the main client.

For local tests build `fori` and both siblings without `--release`, set
`FORI_GIT` to the reference executable and run:

```sh
bin="target/$(rustc -vV | awk '/^host:/ {print $2}')/debug"
python3 -B tests/compat/https.py "$bin/fori-http" "$bin/fori"
```

The fixture uses OpenSSL with `req -addext`, `pgrep` and `ps`. It creates
disposable certificates and keys and uses Git's own `http-backend` locally.
Only CI checks the public repository against the system trust store.

### HTTP request limits

Smart HTTP and HTTPS process one request at a time per worker. Setting
`http.maxRequests=1` therefore needs no extra throttling. Larger limits
and `GIT_HTTP_MAX_REQUESTS` do not enable parallel requests. A positive
`http.minSessions` keeps one reusable session; nonpositive values are
unsupported. A session can reconnect if the server closes a connection.

Use signed 32-bit integers for these two settings, `http.lowSpeedLimit`,
`http.lowSpeedTime`, `http.maxRetries`, `http.retryAfter` and
`http.maxRetryTime`. The limit applies after scaling suffixes such as `k`.

The same numeric rules apply to `http.keepAliveIdle` and
`http.keepAliveInterval` (seconds) and `http.keepAliveCount` (probes).
The HTTP and TLS workers enable TCP keepalive on direct and proxy TCP
connections. Negative settings select defaults of 60 seconds idle, 60
seconds between probes and 9 probes. The OS may reject individual values;
probe settings are best effort and do not replace low-speed timeouts.

`GIT_TCP_KEEPIDLE`, `GIT_TCP_KEEPINTVL` and `GIT_TCP_KEEPCNT` override
these settings. Like the numeric `GIT_HTTP_LOW_SPEED_*` and retry
overrides, they take decimal integers, not scaled config values. Invalid
overrides produce a warning and leave the configured value in effect.

### HTTPS settings

`clone`, `fetch`, `ls-remote`, `push` and `remote-http` downloads verify the
server name and certificate by default. The TLS helper uses the platform
verifier or explicit PEM roots (`http.sslCAInfo` file, `http.sslCAPath`
directory, or both) instead of the system store. Use a dedicated directory:
all PEM certificates in its regular files are loaded, not just hashed names.
`http.sslCert` takes a PEM chain and `http.sslKey` an unencrypted PEM key;
without a separate key path the certificate file must contain the key too.
You can specify `http.sslCertType=PEM`, `http.sslKeyType=PEM` and
`http.sslCertPasswordProtected=false` explicitly. `GIT_SSL_CERT_TYPE` and
`GIT_SSL_KEY_TYPE` override their respective type settings. Other formats
and password-protected keys are unsupported. Specifying a type does not
provide an identity or change certificate verification.
These four paths and `http.cookieFile` accept absolute paths, paths relative
to the command directory, or `~/` with an absolute `HOME`. For example,
`fori config --global http.sslCAInfo '~/.config/git/ca.pem'` selects a CA
file under the current user's home directory. Named-user paths are not
supported. Use literal paths without `~` for environment overrides.
`http.sslVersion` accepts `tlsv1.2` (the default minimum) or `tlsv1.3`.

The original URL selects `http.<url>.*` settings. `GIT_SSL_CAINFO`,
`GIT_SSL_CAPATH`, `GIT_SSL_CERT`, `GIT_SSL_KEY` and `GIT_SSL_VERSION` take
precedence. `http.sslVerify=false` or the presence of `GIT_SSL_NO_VERIFY`
disables server authentication for the original origin, **not** a redirect
to another origin. Leave verification enabled. Discovery can upgrade HTTP
to HTTPS but never downgrade. Client identity, authorization, cookies and
extra headers stay on the original origin.

An explicit `http.extraHeader=Authorization: ...` replaces automatic
origin authentication. `Authorization:` alone suppresses it. Neither case
uses an origin credential helper, even with proactive authentication.
An empty `http.extraHeader` resets the list and restores normal selection.
`Accept-Encoding: identity` replaces the gzip default; `Accept-Encoding:`
removes it. Git's explicit smart RPC media headers still apply.

Use a plain HTTP proxy with CONNECT (`http.proxy`, `https_proxy` or
`HTTPS_PROXY`).

`no_proxy` takes precedence over `NO_PROXY`. Use comma-separated domain
names, literal addresses or IPv4 ranges such as `192.0.2.0/24`. Address
ranges match literal IPv4 hosts only, not names that resolve to those
addresses. Use `*` alone to bypass all proxies. If the first connection
uses an HTTP proxy, a discovery redirect to an excluded host goes direct,
without proxy credentials. Further redirects can use the same proxy again.
If the original host bypasses a proxy, a redirect can still use a plain
HTTP proxy without credentials from `http.proxy`, `remote.<name>.proxy`
or the environment. A bypassed proxy with a login or a SOCKS proxy remains
unavailable. Redirects that need an unavailable route are refused. SOCKS
routes cannot switch to direct access.

For an HTTP URL, `http_proxy` takes precedence over `all_proxy` and
`ALL_PROXY`. If neither configuration nor the environment selects a proxy,
an upgrade to HTTPS checks `https_proxy` and then `HTTPS_PROXY`. An
explicitly empty initial proxy disables this lookup. A nonempty initial
proxy remains selected across upgrades, subject to `no_proxy` on each host.
Update `fori-http` alongside `fori`.

For a proxy connection, `GIT_HTTP_PROXY_AUTHMETHOD` overrides
`remote.<name>.proxyAuthMethod`, which overrides the URL-matched
`http.proxyAuthMethod`. Only Basic is supported. If the selected method
is unsupported, the client stops before requesting proxy credentials or
connecting. Basic credentials are not encrypted on the plain HTTP hop to
the proxy, even when the destination uses HTTPS. See [refusals](REFUSALS.md)
for unsupported settings.

### Licence inventory of the two helper builds

Declared licences of normal Cargo dependencies, union of macOS arm64 and
GNU/Linux arm64 and x86-64 for this lockfile. Alternatives are choices, not
additional requirements. This is not legal clearance or a substitute for
licence texts. Check `cargo metadata --locked --format-version 1` against
`cargo tree --locked -e normal --target <triple>` for each build above.

Both helpers:

- MIT: slab.
- MIT OR Apache-2.0: async-channel, async-executor, async-fs, async-io, async-lock, async-net, async-process, async-signal, async-task, atomic-waker, bitflags, blocking, cfg-if, concurrent-queue, crossbeam-utils, errno, event-listener, event-listener-strategy, fastrand, futures-core, futures-io, futures-lite, httparse, libc, parking, pin-project-lite, piper, polling, signal-hook-registry, smol.
- Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT: linux-raw-sys, rustix.

TLS only:

- Apache-2.0 AND ISC: ring 0.17.14. Preserve its LICENSE, LICENSE-other-bits, LICENSE-BoringSSL and file notices.
- Apache-2.0 OR ISC OR MIT: rustls 0.23.49, rustls-native-certs 0.8.5.
- ISC: rustls-webpki, untrusted.
- BSD-3-Clause: subtle.
- MIT OR Apache-2.0: core-foundation, core-foundation-sys, futures-rustls, getrandom, log, once_cell, openssl-probe, rustls-pki-types, rustls-platform-verifier 0.7.1, security-framework, security-framework-sys, zeroize.

HTTP only:

- GPL-2.0-only: fori-core, fori-net.
- MIT: bytes, h2, http-body, http-body-util, hyper 1.13.1, memoffset, nix, tokio, tokio-util, tracing, tracing-core, try-lock, want.
- MIT OR Apache-2.0: block-buffer, cpufeatures, crypto-common, digest, equivalent, fnv, futures-channel, futures-sink, hashbrown, http, hybrid-array, indexmap, itoa, sha1, sha1dc, sha2, signal-hook, smallvec, typenum.
- Unlicense OR MIT: memchr. Zlib: zlib-rs.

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
