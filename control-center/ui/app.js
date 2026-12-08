// sarvadrishti Control Center UI. Sirf dikhata hai; commands backend ke through runtime ko jaate hain.
// Saara text DOM me textContent se jaata hai (HTML injection ka rasta nahi).
'use strict';
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
function h(tag, attrs, ...kids) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (k === 'class') e.className = v; else if (k.startsWith('on')) e.addEventListener(k.slice(2), v); else e.setAttribute(k, v);
  }
  for (const k of kids.flat()) if (k != null) e.append(k.nodeType ? k : document.createTextNode(String(k)));
  return e;
}
const fmtBytes = (n) => n == null ? '–' : n < 1024 ? n + ' B' : n < 1 << 20 ? (n / 1024).toFixed(1) + ' KB' : n < 2 ** 30 ? (n / 2 ** 20).toFixed(1) + ' MB' : (n / 2 ** 30).toFixed(2) + ' GB';
const fmtMs = (ms) => ms < 1000 ? ms + ' ms' : (ms / 1000).toFixed(1) + ' s';
const fmtUs = (us) => us < 1000 ? us + ' µs' : us < 1e6 ? (us / 1000).toFixed(1) + ' ms' : (us / 1e6).toFixed(2) + ' s';
const PKG_RE = /^[A-Za-z0-9_]+(\.[A-Za-z0-9_]+)+$/;

// ---------- state ----------
let runs = [];
let current = null;   // run id
let token = null;     // dekhe ja rahe live stream ka token (purane streams ke batches ignore)
let data = fresh();
let dirty = false;

function fresh() {
  return { counters: [], milestones: [], spans: [], open: new Map(), dns: new Map(), conns: [], serial: [], events: [],
    focus: { stats: [], steps: [], last: null }, ended: null, replayDone: false, closed: false, files: new Map(), lines: 0 };
}
const cap = (arr, n) => { if (arr.length > n) arr.splice(0, arr.length - n); };

// ---------- event processing ----------
function process(line) {
  let e; try { e = JSON.parse(line); } catch { return; }
  data.lines++;
  switch (e.kind) {
    case 'counters': data.counters.push(e); cap(data.counters, 600); break;
    case 'milestone': data.milestones.push(e); break;
    case 'span_start': data.open.set(e.step + ':' + e.name, e); break;
    case 'span_end': {
      data.open.delete(e.step + ':' + e.name);
      const detail = ['error', 'package', 'tag', 'ram_bytes', 'strings_ascii', 'strings_utf16', 'dex_headers', 'bytes', 'pcap_packets', 'pcap_total_packets', 'regions_dumped', 'uid', 'connections']
        .filter((k) => e[k] != null).map((k) => k + '=' + e[k]).join('  ');
      data.spans.push({ seq: e.seq, name: e.name, us: e.duration_us, status: e.status, detail, t: e.t_ms });
      if (e.name.startsWith('focus.')) { data.focus.steps.push(e); cap(data.focus.steps, 30); }
      if (e.name === 'focus.start' && data.replayDone) {
        $('fmsg').textContent = e.status === 'ok' ? 'Focus is on.' : 'Focus failed: ' + (e.error || e.status);
        $('fmsg').className = e.status === 'ok' ? 'ok' : 'bad';
      }
      break;
    }
    case 'dns': { const d = e.domain; const x = data.dns.get(d); if (x) x.n++; else data.dns.set(d, { n: 1, t: e.t_ms }); break; }
    case 'serial': data.serial.push(e.text); cap(data.serial, 3000); break;
    case 'focus_stats': data.focus.stats.push(e); data.focus.last = e; cap(data.focus.stats, 120); break;
    case 'focus_conn': data.conns.push(e); cap(data.conns, 500); break;
    case 'focus': data.focus.steps.push(e); cap(data.focus.steps, 30); data.events.push(e); break;
    case 'run_end': data.ended = e; data.events.push(e); break;
    case 'channel': if (e.name === 'replay_end') data.replayDone = true; else data.events.push(e); break;
    case 'touch': break;
    case 'log': break;
    default: data.events.push(e);
  }
  cap(data.events, 400);
  dirty = true;
}

