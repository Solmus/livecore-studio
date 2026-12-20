/*
 * Livecore Studio V1.2 — shim `window.livecoreAPI` sobre a API global do Tauri.
 * ---------------------------------------------------------------------------
 * Carregado no <head> do index.html ANTES do script inline da UI. Expõe o mesmo
 * contrato assíncrono que o `preload.js` do Electron expunha, mas conversando com
 * os comandos Rust (`invoke`) e eventos (`listen`) do Tauri.
 *
 * Importante: nenhuma chamada daqui cria AudioContext/AudioWorklet/MediaRecorder
 * ou compõe quadros. O canvas é usado apenas para a pré-visualização da webcam na
 * UI (imagens JPEG vindas da captura V4L2 nativa em Rust, ou um placeholder quando
 * não há câmera acessível); o motor de saída compõe a cena em Rust.
 */
(function () {
  'use strict';
  var T = window.__TAURI__ || {};
  var invoke = T.core && T.core.invoke;
  var listen = T.event && T.event.listen;
  if (typeof invoke !== 'function') {
    console.error('[livecore-shim] window.__TAURI__.core.invoke indisponível — a UI não falará com o motor nativo.');
    return;
  }

  var L = { engine: [], frame: [], helperEvent: [], helperExit: [], preview: [], audio: [], ready: [] };
  var displaysCache = [];
  var camsCache = [];
  var camInfoCache = new Map();
  var engineListenersAttached = false;

  function safeCall(fn, arg) {
    try { fn(arg); } catch (e) { console.error('[livecore-shim] listener:', e); }
  }

  function attachEngineEvents() {
    if (engineListenersAttached || typeof listen !== 'function') return;
    engineListenersAttached = true;
    listen('engine-event', function (e) { L.engine.forEach(function (cb) { safeCall(cb, e.payload); }); }).catch(function () {});
    listen('capture-helper-event', function (e) { L.helperEvent.forEach(function (cb) { safeCall(cb, e.payload || {}); }); }).catch(function () {});
    listen('capture-helper-exit', function (e) { L.helperExit.forEach(function (cb) { safeCall(cb, e.payload || {}); }); }).catch(function () {});
    listen('preview-state', function (e) { L.preview.forEach(function (cb) { safeCall(cb, e.payload); }); }).catch(function () {});
    listen('audio-levels', function (e) { L.audio.forEach(function (cb) { safeCall(cb, e.payload); }); }).catch(function () {});
    listen('backend-ready', function (e) { L.ready.forEach(function (cb) { safeCall(cb, e.payload); }); }).catch(function () {});
    listen('capture-frame-meta', function (e) { onFrameMeta(e.payload || {}); }).catch(function () {});
  }

  /* ----------------------- pré-visualização de captura (pull) ----------------------- */

  var pendingMeta = new Map();     // stream -> último meta ainda não puxado
  var inFlight = new Set();        // streams com invoke em andamento
  var frameStats = { meta: 0, pulled: 0, delivered: 0, coalesced: 0, errors: 0, lastAt: 0 };

  function onFrameMeta(meta) {
    if (!meta || !meta.stream) return;
    var stream = String(meta.stream);
    frameStats.meta++;
    if (pendingMeta.has(stream)) frameStats.coalesced++;
    pendingMeta.set(stream, meta);
    drainFrame(stream);
  }

  function drainFrame(stream) {
    if (inFlight.has(stream)) return;
    var meta = pendingMeta.get(stream);
    if (!meta) return;
    pendingMeta.delete(stream);
    inFlight.add(stream);
    frameStats.pulled++;
    invoke('capture_frame', { stream: stream }).then(function (buf) {
      inFlight.delete(stream);
      var bytes = null;
      try {
        if (buf instanceof ArrayBuffer) bytes = new Uint8Array(buf);
        else if (ArrayBuffer.isView(buf)) bytes = new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
        else if (Array.isArray(buf)) bytes = Uint8Array.from(buf);
        else if (buf && typeof buf === 'object' && buf.length != null) bytes = Uint8Array.from(buf);
      } catch (_) {}
      if (bytes && bytes.length) {
        frameStats.delivered++;
        frameStats.lastAt = performance.now();
        var evt = {
          stream: stream,
          sourceId: String(meta.sourceId || stream),
          generation: Number(meta.generation) || 0,
          seq: Number(meta.seq) || 0,
          width: Number(meta.width) || 0,
          height: Number(meta.height) || 0,
          format: String(meta.format || 'image/jpeg'),
          handle: String(meta.handle || ''),
          ts: Number(meta.ts) || 0,
          data: bytes
        };
        L.frame.forEach(function (cb) { safeCall(cb, evt); });
      }
      // Se chegou um meta mais novo enquanto puxávamos, busca agora (coalescência natural).
      if (pendingMeta.has(stream)) drainFrame(stream);
    }).catch(function () {
      inFlight.delete(stream);
      frameStats.errors++;
      if (pendingMeta.has(stream)) setTimeout(function () { drainFrame(stream); }, 120);
    });
  }

  /* ------------------------------- utilidades ------------------------------- */

  function refreshDisplays() {
    return invoke('capture_displays').then(function (list) {
      if (Array.isArray(list)) displaysCache = list;
      return displaysCache;
    }).catch(function () { return displaysCache; });
  }

  function camNodeFor(dev) {
    var id = String((dev && dev.id) || '');
    if (/^\/dev\/video\d+$/.test(id)) return id;
    var m = /^\/dev\/(video\d+)$/.exec(id);
    return m ? '/dev/' + m[1] : '';
  }

  function refreshCams() {
    return invoke('hardware_detect', { kind: 'cam' }).then(function (list) {
      if (Array.isArray(list)) {
        camsCache = list;
        camInfoCache.clear();
        list.forEach(function (c) {
          var id = String(c.id || '');
          var node = camNodeFor(c);
          var name = String(c.label || id).replace(/\s*\(video\d+\)\s*$/, '');
          var info = { id: node || id, node: node, name: name, active: true, driver: 'v4l2', label: c.label || name, vendor: c.vendor || '' };
          camInfoCache.set(id, info);
          if (node) camInfoCache.set(node, info);
          var m = /^\/dev\/(video\d+)$/.exec(id);
          if (m) camInfoCache.set(m[1], info);
        });
      }
      return camsCache;
    }).catch(function () { return camsCache; });
  }

  function getCamInfo(devId) {
    var id = String(devId || '');
    if (!id) return null;
    var m = /^\/dev\/(video\d+)$/.exec(id);
    var direct = camInfoCache.get(id) || (m && camInfoCache.get(m[1]));
    if (direct) return direct;
    // O index.html pode ter substituído o id pelo deviceId opaco do WebKit: casa pelo rótulo.
    for (var i = 0; i < camsCache.length; i++) {
      var c = camsCache[i];
      var node = camNodeFor(c);
      if (!node) continue;
      var label = String(c.label || '').replace(/\s*\(video\d+\)\s*$/, '');
      if (label && (id === label || id.indexOf(label) >= 0 || label.indexOf(id) >= 0)) {
        return { id: node, node: node, name: label, active: true, driver: 'v4l2', label: String(c.label || label) };
      }
    }
    return null;
  }

  /* --------------------------- envio padrão de eventos --------------------------- */

  function callListeners(key, cb) {
    if (typeof cb !== 'function') return function () {};
    L[key].push(cb);
    return function () {
      var i = L[key].indexOf(cb);
      if (i >= 0) L[key].splice(i, 1);
    };
  }

  /* --------------------------------- API pública -------------------------------- */

  var api = {
    /* Captura / hardware */
    detectHardware: function (kind) {
      if (kind === 'cam') return refreshCams().then(function (l) { return l.slice(); });
      return invoke('hardware_detect', { kind: String(kind || '') }).catch(function () { return []; });
    },
    getCamInfo: getCamInfo,
    // Stream de prévia da webcam (canvas alimentado por JPEGs do V4L2 nativo).
    // Usado diretamente pela UI porque o WebKitGTK restaura o getUserMedia nativo.
    createWebcamStream: function (device) {
      var id = '';
      if (typeof device === 'string') id = device;
      else if (device && typeof device === 'object') id = String(device.deviceId || device.id || '');
      var node = /^\/dev\/video\d+$/.test(id) ? id : resolveWebcamNode({ video: { deviceId: { exact: id } } });
      if (!node) return null;
      return makeWebcamStream(node);
    },
    getCaptureSources: function () { return refreshCams().then(function (l) { return l.slice(); }); },
    getCaptureHelperSources: function (opts) { return invoke('capture_helper_sources', { opts: opts || {} }); },
    acquireCaptureSource: function (payload) { return invoke('capture_helper_acquire', { payload: payload || {} }); },
    releaseCaptureSource: function (payload) { return invoke('capture_helper_release', { payload: payload || {} }); },
    stopCapturePreview: function () { return invoke('capture_helper_preview_stop'); },
    getCaptureHelperStatus: function () { return invoke('capture_helper_status'); },
    onCaptureFrame: function (cb) { return callListeners('frame', cb); },
    onCaptureHelperExit: function (cb) { return callListeners('helperExit', cb); },
    onCaptureHelperEvent: function (cb) { return callListeners('helperEvent', cb); },
    getDisplays: function () { return displaysCache.slice(); },

    /* Presets / sistema */
    savePresetsToDisk: function (store) { return invoke('presets_save', { store: store || {} }); },
    exportPresetDialog: function (opts) { return invoke('dialog_export_preset', { opts: opts || {} }); },
    importPresetDialog: function (opts) { return invoke('dialog_import_preset', { opts: opts || {} }); },
    pickDir: function (opts) { return invoke('dialog_pick_dir', { opts: opts || {} }); },
    openExternal: function (url) { return invoke('shell_open_external', { url: String(url || '') }); },
    openDir: function (opts) { return invoke('shell_open_dir', { opts: opts || {} }); },
    quitApp: function () { return invoke('app_quit'); },
    projectScene: function () { return invoke('peek_open', { mode: 'project' }); },
    openPeekWindow: function (mode) { return invoke('peek_open', { mode: mode || 'floating' }); },
    closePeekWindow: function () { return invoke('peek_close'); },

    /* Aplicativo / configurações */
    appInfo: function () { return invoke('app_info'); },
    captureDebug: false,
    loadSettings: function () { return invoke('settings_load'); },
    saveSettings: function (patch) { return invoke('settings_save', { patch: patch || {} }); },

    /* Motor nativo (Rust + FFmpeg) */
    setDisplayCaptureSource: function (sourceId) { return Promise.resolve({ ok: true, sourceId: sourceId || '' }); },
    engineStart: function (kind, opts) {
      var payload = Object.assign({}, opts || {});
      return invoke('engine_start', { kind: String(kind || ''), opts: payload });
    },
    engineStop: function (kind) { return invoke('engine_stop', { kind: String(kind || '') }); },
    enginePause: function (kind, paused) { return invoke('engine_pause', { kind: String(kind || ''), paused: Boolean(paused) }); },
    engineUpdateScene: function (scene) { return invoke('engine_update_scene', { scene: scene || {} }); },
    engineStatus: function () { return invoke('engine_status'); },
    engineChunk: function () { /* o MediaRecorder não existe mais no V1.2 */ },
    audioUpdate: function (cfg) { return invoke('audio_update', { cfg: cfg || {} }); },
    audioDevices: function () { return invoke('audio_devices'); },
    diagLog: function (tag, msg) { return invoke('diag_log', { tag: String(tag || 'ui'), msg: String(msg || '') }).catch(function () {}); },
    desktopAudioStart: function () { return Promise.resolve({ ok: true, native: true }); },
    desktopAudioStop: function () { return Promise.resolve({ ok: true, native: true }); },
    desktopAudioMonitor: function () { return Promise.resolve({ ok: true, source: '@DEFAULT_MONITOR@' }); },

    onEngineEvent: function (cb) { return callListeners('engine', cb); },
    onPreviewState: function (cb) { return callListeners('preview', cb); },
    onAudioLevels: function (cb) { return callListeners('audio', cb); },
    onBackendReady: function (cb) { return callListeners('ready', cb); },
    sendPreviewFrame: function () { /* projeção será feita por janela nativa em fase posterior */ },

    /* Diagnóstico (não faz parte do preload original) */
    _frameStats: function () { return Object.assign({}, frameStats); },
    _refreshDisplays: refreshDisplays
  };

  window.livecoreAPI = api;
  attachEngineEvents();
  refreshDisplays();
  refreshCams();

  /* --------------------- compatibilidade de mídia do WebView --------------------- */

  function bytesFromInvoke(buf) {
    try {
      if (buf instanceof ArrayBuffer) return new Uint8Array(buf);
      if (ArrayBuffer.isView(buf)) return new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
      if (Array.isArray(buf)) return Uint8Array.from(buf);
      if (buf && typeof buf === 'object' && buf.length != null) return Uint8Array.from(buf);
    } catch (_) {}
    return null;
  }

  function constraintDeviceId(constraints) {
    var v = constraints && constraints.video;
    if (!v || typeof v !== 'object') return '';
    var d = v.deviceId;
    if (!d) return '';
    if (typeof d === 'string') return d;
    return String(d.exact || d.ideal || '');
  }

  // Resolve a câmera pedida (nó /dev/videoN, id WebRTC ou rótulo) para o nó V4L2.
  function resolveWebcamNode(constraints) {
    var id = constraintDeviceId(constraints);
    if (/^\/dev\/video\d+$/.test(id)) return id;
    if (id) {
      var info = getCamInfo(id);
      if (info && info.node) return info.node;
      var norm = String(id).toLowerCase();
      for (var i = 0; i < camsCache.length; i++) {
        var c = camsCache[i];
        var node = camNodeFor(c);
        var label = String(c.label || '').toLowerCase();
        if (node && (label === norm || label.indexOf(norm) >= 0 || norm.indexOf(label) >= 0)) return node;
      }
    }
    if (camsCache.length) {
      var first = camNodeFor(camsCache[0]);
      if (first) return first;
    }
    return '';
  }

  // Stream real da webcam para a UI: busca JPEGs do backend nativo em ~8 fps e
  // desenha no canvas; o MediaStream do canvas alimenta <video> e o palco.
  function makeWebcamStream(node) {
    if (!node) return null;
    try {
      var c = document.createElement('canvas');
      c.width = 480; c.height = 270;
      var ctx = c.getContext('2d');
      if (!ctx || typeof c.captureStream !== 'function') return null;
      ctx.fillStyle = '#0b0d10'; ctx.fillRect(0, 0, c.width, c.height);
      ctx.fillStyle = '#9ca3af'; ctx.font = '16px sans-serif'; ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
      ctx.fillText('Abrindo câmera...', c.width / 2, c.height / 2);

      var stream = c.captureStream(8);
      var track = stream.getVideoTracks()[0];
      var stopped = false;
      var inFlight = false;
      var timer = null;
      var lastUrl = null;
      var frames = 0;
      var startedAt = Date.now();

      function stop() {
        stopped = true;
        if (timer) { clearTimeout(timer); timer = null; }
        if (lastUrl) { try { URL.revokeObjectURL(lastUrl); } catch (_) {} lastUrl = null; }
      }
      if (track) {
        track.addEventListener('ended', stop);
        var origStop = track.stop ? track.stop.bind(track) : null;
        try {
          track.stop = function () { stop(); if (origStop) { try { origStop(); } catch (_) {} } };
        } catch (_) {}
        var origSettings = typeof track.getSettings === 'function' ? track.getSettings.bind(track) : null;
        try {
          track.getSettings = function () {
            var s = origSettings ? origSettings() : {};
            s.width = c.width; s.height = c.height; s.frameRate = 8; s.deviceId = node;
            return s;
          };
        } catch (_) {}
      }
      function drawMessage(msg) {
        try {
          ctx.fillStyle = '#0b0d10'; ctx.fillRect(0, 0, c.width, c.height);
          ctx.fillStyle = '#9ca3af'; ctx.font = '14px sans-serif'; ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
          ctx.fillText(msg, c.width / 2, c.height / 2);
        } catch (_) {}
      }
      function schedule(ms) {
        if (stopped) return;
        if (track && track.readyState && track.readyState !== 'live') { stop(); return; }
        var wait = ms == null ? 115 : ms;
        if (document.hidden && wait < 400) wait = 400; // janela oculta: ~2 fps
        timer = setTimeout(tick, wait);
      }
      function tick() {
        timer = null;
        if (stopped) return;
        if (track && track.readyState && track.readyState !== 'live') { stop(); return; }
        if (inFlight) { schedule(60); return; }
        inFlight = true;
        invoke('webcam_preview_frame', { device: node }).then(function (buf) {
          inFlight = false;
          if (stopped) return;
          var bytes = bytesFromInvoke(buf);
          if (!bytes || !bytes.length) {
            if (frames === 0 && Date.now() - startedAt > 2500) drawMessage('Sem imagem da câmera (ocupada ou desconectada)');
            schedule(frames === 0 ? 160 : 115);
            return;
          }
          var url = URL.createObjectURL(new Blob([bytes], { type: 'image/jpeg' }));
          var img = new Image();
          img.onload = function () {
            if (stopped) { try { URL.revokeObjectURL(url); } catch (_) {} return; }
            if (lastUrl) { try { URL.revokeObjectURL(lastUrl); } catch (_) {} }
            lastUrl = url;
            var w = img.naturalWidth || c.width;
            var h = img.naturalHeight || c.height;
            if (c.width !== w || c.height !== h) { c.width = w; c.height = h; }
            try { ctx.drawImage(img, 0, 0, w, h); } catch (_) {}
            frames++;
            schedule(115);
          };
          img.onerror = function () { try { URL.revokeObjectURL(url); } catch (_) {} schedule(160); };
          img.src = url;
        }).catch(function () {
          inFlight = false;
          if (stopped) return;
          if (frames === 0 && Date.now() - startedAt > 2500) drawMessage('Sem imagem da câmera (ocupada ou desconectada)');
          schedule(180);
        });
      }
      tick();
      return stream;
    } catch (_) {
      return null;
    }
  }

  // Fallback quando não há câmera V4L2 acessível: stream placeholder em canvas.
  function makePlaceholderStream() {
    try {
      var c = document.createElement('canvas');
      c.width = 1280; c.height = 720;
      var ctx = c.getContext('2d');
      ctx.fillStyle = '#0b0d10'; ctx.fillRect(0, 0, 1280, 720);
      ctx.strokeStyle = '#8b5cf6'; ctx.lineWidth = 6; ctx.strokeRect(14, 14, 1252, 692);
      ctx.fillStyle = '#e5e7eb'; ctx.font = '700 44px sans-serif'; ctx.textAlign = 'center'; ctx.textBaseline = 'middle';
      ctx.fillText('Webcam — captura nativa V4L2 (motor Rust)', 640, 340);
      ctx.fillStyle = '#9ca3af'; ctx.font = '400 26px sans-serif';
      ctx.fillText('O preview real aparece na gravação/transmissão', 640, 400);
      if (typeof c.captureStream === 'function') {
        var stream = c.captureStream(1);
        try {
          var tr = stream.getVideoTracks()[0];
          if (tr && typeof tr.getSettings === 'function') {
            tr.getSettings = function () { return { width: 1280, height: 720, frameRate: 1, deviceId: 'livecore-native-v4l2' }; };
          }
        } catch (_) {}
        return stream;
      }
    } catch (_) {}
    return null;
  }

  function installMediaCompat() {
    if (!navigator.mediaDevices) {
      try { Object.defineProperty(navigator, 'mediaDevices', { value: {}, configurable: true }); } catch (_) { return; }
    }
    var md = navigator.mediaDevices;
    try { Object.defineProperty(navigator, 'mediaDevices', { value: md, configurable: true }); } catch (_) {}
    try {
      md.getUserMedia = function (constraints) {
        var wantsVideo = constraints && constraints.video;
        if (wantsVideo) {
          // V1.2: preview real da webcam via V4L2 nativo (Rust) quando disponível.
          var node = resolveWebcamNode(constraints);
          if (node) {
            var live = makeWebcamStream(node);
            if (live) return Promise.resolve(live);
          }
          var st = makePlaceholderStream();
          if (st) return Promise.resolve(st);
        }
        var err = new Error('Captura de mídia no WebView está desativada no V1.2 (use o motor nativo).');
        err.name = 'NotAllowedError';
        return Promise.reject(err);
      };
    } catch (e) {
      try { invoke('diag_log', { tag: 'shim', msg: 'media compat catch: ' + (e && e.name) + ': ' + (e && e.message) }); } catch (_) {}
    }
    if (typeof md.enumerateDevices !== 'function') {
      try { md.enumerateDevices = function () { return Promise.resolve([]); }; } catch (_) {}
    }
    if (typeof md.addEventListener !== 'function') {
      try { md.addEventListener = function () {}; } catch (_) {}
    }
  }
  installMediaCompat();
})();
