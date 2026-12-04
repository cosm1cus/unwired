// DS5 Bridge — інтерфейс вікна. Дані: подія `state` (знімок стану) і `input` (живий інпут ~60/с)
// від app.rs; дії — invoke(...). Без Tauri (звичайний браузер) працює на демо-даних.
'use strict';

const $ = s => document.querySelector(s);
const $$ = s => [...document.querySelectorAll(s)];
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const PLAYER_UI = ['#3b7bff', '#ff4d5e', '#2fd27a', '#d65cff'];
const SWATCHES = ['#ffffff', '#ff5a00', '#ffdc00', '#00ff78', '#00c8ff', '#ff0078', '#9b5cff'];
// біти pcmode::pressed: □ ✕ ○ △ L1 R1 L2 R2 Create Options L3 R3 PS Touchpad Mute ↑ → ↓ ←
const BIT = { L3: 10, R3: 11, TOUCH: 13 };

// ---------------------------------------------------------------- міст до Rust (або демо)
const TAURI = window.__TAURI__;
const api = TAURI ? {
  invoke: (c, a) => TAURI.core.invoke(c, a),
  listen: (e, f) => TAURI.event.listen(e, ev => f(ev.payload)),
  win: TAURI.window.getCurrentWindow(),
} : demoApi();

// ---------------------------------------------------------------- стан
let S = null;               // останній знімок
let sel = 0;                // вибраний слот
let page = 'controllers';
let pads = [];              // живий інпут по слотах
const trig = ['off', 'off', 'off', 'off'];
const lightbar = [null, null, null, null];
let chordRec = null;        // запис комбінації: максимум натиснутих кнопок
let seenEvents = 0;
let forgetAddr = null;
let prevConnected = [false, false, false, false];

// ---------------------------------------------------------------- рамка вікна і навігація
$('#wMin').onclick = () => api.win.minimize();
$('#wMax').onclick = () => api.win.toggleMaximize();
$('#wClose').onclick = () => api.win.close();
$$('.nav').forEach(b => b.onclick = () => go(b.dataset.page));
function go(p) {
  page = p;
  $$('.nav').forEach(x => x.classList.toggle('on', x.dataset.page === p));
  $$('.page').forEach(x => x.classList.toggle('on', x.id === 'page-' + p));
  $('#body').classList.toggle('wide', p !== 'controllers');
  if (p === 'activity') { $('#actBadge').classList.remove('on'); }
  $('#main').scrollTop = 0;
  render();
}
$$('#ctabs .tab').forEach(t => t.onclick = () => {
  $$('#ctabs .tab').forEach(x => x.classList.toggle('on', x === t));
  $$('.tabpage').forEach(x => x.classList.toggle('on', x.id === 'tab-' + t.dataset.tab));
});
$$('#subnav button').forEach(b => b.onclick = () => document.getElementById(b.dataset.go)?.scrollIntoView({ behavior: 'smooth' }));

// ---------------------------------------------------------------- дії
$('#pairBtn').onclick = () => api.invoke('pair');
$('#cancelPair').onclick = () => api.invoke('cancel_pair');
$('#disconnectBtn').onclick = () => api.invoke('disconnect', { slot: sel });
$('#openLog').onclick = () => api.invoke('open_log');
$$('[data-test]').forEach(b => b.onclick = () => { api.invoke('test_signal', { slot: sel, kind: b.dataset.test }); toast({ left: 'Haptics: three taps on the left', right: 'Haptics: three taps on the right', sweep: 'Haptics: 40 Hz → 1 kHz sweep', speaker: 'Playing a chime on the controller' }[b.dataset.test]); });
seg('#trigSeg', v => { trig[sel] = v; api.invoke('set_triggers', { slot: sel, mode: v }); });
seg('#modeSeg', v => saveSettings({ controller_mode: v }));
seg('#defSeg', v => saveSettings({ controller_mode: v }));
$('#forgetNo').onclick = () => { forgetAddr = null; $('#forgetModal').classList.remove('on'); };
$('#forgetYes').onclick = () => { if (forgetAddr) api.invoke('forget', { addr: forgetAddr }); forgetAddr = null; $('#forgetModal').classList.remove('on'); };

function seg(sel_, onPick) {
  $(sel_).addEventListener('click', e => {
    const b = e.target.closest('button'); if (!b) return;
    $(sel_).querySelectorAll('button').forEach(x => x.classList.toggle('on', x === b));
    onPick(b.dataset.v);
  });
}
function setSeg(sel_, v) { $(sel_)?.querySelectorAll('button').forEach(x => x.classList.toggle('on', x.dataset.v === v)); }

function saveSettings(patch) {
  if (!S) return;
  S.settings = { ...S.settings, ...patch };
  api.invoke('save_settings', { settings: S.settings });
  render();
}

