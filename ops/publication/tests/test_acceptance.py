"""Release acceptance must fail for the publication gaps observed in 0.17."""
import copy
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from plan import Plan, ROOT, expected_scores, inventory
from receipt import Receipt
import verify


def fixture():
    row = {'trial': 'trial-1', 'model': 'model · hermes', 'task': 'task', 'reward': 0.4, 'cost_usd': None}
    expected = {'model · hermes': {'trials': 1, 'tasks': {'task': 0.7}}}
    board = {'rows': [{'status': 'display', 'n_trials': 1,
        'metadata': {'model': 'provider/model', 'agent': 'hermes'},
        'metrics': {'trials': 1, 'task': 0.7, 'score': 0.7}}]}
    return row, expected, board


class AcceptanceTests(unittest.TestCase):
    def test_committed_release_has_a_single_version_plan(self):
        plans = inventory()
        plan = next(p for p in plans if p.benchmark_version == '0.17.0')
        self.assertEqual((plan.source_version, plan.environment_version), ('0.17.0', '0.17.1'))
        release = json.loads(plan.manifest().read_text())
        expected = expected_scores(release)
        self.assertEqual(len(expected), 15)
        self.assertEqual(sum(r['trials'] for r in expected.values()), 525)

    def test_unplanned_new_release_fails_before_network_calls(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            (root/'bench/publications').mkdir(parents=True)
            plan = ROOT/'bench/publications/0.17.0.json'
            (root/'bench/publications/0.17.0.json').write_bytes(plan.read_bytes())
            (root/'bench/results/0.18.0').mkdir(parents=True)
            (root/'bench/results/0.18.0/release.json').write_text('{}')
            with self.assertRaisesRegex(ValueError, 'missing publication plan'):
                inventory(root)

    def test_harbor_missing_duplicate_and_drifted_models_fail(self):
        _, expected, board = fixture()
        verify.verify_board(board, expected)
        for mutation in ['missing', 'duplicate', 'score', 'count']:
            broken = copy.deepcopy(board)
            if mutation == 'missing': broken['rows'] = []
            if mutation == 'duplicate': broken['rows'] *= 2
            if mutation == 'score': broken['rows'][0]['metrics']['score'] = 0.4
            if mutation == 'count': broken['rows'][0]['n_trials'] = 0
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                verify.verify_board(broken, expected)

    def test_prime_package_alone_is_not_a_published_benchmark(self):
        plan = Plan.load(ROOT/'bench/publications/0.17.0.json')
        release = json.loads(plan.manifest().read_text())
        with patch.object(verify.evaluations, 'discover', return_value=[]):
            with self.assertRaisesRegex(ValueError, 'package publication is insufficient'):
                verify.prime_results(Mock(), Mock(), plan, release, [], 'digest', {})

    def test_prime_requires_the_planned_version_and_official_score(self):
        plan = Plan.load(ROOT/'bench/publications/0.17.0.json')
        row, expected, _ = fixture()
        data = {'team_id': 'team', 'version_id': 'package', 'status': 'COMPLETED',
                'is_public': True, 'show_on_leaderboard': True, 'total_samples': 1,
                'avg_score': 0.4, 'metadata': {'source_sha256': 'digest',
                'source_version': plan.source_version, 'benchmark_version': plan.benchmark_version,
                'environment_version': plan.environment_version, 'benchmark_score': 0.7,
                'benchmark_task_scores': {'task': 0.7}}}
        def check(value):
            verify.verify_prime_evaluation(value, plan, expected['model · hermes'],
                                           [row], 'digest', {'version_id': 'package'}, 'team')
        check(data)
        for field, value in [('version_id', 'old-package'), ('is_public', False),
                             ('avg_score', 0.7), ('total_samples', 0)]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                check(dict(data, **{field: value}))
        for field, value in [('benchmark_version', '0.14.0'), ('benchmark_score', 0.4)]:
            broken = copy.deepcopy(data)
            broken['metadata'][field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                check(broken)

    def test_prime_missing_duplicate_or_modified_sample_fails(self):
        row, _, _ = fixture()
        sample = {'info': {'trial': 'trial-1'}, 'task': 'task', 'reward': 0.4}
        verify.verify_prime_samples([sample], [row])
        for broken in [[], [sample, sample], [dict(sample, reward=0.5)], [dict(sample, task='wrong')]]:
            with self.assertRaises(ValueError):
                verify.verify_prime_samples(broken, [row])

    def test_live_index_requires_grades_cost_coverage_and_raw_scores(self):
        row, expected, _ = fixture()
        trial = dict(row, graded=True, raw=0.7)
        verify.verify_index({'trials': [trial]}, [row], expected)
        for field, value in [('graded', False), ('cost_usd', 0), ('model', 'wrong'), ('raw', 0.4)]:
            with self.subTest(field=field), self.assertRaises(ValueError):
                verify.verify_index({'trials': [dict(trial, **{field: value})]}, [row], expected)
        with self.assertRaises(ValueError):
            verify.verify_index({'trials': [trial, trial]}, [row], expected)

    def test_live_viewer_must_match_current_code(self):
        template = '<head><meta charset="utf-8">current viewer'
        html = '<head><script>window.MTX_STATIC = true;</script><meta charset="utf-8">current viewer'
        verify.verify_viewer(html, template)
        for broken in [template, html.replace('current viewer', 'old viewer')]:
            with self.assertRaises(ValueError):
                verify.verify_viewer(broken, template)

    def test_public_readme_must_include_current_shared_header(self):
        verify.header((ROOT/'bench/prime/README.md').read_text())
        with self.assertRaisesRegex(ValueError, 'banner'):
            verify.header('# Old package README')

    def test_failure_receipt_is_durable_and_does_not_leak_exception_secrets(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary)/'receipt.json'
            receipt = Receipt(path, 'fingerprint')
            receipt.stage('source', lambda: {'trials': 1})
            with self.assertRaises(AssertionError):
                receipt.complete()
            def fail():
                raise ValueError('secret-token-must-not-be-written')
            with self.assertRaises(ValueError):
                receipt.stage('prime', fail)
            actual = json.loads(path.read_text())
            self.assertEqual(actual['state'], 'failed')
            self.assertEqual(actual['stages']['prime']['state'], 'failed')
            self.assertNotIn('secret-token', path.read_text())
            with self.assertRaises(AssertionError):
                receipt.complete()
            resumed = Receipt(path, 'fingerprint')
            self.assertEqual(resumed.value['stages'], {}, 'a prior receipt never skips revalidation')

    def test_nonfinite_or_boolean_scores_are_rejected(self):
        for value in [None, True, float('nan'), float('inf')]:
            with self.assertRaises(ValueError):
                verify.equal_number(value, 0.7, 'synthetic')


if __name__ == '__main__':
    unittest.main()
