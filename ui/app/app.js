// Unwired window UI. Data: the `state` event (a state snapshot) and `input` (live input, ~60/s)
// from app.rs; actions go through invoke(...). Without Tauri (a plain browser) it runs on demo data.
'use strict';

const $ = s => document.querySelector(s);
const $$ = s => [...document.querySelectorAll(s)];
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
// the player's light bar colour on the drawing (the rest of the UI has no player colour)
const PLAYER_UI = ['#3d6fe0', '#e0473f', '#3fb46e', '#c84fc8'];
// player LEDs under the touchpad, as on the DualSense itself
const PLAYER_LEDS = [[0, 0, 1, 0, 0], [0, 1, 0, 1, 0], [1, 0, 1, 0, 1], [1, 1, 0, 1, 1]];
const SWATCHES = ['#ffffff', '#ff5a00', '#ffdc00', '#00ff78', '#00c8ff', '#ff0078', '#9b5cff'];

// ---------------------------------------------------------------- bridge to Rust (or demo)
const TAURI = window.__TAURI__;
// demo mode (no Tauri) takes URL parameters, see demoApi
const DEMO = new URLSearchParams(location.search);
const api = TAURI ? {
  invoke: (c, a) => TAURI.core.invoke(c, a),
  listen: (e, f) => TAURI.event.listen(e, ev => f(ev.payload)),
  win: TAURI.window.getCurrentWindow(),
} : demoApi();

// ---------------------------------------------------------------- state
let S = null;               // latest snapshot
let sel = 0;                // selected slot
let page = 'controllers';
let pads = [];              // live input per slot
const trig = ['off', 'off', 'off', 'off'];
const lightbar = [null, null, null, null];
let chordRec = null;        // chord recording: the most buttons held at once
let seenEvents = 0;
let forgetAddr = null;
let prevConnected = [false, false, false, false];

// ---------------------------------------------------------------- title bar and navigation
$('#wMin').onclick = () => api.win.minimize();
$('#wMax').onclick = () => api.win.toggleMaximize();
$('#wClose').onclick = () => api.win.close();
$$('#nav button').forEach(b => b.onclick = () => go(b.dataset.page));
function go(p) {
  page = p;
  $$('#nav button').forEach(x => x.classList.toggle('on', x.dataset.page === p));
  $$('.page').forEach(x => x.classList.toggle('on', x.id === 'page-' + p));
  $('#body').classList.toggle('wide', p !== 'controllers');
  if (p === 'activity') $('#actBadge').classList.remove('on');
  $('#main').scrollTop = 0;
  render();
}
$$('#ctabs button').forEach(t => t.onclick = () => {
  $$('#ctabs button').forEach(x => x.classList.toggle('on', x === t));
  $$('.tabpage').forEach(x => x.classList.toggle('on', x.id === 'tab-' + t.dataset.tab));
});
$$('#subnav button').forEach(b => b.onclick = () => {
  const el = document.getElementById(b.dataset.go);
  if (el) $('#sheet').scrollTo({ top: el.offsetTop - $('#sheet').offsetTop, behavior: 'smooth' });
});
$('#sheet').addEventListener('scroll', markSection);
function markSection() {
  const sh = $('#sheet'), top = sh.scrollTop + sh.offsetTop + 60;
  let cur = 'g-haptics';
  $$('#settingsBody .sec-h').forEach(h => { if (h.offsetTop <= top) cur = h.id; });
  if (sh.scrollTop + sh.clientHeight >= sh.scrollHeight - 4) cur = 'g-paired';
  $$('#subnav button').forEach(b => b.classList.toggle('on', b.dataset.go === cur));
}

// ---------------------------------------------------------------- actions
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

// light bar
function buildSwatches() {
  const row = $('#swatches'); row.innerHTML = '';
  const cur = lightbar[sel];
  const player = S ? rgbHex(S.player_rgb[sel]) : PLAYER_UI[sel];
  [player, ...SWATCHES].forEach((c, i) => {
    const s = document.createElement('button');
    s.className = 'sw' + ((cur ?? player) === c ? ' on' : '');
    s.style.background = c;
    s.title = i === 0 ? 'Player colour' : c;
    s.onclick = () => { lightbar[sel] = i === 0 ? null : c; api.invoke('set_lightbar', { slot: sel, rgb: i === 0 ? null : hexRgb(c) }); buildSwatches(); applyLightbar(); };
    row.appendChild(s);
  });
}
function applyLightbar() { $('#app').style.setProperty('--lb', lightbar[sel] ?? PLAYER_UI[sel]); }
const rgbHex = a => '#' + a.map(x => x.toString(16).padStart(2, '0')).join('');
const hexRgb = h => [1, 3, 5].map(i => parseInt(h.slice(i, i + 2), 16));

