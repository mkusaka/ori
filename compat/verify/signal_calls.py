"""Partial U05/U13 review. Run python3 -B compat/verify/signal_calls.py.

Each row of signal_calls.tsv is a reviewed caller, its source call sites
(including methods and macros, in order), and the crate edges to follow.
Also compare the system calls with the reviewed subset below. This is not a
Rust parser: inspect indirect calls, Drop, macro expansions and cfg by hand.
--ir FILE supplements the table with optimized direct calls, including those
inside known unsafe subtrees. Build the file with:
 CARGO_INCREMENTAL=0 cargo +ohm rustc --locked -p gitcore --lib -- \
   --emit=llvm-ir -Cdebuginfo=0 -Copt-level=1 -Ccodegen-units=1
Use `find target/debug -name 'gitcore-*.ll'` in a clean target. Compiler inlining,
merging, target-specific code and indirect calls prevent a complete inventory.
"""
import argparse
import os
import re
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SRC = ROOT / 'crates/gitcore/src'
TABLE = Path(__file__).with_suffix('.tsv')
# POSIX.1-2017, System Interfaces 2.4.3, signal-safety(7) on Linux and
# sigaction(2)/signal(3) on Darwin. A subset, not the whole POSIX list.
SAFE = set('''_exit chdir clock_gettime close dup2 execve fcntl getpid kill
lstat raise rmdir sigaction sigaddset sigemptyset signal sigprocmask tcgetattr
tcsetattr unlink waitpid write
access chmod connect fstat isatty lseek memchr memcmp open pipe pthread_sigmask
read readlink rename sigfillset socket stat strlen utime'''.split())
# The unpruned IR also reaches the following families through diagnostics,
# target initialization, configuration and exit-only branches. Not approvals.
IR_REVIEW = {
    'malloc free posix_memalign realloc': 'heap management',
    'pthread_mutex_lock pthread_mutex_unlock': 'mutex reentry',
    'fork': 'atfork callbacks not checked',
    'mktime strftime nl_langinfo strcasestr strncasecmp': 'time/locale state',
    'regcomp regerror regexec regfree': 'regex engine and storage',
    'getpwnam setenv': 'shared account or environment state',
    'getentropy mmap munmap statfs sysconf sysctl': 'no portable signal guarantee assumed',
    'crc32': 'external library, initialization not checked',
    '<indirect>': 'unresolved dispatch',
}
IR_REASON = {fn: reason for group, reason in IR_REVIEW.items() for fn in group.split()}
# Named as types, not called.
TYPES = {'c_int', 'c_char', 'c_void', 'sigset_t', 'termios', 'pid_t', 'pollfd', 'sighandler_t', 'sigaction', 'timespec', 'tm', 'time_t'}
EXCEPT = {
    'poll': 'U05 terminal and U13 child: xwrite EAGAIN retry; may block indefinitely, no cross-platform safety credit, finding',
    '__error': 'Darwin thread errno lvalue (errno(2)); save/restore on return',
    '__errno_location': 'Linux thread errno lvalue (errno(3)); save/restore on return',
    'localtime_r': 'trace local timestamp; timezone state, not guaranteed, finding',
    'gmtime_r': 'trace UTC timestamp; reentrant is not signal-safe, finding',
    'strerror': 'trace write error; shared message storage, finding',
    'iconv_open': 'Darwin directory normalization, converter allocation, finding',
    'iconv': 'Darwin directory normalization, converter state, finding',
    'iconv_close': 'Darwin directory normalization, converter release, finding',
    'opendir': 'recursive cleanup, directory stream allocation, finding',
    'readdir': 'recursive cleanup, directory stream state, finding',
    'closedir': 'recursive cleanup, directory stream disposal, finding',
}
for macro in 'WIFSIGNALED WTERMSIG WIFEXITED WEXITSTATUS'.split():
    EXCEPT[macro] = 'wait(2) status decoding, integer operations in Rust libc'


# A change of these arguments/guards can reach exit-only edges without
# adding a call site. Strings are stripped before checking.
GUARDS = {
    'run_command:cleanup_children_on_signal': ('cleanup_children(sig, true)', 1),
    'run_command:cleanup_children': ('handler != 0 && !in_signal', 1),
    'run_command:finish_command_in_signal': ('wait_or_whine(pid, b, true)', 1),
    'run_command:wait_or_whine': ('!in_signal', 4),
    'reftable/system:remove_on_signal': ('remove_active(true)', 1),
    'reftable/system:remove_active': ('if in_signal_handler {', 1),
}


def body(key):
    module, name = key.split(':')
    text = (SRC / (module + '.rs')).read_text()
    if name == 'fork_child':
        return text.split('cmd.pid = libc::fork();', 1)[1].split('check_bug(', 1)[0]
    hits = list(re.finditer(r'^( *)[^/\n]*?\bfn\s+' + name + r'\s*(?:<[^>]*>)?\s*\(', text, re.M))
    if len(hits) != 1:
        raise ValueError((key, len(hits)))
    start = text.index('{', hits[0].end())
    end = start + 1 if text.startswith('{}', start) else text.index('\n' + hits[0][1] + '}', start)
    return re.sub(r'//[^\n]*|"(?:\\.|[^"\\])*"', '', text[start:end])


def calls(key):
    code = re.sub(r'::<[^<>]*>', '', body(key))
    return ' '.join(x for x in re.findall(r'(?:\.|\b)(?:\w+::)*\w+!(?=\s*[({\[])|(?:\.|\b)(?:\w+::)*\w+(?=\s*\()', code)
                    if x not in ('if', 'while', 'match', 'for', 'return', 'as', 'let', 'in'))


