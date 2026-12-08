// First-run setup aur Settings screen: ek hi form, dono jagah.
'use strict';

let host = null;      // host-info (PC specs, drives, presets)
let saved = null;     // settings file ki values

const GB = (b) => Math.round(b / 2 ** 30);

function fillCpus() {
  const max = Math.max(1, Math.min(8, (host ? host.threads : 4) - 2));
  $('s-cpu').replaceChildren(...Array.from({ length: max }, (_, i) => h('option', { value: i + 1 }, String(i + 1))));
}

function setForm(v) {
  $('s-mem').value = String(v.memory_mb);
  $('s-cpu').value = String(v.vcpus);
  $('s-gpu').value = v.gpu;
  $('s-cap').value = String(v.max_runs_gb);
  if (!$('s-cap').value) { $('s-cap').append(h('option', { value: v.max_runs_gb }, v.max_runs_gb + ' GB')); $('s-cap').value = String(v.max_runs_gb); }
  $('s-carve').checked = v.carve_at_exit;
  $('s-windows').checked = v.app_windows;
  $('s-data').value = v.data_dir;
  $('s-disks').value = v.disks_dir;
  paintChoices();
}

// Chuna hua preset aur storage warning dikhao.
function paintChoices() {
  if (!host) return;
  for (const card of document.querySelectorAll('.preset')) {
    const p = host.presets.find((x) => x.id === card.dataset.id);
    card.classList.toggle('on', p.memory_mb === +$('s-mem').value && p.vcpus === +$('s-cpu').value && p.max_runs_gb === +$('s-cap').value);
  }
  const dir = $('s-data').value.trim();
  const drive = host.drives.find((d) => dir.toUpperCase().startsWith(d.root.toUpperCase()));
  const note = $('datanote');
  if (/^c:/i.test(dir)) { note.textContent = 'This is your Windows drive. Memory dumps are large; another drive is better.'; note.className = 'warn'; }
  else { note.textContent = drive ? GB(drive.free_bytes) + ' GB free on ' + drive.root : ''; note.className = 'muted'; }
}

function paintHost() {
  $('pcline').textContent = `Your PC: ${host.ram_gb} GB RAM, ${host.threads} CPU threads.` + (host.image_present ? '' : ' Android image not found: install it under Settings, Components.');
  const names = { low: ['Low', 'Lightest on your PC'], balanced: ['Balanced', 'Smooth for daily use'], max: ['Max', 'More CPUs for heavy apps'] };
  $('presets').replaceChildren(...host.presets.map((p) => h('button', {
    class: 'preset', 'data-id': p.id,
    onclick: () => { $('s-mem').value = String(p.memory_mb); $('s-cpu').value = String(p.vcpus); $('s-cap').value = String(p.max_runs_gb); paintChoices(); },
  },
    h('b', {}, names[p.id][0], p.id === host.recommended ? h('span', { class: 'badge' }, 'Recommended') : null),
    h('span', {}, names[p.id][1]),
    h('span', { class: 'muted' }, `${p.memory_mb / 1024} GB memory · ${p.vcpus} CPU${p.vcpus > 1 ? 's' : ''} · ${p.max_runs_gb} GB history`))));
  $('drives').replaceChildren(...host.drives.map((d) => h('button', { class: 'drive', onclick: () => { $('s-data').value = d.root + 'sarvadrishti-data'; paintChoices(); } },
    h('b', {}, d.root), ' ' + GB(d.free_bytes) + ' GB free')));
  $('disksnote').textContent = host.existing_phone ? 'Found your existing phone (apps and settings are kept).' : 'Folder for the phone. Create a new one under Settings, Components.';
}

async function loadSettings() {
  saved = await invoke('get_settings');
  if (!host) {
    $('pcline').textContent = 'Looking at your PC…';
    try { host = await invoke('host_info'); fillCpus(); paintHost(); } catch (e) { $('pcline').textContent = String(e); }
  }
  let v = saved;
  if (!saved.setup_done && host) {
    // Pehli baar: recommended profile, system drive se alag data folder, mila hua phone.
    const p = host.presets.find((x) => x.id === host.recommended);
    v = { ...saved, memory_mb: p.memory_mb, vcpus: p.vcpus, max_runs_gb: p.max_runs_gb, data_dir: host.suggested_data_dir, disks_dir: host.existing_phone || saved.disks_dir };
  }
  setForm(v);
}