// ---------- runs sidebar ----------
async function loadRuns() {
  try { runs = await invoke('list_runs'); } catch (e) { runs = []; console.error(e); }
  renderRuns();
  if (current && !runs.find((r) => r.id === current)) current = null;
}
function renderRuns() {
  const box = $('runs'); box.replaceChildren();
  if (!runs.length) box.append(h('div', { class: 'muted', style: 'padding:12px' }, 'No runs yet. Press Start phone.'));
  for (const r of runs) {
    const when = r.started_unix_ms ? new Date(r.started_unix_ms).toLocaleString() : r.id;
    box.append(h('button', { class: 'run' + (r.id === current ? ' on' : ''), role: 'listitem', onclick: () => selectRun(r.id) },
      h('div', { class: 'id' }, h('span', { class: 'dot' + (r.live ? ' live' : '') }), r.id),
      h('div', { class: 'meta' }, (r.live ? 'live · ' : 'saved · ') + when)));
  }
}
async function selectRun(id) {
  current = id; token = null; data = fresh(); dirty = true; renderRuns(); render();
  const r = runs.find((x) => x.id === id);
  const del = $('delrun'); del.hidden = !r || r.live; del.textContent = 'Delete run'; delete del.dataset.sure;
  $('title').textContent = id;
  $('sub').textContent = r && r.args.length ? r.args.slice(0, 6).join(' ') : '';
  setStatus(r && r.live ? 'connecting…' : 'saved run', r && r.live ? '' : 'bad');
  try {
    if (r && r.live) {
      const t = await invoke('watch_run', { run: id });
      if (current === id) token = t;
    } else {
      const text = await invoke('read_run_file', { run: id, name: 'events.jsonl', maxBytes: 8 << 20 });
      for (const l of text.split('\n')) if (l) process(l);
      data.replayDone = true; data.closed = true;
      setStatus('saved run', '');
    }
  } catch (e) { setStatus(String(e), 'bad'); }
}
function setStatus(t, cls) { const s = $('status'); s.textContent = t; s.className = 'pill ' + (cls || ''); }

listen('sarvadrishti-lines', (ev) => {
  const { run, lines, token: t } = ev.payload;
  if (run !== current || token === null || t !== token) return;
  for (const l of lines) process(l);
  setStatus('live', 'live');
});
listen('sarvadrishti-closed', (ev) => {
  if (ev.payload.run !== current || ev.payload.token !== token) return;
  data.closed = true; setStatus(data.ended ? 'run ended' : 'connection closed', data.ended ? '' : 'bad'); dirty = true;
});

// ---------- rendering ----------
let tab = 'live';
for (const b of document.querySelectorAll('#tabs button')) b.addEventListener('click', () => {
  tab = b.dataset.tab;
  document.querySelectorAll('#tabs button').forEach((x) => x.classList.toggle('on', x === b));
  document.querySelectorAll('.tab').forEach((x) => x.classList.toggle('on', x.id === 'tab-' + tab));
  dirty = true; render();
});

function spark(canvas, values, max) {
  const dpr = window.devicePixelRatio || 1, w = canvas.clientWidth, hh = canvas.clientHeight;
  if (!w || !hh) return;
  canvas.width = w * dpr; canvas.height = hh * dpr;
  const c = canvas.getContext('2d'); c.scale(dpr, dpr); c.clearRect(0, 0, w, hh);
  if (values.length < 2) return;
  const m = max || Math.max(1e-9, ...values) * 1.1;
  c.strokeStyle = getComputedStyle(document.documentElement).getPropertyValue('--spark'); c.lineWidth = 1.6; c.beginPath();
  values.forEach((v, i) => { const x = (i / (values.length - 1)) * (w - 2) + 1, y = hh - 2 - (v / m) * (hh - 4); i ? c.lineTo(x, y) : c.moveTo(x, y); });
  c.stroke();
}
// cumulative counter ka per-second rate (pichle sample se).
function rates(key) {
  const out = []; const cs = data.counters;
  for (let i = 1; i < cs.length; i++) { const dt = (cs[i].t_ms - cs[i - 1].t_ms) / 1000; const a = sumKeys(cs[i], key), b = sumKeys(cs[i - 1], key); out.push(dt > 0 ? Math.max(0, (a - b) / dt) : 0); }
  return out;
}
function sumKeys(c, re) { let s = 0; for (const [k, v] of Object.entries(c)) if (re.test(k) && typeof v === 'number') s += v; return s; }

