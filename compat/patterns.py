"""Patterns by which the tools here accept a difference or a failure, or leave something out of a comparison."""
import re, sys


def accepting(pattern, flags=0, where=""):
    """The compiled pattern. One that matches the empty string would match everything, and accept what nobody has
    looked at: with such a pattern the tool does not start."""
    compiled = re.compile(pattern, flags)
    empty = b"" if isinstance(pattern, bytes) else ""
    if compiled.search(empty):
        sys.exit(f"{where + ': ' if where else ''}the pattern {pattern!r} matches the empty string, and so everything")
    return compiled
