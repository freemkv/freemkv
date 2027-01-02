"""qa.yml wiring of the media gate (design v4 §3.2, §10.1 group S) and its media_gate commands."""

import base64
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

sys.path.insert(0, str(Path(__file__).parent))
import media_gate as mg  # noqa: E402
from test_media_gate import Evidence, RUN_ID, RUNNER, SIB_SHA, lock_text  # noqa: E402

ROOT = Path(__file__).parents[1]
QA = ROOT / '.github/workflows/qa.yml'
CI = ROOT / '.github/workflows/ci.yml'
POLICY = mg.load_policy()


def load(path=QA):
    import yaml
    return yaml.safe_load(path.read_text())


def steps_text(job):
    return '\n'.join(json.dumps(s) for s in job.get('steps', []))


@unittest.skipUnless(shutil.which('bash') and shutil.which('sed'), 'bash and sed')
class DependencyInstallerTests(unittest.TestCase):
    def test_github_mirror_list_and_direct_sources_use_https_archive(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            apt = root / 'apt'
            sources = apt / 'sources.list.d'
            sources.mkdir(parents=True)
            mirror = apt / 'apt-mirrors.txt'
            mirror.write_text('http://azure.archive.ubuntu.com/ubuntu\n')
            (sources / 'ubuntu.sources').write_text(
                'URIs: mirror+file:/etc/apt/apt-mirrors.txt\nSuites: noble\n')
            direct = apt / 'sources.list'
            direct.write_text('deb http://azure.archive.ubuntu.com/ubuntu noble main\n')
            commands = root / 'bin'
            commands.mkdir()
            for name, body in {
                'sudo': '#!/usr/bin/env bash\nexec "$@"\n',
                'apt-get': '#!/usr/bin/env bash\nprintf "%s\\n" "$*" >> "$APT_TEST_LOG"\n',
            }.items():
                path = commands / name
                path.write_text(body)
                path.chmod(0o755)
            log = root / 'commands.log'
            env = dict(os.environ, PATH=str(commands) + os.pathsep + os.environ['PATH'],
                       FMKV_APT_CONFIG_DIR=str(apt), APT_TEST_LOG=str(log))
            subprocess.run(['bash', str(ROOT / '.github/scripts/install-linux-deps.sh'),
                            'libgtk-4-dev', 'libadwaita-1-dev'], env=env, check=True)
            self.assertEqual(mirror.read_text(), 'https://archive.ubuntu.com/ubuntu\n')
            self.assertIn('deb https://archive.ubuntu.com/ubuntu noble main', direct.read_text())
            calls = log.read_text().splitlines()
            self.assertEqual(len(calls), 2)
            self.assertIn('Acquire::Retries=2', calls[0])
            self.assertIn('install --no-install-recommends -y libgtk-4-dev libadwaita-1-dev', calls[1])


@unittest.skipUnless(shutil.which('python3'), 'python3')
class StructureTests(unittest.TestCase):
    """Group S."""

    @classmethod
    def setUpClass(cls):
        try:
            cls.qa = load()
        except ImportError:
            raise unittest.SkipTest('PyYAML is not installed')
        cls.jobs = cls.qa['jobs']
        cls.text = QA.read_text()

    def test_rc_tag_only_on_qa_pushes(self):
        self.assertEqual(self.jobs['rc-tag']['if'], "github.event_name == 'push' && github.ref_name == 'qa'")

    def test_ui_dependency_guard_in_the_cli_build(self):
        self.assertIn('The CLI build has no UI dependencies', steps_text(self.jobs['build-cli']))

    def test_discs_run_one_at_a_time_on_our_own_machine(self):
        disc = self.jobs['disc']
        # GitHub's machines only for a trial, which records nothing; else ours, one leg at a time,
        # so that other work on that machine comes in between.
        hosted = 'fromJSON(inputs.trial && inputs.machine && '
        self.assertEqual(disc['strategy']['max-parallel'], '${{ ' + hosted + "'4' || '1') }}")
        self.assertTrue(disc['runs-on'].startswith('${{ ' + hosted))
        ours = json.loads(re.search(r"\|\| format\('(\[.*\])', ", disc['runs-on']).group(1))
        self.assertTrue(set(POLICY['runner_labels']) <= set(ours))
        self.assertIn('dispatch:disk={0}', ours)
        self.assertIn("matrix.disc == 'uhd' && '55G' || '38G'", disc['runs-on'])
        self.assertIn('needs.plan-media.outputs.legs', disc['strategy']['matrix']['disc'])
        self.assertLessEqual(disc['timeout-minutes'], 90)
        # Only the discs must run there; every other job can be sent back by the variable.
        always = {n for n, j in self.jobs.items()
                  if 'self-hosted' in (j.get('runs-on') or '') and 'CI_LINUX_ARM' not in j['runs-on']}
        self.assertEqual(always, {'disc'})
        self.assertNotIn('pull_request', self.qa[True], 'a stranger must never reach that machine')

    def test_a_leg_watches_its_disk_and_reads_a_big_image_in_place(self):
        text = steps_text(self.jobs['disc'])
        for script in ('disk-watch.sh', 'open-disc.sh'):
            with self.subTest(script=script):
                self.assertIn(f'.github/scripts/{script}', text)
                self.assertEqual(mg.classify('freemkv', f'.github/scripts/{script}', POLICY), 'required')
        self.assertIn('--read-only', (ROOT / '.github/scripts/open-disc.sh').read_text())
        get = next(s for s in self.jobs['disc']['steps'] if s.get('name') == 'Get the disc')
        self.assertIn("|| '40M'", get['env']['RCLONE_BWLIMIT'], 'others use that line too')

    def test_leg_uploads_survive_reruns(self):
        for job in ('build-cli', 'disc', 'cli-matrix'):
            for step in self.jobs[job]['steps']:
                if 'upload-artifact' in step.get('uses', ''):
                    with self.subTest(job=job, name=step['with']['name']):
                        self.assertTrue(step['with'].get('overwrite'))

    def test_no_strong_token_on_our_own_machine(self):
        text = steps_text(self.jobs['disc'])
        self.assertNotIn('ORG_DISPATCH_TOKEN', text)
        self.assertNotIn('_WRITE_', text)
        self.assertEqual(self.jobs['disc']['permissions'], {'contents': 'read'})

    def test_only_history_is_written_to_the_store(self):
        for name, job in self.jobs.items():
            with self.subTest(job=name):
                self.assertEqual('FMKV_DISCS_WRITE_KEY' in steps_text(job), name == 'publish-media-history')
        self.assertNotIn('role-to-assume', self.text)

    def test_concurrency_is_per_candidate(self):
        self.assertIn('${{ github.sha }}', self.qa['concurrency']['group'])
        self.assertTrue(self.qa['concurrency']['cancel-in-progress'])

    def test_no_floating_toolchain_or_unlocked_build(self):
        self.assertNotRegex(self.text, r'toolchain: stable|@stable')
        for cmd in re.findall(r'\bcargo (?:build|test|tree)\b[^\n]*', self.text):
            with self.subTest(cmd=cmd):
                self.assertIn('--locked', cmd)

    def test_no_branch_resolved_siblings(self):
        self.assertNotIn('checkout-siblings', self.text)
        text = steps_text(self.jobs['build-cli'])
        self.assertIn('media_gate.py checkout', text)
        self.assertIn('media_gate.py restore', text)
        self.assertIn('plan-media', self.jobs['build-cli']['needs'])

    def test_qa_is_only_the_media_sign_off(self):
        self.assertEqual(set(self.jobs), {
            'plan-media', 'rc-tag', 'rc-image', 'build-cli', 'disc', 'cli-matrix',
            'archive-release-comparison', 'publish-media-history', 'record-media-evidence',
            'media-verdict'})
        sign_off = self.qa[True]['workflow_dispatch']['inputs']['sign_off']
        self.assertEqual((sign_off['type'], sign_off['default']), ('boolean', False))
        plan = next(s for s in self.jobs['plan-media']['steps'] if s.get('id') == 'plan')
        self.assertEqual(plan['env']['SKIP_MEDIA'], '${{ inputs.skip_media || !(inputs.sign_off || inputs.run_media '
                                                    '|| inputs.trial) }}')
        self.assertEqual(self.jobs['cli-matrix']['name'], 'cli-matrix (linux)')
        self.assertNotIn('full_disc_qa.py', self.text)

    def test_a_trial_writes_nothing(self):
        self.assertIn('inputs.trial', self.text)
        plan = next(s for s in self.jobs['plan-media']['steps'] if s.get('id') == 'plan')
        self.assertIn('inputs.trial', plan['env']['RUN_MEDIA'])
        for name in ('archive-release-comparison', 'publish-media-history', 'record-media-evidence'):
            with self.subTest(job=name):
                self.assertIn('inputs.trial != true', self.jobs[name]['if'])
        for name in ('archive-release-comparison', 'record-media-evidence'):
            with self.subTest(job=name):
                self.assertIn("github.ref == 'refs/heads/qa'", self.jobs[name]['if'])
        step = next(s for s in self.jobs['media-verdict']['steps'] if s.get('name') == 'Media verdict')
        self.assertEqual(step['env']['TRIAL'], '${{ inputs.trial }}')
        guard = next(s for s in self.jobs['plan-media']['steps'] if s.get('name') == 'Some of the discs are a trial only')
        self.assertEqual(guard['if'], "(inputs.discs != '' || inputs.machine != '') && !inputs.trial")
        self.assertIn('exit 1', guard['run'])
        self.assertIn('-f sign_off=true', plan['env']['SKIP_REASON'])

    def test_the_cheap_qa_checks_run_in_ci_before_the_merge_and_on_qa(self):
        ci = load(CI)
        self.assertEqual(ci[True]['push']['branches'], ['qa'])
        self.assertEqual(set(ci[True]['pull_request']), {'types'}, 'no branch and no path is left out')
        self.assertLessEqual({'opened', 'synchronize', 'ready_for_review'}, set(ci[True]['pull_request']['types']))
        jobs = ci['jobs']
        for name in ('release-tests', 'windows-build', 'cli-integration', 'gui-gate', 'freemkv-key-drift'):
            with self.subTest(job=name):
                self.assertIn(name, jobs)
                guard = jobs[name].get('if')
                if guard is not None:  # only a draft, and a push of one release version-bump commit, may skip it
                    self.assertIn("': bump version'", guard, 'runs on every other push')
                    self.assertIn('github.event.commits[1] == null', guard, 'a mixed push still runs')
        gate = jobs['gui-gate']
        oses = [i['os'] for i in gate['strategy']['matrix']['include']]
        self.assertEqual(oses, ['linux', 'windows'])
        text = steps_text(gate)
        self.assertIn('tests/gui_gate.py', text)
        self.assertIn('xvfb-run', text)
        self.assertIn('cargo test --release --tests', steps_text(jobs['release-tests']))
        self.assertIn('tests/cli-integration.sh', steps_text(jobs['cli-integration']))
        drift = steps_text(jobs['freemkv-key-drift'])
        self.assertIn('cargo test --test freemkv_keys', drift)
        self.assertIn('FREEMKV_SRC', drift)

    def test_media_jobs_gate_on_the_plan(self):
        for name in ('build-cli', 'disc', 'cli-matrix', 'record-media-evidence'):
            with self.subTest(job=name):
                self.assertIn("needs.plan-media.outputs.run == 'true'", self.jobs[name]['if'])
                self.assertNotIn('inputs.run_media', self.jobs[name]['if'])
        verdict = self.jobs['media-verdict']['if']
        self.assertIn('always()', verdict)
        # A release's own bump commit has no plan; its verdict skips like plan-media does.
        self.assertIn("contains(github.event.head_commit.message, ': bump version')", verdict)
        self.assertIn('github.event.commits[1] == null', verdict)

    def test_only_tag_record_and_history_jobs_write_contents(self):
        writers = {n for n, j in self.jobs.items() if (j.get('permissions') or {}).get('contents') == 'write'}
        self.assertEqual(writers, {'rc-tag', 'record-media-evidence', 'archive-release-comparison'})
        self.assertEqual(self.qa['permissions'], {'contents': 'read'})

    def test_no_single_stream_iso_fetch(self):
        self.assertNotIn('s3api get-object', self.text)
        self.assertNotRegex(self.text, r'aws s3 (cp|sync)')

    def test_harness_comes_from_the_plan(self):
        self.assertNotRegex(self.text, r'ref: [0-9a-f]{40}')
        self.assertIn('${{ needs.plan-media.outputs.harness }}', self.text)

    def test_the_legs_fetch_the_planned_fixture_pins(self):
        self.assertIn('.inputs.externals.fixtures', steps_text(self.jobs['disc']))
        self.assertIn('media-plan/evidence.json', steps_text(self.jobs['disc']))

    def test_third_party_actions_are_pinned(self):
        for use in re.findall(r'uses: ([^\s]+)', self.text):
            if use.startswith(('actions/', './')):
                continue
            with self.subTest(use=use):
                self.assertRegex(use, r'@[0-9a-f]{40}$')


class CanaryWiringTests(unittest.TestCase):
    """Decision 15 in CI: plan-media runs the canary on qa and the plan reads its result."""

    @classmethod
    def setUpClass(cls):
        try:
            cls.plan = load()['jobs']['plan-media']
        except ImportError:
            raise unittest.SkipTest('PyYAML is not installed')
        cls.names = [s.get('name', s.get('uses', '')) for s in cls.plan['steps']]

    def test_canary_step(self):
        step = next(s for s in self.plan['steps'] if s.get('name') == 'Key-service canary')
        self.assertEqual(step['if'], "github.ref == 'refs/heads/qa'",
                         'where the gate runs: the qa branch, never dev, never a tag named qa')
        self.assertTrue(step['continue-on-error'], 'a crash leaves no result, which the plan fails closed on')
        self.assertEqual(step['env']['FMKV_KEY_URL'], '${{ secrets.FMKV_KEY_URL }}')
        self.assertEqual(step['env']['FMKV_KEY_AUTH'], '${{ secrets.FMKV_KEY_AUTH }}')
        self.assertIn('media_canary.py --bucket "$B" --externals externals.json --out canary.json', step['run'])
        self.assertIn('--require-hashes', step['run'])

    def test_a_canary_failure_fails_plan_media(self):
        gate = next(s for s in self.plan['steps'] if s.get('name') == 'Key-service canary verdict')
        self.assertEqual(gate['if'], "steps.plan.outputs.status == 'canary-failed'")
        self.assertIn('exit 1', gate['run'])
        self.assertGreater(self.names.index('Key-service canary verdict'), self.names.index('Plan'))
        upload = next(s for s in self.plan['steps'] if s.get('with', {}).get('name') == 'media-plan')
        self.assertTrue(upload['with']['overwrite'], '"Re-run failed jobs" re-uploads the plan')
        self.assertLess(self.plan['steps'].index(upload), self.names.index('Key-service canary verdict'))

    def test_the_plan_reads_the_canary(self):
        canary = self.names.index('Key-service canary')
        plan = next(s for s in self.plan['steps'] if s.get('name') == 'Plan')
        self.assertIn('--canary canary.json', plan['run'])
        self.assertGreater(self.names.index('Plan'), canary)


class LeakGuardTests(unittest.TestCase):
    """The media gate files must pass the org leak-guard's generic net."""

    # Built from pieces so this file does not itself trip the net it mirrors.
    _TLDS = ['inter' + 'nal', 'lo' + 'cal', 'l' + 'an', 'co' + 'rp', 'inva' + 'lid']
    NET = re.compile('|'.join([r'\b1' + r'0\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}',
                               r'\b17' + r'2\.(1[6-9]|2[0-9]|3[01])\.[0-9]{1,3}\.[0-9]{1,3}',
                               r'\b19' + r'2\.168\.[0-9]{1,3}\.[0-9]{1,3}',
                               '/Us' + 'ers/[A-Za-z0-9._-]+/', '/ho' + 'me/[A-Za-z0-9._-]+/']
                              + [r'\.' + t + r'\b' for t in _TLDS]))

    def test_no_leak_guard_pattern(self):
        files = [p for p in (ROOT / 'tests').glob('*media*') if p.is_file()]
        files += [ROOT / '.github/workflows/qa.yml', ROOT / '.github/scripts/exact-toolchain.sh']
        files += [ROOT / '.github/scripts/open-disc.sh', ROOT / '.github/scripts/disk-watch.sh']
        for path in files:
            with self.subTest(path=path.name):
                self.assertIsNone(self.NET.search(path.read_text(errors='replace')))


class PinTests(unittest.TestCase):
    TIPS = {repo: f'{9 - i:x}' * 40 for i, repo in enumerate(mg.SIBLINGS)}

    def routes(self, branch='dev', qa_head='f' * 40):
        # "Get a commit": ref "Can be a commit SHA, branch name (`heads/BRANCH_NAME`), or tag name
        # (`tags/TAG_NAME`)." Only the heads/ form is served, so a bare name (which a tag could
        # shadow) would 404.
        r = {f'repos/freemkv/{repo}/commits/heads/{branch}': {'sha': SIB_SHA[repo]} for repo in mg.SIBLINGS}
        r['repos/freemkv/freemkv/git/ref/heads/qa'] = {'object': {'sha': qa_head}}
        # What moved qa on from this run's commit, when it did: code.
        r[f'repos/freemkv/freemkv/compare/{SIB_SHA["freemkv"]}...{qa_head}'] = {
            'status': 'ahead', 'files': [{'filename': 'src/main.rs'}]}
        return r

    def test_sibling_tips_on_dev(self):
        routes = self.routes()
        revisions, superseded = mg.pin('refs/heads/dev', SIB_SHA['freemkv'], '', routes.__getitem__)
        self.assertEqual(revisions, SIB_SHA)
        self.assertFalse(superseded)

    def test_superseded_on_qa(self):
        routes = self.routes('qa', qa_head='e' * 40)
        self.assertTrue(mg.pin('refs/heads/qa', SIB_SHA['freemkv'], '', routes.__getitem__)[1])
        routes['repos/freemkv/freemkv/git/ref/heads/qa'] = {'object': {'sha': SIB_SHA['freemkv']}}
        self.assertFalse(mg.pin('refs/heads/qa', SIB_SHA['freemkv'], '', routes.__getitem__)[1])

    def test_a_docs_only_push_to_qa_does_not_supersede(self):
        """Such a push starts no qa run (qa.yml's paths-ignore), so nothing newer tests the candidate."""
        head = 'e' * 40
        compare = f'repos/freemkv/freemkv/compare/{SIB_SHA["freemkv"]}...{head}'
        docs = ['CHANGELOG.md', '.github/release-notes/1.8.13.md', 'fuzz/README.md']
        for status, files, superseded in (
                ('ahead', docs, False), ('ahead', docs + ['src/main.rs'], True),
                ('ahead', ['README.md'], True), ('ahead', ['docs/CHANGELOG.md'], True),
                # No file at all: an edit and its revert, the same tree again.
                ('ahead', [], False), ('diverged', docs, True),
                # GitHub lists at most 300 files: a full list may leave code out.
                ('ahead', [f'.github/release-notes/{n}.md' for n in range(300)], True)):
            routes = self.routes('qa', qa_head=head)
            routes[compare] = {'status': status, 'files': [{'filename': f} for f in files]}
            with self.subTest(status=status, files=files[-1:]):
                self.assertIs(mg.pin('refs/heads/qa', SIB_SHA['freemkv'], '', routes.__getitem__)[1], superseded)

    def test_a_tag_named_qa_is_refused(self):
        """Review 2 item 1: a dispatch on refs/tags/qa has GITHUB_REF_NAME "qa" too."""
        routes = self.routes('qa', qa_head=SIB_SHA['freemkv'])
        for ref in ('refs/tags/qa', 'refs/tags/dev', 'qa', 'refs/heads/main', 'refs/heads/qa/x'):
            with self.subTest(ref=ref):
                with self.assertRaises(ValueError):
                    mg.pin(ref, SIB_SHA['freemkv'], '', routes.__getitem__)

    def test_dispatched_revisions_must_be_on_the_branch(self):
        routes = self.routes()
        for repo in mg.SIBLINGS:
            routes[f'repos/freemkv/{repo}/commits/heads/dev'] = {'sha': self.TIPS[repo]}
            # compare between shas only: no branch/tag name for a tag to shadow.
            routes[f'repos/freemkv/{repo}/compare/{SIB_SHA[repo]}...{self.TIPS[repo]}'] = {'status': 'ahead'}
        self.assertEqual(mg.pin('refs/heads/dev', SIB_SHA['freemkv'], json.dumps(SIB_SHA), routes.__getitem__)[0], SIB_SHA)
        routes[f'repos/freemkv/libfreemkv/compare/{SIB_SHA["libfreemkv"]}...{self.TIPS["libfreemkv"]}'] = {'status': 'diverged'}
        with self.assertRaises(ValueError):
            mg.pin('refs/heads/dev', SIB_SHA['freemkv'], json.dumps(SIB_SHA), routes.__getitem__)
        with self.assertRaises(ValueError):
            mg.pin('refs/heads/dev', 'a' * 40, json.dumps(SIB_SHA), routes.__getitem__)
        with self.assertRaises(ValueError):
            mg.pin('refs/heads/feature-x', SIB_SHA['freemkv'], '', routes.__getitem__)


class ExternalsTests(unittest.TestCase):
    def store(self, **changes):
        def run(cmd, **kw):
            key = cmd[cmd.index('--key') + 1]
            pin = dict(POLICY['fixtures'][key], **changes.get(key, {}))
            out = {'ETag': pin['etag'], 'ContentLength': pin['size']}
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(out), stderr='')
        return run

    def test_the_pins_are_the_policys_once_the_store_holds_them(self):
        pins = mg.read_externals('fixtures', POLICY, 'bucket', run=self.store())
        self.assertEqual(pins, POLICY['fixtures'])
        self.assertEqual(pins['bd.iso']['part_size'], 8388608)

    def test_another_object_in_the_store_is_refused(self):
        for change in ({'etag': '"0"'}, {'size': 1}):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, 'uhd.iso'):
                mg.read_externals('fixtures', POLICY, 'bucket', run=self.store(**{'uhd.iso': change}))

    def test_unreadable_externals_are_recorded_not_fatal(self):
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d)
        out = d / 'ext.json'
        with unittest.mock.patch.object(mg, 'read_externals', side_effect=RuntimeError('AccessDenied')):
            self.assertEqual(mg.main(['externals', '--part', 'fixtures', '--bucket', 'b', '--out', str(out)]), 0)
        self.assertIn('error', json.loads(out.read_text())['fixtures'])


