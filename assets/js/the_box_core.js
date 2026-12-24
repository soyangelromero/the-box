/*
 * the-box · the_box_core.js
 * Dual-mode network / WebRTC engine.
 *
 * Installs fetch / XHR / RTCPeerConnection hooks only on Xbox web hosts.
 * When Better xCloud owns the session (classic mode + __THE_BOX_BX_ACTIVE__)
 * request and SDP hooks pass straight through to the native implementation.
 *
 * Features:
 *  - JS telemetry blocker
 *  - Region bypass (X-Forwarded-For) + preferred Azure region selection
 *  - xCloud play optimizer (resolution / locale / device info)
 *  - xCloud configuration patch (vibration / native MKB)
 *  - Remote Play support (console discovery, device info, ICE injection)
 *  - RTCPeerConnection wrapper (bitrate + codec + stats)
 *  - window.__THE_BOX_REMOTE_PLAY__ API
 *  - Gamepad bridge over a WebView2 shared-memory buffer
 *
 * Layering: this file is injected at document-start, before the optional
 * Better xCloud userscript and before overlay_ui.js. It captures the native
 * fetch/XHR/RTCPeerConnection implementations first, then either handles the
 * request itself (play.xbox.com) or delegates to Better xCloud (classic mode)
 * while keeping the passive observers used by the HUD and the streaming pill.
 *
 * Zero dependencies. ES2020.
 */
