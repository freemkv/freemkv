"""Exercise release guards with missing evidence and local Git remotes."""

import base64
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


WORKFLOWS = Path(__file__).parents[1] / '.github/workflows'
WORKFLOW = WORKFLOWS / 'release-orchestrate.yml'
REPOS = ['freemkv-unlock', 'libfreemkv', 'freemkv-keysources', 'freemkv-i18n',
         'freemkv-engine', 'bdemu', 'freemkv', 'autorip']


def embedded(start, end):
    source = WORKFLOW.read_text().split(start, 1)[1].split(end, 1)[0]
    return '\n'.join(line[10:] for line in source.splitlines())


def cascade_function(name):
    lines = WORKFLOW.read_text().splitlines()
    start = lines.index(f'          {name}() {{')
    end = lines.index('          }', start)
    return '\n'.join(line[10:] for line in lines[start:end + 1])


def run_block(workflow, step):
    lines = (WORKFLOWS / workflow).read_text().splitlines()
    start = next(n for n, line in enumerate(lines) if line.strip() == f'- name: {step}')
    run = next(n for n in range(start, len(lines)) if lines[n].strip() == 'run: |')
    indent = len(lines[run]) - len(lines[run].lstrip())
    body = []
    for line in lines[run + 1:]:
        if line.strip() and len(line) - len(line.lstrip()) <= indent:
            break
        body.append(line)
    width = min(len(line) - len(line.lstrip()) for line in body if line.strip())
    return '\n'.join(line[width:] for line in body)


def workflow_env(workflow, name):
    line = next(l for l in (WORKFLOWS / workflow).read_text().splitlines() if l.strip().startswith(f'{name}: '))
    return line.split(': ', 1)[1].strip().strip("'")


def git_in(path, *args):
    return subprocess.check_output(
        ['git', '-C', str(path), '-c', 'core.hooksPath=/nonexistent', '-c', 'commit.gpgsign=false',
         '-c', 'tag.gpgsign=false', '-c', 'user.email=test@example.com', '-c', 'user.name=Release test',
         *args], stderr=subprocess.DEVNULL, text=True).strip()


FAKE_GH = r"""import json, os, subprocess, sys
args = sys.argv[1:]
with open(os.environ['FAKE_GH_LOG'], 'a') as log:
    log.write(' '.join(args) + '\n')
routes = json.load(open(os.environ['FAKE_GH_ROUTES']))
if args[:2] == ['workflow', 'run']:
    wf, repo = args[2], args[args.index('--repo') + 1]
    base = f'repos/{repo}/actions/workflows/{wf}/runs?branch=qa&per_page=1'
    for key in (base, base + '&event=workflow_dispatch'):
        routes[key] = {'workflow_runs': [{'id': 9999, 'created_at': '2099-01-01T00:00:00Z'}]}
    json.dump(routes, open(os.environ['FAKE_GH_ROUTES'], 'w'))
    sys.exit(0)
if args[:1] != ['api']:
    sys.exit(0)
path, query, method, rest = None, None, 'GET', args[1:]
while rest:
    arg = rest.pop(0)
    if arg in ('-q', '--jq'):
        query = rest.pop(0)
    elif arg == '-X':
        method = rest.pop(0)
    elif arg in ('-f', '-F', '-H'):
        rest.pop(0)
    elif path is None:
        path = arg
route = routes.get(path if method == 'GET' else f'{method} {path}')
# {"sequence": [...]} answers each read in turn; the last answer stays.
if isinstance(route, dict) and "sequence" in route:
    answers = route["sequence"]
    route = answers[0]
    routes[path] = {"sequence": answers[1:] or answers}
    json.dump(routes, open(os.environ["FAKE_GH_ROUTES"], "w"))
if route is None or isinstance(route, int):
    status = route or 404
    # Real gh prints the error body to stdout, the summary to stderr.
    sys.stdout.write(json.dumps({'message': 'Not Found' if status == 404 else 'Server Error', 'status': str(status)}))
    sys.stderr.write(f'gh: {"Not Found" if status == 404 else "Server Error"} (HTTP {status})\n')
    sys.exit(1)
# A file read raw is a string.
out = route if isinstance(route, str) else json.dumps(route)
if query:
    out = subprocess.run(['jq', '-r', query], input=out, capture_output=True, text=True, check=True).stdout
sys.stdout.write(out)
"""


def idle(workflow):
    return {f'repos/freemkv/freemkv/actions/workflows/{workflow}/runs?status={s}&per_page=1': {'total_count': 0}
            for s in ('queued', 'in_progress', 'requested', 'waiting', 'pending')}


# Every workflow that builds a shipped freemkv target; preflight requires each on the qa sha.
FREEMKV_BUILDS = ('CI', 'Release', 'Debian package', 'AppImage', 'Flatpak', 'Snap', 'Windows app',
                  'RPM package', 'Arch Linux package')


# Runs that say nothing about the code: static analysis and Dependabot's own update jobs, under
# the names GitHub gives them (a grouped or a docker update names more than "/.").
BOT_RUNS = ('codeql', 'cargo in /. - Update #1799678191', 'docker in /docker - Update #1799678208',
            'cargo in / for sha2, zip, flate2 - Update #1799678914')


def fallback_functions():
    """The file promote's check step leaves for its promote step; '' where there is none."""
    text = (WORKFLOWS / 'promote.yml').read_text()
    opening = "<<'DOCS_FALLBACK'\n"
    if opening not in text:
        return ''
    body = text.split(opening, 1)[1].split('\n          DOCS_FALLBACK\n', 1)[0]
    return '\n'.join(line[10:] for line in body.split('\n')) + '\n'


def green_runs(branch, names=('CI', 'qa')):
    return [{'name': n, 'head_branch': branch, 'status': 'completed', 'conclusion': 'success',
             'created_at': '2026-09-01T00:00:00Z'} for n in names]


@unittest.skipUnless(shutil.which('jq'), 'jq is required to emulate gh --jq')
class GhHarness(unittest.TestCase):
    def gh(self, routes, script, env=None, files=None):
        temp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, temp)
        (temp / 'gh.py').write_text(FAKE_GH)
        (temp / 'routes.json').write_text(json.dumps(routes))
        (temp / 'tmp').mkdir()
        for name, text in (files or {}).items():
            (temp / 'tmp' / name).write_text(text)
        full = dict(os.environ, FAKE_GH=str(temp / 'gh.py'),
                    FAKE_GH_ROUTES=str(temp / 'routes.json'), FAKE_GH_LOG=str(temp / 'gh.log'), **(env or {}))
        script = 'gh() { python3 "$FAKE_GH" "$@"; }\n' + script.replace('/tmp/', f"{temp / 'tmp'}/")
        result = subprocess.run(['bash', '-e', '-c', script], capture_output=True, text=True, env=full)
        log = (temp / 'gh.log').read_text() if (temp / 'gh.log').exists() else ''
        return result, log


class ReleaseEvidenceTests(unittest.TestCase):
    def test_missing_platform_and_stale_dependencies_fail(self):
        code = embedded("          python3 - <<'PYMEDIA'\n", '          PYMEDIA')
        repos = ['freemkv', 'libfreemkv', 'freemkv-engine', 'freemkv-keysources',
                 'freemkv-i18n', 'freemkv-unlock']
        names = ['compare', 'compare-known-answers', 'compare-real']
        names += [f'{job} ({os})' for job in ['suite', 'real-media']
                  for os in ['ubuntu-latest', 'macos-latest', 'windows-latest']]
        for scenario in ['valid', 'missing-platform', 'stale-dependency', 'missing-dependency',
                         'unexpected-dependency', 'failure', 'cancelled', 'skipped']:
            revisions = {r: 'a' * 40 for r in repos}
            jobs = [{'name': n, 'conclusion': 'success'} for n in names]
            if scenario == 'missing-platform':
                jobs.pop()
            if scenario == 'stale-dependency':
                revisions['libfreemkv'] = 'b' * 40
            if scenario == 'missing-dependency':
                del revisions['freemkv-engine']
            if scenario == 'unexpected-dependency':
                revisions['bdemu'] = 'a' * 40
            if scenario in ('failure', 'cancelled', 'skipped'):
                jobs[-1]['conclusion'] = scenario
            documents = {'/tmp/media-shas': '\n'.join(r + ' ' + 'a' * 40 for r in repos),
                         '/tmp/media-jobs.json': json.dumps({'jobs': jobs}),
                         '/tmp/media-evidence/revisions.json': json.dumps(revisions)}
            with self.subTest(scenario=scenario), patch('builtins.open', side_effect=lambda name: io.StringIO(documents[name])):
                if scenario == 'valid':
                    exec(code, {})
                else:
                    with self.assertRaises(SystemExit):
                        exec(code, {})


