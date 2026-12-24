const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { JSDOM } = require('jsdom');

function mount(t, classic, active, system = 'es', language = 'auto') {
  const dom = new JSDOM('<button class="bx-header-settings-button"></button>', {
    url: classic ? 'https://www.xbox.com/es-ES/play' : 'https://play.xbox.com/es-ES',
    runScripts: 'outside-only', pretendToBeVisual: true
  });
  const w = dom.window;
  // bx_bridge.js replaces window.close on portal pages; keep jsdom's original
  // teardown so pending display timers and windows are actually released.
  const closeWindow = w.close.bind(w);
  t.after(() => {
    stream(w, false);
    closeWindow();
  });
  // Drive animation frames explicitly, without a real display timer.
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
    ui_language: language, site_locale: 'fr-FR', stream_locale: 'ja-JP',
    start_fullscreen: false,
    portal_mode: classic ? 'classic_better_xcloud' : 'play_xbox',
    preferred_region: 'EastUS', max_video_bitrate_kbps: 22000,
    remote_play_codec_profile: 'low', remote_play_max_video_bitrate_kbps: 13000
  };
  w.__THE_BOX_CONFIG__ = config;
  w.__THE_BOX_BX_ACTIVE__ = active;
  w.localStorage.BetterXcloud = '{"server.region":"JAPANEAST","custom":123}';
  let root;
  const attach = w.Element.prototype.attachShadow;
  w.Element.prototype.attachShadow = function (opts) { return root = attach.call(this, opts); };
  for (const file of ['i18n', 'bx_bridge', 'the_box_core', 'overlay_ui']) {
    w.eval(fs.readFileSync('assets/js/' + file + '.js', 'utf8'));
  }
  w.dispatchEvent(new w.Event('the-box:toggle-panel'));
  w.__THE_BOX_ON_HOST__({ type: 'state_sync', config });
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

test('classic keeps BX storage, native profiles and a direct settings shortcut', t => {
  const { w, messages, el } = mount(t, true, true);
  assert.equal(w.localStorage.BetterXcloud, '{"server.region":"JAPANEAST","custom":123}');
  assert(el('panel').classList.contains('bx-active'));
  for (const id of ['bitrateRange', 'regionSel', 'rpCodec', 'mkbSel']) assert(el(id).closest('.native-only'));
  el('bitrateRange').value = '500';
  el('rpCodec').value = 'high';
  el('saveBtn').click();
  assert.equal(messages.at(-1).config.max_video_bitrate_kbps, 22000);
  assert.equal(messages.at(-1).config.remote_play_codec_profile, 'low');
  let opened = false;
  w.document.querySelector('button').onclick = () => { opened = true; };
  el('bxOpen').click();
  assert(opened);
  assert(el('panel').classList.contains('hidden'));
});

for (const classic of [false, true]) {
  test(classic ? 'classic fallback restores native controls' : 'modern preserves the high bitrate on portal switch', t => {
    const { w, el, messages } = mount(t, classic, false);
    assert(!el('panel').classList.contains('bx-active'));
    el('modeSel').value = 'classic_better_xcloud';
    el('rpBitrate').value = '0';
    el('saveBtn').click();
    assert.equal(messages.at(-1).config.max_video_bitrate_kbps, 22000);
    assert.equal(messages.at(-1).config.remote_play_max_video_bitrate_kbps, 0);
    w.dispatchEvent(new w.CustomEvent('the-box:stream-state', { detail: { active: true } }));
    assert(el('pill').classList.contains('streaming'));
  });
}

test('fastest uses only available regions and waits for save', t => {
  const { w, messages, el } = mount(t, false, false);
  w.__THE_BOX_ON_HOST__({ type: 'state_sync', config: w.__THE_BOX_CONFIG__, discovered_regions: [{ name: 'ChileCentral' }] });
  el('fastBtn').click();
  w.__THE_BOX_ON_HOST__({ type: 'ping_results', results: [
    { id: 'EastUS', latency_ms: 9 }, { id: 'ChileCentral', latency_ms: 15 }
  ] });
  assert.equal(el('regionSel').value, 'ChileCentral');
  assert.equal(messages.at(-1).cmd, 'ping_regions');
  el('saveBtn').click();
  assert.equal(messages.at(-1).config.preferred_region, 'ChileCentral');
});

