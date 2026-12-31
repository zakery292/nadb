#!/usr/bin/env python3
"""Run Sequelize v6.37.8's own MySQL integration tests on disposable MySQL and NADB.

One command: python3 scripts/sequelize-suite.py [--source OFFICIAL_CHECKOUT]
Results and private disposable data stay in a newly created 0700 /tmp folder.
The upstream checkout is never patched. MySQL is an official 9.7.4 container;
NADB runs `nadb try` on loopback. The script stops only the instances it starts.
"""

import argparse
import collections
import datetime
import html
import json
import os
import pathlib
import socket
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
TAG = 'v6.37.8'
COMMIT = 'cb7f99ad05de56137672ab95586359ff6ceba004'
ORIGIN = 'https://github.com/sequelize/sequelize.git'
IMAGE = 'mysql:9.7.4'
# GitHub's hosted runners have no user systemd session. Local work on the
# shared NADB machine keeps the required memory and CPU cap.
CAP = [] if os.environ.get('GITHUB_ACTIONS') == 'true' else [
    'systemd-run', '--user', '--scope', '-q', '-p', 'MemoryMax=3G',
    '-p', 'MemorySwapMax=0', '-p', 'CPUQuota=300%']
RUN_FOLDER = None


class IncompleteRun(RuntimeError):
    pass


def command(args, *, cwd=None, env=None, log=None, check=True):
    if log:
        with open(log, 'w') as output:
            result = subprocess.run(args, cwd=cwd, env=env, stdout=output, stderr=subprocess.STDOUT)
    else:
        result = subprocess.run(args, cwd=cwd, env=env, capture_output=True, text=True)
    if check and result.returncode:
        detail = f'; see {log}' if log else f': {result.stdout[-600:]} {result.stderr[-600:]}'
        raise RuntimeError(f'{args[0]} exited {result.returncode}{detail}')
    return result


def free_ports(first, count):
    held = []
    try:
        for port in range(first, first + count):
            server = socket.socket()
            server.bind(('127.0.0.1', port))
            held.append(server)
        return True
    except OSError:
        return False
    finally:
        for server in held:
            server.close()


def ports():
    for base in range(28000, 60000, 20):
        if free_ports(base, 13):
            return base, base + 12
    raise RuntimeError('no free local block of thirteen ports from 28000 upward')


def wait_for(label, ready, process=None, seconds=90):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        if process and process.poll() is not None:
            raise RuntimeError(f'{label} exited {process.returncode} before becoming ready')
        if ready():
            return
        time.sleep(0.2)
    raise RuntimeError(f'{label} did not become ready in {seconds}s')


def read_client(path):
    options = {}
    for line in path.read_text().splitlines():
        if '=' in line:
            key, value = line.split('=', 1)
            options[key] = value
    return options


def probe(source, port, password):
    code = "const mysql=require('mysql2/promise');mysql.createConnection({host:'127.0.0.1',port:Number(process.env.SEQ_MYSQL_PORT),user:'root',password:process.env.SEQ_MYSQL_PW,database:'test',connectTimeout:1000}).then(c=>c.end()).catch(()=>process.exit(1))"
    env = dict(os.environ, SEQ_MYSQL_PORT=str(port), SEQ_MYSQL_PW=password)
    return command(CAP + ['node', '-e', code], cwd=source, env=env, check=False).returncode == 0


def suite(source, report_dir, name, port, password):
    result = report_dir / f'{name}.json'
    log = report_dir / f'{name}.log'
    env = dict(os.environ, DIALECT='mysql', SEQ_MYSQL_HOST='127.0.0.1',
               SEQ_MYSQL_PORT=str(port), SEQ_MYSQL_DB='test', SEQ_MYSQL_USER='root',
               SEQ_MYSQL_PW=password, NADB_SEQUELIZE_RESULT=str(result))
    env.pop('MYSQL_PORT_3306_TCP_ADDR', None)
    env.pop('MYSQL_PORT_3306_TCP_PORT', None)
    print(f'Running {name} integration suite on 127.0.0.1:{port}', flush=True)
    started = time.monotonic()
    run = command(CAP + [str(source / 'node_modules/.bin/mocha'), '-r', './test/registerEsbuild',
                         'test/integration/**/*.test.[tj]s', '--reporter', str(ROOT / 'scripts/sequelize-suite-reporter.js')],
                  cwd=source, env=env, log=log, check=False)
    print(f'{name}: exit {run.returncode}, {time.monotonic() - started:.1f}s, {result}', flush=True)
    if not result.exists():
        raise IncompleteRun(f'{name} produced no result file; see {log}')
    return run.returncode, json.loads(result.read_text())