// лайтбар
function buildSwatches() {
  const row = $('#swatches'); row.innerHTML = '';
  const cur = lightbar[sel];
  const player = S ? rgbHex(S.player_rgb[sel]) : PLAYER_UI[sel];
  [player, ...SWATCHES].forEach((c, i) => {
    const s = document.createElement('button');
    s.className = 'sw' + ((cur ?? player) === c ? ' on' : '');
    s.style.background = c; s.style.setProperty('--c', c);
    s.title = i === 0 ? 'Player colour' : c;
    s.onclick = () => { lightbar[sel] = i === 0 ? null : c; api.invoke('set_lightbar', { slot: sel, rgb: i === 0 ? null : hexRgb(c) }); buildSwatches(); applyLightbar(); };
    row.appendChild(s);
  });
}
function applyLightbar() { $('#app').style.setProperty('--lb', lightbar[sel] ?? PLAYER_UI[sel]); }
const rgbHex = a => '#' + a.map(x => x.toString(16).padStart(2, '0')).join('');
const hexRgb = h => [1, 3, 5].map(i => parseInt(h.slice(i, i + 2), 16));

// профілі
$('#addProf').onclick = addProfile;
$('#newProf').addEventListener('keydown', e => { if (e.key === 'Enter') addProfile(); });
$('#newProf').addEventListener('focus', async () => {
  const apps = await api.invoke('running_apps');
  $('#apps').innerHTML = apps.map(a => `<option value="${esc(a)}">`).join('');
});
function normExe(s) { s = s.trim().split(/[\\/]/).pop().toLowerCase(); return !s || s.endsWith('.exe') ? s : s + '.exe'; }
function addProfile() {
  const exe = normExe($('#newProf').value);
  if (!exe || S.settings.profiles.some(p => normExe(p.exe) === exe)) return;
  saveSettings({ profiles: [...S.settings.profiles, { exe, mode: 'xbox360' }] });
  $('#newProf').value = '';
}

// ---------------------------------------------------------------- події від моста
api.listen('state', s => { S = s; onState(); });
api.listen('input', p => { pads = []; p.forEach(x => pads[x.slot] = x); onInput(); });
api.invoke('get_snapshot').then(s => { S = s; onState(); });

function onState() {
  // щойно підключений геймпад — показати його, якщо зараз вибрано порожній слот
  S.slots.forEach((v, i) => { if (v.connected && !prevConnected[i] && !S.slots[sel].connected) sel = i; prevConnected[i] = v.connected; });
  // нові події журналу — тост і позначка
  const n = S.events.length;
  if (seenEvents && n > seenEvents) {
    const e = S.events[n - 1];
    if (e.kind !== 'info') toast(e.text, e.kind);
    if (page !== 'activity') $('#actBadge').classList.add('on');
  }
  seenEvents = n;
  render();
}

// ---------------------------------------------------------------- малювання
function render() {
  if (!S) return;
  $('#ver').textContent = 'v' + S.version;
  renderPills(); renderSlots(); renderModals();
  if (page === 'controllers') renderController();
  if (page === 'profiles') renderProfiles();
  if (page === 'settings') renderSettings();
  if (page === 'activity') renderLog();
}

function renderPills() {
  const d = S.dongle;
  const map = { starting: ['idle', 'Starting…'], absent: ['warn', 'Dongle not found'], driver: ['warn', 'Setting up driver…'], firmware: ['warn', 'Loading dongle firmware…'], ready: ['', 'Bluetooth dongle'], problem: ['bad', 'Dongle problem'] };
  const [k, t] = map[d.state] || ['idle', d.state];
  let h = `<div class="pill" title="${esc(d.detail)}"><span class="dot ${k}"></span>${t}</div>`;
  if (S.usbip === true) h += `<div class="pill"><span class="dot"></span>Virtual USB</div>`;
  if (S.usbip === false) h += `<div class="pill"><span class="dot bad"></span>usbip-win2 missing</div>`;
  if (S.mode.by) h += `<div class="pill"><span class="dot"></span>${esc(S.mode.name)} · ${esc(S.mode.by)}</div>`;
  $('#pills').innerHTML = h;
  const ready = d.state === 'ready', free = S.slots.some(s => !s.connected);
  $('#pairBtn').disabled = !ready || !!S.pairing || !free;
  $('#pairBtn').title = !ready ? 'Waiting for the dongle' : !free ? 'All four slots are in use' : 'Pair a new DualSense with the dongle';
}

function batteryColor(p) { return p.charging || p.full ? 'var(--accent-2)' : p.battery <= 15 ? 'var(--bad)' : p.battery <= 35 ? 'var(--warn)' : 'var(--good)'; }

