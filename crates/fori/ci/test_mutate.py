#!/usr/bin/env python3
import unittest

from mutate import QUOTAS, blank, guards, marked, patched, pick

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

    def test_markers_keep_every_condition(self):
        found = [(0, 'core/src/files.rs', 1, kind, at, SOURCE[at:at + len(old)], new.replace('{}', SOURCE[at:at + len(old)]))
                 for at, kind, (old, new) in sorted(guards(blank(SOURCE)))]
        text = patched(SOURCE, [marked(site, 'm') for site in found])
        self.assertIn('if { let _ = ::std::fs::create_dir("m"); true } && (!self.stamp.matches(&self.path)) {', text)
        self.assertIn('self.lock.check()?; let _ = ::std::fs::create_dir("m");', text)
        self.assertNotIn('false &&', text)

    def test_pick_takes_guards_around_removals_first(self):
        area, quota = QUOTAS[0]
        found = [(0, area + '.rs', n, 'call' if n % 2 else 'leave') for n in range(3 * quota)]
        numbers = pick(found)
        self.assertEqual(len(numbers), quota)
        self.assertTrue(all(found[n][3] == 'leave' for n in numbers))


if __name__ == '__main__':
    unittest.main()