class LegAndRecordTests(unittest.TestCase):
    def test_a_leg_records_the_cli_it_ran(self):
        run = lambda cmd, **kw: subprocess.CompletedProcess(cmd, 0, stdout='rustc 1.98.0\nrelease: 1.98.0\n', stderr='')
        with tempfile.TemporaryDirectory() as d:
            cli = Path(d) / 'freemkv'
            cli.write_bytes(b'the cli')
            build = mg.build_record(cli, mg.MEDIA_TARGET, 'musl-gcc: 13\n', run=run)
            self.assertEqual((build['rustc_release'], build['c_toolchain'], build['binary_sha256']),
                             ('1.98.0', 'musl-gcc: 13', mg.sha256(b'the cli')))
            rec = mg.leg_record('bd', cli, build, {'RUNNER_NAME': RUNNER})
            self.assertEqual((rec['leg'], rec['runner_name'], rec['binary_sha256']), ('bd', RUNNER, build['binary_sha256']))
            cli.write_bytes(b'another cli')
            with self.assertRaisesRegex(ValueError, 'not the one build-cli recorded'):
                mg.leg_record('bd', cli, build, {})

    def setup_record(self):
        e = Evidence(self)
        d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, d)
        plan, legs = d / 'plan', d / 'legs'
        plan.mkdir()
        legs.mkdir()
        ev = dict(e.ev)
        for leg, rec in ev.pop('legs').items():
            (legs / f'leg-{leg}.json').write_text(json.dumps(rec))
        (plan / 'evidence.json').write_text(json.dumps(ev))
        (plan / 'Cargo.lock').write_bytes(e.lock)
        e.jobs = [j for j in e.jobs if j['name'] != 'record-media-evidence']
        posts = []

        def post(endpoint, body):
            posts.append((endpoint, body))
            return {'sha': f's{len(posts)}'}
        env = {'GITHUB_RUN_ID': str(RUN_ID), 'GITHUB_SHA': SIB_SHA['freemkv']}
        return e, plan, legs, env, post, posts

    def test_record_writes_an_orphan_commit_and_annotated_tag(self):
        e, plan, legs, env, post, posts = self.setup_record()
        name, commit = mg.record(plan, legs, POLICY, env, request=e.request, post=post)
        self.assertEqual(name, f'media-evidence/{e.f}/{RUN_ID}')
        kinds = [p[0].rsplit('/', 1)[1] for p in posts]
        self.assertEqual(kinds, ['blobs', 'blobs', 'trees', 'commits', 'tags', 'refs'])
        self.assertEqual(posts[3][1]['parents'], [])
        self.assertEqual(posts[5][1]['ref'], f'refs/tags/{name}')
        written = json.loads(base64.b64decode(posts[0][1]['content']))
        self.assertEqual(set(written['legs']), set(POLICY['discs']))
        self.assertEqual(base64.b64decode(posts[1][1]['content']), e.lock)

    def existing_tag(self, tagger, f='f' * 64, run_id=RUN_ID):
        """A fake API holding refs/tags/media-evidence/<f>/<run_id> written by `tagger`."""
        name = f'media-evidence/{"f" * 64}/{RUN_ID}'
        blob = lambda b: {'content': base64.b64encode(b).decode()}
        routes = {
            f'repos/freemkv/freemkv/git/ref/tags/{name}': {'ref': f'refs/tags/{name}', 'object': {'sha': 't9', 'type': 'tag'}},
            'repos/freemkv/freemkv/git/tags/t9': {'tag': name, 'object': {'sha': 'c9', 'type': 'commit'},
                                                  'tagger': dict(tagger, date='2026-09-20T01:00:00Z')},
            'repos/freemkv/freemkv/git/commits/c9': {'parents': [], 'tree': {'sha': 'tr9'}},
            'repos/freemkv/freemkv/git/trees/tr9': {'tree': [
                {'path': 'evidence.json', 'type': 'blob', 'sha': 'b9', 'size': 1},
                {'path': 'Cargo.lock', 'type': 'blob', 'sha': 'b8', 'size': 1}]},
            'repos/freemkv/freemkv/git/blobs/b9': blob(json.dumps({'fingerprint': f, 'run_id': run_id}).encode()),
            'repos/freemkv/freemkv/git/blobs/b8': blob(b''),
        }
        return routes.__getitem__

    def test_existing_tag_from_an_earlier_attempt_is_success(self):
        calls = []

        def post(endpoint, body):
            calls.append((endpoint, body))
            if endpoint.endswith('/refs'):
                raise subprocess.CalledProcessError(1, 'gh', output='{"message":"Reference already exists"}')
            return {'sha': 'x'}
        name, commit = mg.write_evidence_tag('f' * 64, RUN_ID, b'{}', b'', post=post,
                                             request=self.existing_tag(mg.ACTIONS_BOT))
        self.assertTrue(name.endswith(f'/{RUN_ID}'))
        self.assertEqual(commit, 'c9', 'the standing tag\'s commit is the evidence')

        def post_fail(endpoint, body):
            if endpoint.endswith('/refs'):
                raise subprocess.CalledProcessError(1, 'gh', output='{"message":"Resource not accessible"}')
            return {'sha': 'x'}
        with self.assertRaises(subprocess.CalledProcessError):
            mg.write_evidence_tag('f' * 64, RUN_ID, b'{}', b'', post=post_fail)

    def test_a_forged_tag_squatting_the_name_is_refused(self):
        def post(endpoint, body):
            if endpoint.endswith('/refs'):
                raise subprocess.CalledProcessError(1, 'gh', output='{"message":"Reference already exists"}')
            return {'sha': 'x'}
        person = {'name': 'Someone', 'email': 'someone@users.noreply.github.com'}
        for label, request in (('person', self.existing_tag(person)),
                               ('another F', self.existing_tag(mg.ACTIONS_BOT, f='e' * 64)),
                               ('another run', self.existing_tag(mg.ACTIONS_BOT, run_id=RUN_ID + 1))):
            with self.subTest(label):
                with self.assertRaises(ValueError):
                    mg.write_evidence_tag('f' * 64, RUN_ID, b'{}', b'', post=post, request=request)

    def test_the_writer_names_the_actions_bot_as_tagger(self):
        posts = []

        def post(endpoint, body):
            posts.append((endpoint, body))
            return {'sha': f's{len(posts)}'}
        import datetime
        now = datetime.datetime(2026, 9, 20, 1, 0, tzinfo=datetime.timezone.utc)
        mg.write_evidence_tag('f' * 64, RUN_ID, b'{}', b'', post=post, now=now)
        tag = next(b for e, b in posts if e.endswith('/tags'))
        self.assertEqual(tag['tagger'], dict(mg.ACTIONS_BOT, date='2026-09-20T01:00:00Z'))

    def test_record_refuses_a_run_off_the_qa_branch(self):
        e, plan, legs, env, post, posts = self.setup_record()
        e.run.update(head_branch='dev', event='workflow_dispatch')
        with self.assertRaises(ValueError):
            mg.record(plan, legs, POLICY, env, request=e.request, post=post)
        self.assertEqual(posts, [])

    def test_record_refuses_a_run_on_a_tag_named_qa(self):
        """head_branch "qa" from a tag: the qa branch does not contain the commit, so nothing is written."""
        e, plan, legs, env, post, posts = self.setup_record()
        e.run.update(event='workflow_dispatch', head_branch='qa', status='in_progress', conclusion=None)
        e.qa_compare.update(status='diverged', ahead_by=4)
        with self.assertRaisesRegex(ValueError, 'not on the qa branch'):
            mg.record(plan, legs, POLICY, env, request=e.request, post=post)
        self.assertEqual(posts, [])

    def test_record_runs_inside_its_own_unfinished_run(self):
        e, plan, legs, env, post, posts = self.setup_record()
        e.run.update(status='in_progress', conclusion=None)
        name, _ = mg.record(plan, legs, POLICY, env, request=e.request, post=post)
        self.assertTrue(name.startswith('media-evidence/'))

    def test_job_named_accepts_matrix_suffixes(self):
        jobs = [{'name': 'cli-matrix (linux, x86_64-unknown-linux-musl)'}, {'name': 'cli-matrix (windows)'}]
        self.assertEqual(mg.job_named(jobs, 'cli-matrix (linux)')['name'], jobs[0]['name'])
        self.assertEqual(mg.job_named(jobs, 'cli-matrix (windows)')['name'], 'cli-matrix (windows)')
        self.assertIsNone(mg.job_named([{'name': 'cli-matrix (linuxx)'}], 'cli-matrix (linux)'))

    def test_record_refuses_a_leg_that_does_not_match(self):
        for change in ({'rustc_release': '1.98.2'}, {'runner_name': 'dispatcher-ffffffffffff-1'},
                       {'binary_sha256': 'b' * 64}):
            with self.subTest(change=change):
                e, plan, legs, env, post, posts = self.setup_record()
                path = legs / 'leg-bd.json'
                path.write_text(json.dumps(dict(json.loads(path.read_text()), **change)))
                with self.assertRaises(ValueError):
                    mg.record(plan, legs, POLICY, env, request=e.request, post=post)
                self.assertEqual(posts, [])

    def test_record_refuses_another_candidate(self):
        e, plan, legs, env, post, posts = self.setup_record()
        with self.assertRaises(ValueError):
            mg.record(plan, legs, POLICY, dict(env, GITHUB_SHA='f' * 40), request=e.request, post=post)
        self.assertEqual(posts, [])


