/*
 * Livecore Studio V1.2 — ponte de controle do motor nativo (executa no WebView).
 * ---------------------------------------------------------------------------
 * Substitui o `livecore-engine.js` do V1.1 SEM compor quadros nem processar áudio aqui:
 *  - serializa a cena ativa (itens, fontes de captura, assets e mixer) e envia ao Rust;
 *  - inicia/para/pausa sessões `record` e `live` (o Rust compõe em 60 fps CFR e alimenta o
 *    FFmpeg com vídeo RGBA + áudio PCM nativo);
 *  - atualiza botões, VUs e avisos a partir dos eventos do backend.
 *
 * Nada de Canvas de saída, MediaRecorder, AudioContext ou AudioWorklet.
 */
(function () {
  'use strict';

  const api = window.livecoreAPI;
  const H = window.__livecore;

  const FAKE_KEY = 'live_9842_solmus_secret_key';
  const PLATFORM_INGEST = {
    'YouTube': 'rtmp://a.rtmp.youtube.com/live2',
    'TikTok': 'rtmp://push.tiktok.com/live/',
    'Restream': 'rtmp://live.restream.io/live',
    'Meta/Instagram': 'rtmps://live-api-s.facebook.com:443/rtmp/',
    'Facebook': 'rtmps://live-api-s.facebook.com:443/rtmp/',
    'Discord': '',
    'RTMP Personalizado': ''
  };
  const PLATFORMS = ['YouTube', 'TikTok', 'Restream', 'Meta/Instagram', 'Facebook', 'Discord', 'RTMP Personalizado'];
  const STUDIO_URLS = {
    'YouTube': 'https://studio.youtube.com/',
    'TikTok': 'https://www.tiktok.com/live',
    'Restream': 'https://app.restream.io/',
    'Meta/Instagram': 'https://www.facebook.com/live/producer',
    'Facebook': 'https://www.facebook.com/live/producer'
  };
  const OUTPUT_FPS = 60;
  const RECORD_DEFAULTS = {
    fps: 60, encoder: 'auto', codec: 'hevc', quality: 20, gopSeconds: 2,
    audioKbps: 160, scale: 'native', nvencPreset: 'p5', x264Preset: 'veryfast'
  };
  const RECORD_SCALES = ['native', '1920x1080', '1280x720', '854x480', '640x360'];
  const RECORD_ENCODERS = ['auto', 'nvenc', 'vaapi', 'x264'];
  const RECORD_CODECS = ['hevc', 'h264'];
  const RECORD_NVENC_PRESETS = ['p1', 'p2', 'p3', 'p4', 'p5', 'p6', 'p7'];
  const RECORD_X264_PRESETS = ['ultrafast', 'superfast', 'veryfast', 'faster', 'fast', 'medium', 'slow'];

  function normalizeRecordSettings(raw) {
    const d = Object.assign({}, RECORD_DEFAULTS, raw || {});
    const num = (v, lo, hi, def) => {
      const n = Number(v);
      if (!Number.isFinite(n)) return def;
      return Math.max(lo, Math.min(hi, Math.round(n)));
    };
    const pick = (v, list, def) => (list.indexOf(String(v)) >= 0 ? String(v) : def);
    return {
      fps: num(d.fps, 10, 60, RECORD_DEFAULTS.fps),
      encoder: pick(d.encoder, RECORD_ENCODERS, RECORD_DEFAULTS.encoder),
      codec: pick(d.codec, RECORD_CODECS, RECORD_DEFAULTS.codec),
      quality: num(d.quality, 0, 51, RECORD_DEFAULTS.quality),
      gopSeconds: num(d.gopSeconds, 1, 10, RECORD_DEFAULTS.gopSeconds),
      audioKbps: num(d.audioKbps, 64, 320, RECORD_DEFAULTS.audioKbps),
      scale: pick(d.scale, RECORD_SCALES, RECORD_DEFAULTS.scale),
      nvencPreset: pick(d.nvencPreset, RECORD_NVENC_PRESETS, RECORD_DEFAULTS.nvencPreset),
      x264Preset: pick(d.x264Preset, RECORD_X264_PRESETS, RECORD_DEFAULTS.x264Preset)
    };
  }

  function getRecordSettings() {
    H.state.recordSettings = normalizeRecordSettings(H.state.recordSettings);
    return Object.assign({}, H.state.recordSettings);
  }

  function saveRecordSettings(patch, recordingsDir) {
    const next = normalizeRecordSettings(Object.assign({}, getRecordSettings(), patch || {}));
    H.state.recordSettings = next;
    if (typeof recordingsDir === 'string' && recordingsDir.trim()) H.state.recordingsDir = recordingsDir.trim();
    if (api) {
      try { api.saveSettings({ recordSettings: next, recordingsDir: H.state.recordingsDir }).catch(() => {}); } catch (_) {}
    }
    return Object.assign({}, next);
  }

  async function openRecordFolder() {
    const dir = H.state.recordingsDir || '~/Vídeos/Livecore';
    if (api && api.openDir) {
      try {
        const res = await api.openDir({ dir });
        if (res && res.ok === false) H.showToast('Não foi possível abrir o local: ' + (res.error || dir), true);
        else H.showToast(`Abrindo local de gravação: ${dir}`);
        return res;
      } catch (err) {
        H.showToast('Não foi possível abrir o local: ' + ((err && err.message) || err), true);
        return { ok: false, error: String((err && err.message) || err) };
      }
    }
    H.showToast(`Local de gravação: ${dir}`);
    return { ok: true, path: dir };
  }

  async function pickRecordFolder() {
    if (!api || !api.pickDir) return null;
    try {
      const res = await api.pickDir({ defaultDir: H.state.recordingsDir || '~' });
      if (res && res.ok && res.path) return String(res.path);
      return null;
    } catch (_) { return null; }
  }

  const E = {
    appInfo: null,
    ffmpeg: '',
    live: false, liveStarting: false, liveStopping: false, livePaused: false,
    liveStats: null, liveUrl: null, liveKey: null, liveLastConnectedAt: 0,
    recording: false, recStarting: false, recordingPaused: false,
    recordPath: null, recordStartedAt: 0, lastRecordResult: null, lastLiveResult: null,
    e2eSceneActive: false,
    lastSceneSig: '', lastScene: null, lastSceneAt: 0,
    windowFocused: true, idleTick: 0, lastIdleTickAt: 0,
    assets: new Map(),           // chave item.id|mediaUrl -> dataURL (para itens imagem/vídeo via blob)
    assetTried: new Map(),
    assetRev: 0,
    vuLevels: new Map(), vuRaw: { mic: 0, desk: 0, master: 0 }, lastVuAt: 0,
    audioDevices: null, syntheticAudio: false,
    tickTimer: null, syncInFlight: false, sceneDirty: true,
    toasted: new Set(),
    captureDebug: false,
    audioInfo: { output: 'default' }
  };

  if (window.livecoreAPI && window.livecoreAPI.captureDebug) E.captureDebug = true;

  function clamp(v, min, max) { return Math.max(min, Math.min(max, v)); }
  function sleep(ms) { return new Promise((r) => setTimeout(r, ms)); }
  function escAttr(s) {
    return String(s == null ? '' : s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  }
  function toastOnce(key, msg) {
    if (E.toasted.has(key)) return;
    E.toasted.add(key);
    try { H.showToast(msg, true); } catch (_) {}
    setTimeout(() => E.toasted.delete(key), 8000);
  }

  /* ======================================================================== */
  /* Serialização da cena para o compositor nativo                            */
  /* ======================================================================== */

  function assetCacheKey(item) { return String(item.id || '') + '|' + String(item.mediaUrl || ''); }

  function loadBlobAsset(item) {
    // Converte blob: URL (imagem/vídeo adicionado por arquivo) em data URL para o compositor Rust.
    try {
      const key = assetCacheKey(item);
      if (!item || !item.mediaUrl || !String(item.mediaUrl).startsWith('blob:')) return;
      if (E.assets.has(key) || E.assetTried.has(key)) return;
      E.assetTried.set(key, Date.now());
      fetch(item.mediaUrl).then((r) => r.blob()).then((blob) => new Promise((resolve, reject) => {
        const fr = new FileReader();
        fr.onload = () => resolve(String(fr.result || ''));
        fr.onerror = () => reject(fr.error || new Error('FileReader'));
        fr.readAsDataURL(blob);
      })).then((dataUrl) => {
        if (!dataUrl) return;
        E.assets.set(key, dataUrl);
        E.assetRev++;
        E.sceneDirty = true;
      }).catch(() => { E.assetTried.set(key, Date.now() + 15000); });
    } catch (_) {}
  }

  function captureKeyFor(item) {
    if (!item) return '';
    if (item.type !== 'window' && item.type !== 'cam') return '';
    try {
      if (H && typeof H.getLiveStreamBinding === 'function') {
        const b = H.getLiveStreamBinding(item.id);
        if (b && b.kind === 'helper' && b.streamId) return String(b.streamId);
        if (b && b.kind === 'webcam') return 'webcam:' + String(b.deviceId || '');
      }
    } catch (_) {}
    if (item.captureKind === 'webcam' || item.type === 'cam') {
      const devRaw = String(item.captureDeviceId || '');
      if (/^\/dev\/video\d+$/.test(devRaw)) return 'webcam:' + devRaw;
      if (devRaw && api && typeof api.getCamInfo === 'function') {
        const info = api.getCamInfo(devRaw) || api.getCamInfo(item.name || '');
        if (info && info.node) return 'webcam:' + info.node;
      }
      if (item.captureStreamId) return String(item.captureStreamId);
      return '';
    }
    if (item.captureStreamId) return String(item.captureStreamId);
    return '';
  }

  function captureCropFor(item) {
    if (!item || item.type !== 'window') return null;
    const norm = (c) => {
      if (!c) return null;
      const w = Number(c.w);
      const h = Number(c.h);
      if (!(w > 0) || !(h > 0)) return null;
      return { x: Number(c.x) || 0, y: Number(c.y) || 0, w: w, h: h };
    };
    try {
      if (H && typeof H.getLiveStreamBinding === 'function') {
        const b = H.getLiveStreamBinding(item.id);
        if (b && b.kind === 'helper') return norm(b.captureCrop);
      }
    } catch (_) {}
    return norm(item.captureCrop);
  }

  function buildAudioPayload() {
    const chans = Array.isArray(H.state.audioChannels) ? H.state.audioChannels : [];
    const find = (id) => chans.find((c) => c && c.id === id) || null;
    const channels = {};
    ['ch-mic', 'ch-desk', 'ch-master'].forEach((id) => {
      const c = find(id);
      channels[id] = c ? { volume: Number(c.volume) || 0, muted: Boolean(c.muted), mono: Boolean(c.mono), monitor: Boolean(c.monitor) } : null;
    });
    const cfg = (H.getAudioConfig && H.getAudioConfig()) || {};
    const sel = String(cfg.selectedDeviceId || '').trim();
    // Só aceita nomes reais de fonte do PulseAudio/PipeWire (os IDs do WebRTC/WebKit não servem para o parec).
    const known = (E.audioDevices && Array.isArray(E.audioDevices.inputs))
      ? E.audioDevices.inputs.map((d) => String((d && (d.name || d.id)) || '')) : [];
    const micDev = (sel && sel !== 'default' && (known.indexOf(sel) >= 0 || /^(alsa_|bluez_|echo-cancel|virtual|livestream)/i.test(sel))) ? sel : '';
    const deskDev = '@DEFAULT_MONITOR@';
    const monitorOutput = String(cfg.selectedOutputId || 'default').trim() || 'default';
    return {
      mic: { enabled: Boolean(find('ch-mic')), device: micDev },
      desktop: { enabled: Boolean(find('ch-desk')), device: deskDev },
      channels: channels,
      // Monitoramento local (botões "Monitorar" dos canais + trava do Master).
      monitor: {
        master: Boolean(find('ch-master') && find('ch-master').monitor),
        mic: Boolean(find('ch-mic') && find('ch-mic').monitor),
        desk: Boolean(find('ch-desk') && find('ch-desk').monitor),
        output: monitorOutput
      }
    };
  }

  function buildScenePayload() {
    const scene = (H.getActiveScene && H.getActiveScene()) || {};
    const res = scene.resolution || {};
    const w = clamp(parseInt(res.w, 10) || 1920, 160, 3840);
    const h = clamp(parseInt(res.h, 10) || 1080, 120, 2160);
    const itemsOut = [];
    const items = Array.isArray(scene.items) ? scene.items : [];
    for (const it of items) {
      if (!it || it.visible === false) continue;
      if (it.type === 'image' || it.type === 'slides' || it.type === 'video') loadBlobAsset(it);
      const key = assetCacheKey(it);
      const crop = it.crop || {};
      const o = {
        id: String(it.id || ''),
        type: String(it.type || ''),
        name: String(it.name || ''),
        x: Number(it.x) || 0, y: Number(it.y) || 0, w: Number(it.w) || 0, h: Number(it.h) || 0,
        visible: true,
        crop: { top: Number(crop.top) || 0, right: Number(crop.right) || 0, bottom: Number(crop.bottom) || 0, left: Number(crop.left) || 0 },
        mask: String(it.mask || 'none'),
        borderRadius: Number(it.borderRadius) || 0,
        frame: String(it.frame || 'none'),
        bgGradient: String(it.bgGradient || ''),
        textContent: String(it.textContent || ''),
        captureThumb: it.captureThumb ? String(it.captureThumb) : '',
        captureKey: captureKeyFor(it)
      };
      {
        const cropNorm = captureCropFor(it);
        if (cropNorm) o.captureCrop = cropNorm;
      }
      if (it.type === 'text') {
        const ts = (it.textStyle && typeof it.textStyle === 'object') ? it.textStyle : {};
        o.textStyle = {
          fontFamily: String(ts.fontFamily || 'DejaVu Sans'),
          fontSize: Number(ts.fontSize) || Math.max(16, Math.round((Number(it.h) || 80) * 0.36)),
          bold: ts.bold !== false,
          italic: !!ts.italic,
          color: String(ts.color || '#ffffff'),
          outlineEnabled: !!ts.outlineEnabled,
          outlineColor: String(ts.outlineColor || '#000000'),
          outlineWidth: Number(ts.outlineWidth) || 0,
          shadowEnabled: ts.shadowEnabled !== false,
          shadowColor: String(ts.shadowColor || '#000000'),
          shadowBlur: Number(ts.shadowBlur) || 0,
          shadowOffsetX: Number(ts.shadowOffsetX) || 0,
          shadowOffsetY: Number(ts.shadowOffsetY) || 0,
          glowEnabled: !!ts.glowEnabled,
          glowColor: String(ts.glowColor || '#38bdf8'),
          glowBlur: Number(ts.glowBlur) || 0,
          align: String(ts.align || 'center'),
          transform: String(ts.transform || 'none')
        };
      }
      if (Array.isArray(it.waveformPeaks) && it.waveformPeaks.length) {
        o.waveformPeaks = it.waveformPeaks.slice(0, 96).map((v) => Number(v) || 0);
      }
      // Asset de imagem/vídeo: prefere o data URL em cache (blob convertido) ou caminho/URL direto.
      const asset = E.assets.get(key);
      if (asset) o.mediaDataUrl = asset;
      else if (it.mediaUrl && !String(it.mediaUrl).startsWith('blob:')) o.mediaUrl = String(it.mediaUrl);
      itemsOut.push(o);
    }
    return {
      theme: H.state.theme === 'light' ? 'light' : 'dark',
      resolution: { w, h },
      items: itemsOut,
      audio: buildAudioPayload(),
      sentAt: Date.now()
    };
  }

  /// Assinatura leve (sem os data URLs gigantes) para evitar reenvios desnecessários.
  function sceneSignature(scene) {
    try {
      const lite = {
        theme: scene.theme, r: scene.resolution, a: scene.audio, rev: E.assetRev,
        items: scene.items.map((it) => {
          const c = Object.assign({}, it);
          delete c.sentAt;
          if (c.captureThumb) c.thumbLen = c.captureThumb.length;
          delete c.captureThumb;
          if (c.mediaDataUrl) c.mediaLen = c.mediaDataUrl.length;
          delete c.mediaDataUrl;
          return c;
        })
      };
      return JSON.stringify(lite);
    } catch (_) { return String(Date.now()); }
  }

  async function pushSceneNow(force) {
    if (!api || !H) return E.lastScene;
    if (E.e2eSceneActive && E.lastScene) return E.lastScene; // cena injetada pelo piloto automático de testes
    const scene = buildScenePayload();
    const sig = sceneSignature(scene);
    const now = Date.now();
    // Em idle, sincroniza no máximo a cada 700 ms; durante sessões, a cada 250 ms (ou imediatamente se mudou).
    const minGap = (E.live || E.recording) ? 200 : 600;
    if (!force && sig === E.lastSceneSig) return E.lastScene;
    if (!force && now - E.lastSceneAt < minGap) { E.sceneDirty = true; return E.lastScene; }
    E.lastSceneSig = sig;
    E.lastScene = scene;
    E.lastSceneAt = now;
    E.sceneDirty = false;
    try { await api.engineUpdateScene(scene); } catch (_) {}
    return scene;
  }

  /* ======================================================================== */
  /* Medidores de nível (VU) — dados vêm do hub nativo via evento audio-levels  */
  /* ======================================================================== */

  function rmsToNorm(rms) {
    const v = Number(rms) || 0;
    if (v < 1e-5) return 0;
    const db = 20 * Math.log10(Math.max(v, 1e-7));
    return clamp((db + 58) / 52, 0, 1); // -58 dBFS .. -6 dBFS => 0..1
  }

  function channelKind(chId) {
    const id = String(chId || '').toLowerCase();
    if (id === 'ch-mic' || /mic|micro/.test(id)) return 'mic';
    if (id === 'ch-desk' || /desk|sistema|system/.test(id)) return 'desk';
    if (id === 'ch-master' || /master/.test(id)) return 'master';
    return '';
  }

  function updateVuMeters() {
    if (!H || !H.state || !Array.isArray(H.state.audioChannels)) return;
    if (document.hidden) return; // sem pintar VU meters com a janela oculta
    const now = performance.now();
    const active = E.live || E.recording;
    // Ocioso: o VU é só feedback visual. Sem foco (jogo em primeiro plano) cai para ~1 Hz;
    // com foco fica em ~4 fps (sem transition CSS, cada passo é um repaint pequeno).
    const minGap = active ? 60 : ((E.windowFocused ? 240 : 900));
    if (now - E.lastVuAt < minGap) return;
    E.lastVuAt = now;
    const cards = document.querySelectorAll('.audio-channel');
    const anySession = E.live || E.recording;
    for (const card of cards) {
      const chId = card.dataset ? card.dataset.chId : '';
      const ch = H.state.audioChannels.find((c) => c.id === chId);
      const fill = card.querySelector('.vu-fill');
      if (!ch || !fill) continue;
      const kind = channelKind(chId);
      const micAct = (E.vuRaw.mic > 0.0005) && !E.livePaused;
      const deskAct = (E.vuRaw.desk > 0.0005) && !E.livePaused;
      const active = kind && !ch.muted;
      const meter = card.querySelector('.vu-meter');
      if (meter) {
        const vis = active ? 'visible' : 'hidden';
        if (meter.style.visibility !== vis) meter.style.visibility = vis;
      }
      let target = 0;
      if (active) {
        if (kind === 'mic') target = rmsToNorm(E.vuRaw.mic);
        else if (kind === 'desk') target = rmsToNorm(E.vuRaw.desk);
        else if (kind === 'master') target = rmsToNorm(E.vuRaw.master);
      }
      const prev = E.vuLevels.get(ch.id) || 0;
      const level = active ? (target > prev ? target : prev * 0.80) : 0;
      E.vuLevels.set(ch.id, level);
      const pct = active ? Math.max(0, Math.min(100, Math.round(level * 100))) : 0;
      const h = pct + '%';
      if (fill.style.height !== h) fill.style.height = h;
    }
    // Sem sessão ativa e sem fonte real: decai os medidores.
  }

  /* ======================================================================== */
  /* Interface (botões / status)                                              */
  /* ======================================================================== */

  function updateLiveUi(mode) {
    const btn = document.getElementById('toggleLiveBtn');
    const endBtn = document.getElementById('endLiveBtn');
    const goBtn = document.getElementById('goToLiveUrlBtn');
    const on = mode !== 'idle';
    if (btn) {
      const t = btn.querySelector('.btn-text');
      if (t) t.textContent = mode === 'idle' ? 'Iniciar Live' : (mode === 'paused' ? 'Retomar Live' : 'Pausar Live');
      btn.classList.toggle('live-active', on);
    }
    if (endBtn) endBtn.style.display = on ? 'inline-flex' : 'none';
    if (goBtn) goBtn.style.display = on ? 'inline-flex' : 'none';
  }

  function updateRecUi(mode) {
    const btn = document.getElementById('toggleRecBtn');
    const stopBtn = document.getElementById('stopRecBtn');
    const badge = document.getElementById('recBadge');
    if (!btn) return;
    const t = btn.querySelector('.btn-text');
    if (mode === 'idle') {
      if (t) t.textContent = 'Gravar';
      btn.classList.remove('active');
      if (stopBtn) stopBtn.style.display = 'none';
      if (badge) badge.style.display = 'none';
    } else {
      if (t) t.textContent = mode === 'paused' ? 'Retomar Gravação' : 'Pausar Gravação';
      btn.classList.add('active');
      if (stopBtn) stopBtn.style.display = 'inline-flex';
      if (badge) badge.style.display = 'inline-flex';
    }
  }

  function updateRecTimer() {
    const rt = document.getElementById('recStatusText');
    if (!rt) return;
    if (!E.recording) { rt.textContent = 'REC 00:00'; return; }
    if (E.recordingPaused) { rt.textContent = 'REC PAUSADO'; return; }
    const secs = Math.max(0, Math.floor((Date.now() - E.recordStartedAt) / 1000));
    const mm = String(Math.floor(secs / 60)).padStart(2, '0');
    const ss = String(secs % 60).padStart(2, '0');
    rt.textContent = 'REC ' + mm + ':' + ss;
  }

  /* ======================================================================== */
  /* Transmissão ao vivo                                                      */
  /* ======================================================================== */

  function resolveLiveUrl() {
    const st = H.state;
    const baseIn = String(st.rtmpUrl || '').trim();
    const platform = String(st.platform || 'RTMP Personalizado');
    const defBase = PLATFORM_INGEST[platform] || '';
    const usingDefault = !baseIn && !!defBase;
    const base = baseIn || defBase;
    let key = String(st.streamKey || '').trim();
    if (!key || key === FAKE_KEY) key = '';
    if (!base) return { error: 'Configure o servidor RTMP/RTMPS/SRT e a chave de transmissão.' };
    let url = base;
    if (url.includes('{key}')) {
      if (!key) return { error: 'Informe a chave de transmissão.' };
      url = url.replace(/\{key\}/g, key);
    } else if (key) {
      const norm = url.replace(/\/+$/, '');
      if (!norm.endsWith('/' + key) && !url.includes(key)) url = norm + '/' + key;
    } else if (usingDefault) {
      return { error: 'Informe a chave de transmissão da sua conta.' };
    }
    if (!/^(rtmps?|srt):\/\//i.test(url)) return { error: 'URL inválida. Use rtmp://, rtmps:// ou srt://.' };
    return { url, key };
  }

  function maskUrl(url, key) {
    let u = String(url || '');
    if (key) u = u.split(key).join('••••••');
    return u.replace(/^(rtmps?:\/\/[^/]+\/).+$/i, '$1••••••');
  }

  function saveConnection() {
    if (!api) return;
    try {
      api.saveSettings({
        platform: H.state.platform,
        streamKey: H.state.streamKey,
        rtmpUrl: H.state.rtmpUrl || ''
      }).catch(() => {});
    } catch (_) {}
  }

  function promptLiveConfig(reason) {
    const st = H.state;
    const curPlatform = PLATFORMS.includes(st.platform) ? st.platform : 'RTMP Personalizado';
    const curKey = (st.streamKey && st.streamKey !== FAKE_KEY) ? st.streamKey : '';
    const defPlaceholder = PLATFORM_INGEST[curPlatform] || 'rtmp://servidor/live';
    const options = PLATFORMS.map((p) => `<option ${p === curPlatform ? 'selected' : ''}>${p}</option>`).join('');
    H.openModal('Configurar Transmissão ao Vivo', `
      ${reason ? `<p style="color:#f87171;font-weight:600;margin-bottom:8px;">${escAttr(reason)}</p>` : ''}
      <div class="field-group">
        <label>Plataforma</label>
        <select id="lcPlatSel" class="field-select">${options}</select>
      </div>
      <div class="field-group">
        <label>Servidor RTMP / RTMPS / SRT (vazio = padrão da plataforma)</label>
        <input id="lcUrlInp" type="text" class="field-input" placeholder="${escAttr(defPlaceholder)}" value="${escAttr(st.rtmpUrl || '')}" />
      </div>
      <div class="field-group">
        <label>Chave de Transmissão</label>
        <input id="lcKeyInp" type="password" class="field-input" placeholder="Cole aqui a chave da sua live" value="${escAttr(curKey)}" />
      </div>
      <p class="muted-hint" style="margin-top:6px;line-height:1.5;">
        Ex.: YouTube → servidor <code>rtmp://a.rtmp.youtube.com/live2</code> + chave do YouTube Studio.<br/>
        Para RTMP personalizado você pode informar a URL completa (com a chave) neste campo.
      </p>
    `, [
      { label: 'Cancelar', cls: 'btn', onClick: () => { H.closeModal(); } },
      {
        label: 'Salvar e Iniciar', cls: 'btn accent-btn', onClick: async () => {
          st.platform = (document.getElementById('lcPlatSel') || {}).value || st.platform;
          st.rtmpUrl = ((document.getElementById('lcUrlInp') || {}).value || '').trim();
          st.streamKey = ((document.getElementById('lcKeyInp') || {}).value || '').trim();
          saveConnection();
          H.closeModal();
          E.liveStarting = false;
          await startLive();
        }
      }
    ]);
    setTimeout(() => {
      const sel = document.getElementById('lcPlatSel');
      const urlInp = document.getElementById('lcUrlInp');
      const keyInp = document.getElementById('lcKeyInp');
      if (sel && urlInp) {
        const sync = () => { urlInp.placeholder = PLATFORM_INGEST[sel.value] || 'rtmp://servidor/live'; };
        sel.onchange = sync;
        sync();
      }
      if (keyInp) { try { keyInp.focus(); } catch (_) {} }
    }, 40);
  }

  async function startLive() {
    if (E.live || E.liveStarting) return;
    if (!api) { H.showToast('Transmissão real disponível no aplicativo desktop Livecore Studio.', true); return; }
    const conn = resolveLiveUrl();
    if (conn.error) { promptLiveConfig(conn.error); return; }
    E.liveStarting = true;
    try {
      const scene = await pushSceneNow(true);
      const w = scene.resolution.w, h = scene.resolution.h;
      const bitrateKbps = clamp(parseInt((H.getActiveScene() || {}).bitrate, 10) || 6000, 800, 25000);
      const sceneEnc = String(((H.getActiveScene && H.getActiveScene()) || {}).encoder || '');
      const res = await api.engineStart('live', {
        url: conn.url, fps: OUTPUT_FPS, frameMode: 'CFR', width: w, height: h, bitrateKbps,
        encoder: sceneEnc, platform: H.state.platform, scene: scene
      });
      if (!res || !res.ok) {
        H.showToast('Não foi possível iniciar a live: ' + ((res && res.error) || 'erro desconhecido'), true);
        return;
      }
      E.live = true;
      E.livePaused = false;
      E.liveStopping = false;
      E.liveStats = null;
      E.liveUrl = conn.url;
      E.liveKey = conn.key;
      window.__livecoreExternalStats = true;
      H.state.isLive = true;
      H.state.livePaused = false;
      H.state.bitrateKbps = bitrateKbps;
      updateLiveUi('live');
      H.updateStreamStatusBadge();
      H.showToast(`Transmissão ao vivo iniciada (${H.state.platform}) → ${maskUrl(conn.url, conn.key)}`);
    } catch (err) {
      console.error('[engine] startLive:', err);
      try { await api.engineStop('live'); } catch (_) {}
      H.showToast('Falha ao iniciar a live: ' + ((err && err.message) || err), true);
    } finally {
      E.liveStarting = false;
    }
  }

  async function togglePauseLive() {
    if (!E.live) return;
    const next = !E.livePaused;
    try { await api.enginePause('live', next); } catch (_) {}
    E.livePaused = next;
    H.state.livePaused = next;
    updateLiveUi(next ? 'paused' : 'live');
    H.updateStreamStatusBadge();
    H.showToast(next ? 'Live pausada (quadro congelado e áudio mudo).' : 'Live retomada.');
  }

  async function stopLive(showToast = true) {
    if (!E.live && !E.liveStopping) return;
    E.liveStopping = true;
    E.live = false;
    E.livePaused = false;
    H.state.isLive = false;
    H.state.livePaused = false;
    let res = null;
    try { res = await api.engineStop('live'); } catch (err) { res = { ok: false, error: String(err && err.message || err) }; }
    E.lastLiveResult = res;
    E.liveStopping = false;
    updateLiveUi('idle');
    H.updateStreamStatusBadge();
    if (res && res.ok === false && res.error && !res.alreadyStopped) {
      H.showToast('Transmissão encerrada com erro: ' + res.error, true);
    } else if (res && res.reconnects > 0) {
      if (showToast) H.showToast(`Transmissão encerrada (${res.reconnects} reconexão(ões)).`);
    } else if (showToast) {
      H.showToast('Transmissão encerrada.');
    }
  }

  function handleLiveError(message) {
    if (!E.live && !E.liveStopping) return;
    E.live = false;
    E.livePaused = false;
    E.liveStopping = false;
    H.state.isLive = false;
    H.state.livePaused = false;
    try { api.engineStop('live').catch(() => {}); } catch (_) {}
    updateLiveUi('idle');
    H.updateStreamStatusBadge();
    H.showToast('Transmissão interrompida: ' + message, true);
  }

  /* ======================================================================== */
  /* Gravação local                                                           */
  /* ======================================================================== */

  async function startRecording() {
    if (E.recording || E.recStarting) return;
    if (!api) { H.showToast('Gravação real disponível no aplicativo desktop Livecore Studio.', true); return; }
    E.recStarting = true;
    try {
      const scene = await pushSceneNow(true);
      const w = scene.resolution.w, h = scene.resolution.h;
      const bitrateKbps = clamp(parseInt((H.getActiveScene() || {}).bitrate, 10) || 6000, 800, 25000);
      const rec = getRecordSettings();
      let outW = 0, outH = 0;
      if (rec.scale !== 'native') {
        const m = /^(\d+)x(\d+)$/.exec(rec.scale);
        if (m) {
          const sw = Number(m[1]) & ~1, sh = Number(m[2]) & ~1;
          if (sw >= 160 && sh >= 120 && (sw !== w || sh !== h)) { outW = sw; outH = sh; }
        }
      }
      const res = await api.engineStart('record', {
        dir: H.state.recordingsDir, fps: rec.fps, frameMode: 'CFR', width: w, height: h, bitrateKbps,
        encoder: rec.encoder, codec: rec.codec, crf: rec.quality, gopSeconds: rec.gopSeconds,
        audioKbps: rec.audioKbps, preset: rec.nvencPreset, x264Preset: rec.x264Preset,
        scaleW: outW, scaleH: outH, scene: scene
      });
      if (!res || !res.ok) {
        H.showToast('Não foi possível iniciar a gravação: ' + ((res && res.error) || 'erro desconhecido'), true);
        return;
      }
      E.recording = true;
      E.recordingPaused = false;
      E.recordPath = res.path;
      E.recordStartedAt = Date.now();
      H.state.isRecording = true;
      H.state.recPaused = false;
      H.state.recSeconds = 0;
      updateRecUi('recording');
      updateRecTimer();
      const encLabel = String(res.encoder || rec.encoder || '').toUpperCase() + (res.hwaccel ? ' [HW]' : '');
      const dim = (res.outWidth && res.outHeight) ? `${res.outWidth}×${res.outHeight}` : `${w}×${h}`;
      H.showToast(`Gravação iniciada (${encLabel}, ${res.fps || rec.fps} fps, ${dim}): ${res.path}`);
    } catch (err) {
      console.error('[engine] startRecording:', err);
      try { await api.engineStop('record'); } catch (_) {}
      H.showToast('Falha ao iniciar a gravação: ' + ((err && err.message) || err), true);
    } finally {
      E.recStarting = false;
    }
  }

  async function togglePauseRecording() {
    if (!E.recording) return;
    const next = !E.recordingPaused;
    try {
      const res = await api.enginePause('record', next);
      if (res && res.ok === false) { H.showToast('Não foi possível alterar a pausa da gravação.', true); return; }
    } catch (err) {
      H.showToast('Não foi possível alterar a pausa da gravação: ' + (err && err.message || err), true);
      return;
    }
    E.recordingPaused = next;
    H.state.recPaused = next;
    updateRecUi(next ? 'paused' : 'recording');
    updateRecTimer();
    H.showToast(next ? 'Gravação pausada.' : 'Gravação retomada.');
  }

  async function stopRecording() {
    if (!E.recording) return;
    E.recording = false;
    E.recordingPaused = false;
    H.state.isRecording = false;
    H.state.recPaused = false;
    let res = null;
    try { res = await api.engineStop('record'); } catch (err) { res = { ok: false, error: String(err && err.message || err) }; }
    E.lastRecordResult = res;
    updateRecUi('idle');
    const rt = document.getElementById('recStatusText');
    if (rt) rt.textContent = 'REC 00:00';
    if (res && res.ok && res.path) {
      const mb = res.size ? ` (${(res.size / 1048576).toFixed(1)} MB)` : '';
      H.showToast(`Gravação salva em ${res.path}${mb}`);
    } else if (res && res.alreadyStopped) {
      H.showToast('Gravação encerrada.');
    } else {
      H.showToast('Falha ao salvar gravação: ' + ((res && res.error) || 'erro desconhecido'), true);
    }
    E.recordPath = null;
  }

  function handleRecordEngineError(message) {
    if (!E.recording) return;
    E.recording = false;
    E.recordingPaused = false;
    H.state.isRecording = false;
    H.state.recPaused = false;
    try { api.engineStop('record').catch(() => {}); } catch (_) {}
    updateRecUi('idle');
    H.showToast('Gravação interrompida: ' + message, true);
  }

  /* ======================================================================== */
  /* Eventos do backend nativo                                                */
  /* ======================================================================== */

  function handleEngineEvent(evt) {
    if (!evt || !evt.type) return;
    if (evt.type === 'fallback') {
      try { H.showToast(`Encoder de hardware indisponível (${evt.from || 'HW'}); usando ${evt.to || 'libx264'}.`, true); } catch (_) {}
      return;
    }
    if (evt.kind === 'live') {
      if (evt.type === 'stats') {
        E.liveStats = evt;
        if (Number.isFinite(evt.kbps) && evt.kbps > 0) H.state.bitrateKbps = evt.kbps;
        try { H.updateStreamStatusBadge(); } catch (_) {}
        const badge = document.getElementById('liveBadge');
        if (badge) {
          badge.dataset.tip = `AO VIVO • ${evt.fps || 0} fps • ${evt.kbps || 0} kbps • ${evt.speed || 0}x`;
        }
      } else if (evt.type === 'connected') {
        if (E.live || E.liveStopping) {
          const extra = evt.reconnected ? ' (reconectado)' : '';
          H.showToast('Conectado ao servidor de transmissão' + extra + '. Enviando vídeo e áudio...', true);
        }
      } else if (evt.type === 'warning') {
        if (E.live || E.liveStopping) H.showToast(evt.message || 'Aviso do motor de transmissão.', true);
      } else if (evt.type === 'error') {
        handleLiveError(evt.message || 'erro no FFmpeg');
      } else if (evt.type === 'stopped' && E.live && !E.liveStopping) {
        handleLiveError(evt.error || 'sessão encerrada inesperadamente');
      }
    } else if (evt.kind === 'record') {
      if (evt.type === 'stats') {
        E.recordStats = evt;
      } else if (evt.type === 'warning') {
        if (E.recording || E.recStarting) H.showToast(evt.message || 'Aviso do motor de gravação.', true);
      } else if (evt.type === 'error') {
        handleRecordEngineError(evt.message || 'erro no FFmpeg');
      } else if (evt.type === 'stopped' && E.recording) {
        // Encerramento inesperado (o stop normal é tratado em stopRecording).
        handleRecordEngineError(evt.error || 'sessão encerrada inesperadamente');
      }
    }
  }

  function handleAudioLevels(lv) {
    if (!lv) return;
    E.vuRaw.mic = Number(lv.mic) || 0;
    E.vuRaw.desk = Number(lv.desk) || 0;
    E.vuRaw.master = Number(lv.master) || 0;
    if (typeof lv.synthetic === 'boolean') E.syntheticAudio = lv.synthetic;
  }

  /* ======================================================================== */
  /* API pública usada pelo index.html                                        */
  /* ======================================================================== */

  async function captureDesktopSource() {
    // A captura de tela/janela no V1.2 é feita pelo auxiliar nativo (Mutter ScreenCast),
    // não pelo getDisplayMedia do WebView. Mantido apenas para compatibilidade de chamada.
    return null;
  }

  async function reloadAudioConfig() {
    if (!api) return;
    try {
      const scene = buildScenePayload();
      await api.audioUpdate({ mic: scene.audio.mic, desktop: scene.audio.desktop, monitor: scene.audio.monitor });
    } catch (_) {}
    try {
      const devs = await api.audioDevices();
      E.audioDevices = devs;
      E.syntheticAudio = Boolean(devs && devs.synthetic);
    } catch (_) {}
  }

  async function setMonitorOutput(outputId) {
    const cfg = (H.getAudioConfig && H.getAudioConfig()) || {};
    if (outputId !== undefined) cfg.selectedOutputId = String(outputId || 'default');
    E.audioInfo.output = cfg.selectedOutputId || 'default';
    // Reenvia a cena imediatamente: o backend aplica a nova saída no pacat de monitoramento.
    E.lastSceneSig = '';
    try { await pushSceneNow(true); } catch (_) {}
    try {
      const info = getMonitorOutputInfo();
      api.diagLog('audio', `monitor output=${info.output}`);
    } catch (_) {}
    return true;
  }

  function getMonitorOutputInfo() {
    return {
      key: E.audioInfo.output, deviceId: E.audioInfo.output === 'default' ? '' : E.audioInfo.output,
      label: E.audioInfo.output === 'default' ? 'Saída padrão do sistema' : E.audioInfo.output,
      applied: E.audioInfo.output, sinkId: E.audioInfo.output, error: '', pending: false
    };
  }

  /* ======================================================================== */
  /* Inicialização                                                            */
  /* ======================================================================== */

  function hookButtons() {
    const toggleRecBtn = document.getElementById('toggleRecBtn');
    const stopRecBtn = document.getElementById('stopRecBtn');
    const toggleLiveBtn = document.getElementById('toggleLiveBtn');
    const endLiveBtn = document.getElementById('endLiveBtn');
    const goToLiveUrlBtn = document.getElementById('goToLiveUrlBtn');
    if (toggleRecBtn) toggleRecBtn.onclick = async () => { if (!E.recording) await startRecording(); else await togglePauseRecording(); };
    if (stopRecBtn) stopRecBtn.onclick = async () => { await stopRecording(); };
    if (toggleLiveBtn) toggleLiveBtn.onclick = async () => { if (!E.live) await startLive(); else await togglePauseLive(); };
    if (endLiveBtn) endLiveBtn.onclick = async () => { await stopLive(true); };
    if (goToLiveUrlBtn) goToLiveUrlBtn.onclick = () => {
      const url = STUDIO_URLS[H.state.platform];
      if (url) api.openExternal(url);
      else H.showToast('Abra o painel do seu servidor para acompanhar a transmissão.');
    };
  }

  function engineTick() {
    // Ocioso o timer (120 ms) não precisa rodar a cada tick: focado ~4 Hz,
    // sem foco ~2 Hz (jogo em primeiro plano), oculto ~1 Hz. Sessões ativas
    // continuam no tick cheio.
    if (!E.live && !E.recording) {
      const now = performance.now();
      const period = document.hidden ? 1000 : (E.windowFocused ? 250 : 500);
      if (now - (E.lastIdleTickAt || 0) < period) return;
      E.lastIdleTickAt = now;
    }
    try { updateVuMeters(); } catch (_) {}
    try { updateRecTimer(); } catch (_) {}
    try { pushSceneNow(false); } catch (_) {}
  }

  async function initEngine() {
    if (window.__livecoreEngineReady) return;
    window.__livecoreEngineReady = true;
    if (!H) return;
    if (!api) return;

    window.LivecoreEngine = {
      captureDesktopSource,
      saveConnection,
      startLive,
      stopLive,
      startRecording,
      togglePauseRecording,
      stopRecording,
      getRecordSettings,
      saveRecordSettings,
      openRecordFolder,
      pickRecordFolder,
      reloadAudio: reloadAudioConfig,
      setMonitorOutput,
      getMonitorOutputInfo,
      getAudioLevels: () => {
        const out = {};
        for (const ch of (H.state.audioChannels || [])) out[ch.id] = E.vuLevels.get(ch.id) || 0;
        return out;
      },
      getState: () => E,
      pushSceneNow
    };
    window.__livecoreExternalStats = true;

    try {
      const info = await api.appInfo();
      E.appInfo = info;
      if (info && info.ffmpeg) E.ffmpeg = info.ffmpeg;
      if (info && info.captureDebug) { E.captureDebug = true; api.captureDebug = true; }
      if (info && typeof info.syntheticAudio === 'boolean') E.syntheticAudio = info.syntheticAudio;
      try { api.diagLog('ui', `app_info v=${info.version} ffmpeg=${info.ffmpeg} synth=${info.syntheticAudio} previewFps=${info.uiPreviewFps}`); } catch (_) {}
    } catch (_) {}

    try {
      const s = await api.loadSettings();
      if (s && typeof s === 'object') {
        if (s.platform) H.state.platform = s.platform;
        if (typeof s.streamKey === 'string') H.state.streamKey = s.streamKey;
        if (typeof s.rtmpUrl === 'string') H.state.rtmpUrl = s.rtmpUrl;
        if (typeof s.recordingsDir === 'string' && s.recordingsDir.trim()) H.state.recordingsDir = s.recordingsDir.trim();
        if (s.recordSettings && typeof s.recordSettings === 'object') {
          H.state.recordSettings = normalizeRecordSettings(Object.assign({}, H.state.recordSettings || {}, s.recordSettings));
        }
      }
    } catch (_) {}
    H.state.recordSettings = normalizeRecordSettings(H.state.recordSettings);
    try { await api.saveSettings({ recordingsDir: H.state.recordingsDir, recordSettings: H.state.recordSettings }); } catch (_) {}

    try { api.onEngineEvent(handleEngineEvent); } catch (_) {}
    try { api.onAudioLevels(handleAudioLevels); } catch (_) {}
    try { api.onPreviewState(() => {}); } catch (_) {}

    hookButtons();
    updateLiveUi('idle');
    updateRecUi('idle');

    // Sincroniza a cena inicial (abre webcams referenciadas e configura o hub de áudio nativo).
    try { await pushSceneNow(true); } catch (_) {}
    try { await reloadAudioConfig(); } catch (_) {}

    if (E.tickTimer) clearInterval(E.tickTimer);
    E.tickTimer = setInterval(engineTick, 120);

    // Reenvia a cena e retoma VU/timers quando a janela volta ao foco (ex.: usuário voltou de outro app).
    E.windowFocused = document.hasFocus();
    window.addEventListener('focus', () => {
      E.windowFocused = true; E.lastSceneSig = ''; E.lastVuAt = 0; E.lastIdleTickAt = 0;
      try { pushSceneNow(false); } catch (_) {}
    });
    window.addEventListener('blur', () => { E.windowFocused = false; });

    // Piloto automático de testes E2E (só roda quando variáveis LIVECORE_E2E_* estão definidas).
    if (E.appInfo && E.appInfo.e2e && E.appInfo.e2e.enabled) {
      setTimeout(() => { runE2E().catch((err) => { try { api.diagLog('e2e-fatal', String(err && err.stack || err)); } catch (_) {} }); }, 800);
    }
  }

  /* ======================================================================== */
  /* Piloto automático de testes E2E (inerte em uso normal)                    */
  /* ======================================================================== */

  async function runE2E() {
    const cfg = E.appInfo.e2e;
    const log = (tag, msg) => { try { api.diagLog('e2e-' + tag, msg); } catch (_) {} };
    try { api.diagLog('ui', 'piloto E2E ativo: ' + JSON.stringify(cfg)); } catch (_) {}
    log('start', JSON.stringify(cfg));
    if (cfg.outDir) H.state.recordingsDir = cfg.outDir;

    // Monitoramento local via botão "Monitorar" (teste E2E; inerte sem LIVECORE_E2E_MONITOR).
    if (cfg.monitor) {
      const want = String(cfg.monitor).toLowerCase();
      (H.state.audioChannels || []).forEach((c) => {
        if (!c) return;
        if (c.id === 'ch-master') c.monitor = true;
        if (c.id === 'ch-mic') c.monitor = want.indexOf('mic') >= 0;
        if (c.id === 'ch-desk') c.monitor = want.indexOf('desk') >= 0;
      });
      try {
        if (H.getAudioConfig) H.getAudioConfig().selectedOutputId = String(cfg.monitorOutput || 'default');
      } catch (_) {}
      log('monitor', 'canais=' + want + ' saída=' + (cfg.monitorOutput || 'default'));
    }

    let captureStreamId = '';
    let captureClient = '';
    let captureKey = '';
    if (cfg.capture) {
      try {
        const src = await api.getCaptureHelperSources({ preview: true });
        log('helper-sources', JSON.stringify({ ok: src && src.ok, monitors: (src.monitors || []).length, windows: (src.windows || []).length, error: src && src.error }));
        const m = src && src.monitors && src.monitors[0];
        if (m) {
          const connector = String(m.connector || m.id || 'monitor');
          const w = Math.max(1, Number(m.width) || 1920);
          const h = Math.max(1, Number(m.height) || 1080);
          const mx = Number(m.x) || 0, my = Number(m.y) || 0;
          const portalMode = Boolean(src && (src.selectorMode === 'xdg-desktop-portal' || (src.portal && src.portal.available)));
          const target = {
            captureType: portalMode ? 'portal' : 'crop',
            portalTypes: portalMode ? 3 : 0, portalType: portalMode ? 3 : 0,
            useRestoreToken: portalMode,
            x11Id: '', monitorId: connector,
            monitorX: mx, monitorY: my, monitorW: w, monitorH: h,
            x: mx, y: my, width: w, height: h, title: '', name: m.name || ''
          };
          captureClient = 'e2e-' + Date.now().toString(36);
          const acq = await api.acquireCaptureSource({ clientId: captureClient, target, profile: { width: 1920, height: 1080, fps: 0, quality: 80 } });
          log('acquire', JSON.stringify(acq));
          if (acq && acq.ok) {
            captureStreamId = String(acq.streamId || '');
            captureKey = captureStreamId;
          }
        }
      } catch (err) {
        log('capture-error', String(err && err.message || err));
      }
    }

    // Cena de teste: fundo em gradiente, título, waveform e (se houver) captura de tela.
    const W = Number(cfg.width) || 1280, Hh = Number(cfg.height) || 720;
    const sx = W / 1280, sy = Hh / 720;
    const items = [
      { id: 'e2e-bg', type: 'bg', name: 'Fundo', x: 0, y: 0, w: 640, h: 360, visible: true, bgGradient: 'linear-gradient(135deg,#0f172a,#1d4ed8)', mask: 'none', borderRadius: 0, frame: 'none' },
      { id: 'e2e-text', type: 'text', name: 'Título', x: 40 * sx, y: 26 * sy, w: 560 * sx, h: 64 * sy, visible: true, textContent: 'Livecore V1.2 — 60 fps CFR', mask: 'none', borderRadius: 0, frame: 'none' },
      { id: 'e2e-audio', type: 'audio', name: 'Áudio', x: 40 * sx, y: 270 * sy, w: 280 * sx, h: 64 * sy, visible: true, waveformPeaks: [22, 48, 76, 38, 92, 65, 84, 30, 58, 95, 72, 44, 88, 60, 35, 79, 91, 52, 68, 40, 85, 62, 49, 73] }
    ];
    if (captureKey) {
      if (cfg.captureFull) {
        // Teste de esforço realista: captura preenchendo o palco (atrás dos overlays).
        items.splice(1, 0, { id: 'e2e-cap', type: 'window', name: 'Captura de tela', x: 0, y: 0, w: 640, h: 360, visible: true, captureKey: captureKey, mask: 'none', borderRadius: 0, frame: 'none' });
      } else {
        items.push({ id: 'e2e-cap', type: 'window', name: 'Captura de tela', x: 340 * sx, y: 110 * sy, w: 280 * sx, h: 158 * sy, visible: true, captureKey: captureKey, mask: 'none', borderRadius: 14, frame: 'outline' });
      }
    }
    const testScene = { theme: 'dark', resolution: { w: W, h: Hh }, items: items, audio: buildAudioPayload(), sentAt: Date.now() };
    if (cfg.capture || cfg.liveUrl || cfg.monitor) {
      E.e2eSceneActive = true;
      E.lastScene = testScene;
      const upd = await api.engineUpdateScene(testScene);
      log('scene', JSON.stringify(upd));
    }

    if (cfg.monitor) {
      await sleep(Number(cfg.monitorMs) || 1500);
      try { log('monitor-status', JSON.stringify(await api.engineStatus()).slice(0, 1200)); } catch (_) {}
      try { log('monitor-vu', JSON.stringify(E.vuRaw)); } catch (_) {}
    }

    if (cfg.cam) {
      await sleep(Number(cfg.camWait) || 1200);
      try {
        const devs = await api.detectHardware('cam');
        log('cam-devices', JSON.stringify(devs));
        await H.openToolConfigModal('cam');
        log('cam-open', 'ok');
      } catch (e) { log('cam-open-error', String(e && e.stack || e)); }
      await sleep(Number(cfg.camMs) || 3500);
      try {
        const cards = Array.from(document.querySelectorAll('#camPreviewGrid .cam-preview-card')).map((card) => {
          const v = card.querySelector('video');
          const ph = card.querySelector('.cam-preview-placeholder');
          const tr = v && v.srcObject && v.srcObject.getVideoTracks ? v.srcObject.getVideoTracks()[0] : null;
          return { id: card.dataset.camId, ph: ph ? ph.textContent : '', live: card.classList.contains('live'), vw: v ? v.videoWidth : 0, vh: v ? v.videoHeight : 0, ready: v ? v.readyState : -1, paused: v ? v.paused : null, track: tr ? tr.label : '' };
        });
        log('cam-dom', JSON.stringify(cards));
      } catch (e) { log('cam-dom-error', String(e)); }
      if (cfg.camConfirm) {
        try {
          const btns = Array.from(document.querySelectorAll('#modalFooter button'));
          const okBtn = btns.find((b) => /Confirmar/i.test(b.textContent || ''));
          log('cam-confirm', 'btn=' + !!okBtn);
          if (okBtn) okBtn.click();
          await sleep(1800);
          const sc = H.getActiveScene();
          const items = ((sc && sc.items) || []).map((i) => ({
            type: i.type, name: i.name, captureKind: i.captureKind || '', captureDeviceId: i.captureDeviceId || '',
            captureW: i.captureW || 0, captureH: i.captureH || 0, thumbLen: String(i.captureThumb || '').length, streamBound: !!H.getLiveStreamBinding(i.id)
          }));
          const open = document.querySelector('#modalBackdrop') && document.querySelector('#modalBackdrop').classList.contains('open');
          log('cam-confirm-result', JSON.stringify({ modalOpen: !!open, items }));
        } catch (e) { log('cam-confirm-error', String(e && e.stack || e)); }
      }
    }

    if (cfg.recordMs) {
      if (cfg.recordSettings) {
        try {
          const patch = typeof cfg.recordSettings === 'string' ? JSON.parse(cfg.recordSettings) : cfg.recordSettings;
          H.state.recordSettings = normalizeRecordSettings(Object.assign({}, H.state.recordSettings || {}, patch || {}));
          log('record-settings', JSON.stringify(H.state.recordSettings));
        } catch (e) { log('record-settings-error', String(e && e.message || e)); }
      }
      log('record-begin', 'ms=' + cfg.recordMs);
      await startRecording();
      const total = Number(cfg.recordMs);
      if (cfg.pauseMs) {
        await sleep(Math.round(total * 0.4));
        await togglePauseRecording();
        await sleep(Number(cfg.pauseMs));
        await togglePauseRecording();
        await sleep(Math.max(200, total - Math.round(total * 0.4) - Number(cfg.pauseMs)));
      } else {
        await sleep(total);
      }
      await stopRecording();
      log('record-done', JSON.stringify(E.lastRecordResult || {}));
    }

    if (cfg.liveUrl) {
      const runLive = async (url, ms, label) => {
        H.state.platform = 'RTMP Personalizado';
        H.state.rtmpUrl = url;
        H.state.streamKey = '';
        log(label + '-begin', url + ' ms=' + ms);
        await startLive();
        if (!E.live) { log(label + '-not-started', 'startLive não entrou em estado ao vivo'); return; }
        if (cfg.pauseMs) {
          await sleep(Math.round(ms * 0.35));
          await togglePauseLive();
          await sleep(Number(cfg.pauseMs));
          await togglePauseLive();
          await sleep(Math.max(200, ms - Math.round(ms * 0.35) - Number(cfg.pauseMs)));
        } else {
          await sleep(Number(ms));
        }
        await stopLive(false);
        log(label + '-done', JSON.stringify(E.lastLiveResult || {}));
      };
      await runLive(cfg.liveUrl, Number(cfg.liveMs) || 5000, 'live');
      if (cfg.live2Url) {
        await sleep(700);
        await runLive(cfg.live2Url, Number(cfg.live2Ms) || 5000, 'live2');
      }
    }

    try { log('status', JSON.stringify(await api.engineStatus()).slice(0, 4000)); } catch (_) {}
    try { log('framestats', JSON.stringify(api._frameStats())); } catch (_) {}
    try { log('vu', JSON.stringify({ raw: E.vuRaw, levels: Object.fromEntries(E.vuLevels), synthetic: E.syntheticAudio })); } catch (_) {}
    if (captureStreamId) {
      try { await api.releaseCaptureSource({ clientId: captureClient, streamId: captureStreamId }); } catch (_) {}
    }
    log('end', 'ok');
    if (cfg.quit) {
      await sleep(1200);
      try { await api.quitApp(); } catch (_) {}
    }
  }

  if (document.readyState === 'loading') {
    window.addEventListener('DOMContentLoaded', () => setTimeout(initEngine, 0));
  } else {
    setTimeout(initEngine, 0);
  }
})();