// game profiles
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

// ---------------------------------------------------------------- events from the bridge
api.listen('state', s => { S = s; onState(); });
api.listen('input', p => { pads = []; p.forEach(x => pads[x.slot] = x); onInput(); });
api.invoke('get_snapshot').then(s => { S = s; onState(); });

function onState() {
  // a newly connected controller: show it if an empty slot is selected
  S.slots.forEach((v, i) => { if (v.connected && !prevConnected[i] && !S.slots[sel].connected) sel = i; prevConnected[i] = v.connected; });
  // new activity events: a toast and a badge
  const n = S.events.length;
  if (seenEvents && n > seenEvents) {
    const e = S.events[n - 1];
    if (e.kind !== 'info') toast(e.text, e.kind);
    if (page !== 'activity') $('#actBadge').classList.add('on');
  }
  seenEvents = n;
  render();
}

// ---------------------------------------------------------------- rendering
function render() {
  if (!S) return;
  $('#ver').textContent = S.version;
  renderStat(); renderSlots(); renderModals();
  if (page === 'controllers') renderController();
  if (page === 'profiles') renderProfiles();
  if (page === 'settings') renderSettings();
  if (page === 'activity') renderLog();
}

function renderStat() {
  const d = S.dongle;
  const map = { starting: ['idle', 'Starting…'], absent: ['warn', 'Dongle not found'], driver: ['warn', 'Setting up driver…'], firmware: ['warn', 'Loading dongle firmware…'], ready: ['', 'Dongle ready'], problem: ['bad', 'Dongle problem'] };
  const [k, t] = map[d.state] || ['idle', d.state];
  let h = `<span title="${esc(t)}${d.detail ? ' · ' + esc(d.detail) : ''}"><i class="d ${k}"></i>${t}</span>`;
  if (S.usbip === true) h += `<span title="Virtual USB ready"><i class="d"></i>Virtual USB ready</span>`;
  if (S.usbip === false) h += `<span title="usbip-win2 missing"><i class="d bad"></i>usbip-win2 missing</span>`;
  if (S.mode.by) h += `<span title="${esc(S.mode.name)} while ${esc(S.mode.by)} runs"><i class="d"></i>${esc(S.mode.name)} · ${esc(S.mode.by)}</span>`;
  if ($('#stat').innerHTML !== h) $('#stat').innerHTML = h;
  const ready = d.state === 'ready', free = S.slots.some(s => !s.connected);
  $('#pairBtn').disabled = !ready || !!S.pairing || !free;
  $('#pairBtn').title = !ready ? 'Waiting for the dongle' : !free ? 'All four slots are in use' : 'Pair a new DualSense with the dongle';
}

const leds = i => `<div class="leds">${PLAYER_LEDS[i].map(x => `<i class="${x ? 'on' : ''}"></i>`).join('')}</div>`;
function batteryHtml(p) {
  if (!p) return '<div></div>';
  const low = p.battery <= 15 && !p.charging && !p.full;
  return `<div class="bt ${low ? 'low' : ''}">${p.battery}<small>%</small><em>${p.full ? 'full' : p.charging ? 'charging' : 'battery'}</em></div>`;
}

function renderSlots() {
  const h = S.slots.map((v, i) => {
    let st;
    if (v.connected) st = '<i class="d"></i>Connected';
    else if (v.addr && v.detach_secs != null) st = `<i class="d warn"></i>Reconnecting <span class="num">${fmtClock(v.detach_secs)}</span>`;
    else if (v.addr) st = '<i class="d idle"></i>Offline';
    else st = 'Empty';
    return `<button class="port ${i === sel ? 'on' : ''} ${v.addr ? '' : 'dim'}" data-slot="${i}">
      <div><div class="n">${i + 1}</div>${leds(i)}</div>
      <div><div class="nm">Player ${i + 1}</div><div class="st">${st}</div></div>
      ${v.connected ? batteryHtml(pads[i]) : '<div></div>'}</button>`;
  }).join('');
  if ($('#slots').dataset.h === h) return;
  $('#slots').dataset.h = h; $('#slots').innerHTML = h;
  $$('#slots .port').forEach(b => b.onclick = () => { sel = +b.dataset.slot; buildSwatches(); applyLightbar(); render(); onInput(); });
}