class VerdictTests(unittest.TestCase):
    def test_only_qa_transport_failure_can_use_the_discs_as_key_proof(self):
        policy = {'canary': {'probes': [{'fixture': 'uhd.iso'}]}}
        env = {'GITHUB_REF': 'refs/heads/qa', 'RUN_MEDIA': 'true'}
        result = {'ok': False, 'probes': [{'fixture': 'uhd.iso', 'ok': False,
                  'failure_kind': 'transport'}]}
        self.assertTrue(mg.hosted_canary_transport_fallback(policy, result, env))
        self.assertTrue(mg.hosted_canary_transport_fallback(policy, result,
                         dict(env, RUN_MEDIA='false')))
        result['probes'][0]['failure_kind'] = 'key-or-service'
        self.assertFalse(mg.hosted_canary_transport_fallback(policy, result, env))
        result['probes'][0]['failure_kind'] = 'transport'
        self.assertFalse(mg.hosted_canary_transport_fallback(policy, result,
                         dict(env, GITHUB_REF='refs/heads/dev')))

    def test_i1(self):
        ok = {'PLAN_RESULT': 'success'}
        cases = [
            (dict(ok, STATUS='reuse', EVIDENCE_URL='u'), True),
            (dict(ok, STATUS='run', MATRIX='success', RECORD='success', PUBLISH='success'), True),
            (dict(ok, STATUS='run', MATRIX='success', RECORD='success', PUBLISH='failure'), False),
            (dict(ok, STATUS='run', MATRIX='failure', RECORD='skipped'), False),
            (dict(ok, STATUS='run', MATRIX='success', RECORD='failure'), False),
            (dict(ok, STATUS='run', MATRIX='cancelled', RECORD='skipped'), False),
            (dict(ok, STATUS='waived'), False),
            (dict(ok, STATUS='superseded'), False),
            (dict(ok, STATUS='canary-failed'), False),
            ({'PLAN_RESULT': 'failure', 'STATUS': 'canary-failed'}, False),
            ({'PLAN_RESULT': 'failure', 'STATUS': 'reuse'}, False),
            ({'PLAN_RESULT': 'success', 'STATUS': ''}, False),
            (dict(ok, STATUS='run', MATRIX='success', RECORD='skipped', PUBLISH='skipped', TRIAL='true'), True),
            (dict(ok, STATUS='run', MATRIX='failure', TRIAL='true'), False),
            (dict(ok, STATUS='run', MATRIX='success', RECORD='skipped', PUBLISH='skipped', TRIAL='false'), False),
        ]
        for env, green in cases:
            with self.subTest(env=env):
                self.assertEqual(mg.verdict(env)[0], green)

    def test_reason_cannot_issue_workflow_commands(self):
        import io
        import contextlib
        import os
        out = io.StringIO()
        env = {'PLAN_RESULT': 'success', 'STATUS': 'waived', 'REASON': '::add-mask::x ::stop-commands::t'}
        with unittest.mock.patch.dict(os.environ, env, clear=True), contextlib.redirect_stdout(out):
            self.assertEqual(mg.main(['verdict']), 1)
        body = out.getvalue().split('::error', 1)[0]
        self.assertNotIn('::add-mask::', body)
        self.assertNotIn('::stop-commands::', body)

    def test_reuse_says_why(self):
        green, lines = mg.verdict({'PLAN_RESULT': 'success', 'STATUS': 'reuse',
                                   'EVIDENCE_URL': 'https://x/1',
                                   'REASON': 'full-disc not needed: …'})
        self.assertTrue(green)
        self.assertTrue(any('https://x/1' in line for line in lines))


if __name__ == '__main__':
    import unittest.mock  # noqa: F401
    unittest.main()
