// The remux Console: a terminal that follows whichever job is running and
// shows what `freemkv iso://… mkv://…` would print for it. Per-title logs
// open in the same terminal with the finished transcript.

import { api, esc, terminal, speed, hms, toast } from './ui.js';
import { subscribe } from './bus.js';

function statusHtml(r, queued) {
  if (!r) return null;
  const pct = r.pct == null ? '' : '<b>' + r.pct.toFixed(1) + '%</b> · ';
  const rate = r.speed_bps ? speed(r.speed_bps) + ' · ' : '';
  const eta = r.eta_secs != null ? 'ETA ' + hms(r.eta_secs) + ' · ' : '';
  const stall = r.stalled_secs >= 60 ? ' · <b style="color:#fb923c">no progress for ' + hms(r.stalled_secs) + '</b>' : '';
  return '<b>' + esc(r.title) + '</b> · ' + pct + rate + eta + esc(r.phase) + (queued ? ' · ' + queued + ' queued' : '') + stall;
}

function idleText(queue) {
  if (!queue) return 'idle';
  if (queue.paused) return 'queue paused · ' + queue.queued + ' queued';
  return queue.queued ? 'waiting for the next job · ' + queue.queued + ' queued' : 'idle · nothing queued';
}

/** Open the Console. It clears and follows each new job as the queue advances. */
export async function openConsole() {
  const t = terminal({ title: 'freemkv — console' });
  let job = null;
  let seen = 0;
  let queued = 0;
  let queue = null;
  let off = () => {}, closed = false;
  t.onClose(() => { closed = true; off(); });
  const show = (running) => {
    t.status(statusHtml(running, queued), running ? running.pct : 0);
    if (running) {
      t.setTitle('freemkv — ' + running.title);
      t.progress(running.line, running.pct);
      t.idle(null);
    } else {
      t.progress(null);
      t.idle(idleText(queue));
    }
  };
  try {
    const c = await api('GET', '/api/library/console');
    job = c.job;
    if (c.title) t.setTitle('freemkv — ' + c.title);
    seen = c.lines.length ? c.lines[c.lines.length - 1].seq : 0;
    queue = c.queue;
    queued = c.queue ? c.queue.queued : 0;
    t.append(c.lines);
    if (!c.lines.length && !c.running) t.setInfo('No remux has run since the server started.');
    show(c.running);
    t.scrollEnd();
  } catch (e) {
    t.idle('could not load the console: ' + e.message);
  }
  if (closed) return;
  off = subscribe('library', (f) => {
    queued = f.queued;
    queue = { paused: f.paused, queued: f.queued };
    const lines = (f.lines || []).filter(l => l.seq > seen);
    if (lines.length) seen = lines[lines.length - 1].seq;
    for (const l of lines) {
      if (l.job !== job) {
        job = l.job;
        t.clear();
      }
    }
    t.append(lines.filter(l => l.job === job));
    if (f.job_title) t.setTitle('freemkv — ' + f.job_title);
    if (f.running && f.running.job_id !== job) {
      job = f.running.job_id;
      t.clear();
    }
    show(f.running);
  });
}

/** A title's last remux transcript; live when that title is running now. */
export async function openTitleLog(title) {
  const t = terminal({ title: 'freemkv — ' + title + ' (log)' });
  const url = '/api/library/log?title=' + encodeURIComponent(title);
  let off = () => {}, closed = false, loading = false, again = false, live = false;
  t.onClose(() => { closed = true; off(); });
  // Only new lines are added, so a reader who scrolled up stays there.
  const load = async () => {
    const { lines } = await api('GET', url);
    const had = t.lines(), last = had[had.length - 1];
    const at = last ? lines.findLastIndex(l => l.ts === last.ts && l.text === last.text) : -1;
    if (at < 0) t.clear();
    t.append(lines.slice(at + 1));
    t.idle(t.lines().length ? null : 'No remux log for this title yet.');
  };
  // At most once a second; a request in between is met at the end of that second.
  const reload = async () => {
    if (loading) { again = true; return; }
    loading = true;
    await load().catch(() => { /* keep what is shown */ });
    setTimeout(() => { loading = false; if (again && !closed) { again = false; reload(); } }, 1000);
  };
  try {
    await load();
    t.setInfo('<a href="' + url + '&raw=1" target="_blank" style="color:inherit">raw log</a>');
    t.scrollEnd();
  } catch (e) {
    toast('Could not load the log: ' + e.message, 'bad');
    t.idle('could not load the log');
    return;
  }
  if (closed) return;
  off = subscribe('library', (f) => {
    const r = f.running && f.running.title === title ? f.running : null;
    if (r ? (f.lines || []).some(l => l.job === r.job_id) : live) reload();
    live = !!r;
    t.status(statusHtml(r, 0), r && r.pct);
    t.progress(r && r.line, r && r.pct);
  });
}