def walk(graph, root):
    todo, seen = [root], set()
    while todo:
        key = todo.pop()
        if key not in seen:
            seen.add(key)
            todo.extend(graph.get(key, []))
    return sorted(seen)


def inventory(path, roots):
    """LLVM text, not nm: keep calls associated with their caller."""
    graph, labels = {}, {}
    previous = ''
    caller = None
    with path.open() as lines:
        for line in lines:
            if line.startswith('define '):
                caller = line.split('@', 1)[1].split('(', 1)[0]
                graph[caller] = set()
                if previous.startswith('; '):
                    labels[caller] = previous[2:].strip()
            elif line.startswith('}'):
                caller = None
            elif caller and ('call ' in line or 'invoke ' in line):
                match = re.search(r'[@%]([^ ()]+)\(', line)
                if match:
                    symbol = match[1] if match[0][0] == '@' else '<indirect>'
                    graph[caller].add(symbol)
            if not line.startswith('; Function Attrs:'):
                previous = line
    errors = []
    for root in roots:
        module, name = root.split(':')
        if name == 'fork_child':
            name = 'run_child'
        names = [s for s in graph if s.endswith(name) and module.split('/')[-1] in s]
        if not names:
            print('IR missing/inlined:', root)
            if not module.startswith('../'):
                errors.append('missing gitcore IR root: ' + root)
        for symbol in names:
            print('IR', root, symbol)
            for item in walk(graph, symbol):
                label = labels.get(item, item)
                print('   ', label)
                suspect = re.search(r'__rust_(?:alloc|dealloc|realloc)|mutex|fmt_arguments', label, re.I)
                if suspect:
                    reason = 'allocator, lock or formatting dependency'
                elif item in graph or item.startswith(('llvm.', '_R', '_ZN')):
                    continue
                elif item in SAFE or item in ('__error', '__errno_location'):
                    continue
                else:
                    reason = EXCEPT.get(item, IR_REASON.get(item, 'unclassified external'))
                # The IR also follows exit-only branches and fallback paths.
                # Don't silently bless their symbols as signal safe.
                print('  IR review required:', root, label, reason)
                if name == 'run_child' and item != 'poll':
                    errors.append('unexpected child dependency: ' + item)
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--ir', type=Path)
    args = parser.parse_args()
    roots, graph, sites = [], {}, {}
    errors = []
    for line in TABLE.read_text().splitlines():
        if not line or line.startswith('#'):
            continue
        kind, key, expected, edges = line.split('\t')
        if kind != '-':
            roots.append(key)
        graph[key] = [] if edges == '-' else edges.split()
        if expected == '-':
            expected = ''
        actual = sites[key] = calls(key)
        if key in GUARDS:
            guard, count = GUARDS[key]
            if body(key).count(guard) != count:
                errors.append(f'{key}: review guard {guard!r}')
        if expected != actual:
            errors.append(f'{key}: expected {expected!r}, saw {actual!r}')
        # A call of something in parentheses, or a function of the system that is only named (a pointer to it), is not among the calls.
        code = body(key)
        if re.search(r'\)\s*\(', code):
            errors.append(f'{key}: a call in parentheses, whose name is not seen')
        named = set(re.findall(r'\b(?:libc|ffi)::([a-z]\w*)', re.sub(r'\b(?:libc|ffi)::(\w+)(?=\s*\()', '', code)))
        for fn in sorted(named - TYPES):
            errors.append(f'{key}: libc::{fn} is named without a call')
        for fn in re.findall(r'\b(?:libc|ffi)::(\w+)', actual.replace('std::ffi::', 'std::')):
            if fn in EXCEPT:
                print('exception', key, fn, EXCEPT[fn])
            elif fn not in SAFE:
                errors.append(f'{key}: unreviewed libc::{fn}')
    # Check the handwritten selection against the documented callback files.
    # SIG_IGN, SIG_DFL and exit-only registrations are not Rust handlers.
    files = {row.split('\t')[3] for row in (ROOT / 'docs/signal-handlers.tsv').read_text().splitlines()
             if row and not row.startswith('#')}
    for file in sorted(files):
        text = (SRC / file).read_text().split('#[cfg(test)]\nmod tests')[0]
        for fn in re.findall(r'extern "C" fn (\w+)\(\w+: (?:i32|(?:\w+::)*c_int)\)', text):
            if file[:-3] + ':' + fn not in roots:
                errors.append(f'unreviewed callback: {file} {fn}')
    # A file that installs a handler, or has such a function, has to be in that list.
    for crate in ('gitcore', 'githttp', 'ori'):
        for path in sorted((ROOT / 'crates' / crate / 'src').rglob('*.rs')):
            if path.name == 'proofs.rs' or 'proofs' in path.parts:
                continue  # only compiled for Kani
            text = path.read_text().split('#[cfg(test)]\nmod tests')[0]
            name = os.path.relpath(path, SRC)
            if name not in files and re.search(
                    r'extern "C" fn \w+\(\w+: (?:i32|(?:\w+::)*c_int)\)|\b(?:push_common|push_raw|sigaction)\(|\b(?:sigchain::push|libc::signal)\(', text):
                errors.append(f'{name} has a handler and is not in docs/signal-handlers.tsv')
    reached = set()
    for root in roots:
        print('\n', root)
        for key in walk(graph, root):
            reached.add(key)
            print(' ', key, '=>', sites[key])
    if reached != set(graph):
        errors.append(f'unreachable rows: {set(graph) - reached}')
    if args.ir:
        errors.extend(inventory(args.ir, roots))
    if errors:
        raise SystemExit('\n'.join(errors))
    print('Reviewed call sites unchanged; see signal_calls.md for findings.')


if __name__ == '__main__':
    main()