function renderController() {
  const v = S.slots[sel];
  $('#padTitle').textContent = `Player ${sel + 1}`;
  $('#disconnectBtn').style.display = v.connected ? '' : 'none';
  const live = v.connected && !S.fatal;
  $('#padLive').style.display = live ? '' : 'none';
  $('#padEmpty').style.display = live ? 'none' : '';
  if (!live) {
    $('#padMeta').innerHTML = v.addr ? `DualSense&nbsp;&nbsp;<b class="num">${esc(v.addr)}</b>&nbsp;&nbsp;·&nbsp;&nbsp;offline` : 'Empty slot';
    const h = emptyState(v);
    if ($('#padEmpty').dataset.h !== h) {
      $('#padEmpty').dataset.h = h; $('#padEmpty').innerHTML = h;
      $('#emptyPair')?.addEventListener('click', () => api.invoke('pair'));
      $('#fatalLog')?.addEventListener('click', () => api.invoke('open_log'));
    }
    return;
  }
  applyLightbar();
  $$('#leds circle').forEach((c, i) => c.classList.toggle('on', !!PLAYER_LEDS[sel][i]));
  if (!$('#swatches').children.length) buildSwatches();
  setSeg('#trigSeg', trig[sel]);
  setSeg('#modeSeg', S.settings.controller_mode);
  $('#modeNote').textContent = S.mode.by ? `Now ${S.mode.name} while ${S.mode.by} runs` : '';
  $('#rateVal').innerHTML = `${v.rate_in}<small>Hz</small>`;
  $('#latVal').innerHTML = v.lat_in != null ? `${v.lat_in.toFixed(1)}<small>ms</small>` : '—';
  const ms = x => x != null ? x.toFixed(1) + ' ms' : '—';
  $('#linkKv').innerHTML = [
    ['Input rate', `${v.rate_in} Hz`], ['Input delay in bridge', ms(v.lat_in)],
    ['Haptics / audio delay', v.audio ? ms(v.lat_audio) : 'idle'], ['Windows', v.usb_port ? `USB port ${esc(v.usb_port)}` : 'connecting…'],
    ['Connected for', v.since_secs != null ? fmtDur(v.since_secs) : '—'], ['Link hiccups', v.stalls],
  ].map(([k, x]) => `<span>${k}</span><span>${x}</span>`).join('');
  const spk = S.settings.speaker && v.has_opus;
  $('#chimeBtn').disabled = !spk;
  $('#spkHint').textContent = spk ? 'Short chime' : 'Controller audio is off';
  renderMeta();
}

// one line instead of chips: everything worth knowing about the link
function renderMeta() {
  const v = S.slots[sel], p = pads[sel];
  const sep = '&nbsp;&nbsp;·&nbsp;&nbsp;';
  const parts = [`DualSense&nbsp;&nbsp;<b class="num">${esc(v.addr)}</b>`];
  parts.push(v.usb_port ? `USB port <b class="num">${esc(v.usb_port)}</b>` : 'Windows: connecting…');
  if (v.since_secs != null) parts.push(`up <b class="num">${fmtUp(v.since_secs)}</b>`);
  if (v.audio) parts.push(v.speaker ? 'haptics and speaker streaming' : 'haptics streaming');
  if (v.mic) parts.push('mic in use');
  if (p?.headphones) parts.push('headphones');
  const h = parts.join(sep);
  if ($('#padMeta').innerHTML !== h) $('#padMeta').innerHTML = h;
}

