/*
 * the-box · overlay_ui.js
 * Closed-Shadow-DOM control panel, micro-pill, stats HUD and toasts.
 *
 * Runs at document-start in the top frame only. Registers the Rust host
 * callback immediately (buffering events), then mounts into document.body.
 *
 * Zero dependencies. ES2020. No idle timers: the HUD interval only exists
 * while the HUD is visible.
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
  if (window.__THE_BOX_OVERLAY_INSTALLED__) return;
  window.__THE_BOX_OVERLAY_INSTALLED__ = true;

  /* ------------------------------------------------------------------ *
   * Config defaults (mirrors the Rust AppConfig contract)               *
   * ------------------------------------------------------------------ */
  var DEFAULTS = {
    portal_mode: 'play_xbox',
    site_locale: 'es-ES',
    bypass_country: 'off',
    custom_bypass_ip: '',
    bypass_ip: null,
    preferred_region: 'default',
    stream_resolution: 'auto',
    remote_play_resolution: 'auto',
    stream_locale: 'default',
    max_video_bitrate_kbps: 0,
    codec_profile: 'default',
    prefer_ipv6: false,
    remote_play_prefer_ipv6: false,
    native_mkb_mode: 'default',
    enable_vibration: true,
    block_telemetry: true,
    show_stats_hud: false,
    prevent_sleep: true,
    process_priority: 'normal',
    auto_update_bx: true,
    low_latency_flags: true
  };

  // The Box controls only the native profile. BX manages its own limits.
  var MAX_BITRATE = 25000;

  var AZURE_REGIONS = [
    ['EastUS', '🇺🇸 East US'],
    ['EastUS2', '🇺🇸 East US 2'],
    ['NorthCentralUS', '🇺🇸 North Central US'],
    ['SouthCentralUS', '🇺🇸 South Central US'],
    ['WestUS', '🇺🇸 West US'],
    ['WestUS2', '🇺🇸 West US 2'],
    ['WestUS3', '🇺🇸 West US 3'],
    ['MexicoCentral', '🇲🇽 Mexico Central'],
    ['BrazilSouth', '🇧🇷 Brazil South'],
    ['ChileCentral', '🇨🇱 Chile Central'],
    ['WestEurope', '🇳🇱 West Europe'],
    ['UKSouth', '🇬🇧 UK South'],
    ['SwedenCentral', '🇸🇪 Sweden Central'],
    ['JapanEast', '🇯🇵 Japan East'],
    ['KoreaCentral', '🇰🇷 Korea Central'],
    ['CentralIndia', '🇮🇳 Central India'],
    ['SouthIndia', '🇮🇳 South India'],
    ['AustraliaEast', '🇦🇺 Australia East'],
    ['AustraliaSouthEast', '🇦🇺 Australia South East']
  ];

  function currentRegions() {
    var list = state.catalog && Array.isArray(state.catalog.azure_regions) ? state.catalog.azure_regions : null;
    if (list && list.length) {
      return list.map(function (r) {
        return [r.id, (r.flag ? r.flag + ' ' : '') + (r.display_name || r.id)];
      });
    }
    return AZURE_REGIONS;
  }

  function syncRuntimeConfig(cfg, bypassIp) {
    var merged = assign({}, cfg || {}, { bypass_ip: bypassIp !== undefined ? bypassIp : state.bypassIp || null });
    window.__THE_BOX_CONFIG__ = merged;
  }

  function clone(obj) {
    var out = {};
    if (obj && typeof obj === 'object') {
      for (var k in obj) {
        if (Object.prototype.hasOwnProperty.call(obj, k)) out[k] = obj[k];
      }
    }
    return out;
  }

  function assign(target) {
    for (var i = 1; i < arguments.length; i++) {
      var src = arguments[i];
      if (!src || typeof src !== 'object') continue;
      for (var k in src) {
        if (Object.prototype.hasOwnProperty.call(src, k)) target[k] = src[k];
      }
    }
    return target;
  }

  function injectedConfig() {
    var c = window.__THE_BOX_CONFIG__;
    return c && typeof c === 'object' ? c : {};
  }

  function ipc(payload) {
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

  var state = {
    cfg: assign({}, DEFAULTS, injectedConfig()),
    bypassIp: null,
    catalog: { bypass_servers: [], azure_regions: [] },
    discovered: [],
    memory: null,
    bxStatus: { installed: false, version: '', path: '', updating: false, last_error: '' },
    synced: false,
    streamActive: false,
    hudVisible: false
  };

  var mounted = false;
  var host = null;
  var root = null;
  var hudTimer = null;
  var buffer = [];
  var pendingToasts = [];
  var readySent = false;
  var lastCatalogKey = '';
  var panelDirty = false;
  var consoleSearchGen = 0;
  var consoleSearchPending = false;

  function sendReady() {
    if (readySent) return;
    if (ipc({ cmd: 'ready' })) readySent = true;
  }

  /* ------------------------------------------------------------------ *
   * Toasts                                                              *
   * ------------------------------------------------------------------ */
  function toast(level, message) {
    var text = String(message === null || message === undefined ? '' : message);
    if (!text) return;
    if (!mounted && document.readyState === 'complete') {
      ensureMounted();
    }
    if (!mounted) {
      pendingToasts.push([level || 'info', text]);
      return;
    }
    var box = getEl('toasts');
    if (!box) return;
    var node = document.createElement('div');
    node.className = 'toast ' + (level === 'warn' || level === 'error' ? level : 'info');
    node.textContent = text;
    box.appendChild(node);
    setTimeout(function () {
      try {
        node.remove();
      } catch (e) {
        if (node.parentNode) node.parentNode.removeChild(node);
      }
    }, 3500);
  }

  function flushToasts() {
    var queued = pendingToasts;
    pendingToasts = [];
    for (var i = 0; i < queued.length; i++) toast(queued[i][0], queued[i][1]);
  }

  /* ------------------------------------------------------------------ *
   * Host event handling                                                 *
   * ------------------------------------------------------------------ */
  function normalizeKey(value) {
    return String(value || '').toLowerCase().replace(/[^a-z0-9]/g, '');
  }

  function setStreamActive(active) {
    state.streamActive = !!active;
    if (!mounted) return;
    var pill = getEl('pill');
    if (pill) pill.classList.toggle('streaming', !!active);
  }

  function handleHostEvent(ev) {
    if (!ev || typeof ev !== 'object') return;

    switch (ev.type) {
      case 'state_sync': {
        var nextCfg = assign({}, DEFAULTS, ev.config || {});
        // Capture the selected region before rebuilding options so a pending
        // draft survives catalog updates.
        var draftRegion = '';
        if (panelDirty) {
          var regionEl = getEl('regionSel');
          draftRegion = regionEl ? regionEl.value : '';
        }
        if (ev.catalog && typeof ev.catalog === 'object') {
          var catalogKey = JSON.stringify(ev.catalog);
          if (catalogKey !== lastCatalogKey) {
            lastCatalogKey = catalogKey;
            state.catalog = ev.catalog;
            regionSelectBuilt = false;
            buildRegionOptions();
            if (panelDirty && draftRegion) {
              var rebuiltRegion = getEl('regionSel');
              if (rebuiltRegion) {
                ensureOption(rebuiltRegion, draftRegion);
                rebuiltRegion.value = draftRegion;
              }
            }
            renderPingTableBase();
            if (state.lastPingResults) renderPing(state.lastPingResults);
          }
        }
        state.bypassIp = ev.bypass_ip || null;
        if (Array.isArray(ev.discovered_regions)) state.discovered = ev.discovered_regions;
        if (ev.memory) state.memory = ev.memory;
        if (ev.bx_status) state.bxStatus = assign({}, state.bxStatus, ev.bx_status);
        state.synced = true;
        state.cfg = nextCfg;
        syncRuntimeConfig(state.cfg, state.bypassIp);
        if (panelDirty) {
          // Keep unsaved edits in the controls; only refresh non-editable
          // visual state from the host.
          renderDiscovered();
          renderMemory();
          renderBx();
        } else {
          renderAll();
        }
        break;
      }

      case 'ping_results':
        state.lastPingResults = ev.results || [];
        renderPing(state.lastPingResults);
        if (chooseFastest) {
          chooseFastest = false;
          getEl('fastBtn').disabled = false;
          if (!bxActive() && !getEl('panel').classList.contains('hidden')) {
            var best = fastestRegion(state.lastPingResults, state.discovered);
            if (best) {
              setValue('regionSel', best.id);
              panelDirty = true;
              toast('info', best.id + ' · ' + best.latency_ms + ' ms. Guarda para aplicar.');
            } else toast('warn', 'No se encontraron regiones disponibles con latencia válida.');
          }
        }
        break;

      case 'memory_stats':
        state.memory = ev.memory || null;
        renderMemory();
        break;

      case 'bx_status':
        state.bxStatus = assign({}, state.bxStatus, ev.status || {});
        renderBx();
        break;

      case 'toggle_panel':
        togglePanel();
        break;

      case 'toggle_stats_hud': {
        setHud(!state.hudVisible, false);
        break;
      }

      case 'open_remote_play_tab':
        openPanel();
        selectTab('remote');
        searchConsoles();
        break;

      case 'toast':
        toast(ev.level || 'info', ev.message);
        break;

      default:
        break;
    }
  }

  window.__THE_BOX_ON_HOST__ = function (ev) {
    if (!mounted) {
      buffer.push(ev);
      return;
    }
    handleHostEvent(ev);
  };

  /* ------------------------------------------------------------------ *
   * DOM helpers                                                         *
   * ------------------------------------------------------------------ */
  function getEl(id) {
    return root ? root.getElementById(id) : null;
  }

  function make(tag, className, text) {
    var node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = text;
    return node;
  }

  function matchOptionValue(select, value) {
    if (!select || value === undefined || value === null) return null;
    var v = String(value);
    if (v === '') return null;
    var i;
    for (i = 0; i < select.options.length; i++) {
      if (select.options[i].value === v) return select.options[i].value;
    }
    var key = normalizeKey(v);
    if (!key) return null;
    for (i = 0; i < select.options.length; i++) {
      if (normalizeKey(select.options[i].value) === key) return select.options[i].value;
    }
    return null;
  }

  function ensureOption(select, value) {
    if (!select || value === undefined || value === null) return;
    var v = String(value);
    if (v === '') return;
    for (var i = 0; i < select.options.length; i++) {
      if (select.options[i].value === v) return;
    }
    var opt = document.createElement('option');
    opt.value = v;
    opt.textContent = v;
    select.appendChild(opt);
  }

  function setValue(id, value) {
    var el = getEl(id);
    if (!el) return;
    if (el.tagName === 'SELECT') {
      var matched = matchOptionValue(el, value);
      if (matched !== null) {
        el.value = matched;
        return;
      }
      ensureOption(el, value);
      var v = value === undefined || value === null ? '' : String(value);
      var found = false;
      for (var i = 0; i < el.options.length; i++) {
        if (el.options[i].value === v) {
          found = true;
          break;
        }
      }
      el.value = found ? v : el.options[0] ? el.options[0].value : '';
    } else {
      el.value = value === undefined || value === null ? '' : String(value);
    }
  }

  function setChecked(id, checked) {
    var el = getEl(id);
    if (el) el.checked = !!checked;
  }

  function clampBitrateKbps(value) {
    return Math.max(0, Math.min(MAX_BITRATE, parseInt(value, 10) || 0));
  }

  function bxActive() {
    return state.cfg.portal_mode === 'classic_better_xcloud' && window.__THE_BOX_BX_ACTIVE__ === true;
  }

  function refreshEngine() {
    var active = bxActive();
    getEl('panel').classList.toggle('bx-active', active);
    setText('engineNote', active
      ? 'Better xCloud gestiona la región de juego, el vídeo y los controles del stream.'
      : state.cfg.portal_mode === 'classic_better_xcloud'
        ? 'Better xCloud no está activo en esta página. The Box gestiona el stream.'
        : 'The Box gestiona el stream en el portal moderno.');
    setText('regionsTab', active ? 'Red' : 'Regiones');
    setText('streamTab', active ? 'General' : 'General y vídeo');
  }

  function openBetterSettings() {
    var button = document.querySelector('.bx-header-settings-button');
    if (!bxActive() || !button || button.disabled) {
      toast('warn', 'Abre los ajustes de Better xCloud desde la cabecera del portal al volver al inicio.');
      return;
    }
    closePanel();
    button.click();
  }

  /* ------------------------------------------------------------------ *
   * Rendering                                                           *
   * ------------------------------------------------------------------ */
  function formatMb(mb) {
    if (typeof mb !== 'number' || !isFinite(mb) || mb <= 0) return '—';
    if (mb >= 1024) return (mb / 1024).toFixed(1) + ' GB';
    return Math.round(mb) + ' MB';
  }

  function renderMemory() {
    var mem = state.memory;
    setText('memTotal', mem ? formatMb(mem.total_mb) : '—');
    setText('memApp', mem ? formatMb(mem.app_mb) : '—');
    setText('memWeb', mem ? formatMb(mem.webview_mb) : '—');
    setText('memProc', mem && typeof mem.process_count === 'number' ? String(mem.process_count) : '—');
  }

  function renderBx() {
    var status = state.bxStatus || {};
    var text;
    var dotClass = '';
    if (status.updating) {
      text = 'Actualizando Better xCloud…';
      dotClass = 'warn';
    } else if (status.installed) {
      text = 'Instalado' + (status.version ? ' · v' + status.version : '');
      dotClass = 'ok';
    } else {
      text = 'No instalado';
    }
    if (status.last_error) {
      text += ' · ' + status.last_error;
      dotClass = 'err';
    }
    setText('bxStatusText', text);
    getEl('bxUpdateBtn').disabled = !!status.updating;

    var dot = getEl('bxDot');
    if (dot) {
      dot.className = 'status-dot' + (dotClass ? ' ' + dotClass : '');
    }
  }

  function renderDiscovered() {
    var box = getEl('discoveredList');
    if (!box) return;
    box.textContent = '';
    var list = Array.isArray(state.discovered) ? state.discovered : [];
    if (!list.length) {
      box.appendChild(make('div', 'muted', 'Sin regiones descubiertas todavía. Inicia sesión o recarga para consultarlas.'));
      return;
    }
    for (var i = 0; i < list.length; i++) {
      (function (region) {
        var name = region.name || 'Región';
        var row = make('div', 'list-row');
        var main = make('div', 'list-main');
        main.appendChild(make('div', 'list-title', name + (region.is_default ? ' · predeterminada' : '')));
        main.appendChild(make('div', 'list-sub', region.base_uri || ''));
        var btn = make('button', 'mini', 'Usar');
        btn.addEventListener('click', function () {
          useRegion(name);
        });
        row.appendChild(main);
        row.appendChild(btn);
        box.appendChild(row);
      })(list[i] || {});
    }
  }

  function findPingResult(regionName, results) {
    var key = normalizeKey(regionName);
    for (var i = 0; i < results.length; i++) {
      var r = results[i] || {};
      if (
        normalizeKey(r.id) === key ||
        normalizeKey(r.short_code) === key ||
        normalizeKey(r.name) === key ||
        normalizeKey(r.display_name) === key
      ) {
        return r;
      }
    }
    for (var j = 0; j < results.length; j++) {
      var item = results[j] || {};
      var display = normalizeKey(item.display_name);
      if (display && (display.indexOf(key) >= 0 || key.indexOf(display) >= 0)) return item;
    }
    return null;
  }

  var chooseFastest = false;
  function fastestRegion(results, discovered) {
    var available = new Set(discovered.map(function (r) { return normalizeKey(r.name); }));
    return results.reduce(function (best, item) {
      if (!item.id || !Number.isFinite(item.latency_ms) || item.latency_ms < 0) return best;
      if (available.size && !available.has(normalizeKey(item.id))) return best;
      return !best || item.latency_ms < best.latency_ms ? item : best;
    }, null);
  }

  function pingClass(ms) {
    if (typeof ms !== 'number' || !isFinite(ms) || ms < 0) return '';
    if (ms <= 70) return 'good';
    if (ms <= 150) return 'mid';
    return 'bad';
  }

  function renderPing(results) {
    if (!mounted) return;
    var rows = root.querySelectorAll('#pingBody tr');
    for (var i = 0; i < rows.length; i++) {
      var row = rows[i];
      var regionName = row.getAttribute('data-region') || '';
      var cell = row.querySelector('.ping-cell');
      if (!cell) continue;
      var result = findPingResult(regionName, results || []);
      if (!result || typeof result.latency_ms !== 'number' || result.latency_ms < 0) {
        cell.textContent = '—';
        cell.className = 'ping-cell';
        continue;
      }
      cell.textContent = Math.round(result.latency_ms) + ' ms';
      cell.className = 'ping-cell ' + pingClass(result.latency_ms);
    }
  }

  function renderPingTableBase() {
    var bodyEl = getEl('pingBody');
    if (!bodyEl) return;
    bodyEl.textContent = '';
    var regions = currentRegions();
    for (var i = 0; i < regions.length; i++) {
      (function (region) {
        var tr = document.createElement('tr');
        tr.setAttribute('data-region', region[0]);
        var nameCell = make('td', '', region[1]);
        var pingCell = make('td', 'ping-cell', '—');
        var actionCell = make('td', '');
        var btn = make('button', 'mini', 'Usar');
        btn.addEventListener('click', function () {
          useRegion(region[0]);
        });
        actionCell.appendChild(btn);
        tr.appendChild(nameCell);
        tr.appendChild(pingCell);
        tr.appendChild(actionCell);
        bodyEl.appendChild(tr);
      })(regions[i]);
    }
  }

  function renderAll() {
    if (!mounted) return;
    var cfg = state.cfg || {};

    setValue('bypassSel', cfg.bypass_country || 'off');
    var customWrap = getEl('bypassIpWrap');
    if (customWrap) customWrap.classList.toggle('hidden', (cfg.bypass_country || 'off') !== 'custom');
    setValue('bypassIp', cfg.custom_bypass_ip || '');
    setValue('regionSel', cfg.preferred_region || 'default');

    setValue('modeSel', cfg.portal_mode || 'play_xbox');
    setValue('localeInput', cfg.site_locale || 'es-ES');
    setValue('resSel', cfg.stream_resolution || 'auto');
    setValue('codecSel', cfg.codec_profile || 'default');
    refreshEngine();
    setValue('bitrateRange', cfg.max_video_bitrate_kbps || 0);
    setText('bitrateVal', (cfg.max_video_bitrate_kbps || 0) + ' kbps');
    setValue('rpBitrate', cfg.remote_play_max_video_bitrate_kbps ?? '');
    setValue('rpCodec', cfg.remote_play_codec_profile ?? '');
    setChecked('autoBx', cfg.auto_update_bx);
    setChecked('startFullscreen', cfg.start_fullscreen);
    setChecked('ipv6Chk', cfg.prefer_ipv6);
    setChecked('vibChk', cfg.enable_vibration !== false);
    setValue('mkbSel', cfg.native_mkb_mode || 'default');

    setValue('rpResSel', cfg.remote_play_resolution || 'auto');
    setChecked('rpIpv6Chk', cfg.remote_play_prefer_ipv6);

    setValue('prioSel', cfg.process_priority || 'normal');
    setChecked('sleepChk', cfg.prevent_sleep !== false);
    setChecked('teleChk', cfg.block_telemetry !== false);
    setChecked('lowLatChk', cfg.low_latency_flags !== false);

    setHud(!!cfg.show_stats_hud, false);
    renderDiscovered();
    renderMemory();
    renderBx();
  }

  function setText(id, text) {
    var el = getEl(id);
    if (el) el.textContent = text;
  }

  /* ------------------------------------------------------------------ *
   * HUD                                                                 *
   * ------------------------------------------------------------------ */
  function setHud(visible, persist) {
    state.hudVisible = !!visible;
    if (visible) ensureMounted();
    var hud = getEl('hud');
    if (hud) hud.classList.toggle('hidden', !visible);
    setChecked('hudChk', !!visible);

    if (visible) {
      if (!hudTimer) {
        hudTick();
        hudTimer = setInterval(hudTick, 1000);
      }
    } else if (hudTimer) {
      clearInterval(hudTimer);
      hudTimer = null;
    }

    if (persist) {
      // Send only the persisted config with the HUD flag changed; never
      // collect panel controls here so pending drafts are not overwritten.
      var nextCfg = clone(state.cfg);
      nextCfg.show_stats_hud = !!visible;
      state.cfg.show_stats_hud = !!visible;
      ipc({ cmd: 'update_config', config: nextCfg, reload: false });
    }
  }

  function hudTick() {
    var getStats = window.__THE_BOX_GET_STATS__;
    if (typeof getStats !== 'function') {
      setText('hudFps', '—');
      setText('hudBitrate', '—');
      setText('hudRtt', '—');
      setText('hudLoss', '—');
      setText('hudRes', '—');
      return;
    }

    var pending;
    try {
      pending = getStats();
    } catch (e) {
      return;
    }
    Promise.resolve(pending).then(
      function (stats) {
        if (!stats) return;
        setText('hudFps', stats.active && typeof stats.fps === 'number' ? String(Math.round(stats.fps)) : '—');
        setText('hudBitrate', stats.bitrate_kbps ? stats.bitrate_kbps + ' kbps' : '—');
        setText('hudRtt', typeof stats.rtt_ms === 'number' ? stats.rtt_ms + ' ms' : '—');
        setText('hudLoss', typeof stats.packets_lost === 'number' ? String(stats.packets_lost) : '—');
        setText(
          'hudRes',
          stats.width && stats.height ? stats.width + '×' + stats.height : '—'
        );
      },
      function () {
        /* ignore stats errors */
      }
    );
  }

  /* ------------------------------------------------------------------ *
   * Panel / tabs                                                        *
   * ------------------------------------------------------------------ */
  function readPads() {
    try {
      return Array.from(window.__THE_BOX_READ_PADS__ ? window.__THE_BOX_READ_PADS__() : navigator.getGamepads())
        .filter(function (pad) { return pad && pad.connected; });
    } catch (e) { return []; }
  }

  async function refreshDiagnostics() {
    var pads = readPads();
    setText('padInfo', pads.length ? pads.map(function (p) {
      return 'Mando ' + (p.index + 1) + (p.__theBoxBridge ? ' · XInput' : ' · WebView2');
    }).join(' / ') : 'Sin mandos detectados');
    setText('decoderInfo', 'Decodificador · sin datos de vídeo');
    try {
      var stats = await window.__THE_BOX_GET_STATS__();
      if (!stats || !stats.active) return;
      var label = stats.decoder || 'no informado';
      if (typeof stats.power_efficient === 'boolean') label += stats.power_efficient ? ' · eficiente' : ' · sin eficiencia indicada';
      setText('decoderInfo', 'Decodificador · ' + label + (stats.codec ? ' · ' + stats.codec : ''));
    } catch (e) { /* Some sessions do not expose decoder details. */ }
  }

  var padFrame = 0;
  var lastButton = -1;
  var repeatAt = 0;
  function stopPadNavigation() {
    window.__THE_BOX_PANEL_OPEN__ = false;
    cancelAnimationFrame(padFrame);
    padFrame = 0;
    lastButton = -1;
    var prev = root.querySelector('.pad-focus');
    if (prev) prev.classList.remove('pad-focus');
  }

  function startPadNavigation() {
    if (padFrame) return;
    window.__THE_BOX_PANEL_OPEN__ = true;
    function poll(now) {
      padFrame = requestAnimationFrame(poll);
      if (!document.hasFocus()) return;
      var key = -1;
      var pads = readPads();
      for (var i = 0; i < pads.length && key === -1; i++) {
        var pad = pads[i];
        key = [1, 0, 4, 5, 12, 13, 14, 15].find(function (k) {
          return pad.buttons[k] && pad.buttons[k].pressed;
        }) ?? -1;
        if (key === -1 && Math.abs(pad.axes[1]) > 0.65) key = pad.axes[1] < 0 ? 12 : 13;
      }
      if (key === lastButton && (key < 12 || now < repeatAt)) return;
      repeatAt = now + (key === lastButton ? 100 : 400);
      lastButton = key;
      if (key >= 0) handlePad(key);
    }
    padFrame = requestAnimationFrame(poll);
  }

  function handlePad(key) {
    if (key === 1) return closePanel();
    var panel = getEl('panel');
    var tabs = Array.from(panel.querySelectorAll('.tab'));
    var prev = panel.querySelector('.pad-focus');
    if (prev) prev.classList.remove('pad-focus');
    var el = root.activeElement;
    if (key === 4 || key === 5) {
      var index = tabs.indexOf(panel.querySelector('.tab.active'));
      el = tabs[(index + (key === 4 ? -1 : 1) + tabs.length) % tabs.length];
      el.click();
    } else {
      var items = Array.from(panel.querySelectorAll('input,select,button')).filter(function (item) {
        return !item.disabled && item.getClientRects().length;
      });
      if (!items.length) return;
      var pos = items.indexOf(el);
      if (pos < 0) el = panel.querySelector('.tab.active');
      else if (key === 12 || key === 13) el = items[(pos + (key === 12 ? -1 : 1) + items.length) % items.length];
      else if (key === 0 && el.tagName !== 'SELECT') return el.click();
      else {
        var delta = key === 14 ? -1 : 1;
        if (el.tagName === 'SELECT') el.selectedIndex = (el.selectedIndex + delta + el.length) % el.length;
        else if (el.type === 'range' || el.type === 'number') {
          el.value = clampBitrateKbps(Number(el.value) + delta * 500);
        } else if (el.type === 'checkbox') return el.click();
        else return;
        el.dispatchEvent(new Event('input', { bubbles: true }));
        el.dispatchEvent(new Event('change', { bubbles: true }));
      }
    }
    el.classList.add('pad-focus');
    el.focus({ preventScroll: true });
    el.scrollIntoView({ block: 'nearest' });
  }

  function openPanel() {
    ensureMounted();
    var panel = getEl('panel');
    if (!panel) return;
    refreshEngine();
    panel.classList.remove('hidden');
    startPadNavigation();
    if (!state.synced) ipc({ cmd: 'get_state' });
  }

  function closePanel() {
    if (!mounted) return;
    stopPadNavigation();
    chooseFastest = false;
    getEl('fastBtn').disabled = false;
    var panel = getEl('panel');
    if (panel) panel.classList.add('hidden');
  }

  function togglePanel() {
    ensureMounted();
    var panel = getEl('panel');
    if (!panel) return;
    if (panel.classList.contains('hidden')) openPanel();
    else closePanel();
  }

  function selectTab(name) {
    if (!root) return;
    var tabs = root.querySelectorAll('.tab');
    for (var i = 0; i < tabs.length; i++) {
      tabs[i].classList.toggle('active', tabs[i].getAttribute('data-tab') === name);
    }
    var panels = root.querySelectorAll('.tab-panel');
    for (var j = 0; j < panels.length; j++) {
      panels[j].classList.toggle('hidden', panels[j].getAttribute('data-panel') !== name);
    }

    if (name === 'regions') renderDiscovered();
    if (name === 'perf') {
      refreshDiagnostics();
      renderMemory();
      renderBx();
    }
  }

  /* ------------------------------------------------------------------ *
   * Config collect + apply                                              *
   * ------------------------------------------------------------------ */
  function val(id, fallback) {
    var el = getEl(id);
    return el ? el.value : fallback;
  }

  function isChecked(id, fallback) {
    var el = getEl(id);
    return el ? !!el.checked : !!fallback;
  }

  function collectConfig() {
    var cfg = clone(state.cfg);
    cfg.bypass_country = val('bypassSel', 'off') || 'off';
    cfg.custom_bypass_ip = String(val('bypassIp', '') || '').trim();
    if (!bxActive()) cfg.preferred_region = val('regionSel', 'default') || 'default';

    var mode = val('modeSel', 'play_xbox') || 'play_xbox';
    cfg.portal_mode = mode;
    cfg.site_locale = String(val('localeInput', 'es-ES') || '').trim() || 'es-ES';
    if (!bxActive()) {
      cfg.stream_resolution = val('resSel', 'auto') || 'auto';
      cfg.max_video_bitrate_kbps = clampBitrateKbps(val('bitrateRange', '0'));
      cfg.codec_profile = val('codecSel', 'default') || 'default';
      cfg.prefer_ipv6 = isChecked('ipv6Chk', false);
      cfg.native_mkb_mode = val('mkbSel', 'default') || 'default';
      cfg.remote_play_resolution = val('rpResSel', 'auto') || 'auto';
      cfg.remote_play_prefer_ipv6 = isChecked('rpIpv6Chk', false);
      cfg.remote_play_codec_profile = val('rpCodec', '') || null;
      var rate = val('rpBitrate', '');
      cfg.remote_play_max_video_bitrate_kbps = rate === '' ? null : clampBitrateKbps(rate);
    }
    cfg.enable_vibration = isChecked('vibChk', true);
    cfg.auto_update_bx = isChecked('autoBx', true);
    cfg.start_fullscreen = isChecked('startFullscreen', false);
    cfg.process_priority = val('prioSel', 'normal') || 'normal';
    cfg.prevent_sleep = isChecked('sleepChk', true);
    cfg.block_telemetry = isChecked('teleChk', true);
    cfg.low_latency_flags = isChecked('lowLatChk', true);
    cfg.show_stats_hud = isChecked('hudChk', !!state.cfg.show_stats_hud);

    return cfg;
  }

  function applyDraft(cfg) {
    if (state.streamActive && cfg.portal_mode !== state.cfg.portal_mode) {
      toast('warn', 'Termina la partida antes de cambiar de portal.');
      return;
    }
    if (state.streamActive && cfg.site_locale !== state.cfg.site_locale) {
      toast('warn', 'Termina la partida antes de cambiar el idioma del portal.');
      return;
    }
    if (ipc({ cmd: 'update_config', config: cfg, reload: !state.streamActive })) {
      panelDirty = false;
      if (state.streamActive) toast('info', 'Los cambios de vídeo se aplicarán en la siguiente sesión.');
    }
  }

  function saveAll() {
    applyDraft(collectConfig());
  }

  function useRegion(name) {
    if (!name || bxActive()) return;
    var select = getEl('regionSel');
    var resolved = name;
    if (select) {
      var matched = matchOptionValue(select, name);
      if (matched !== null) resolved = matched;
      ensureOption(select, resolved);
      select.value = resolved;
    }
    panelDirty = true;
    toast('info', 'Región seleccionada. Guarda para aplicar.');
  }

  /* ------------------------------------------------------------------ *
   * Remote Play consoles                                                *
   * ------------------------------------------------------------------ */
  function consoleStatus(status) {
    var s = String(status || '').toLowerCase();
    if (!s) return { text: 'Desconocida', cls: '' };
    if (s.indexOf('online') >= 0 || s.indexOf('connected') >= 0 || s.indexOf('active') >= 0 || s === 'on') {
      return { text: 'En línea', cls: 'ok' };
    }
    if (s.indexOf('standby') >= 0) return { text: 'Standby', cls: 'warn' };
    if (s.indexOf('off') >= 0 || s.indexOf('sleep') >= 0 || s.indexOf('disconnect') >= 0) {
      return { text: 'Apagada', cls: 'err' };
    }
    return { text: String(status), cls: '' };
  }

  function setScanBusy(busy) {
    var scanBtn = getEl('scanBtn');
    if (scanBtn) scanBtn.disabled = !!busy;
  }

  function searchConsoles() {
    var list = getEl('consolesList');
    if (!list) return;
    if (consoleSearchPending) return;

    var gen = ++consoleSearchGen;
    consoleSearchPending = true;
    setScanBusy(true);

    var finish = function () {
      if (gen !== consoleSearchGen) return;
      consoleSearchPending = false;
      setScanBusy(false);
    };

    list.textContent = '';
    list.appendChild(make('div', 'muted', 'Buscando consolas…'));

    var api = window.__THE_BOX_REMOTE_PLAY__;
    if (!api || typeof api.listConsoles !== 'function') {
      list.textContent = '';
      list.appendChild(make('div', 'error', 'El motor Remote Play no está disponible en esta página.'));
      finish();
      return;
    }

    var pending;
    try {
      pending = api.listConsoles();
    } catch (e) {
      list.textContent = '';
      list.appendChild(make('div', 'error', 'Error: ' + String((e && e.message) || e)));
      finish();
      return;
    }

    Promise.resolve(pending)
      .then(
        function (res) {
          if (gen !== consoleSearchGen) return;
          list.textContent = '';
          if (!res || !res.ok) {
            list.appendChild(make('div', 'error', (res && res.error) || 'No se pudieron obtener las consolas.'));
            return;
          }
          var consoles = Array.isArray(res.consoles) ? res.consoles : [];
          if (!consoles.length) {
            list.appendChild(make('div', 'muted', 'No se encontraron consolas vinculadas.'));
            return;
          }
          for (var i = 0; i < consoles.length; i++) {
            (function (consoleInfo) {
              var status = consoleStatus(consoleInfo.status);
              var row = make('div', 'list-row');
              var main = make('div', 'list-main');
              main.appendChild(make('div', 'list-title', consoleInfo.name || 'Xbox'));
              var sub = make('div', 'list-sub');
              sub.textContent =
                (consoleInfo.console_type ? consoleInfo.console_type : 'Consola') +
                (consoleInfo.region ? ' · ' + consoleInfo.region : '');
              main.appendChild(sub);

              var side = make('div', 'list-side');
              var pill = make('span', 'status-pill' + (status.cls ? ' ' + status.cls : ''), status.text);
              var btn = make('button', 'mini', 'Conectar');
              btn.addEventListener('click', function () {
                if (api && typeof api.launchConsole === 'function') {
                  api.launchConsole(consoleInfo.server_id);
                }
              });
              side.appendChild(pill);
              side.appendChild(btn);

              row.appendChild(main);
              row.appendChild(side);
              list.appendChild(row);
            })(consoles[i] || {});
          }
        },
        function (err) {
          if (gen !== consoleSearchGen) return;
          list.textContent = '';
          list.appendChild(make('div', 'error', 'Error: ' + String((err && err.message) || err)));
        }
      )
      .then(finish, finish);
  }

  /* ------------------------------------------------------------------ *
   * Hotkeys                                                             *
   * ------------------------------------------------------------------ */
  function onKeydown(event) {
    if (!event || event.repeat) return;
    var key = event.key;
    var lower = typeof key === 'string' ? key.toLowerCase() : '';

    if (key === 'F9' || (event.ctrlKey && event.shiftKey && lower === 'x')) {
      event.preventDefault();
      togglePanel();
      return;
    }
    if (key === 'F11') {
      event.preventDefault();
      ipc({ cmd: 'toggle_fullscreen' });
      return;
    }
    if (event.ctrlKey && event.shiftKey && lower === 's') {
      event.preventDefault();
      setHud(!state.hudVisible, true);
      return;
    }
    if (event.ctrlKey && event.shiftKey && lower === 'r') {
      event.preventDefault();
      openPanel();
      selectTab('remote');
      return;
    }
    if (key === 'Escape' || key === 'Esc') {
      var panel = getEl('panel');
      if (panel && !panel.classList.contains('hidden')) {
        event.preventDefault();
        closePanel();
      }
    }
  }

  window.addEventListener('keydown', onKeydown, true);

  window.addEventListener('the-box:toggle-panel', function () {
    togglePanel();
  });

  window.addEventListener('the-box:stream-state', function (event) {
    var active = !!(event && event.detail && event.detail.active);
    setStreamActive(active);
  });

  document.addEventListener(
    'DOMContentLoaded',
    function () {
      sendReady();
    },
    { once: true }
  );

  sendReady();

  /* ------------------------------------------------------------------ *
   * Mount                                                               *
   * ------------------------------------------------------------------ */
  function buildStyle() {
    var style = document.createElement('style');
    style.textContent = [
      '.hidden{display:none!important}',
      '.wrap{position:fixed;inset:0;pointer-events:none;font-family:"Segoe UI",system-ui,-apple-system,sans-serif;font-size:13px;line-height:1.35;color:#e7eaf0;-webkit-font-smoothing:antialiased}',
      '.wrap *{box-sizing:border-box}',
      '.pill{position:fixed;bottom:16px;right:16px;pointer-events:auto;cursor:pointer;background:rgba(15,17,21,.94);border:1px solid #107c10;border-radius:999px;padding:7px 14px;font-size:12px;font-weight:600;letter-spacing:.3px;color:#e7eaf0;opacity:.92;transition:opacity .15s ease,transform .15s ease;user-select:none;box-shadow:0 4px 18px rgba(0,0,0,.55);display:flex;align-items:center;gap:7px}',
      '.pill:hover{opacity:1;transform:translateY(-1px);border-color:#2bd82b}',
      '.pill-dot{width:8px;height:8px;border-radius:50%;background:#2bd82b;box-shadow:0 0 8px #2bd82b;display:inline-block}',
      '.pill.streaming,.bx-active .native-only,.bx-active .ping-table tr>:last-child,.bx-active #discoveredList .mini,.panel:not(.bx-active) .bx-only{display:none!important}',
      '.panel :focus-visible,.panel .pad-focus{outline:2px solid #63dc75;outline-offset:2px}',
      '.footer{display:flex;gap:8px;padding:10px 12px;border-top:1px solid #262c38}',
      '.footer .primary{flex:1}',
      '.panel{position:fixed;bottom:58px;right:16px;width:440px;max-width:calc(100vw - 32px);max-height:calc(100vh - 76px);display:flex;flex-direction:column;background:#0f1115;border:1px solid #262c38;border-radius:12px;pointer-events:auto;box-shadow:0 16px 48px rgba(0,0,0,.72);overflow:hidden}',
      '.head{display:flex;align-items:center;justify-content:space-between;padding:9px 12px;background:#141821;border-bottom:1px solid #232a36}',
      '.brand{display:flex;align-items:center;gap:7px;font-weight:600;font-size:13px}',
      '.logo{color:#2bd82b;font-size:10px}',
      '.hint{font-size:10px;color:#7d8797;border:1px solid #2a3140;border-radius:4px;padding:1px 5px;font-weight:500}',
      '.icon{background:transparent;border:0;color:#8b95a4;cursor:pointer;font-size:14px;line-height:1;padding:4px 6px;border-radius:6px}',
      '.icon:hover{background:#232a36;color:#fff}',
      '.tabs{display:flex;gap:2px;padding:6px;background:#12161d;border-bottom:1px solid #232a36}',
      '.tab{flex:1;background:transparent;border:0;color:#8b95a4;padding:7px 4px;border-radius:7px;cursor:pointer;font-size:11.5px;font-weight:500}',
      '.tab:hover{background:#1a2029;color:#dfe4ec}',
      '.tab.active{background:#107c10;color:#fff}',
      '.body{padding:12px;overflow-y:auto;flex:1;min-height:0}',
      '.body::-webkit-scrollbar{width:8px}',
      '.body::-webkit-scrollbar-thumb{background:#2a3140;border-radius:4px}',
      '.section-title{font-size:10.5px;letter-spacing:.7px;text-transform:uppercase;color:#6f7a8a;margin:4px 0 8px;font-weight:600}',
      '.section-title:not(:first-child){margin-top:16px}',
      '.field{display:flex;flex-direction:column;gap:5px;margin-bottom:10px}',
      '.field>label{font-size:11.5px;color:#a9b3c1;display:flex;justify-content:space-between}',
      'select,input[type=text]{background:#181c24;border:1px solid #2a3140;border-radius:7px;color:#e7eaf0;padding:7px 9px;font-size:12px;outline:none;width:100%}',
      'select:focus,input[type=text]:focus{border-color:#107c10}',
      'input[type=range]{width:100%;accent-color:#107c10}',
      '.grid2{display:grid;grid-template-columns:1fr 1fr;gap:10px}',
      '.checks{display:flex;flex-wrap:wrap;gap:8px 14px;margin:6px 0 12px}',
      '.check{display:flex;align-items:center;gap:6px;font-size:12px;color:#c7cfda;cursor:pointer}',
      '.check input{accent-color:#107c10}',
      '.btn{background:#1d2430;border:1px solid #2a3140;color:#dfe4ec;border-radius:7px;padding:7px 11px;font-size:12px;cursor:pointer}',
      '.btn:hover{background:#252e3c}',
      '.btn.primary{background:#107c10;border-color:#107c10;color:#fff}',
      '.btn.primary:hover{background:#0e6b0e}',
      '.btn:disabled{opacity:.55;cursor:default}',
      '.btn.wide{width:100%}',
      '.field-row{display:flex;gap:8px;margin-bottom:10px}',
      '.field-row .btn{flex:1}',
      '.actions{margin:14px 0 4px}',
      '.table-wrap{max-height:240px;overflow:auto;border:1px solid #232a36;border-radius:8px}',
      '.ping-table{width:100%;border-collapse:collapse;font-size:11.5px}',
      '.ping-table th{position:sticky;top:0;background:#141821;color:#7d8797;font-weight:600;text-align:left;padding:6px 8px;font-size:10.5px;text-transform:uppercase;letter-spacing:.4px}',
      '.ping-table td{padding:5px 8px;border-top:1px solid #1c222d}',
      '.ping-table tr:hover td{background:#161b23}',
      '.ping-cell{font-variant-numeric:tabular-nums;font-weight:600}',
      '.ping-cell.good{color:#2bd82b}',
      '.ping-cell.mid{color:#e0b341}',
      '.ping-cell.bad{color:#e5534b}',
      '.mini{background:#232a36;border:1px solid #2f3846;color:#cfd6e0;border-radius:5px;font-size:10.5px;padding:3px 8px;cursor:pointer}',
      '.mini:hover{background:#2c3543}',
      '.list{display:flex;flex-direction:column;gap:6px}',
      '.list-row{display:flex;align-items:center;justify-content:space-between;gap:8px;background:#141821;border:1px solid #232a36;border-radius:8px;padding:7px 9px}',
      '.list-main{min-width:0;flex:1}',
      '.list-title{font-size:12px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}',
      '.list-sub{font-size:10px;color:#6f7a8a;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}',
      '.list-side{display:flex;align-items:center;gap:6px;flex:0 0 auto}',
      '.status-pill{font-size:9.5px;font-weight:600;padding:2px 7px;border-radius:999px;background:#232a36;color:#a9b3c1;white-space:nowrap}',
      '.status-pill.ok{background:rgba(43,216,43,.14);color:#2bd82b}',
      '.status-pill.warn{background:rgba(224,179,65,.14);color:#e0b341}',
      '.status-pill.err{background:rgba(229,83,75,.14);color:#e5534b}',
      '.muted{color:#7d8797;font-size:11.5px}',
      '.error{color:#e5534b;font-size:11.5px}',
      '.mem-grid{display:grid;grid-template-columns:1fr 1fr;gap:6px;margin-bottom:10px}',
      '.mem{background:#141821;border:1px solid #232a36;border-radius:8px;padding:7px 9px;display:flex;flex-direction:column;gap:2px}',
      '.mem span{font-size:10px;color:#6f7a8a;text-transform:uppercase;letter-spacing:.4px}',
      '.mem b{font-size:13px;font-weight:600;font-variant-numeric:tabular-nums}',
      '.bx-card{background:#141821;border:1px solid #232a36;border-radius:9px;padding:10px;display:flex;flex-direction:column;gap:8px}',
      '.bx-line{display:flex;align-items:center;gap:7px;font-size:12px;font-weight:600}',
      '.status-dot{width:8px;height:8px;border-radius:50%;background:#6f7a8a;display:inline-block;flex:0 0 auto}',
      '.status-dot.ok{background:#2bd82b}',
      '.status-dot.warn{background:#e0b341}',
      '.status-dot.err{background:#e5534b}',
      '.small{font-size:10.5px}',
      '.hud{position:fixed;top:12px;left:12px;pointer-events:none;background:rgba(15,17,21,.82);border:1px solid #232a36;border-radius:9px;padding:8px 10px;display:flex;flex-direction:column;gap:3px;font-variant-numeric:tabular-nums;min-width:152px}',
      '.hud-row{display:flex;justify-content:space-between;gap:16px;font-size:11px;color:#8b95a4}',
      '.hud-row b{color:#e7eaf0;font-weight:600}',
      '.toasts{position:fixed;right:16px;bottom:58px;display:flex;flex-direction:column;gap:7px;max-width:320px}',
      '.toast{pointer-events:auto;background:#181c24;border:1px solid #2a3140;border-left:3px solid #107c10;border-radius:8px;padding:8px 11px;font-size:12px;color:#e7eaf0;box-shadow:0 8px 24px rgba(0,0,0,.5)}',
      '.toast.warn{border-left-color:#e0b341}',
      '.toast.error{border-left-color:#e5534b}'
    ].join('\n');
    return style;
  }

  function buildTemplate() {
    var wrap = document.createElement('div');
    wrap.className = 'wrap';
    wrap.innerHTML = [
      '<div class="pill" id="pill" title="Abrir panel The Box (F9)"><span class="pill-dot"></span><span>The Box · F9</span></div>',

      '<div class="panel hidden" id="panel" role="dialog" aria-label="The Box">',
      '  <div class="head">',
      '    <div class="brand"><span class="logo">◉</span> The Box <span class="hint">F9</span></div>',
      '    <button class="icon" id="closeBtn" title="Cerrar (Esc)">✕</button>',
      '  </div>',
      '  <div class="tabs" id="tabs">',
      '    <button class="tab active" id="streamTab" data-tab="stream">General</button>',
      '    <button class="tab" id="regionsTab" data-tab="regions">Regiones</button>',
      '    <button class="tab" data-tab="remote">Remote Play</button>',
      '    <button class="tab" data-tab="perf">Rendimiento</button>',
      '  </div>',
      '  <div class="body">',

      '    <section class="tab-panel hidden" data-panel="regions">',
      '      <div class="section-title">Acceso al portal · WebView2</div>',
      '      <div class="muted small bx-only">La región de juego y el acceso al servicio se configuran en Better xCloud.</div>',
      '      <div class="field"><label>Servidor de bypass</label>',
      '        <select id="bypassSel">',
      '          <option value="off">Off · Desactivado</option>',
      '          <option value="us">US · Estados Unidos</option>',
      '          <option value="br">BR · Brasil</option>',
      '          <option value="jp">JP · Japón</option>',
      '          <option value="kr">KR · Corea</option>',
      '          <option value="pl">PL · Polonia</option>',
      '          <option value="custom">Custom IP · Personalizada</option>',
      '        </select>',
      '      </div>',
      '      <div class="field hidden" id="bypassIpWrap"><label>IP personalizada del bypass</label>',
      '        <input id="bypassIp" type="text" placeholder="143.244.47.65" spellcheck="false" autocomplete="off">',
      '      </div>',
      '      <div class="field native-only"><label>Región Azure preferida</label><select id="regionSel"></select></div>',
      '      <div class="field-row">',
      '        <button class="btn" id="pingBtn">Medir latencia</button>',
      '        <button class="btn native-only" id="fastBtn">Elegir la más rápida</button>',
      '      </div>',
      '      <div class="section-title">Latencia por región</div>',
      '      <div class="table-wrap"><table class="ping-table">',
      '        <thead><tr><th>Región</th><th>Ping</th><th>Acción</th></tr></thead>',
      '        <tbody id="pingBody"></tbody>',
      '      </table></div>',
      '      <div class="section-title">Regiones descubiertas (Microsoft)</div>',
      '      <div id="discoveredList" class="list"><div class="muted">Sin datos todavía.</div></div>',
      '    </section>',

      '    <section class="tab-panel" data-panel="stream">',
      '      <div class="section-title">Modo de portal</div>',
      '      <div class="field"><label>Motor de streaming</label>',
      '        <select id="modeSel">',
      '          <option value="play_xbox">play.xbox.com (Motor Rust)</option>',
      '          <option value="classic_better_xcloud">xbox.com/play + Better xCloud</option>',
      '        </select>',
      '      </div>',
      '      <div class="field"><label>Idioma del portal</label>',
      '        <input id="localeInput" type="text" placeholder="es-ES" spellcheck="false" autocomplete="off">',
      '      </div>',
      '      <label class="check"><input type="checkbox" id="startFullscreen"> Iniciar en pantalla completa</label>',
      '      <div class="section-title">Better xCloud</div>',
      '      <div class="bx-card">',
      '        <div class="bx-line"><span class="status-dot" id="bxDot"></span><span id="bxStatusText">Comprobando…</span></div>',
      '        <div class="muted" id="engineNote"></div>',
      '        <button class="btn primary wide bx-only" id="bxOpen">Ajustes de Better xCloud</button>',
      '        <label class="check"><input type="checkbox" id="autoBx"> Actualizar Better xCloud automáticamente</label>',
      '        <button class="btn wide" id="bxUpdateBtn">Descargar / Actualizar Better xCloud</button>',
      '      </div>',
      '      <div class="native-only">',
      '      <div class="section-title">Vídeo · Cloud Gaming</div>',
      '      <div class="grid2">',
      '        <div class="field"><label>Resolución</label>',
      '          <select id="resSel">',
      '            <option value="auto">Auto</option>',
      '            <option value="p720">720p</option>',
      '            <option value="p1080">1080p</option>',
      '            <option value="p1080_hq">1080p HQ</option>',
      '          </select>',
      '        </div>',
      '        <div class="field"><label>Perfil de códec</label>',
      '          <select id="codecSel">',
      '            <option value="default">Predeterminado</option>',
      '            <option value="high">High (4d)</option>',
      '            <option value="low">Low (420)</option>',
      '          </select>',
      '        </div>',
      '      </div>',
      '      <div class="field"><label>Bitrate máximo <span id="bitrateVal">0 kbps</span></label>',
      '        <input id="bitrateRange" type="range" min="0" max="25000" step="1" value="0">',
      '        <div class="muted small" id="bitrateHint">Máximo de The Box: 25.000 kbps · 0 = automático</div>',
      '      </div>',
      '      <div class="checks">',
      '        <label class="check"><input type="checkbox" id="ipv6Chk"> Preferir IPv6</label>',
      '      </div>',
      '      <div class="field"><label>Mouse &amp; teclado nativo</label>',
      '        <select id="mkbSel">',
      '          <option value="default">Predeterminado</option>',
      '          <option value="on">Activado</option>',
      '          <option value="off">Desactivado</option>',
      '        </select>',
      '      </div>',
      '      </div>',
      '    </section>',

      '    <section class="tab-panel hidden" data-panel="remote">',
      '      <div class="actions"><button class="btn primary wide" id="scanBtn">Buscar mis consolas Xbox</button></div>',
      '      <div id="consolesList" class="list"><div class="muted">Pulsa buscar para detectar tus consolas.</div></div>',
      '      <div class="muted bx-only">Better xCloud gestiona el vídeo en esta página. En el portal moderno se utiliza el perfil de The Box.</div>',
      '      <div class="native-only">',
      '      <div class="section-title">Vídeo · Remote Play</div>',
      '      <div class="field"><label>Resolución</label>',
      '        <select id="rpResSel">',
      '          <option value="auto">Auto</option>',
      '          <option value="p720">720p</option>',
      '          <option value="p1080">1080p</option>',
      '          <option value="p1080_hq">1080p HQ</option>',
      '        </select>',
      '      </div>',
      '      <label class="check"><input type="checkbox" id="rpIpv6Chk"> Preferir IPv6 en Remote Play</label>',
      '      <div class="field"><label>Perfil de códec</label><select id="rpCodec"><option value="">Igual que Cloud</option><option value="default">Predeterminado</option><option value="high">High (4d)</option><option value="low">Low (420)</option></select></div>',
      '      <div class="field"><label>Bitrate máximo (kbps) · 0 = automático</label><input id="rpBitrate" type="number" min="0" max="25000" placeholder="Igual que Cloud"></div>',
      '      </div>',
      '    </section>',

      '    <section class="tab-panel hidden" data-panel="perf">',
      '      <div class="section-title">Mando y vídeo</div>',
      '      <div class="muted small">LB/RB cambia de pestaña · Cruceta navega y ajusta · A selecciona · B cierra</div>',
      '      <label class="check"><input type="checkbox" id="vibChk"> Vibración del puente XInput</label>',
      '      <div class="bx-card"><span id="padInfo"></span><span id="decoderInfo"></span><button class="btn" id="diagBtn">Actualizar diagnóstico</button></div>',
      '      <div class="section-title">Memoria</div>',
      '      <div class="mem-grid">',
      '        <div class="mem"><span>Total</span><b id="memTotal">—</b></div>',
      '        <div class="mem"><span>Rust App</span><b id="memApp">—</b></div>',
      '        <div class="mem"><span>WebView2</span><b id="memWeb">—</b></div>',
      '        <div class="mem"><span>Procesos</span><b id="memProc">—</b></div>',
      '      </div>',
      '      <div class="field-row">',
      '        <button class="btn" id="memRefreshBtn">Actualizar</button>',
      '        <button class="btn" id="memTrimBtn">Liberar RAM</button>',
      '      </div>',
      '      <div class="section-title">Rendimiento</div>',
      '      <div class="field"><label>Prioridad del proceso</label>',
      '        <select id="prioSel">',
      '          <option value="normal">Normal</option>',
      '          <option value="above_normal">Por encima de lo normal</option>',
      '          <option value="high">Alta</option>',
      '        </select>',
      '      </div>',
      '      <div class="checks">',
      '        <label class="check"><input type="checkbox" id="sleepChk"> Evitar suspensión</label>',
      '        <label class="check"><input type="checkbox" id="teleChk"> Bloquear telemetría en WebView2</label>',
      '        <label class="check"><input type="checkbox" id="lowLatChk"> Flags GPU baja latencia</label>',
      '        <label class="check"><input type="checkbox" id="hudChk"> HUD de The Box</label>',
      '      </div>',
      '    </section>',

      '  </div>',
      '  <div class="footer"><button class="btn" id="resetBtn">Restablecer</button><button class="btn primary" id="saveBtn">Guardar cambios</button></div>',
      '</div>',

      '<div class="hud hidden" id="hud">',
      '  <div class="hud-row"><span title="FPS del vídeo recibido (stream), no del render del juego">FPS vídeo</span><b id="hudFps">—</b></div>',
      '  <div class="hud-row"><span>Bitrate</span><b id="hudBitrate">—</b></div>',
      '  <div class="hud-row"><span>RTT</span><b id="hudRtt">—</b></div>',
      '  <div class="hud-row"><span>Pérdida</span><b id="hudLoss">—</b></div>',
      '  <div class="hud-row"><span>Resolución</span><b id="hudRes">—</b></div>',
      '</div>',

      '<div class="toasts" id="toasts"></div>'
    ].join('\n');
    return wrap;
  }

  function wire() {
    var pill = getEl('pill');
    if (pill) pill.addEventListener('click', openPanel);

    var closeBtn = getEl('closeBtn');
    if (closeBtn) closeBtn.addEventListener('click', closePanel);

    var tabs = root.querySelectorAll('.tab');
    for (var i = 0; i < tabs.length; i++) {
      (function (tab) {
        tab.addEventListener('click', function () {
          selectTab(tab.getAttribute('data-tab'));
        });
      })(tabs[i]);
    }

    var panel = getEl('panel');
    if (panel) {
      var markPanelDirty = function (e) {
        if (e.target && e.target.id === 'hudChk') return;
        panelDirty = true;
      };
      panel.addEventListener('input', markPanelDirty);
      panel.addEventListener('change', markPanelDirty);
    }

    var bypassSel = getEl('bypassSel');
    if (bypassSel) {
      bypassSel.addEventListener('change', function () {
        var wrap = getEl('bypassIpWrap');
        if (wrap) wrap.classList.toggle('hidden', bypassSel.value !== 'custom');
      });
    }

    var bitrate = getEl('bitrateRange');
    if (bitrate) {
      bitrate.addEventListener('input', function () {
        var value = clampBitrateKbps(bitrate.value);
        if (String(value) !== String(bitrate.value)) bitrate.value = String(value);
        setText('bitrateVal', value + ' kbps');
      });
    }

    getEl('fastBtn').addEventListener('click', function () {
      if (bxActive()) return;
      chooseFastest = ipc({ cmd: 'ping_regions' });
      getEl('fastBtn').disabled = chooseFastest;
    });
    getEl('diagBtn').addEventListener('click', refreshDiagnostics);
    getEl('bxOpen').addEventListener('click', openBetterSettings);
    getEl('resetBtn').addEventListener('click', function () {
      if (!window.confirm('¿Restablecer The Box? Tus preferencias de Better xCloud se conservarán.')) return;
      applyDraft(clone(window.__THE_BOX_DEFAULTS__));
    });

    var pingBtn = getEl('pingBtn');
    if (pingBtn) {
      pingBtn.addEventListener('click', function () {
        ipc({ cmd: 'ping_regions' });
        toast('info', 'Midiendo latencia de regiones…');
      });
    }

    getEl('saveBtn').addEventListener('click', saveAll);

    var scanBtn = getEl('scanBtn');
    if (scanBtn) scanBtn.addEventListener('click', searchConsoles);

    var memRefresh = getEl('memRefreshBtn');
    if (memRefresh) {
      memRefresh.addEventListener('click', function () {
        ipc({ cmd: 'get_memory_stats' });
      });
    }

    var memTrim = getEl('memTrimBtn');
    if (memTrim) {
      memTrim.addEventListener('click', function () {
        ipc({ cmd: 'trim_memory' });
        toast('info', 'Liberando memoria…');
      });
    }

    var hudChk = getEl('hudChk');
    if (hudChk) {
      hudChk.addEventListener('change', function () {
        setHud(!!hudChk.checked, true);
      });
    }

    var bxUpdate = getEl('bxUpdateBtn');
    if (bxUpdate) {
      bxUpdate.addEventListener('click', function () {
        ipc({ cmd: 'update_better_xcloud' });
        toast('info', 'Descargando / actualizando Better xCloud…');
      });
    }
  }

  var regionSelectBuilt = false;

  function buildRegionOptions() {
    if (regionSelectBuilt) return;
    var select = getEl('regionSel');
    if (!select) return;
    regionSelectBuilt = true;
    select.textContent = '';

    var auto = document.createElement('option');
    auto.value = 'default';
    auto.textContent = 'Predeterminado (automático)';
    select.appendChild(auto);

    var regions = currentRegions();
    for (var i = 0; i < regions.length; i++) {
      var opt = document.createElement('option');
      opt.value = regions[i][0];
      opt.textContent = regions[i][1] + ' (' + regions[i][0] + ')';
      select.appendChild(opt);
    }
  }

  function flushBuffer() {
    var queued = buffer;
    buffer = [];
    for (var i = 0; i < queued.length; i++) handleHostEvent(queued[i]);
  }

  var hostObserver = null;
  var reattachScheduled = false;
  var HOST_CSS =
    'position:fixed!important;inset:0!important;width:100vw!important;height:100vh!important;' +
    'border:0!important;margin:0!important;padding:0!important;z-index:2147483647!important;' +
    'pointer-events:none!important;display:block!important;visibility:visible!important;opacity:1!important;';

  function targetHostParent() {
    return document.documentElement || document.body;
  }

  function attachHostNode() {
    if (!host) return;
    var parent = targetHostParent();
    if (!parent) return;
    if (!host.isConnected || host.parentNode !== parent) {
      parent.appendChild(host);
    }
  }

  function startHostGuard() {
    if (hostObserver) return;
    var target = document.documentElement;
    if (!target || typeof MutationObserver !== 'function') return;
    try {
      hostObserver = new MutationObserver(function () {
        if (!host || host.isConnected || reattachScheduled) return;
        reattachScheduled = true;
        var schedule = typeof requestAnimationFrame === 'function' ? requestAnimationFrame : setTimeout;
        schedule(function () {
          reattachScheduled = false;
          attachHostNode();
        });
      });
      hostObserver.observe(target, { childList: true });
    } catch (e) {
      /* MutationObserver unavailable */
    }
  }

  function ensureMounted() {
    var parent = targetHostParent();
    if (!parent) return;

    if (!mounted) {
      mounted = true;

      host = document.createElement('div');
      host.id = '__the_box_host__';
      host.setAttribute('aria-hidden', 'false');
      host.style.cssText = HOST_CSS;
      parent.appendChild(host);

      root = host.attachShadow({ mode: 'closed' });
      root.appendChild(buildStyle());
      root.appendChild(buildTemplate());

      buildRegionOptions();
      renderPingTableBase();
      wire();
      renderAll();
      renderPing([]);
      flushBuffer();
      flushToasts();
      setStreamActive(state.streamActive);
      sendReady();
      startHostGuard();
    } else {
      attachHostNode();
    }
  }

  /* Defer mount until after React streaming SSR hydration finishes. */
  if (document.readyState === 'complete') {
    setTimeout(ensureMounted, 250);
  } else {
    window.addEventListener(
      'load',
      function () {
        setTimeout(ensureMounted, 350);
      },
      { once: true }
    );
    setTimeout(ensureMounted, 2500);
  }
})();
