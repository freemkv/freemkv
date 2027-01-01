import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

async function harness(kind = 'movie', searchApi, queued = 1, savedMedia = { title: 'Old', season: 1 }, linked = ['/tv/<old>.mkv'], stale = false, titlePick = undefined) {
  const source = await readFile(new URL('../../src/server/web/assets/remux.js', import.meta.url), 'utf8');
  const context = vm.createContext({});
  const calls = [], nodes = {}, dialogs = [];
  for (const key of ['results', 'kind', 'search', 'query', 'season', 'disc', 'episode-start', 'exact-movie', 'exact-tv']) nodes[key] = { value: '' };
  nodes.query.value = 'Cast Away'; nodes.season.value = '1';
  let closed = false, refreshed = 0, body = '', closeHook;
  const toasts = [];
  const choice = { title: '<Cast Away>', year: 2000, tmdb_id: 8358, media_type: kind };
  const supplied = {
    esc: value => String(value ?? '').replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;').replaceAll('"', '&quot;'),
    act: async (_button, operation) => operation(),
    api: async (method, url, payload) => {
      calls.push({ method, url, payload });
      if (method === 'POST') return url === '/api/library/queue/add'
        ? { ok: true, queued }
        : { ok: true, queued, saved: { revision: payload.expected_revision + 1, media: payload.media } };
      if (url.startsWith('/api/tmdb/search')) return searchApi ? searchApi(url) : [choice];
      return { saved: savedMedia === null ? null : { revision: 7, media: savedMedia, title_pick: titlePick }, linked, stale };
    },
    modal: options => {
      body = options.body;
      for (const key of ['season', 'disc', 'episode-start']) {
        nodes[key].value = body.match(new RegExp('data-' + key + ' value="([^"]*)"'))?.[1] || '';
      }
      return { el: { querySelector: selector => nodes[selector.slice(6, -1)] },
        onClose: hook => { closeHook = hook; }, close: () => { closed = true; closeHook?.(); } };
    },
    openTitlesDialog: options => { dialogs.push(options); },
    refreshNow: () => { refreshed++; }, toast: (text, kind) => { toasts.push([text, kind]); }, stagedActions: () => 'retained',
  };
  const module = new vm.SourceTextModule(source + '\nexport { changeMatch, actHtml, confirmEpisodes };', { context });
  const imports = new Map([...source.matchAll(/import\s*\{([^}]+)\}\s*from\s*'([^']+)'/g)]
    .map(m => [m[2], m[1].split(',').map(s => s.trim())]));
  await module.link(async specifier => {
    const names = imports.get(specifier);
    return new vm.SyntheticModule(names, function () {
      for (const name of names) this.setExport(name, supplied[name] || (() => {}));
    }, { context });
  });
  await module.evaluate();
  return { ui: module.namespace, nodes, calls, toasts, dialogs, get body() { return body; }, get closed() { return closed; }, get refreshed() { return refreshed; } };
}

for (const kind of ['movie', 'tv']) test(`change match submits explicit ${kind} identity and revision`, async () => {
  const h = await harness(kind);
  await h.ui.changeMatch({ iso: '/iso/<source>.iso', title: 'Old TV', target: '/tv/old.mkv' }, {});
  assert.ok(h.body.includes('&lt;source&gt;'));
  assert.ok(h.body.includes('/tv/&lt;old&gt;.mkv'));
  await h.nodes.search.onclick();
  assert.ok(h.nodes.results.innerHTML.includes('&lt;Cast Away&gt;'));
  assert.ok(!h.nodes.results.innerHTML.includes('<Cast Away>'));
  h.nodes.season.value = '2'; h.nodes.disc.value = '3'; h.nodes['episode-start'].value = '4';
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  const post = h.calls.find(c => c.method === 'POST');
  assert.equal(post.url, '/api/library/match/remux');
  assert.equal(post.payload.expected_revision, 7);
  assert.equal(post.payload.media.kind, kind);
  assert.equal(post.payload.media.season, kind === 'tv' ? 2 : null);
  assert.equal(post.payload.media.disc, kind === 'tv' ? 3 : null);
  assert.equal(post.payload.media.episode_start, kind === 'tv' ? 4 : null);
  assert.deepEqual(Object.keys(post.payload).sort(), ['expected_revision', 'media', 'source']);
  assert.equal(h.calls.some(c => c.url === '/api/library/queue/add'), false);
  assert.equal(h.closed, true);
  assert.equal(h.refreshed, 1);
});