function emptyState(v) {
  if (S.fatal) return `<div class="empty"><h2><i class="d bad"></i>The bridge stopped</h2><p>${esc(S.fatal)}</p><button class="btn" id="fatalLog">Open log</button></div>`;
  const d = S.dongle.state, ready = d === 'ready';
  let t, x, pair = false;
  if (!ready) {
    t = 'Waiting for the dongle';
    x = { absent: 'Plug in the Bluetooth dongle. The bridge picks it up automatically.', driver: 'Confirm the Windows prompt so the bridge can use the dongle.', firmware: 'The dongle is reloading its firmware. This takes about 15 seconds.', problem: S.dongle.detail }[d] || 'Starting…';
  } else if (v.addr) {
    t = 'Controller offline';
    x = v.detach_secs != null ? `Press the PS button on the controller to reconnect. Windows keeps the virtual controller for ${fmtClock(v.detach_secs)} more.` : 'Press the PS button on the controller to reconnect.';
  } else { t = 'No controller in this slot'; x = 'Press the PS button on a paired controller, or pair a new one.'; pair = !S.pairing; }
  return `<div class="empty"><h2>${t}</h2><p>${esc(x)}</p>${pair ? '<button class="btn" id="emptyPair">Pair a controller</button>' : ''}</div>`;
}

function renderProfiles() {
  const by = S.mode.by;
  $('#profBanner').innerHTML = by ? `<div class="banner"><i class="d"></i><b>${esc(by)} is running</b><span class="t2">Controllers appear to Windows as ${esc(S.mode.name)} until it closes.</span></div>` : '';
  setSeg('#defSeg', S.settings.controller_mode);
  const ps = S.settings.profiles;
  const h = ps.length ? ps.map((p, i) => {
    const exe = normExe(p.exe), live = by === exe;
    const name = exe.replace(/\.exe$/, '');
    return `<div class="prof"><div><b>${esc(name)}</b><div class="exe">${esc(exe)}</div></div>
      <span class="live">${live ? '<i class="d"></i>Running' : ''}</span>
      <div class="seg sm" data-i="${i}"><button data-v="dualsense" class="${p.mode !== 'xbox360' ? 'on' : ''}">DualSense</button><button data-v="xbox360" class="${p.mode === 'xbox360' ? 'on' : ''}">Xbox 360</button></div>
      <button class="btn sm" data-rm="${i}">Remove</button></div>`;
  }).join('') : `<div class="empty-list">No games yet. Add one below: while it runs, the bridge uses its mode.</div>`;
  if ($('#plist').dataset.h !== h) {
    $('#plist').dataset.h = h; $('#plist').innerHTML = h;
    $$('#plist .seg').forEach(s => s.onclick = e => { const b = e.target.closest('button'); if (!b) return; const list = S.settings.profiles.map(x => ({ ...x })); list[+s.dataset.i].mode = b.dataset.v; saveSettings({ profiles: list }); });
    $$('#plist [data-rm]').forEach(b => b.onclick = () => saveSettings({ profiles: S.settings.profiles.filter((_, i) => i !== +b.dataset.rm) }));
  }
}

// --- settings (built once, then only the values are updated)
const setRow = (t, d, ctl, id = '') => `<div class="r" ${id ? `id="${id}"` : ''}><div><b>${t}</b><em>${d}</em></div><div class="c">${ctl}</div></div>`;
const tog = key => `<button class="toggle" data-tog="${key}" role="switch"><i></i><span></span></button>`;
const segs = (key, opts) => `<div class="seg" data-seg="${key}">${opts.map(([v, l]) => `<button data-v="${v}">${l}</button>`).join('')}</div>`;
// slider: ticks at the minimum, the wired-equivalent value and the maximum
const rng = (id, min, max, step, ticks) => `<div class="rng"><div class="tr"><input type="range" id="${id}" min="${min}" max="${max}" step="${step}">${ticks.map(([v, l]) => `<s data-l="${l}" style="left:calc(2px + (100% - 4px) * ${(v - min) / (max - min)})"></s>`).join('')}</div><output id="${id}v"></output></div>`;
const sec = (id, t) => `<h2 class="sec-h" id="${id}">${t}</h2>`;