test('Cloud and Remote Play negotiate separate caps, BX receives untouched SDP', t => {
  const sample = { type: 'offer', sdp: 'm=video 9 UDP/TLS/RTP/SAVPF 96\\r\\n' };
  const { w } = mount(t, false, false);
  assert.match(new w.RTCPeerConnection().setLocalDescription(sample), /b=AS:22000/);
  w.history.replaceState({}, '', '/es-es/remoteplay');
  assert.match(new w.RTCPeerConnection().setRemoteDescription(sample), /b=AS:13000/);
  const bx = mount(t, true, true).w;
  assert.equal(new bx.RTCPeerConnection().setLocalDescription(sample), sample.sdp);
});

test('F9 consumes controller input, changes tabs and releases control on close', t => {
  const { w, el } = mount(t, false, false);
  w.document.hasFocus = () => true;
  w.HTMLElement.prototype.scrollIntoView = () => {};
  const pad = { id: 'test', connected: true, axes: [1, 0], buttons: Array.from({ length: 17 }, () => ({ pressed: false })) };
  w.pads = [pad];
  pad.buttons[5].pressed = true;
  assert.equal(w.navigator.getGamepads()[0].buttons[5].pressed, false);
  w.nextFrame(100);
  assert(el('videoTab').classList.contains('active'));
  pad.buttons[5].pressed = false;
  w.nextFrame(200);
  assert(el('videoTab').classList.contains('active'));
  pad.buttons[5].pressed = true;
  w.nextFrame(300);
  assert(el('regionsTab').classList.contains('active'));
  pad.buttons[5].pressed = false;
  w.nextFrame(400);
  pad.buttons[1].pressed = true;
  w.nextFrame(500);
  assert(el('panel').classList.contains('hidden'));
  assert.equal(w.nextFrame, null);
  assert.equal(w.navigator.getGamepads()[0], pad);
  assert.equal(pad.buttons[1].pressed, true);
});

test('during a game a save does not reload or navigate away', t => {
  const { w, el, messages } = mount(t, false, false);
  w.dispatchEvent(new w.CustomEvent('the-box:stream-state', { detail: { active: true } }));
  el('saveBtn').click();
  assert.equal(messages.at(-1).reload, false);
  const count = messages.length;
  el('modeSel').value = 'classic_better_xcloud';
  el('saveBtn').click();
  assert.equal(messages.length, count);
});

test('display language follows Windows and switches independently during a game', t => {
  const { w, el, messages } = mount(t, true, true, 'pt-BR');
  assert.equal(el('uiLang').value, 'auto');
  assert.equal(el('saveBtn').textContent, 'Salvar alterações');
  assert.equal(el('regionsTab').textContent, 'Rede');
  w.dispatchEvent(new w.CustomEvent('the-box:stream-state', { detail: { active: true } }));
  for (const [lang, label, hint] of [
    ['en', 'Save changes', 'Same as Cloud'], ['es', 'Guardar cambios', 'Igual que Cloud'],
    ['auto', 'Salvar alterações', 'Igual ao Cloud']
  ]) {
    el('uiLang').value = lang;
    el('uiLang').dispatchEvent(new w.Event('change', { bubbles: true }));
    el('saveBtn').click();
    const { config, reload } = messages.at(-1);
    assert.equal(config.ui_language, lang);
    assert.equal(config.site_locale, 'fr-FR');
    assert.equal(config.stream_locale, 'ja-JP');
    assert.equal(reload, false);
    w.__THE_BOX_ON_HOST__({ type: 'state_sync', config });
    assert.equal(el('saveBtn').textContent, label);
    assert.equal(el('rpBitrate').placeholder, hint);
    assert(!el('panel').classList.contains('hidden'));
    assert(!el('panel').textContent.includes('{{'));
    assert(el('pill').classList.contains('streaming'));
  }
});

