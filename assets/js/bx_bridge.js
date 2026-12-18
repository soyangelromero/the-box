/*
 * the-box · bx_bridge.js
 * Document-start bridge for "classic_better_xcloud" portal mode.
 *
 * - Guards top-level window only.
 * - Blocks window.close() on the top-level portal window (except auth flows).
 * - Pre-seeds window.BX_FLAGS for Better xCloud.
 * - Leaves all persisted Better xCloud preferences to the userscript.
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

  var cfg = window.__THE_BOX_CONFIG__ || {};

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

  /* Running without window.AppInterface lets Better xCloud run in native
   * Windows Desktop mode (native pointer lock, MKB, vibration and UI). */
})();