function buildSettings() {
  $('#settingsBody').innerHTML = `
    ${sec('g-haptics', 'Haptics &amp; audio')}
    ${setRow('Haptics strength', '100% feels the same as with a USB cable.', rng('gain', 25, 200, 5, [[25, '25'], [100, '100'], [200, '200']]))}
    ${setRow('Character', '<span id="charHint"></span>', segs('character', [['authentic', 'Authentic'], ['smooth', 'Smooth']]))}
    ${setRow('Latency', '<span id="latHint"></span>', segs('latency', [['adaptive', 'Auto'], ['reliable', 'Reliable']]))}
    ${setRow('Quiet haptics', 'Very faint effects that Bluetooth would round to silence are sent at the weakest strength instead.', tog('quiet_haptics'))}
    ${setRow('Controller audio', '<span id="audHint"></span>', segs('audio', [['auto', 'Auto'], ['always', 'Always on'], ['off', 'Off']]))}
    ${sec('g-pc', 'PC control')}
    ${setRow('Control the PC with the controller', 'Left stick or touchpad moves the cursor, right stick scrolls, R2 or a touchpad click is a left click, L2 a right click, Cross is Enter, Circle is Esc. Games see an idle controller meanwhile.', tog('pc_control'))}
    ${setRow('Toggle with', '<span id="chordHint"></span>', '<div class="keys" id="chordKeys"></div><button class="btn sm push" id="chordBtn">Change</button><button class="btn sm" id="chordDef">Default</button>', 'row-chord')}
    ${setRow('Pointer speed', 'How fast the sticks move the cursor.', rng('pcspeed', 0.3, 3, 0.1, [[0.3, '0.3'], [1, '1'], [3, '3']]), 'row-speed')}
    ${sec('g-emu', 'Emulators')}
    ${setRow('Motion server (DSU)', 'cemuhook protocol on 127.0.0.1:26760 for Cemu, Dolphin, Azahar and other emulators. Only needed if an emulator is set to DSU, or for gyro in Xbox 360 mode. Off means no extra work at all.', tog('dsu_server'))}
    ${sec('g-notif', 'Notifications')}
    ${setRow('Low battery warning', 'At 20% and 10%: a Windows notification and short clicks in the controller (notifications are hidden in full-screen games).', tog('battery_alerts'))}
    ${sec('g-system', 'System')}
    ${setRow('Turn off with PS × 3', 'Press the PS button three times quickly to switch the controller off. The game sees the presses too, so the Steam overlay may flash.', tog('ps_triple_off'))}
    ${setRow('Start with Windows', 'Starts minimized to the tray when you sign in.', '<button class="toggle" id="autostart" role="switch"><i></i><span></span></button>')}
    ${setRow('Minimize to tray', 'The minimize button hides the window to the notification area. Closing the window quits.', tog('minimize_to_tray'))}
    ${setRow('Administrator rights', '<span id="adminHint"></span>', '<span class="st-word" id="adminState"></span>')}
    ${setRow('Logs and data', 'For troubleshooting: the detailed log, pairing keys and settings.', '<button class="btn sm" id="openLogs">Open logs</button><button class="btn sm" id="openData">Open data</button>')}
    ${sec('g-paired', 'Paired controllers')}<div id="pairedList"></div>`;
  const fill = el => el.style.setProperty('--p', (el.value - el.min) / (el.max - el.min) * 100 + '%');
  $('#gain').oninput = e => { fill(e.target); $('#gainv').textContent = e.target.value + '%'; };
  $('#gain').onchange = e => saveSettings({ haptics_gain: +e.target.value / 100 });
  $('#pcspeed').oninput = e => { fill(e.target); $('#pcspeedv').textContent = (+e.target.value).toFixed(1) + '×'; };
  $('#pcspeed').onchange = e => saveSettings({ pc_speed: +e.target.value });
  $$('[data-tog]').forEach(t => t.onclick = () => saveSettings({ [t.dataset.tog]: !S.settings[t.dataset.tog] }));
  $$('[data-seg]').forEach(s => s.onclick = e => {
    const b = e.target.closest('button'); if (!b) return;
    if (s.dataset.seg === 'latency') saveSettings({ latency: b.dataset.v });
    if (s.dataset.seg === 'character') saveSettings({ haptics_character: b.dataset.v });
    if (s.dataset.seg === 'audio') saveSettings({ speaker: b.dataset.v !== 'off', speaker_auto: b.dataset.v === 'auto' });
  });
  $('#autostart').onclick = async () => { S.autostart = await api.invoke('set_autostart', { on: !S.autostart }); renderSettings(); };
  $('#openLogs').onclick = () => api.invoke('open_logs');
  $('#openData').onclick = () => api.invoke('open_data');
  $('#chordBtn').onclick = () => { if (chordRec === null) { chordRec = 0; api.invoke('chord_recording', { on: true }); } else stopChord(); renderSettings(); };
  $('#chordDef').onclick = () => saveSettings({ pc_chord: 'PS + L2 + R2' });
  markSection();
}