test('explicit language overrides Windows with no change to the Xbox portal', t => {
  const { el, w } = mount(t, false, false, 'es', 'en');
  assert.equal(el('streamTab').textContent, 'General');
  assert.equal(el('videoTab').textContent, 'Video');
  assert.equal(el('localeInput').value, 'fr-FR');
  assert.equal(el('closeBtn').title, 'Close (Esc)');
  assert.equal(el('rpBitrate').placeholder, 'Same as Cloud');
  assert.equal(w.__THE_BOX_I18N__.text('timeout'), 'Request timed out');
  assert.equal(el('regionSel').options[0].textContent, 'Default (automatic)');
});

test('keyboard switches tabs and moves the row selection', t => {
  const { w, el, root } = mount(t, false, false);
  w.HTMLElement.prototype.scrollIntoView = () => {};
  el('streamTab').focus();
  let event = pressKey(w, 'ArrowRight');
  assert.equal(event.defaultPrevented, true);
  assert(el('videoTab').classList.contains('active'));
  assert.equal(el('videoTab').getAttribute('aria-selected'), 'true');
  assert.equal(el('streamTab').getAttribute('aria-selected'), 'false');
  assert(!el('panel-video').classList.contains('hidden'));
  assert(el('panel-stream').classList.contains('hidden'));
  assert.equal(el('panelDesc').textContent, w.__THE_BOX_I18N__.text('descSectionVideo'));

  pressKey(w, 'ArrowRight');
  assert(el('regionsTab').classList.contains('active'));
  pressKey(w, 'ArrowLeft');
  assert(el('videoTab').classList.contains('active'));
  pressKey(w, 'ArrowLeft');
  assert(el('streamTab').classList.contains('active'));

  pressKey(w, 'End');
  assert(el('perfTab').classList.contains('active'));
  assert.equal(root.activeElement, el('perfTab'));
  pressKey(w, 'Home');
  assert(el('streamTab').classList.contains('active'));
  assert.equal(root.activeElement, el('streamTab'));

  pressKey(w, 'ArrowDown');
  assert(el('modeSel').closest('.row').classList.contains('active'));
  assert.equal(el('panelDesc').textContent, w.__THE_BOX_I18N__.text('descPortal'));
  pressKey(w, 'ArrowDown');
  assert(el('uiLang').closest('.row').classList.contains('active'));
  pressKey(w, 'ArrowDown');
  assert(el('localeInput').closest('.row').classList.contains('active'));
  pressKey(w, 'ArrowUp');
  assert(el('uiLang').closest('.row').classList.contains('active'));
  pressKey(w, 'End');
  assert(el('saveBtn').classList.contains('active'));
  assert.equal(el('saveBtn').getAttribute('data-desc'), 'descSave');
  pressKey(w, 'ArrowDown');
  assert(el('modeSel').closest('.row').classList.contains('active'));
  pressKey(w, 'ArrowUp');
  assert.equal(root.activeElement, el('streamTab'));
  pressKey(w, 'ArrowDown');
  assert(el('modeSel').closest('.row').classList.contains('active'));
  pressKey(w, 'Home');
  assert(el('modeSel').closest('.row').classList.contains('active'));
});

