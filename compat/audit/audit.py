#!/usr/bin/env python3
"""Compares the names in the C sources of upstream with those in the Rust code.

usage: audit.py <upstream build> [--ori <prefix>] [--list CATEGORY] [--untested] [--verbose]

The sources are the C files of docs/porting-map.tsv without those of the test tool. The categories:

  config   keys of the configuration that are read, written or compared
  env      environment variables that are read or set
  option   options in the tables of parse-options and in hand-written parsers
  advice   keys of advice.c
  trace2   regions, data, counters, timers, command names and modes, child classes
  hook     names of hooks
  message  texts of errors, warnings, advice and output; four of five pairs of
           adjacent words have to be there. Many texts are composed differently, so
           that this is only a list for reading: use --list message
  helper   (with --ori) what `git <command> [<subcommand>] --git-completion-helper-all`
           prints and `-h` shows, for every command that both binaries know

A name counts as "module" if a string with it is in the Rust module of the same C
file, as "elsewhere" if it is only in another one (or, for trace2, if there is no call
with both the category and the label), as "script" if it is only in the
shipped shell and Perl scripts of upstream, and otherwise as "missing".
That a name occurs says nothing about what it does: this finds gaps, it does not
prove that there are none.

exceptions.tsv explains names (globs) that are missing for a reason. Names that are
missing without one, and exceptions that no longer apply, make the script fail.
"""
import argparse, bisect, collections, concurrent.futures as cf, fnmatch, os, re, subprocess, sys, tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
# Tables made from the documentation, not code that uses the names.
GENERATED = {"config_list.rs", "command_list.rs"}

C_TOKEN = re.compile(r'''
    (?P<skip>/\*.*?\*/|//[^\n]*|\\\n|\s+)
  | (?P<str>"(?:[^"\\\n]|\\.)*")
  | (?P<chr>'(?:[^'\\]|\\.)+')
  | (?P<id>[A-Za-z_]\w*)
  | (?P<num>\d[\w.]*)
  | (?P<op>.)''', re.S | re.X)
ESC = {"n": "\n", "t": "\t", "0": "\0", "\\": "\\", '"': '"', "'": "'", "r": "\r"}


def unescape(s):
    return re.sub(r"\\(.)", lambda m: ESC.get(m[1], m[0]), s)


class CFile:
    """The tokens of a file as (kind, text, line); adjacent strings are joined."""

    def __init__(self, path, name):
        self.name = name
        text = path.read_text(errors="replace")
        starts = [m.end() for m in re.finditer("\n", text)]
        self.tokens = []
        for m in C_TOKEN.finditer(text):
            kind, s = m.lastgroup, m[0]
            if kind == "skip":
                continue
            line = bisect.bisect_right(starts, m.start()) + 1
            if kind in ("str", "chr"):
                s = unescape(s[1:-1])
                if kind == "str" and self.tokens and self.tokens[-1][0] == "str":
                    prev = self.tokens[-1]
                    self.tokens[-1] = ("str", prev[1] + s, prev[2])
                    continue
            self.tokens.append((kind, s, line))

    def defines(self):
        """Macros that stand for a string."""
        t = self.tokens
        for i in range(len(t) - 3):
            if t[i][1] == "#" and t[i + 1][1] == "define" and t[i + 2][0] == "id" and t[i + 3][0] == "str":
                yield t[i + 2][1], t[i + 3][1]

    def calls(self):
        """(callee, arguments as lists of tokens, line, number of the top-level block)"""
        t, depth, block = self.tokens, 0, 0
        for i, (kind, s, line) in enumerate(t):
            if kind == "op" and s == "{":
                block += depth == 0
                depth += 1
            elif kind == "op" and s == "}":
                depth = max(depth - 1, 0)
            if kind != "id" or i + 1 == len(t) or t[i + 1][:2] != ("op", "("):
                continue
            args, cur, level = [], [], 0
            for tok in t[i + 2:]:
                if tok[0] == "op":
                    if tok[1] in "([{":
                        level += 1
                    elif tok[1] in ")]}":
                        if level == 0:
                            break
                        level -= 1
                    elif tok[1] == "," and level == 0:
                        args.append(cur)
                        cur = []
                        continue
                cur.append(tok)
            args.append(cur)
            yield s, args, line, block


