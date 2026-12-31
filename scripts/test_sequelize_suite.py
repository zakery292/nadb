"""Small gate tests using reporter records; no database or upstream checkout needed."""

import importlib.util
import json
import pathlib
import subprocess
import tempfile
import unittest
from unittest import mock


SCRIPT = pathlib.Path(__file__).with_name('sequelize-suite.py')
SPEC = importlib.util.spec_from_file_location('sequelize_suite', SCRIPT)
RUNNER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RUNNER)


def error():
    return {'error': {'name': 'DatabaseError', 'message': 'unsupported', 'sql': 'CREATE TABLE t'},
            'parent': {'code': 'UNSUPPORTED', 'sql': 'CREATE TABLE t'}}


class GateTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = pathlib.Path(self.temp.name)
        (self.root / 'scripts').mkdir()
        self.run_dir = self.root / 'run'
        self.run_dir.mkdir()
        self.mysql = {'planned': 4, 'hooks': [], 'tests': [
            self.record('a', 'pass'), self.record('b', 'pass'),
            self.record('c', 'pass'), self.record('d', 'pending')]}
        self.nadb = {'planned': 4, 'hooks': [{'title': 'setup for c', 'error': error()}], 'tests': [
            self.record('a', 'pass'), self.record('b', 'fail', error()),
            self.record('c', 'unrun'), self.record('d', 'pending')]}
        known = {'sequelize_commit': RUNNER.COMMIT, 'mysql_expected_total': 4,
                 'expected_mysql_pending': ['d'],
                 'known_nadb_failures': [{'id': 'b', 'fingerprint': RUNNER.fingerprint(self.nadb['tests'][1]),
                                          'reason': 'known refusal'}],
                 'known_blocked_by_hook': [{'id': 'c', 'hook_title': 'setup for c',
                                            'reason': 'setup failure'}],
                 'known_nadb_hooks': [{'title': 'setup for c',
                                       'fingerprint': RUNNER.fingerprint(self.nadb['hooks'][0])}]}
        (self.root / 'scripts/sequelize-known-failures.json').write_text(json.dumps(known))
        self.root_patch = mock.patch.object(RUNNER, 'ROOT', self.root)
        self.command_patch = mock.patch.object(RUNNER, 'command', return_value=subprocess.CompletedProcess([], 0, 'abc1234\n', ''))
        self.root_patch.start()
        self.command_patch.start()
        self.addCleanup(self.root_patch.stop)
        self.addCleanup(self.command_patch.stop)

    @staticmethod
    def record(identity, status, failure=None):
        result = {'id': identity, 'file': 'upstream.test.js', 'title': identity, 'status': status}
        if failure:
            result['error'] = failure
        return result

    def compare(self, exit_code=2):
        return RUNNER.comparison(self.mysql, self.nadb, self.run_dir, 0, exit_code)

    def counts(self):
        return json.loads((self.run_dir / 'counts.json').read_text())

    def test_known_failures_and_hooks_are_complete(self):
        self.assertEqual(self.compare(), 0)
        self.assertEqual(self.counts()['status'], 'complete')
        self.assertEqual(self.counts()['blocked_only_nadb'], 1)
        self.assertEqual(json.loads((self.run_dir / 'badge.json').read_text())['message'], '33% passed')
        summary = (self.run_dir / 'summary.md').read_text()
        self.assertIn('1 of 3', summary)
        self.assertIn('setup failure', summary)

    def test_known_failure_now_passing_requires_list_update(self):
        self.nadb['tests'][1] = self.record('b', 'pass')
        self.assertEqual(self.compare(exit_code=1), 1)
        self.assertEqual(self.counts()['stale_known_entries'], 1)

    def test_known_blocked_test_now_passing_requires_list_update(self):
        self.nadb['tests'][2] = self.record('c', 'pass')
        self.nadb['hooks'] = []
        self.assertEqual(self.compare(exit_code=1), 1)
        self.assertEqual(self.counts()['stale_known_entries'], 1)

    def test_new_failure_is_red(self):
        self.nadb['tests'][0] = self.record('a', 'fail', error())
        self.assertEqual(self.compare(exit_code=3), 1)
        self.assertEqual(self.counts()['unknown_nadb_failures'], 1)

    def test_new_hook_is_incomplete(self):
        self.nadb['hooks'][0]['title'] = 'different setup'
        self.assertEqual(self.compare(), 2)
        self.assertEqual(self.counts()['unrecognized_nadb_hooks'], 1)
        self.assertIn('incomplete', json.loads((self.run_dir / 'badge.json').read_text())['message'])

    def test_unrun_without_its_known_hook_is_incomplete(self):
        self.nadb['hooks'] = []
        self.assertEqual(self.compare(exit_code=1), 2)
        self.assertEqual(self.counts()['status'], 'incomplete')

    def test_missing_measurement_replaces_old_figure(self):
        RUNNER.write_status(self.run_dir, {'status': 'incomplete', 'exit_code': 3})
        self.assertEqual(json.loads((self.run_dir / 'badge.json').read_text())['message'],
                         'not measured · incomplete')

    def test_percentage_rounds_down(self):
        RUNNER.write_status(self.run_dir, {'status': 'complete', 'sequelize_version': '6.37.8', 'mysql_passed': 1812,
                                           'nadb_passed_of_mysql_passed': 1743})
        badge = json.loads((self.run_dir / 'badge.json').read_text())
        self.assertEqual((badge['label'], badge['message'], badge['color']),
                         ('Sequelize 6.37.8', '96% passed', 'yellow'))
        self.assertIn('1,743 of 1,812', (self.run_dir / 'badge.svg').read_text())

    def test_color_thresholds_use_exact_fraction(self):
        cases = [(8999, 'red'), (9000, 'orange'), (9499, 'orange'),
                 (9500, 'yellow'), (9899, 'yellow'), (9900, 'green')]
        for numerator, expected_color in cases:
            with self.subTest(numerator=numerator):
                RUNNER.write_status(self.run_dir, {'status': 'complete', 'sequelize_version': '6.37.8',
                                                   'mysql_passed': 10000,
                                                   'nadb_passed_of_mysql_passed': numerator})
                badge = json.loads((self.run_dir / 'badge.json').read_text())
                self.assertEqual(badge['color'], expected_color)


if __name__ == '__main__':
    unittest.main()
