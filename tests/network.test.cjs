const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { JSDOM } = require('jsdom');

function mount(t, classic = false) {
  const dom = new JSDOM('', {
    url: classic ? 'https://www.xbox.com/es-ES/play' : 'https://play.xbox.com/es-ES',
    runScripts: 'outside-only'
  });
  const w = dom.window;
  t.after(() => w.close());
  let now = 0;
  let nextTimer = 0;
  let online = true;
  const timers = new Map();
  const recovery = [];
  const stream = [];
  const requests = [];
  Object.defineProperty(w.performance, 'now', { value: () => now });
  Object.defineProperty(w.navigator, 'onLine', { get: () => online });
  w.setTimeout = (callback, delay) => {
    const id = ++nextTimer;
    timers.set(id, { at: now + delay, callback });
    return id;
  };
  w.clearTimeout = id => timers.delete(id);
  w.fetch = function (...args) {
    requests.push(args);
    throw new Error('ICE recovery must use the existing peer');
  };
  w.RTCPeerConnection = class extends w.EventTarget {
    connectionState = 'new';
    iceConnectionState = 'new';
    signalingState = 'stable';
    restarts = [];
    statsCalls = 0;
    statsResult = new Map();

    change(state) {
      this.connectionState = state;
      this.iceConnectionState = state;
      this.dispatchEvent(new w.Event('connectionstatechange'));
    }

    changeIce(state) {
      this.iceConnectionState = state;
      this.dispatchEvent(new w.Event('iceconnectionstatechange'));
    }

    restartIce() { this.restarts.push(now); }
    close() { this.signalingState = 'closed'; }
    setLocalDescription(description) { return description; }
    setRemoteDescription(description) { return description; }
    getStats() {
      this.statsCalls++;
      return Promise.resolve(this.statsResult);
    }
  };

  w.__THE_BOX_CONFIG__ = {
    portal_mode: classic ? 'classic_better_xcloud' : 'play_xbox',
    max_video_bitrate_kbps: 22000
  };
  w.__THE_BOX_BX_ACTIVE__ = classic;
  w.addEventListener('the-box:recovery', event => recovery.push(event.detail.state));
  w.addEventListener('the-box:stream-state', event => stream.push(event.detail.active));
  for (const file of ['i18n.js', 'the_box_core.js']) {
    w.eval(fs.readFileSync(path.join(__dirname, '..', 'assets', 'js', file), 'utf8'));
  }
  return {
    w, recovery, stream, requests,
    network(isOnline) {
      online = isOnline;
      w.dispatchEvent(new w.Event(online ? 'online' : 'offline'));
    },
    tick(ms) {
      const end = now + ms;
      for (;;) {
        const next = [...timers].sort((a, b) => a[1].at - b[1].at)[0];
        if (!next || next[1].at > end) break;
        const [id, timer] = next;
        timers.delete(id);
        now = timer.at;
        timer.callback();
      }
      now = end;
    }
  };
}

for (const classic of [false, true]) {
  test(`temporary failures recover on ${classic ? 'classic with BX' : 'play.xbox.com'}`, async t => {
    const { w, recovery, stream, requests, tick } = mount(t, classic);
    const pc = new w.RTCPeerConnection();
    pc.change('connected');
    pc.changeIce('disconnected');
    tick(2000);
    pc.changeIce('completed');
    tick(1000);
    assert.deepEqual(pc.restarts, []);
    assert.deepEqual(recovery, ['retrying', 'restored']);

    pc.change('disconnected');
    tick(2999);
    assert.deepEqual(pc.restarts, []);
    tick(1);
    assert.deepEqual(pc.restarts, [6000]);
    assert.equal((await w.__THE_BOX_GET_STATS__()).active, true);
    if (classic) {
      const offer = { type: 'offer', sdp: 'm=video 9 UDP/TLS/RTP/SAVPF 96\r\n' };
      assert.equal(pc.setLocalDescription(offer), offer);
      assert.equal(pc.setRemoteDescription(offer), offer);
    }
    pc.change('connected');
    tick(20000);
    assert.deepEqual(pc.restarts, [6000]);
    assert.deepEqual(recovery, ['retrying', 'restored', 'retrying', 'restored']);
    assert.deepEqual(stream, [true]);
    assert.deepEqual(requests, []);
    assert.deepEqual([...w.__THE_BOX_PCS__], [pc]);
  });
}

test('offline pauses retries and online resumes with bounded backoff', t => {
  const { w, recovery, stream, network, tick } = mount(t);
  const pc = new w.RTCPeerConnection();
  pc.change('connected');
  network(false);
  pc.change('failed');
  tick(5000);
  assert.deepEqual(pc.restarts, []);
  assert.deepEqual(recovery, ['retrying']);
  assert.deepEqual(stream, [true]);
  network(true);
  tick(0);
  assert.deepEqual(pc.restarts, [5000]);
  network(false);
  tick(1000);
  network(true);
  tick(1000);
  assert.deepEqual(pc.restarts, [5000, 7000]);
  tick(4000);
  assert.deepEqual(pc.restarts, [5000, 7000, 11000]);
  tick(9000);
  assert.deepEqual(recovery, ['retrying', 'expired']);
  assert.deepEqual(stream, [true, false]);
  assert.equal(w.__THE_BOX_PCS__.has(pc), false);
  tick(60000);
  assert.deepEqual(pc.restarts, [5000, 7000, 11000]);
});

test('online leaves a healthy transport alone', t => {
  const { w, recovery, stream, network, tick } = mount(t);
  const pc = new w.RTCPeerConnection();
  pc.change('connected');
  network(false);
  tick(5000);
  network(true);
  tick(20000);
  assert.deepEqual(pc.restarts, []);
  assert.deepEqual(recovery, ['retrying', 'restored']);
  assert.deepEqual(stream, [true]);
});