def fingerprint(test):
    error = test['error']
    main = error['error']
    parent = error.get('parent') or {}
    return dict(name=main.get('name'), message=main.get('message'),
                code=parent.get('code'), sql=parent.get('sql') or main.get('sql'))


def hook_identity(hook):
    return hook['title'], json.dumps(fingerprint(hook), sort_keys=True)


def write_status(folder, counts):
    (folder / 'counts.json').write_text(json.dumps(counts, indent=2) + '\n')
    numerator = counts.get('nadb_passed_of_mysql_passed')
    denominator = counts.get('mysql_passed')
    measured = isinstance(numerator, int) and isinstance(denominator, int) and denominator > 0 and 0 <= numerator <= denominator
    percent = numerator * 100 // denominator if measured else None
    figure = f'{percent}% passed' if measured else 'not measured'
    incomplete = counts.get('status') == 'incomplete' or not measured
    message = f'{figure} · incomplete' if incomplete else figure
    # Compare exact fractions: a rounded-down 98% can already exceed 99%.
    if percent is None:
        color, badge_color = '#6e7781', 'lightgrey'
    elif numerator * 100 < denominator * 90:
        color, badge_color = '#b42318', 'red'
    elif numerator * 100 < denominator * 95:
        color, badge_color = '#bc4c00', 'orange'
    elif numerator * 100 < denominator * 99:
        color, badge_color = '#b78900', 'yellow'
    else:
        color, badge_color = '#1a7f37', 'green'
    revision = counts.get('nadb_commit') or command(['git', 'rev-parse', '--short=7', 'HEAD'], cwd=ROOT).stdout.strip()
    day = datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%d')
    version = counts.get('sequelize_version')
    label = f'Sequelize {version}' if version else 'Sequelize'
    badge = dict(schemaVersion=1, label=label, message=message, color=badge_color)
    (folder / 'badge.json').write_text(json.dumps(badge, indent=2) + '\n')
    left = round(len(label) * 6.6 + 16)
    right_text = badge['message']
    right = round(len(right_text) * 6.6 + 16)
    right_ink = '#111' if badge_color == 'yellow' else '#fff'
    counts_text = f' ({numerator:,} of {denominator:,})' if measured else ''
    title = html.escape(f'{label}: {right_text}{counts_text} · {day} · {revision}')
    svg = (f'<svg xmlns="http://www.w3.org/2000/svg" width="{left + right}" height="22" role="img" aria-label="{title}">'
           f'<title>{title}</title><rect width="{left}" height="22" fill="#444"/>'
           f'<rect x="{left}" width="{right}" height="22" fill="{color}"/>'
           f'<g fill="#fff" font-family="Verdana,DejaVu Sans,sans-serif" font-size="11">'
           f'<text x="8" y="15" textLength="{left - 16}">{html.escape(label)}</text>'
           f'<text x="{left + 8}" y="15" textLength="{right - 16}" fill="{right_ink}">{html.escape(right_text)}</text>'
           f'</g></svg>\n')
    (folder / 'badge.svg').write_text(svg)


