"""Check public evidence rather than CLI exit status or package existence."""
import collections
import io
import json
import math
import sys
import tarfile
from pathlib import Path

from plan import ROOT, expected_scores
sys.path.insert(0, str(ROOT / 'ops/prime'))
from common import command, download
import dataset
import evaluations

SITE = 'https://lgalabru.github.io/machine-trading/bench/'


def equal_number(actual, expected, label):
    if isinstance(actual, bool) or not isinstance(actual, (int, float)):
        raise ValueError(f'{label}: missing numeric value')
    if not math.isfinite(actual) or not math.isclose(actual, expected, abs_tol=1e-10):
        raise ValueError(f'{label}: score differs from published evidence')


def header(readme):
    expected = (ROOT / 'bench/cards/header.md').read_text()
    if expected not in readme:
        raise ValueError('Published README lacks the current banner and introduction')


def harbor(plan, release):
    source = json.loads(command('harbor', 'version', 'show', f'{plan.slug}@{plan.source_version}', '--tasks', '--json'))
    docs = json.loads(command('harbor', 'version', 'show', f'{plan.slug}@{plan.harbor_documentation_version}', '--tasks', '--json'))
    expected = {name: task['ref'].removeprefix('sha256:') for name, task in release['tasks'].items()}
    for value in (source, docs):
        pins = {t['task_version']['package']['name']: t['task_version']['content_hash'].removeprefix('sha256:')
                for t in value['tasks'] if t['available']}
        if pins != expected:
            raise ValueError('Harbor task digests differ from the result manifest')
    if docs['readme'] != (ROOT / 'bench/tasks/README.md').read_text():
        raise ValueError('Harbor README is stale; publish a documentation revision and update the plan')
    header(docs['readme'])
    board = json.loads(command('harbor', 'hub', 'leaderboard', 'show', plan.leaderboard, '--json'))
    verify_board(board, expected_scores(release))
    return {'source_digest': source['content_hash'], 'models': len(board['rows']), 'leaderboard': plan.leaderboard}


def verify_board(board, expected):
    rows = [r for r in board['rows'] if r['status'] == 'display']
    actual = {}
    for row in rows:
        name = row['metadata']['model'].rsplit('/', 1)[-1] + ' · ' + row['metadata']['agent']
        if name in actual:
            raise ValueError('Duplicate Harbor model rows')
        actual[name] = row
    if set(actual) != set(expected):
        raise ValueError('Harbor leaderboard model coverage differs from the manifest')
    for model, values in expected.items():
        row = actual[model]
        if row['n_trials'] != values['trials'] or row['metrics']['trials'] != values['trials']:
            raise ValueError('Harbor trial count differs from the manifest')
        for task, score in values['tasks'].items():
            equal_number(row['metrics'].get(task.replace('-', '_')), score, task)
        equal_number(row['metrics'].get('score'), sum(values['tasks'].values()) / len(values['tasks']), model)


def hf_card(release, expected_path):
    url = f"https://huggingface.co/datasets/{release['store']['repo']}/raw/main/README.md"
    actual = download(url).decode()
    expected = Path(expected_path).read_text()
    if actual != expected:
        raise ValueError('Hugging Face card is stale or its leaderboard differs')
    header(actual)
    return {'url': url, 'bytes': len(actual.encode())}


def prime_package(api, plan, digest):
    environment = dataset.lookup(api, plan.slug, plan.environment_version)
    if environment is None:
        raise ValueError('Prime package is missing')
    dataset.check_wheel(download(environment['wheel_url']), digest)
    raw = download(environment['package_url'])
    with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
        member = archive.getmember('README.md')
        if not member.isfile() or member.size > 1024 * 1024:
            raise ValueError('Prime README is missing or oversized')
        readme = archive.extractfile(member).read().decode()
    if not readme.startswith((ROOT / 'bench/prime/README.md').read_text()):
        raise ValueError('Prime README is stale; publish a documentation revision and update the plan')
    header(readme)
    return environment