function renderSlots() {
  $('#slots').innerHTML = S.slots.map((v, i) => {
    const p = pads[i];
    let sub, dot = '';
    if (v.connected) { sub = 'Connected'; dot = '<span class="dot"></span>'; }
    else if (v.addr && v.detach_secs != null) { sub = `Reconnecting… ${fmtClock(v.detach_secs)}`; dot = '<span class="dot warn"></span>'; }
    else if (v.addr) sub = 'Offline'; else sub = 'Empty slot';
    const ring = v.connected && p ? `<div class="ring" style="--v:${p.battery};--rc:${batteryColor(p)}"><span>${p.battery}</span></div>` : '<div></div>';
    return `<button class="pad ${i === sel ? 'on' : ''} ${v.connected ? '' : 'off'}" style="--pc:${PLAYER_UI[i]}" data-slot="${i}">
      <div class="avatar">P${i + 1}</div><div><div class="name">Player ${i + 1}</div><div class="sub">${dot}${sub}</div></div>${ring}</button>`;
  }).join('');
  $$('#slots .pad').forEach(b => b.onclick = () => { sel = +b.dataset.slot; buildSwatches(); applyLightbar(); render(); onInput(); });
}

function renderController() {
  const v = S.slots[sel];
  $('#padTitle').textContent = `Player ${sel + 1}`;
  $('#padMeta').textContent = v.addr ? `DualSense · ${v.addr}${v.connected ? (v.since_secs != null ? ' · connected ' + fmtDur(v.since_secs) : '') : ' · offline'}` : 'Empty slot';
  $('#disconnectBtn').style.display = v.connected ? '' : 'none';
  const live = v.connected && !S.fatal;
  $('#padLive').style.display = live ? '' : 'none';
  $('#padEmpty').style.display = live ? 'none' : '';
  if (!live) { $('#padEmpty').innerHTML = emptyState(v); $('#emptyPair')?.addEventListener('click', () => api.invoke('pair')); $('#fatalLog')?.addEventListener('click', () => api.invoke('open_log')); return; }
  applyLightbar();
  if (!$('#swatches').children.length) buildSwatches();
  setSeg('#trigSeg', trig[sel]);
  setSeg('#modeSeg', S.settings.controller_mode);
  $('#modeNote').textContent = S.mode.by ? `Now ${S.mode.name} — ${S.mode.by} is running` : '';
  // зв'язок
  const lat = v.lat_in != null ? `${v.lat_in.toFixed(1)} ms in bridge` : '';
  $('#rateVal').innerHTML = `${v.rate_in} Hz <small>${lat}</small>`;
  const q = v.rate_in >= 200 ? 4 : v.rate_in >= 120 ? 3 : v.rate_in >= 50 ? 2 : v.rate_in > 0 ? 1 : 0;
  $$('#bars i').forEach((b, i) => b.classList.toggle('on', i < q));
  const ms = x => x != null ? x.toFixed(1) + ' ms' : '—';
  $('#linkKv').innerHTML = [
    ['Input rate', `${v.rate_in} Hz`], ['Input delay in bridge', ms(v.lat_in)],
    ['Haptics / audio delay', v.audio ? ms(v.lat_audio) : 'idle'], ['Windows', v.usb_port ? `USB port ${esc(v.usb_port)}` : 'connecting…'],
    ['Connected for', v.since_secs != null ? fmtDur(v.since_secs) : '—'], ['Link hiccups', v.stalls],
  ].map(([k, x]) => `<span>${k}</span><span>${x}</span>`).join('');
  const spk = S.settings.speaker && v.has_opus;
  $('#chimeBtn').disabled = !spk;
  $('#spkHint').textContent = spk ? 'A short chime through the controller speaker or headphones.' : 'Controller audio is off in Settings.';
  renderChips();
}

function renderChips() {
  const v = S.slots[sel], p = pads[sel];
  const c = [];
  const as = S.mode.name === 'Xbox 360 controller' ? 'Xbox 360 controller' : 'Wired DualSense';
  c.push(`<span class="chip">Windows sees <b>${as}</b></span>`);
  c.push(v.usb_port ? `<span class="chip">USB port <b>${esc(v.usb_port)}</b></span>` : `<span class="chip warn">Windows: connecting…</span>`);
  if (v.audio) c.push(`<span class="chip accent">${v.speaker ? 'Haptics + speaker' : 'Haptics'} live</span>`);
  if (v.mic) c.push(`<span class="chip good">Mic in use</span>`);
  if (p?.headphones) c.push(`<span class="chip">Headphones</span>`);
  const h = c.join('');
  if ($('#chips').innerHTML !== h) $('#chips').innerHTML = h;
}

