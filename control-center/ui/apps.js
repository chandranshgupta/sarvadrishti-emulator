// Apps screen, phone start/stop aur view switching. `$`, `h`, `invoke`, `listen` app.js se.
'use strict';

let phone = { running: false, booted: false };
let apps = [];
let appsFor = null; // kis boot ke liye list le chuke (null = abhi lo)
let busy = false;

try { apps = JSON.parse(localStorage.getItem('sarvadrishti.apps') || '[]'); } catch { apps = []; }

// Theme: Sarvadrishti ki tarah dark default; user ki pasand yaad rahe. Logo theme ke saath badalta hai.
function applyTheme(t) {
  document.documentElement.dataset.theme = t;
  document.querySelectorAll('.brandlogo').forEach((i) => { i.src = t === 'dark' ? 'brand/logo-dark.png' : 'brand/logo-color.png'; });
  $('themeico').className = 'ico ' + (t === 'dark' ? 'i-sun' : 'i-moon');
  try { localStorage.setItem('sarvadrishti.theme', t); } catch { /* optional */ }
  dirty = true;
}
let theme = 'dark';
try { theme = localStorage.getItem('sarvadrishti.theme') || 'dark'; } catch { /* optional */ }
applyTheme(theme);
$('themebtn').addEventListener('click', () => { theme = theme === 'dark' ? 'light' : 'dark'; applyTheme(theme); });

function showView(name) {
  $('search').parentElement.style.visibility = name === 'apps' ? '' : 'hidden';
  document.querySelectorAll('.nav').forEach((b) => b.classList.toggle('on', b.dataset.view === name));
  document.querySelectorAll('.view').forEach((v) => v.classList.toggle('on', v.id === 'view-' + name));
  if (name === 'monitor') { dirty = true; render(); }
  if (name === 'settings' && window.openSettings) window.openSettings();
}
document.querySelectorAll('.nav').forEach((b) => b.addEventListener('click', () => showView(b.dataset.view)));

function say(text, bad) { const m = $('appmsg'); m.textContent = text || ''; m.className = bad ? 'bad' : 'muted'; }

// ---------- phone ----------
function paintPhone() {
  const state = phone.booted ? 'Phone on' : phone.running ? 'Starting…' : 'Phone off';
  $('pstate').textContent = state;
  $('ppill').className = 'phonepill' + (phone.booted ? ' on' : phone.running ? ' starting' : '');
  const b = $('pbtn');
  b.textContent = phone.running ? 'Stop phone' : 'Start phone';
  b.className = phone.running ? '' : 'primary';
  b.disabled = false;
}
let polling = false;
async function pollPhone() {
  if (polling) return;
  polling = true;
  try {
    phone = await invoke('phone_status');
    paintPhone();
    if (phone.booted && appsFor === null) await loadApps();
    if (!phone.running) appsFor = null;
  } catch (e) { $('pstate').textContent = 'Unavailable'; $('pmsg').textContent = String(e); }
  polling = false;
}
$('pbtn').addEventListener('click', async () => {
  $('pbtn').disabled = true; $('pmsg').textContent = '';
  try {
    await invoke(phone.running ? 'phone_stop' : 'phone_start');
    if (!phone.running) phone = { running: true, booted: false };
    paintPhone();
  } catch (e) { $('pmsg').textContent = String(e); $('pbtn').disabled = false; }
});

// ---------- apps ----------
async function loadApps() {
  appsFor = 'loading';
  say('Reading apps from the phone…');
  try {
    apps = await invoke('list_apps');
    appsFor = 'done';
    try { localStorage.setItem('sarvadrishti.apps', JSON.stringify(apps)); } catch { /* cache optional */ }
    say('');
  } catch (e) { appsFor = null; say(String(e), true); }
  paintApps();
}