function setToggle(el, on) { el.classList.toggle('on', on); el.querySelector('span').textContent = on ? 'On' : 'Off'; }
function setRange(id, value, text) {
  const el = $('#' + id);
  if (document.activeElement === el) return;
  el.value = value; el.style.setProperty('--p', (el.value - el.min) / (el.max - el.min) * 100 + '%');
  $('#' + id + 'v').textContent = text;
}

function renderSettings() {
  if (!$('#gain')) buildSettings();
  const s = S.settings;
  setRange('gain', Math.round(s.haptics_gain * 100), Math.round(s.haptics_gain * 100) + '%');
  setRange('pcspeed', s.pc_speed, (+s.pc_speed).toFixed(1) + '×');
  $$('[data-tog]').forEach(t => setToggle(t, !!s[t.dataset.tog]));
  setToggle($('#autostart'), !!S.autostart);
  setSeg('[data-seg="latency"]', s.latency);
  setSeg('[data-seg="character"]', s.haptics_character === 'smooth' ? 'smooth' : 'authentic');
  $('#charHint').textContent = s.haptics_character === 'smooth'
    ? 'Filtered above ~1.3 kHz: softer, but rough textures (gravel, rain, engines) feel about 6 dB weaker than on a cable.'
    : 'Like a wired DualSense: no extra filtering, so textures and sharp clicks keep their grit.';
  setSeg('[data-seg="audio"]', !s.speaker ? 'off' : s.speaker_auto ? 'auto' : 'always');
  $('#latHint').textContent = {
    adaptive: 'As fast as a cable while only haptics use the radio; switches to the safe setting by itself while the controller speaker or mic is in use.',
    low: 'Controller buffer 48 (older setting).', balanced: 'Controller buffer 56 (older setting).',
  }[s.latency] || 'Always the safe setting: about 25 ms slower than a cable, but nothing drops even far from the dongle or with lots of Wi-Fi around.';
  $('#audHint').textContent = !s.speaker ? 'Only haptics are sent; the speaker and headphone jack stay silent.' : s.speaker_auto ? 'Speaker audio is sent only while there is some: less radio traffic, faster buttons, no mic dropouts.' : 'Speaker audio is always sent, even silence. Uses the most radio time.';
  markSection();
  $('#row-chord').classList.toggle('dis', !s.pc_control);
  $('#row-speed').classList.toggle('dis', !s.pc_control);
  if (chordRec === null) {
    $('#chordKeys').className = 'keys';
    $('#chordKeys').innerHTML = keycaps(s.pc_chord);
    $('#chordBtn').textContent = 'Change';
    $('#chordHint').textContent = 'Hold together. Two short taps turn it on, one turns it off.';
  } else {
    $('#chordBtn').textContent = 'Cancel';
    $('#chordHint').textContent = 'Hold 2 to 4 buttons on the controller, then release.';
  }
  $('#chordDef').style.display = s.pc_chord !== 'PS + L2 + R2' && chordRec === null ? '' : 'none';
  $('#adminState').innerHTML = S.elevated ? '<i class="d"></i>Active' : '<i class="d warn"></i>Off';
  $('#adminHint').textContent = S.elevated ? 'PC control works in every window, including admin apps.' : 'Restart the bridge and accept the prompt, otherwise PC control can’t click in admin windows.';
  const pl = S.paired.length ? S.paired.map(a => {
    const i = S.slots.findIndex(v => v.addr === a), on = i >= 0 && S.slots[i].connected;
    return setRow(`<span class="paired-addr">${esc(a)}</span>`, i >= 0 ? `Player ${i + 1}${on ? ', connected' : ''}` : 'Not connected', `<button class="btn sm push" data-forget="${esc(a)}">Forget</button>`);
  }).join('') : setRow('None yet', 'Use “Pair a controller” on the Controllers page.', '');
  if ($('#pairedList').dataset.h !== pl) {
    $('#pairedList').dataset.h = pl; $('#pairedList').innerHTML = pl;
    $$('[data-forget]').forEach(b => b.onclick = () => { forgetAddr = b.dataset.forget; $('#forgetText').textContent = `${forgetAddr} will be disconnected and has to be paired again to use it.`; $('#forgetModal').classList.add('on'); });
  }
}
const keycaps = chord => chord.split(' + ').map(k => `<span class="key">${esc(k)}</span>`).join('<span class="plus">+</span>');

