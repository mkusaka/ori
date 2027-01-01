# When fori refuses a command

If fori cannot perform an operation safely, it can stop before starting it. For example:

```console
$ fori difftool --dir-diff
fatal: not supported by fori yet: difftool --dir-diff; nothing was changed
```

**Nothing was changed** means the operation did not change the worktree, index, refs or objects. In this example no diff tool ran. The message goes to standard error and the command exits with status 128. There is no automatic retry with Git. Earlier commands in a script are not undone.

Read the name after the colon. It can be an option, a configuration key or a condition in the repository. An unrecognized option's value is omitted. Check [command coverage](COMMANDS.md) before choosing a different operation.

| If the message names… | What to check |
| --- | --- |
| `difftool --dir-diff` | Use a file comparison if you do not need directory synchronization. |
| `diff.tool`, `merge.tool`, or `browser.<name>.cmd` | Choose a tool you trust. Inspect its configured command before running it. |
| `mergetool.<name>.trustExitCode` | Only trust a tool's exit status if it reliably reports an unresolved merge as failure. |
| `mergetool.keepBackup` | Move an existing `.orig` backup somewhere safe before retrying. |
| `--suffix` | Give `bugreport` or `diagnose` a filename suffix, not a directory. Select the directory with `--output-directory`. |
| `help.htmlPath` or `help.browser` | Web help needs an installed documentation location and a configured browser. |
| HTTP or TLS transport helper | Install [both siblings](BUILD.md#http-and-tls-siblings) beside the real executable for HTTPS. There is no fallback to cleartext. |
| `http.sslVersion` | Use the default (TLS 1.2 or newer), `tlsv1.2` or `tlsv1.3`. Legacy versions are refused. |
| Other unsupported `http.ssl*`, `http.proxySSL*`, `http.schannel*`, `http.pinnedPubkey`, `GIT_SSL_*` or `GIT_PROXY_SSL_*` | Check [supported TLS settings](BUILD.md#https-settings). Only PEM client certificate and key types are supported. Backend and cipher selection, password prompts, pinning and TLS proxies are not implemented. Do not remove a required security policy to bypass a refusal. |
| `filtered child or pull checkout`, `filtered child with sibling checkout` | A non-forced branch checkout can prepare shell-filter output for a single attached child before writing. Other filtered layouts still need all child outputs verified before publication. |
| `reconnect occupied destination with retained submodule index` | An occupied but disconnected child can be reconnected only when its retained index is empty. An already attached child is checked in place during hard reset. Inspect the directory and index; do not delete either to bypass the refusal. |
| `repack expiration with special reachability` | Finish or abort the operation before dropping packed objects. A repack with complete replacement coverage does not need to expire loose copies. |

## Other failures

Do not infer that nothing changed from an exit code alone. A usage error, a failed hook, a tool that already ran, an interrupted write or a lock failure is not this refusal. Read the full diagnostic and check `git status` and any relevant output files before retrying. After a failed merge tool, keep any recovery copy until you have verified your work. Never remove another process's lock.
