#!/usr/bin/env python3
"""Lists every use of `unsafe` in the sources with its precondition and the
property of docs/verification.md that covers it.

    unsafe_inventory.py          writes docs/unsafe.tsv
    unsafe_inventory.py --check  fails if that file is out of date

The precondition is the SAFETY comment in the source, which clippy requires. The
property follows from RULES: the first rule that matches decides. Test code
(tests/, examples/ and `mod tests`) and the harnesses of proofs (`proofs` and
`mod proofs`) are counted, but not listed.
"""

import collections
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "docs/unsafe.tsv"

UNSAFE = re.compile(r"\bunsafe\b(?=\s*(\{|fn\b|impl\b|extern\b|trait\b|\())|\bunsafe\b(?=\s*$)")
CALL = re.compile(r"\b(?:libc|z|libz_sys|pcre2_sys|ffi|sys|curl|crate::\w+)::(\w+)\s*\(")
METHOD = re.compile(r"\b(from_raw_parts(?:_mut)?|assume_init\w*|from_ptr|from_raw(?:_fd)?|as_ref|as_mut|write|read|dealloc|alloc|transmute|"
                    r"new_unchecked|unwrap_unchecked|from_utf8_unchecked|copy_nonoverlapping|zeroed|getenv|setenv|unsetenv)\s*(?:::<[^>]*>)?\(")

SINGLE = r"\b(setenv|unsetenv|localtime|gmtime|tzset|setlocale|fork|daemonize)\b"
BUFFER = r"\b(read|write|pread|pwrite|readv|writev|getcwd|readlink|getentropy|recv|send|gethostname|poll|select|strftime|readdir|getgroups)\b"
STRUCT = r"\b(stat|lstat|fstat|statfs|fstatfs|statvfs|tcgetattr|tcsetattr|getrlimit|setrlimit|uname|sigaction|sigemptyset|sigaddset|pthread_sigmask|sigprocmask|gettimeofday|clock_gettime|localtime_r|gmtime_r|mktime|ioctl|getpwuid\w*|getpwnam\w*|getgr\w*|getaddrinfo|freeaddrinfo|bind|connect|accept|getsockname|getpeername|getsockopt|setsockopt|getnameinfo|waitpid|pipe|socketpair|setitimer|utimes|utimensat|futimens|assume_init|zeroed|sysctl\w*|proc_pid\w*|getrusage)\b"
PATHS = r"\b(strto\w+|inotify_add_watch|open|openat|unlink|unlinkat|rename|link|symlink|mkdir|mkdtemp|mkstemps?|rmdir|chmod|chdir|access|opendir|closedir|utime|exec\w+|strerror|from_ptr|mkfifo|syslog|openlog|shm_open|sem_open|chown|lchown|truncate|getenv|chroot|setxattr|fopen|initgroups|dlsym|gettext|bindtextdomain|textdomain|iconv_open)\b"
PLAIN = r"\b(time|inotify_init1|inotify_rm_watch|sync_file_range|getpid|getppid|close|umask|kill|dup2?|isatty|fsync|fcntl|getuid|geteuid|getgid|getegid|setsid|setuid|setgid|_exit|exit|raise|signal|sysconf|ftruncate|lseek|fchmod|flock|shutdown|socket|listen|getpgid|getpgrp|setpgid|tcgetpgrp|tcsetpgrp|alarm|nice|sleep|usleep|sync|wcwidth|iswprint|toupper|htons|ntohs|pthread_\w+|atexit|abort|nl_langinfo|fclose|fileno|sigpending|errno|__error|__errno_location|posix_fadvise|getpagesize|tcflush|exit_group|mach_\w+)\b"

# (path, text of the block with its comment, property)
RULES = [
    (r"", r"^unsafe extern\s*\{", "U16"),
    (r"cache_entry\.rs", r"UnchangedEntries", "U02"),
    (r"cache_entry\.rs", r"", "U01"),
    (r"(preload_index|parallel_checkout)\.rs", r"UnchangedEntries|Send|Sync", "U02"),
    (r"gitcore/src/alloc\.rs", r"", "U03"),
    (r"githttp/", r"", "U14"),
    (r"", r"\b(mmap|munmap|msync|madvise)\b|mapping", "U04"),
    (r"(tempfile|sigchain|progress)\.rs", r"", "U05"),
    (r"run_command\.rs", r"\b(fork|exec\w*|execv\w*|dup2|_exit)\b", "U13"),
    (r"run_command\.rs", r"\b(as_ref|transmute|kill)\b", "U05"),
    (r"", r"signal handler|async-signal|sigaction|\bsignal\(|sighandler", "U05"),
    (r"gitcore/src/transport\.rs", r"leaked boxes", "U05"),
    (r"git_zlib\.rs", r"", "U06"),
    (r"", r"\bz::|libz_sys|deflate|inflate|crc32", "U06"),
    (r"(pcre2|regex)\.rs", r"", "U07"),
    (r"reftable/system\.rs", r"leaked allocations|into_raw", "U05"),
    (r"", SINGLE, "U12"),
    (r"", r"impl\b.*\b(Send|Sync)\b|transmute|lifetime|from_raw_fd|BorrowedFd|static_mut", "U15"),
    (r"", BUFFER, "U08"),
    (r"", STRUCT, "U10"),
    (r"", PATHS, "U09"),
    (r"", PLAIN, "U11"),
]


