/*
 * the-box · bx_bridge.js
 * Document-start bridge for "classic_better_xcloud" portal mode.
 *
 * - Guards top-level window only.
 * - Blocks window.close() on the top-level portal window (except auth flows).
 * - Pre-seeds window.BX_FLAGS for Better xCloud.
 * - Mirrors Rust AppConfig into localStorage.BetterXcloud (non-destructive merge).
 * - Leaves window.AppInterface unset so Better xCloud runs in native Windows
 *   Desktop mode.
 * - The classic-mode opt-out redirect (play.xbox.com -> www.xbox.com/play) is
 *   handled by the native Rust navigation guard, not by this script.
 *
 * Zero dependencies. ES2020.
 */
(function () {
  'use strict';

  if (window !== window.top) return;

  var HOST = '';
  try {
    HOST = String(location.hostname || '').toLowerCase();
  } catch (e) {
    HOST = '';
  }
  if (HOST !== 'play.xbox.com' && HOST !== 'www.xbox.com') return;

  if (window.__THE_BOX_BX_BRIDGE_INSTALLED__) return;
  window.__THE_BOX_BX_BRIDGE_INSTALLED__ = true;

  /* wry destroys the native window when a page calls window.close(). On the
   * top-level portal window keep that under the user's control (X button /
   * tray Quit) so a stream error or an "exit stream" action cannot shut the
   * desktop app down. Auth pages are excluded because the login flow may
   * legitimately close its window. */
  var pathNow = String(location.pathname || '').toLowerCase();
  if (!window.opener && pathNow.indexOf('/auth/') === -1 && pathNow.indexOf('/oauth') === -1) {
    try {
      Object.defineProperty(window, 'close', {
        configurable: true,
        writable: true,
        value: function () {}
      });
    } catch (e) {
      try {
        window.close = function () {};
      } catch (e2) {
        /* ignore */
      }
    }
  }

  var initialCfg = window.__THE_BOX_CONFIG__;
  var hasConfig = !!(initialCfg && typeof initialCfg === 'object');
  if (!hasConfig) {
    initialCfg = {};
    window.__THE_BOX_CONFIG__ = initialCfg;
  }

  function getCfg() {
    var c = window.__THE_BOX_CONFIG__;
    return c && typeof c === 'object' ? c : initialCfg;
  }

  var cfg = getCfg();

  /* ------------------------------------------------------------------ *
   * 1. Pre-seed Better xCloud flags                                     *
   * ------------------------------------------------------------------ */
  if (HOST === 'www.xbox.com' && cfg.portal_mode === 'classic_better_xcloud') {
    var flags = window.BX_FLAGS;
    if (!flags || typeof flags !== 'object') flags = {};
    if (flags.Debug === undefined) flags.Debug = false;
    if (flags.CheckForUpdate === undefined) flags.CheckForUpdate = false;
    if (flags.EnableXcloudLogging === undefined) flags.EnableXcloudLogging = false;
    flags.EnableWebGPURenderer = false;
    if (!flags.DeviceInfo || typeof flags.DeviceInfo !== 'object') flags.DeviceInfo = {};
    if (flags.DeviceInfo.deviceType === undefined) flags.DeviceInfo.deviceType = 'windows';
    window.BX_FLAGS = flags;
  }

  /* ------------------------------------------------------------------ *
   * 2. Sync Rust config -> localStorage.BetterXcloud                    *
   * ------------------------------------------------------------------ */
  function resolutionToBx(value) {
    if (value === 'p1080_hq') return '1080p-hq';
    if (value === 'p1080') return '1080p';
    if (value === 'p720') return '720p';
    return 'auto';
  }

  // Better xCloud's STATES.serverRegions uses uppercase keys (e.g. CHILECENTRAL).
  function regionToBx(value) {
    var v = String(value || '').trim();
    if (!v || v.toLowerCase() === 'default') return 'default';
    return v.toUpperCase();
  }

  // Better xCloud's xhome.video.resolution options have no 'auto'.
  function xhomeResolutionToBx(value) {
    if (value === 'p1080_hq') return '1080p-hq';
    if (value === 'p720') return '720p';
    return '1080p';
  }

  if (HOST === 'www.xbox.com' && hasConfig) {
    try {
      var raw = localStorage.getItem('BetterXcloud');
      var data = raw ? JSON.parse(raw) : {};
      if (!data || typeof data !== 'object' || Array.isArray(data)) data = {};

      // Better xCloud stores flat dotted GlobalPref keys inside localStorage.BetterXcloud.
      data['server.bypassRestriction'] =
        cfg.bypass_country === 'custom' ? 'off' : cfg.bypass_country || 'off';
      data['server.region'] = regionToBx(cfg.preferred_region);
      data['stream.video.resolution'] = resolutionToBx(cfg.stream_resolution);
      data['xhome.video.resolution'] = xhomeResolutionToBx(cfg.remote_play_resolution);
      data['stream.locale'] = cfg.stream_locale || 'default';
      data['block.tracking'] = cfg.block_telemetry !== false;
      data['server.ipv6.prefer'] = !!cfg.prefer_ipv6;
      data['xhome.ipv6.prefer'] = !!cfg.remote_play_prefer_ipv6;
      data['nativeMkb.mode'] = cfg.native_mkb_mode || 'default';
      // Classic Better xCloud caps the max bitrate at 15,360 kbps (15,360,000 bps).
      if (typeof cfg.max_video_bitrate_kbps === 'number' && cfg.max_video_bitrate_kbps > 0) {
        data['stream.video.maxBitrate'] = Math.min(cfg.max_video_bitrate_kbps * 1000, 15360000);
      } else {
        data['stream.video.maxBitrate'] = 0;
      }
      data['stream.video.codecProfile'] = cfg.codec_profile || 'default';

      var nextRaw = JSON.stringify(data);
      if (nextRaw !== raw) localStorage.setItem('BetterXcloud', nextRaw);
    } catch (e) {
      /* storage disabled or corrupted payload */
    }
  }

  /* Running without window.AppInterface lets Better xCloud run in native
   * Windows Desktop mode (native pointer lock, MKB, vibration and UI). */
})();