function card(k, v, unit, series, max) {
  const cv = h('canvas');
  const el = h('div', { class: 'card' }, h('div', { class: 'k' }, k), h('div', { class: 'v' }, v, h('span', { class: 'u' }, unit || '')), cv);
  queueMicrotask(() => spark(cv, series || [], max));
  return el;
}

function renderLive() {
  const cs = data.counters, last = cs[cs.length - 1];
  const cards = $('cards'); cards.replaceChildren();
  if (!last) { cards.append(h('div', { class: 'muted' }, current ? 'Waiting for the first counters (one per second)…' : '')); return; }
  const num = (v, d = 1) => (v == null ? '–' : Number(v).toFixed(d));
  cards.append(
    card('Host CPU (sarvadrishti)', num(last.host_cpu_pct), '% of 1 core', cs.map((c) => c.host_cpu_pct || 0)),
    card('Host memory (sarvadrishti)', num((last.host_working_set || 0) / 2 ** 20, 0), 'MB', cs.map((c) => (c.host_working_set || 0) / 2 ** 20)),
    card('VM exits', num(sumKeys(last, /^exit_.*_per_s$/), 0), '/s', cs.map((c) => sumKeys(c, /^exit_.*_per_s$/))),
    card('Disk read', fmtBytes(rates(/^disk\d+_read$/).at(-1) || 0), '/s', rates(/^disk\d+_read$/)),
    card('Disk write', fmtBytes(rates(/^disk\d+_written$/).at(-1) || 0), '/s', rates(/^disk\d+_written$/)),
    card('Network out', fmtBytes(rates(/^net_out$/).at(-1) || 0), '/s', rates(/^net_out$/)),
    card('Network in', fmtBytes(rates(/^net_in$/).at(-1) || 0), '/s', rates(/^net_in$/)),
    card('GPU submits', num(rates(/^gpu_submits$/).at(-1) || 0, 0), '/s', rates(/^gpu_submits$/)),
    card('GPU errors', String(last.gpu_errors ?? 0), '', null),
    card('Serial bytes', fmtBytes(last.serial_bytes), '', null),
  );
  for (const k of Object.keys(last).filter((k) => /^vcpu\d+_runs$/.test(k))) cards.append(card(k.replace('_runs', '') + ' runs', String(last[k]), '', null));
  // exit kinds
  const ex = $('exits'); ex.replaceChildren();
  const kinds = Object.entries(last).filter(([k]) => /^exit_.*_per_s$/.test(k)).map(([k, v]) => [k.slice(5, -6).replaceAll('_', ' '), v]).sort((a, b) => b[1] - a[1]);
  const top = Math.max(1, ...kinds.map((x) => x[1]));
  for (const [n, v] of kinds) ex.append(h('div', { class: 'bar' }, h('span', {}, n), h('div', { class: 'track' }, h('i', { style: 'width:' + (v / top * 100) + '%' })), h('span', { class: 'r' }, v.toFixed(0))));
  const dk = $('disks'); dk.replaceChildren();
  const idx = Object.keys(last).filter((k) => /^disk\d+_read$/.test(k)).map((k) => k.match(/\d+/)[0]);
  dk.append(h('table', {}, h('thead', {}, h('tr', {}, ...['Disk', 'Read', 'Written', 'Flushes'].map((x, i) => h('th', { class: i ? 'r' : '' }, x)))),
    h('tbody', {}, ...idx.map((i) => h('tr', {}, h('td', {}, 'disk' + i), h('td', { class: 'r' }, fmtBytes(last['disk' + i + '_read'])), h('td', { class: 'r' }, fmtBytes(last['disk' + i + '_written'])), h('td', { class: 'r' }, last['disk' + i + '_flushes']))))));
}