test('keyboard adjusts controls and only defers to text fields', t => {
  const { w, el, messages } = mount(t, false, false);
  w.HTMLElement.prototype.scrollIntoView = () => {};
  assert(el('modeSel').closest('.row').classList.contains('active'));

  pressKey(w, 'ArrowDown');
  assert(el('uiLang').closest('.row').classList.contains('active'));
  let event = pressKey(w, 'ArrowRight');
  assert.equal(event.defaultPrevented, true);
  assert.equal(el('uiLang').value, 'es');
  assert.equal(el('uiLangVal').textContent, 'Español');
  pressKey(w, 'ArrowLeft');
  assert.equal(el('uiLang').value, 'auto');

  pressKey(w, 'ArrowDown');
  assert(el('localeInput').closest('.row').classList.contains('active'));
  event = pressKey(w, 'ArrowLeft');
  assert.equal(event.defaultPrevented, false);
  el('localeInput').value = 'en-US';
  el('localeInput').dispatchEvent(new w.Event('input', { bubbles: true }));

  pressKey(w, 'ArrowDown');
  assert(el('startFullscreen').closest('.row').classList.contains('active'));
  pressKey(w, 'ArrowRight');
  assert.equal(el('startFullscreen').checked, true);
  assert.equal(el('startFullscreenVal').textContent, 'Activado');

  el('videoTab').focus();
  pressKey(w, 'ArrowDown');
  assert(el('videoTab').classList.contains('active'));
  assert.equal(el('resSel').value, 'auto');
  pressKey(w, 'ArrowRight');
  assert.equal(el('resSel').value, 'p720');
  assert.equal(el('resSelVal').textContent, '720p');
  pressKey(w, 'ArrowDown');
  assert.equal(el('codecSel').value, 'default');
  pressKey(w, 'ArrowRight');
  assert.equal(el('codecSel').value, 'high');
  assert.equal(el('codecSelVal').textContent, 'Alto (4d)');
  pressKey(w, 'ArrowDown');
  assert.equal(el('bitrateRange').value, '22000');
  pressKey(w, 'ArrowRight');
  assert.equal(el('bitrateRange').value, '22500');
  assert.equal(el('bitrateVal').textContent, '22500 kbps');
  pressKey(w, 'ArrowLeft');
  assert.equal(el('bitrateRange').value, '22000');
  pressKey(w, 'ArrowDown');
  const enter = pressKey(w, 'Enter');
  assert.equal(enter.defaultPrevented, true);
  assert.equal(el('ipv6Chk').checked, true);
  assert.equal(el('ipv6ChkVal').textContent, 'Activado');

  el('saveBtn').click();
  const cfg = messages.at(-1).config;
  assert.equal(cfg.ui_language, 'auto');
  assert.equal(cfg.site_locale, 'en-US');
  assert.equal(cfg.start_fullscreen, true);
  assert.equal(cfg.stream_resolution, 'p720');
  assert.equal(cfg.codec_profile, 'high');
  assert.equal(cfg.max_video_bitrate_kbps, 22000);
  assert.equal(cfg.prefer_ipv6, true);
});

test('Better xCloud hides the video tab and keeps native controls out of navigation', t => {
  const { w, el } = mount(t, true, true);
  w.document.hasFocus = () => true;
  w.HTMLElement.prototype.scrollIntoView = () => {};
  const pad = { id: 'test', connected: true, axes: [0, 0], buttons: Array.from({ length: 17 }, () => ({ pressed: false })) };
  w.pads = [pad];

  el('streamTab').focus();
  pressKey(w, 'ArrowRight');
  assert(el('regionsTab').classList.contains('active'));
  assert(!el('videoTab').classList.contains('active'));
  pressKey(w, 'ArrowRight');
  assert(el('controllerTab').classList.contains('active'));
  pressKey(w, 'ArrowLeft');
  assert(el('regionsTab').classList.contains('active'));
  el('videoTab').click();
  assert(el('streamTab').classList.contains('active'));
  assert(!el('panel-stream').classList.contains('hidden'));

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
  tap(5);
  assert(el('regionsTab').classList.contains('active'));
  assert(el('bypassSel').closest('.row').classList.contains('active'));
  tap(13);
  assert(el('pingBtn').closest('.row').classList.contains('active'));
  tap(4);
  assert(el('streamTab').classList.contains('active'));
  tap(1);
  assert(el('panel').classList.contains('hidden'));
});

test('controller selects rows and changes values without leaving the panel', t => {
  const { w, el, messages } = mount(t, false, false);
  w.document.hasFocus = () => true;
  w.HTMLElement.prototype.scrollIntoView = () => {};
  const pad = { id: 'test', connected: true, axes: [0, 0], buttons: Array.from({ length: 17 }, () => ({ pressed: false })) };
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

  assert(el('modeSel').closest('.row').classList.contains('active'));
  tap(13);
  assert(el('uiLang').closest('.row').classList.contains('active'));
  tap(15);
  assert.equal(el('uiLang').value, 'es');
  assert.equal(el('uiLangVal').textContent, 'Español');
  tap(14);
  assert.equal(el('uiLang').value, 'auto');
  tap(12);
  assert(el('modeSel').closest('.row').classList.contains('active'));
  tap(12);
  assert(el('saveBtn').classList.contains('active'));
  tap(12);
  assert(el('resetBtn').classList.contains('active'));
  tap(12);
  assert(el('bxUpdateBtn').closest('.row').classList.contains('active'));
  tap(0);
  assert.equal(messages.at(-1).cmd, 'update_better_xcloud');
  assert(el('toasts').textContent.includes('Descargando'));
  assert(!el('panel').classList.contains('hidden'));
  tap(1);
  assert(el('panel').classList.contains('hidden'));
  assert.equal(w.nextFrame, null);
});