function mount(where) { $(where).append($('settings-form')); }

window.openSettings = async () => { mount('settings-mount'); $('s-msg').textContent = ''; await loadSettings(); };

$('s-save').addEventListener('click', async () => {
  const settings = {
    data_dir: $('s-data').value, disks_dir: $('s-disks').value, memory_mb: +$('s-mem').value, vcpus: +$('s-cpu').value,
    gpu: $('s-gpu').value, max_runs_gb: +$('s-cap').value, carve_at_exit: $('s-carve').checked, app_windows: $('s-windows').checked, setup_done: true,
  };
  try {
    await invoke('save_settings', { settings });
    saved = settings;
    $('s-msg').textContent = phone.running ? 'Saved. Applies the next time the phone starts.' : 'Saved.';
    $('s-msg').className = 'muted';
    if (!$('wizard').hidden) { $('wizard').hidden = true; mount('settings-mount'); showView('apps'); }
    $('runsdir').textContent = await invoke('runs_dir');
    await loadRuns();
  } catch (e) { $('s-msg').textContent = String(e); $('s-msg').className = 'bad'; }
});

for (const id of ['s-mem', 's-cpu', 's-cap', 's-data']) $(id).addEventListener('input', paintChoices);
async function assoc(remove) {
  try {
    await invoke('associate_apk', { remove });
    $('s-msg').textContent = remove ? '.apk files are no longer opened by Sarvadrishti.' : 'Double-click an .apk to install and open it. Windows may ask you to choose it once.';
    $('s-msg').className = 'muted';
  } catch (e) { $('s-msg').textContent = String(e); $('s-msg').className = 'bad'; }
}
$('s-assoc').addEventListener('click', () => assoc(false));
$('s-unassoc').addEventListener('click', () => assoc(true));

(async () => {
  const s = await invoke('get_settings');
  if (!s.setup_done) { $('wizard').hidden = false; mount('wizard-mount'); await loadSettings(); }
  else mount('settings-mount');
})();

// ---------- components (marketplace) ----------
const MB = (b) => (b >= 1e9 ? (b / 1e9).toFixed(1) + ' GB' : Math.max(1, Math.round(b / 1e6)) + ' MB');
let installing = null;

async function loadComponents() {
  const box = $('components');
  let list;
  try { list = await invoke('components'); } catch (e) { box.replaceChildren(h('div', { class: 'bad' }, String(e))); return; }
  box.replaceChildren(...list.map((c) => h('div', { class: 'comp' },
    h('div', { class: 'cinfo' },
      h('b', {}, c.name, c.required ? null : h('span', { class: 'tag' }, 'optional'), h('span', { class: 'tag ' + (c.tested ? 'ok' : 'warn') }, c.tested ? 'tested' : 'not yet tested')),
      h('span', {}, c.why),
      h('span', { class: 'muted' }, c.from + (c.bytes ? ' · ' + MB(c.bytes) : '') + ' · ' + c.licence)),
    c.installed
      ? h('span', { class: 'ok' }, 'Installed')
      : h('button', { class: 'primary', onclick: () => installComponent(c) }, installing === c.id ? 'Installing…' : c.bytes ? 'Install (' + MB(c.bytes) + ')' : 'Create'))));
  box.querySelectorAll('button').forEach((b) => { b.disabled = installing !== null; });
}

async function installComponent(c) {
  if (installing) return;
  installing = c.id;
  $('c-msg').textContent = 'Installing ' + c.name + '. Large downloads can take a long while; keep this window open.';
  $('c-msg').className = 'muted';
  await loadComponents();
  try {
    await invoke('install_component', { id: c.id });
    $('c-msg').textContent = c.name + ' is ready.';
    $('c-msg').className = 'ok';
  } catch (e) { $('c-msg').textContent = String(e); $('c-msg').className = 'bad'; }
  installing = null;
  await loadComponents();
}
loadComponents();