def blank(src):
    """The source with comments and literals replaced by spaces."""
    out, i, n = [], 0, len(src)
    token = re.compile(
        r'//[^\n]*|/\*.*?\*/|b?r(#*)".*?"\1|[bc]?"(?:\\.|[^"\\])*"|b?\'(?:\\.[^\']*|[^\'\\])\'', re.S
    )
    while i < n:
        m = token.search(src, i)
        if not m:
            out.append(src[i:])
            break
        out.append(src[i : m.start()])
        out.append(re.sub(r"[^\n]", " ", m.group()))
        i = m.end()
    return "".join(out)


def body(code, start):
    """The text from `start` to the end of the first block or statement."""
    depth = 0
    for i in range(start, len(code)):
        if code[i] in "{(":
            depth += 1
        elif code[i] in "})":
            depth -= 1
            if depth <= 0 and code[i] == "}":
                return code[start : i + 1]
            if depth < 0:
                return code[start:i]
        elif code[i] == ";" and depth == 0:
            return code[start : i + 1]
    return code[start:]


def comment_above(lines, at):
    """The nearest SAFETY comment above line `at`, within one statement."""
    for i in range(at, max(-1, at - 14), -1):
        text = lines[i].strip()
        inline = text.find("// SAFETY:")
        if inline >= 0 or text.startswith("/// # Safety"):
            words = [text[inline + 10 :] if inline >= 0 else ""]
            for line in lines[i + 1 :]:
                line = line.strip()
                if not line.startswith("//"):
                    break
                words.append(line.lstrip("/"))
            return " ".join(" ".join(words).split())
        if i < at and re.match(r"\s*(pub(\(\w+\))? )?fn ", lines[i]):
            break
    return ""


def entries(path, *, with_source=False):
    src = path.read_text()
    code, lines = blank(src), src.split("\n")
    code_lines = code.split("\n")
    tests = next((i for i, l in enumerate(code_lines) if re.match(r"(pub )?mod (tests?|proofs) \{", l)), len(lines))
    rel = str(path.relative_to(ROOT))
    above = ""
    for m in UNSAFE.finditer(code):
        if re.match(r"unsafe\s+extern\s+fn\s*\(", code[m.start() :]):
            continue  # the type of a function pointer; calling it is a block
        at = code.count("\n", 0, m.start())
        if at >= tests:
            yield None
            continue
        text = body(code, m.start())
        kind = (m.group(1) or "{").strip()
        kind = {"{": "block", "(": "attribute"}.get(kind, kind)
        indent = len(code_lines[at]) - len(code_lines[at].lstrip())
        item = "-"
        for i in range(at, -1, -1):
            f = re.match(r"(\s*)(?:pub(?:\([^)]*\))? )?(?:const )?(?:unsafe )?(?:extern +)?fn (\w+)", code_lines[i])
            if f and (len(f.group(1)) < indent or i == at):
                item = f.group(2)
                break
        if kind in ("impl", "extern"):
            item = " ".join(code_lines[at].split()).removesuffix("{").removesuffix("{}").strip()
        calls = sorted(set(CALL.findall(text)) | set(METHOD.findall(text)))
        why = comment_above(lines, at)
        if re.match(r"as above\b", why, re.I) and above:
            why = f"as above: {above}"
        elif why:
            above = why
        if kind == "extern" and re.match(r"unsafe\s+extern\s*\{", text):
            why = why or "the declarations match the C headers."
        elif kind == "extern":
            why = why or "only called by the library it was registered with."
        prop = next((p for f, t, p in RULES if re.search(f, rel) and re.search(t, text + " " + why)), "U15")
        entry = rel, item, kind, ",".join(calls) or "-", why or "MISSING", prop
        yield (*entry, src[m.start() : m.start() + len(text)]) if with_source else entry


def main():
    rows, tests = [], 0
    for path in sorted((ROOT / "crates").rglob("*.rs")):
        if {"tests", "examples", "target", "proofs"} & set(path.relative_to(ROOT).parts) or path.name.endswith("proofs.rs"):
            tests += len(UNSAFE.findall(blank(path.read_text())))
            continue
        for e in entries(path):
            if e:
                rows.append(e)
            else:
                tests += 1
    text = "file\titem\tkind\tcalls\tprecondition\tproperty\n" + "".join("\t".join(r) + "\n" for r in rows)
    count = collections.Counter(r[5] for r in rows)
    print(f"{len(rows)} uses, {tests} more in tests and proofs;", " ".join(f"{k}={v}" for k, v in sorted(count.items())))
    missing = [r for r in rows if r[4] == "MISSING"]
    for r in missing:
        print("no precondition:", *r[:4], file=sys.stderr)
    if "--check" in sys.argv[1:]:
        if OUT.read_text() != text:
            sys.exit("docs/unsafe.tsv is out of date")
    else:
        OUT.write_text(text)
    sys.exit(bool(missing))


if __name__ == "__main__":
    main()
