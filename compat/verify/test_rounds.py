"""Check negative-control isolation without compiling broken copies."""

import unittest

import proofs
import run


class ControlRounds(unittest.TestCase):
    def test_entry_layout_does_not_mask_chunk_rollover(self):
        # A shorter entry can make the filler fit, skipping the intended panic.
        controls = {name: item for name, item in run.items_of(proofs.PROOFS).items()
                    if item[4] and item[2].endswith(('::u01_layout', '::e15_name_is_stored_in_a_new_chunk'))}
        self.assertEqual(len(controls), 2)
        self.assertEqual(len(run.rounds(controls)), 2)
