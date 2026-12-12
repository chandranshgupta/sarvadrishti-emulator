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
  $('s-mode').value = v.mode || 'everyday';
  $('s-res').value = v.resources || 'auto';
  $('s-diet').value = v.memory_diet || 'auto';
  $('s-lcpu').value = String(v.limit_vcpus || 0);
  $('s-lmem').value = String(v.limit_memory_mb || 0);
  $('s-anet').value = v.analysis_net || 'offline';
  paintMode();
  paintResources();
  $('s-data').value = v.data_dir;
  $('s-disks').value = v.disks_dir;
  paintChoices();
}

// Mode ka note, network row sirf analysis me, aur chalte phone me mode/network band.
function paintMode() {
  const analysis = $('s-mode').value === 'analysis';
  $('s-anet').hidden = !analysis; $('s-anet-label').hidden = !analysis;
  $('modenote').textContent = analysis
    ? 'Isolated: software graphics, a throwaway disk, a decoy phone (made-up contacts, messages and bait files) and a locked-down process. Uses at least 2 CPUs and 3 GB. Nothing is kept after you close it.'
    : 'Your phone keeps its apps and data between runs.';
  const locked = !!(phone && phone.running);
  $('s-mode').disabled = locked; $('s-anet').disabled = locked;
  if (locked) $('modenote').textContent += ' Stop the phone to change the mode.';
}
$('s-mode').addEventListener('change', paintMode);

// Auto: manual fields chhupao aur dikhao ki is PC par kya chuna jayega.
function paintResources() {
  const auto = $('s-res').value === 'auto';
  $('manualfields').hidden = auto; $('presets').hidden = auto;
  $('s-limit').hidden = !auto; $('s-limit-label').hidden = !auto;
  const a = host && host.auto;
  const gpu = a ? (a.gpu === 'host' ? 'your graphics card' : 'CPU-only graphics (no hardware GPU found)') : '';
  $('autonote').textContent = auto
    ? (a ? `On this PC right now: ${a.vcpus} CPU${a.vcpus > 1 ? 's' : ''}, ${(a.memory_mb / 1024).toFixed(1)} GB of memory, ${gpu}. Windows always keeps some for itself.` : 'Picks the best fit for this PC.')
    : 'You choose; the phone always uses exactly these.';
  if (a && host.minimum) {
    const fit = { ideal: 'This PC can run it at the ideal setting.', ok: 'This PC can run it; it is below the ideal setting right now (other programs are using memory or CPU).', below_minimum: 'This PC is below the minimum right now. Close other programs, or it may run badly.' }[host.fit] || '';
    $('reqnote').textContent = `Minimum: ${host.minimum.vcpus} CPU, ${host.minimum.memory_mb / 1024} GB. Ideal: ${host.ideal.vcpus} CPUs, ${host.ideal.memory_mb / 1024} GB. ${fit}`;
  }
}
$('s-res').addEventListener('change', paintResources);

// Chuna hua preset aur storage warning dikhao.
function paintChoices() {
  if (!host) return;
  paintResources();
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

// Windows Hypervisor Platform band ho to phone start hi nahi hoga: saaf bhasha me fix batao.
function paintHv(info) {
  const hv = $('hvwarn');
  if (info && info.hypervisor === false) {
    hv.replaceChildren(
      'Windows Hypervisor Platform is switched off, so the phone cannot start. Open PowerShell as administrator, run ',
      h('code', {}, 'dism /online /enable-feature /featurename:HypervisorPlatform /all'),
      ', then restart your PC. Virtualization must also be on in the BIOS.',
    );
    hv.hidden = false;
  } else { hv.hidden = true; }
}

function paintHost() {
  paintHv(host);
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
    mode: $('s-mode').value, analysis_net: $('s-anet').value, resources: $('s-res').value, memory_diet: $('s-diet').value, limit_vcpus: +$('s-lcpu').value, limit_memory_mb: +$('s-lmem').value,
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
  // Har start par: hypervisor band ho to turant banner (settings kholne ka intezaar nahi).
  invoke('host_info').then(paintHv).catch(() => {});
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