function renderBoot() {
  const m = $('milestones'); m.replaceChildren();
  const tl = h('div', { class: 'tl' });
  for (const e of data.milestones) tl.append(h('div', { class: 'm' }, h('b', {}, e.name.replaceAll('_', ' ')), h('span', {}, fmtMs(e.t_ms))));
  m.append(data.milestones.length ? tl : h('span', { class: 'muted' }, 'None yet'));
  const tb = document.querySelector('#spans tbody'); tb.replaceChildren();
  for (const s of data.spans.slice(-200)) tb.append(h('tr', {}, h('td', {}, s.name), h('td', { class: 'r' }, fmtUs(s.us)),
    h('td', { class: s.status === 'ok' ? 'ok' : 'bad' }, s.status), h('td', { class: 'muted' }, s.detail)));
  for (const s of data.open.values()) tb.append(h('tr', {}, h('td', {}, s.name), h('td', { class: 'r' }, '…'), h('td', { class: 'warn' }, 'running'), h('td', {}, '')));
}

function renderNet() {
  const last = data.counters.at(-1) || {};
  const rows = [...data.dns.entries()].sort((a, b) => b[1].n - a[1].n);
  $('dnscount').textContent = rows.length ? '(' + rows.length + ' unique)' : '';
  const tb = document.querySelector('#dns tbody'); tb.replaceChildren();
  for (const [d, v] of rows.slice(0, 300)) tb.append(h('tr', {}, h('td', {}, d), h('td', { class: 'r' }, v.n), h('td', { class: 'r' }, fmtMs(v.t))));
  const cb = document.querySelector('#conns tbody'); cb.replaceChildren();
  for (const e of data.conns.slice(-200).reverse()) cb.append(h('tr', {}, h('td', {}, e.proto), h('td', {}, e.local_port), h('td', {}, e.remote), h('td', { class: 'r' }, fmtMs(e.t_ms))));
  const t = $('nettotals'); t.replaceChildren();
  const kv = [['Sent', fmtBytes(last.net_out)], ['Received', fmtBytes(last.net_in)], ['TCP opened', last.tcp_opened], ['UDP flows', last.udp_flows], ['Blocked', last.net_blocked]];
  for (const [k, v] of kv) t.append(h('span', {}, k), h('span', {}, v ?? '–'));
}

function renderSerial() {
  const el = $('serial'); const near = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  el.textContent = data.serial.join('\n'); if (near) el.scrollTop = el.scrollHeight;
}
function renderEvents() {
  const el = $('events'); const near = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  el.textContent = data.events.map((e) => `${(e.t_ms / 1000).toFixed(2).padStart(8)}s  ${e.kind}/${e.name}  ` + Object.entries(e).filter(([k]) => !['run', 'seq', 't_ms', 'wall_ms', 'kind', 'name', 'file', 'line', 'thread'].includes(k)).map(([k, v]) => k + '=' + v).join(' ')).join('\n');
  if (near) el.scrollTop = el.scrollHeight;
}

function renderFocus() {
  const l = data.focus.last, t = $('fnow'); t.replaceChildren();
  if (l) {
    for (const [k, v] of [['App', l.package], ['Processes', l.pids], ['Memory (RSS)', fmtBytes(l.rss_kb * 1024)], ['CPU', l.cpu_pct == null ? '–' : l.cpu_pct + ' % of 1 core'], ['Connections', l.connections]]) t.append(h('span', {}, k), h('span', {}, v));
  } else t.append(h('span', { class: 'muted' }, 'Not focused'), h('span', {}));
  spark($('fspark'), data.focus.stats.map((s) => s.rss_kb || 0));
  const st = $('fsteps'); st.replaceChildren();
  for (const e of data.focus.steps.slice(-12).reverse()) {
    const ok = e.status ? e.status === 'ok' : e.kind !== 'error';
    st.append(h('div', {}, h('span', { class: 'chip' }, fmtMs(e.t_ms)), h('b', { class: ok ? '' : 'bad' }, e.name), ' ', h('span', { class: 'muted' },
      ['status', 'package', 'error', 'connections', 'pcap_packets', 'pcap_total_packets', 'regions_dumped', 'bytes'].filter((k) => e[k] != null).map((k) => k + '=' + e[k]).join(' '))));
  }
  if (!data.focus.steps.length) st.append(h('span', { class: 'muted' }, 'No focus activity yet'));
  const live = !!current && !data.closed && runs.find((r) => r.id === current)?.live;
  for (const id of ['f-focus', 'f-off', 'f-dump', 'f-apk', 'v-dump', 'v-ping']) $(id).disabled = !live;
}

