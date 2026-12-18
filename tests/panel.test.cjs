const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const { JSDOM } = require('jsdom');

function mount(t, classic, active) {
  const dom = new JSDOM('<button class="bx-header-settings-button"></button>', {
    url: classic ? 'https://www.xbox.com/es-ES/play' : 'https://play.xbox.com/es-ES',
    runScripts: 'outside-only', pretendToBeVisual: true
  });
  const w = dom.window;
  t.after(() => w.close());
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
  const config = {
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
  for (const file of ['bx_bridge', 'the_box_core', 'overlay_ui']) {
    w.eval(fs.readFileSync('assets/js/' + file + '.js', 'utf8'));
  }
  w.dispatchEvent(new w.Event('the-box:toggle-panel'));
  w.__THE_BOX_ON_HOST__({ type: 'state_sync', config });
  return { w, messages, el: id => root.getElementById(id) };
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
  assert(el('regionsTab').classList.contains('active'));
  pad.buttons[5].pressed = false;
  pad.buttons[1].pressed = true;
  w.nextFrame(200);
  assert(el('panel').classList.contains('hidden'));
  assert.equal(w.nextFrame, null);
  assert.equal(w.navigator.getGamepads()[0], pad);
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
