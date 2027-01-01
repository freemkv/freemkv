import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

test('a save sends only what was changed, with the choice it is shown for', async () => {
  const source = await readFile(new URL('../../src/server/web/assets/settings.js', import.meta.url), 'utf8');
  const initial = { mode: 'multi', retries: 1, folder: '/a', hooks: [] };
  const context = vm.createContext({
    initial, schema: { fields: [{ key: 'retries', show_if: { key: 'mode', value: 'multi' } }, { key: 'folder' }] },
    collect: () => context.form,
  });
  vm.runInContext(source.slice(source.indexOf('const changes = '), source.indexOf('const dirty = ')) + 'globalThis.changes = changes;', context);
  const saved = form => { context.form = { ...initial, ...form }; return JSON.parse(JSON.stringify(context.changes())); };
  assert.deepEqual(saved({}), {});
  assert.deepEqual(saved({ folder: '/b' }), { folder: '/b' });
  assert.deepEqual(saved({ retries: 0 }), { retries: 0, mode: 'multi' });
  assert.deepEqual(saved({ hooks: [{ url: 'x' }] }), { hooks: [{ url: 'x' }] });
});