function emptyState(v) {
  if (S.fatal) return `<div class="empty fatal"><div class="big"></div><h2>The bridge stopped</h2><p>${esc(S.fatal)}</p><button class="btn" id="fatalLog">Open log</button></div>`;
  const d = S.dongle.state, ready = d === 'ready';
  let t, x, pair = false;
  if (!ready) {
    t = 'Waiting for the dongle';
    x = { absent: 'Plug in the Bluetooth dongle — the bridge picks it up automatically.', driver: 'Confirm the Windows prompt so the bridge can use the dongle.', firmware: 'The dongle is reloading its firmware. This takes about 15 seconds.', problem: S.dongle.detail }[d] || 'Starting…';
  } else if (v.addr) {
    t = 'Controller offline';
    x = v.detach_secs != null ? `Press the PS button on ${v.addr} to reconnect. The virtual controller stays in Windows for ${fmtClock(v.detach_secs)} more.` : `Press the PS button on ${v.addr} to reconnect.`;
  } else { t = 'No controller in this slot'; x = 'Press the PS button on a paired controller, or pair a new one.'; pair = !S.pairing; }
  return `<div class="empty" style="--pc:${PLAYER_UI[sel]}"><div class="big"></div><h2>${t}</h2><p>${esc(x)}</p>${pair ? '<button class="btn primary" id="emptyPair">+ Pair a controller</button>' : ''}</div>`;
}

function renderProfiles() {
  const by = S.mode.by;
  $('#profBanner').innerHTML = by ? `<div class="banner"><div class="ic"><svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="#9cc0ff" stroke-width="2"><path d="M5 12l4 4 10-10"/></svg></div>
    <div><b>${esc(by)} is running</b><div class="s">Controllers are shown to Windows as ${esc(S.mode.name)} until it closes.</div></div></div>` : '';
  setSeg('#defSeg', S.settings.controller_mode);
  const ps = S.settings.profiles;
  const h = ps.length ? ps.map((p, i) => {
    const exe = normExe(p.exe), live = by === exe;
    const name = exe.replace(/\.exe$/, '');
    return `<div class="prof ${live ? 'live' : ''}"><div class="gi">${esc(name.slice(0, 2))}</div><div><b>${esc(name)}</b><div class="exe mono">${esc(exe)}</div></div>
      <span class="live-tag">${live ? '<span class="dot"></span>Running' : ''}</span>
      <div class="seg" data-i="${i}"><button data-v="dualsense" class="${p.mode !== 'xbox360' ? 'on' : ''}">DualSense</button><button data-v="xbox360" class="${p.mode === 'xbox360' ? 'on' : ''}">Xbox 360</button></div>
      <button class="btn sm danger" data-rm="${i}">Remove</button></div>`;
  }).join('') : `<div class="empty-list">No games yet. Add one below — while it runs, the bridge uses its mode.</div>`;
  if ($('#plist').dataset.h !== h) {
    $('#plist').dataset.h = h; $('#plist').innerHTML = h;
    $$('#plist .seg').forEach(s => s.onclick = e => { const b = e.target.closest('button'); if (!b) return; const list = S.settings.profiles.map(x => ({ ...x })); list[+s.dataset.i].mode = b.dataset.v; saveSettings({ profiles: list }); });
    $$('#plist [data-rm]').forEach(b => b.onclick = () => saveSettings({ profiles: S.settings.profiles.filter((_, i) => i !== +b.dataset.rm) }));
  }
}

// --- налаштування (будуються один раз, далі лише оновлюються значення)
const ICON = {
  wave: '<path d="M3 12c2-6 4-6 6 0s4 6 6 0 4-6 6 0"/>', clock: '<circle cx="12" cy="12" r="8"/><path d="M12 8v4l3 2"/>', dot: '<circle cx="12" cy="12" r="3"/><circle cx="12" cy="12" r="8" stroke-dasharray="2 3"/>',
  note: '<path d="M9 18V6l10-2v12"/><circle cx="7" cy="18" r="2"/><circle cx="17" cy="16" r="2"/>', mouse: '<rect x="7" y="3" width="10" height="18" rx="5"/><path d="M12 7v3"/>',
  keys: '<rect x="3" y="7" width="18" height="10" rx="2"/><path d="M7 11h.01M11 11h.01M15 11h.01M8 14h8"/>', speed: '<path d="M5 18a8 8 0 1 1 14 0"/><path d="M12 13l4-4"/>',
  gyro: '<circle cx="12" cy="12" r="8"/><ellipse cx="12" cy="12" rx="8" ry="3"/>', bat: '<rect x="3" y="8" width="16" height="9" rx="2"/><path d="M21 11v3M6 11v3"/>',
  boot: '<path d="M12 3v9M7 6a8 8 0 1 0 10 0"/>', tray: '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 15h5l2 2h4l2-2h5"/>', shield: '<path d="M12 3l8 3v6c0 5-3.5 8-8 9-4.5-1-8-4-8-9V6z"/>',
  folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>', pad: '<path d="M7 8h10a5 5 0 0 1 4.8 6.4l-1 3.2a2.5 2.5 0 0 1-4.3.9L15 17H9l-1.5 1.5a2.5 2.5 0 0 1-4.3-.9l-1-3.2A5 5 0 0 1 7 8Z"/>',
};
const ic = k => `<div class="ic"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">${ICON[k]}</svg></div>`;
const setRow = (k, t, d, ctl, id = '') => `<div class="set" ${id ? `id="${id}"` : ''}>${ic(k)}<div class="txt"><div class="t">${t}</div><div class="d">${d}</div></div>${ctl}</div>`;
const tog = key => `<button class="toggle" data-tog="${key}" role="switch"></button>`;
const segs = (key, opts) => `<div class="seg" data-seg="${key}">${opts.map(([v, l]) => `<button data-v="${v}">${l}</button>`).join('')}</div>`;

