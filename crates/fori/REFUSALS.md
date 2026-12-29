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

## Other failures

Do not infer that nothing changed from an exit code alone. A usage error, a failed hook, a tool that already ran, an interrupted write or a lock failure is not this refusal. Read the full diagnostic and check `git status` and any relevant output files before retrying. After a failed merge tool, keep any recovery copy until you have verified your work. Never remove another process's lock.