(function () {
  'use strict';

  var HOST = '';
  try {
    HOST = String(location.hostname || '').toLowerCase();
  } catch (e) {
    HOST = '';
  }

  if (HOST !== 'play.xbox.com' && HOST !== 'www.xbox.com') return;
  if (window.__THE_BOX_CORE_INSTALLED__) return;
  window.__THE_BOX_CORE_INSTALLED__ = true;
  var tr = window.__THE_BOX_I18N__.text;

  var CONFIG = window.__THE_BOX_CONFIG__;
  if (!CONFIG || typeof CONFIG !== 'object') {
    CONFIG = {};
    window.__THE_BOX_CONFIG__ = CONFIG;
  }

  function getCfg() {
    var c = window.__THE_BOX_CONFIG__;
    return c && typeof c === 'object' ? c : CONFIG;
  }

  function sendIpc(payload) {
    try {
      if (window.ipc && typeof window.ipc.postMessage === 'function') {
        window.ipc.postMessage(JSON.stringify(payload));
        return true;
      }
    } catch (e) {
      /* IPC not ready */
    }
    return false;
  }

  function emitStreamState(active, mode) {
    try {
      window.dispatchEvent(new CustomEvent('the-box:stream-state', {
        detail: { active: !!active, mode: mode || null }
      }));
    } catch (e) {
      /* ignore */
    }
  }

  var STREAM_WATCHDOG_MS = 45000;
  var streamWatchdogTimer = null;
  var streamActiveReported = false;
  var streamConnectionProbe = null;

  function hasConnectedStreamPeer() {
    try {
      return typeof streamConnectionProbe === 'function' && !!streamConnectionProbe();
    } catch (e) {
      return false;
    }
  }

  function clearStreamWatchdog() {
    if (streamWatchdogTimer !== null) {
      clearTimeout(streamWatchdogTimer);
      streamWatchdogTimer = null;
    }
  }

  /* If an active stream was announced but no WebRTC peer connects in time,
   * revert the streaming state so the pill/UI does not stay stuck. */
  function armStreamWatchdog() {
    if (hasConnectedStreamPeer()) {
      clearStreamWatchdog();
      return;
    }
    if (streamWatchdogTimer !== null) return;
    streamWatchdogTimer = setTimeout(function () {
      streamWatchdogTimer = null;
      if (hasConnectedStreamPeer()) return;
      if (!streamActiveReported) return;
      remoteSession = false;
      streamActiveReported = false;
      sendIpc({ cmd: 'stream_state_changed', active: false });
      emitStreamState(false);
    }, STREAM_WATCHDOG_MS);
  }

  var remoteSession = false;

  function sessionConfig() {
    var cfg = getCfg();
    if (!remoteSession && !/\/(?:remoteplay|consoles\/launch)(?:\/|$)/i.test(location.pathname)) return cfg;
    return Object.assign({}, cfg, {
      max_video_bitrate_kbps: cfg.remote_play_max_video_bitrate_kbps ?? cfg.max_video_bitrate_kbps,
      codec_profile: cfg.remote_play_codec_profile ?? cfg.codec_profile
    });
  }

  function announceStreamActive(mode) {
    if (!streamActiveReported) {
      streamActiveReported = true;
      sendIpc({ cmd: 'stream_state_changed', active: true, mode: mode });
      emitStreamState(true, mode);
    }
    armStreamWatchdog();
  }

  function announceStreamInactive() {
    clearStreamWatchdog();
    if (!streamActiveReported) return;
    remoteSession = false;
    streamActiveReported = false;
    sendIpc({ cmd: 'stream_state_changed', active: false });
    emitStreamState(false);
  }

  /* Better xCloud full ownership check (evaluated on every request). */
  function bxActive() {
    return getCfg().portal_mode === 'classic_better_xcloud' && window.__THE_BOX_BX_ACTIVE__ === true;
  }

  var BYPASS_TERRITORIES = { us: 'US', br: 'BR', jp: 'JP', kr: 'KR', pl: 'PL' };

  function targetBypassTerritory(cfg) {
    var c = String((cfg && cfg.bypass_country) || '').toLowerCase();
    return BYPASS_TERRITORIES[c] || null;
  }

  function formatForwardedHeader(ip) {
    var s = String(ip || '');
    return s.indexOf(':') >= 0 ? 'for="[' + s + ']"' : 'for=' + s;
  }

  function syncPlayXboxTerritoryState() {
    if (HOST !== 'play.xbox.com' || bxActive()) return;
    var cfg = getCfg();
    var territory = targetBypassTerritory(cfg);

    try {
      if (territory) {
        document.cookie = 'territory=' + territory + '; path=/; max-age=2592000; SameSite=Lax';
      } else {
        document.cookie = 'territory=; path=/; max-age=0; SameSite=Lax';
      }
    } catch (e) {
      /* cookie blocked */
    }

    if (!territory) return;

    var evicted = false;
    try {
      if (typeof localStorage !== 'undefined' && localStorage) {
        var keys = [];
        for (var i = 0; i < localStorage.length; i++) keys.push(localStorage.key(i));
        for (var k = 0; k < keys.length; k++) {
          var key = keys[k];
          if (!key) continue;
          if (
            key.slice(-24) !== 'experimentationInfo_user' &&
            key.slice(-29) !== 'experimentationInfo_anonymous'
          ) {
            continue;
          }
          try {
            var raw = localStorage.getItem(key);
            if (!raw) continue;
            var outer = JSON.parse(raw);
            var inner = outer && typeof outer.data === 'string' ? JSON.parse(outer.data) : null;
            var cachedTerr =
              inner && inner.trafficFilters && inner.trafficFilters.territory
                ? String(inner.trafficFilters.territory).toUpperCase()
                : '';
            if (cachedTerr && cachedTerr !== territory) {
              localStorage.removeItem(key);
              evicted = true;
            }
          } catch (e2) {
            /* ignore malformed entry */
          }
        }
      }
    } catch (e) {
      /* storage disabled */
    }

    if (evicted) {
      try {
        if (window.caches && typeof window.caches.delete === 'function') {
          window.caches.delete('play-sigl-cache').catch(function () {});
        }
      } catch (e) {
        /* Cache API unavailable */
      }
    }
  }

  var TELEMETRY_HOSTS = [
    'browser.events.data.microsoft.com',
    'dc.services.visualstudio.com',
    'o427368.ingest.sentry.io',
    'mscom.demdex.net'
  ];

  function urlOf(input) {
    try {
      if (typeof input === 'string') return input;
      if (input && typeof input.url === 'string') return input.url;
      if (input && typeof input.href === 'string') return input.href;
      return input === null || input === undefined ? '' : String(input);
    } catch (e) {
      return '';
    }
  }

  function absoluteUrl(url) {
    try {
      return new URL(url, location.href).href;
    } catch (e) {
      return String(url || '');
    }
  }

  function hostnameOf(url) {
    try {
      return new URL(url, location.href).hostname.toLowerCase();
    } catch (e) {
      return '';
    }
  }

  function endsWithDomain(host, domain) {
    return host === domain || (host.length > domain.length && host.slice(-(domain.length + 1)) === '.' + domain);
  }

  function isXboxLiveHost(url) {
    return endsWithDomain(hostnameOf(url), 'xboxlive.com');
  }

  function isGssvLoginHost(url) {
    return endsWithDomain(hostnameOf(url), 'gssv-play-prod.xboxlive.com');
  }

  function isTelemetry(url) {
    var h = hostnameOf(url);
    if (!h) return false;
    for (var i = 0; i < TELEMETRY_HOSTS.length; i++) {
      if (endsWithDomain(h, TELEMETRY_HOSTS[i])) return true;
    }
    return false;
  }

  function isXhomeUrl(url) {
    if (!isXboxLiveHost(url)) return false;
    var u = String(url || '').toLowerCase();
    return hostnameOf(url).indexOf('xhome.') === 0 || u.indexOf('/sessions/home') >= 0;
  }

  function isXhomeStateUrl(url) {
    if (!isXhomeUrl(url)) return false;
    var pathname = '';
    try {
      pathname = new URL(String(url || ''), location.href).pathname;
    } catch (e) {
      pathname = String(url || '');
    }
    return /\/v5\/sessions\/home\/[^/?#]+\/state$/i.test(pathname);
  }

  function isLoginUser(url) {
    return isGssvLoginHost(url) && /\/v2\/login\/user(?:[/?#]|$)/i.test(String(url || ''));
  }

  function isCloudPlay(url) {
    return isXboxLiveHost(url) && /\/sessions\/cloud\/play(?:[/?#]|$)/i.test(String(url || ''));
  }

  function isHomePlay(url) {
    return isXboxLiveHost(url) && /\/sessions\/home\/play(?:[/?#]|$)/i.test(String(url || ''));
  }

  function isConfiguration(url) {
    return isXboxLiveHost(url) && /\/configuration(?:[/?#]|$)/i.test(String(url || ''));
  }

  function isIceExchange(url) {
    return isXboxLiveHost(url) && /\/sessions\/[^?#]*\/ice(?:[/?#]|$)/i.test(String(url || ''));
  }

  function parseUrlInfo(rawUrl) {
    try {
      var u = new URL(rawUrl, location.href);
      return {
        href: u.href,
        host: u.hostname.toLowerCase(),
        pathname: u.pathname
      };
    } catch (e) {
      var s = String(rawUrl || '');
      return { href: s, host: '', pathname: '' };
    }
  }

  function isEmeraldHost(host) {
    return host === 'emerald.xboxservices.com';
  }

  function isEmeraldExperimentation(host, pathname) {
    return isEmeraldHost(host) && /\/xboxcomfd\/experimentation(?:[/?#]|$)/i.test(pathname);
  }

  function isOfferingsUser(host, pathname) {
    return (
      endsWithDomain(host, 'gssv-play-prod.xboxlive.com') &&
      host.indexOf('xhome.') !== 0 &&
      /\/v1\/offerings\/user(?:[/?#]|$)/i.test(pathname)
    );
  }

  function osNameForResolution(resolution) {
    if (resolution === 'p1080_hq') return 'tizen';
    if (resolution === 'p1080') return 'windows';
    if (resolution === 'p720') return 'android';
    return null;
  }

  function generateMsDeviceInfo(osName) {
    var os = String(osName || 'windows').toLowerCase();
    return {
      appInfo: {
        env: {
          clientAppId: (location && location.host) || 'xbox.com',
          clientAppType: 'browser',
          clientAppVersion: '26.1.97',
          clientSdkVersion: '10.3.7',
          httpEnvironment: 'prod',
          sdkInstallId: ''
        }
      },
      dev: {
        os: { name: os, ver: '22631.2715', platform: 'desktop' },
        hw: { make: 'Microsoft', model: 'unknown', sdktype: 'web' },
        browser: { browserName: 'chrome', browserVersion: '140.0.3485.54' },
        displayInfo: {
          dimensions: { widthInPixels: 4096, heightInPixels: 2160 },
          pixelDensity: { dpiX: 1, dpiY: 1 }
        }
      }
    };
  }

  function jsonResponse(obj, original) {
    var headers = new Headers();
    try {
      original.headers.forEach(function (value, key) {
        var lk = String(key).toLowerCase();
        if (lk !== 'content-encoding' && lk !== 'content-length' && lk !== 'transfer-encoding') {
          headers.set(key, value);
        }
      });
    } catch (e) {
      /* headers unavailable */
    }
    var status = original && original.status >= 200 ? original.status : 200;
    return new Response(JSON.stringify(obj), {
      status: status,
      statusText: (original && original.statusText) || '',
      headers: headers
    });
  }

  function fetchWithOptions(req, headers, body) {
    var opts = {
      method: req.method,
      headers: headers,
      credentials: req.credentials,
      mode: req.mode === 'navigate' ? 'same-origin' : req.mode,
      cache: req.cache,
      redirect: req.redirect,
      referrerPolicy: req.referrerPolicy,
      signal: req.signal
    };
    if (req.method !== 'GET' && req.method !== 'HEAD' && body !== undefined && body !== null) {
      opts.body = body;
    }
    return nativeFetch(req.url, opts);
  }

  var nativeFetch = window.fetch ? window.fetch.bind(window) : null;

  /* ------------------------------------------------------------------ *
   * Region helpers                                                      *
   * ------------------------------------------------------------------ */
  function pickRegion(regions, preferred) {
    if (!Array.isArray(regions) || !preferred || preferred === 'default') return null;
    var wanted = String(preferred).toLowerCase();
    var wantedNorm = wanted.replace(/[^a-z0-9]/g, '');
    var i;
    for (i = 0; i < regions.length; i++) {
      var exact = String((regions[i] && regions[i].name) || '').toLowerCase();
      if (exact === wanted) return regions[i];
      if (wantedNorm && exact.replace(/[^a-z0-9]/g, '') === wantedNorm) return regions[i];
    }
    for (i = 0; i < regions.length; i++) {
      var name = String((regions[i] && regions[i].name) || '').toLowerCase();
      if (name && (name.indexOf(wanted) >= 0 || wanted.indexOf(name) >= 0)) return regions[i];
    }
    return null;
  }

  function allowsJsonResponse(resp) {
    var ct = '';
    try {
      ct = resp.headers.get('content-type') || '';
    } catch (e) {
      ct = '';
    }
    return !ct || ct.toLowerCase().indexOf('json') >= 0;
  }

  function reportRegions(regions) {
    var mapped = [];
    for (var i = 0; i < regions.length; i++) {
      var r = regions[i] || {};
      mapped.push({
        name: r.name || '',
        base_uri: r.baseUri || '',
        is_default: !!r.isDefault
      });
    }
    sendIpc({ cmd: 'discovered_regions', regions: mapped });
  }

  function patchLoginResponse(resp, cfg) {
    if (!resp || !resp.ok) return resp;
    if (!allowsJsonResponse(resp)) return resp;

    return resp
      .clone()
      .json()
      .then(function (obj) {
        if (!obj || typeof obj !== 'object') return resp;
        var offering = obj.offeringSettings;
        var regions = offering && Array.isArray(offering.regions) ? offering.regions : null;
        var changed = false;

        if (regions) {
          reportRegions(regions);

          var chosen = pickRegion(regions, cfg.preferred_region);
          if (chosen) {
            var clone = {};
            for (var k in chosen) {
              if (Object.prototype.hasOwnProperty.call(chosen, k)) clone[k] = chosen[k];
            }
            clone.isDefault = true;
            offering.regions = [clone];
            changed = true;
          }
        }

        if (obj.gsToken) window.__THE_BOX_GS_TOKEN__ = obj.gsToken;

        return changed ? jsonResponse(obj, resp) : resp;
      })
      .catch(function () {
        return resp;
      });
  }

  function patchEmeraldExperimentationResponse(resp, territory) {
    if (!resp || !resp.ok || !territory) return resp;
    if (!allowsJsonResponse(resp)) return resp;

    return resp
      .clone()
      .json()
      .then(function (obj) {
        if (
          !obj ||
          !obj.exp ||
          !obj.exp.trafficFilters ||
          typeof obj.exp.trafficFilters !== 'object'
        ) {
          return resp;
        }
        var current = String(obj.exp.trafficFilters.territory || '').toUpperCase();
        if (current === territory) return resp;
        obj.exp.trafficFilters.territory = territory;
        return jsonResponse(obj, resp);
      })
      .catch(function () {
        return resp;
      });
  }

  /* Fire-and-forget observation of the login response while Better xCloud
   * owns fetch. Never mutates or delays `resp`; all errors are swallowed. */
  function observeLoginResponsePassive(resp) {
    if (!resp || !resp.ok || resp.bodyUsed) return;

    if (!allowsJsonResponse(resp)) return;

    try {
      resp
        .clone()
        .json()
        .then(function (obj) {
          if (!obj || typeof obj !== 'object') return;
          if (obj.offeringSettings && Array.isArray(obj.offeringSettings.regions)) {
            reportRegions(obj.offeringSettings.regions);
          }
          if (obj.gsToken) window.__THE_BOX_GS_TOKEN__ = obj.gsToken;
        })
        .catch(function () {});
    } catch (e) {
      /* ignore passive observation error */
    }
  }

  /* ------------------------------------------------------------------ *
   * Configuration patch (vibration / native MKB / remote server details)*
   * ------------------------------------------------------------------ */
  function recordServerDetails(obj) {
    var sd = obj && obj.serverDetails;

    /* Each /configuration response describes the current console: rebuild the list. */
    var addrs = [];
    window.__THE_BOX_REMOTE_PLAY_ADDRS__ = addrs;
    if (!sd || typeof sd !== 'object') return false;

    function add(ip, port) {
      if (!ip) return;
      var value = String(ip);
      var ports = [];
      var parsedPort = parseInt(port, 10);
      if (isFinite(parsedPort) && parsedPort > 0 && parsedPort < 65536) ports.push(parsedPort);
      ports.push(9002);

      for (var i = 0; i < ports.length; i++) {
        var exists = false;
        for (var j = 0; j < addrs.length; j++) {
          if (addrs[j].ip === value && addrs[j].port === ports[i]) {
            exists = true;
            break;
          }
        }
        if (!exists) addrs.push({ ip: value, port: ports[i] });
      }
    }

    add(sd.ipAddress, sd.port);
    add(sd.ipV4Address, sd.ipV4Port);
    add(sd.ipV6Address, sd.ipV6Port);
    return addrs.length > 0;
  }

  function patchOverrides(obj, cfg) {
    if (!obj || typeof obj !== 'object') return false;
    var raw = obj.clientStreamingConfigOverrides;
    var isString = typeof raw === 'string';
    var overrides = raw;

    if (isString) {
      try {
        overrides = JSON.parse(raw);
      } catch (e) {
        overrides = null;
      }
    }
    if (!overrides || typeof overrides !== 'object') {
      overrides = {};
      isString = true;
    }

    if (!overrides.inputConfiguration || typeof overrides.inputConfiguration !== 'object') {
      overrides.inputConfiguration = {};
    }
    var ic = overrides.inputConfiguration;
    ic.enableVibration = cfg.enable_vibration !== false;

    if (cfg.native_mkb_mode === 'on') {
      ic.enableMouseInput = true;
      ic.enableKeyboardInput = true;
    } else if (cfg.native_mkb_mode === 'off') {
      ic.enableMouseInput = false;
      ic.enableKeyboardInput = false;
    }

    if (isString) obj.clientStreamingConfigOverrides = JSON.stringify(overrides);
    return true;
  }

  function patchConfigurationResponse(resp, cfg, isXhome) {
    if (!resp || !resp.ok) return resp;
    return resp
      .clone()
      .json()
      .then(function (obj) {
        if (!obj || typeof obj !== 'object') return resp;
        if (isXhome) {
          /* xHome: only remember the console addresses used for ICE injection. */
          recordServerDetails(obj);
          return resp;
        }
        return patchOverrides(obj, cfg) ? jsonResponse(obj, resp) : resp;
      })
      .catch(function () {
        return resp;
      });
  }

  /* ------------------------------------------------------------------ *
   * Play request optimizer                                              *
   * ------------------------------------------------------------------ */
  function handlePlayRequest(request, cfg, isXhome, isCloud) {
    var req;
    try {
      req = request instanceof Request ? request.clone() : new Request(request);
    } catch (e) {
      return nativeFetch(request);
    }

    var resolution = isCloud ? cfg.stream_resolution : cfg.remote_play_resolution;
    var osName = osNameForResolution(resolution);
    remoteSession = !isCloud;
    var mode = isCloud ? 'xcloud' : 'remote_play';

    var prepared;
    try {
      prepared = req.clone().text().then(function (text) {
        var headers = new Headers(req.headers);
        var body = null;
        var parsed = null;

        if (text) {
          try {
            parsed = JSON.parse(text);
          } catch (e) {
            parsed = null;
          }
        }
        if (parsed && typeof parsed === 'object') {
          if (!parsed.settings || typeof parsed.settings !== 'object') parsed.settings = {};
          if (osName) {
            try {
              headers.set('x-ms-device-info', JSON.stringify(generateMsDeviceInfo(osName)));
            } catch (e) {
              /* forbidden header, ignore */
            }
            parsed.settings.osName = osName;
          }
          if (isCloud && cfg.stream_locale && cfg.stream_locale !== 'default') {
            parsed.settings.locale = cfg.stream_locale;
          }
          body = JSON.stringify(parsed);
        } else {
          body = text;
        }

        return { headers: headers, body: body };
      });
    } catch (e) {
      return nativeFetch(request);
    }

    return prepared.then(
      function (params) {
        return fetchWithOptions(req, params.headers, params.body).then(function (resp) {
          if (resp && resp.ok) announceStreamActive(mode);
          return resp;
        });
      },
      function () {
        /* Preparation failed before anything went out: the native retry is safe. */
        return nativeFetch(request);
      }
    );
  }

  /* ------------------------------------------------------------------ *
   * ICE exchange patch                                                  *
   * ------------------------------------------------------------------ */
  function parseCandidate(text) {
    if (typeof text !== 'string') return null;
    var clean = text.trim().replace(/^a=/, '');
    var m = /^candidate:(\S+)\s+(\d+)\s+(\S+)\s+(\d+)\s+(\S+)\s+(\d+)\s+typ\s+(\S+)([\s\S]*)$/i.exec(clean);
    if (!m) return null;
    return {
      foundation: m[1],
      component: m[2],
      transport: m[3],
      priority: m[4],
      ip: m[5],
      port: m[6],
      type: m[7],
      rest: m[8] || ''
    };
  }

  function formatCandidate(c) {
    return (
      'candidate:' + c.foundation + ' ' + c.component + ' ' + c.transport + ' ' +
      c.priority + ' ' + c.ip + ' ' + c.port + ' typ ' + c.type + (c.rest || '')
    );
  }

  function isIpv6(candidate) {
    return candidate.ip.indexOf(':') >= 0;
  }

  function renumberCandidates(list, preferIpv6) {
    var ordered = list.slice();
    if (preferIpv6) {
      ordered.sort(function (a, b) {
        return (isIpv6(a) ? 0 : 1) - (isIpv6(b) ? 0 : 1);
      });
    }

    for (var i = 0; i < ordered.length; i++) {
      ordered[i].foundation = String(i + 1);
      ordered[i].priority = i === 0 ? '2130706431' : '1';
    }
    return ordered;
  }

  function hostCandidates() {
    var addrs = window.__THE_BOX_REMOTE_PLAY_ADDRS__;
    var out = [];
    if (!Array.isArray(addrs)) return out;
    for (var i = 0; i < addrs.length; i++) {
      var a = addrs[i];
      if (!a || !a.ip) continue;
      out.push({
        foundation: '9002',
        component: '1',
        transport: 'UDP',
        priority: '1',
        ip: String(a.ip),
        port: String(a.port || 9002),
        type: 'host',
        rest: ' generation 0'
      });
    }
    return out;
  }

  function transformCandidateStrings(strings, preferIpv6, appendHosts) {
    var parsed = [];
    for (var i = 0; i < strings.length; i++) {
      var c = parseCandidate(strings[i]);
      if (c) parsed.push(c);
    }
    var out = renumberCandidates(parsed, preferIpv6);
    if (appendHosts) out = out.concat(hostCandidates());

    var result = [];
    for (var j = 0; j < out.length; j++) result.push(formatCandidate(out[j]));
    return result;
  }

  function updateIceArray(items, preferIpv6, appendHosts) {
    var parsed = [];
    for (var i = 0; i < items.length; i++) {
      var item = items[i];
      var text = typeof item === 'string' ? item : item && typeof item.candidate === 'string' ? item.candidate : '';
      if (!text) continue;
      var trimmed = text.trim();
      if (trimmed === 'a=end-of-candidates' || trimmed === 'end-of-candidates') continue;
      var candidate = parseCandidate(text);
      if (candidate) parsed.push(candidate);
    }

    if (preferIpv6) {
      parsed.sort(function (a, b) {
        return (isIpv6(a) ? 0 : 1) - (isIpv6(b) ? 0 : 1);
      });
    }

    function newCandidate(value) {
      return {
        candidate: value,
        messageType: 'iceCandidate',
        sdpMLineIndex: '0',
        sdpMid: '0'
      };
    }

    var out = [];
    for (var j = 0; j < parsed.length; j++) {
      var c = parsed[j];
      var foundation = j + 1;
      var priority = foundation === 1 ? '2130706431' : '1';
      out.push(
        newCandidate(
          'a=candidate:' + foundation + ' ' + (c.component || '1') + ' ' + (c.transport || 'UDP') + ' ' +
            priority + ' ' + c.ip + ' ' + c.port + ' typ ' + (c.type || 'host') + (c.rest || '')
        )
      );
    }

    if (appendHosts) {
      var addrs = window.__THE_BOX_REMOTE_PLAY_ADDRS__;
      if (Array.isArray(addrs)) {
        for (var a = 0; a < addrs.length; a++) {
          var addr = addrs[a];
          if (!addr || !addr.ip) continue;
          out.push(
            newCandidate(
              'a=candidate:' + (out.length + 1) + ' 1 UDP 1 ' + addr.ip + ' ' +
                (addr.port || 9002) + ' typ host'
            )
          );
        }
      }
    }

    out.push(newCandidate('a=end-of-candidates'));
    return out;
  }

  function transformSdpCandidates(sdp, preferIpv6, appendHosts) {
    var eol = sdp.indexOf('\r\n') >= 0 ? '\r\n' : '\n';
    var lines = sdp.split(/\r\n|\n/);
    var strings = [];
    var prefix = 'a=';
    var found = false;

    for (var i = 0; i < lines.length; i++) {
      if (/^(?:a=)?candidate:/i.test(lines[i])) {
        if (!found) {
          prefix = /^a=/.test(lines[i]) ? 'a=' : '';
          found = true;
        }
        strings.push(lines[i]);
      }
    }
    if (!strings.length) return sdp;

    var transformed = transformCandidateStrings(strings, preferIpv6, appendHosts);
    var candidateLines = [];
    for (var t = 0; t < transformed.length; t++) candidateLines.push(prefix + transformed[t]);

    var filtered = [];
    for (var f = 0; f < lines.length; f++) {
      var line = lines[f];
      if (/^(?:a=)?candidate:/i.test(line)) continue;
      if (line.trim() === 'a=end-of-candidates') continue;
      filtered.push(line);
    }
    filtered = filtered.concat(candidateLines);
    filtered.push('a=end-of-candidates');
    return filtered.join(eol);
  }

  function transformIceExchange(raw, preferIpv6, appendHosts) {
    var parsed = null;
    try {
      parsed = JSON.parse(raw);
    } catch (e) {
      parsed = null;
    }

    if (parsed && typeof parsed === 'object') {
      var arr = null;
      var holder = null;
      var key = null;

      if (Array.isArray(parsed)) {
        arr = parsed;
      } else if (Array.isArray(parsed.candidates)) {
        arr = parsed.candidates;
        holder = parsed;
        key = 'candidates';
      } else {
        for (var prop in parsed) {
          if (!Object.prototype.hasOwnProperty.call(parsed, prop)) continue;
          if (Array.isArray(parsed[prop]) && parsed[prop].length) {
            var first = parsed[prop][0];
            var candidateText =
              typeof first === 'string' ? first : first && typeof first.candidate === 'string' ? first.candidate : '';
            if (candidateText && /candidate:/i.test(candidateText)) {
              arr = parsed[prop];
              holder = parsed;
              key = prop;
              break;
            }
          }
        }
      }

      if (arr) {
        var rebuilt = updateIceArray(arr, preferIpv6, appendHosts);
        if (holder && key) holder[key] = rebuilt;
        else parsed = rebuilt;
        return JSON.stringify(parsed);
      }

      if (typeof parsed.sdp === 'string') {
        parsed.sdp = transformSdpCandidates(parsed.sdp, preferIpv6, appendHosts);
        return JSON.stringify(parsed);
      }
      return raw;
    }

    if (typeof raw === 'string' && raw.toLowerCase().indexOf('candidate:') >= 0) {
      return transformSdpCandidates(raw, preferIpv6, appendHosts);
    }
    return raw;
  }

  function patchIceResponse(resp, cfg, isXhome) {
    if (!resp || !resp.ok) return resp;
    return resp
      .clone()
      .json()
      .then(function (obj) {
        if (!obj || typeof obj !== 'object' || typeof obj.exchangeResponse !== 'string') return resp;
        if (!obj.exchangeResponse) return resp;

        var preferIpv6 = isXhome ? !!cfg.remote_play_prefer_ipv6 : !!cfg.prefer_ipv6;
        var hasHostAddrs =
          isXhome &&
          Array.isArray(window.__THE_BOX_REMOTE_PLAY_ADDRS__) &&
          window.__THE_BOX_REMOTE_PLAY_ADDRS__.length > 0;
        /* Nothing to rewrite unless IPv6 preference or Remote Play host injection
         * is requested; leave the response byte-for-byte untouched otherwise. */
        if (!preferIpv6 && !hasHostAddrs) return resp;

        var patched = transformIceExchange(obj.exchangeResponse, preferIpv6, isXhome);
        if (!patched || patched === obj.exchangeResponse) return resp;

        obj.exchangeResponse = patched;
        return jsonResponse(obj, resp);
      })
      .catch(function () {
        return resp;
      });
  }

  /* ------------------------------------------------------------------ *
   * fetch hook                                                          *
   * ------------------------------------------------------------------ */
  function captureLoginTokenFromText(text) {
    if (!text || typeof text !== 'string') return;
    try {
      var body = JSON.parse(text);
      if (body && typeof body.token === 'string' && body.token) {
        window.__THE_BOX_CAPTURED_GSSV_TOKEN__ = body.token;
      }
    } catch (e) {
      /* non-JSON body */
    }
  }

  /* A console that is still waking reports Failed/WNSError with
   * WaitingForServerToRegister on the first state polls; the page would
   * abort on that, so retry the same GET until the console registers. */
  function retryXhomeWake(input, init) {
    var signal = null;
    try {
      if (init && init.signal) signal = init.signal;
      else if (input && typeof input === 'object' && input.signal) signal = input.signal;
    } catch (e) {
      signal = null;
    }

    function isAborted() {
      try {
        return !!(signal && signal.aborted);
      } catch (e) {
        return false;
      }
    }

    function isWnsWakeFailure(obj) {
      if (!obj || obj.state !== 'Failed') return false;
      var details = obj.errorDetails;
      if (!details || details.code !== 'WNSError') return false;
      var message = details.message ? String(details.message).toLowerCase() : '';
      return message.indexOf('waitingforservertoregister') >= 0;
    }

    function makeAttemptRequest() {
      if (input && typeof input === 'object' && typeof input.clone === 'function') {
        if (typeof Request !== 'undefined' && input instanceof Request) {
          return { request: new Request(input.clone(), init), useInit: false };
        }
        return { request: input.clone(), useInit: true };
      }
      return { request: input, useInit: true };
    }

    /* A Request that cannot be cloned cannot be safely retried, so probe
     * cloneability up front and fall back to a single native call. */
    try {
      makeAttemptRequest();
    } catch (e) {
      return nativeFetch(input, init);
    }

    var retries = 0;

    function attempt() {
      var prepared;
      try {
        prepared = makeAttemptRequest();
      } catch (e) {
        return nativeFetch(input, init);
      }
      var pending = prepared.useInit ? nativeFetch(prepared.request, init) : nativeFetch(prepared.request);
      return pending.then(function (resp) {
        if (!resp || !resp.ok) return resp;
        var cloned;
        try {
          cloned = resp.clone();
        } catch (e) {
          return resp;
        }
        var clonedJson;
        try {
          clonedJson = cloned.json();
        } catch (e) {
          return resp;
        }
        return Promise.resolve(clonedJson)
          .then(function (obj) {
            if (!isWnsWakeFailure(obj)) return resp;
            if (retries >= 12 || isAborted()) return resp;
            retries += 1;
            return new Promise(function (resolve) {
              setTimeout(resolve, 2500);
            }).then(function () {
              if (isAborted()) return resp;
              return attempt();
            });
          })
          .catch(function () {
            return resp;
          });
      });
    }

    return attempt();
  }

  function installFetch() {
    if (!nativeFetch || window.fetch.__theBoxPatched) return;

    function captureLoginTokenPassive(input, init) {
      try {
        if (init && typeof init.body === 'string') {
          captureLoginTokenFromText(init.body);
          return;
        }
        if (input && typeof input === 'object' && typeof input.clone === 'function') {
          input
            .clone()
            .text()
            .then(captureLoginTokenFromText)
            .catch(function () {});
        }
      } catch (e) {
        /* ignore passive capture error */
      }
    }

    function theBoxFetch(input, init) {
      var rawUrl = urlOf(input);
      /* Better xCloud fast path: only xboxlive.com traffic needs any hooking. */
      if (bxActive() && rawUrl.toLowerCase().indexOf('xboxlive.com') === -1) {
        return nativeFetch.apply(this, arguments);
      }
      var info = parseUrlInfo(rawUrl);
      var url = info.href;
      var host = info.host;
      var pathname = info.pathname;
      var method = 'GET';
      try {
        if (init && init.method) method = String(init.method).toUpperCase();
        else if (input && typeof input === 'object' && input.method) method = String(input.method).toUpperCase();
      } catch (e) {
        method = 'GET';
      }

      var isLogin = isLoginUser(url);
      var isXhome = isXhomeUrl(url);

      if (isLogin && !isXhome && method === 'POST') {
        captureLoginTokenPassive(input, init);
      }

      if (isXhomeStateUrl(url) && method === 'GET') return retryXhomeWake(input, init);

      if (bxActive()) {
        var bxPromise = nativeFetch.apply(this, arguments);
        if (isLogin && !isXhome && method === 'POST' && bxPromise && typeof bxPromise.then === 'function') {
          bxPromise
            .then(function (resp) {
              observeLoginResponsePassive(resp);
            })
            .catch(function () {});
        }
        return bxPromise;
      }

      var cfg = getCfg();

      if (cfg.block_telemetry !== false && isTelemetry(rawUrl)) {
        return Promise.resolve(
          new Response('{"acc":1,"webResult":{}}', {
            status: 200,
            statusText: 'OK',
            headers: { 'Content-Type': 'application/json' }
          })
        );
      }

      if (isLogin && !isXhome && method === 'POST') {
        if (cfg.bypass_ip) {
          var req;
          try {
            req = input instanceof Request ? new Request(input.clone(), init) : new Request(input, init);
          } catch (e) {
            return nativeFetch(input, init);
          }
          var headers = new Headers(req.headers);
          try {
            headers.set('X-Forwarded-For', String(cfg.bypass_ip));
          } catch (e) {
            /* forbidden header */
          }
          var prepared;
          try {
            prepared = req.clone().text().then(function (text) {
              captureLoginTokenFromText(text);
              return text;
            });
          } catch (e) {
            return nativeFetch(input, init);
          }
          return prepared.then(
            function (text) {
              return fetchWithOptions(req, headers, text || null).then(function (resp) {
                return patchLoginResponse(resp, cfg);
              });
            },
            function () {
              /* Preparation failed before anything went out: the native retry is safe. */
              return nativeFetch(input, init);
            }
          );
        }
        return nativeFetch(input, init).then(function (resp) {
          return patchLoginResponse(resp, cfg);
        });
      }

      /* Emerald (play.xbox.com territory) requests: forward the spoofed client
       * IP so Microsoft's experimentation service delivers the right territory. */
      if (cfg.bypass_ip && isEmeraldHost(host) && method !== 'OPTIONS') {
        var eReq;
        try {
          eReq = input instanceof Request ? new Request(input.clone(), init) : new Request(input, init);
        } catch (e) {
          return nativeFetch(input, init);
        }
        var eHeaders = new Headers(eReq.headers);
        try {
          eHeaders.set('X-Forwarded-For', String(cfg.bypass_ip));
          eHeaders.set('Forwarded', formatForwardedHeader(cfg.bypass_ip));
        } catch (e) {
          /* forbidden header */
        }
        if (method === 'GET' || method === 'HEAD') {
          var eResp = fetchWithOptions(eReq, eHeaders, null);
          if (isEmeraldExperimentation(host, pathname)) {
            return eResp.then(function (resp) {
              return patchEmeraldExperimentationResponse(resp, targetBypassTerritory(cfg));
            });
          }
          return eResp;
        }
        var ePrepared;
        try {
          ePrepared = eReq.clone().text();
        } catch (e) {
          return nativeFetch(input, init);
        }
        return ePrepared.then(
          function (text) {
            var pending = fetchWithOptions(eReq, eHeaders, text || null);
            if (isEmeraldExperimentation(host, pathname)) {
              return pending.then(function (resp) {
                return patchEmeraldExperimentationResponse(resp, targetBypassTerritory(cfg));
              });
            }
            return pending;
          },
          function () {
            return nativeFetch(input, init);
          }
        );
      }

      /* /v1/offerings/user: region offers are resolved from the client IP, so
       * forward the spoofed address on the POST body as-is. */
      if (cfg.bypass_ip && isOfferingsUser(host, pathname) && method === 'POST') {
        var oReq;
        try {
          oReq = input instanceof Request ? new Request(input.clone(), init) : new Request(input, init);
        } catch (e) {
          return nativeFetch(input, init);
        }
        var oHeaders = new Headers(oReq.headers);
        try {
          oHeaders.set('X-Forwarded-For', String(cfg.bypass_ip));
        } catch (e) {
          /* forbidden header */
        }
        var oPrepared;
        try {
          oPrepared = oReq.clone().text();
        } catch (e) {
          return nativeFetch(input, init);
        }
        return oPrepared.then(
          function (text) {
            return fetchWithOptions(oReq, oHeaders, text || null);
          },
          function () {
            return nativeFetch(input, init);
          }
        );
      }

      if (isCloudPlay(url) || isHomePlay(url)) {
        var playReq;
        try {
          playReq = new Request(input, init);
        } catch (e) {
          return nativeFetch(input, init);
        }
        return handlePlayRequest(playReq, cfg, isXhome, isCloudPlay(url));
      }

      /* Zero-wrapper fast path: only configuration / ICE GETs are inspected.
       * Everything else goes straight to the native fetch untouched. */
      if (method === 'GET' && (isConfiguration(url) || isIceExchange(url))) {
        var configRequest = isConfiguration(url);
        return nativeFetch(input, init).then(function (resp) {
          try {
            if (configRequest) return patchConfigurationResponse(resp, cfg, isXhome);
            return patchIceResponse(resp, cfg, isXhome);
          } catch (e) {
            /* never break a response */
            return resp;
          }
        });
      }

      return nativeFetch(input, init);
    }

    try {
      Object.defineProperty(theBoxFetch, '__theBoxPatched', { value: true });
    } catch (e) {
      theBoxFetch.__theBoxPatched = true;
    }
    window.fetch = theBoxFetch;
  }

  /* ------------------------------------------------------------------ *
   * XMLHttpRequest hook                                                 *
   * ------------------------------------------------------------------ */
  function simulateBlockedXhr(xhr) {
    setTimeout(function () {
      try {
        Object.defineProperty(xhr, 'readyState', { value: 4, configurable: true });
        Object.defineProperty(xhr, 'status', { value: 204, configurable: true });
        Object.defineProperty(xhr, 'statusText', { value: 'No Content', configurable: true });
        Object.defineProperty(xhr, 'responseText', { value: '', configurable: true });
        Object.defineProperty(xhr, 'response', { value: '', configurable: true });
        xhr.dispatchEvent(new Event('readystatechange'));
        xhr.dispatchEvent(new Event('load'));
        xhr.dispatchEvent(new Event('loadend'));
      } catch (e) {
        /* ignore */
      }
    }, 0);
  }

  function installXhr() {
    var NativeXhr = window.XMLHttpRequest;
    if (!NativeXhr || !NativeXhr.prototype) return;
    if (NativeXhr.prototype.__theBoxPatched) return;

    var proto = NativeXhr.prototype;
    var nativeOpen = proto.open;
    var nativeSend = proto.send;
    var nativeSetHeader = proto.setRequestHeader;
    var metaMap = new WeakMap();

    proto.open = function (method, url) {
      metaMap.set(this, {
        method: String(method || 'GET').toUpperCase(),
        url: String(url || '')
      });
      return nativeOpen.apply(this, arguments);
    };

    proto.send = function (body) {
      var meta = metaMap.get(this);
      var outBody = body;

      try {
        if (meta && meta.method === 'POST' && typeof outBody === 'string') {
          var loginUrl = absoluteUrl(meta.url);
          if (isLoginUser(loginUrl) && !isXhomeUrl(loginUrl)) {
            captureLoginTokenFromText(outBody);
          }
        }
      } catch (e) {
        /* ignore passive capture error */
      }

      try {
        if (bxActive()) return nativeSend.apply(this, arguments);
        var cfg = getCfg();
        var url = absoluteUrl(meta ? meta.url : '');

        if (cfg.block_telemetry !== false && isTelemetry(url)) {
          simulateBlockedXhr(this);
          return undefined;
        }

        if (meta && meta.method === 'POST' && cfg.bypass_ip && isLoginUser(url) && !isXhomeUrl(url)) {
          try {
            nativeSetHeader.call(this, 'X-Forwarded-For', String(cfg.bypass_ip));
          } catch (e) {
            /* ignore */
          }
        }

        if ((isCloudPlay(url) || isHomePlay(url)) && typeof outBody === 'string' && outBody) {
          var isCloud = isCloudPlay(url);
          var resolution = isCloud ? cfg.stream_resolution : cfg.remote_play_resolution;
          var osName = osNameForResolution(resolution);
          try {
            var parsed = JSON.parse(outBody);
            if (parsed && typeof parsed === 'object') {
              if (!parsed.settings || typeof parsed.settings !== 'object') parsed.settings = {};
              if (osName) {
                try {
                  nativeSetHeader.call(this, 'x-ms-device-info', JSON.stringify(generateMsDeviceInfo(osName)));
                } catch (e) {
                  /* ignore */
                }
                parsed.settings.osName = osName;
              }
              if (isCloud && cfg.stream_locale && cfg.stream_locale !== 'default') {
                parsed.settings.locale = cfg.stream_locale;
              }
              outBody = JSON.stringify(parsed);
            }
          } catch (e) {
            /* non JSON body */
          }
          remoteSession = !isCloud;
          var mode = isCloud ? 'xcloud' : 'remote_play';
          var xhr = this;
          var onPlayLoad = function () {
            try {
              if (xhr.status >= 200 && xhr.status < 300) announceStreamActive(mode);
            } catch (e) {
              /* ignore status read error */
            }
          };
          var cleanupPlayLoad = function () {
            xhr.removeEventListener('load', onPlayLoad);
            xhr.removeEventListener('error', cleanupPlayLoad);
            xhr.removeEventListener('abort', cleanupPlayLoad);
            xhr.removeEventListener('timeout', cleanupPlayLoad);
            xhr.removeEventListener('loadend', cleanupPlayLoad);
          };
          xhr.addEventListener('load', onPlayLoad);
          xhr.addEventListener('error', cleanupPlayLoad);
          xhr.addEventListener('abort', cleanupPlayLoad);
          xhr.addEventListener('timeout', cleanupPlayLoad);
          xhr.addEventListener('loadend', cleanupPlayLoad);
        }
      } catch (e) {
        /* fall back to native send */
      }

      return nativeSend.call(this, outBody);
    };

    try {
      Object.defineProperty(proto, '__theBoxPatched', { value: true });
    } catch (e) {
      /* ignore */
    }
  }

  /* ------------------------------------------------------------------ *
   * SDP / RTCPeerConnection hook                                        *
   * ------------------------------------------------------------------ */
  var statsSamples = new WeakMap();
  var ICE_DISCONNECT_GRACE_MS = 3000;
  var ICE_RECOVERY_TIMEOUT_MS = 20000;
  var ICE_RETRY_DELAYS_MS = [2000, 4000];

  function patchSdp(sdp, cfg) {
    if (typeof sdp !== 'string' || !sdp) return sdp;
    var eol = sdp.indexOf('\r\n') >= 0 ? '\r\n' : '\n';
    var lines = sdp.split(/\r\n|\n/);
    var videoIndex = -1;
    for (var i = 0; i < lines.length; i++) {
      if (lines[i].indexOf('m=video ') === 0) {
        videoIndex = i;
        break;
      }
    }
    if (videoIndex === -1) return sdp;

    var videoEnd = lines.length;
    for (var e = videoIndex + 1; e < lines.length; e++) {
      if (lines[e].indexOf('m=') === 0) {
        videoEnd = e;
        break;
      }
    }

    if (typeof cfg.max_video_bitrate_kbps === 'number' && cfg.max_video_bitrate_kbps > 0) {
      var kbps = Math.round(cfg.max_video_bitrate_kbps);
      /* Drop every pre-existing b=AS: in the video section first. */
      for (var b = videoIndex + 1; b < videoEnd; b++) {
        if (lines[b].indexOf('b=AS:') === 0) {
          lines.splice(b, 1);
          videoEnd--;
          b--;
        }
      }
      /* RFC 4566 places b= after i= and c=, so skip those before inserting. */
      var insertAt = videoIndex + 1;
      while (
        insertAt < videoEnd &&
        (lines[insertAt].indexOf('i=') === 0 || lines[insertAt].indexOf('c=') === 0)
      ) {
        insertAt++;
      }
      lines.splice(insertAt, 0, 'b=AS:' + kbps);
      videoEnd++;
    }

    var profile = cfg.codec_profile;
    if (profile && profile !== 'default') {
      var wanted = profile === 'high' ? '4d' : profile === 'low' ? '420' : '42e';
      var fmtpProfiles = {};
      var h264Payloads = {};

      for (var k = videoIndex + 1; k < videoEnd; k++) {
        var fmtp = /^a=fmtp:(\d+)\s+(.+)$/.exec(lines[k]);
        if (fmtp) {
          var level = /profile-level-id=([0-9a-fA-F]{6})/.exec(fmtp[2]);
          if (level) fmtpProfiles[fmtp[1]] = level[1].toLowerCase();
        }
        var rtpmap = /^a=rtpmap:(\d+)\s+H264/i.exec(lines[k]);
        if (rtpmap) h264Payloads[rtpmap[1]] = true;
      }

      var parts = lines[videoIndex].split(' ');
      if (parts.length > 3) {
        var head = parts.slice(0, 3);
        var payloads = parts.slice(3);
        var preferred = [];
        var others = [];
        for (var p = 0; p < payloads.length; p++) {
          var pt = payloads[p];
          var matches =
            h264Payloads[pt] &&
            fmtpProfiles[pt] &&
            fmtpProfiles[pt].indexOf(wanted) === 0;
          if (matches) preferred.push(pt);
          else others.push(pt);
        }
        if (preferred.length) {
          lines[videoIndex] = head.concat(preferred, others).join(' ');
        }
      }
    }

    return lines.join(eol);
  }

  function cloneDescriptionWithPatchedSdp(description, cfg) {
    if (!description || typeof description !== 'object' || typeof description.sdp !== 'string') return null;
    var copy = {};
    for (var key in description) {
      if (Object.prototype.hasOwnProperty.call(description, key)) copy[key] = description[key];
    }
    /* RTCSessionDescription exposes `type` as a WebIDL accessor on the prototype,
     * not as an own property, so copy it explicitly to avoid losing it. */
    if (description.type !== undefined) copy.type = description.type;
    copy.sdp = patchSdp(description.sdp, cfg);
    return copy;
  }

  function installPeerConnection() {
    var Native = window.RTCPeerConnection;
    if (!Native) return;
    if (Native.__theBoxPatched) return;

    var liveSet = window.__THE_BOX_PCS__;
    if (!(liveSet instanceof Set)) {
      liveSet = new Set();
      window.__THE_BOX_PCS__ = liveSet;
    }
    var connectedSet = new Set();
    var recoveries = new Map();
    var networkOnline = navigator.onLine !== false;

    streamConnectionProbe = function () {
      return connectedSet.size > 0;
    };

    function emitRecovery(state) {
      window.dispatchEvent(new CustomEvent('the-box:recovery', { detail: { state: state } }));
    }

    function stopRetry(recovery) {
      clearTimeout(recovery.retryTimer);
      recovery.retryTimer = null;
    }

    function stopRecovery(pc) {
      var recovery = recoveries.get(pc);
      if (!recovery) return false;
      stopRetry(recovery);
      clearTimeout(recovery.expiryTimer);
      recoveries.delete(pc);
      return recoveries.size === 0;
    }

    function removePeerConnection(pc, expired) {
      var recoveryEnded = stopRecovery(pc);
      var wasLive = liveSet.delete(pc);
      var wasConnected = connectedSet.delete(pc);
      statsSamples.delete(pc);
      if (recoveryEnded) {
        if (connectedSet.size > 0) emitRecovery('restored');
        else if (expired) emitRecovery('expired');
      }
      if (connectedSet.size === 0 && (wasConnected || (wasLive && liveSet.size === 0))) {
        announceStreamInactive();
      }
    }

    function peerState(pc) {
      var connection = pc.connectionState;
      var ice = pc.iceConnectionState;
      if (isClosedPeer(pc)) return 'closed';
      if (connection === 'failed' || ice === 'failed') return 'failed';
      if (connection === 'disconnected' || ice === 'disconnected') return 'disconnected';
      if (connection) return connection;
      return ice === 'completed' ? 'connected' : ice;
    }

    function scheduleRetry(pc, recovery) {
      if (!networkOnline || recovery.retryTimer !== null || typeof pc.restartIce !== 'function' ||
          recovery.attempts > ICE_RETRY_DELAYS_MS.length) return;

      recovery.retryTimer = setTimeout(function () {
        recovery.retryTimer = null;
        var state = peerState(pc);
        if (state === 'closed' || state === 'connected' || performance.now() >= recovery.deadline) {
          updatePeerConnection(pc);
          return;
        }
        if (!networkOnline) return;
        if ((state === 'failed' || state === 'disconnected') && pc.signalingState === 'stable') {
          var delay = ICE_RETRY_DELAYS_MS[recovery.attempts] || 0;
          recovery.attempts++;
          recovery.nextAttemptAt = performance.now() + delay;
          try {
            // The portal owns negotiation and SDP exchange after this request.
            pc.restartIce();
          } catch (e) {
            /* Keep the same bounded retry schedule if the request fails. */
          }
        } else {
          recovery.nextAttemptAt = performance.now() + 1000;
        }
        if (recoveries.get(pc) === recovery) scheduleRetry(pc, recovery);
      }, Math.max(0, recovery.nextAttemptAt - performance.now()));
    }

    function updatePeerConnection(pc, deadlineReached) {
      var state = peerState(pc);
      if (state === 'closed') {
        removePeerConnection(pc, false);
        return;
      }
      if (state === 'connected' && networkOnline) {
        liveSet.add(pc);
        connectedSet.add(pc);
        var recoveryEnded = stopRecovery(pc);
        var streamMode = remoteSession || /\/(?:remoteplay|consoles\/launch)(?:\/|$)/i.test(location.pathname)
          ? 'remote_play'
          : 'xcloud';
        announceStreamActive(streamMode);
        if (recoveryEnded) emitRecovery('restored');
        return;
      }
      if (!connectedSet.has(pc)) {
        if (state === 'failed') removePeerConnection(pc, false);
        return;
      }

      var recovery = recoveries.get(pc);
      if (!recovery) {
        if (networkOnline && state !== 'failed' && state !== 'disconnected') return;
        var now = performance.now();
        recovery = {
          attempts: 0,
          deadline: now + ICE_RECOVERY_TIMEOUT_MS,
          nextAttemptAt: now + (networkOnline && state === 'disconnected' ? ICE_DISCONNECT_GRACE_MS : 0),
          retryTimer: null,
          expiryTimer: setTimeout(function () { updatePeerConnection(pc, true); }, ICE_RECOVERY_TIMEOUT_MS)
        };
        recoveries.set(pc, recovery);
        if (recoveries.size === 1) emitRecovery('retrying');
      }
      if (recoveries.get(pc) !== recovery) return;
      if (deadlineReached === true || performance.now() >= recovery.deadline) {
        removePeerConnection(pc, true);
      } else if (networkOnline) {
        scheduleRetry(pc, recovery);
      } else {
        stopRetry(recovery);
      }
    }

    window.addEventListener('offline', function () {
      networkOnline = false;
      connectedSet.forEach(function (pc) { updatePeerConnection(pc); });
    });
    window.addEventListener('online', function () {
      networkOnline = true;
      connectedSet.forEach(function (pc) { updatePeerConnection(pc); });
    });

    function TheBoxPeerConnection() {
      var pc = new Native(...arguments);
      liveSet.add(pc);

      function onConnectionStateChange() {
        updatePeerConnection(pc);
        if (peerState(pc) !== 'closed') return;
        pc.removeEventListener('connectionstatechange', onConnectionStateChange);
        pc.removeEventListener('iceconnectionstatechange', onConnectionStateChange);
      }

      pc.addEventListener('connectionstatechange', onConnectionStateChange);
      pc.addEventListener('iceconnectionstatechange', onConnectionStateChange);
      // A local close() need not dispatch a connection-state event.
      var nativeClose = pc.close;
      if (typeof nativeClose === 'function') {
        pc.close = function () {
          var result = nativeClose.apply(this, arguments);
          if (this === pc) onConnectionStateChange();
          return result;
        };
      }

      /* Better xCloud owns SDP, including negotiation after an ICE restart. */
      if (bxActive()) return pc;

      var nativeSetLocal = pc.setLocalDescription;
      var nativeSetRemote = pc.setRemoteDescription;

      pc.setLocalDescription = function (description) {
        if (bxActive()) return nativeSetLocal.apply(pc, arguments);
        try {
          var cfg = sessionConfig();
          var copy = cloneDescriptionWithPatchedSdp(description, cfg);
          if (copy) return nativeSetLocal.apply(pc, [copy]);
          if (typeof description === 'string') {
            return nativeSetLocal.apply(pc, [patchSdp(description, cfg)]);
          }
        } catch (e) {
          /* fall through */
        }
        return nativeSetLocal.apply(pc, arguments);
      };

      pc.setRemoteDescription = function (description) {
        if (bxActive()) return nativeSetRemote.apply(pc, arguments);
        try {
          var cfg = sessionConfig();
          var copy = cloneDescriptionWithPatchedSdp(description, cfg);
          if (copy) return nativeSetRemote.apply(pc, [copy]);
          if (typeof description === 'string') {
            return nativeSetRemote.apply(pc, [patchSdp(description, cfg)]);
          }
        } catch (e) {
          /* fall through */
        }
        return nativeSetRemote.apply(pc, arguments);
      };

      return pc;
    }

    TheBoxPeerConnection.prototype = Native.prototype;

    try {
      Object.defineProperty(TheBoxPeerConnection, 'name', { value: 'RTCPeerConnection' });
    } catch (e) {
      /* ignore */
    }
    try {
      Object.defineProperty(TheBoxPeerConnection, '__theBoxPatched', { value: true });
    } catch (e) {
      TheBoxPeerConnection.__theBoxPatched = true;
    }

    window.RTCPeerConnection = TheBoxPeerConnection;
    if (window.webkitRTCPeerConnection === Native) {
      window.webkitRTCPeerConnection = TheBoxPeerConnection;
    }
    if (window.mozRTCPeerConnection === Native) {
      window.mozRTCPeerConnection = TheBoxPeerConnection;
    }
  }

  /* Stats collection is pull-only: the overlay HUD calls it while visible. */
  var pendingStats = null;
  window.__THE_BOX_GET_STATS__ = function () {
    if (!pendingStats) {
      pendingStats = Promise.resolve().then(collectStats).finally(function () {
        pendingStats = null;
      });
    }
    return pendingStats;
  };

  function isClosedPeer(pc) {
    return pc.connectionState === 'closed' || pc.iceConnectionState === 'closed' || pc.signalingState === 'closed';
  }

  async function collectStats() {
    var out = {
      active: false,
      fps: 0,
      bitrate_kbps: 0,
      rtt_ms: null,
      packets_lost: 0,
      loss_pct: null,
      jitter_ms: null,
      frames_decoded: 0,
      frames_dropped: 0,
      width: 0,
      height: 0,
      codec: ''
    };

    var set = window.__THE_BOX_PCS__;
    if (!(set instanceof Set) || set.size === 0) return out;

    var pcs = Array.from(set);
    var nominatedRtt = null;
    var succeededRtt = null;

    for (var i = 0; i < pcs.length; i++) {
      var pc = pcs[i];
      if (!set.has(pc) || isClosedPeer(pc)) continue;
      var report = null;
      try {
        report = await pc.getStats();
      } catch (e) {
        /* The connection can be active before stats are available. */
      }
      if (!set.has(pc) || isClosedPeer(pc)) continue;
      out.active = true;
      if (!report) continue;
      var now = performance.now();
      var previousSamples = statsSamples.get(pc);
      var flowSamples = new Map();
      var flows = [];
      report.forEach(function (stat) {
        if (stat.type === 'inbound-rtp' && (stat.kind === 'video' || stat.mediaType === 'video')) {
          /* Ignore inactive video streams that have not decoded anything yet. */
          if (!stat.bytesReceived && !stat.framesDecoded && !stat.framesPerSecond && !stat.packetsReceived) return;
          var flowId = stat.id ?? stat.ssrc;
          var prev = flowId != null && previousSamples ? previousSamples.get(flowId) : null;
          if (prev && prev.ssrc !== stat.ssrc) prev = null;
          var bytes = Number.isFinite(stat.bytesReceived) ? stat.bytesReceived : null;
          var lost = Number.isFinite(stat.packetsLost) ? stat.packetsLost : null;
          var received = Number.isFinite(stat.packetsReceived) ? stat.packetsReceived : null;
          var bitrate = null;
          var loss = null;
          if (prev) {
            var dt = (now - prev.timestamp) / 1000;
            var bytesReset = bytes !== null && prev.bytes !== null && bytes < prev.bytes;
            if (dt > 0 && bytes !== null && prev.bytes !== null && !bytesReset) {
              bitrate = Math.round(((bytes - prev.bytes) * 8) / 1000 / dt);
            }
            if (!bytesReset && lost !== null && received !== null && prev.lost !== null && prev.received !== null) {
              var lostDelta = lost - prev.lost;
              var receivedDelta = received - prev.received;
              var total = lostDelta + receivedDelta;
              if (lostDelta >= 0 && receivedDelta >= 0 && total > 0) loss = (lostDelta / total) * 100;
            }
          }
          if (flowId != null) {
            flowSamples.set(flowId, { timestamp: now, bytes: bytes, lost: lost, received: received, ssrc: stat.ssrc });
          }
          var isActive =
            stat.active === true ||
            (stat.active === undefined &&
              typeof stat.framesPerSecond === 'number' &&
              stat.framesPerSecond > 0);
          var codecName = '';
          if (stat.codecId && report.get) {
            try {
              var codec = report.get(stat.codecId);
              if (codec && codec.mimeType) codecName = String(codec.mimeType).replace('video/', '');
            } catch (e) {
              /* ignore */
            }
          }
          flows.push({
            active: isActive,
            bitrate: bitrate,
            decoder: stat.decoderImplementation || '',
            powerEfficient: typeof stat.powerEfficientDecoder === 'boolean' ? stat.powerEfficientDecoder : null,
            framesPerSecond: typeof stat.framesPerSecond === 'number' ? stat.framesPerSecond : 0,
            framesDecoded: typeof stat.framesDecoded === 'number' ? stat.framesDecoded : 0,
            framesDropped: typeof stat.framesDropped === 'number' ? stat.framesDropped : 0,
            packetsLost: lost ?? 0,
            lossPct: loss,
            jitter_ms: typeof stat.jitter === 'number' ? Math.round(stat.jitter * 1000) : null,
            width: typeof stat.frameWidth === 'number' ? stat.frameWidth : 0,
            height: typeof stat.frameHeight === 'number' ? stat.frameHeight : 0,
            codec: codecName
          });
        } else if (stat.type === 'candidate-pair') {
          if (typeof stat.currentRoundTripTime === 'number') {
            var rtt = Math.round(stat.currentRoundTripTime * 1000);
            if (stat.nominated === true) {
              nominatedRtt = rtt;
            } else if (stat.state === 'succeeded' && succeededRtt === null) {
              succeededRtt = rtt;
            }
          }
        }
      });
      statsSamples.set(pc, flowSamples);

      var activeFlow = null;
      var lastDataFlow = null;
      for (var f = 0; f < flows.length; f++) {
        if (flows[f].active && !activeFlow) activeFlow = flows[f];
        if (flows[f].bitrate !== null) lastDataFlow = flows[f];
      }
      var metricsFlow = activeFlow || lastDataFlow || (flows.length ? flows[flows.length - 1] : null);
      if (metricsFlow) {
        if (activeFlow && activeFlow.bitrate !== null) out.bitrate_kbps = activeFlow.bitrate;
        else if (lastDataFlow) out.bitrate_kbps = lastDataFlow.bitrate;
        out.decoder = metricsFlow.decoder;
        out.power_efficient = metricsFlow.powerEfficient;
        out.fps = metricsFlow.framesPerSecond;
        out.frames_decoded = metricsFlow.framesDecoded;
        out.frames_dropped = metricsFlow.framesDropped;
        out.packets_lost = metricsFlow.packetsLost;
        out.loss_pct = metricsFlow.lossPct;
        out.jitter_ms = metricsFlow.jitter_ms;
        out.width = metricsFlow.width;
        out.height = metricsFlow.height;
        if (metricsFlow.codec) out.codec = metricsFlow.codec;
      }
    }

    out.rtt_ms = nominatedRtt !== null ? nominatedRtt : succeededRtt;

    return out;
  }

  /* ------------------------------------------------------------------ *
   * Remote Play console discovery API                                   *
   * ------------------------------------------------------------------ */
  function tokenExpiryMs(token) {
    if (!token || typeof token !== 'object') return 0;
    var exp = token.expiresOn || token.expires || token.expiry || token.expires_at || token.expiration;
    if (exp === undefined || exp === null) return 0;
    if (typeof exp === 'number') {
      if (!isFinite(exp)) return 0;
      return exp > 1e12 ? exp : exp * 1000;
    }
    var parsed = Date.parse(String(exp));
    return isNaN(parsed) ? 0 : parsed;
  }

  function tokenIsValid(token) {
    if (!token || typeof token !== 'object' || !token.token) return false;
    var exp = tokenExpiryMs(token);
    return !exp || exp > Date.now();
  }

  function extractTokenEntry(entry) {
    if (!entry) return null;
    if (typeof entry === 'string') return entry;
    if (typeof entry !== 'object') return null;
    if (entry.tokenData && tokenIsValid(entry.tokenData)) return entry.tokenData.token;
    if (tokenIsValid(entry)) return entry.token;
    return null;
  }

  function findGssvInObject(obj, depth) {
    if (!obj || typeof obj !== 'object' || depth > 7) return null;

    if (Object.prototype.hasOwnProperty.call(obj, 'http://gssv.xboxlive.com/')) {
      var direct = extractTokenEntry(obj['http://gssv.xboxlive.com/']);
      if (direct) return direct;
    }

    var rp = String(obj.relyingParty || obj.relying_party || '').toLowerCase();
    if (rp.indexOf('gssv.xboxlive.com') >= 0) {
      var matched = extractTokenEntry(obj);
      if (matched) return matched;
    }

    for (var key in obj) {
      if (!Object.prototype.hasOwnProperty.call(obj, key)) continue;
      var value;
      try {
        value = obj[key];
      } catch (e) {
        continue;
      }
      if (!value || typeof value !== 'object') continue;
      var found = findGssvInObject(value, depth + 1);
      if (found) return found;
    }
    return null;
  }

  function scanStorageForGssv(storage, preferPrefix) {
    if (!storage) return null;
    try {
      var keys = [];
      for (var i = 0; i < storage.length; i++) keys.push(storage.key(i));
      for (var k = 0; k < keys.length; k++) {
        var key = keys[k];
        if (!key) continue;
        if (preferPrefix && key.indexOf(preferPrefix) !== 0) continue;
        var raw = storage.getItem(key);
        if (!raw || raw.indexOf('gssv.xboxlive.com') < 0) continue;
        var parsed;
        try {
          parsed = JSON.parse(raw);
        } catch (e) {
          continue;
        }
        var token = findGssvInObject(parsed, 0);
        if (token) return token;
      }
    } catch (e) {
      /* storage disabled */
    }
    return null;
  }

  function normalizeConsole(server, region) {
    var s = server || {};
    return {
      server_id: s.serverId || s.id || s.serverID || '',
      name: s.name || s.serverName || s.deviceName || 'Xbox',
      status: s.powerState || s.status || s.state || '',
      console_type: s.consoleType || s.deviceType || s.type || '',
      region: (region && region.name) || '',
      raw: s
    };
  }

  function findGssvTokenFromStorage() {
    try {
      var raw = localStorage.getItem('xboxcom_xbl_user_info');
      if (raw) {
        var info = JSON.parse(raw);
        var tokens = info && info.tokens;
        if (tokens) {
          var direct = extractTokenEntry(tokens['http://gssv.xboxlive.com/']);
          if (direct) return direct;
        }
        var nested = findGssvInObject(info, 0);
        if (nested) return nested;
      }
    } catch (e) {
      /* storage disabled */
    }

    var fromAuth = scanStorageForGssv(typeof localStorage !== 'undefined' ? localStorage : null, 'Auth.User.');
    if (fromAuth) return fromAuth;

    var fromLocal = scanStorageForGssv(typeof localStorage !== 'undefined' ? localStorage : null, null);
    if (fromLocal) return fromLocal;

    var fromSession = scanStorageForGssv(typeof sessionStorage !== 'undefined' ? sessionStorage : null, null);
    if (fromSession) return fromSession;

    return null;
  }

  var REMOTE_PLAY_API = {
    findGssvToken: function () {
      if (typeof window.__THE_BOX_CAPTURED_GSSV_TOKEN__ === 'string' && window.__THE_BOX_CAPTURED_GSSV_TOKEN__) {
        return window.__THE_BOX_CAPTURED_GSSV_TOKEN__;
      }

      return findGssvTokenFromStorage();
    },

    listConsoles: async function () {
      if (!nativeFetch) return { ok: false, error: tr('fetch') };
      var token;
      try {
        token = REMOTE_PLAY_API.findGssvToken();
      } catch (e) {
        token = null;
      }
      if (!token) {
        return {
          ok: false,
          error: tr('token')
        };
      }

      try {
        var REGION_FETCH_TIMEOUT_MS = 5000;
        var REGION_TOTAL_TIMEOUT_MS = 15000;
        var hasAbortController = typeof AbortController === 'function';
        var globalDeadline = Date.now() + REGION_TOTAL_TIMEOUT_MS;

        async function timedFetch(url, init) {
          var remaining = globalDeadline - Date.now();
          if (remaining <= 0) {
            var expired = new Error(tr('timeout'));
            expired.name = 'TimeoutError';
            throw expired;
          }
          var timeoutMs = Math.min(REGION_FETCH_TIMEOUT_MS, remaining);
          var controller = null;
          var opts = init || {};
          if (hasAbortController) {
            controller = new AbortController();
            var copy = {};
            for (var key in opts) {
              if (Object.prototype.hasOwnProperty.call(opts, key)) copy[key] = opts[key];
            }
            copy.signal = controller.signal;
            opts = copy;
          }
          var timer = null;
          var timeoutPromise = new Promise(function (resolve, reject) {
            timer = setTimeout(function () {
              timer = null;
              try {
                if (controller) controller.abort();
              } catch (e) {
                /* ignore abort error */
              }
              var err = new Error(tr('timeout'));
              err.name = 'TimeoutError';
              reject(err);
            }, timeoutMs);
          });
          try {
            return await Promise.race([nativeFetch(url, opts), timeoutPromise]);
          } finally {
            if (timer !== null) {
              clearTimeout(timer);
              timer = null;
            }
          }
        }

        function loginXhome(useToken) {
          return timedFetch('https://xhome.gssv-play-prod.xboxlive.com/v2/login/user', {
            method: 'POST',
            credentials: 'omit',
            headers: {
              'Content-Type': 'application/json; charset=utf-8',
              Accept: 'application/json'
            },
            body: JSON.stringify({ offeringId: 'xhome', token: useToken })
          });
        }

        var login = await loginXhome(token);
        if (
          !login.ok &&
          (login.status === 401 || login.status === 403) &&
          token === window.__THE_BOX_CAPTURED_GSSV_TOKEN__
        ) {
          /* The passively captured token may have gone stale: drop it and retry
           * once with whatever the storage now holds. */
          window.__THE_BOX_CAPTURED_GSSV_TOKEN__ = null;
          var refreshed = findGssvTokenFromStorage();
          if (refreshed && refreshed !== token) {
            token = refreshed;
            login = await loginXhome(token);
          }
        }

        if (!login.ok) {
          return { ok: false, error: tr('login') + login.status + ').' };
        }

        var loginData = await login.json();
        var gsToken = loginData.gsToken;
        var regions = (loginData.offeringSettings && loginData.offeringSettings.regions) || [];
        var ordered = regions.slice().sort(function (a, b) {
          return (b && b.isDefault ? 1 : 0) - (a && a.isDefault ? 1 : 0);
        });

        var consoles = [];
        var seen = {};
        var regionsAttempted = 0;
        var regionsSucceeded = 0;

        for (var i = 0; i < ordered.length; i++) {
          if (Date.now() >= globalDeadline) break;
          var region = ordered[i] || {};
          var baseUri = String(region.baseUri || '').replace(/\/+$/, '');
          if (!baseUri) continue;
          regionsAttempted += 1;

          try {
            var res = await timedFetch(baseUri + '/v6/servers/home?mr=50', {
              credentials: 'omit',
              headers: {
                Authorization: 'Bearer ' + gsToken,
                Accept: 'application/json'
              }
            });
            if (!res.ok) continue;
            var data = await res.json();
            regionsSucceeded += 1;
            var results = (data && (data.results || data.servers)) || [];
            for (var j = 0; j < results.length; j++) {
              var consoleInfo = normalizeConsole(results[j], region);
              if (!consoleInfo.server_id || seen[consoleInfo.server_id]) continue;
              seen[consoleInfo.server_id] = true;
              consoles.push(consoleInfo);
            }
          } catch (e) {
            /* try the next region */
          }

          if (consoles.length > 0) break;
        }

        if (regionsSucceeded === 0) {
          return {
            ok: false,
            error:
              regionsAttempted > 0
                ? tr('failedRegions') + regionsAttempted + tr('attempts')
                : tr('noRemoteRegions')
          };
        }

        return { ok: true, consoles: consoles };
      } catch (e) {
        return { ok: false, error: String((e && e.message) || e || tr('unknownError')) };
      }
    },

    launchConsole: function (serverId) {
      if (!serverId) return false;
      var cfg = getCfg();
      var locale = cfg.site_locale || 'es-ES';
      var encodedId = encodeURIComponent(String(serverId));
      var host = String(location.hostname || '').toLowerCase();
      if (host === 'play.xbox.com') {
        try {
          var current = /\/remoteplay\/([^/]+)\/?$/i.exec(String(location.pathname || ''));
          if (current) {
            var currentId = current[1];
            try {
              currentId = decodeURIComponent(currentId);
            } catch (e) {
              /* keep raw segment */
            }
            if (currentId.toLowerCase() === String(serverId).toLowerCase()) return true;
          }
          location.assign('https://play.xbox.com/remoteplay/' + encodedId);
          return true;
        } catch (e) {
          return false;
        }
      }
      var url = 'https://' + location.hostname + '/' + locale + '/play/consoles/launch/' + encodedId;
      try {
        var pageContent = document.getElementById('PageContent');
        if (pageContent && document.createElement) {
          var anchor = document.createElement('a');
          anchor.href = url;
          anchor.style.display = 'none';
          pageContent.appendChild(anchor);
          anchor.click();
          setTimeout(function () {
            try {
              if (anchor.parentNode) anchor.parentNode.removeChild(anchor);
            } catch (err) {
              /* ignore cleanup error */
            }
          }, 0);
          return true;
        }
        location.assign(url);
        return true;
      } catch (e) {
        return false;
      }
    }
  };

  window.__THE_BOX_REMOTE_PLAY__ = REMOTE_PLAY_API;

  /* ------------------------------------------------------------------ *
   * Gamepad bridge                                                      *
   *                                                                     *
   * Exposes controllers driven by the native side (XInput / raw input)  *
   * through navigator.getGamepads(), so Remote Play and xCloud both see *
   * a standard W3C gamepad even when no physical pad is visible to the  *
   * browser. Native browser gamepads ALWAYS win, so a real controller   *
   * is never duplicated. Runs even when Better xCloud owns the session. *
   * ------------------------------------------------------------------ */
  function installGamepadBridge() {
    if (!navigator || typeof navigator.getGamepads !== 'function') return;

    var gpSlots = [null, null, null, null];
    var shmU32 = null;
    var shmF32 = null;
    var shmBuf = null;
    var shmHandshakeTimer = null;
    var lastShmChange = [0, 0, 0, 0];
    var lastMasks = [0, 0, 0, 0];
    var EMPTY_GAMEPADS = [null, null, null, null];

    function releaseCurrentShm() {
      shmU32 = null;
      shmF32 = null;
      var old = shmBuf;
      shmBuf = null;
      if (
        old &&
        window.chrome &&
        window.chrome.webview &&
        typeof window.chrome.webview.releaseBuffer === 'function'
      ) {
        try {
          window.chrome.webview.releaseBuffer(old);
        } catch (e) {
          /* ignore release error */
        }
      }
    }

    if (typeof window.addEventListener === 'function') {
      window.addEventListener('pagehide', releaseCurrentShm);
    }

    var nativeGetGamepads =
      navigator && typeof navigator.getGamepads === 'function' ? navigator.getGamepads.bind(navigator) : null;

    function createSlotGamepad(idx) {
      var buttons = [];
      for (var b = 0; b < 17; b++) {
        buttons.push({ pressed: false, touched: false, value: 0 });
      }

      var lastRumble = { strong: 0, weak: 0, duration: 0, delay: 0, ts: 0, expiresAt: 0 };

      var gp = {
        id: 'Xbox Wireless Controller (STANDARD GAMEPAD Vendor: 045e Product: 0b12)',
        index: idx,
        connected: false,
        mapping: 'standard',
        axes: [0, 0, 0, 0],
        buttons: buttons,
        timestamp: 0,
        hapticActuators: [],
        vibrationActuator: {
          type: 'dual-rumble',
          effects: ['dual-rumble'],
          playEffect: function (type, params) {
            var p = params || {};
            var duration = Math.max(0, Math.min(5000, Math.round(Number(p.duration) || 0)));
            var strong = Math.max(0, Math.min(1, Number(p.strongMagnitude) || 0));
            var weak = Math.max(0, Math.min(1, Number(p.weakMagnitude) || 0));
            var delay = Math.max(0, Math.min(5000, Math.round(Number(p.startDelay) || 0)));

            /* Gamepad rumble is often re-sent every animation frame with the same
             * values; collapse those duplicates to avoid flooding the native IPC. */
            var now = Date.now();
            var expiresAt = now + delay + duration;
            if (duration === 0 || (strong === 0 && weak === 0)) {
              lastRumble.strong = 0;
              lastRumble.weak = 0;
              lastRumble.duration = 0;
              lastRumble.delay = 0;
              lastRumble.ts = now;
              lastRumble.expiresAt = now;
            } else {
              if (
                now - lastRumble.ts < 35 &&
                Math.abs(strong - lastRumble.strong) < 0.02 &&
                Math.abs(weak - lastRumble.weak) < 0.02 &&
                duration === lastRumble.duration &&
                delay === lastRumble.delay &&
                lastRumble.duration > 0 &&
                now < lastRumble.expiresAt
              ) {
                return Promise.resolve('complete');
              }
              lastRumble.strong = strong;
              lastRumble.weak = weak;
              lastRumble.duration = duration;
              lastRumble.delay = delay;
              lastRumble.ts = now;
              lastRumble.expiresAt = expiresAt;
            }

            sendIpc({
              cmd: 'gamepad_rumble',
              index: idx,
              strong: strong,
              weak: weak,
              duration_ms: duration,
              start_delay_ms: delay
            });
            return Promise.resolve('complete');
          },
          reset: function () {
            lastRumble = { strong: 0, weak: 0, duration: 0, delay: 0, ts: Date.now(), expiresAt: 0 };
            sendIpc({
              cmd: 'gamepad_rumble',
              index: idx,
              strong: 0,
              weak: 0,
              duration_ms: 0,
              start_delay_ms: 0
            });
            return Promise.resolve('complete');
          }
        }
      };

      try {
        /* Non-enumerable so it never leaks into serialisation or logging. */
        Object.defineProperty(gp, '__theBoxBridge', { value: true });
      } catch (e) {
        /* ignore */
      }

      return gp;
    }

    function dispatchGamepadEvent(type, gp) {
      try {
        /* NEVER use new GamepadEvent(): a plain JS object fails the WebIDL
         * brand check. A generic Event with a defined `gamepad` is enough. */
        var ev = new Event(type);
        Object.defineProperty(ev, 'gamepad', { value: gp, enumerable: true });
        window.dispatchEvent(ev);
      } catch (e) {
        /* ignore */
      }
    }

    function readNativeGamepads() {
      try {
        return nativeGetGamepads ? nativeGetGamepads() : null;
      } catch (e) {
        return null;
      }
    }

    function hasNativeGamepadAt(nativeList, idx) {
      return !!(nativeList && nativeList[idx] && nativeList[idx].connected && !nativeList[idx].__theBoxBridge);
    }

    function applySnapshot(idx, connected, mask, lt, rt, lx, ly, rx, ry) {
      if (!(typeof idx === 'number' && idx >= 0 && idx < 4)) return;

      var gp = gpSlots[idx];
      if (!gp) {
        gp = createSlotGamepad(idx);
        gpSlots[idx] = gp;
      }

      var wasConnected = !!gp.connected;
      var nowConnected = !!connected;

      gp.connected = nowConnected;
      gp.timestamp =
        typeof performance !== 'undefined' && typeof performance.now === 'function' ? performance.now() : Date.now();

      if (!wasConnected || mask !== lastMasks[idx]) {
        for (var i = 0; i < 17; i++) {
          var pressed = !!(mask & (1 << i));
          gp.buttons[i].pressed = pressed;
          gp.buttons[i].touched = pressed;
          gp.buttons[i].value = pressed ? 1 : 0;
        }
        lastMasks[idx] = mask;
      }

      gp.buttons[6].value = lt;
      gp.buttons[6].pressed = !!(mask & (1 << 6)) || lt > 0.12;
      gp.buttons[6].touched = lt > 0.02;

      gp.buttons[7].value = rt;
      gp.buttons[7].pressed = !!(mask & (1 << 7)) || rt > 0.12;
      gp.buttons[7].touched = rt > 0.02;

      gp.axes[0] = lx;
      gp.axes[1] = ly;
      gp.axes[2] = rx;
      gp.axes[3] = ry;

      if (!wasConnected && nowConnected) {
        if (!hasNativeGamepadAt(readNativeGamepads(), idx)) dispatchGamepadEvent('gamepadconnected', gp);

        if (
          typeof document !== 'undefined' &&
          document.readyState !== 'complete' &&
          typeof window.addEventListener === 'function'
        ) {
          window.addEventListener(
            'load',
            function () {
              setTimeout(function () {
                if (gp.connected && !hasNativeGamepadAt(readNativeGamepads(), idx)) {
                  dispatchGamepadEvent('gamepadconnected', gp);
                }
              }, 600);
            },
            { once: true }
          );
        }
      } else if (wasConnected && !nowConnected) {
        if (!hasNativeGamepadAt(readNativeGamepads(), idx)) dispatchGamepadEvent('gamepaddisconnected', gp);
      }
    }

    window.__THE_BOX_GP__ = applySnapshot;

    /* Zero-IPC fast path: the native side publishes every slot into one shared
     * 256-byte buffer using a seqlock. Reading it synchronously inside
     * navigator.getGamepads() keeps 60/120 Hz polling in lockstep with input. */
    function syncSlotFromShm(idx) {
      if (!shmU32 || !shmF32 || shmU32.length < 64) return;

      var base = idx * 16;

      for (var attempt = 0; attempt < 3; attempt++) {
        var s1 = shmU32[base];
        if ((s1 & 1) !== 0) continue;

        var change = shmU32[base + 9];
        if (change === lastShmChange[idx] && gpSlots[idx]) break;
        var conn = shmU32[base + 1];
        if (change === 0 && !conn && !gpSlots[idx]) break;

        var mask = shmU32[base + 2];
        var lt = shmF32[base + 3];
        var rt = shmF32[base + 4];
        var lx = shmF32[base + 5];
        var ly = shmF32[base + 6];
        var rx = shmF32[base + 7];
        var ry = shmF32[base + 8];
        var s2 = shmU32[base];

        if (s1 === s2 && (s2 & 1) === 0) {
          lastShmChange[idx] = change;
          applySnapshot(idx, conn, mask, lt, rt, lx, ly, rx, ry);
          break;
        }
      }
    }

    function syncAllSlotsFromShm() {
      if (!shmU32 || !shmF32 || shmU32.length < 64) return;

      for (var idx = 0; idx < 4; idx++) syncSlotFromShm(idx);
    }

    // Keep the portal connected but neutral while F9 consumes navigation.
    var neutralPads = [];
    function theBoxGetGamepads() {
      var pads = readPads();
      if (!window.__THE_BOX_PANEL_OPEN__) return pads;
      for (var i = 0; i < pads.length; i++) {
        var pad = pads[i];
        if (!pad) neutralPads[i] = null;
        else if (!neutralPads[i] || neutralPads[i].id !== pad.id) {
          neutralPads[i] = {
            id: pad.id, index: pad.index, mapping: pad.mapping, connected: true,
            timestamp: pad.timestamp, axes: Array(pad.axes.length).fill(0),
            buttons: Array.from(pad.buttons, function () { return { pressed: false, touched: false, value: 0 }; })
          };
        }
      }
      neutralPads.length = pads.length;
      return neutralPads;
    }
    window.__THE_BOX_READ_PADS__ = readPads;
    function readPads() {
      var nativeList = readNativeGamepads();

      if (shmU32 && shmF32) {
        for (var s = 0; s < 4; s++) {
          if (!hasNativeGamepadAt(nativeList, s)) syncSlotFromShm(s);
        }
      }

      var hasBridge = false;
      for (var b = 0; b < 4; b++) {
        if (!hasNativeGamepadAt(nativeList, b) && gpSlots[b] && gpSlots[b].connected) {
          hasBridge = true;
          break;
        }
      }

      if (!hasBridge) {
        if (nativeList) return nativeList;
        return EMPTY_GAMEPADS;
      }

      var len = Math.max(4, nativeList && typeof nativeList.length === 'number' ? nativeList.length : 0);
      var out = new Array(len);

      for (var i = 0; i < len; i++) {
        if (hasNativeGamepadAt(nativeList, i)) {
          out[i] = nativeList[i];
        } else if (i < 4 && gpSlots[i] && gpSlots[i].connected) {
          out[i] = gpSlots[i];
        } else {
          out[i] = (nativeList && nativeList[i]) || null;
        }
      }

      return out;
    }

    if (
      window.chrome &&
      window.chrome.webview &&
      typeof window.chrome.webview.addEventListener === 'function'
    ) {
      shmHandshakeTimer = setTimeout(function () {
        shmHandshakeTimer = null;
        if (!shmU32) sendIpc({ cmd: 'gamepad_shm_ready', ready: false });
      }, 2500);

      window.chrome.webview.addEventListener('sharedbufferreceived', function (e) {
        try {
          if (!e || !e.additionalData || e.additionalData.type !== 'the_box_gp_shm') return;
          var buf = typeof e.getBuffer === 'function' ? e.getBuffer() : null;
          if (!buf || buf.byteLength < 256) return;
          releaseCurrentShm();
          shmBuf = buf;
          shmU32 = new Uint32Array(buf);
          shmF32 = new Float32Array(buf);
          lastShmChange = [0, 0, 0, 0];
          syncAllSlotsFromShm();
          if (shmHandshakeTimer !== null) {
            clearTimeout(shmHandshakeTimer);
            shmHandshakeTimer = null;
          }
          sendIpc({ cmd: 'gamepad_shm_ready', ready: true });
        } catch (err) {
          /* ignore shared buffer errors */
        }
      });

      window.chrome.webview.addEventListener('message', function (e) {
        var data = e && e.data;
        if (typeof data !== 'string') return;
        if (data.indexOf('xrs_gp_conn:') === 0) {
          var cp = data.slice(12).split(':');
          var cIdx = parseInt(cp[0], 10);
          var cConn = parseInt(cp[1], 10);
          if (shmU32 && shmF32) syncAllSlotsFromShm();
          else applySnapshot(cIdx, cConn, 0, 0, 0, 0, 0, 0, 0);
        } else if (data.indexOf('xrs_gp:') === 0) {
          var parts = data.slice(7).split(',');
          if (parts.length >= 9) {
            applySnapshot(
              parseInt(parts[0], 10),
              parseInt(parts[1], 10),
              parseInt(parts[2], 10),
              parseFloat(parts[3]),
              parseFloat(parts[4]),
              parseFloat(parts[5]),
              parseFloat(parts[6]),
              parseFloat(parts[7]),
              parseFloat(parts[8])
            );
          }
        }
      });
    }

    try {
      Object.defineProperty(navigator, 'getGamepads', {
        value: theBoxGetGamepads,
        configurable: true,
        writable: true
      });
    } catch (e) {
      try {
        navigator.getGamepads = theBoxGetGamepads;
      } catch (e2) {
        /* ignore */
      }
    }
  }

  /* ------------------------------------------------------------------ *
   * Install                                                             *
   * ------------------------------------------------------------------ */
  syncPlayXboxTerritoryState();
  installFetch();
  installXhr();
  installPeerConnection();
  installGamepadBridge();
})();
