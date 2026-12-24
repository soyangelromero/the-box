// Runs in the Xbox page. No native bridge or privileged extension APIs.
(() => {
  'use strict';
  const key = 'the-box.linux.v1';
  const defaults = {
    portal_mode: 'play_xbox', ui_language: 'auto', site_locale: 'es-ES',
    bypass_country: 'us', custom_bypass_ip: '', preferred_region: 'default',
    stream_resolution: 'p1080_hq', remote_play_resolution: 'p1080',
    stream_locale: 'default', max_video_bitrate_kbps: 0, codec_profile: 'high',
    remote_play_max_video_bitrate_kbps: null, remote_play_codec_profile: null,
    prefer_ipv6: false, remote_play_prefer_ipv6: false, native_mkb_mode: 'default',
    enable_vibration: true, block_telemetry: true, show_stats_hud: false,
    auto_update_bx: false, start_fullscreen: false, process_priority: 'normal',
    prevent_sleep: false, low_latency_flags: false
  };
  const addresses = new Map([
    ['us', '143.244.47.65'], ['br', '169.150.198.66'], ['jp', '138.199.21.239'],
    ['kr', '121.125.60.151'], ['pl', '45.134.212.66']
  ]);
  function normalize(input) {
    const c = { ...defaults };
    for (const field of Object.keys(c)) {
      const v = input?.[field];
      const type = field === 'remote_play_codec_profile' ? 'string' :
        field === 'remote_play_max_video_bitrate_kbps' ? 'number' : typeof c[field];
      if (typeof v === type && String(v).length <= 100) c[field] = v;
    }
    c.portal_mode = 'play_xbox';
    if (!/^[a-z]{2,3}-[a-z]{2}$/i.test(c.site_locale)) c.site_locale = defaults.site_locale;
    return c;
  }
  function address(c) {
    const ip = c.custom_bypass_ip;
    if (c.bypass_country !== 'custom') return addresses.get(c.bypass_country) || null;
    return ip.split('.').length === 4 && ip.split('.').every(n => /^\d{1,3}$/.test(n) && +n <= 255) ? ip : null;
  }
  let cfg = { ...defaults }, regions = [], playing = false;
  try { cfg = normalize(JSON.parse(localStorage.getItem(key))); } catch {}
  const home = () => '/' + cfg.site_locale.toLowerCase();
  if (location.pathname === '/es-es' && home() !== location.pathname && !location.search && !location.hash) {
    location.replace(home());
  }
  window.__THE_BOX_DEFAULTS__ = { ...defaults };
  window.__THE_BOX_CONFIG__ = { ...cfg, bypass_ip: address(cfg) };
  window.__THE_BOX_SYSTEM_LANG__ = /^pt/i.test(navigator.language) ? 'pt-BR' :
    /^es/i.test(navigator.language) ? 'es' : 'en';
  function sync() {
    window.__THE_BOX_ON_HOST__?.({ type: 'state_sync', config: { ...cfg },
      bypass_ip: address(cfg), discovered_regions: regions });
  }
  window.__THE_BOX_LINUX__ = {
    prepare(wrap) {
      for (const name of ['Portal','Fullscreen','AutoBx','BxUpdate','Ping','Fast','Priority',
        'Sleep','LowLat','MemRefresh','MemTrim','Vib']) {
        wrap.querySelector('[data-desc="desc' + name + '"]').classList.add('hidden');
      }
      for (const node of [wrap.querySelector('#bxDot').closest('li'),
        wrap.querySelector('.table-wrap'), wrap.querySelector('.mem-grid')]) {
        node.classList.add('hidden');
        node.previousElementSibling.classList.add('hidden');
      }
    },
    postMessage(json) {
      const msg = JSON.parse(json);
      switch (msg.cmd) {
        case 'stream_state_changed': playing = !!msg.active; return;
        case 'toggle_fullscreen':
          (document.fullscreenElement ? document.exitFullscreen() : document.documentElement.requestFullscreen()).catch(() => {});
          return;
        case 'ready': case 'get_state': break;
        case 'discovered_regions': regions = msg.regions; break;
        case 'update_config': {
          const next = normalize(msg.config);
          const move = next.site_locale !== cfg.site_locale;
          try { localStorage.setItem(key, JSON.stringify(next)); }
          catch {
            const lang = window.__THE_BOX_I18N__.language();
            window.__THE_BOX_ON_HOST__({type: 'toast', level: 'error', message:
              lang === 'es' ? 'No se pudo guardar' : lang === 'pt-BR' ? 'Erro ao salvar' : 'Could not save settings'});
            return;
          }
          cfg = next;
          if (!playing && msg.reload) {
            if (move) location.assign(home());
            else location.reload();
          }
          break;
        }
        default: return;
      }
      queueMicrotask(sync);
    }
  };
})();