RUST_TOKEN = re.compile(r'''
    (?P<skip>/\*.*?\*/|//[^\n]*)
  | [bc]?r(?P<h>\#*)"(?P<raw>.*?)"(?P=h)
  | (?P<life>'[A-Za-z_]\w*(?!'))
  | b?'(?P<chr>(?:[^'\\]|\\.)[^']*)'
  | [bc]?"(?P<str>(?:[^"\\]|\\.)*)"''', re.S | re.X)


# Up to one argument can be between them.
ADJACENT = re.compile(r'''"([^"\n]*)"\s*,\s*(?:[^"();]*(?:\([^()"]*\))?[^"();]*,\s*)?(?:&?\w+!?\()?"([^"\n]*)"''')


def rust_strings(path):
    text = path.read_text()
    # Unit tests come last in a file.
    m = re.search(r"^#\[cfg\(test\)\]\nmod \w+ \{", text, re.M)
    text = text[: m.start()] if m else text
    out = set()
    for m in RUST_TOKEN.finditer(text):
        if m["raw"] is not None:
            out.add(m["raw"])
        elif m["str"] is not None:
            out.add(unescape(re.sub(r"\\\n\s*", "", m["str"])))
        elif m["chr"] is not None:
            out.add("'" + unescape(m["chr"]))
    return out


def pattern(s):
    """A format string of C or Rust with every conversion as '*'."""
    return re.sub(r"%[-+ #0-9.*]*(?:hh|h|ll|l|z|j)?[a-zA-Z]|\{[^{}]*\}", "*", s)


class Names:
    def __init__(self):
        # (category, name) -> {file: line}
        self.found = collections.defaultdict(dict)

    def add(self, category, name, file, line):
        self.found[category, name].setdefault(file, line)


COMPARE = {"strcmp", "strcasecmp", "strncmp", "strncasecmp", "starts_with", "istarts_with", "skip_prefix",
           "skip_iprefix", "skip_prefix_impl", "strcmp_icase", "strvec_push", "skip_to_optional_arg",
           "skip_to_optional_arg_default", "parse_long_opt", "opt_arg", "memcmp", "skip_prefix_mem", "strip_prefix"}
KEY = re.compile(r"[a-z][a-z0-9-]*\.[A-Za-z0-9.*-]*")
VARIABLE = re.compile(r"([A-Z][A-Z0-9_]{2,})(=.*)?", re.S)
OPTION = re.compile(r"--?[A-Za-z0-9][A-Za-z0-9-]*=?|--")


MESSAGE = set("""die die_errno error error_errno warning warning_errno advise advise_if_enabled usage usagef
    die_message die_message_errno die_if_checked_out printf printf_ln fprintf fprintf_ln puts fputs strbuf_addf strbuf_addstr
    strbuf_addch xstrfmt opterror optbug report fsck_report say verbose_say status_printf status_printf_ln output
    trace_printf trace_printf_key progress start_progress start_delayed_progress packet_writer_error packet_write_fmt
    packet_buffer_write strbuf_commented_addf setup_unpack_trees_porcelain path_msg packet_reader_error
    fprintf_or_die N_ _ Q_ strbuf_add_commented_lines wt_status_add report_garbage""".split())


def normal(s):
    """A message, however its lines are divided."""
    return re.sub(r"[\s\\]+", " ", pattern(s.replace("%%", "%"))).strip()


def is_config_call(f):
    return re.search(r"config(set)?_(get|set|gently|key|with|string|int|bool|add|value)|config_(get|set)|configset", f)


