const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { JSDOM } = require('jsdom');

function mount(t, { classic = false, active = false, system = 'es', language = 'auto' } = {}) {
  const dom = new JSDOM('<button class="bx-header-settings-button"></button>', {
    url: classic ? 'https://www.xbox.com/es-ES/play' : 'https://play.xbox.com/es-ES',
    runScripts: 'outside-only', pretendToBeVisual: true
  });
  const w = dom.window;
  const closeWindow = w.close.bind(w);
  t.after(() => {
    w.dispatchEvent(new w.CustomEvent('the-box:stream-state', { detail: { active: false } }));
    closeWindow();
  });
  w.requestAnimationFrame = fn => { w.nextFrame = fn; return 1; };
  w.cancelAnimationFrame = () => { w.nextFrame = null; };
  w.RTCPeerConnection = class extends w.EventTarget {
    setLocalDescription(desc) { return desc.sdp; }
    setRemoteDescription(desc) { return desc.sdp; }
  };
  w.navigator.getGamepads = () => w.pads || [];
  const messages = [];
  w.ipc = { postMessage: value => messages.push(JSON.parse(value)) };
  w.__THE_BOX_SYSTEM_LANG__ = system;
  const config = {
    ui_language: language, site_locale: 'es-ES', stream_locale: 'es-ES',
    portal_mode: classic ? 'classic_better_xcloud' : 'play_xbox',
    preferred_region: 'EastUS', max_video_bitrate_kbps: 22000,
    remote_play_codec_profile: 'low', remote_play_max_video_bitrate_kbps: 13000
  };
  w.__THE_BOX_CONFIG__ = config;
  w.__THE_BOX_BX_ACTIVE__ = active;
  let root;
  const attach = w.Element.prototype.attachShadow;
  w.Element.prototype.attachShadow = function (opts) { return root = attach.call(this, opts); };
  for (const file of ['i18n', 'bx_bridge', 'the_box_core', 'overlay_ui']) {
    w.eval(fs.readFileSync('assets/js/' + file + '.js', 'utf8'));
  }
  w.dispatchEvent(new w.Event('the-box:toggle-panel'));
  w.__THE_BOX_ON_HOST__({ type: 'state_sync', config });
  w.HTMLElement.prototype.scrollIntoView = () => {};
  return { w, messages, root, el: id => root.getElementById(id) };
}

function pressKey(w, key, init = {}) {
  const target = w.document.activeElement || w.document.body;
  const event = new w.KeyboardEvent('keydown', {
    key, bubbles: true, cancelable: true, composed: true, ...init
  });
  target.dispatchEvent(event);
  return event;
}

function padSetup(w) {
  w.document.hasFocus = () => true;
  const pad = {
    id: 'test', connected: true, axes: [0, 0],
    buttons: Array.from({ length: 17 }, () => ({ pressed: false }))
  };
  w.pads = [pad];
  let now = 100;
  const tap = button => {
    for (const b of pad.buttons) b.pressed = false;
    pad.buttons[button].pressed = true;
    w.nextFrame(now);
    now += 40;
    if (!w.nextFrame) return;
    for (const b of pad.buttons) b.pressed = false;
    w.nextFrame(now);
    now += 40;
  };
  return tap;
}

test('controller reaches footer actions with inverted focus and A activates them', t => {
  const { w, el, messages } = mount(t);
  const tap = padSetup(w);
  w.confirm = () => true;
  w.__THE_BOX_DEFAULTS__ = { ...w.__THE_BOX_CONFIG__, ui_language: 'auto', site_locale: 'es-ES' };

  assert(el('modeSel').closest('.row').classList.contains('active'));
  assert.equal(el('resetBtn').classList.contains('active'), false);
  assert.equal(el('saveBtn').classList.contains('active'), false);

  // Up from the first row wraps to the last navigable item: Save.
  tap(12);
  assert(el('saveBtn').classList.contains('active'));
  assert.equal(el('resetBtn').classList.contains('active'), false);
  assert.equal(el('modeSel').closest('.row').classList.contains('active'), false);
  assert.equal(el('panelDesc').textContent, w.__THE_BOX_I18N__.text('descSave'));
  assert.equal(el('saveBtn').getAttribute('data-desc'), 'descSave');

  // Up again reaches Reset, Down returns to Save.
  tap(12);
  assert(el('resetBtn').classList.contains('active'));
  assert.equal(el('panelDesc').textContent, w.__THE_BOX_I18N__.text('descReset'));
  tap(13);
  assert(el('saveBtn').classList.contains('active'));

  const count = messages.length;
  tap(0);
  assert.equal(messages.length, count + 1);
  assert.equal(messages.at(-1).cmd, 'update_config');
  assert.equal(messages.at(-1).config.portal_mode, 'play_xbox');

  // Reset also activates with A.
  tap(12);
  assert(el('resetBtn').classList.contains('active'));
  tap(0);
  assert.equal(messages.at(-1).cmd, 'update_config');
  assert.equal(messages.at(-1).config.portal_mode, 'play_xbox');

  // LB/RB still switch tabs from footer focus and restore row navigation.
  tap(5);
  assert(el('videoTab').classList.contains('active'));
  assert(el('resSel').closest('.row').classList.contains('active'));
  assert.equal(el('saveBtn').classList.contains('active'), false);
  tap(4);
  assert(el('streamTab').classList.contains('active'));

  // B still closes.
  tap(1);
  assert(el('panel').classList.contains('hidden'));
});