test('closed panel does not intercept keyboard or controller input', t => {
  const { w, el, messages } = mount(t, false, false);
  const pad = { id: 'test', connected: true, axes: [0, 0], buttons: Array.from({ length: 17 }, () => ({ pressed: false })) };
  w.pads = [pad];

  let event = pressKey(w, 'Escape');
  assert.equal(event.defaultPrevented, true);
  assert(el('panel').classList.contains('hidden'));
  assert.equal(w.nextFrame, null);

  pad.buttons[0].pressed = true;
  assert.equal(w.navigator.getGamepads()[0], pad);
  assert.equal(w.navigator.getGamepads()[0].buttons[0].pressed, true);

  event = pressKey(w, 'ArrowDown');
  assert.equal(event.defaultPrevented, false);
  event = pressKey(w, 'ArrowRight');
  assert.equal(event.defaultPrevented, false);
  event = pressKey(w, 'Escape');
  assert.equal(event.defaultPrevented, false);
  assert(el('panel').classList.contains('hidden'));
  assert(el('streamTab').classList.contains('active'));
  assert.equal(el('modeSel').value, 'play_xbox');
  assert.equal(el('uiLang').value, 'auto');

  event = pressKey(w, 'F11');
  assert.equal(event.defaultPrevented, true);
  assert.equal(messages.at(-1).cmd, 'toggle_fullscreen');
  pressKey(w, 'F9');
  assert(!el('panel').classList.contains('hidden'));
  assert.notEqual(w.nextFrame, null);
  assert.notEqual(w.navigator.getGamepads()[0], pad);
  assert.equal(w.navigator.getGamepads()[0].buttons[0].pressed, false);
});

const PANEL_LANGUAGES = {
  es: {
    general: 'General', video: 'Vídeo', network: 'Red', controller: 'Mando',
    remote: 'Remote Play', performance: 'Rendimiento', options: 'Opciones',
    close: 'Cerrar (Esc)', save: 'Guardar cambios', reset: 'Restablecer',
    inherit: 'Igual que Cloud', automatic: 'Predeterminado (automático)',
    guide: 'LB/RB cambia de pestaña · Cruceta navega y ajusta · A selecciona · B cierra',
    adjust: 'Ajustar'
  },
  en: {
    general: 'General', video: 'Video', network: 'Network', controller: 'Controller',
    remote: 'Remote Play', performance: 'Performance', options: 'Options',
    close: 'Close (Esc)', save: 'Save changes', reset: 'Reset',
    inherit: 'Same as Cloud', automatic: 'Default (automatic)',
    guide: 'LB/RB switches tabs · D-pad moves and adjusts · A selects · B closes',
    adjust: 'Adjust'
  },
  'pt-BR': {
    general: 'Geral', video: 'Vídeo', network: 'Rede', controller: 'Controle',
    remote: 'Remote Play', performance: 'Desempenho', options: 'Opções',
    close: 'Fechar (Esc)', save: 'Salvar alterações', reset: 'Restaurar',
    inherit: 'Igual ao Cloud', automatic: 'Padrão (automático)',
    guide: 'LB/RB troca de aba · Direcional navega e ajusta · A seleciona · B fecha',
    adjust: 'Ajustar'
  }
};