def prime_results(api, client, plan, release, rows, digest, environment):
    entries = evaluations.discover(client, plan.slug, api.config.team_id)
    entries = [r for r in entries if (r.get('metadata') or {}).get('benchmark_version') == plan.benchmark_version
               and (r.get('metadata') or {}).get('environment_version') == plan.environment_version]
    expected = expected_scores(release)
    selected = {}
    for row in entries:
        if not row.get('show_on_leaderboard'):
            continue
        model = row['metadata']['model'] + ' · ' + row['metadata']['harness']
        if model in selected:
            raise ValueError('Duplicate public Prime evaluation')
        selected[model] = row
    if set(selected) != set(expected):
        raise ValueError('Prime model coverage differs from manifest; package publication is insufficient')
    ids = []
    for model, entry in selected.items():
        data = client.get_evaluation(entry['evaluation_id'])
        sources = [r for r in rows if r['model'] == model]
        verify_prime_evaluation(data, plan, expected[model], sources, digest, environment, api.config.team_id)
        verify_prime_samples(evaluations.read_samples(client, entry['evaluation_id']), sources)
        ids.append(entry['evaluation_id'])
    return {'models': len(ids), 'trials': len(rows), 'evaluation_ids': sorted(ids)}


def verify_prime_evaluation(data, plan, expected, rows, digest, environment, team_id):
    if data['team_id'] != team_id or data['version_id'] != environment['version_id']:
        raise ValueError('Prime evaluation points to the wrong team or package')
    if data['status'] != 'COMPLETED' or not data['is_public'] or not data['show_on_leaderboard']:
        raise ValueError('Prime evaluation is not completed and publicly visible')
    if data['total_samples'] != expected['trials']:
        raise ValueError('Prime trial count differs from manifest')
    metadata = data['metadata']
    for field, value in [('source_sha256', digest), ('source_version', plan.source_version),
                         ('benchmark_version', plan.benchmark_version), ('environment_version', plan.environment_version)]:
        if metadata.get(field) != value:
            raise ValueError(f'Prime {field} differs from publication plan')
    equal_number(data['avg_score'], sum(r['reward'] for r in rows) / len(rows), 'Prime mean reward')
    equal_number(metadata.get('benchmark_score'), sum(expected['tasks'].values()) / len(expected['tasks']), 'Prime official score')
    if metadata.get('benchmark_task_scores') != expected['tasks']:
        raise ValueError('Prime task scores differ from the manifest')


def verify_prime_samples(actual, expected):
    wanted = {r['trial']: r for r in expected}
    seen = set()
    for row in actual:
        trial = row['info']['trial']
        if trial in seen or trial not in wanted:
            raise ValueError('Duplicate or unexpected Prime sample')
        seen.add(trial)
        source = wanted[trial]
        if row['task'] != source['task']:
            raise ValueError('Prime sample task differs from source')
        equal_number(row['reward'], source['reward'], trial)
    if seen != set(wanted):
        raise ValueError('Missing Prime samples')


def pages(plan, release, rows):
    index = json.loads(download(f'{SITE}api/index/{plan.source_version}.json'))
    verify_index(index, rows, expected_scores(release))
    html = download(SITE).decode()
    verify_viewer(html, (ROOT / 'crates/cli/src/review.html').read_text())
    return {'url': SITE, 'trials': len(index['trials']), 'version': plan.benchmark_version}


def verify_viewer(html, template):
    marker = '<meta charset'
    if html.count(marker) != 1 or template.count(marker) != 1:
        raise ValueError('Live viewer has invalid document metadata')
    if html.split(marker, 1)[1] != template.split(marker, 1)[1]:
        raise ValueError('Live viewer is stale; deployment has not completed')
    if 'window.MTX_STATIC = true;' not in html.split(marker, 1)[0]:
        raise ValueError('Live viewer lacks static data configuration')


def verify_index(index, rows, expected):
    trials = index['trials']
    wanted = {r['trial']: r for r in rows}
    actual = {r['trial']: r for r in trials}
    if len(actual) != len(trials) or set(actual) != set(wanted):
        raise ValueError('Live explorer trial coverage differs from the archive')
    scores = collections.defaultdict(list)
    for trial, row in actual.items():
        source = wanted[trial]
        if row['graded'] is not True or row['model'] != source['model']:
            raise ValueError('Live explorer model or grade differs from the archive')
        if row['cost_usd'] != source['cost_usd']:
            raise ValueError('Live explorer cost coverage differs from the archive')
        equal_number(row['reward'], source['reward'], trial)
        equal_number(row['raw'], row['raw'], 'raw score')
        scores[row['model'], source['task']].append(row['raw'])
    for model, tasks in expected.items():
        for task, score in tasks['tasks'].items():
            values = scores[model, task]
            equal_number(min(1, max(0, sum(values) / len(values))), score, task)