function stopChord() { chordRec = null; api.invoke('chord_recording', { on: false }); }

function renderLog() {
  const h = S.events.length ? S.events.slice().reverse().map(e => `<div class="ev"><time>${esc(e.time)}</time><i class="d ${e.kind === 'good' ? '' : e.kind}"></i><span>${esc(e.text)}</span></div>`).join('') : '<div class="empty-list">Nothing yet.</div>';
  if ($('#log').dataset.h !== h) { $('#log').dataset.h = h; $('#log').innerHTML = h; }
}

function renderModals() {
  const p = S.pairing;
  $('#pairModal').classList.toggle('on', !!p);
  if (p) $('#pairStatus').textContent = p.found ? `Found ${p.found}, pairing…` : `Searching… ${p.secs_left} s`;
}

// ---------------------------------------------------------------- live input
const axes = {};
function mkAxes(id, names) { $(id).innerHTML = names.map(n => `<div class="axis"><div class="k">${n}</div><div class="v">0.00</div><div class="meter"><i></i></div></div>`).join(''); axes[id] = $$(id + ' .axis'); }
mkAxes('#gyro', ['Pitch', 'Yaw', 'Roll']); mkAxes('#accel', ['X', 'Y', 'Z']);
function setAxis(el, v, range) {
  el.querySelector('.v').textContent = signed(v);
  const f = Math.max(-1, Math.min(1, v / range)) * 50, m = el.querySelector('i');
  m.style.left = (f < 0 ? 50 + f : 50) + '%'; m.style.width = Math.abs(f) + '%';
}
const signed = v => (v < -0.005 ? '−' : v > 0.005 ? '+' : '') + Math.abs(v).toFixed(2);
const btnEls = [...Array(19)].map((_, i) => document.getElementById('b' + i));

function onInput() {
  // chord recording for PC control: the most buttons held at once, then all released
  if (chordRec !== null) {
    const now = pads.reduce((m, p) => m | (p ? p.buttons : 0), 0);
    const pc = x => x.toString(2).replace(/0/g, '').length;
    const max = pc(now) > pc(chordRec) ? now : chordRec;
    chordRec = max;
    if (now === 0 && pc(max) >= 2) {
      api.invoke('chord_name', { mask: max }).then(name => { stopChord(); saveSettings({ pc_chord: name }); });
      chordRec = null;
    } else if (page === 'settings' && max) {
      api.invoke('chord_name', { mask: max }).then(name => { if (chordRec !== null) { $('#chordKeys').className = 'keys rec'; $('#chordKeys').innerHTML = keycaps(name); } });
    }
  }
  if (S && page === 'controllers') renderSlots();
  const p = pads[sel];
  if (!p || page !== 'controllers') return;
  const b = p.buttons;
  btnEls.forEach((el, i) => el && el.classList.toggle('on', !!(b & (1 << i))));
  const off = v => (v - 128) / 128 * 10, ax = v => (v - 128) / 127;
  $('#ls').setAttribute('transform', `translate(${off(p.lx)} ${off(p.ly)})`);
  $('#rs').setAttribute('transform', `translate(${off(p.rx)} ${off(p.ry)})`);
  const dot = (el, x, y) => { el.style.left = 50 + ax(x) * 43 + '%'; el.style.top = 50 + ax(y) * 43 + '%'; };
  dot($('#lsDot'), p.lx, p.ly); dot($('#rsDot'), p.rx, p.ry);
  $('#lsX').textContent = 'x ' + signed(ax(p.lx)); $('#lsY').textContent = 'y ' + signed(-ax(p.ly));
  $('#rsX').textContent = 'x ' + signed(ax(p.rx)); $('#rsY').textContent = 'y ' + signed(-ax(p.ry));
  $('#l2bar').style.width = (p.l2 / 2.55) + '%'; $('#r2bar').style.width = (p.r2 / 2.55) + '%';
  $('#l2val').textContent = p.l2; $('#r2val').textContent = p.r2;
  p.touch.forEach((t, i) => {
    const f = $('#f' + i);
    if (!t) { f.setAttribute('opacity', 0); return; }
    f.setAttribute('opacity', 1); f.setAttribute('cx', 238 + t[0] / 1919 * 166); f.setAttribute('cy', 66 + t[1] / 1079 * 96);
  });
  const low = p.battery <= 15 && !p.charging && !p.full;
  $('#batVal').innerHTML = `${p.battery}<small>%</small>`;
  $('#batVal').classList.toggle('low', low);
  $('#batNote').textContent = p.full ? 'Full' : p.charging ? 'Charging' : 'On battery';
  if (axes['#gyro']) { p.gyro.forEach((v, i) => setAxis(axes['#gyro'][i], v, 250)); p.accel.forEach((v, i) => setAxis(axes['#accel'][i], v, 2)); }
  renderMeta();
}

