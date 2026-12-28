import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

async function render(moves, sys = {}) {
  const context = vm.createContext({});
  const source = await readFile(new URL('../../src/server/web/assets/ripper.js', import.meta.url), 'utf8');
  const module = new vm.SourceTextModule(source + '\nexport { moveHtml };', { context });
  await module.link(specifier => {
    const names = specifier === './ui.js'
      ? ['esc', 'escLinks', '$', 'put', 'fill', 'api', 'act', 'toast', 'twoStep', 'terminal', 'modal', 'bytes', 'plural', 'ICON']
      : specifier === './bus.js' ? ['subscribe']
      : specifier === './titles.js' ? ['openTitlesDialog', 'driveTitles']
      : ['connections', 'subscribeConnections', 'driveState', 'busyDriveCount'];
    return new vm.SyntheticModule(names, function () {
      for (const name of names) this.setExport(name, name === 'esc' ? String : () => {});
    }, { context });
  });
  await module.evaluate();
  return module.namespace.moveHtml({ _move: moves }, sys);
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
  const context = vm.createContext({});
  const source = await readFile(new URL('../../src/server/web/assets/ripper.js', import.meta.url), 'utf8');
  const module = new vm.SourceTextModule(source + '\nexport { clearedToast };', { context });
  await module.link(specifier => {
    const names = specifier === './ui.js'
      ? ['esc', 'escLinks', '$', 'put', 'fill', 'api', 'act', 'toast', 'twoStep', 'terminal', 'modal', 'bytes', 'plural', 'ICON']
      : specifier === './bus.js' ? ['subscribe']
      : specifier === './titles.js' ? ['openTitlesDialog', 'driveTitles']
      : ['connections', 'subscribeConnections', 'driveState', 'busyDriveCount'];
    return new vm.SyntheticModule(names, function () {
      for (const name of names) this.setExport(name, name === 'esc' ? String : () => {});
    }, { context });
  });
  await module.evaluate();
  return [...module.namespace.clearedToast(kind, response)];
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
