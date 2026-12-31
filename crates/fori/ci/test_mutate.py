#!/usr/bin/env python3
import unittest

from mutate import blank, guards

SOURCE = '''
fn retire(&self) -> Result<()> {
    if !self.stamp.matches(&self.path) {
        return Err(changed("}{"));
    }
    self.lock.check()?;
    if self.stamp.matches(&self.path) {
        fs::remove_file(&self.path)?;
    }
    Ok(())
}

#[test]
fn skipped() {
    fs::remove_file("x").check()?;
}
'''


class Guards(unittest.TestCase):
    def test_each_kind_and_no_test_code(self):
        found = sorted(guards(blank(SOURCE)))
        self.assertEqual([kind for _, kind, _ in found], ['leave', 'call', 'enclose'])
        for at, _, (old, _) in found:
            self.assertEqual(blank(SOURCE)[at:at + len(old)], old)


if __name__ == '__main__':
    unittest.main()