test('saved TV first episode is displayed and submitted without re-entry', async () => {
  const h = await harness('tv', undefined, 1, { title: 'Show', season: 1, disc: 2, episode_start: 4 });
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Show' }, {});
  assert.equal(h.nodes['episode-start'].value, '4');
  assert.ok(h.body.includes('First episode'));
  await h.nodes.search.onclick();
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  assert.equal(h.calls.find(c => c.method === 'POST').payload.media.episode_start, 4);
});

test('older saved TV match without episode override submits explicit null, not a disc-derived offset', async () => {
  const h = await harness('tv', undefined, 1, { title: 'Show', season: 1, disc: 2 });
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Show' }, {});
  assert.equal(h.nodes['episode-start'].value, '');
  await h.nodes.search.onclick();
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  assert.equal(h.calls.find(c => c.method === 'POST').payload.media.episode_start, null);
});

for (const value of ['1', '65535', '']) test(`TV first episode accepts boundary or cleared value ${JSON.stringify(value)}`, async () => {
  const h = await harness('tv', undefined, 1, { title: 'Show', season: 1, episode_start: 4 });
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Show' }, {});
  await h.nodes.search.onclick();
  h.nodes['episode-start'].value = value;
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  assert.equal(h.calls.find(c => c.method === 'POST').payload.media.episode_start, value ? Number(value) : null);
});

test('browser number-input badInput is not mistaken for a cleared override', async () => {
  const h = await harness('tv');
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Show' }, {});
  await h.nodes.search.onclick();
  h.nodes['episode-start'].validity = { badInput: true };
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  assert.equal(h.calls.filter(c => c.method === 'POST').length, 0);
  assert.equal(h.closed, false);
});

test('older TV lookup response cannot override entered first episode', async () => {
  const pending = [];
  const h = await harness('tv', () => new Promise(resolve => pending.push(resolve)));
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Show' }, {});
  const first = h.nodes.search.onclick();
  const second = h.nodes.search.onclick();
  h.nodes['episode-start'].value = '4';
  pending[1]([{ title: 'Correct show', tmdb_id: 2, media_type: 'tv' }]);
  await second;
  pending[0]([{ title: 'Stale show', tmdb_id: 1, media_type: 'tv', episode_start: 2 }]);
  await first;
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  const media = h.calls.find(c => c.method === 'POST').payload.media;
  assert.equal(media.tmdb_id, 2);
  assert.equal(media.episode_start, 4);
});

for (const value of ['0', '-1', '65536', '1.5', 'invalid']) test(`invalid first episode ${value} refuses save`, async () => {
  const h = await harness('tv');
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Show' }, {});
  await h.nodes.search.onclick();
  h.nodes['episode-start'].value = value;
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  assert.equal(h.calls.filter(c => c.method === 'POST').length, 0);
  assert.equal(h.closed, false);
});

test('a saved match is not reported as queued when admission fails', async () => {
  const h = await harness('movie', undefined, 0);
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Old', target: '/old.mkv' }, {});
  await h.nodes.search.onclick();
  const pick = { target: { closest: () => ({ dataset: { pick: '0' } }) } };
  await h.nodes.results.onclick(pick);
  assert.equal(h.closed, true);
  await h.nodes.results.onclick(pick);
  const saves = h.calls.filter(c => c.method === 'POST' && c.url === '/api/library/match/remux');
  assert.deepEqual(saves.map(c => c.payload.expected_revision), [7]);
  assert.deepEqual(h.toasts, [['Match saved, but no remux was queued. Refresh the Library to check its status.', 'info']]);
  assert.ok(!h.toasts.some(([text]) => text.startsWith('Queued remux')));
});

