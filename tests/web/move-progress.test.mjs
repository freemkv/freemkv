import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

async function page(...names) {
  const context = vm.createContext({});
  const source = await readFile(new URL('../../src/server/web/assets/ripper.js', import.meta.url), 'utf8');
  const module = new vm.SourceTextModule(source + '\nexport { ' + names.join(', ') + ' };', { context });
  await module.link(specifier => {
    const imported = specifier === './ui.js'
      ? ['esc', 'escLinks', '$', 'put', 'fill', 'api', 'act', 'toast', 'twoStep', 'terminal', 'modal', 'bytes', 'plural', 'fmtMs', 'lossText', 'ICON']
      : specifier === './bus.js' ? ['subscribe']
      : specifier === './titles.js' ? ['openTitlesDialog', 'driveTitles']
      : ['connections', 'subscribeConnections', 'driveState', 'busyDriveCount'];
    return new vm.SyntheticModule(imported, function () {
      for (const name of imported) this.setExport(name, name === 'esc' ? String : () => {});
    }, { context });
  });
  await module.evaluate();
  return module.namespace;
}

async function render(moves, sys = {}) {
  return (await page('moveHtml')).moveHtml({ _move: moves }, sys);
}

test('completed bytes finalize without stale speed; delivered rows collapse', async () => {
  const html = await render([
    {name: 'Finished episode', phase: 'delivered', progress_pct: 100, speed_mbs: 45},
    {name: 'Source ISO', phase: 'finalizing', progress_pct: 100, speed_mbs: 47, eta: '1:00'},
  ]);
  assert.doesNotMatch(html, /Finished episode|MB\/s|remaining/);
  assert.match(html, /Source ISO/);
  assert.match(html, /Finalizing/);
  assert.match(html, /1 file delivered/);
});

test('blocked transfers never display a live rate', async () => {
  const html = await render([
    {name: 'Failed ISO', phase: 'blocked', progress_pct: 33, speed_mbs: 47},
  ]);
  assert.match(html, /Blocked/);
  assert.doesNotMatch(html, /MB\/s/);
});

test('a held delivery offers Retry rather than dismissing the error', async () => {
  const html = await render([], {move_errors: [{path: '/staging/disc', reason: 'sync failed', retry_held: true}]});
  assert.match(html, /Automatic retries stopped/);
  assert.match(html, />Retry<\/button>/);
  assert.match(html, />Retry all<\/button>/);
  assert.doesNotMatch(html, /Clear all|Clear this error/);
  assert.match(html, /sync failed/);
});

test('a stalled active filesystem call keeps its reason and disables Retry', async () => {
  const html = await render([{name: 'Disc', phase: 'blocked', speed_mbs: 100}], {
    move_errors: [{path: '/stage/job', reason: 'writing destination stalled: /nas/disc.iso', worker_active: true, retry_held: true}],
  });
  assert.match(html, /writing destination stalled: \/nas\/disc.iso/);
  assert.match(html, /Waiting for filesystem — retry unavailable/);
  assert.match(html, /disabled data-clear="move"/);
  assert.doesNotMatch(html, /MB\/s/);
});

async function clearedToast(kind, response) {
  return [...(await page('clearedToast')).clearedToast(kind, response)];
}

test('Retry says a retry was requested only when the server scheduled one', async () => {
  assert.deepEqual(await clearedToast('move', {ok: true, scheduled: true}), ['Delivery retry requested.', 'info']);
  const [text, tone] = await clearedToast('move', {ok: true, scheduled: false});
  assert.doesNotMatch(text, /retry requested/i);
  assert.match(text, /running/);
  assert.equal(tone, 'warn');
  // A peer on an older server does not say; its 200 still means the request was taken.
  assert.deepEqual(await clearedToast('move', {ok: true}), ['Delivery retry requested.', 'info']);
  assert.equal((await clearedToast('mux', {ok: true}))[1], 'info');
});

test('Starting a stopped mux says it starts, not that an error was cleared', async () => {
  assert.match((await clearedToast('mux', {ok: true, started: true}))[0], /start/i);
  assert.match((await clearedToast('mux', {ok: true, started: false}))[0], /Cleared/);
});

async function mux(state, sys = {}) {
  return (await page('muxHtml')).muxHtml(state, sys);
}

test('a running mux has a Stop for its own image, while it reads and while it writes', async () => {
  for (const _mux of [
    {status: 'idle', disc_name: 'Heat', progress_pct: 0},
    {status: 'ripping', disc_name: 'Heat', progress_pct: 40, speed_mbs: 0},
  ]) {
    const html = await mux({_mux, _mux_dir: '/staging/disc-1'});
    assert.match(html, /Heat/, _mux.status);
    assert.match(html, /data-muxstop="\/staging\/disc-1"[^>]*>Stop<\/button>/, _mux.status);
  }
});

test('a waiting image can be stopped, one that is stopped already cannot', async () => {
  const html = await mux({
    _mux_queue: ['Heat (queued)', 'Alien (stopped)'],
    _mux_queue_dirs: ['/staging/disc-1', null],
  });
  const [, heat, alien] = html.split('class="pipe-row"');
  assert.match(heat, /Heat \(queued\).*data-muxstop="\/staging\/disc-1"[^>]*>Stop<\/button>/);
  assert.match(alien, /Alien \(stopped\)/);
  assert.doesNotMatch(alien, /Stop<\/button>/);
});

test('a server that cannot stop its mux shows no Stop', async () => {
  const html = await mux({
    _mux: {status: 'ripping', disc_name: 'Heat', progress_pct: 40},
    _mux_queue: ['Alien (queued)'],
  });
  assert.match(html, /Heat/);
  assert.match(html, /Alien/);
  assert.doesNotMatch(html, /Stop<\/button>/);
});

test('a stopped mux is no error: it offers Start under a warning dot', async () => {
  const row = async (stopped) => mux({}, {mux_errors: [
    {path: '/staging/disc-1', reason: 'why', hint: 'what next', stopped},
  ]});
  const html = await row(true);
  assert.match(html, /dot-warn/);
  assert.doesNotMatch(html, /dot-bad/);
  assert.match(html, /data-clear="mux" data-path="\/staging\/disc-1">Start<\/button>/);
  const failed = await row(false);
  assert.match(failed, /dot-bad/);
  assert.match(failed, />Clear<\/button>/);
});

test('the reply to a Stop is told as it was', async () => {
  const { stoppedToast } = await page('stoppedToast');
  assert.match(stoppedToast({ok: true, stopped: true})[0], /Stopped/);
  assert.match(stoppedToast({ok: true, stopped: false})[0], /ended/);
});
