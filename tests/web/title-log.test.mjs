import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

async function harness() {
  let lines = [], close, frame = null;
  const timers = [], log = [{ ts: 1, text: 'one' }];
  const calls = { clear: 0, loads: 0 };
  const term = {
    lines: () => lines, append: l => { lines = lines.concat(l); }, clear: () => { calls.clear++; lines = []; },
    onClose: f => { close = f; }, idle() {}, setInfo() {}, scrollEnd() {}, status() {}, progress() {},
  };
  const context = vm.createContext({ setTimeout: f => timers.push(f) });
  const source = await readFile(new URL('../../src/server/web/assets/console.js', import.meta.url), 'utf8');
  const mod = new vm.SourceTextModule(source, { context });
  const stubs = {
    './ui.js': { api: async () => { calls.loads++; return { lines: [...log] }; }, esc: s => s, terminal: () => term, speed: String, hms: String, toast() {} },
    './bus.js': { subscribe: (_, f) => { frame = f; return () => { frame = null; }; } },
  };
  await mod.link(name => new vm.SyntheticModule(Object.keys(stubs[name]), function () {
    for (const [k, v] of Object.entries(stubs[name])) this.setExport(k, v);
  }, { context }));
  await mod.evaluate();
  const settle = () => new Promise(done => setImmediate(done));
  return { mod: mod.namespace, log, calls, settle, texts: () => lines.map(l => l.text), close: () => close(),
    frame: () => frame, tick: async () => { timers.splice(0).forEach(f => f()); await settle(); } };
}

test('an open title log gets every line, the last one too, and is not redrawn', async () => {
  const h = await harness();
  await h.mod.openTitleLog('Dune');
  const running = { title: 'Dune', job_id: 1, line: '' };
  const clears = h.calls.clear;
  h.log.push({ ts: 2, text: 'two' });
  h.frame()({ running, lines: [{ job: 1 }] });
  await h.settle();
  h.log.push({ ts: 3, text: 'done' });
  h.frame()({ running: null });
  await h.settle();
  assert.deepEqual(h.texts(), ['one', 'two'], 'at most one load a second');
  await h.tick();
  assert.deepEqual(h.texts(), ['one', 'two', 'done']);
  assert.equal(h.calls.clear, clears);
});

test('a title log closed before it loaded listens to nothing', async () => {
  const h = await harness();
  const opening = h.mod.openTitleLog('Dune');
  h.close();
  await opening;
  assert.equal(h.frame(), null);
});
