"""Check proof selection and control isolation without running a verifier."""

import unittest
from unittest.mock import patch

import proofs
import run


class ProofSelection(unittest.TestCase):
    def test_current_verus_modules_override_stale_costs(self):
        items = {name: item for name, item in run.items_of(proofs.PROOFS).items()
                 if item[0] == 'O01' and item[1] == 'verus'}
        self.assertGreater(len(items), 1)  # Both the proof and its controls.
        stale = {name: (1, ['compat/verify/orders.rs']) for name in items}
        with patch.object(run, 'costs', return_value=stale), patch.object(run, 'git') as diff:
            for path in ('compat/verify/index_laws.rs', 'crates/gitcore/src/read_cache/order.rs'):
                diff.return_value = path + '\0'
                self.assertEqual(run.affected(items, 'base'), items)
            stale.clear()
            diff.return_value = 'compat/verify/prune.rs\0'
            self.assertEqual(run.affected(items, 'base'), {})


class ControlRounds(unittest.TestCase):
    def test_entry_layout_does_not_mask_chunk_rollover(self):
        # A shorter entry can make the filler fit, skipping the intended panic.
        controls = {name: item for name, item in run.items_of(proofs.PROOFS).items()
                    if item[4] and item[2].endswith(('::u01_layout', '::e15_name_is_stored_in_a_new_chunk'))}
        self.assertEqual(len(controls), 2)
        self.assertEqual(len(run.rounds(controls)), 2)