def comparison(mysql, nadb, folder, mysql_exit, nadb_exit, elapsed_seconds=None):
    left = {test['id']: test for test in mysql['tests']}
    right = {test['id']: test for test in nadb['tests']}
    if left.keys() != right.keys():
        raise IncompleteRun('MySQL and NADB did not register the same upstream tests')
    pairs = []
    counts = collections.Counter()
    for key, a in left.items():
        b = right[key]
        states = (a['status'], b['status'])
        if states == ('pass', 'pass'):
            category = 'passed on both'
        elif states == ('pass', 'fail'):
            category = 'failed only on nadb'
        elif states == ('fail', 'fail'):
            category = 'failed on both'
        elif 'pending' in states:
            category = 'skipped'
        elif 'unrun' in states:
            category = 'not reached after a hook failure'
        elif states == ('fail', 'pass'):
            category = 'failed only on MySQL'
        else:
            category = 'other status difference'
        counts[category] += 1
        pairs.append(dict(id=key, file=a['file'], title=a['title'], category=category,
                          mysql=a, nadb=b))
    (folder / 'comparison.json').write_text(json.dumps(pairs, indent=2))
    known_file = json.loads((ROOT / 'scripts/sequelize-known-failures.json').read_text())
    if known_file['sequelize_commit'] != COMMIT:
        raise RuntimeError('known-failure list is for another Sequelize commit')
    reasons = {case['id']: case['reason'] for case in
               known_file['known_nadb_failures'] + known_file['known_blocked_by_hook']}
    mysql_passed = sum(test['status'] == 'pass' for test in mysql['tests'])
    nadb_of_mysql = counts['passed on both']
    score = (f'{nadb_of_mysql * 100 // mysql_passed}% passed '
             f'({nadb_of_mysql:,} of {mysql_passed:,})') if mysql_passed else 'not measured'
    lines = ['# Sequelize v6.37.8 MySQL integration comparison', '',
             f'Upstream commit: `{COMMIT}`. Identical upstream tests and settings; only the loopback port changes.',
             '', f'**MySQL-passing tests also passed by NADB: {score}.**', '',
             '| Outcome | Tests |', '| --- | ---: |']
    for name in ('passed on both', 'failed only on nadb', 'failed on both',
                 'failed only on MySQL', 'skipped', 'not reached after a hook failure',
                 'other status difference'):
        lines.append(f'| {name} | {counts[name]} |')
    lines += ['', f'Total registered: {len(pairs)}.', '']
    if counts['skipped']:
        lines += ['The upstream `describe.skip("deadlock handling")` disables its three MySQL/MariaDB deadlock tests because the intended deadlock stopped reproducing on those engines.', '']
    for kind in ('failed only on nadb', 'failed on both', 'failed only on MySQL',
                 'skipped', 'not reached after a hook failure', 'other status difference'):
        if counts[kind]:
            lines += [f'## {kind}', '']
            for item in pairs:
                if item['category'] == kind:
                    reason = f" — {reasons[item['id']]}" if item['id'] in reasons else ''
                    lines.append(f"- {item['file']}: {item['title']} [MySQL {item['mysql']['status']}; NADB {item['nadb']['status']}]{reason}")
            lines.append('')
    known = {case['id']: case['fingerprint'] for case in known_file['known_nadb_failures']}
    blocked_to_hook = {case['id']: case['hook_title']
                       for case in known_file['known_blocked_by_hook']}
    unknown = [item['id'] for item in pairs if item['nadb']['status'] == 'fail' and
               (item['id'] not in known or fingerprint(item['nadb']) != known[item['id']]) and
               item['mysql']['status'] != 'fail']
    stale_known = sorted(key for key in known.keys() | blocked_to_hook.keys()
                         if key not in right or right[key]['status'] == 'pass')
    known_hooks = collections.Counter(
        (hook['title'], json.dumps(hook['fingerprint'], sort_keys=True))
        for hook in known_file['known_nadb_hooks'])
    unrecognized_hooks = collections.Counter(map(hook_identity, nadb['hooks'])) - known_hooks
    matched_hook_titles = {hook['title'] for hook in nadb['hooks']
                           if hook_identity(hook) in known_hooks}
    unexpected_unrun = {key for key, test in right.items()
                        if test['status'] == 'unrun' and
                        blocked_to_hook.get(key) not in matched_hook_titles}
    planned = known_file['mysql_expected_total']
    expected_pending = set(known_file['expected_mysql_pending'])
    incomplete = (len(pairs) != planned or mysql['planned'] != planned or nadb['planned'] != planned or
                  {key for key, test in left.items() if test['status'] == 'pending'} != expected_pending or
                  any(test['status'] == 'unrun' for test in mysql['tests']) or
                  bool(unexpected_unrun) or bool(unrecognized_hooks) or
                  bool(mysql['hooks']) or
                  any(a['status'] == 'pending' and right[key]['status'] != 'pending' or
                      right[key]['status'] == 'pending' and a['status'] != 'pending'
                      for key, a in left.items()) or
                  nadb_exit != min(255, sum(test['status'] == 'fail' for test in nadb['tests']) + len(nadb['hooks'])))
    baseline_changed = mysql_exit != 0 or any(test['status'] == 'fail' for test in mysql['tests'])
    exit_code = 2 if incomplete else 1 if unknown or stale_known or baseline_changed else 0
    counts_json = dict(schema_version=1, sequelize_version=TAG.removeprefix('v'),
                       sequelize_commit=COMMIT, mysql_version='9.7.4',
                       nadb_commit=command(['git', 'rev-parse', '--short=7', 'HEAD'], cwd=ROOT).stdout.strip(),
                       total_registered=len(pairs), passed_both=counts['passed on both'],
                       failed_only_nadb=counts['failed only on nadb'],
                       failed_both=counts['failed on both'], skipped=counts['skipped'],
                       blocked_only_nadb=counts['not reached after a hook failure'],
                       failed_only_mysql=counts['failed only on MySQL'],
                       mysql_passed=mysql_passed, nadb_passed_of_mysql_passed=nadb_of_mysql,
                       unknown_nadb_failures=len(unknown), stale_known_entries=len(stale_known),
                       unrecognized_nadb_hooks=sum(unrecognized_hooks.values()),
                       baseline_changed=baseline_changed,
                       status='incomplete' if incomplete else 'unexpected-failure' if exit_code else 'complete',
                       mysql_suite_exit=mysql_exit, nadb_suite_exit=nadb_exit,
                       elapsed_seconds=round(elapsed_seconds, 1) if elapsed_seconds is not None else None,
                       exit_code=exit_code)
    if incomplete:
        lines.insert(4, '**This run is incomplete; the measured score is partial.**')
        lines.insert(5, '')
    (folder / 'summary.md').write_text('\n'.join(lines))
    print('\n'.join(lines[:lines.index('## failed only on nadb')] if '## failed only on nadb' in lines else lines[:13]), flush=True)
    print(f'Full per-test comparison: {folder / "comparison.json"}', flush=True)
    write_status(folder, counts_json)
    print(f'Nightly gate: exit {exit_code}; {nadb_of_mysql}/{mysql_passed} MySQL-passing tests also pass NADB; {len(unknown)} unknown failures, {len(stale_known)} stale known entries', flush=True)
    return exit_code


