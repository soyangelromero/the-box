/*
 * the-box · overlay_ui.js
 * Closed-Shadow-DOM control panel, micro-pill, stats HUD and toasts.
 *
 * Runs at document-start in the top frame only. Registers the Rust host
 * callback immediately (buffering events), then mounts into document.body.
 *
 * Zero dependencies. ES2020. Stats are sampled only during a stream.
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
  var ui = window.__THE_BOX_I18N__;
  var translate = ui.text;

  /* ------------------------------------------------------------------ *
   * Config defaults (mirrors the Rust AppConfig contract)               *
   * ------------------------------------------------------------------ */
  var DEFAULTS = {
    ui_language: 'auto',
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
  var buffer = [];
  var pendingToasts = [];
  var readySent = false;
  var lastCatalogKey = '';
  var panelDirty = false;
  var consoleSearchGen = 0;
  var consoleSearchPending = false;
  var statsTimer = null;
  var statsPending = false;
  var lastStatsTick = 0;
  var sessionGeneration = 0;
  var latestStats = null;
  var HISTORY_LIMIT = 120;
  var history = [];
  var historyStart = 0;
  var historyNext = 0;
  var historyRevision = 0;
  var renderedHistoryRevision = -1;
  var renderedHistoryLanguage = '';
  var numberFormatter;
  var numberLanguage;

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
    if (state.streamActive === active) return;
    state.streamActive = active;
    sessionGeneration++;
    latestStats = null;
    if (active) {
      historyStart = performance.now();
      historyNext = 0;
      history.length = 0;
      historyRevision++;
    }
    var pill = getEl('pill');
    if (pill) pill.classList.toggle('streaming', active);
    scheduleStats(true);
    if (state.hudVisible) renderHud();
    if (performanceIsVisible() || (panelIsOpen() && activeTab === 'controller')) refreshDiagnostics();
    renderHistory();
  }

  function handleHostEvent(ev) {
    if (!ev || typeof ev !== 'object') return;

    switch (ev.type) {
      case 'state_sync': {
        var nextCfg = assign({}, DEFAULTS, ev.config || {});
        if (ev.catalog && typeof ev.catalog === 'object') {
          var catalogKey = JSON.stringify(ev.catalog);
          if (catalogKey !== lastCatalogKey) {
            lastCatalogKey = catalogKey;
            state.catalog = ev.catalog;
            regionSelectBuilt = false;
          }
        }
        state.bypassIp = ev.bypass_ip || null;
        if (Array.isArray(ev.discovered_regions)) state.discovered = ev.discovered_regions;
        if (ev.memory) state.memory = ev.memory;
        if (ev.bx_status) state.bxStatus = assign({}, state.bxStatus, ev.bx_status);
        state.synced = true;
        state.cfg = nextCfg;
        syncRuntimeConfig(state.cfg, state.bypassIp);
        syncVisibleLanguage();
        setHud(!!nextCfg.show_stats_hud, false);
        if (panelIsOpen()) renderPanel();
        break;
      }

      case 'ping_results':
        state.lastPingResults = ev.results || [];
        if (panelIsOpen()) renderPing(state.lastPingResults);
        if (chooseFastest) {
          chooseFastest = false;
          getEl('fastBtn').disabled = false;
          if (!bxActive() && panelIsOpen()) {
            var best = fastestRegion(state.lastPingResults, state.discovered);
            if (best) {
              setValue('regionSel', best.id);
              panelDirty = true;
              toast('info', best.id + ' · ' + best.latency_ms + translate('apply'));
            } else toast('warn', translate('noLatency'));
          }
        }
        break;

      case 'memory_stats':
        state.memory = ev.memory || null;
        if (panelIsOpen()) renderMemory();
        break;

      case 'bx_status':
        state.bxStatus = assign({}, state.bxStatus, ev.status || {});
        if (panelIsOpen()) renderBx();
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

  function panelIsOpen() {
    return !!padFrame;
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
        updateRowDisplay(el);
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
    updateRowDisplay(el);
  }

  function setChecked(id, checked) {
    var el = getEl(id);
    if (!el) return;
    el.checked = !!checked;
    updateRowDisplay(el);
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
      ? translate('bxOwner')
      : state.cfg.portal_mode === 'classic_better_xcloud'
        ? translate('fallback')
        : translate('native'));
    setText('regionsTab', translate('network'));
    setText('streamTab', translate('general'));
  }

  function openBetterSettings() {
    var button = document.querySelector('.bx-header-settings-button');
    if (!bxActive() || !button || button.disabled) {
      toast('warn', translate('openHint'));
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
      text = translate('updating');
      dotClass = 'warn';
    } else if (status.installed) {
      text = translate('installed') + (status.version ? ' · v' + status.version : '');
      dotClass = 'ok';
    } else {
      text = translate('missing');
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
      box.appendChild(make('div', 'muted', translate('noRegions')));
      return;
    }
    for (var i = 0; i < list.length; i++) {
      (function (region) {
        var name = region.name || translate('region');
        var row = make('div', 'list-row');
        var main = make('div', 'list-main');
        main.appendChild(make('div', 'list-title', name + (region.is_default ? translate('defaultRegion') : '')));
        main.appendChild(make('div', 'list-sub', region.base_uri || ''));
        var btn = make('button', 'mini', translate('use'));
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
        var btn = make('button', 'mini', translate('use'));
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

  function renderPanel() {
    var languageChanged = panelLanguage !== host.lang;
    if (languageChanged) {
      applyTranslations(panelBindings);
      panelLanguage = host.lang;
      regionSelectBuilt = false;
      if (!consoleSearchPending) getEl('consolesList').textContent = translate('scanHint');
    }
    if (!regionSelectBuilt) {
      var region = panelDirty ? getEl('regionSel').value : '';
      buildRegionOptions();
      if (region) setValue('regionSel', region);
      renderPingTableBase();
    }
    if (!panelDirty) renderConfigControls();
    refreshEngine();
    if (bxActive() && activeTab === 'video') selectTab('stream');
    renderPing(state.lastPingResults);
    renderDiscovered();
    renderMemory();
    renderBx();
    if (performanceIsVisible() || activeTab === 'controller') refreshDiagnostics();
    renderHistory();
    updateAllRowDisplays();
    syncActiveItem(false);
  }

  function renderConfigControls() {
    var cfg = state.cfg;
    setValue('bypassSel', cfg.bypass_country || 'off');
    var customWrap = getEl('bypassIpWrap');
    if (customWrap) customWrap.classList.toggle('hidden', (cfg.bypass_country || 'off') !== 'custom');
    setValue('bypassIp', cfg.custom_bypass_ip || '');
    setValue('regionSel', cfg.preferred_region || 'default');

    setValue('modeSel', cfg.portal_mode || 'play_xbox');
    setValue('uiLang', cfg.ui_language || 'auto');
    setValue('localeInput', cfg.site_locale || 'es-ES');
    setValue('resSel', cfg.stream_resolution || 'auto');
    setValue('codecSel', cfg.codec_profile || 'default');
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
    setChecked('hudChk', state.hudVisible);

    setValue('prioSel', cfg.process_priority || 'normal');
    setChecked('sleepChk', cfg.prevent_sleep !== false);
    setChecked('teleChk', cfg.block_telemetry !== false);
    setChecked('lowLatChk', cfg.low_latency_flags !== false);
  }

  function setText(id, text) {
    var el = getEl(id);
    if (el && el.textContent !== text) el.textContent = text;
  }

  /* ------------------------------------------------------------------ *
   * HUD                                                                 *
   * ------------------------------------------------------------------ */
  function setHud(visible, persist) {
    if (visible && !mounted) ensureMounted();
    if (state.hudVisible !== visible) {
      state.hudVisible = visible;
      var hud = getEl('hud');
      if (hud) hud.classList.toggle('hidden', !visible);
      scheduleStats(false);
      if (visible) renderHud();
    }
    if (persist || panelIsOpen()) setChecked('hudChk', visible);

    if (persist) {
      // Send only the persisted config with the HUD flag changed; never
      // collect panel controls here so pending drafts are not overwritten.
      var nextCfg = clone(state.cfg);
      nextCfg.show_stats_hud = !!visible;
      state.cfg.show_stats_hud = !!visible;
      ipc({ cmd: 'update_config', config: nextCfg, reload: false });
    }
  }

  function scheduleStats(immediate) {
    if (statsTimer !== null) clearTimeout(statsTimer);
    statsTimer = null;
    if (!state.streamActive) return;
    if (immediate) {
      lastStatsTick = performance.now();
      sampleStats();
    }
    var interval = state.hudVisible ? 1000 : 2500;
    statsTimer = setTimeout(function tick() {
      statsTimer = null;
      lastStatsTick = performance.now();
      sampleStats();
      scheduleStats(false);
    }, Math.max(0, Math.ceil(interval - (performance.now() - lastStatsTick))));
  }

  async function sampleStats() {
    if (statsPending || typeof window.__THE_BOX_GET_STATS__ !== 'function') return;
    var generation = sessionGeneration;
    var sampledAt = performance.now();
    statsPending = true;
    try {
      var stats = await window.__THE_BOX_GET_STATS__();
      if (generation !== sessionGeneration) return;
      latestStats = stats && stats.active ? stats : null;
      if (latestStats) recordHistory(stats, sampledAt);
      renderStats();
    } catch (e) {
      if (generation === sessionGeneration) {
        latestStats = null;
        renderStats();
      }
    } finally {
      statsPending = false;
    }
  }

  function formatMetric(value, unit) {
    if (!Number.isFinite(value)) return '—';
    var lang = ui.language();
    if (lang !== numberLanguage) {
      numberLanguage = lang;
      numberFormatter = new Intl.NumberFormat(lang, { maximumFractionDigits: 2 });
    }
    return numberFormatter.format(value) + unit;
  }

  function renderHud() {
    var stats = latestStats;
    setText('hudFps', stats && Number.isFinite(stats.fps) ? String(Math.round(stats.fps)) : '—');
    setText('hudBitrate', stats && stats.bitrate_kbps ? stats.bitrate_kbps + ' kbps' : '—');
    setText('hudRtt', formatMetric(stats?.rtt_ms, ' ms'));
    setText('hudLoss', formatMetric(stats?.packets_lost, ''));
    setText('hudRes', stats && stats.width && stats.height ? stats.width + '×' + stats.height : '—');
  }

  function performanceIsVisible() {
    return panelIsOpen() && activeTab === 'perf';
  }

  function renderStats() {
    if (state.hudVisible) renderHud();
    if (!performanceIsVisible()) return;
    var stats = latestStats;
    if (!stats) {
      setText('decoderInfo', translate('noVideo'));
      return;
    }
    var label = stats.decoder || translate('unknownDecoder');
    if (typeof stats.power_efficient === 'boolean') label += stats.power_efficient ? translate('efficient') : translate('notEfficient');
    setText('decoderInfo', translate('decoder') + label + (stats.codec ? ' · ' + stats.codec : ''));
  }

  function recordHistory(stats, sampledAt) {
    var sample = [
      Math.floor((sampledAt - historyStart) / 1000),
      Number.isFinite(stats.rtt_ms) ? stats.rtt_ms : null,
      Number.isFinite(stats.jitter_ms) ? stats.jitter_ms : null,
      Number.isFinite(stats.loss_pct) ? stats.loss_pct : null
    ];
    history[historyNext] = sample;
    historyNext = (historyNext + 1) % HISTORY_LIMIT;
    historyRevision++;
    if (!historyIsVisible()) return;
    if (renderedHistoryRevision !== historyRevision - 1 || renderedHistoryLanguage !== panelLanguage) {
      renderHistory();
      return;
    }
    var body = getEl('historyBody');
    body.prepend(historyRow(sample));
    if (body.children.length > HISTORY_LIMIT) body.lastElementChild.remove();
    renderedHistoryRevision = historyRevision;
    updateHistoryLabel();
  }

  function historyIsVisible() {
    return performanceIsVisible() && getEl('sessionHistory').open;
  }

  function updateHistoryLabel() {
    var label = history.length ? (state.streamActive ? 'currentHistory' : 'lastHistory') :
      (state.streamActive ? 'waitingHistory' : 'noHistory');
    setText('historyStatus', translate(label));
    getEl('historyTable').classList.toggle('hidden', !history.length);
  }

  function historyRow(sample) {
    var row = document.createElement('tr');
    var time = Math.floor(sample[0] / 60) + ':' + String(sample[0] % 60).padStart(2, '0');
    row.appendChild(make('td', '', time));
    row.appendChild(make('td', '', formatMetric(sample[1], '')));
    row.appendChild(make('td', '', formatMetric(sample[2], '')));
    row.appendChild(make('td', '', formatMetric(sample[3], '')));
    return row;
  }

  function renderHistory() {
    if (!historyIsVisible()) return;
    updateHistoryLabel();
    if (renderedHistoryRevision === historyRevision && renderedHistoryLanguage === panelLanguage) return;
    var rows = document.createDocumentFragment();
    for (var offset = 1; offset <= history.length; offset++) {
      rows.appendChild(historyRow(history[(historyNext + HISTORY_LIMIT - offset) % HISTORY_LIMIT]));
    }
    getEl('historyBody').replaceChildren(rows);
    renderedHistoryRevision = historyRevision;
    renderedHistoryLanguage = panelLanguage;
  }

  /* ------------------------------------------------------------------ *
   * Panel / tabs                                                        *
   * ------------------------------------------------------------------ */
  function readPads() {
    try {
      return window.__THE_BOX_READ_PADS__ ? window.__THE_BOX_READ_PADS__() : navigator.getGamepads();
    } catch (e) { return null; }
  }

  function refreshDiagnostics() {
    var pads = readPads();
    var labels = [];
    for (var i = 0; pads && i < pads.length; i++) {
      var pad = pads[i];
      if (pad && pad.connected) labels.push(translate('pad') + ((pad.index ?? i) + 1) + (pad.__theBoxBridge ? ' · XInput' : ' · WebView2'));
    }
    setText('padInfo', labels.length ? labels.join(' / ') : translate('noPads'));
    renderStats();
  }

  var padFrame = 0;
  var lastButton = -1;
  var repeatAt = 0;
  var padButtons = [1, 0, 4, 5, 12, 13, 14, 15];
  var activeTab = 'stream';
  var activeIndex = 0;

  function stopPadNavigation() {
    window.__THE_BOX_PANEL_OPEN__ = false;
    cancelAnimationFrame(padFrame);
    padFrame = 0;
    lastButton = -1;
    var prev = root && root.querySelector('.pad-focus');
    if (prev) prev.classList.remove('pad-focus');
  }

  function startPadNavigation() {
    if (padFrame) return;
    window.__THE_BOX_PANEL_OPEN__ = true;
    var lastPollAt = -Infinity;
    function poll(now) {
      padFrame = requestAnimationFrame(poll);
      // Menu controls can share a poll across adjacent display frames.
      if (now >= lastPollAt && now - lastPollAt < 32) return;
      lastPollAt = now;
      if (!document.hasFocus()) return;
      var key = -1;
      var pads = readPads();
      for (var i = 0; pads && i < pads.length && key === -1; i++) {
        var pad = pads[i];
        if (!pad || !pad.connected) continue;
        for (var j = 0; j < padButtons.length; j++) {
          var button = padButtons[j];
          if (pad.buttons[button]?.pressed) {
            key = button;
            break;
          }
        }
        if (key === -1 && Math.abs(pad.axes[1]) > 0.65) key = pad.axes[1] < 0 ? 12 : 13;
      }
      if (key === lastButton && (key < 12 || now < repeatAt)) return;
      repeatAt = now + (key === lastButton ? 100 : 400);
      lastButton = key;
      if (key >= 0) handlePad(key);
    }
    padFrame = requestAnimationFrame(poll);
  }

  var NAV_ITEM_SELECTOR = '.row,.mini,#sessionHistory > summary,.foot .btn';

  function isItemVisible(item) {
    if (!item || item.disabled) return false;
    if (item.closest('.hidden')) return false;
    if (item.closest('.native-only') && bxActive()) return false;
    if (item.closest('.bx-only') && !bxActive()) return false;
    return true;
  }

  function selectableItems() {
    var panel = getEl('panel');
    if (!panel) return [];
    var section = panel.querySelector('.tab-panel[data-panel="' + activeTab + '"]');
    var items = section
      ? Array.from(section.querySelectorAll('.row, .mini, #sessionHistory > summary'))
      : [];
    var footButtons = panel.querySelectorAll('.foot .btn');
    for (var i = 0; i < footButtons.length; i++) items.push(footButtons[i]);
    return items.filter(isItemVisible);
  }

  function rowControl(row) {
    return row ? row.querySelector('select,input,.row-btn') : null;
  }

  function currentItem() {
    var items = selectableItems();
    if (!items.length) return null;
    if (activeIndex >= items.length) activeIndex = items.length - 1;
    if (activeIndex < 0) activeIndex = 0;
    return items[activeIndex];
  }

  function updateDescription(item) {
    if (!item) {
      setText('panelDesc', '');
      return;
    }
    var owner = item.getAttribute && item.getAttribute('data-desc') ? item :
      (item.closest ? item.closest('[data-desc]') : null);
    var key = owner ? owner.getAttribute('data-desc') : '';
    setText('panelDesc', key ? translate(key) : '');
  }

  function syncActiveItem(focus) {
    var panel = getEl('panel');
    if (!panel) return;
    var previous = panel.querySelectorAll('.row.active,.mini.active,#sessionHistory > summary.active,.foot .btn.active');
    for (var p = 0; p < previous.length; p++) previous[p].classList.remove('active');
    var items = selectableItems();
    if (!items.length) {
      updateDescription(null);
      return;
    }
    if (activeIndex >= items.length) activeIndex = items.length - 1;
    if (activeIndex < 0) activeIndex = 0;
    var item = items[activeIndex];
    item.classList.add('active');
    updateDescription(item);
    if (focus) {
      var target = item.classList.contains('row') ? rowControl(item) : item;
      if (target && typeof target.focus === 'function') {
        try { target.focus({ preventScroll: true }); } catch (e) { try { target.focus(); } catch (e2) { /* ignore */ } }
      }
      if (typeof item.scrollIntoView === 'function') {
        try { item.scrollIntoView({ block: 'nearest' }); } catch (e3) { /* ignore */ }
      }
    }
  }

  function syncActiveFromElement(item) {
    var items = selectableItems();
    var index = items.indexOf(item);
    if (index < 0) return;
    activeIndex = index;
    syncActiveItem(false);
  }

  function dispatchControlEvents(el) {
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
  }

  function consumeEvent(event, preventDefault) {
    if (preventDefault && event.preventDefault) event.preventDefault();
    if (event.stopImmediatePropagation) event.stopImmediatePropagation();
    else if (event.stopPropagation) event.stopPropagation();
  }

  function updateRowDisplay(el) {
    if (!el || !el.closest) return;
    var row = el.closest('.row');
    if (!row) return;
    if (el.tagName === 'SELECT') {
      var out = row.querySelector('.val-text');
      if (!out) return;
      var text = el.options && el.selectedIndex >= 0
        ? String(el.options[el.selectedIndex].textContent || '').trim()
        : '';
      if (out.textContent !== text) out.textContent = text;
      out.title = text;
    } else if (el.type === 'checkbox') {
      var chkOut = row.querySelector('.val-text');
      if (chkOut) setText(chkOut.id, translate(el.checked ? 'on' : 'off'));
    } else if (el.type === 'range') {
      var value = clampBitrateKbps(el.value);
      var rangeOut = row.querySelector('.val-text');
      if (rangeOut) rangeOut.textContent = value + ' kbps';
      if (el.id === 'bitrateRange') setText('bitrateVal', value + ' kbps');
    }
  }

  function updateAllRowDisplays() {
    if (!root) return;
    var controls = root.querySelectorAll('#panel select,#panel input');
    for (var i = 0; i < controls.length; i++) updateRowDisplay(controls[i]);
  }

  function stepControl(el, dir) {
    if (!el || !dir) return false;
    if (el.tagName === 'SELECT') {
      if (!el.options || !el.options.length) return false;
      el.selectedIndex = (el.selectedIndex + dir + el.options.length) % el.options.length;
      updateRowDisplay(el);
      dispatchControlEvents(el);
      return true;
    }
    if (el.type === 'checkbox') {
      el.checked = !el.checked;
      updateRowDisplay(el);
      dispatchControlEvents(el);
      return true;
    }
    if (el.type === 'range') {
      el.value = String(clampBitrateKbps(Number(el.value) + dir * 500));
      updateRowDisplay(el);
      dispatchControlEvents(el);
      return true;
    }
    if (el.type === 'number') {
      var current = el.value === '' ? 0 : (parseInt(el.value, 10) || 0);
      var next = Math.max(0, Math.min(MAX_BITRATE, current + dir * 500));
      el.value = String(next);
      updateRowDisplay(el);
      dispatchControlEvents(el);
      return true;
    }
    return false;
  }

  function activateItem(item) {
    if (!item) return;
    if (item.classList.contains('row')) {
      var ctl = rowControl(item);
      if (!ctl) return;
      if (ctl.tagName === 'BUTTON') {
        ctl.click();
      } else if (ctl.type === 'checkbox' || ctl.tagName === 'SELECT' || ctl.type === 'range' || ctl.type === 'number') {
        stepControl(ctl, 1);
      } else if (typeof ctl.focus === 'function') {
        ctl.focus({ preventScroll: true });
      }
      return;
    }
    if (typeof item.click === 'function') item.click();
  }

  function visibleTabs() {
    var panel = getEl('panel');
    if (!panel) return [];
    var tabs = Array.from(panel.querySelectorAll('.tab'));
    return tabs.filter(function (tab) {
      if (tab.classList.contains('hidden')) return false;
      if (tab.classList.contains('native-only') && bxActive()) return false;
      if (tab.classList.contains('bx-only') && !bxActive()) return false;
      return true;
    });
  }

  function switchTabByDir(dir, focusMode) {
    var tabs = visibleTabs();
    if (!tabs.length) return;
    var current = -1;
    for (var i = 0; i < tabs.length; i++) {
      if (tabs[i].getAttribute('data-tab') === activeTab) {
        current = i;
        break;
      }
    }
    var base = current < 0 ? 0 : current;
    var next = tabs[(base + dir + tabs.length) % tabs.length];
    selectTab(next.getAttribute('data-tab'), focusMode === 'row');
    if (focusMode === 'tab' && typeof next.focus === 'function') {
      try { next.focus({ preventScroll: true }); } catch (e) { try { next.focus(); } catch (e2) { /* ignore */ } }
    }
  }

  function handlePad(key) {
    if (key === 1) return closePanel();
    if (key === 4 || key === 5) {
      switchTabByDir(key === 4 ? -1 : 1, 'row');
      return;
    }
    var items = selectableItems();
    if (!items.length) return;
    if (key === 12 || key === 13) {
      activeIndex = (activeIndex + (key === 12 ? -1 : 1) + items.length) % items.length;
      syncActiveItem(true);
      return;
    }
    if (key === 14 || key === 15) {
      var item = currentItem();
      if (item && item.classList.contains('row')) {
        var control = rowControl(item);
        if (control) stepControl(control, key === 14 ? -1 : 1);
      }
      return;
    }
    if (key === 0) activateItem(currentItem());
  }

  function focusTabElement(tab) {
    if (!tab) return false;
    if (typeof tab.focus === 'function') {
      try { tab.focus({ preventScroll: true }); } catch (e) { try { tab.focus(); } catch (e2) { /* ignore */ } }
    }
    updateDescription(tab);
    return true;
  }

  function activeTabElement() {
    var tabs = visibleTabs();
    for (var i = 0; i < tabs.length; i++) {
      if (tabs[i].getAttribute('data-tab') === activeTab) return tabs[i];
    }
    return tabs[0] || null;
  }

  function isTextEntry(el) {
    if (!el) return false;
    if (el.tagName === 'TEXTAREA') return true;
    return el.tagName === 'INPUT' && el.type === 'text';
  }

  function handlePanelKey(event) {
    var panel = getEl('panel');
    if (!panel || panel.classList.contains('hidden')) return false;
    var key = event.key;
    var activeInPanel = root && root.activeElement ? root.activeElement : null;
    var pathTarget = event.composedPath && event.composedPath().length ? event.composedPath()[0] : event.target;
    var eventTarget = pathTarget && pathTarget.nodeType === 1 && pathTarget !== host && panel.contains(pathTarget)
      ? pathTarget
      : null;
    var target = eventTarget || activeInPanel || (pathTarget && pathTarget.nodeType === 1 ? pathTarget : null);
    var tab = target && target.closest ? target.closest('.tab') : null;
    var focusedItem = target && target.closest ? target.closest(NAV_ITEM_SELECTOR) : null;
    if (focusedItem && !panel.contains(focusedItem)) focusedItem = null;

    if (key === 'ArrowLeft' || key === 'ArrowRight') {
      var dir = key === 'ArrowRight' ? 1 : -1;
      if (tab) {
        switchTabByDir(dir, 'tab');
        consumeEvent(event, true);
        return true;
      }
      if (isTextEntry(target)) {
        consumeEvent(event, false);
        return true;
      }
      var item = focusedItem || currentItem();
      if (item && item.classList.contains('row')) {
        var control = rowControl(item);
        if (control && stepControl(control, dir)) {
          consumeEvent(event, true);
          return true;
        }
      }
      consumeEvent(event, true);
      return true;
    }

    if (key === 'ArrowUp' || key === 'ArrowDown') {
      var delta = key === 'ArrowDown' ? 1 : -1;
      if (tab) {
        if (delta > 0) {
          var focusedTab = tab.getAttribute('data-tab');
          if (focusedTab) selectTab(focusedTab, true);
          else {
            activeIndex = 0;
            syncActiveItem(true);
          }
        }
        consumeEvent(event, true);
        return true;
      }
      var items = selectableItems();
      if (!items.length) {
        consumeEvent(event, true);
        return true;
      }
      var index = activeIndex;
      if (focusedItem) {
        var found = items.indexOf(focusedItem);
        if (found >= 0) index = found;
      }
      index = Math.max(0, Math.min(items.length - 1, index));
      if (delta < 0 && index === 0 && focusTabElement(activeTabElement())) {
        consumeEvent(event, true);
        return true;
      }
      activeIndex = (index + delta + items.length) % items.length;
      syncActiveItem(true);
      consumeEvent(event, true);
      return true;
    }

    if (key === 'Home' || key === 'End') {
      if (tab) {
        var tabs = visibleTabs();
        if (tabs.length) {
          var dest = key === 'Home' ? tabs[0] : tabs[tabs.length - 1];
          selectTab(dest.getAttribute('data-tab'), false);
          focusTabElement(dest);
        }
        consumeEvent(event, true);
        return true;
      }
      if (isTextEntry(target)) {
        consumeEvent(event, false);
        return true;
      }
      var all = selectableItems();
      if (!all.length) {
        consumeEvent(event, true);
        return true;
      }
      activeIndex = key === 'Home' ? 0 : all.length - 1;
      syncActiveItem(true);
      consumeEvent(event, true);
      return true;
    }

    if (key === 'Enter') {
      if (tab) {
        var tabName = tab.getAttribute('data-tab');
        if (tabName) selectTab(tabName, false);
        consumeEvent(event, true);
        return true;
      }
      var activeItem = focusedItem || currentItem();
      if (activeItem) {
        activateItem(activeItem);
        consumeEvent(event, true);
        return true;
      }
      // Other controls inside the panel (for example the close button)
      // keep their native activation while the event stays in the menu.
      consumeEvent(event, false);
      return true;
    }
    return false;
  }

  function openPanel() {
    ensureMounted();
    var panel = getEl('panel');
    if (!panel) return;
    panel.classList.remove('hidden');
    startPadNavigation();
    renderPanel();
    setChecked('hudChk', state.hudVisible);
    syncActiveItem(true);
    if (!state.synced) ipc({ cmd: 'get_state' });
  }

  function closePanel() {
    if (!mounted) return;
    stopPadNavigation();
    chooseFastest = false;
    var fast = getEl('fastBtn');
    if (fast) fast.disabled = false;
    var panel = getEl('panel');
    if (panel) panel.classList.add('hidden');
    var active = root && root.activeElement;
    if (active && typeof active.blur === 'function') active.blur();
  }

  function togglePanel() {
    ensureMounted();
    var panel = getEl('panel');
    if (!panel) return;
    if (panel.classList.contains('hidden')) openPanel();
    else closePanel();
  }

  function selectTab(name, focusRow) {
    if (!root) return;
    if (bxActive() && name === 'video') name = 'stream';
    activeTab = name;
    activeIndex = 0;
    var tabs = root.querySelectorAll('.tab');
    for (var i = 0; i < tabs.length; i++) {
      var selected = tabs[i].getAttribute('data-tab') === name;
      tabs[i].classList.toggle('active', selected);
      tabs[i].setAttribute('aria-selected', selected ? 'true' : 'false');
      tabs[i].tabIndex = selected ? 0 : -1;
    }
    var panels = root.querySelectorAll('.tab-panel');
    for (var j = 0; j < panels.length; j++) {
      panels[j].classList.toggle('hidden', panels[j].getAttribute('data-panel') !== name);
    }
    var body = root.querySelector('.body');
    if (body) body.scrollTop = 0;

    if (name === 'regions') renderDiscovered();
    if (name === 'controller') refreshDiagnostics();
    if (name === 'perf') {
      refreshDiagnostics();
      renderMemory();
      renderBx();
      renderHistory();
    }
    syncActiveItem(!!focusRow);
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
    cfg.ui_language = val('uiLang', 'auto');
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
      toast('warn', translate('endPortal'));
      return;
    }
    if (state.streamActive && cfg.site_locale !== state.cfg.site_locale) {
      toast('warn', translate('endLocale'));
      return;
    }
    var videoChanged = ['stream_resolution', 'codec_profile', 'max_video_bitrate_kbps',
      'remote_play_resolution', 'remote_play_codec_profile', 'remote_play_max_video_bitrate_kbps']
      .some(function (key) { return cfg[key] !== state.cfg[key]; });
    var languageOnly = cfg.ui_language !== state.cfg.ui_language &&
      Object.keys(cfg).every(function (key) { return key === 'ui_language' || cfg[key] === state.cfg[key]; });
    if (ipc({ cmd: 'update_config', config: cfg, reload: !state.streamActive && !languageOnly })) {
      panelDirty = false;
      if (state.streamActive && videoChanged) toast('info', translate('nextSession'));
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
      updateRowDisplay(select);
    }
    panelDirty = true;
    toast('info', translate('regionDraft'));
  }

  /* ------------------------------------------------------------------ *
   * Remote Play consoles                                                *
   * ------------------------------------------------------------------ */
  function consoleStatus(status) {
    var s = String(status || '').toLowerCase();
    if (!s) return { text: translate('unknown'), cls: '' };
    if (s.indexOf('online') >= 0 || s.indexOf('connected') >= 0 || s.indexOf('active') >= 0 || s === 'on') {
      return { text: translate('online'), cls: 'ok' };
    }
    if (s.indexOf('standby') >= 0) return { text: translate('standby'), cls: 'warn' };
    if (s.indexOf('off') >= 0 || s.indexOf('sleep') >= 0 || s.indexOf('disconnect') >= 0) {
      return { text: translate('offline'), cls: 'err' };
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
    list.appendChild(make('div', 'muted', translate('search')));

    var api = window.__THE_BOX_REMOTE_PLAY__;
    if (!api || typeof api.listConsoles !== 'function') {
      list.textContent = '';
      list.appendChild(make('div', 'error', translate('noRemote')));
      finish();
      return;
    }

    var pending;
    try {
      pending = api.listConsoles();
    } catch (e) {
      list.textContent = '';
      list.appendChild(make('div', 'error', translate('error') + String((e && e.message) || e)));
      finish();
      return;
    }

    Promise.resolve(pending)
      .then(
        function (res) {
          if (gen !== consoleSearchGen) return;
          list.textContent = '';
          if (!res || !res.ok) {
            list.appendChild(make('div', 'error', (res && res.error) || translate('noConsoles')));
            return;
          }
          var consoles = Array.isArray(res.consoles) ? res.consoles : [];
          if (!consoles.length) {
            list.appendChild(make('div', 'muted', translate('noLinked')));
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
                (consoleInfo.console_type ? consoleInfo.console_type : translate('console')) +
                (consoleInfo.region ? ' · ' + consoleInfo.region : '');
              main.appendChild(sub);

              var side = make('div', 'list-side');
              var pill = make('span', 'status-pill' + (status.cls ? ' ' + status.cls : ''), status.text);
              var btn = make('button', 'mini', translate('connect'));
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
          list.appendChild(make('div', 'error', translate('error') + String((err && err.message) || err)));
        }
      )
      .then(finish, finish);
  }

  /* ------------------------------------------------------------------ *
   * Hotkeys                                                             *
   * ------------------------------------------------------------------ */
  function onKeydown(event) {
    if (!event) return;
    var key = event.key;
    var lower = typeof key === 'string' ? key.toLowerCase() : '';
    var panel = getEl('panel');
    var panelOpen = !!(panel && !panel.classList.contains('hidden'));

    if (event.repeat) {
      if (panelOpen) {
        var repeatPrevent = key === 'ArrowLeft' || key === 'ArrowRight' || key === 'ArrowUp' ||
          key === 'ArrowDown' || key === 'Home' || key === 'End' || key === 'Enter' ||
          key === 'Escape' || key === 'Esc';
        consumeEvent(event, repeatPrevent);
      }
      return;
    }

    if (key === 'F9' || (event.ctrlKey && event.shiftKey && lower === 'x')) {
      consumeEvent(event, true);
      togglePanel();
      return;
    }
    if (key === 'F11') {
      consumeEvent(event, true);
      ipc({ cmd: 'toggle_fullscreen' });
      return;
    }
    if (event.ctrlKey && event.shiftKey && lower === 's') {
      consumeEvent(event, true);
      setHud(!state.hudVisible, true);
      return;
    }
    if (event.ctrlKey && event.shiftKey && lower === 'r') {
      consumeEvent(event, true);
      openPanel();
      selectTab('remote');
      return;
    }
    if (key === 'Escape' || key === 'Esc') {
      if (panelOpen) {
        consumeEvent(event, true);
        closePanel();
      }
      return;
    }
    if (panelOpen) {
      if (handlePanelKey(event)) return;
      // The modal menu owns keyboard input while open, but unrelated keys
      // (typing in a field, Tab) keep their native behavior.
      consumeEvent(event, false);
    }
  }

  function onKeyUpOrPress(event) {
    if (!event) return;
    var panel = getEl('panel');
    if (panel && !panel.classList.contains('hidden')) consumeEvent(event, false);
  }

  window.addEventListener('keydown', onKeydown, true);
  window.addEventListener('keyup', onKeyUpOrPress, true);
  window.addEventListener('keypress', onKeyUpOrPress, true);

  window.addEventListener('the-box:toggle-panel', function () {
    togglePanel();
  });

  window.addEventListener('the-box:stream-state', function (event) {
    var active = !!(event && event.detail && event.detail.active);
    setStreamActive(active);
  });

  window.addEventListener('the-box:recovery', function (event) {
    switch (event.detail?.state) {
      case 'retrying': toast('warn', translate('recoveryRetrying')); break;
      case 'restored': toast('info', translate('recoveryRestored')); break;
      case 'expired': toast('error', translate('recoveryExpired')); break;
    }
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
      '.wrap{position:fixed;inset:0;pointer-events:none;font-family:"Segoe UI",Bahnschrift,system-ui,-apple-system,sans-serif;font-size:15px;line-height:1.35;color:#ededed;-webkit-font-smoothing:antialiased}',
      '.wrap *{box-sizing:border-box}',
      '.pill{position:fixed;bottom:16px;right:16px;pointer-events:auto;cursor:pointer;background:rgba(15,17,21,.94);border:1px solid #107c10;border-radius:999px;padding:7px 14px;font-size:12px;font-weight:600;letter-spacing:.3px;color:#e7eaf0;opacity:.92;transition:opacity .15s ease,transform .15s ease;user-select:none;box-shadow:0 4px 18px rgba(0,0,0,.55);display:flex;align-items:center;gap:7px}',
      '.pill:hover{opacity:1;transform:translateY(-1px);border-color:#2bd82b}',
      '.pill-dot{width:8px;height:8px;border-radius:50%;background:#2bd82b;box-shadow:0 0 8px #2bd82b;display:inline-block}',
      '.pill.streaming,.bx-active .native-only,.bx-active .ping-table tr>:last-child,.bx-active #discoveredList .mini,.panel:not(.bx-active) .bx-only{display:none!important}',
      '.panel{position:fixed;left:50%;top:50%;transform:translate(-50%,-50%);width:min(728px,calc(100vw - 24px));max-height:calc(100vh - 24px);display:flex;flex-direction:column;background:#252527;color:#ededed;pointer-events:auto;overflow:hidden;box-shadow:0 0 0 100vmax rgba(0,0,0,.58);font-family:"Segoe UI",Bahnschrift,sans-serif;font-size:15px;line-height:1.35}',
      '.head{position:relative;flex:0 0 auto;padding:clamp(16px,4vh,27px) clamp(14px,5vw,38px) 0}',
      '.eyebrow{color:#b6b6ba;font-size:11px;font-weight:600;letter-spacing:.18em;text-transform:uppercase;line-height:1.2}',
      '.title{margin:3px 0 12px;font:600 clamp(28px,4.6vh,36px)/1.1 Bahnschrift,"Segoe UI",sans-serif;color:#fff;letter-spacing:-.01em}',
      '.close{position:absolute;top:clamp(10px,2.5vh,18px);right:clamp(10px,3vw,22px);background:transparent;border:0;color:#b6b6ba;cursor:pointer;font-size:16px;line-height:1;padding:6px 8px}',
      '.close:hover{color:#fff}',
      '.tabs{display:flex;gap:clamp(4px,2vw,18px);padding:0 clamp(14px,5vw,38px);border-bottom:1px solid #555558;flex:0 0 auto;overflow-x:auto;scrollbar-width:none}',
      '.tabs::-webkit-scrollbar{display:none}',
      '.tab{position:relative;flex:0 0 auto;background:transparent;border:0;padding:8px clamp(5px,1.4vw,12px);color:#bdbdc0;font:inherit;font-size:15px;cursor:pointer;white-space:nowrap}',
      '.tab:hover{color:#fff}',
      '.tab.active{color:#fff;box-shadow:inset 0 -2px #eee;font-weight:600}',
      '.body{flex:1 1 auto;min-height:0;overflow-y:auto;padding:12px clamp(14px,5vw,38px) 4px;scrollbar-width:thin;scrollbar-color:#555558 transparent}',
      '.body::-webkit-scrollbar{width:8px}',
      '.body::-webkit-scrollbar-thumb{background:#4a4a4e;border-radius:4px}',
      '.options{list-style:none;padding:0;margin:3px 0 0;counter-reset:row}',
      '.group-head{list-style:none;margin:14px 0 0;padding:0 10px 5px;color:#b6b6ba;font-size:11px;font-weight:600;letter-spacing:.14em;text-transform:uppercase}',
      '.options>.group-head:first-child{margin-top:0}',
      '.group-head.outside{margin:14px 0 2px}',
      '.row{display:grid;grid-template-columns:2ch minmax(0,1fr) clamp(108px,28vw,190px);align-items:center;gap:clamp(6px,1.6vw,14px);min-height:40px;padding:5px 10px;border-bottom:1px solid #424245;counter-increment:row}',
      '.row::before{content:counter(row,decimal-leading-zero);font-size:11px;color:#b2b2b7;font-variant-numeric:tabular-nums}',
      '.row:hover:not(.active){background:#2b2b2e}',
      '.row.active{background:#f2f2f2;color:#161617;border-color:transparent}',
      '.row.active::before,.row.active .arrow,.row.active .row-btn{color:#49494c}',
      '.row-label{font-size:15px;min-width:0;color:inherit;line-height:1.25}',
      '.row-value{display:grid;grid-template-columns:13px minmax(0,1fr) 13px;align-items:center;gap:3px;text-align:center;font-weight:600;min-width:0}',
      '.row-value.text{grid-template-columns:minmax(0,1fr)}',
      '.row-value.action{grid-template-columns:minmax(0,1fr)}',
      '.arrow{background:transparent;border:0;padding:0;color:#bdbdc0;font:inherit;font-size:21px;line-height:1;cursor:pointer;user-select:none}',
      '.arrow:hover{color:#fff}',
      '.row.active .arrow:hover{color:#161617}',
      '.val-wrap{position:relative;display:block;min-width:0;min-height:21px}',
      '.val-text{display:block;font-size:15px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;pointer-events:none}',
      '.row-native{position:absolute;inset:0;width:100%;height:100%;opacity:0;cursor:pointer;margin:0}',
      '.row-range{position:absolute;inset:0;width:100%;height:100%;opacity:0;cursor:ew-resize;margin:0}',
      '.row-input{width:100%;background:transparent;border:0;outline:0;color:inherit;font:inherit;font-weight:600;text-align:center;padding:0;min-width:0;margin:0}',
      '.row-input::placeholder{color:inherit;opacity:.55;font-weight:600}',
      '.row-input[type=number]{appearance:textfield;-moz-appearance:textfield}',
      '.row-input[type=number]::-webkit-inner-spin-button,.row-input[type=number]::-webkit-outer-spin-button{-webkit-appearance:none;margin:0}',
      '.row-btn{background:transparent;border:0;padding:0;color:#bdbdc0;font:inherit;font-size:21px;line-height:1;cursor:pointer;width:100%;text-align:center}',
      '.row-btn:hover{color:#fff}',
      '.row.active .row-btn:hover{color:#161617}',
      '.row-note{grid-column:2/-1;grid-row:2;font-size:11px;color:#b2b2b7;margin-top:-2px;padding-bottom:3px;pointer-events:none}',
      '.row.active .row-note{color:#49494c}',
      '.info-block{list-style:none;margin:8px 10px 10px;color:#b6b6ba;font-size:12px;display:flex;flex-direction:column;gap:5px}',
      '.info-line{display:flex;align-items:center;gap:7px;font-weight:600;color:#ededed}',
      '.status-dot{width:8px;height:8px;border-radius:50%;background:#6f7a8a;display:inline-block;flex:0 0 auto}',
      '.status-dot.ok{background:#7bd88f}',
      '.status-dot.warn{background:#e0b341}',
      '.status-dot.err{background:#ff7b72}',
      '.muted{color:#b6b6ba;font-size:12px}',
      '.error{color:#ff8a80;font-size:12px}',
      '.small{font-size:11px}',
      '.list{display:flex;flex-direction:column;margin:2px 0 8px;border-bottom:1px solid #424245}',
      '.list-row{display:flex;align-items:center;justify-content:space-between;gap:8px;padding:7px 10px;border-top:1px solid #424245}',
      '.list-row:first-child{border-top:0}',
      '.list-main{min-width:0;flex:1}',
      '.list-title{font-size:13px;font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}',
      '.list-sub{font-size:11px;color:#b6b6ba;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}',
      '.list-side{display:flex;align-items:center;gap:6px;flex:0 0 auto}',
      '.mini{background:transparent;border:1px solid #66666b;color:#e8e8e8;border-radius:0;font:inherit;font-size:11px;font-weight:600;padding:3px 9px;cursor:pointer}',
      '.mini:hover,.mini.active{background:#f2f2f2;color:#161617;border-color:#f2f2f2}',
      '.status-pill{font-size:10px;font-weight:600;padding:2px 7px;background:#333336;color:#d0d0d4;white-space:nowrap}',
      '.status-pill.ok{background:rgba(123,216,143,.16);color:#7bd88f}',
      '.status-pill.warn{background:rgba(224,179,65,.16);color:#e0b341}',
      '.status-pill.err{background:rgba(255,123,114,.16);color:#ff7b72}',
      '.table-wrap{max-height:200px;overflow:auto;margin:2px 0 8px;border-bottom:1px solid #424245}',
      ':is(.ping-table,.history-table){width:100%;border-collapse:collapse;font-size:12px}',
      ':is(.ping-table,.history-table) th{position:sticky;top:0;background:#252527;color:#b6b6ba;font-weight:600;text-align:left;padding:6px 10px;font-size:10.5px;text-transform:uppercase;letter-spacing:.08em;border-bottom:1px solid #555558}',
      ':is(.ping-table,.history-table) td{padding:6px 10px;border-bottom:1px solid #3a3a3d}',
      ':is(.ping-table,.history-table) tr:hover td{background:#2d2d30}',
      '.ping-cell{font-variant-numeric:tabular-nums;font-weight:600}',
      '.ping-cell.good{color:#7bd88f}',
      '.ping-cell.mid{color:#e0b341}',
      '.ping-cell.bad{color:#ff7b72}',
      '.mem-grid{list-style:none;display:grid;grid-template-columns:1fr 1fr;margin:4px 0 8px;border-top:1px solid #424245}',
      '.mem{display:flex;justify-content:space-between;align-items:baseline;gap:8px;padding:7px 10px;border-bottom:1px solid #424245}',
      '.mem:nth-child(odd){border-right:1px solid #424245}',
      '.mem span{font-size:10.5px;color:#b6b6ba;text-transform:uppercase;letter-spacing:.08em}',
      '.mem b{font-size:13px;font-weight:600;font-variant-numeric:tabular-nums}',
      '#sessionHistory{margin-top:14px;border-top:1px solid #555558}',
      '#sessionHistory summary{cursor:pointer;list-style:none;display:flex;justify-content:space-between;align-items:center;min-height:40px;padding:5px 10px;border-bottom:1px solid #424245;font-weight:600;font-size:14px;color:#ededed}',
      '#sessionHistory summary::-webkit-details-marker{display:none}',
      '#sessionHistory summary::after{content:"›";color:#bdbdc0;font-size:21px;line-height:1;transform:rotate(0deg)}',
      '#sessionHistory[open] summary::after{transform:rotate(90deg)}',
      '#sessionHistory summary:hover:not(.active){background:#2b2b2e}',
      '#sessionHistory summary.active{background:#f2f2f2;color:#161617;border-color:transparent}',
      '#sessionHistory summary.active::after{color:#49494c}',
      '#historyStatus{margin:8px 10px}',
      '#historyTable{font-variant-numeric:tabular-nums}',
      '.foot{flex:0 0 auto;padding:10px clamp(14px,5vw,38px) 16px;background:#252527}',
      '.desc{margin:0 0 10px;color:#c8c8cc;font-size:13px;line-height:1.35;min-height:18px}',
      '.foot-bar{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:8px 14px;border-top:1px solid #555558;padding-top:10px}',
      '.keys{display:flex;flex-wrap:wrap;align-items:center;gap:5px 16px;color:#c8c8cc;font-size:12px;min-width:0;flex:1 1 300px}',
      '.keys span{display:inline-flex;align-items:center;gap:4px;white-space:nowrap}',
      'kbd{display:inline-block;min-width:23px;padding:1px 5px;border:1px solid #737378;color:#f1f1f1;font:600 11px "Segoe UI",sans-serif;text-align:center;line-height:1.35}',
      '.actions{display:flex;gap:8px;flex:0 0 auto;margin-left:auto}',
      '.btn{background:transparent;border:1px solid #66666b;color:#e8e8e8;border-radius:0;padding:6px 11px;font:inherit;font-size:12px;font-weight:600;cursor:pointer}',
      '.btn:hover{background:#333336;border-color:#8a8a8f}',
      '.btn.primary{background:#f2f2f2;border-color:#f2f2f2;color:#161617}',
      '.btn.primary:hover{background:#fff;border-color:#fff}',
      '.btn:disabled{opacity:.45;cursor:default}',
      '.btn.active{background:#f2f2f2;border-color:#f2f2f2;color:#161617;outline:2px solid #8fc7ff;outline-offset:2px}',
      '.btn.primary.active{background:#161617;border-color:#f2f2f2;color:#f2f2f2}',
      '.btn.active:hover{background:#fff;color:#161617;border-color:#fff}',
      '.btn.primary.active:hover{background:#161617;border-color:#f2f2f2;color:#f2f2f2}',
      '.panel :focus-visible,.panel .pad-focus{outline:2px solid #8fc7ff;outline-offset:2px}',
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

  // Bind only our own template text and attributes. Translations are never
  // parsed as markup and user data (such as console names) stays untouched.
  var panelBindings = [];
  var visibleBindings = [];
  var panelLanguage = '';
  function applyTranslations(bindings) {
    bindings.forEach(function (apply) { apply(); });
  }

  function syncVisibleLanguage() {
    var lang = ui.language();
    if (host.lang === lang) return;
    host.lang = lang;
    applyTranslations(visibleBindings);
    if (state.hudVisible) renderHud();
  }

  function buildTemplate() {
    var wrap = document.createElement('div');
    wrap.className = 'wrap';
    wrap.innerHTML = [
      '<div class="pill" id="pill" title="{{open}}"><span class="pill-dot"></span><span>The Box · F9</span></div>',

      '<div class="panel hidden" id="panel" role="dialog" aria-modal="true" aria-labelledby="panelTitle">',
      '  <div class="head">',
      '    <div class="eyebrow">The Box</div>',
      '    <h1 class="title" id="panelTitle">{{options}}</h1>',
      '    <button class="close" type="button" id="closeBtn" title="{{close}}" aria-label="{{close}}">✕</button>',
      '  </div>',
      '  <div class="tabs" id="tabs" role="tablist" aria-label="{{options}}">',
      '    <button class="tab active" type="button" role="tab" id="streamTab" data-tab="stream" data-desc="descSectionGeneral" aria-selected="true" aria-controls="panel-stream">{{general}}</button>',
      '    <button class="tab native-only" type="button" role="tab" id="videoTab" data-tab="video" data-desc="descSectionVideo" aria-selected="false" aria-controls="panel-video" tabindex="-1">{{video}}</button>',
      '    <button class="tab" type="button" role="tab" id="regionsTab" data-tab="regions" data-desc="descSectionRed" aria-selected="false" aria-controls="panel-regions" tabindex="-1">{{network}}</button>',
      '    <button class="tab" type="button" role="tab" id="controllerTab" data-tab="controller" data-desc="descSectionController" aria-selected="false" aria-controls="panel-controller" tabindex="-1">{{controller}}</button>',
      '    <button class="tab" type="button" role="tab" id="remoteTab" data-tab="remote" data-desc="descSectionRemote" aria-selected="false" aria-controls="panel-remote" tabindex="-1">{{remotePlay}}</button>',
      '    <button class="tab" type="button" role="tab" id="perfTab" data-tab="perf" data-desc="descSectionPerf" aria-selected="false" aria-controls="panel-perf" tabindex="-1">{{performance}}</button>',
      '  </div>',
      '  <div class="body">',

      '    <section class="tab-panel" id="panel-stream" data-panel="stream" role="tabpanel" aria-labelledby="streamTab">',
      '      <ol class="options">',
      '        <li class="row" data-desc="descPortal">',
      '          <label class="row-label" for="modeSel">{{portal}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="modeSelVal"></span>',
      '              <select id="modeSel" class="row-native">',
      '                <option value="play_xbox">{{modern}}</option>',
      '                <option value="classic_better_xcloud">xbox.com/play + Better xCloud</option>',
      '              </select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descLanguage">',
      '          <label class="row-label" for="uiLang">{{appLanguage}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="uiLangVal"></span>',
      '              <select id="uiLang" class="row-native">',
      '                <option value="auto">{{system}}</option>',
      '                <option value="es">Español</option>',
      '                <option value="en">English</option>',
      '                <option value="pt-BR">Português (Brasil)</option>',
      '              </select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row row-text" data-desc="descLocale">',
      '          <label class="row-label" for="localeInput">{{locale}}</label>',
      '          <span class="row-value text"><span class="val-wrap"><input id="localeInput" class="row-input" type="text" placeholder="es-ES" spellcheck="false" autocomplete="off"></span></span>',
      '        </li>',
      '        <li class="row" data-desc="descFullscreen">',
      '          <label class="row-label" for="startFullscreen">{{fullscreen}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="startFullscreenVal"></span><input id="startFullscreen" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="group-head">Better xCloud</li>',
      '        <li class="info-block">',
      '          <div class="info-line"><span class="status-dot" id="bxDot"></span><span id="bxStatusText">{{checking}}</span></div>',
      '          <div class="muted" id="engineNote"></div>',
      '        </li>',
      '        <li class="row row-action bx-only" data-desc="descBxOpen">',
      '          <span class="row-label">{{bxSettings}}</span>',
      '          <span class="row-value action"><button type="button" class="row-btn" id="bxOpen" aria-label="{{bxSettings}}" title="{{bxSettings}}">›</button></span>',
      '        </li>',
      '        <li class="row" data-desc="descAutoBx">',
      '          <label class="row-label" for="autoBx">{{autoBx}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="autoBxVal"></span><input id="autoBx" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row row-action" data-desc="descBxUpdate">',
      '          <span class="row-label">{{update}}</span>',
      '          <span class="row-value action"><button type="button" class="row-btn" id="bxUpdateBtn" aria-label="{{update}}" title="{{update}}">›</button></span>',
      '        </li>',
      '      </ol>',
      '    </section>',

      '    <section class="tab-panel native-only hidden" id="panel-video" data-panel="video" role="tabpanel" aria-labelledby="videoTab">',
      '      <ol class="options">',
      '        <li class="row" data-desc="descRes">',
      '          <label class="row-label" for="resSel">{{resolution}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="resSelVal"></span>',
      '              <select id="resSel" class="row-native">',
      '                <option value="auto">Auto</option>',
      '                <option value="p720">720p</option>',
      '                <option value="p1080">1080p</option>',
      '                <option value="p1080_hq">1080p HQ</option>',
      '              </select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descCodec">',
      '          <label class="row-label" for="codecSel">{{codec}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="codecSelVal"></span>',
      '              <select id="codecSel" class="row-native">',
      '                <option value="default">{{default}}</option>',
      '                <option value="high">{{high}}</option>',
      '                <option value="low">{{low}}</option>',
      '              </select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descBitrate">',
      '          <label class="row-label" for="bitrateRange">{{maxRate}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="bitrateVal">0 kbps</span><input id="bitrateRange" type="range" min="0" max="25000" step="1" value="0" class="row-range"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '          <div class="row-note" id="bitrateHint">{{rateHint}}</div>',
      '        </li>',
      '        <li class="row" data-desc="descIpv6">',
      '          <label class="row-label" for="ipv6Chk">{{ipv6}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="ipv6ChkVal"></span><input id="ipv6Chk" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '      </ol>',
      '    </section>',

      '    <section class="tab-panel hidden" id="panel-regions" data-panel="regions" role="tabpanel" aria-labelledby="regionsTab">',
      '      <ol class="options">',
      '        <li class="row" data-desc="descBypass">',
      '          <label class="row-label" for="bypassSel">{{bypass}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="bypassSelVal"></span>',
      '              <select id="bypassSel" class="row-native">',
      '                <option value="off">{{off}}</option>',
      '                <option value="us">{{us}}</option>',
      '                <option value="br">{{br}}</option>',
      '                <option value="jp">{{jp}}</option>',
      '                <option value="kr">{{kr}}</option>',
      '                <option value="pl">{{pl}}</option>',
      '                <option value="custom">{{custom}}</option>',
      '              </select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row row-text hidden" id="bypassIpWrap" data-desc="descBypassIp">',
      '          <label class="row-label" for="bypassIp">{{customIp}}</label>',
      '          <span class="row-value text"><span class="val-wrap"><input id="bypassIp" type="text" class="row-input" placeholder="143.244.47.65" spellcheck="false" autocomplete="off"></span></span>',
      '        </li>',
      '        <li class="row native-only" data-desc="descRegion">',
      '          <label class="row-label" for="regionSel">{{azure}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="regionSelVal"></span><select id="regionSel" class="row-native"></select></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row row-action" data-desc="descPing">',
      '          <span class="row-label">{{ping}}</span>',
      '          <span class="row-value action"><button type="button" class="row-btn" id="pingBtn" aria-label="{{ping}}" title="{{ping}}">›</button></span>',
      '        </li>',
      '        <li class="row row-action native-only" data-desc="descFast">',
      '          <span class="row-label">{{fast}}</span>',
      '          <span class="row-value action"><button type="button" class="row-btn" id="fastBtn" aria-label="{{fast}}" title="{{fast}}">›</button></span>',
      '        </li>',
      '      </ol>',
      '      <div class="group-head outside">{{latency}}</div>',
      '      <div class="table-wrap" data-desc="descUseRegion"><table class="ping-table">',
      '        <thead><tr><th>{{region}}</th><th>Ping</th><th>{{action}}</th></tr></thead>',
      '        <tbody id="pingBody"></tbody>',
      '      </table></div>',
      '      <div class="group-head outside">{{discovered}}</div>',
      '      <div id="discoveredList" class="list" data-desc="descUseRegion"><div class="muted">{{empty}}</div></div>',
      '    </section>',

      '    <section class="tab-panel hidden" id="panel-controller" data-panel="controller" role="tabpanel" aria-labelledby="controllerTab">',
      '      <ol class="options">',
      '        <li class="row" data-desc="descVib">',
      '          <label class="row-label" for="vibChk">{{rumble}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="vibChkVal"></span><input id="vibChk" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row native-only" data-desc="descMkb">',
      '          <label class="row-label" for="mkbSel">{{mkb}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="mkbSelVal"></span>',
      '              <select id="mkbSel" class="row-native">',
      '                <option value="default">{{default}}</option>',
      '                <option value="on">{{on}}</option>',
      '                <option value="off">{{disabled}}</option>',
      '              </select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="info-block" data-desc="descGuide">',
      '          <div class="muted small">{{guide}}</div>',
      '          <div class="info-line"><span id="padInfo"></span></div>',
      '        </li>',
      '      </ol>',
      '    </section>',

      '    <section class="tab-panel hidden" id="panel-remote" data-panel="remote" role="tabpanel" aria-labelledby="remoteTab">',
      '      <ol class="options">',
      '        <li class="row row-action" data-desc="descScan">',
      '          <span class="row-label">{{scan}}</span>',
      '          <span class="row-value action"><button type="button" class="row-btn" id="scanBtn" aria-label="{{scan}}" title="{{scan}}">›</button></span>',
      '        </li>',
      '      </ol>',
      '      <div id="consolesList" class="list" data-desc="descConnect"><div class="muted">{{scanHint}}</div></div>',
      '      <div class="muted bx-only">{{rpHint}}</div>',
      '      <ol class="options native-only">',
      '        <li class="group-head">{{rpVideo}}</li>',
      '        <li class="row" data-desc="descRpRes">',
      '          <label class="row-label" for="rpResSel">{{resolution}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="rpResSelVal"></span>',
      '              <select id="rpResSel" class="row-native">',
      '                <option value="auto">Auto</option>',
      '                <option value="p720">720p</option>',
      '                <option value="p1080">1080p</option>',
      '                <option value="p1080_hq">1080p HQ</option>',
      '              </select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descRpIpv6">',
      '          <label class="row-label" for="rpIpv6Chk">{{rpIpv6}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="rpIpv6ChkVal"></span><input id="rpIpv6Chk" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descRpCodec">',
      '          <label class="row-label" for="rpCodec">{{codec}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="rpCodecVal"></span>',
      '              <select id="rpCodec" class="row-native"><option value="">{{inherit}}</option><option value="default">{{default}}</option><option value="high">{{high}}</option><option value="low">{{low}}</option></select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descRpBitrate">',
      '          <label class="row-label" for="rpBitrate">{{rpRate}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><input id="rpBitrate" type="number" class="row-input" min="0" max="25000" placeholder="{{inherit}}"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '      </ol>',
      '    </section>',

      '    <section class="tab-panel hidden" id="panel-perf" data-panel="perf" role="tabpanel" aria-labelledby="perfTab">',
      '      <ol class="options">',
      '        <li class="row" data-desc="descPriority">',
      '          <label class="row-label" for="prioSel">{{priority}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="prioSelVal"></span>',
      '              <select id="prioSel" class="row-native">',
      '                <option value="normal">Normal</option>',
      '                <option value="above_normal">{{above}}</option>',
      '                <option value="high">{{top}}</option>',
      '              </select>',
      '            </span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descSleep">',
      '          <label class="row-label" for="sleepChk">{{sleep}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="sleepChkVal"></span><input id="sleepChk" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descTelemetry">',
      '          <label class="row-label" for="teleChk">{{tracking}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="teleChkVal"></span><input id="teleChk" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descLowLat">',
      '          <label class="row-label" for="lowLatChk">{{gpu}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="lowLatChkVal"></span><input id="lowLatChk" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row" data-desc="descHud">',
      '          <label class="row-label" for="hudChk">{{hud}}</label>',
      '          <span class="row-value">',
      '            <button type="button" class="arrow" data-step="-1" tabindex="-1" aria-hidden="true">‹</button>',
      '            <span class="val-wrap"><span class="val-text" id="hudChkVal"></span><input id="hudChk" type="checkbox" class="row-native"></span>',
      '            <button type="button" class="arrow" data-step="1" tabindex="-1" aria-hidden="true">›</button>',
      '          </span>',
      '        </li>',
      '        <li class="row row-action" data-desc="descDiag">',
      '          <span class="row-label">{{diagnostics}}</span>',
      '          <span class="row-value action"><button type="button" class="row-btn" id="diagBtn" aria-label="{{diagnostics}}" title="{{diagnostics}}">›</button></span>',
      '        </li>',
      '        <li class="info-block"><div class="info-line"><span id="decoderInfo"></span></div></li>',
      '        <li class="group-head">{{memory}}</li>',
      '        <li class="mem-grid">',
      '          <div class="mem"><span>Total</span><b id="memTotal">—</b></div>',
      '          <div class="mem"><span>The Box</span><b id="memApp">—</b></div>',
      '          <div class="mem"><span>WebView2</span><b id="memWeb">—</b></div>',
      '          <div class="mem"><span>{{processes}}</span><b id="memProc">—</b></div>',
      '        </li>',
      '        <li class="row row-action" data-desc="descMemRefresh">',
      '          <span class="row-label">{{refresh}}</span>',
      '          <span class="row-value action"><button type="button" class="row-btn" id="memRefreshBtn" aria-label="{{refresh}}" title="{{refresh}}">›</button></span>',
      '        </li>',
      '        <li class="row row-action" data-desc="descMemTrim">',
      '          <span class="row-label">{{trim}}</span>',
      '          <span class="row-value action"><button type="button" class="row-btn" id="memTrimBtn" aria-label="{{trim}}" title="{{trim}}">›</button></span>',
      '        </li>',
      '      </ol>',
      '      <details id="sessionHistory" data-desc="descHistory">',
      '        <summary>{{sessionHistory}}</summary>',
      '        <p class="muted" id="historyStatus"></p>',
      '        <div class="table-wrap hidden" id="historyTable"><table class="history-table">',
      '          <thead><tr><th scope="col">{{sampleTime}}</th><th scope="col">RTT (ms)</th><th scope="col">{{jitter}} (ms)</th><th scope="col">{{loss}} (%)</th></tr></thead>',
      '          <tbody id="historyBody"></tbody>',
      '        </table></div>',
      '      </details>',
      '    </section>',

      '  </div>',
      '  <footer class="foot">',
      '    <p class="desc" id="panelDesc"></p>',
      '    <div class="foot-bar">',
      '      <div class="keys" id="keyHints">',
      '        <span><kbd>↑ ↓</kbd> {{keySelect}}</span>',
      '        <span><kbd>← →</kbd> {{keyAdjust}}</span>',
      '        <span><kbd>Esc</kbd> {{keyBack}}</span>',
      '        <span><kbd>{{padLabel}}</kbd> {{padKeys}}</span>',
      '        <span><kbd>{{mouseLabel}}</kbd> {{mouseClick}}</span>',
      '      </div>',
      '      <div class="actions"><button class="btn" type="button" id="resetBtn" data-desc="descReset">{{reset}}</button><button class="btn primary" type="button" id="saveBtn" data-desc="descSave">{{save}}</button></div>',
      '    </div>',
      '  </footer>',
      '</div>',

      '<div class="hud hidden" id="hud">',
      '  <div class="hud-row"><span title="{{fpsTitle}}">{{fps}}</span><b id="hudFps">—</b></div>',
      '  <div class="hud-row"><span>{{rate}}</span><b id="hudBitrate">—</b></div>',
      '  <div class="hud-row"><span>RTT</span><b id="hudRtt">—</b></div>',
      '  <div class="hud-row"><span>{{packetsLost}}</span><b id="hudLoss">—</b></div>',
      '  <div class="hud-row"><span>{{resolution}}</span><b id="hudRes">—</b></div>',
      '</div>',

      '<div class="toasts" id="toasts"></div>'
    ].join('\n');
    var panel = wrap.querySelector('#panel');
    function bind(node, property) {
      var original = node[property];
      if (!original || original.indexOf('{{') === -1) return;
      var bindings = panel.contains(node) ? panelBindings : visibleBindings;
      bindings.push(function () {
        node[property] = original.replace(/{{(\w+)}}/g, function (_, key) { return translate(key); });
      });
    }
    var walker = document.createTreeWalker(wrap, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) bind(walker.currentNode, 'nodeValue');
    wrap.querySelectorAll('[title], [placeholder], [aria-label]').forEach(function (node) {
      bind(node, 'title');
      bind(node, 'placeholder');
      var aria = node.getAttribute('aria-label');
      if (aria && aria.indexOf('{{') !== -1) {
        var bindings = panel.contains(node) ? panelBindings : visibleBindings;
        bindings.push(function () {
          node.setAttribute('aria-label', aria.replace(/{{(\w+)}}/g, function (_, key) { return translate(key); }));
        });
      }
    });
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
        if (e.target) updateRowDisplay(e.target);
        if (e.target && e.target.id === 'hudChk') return;
        panelDirty = true;
      };
      panel.addEventListener('input', markPanelDirty);
      panel.addEventListener('change', markPanelDirty);
      panel.addEventListener('click', function (e) {
        var target = e.target;
        if (!target || !target.closest) return;
        var arrow = target.closest('.arrow');
        if (arrow) {
          var row = arrow.closest('.row');
          if (!row) return;
          syncActiveFromElement(row);
          var control = rowControl(row);
          if (control) stepControl(control, parseInt(arrow.getAttribute('data-step'), 10) || 0);
          return;
        }
        var item = target.closest(NAV_ITEM_SELECTOR);
        if (item) syncActiveFromElement(item);
      });
      panel.addEventListener('focusin', function (e) {
        var target = e.target;
        if (!target || !target.closest) return;
        var tab = target.closest('.tab');
        if (tab && panel.contains(tab)) {
          updateDescription(tab);
          return;
        }
        var item = target.closest(NAV_ITEM_SELECTOR);
        if (item && panel.contains(item)) {
          var items = selectableItems();
          var index = items.indexOf(item);
          if (index >= 0) {
            activeIndex = index;
            syncActiveItem(false);
          } else {
            updateDescription(item);
          }
        }
      });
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
    getEl('sessionHistory').addEventListener('toggle', renderHistory);
    getEl('bxOpen').addEventListener('click', openBetterSettings);
    getEl('resetBtn').addEventListener('click', function () {
      if (!window.confirm(translate('confirm'))) return;
      applyDraft(clone(window.__THE_BOX_DEFAULTS__));
    });

    var pingBtn = getEl('pingBtn');
    if (pingBtn) {
      pingBtn.addEventListener('click', function () {
        ipc({ cmd: 'ping_regions' });
        toast('info', translate('measuring'));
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
        toast('info', translate('trimming'));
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
        toast('info', translate('downloading'));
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
    auto.textContent = translate('automatic');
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

      wire();
      syncVisibleLanguage();
      setHud(!!state.cfg.show_stats_hud, false);
      getEl('pill').classList.toggle('streaming', state.streamActive);
      flushBuffer();
      flushToasts();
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