function buildSettings() {
  $('#settingsBody').innerHTML = `
  <div class="group" id="g-haptics"><div class="section-title">Haptics &amp; audio</div>
    ${setRow('wave', 'Haptics strength', '100% feels the same as with a USB cable.', '<div class="slider"><input type="range" min="25" max="200" step="5" id="gain"><b id="gainv"></b></div>')}
    ${setRow('wave', 'Character', '<span id="charHint"></span>', segs('character', [['authentic', 'Authentic'], ['smooth', 'Smooth']]))}
    ${setRow('clock', 'Latency', '<span id="latHint"></span>', segs('latency', [['adaptive', 'Auto'], ['reliable', 'Reliable']]))}
    ${setRow('dot', 'Quiet haptics', 'Very faint effects that Bluetooth would round to silence are sent at the weakest strength instead.', tog('quiet_haptics'))}
    ${setRow('note', 'Controller audio', '<span id="audHint"></span>', segs('audio', [['auto', 'Auto'], ['always', 'Always on'], ['off', 'Off']]))}
  </div>
  <div class="group" id="g-pc"><div class="section-title">PC control</div>
    ${setRow('mouse', 'Control the PC with the controller', 'Left stick or touchpad — cursor · right stick — scroll · R2 / touchpad click — left click · L2 — right click · ✕ Enter · ○ Esc. The game sees an idle controller meanwhile.', tog('pc_control'))}
    ${setRow('keys', 'Toggle with', '<span id="chordHint">Hold these buttons together. Two short taps = on, one = off.</span>', '<div class="keys" id="chordKeys"></div><button class="btn sm" id="chordBtn">Change</button><button class="btn sm" id="chordDef">Default</button>', 'row-chord')}
    ${setRow('speed', 'Pointer speed', 'How fast the sticks move the cursor.', '<div class="slider"><input type="range" min="0.3" max="3" step="0.1" id="pcspeed"><b id="pcspeedv"></b></div>', 'row-speed')}
  </div>
  <div class="group" id="g-emu"><div class="section-title">Emulators</div>
    ${setRow('gyro', 'Motion server (DSU)', 'cemuhook protocol on 127.0.0.1:26760 for Cemu, Dolphin, Ryujinx/yuzu forks and Azahar. Only needed if an emulator is set to DSU, or for gyro in Xbox 360 mode. Off — no extra work at all.', tog('dsu_server'))}
  </div>
  <div class="group" id="g-notif"><div class="section-title">Notifications</div>
    ${setRow('bat', 'Low battery warning', 'At 20% and 10%: a Windows notification and short clicks in the controller (notifications are hidden in full-screen games).', tog('battery_alerts'))}
  </div>
  <div class="group" id="g-system"><div class="section-title">System</div>
    ${setRow('pad', 'Turn off with PS × 3', 'Press the PS button three times quickly to switch the controller off. The game sees the presses too, so the Steam overlay may flash.', tog('ps_triple_off'))}
    ${setRow('boot', 'Start with Windows', 'Starts minimized to the tray when you sign in.', '<button class="toggle" id="autostart" role="switch"></button>')}
    ${setRow('tray', 'Minimize to tray', 'The minimize button hides the window to the notification area. Closing the window quits.', tog('minimize_to_tray'))}
    ${setRow('shield', 'Administrator rights', '<span id="adminHint"></span>', '<span class="chip" id="adminChip"></span>')}
    ${setRow('folder', 'Logs and data', 'For troubleshooting: the detailed log, pairing keys and settings.', '<button class="btn sm" id="openLogs">Open logs</button><button class="btn sm" id="openData">Open data</button>')}
  </div>
  <div class="group" id="g-paired"><div class="section-title">Paired controllers</div><div id="pairedList"></div></div>`;
  $('#gain').oninput = e => { $('#gainv').textContent = e.target.value + '%'; };
  $('#gain').onchange = e => saveSettings({ haptics_gain: +e.target.value / 100 });
  $('#pcspeed').oninput = e => { $('#pcspeedv').textContent = (+e.target.value).toFixed(1) + '×'; };
  $('#pcspeed').onchange = e => saveSettings({ pc_speed: +e.target.value });
  $$('[data-tog]').forEach(t => t.onclick = () => saveSettings({ [t.dataset.tog]: !S.settings[t.dataset.tog] }));
  $$('[data-seg]').forEach(s => s.onclick = e => {
    const b = e.target.closest('button'); if (!b) return;
    if (s.dataset.seg === 'latency') saveSettings({ latency: b.dataset.v });
    if (s.dataset.seg === 'character') saveSettings({ haptics_character: b.dataset.v });
    if (s.dataset.seg === 'audio') saveSettings({ speaker: b.dataset.v !== 'off', speaker_auto: b.dataset.v === 'auto' });
  });
  $('#autostart').onclick = async () => { const on = !S.autostart; $('#autostart').classList.toggle('on', on); S.autostart = await api.invoke('set_autostart', { on }); renderSettings(); };
  $('#openLogs').onclick = () => api.invoke('open_logs');
  $('#openData').onclick = () => api.invoke('open_data');
  $('#chordBtn').onclick = () => { if (chordRec === null) { chordRec = 0; api.invoke('chord_recording', { on: true }); } else stopChord(); renderSettings(); };
  $('#chordDef').onclick = () => saveSettings({ pc_chord: 'PS + L2 + R2' });
}