class ReleaseBranchTests(unittest.TestCase):
    def test_alignment_preserves_restore_commit_and_rejects_divergence(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            remote, checkout = root / 'remote.git', root / 'checkout'

            def git(*args):
                return subprocess.check_output(['git', '-C', str(checkout), *args], stderr=subprocess.DEVNULL, text=True).strip()

            subprocess.run(['git', 'init', '--bare', str(remote)], check=True, capture_output=True)
            subprocess.run(['git', 'clone', str(remote), str(checkout)], check=True, capture_output=True)
            git('config', 'commit.gpgsign', 'false')
            git('config', 'core.hooksPath', str(root / 'no-hooks'))
            git('config', 'user.email', 'test@example.com')
            git('config', 'user.name', 'Release test')
            git('checkout', '-b', 'main')
            git('commit', '--allow-empty', '-m', 'base')
            git('branch', 'dev')
            git('checkout', '-b', 'qa')
            git('push', 'origin', 'main', 'qa', 'dev')
            git('commit', '--allow-empty', '-m', 'release')
            git('tag', 'v1.7.7')
            git('commit', '--allow-empty', '-m', 'restore development dependency')
            git('push', 'origin', 'qa', 'v1.7.7')
            target = git('rev-parse', 'HEAD')
            function = embedded('          advance_main_to_release() {\n', '\n          preflight\n')
            helpers = embedded("          # remote_tag_commit <dir>: the commit v$VERSION points to on origin ('' if no tag).\n", '\n          # qa.yml stamps')
            script = ('die() { echo "$*" >&2; exit 1; }; ok() { :; }; DRY_RUN=false; VERSION=1.7.7\n' + helpers + '\n'
                      + 'advance_main_to_release() {\n' + function + '\nadvance_main_to_release "$1"\n')

            def align():
                return subprocess.run(['bash', '-c', script, 'test', str(checkout)], capture_output=True, text=True)

            result = align()
            self.assertEqual(result.returncode, 0, result.stderr)
            for branch in ('main', 'qa', 'dev'):
                self.assertEqual(git('ls-remote', 'origin', f'refs/heads/{branch}').split()[0], target)
            self.assertEqual(align().returncode, 0, 'alignment must be resumable')
            git('checkout', 'dev')
            git('reset', '--hard', target)
            git('commit', '--allow-empty', '-m', 'concurrent development')
            git('push', 'origin', 'dev')
            git('checkout', 'qa')
            self.assertEqual(git('rev-parse', 'HEAD'), target)
            before = git('ls-remote', '--heads', 'origin')
            result = align()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('dev advanced outside this release', result.stderr)
            self.assertEqual(git('ls-remote', '--heads', 'origin'), before)
            extra = git('commit-tree', target + '^{tree}', '-p', target, '-m', 'concurrent promotion')
            git('push', 'origin', extra + ':refs/heads/qa')
            before = git('ls-remote', '--heads', 'origin')
            result = align()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('qa changed', result.stderr)
            self.assertEqual(git('ls-remote', '--heads', 'origin'), before)



class ReleasePreflightTests(GhHarness):
    STEP = 'Preflight — qa green on all eight, main coherent, media evidence'
    NON_GATING = workflow_env('release-orchestrate.yml', 'NON_GATING')

    def routes(self, qa='a' * 40):
        routes = idle('promote.yml')
        for r in REPOS:
            for branch in ('qa', 'main', 'dev'):
                routes[f'repos/freemkv/{r}/git/ref/heads/{branch}'] = {'object': {'sha': qa}}
            names = ('qa',) + FREEMKV_BUILDS if r == 'freemkv' else ('CI', 'qa')
            routes[f'repos/freemkv/{r}/actions/runs?head_sha={qa}&per_page=100'] = {'workflow_runs': green_runs('qa', names)}
            routes[f'repos/freemkv/{r}/commits?sha={qa}&per_page=30'] = [{'sha': qa}]
        return routes

    def preflight(self, routes, prerelease='false'):
        return self.gh(routes, run_block('release-orchestrate.yml', self.STEP),
                       env={'SKIP_MEDIA': 'true', 'NON_GATING': self.NON_GATING, 'PRERELEASE': prerelease})

    def test_green_and_coherent_set_passes(self):
        result, _ = self.preflight(self.routes())
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_build_workflow_that_never_ran_is_refused(self):
        routes = self.routes()
        names = ('qa',) + tuple(n for n in FREEMKV_BUILDS if n != 'Release')
        routes[f"repos/freemkv/freemkv/actions/runs?head_sha={'a' * 40}&per_page=100"] = {
            'workflow_runs': green_runs('qa', names)}
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('freemkv: qa aaaaaaa has no run of: Release', result.stdout)

    def test_dev_ahead_of_qa_is_refused_before_any_tag(self):
        routes = self.routes()
        routes['repos/freemkv/freemkv/git/ref/heads/dev'] = {'object': {'sha': 'd' * 40}}
        routes[f"repos/freemkv/freemkv/compare/{'a' * 40}...{'d' * 40}"] = {'status': 'ahead'}
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('freemkv: dev is', result.stdout)
        result, _ = self.preflight(routes, prerelease='true')
        self.assertEqual(result.returncode, 0, 'a prerelease never advances dev')
        routes[f"repos/freemkv/freemkv/compare/{'a' * 40}...{'d' * 40}"] = {'status': 'behind'}
        result, _ = self.preflight(routes)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_unreadable_main_or_dev_fails_closed(self):
        for branch in ('main', 'dev'):
            routes = self.routes()
            routes[f'repos/freemkv/libfreemkv/git/ref/heads/{branch}'] = 502
            with self.subTest(branch=branch):
                result, _ = self.preflight(routes)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f'libfreemkv: cannot read {branch}', result.stdout)
        routes = self.routes()
        del routes['repos/freemkv/libfreemkv/git/ref/heads/main']
        result, _ = self.preflight(routes)
        self.assertEqual(result.returncode, 0, 'a repo without main is coherent')

    def test_unreadable_qa_fails_closed_and_absent_qa_is_named(self):
        routes = self.routes()
        routes['repos/freemkv/bdemu/git/ref/heads/qa'] = 500
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('bdemu: cannot read qa', result.stdout)
        del routes['repos/freemkv/bdemu/git/ref/heads/qa']
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('bdemu has no qa branch', result.stdout)

    def test_refuses_while_a_promote_is_active(self):
        routes = self.routes()
        routes['repos/freemkv/freemkv/actions/workflows/promote.yml/runs?status=queued&per_page=1'] = {'total_count': 1}
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('a promote run is queued', result.stdout)

    def test_only_qa_branch_gating_runs_count(self):
        routes = self.routes()
        key = f"repos/freemkv/freemkv/actions/runs?head_sha={'a' * 40}&per_page=100"
        base = {'status': 'completed', 'conclusion': 'failure', 'created_at': '2026-09-02T00:00:00Z'}
        routes[key]['workflow_runs'] += [dict(base, name='leak-scan', head_branch='main'),
                                         dict(base, name='promote', head_branch='qa')]
        result, _ = self.preflight(routes)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        routes[key]['workflow_runs'] = [dict(base, name='CI', head_branch='main', conclusion='success')]
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('freemkv: no qa run', result.stdout)

    def docs_push(self, files, guard='success'):
        # freemkv qa moved a -> e; e changed `files` only, so no build workflow ran on it.
        a, e = 'a' * 40, 'e' * 40
        routes = self.routes()
        routes['repos/freemkv/freemkv/git/ref/heads/qa'] = {'object': {'sha': e}}
        routes[f'repos/freemkv/freemkv/compare/{e}...{a}'] = {'status': 'behind'}
        routes[f'repos/freemkv/freemkv/commits?sha={e}&per_page=30'] = [{'sha': e}, {'sha': a}]
        routes[f'repos/freemkv/freemkv/compare/{a}...{e}'] = {'files': [{'filename': f} for f in files]}
        routes[f'repos/freemkv/freemkv/actions/runs?head_sha={e}&per_page=100'] = {
            'workflow_runs': [dict(green_runs('dev', ('leak-guard',))[0], conclusion=guard)]}
        return routes

    def test_a_docs_only_push_is_gated_by_the_last_built_commit(self):
        result, _ = self.preflight(self.docs_push(['CHANGELOG.md', '.github/release-notes/1.8.12.md']))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('changes only docs since aaaaaaa', result.stdout)

    def test_an_edit_and_its_revert_are_gated_by_the_last_built_commit(self):
        # The compare lists no file: qa's tree is the one CI ran on.
        result, _ = self.preflight(self.docs_push([]))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn('changes only docs since aaaaaaa', result.stdout)
        # An answer without a file list is no such proof.
        routes = self.docs_push([])
        routes[f"repos/freemkv/freemkv/compare/{'a' * 40}...{'e' * 40}"] = {'status': 'ahead'}
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0, result.stdout)

    def test_a_docs_push_does_not_hide_code_a_red_base_or_a_red_guard(self):
        result, _ = self.preflight(self.docs_push(['CHANGELOG.md', 'src/main.rs']))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('freemkv: qa eeeeeee has no run of: CI', result.stdout)
        routes = self.docs_push(['README.md'])
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0, 'README feeds doc tests: not docs-only')
        routes = self.docs_push(['CHANGELOG.md'])
        routes[f"repos/freemkv/freemkv/actions/runs?head_sha={'a' * 40}&per_page=100"]['workflow_runs'][1]['conclusion'] = 'failure'
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('not green', result.stdout)
        result, _ = self.preflight(self.docs_push(['CHANGELOG.md'], guard='failure'))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('not green (leak-guard)', result.stdout)

    def docs_tip(self, routes, repo, files=('CHANGELOG.md',)):
        # `repo`'s qa moved a -> e with a push of `files`; only a guard ran on e.
        a, e = 'a' * 40, 'e' * 40
        routes[f'repos/freemkv/{repo}/git/ref/heads/qa'] = {'object': {'sha': e}}
        routes[f'repos/freemkv/{repo}/compare/{e}...{a}'] = {'status': 'behind'}
        routes[f'repos/freemkv/{repo}/commits?sha={e}&per_page=30'] = [{'sha': e}, {'sha': a}]
        routes[f'repos/freemkv/{repo}/compare/{a}...{e}'] = {'files': [{'filename': f} for f in files]}
        routes[f'repos/freemkv/{repo}/actions/runs?head_sha={e}&per_page=100'] = {
            'workflow_runs': green_runs('dev', ('leak-guard',))}
        return routes

    def test_a_failed_read_of_the_fallback_refuses_a_sibling(self):
        a, e = 'a' * 40, 'e' * 40
        runs = f'repos/freemkv/libfreemkv/actions/runs?head_sha={a}&per_page=100'
        good = self.routes()[runs]
        broken = {'commit list': (f'repos/freemkv/libfreemkv/commits?sha={e}&per_page=30', 502),
                  'compare': (f'repos/freemkv/libfreemkv/compare/{a}...{e}', 502),
                  'base runs': (runs, 502),
                  'base runs, second read': (runs, {'sequence': [good, 502]})}
        result, _ = self.preflight(self.docs_tip(self.routes(), 'libfreemkv'))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for what, (key, answer) in broken.items():
            routes = self.docs_tip(self.routes(), 'libfreemkv')
            routes[key] = answer
            with self.subTest(what):
                result, _ = self.preflight(routes)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn('::error::libfreemkv: cannot read', result.stdout)

    def test_a_sibling_without_ci_or_qa_evidence_is_refused(self):
        result, _ = self.preflight(self.docs_tip(self.routes(), 'libfreemkv', ['src/lib.rs']))
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('libfreemkv: qa eeeeeee has no run of: CI, qa', result.stdout)
        # A qa.yml run dispatched on dev (a timing trial) is not the qa evidence.
        routes = self.routes()
        key = f"repos/freemkv/libfreemkv/actions/runs?head_sha={'a' * 40}&per_page=100"
        routes[key] = {'workflow_runs': green_runs('dev')}
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('libfreemkv: qa aaaaaaa has no run of: qa', result.stdout)

    def redispatched_docs_tip(self):
        # C ran CI and the dev builds, D1 the qa ones; D2 is docs only, with qa.yml and
        # hash-matrix dispatched on it. D1's own qa run ended red, waiting for its sign-off.
        c, d1, d2 = 'c' * 40, '1' * 40, '2' * 40
        routes = self.routes()
        for branch in ('qa', 'dev'):
            routes[f'repos/freemkv/freemkv/git/ref/heads/{branch}'] = {'object': {'sha': d2}}
        routes[f"repos/freemkv/freemkv/compare/{d2}...{'a' * 40}"] = {'status': 'behind'}
        routes[f'repos/freemkv/freemkv/commits?sha={d2}&per_page=30'] = [{'sha': s} for s in (d2, d1, c)]
        for base in (c, d1):
            routes[f'repos/freemkv/freemkv/compare/{base}...{d2}'] = {'files': [{'filename': 'CHANGELOG.md'}]}
        qa_only = ('Flatpak', 'Snap')
        runs = {c: green_runs('dev', [n for n in FREEMKV_BUILDS if n not in qa_only]),
                d1: green_runs('qa', (f'qa {d1}', 'hash-matrix') + qa_only),
                d2: green_runs('dev', ('leak-guard',)) + green_runs('qa', (f'qa {d2}', 'hash-matrix'))}
        runs[d1][0]['conclusion'] = 'failure'
        for run in runs[d2]:
            run['created_at'] = '2026-09-03T00:00:00Z'
        for sha, found in runs.items():
            routes[f'repos/freemkv/freemkv/actions/runs?head_sha={sha}&per_page=100'] = {'workflow_runs': found}
        return routes

    def test_each_required_workflow_falls_back_on_its_own(self):
        c, d1, d2 = 'c' * 40, '1' * 40, '2' * 40
        result, _ = self.preflight(self.redispatched_docs_tip())
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        routes = self.redispatched_docs_tip()
        runs = routes[f'repos/freemkv/freemkv/actions/runs?head_sha={d1}&per_page=100']['workflow_runs']
        next(r for r in runs if r['name'] == 'Snap')['conclusion'] = 'failure'
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('not green (Snap)', result.stdout)
        routes = self.redispatched_docs_tip()
        routes[f'repos/freemkv/freemkv/compare/{c}...{d2}'] = {'files': [{'filename': 'src/main.rs'}]}
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('freemkv: qa 2222222 has no run of: CI, Release', result.stdout)

    def test_bot_and_codeql_runs_never_gate(self):
        routes = self.routes()
        for r in ('freemkv', 'libfreemkv'):
            key = f"repos/freemkv/{r}/actions/runs?head_sha={'a' * 40}&per_page=100"
            routes[key]['workflow_runs'] += [
                dict(run, conclusion='failure') for run in green_runs('dev', BOT_RUNS)]
        result, _ = self.preflight(routes)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def media(self, routes, revisions, version=''):
        """The preflight with the media gate on, the evidence artifact holding `revisions`."""
        jobs = ['compare', 'compare-known-answers', 'compare-real']
        jobs += [f'{job} ({os})' for job in ('suite', 'real-media')
                 for os in ('ubuntu-latest', 'macos-latest', 'windows-latest')]
        routes['repos/freemkv/freemkv/actions/runs/77/jobs?per_page=100'] = {
            'jobs': [{'name': n, 'conclusion': 'success'} for n in jobs]}
        script = ('mkdir -p /tmp/media-evidence\nprintf %s "$REVISIONS" > /tmp/media-evidence/revisions.json\n'
                  + run_block('release-orchestrate.yml', self.STEP))
        return self.gh(routes, script, env={
            'SKIP_MEDIA': 'false', 'NON_GATING': self.NON_GATING, 'PRERELEASE': 'false',
            'REVISIONS': json.dumps(revisions), 'VERSION': version})[0]

    def media_routes(self):
        routes = self.routes()
        key = f"repos/freemkv/freemkv/actions/runs?head_sha={'a' * 40}&per_page=100"
        routes[key]['workflow_runs'] += [dict(green_runs('qa', ('hash-matrix',))[0], id=77)]
        for r in REPOS:
            routes[f"repos/freemkv/{r}/commits/{'a' * 40}"] = {
                'commit': {'message': 'A change'}, 'parents': [{'sha': '0' * 40}], 'files': [{'filename': 'src/lib.rs'}]}
        return routes

    MEDIA_REPOS = ('freemkv', 'libfreemkv', 'freemkv-engine', 'freemkv-keysources', 'freemkv-i18n',
                   'freemkv-unlock')

    def test_media_evidence_at_a_siblings_docs_only_tip_or_its_base_is_accepted(self):
        # hash-matrix records each sibling's qa tip, which may have moved by documentation only.
        a, e = 'a' * 40, 'e' * 40
        for recorded, ok in ((e, True), (a, True), ('b' * 40, False)):
            routes = self.docs_tip(self.media_routes(), 'freemkv-unlock')
            revisions = dict({r: a for r in self.MEDIA_REPOS}, **{'freemkv-unlock': recorded})
            with self.subTest(recorded=recorded[:7]):
                result = self.media(routes, revisions)
                self.assertEqual(result.returncode == 0, ok, result.stdout + result.stderr)
                if not ok:
                    self.assertIn('different candidate dependencies', result.stderr)

    def test_a_sign_off_on_a_docs_only_tip_keeps_the_media_run_before_it(self):
        a, e = 'a' * 40, 'e' * 40
        routes = self.docs_tip(self.media_routes(), 'freemkv')
        routes[f'repos/freemkv/freemkv/actions/runs?head_sha={e}&per_page=100']['workflow_runs'] += [
            dict(green_runs('qa', (f'qa {e}',))[0], created_at='2026-09-03T00:00:00Z')]
        result = self.media(routes, {r: a for r in self.MEDIA_REPOS})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    CASCADE = ('freemkv-unlock', 'libfreemkv', 'freemkv-keysources', 'freemkv-i18n', 'freemkv-engine',
               'bdemu', 'freemkv')
    BUMPED = ('CHANGELOG.md', 'Cargo.lock', 'Cargo.toml', 'README.md')

    def tag_release(self, routes, repo, candidate='a' * 40, files=BUMPED):
        # What the cascade leaves in `repo`: a bump commit on qa (its jobs skipped) under an annotated
        # tag; dev and main wait for the end of the release.
        bump, tag = 'b' * 40, '9' * 40
        at = f'repos/freemkv/{repo}'
        routes[f'{at}/git/ref/heads/qa'] = {'object': {'sha': bump}}
        routes[f'{at}/compare/{bump}...{"a" * 40}'] = {'status': 'behind'}
        routes[f'{at}/compare/{candidate}...{bump}'] = {'files': [{'filename': f} for f in files]}
        routes[f'{at}/compare/{"a" * 40}...{bump}'] = {'files': [{'filename': f} for f in files]}
        routes[f'{at}/commits?sha={bump}&per_page=30'] = [{'sha': s} for s in (bump, candidate, 'a' * 40)]
        routes[f'{at}/actions/runs?head_sha={bump}&per_page=100'] = {
            'workflow_runs': [dict(r, conclusion='skipped') for r in green_runs('qa', ('qa',))]}
        routes[f'{at}/git/ref/tags/v1.7.8'] = {'object': {'type': 'tag', 'sha': tag}}
        routes[f'{at}/git/tags/{tag}'] = {'object': {'type': 'commit', 'sha': bump}}
        routes[f'{at}/commits/{bump}'] = {'sha': bump, 'parents': [{'sha': candidate}],
                                         'commit': {'message': 'v1.7.8: bump version (unified release)'},
                                         'files': [{'filename': f} for f in files]}
        return routes

    def test_a_release_interrupted_after_any_number_of_tags_resumes(self):
        # The media evidence still names the candidates, which are now the tags' parents.
        for count in range(len(self.CASCADE) + 1):
            routes = self.media_routes()
            for repo in self.CASCADE[:count]:
                self.tag_release(routes, repo)
            with self.subTest(tagged=count):
                result = self.media(routes, {r: 'a' * 40 for r in self.MEDIA_REPOS}, version='1.7.8')
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_bump_pushed_without_its_tag_is_gated_by_its_candidate(self):
        # The run stopped between the two pushes of the last repo it reached.
        for count in (1, 3, 5, 6, 7):
            routes = self.media_routes()
            for repo in self.CASCADE[:count]:
                self.tag_release(routes, repo)
            del routes[f'repos/freemkv/{self.CASCADE[count - 1]}/git/ref/tags/v1.7.8']
            with self.subTest(untagged=self.CASCADE[count - 1]):
                result = self.media(routes, {r: 'a' * 40 for r in self.MEDIA_REPOS}, version='1.7.8')
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(f'{self.CASCADE[count - 1]}: v1.7.8 is pushed at bbbbbbb but not tagged', result.stdout)

    def test_an_untagged_bump_is_only_as_good_as_its_candidate(self):
        at, bump = 'repos/freemkv/libfreemkv', 'b' * 40
        runs = f"{at}/actions/runs?head_sha={'a' * 40}&per_page=100"
        red = {'workflow_runs': [dict(r, conclusion='failure') if r['name'] == 'CI' else r
                                 for r in green_runs('qa')]}
        good = self.tag_release({}, 'libfreemkv')[f'{at}/commits/{bump}']
        other = dict(good, commit={'message': 'v1.7.80: bump version'})
        extra = dict(good, files=good['files'] + [{'filename': 'src/lib.rs'}])
        cases = {'a red candidate': (runs, red, 'qa aaaaaaa not green (CI)'),
                 'a candidate without runs': (runs, {'workflow_runs': []}, 'no qa run for aaaaaaa'),
                 'unreadable candidate runs': (runs, 502, 'cannot read the runs of qa aaaaaaa'),
                 'another version': (f'{at}/commits/{bump}', other, 'qa bbbbbbb has no run of: CI'),
                 'more than a bump': (f'{at}/commits/{bump}', extra, 'qa bbbbbbb has no run of: CI'),
                 'an unreadable bump': (f'{at}/commits/{bump}', 502, 'cannot read tag v1.7.8'),
                 'an unreadable tag': (f'{at}/git/ref/tags/v1.7.8', 502, 'cannot read tag v1.7.8')}
        for what, (key, answer, said) in cases.items():
            routes = self.tag_release(self.media_routes(), 'libfreemkv')
            del routes[f'{at}/git/ref/tags/v1.7.8']
            routes[key] = answer
            with self.subTest(what):
                result = self.media(routes, {r: 'a' * 40 for r in self.MEDIA_REPOS}, version='1.7.8')
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'::error::libfreemkv: {said}', result.stdout)

    def test_a_tagged_docs_only_candidate_resumes_with_the_evidence_of_its_base(self):
        a, e = 'a' * 40, 'e' * 40
        for recorded in (a, e):
            routes = self.docs_tip(self.media_routes(), 'libfreemkv')
            self.tag_release(routes, 'libfreemkv', candidate=e)
            revisions = dict({r: a for r in self.MEDIA_REPOS}, libfreemkv=recorded)
            with self.subTest(recorded=recorded[:7]):
                result = self.media(routes, revisions, version='1.7.8')
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_only_a_repos_own_release_point_skips_its_run_gate(self):
        at = 'repos/freemkv/libfreemkv'
        revisions = {r: 'a' * 40 for r in self.MEDIA_REPOS}
        bump = 'b' * 40
        parents = [{'sha': 'a' * 40}, {'sha': 'c' * 40}]
        elsewhere = {'object': {'type': 'commit', 'sha': 'c' * 40}}
        light = {'object': {'type': 'commit', 'sha': bump}}
        files = [{'filename': 'Cargo.toml'}, {'filename': 'src/lib.rs'}]
        cases = {
            'a lightweight tag': ('git/ref/tags/v1.7.8', light, 'has no run of: CI'),
            'more than a bump': (f'commits/{bump}', {'parents': parents[:1], 'files': files}, 'has no run of: CI'),
            'a merge': (f'commits/{bump}', {'parents': parents, 'files': files[:1]}, 'has no run of: CI'),
            'a tag on another commit': (f'git/tags/{"9" * 40}', elsewhere, 'v1.7.8 is tagged, but not at qa'),
            'an unreadable tag': ('git/ref/tags/v1.7.8', 502, 'cannot read tag v1.7.8'),
            'an unreadable tag object': (f'git/tags/{"9" * 40}', 502, 'cannot read tag v1.7.8'),
            'an unreadable commit': (f'commits/{bump}', 502, 'cannot read tag v1.7.8')}
        for what, (path, answer, said) in cases.items():
            routes = self.tag_release(self.media_routes(), 'libfreemkv')
            routes[f'{at}/{path}'] = answer
            with self.subTest(what):
                result = self.media(routes, revisions, version='1.7.8')
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f'::error::libfreemkv: ', result.stdout)
                self.assertIn(said, result.stdout)
        with self.subTest('evidence of something else'):
            result = self.media(self.tag_release(self.media_routes(), 'libfreemkv'),
                                dict(revisions, libfreemkv='c' * 40), version='1.7.8')
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('different candidate dependencies', result.stderr)
        with self.subTest("freemkv's own tag cannot be read"):
            routes = self.media_routes()
            routes['repos/freemkv/freemkv/git/ref/tags/v1.7.8'] = 502
            result = self.media(routes, revisions, version='1.7.8')
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('::error::freemkv: cannot read tag v1.7.8', result.stdout)

    def test_only_the_latest_run_of_each_workflow_gates(self):
        routes = self.routes()
        key = f"repos/freemkv/freemkv/actions/runs?head_sha={'a' * 40}&per_page=100"
        old = {'name': 'deb', 'head_branch': 'qa', 'status': 'completed', 'created_at': '2026-09-01T00:00:00Z'}
        new = dict(old, created_at='2026-09-02T00:00:00Z')
        routes[key] = {'workflow_runs': green_runs('qa', ('qa',) + FREEMKV_BUILDS) + [dict(new, conclusion='success'),
                                                            dict(old, conclusion='failure')]}
        result, _ = self.preflight(routes)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        routes[key] = {'workflow_runs': green_runs('qa', ('qa',) + FREEMKV_BUILDS) + [dict(new, conclusion='cancelled'),
                                                            dict(old, conclusion='success')]}
        result, _ = self.preflight(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('not green (deb)', result.stdout)


class PromoteTests(GhHarness):
    STEP = "Check every repo's dev is green and qa can fast-forward"

    def routes(self):
        dev, qa = 'd' * 40, 'a' * 40
        cargo = base64.b64encode(b'[package]\nversion = "1.7.8"\n').decode()
        routes = idle('release-orchestrate.yml')
        for r in REPOS:
            routes[f'repos/freemkv/{r}/git/ref/heads/dev'] = {'object': {'sha': dev}}
            routes[f'repos/freemkv/{r}/git/ref/heads/qa'] = {'object': {'sha': qa}}
            routes[f'repos/freemkv/{r}/git/ref/heads/main'] = {'object': {'sha': qa}}
            routes[f'repos/freemkv/{r}/compare/{qa}...{dev}'] = {'status': 'ahead'}
            routes[f'repos/freemkv/{r}/compare/{dev}...{qa}'] = {'status': 'behind'}
            routes[f'repos/freemkv/{r}/contents/Cargo.toml?ref={dev}'] = {'content': cargo}
            routes[f'repos/freemkv/{r}/actions/runs?head_sha={dev}&per_page=100'] = {'workflow_runs': green_runs('dev')}
        return routes

    def check(self, routes):
        env = {'REPOS': ' '.join(REPOS), 'NON_GATING': workflow_env('promote.yml', 'NON_GATING')}
        return self.gh(routes, run_block('promote.yml', self.STEP), env=env)

    def test_green_set_is_ready(self):
        result, _ = self.check(self.routes())
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_refuses_while_a_release_is_active(self):
        routes = self.routes()
        routes['repos/freemkv/freemkv/actions/workflows/release-orchestrate.yml/runs?status=in_progress&per_page=1'] = {'total_count': 1}
        result, _ = self.check(routes)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('a release-orchestrate run is in_progress', result.stdout)

    def test_unreadable_qa_or_main_fails_closed(self):
        for branch in ('dev', 'qa', 'main'):
            routes = self.routes()
            routes[f'repos/freemkv/bdemu/git/ref/heads/{branch}'] = 503
            with self.subTest(branch=branch):
                result, _ = self.check(routes)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f'bdemu: cannot read {branch}', result.stdout)

    def test_a_docs_only_dev_push_is_gated_by_the_last_built_commit(self):
        d, f = 'd' * 40, 'f' * 40
        for files, ok in ((['CHANGELOG.md', '.github/release-notes/1.8.12.md'], True), (['build.rs'], False)):
            routes = self.routes()
            routes['repos/freemkv/freemkv/git/ref/heads/dev'] = {'object': {'sha': f}}
            routes[f"repos/freemkv/freemkv/compare/{'a' * 40}...{f}"] = {'status': 'ahead'}
            routes[f"repos/freemkv/freemkv/compare/{f}...{'a' * 40}"] = {'status': 'behind'}
            routes[f'repos/freemkv/freemkv/contents/Cargo.toml?ref={f}'] = routes[f'repos/freemkv/freemkv/contents/Cargo.toml?ref={d}']
            routes[f'repos/freemkv/freemkv/actions/runs?head_sha={f}&per_page=100'] = {'workflow_runs': green_runs('dev', ('leak-guard',))}
            routes[f'repos/freemkv/freemkv/commits?sha={f}&per_page=30'] = [{'sha': f}, {'sha': d}]
            routes[f'repos/freemkv/freemkv/compare/{d}...{f}'] = {'files': [{'filename': n} for n in files]}
            with self.subTest(files=files):
                result, _ = self.check(routes)
                self.assertEqual(result.returncode == 0, ok, result.stdout + result.stderr)
                if ok:
                    self.assertIn('changes only docs since ddddddd', result.stdout)

    def test_superseded_failed_run_does_not_block(self):
        routes = self.routes()
        key = f"repos/freemkv/autorip/actions/runs?head_sha={'d' * 40}&per_page=100"
        routes[key]['workflow_runs'][0].update(conclusion='failure')
        routes[key]['workflow_runs'].append(dict(routes[key]['workflow_runs'][0], conclusion='success',
                                                 created_at='2026-09-03T00:00:00Z'))
        result, _ = self.check(routes)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def docs_dev(self, base_runs):
        # freemkv's dev moved d -> f by documentation only; `base_runs` are d's.
        d, f = 'd' * 40, 'f' * 40
        routes = self.routes()
        routes['repos/freemkv/freemkv/git/ref/heads/dev'] = {'object': {'sha': f}}
        routes[f"repos/freemkv/freemkv/compare/{'a' * 40}...{f}"] = {'status': 'ahead'}
        routes[f"repos/freemkv/freemkv/compare/{f}...{'a' * 40}"] = {'status': 'behind'}
        routes[f'repos/freemkv/freemkv/contents/Cargo.toml?ref={f}'] = routes[f'repos/freemkv/freemkv/contents/Cargo.toml?ref={d}']
        routes[f'repos/freemkv/freemkv/commits?sha={f}&per_page=30'] = [{'sha': f}, {'sha': d}]
        routes[f'repos/freemkv/freemkv/compare/{d}...{f}'] = {'files': [{'filename': 'CHANGELOG.md'}]}
        routes[f'repos/freemkv/freemkv/actions/runs?head_sha={f}&per_page=100'] = {'workflow_runs': green_runs('dev', ('leak-guard',))}
        routes[f'repos/freemkv/freemkv/actions/runs?head_sha={d}&per_page=100'] = base_runs
        return routes

    def test_a_failed_read_of_the_fallback_refuses_the_promotion(self):
        good = {'workflow_runs': green_runs('dev')}
        self.assertEqual(self.check(self.docs_dev(good))[0].returncode, 0)
        for what, answer in (('first read', 502), ('second read', {'sequence': [good, 502]})):
            with self.subTest(what):
                result, _ = self.check(self.docs_dev(answer))
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn('::error::freemkv: cannot read', result.stdout)

    def test_an_edit_and_its_revert_are_gated_by_the_last_built_commit(self):
        compare = f"repos/freemkv/freemkv/compare/{'d' * 40}...{'f' * 40}"
        red = [dict(r, conclusion='failure') for r in green_runs('dev', ('CI',))]
        for what, runs, answer, ok in (
                ('same tree', green_runs('dev'), {'files': []}, True),
                ('same tree, red base', red, {'files': []}, False),
                ('no file list', green_runs('dev'), {'status': 'ahead'}, False),
                ('failed read', green_runs('dev'), 502, False)):
            routes = self.docs_dev({'workflow_runs': runs})
            routes[compare] = answer
            with self.subTest(what):
                result, _ = self.check(routes)
                self.assertEqual(result.returncode == 0, ok, result.stdout + result.stderr)

    # Stands in for the compiler: the program it "builds" fails on a CHANGELOG with UNTAGGED in it.
    RUSTC = ('rustc() { printf \'#!/bin/sh\\n! grep -q UNTAGGED "%s/CHANGELOG.md"\\n\' '
             '"$CARGO_MANIFEST_DIR" > "${!#}"; chmod +x "${!#}"; }\n')

    # The candidate's test runs as `nobody`; here that is this shell, and any other sudo call fails.
    SUDO = 'sudo() { [ "$1 $2 $3 $4" = "-u nobody env -i" ] || return 97; shift 4; "$@"; }\n'

    def test_the_candidates_changelog_is_checked_whatever_was_pushed_last(self):
        fetch = "Fetch the CHANGELOG check of freemkv's candidate"
        step = "Check the CHANGELOG of freemkv's candidate"
        sha = 'd' * 40
        key = f'repos/freemkv/freemkv/contents/CHANGELOG.md?ref={sha}'
        for what, answer, ok in (('tagged', '- a line (CLI, app, server)\n', True),
                                 ('untagged', '- UNTAGGED\n', False), ('empty', '', False), ('unreadable', 502, False)):
            routes = {key: answer,
                      f'repos/freemkv/freemkv/contents/tests/changelog_coverage.rs?ref={sha}': '// the test\n'}
            with self.subTest(what):
                script = self.RUSTC + self.SUDO + run_block('promote.yml', fetch) + run_block('promote.yml', step)
                result, _ = self.gh(routes, script,
                                    files={'shas': f"libfreemkv {'c' * 40} ready\nfreemkv {sha} ready\n"})
                self.assertEqual(result.returncode == 0, ok, result.stdout + result.stderr)
        # A dry run checks it too, and nothing is pushed before it.
        text = (WORKFLOWS / 'promote.yml').read_text()
        at = text.index(f'- name: {step}\n')
        self.assertLess(at, text.index('- name: Promote dev → qa, in dependency order'))
        self.assertNotIn('if: ', text[at:].split('run: |', 1)[0])
        self.assertNotIn('GH_TOKEN', text[at:].split('- name: Promote', 1)[0], "dev's code must not see the token")

    def test_only_the_base_commits_dev_runs_gate_a_docs_only_push(self):
        # The base was promoted already: its qa run is red until the sign-off, hash-matrix still runs.
        pending = [dict(green_runs('qa', ('qa ' + 'd' * 40,))[0], conclusion='failure'),
                   dict(green_runs('qa', ('hash-matrix',))[0], status='in_progress', conclusion=None)]
        result, _ = self.check(self.docs_dev({'workflow_runs': green_runs('dev') + pending}))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        red = [dict(r, conclusion='failure') if r['name'] == 'CI' else r for r in green_runs('dev')]
        result, _ = self.check(self.docs_dev({'workflow_runs': red + pending}))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('is not green (CI)', result.stdout)
        # CI on some other branch at the base is not dev's CI.
        result, _ = self.check(self.docs_dev({'workflow_runs': green_runs('feature')}))
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn('freemkv: no CI run for dev', result.stdout)

    def test_bot_and_codeql_runs_never_gate(self):
        routes = self.routes()
        routes[f"repos/freemkv/freemkv/actions/runs?head_sha={'d' * 40}&per_page=100"]['workflow_runs'] += [
            dict(run, conclusion='failure') for run in green_runs('dev', BOT_RUNS)]
        result, _ = self.check(routes)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_a_failed_read_of_when_a_repo_moved_stops_the_promote(self):
        moved = {r: '2026-09-01T00:00:00Z' for r in REPOS}
        moved.update(libfreemkv='2026-09-02T00:00:00Z', freemkv=None)
        sha = format(REPOS.index('freemkv'), 'x') * 40
        for key in (f'repos/freemkv/freemkv/commits?sha={sha}&per_page=30',
                    f'repos/freemkv/freemkv/actions/runs?head_sha={sha}&per_page=100'):
            with self.subTest(key):
                routes = self.rerun_routes(moved, {'freemkv': '2026-09-01T00:00:00Z'})
                routes[key] = 502
                result = self.rerun(routes, ok=False)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn('::error::freemkv: cannot read', result.stdout)

    def rerun_routes(self, moved, last):
        routes = {}
        for r in REPOS:
            sha = format(REPOS.index(r), 'x') * 40
            routes[f'repos/freemkv/{r}/git/ref/heads/qa'] = {'object': {'sha': sha}}
            routes[f'repos/freemkv/{r}/actions/runs?head_sha={sha}&branch=qa&per_page=100'] = {
                'workflow_runs': [{'created_at': moved[r]}] if moved.get(r) else []}
            routes[f'repos/freemkv/{r}/actions/runs?head_sha={sha}&per_page=100'] = {'workflow_runs': []}
            routes[f'repos/freemkv/{r}/commits?sha={sha}&per_page=30'] = [{'sha': sha}]
            for wf in ('qa.yml', 'hash-matrix.yml'):
                base = f'repos/freemkv/{r}/actions/workflows/{wf}/runs?branch=qa&per_page=1'
                routes[base] = {'workflow_runs': [{'id': 1, 'created_at': last.get(r, moved.get(r))}]}
                routes[base + '&event=workflow_dispatch'] = {'workflow_runs': [{'id': 1, 'created_at': '2026-01-01T00:00:00Z'}]}
        routes['PATCH repos/freemkv/libfreemkv/git/refs/heads/qa'] = {'object': {'sha': 'd' * 40}}
        return routes

    def rerun(self, routes, ready=(), ok=True):
        step = run_block('promote.yml', 'Promote dev → qa, in dependency order')
        shas = ''.join(f"{r} {'d' * 40} {'ready' if r in ready else 'already'}\n" for r in REPOS)
        result, log = self.gh(routes, step, env={'REPOS': ' '.join(REPOS)},
                              files={'shas': shas, 'docs-fallback.sh': fallback_functions()})
        if not ok:
            return result
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return sorted(line for line in log.splitlines() if line.startswith('workflow run'))

    def test_rerun_state_lookup_errors_fail_closed(self):
        moved = {r: '2026-09-01T00:00:00Z' for r in REPOS}
        moved['libfreemkv'] = '2026-09-02T00:00:00Z'
        sha = format(REPOS.index('freemkv'), 'x') * 40
        broken = {'qa head': 'repos/freemkv/freemkv/git/ref/heads/qa',
                  'run history': f'repos/freemkv/freemkv/actions/runs?head_sha={sha}&branch=qa&per_page=100',
                  'last run': 'repos/freemkv/freemkv/actions/workflows/qa.yml/runs?branch=qa&per_page=1',
                  'dispatch poll': 'repos/freemkv/freemkv/actions/workflows/qa.yml/runs?branch=qa&per_page=1&event=workflow_dispatch'}
        for what, key in broken.items():
            with self.subTest(what):
                routes = self.rerun_routes(moved, {})
                routes[key] = 502
                result = self.rerun(routes, ok=False)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn('::error::freemkv:', result.stdout)

    def test_unchanged_dependents_rerun_qa_against_advanced_dependencies(self):
        old = {r: '2026-09-01T00:00:00Z' for r in REPOS}
        downstream = REPOS[REPOS.index('libfreemkv') + 1:]
        expected = sorted([f'workflow run qa.yml --repo freemkv/{r} --ref qa' for r in downstream]
                          + ['workflow run hash-matrix.yml --repo freemkv/freemkv --ref qa'])
        with self.subTest('just pushed, runs not created yet'):
            moved = dict(old, libfreemkv=None)
            self.assertEqual(self.rerun(self.rerun_routes(moved, {}), ready=('libfreemkv',)), expected)
        with self.subTest('retry after a failed dispatch: nothing pushed this time'):
            moved = dict(old, libfreemkv='2026-09-02T00:00:00Z')
            self.assertEqual(self.rerun(self.rerun_routes(moved, {})), expected)
        with self.subTest('dependents already re-run'):
            moved = dict(old, libfreemkv='2026-09-02T00:00:00Z')
            last = {r: '2026-09-03T00:00:00Z' for r in downstream}
            self.assertEqual(self.rerun(self.rerun_routes(moved, last)), [])
        with self.subTest('dependent itself moved after the dependency'):
            moved = dict(old, libfreemkv='2026-09-02T00:00:00Z', freemkv='2026-09-03T00:00:00Z')
            got = self.rerun(self.rerun_routes(moved, {}))
            self.assertNotIn('workflow run qa.yml --repo freemkv/freemkv --ref qa', got)
            self.assertIn('workflow run qa.yml --repo freemkv/autorip --ref qa', got)


