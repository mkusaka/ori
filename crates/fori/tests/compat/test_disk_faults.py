"""Executable controls for one-shot write injection."""
import errno
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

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


if __name__ == '__main__':
    unittest.main()