function renderSettings() {
  if (!$('#gain')) buildSettings();
  const s = S.settings;
  if (document.activeElement !== $('#gain')) { $('#gain').value = Math.round(s.haptics_gain * 100); $('#gainv').textContent = Math.round(s.haptics_gain * 100) + '%'; }
  if (document.activeElement !== $('#pcspeed')) { $('#pcspeed').value = s.pc_speed; $('#pcspeedv').textContent = (+s.pc_speed).toFixed(1) + '×'; }
  $$('[data-tog]').forEach(t => t.classList.toggle('on', !!s[t.dataset.tog]));
  setSeg('[data-seg="latency"]', s.latency);
  setSeg('[data-seg="character"]', s.haptics_character === 'smooth' ? 'smooth' : 'authentic');
  $('#charHint').textContent = s.haptics_character === 'smooth'
    ? 'Filtered above ~1.3 kHz: softer, but rough textures (gravel, rain, engines) feel about 6 dB weaker than on a cable.'
    : 'Like a wired DualSense: no extra filtering, so textures and sharp clicks keep their grit.';
  setSeg('[data-seg="audio"]', !s.speaker ? 'off' : s.speaker_auto ? 'auto' : 'always');
  $('#latHint').textContent = {
    adaptive: 'As fast as a cable while only haptics go over the radio; switches to the safe setting by itself while the controller speaker or mic is in use.',
    low: 'Controller buffer 48 (older setting).', balanced: 'Controller buffer 56 (older setting).',
  }[s.latency] || 'Always the safe setting: about 25 ms slower than a cable, but nothing drops even far from the dongle or with lots of Wi-Fi around.';
  $('#audHint').textContent = !s.speaker ? 'Only haptics are sent; the speaker and headphone jack stay silent.' : s.speaker_auto ? 'Speaker audio is sent only while there is some — less radio traffic, faster buttons, no mic dropouts.' : 'Speaker audio is always sent, even silence. Uses the most radio time.';
  $('#row-chord').classList.toggle('disabled', !s.pc_control);
  $('#row-speed').classList.toggle('disabled', !s.pc_control);
  if (chordRec === null) {
    $('#chordKeys').className = 'keys';
    $('#chordKeys').innerHTML = s.pc_chord.split(' + ').map(k => `<span class="key">${esc(k)}</span>`).join('+');
    $('#chordBtn').textContent = 'Change';
    $('#chordHint').textContent = 'Hold these buttons together. Two short taps = on, one = off.';
  } else {
    $('#chordBtn').textContent = 'Cancel';
    $('#chordHint').innerHTML = '<span class="rec-hint">Hold 2–4 buttons on the controller, then release…</span>';
  }
  $('#chordDef').style.display = s.pc_chord !== 'PS + L2 + R2' && chordRec === null ? '' : 'none';
  $('#autostart').classList.toggle('on', S.autostart);
  $('#adminChip').textContent = S.elevated ? '● Active' : '● Off';
  $('#adminChip').style.color = S.elevated ? 'var(--good)' : 'var(--warn)';
  $('#adminHint').textContent = S.elevated ? 'PC control works in every window, including admin apps.' : 'Restart the bridge and accept the prompt — otherwise PC control can’t click in admin windows.';
  const pl = S.paired.length ? S.paired.map(a => {
    const i = S.slots.findIndex(v => v.addr === a), on = i >= 0 && S.slots[i].connected;
    return setRow('pad', `<span class="mono">${esc(a)}</span>`, i >= 0 ? `Player ${i + 1}${on ? ' · connected' : ''}` : 'Not connected', `<button class="btn sm danger" data-forget="${esc(a)}">Forget</button>`);
  }).join('') : setRow('pad', 'None yet', 'Use “Pair a controller” on the Controllers page.', '');
  if ($('#pairedList').dataset.h !== pl) {
    $('#pairedList').dataset.h = pl; $('#pairedList').innerHTML = pl;
    $$('[data-forget]').forEach(b => b.onclick = () => { forgetAddr = b.dataset.forget; $('#forgetText').textContent = `${forgetAddr} will be disconnected and has to be paired again to use it.`; $('#forgetModal').classList.add('on'); });
  }
}

