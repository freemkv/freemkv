import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';

test('ripping again asks first while the finished rip is not in the library', async () => {
  const source = await readFile(new URL('../../src/server/web/assets/ripper.js', import.meta.url), 'utf8');
  const context = vm.createContext({ ACTIVE: [], lossAborted: () => false, discIn: () => true });
  vm.runInContext(source.slice(source.indexOf('function undelivered('), source.indexOf('const DONE_MSG')), context);
  const disc = { status: 'idle', disc_name: 'Dune', job_id: 'Dune_2021' };
  const asks = library => {
    const s = { ...disc, _undelivered: context.undelivered(disc, library) };
    return !!context.actionsFor('sg0', s).find(([label]) => label === 'Rip')[3];
  };
  assert.equal(asks(undefined), false);
  assert.equal(asks({ reviews: [{ dir: 'Other' }], snapshot: { _mux_queue_dirs: [null], _move_queue: [] } }), false);
  assert.equal(asks({ reviews: [{ dir: 'Dune_2021' }] }), true, 'held for review');
  assert.equal(asks({ snapshot: { _mux_queue_dirs: ['/staging/Dune_2021'] } }), true, 'waits for its mux');
  assert.equal(asks({ snapshot: { _mux_dir: 'C:\\staging\\Dune_2021' } }), true, 'is being muxed');
  assert.equal(asks({ snapshot: { _move_queue: ['Dune 2021 (moving)'] } }), true, 'waits for its move');
});