test('the dialog lists the files made from this ISO, or says there are none', async () => {
  const listed = await harness('movie', undefined, 1, undefined, ['/tv/<a>.mkv', '/tv/b.mkv']);
  await listed.ui.changeMatch({ iso: '/iso/source.iso', title: 'Old' }, {});
  assert.ok(listed.body.includes('Made from this ISO (replaced or removed):'));
  assert.ok(listed.body.includes('/tv/&lt;a&gt;.mkv') && listed.body.includes('/tv/b.mkv'));
  assert.ok(!listed.body.includes('checkbox'));
  assert.ok(listed.body.includes('Other MKVs are never changed or removed'));
  const none = await harness('movie', undefined, 1, undefined, []);
  await none.ui.changeMatch({ iso: '/iso/source.iso', title: 'Old' }, {});
  assert.ok(none.body.includes('No existing MKVs are recorded as made from this ISO.'));
});

test('an older search cannot overwrite the newest match results', async () => {
  const pending = [];
  const h = await harness('movie', () => new Promise(resolve => pending.push(resolve)));
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Old' }, {});
  const first = h.nodes.search.onclick();
  h.nodes.query.value = 'Correct movie';
  const second = h.nodes.search.onclick();
  pending[1]([{ title: 'Correct movie', tmdb_id: 2, media_type: 'movie' }]);
  await second;
  pending[0]([{ title: 'Stale movie', tmdb_id: 1, media_type: 'movie' }]);
  await first;
  assert.ok(h.nodes.results.innerHTML.includes('Correct movie'));
  assert.ok(!h.nodes.results.innerHTML.includes('Stale movie'));
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  assert.equal(h.calls.find(c => c.method === 'POST').payload.media.tmdb_id, 2);
});

test('invalid TV season does not save or close the dialog', async () => {
  const h = await harness('tv');
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Old' }, {});
  await h.nodes.search.onclick();
  h.nodes.season.value = '0';
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  assert.equal(h.calls.filter(c => c.method === 'POST').length, 0);
  assert.equal(h.closed, false);
});

test('active and retained jobs do not offer Change match', async () => {
  const h = await harness();
  for (const job of [{ state: 'queued' }, { state: 'running' }, { state: 'failed', staged: '/kept.mkv' }]) {
    assert.ok(!h.ui.actHtml({ kind: 'remux', title: 'Old', job }).includes('data-match'));
  }
  assert.ok(h.ui.actHtml({ kind: 'iso_only', title: 'Old' }).includes('data-match'));
});

test('an ambiguous row with an exact ISO offers correction but not automatic remux', async () => {
  const h = await harness();
  const html = h.ui.actHtml({ kind: 'ambiguous', iso: '/iso/one.iso', title: 'Old episodes' });
  assert.ok(html.includes('data-match'));
  assert.ok(!html.includes('data-remux'));
});

test('a source with no saved match leaves the TV season to the disc labels', async () => {
  const h = await harness('tv', undefined, 1, null);
  await h.ui.changeMatch({ iso: '/iso/SHOW_S3_D1.iso', title: 'Show' }, {});
  assert.equal(h.nodes.season.value, '');
  await h.nodes.search.onclick();
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  const post = h.calls.find(c => c.method === 'POST');
  assert.equal(post.payload.media.season, null);
  assert.equal(post.payload.expected_revision, 0);
});