def main():
    global RUN_FOLDER
    started = time.monotonic()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--source', type=pathlib.Path, help='already installed, unmodified official v6.37.8 checkout')
    parser.add_argument('--run-dir', type=pathlib.Path, help='new empty report folder (default: private /tmp folder)')
    args = parser.parse_args()
    if args.run_dir:
        folder = args.run_dir.resolve()
        folder.mkdir(mode=0o700)
    else:
        folder = pathlib.Path(tempfile.mkdtemp(prefix='nadb-sequelize-'))
    RUN_FOLDER = folder
    os.chmod(folder, 0o700)
    print(f'Run folder: {folder}', flush=True)
    if os.environ.get('GITHUB_ACTIONS') == 'true' and os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted':
        raise RuntimeError('GitHub run must use a GitHub-hosted VM')
    source = args.source.resolve() if args.source else folder / 'sequelize'
    if not args.source:
        command(CAP + ['git', 'clone', '--depth', '1', '--branch', TAG, ORIGIN, str(source)], log=folder / 'clone.log')
    if command(['git', 'rev-parse', 'HEAD'], cwd=source).stdout.strip() != COMMIT:
        raise RuntimeError(f'upstream checkout is not pinned {TAG} ({COMMIT})')
    if command(['git', 'remote', 'get-url', 'origin'], cwd=source).stdout.strip() != ORIGIN:
        raise RuntimeError('upstream checkout is not from the official repository')
    if command(['git', 'diff', '--quiet'], cwd=source, check=False).returncode:
        raise RuntimeError('upstream tracked files were modified')
    if not (source / 'node_modules/.bin/mocha').exists():
        command(CAP + ['npm', 'install', '--ignore-scripts', '--no-audit', '--no-fund',
                       '--registry=https://registry.npmjs.org/'], cwd=source, log=folder / 'npm.log')
    command(CAP + ['npm', 'run', 'build'], cwd=source, log=folder / 'sequelize-build.log')
    cargo_args = ['cargo', 'build', '--locked']
    if os.environ.get('GITHUB_ACTIONS') != 'true':
        cargo_args.append('--offline')
    command(CAP + cargo_args + ['--release', '-j', '3', '-p', 'nadb', '--target-dir', 'target'],
            cwd=ROOT, log=folder / 'nadb-build.log')
    binary = ROOT / 'target/release/nadb'
    image = command(['docker', 'image', 'inspect', IMAGE], check=False)
    if image.returncode:
        command(CAP + ['docker', 'pull', IMAGE], log=folder / 'mysql-pull.log')
    version = command(CAP + ['docker', 'run', '--rm', '--memory=3g', '--memory-swap=3g',
                             '--cpus=3', IMAGE, 'mysqld', '--version']).stdout
    if '9.7.4' not in version:
        raise RuntimeError(f'{IMAGE} is not MySQL 9.7.4: {version}')
    base, mysql_port = ports()
    nadb_dir = folder / 'nadb'
    nadb_log = open(folder / 'nadb-try.log', 'w')
    nadb_process = None
    container = f'nadb-sequelize-{os.getpid()}'
    mysql_started = False
    try:
        nadb_process = subprocess.Popen(CAP + [str(binary), 'try', '--dir', str(nadb_dir),
                                                '--port', str(base)], cwd=ROOT, stdout=nadb_log,
                                        stderr=subprocess.STDOUT)
        wait_for('nadb try', lambda: (nadb_dir / 'client.cnf').exists() and
                 'Three nodes run' in (folder / 'nadb-try.log').read_text(), nadb_process)
        client = read_client(nadb_dir / 'client.cnf')
        password = client['password']
        nadb_port = int(client['port'])
        if nadb_port != base + 3:
            raise RuntimeError(f'nadb try moved from chosen free port {base}')
        wait_for('NADB MySQL port', lambda: probe(source, nadb_port, password), nadb_process)
        env_file = folder / 'mysql.env'
        env_file.write_text(f'MYSQL_ROOT_PASSWORD={password}\nMYSQL_ROOT_HOST=%\nMYSQL_DATABASE=test\n')
        os.chmod(env_file, 0o600)
        command(CAP + ['docker', 'run', '--detach', '--rm', '--name', container,
                       '--memory=3g', '--memory-swap=3g', '--cpus=3', '--pids-limit=512',
                       '-p', f'127.0.0.1:{mysql_port}:3306', '--env-file', str(env_file), IMAGE],
                log=folder / 'mysql-start.log')
        mysql_started = True
        wait_for('MySQL 9.7.4', lambda: probe(source, mysql_port, password))
        mysql_exit, mysql = suite(source, folder, 'mysql', mysql_port, password)
        nadb_exit, nadb = suite(source, folder, 'nadb', nadb_port, password)
        exit_code = comparison(mysql, nadb, folder, mysql_exit, nadb_exit,
                               time.monotonic() - started)
        print(f'Suite exits: MySQL {mysql_exit}; NADB {nadb_exit}', flush=True)
        return exit_code
    finally:
        if mysql_started:
            command(CAP + ['docker', 'stop', container], log=folder / 'mysql-stop.log', check=False)
        if nadb_process and nadb_process.poll() is None:
            command(CAP + [str(binary), 'try', '--stop', '--dir', str(nadb_dir)],
                    log=folder / 'nadb-stop.log', check=False)
            try:
                nadb_process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                nadb_process.terminate()
                nadb_process.wait(timeout=15)
        nadb_log.close()


if __name__ == '__main__':
    try:
        sys.exit(main())
    except IncompleteRun as error:
        if RUN_FOLDER and not (RUN_FOLDER / 'counts.json').exists():
            write_status(RUN_FOLDER, dict(schema_version=1, status='incomplete',
                                          reason=str(error), exit_code=2))
        print(f'sequelize-suite: incomplete run: {error}', file=sys.stderr)
        sys.exit(2)
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        if RUN_FOLDER and not (RUN_FOLDER / 'counts.json').exists():
            write_status(RUN_FOLDER, dict(schema_version=1, status='incomplete',
                                          reason=str(error), exit_code=3))
        print(f'sequelize-suite: setup or infrastructure error: {error}', file=sys.stderr)
        sys.exit(3)