for (const [lang, expected] of Object.entries(PANEL_LANGUAGES)) {
  test(`panel labels, descriptions and hints are translated (${lang})`, t => {
    const { w, el, root } = mount(t, false, false, 'es', lang);
    assert.equal(el('panelTitle').textContent, expected.options);
    assert.equal(el('streamTab').textContent, expected.general);
    assert.equal(el('videoTab').textContent, expected.video);
    assert.equal(el('regionsTab').textContent, expected.network);
    assert.equal(el('controllerTab').textContent, expected.controller);
    assert.equal(el('remoteTab').textContent, expected.remote);
    assert.equal(el('perfTab').textContent, expected.performance);
    assert.equal(el('closeBtn').title, expected.close);
    assert.equal(el('saveBtn').textContent, expected.save);
    assert.equal(el('resetBtn').textContent, expected.reset);
    assert.equal(el('rpBitrate').placeholder, expected.inherit);
    assert.equal(el('regionSel').options[0].textContent, expected.automatic);
    assert.ok(el('panel').textContent.includes(expected.guide));
    assert.ok(el('panel').textContent.includes(expected.adjust));

    for (const [tabId, key] of [
      ['streamTab', 'descSectionGeneral'], ['videoTab', 'descSectionVideo'],
      ['regionsTab', 'descSectionRed'], ['controllerTab', 'descSectionController'],
      ['remoteTab', 'descSectionRemote'], ['perfTab', 'descSectionPerf']
    ]) {
      el(tabId).focus();
      assert.equal(el('panelDesc').textContent, w.__THE_BOX_I18N__.text(key));
      assert.notEqual(el('panelDesc').textContent, key);
      assert.ok(!el('panelDesc').textContent.includes('{{'));
    }

    for (const node of root.querySelectorAll('[data-desc]')) {
      const key = node.getAttribute('data-desc');
      const value = w.__THE_BOX_I18N__.text(key);
      assert.ok(value && value !== key && !value.includes('{{'), `${lang}: missing ${key}`);
    }
    assert.ok(!el('panel').textContent.includes('{{'));
    for (const node of root.querySelectorAll('[title],[placeholder],[aria-label]')) {
      for (const attr of ['title', 'placeholder', 'aria-label']) {
        const value = node.getAttribute(attr);
        if (value) assert.ok(!value.includes('{{'), `${lang}: raw ${attr} on ${node.id || node.tagName}`);
      }
    }
  });
}

function statsClock(w) {
  let now = 0;
  let id = 0;
  const timers = new Map();
  w.performance.now = () => now;
  w.setTimeout = (fn, delay) => {
    timers.set(++id, { fn, at: now + delay });
    return id;
  };
  w.clearTimeout = key => timers.delete(key);
  const settle = () => new Promise(setImmediate);
  return async duration => {
    const end = now + duration;
    await settle();
    while (true) {
      const next = [...timers].sort(([, a], [, b]) => a.at - b.at)[0];
      if (!next || next[1].at > end) break;
      const [key, timer] = next;
      now = timer.at;
      timers.delete(key);
      timer.fn();
      await settle();
    }
    now = end;
  };
}

function stream(w, active) {
  w.dispatchEvent(new w.CustomEvent('the-box:stream-state', { detail: { active } }));
}

function expandHistory(w, el) {
  el('perfTab').click();
  el('sessionHistory').open = true;
  el('sessionHistory').dispatchEvent(new w.Event('toggle'));
}

test('HUD, diagnostics and bounded session history use one stream sampler', async t => {
  const { w, el } = mount(t, true, true, 'es');
  const advance = statsClock(w);
  let calls = 0;
  w.__THE_BOX_GET_STATS__ = async () => {
    calls++;
    return { active: true, rtt_ms: 25.5, jitter_ms: null, loss_pct: 0, packets_lost: 7, decoder: 'D3D11' };
  };
  expandHistory(w, el);
  await advance(3000);
  assert.equal(calls, 0);
  stream(w, true);
  await advance(2499);
  assert.equal(calls, 1);
  const values = () => Array.from(el('historyBody').rows[0].cells, cell => cell.textContent);
  assert.deepEqual(values(), ['0:00', '25,5', '—', '0']);
  assert.match(el('decoderInfo').textContent, /D3D11/);
  await advance(1);
  assert.equal(calls, 2);
  el('hudChk').click();
  el('diagBtn').click();
  await advance(999);
  assert.equal(calls, 2);
  await advance(1);
  assert.equal(calls, 3);
  assert.equal(el('hudRtt').textContent, '25,5 ms');
  assert.equal(el('hudLoss').textContent, '7');
  el('closeBtn').click();
  await advance(125000);
  assert.equal(calls, 128);
  assert.equal(el('historyBody').rows.length, 3);
  stream(w, false);
  await advance(5000);
  assert.equal(calls, 128);
  assert.equal(el('hudRtt').textContent, '—');
  w.dispatchEvent(new w.Event('the-box:toggle-panel'));
  assert.equal(el('historyBody').rows.length, 120);
  assert.deepEqual(values(), ['2:08', '25,5', '—', '0']);
  assert.match(el('historyStatus').textContent, /última sesión/);
  stream(w, true);
  await advance(0);
  assert.equal(el('historyBody').rows.length, 1);
  assert.deepEqual(values(), ['0:00', '25,5', '—', '0']);
});

