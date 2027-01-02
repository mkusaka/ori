"""Executable controls for one-shot write injection."""
import errno
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import disk_faults
import overlap


WRITER = r'''
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <sys/uio.h>
#include <unistd.h>

int main(int argc, char **argv) {
    int fd = open("output", O_CREAT|O_EXCL|O_WRONLY, 0600);
    if (argc != 3 || fd < 0) return 2;
    char text[] = "abcdef";
    struct iovec parts[] = {{text,3},{text+3,3}};
    int shape = atoi(argv[1]), error = atoi(argv[2]);
    ssize_t n;
    switch (shape) {
    case 0: n = write(fd,text,6); break;
    case 1: n = writev(fd,parts,2); break;
    case 2: n = pwrite(fd,text,6,0); break;
    default: n = pwritev(fd,parts,2,0); break;
    }
    if (error) {
        if (n != -1 || errno != error) return 3;
        n = 0;
    } else if (n != 3) {
        return 4;
    }
    if (pwrite(fd,text+n,6-n,n) != 6-n || close(fd)) return 5;
    return 0;
}
'''


class Injection(unittest.TestCase):
    def test_short_and_error_are_one_shot(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            trace = overlap.build_trace(root, durability=True)
            writer = root/'writer'
            subprocess.run(['cc', '-x', 'c', '-', '-o', writer], input=WRITER.encode(), check=True)
            for shape in range(4):
                for error in (0, errno.EINTR, errno.ENOSPC, errno.EIO, errno.EDQUOT, errno.EACCES):
                    with self.subTest(shape=shape, error=error):
                        log, hit = root/'log', root/'hit'
                        log.write_bytes(b'')
                        env = dict(os.environ, **trace, OV_IO_DISK='1', OV_IO_LOG=str(log), OV_IO_OP='write',
                                   OV_IO_NTH='1', OV_IO_ERR=str(error), OV_IO_HIT=str(hit))
                        if not error:
                            env['OV_IO_SHORT'] = '1'
                        subprocess.run([writer, str(shape), str(error)], cwd=root, env=env, check=True, timeout=10)
                        self.assertTrue(hit.is_dir())
                        self.assertEqual((root/'output').read_bytes(), b'abcdef')
                        (root/'output').unlink()
                        hit.rmdir()

    @unittest.skipUnless(os.getenv('FORI') and os.getenv('FORI_GIT'), 'requires interposable compatibility clients')
    def test_reset_does_not_silently_leave_a_merge_marker(self):
        env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp).resolve()
            trace = overlap.build_trace(base, durability=True)
            args = ['reset', '--hard', 'HEAD']
            for backend in ('files', 'reftable'):
                with self.subTest(backend=backend):
                    seed, root = base/backend, base/'repo'
                    disk_faults.seed(seed, env, backend, 'add')
                    (seed/'.git'/'MERGE_HEAD').write_bytes(disk_faults.checked(seed, env, 'rev-parse', 'HEAD'))
                    (seed/'.git'/'MERGE_MSG').write_bytes(b'Pending merge\n')
                    shutil.copytree(seed, root)
                    result, calls, _ = disk_faults.calls(trace, base, root, overlap.FORI, args, env, probe='unlink')
                    self.assertEqual(result.returncode, 0, result.stderr)
                    nth, = (i for i, (_, path) in enumerate(calls, 1) if path == '.git/MERGE_HEAD')
                    shutil.rmtree(root)
                    shutil.copytree(seed, root)
                    result, _, hit = disk_faults.calls(trace, base, root, overlap.FORI, args, env,
                                                        ('unlink', nth, 'EIO'))
                    self.assertTrue(hit)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertFalse((root/'.git'/'MERGE_HEAD').exists())
                    shutil.rmtree(root)

    @unittest.skipUnless(os.getenv('FORI') and os.getenv('FORI_GIT'), 'requires compatibility clients')
    def test_whole_switch_rolls_back_when_filter_omits_a_file(self):
        from scenarios.switch import DELAY_DRIVER
        env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', LC_ALL='C')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()/'repo'
            disk_faults.power_loss.fixture(root, env, 'files', 'checkout')
            names = ('base', 'good.delayed', 'omit.delayed')
            original = b'original\n'
            for name in names:
                (root/name).write_bytes(original)
            git = lambda *args: disk_faults.checked(root, env, *args)
            git('add', '--', *names)
            git('commit', '-qm', 'before')
            git('switch', '-qc', 'other')
            for name in names:
                (root/name).write_bytes(b'new\n')
            git('commit', '-qam', 'after')
            git('switch', '-q', 'main')
            (root/'.git'/'delay.py').write_bytes(DELAY_DRIVER)
            (root/'.git'/'info'/'attributes').write_bytes(b'*.delayed filter=test\n')
            git('config', 'filter.test.process', 'python3 .git/delay.py')
            git('config', 'filter.test.required', 'true')
            index = (root/'.git'/'index').read_bytes()
            result = disk_faults.run(root, [overlap.FORI, 'switch', 'other'], env)
            self.assertNotEqual(result.returncode, 0, result.stderr)
            self.assertIn(b'omit.delayed', result.stderr)
            self.assertEqual((root/'.git'/'index').read_bytes(), index)
            for name in names:
                self.assertEqual((root/name).read_bytes(), original, name)
            self.assertFalse(list((root/'.git').glob('.fori-stage-*')))


if __name__ == '__main__':
    unittest.main()