def extract(files, macros, names):
    for f in files:
        sections = collections.defaultdict(list)
        keys = []

        def text(arg):
            """The string that an argument is, if it is a literal or a macro for one."""
            arg = [t for t in arg if t[1] not in "()"]
            if len(arg) == 2 and arg[0][1] == "N_":
                arg = arg[1:]
            if len(arg) == 1 and arg[0][0] == "str":
                return arg[0][1]
            if len(arg) == 1 and arg[0][0] == "id":
                return macros.get(arg[0][1])
            return None

        for callee, args, line, block in f.calls():
            strings = [text(a) for a in args]
            literals = [s for s in strings if s is not None]
            add = lambda c, n: names.add(c, n, f.name, line)

            if callee == "parse_config_key" and len(strings) > 1 and strings[1]:
                sections[block].append(strings[1])
                add("config", strings[1] + ".*")
            for s in literals:
                p = pattern(s)
                if KEY.fullmatch(p) and (callee in COMPARE or is_config_call(callee) or "*" in p):
                    add("config", p.lower())
            if callee in ("strcmp", "strcasecmp") and len(args) == 2 and strings[1] and len(args[0]) == 1:
                if args[0][0][1] in ("key", "subkey", "k", "name", "var", "variable", "item", "opt", "p", "type"):
                    keys.append((block, strings[1], line))

            if callee == "TRACE_KEY_INIT" and args[0]:
                add("env", "GIT_TRACE_" + args[0][0][1])
            if callee in MESSAGE:
                for s in literals:
                    if len(re.findall(r"[A-Za-z]{2,}", pattern(s))) > 1 and " " in s:
                        add("message", normal(s))
            if re.search(r"getenv|setenv|git_env_|env_bool|env_ulong", callee) and strings and strings[0]:
                add("env", strings[0])
            elif callee.startswith(("strvec_push", "add_env", "prepare_env")):
                for s in literals:
                    m = VARIABLE.fullmatch(s)
                    if m and (m[2] or "GIT_" in m[1]):
                        add("env", m[1])

            if callee.startswith("OPT") and len(args) > 1:
                # OPT_x(short, long, ...), but some have the kind of value or nothing first.
                short = args[0][0] if len(args[0]) == 1 else None
                if short and short[0] == "chr":
                    add("option", "-" + short[1])
                    if strings[1]:
                        add("option", "--" + strings[1])
                elif short and short[0] == "num" and strings[1]:
                    add("option", "--" + strings[1])
                elif callee == "OPT_SUBCOMMAND" and strings[0]:
                    add("option", strings[0])
            elif callee in COMPARE:
                for s in literals:
                    if OPTION.fullmatch(s) and callee != "strvec_push":
                        add("option", s)

            if re.fullmatch(r"trace2_(region|data|counter|timer|cmd|child|def|thread|printf|exec)\w*", callee):
                kind = callee.split("_")[1]
                if kind in ("region", "data"):
                    label = strings[1:2] if kind == "region" else strings[2:3]
                    if strings[0] and label and label[0]:
                        add("trace2", f"{strings[0]}/{pattern(label[0])}")
                    elif literals:
                        add("trace2", "/".join(pattern(s) for s in literals))
                elif kind in ("cmd", "thread", "def"):
                    for s in literals:
                        add("trace2", pattern(s))
            if re.search(r"run_hooks|find_hook|hook_exists|run_receive_hook|run_.*_hook|_hook_", callee):
                for s in literals:
                    if re.fullmatch(r"[a-z0-9-]+", s):
                        add("hook", s)

        for block, key, line in keys:
            for section in sections.get(block, ()):
                if re.fullmatch(r"[a-zA-Z0-9-]+", key):
                    names.add("config", f"{section}.*.{key}".lower(), f.name, line)

        # Tables and assignments.
        t = f.tokens
        for i in range(len(t) - 2):
            if t[i][1] in ("trace2_child_class", "hook_name", "trace2_hook_name") and t[i + 1][1] == "=" and t[i + 2][0] == "str":
                names.add("trace2", t[i + 2][1], f.name, t[i][2])
            if t[i][0] == "id" and re.fullmatch(r"\w*_ENVIRONMENT|\w*_ENV", t[i][1]) and t[i][1] in macros:
                m = VARIABLE.fullmatch(macros[t[i][1]])
                if m and not t[i - 1][1] == "define":
                    names.add("env", m[1], f.name, t[i][2])
            if f.name == "advice.c" and t[i][1] == "=" and t[i + 1][1] == "{" and t[i + 2][0] == "str":
                names.add("advice", t[i + 2][1], f.name, t[i][2])