class DocsOnlyFallbackTests(unittest.TestCase):
    """The docs-only rule has several copies; a push one of them misjudges would block a release."""

    @staticmethod
    def functions(workflow):
        text = (WORKFLOWS / workflow).read_text().split('          # runs_at <repo> <sha>:', 1)[1]
        start = text.index('          docs_base() {')
        return text[:text.index('\n          }\n', start)]

    def test_promote_and_release_run_the_same_functions(self):
        self.assertEqual(self.functions('promote.yml'), self.functions('release-orchestrate.yml'))
        for workflow in ('promote.yml', 'release-orchestrate.yml'):
            self.assertEqual((WORKFLOWS / workflow).read_text().count('docs_base() {'), 1, workflow)

    def test_every_copy_of_the_docs_only_list_agrees(self):
        import media_gate
        listed = re.search(r"DOCS_RE='([^']+)'", self.functions('promote.yml')).group(1)
        self.assertEqual(media_gate.DOCS_RE.pattern, listed)
        folders = re.search(r'\\\.github/\(([^)]+)\)/\.\*', listed).group(1).split('|')
        files = re.search(r'\((CHANGELOG[^)]+)\)\\\.md', listed).group(1).split('|')
        want = {f'.github/{d}/**' for d in folders} | {f'{f}.md' for f in files}
        for single in ('.github/QA.md', 'fuzz/README.md'):
            self.assertIn(single.replace('.', r'\.'), listed)
            want.add(single)
        lists = {wf.name: set(re.findall(r"'([^']+)'", line)) for wf in WORKFLOWS.glob('*.yml')
                 for line in wf.read_text().splitlines() if line.strip().startswith('paths-ignore: [')}
        self.assertGreaterEqual(len(lists), 13)
        for name, paths in lists.items():
            with self.subTest(workflow=name):
                self.assertEqual(paths, want)