function stopChord() { chordRec = null; api.invoke('chord_recording', { on: false }); }

function renderLog() {
  const h = S.events.length ? S.events.slice().reverse().map(e => `<div class="ev ${e.kind}"><time>${esc(e.time)}</time><span class="k ${e.kind}"></span><span>${esc(e.text)}</span></div>`).join('') : '<div class="empty-list" style="border:0">Nothing yet.</div>';
  if ($('#log').dataset.h !== h) { $('#log').dataset.h = h; $('#log').innerHTML = h; }
}

function renderModals() {
  const p = S.pairing;
  $('#pairModal').classList.toggle('on', !!p);
  if (p) $('#pairStatus').textContent = p.found ? `Found ${p.found} — pairing…` : `Searching… ${p.secs_left} s`;
}

// ---------------------------------------------------------------- живий інпут
const axes = {};
function mkAxes(id, names) { $(id).innerHTML = names.map(n => `<div class="axis"><div class="k">${n}</div><div class="v">0.00</div><div class="meter"><i></i></div></div>`).join(''); axes[id] = $$(id + ' .axis'); }
mkAxes('#gyro', ['PITCH', 'YAW', 'ROLL']); mkAxes('#accel', ['X', 'Y', 'Z']);
function setAxis(el, v, range) {
  el.querySelector('.v').textContent = v.toFixed(2);
  const f = Math.max(-1, Math.min(1, v / range)) * 50, m = el.querySelector('i');
  m.style.left = (f < 0 ? 50 + f : 50) + '%'; m.style.width = Math.abs(f) + '%';
}
const btnEls = [...Array(19)].map((_, i) => document.getElementById('b' + i));

function onInput() {
  // запис комбінації для режиму ПК: найбільше одночасно натиснутих кнопок, потім усі відпущено
  if (chordRec !== null) {
    const now = pads.reduce((m, p) => m | (p ? p.buttons : 0), 0);
    const pc = x => x.toString(2).replace(/0/g, '').length;
    const max = pc(now) > pc(chordRec) ? now : chordRec;
    chordRec = max;
    if (now === 0 && pc(max) >= 2) {
      api.invoke('chord_name', { mask: max }).then(name => { stopChord(); saveSettings({ pc_chord: name }); });
      chordRec = null;
    } else if (page === 'settings' && max) {
      api.invoke('chord_name', { mask: max }).then(name => { if (chordRec !== null) { $('#chordKeys').className = 'keys rec'; $('#chordKeys').innerHTML = name.split(' + ').map(k => `<span class="key">${esc(k)}</span>`).join('+'); } });
    }
  }
  if (S && page === 'controllers') renderSlotsBattery();
  const p = pads[sel];
  if (!p || page !== 'controllers') return;
  const b = p.buttons;
  btnEls.forEach((el, i) => el && el.classList.toggle('on', !!(b & (1 << i))));
  const off = v => (v - 128) / 128 * 12;
  $('#b10').setAttribute('transform', `translate(${off(p.lx)} ${off(p.ly)})`);
  $('#b11').setAttribute('transform', `translate(${off(p.rx)} ${off(p.ry)})`);
  $('#l2bar').style.height = (p.l2 / 2.55) + '%'; $('#r2bar').style.height = (p.r2 / 2.55) + '%';
  $('#l2val').textContent = p.l2; $('#r2val').textContent = p.r2;
  p.touch.forEach((t, i) => {
    const f = $('#f' + i);
    if (!t) { f.setAttribute('opacity', 0); return; }
    f.setAttribute('opacity', 1); f.setAttribute('cx', 232 + t[0] / 1919 * 176); f.setAttribute('cy', 74 + t[1] / 1079 * 104);
  });
  $('#batVal').innerHTML = `${p.battery}% <small>${p.full ? 'full' : p.charging ? 'charging' : 'on battery'}</small>`;
  if (axes['#gyro']) { p.gyro.forEach((v, i) => setAxis(axes['#gyro'][i], v, 250)); p.accel.forEach((v, i) => setAxis(axes['#accel'][i], v, 2)); }
  renderChips();
}

function renderSlotsBattery() {
  $$('#slots .pad').forEach((el, i) => {
    const r = el.querySelector('.ring'), p = pads[i];
    if (r && p) { r.style.setProperty('--v', p.battery); r.style.setProperty('--rc', batteryColor(p)); r.querySelector('span').textContent = p.battery; }
  });
}

// ---------------------------------------------------------------- дрібниці
let tt;
function toast(text, kind = 'good') {
  $('#toastText').textContent = text;
  $('#toastDot').className = 'dot' + (kind === 'warn' ? ' warn' : '');
  $('#toast').classList.add('on'); clearTimeout(tt); tt = setTimeout(() => $('#toast').classList.remove('on'), 3200);
}
function fmtDur(s) { const h = s / 3600 | 0, m = s / 60 % 60 | 0; return h ? `${h} h ${m} min` : m ? `${m} min ${s % 60} s` : `${s} s`; }
function fmtClock(s) { return `${s / 60 | 0}:${String(s % 60).padStart(2, '0')}`; }