function renderFiles() {
  const r = runs.find((x) => x.id === current); const box = $('files'); box.replaceChildren();
  if (!r) return;
  for (const f of r.files) {
    const text = /\.(txt|json|jsonl)$/.test(f.name);
    box.append(h('div', { class: 'file' + (text ? ' can' : ''), onclick: text ? () => preview(f.name) : null }, h('span', {}, f.name), h('span', { class: 'muted' }, f.name === 'live.sock' ? 'socket' : fmtBytes(f.bytes))));
  }
}
async function preview(name) {
  $('ptitle').textContent = name;
  try { $('preview').textContent = await invoke('read_run_file', { run: current, name, maxBytes: 200000 }); } catch (e) { $('preview').textContent = String(e); }
}

function render() {
  if (!dirty) return; dirty = false;
  const fn = { live: renderLive, boot: renderBoot, net: renderNet, serial: renderSerial, focus: renderFocus, files: renderFiles, events: renderEvents }[tab];
  fn && fn();
  if (current) {
    const l = data.counters.at(-1);
    if (l) $('sub').textContent = `${(l.t_ms / 1000).toFixed(0)} s running · ${data.lines.toLocaleString()} events recorded`;
  }
}
setInterval(render, 500);

// ---------- commands ----------
async function cmd(line, msg) {
  if (!current) return;
  $('fmsg').textContent = msg || '';
  try { await invoke('send_command', { run: current, line }); } catch (e) { $('fmsg').textContent = 'Failed: ' + e; $('fmsg').className = 'bad'; return; }
  $('fmsg').className = 'muted';
}
$('f-focus').addEventListener('click', () => {
  const p = $('pkg').value.trim();
  if (!PKG_RE.test(p)) { $('fmsg').textContent = 'Enter a package name like com.example.app'; $('fmsg').className = 'bad'; return; }
  cmd('focus ' + p, 'Focusing ' + p + ' (takes ~10 s: closes other apps, sets the firewall, opens the app)…');
});
$('f-off').addEventListener('click', () => cmd('unfocus', 'Turning focus off, writing the app-only pcap…'));
$('f-dump').addEventListener('click', () => cmd('focus-dump', 'Dumping the focused app\'s memory (see Steps)…'));
$('f-apk').addEventListener('click', () => {
  const p = $('apk').value.trim().replace(/^"|"$/g, '');
  if (!/\.apk$/i.test(p)) { $('fmsg').textContent = 'Enter the full path of an .apk file'; $('fmsg').className = 'bad'; return; }
  cmd('focus-apk ' + p, 'Installing and focusing…');
});
$('v-dump').addEventListener('click', () => cmd('dump', 'Dumping all RAM + strings…'));
$('v-ping').addEventListener('click', () => cmd('ping', ''));
$('refresh').addEventListener('click', loadRuns);
// Do click me delete (galti se ek click par kuch na mite).
$('delrun').addEventListener('click', async () => {
  const b = $('delrun');
  if (!b.dataset.sure) { b.dataset.sure = '1'; b.textContent = 'Click again to delete'; return; }
  try {
    await invoke('delete_run', { run: current });
    current = null; data = fresh(); dirty = true; b.hidden = true;
    $('title').textContent = 'No run selected'; $('sub').textContent = ''; setStatus('idle', '');
    await loadRuns(); render();
  } catch (e) { setStatus(String(e), 'bad'); }
});

(async () => {
  $('runsdir').textContent = await invoke('runs_dir').catch(() => '');
  await loadRuns();
  const live = runs.find((r) => r.live) || runs[0];
  if (live) selectRun(live.id);
  setInterval(async () => { await loadRuns(); dirty = true; }, 3000);
})();