def tables(upstream, names):
    """Lists that upstream generates from its documentation."""
    for line in (upstream / "config-list.h").read_text().splitlines():
        if m := re.fullmatch(r'\s*"(.*)",', line):
            names.add("config", re.sub(r"<[^>]*>", "*", m[1]).lower(), "config-list.h", 0)
    for line in (upstream / "hook-list.h").read_text().splitlines():
        if m := re.fullmatch(r'\s*"(.*)",', line):
            names.add("hook", m[1], "hook-list.h", 0)
    for page in sorted((upstream / "Documentation").rglob("*.adoc")):
        for i, line in enumerate(page.read_text(errors="replace").splitlines(), 1):
            if m := re.fullmatch(r"`(GIT_[A-Z0-9_]+)`(?:=.*)?::", line):
                names.add("env", m[1], str(page.relative_to(upstream)), i)
    for kind in ("trace2/tr2_ctr.c", "trace2/tr2_tmr.c"):
        text = (upstream / kind).read_text()
        for m in re.finditer(r'\.category = "([^"]*)",\s*\.name = "([^"]*)"', text):
            names.add("trace2", f"{m[1]}/{m[2]}", kind, text[: m.start()].count("\n") + 1)


def candidates(category, name):
    """The strings of which one has to be in the Rust code; tuples have to be there together."""
    if category == "config":
        parts = name.split(".")
        out = [name, name + ":", name.rstrip("*").rstrip(".") if name.endswith(".*") else name, name.replace("*", "")]
        if len(parts) > 1:
            last, first = parts[-1], parts[0]
            out += [(first, last), (first + ".", last), (first + ".", "." + last), (first, "." + last)]
            if len(parts) == 2:
                out += [(name + "*",)]
        return out
    if category == "option":
        bare = name.lstrip("-")
        out = [name, name.rstrip("="), name + "=", bare, bare.rstrip("="), bare + "="]
        if len(bare) == 1:
            out.append("'" + bare)
        if bare.startswith("no-"):
            out.append(bare[3:])
        return out
    if category == "env":
        return [name, name + "=", name + "=*", name.removeprefix("GIT_TRACE_") if name.startswith("GIT_TRACE_") else name]
    if category == "trace2" and "/" in name:
        parts = name.split("/")
        return [name] + [(parts[0], "/".join(parts[1:]))]
    return [name]


def pairs(s):
    words = re.findall(r"[a-z0-9]+", s.lower())
    return set(zip(words, words[1:]))