// ---------------------------------------------------------------- helpers
let tt;
function toast(text, kind = 'good') {
  $('#toastText').textContent = text;
  $('#toastDot').className = 'd' + (kind === 'warn' ? ' warn' : kind === 'bad' ? ' bad' : '');
  $('#toast').classList.add('on'); clearTimeout(tt); tt = setTimeout(() => $('#toast').classList.remove('on'), 3200);
}
function fmtDur(s) { const h = s / 3600 | 0, m = s / 60 % 60 | 0; return h ? `${h} h ${m} min` : m ? `${m} min ${s % 60} s` : `${s} s`; }
function fmtClock(s) { return `${s / 60 | 0}:${String(s % 60).padStart(2, '0')}`; }
function fmtUp(s) { const h = s / 3600 | 0, m = s / 60 % 60 | 0, x = String(s % 60).padStart(2, '0'); return h ? `${h}:${String(m).padStart(2, '0')}:${x}` : `${m}:${x}`; }

// ---------------------------------------------------------------- demo without Tauri
// Demo mode (a plain browser) takes URL parameters, for the README screenshots:
// ?page=settings|profiles|activity  &tab=motion|link  &slot=0..3  &pair  &game  &scroll=g-pc
if (!TAURI) setTimeout(() => {
  if (DEMO.has('slot')) { sel = +DEMO.get('slot'); render(); }
  if (DEMO.has('page')) go(DEMO.get('page'));
  if (DEMO.has('tab')) document.querySelector(`#ctabs [data-tab="${DEMO.get('tab')}"]`)?.click();
  if (DEMO.has('scroll')) { const el = document.getElementById(DEMO.get('scroll')); if (el) $('#sheet').scrollTop = el.offsetTop - $('#sheet').offsetTop; }
}, 100);

function demoApi() {
  const handlers = {};
  const st = {
    version: '0.3.2-demo', elevated: true, autostart: true,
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
  if (DEMO.has('pair')) st.pairing = { secs_left: 27, found: null };
  if (DEMO.has('game')) {
    st.mode = { name: 'Xbox 360', by: 'eldenring.exe' };
    st.events.push({ time: '03:12:05', kind: 'good', text: 'eldenring.exe started — switching controllers to Xbox 360.' });
  }
  if (DEMO.get('page') === 'activity') st.events = [
    { time: '02:41:58', kind: 'good', text: 'Dongle ready (02:00:00:DA:00:01). Press the PS button on a paired controller.' },
    ...st.events,
    { time: '03:12:05', kind: 'good', text: 'eldenring.exe started — switching controllers to Xbox 360.' },
    { time: '04:20:11', kind: 'warn', text: 'P1: controller battery low — 20%. Plug it in soon.' },
    { time: '04:38:47', kind: 'good', text: 'eldenring.exe closed — back to DualSense.' },
  ];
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
      if (c === 'pair' && !DEMO.has('pair')) { st.pairing = { secs_left: 40, found: null }; handlers.state?.(st); setTimeout(() => { st.pairing = null; handlers.state?.(st); }, 4000); }
      if (c === 'cancel_pair') { st.pairing = null; handlers.state?.(st); }
    },
    listen: (e, f) => { handlers[e] = f; },
    win: { minimize: noop, toggleMaximize: noop, close: noop },
  };
}