class UiGalleryWorkflowTests(unittest.TestCase):
    """The ui-screenshots branch: never replaced on a failed read, never published empty."""

    CHECKOUT = 'Check out the ui-screenshots branch (created on first use)'

    def checkout(self, ls_remote):
        # git is stood in for: ls-remote exits as told, clone and init say they ran.
        fake = ('git() { case " $* " in *" ls-remote "*) return "$LS_REMOTE" ;; '
                '*" clone "*) echo CLONED ;; *" init "*) echo CREATED ;; esac; }\n')
        env = dict(os.environ, LS_REMOTE=str(ls_remote), GH_TOKEN='t', GITHUB_REPOSITORY='o/r')
        return subprocess.run(['bash', '-e', '-c', fake + run_block('ci.yml', self.CHECKOUT)],
                              capture_output=True, text=True, env=env)

    def test_only_a_missing_branch_starts_a_new_one(self):
        for code, said in ((0, 'CLONED'), (2, 'CREATED')):
            with self.subTest(code=code):
                result = self.checkout(code)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.split(), [said])
        for code in (1, 128):
            with self.subTest(code=code):
                result = self.checkout(code)
                self.assertNotEqual(result.returncode, 0, 'a failed read is not a missing branch')
                self.assertNotIn('CREATED', result.stdout)

    def test_one_platforms_captures_land_in_its_own_folder(self):
        gallery = (WORKFLOWS / 'ci.yml').read_text().split('\n  ui-gallery:\n', 1)[1]
        for platform in ('linux', 'windows'):
            self.assertRegex(gallery, rf'pattern: gui-gate-{platform}\n +path: shots/gui-gate-{platform}\n'
                                      r' +merge-multiple: true')

    def test_a_waiting_approval_is_not_cancelled_by_a_newer_gallery(self):
        for wf in ('ci.yml', 'ui-approve.yml'):
            self.assertRegex((WORKFLOWS / wf).read_text(),
                             r'group: ui-screenshots\n +cancel-in-progress: false\n +queue: max\n')

    def test_the_review_tool_is_built_before_any_token_and_locked(self):
        for wf, first in (('ci.yml', self.CHECKOUT), ('ui-approve.yml', 'Check out the ui-screenshots branch')):
            text = (WORKFLOWS / wf).read_text()
            with self.subTest(wf=wf):
                build = text.index('cargo build --release --locked')
                self.assertLess(build, text.index(f'- name: {first}'))
                self.assertNotIn('x-access-token:', text)
                self.assertNotIn('cargo run', text[build:].split('\n  freemkv-key-drift:', 1)[0])