test('local close cancels pending recovery even without a connection-state event', async t => {
  const { w, recovery, stream, tick } = mount(t);
  const pc = new w.RTCPeerConnection();
  pc.change('connected');
  pc.change('failed');
  tick(0);
  pc.close();
  tick(20000);
  assert.deepEqual(pc.restarts, [0]);
  assert.deepEqual(recovery, ['retrying']);
  assert.deepEqual(stream, [true, false]);
  assert.equal(w.__THE_BOX_PCS__.size, 0);
  assert.equal((await w.__THE_BOX_GET_STATS__()).active, false);
});

test('expiration also applies offline and initial failures never trigger recovery', t => {
  const { w, recovery, stream, network, tick } = mount(t);
  const failed = new w.RTCPeerConnection();
  failed.change('failed');
  tick(20000);
  assert.deepEqual(failed.restarts, []);
  assert.deepEqual(recovery, []);
  assert.equal(w.__THE_BOX_PCS__.size, 0);

  const pc = new w.RTCPeerConnection();
  pc.change('connected');
  network(false);
  pc.change('disconnected');
  tick(20000);
  network(true);
  tick(20000);
  assert.deepEqual(pc.restarts, []);
  assert.deepEqual(recovery, ['retrying', 'expired']);
  assert.deepEqual(stream, [true, false]);
});

test('ICE waits while signaling is busy and tolerates a throwing restart', t => {
  const { w, recovery, tick } = mount(t);
  const pc = new w.RTCPeerConnection();
  const requestRestart = pc.restartIce;
  pc.restartIce = function () {
    requestRestart.call(this);
    if (this.restarts.length === 1) throw new Error('restart unavailable');
  };
  pc.change('connected');
  pc.signalingState = 'have-local-offer';
  pc.change('failed');
  tick(2500);
  assert.deepEqual(pc.restarts, []);
  pc.signalingState = 'stable';
  tick(2500);
  assert.deepEqual(pc.restarts, [3000, 5000]);
  pc.change('connected');
  tick(20000);
  assert.deepEqual(pc.restarts, [3000, 5000]);
  assert.deepEqual(recovery, ['retrying', 'restored']);
});

function video(id, packetsLost, packetsReceived, extra = {}) {
  return {
    id, type: 'inbound-rtp', kind: 'video', active: true,
    bytesReceived: 10000, packetsLost, packetsReceived, jitter: 0.008, ...extra
  };
}

function report(...stats) {
  return new Map(stats.map(stat => [stat.id, stat]));
}

test('stats share a poll and calculate loss for the selected video across samples', async t => {
  const { w, tick } = mount(t);
  const pc = new w.RTCPeerConnection();
  pc.change('connected');
  let resolveStats;
  pc.statsResult = new Promise(resolve => { resolveStats = resolve; });
  const first = w.__THE_BOX_GET_STATS__();
  const second = w.__THE_BOX_GET_STATS__();
  assert.equal(first, second);
  await Promise.resolve();
  assert.equal(pc.statsCalls, 1);
  assert.equal(w.__THE_BOX_GET_STATS__(), first);
  const pair = { id: 'pair', type: 'candidate-pair', nominated: true, currentRoundTripTime: 0.042 };
  resolveStats(report(video('game', 10, 90), video('old', 9, 991, { active: false }), pair));
  const initial = await first;
  assert.equal(initial.loss_pct, null);
  assert.equal(initial.packets_lost, 10);
  assert.equal(initial.jitter_ms, 8);
  assert.equal(initial.rtt_ms, 42);

  const poll = (...stats) => {
    tick(1000);
    pc.statsResult = report(...stats);
    return w.__THE_BOX_GET_STATS__();
  };
  const secondSample = await poll(
    video('game', 12, 98, { bytesReceived: 12000 }),
    video('old', 99, 992, { active: false }), pair
  );
  assert.equal(secondSample.loss_pct, 20);
  assert.equal(secondSample.bitrate_kbps, 16);
  assert.equal(secondSample.packets_lost, 12);
  assert.equal((await poll(video('other', 15, 101))).loss_pct, null);
  assert.equal((await poll(video('other', 1, 10))).loss_pct, null);
  assert.equal((await poll(video('other', 1, 10))).loss_pct, null);
  assert.equal((await poll(video('other', 1, 20))).loss_pct, 0);
  assert.equal((await poll(video('other', 2, 20))).loss_pct, 100);
  assert.equal((await poll(video('other', 3, undefined))).loss_pct, null);
  assert.equal((await poll(video('other', 3, 30))).loss_pct, null);
  assert.equal((await poll(video('other', 4, 39, { ssrc: 2 }))).loss_pct, null);
  assert.equal((await poll(video('other', 5, 48, { ssrc: 2, bytesReceived: 500 }))).loss_pct, null);
});

test('stats discard results from a peer closed while its poll is pending', async t => {
  const { w } = mount(t);
  const pc = new w.RTCPeerConnection();
  pc.change('connected');
  let resolveStats;
  pc.statsResult = new Promise(resolve => { resolveStats = resolve; });
  const sampled = w.__THE_BOX_GET_STATS__();
  await Promise.resolve();
  assert.equal(pc.statsCalls, 1);
  pc.close();
  resolveStats(report(video('game', 5, 90)));
  const stats = await sampled;
  assert.equal(stats.active, false);
  assert.equal(stats.packets_lost, 0);
  assert.equal(stats.loss_pct, null);
});