// ---------------------------------------------------------------- демо без Tauri
function demoApi() {
  const handlers = {};
  const st = {
    version: '0.2.0-demo', elevated: true, autostart: true,
    dongle: { state: 'ready', detail: '02:00:00:DA:00:01' }, usbip: true, fatal: null, pairing: null,
    slots: [
      { addr: 'AA:BB:CC:00:11:22', connected: true, since_secs: 1239, usb_port: '1', detach_secs: null, rate_in: 250, lat_in: 0.1, lat_audio: 16.8, stalls: 0, mic: false, audio: true, speaker: false, has_opus: true },
      { addr: 'AA:BB:CC:00:33:44', connected: false, since_secs: null, usb_port: '2', detach_secs: 97, rate_in: 0, lat_in: null, lat_audio: null, stalls: 0, mic: false, audio: false, speaker: false, has_opus: true },
      { addr: null, connected: false, since_secs: null, usb_port: null, detach_secs: null, rate_in: 0, lat_in: null, lat_audio: null, stalls: 0, mic: false, audio: false, speaker: false, has_opus: true },
      { addr: null, connected: false, since_secs: null, usb_port: null, detach_secs: null, rate_in: 0, lat_in: null, lat_audio: null, stalls: 0, mic: false, audio: false, speaker: false, has_opus: true },
    ],
    paired: ['AA:BB:CC:00:11:22', 'AA:BB:CC:00:33:44'], mode: { name: 'DualSense', by: null },
    settings: { haptics_gain: 1, speaker: true, minimize_to_tray: true, latency: 'adaptive', quiet_haptics: false, speaker_auto: true, pc_control: true, pc_chord: 'PS + L2 + R2', pc_speed: 0.7, controller_mode: 'dualsense', battery_alerts: true, profiles: [{ exe: 'eldenring.exe', mode: 'xbox360' }, { exe: 'cemu.exe', mode: 'dualsense' }], dsu_server: false, haptics_character: 'authentic', ps_triple_off: true },
    events: [{ time: '02:43:15', kind: 'good', text: 'P1: controller AA:BB:CC:00:11:22 connected.' }, { time: '02:43:16', kind: 'good', text: 'P1: Windows sees the controller as a wired DualSense (USB port 1).' }, { time: '02:58:40', kind: 'info', text: 'P2: controller out of range or link lost — waiting for it to come back.' }],
    player_rgb: [[0, 0, 255], [255, 0, 0], [0, 255, 0], [255, 0, 255]],
  };
  let t = 0;
  setInterval(() => {
    t += 0.016;
    const step = (t * 1.5) | 0;
    const p = { slot: 0, lx: 128 + 100 * Math.cos(t * 1.3) | 0, ly: 128 + 100 * Math.sin(t * 1.3) | 0, rx: 128 + 60 * Math.sin(t * 0.7) | 0, ry: 128,
      l2: Math.abs(Math.sin(t * 0.9)) * 255 | 0, r2: Math.abs(Math.cos(t * 0.5)) * 200 | 0,
      buttons: (step % 4 === 1 ? 2 : 0) | (step % 5 === 2 ? 8 : 0) | (step % 6 === 3 ? 16 : 0) | (step % 7 === 0 ? 1 << 15 : 0),
      battery: 75, charging: false, full: false, headphones: false,
      touch: [Math.sin(t * 0.6) > 0.3 ? [960 + 700 * Math.sin(t * 0.8) | 0, 540 + 300 * Math.sin(t * 1.6) | 0] : null, null],
      gyro: [Math.sin(t * 2) * 40, Math.cos(t * 1.1) * 20, 3], accel: [0.03, 0.99 + Math.sin(t * 3) * 0.05, -0.15] };
    handlers.input?.([p]);
  }, 16);
  setInterval(() => { st.slots[0].since_secs++; if (st.slots[1].detach_secs > 0) st.slots[1].detach_secs--; handlers.state?.(st); }, 1000);
  const noop = () => {};
  return {
    invoke: async (c, a) => {
      if (c === 'get_snapshot') return st;
      if (c === 'save_settings') { st.settings = a.settings; return; }
      if (c === 'running_apps') return ['cemu.exe', 'eldenring.exe', 'notepad.exe', 'steam.exe'];
      if (c === 'chord_name') return 'PS + L2 + R2';
      if (c === 'set_autostart') { st.autostart = a.on; return a.on; }
      if (c === 'pair') { st.pairing = { secs_left: 40, found: null }; handlers.state?.(st); setTimeout(() => { st.pairing = null; handlers.state?.(st); }, 4000); }
      if (c === 'cancel_pair') { st.pairing = null; handlers.state?.(st); }
    },
    listen: (e, f) => { handlers[e] = f; },
    win: { minimize: noop, toggleMaximize: noop, close: noop },
  };
}