class SupersededTests(GhHarness):
    def newest(self, files):
        # The build job's check, for a run on a while qa has moved on to b.
        a, b = 'a' * 40, 'b' * 40
        routes = {'repos/freemkv/freemkv/git/ref/heads/qa': {'object': {'sha': b}},
                  f'repos/freemkv/freemkv/compare/{a}...{b}':
                      {'status': 'ahead', 'files': [{'filename': f} for f in files]}
                      if files is not None else 502}
        bin_dir = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, bin_dir)
        (bin_dir / 'gh').write_text(f'#!/bin/sh\nexec "{sys.executable}" "$FAKE_GH" "$@"\n')
        (bin_dir / 'gh').chmod(0o755)
        step = run_block('qa.yml', 'Still the newest candidate').replace(
            'freemkv/tests/', f'{Path(__file__).parent}/')
        return self.gh(routes, step, env={
            'REF': 'refs/heads/qa', 'SHA': a, 'REPO': 'freemkv/freemkv', 'RUN_ID': '5',
            'PATH': f"{bin_dir}{os.pathsep}{os.environ['PATH']}"})

    def test_a_docs_only_push_does_not_supersede_the_run_before_it(self):
        # No file at all: an edit and its revert, the same tree again.
        for files in (['CHANGELOG.md', '.github/release-notes/1.8.13.md'], []):
            with self.subTest(files=files):
                result, log = self.newest(files)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertNotIn('/cancel', log)

    def test_a_code_push_supersedes_and_a_failed_read_cancels_nothing(self):
        result, log = self.newest(['CHANGELOG.md', 'src/main.rs'])
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('actions/runs/5/cancel', log)
        result, log = self.newest(None)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn('/cancel', log)


