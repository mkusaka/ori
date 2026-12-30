"""Keep a failed detached worker distinct from a failed foreground invocation."""
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest

from upkeep_gc_disk import check_exit, check_log, private_stamp


class WorkerFailure(unittest.TestCase):
    def test_acknowledgement_does_not_prove_completion(self):
        for code, out, err in [(0, b'\x01', b''), (101, b'\x01', b''), (128, b'', b''),
                               (128, b'\x01\x01', b''), (128, b'\x01', b'late')]:
            with self.subTest(code=code, out=out, err=err), self.assertRaises(AssertionError):
                check_exit(CompletedProcess([], code, out, err), acknowledged=True, code=128)

    def test_incomplete_log_is_not_a_replacement(self):
        with TemporaryDirectory() as directory:
            path = Path(directory).resolve() / 'gc.log'
            check_log(path, None)
            path.write_bytes(b'old\n')
            before = private_stamp(path)
            path.rename(path.with_suffix('.saved'))
            path.write_bytes(b'old\n')
            with self.assertRaises(AssertionError):
                check_log(path, before)
            for data in (b'fatal: full', b'full\n', b'fatal: other\n', b'fatal: full\npartial\n'):
                path.write_bytes(data)
                with self.subTest(data=data), self.assertRaises(AssertionError):
                    check_log(path, before, error=b'full')
            path.write_bytes(b'fatal: full\n')
            check_log(path, before, error=b'full')