test('a queue file that cannot be read is not shown as a folder to wait for', async () => {
  const source = await readFile(new URL('../../src/server/web/assets/remux.js', import.meta.url), 'utf8');
  const context = vm.createContext({});
  const module = new vm.SourceTextModule(source + '\nexport { holdLines };', { context });
  await module.link(async specifier => {
    const names = [...source.matchAll(/import\s*\{([^}]+)\}\s*from\s*'([^']+)'/g)]
      .find(m => m[2] === specifier)[1].split(',').map(s => s.trim());
    return new vm.SyntheticModule(names, function () {
      for (const name of names) this.setExport(name, name === 'esc' ? String : name === 'plural' ? (n, w) => n + ' ' + w + 's' : () => {});
    }, { context });
  });
  await module.evaluate();
  const { holdLines } = module.namespace;
  const [title, sub] = holdLines({ role: 'queue file', message: 'q.json cannot be read.', hint: 'Nothing runs until it can.' }, 0);
  assert.equal(title, 'Queue held');
  assert.equal(sub, 'q.json cannot be read. Nothing runs until it can.');
  assert.ok(!sub.includes('folder answers'));
  assert.equal(holdLines({ role: 'output', message: 'Gone.' }, 2)[0], 'Waiting for the output folder');
});

test('a match saved for an earlier disc at the path fills nothing but its revision', async () => {
  const h = await harness('tv', undefined, 1, { title: 'Old Show', season: 2, disc: 1, episode_start: 5 }, [], true);
  await h.ui.changeMatch({ iso: '/iso/Show.iso', title: 'New Disc', target: '/tv/x.mkv' }, {});
  assert.equal(h.nodes.season.value, '');
  assert.equal(h.nodes.disc.value, '');
  assert.equal(h.nodes['episode-start'].value, '');
  assert.ok(h.body.includes('value="New Disc"'), 'searches by the row, not the old match');
  await h.nodes.search.onclick();
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  const post = h.calls.find(c => c.method === 'POST');
  assert.equal(post.payload.expected_revision, 7);
  assert.equal(post.payload.media.season, null);
});

// An exact name with no TMDB entry: the typed title (a trailing "(YYYY)" is the year), the
// chosen kind, tmdb_id 0, and TV numbers only for TV.
for (const kind of ['movie', 'tv']) test(`an exact name remuxes as ${kind} without a TMDB entry`, async () => {
  const h = await harness(kind);
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Old' }, {});
  h.nodes.query.value = 'Samurai Champloo (2004)';
  h.nodes.season.value = '1'; h.nodes.disc.value = '2';
  await h.nodes['exact-' + kind].onclick();
  const post = h.calls.find(c => c.method === 'POST');
  assert.deepEqual(JSON.parse(JSON.stringify(post.payload.media)), {
    title: 'Samurai Champloo', year: 2004, tmdb_id: 0, kind,
    season: kind === 'tv' ? 1 : null, disc: kind === 'tv' ? 2 : null, episode_start: null,
  });
  assert.equal(h.calls.some(c => c.url.startsWith('/api/tmdb/search')), false);
});

test('an exact name needs a name', async () => {
  const h = await harness('tv');
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Old' }, {});
  h.nodes.query.value = '  ';
  await h.nodes['exact-tv'].onclick();
  assert.equal(h.calls.filter(c => c.method === 'POST').length, 0);
  assert.deepEqual(h.toasts, [['Type a name first', 'info']]);
});

const held = (failure, extra = {}) => ({ kind: 'remux', iso: '/iso/show.iso', title: 'Show', target: '/tv/show.mkv',
  result: { outcome: 'failed', code: null, message: '', ...failure }, ...extra });

test('a remux held for its episodes offers Confirm episodes in place of Retry', async () => {
  const h = await harness();
  for (const row of [held({ code: 9086 }), held({ message: 'E9086 This disc does not list its episodes' }),
    held({ code: 1 }, { job: { state: 'failed', failure: { code: 9086, message: '' } } })]) {
    const html = h.ui.actHtml(row);
    assert.match(html, /data-episodes>Confirm episodes</);
    assert.match(html, /data-match>Change match</);
    assert.doesNotMatch(html, /data-remux/);
  }
  for (const row of [held({ code: 4001, message: 'E4001 the share is gone' }), held({ code: 9086 }, { iso: null }),
    held({ message: 'see E90861' }), { ...held({ code: 9086 }), result: { outcome: 'done' } }]) {
    assert.doesNotMatch(h.ui.actHtml(row), /data-episodes/);
  }
});