class CascadeHelperTests(unittest.TestCase):
    PRELUDE = ('say() { echo "$*"; }; ok() { echo "$*"; }; warn() { echo "$*" >&2; }\n'
               'err() { echo "$*" >&2; }; die() { err "$*"; exit 1; }\n')

    def bash(self, body, *args, cwd=None):
        return subprocess.run(['bash', '-c', 'set -euo pipefail\n' + self.PRELUDE + body, 'test', *args],
                              capture_output=True, text=True, cwd=cwd)

    def repo(self):
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        remote, checkout = root / 'remote.git', root / 'freemkv'
        subprocess.run(['git', 'init', '-q', '--bare', str(remote)], check=True)
        subprocess.run(['git', 'clone', '-q', str(remote), str(checkout)], check=True, capture_output=True)
        git_in(checkout, 'checkout', '-q', '-b', 'qa')
        return checkout

    def test_an_unreadable_origin_is_not_an_untagged_repo(self):
        checkout = self.repo()
        checkout = checkout.rename(checkout.parent / 'freemkv-i18n')
        git_in(checkout, 'commit', '-q', '--allow-empty', '-m', 'release')
        helpers = embedded("          # remote_tag_commit <dir>: the commit v$VERSION points to on origin ('' if no tag).\n",
                           '\n          # qa.yml stamps')
        steps = ('bump_cargo_toml_version bump_macos_plist_version bump_readme_version date_changelog_heading '
                 'regenerate_lockfile run_security_gate git_commit_push_tag')
        body = ('VERSION=1.7.8 DRY_RUN=false CANONICAL_ROOT="$1"\n' + helpers
                + f'\nfor f in {steps}; do eval "$f() {{ echo TOUCHED; }}"; done\n'
                + cascade_function('release_i18n') + '\nrelease_i18n\n')
        result = self.bash(body, str(checkout.parent))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('TOUCHED', result.stdout, 'an untagged repo is released')
        git_in(checkout, 'tag', '-a', 'v1.7.8', '-m', 'v1.7.8')
        git_in(checkout, 'push', '-q', 'origin', 'v1.7.8')
        result = self.bash(body, str(checkout.parent))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('TOUCHED', result.stdout, 'a tagged repo is skipped')
        git_in(checkout, 'remote', 'set-url', 'origin', str(checkout.parent / 'gone.git'))
        result = self.bash(body, str(checkout.parent))
        self.assertNotEqual(result.returncode, 0, 'the tag could not be looked up')
        self.assertNotIn('TOUCHED', result.stdout)
        self.assertNotRegex(WORKFLOW.read_text(), r'if git -C \S+ ls-remote --exit-code')

    def test_missing_changelog_heading_explains_itself(self):
        checkout = self.repo()
        (checkout / 'CHANGELOG.md').write_text('# Changelog\n\n## [1.7.7] — 2026-09-25\n\n- notes\n')
        body = cascade_function('check_changelog_ready') + '\ncheck_changelog_ready "$1" 1.7.8\n'
        result = self.bash(body, str(checkout))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("freemkv: CHANGELOG.md has no '## [1.7.8]' heading", result.stderr)

    def test_missing_cargo_version_explains_itself(self):
        checkout = self.repo()
        (checkout / 'Cargo.toml').write_text('[package]\nname = "freemkv"\n')
        body = 'DRY_RUN=false\n' + cascade_function('bump_cargo_toml_version') + '\nbump_cargo_toml_version "$1" 1.7.8\n'
        result = self.bash(body, str(checkout))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("could not find a top-level 'version", result.stderr)

    def test_dated_metainfo_reaches_the_tagged_commit(self):
        checkout = self.repo()
        metainfo = checkout / 'packaging/flatpak/org.freemkv.FreeMKV.metainfo.xml'
        metainfo.parent.mkdir(parents=True)
        metainfo.write_text('<releases>\n</releases>\n')
        (checkout / 'Cargo.toml').write_text('[package]\nversion = "1.7.7"\n')
        git_in(checkout, 'add', '-A')
        git_in(checkout, 'commit', '-q', '-m', 'base')
        git_in(checkout, 'push', '-q', 'origin', 'qa')
        (checkout / 'Cargo.toml').write_text('[package]\nversion = "1.7.8"\n')
        metainfo.write_text('<releases>\n    <release version="1.7.8" date="2026-09-27"/>\n</releases>\n')
        body = ('DRY_RUN=false; PRERELEASE=false; WORK_BRANCH=qa; VERSION=1.7.8\n'
                'git() { command git -c core.hooksPath=/nonexistent -c commit.gpgsign=false -c tag.gpgsign=false '
                '-c user.email=test@example.com -c user.name=Release "$@"; }\n'
                + cascade_function('git_commit_push_tag') + '\ngit_commit_push_tag "$1" freemkv "v1.7.8: bump" false\n')
        result = self.bash(body, str(checkout))
        self.assertEqual(result.returncode, 0, result.stderr)
        tagged = git_in(checkout, 'show', 'v1.7.8:packaging/flatpak/org.freemkv.FreeMKV.metainfo.xml')
        self.assertIn('<release version="1.7.8" date="2026-09-27"/>', tagged)
        self.assertEqual(git_in(checkout, 'status', '--porcelain', '-uno'), '')

    def test_prerelease_refuses_a_qa_stamped_candidate_tag(self):
        checkout = self.repo()
        git_in(checkout, 'commit', '-q', '--allow-empty', '-m', 'base')
        git_in(checkout, 'tag', 'v1.7.8-rc1')
        git_in(checkout, 'tag', '-a', 'v1.7.8-rc2', '-m', 'v1.7.8-rc2')
        git_in(checkout, 'push', '-q', 'origin', 'qa', 'v1.7.8-rc1', 'v1.7.8-rc2')
        function = cascade_function('refuse_qa_candidate_tag')
        for version, refused in (('1.7.8-rc1', True), ('1.7.8-rc2', False), ('1.7.8-rc3', False)):
            with self.subTest(version=version):
                result = self.bash(f'VERSION={version}\n{function}\nrefuse_qa_candidate_tag "$1"\n', str(checkout))
                self.assertEqual(result.returncode != 0, refused, result.stderr)
                if refused:
                    self.assertIn('qa.yml candidate stamp', result.stderr)