class Rust:
    def __init__(self, porting_map):
        self.files = {}
        for base in ("crates/gitcore/src", "crates/githttp/src", "crates/ori/src"):
            for p in sorted((ROOT / base).rglob("*.rs")):
                if p.name in GENERATED or "tests" in p.parts:
                    continue
                self.files[str(p.relative_to(ROOT))] = {pattern(s) for s in rust_strings(p)}
        self.lower = {f: {s.lower() for s in v} | {part.lower() for s in v for part in s.split("\0")} for f, v in self.files.items()}
        self.lower = {f: v | {normal(s) for s in v} for f, v in self.lower.items()}
        self.all = set().union(*self.lower.values())
        self.pairs = {f: set().union(*(pairs(s) for s in v)) for f, v in self.files.items()}
        self.all_pairs = set().union(*self.pairs.values())
        # The scripts are upstream's own.
        self.scripts = "\n".join(p.read_text(errors="replace") for p in (ROOT / "scripts").rglob("*") if p.is_file()).lower()
        # Two strings that follow each other in a call, as categories and labels do.
        self.calls = set()
        for f in self.files:
            for m in ADJACENT.finditer((ROOT / f).read_text()):
                self.calls.add(m[1] + "/" + pattern(m[2]))
        self.module, self.module_pairs = collections.defaultdict(set), collections.defaultdict(set)
        for line in porting_map:
            file, modules = line.split("\t")[:2]
            for module in re.findall(r"(\w+(?:::\w+)+)", modules):
                path = module.split("::")
                stem = f"crates/{path[0]}/src/" + "/".join(path[1:])
                for f in self.files:
                    if f == stem + ".rs" or f.startswith(stem + "/"):
                        self.module[file] |= self.lower[f]
                        self.module_pairs[file] |= self.pairs[f]

    @staticmethod
    def has(strings, cands):
        for c in cands:
            if isinstance(c, tuple):
                if all(x.lower() in strings for x in c):
                    return True
            elif c.lower() in strings:
                return True
        return False

    def state(self, category, name, files):
        cands = candidates(category, name)
        if category == "message":
            # Rust often puts a message together from other pieces.
            want = pairs(name)
            most = lambda have: len(want & have) >= 0.8 * len(want)
            if any(self.has(self.module[f], cands) or most(self.module_pairs[f]) for f in files):
                return "module"
            return "elsewhere" if self.has(self.all, cands) or most(self.all_pairs) else "missing"
        if any(self.has(self.module[f], cands) for f in files):
            # Without a call that has both, they can have nothing to do with each other.
            return "module" if category != "trace2" or "/" not in name or name in self.calls else "elsewhere"
        if self.has(self.all, cands):
            return "elsewhere"
        words = [w for w in name.lower().split("*") if w.strip(".")]
        return "script" if category in ("config", "env") and all(w in self.scripts for w in words) else "missing"


def completion(binary, args):
    env = {"PATH": f"{binary.parent}:/usr/bin:/bin", "HOME": "/nonexistent", "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_CEILING_DIRECTORIES": "/", "GIT_PAGER": "cat", "LC_ALL": "C", "GIT_EDITOR": ":"}
    with tempfile.TemporaryDirectory() as d:
        subprocess.run([binary, "init", "-q", "."], cwd=d, env=env, capture_output=True)
        try:
            p = subprocess.run([binary, *args], cwd=d, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=120)
        except subprocess.TimeoutExpired:
            return "timeout"
        text = f"{p.returncode}\n{p.stdout.decode(errors='replace')}\n{p.stderr.decode(errors='replace')}"
        return text.replace(os.path.realpath(d), "<dir>")