function paintApps() {
  const q = $('search').value.trim().toLowerCase(), sys = $('showsys').checked;
  const shown = apps.filter((a) => (sys || !a.system) && (a.label.toLowerCase().includes(q) || a.package.includes(q)));
  const grid = $('appgrid'); grid.replaceChildren();
  $('pkglist').replaceChildren(...apps.map((a) => h('option', { value: a.package }, a.label)));
  if (!apps.length) { grid.append(h('div', { class: 'empty' }, 'Start the phone to see your apps here.')); return; }
  for (const a of shown) {
    const act = (label, fn, cls) => h('button', { class: cls || '', onclick: (ev) => { ev.stopPropagation(); fn(ev.currentTarget); } }, label);
    const tile = h('div', { class: 'app', title: a.package + ' · ' + a.version },
      h('button', { class: 'open', onclick: () => doApp('launch', a) }, h('img', { src: a.icon, alt: '', width: 56, height: 56 }), h('span', {}, a.label)),
      h('div', { class: 'acts' },
        act('Focus', () => focusApp(a)),
        act('Shortcut', () => doApp('shortcut', a)),
        a.system ? null : act('Remove', (btn) => {
          if (btn.dataset.sure) { doApp('uninstall', a); return; }
          btn.dataset.sure = '1'; btn.textContent = 'Sure?'; btn.className = 'bad';
          setTimeout(() => { delete btn.dataset.sure; btn.textContent = 'Remove'; btn.className = ''; }, 3000);
        })));
    grid.append(tile);
  }
  if (!shown.length) grid.append(h('div', { class: 'empty' }, 'No app matches.'));
}

async function doApp(action, a) {
  if (busy) return;
  busy = true;
  const doing = { launch: 'Opening ', shortcut: 'Creating a desktop shortcut for ', uninstall: 'Removing ' }[action];
  say(doing + a.label + '…' + (phone.booted ? '' : ' (starting the phone first, about a minute)'));
  try {
    const out = await invoke('app_action', { action, package: a.package });
    say(action === 'shortcut' ? 'Shortcut on your desktop: ' + out : action === 'uninstall' ? a.label + ' removed.' : '');
    if (action === 'uninstall') await loadApps();
  } catch (e) { say(String(e), true); }
  busy = false;
}

async function focusApp(a) {
  await loadRuns();
  const live = runs.find((r) => r.live);
  if (!live) { say('Start the phone first, then press Focus.', true); return; }
  try {
    if (current !== live.id) await selectRun(live.id);
    await invoke('send_command', { run: live.id, line: 'focus ' + a.package });
    showView('monitor');
    document.querySelector('#tabs button[data-tab="focus"]').click();
    $('pkg').value = a.package;
    $('fmsg').textContent = 'Focusing ' + a.label + ' (waits for Android to settle after boot)…';
  } catch (e) { say(String(e), true); }
}

async function installApk(path) {
  const p = (path || '').trim().replace(/^"|"$/g, '');
  if (!/\.apk$/i.test(p)) { say('That is not an .apk file.', true); return; }
  if (busy) return;
  busy = true;
  say('Installing ' + p.split(/[\\/]/).pop() + '…' + (phone.booted ? '' : ' (starting the phone first)'));
  try {
    await invoke('open_apk', { path: p });
    say('Installed and opened.');
    $('apkpath').value = '';
    appsFor = null;
  } catch (e) { say(String(e), true); }
  busy = false;
}

$('apkbtn').addEventListener('click', () => installApk($('apkpath').value));
$('apkpath').addEventListener('keydown', (e) => { if (e.key === 'Enter') installApk($('apkpath').value); });
$('search').addEventListener('input', paintApps);
$('showsys').addEventListener('change', paintApps);
$('apps-refresh').addEventListener('click', () => (phone.booted ? loadApps() : say('Start the phone to refresh the list.', true)));
listen('tauri://drag-enter', () => { $('dropzone').hidden = false; });
listen('tauri://drag-leave', () => { $('dropzone').hidden = true; });
listen('tauri://drag-drop', (ev) => {
  $('dropzone').hidden = true;
  const apk = (ev.payload.paths || []).find((p) => /\.apk$/i.test(p));
  showView('apps');
  if (apk) installApk(apk); else say('Drop an .apk file.', true);
});

paintApps();
pollPhone();
setInterval(pollPhone, 4000);