class SuiteDiagnosticsTests(unittest.TestCase):
    def run_suite(self, workflow, step, os_name, files, env, target=''):
        temp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, temp)
        for name, text in files.items():
            path = temp / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
            path.chmod(0o755)
        script = run_block(workflow, step).replace('${{ matrix.os }}', os_name).replace('${{ matrix.target }}', target)
        result = subprocess.run(['bash', '--noprofile', '--norc', '-eo', 'pipefail', '-c', script],
                                capture_output=True, text=True, cwd=temp, env=dict(os.environ, LF_SHA='abc1234', **env))
        return result, temp

    def test_a_failed_disc_still_reports_its_disk_and_its_exit(self):
        files = {'media-cli/freemkv': '',
                 'media-cli/build.json': '{"target": "t"}',
                 'freemkv/tests/media_history.py': 'print("  FAIL dvd remux", flush=True)\nraise SystemExit(3)\n'}
        scratch = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, scratch)
        (Path(scratch) / 'peak').write_text('41\n')
        (Path(scratch) / 'disk.log').write_text('::error title=Too much disk::\n')
        env = {'FMKV_KEY_URL': 'u', 'FMKV_KEY_AUTH': 'a', 'DISC': 'dvd', 'RUNNER_TEMP': scratch}
        result, _ = self.run_suite('qa.yml', 'Run the CLI acceptance suite on this disc', 'linux', files, env)
        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertIn('FAIL dvd remux', result.stdout)
        self.assertIn('most disk used by this leg: 41 GiB', result.stdout)
        self.assertIn('Too much disk', result.stdout)

    def test_hash_matrix_suite_failure_still_records(self):
        files = {'freemkv/tests/cli-integration.sh': 'echo "h  a.mkv" >> "$FMKV_HASHES"\nexit 4\n'}
        result, temp = self.run_suite('hash-matrix.yml', 'Run the CLI suite against the shared media',
                                      'ubuntu-latest', files, {})
        self.assertEqual(result.returncode, 4, result.stderr)
        self.assertIn('hashes recorded on ubuntu-latest', result.stdout)
        self.assertIn('libfreemkv=abc1234', (temp / 'hashes-ubuntu-latest.txt').read_text())


if __name__ == '__main__':
    unittest.main()