def helpers(upstream, ori):
    """Differences of the option lists and usages of the binaries."""
    ours, theirs = Path(ori) / "bin/git", upstream / "bin-wrappers/git"
    listed = lambda g: set(subprocess.run([g, "--list-cmds=builtins"], capture_output=True, text=True).stdout.split())
    a, b = listed(theirs), listed(ours)
    out = [(f"git {c}", "only in upstream" if c in a else "only in ori") for c in sorted(a ^ b)]
    count = 0
    # These read a request or start a service instead of showing a usage.
    skip = {"credential-cache--daemon", "upload-archive--writer"}

    def compare(args):
        r = [completion(g, args) for g in (theirs, ours)]
        return args, r[0], r[0] == r[1], r[1]

    todo = [[c, o] for c in sorted((a & b) - skip) for o in ("--git-completion-helper-all", "--git-completion-helper", "-h")]
    with cf.ThreadPoolExecutor(4) as pool:
        results = list(pool.map(compare, todo))
        # Subcommands are the words in the list without a dash.
        subs = [[args[0], w, o] for args, r, _, _ in results if args[1] == "--git-completion-helper-all" and r.startswith("0\n")
                for w in r.split("\n")[1].split() if re.fullmatch(r"[a-z][a-z-]*", w)
                for o in ("--git-completion-helper-all", "-h")]
        results += list(pool.map(compare, subs))
    for args, r, same, o in results:
        count += 1
        if not same:
            out.append(("git " + " ".join(args), f"{r!r}\n      ori: {o!r}"))
    return count, out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("upstream", type=Path)
    ap.add_argument("--ori")
    ap.add_argument("--list", metavar="CATEGORY", help="print all names with their state")
    ap.add_argument("--untested", action="store_true", help="print the names that no test script of upstream mentions")
    ap.add_argument("--verbose", action="store_true", help="also print the names that are only elsewhere")
    a = ap.parse_args()

    porting_map = [l for l in (ROOT / "docs/porting-map.tsv").read_text().splitlines() if l and l[0] != "#"]
    mapped = {l.split("\t")[0] for l in porting_map}
    sources = [CFile(a.upstream / m, m) for m in sorted(mapped) if not m.startswith("t/") and m.endswith((".c", ".h")) and (a.upstream / m).is_file()]
    macros = {}
    for h in sorted(a.upstream.glob("*.h")) + sorted((a.upstream / "refs").glob("*.h")):
        macros.update(CFile(h, h.name).defines())
    for f in sources:
        macros.update(f.defines())
    names = Names()
    extract(sources, macros, names)
    tables(a.upstream, names)
    rust = Rust(porting_map)

    exceptions = {}
    for line in (HERE / "exceptions.tsv").read_text().splitlines():
        if line and line[0] != "#":
            category, name, reason = line.split("\t")
            exceptions[category, name] = reason
    unused, failed = set(exceptions), False

    def explained(category, name):
        return next((e for e in exceptions if e[0] == category and fnmatch.fnmatchcase(name, e[1].replace("[", "[[]"))), None)

    states = {}
    for (category, name), files in sorted(names.found.items()):
        states[category, name] = rust.state(category, name, files)
    print(f"{'category':9} {'total':>6} {'module':>7} {'elsewhere':>9} {'script':>7} {'explained':>9} {'missing':>8}")
    gaps = []
    for category in ("config", "env", "option", "advice", "trace2", "hook", "message"):
        count = collections.Counter()
        for (c, name), state in states.items():
            if c != category:
                continue
            if state == "missing" and (rule := explained(c, name)):
                unused.discard(rule)
                state = "explained"
            count[state] += 1
            where = ", ".join(f"{f}:{l}" for f, l in list(names.found[c, name].items())[:4])
            if a.list == category:
                print("   ", state, name, where)
            if (state == "missing" and category != "message") or (a.verbose and state == "elsewhere"):
                gaps.append(f"{state} {category} {name} ({where})")
        total = sum(count.values())
        print(f"{category:9} {total:6} {count['module']:7} {count['elsewhere']:9} {count['script']:7} {count['explained']:9} {count['missing']:8}")
        failed |= count["missing"] > 0 and category != "message"
    print("\n".join(gaps))
    if a.untested:
        tests = "\n".join(p.read_text(errors="replace") for p in (a.upstream / "t").glob("*.sh")).lower()
        for (category, name), files in sorted(names.found.items()):
            words = [w for w in re.split(r"[*]", name.lower()) if w.strip(".-")]
            if category != "message" and states[category, name] in ("module", "elsewhere") and not all(w in tests for w in words):
                print(f"untested {category} {name} ({', '.join(files)})")
    if a.ori:
        count, different = helpers(a.upstream, a.ori)
        for name, what in different[:]:
            if rule := explained("helper", name):
                unused.discard(rule)
                different.remove((name, what))
        print(f"helper: {count} outputs compared, {len(different)} differ without an explanation")
        for name, what in different:
            print(f"  {name}: {what}")
        failed |= bool(different)
    else:
        unused = {u for u in unused if u[0] != "helper"}
    for category, name in sorted(unused):
        print(f"exception without a gap: {category} {name}")
    sys.exit(failed or bool(unused))


if __name__ == "__main__":
    main()