test('keyboard reaches footer actions, activates with Enter and returns to tabs', t => {
  const { w, el, messages } = mount(t);
  w.confirm = () => true;
  w.__THE_BOX_DEFAULTS__ = { ...w.__THE_BOX_CONFIG__, ui_language: 'auto', site_locale: 'es-ES' };

  // Return from the first row to the active tab with ArrowUp.
  let event = pressKey(w, 'ArrowUp');
  assert.equal(event.defaultPrevented, true);
  assert.equal(w.document.activeElement, el('panel').getRootNode().host);
  assert.equal(el('streamTab').getRootNode().activeElement, el('streamTab'));
  assert.equal(el('panelDesc').textContent, w.__THE_BOX_I18N__.text('descSectionGeneral'));

  // ArrowDown on the focused tab enters its rows again.
  pressKey(w, 'ArrowDown');
  assert(el('modeSel').closest('.row').classList.contains('active'));

  // End selects the last navigable item: the primary Save button.
  pressKey(w, 'End');
  assert(el('saveBtn').classList.contains('active'));
  assert.equal(el('saveBtn').getRootNode().activeElement, el('saveBtn'));
  assert.equal(el('panelDesc').textContent, w.__THE_BOX_I18N__.text('descSave'));

  // ArrowUp moves to Reset, ArrowDown back to Save.
  pressKey(w, 'ArrowUp');
  assert(el('resetBtn').classList.contains('active'));
  pressKey(w, 'ArrowDown');
  assert(el('saveBtn').classList.contains('active'));

  // Enter activates Save without native double activation.
  const count = messages.length;
  event = pressKey(w, 'Enter');
  assert.equal(event.defaultPrevented, true);
  assert.equal(messages.length, count + 1);
  assert.equal(messages.at(-1).cmd, 'update_config');

  // Home returns to the first row.
  pressKey(w, 'Home');
  assert(el('modeSel').closest('.row').classList.contains('active'));

  // Last row ArrowDown enters the footer, walking through Reset to Save.
  pressKey(w, 'End');
  assert(el('saveBtn').classList.contains('active'));
  el('modeSel').focus();
  // Focus sync puts the first row active; travel down past the last row.
  pressKey(w, 'Home');
  for (let i = 0; i < 6; i++) pressKey(w, 'ArrowDown');
  assert(el('resetBtn').classList.contains('active'));
  pressKey(w, 'ArrowDown');
  assert(el('saveBtn').classList.contains('active'));

  // Enter on Reset calls confirm and applies defaults.
  pressKey(w, 'ArrowUp');
  assert(el('resetBtn').classList.contains('active'));
  event = pressKey(w, 'Enter');
  assert.equal(event.defaultPrevented, true);
  assert.equal(messages.at(-1).cmd, 'update_config');
  assert.equal(messages.at(-1).config.ui_language, 'auto');

  // Escape still closes the panel.
  event = pressKey(w, 'Escape');
  assert.equal(event.defaultPrevented, true);
  assert(el('panel').classList.contains('hidden'));
});

test('HUD shortcut and reopening F9 keep the hidden HUD control visually in sync', t => {
  const { w, el } = mount(t);
  assert.equal(el('hudChk').checked, false);
  assert.equal(el('hudChkVal').textContent, 'Desactivado');

  // Shortcut while the panel is open updates the hidden checkbox label.
  let event = pressKey(w, 's', { ctrlKey: true, shiftKey: true });
  assert.equal(event.defaultPrevented, true);
  assert.equal(el('hudChk').checked, true);
  assert.equal(el('hudChkVal').textContent, 'Activado');
  assert(!el('hud').classList.contains('hidden'));

  // Close, toggle again with the shortcut, then reopen with F9.
  pressKey(w, 'F9');
  assert(el('panel').classList.contains('hidden'));
  pressKey(w, 's', { ctrlKey: true, shiftKey: true });
  assert.equal(el('hudChk').checked, false);
  assert.equal(el('hudChkVal').textContent, 'Desactivado');

  pressKey(w, 'F9');
  assert(!el('panel').classList.contains('hidden'));
  assert.equal(el('hudChk').checked, false);
  assert.equal(el('hudChkVal').textContent, 'Desactivado');

  // Host state sync while hidden also refreshes on F9.
  pressKey(w, 'F9');
  w.__THE_BOX_ON_HOST__({ type: 'state_sync', config: { ...w.__THE_BOX_CONFIG__, show_stats_hud: true } });
  pressKey(w, 'F9');
  assert.equal(el('hudChk').checked, true);
  assert.equal(el('hudChkVal').textContent, 'Activado');
});