test('Confirm episodes saves the ticks and the numbers on the match and requeues it', async () => {
  const h = await harness();
  h.ui.confirmEpisodes({ iso: '/iso/<show>.iso', title: 'Row title' });
  const d = h.dialogs[0];
  assert.equal(d.heading, 'Confirm episodes · Row title');
  assert.equal(d.numbers, true);
  assert.equal(d.canClear, false);
  assert.equal(d.rename, 'Change match');
  await d.load();
  assert.equal(h.calls[0].url, '/api/library/titles?source=' + encodeURIComponent('/iso/<show>.iso'));
  const ids = [{ playlist: '00002' }, { playlist: '00001' }];
  await d.save({ revision: 3, show: 'Show', year: 2004, tmdb_id: 42, kind: 'tv' }, ids, { season: 2, disc: 1, episode_start: 5 });
  const post = h.calls[1];
  assert.equal(post.url, '/api/library/match/remux');
  assert.deepEqual(JSON.parse(JSON.stringify(post.payload)), { source: '/iso/<show>.iso', expected_revision: 3,
    media: { title: 'Show', year: 2004, tmdb_id: 42, kind: 'tv', season: 2, disc: 1, episode_start: 5 }, title_pick: ids });
  d.onSaved();
  assert.equal(h.refreshed, 1);
  // A first save (no match yet, revision 0) falls back to the row's title; a movie sends no TV numbers.
  await d.save({ kind: 'movie' }, [ids[0]], { season: 2, disc: 1, episode_start: 5 });
  assert.deepEqual(JSON.parse(JSON.stringify(h.calls[2].payload.media)),
    { title: 'Row title', year: 0, tmdb_id: 0, kind: 'movie', season: null, disc: null, episode_start: null });
  assert.equal(h.calls[2].payload.expected_revision, 0);
});

// Change match keeps the confirmed episodes while the new match stays TV and they still suit it.
const pick = [{ playlist: '00003' }, { playlist: '00001' }];
for (const [name, savedKind, kind, savedPick, episode, stale, kept] of [
  ['TV to TV keeps the set', 'tv', 'tv', pick, '', false, true],
  ['TV to movie drops it', 'tv', 'movie', pick, '', false, false],
  ['a movie match had no episodes to keep', 'movie', 'tv', pick, '', false, false],
  ['one episode without its First episode drops it', 'tv', 'tv', pick.slice(0, 1), '', false, false],
  ['one episode with its First episode keeps it', 'tv', 'tv', pick.slice(0, 1), '3', false, true],
  ['a match for an earlier disc at the path keeps nothing', 'tv', 'tv', pick, '', true, false],
  ['no saved pick sends none', 'tv', 'tv', undefined, '', false, false],
]) test(`change match: ${name}`, async () => {
  const h = await harness(kind, undefined, 1, { title: 'Show', kind: savedKind, season: 1 }, [], stale, savedPick);
  await h.ui.changeMatch({ iso: '/iso/source.iso', title: 'Show' }, {});
  h.nodes['episode-start'].value = episode;
  await h.nodes.search.onclick();
  await h.nodes.results.onclick({ target: { closest: () => ({ dataset: { pick: '0' } }) } });
  const post = h.calls.find(c => c.method === 'POST');
  if (kept) assert.deepEqual(JSON.parse(JSON.stringify(post.payload.title_pick)), savedPick);
  else assert.equal('title_pick' in post.payload, false);
});

test('a remux refused for its loss offers a Retry that says so', async () => {
  const h = await harness();
  const row = held({ code: null }, { mkv: '/tv/show.mkv', job: { state: 'failed', loss: { '/tv/show.mkv': '4 KB lost' } } });
  assert.match(h.ui.actHtml(row), /data-remux data-lossy title="4 KB lost">Retry anyway</);
  assert.doesNotMatch(h.ui.actHtml({ ...row, job: { state: 'failed' } }), /data-lossy/);
});