test('a pending sampler request never overlaps or leaks into the next session', async t => {
  const { w, el } = mount(t, false, false, 'en');
  const advance = statsClock(w);
  let calls = 0;
  let finish;
  const pending = new Promise(resolve => { finish = resolve; });
  w.__THE_BOX_GET_STATS__ = () => ++calls === 1 ? pending : {
    active: true, rtt_ms: null, jitter_ms: 3.5, loss_pct: null, packets_lost: 10
  };
  expandHistory(w, el);
  stream(w, true);
  await advance(8000);
  el('hudChk').click();
  el('diagBtn').click();
  await advance(4000);
  assert.equal(calls, 1);
  stream(w, false);
  stream(w, true);
  finish({ active: true, rtt_ms: 999, jitter_ms: 999, loss_pct: 100 });
  await advance(0);
  assert.equal(el('historyBody').rows.length, 0);
  await advance(1000);
  assert.equal(calls, 2);
  assert.deepEqual(Array.from(el('historyBody').rows[0].cells, cell => cell.textContent), ['0:01', '—', '3.5', '—']);
  assert.equal(el('hudRtt').textContent, '—');
  assert.equal(el('hudLoss').textContent, '10');
});

test('hidden panel defers host updates while HUD and recovery follow the current language', t => {
  const { w, el, messages } = mount(t, false, false);
  el('regionSel').value = 'EastUS2';
  el('regionSel').dispatchEvent(new w.Event('change', { bubbles: true }));
  el('rpBitrate').value = '9000';
  el('closeBtn').click();
  const previousRegions = el('discoveredList').textContent;
  w.__THE_BOX_ON_HOST__({
    type: 'state_sync',
    config: { ...w.__THE_BOX_CONFIG__, ui_language: 'pt-BR', show_stats_hud: true },
    catalog: { azure_regions: [{ id: 'BrazilSouth', display_name: 'Brazil' }] },
    discovered_regions: [{ name: 'BrazilSouth' }]
  });
  assert.equal(el('discoveredList').textContent, previousRegions);
  assert.equal(el('saveBtn').textContent, 'Guardar cambios');
  assert.match(el('hud').textContent, /Pacotes perdidos/);
  assert(!el('hud').classList.contains('hidden'));
  for (const state of ['retrying', 'restored', 'expired', 'unknown']) {
    w.dispatchEvent(new w.CustomEvent('the-box:recovery', { detail: { state } }));
  }
  assert.deepEqual(Array.from(el('toasts').children, toast => [toast.className, toast.textContent]), [
    ['toast warn', 'Tentando restabelecer a conexão…'],
    ['toast info', 'Conexão restabelecida.'],
    ['toast error', 'O tempo para restabelecer a conexão se esgotou.']
  ]);
  w.dispatchEvent(new w.Event('the-box:toggle-panel'));
  assert.match(el('discoveredList').textContent, /BrazilSouth/);
  assert.equal(el('saveBtn').textContent, 'Salvar alterações');
  assert.equal(el('regionSel').value, 'EastUS2');
  assert.equal(el('rpBitrate').value, '9000');
  assert(el('hudChk').checked);
  el('saveBtn').click();
  assert.equal(messages.at(-1).config.preferred_region, 'EastUS2');
});