test('incoming HUD state with F9 closed avoids hidden panel controls until reopened', t => {
  const { w, root, el } = mount(t);
  pressKey(w, 'F9');
  assert(el('panel').classList.contains('hidden'));
  assert.equal(el('hudChk').checked, false);
  assert.equal(el('hudChkVal').textContent, 'Desactivado');

  const hiddenIds = new Set(Array.from(root.querySelectorAll('#panel [id]'), node => node.id));
  const lookedUp = [];
  const getById = root.getElementById.bind(root);
  root.getElementById = id => { lookedUp.push(id); return getById(id); };

  w.__THE_BOX_ON_HOST__({ type: 'state_sync', config: { ...w.__THE_BOX_CONFIG__, show_stats_hud: true } });

  // Incoming host state updates the HUD while the panel stays closed without
  // querying or mutating any control hidden inside it.
  assert(!getById('hud').classList.contains('hidden'));
  assert.deepEqual(lookedUp.filter(id => hiddenIds.has(id)), []);
  assert.equal(getById('hudChk').checked, false);
  assert.equal(getById('hudChkVal').textContent, 'Desactivado');

  // Reopening F9 refreshes the controls from the synced state.
  pressKey(w, 'F9');
  assert(!el('panel').classList.contains('hidden'));
  assert.equal(el('hudChk').checked, true);
  assert.equal(el('hudChkVal').textContent, 'Activado');
});

test('fastest region and useRegion update the hidden select and visible value text', t => {
  const { w, el, root } = mount(t);
  w.__THE_BOX_ON_HOST__({
    type: 'state_sync',
    config: w.__THE_BOX_CONFIG__,
    discovered_regions: [{ name: 'ChileCentral' }]
  });
  el('fastBtn').click();
  w.__THE_BOX_ON_HOST__({ type: 'ping_results', results: [
    { id: 'EastUS', latency_ms: 9 }, { id: 'ChileCentral', latency_ms: 15 }
  ] });
  assert.equal(el('regionSel').value, 'ChileCentral');
  assert.match(el('regionSelVal').textContent, /Chile Central/);

  const button = root.querySelector('#pingBody tr[data-region="EastUS2"] button');
  button.click();
  assert.equal(el('regionSel').value, 'EastUS2');
  assert.match(el('regionSelVal').textContent, /East US 2/);
  assert.equal(el('regionSelVal').textContent, el('regionSel').options[el('regionSel').selectedIndex].textContent);
});

test('keyboard arrows on tabs and fields stay inside the menu and never reach the portal', t => {
  const { w, el } = mount(t);
  const leaked = [];
  const listen = event => leaked.push(event.key);
  w.addEventListener('keydown', listen, true);
  w.addEventListener('keydown', listen);
  w.document.addEventListener('keydown', listen, true);
  w.document.addEventListener('keydown', listen);

  // Focus a tab: arrows switch tabs, Up stays inside, Down enters the tab.
  el('streamTab').focus();
  let event = pressKey(w, 'ArrowRight');
  assert.equal(event.defaultPrevented, true);
  assert(el('videoTab').classList.contains('active'));
  assert.equal(el('resSel').value, 'auto');

  // ArrowDown on the focused tab selects that tab and focuses its first field.
  event = pressKey(w, 'ArrowDown');
  assert.equal(event.defaultPrevented, true);
  assert(el('resSel').closest('.row').classList.contains('active'));
  assert.equal(el('videoTab').getRootNode().activeElement, el('resSel'));

  // ArrowRight on a field adjusts it and updates its visible label.
  event = pressKey(w, 'ArrowRight');
  assert.equal(event.defaultPrevented, true);
  assert.equal(el('resSel').value, 'p720');
  assert.equal(el('resSelVal').textContent, '720p');

  // Text field arrows keep caret default but do not leak to the portal.
  pressKey(w, 'ArrowLeft');
  pressKey(w, 'Enter');
  el('streamTab').click();
  el('localeInput').focus();
  assert.equal(el('localeInput').value, 'es-ES');
  event = pressKey(w, 'ArrowLeft');
  assert.equal(event.defaultPrevented, false);
  assert(el('localeInput').closest('.row').classList.contains('active'));
  assert.equal(el('uiLang').value, 'auto');

  // Move out of the text field before using End to reach the footer.
  pressKey(w, 'ArrowDown');
  // Footer focus consumes unused horizontal arrows as well.
  pressKey(w, 'End');
  assert(el('saveBtn').classList.contains('active'));
  event = pressKey(w, 'ArrowLeft');
  assert.equal(event.defaultPrevented, true);
  assert(el('saveBtn').classList.contains('active'));

  // Enter in the panel and Escape are consumed too.
  pressKey(w, 'Enter');
  pressKey(w, 'Escape');

  w.removeEventListener('keydown', listen, true);
  w.removeEventListener('keydown', listen);
  w.document.removeEventListener('keydown', listen, true);
  w.document.removeEventListener('keydown', listen);
  assert.deepEqual(leaked, []);
});
