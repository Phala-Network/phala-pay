#!/usr/bin/env python3
"""The restore drill's check of a crash: the newest marker restored must prove archived WAL replayed."""
import importlib
import json
from pathlib import Path
import sys
import time
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'deploy/local'))
drill = importlib.import_module('restore_drill.__main__')

REPORT = {'rpo_basis': 'unanchored', 'latest_applied_lsn': '0/5000000',
          'post_restore_reconciliation': {'status': 'complete'},
          'allowed_rpo_seconds': drill.ALLOWED_RPO_S}


class RestoredStack:
    """A replacement whose newest marker is `marker`, written 10 seconds before the loss."""

    def __init__(self, marker, failed_at):
        self.answers = {'max(recorded_at)': str(failed_at - 10), 'pg_wal_lsn_diff': '4096',
                        'max(id)': str(marker), 'price_scaled': 'credited|250|25000000',
                        'expires_at': 't'}

    def sql(self, query):
        return next(answer for part, answer in self.answers.items() if part in query)


class CrashCheckTests(unittest.TestCase):
    def check(self, restored):
        failed_at = time.time()
        # Marker 1 precedes the base backup; the archived segment holds marker 2.
        loss = drill.Loss(failed_at, 'base_1', 2, 9, 9, '0/5001000', 30.0, 1.0)
        return drill.check_restored_data(RestoredStack(restored, failed_at), 'crash', loss, REPORT)

    def test_a_marker_from_the_base_backup_alone_fails_however_recent(self):
        with self.assertRaisesRegex(drill.DrillError, 'restored marker 1, expected at least 2'):
            self.check(1)

    def test_losing_the_unarchived_writes_passes_and_is_reported(self):
        result = self.check(2)
        self.assertEqual(result['restored_marker'], 2)
        self.assertAlmostEqual(float(result['measured_rpo_seconds']), 10, places=3)


if __name__ == '__main__':
    unittest.main()
