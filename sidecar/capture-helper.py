#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Livecore Studio - auxiliar de captura (GNOME/Wayland e X11)

Captura monitores pelo ScreenCast privado do Mutter usando GStreamer
(pipewiresrc no auxiliar, fora do Chromium/portal), lista monitores e
janelas abertas da sessão e entrega
quadros JPEG por um protocolo binário simples para o processo principal
do Electron.

Protocolo:
  stdin  : linhas JSON (comandos)
  stdout : [uint32 BE tamanho do cabeçalho][cabeçalho JSON][payload binário]
           - respostas/eventos: payload vazio
           - quadros: cabeçalho {type:"frame", stream, width, height, size,...}
                      + bytes JPEG
"""

import sys
import os
import re
import json
import time
import struct
import hashlib
import shutil
import signal
import threading
import subprocess

import gi
gi.require_version('Gio', '2.0')
gi.require_version('GLib', '2.0')
gi.require_version('Gst', '1.0')
gi.require_version('Atspi', '2.0')
from gi.repository import Gio, GLib, Gst, Atspi

Gst.init(None)

SC_NAME = 'org.gnome.Mutter.ScreenCast'
SC_PATH = '/org/gnome/Mutter/ScreenCast'
SC_IFACE = 'org.gnome.Mutter.ScreenCast'
SC_SESSION_IFACE = 'org.gnome.Mutter.ScreenCast.Session'
SC_STREAM_IFACE = 'org.gnome.Mutter.ScreenCast.Stream'

# XDG Desktop Portal ScreenCast (fluxo portado do V1.1: Portal + PipeWire + restore_token)
PORTAL_NAME = 'org.freedesktop.portal.Desktop'
PORTAL_PATH = '/org/freedesktop/portal/desktop'
SCREENCAST_IFACE = 'org.freedesktop.portal.ScreenCast'
REQUEST_IFACE = 'org.freedesktop.portal.Request'
SESSION_IFACE = 'org.freedesktop.portal.Session'

CAPTURE_MONITOR = 1 << 0   # 1
CAPTURE_WINDOW = 1 << 1    # 2
CAPTURE_VIRTUAL = 1 << 2   # 4

CURSOR_HIDDEN = 1 << 0     # 1
CURSOR_EMBEDDED = 1 << 1   # 2
CURSOR_METADATA = 1 << 2   # 4

PERSIST_MODE_PERMANENT = 2
PORTAL_MIN_VERSION_RESTORE = 4
BACKEND = 'portal-pipewire'

PREVIEW_PROFILE = {'width': 640, 'height': 360, 'fps': 4, 'quality': 70}
DEFAULT_CAPTURE_PROFILE = {'width': 1920, 'height': 1080, 'quality': 82}
# Saída de captura/transporte e codificação final em CFR fixo de 60 FPS.
# A captura em si (origem) roda livre, sem limite de FPS.
OUTPUT_FPS = 60

# Diagnóstico de ciclo de vida (logs [LC_CAPTURE] e eventos capture-lifecycle).
# Inativo por padrão; ative com LIVECORE_CAPTURE_DEBUG=1 ao iniciar o Livecore.
CAPTURE_DEBUG = os.environ.get('LIVECORE_CAPTURE_DEBUG') == '1'

GAME_RE = re.compile(
    r'(counter[- ]?strike|\bcs2\b|\bcsgo\b|\bcs:go\b|valorant|minecraft|fortnite|'
    r'grand theft auto|\bgta\b|roblox|dota|league of legends|\blol\b|\bdoom\b|'
    r'witcher|cyberpunk|elden ring|resident evil|god of war|spider[- ]?man|'
    r'steam|epic games|emulador|emulator|retroarch|ryujinx|yuzu|cemu|ppsspp|'
    r'jogo|game\b)',
    re.IGNORECASE
)

# Modo de captura de janelas X11/XWayland:
#   auto (padrão) -> 'crop' (stream do monitor via PipeWire/Mutter + recorte)
#                    sempre que o ScreenCast do Mutter está disponível;
#                    'x11' (ffmpeg x11grab -window_id) só como fallback.
#   crop           -> força 'crop'.
#   x11            -> força o caminho antigo com x11grab (janelas ocluídas etc.).
X11_WINDOW_CAPTURE = (os.environ.get('LIVECORE_X11_WINDOW_CAPTURE') or 'auto').strip().lower()

# ---------------------------------------------------------------------------
# Saída binária / threads
# ---------------------------------------------------------------------------

OUT_LOCK = threading.Lock()
STDOUT = sys.stdout.buffer


def send_message(obj, payload=b''):
    hdr = json.dumps(obj, ensure_ascii=False, separators=(',', ':')).encode('utf-8')
    blob = struct.pack('>I', len(hdr)) + hdr
    if payload:
        blob += payload
    with OUT_LOCK:
        try:
            STDOUT.write(blob)
            STDOUT.flush()
        except (BrokenPipeError, OSError):
            pass


def send_response(req_id, ok=True, **fields):
    msg = {'type': 'response', 'id': req_id, 'ok': bool(ok)}
    msg.update(fields)
    send_message(msg)


def send_event(name, **fields):
    msg = {'type': 'event', 'event': name}
    msg.update(fields)
    send_message(msg)


def send_frame(stream_id, seq, width, height, jpeg, generation=0, source_id='',
               fmt='image/jpeg', handle=''):
    hdr = {
        'type': 'frame',
        'stream': stream_id,
        'source_id': source_id or stream_id,
        'generation': int(generation or 0),
        'seq': seq,
        'width': int(width),
        'height': int(height),
        'format': fmt or 'image/jpeg',
        'handle': str(handle or ''),
        'size': len(jpeg),
        'mime': 'image/jpeg',
        'ts': int(time.time() * 1000)
    }
    send_message(hdr, jpeg)


class LatestFramePump(object):
    """Buffer "latest frame wins" com ticks em relógio monotônico.

    A thread de captura apenas guarda o quadro mais recente (nunca bloqueia).
    A thread de saída consome o último quadro disponível em ticks de rate_fps:
    entradas acima do tick são descartadas sem fila; sem quadro novo o tick
    não reenvia nada (a repetição para 60 FPS acontece no encoder/renderer).
    """
    def __init__(self, source_id, generation, rate_fps, emit, mode='capture'):
        self.source_id = str(source_id or '')
        self.generation = int(generation or 0)
        self.rate_fps = max(1, int(rate_fps or OUTPUT_FPS))
        self.emit = emit
        self.mode = str(mode or 'capture')
        self._lock = threading.Lock()
        self._pending = None
        self._stop = threading.Event()
        self._thread = None
        self._captured = 0
        self._sent = 0
        self._dropped = 0
        self._missed_ticks = 0
        self._sample_at = time.monotonic()
        self._sample_captured = 0
        self._sample_sent = 0
        self._sample_dropped = 0
        self._input_fps = 0.0
        self._send_fps = 0.0
        self._drop_fps = 0.0
        self._diag_ns = time.monotonic_ns()

    def start(self):
        if self._thread is not None:
            return
        self._thread = threading.Thread(
            target=self._run, name='lc-pump-%s' % self.source_id, daemon=True
        )
        self._thread.start()

    def push(self, jpeg, meta):
        with self._lock:
            self._captured += 1
            if self._pending is not None:
                self._dropped += 1
            self._pending = (jpeg, meta)

    def _run(self):
        period_ns = int(round(1000000000.0 / self.rate_fps))
        next_ns = time.monotonic_ns() + period_ns
        while not self._stop.is_set():
            while True:
                rem_ns = next_ns - time.monotonic_ns()
                if rem_ns <= 0:
                    break
                if self._stop.wait(timeout=min(rem_ns / 1e9, 0.25)):
                    return
            if self._stop.is_set():
                break
            frame = None
            with self._lock:
                if self._pending is not None:
                    frame = self._pending
                    self._pending = None
            if frame is not None:
                try:
                    self.emit(frame[0], frame[1])
                    with self._lock:
                        self._sent += 1
                except Exception:
                    pass
            # Grade absoluta monotônica: não acumula drift nem rajadas atrasadas.
            next_ns += period_ns
            now_ns = time.monotonic_ns()
            if next_ns <= now_ns:
                missed = (now_ns - next_ns) // period_ns + 1
                next_ns += missed * period_ns
                with self._lock:
                    self._missed_ticks += missed
            if now_ns - self._diag_ns >= 1000000000:
                self._diag_ns = now_ns
                if CAPTURE_DEBUG:
                    snap = self.snapshot()
                    log('[LC_FPS] ' + json.dumps({
                        'phase': 'capture', 'source_id': self.source_id,
                        'generation': self.generation, 'mode': self.mode,
                        'input_fps': snap['input_fps'],
                        'forwarded_fps': snap['send_fps'],
                        'dropped_fps': snap['drop_fps'],
                        'captured_total': snap['captured'],
                        'sent_total': snap['sent'],
                        'dropped_total': snap['dropped'],
                        'missed_ticks': self._missed_ticks
                    }, ensure_ascii=False, separators=(',', ':')))

    def snapshot(self):
        now = time.monotonic()
        with self._lock:
            dt = now - self._sample_at
            if dt >= 0.05:
                self._input_fps = (self._captured - self._sample_captured) / dt
                self._send_fps = (self._sent - self._sample_sent) / dt
                self._drop_fps = (self._dropped - self._sample_dropped) / dt
                self._sample_at = now
                self._sample_captured = self._captured
                self._sample_sent = self._sent
                self._sample_dropped = self._dropped
            return {
                'mode': self.mode,
                'rate_fps': self.rate_fps,
                'input_fps': round(self._input_fps, 2),
                'send_fps': round(self._send_fps, 2),
                'drop_fps': round(self._drop_fps, 2),
                'captured': self._captured,
                'sent': self._sent,
                'dropped': self._dropped,
                'missed_ticks': self._missed_ticks
            }

    def stop(self, join_timeout=0.7):
        self._stop.set()
        with self._lock:
            self._pending = None
        thread = self._thread
        self._thread = None
        if thread is not None and thread is not threading.current_thread():
            try:
                thread.join(timeout=join_timeout)
            except Exception:
                pass


def lifecycle(state, source_id, generation, width=0, height=0, fmt='', handle='', **extra):
    """Log filtrável e evento de ciclo de vida (ativos com LIVECORE_CAPTURE_DEBUG=1)."""
    if not CAPTURE_DEBUG:
        return
    rec = {
        'source_id': str(source_id or ''),
        'generation': int(generation or 0),
        'width': int(width or 0),
        'height': int(height or 0),
        'dimensions': '%dx%d' % (int(width or 0), int(height or 0)),
        'format': str(fmt or ''),
        'handle': str(handle or ''),
        'state': str(state or '')
    }
    rec.update(extra)
    try:
        log('[LC_CAPTURE] ' + json.dumps(rec, ensure_ascii=False, separators=(',', ':')))
    except Exception:
        pass
    try:
        send_event('capture-lifecycle', **rec)
    except Exception:
        pass


def log(msg):
    try:
        sys.stderr.write('[capture-helper] %s\n' % msg)
        sys.stderr.flush()
    except Exception:
        pass


def clamp(v, lo, hi):
    try:
        v = int(v)
    except Exception:
        v = lo
    return max(lo, min(hi, v))


def even(v):
    v = int(v)
    return max(2, v - (v % 2))


def fit_profile(profile, src_w, src_h):
    src_w = max(1, int(src_w or 1920))
    src_h = max(1, int(src_h or 1080))
    p = profile or {}
    max_w = clamp(p.get('width', DEFAULT_CAPTURE_PROFILE['width']), 160, 3840)
    max_h = clamp(p.get('height', DEFAULT_CAPTURE_PROFILE['height']), 120, 2160)
    max_w = even(max_w)
    max_h = even(max_h)
    ratio = float(src_w) / float(src_h)
    if ratio >= float(max_w) / float(max_h):
        out_w = max_w
        out_h = int(round(max_w / ratio))
    else:
        out_h = max_h
        out_w = int(round(max_h * ratio))
    return {
        'width': even(clamp(out_w, 2, 3840)),
        'height': even(clamp(out_h, 2, 2160)),
        'fps': int(p.get('fps') or 0),  # 0 = captura livre; preview usa PREVIEW_PROFILE
        'quality': clamp(p.get('quality', 82), 1, 100)
    }


def profile_key(profile):
    if not profile:
        return None
    return (int(profile['width']), int(profile['height']), int(profile['fps']), int(profile['quality']))


# ---------------------------------------------------------------------------
# D-Bus / Mutter ScreenCast
# ---------------------------------------------------------------------------

class DBus(object):
    def __init__(self):
        self.conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)

    def call(self, path, iface, method, params=None, timeout=8000):
        return self.conn.call_sync(
            SC_NAME, path, iface, method, params,
            None, Gio.DBusCallFlags.NONE, timeout, None
        )


DBUS = None


def resolve_pw_serial(node_id):
    try:
        raw = subprocess.check_output(['pw-dump'], stderr=subprocess.DEVNULL, timeout=3)
        data = json.loads(raw.decode('utf-8', 'replace'))
        for n in data:
            if n.get('id') == node_id:
                props = (n.get('info') or {}).get('props') or {}
                serial = props.get('object.serial')
                if serial is not None:
                    return str(serial)
    except Exception as exc:
        log('pw-dump falhou para node %s: %s' % (node_id, exc))
    return None


# ---------------------------------------------------------------------------
# XDG Desktop Portal ScreenCast (principal) — restore_token / PipeWire
# ---------------------------------------------------------------------------

PORTAL_PENDING = {}
PORTAL_SUB_ID = [0]
PORTAL_TOKEN_SEQ = [0]
PORTAL = None


def next_portal_token(prefix='lc'):
    PORTAL_TOKEN_SEQ[0] += 1
    return '%s%d' % (prefix, PORTAL_TOKEN_SEQ[0])


def portal_sender():
    name = ''
    try:
        name = DBUS.conn.get_unique_name() or ''
    except Exception:
        pass
    return name.lstrip(':').replace('.', '_')


def portal_request_path(token):
    # Mesmo formato de REQUEST_PATH do OBS:
    # /org/freedesktop/portal/desktop/request/<sender>/<token>
    return '/org/freedesktop/portal/desktop/request/%s/%s' % (portal_sender(), token)


def on_portal_response(_conn, _sender, path, _iface, _signal, params):
    cb = PORTAL_PENDING.pop(path, None)
    if cb is None:
        return
    try:
        code, results = params.unpack()
    except Exception as exc:
        log('resposta inválida do portal em %s: %s' % (path, exc))
        code, results = 2, {}
    if not isinstance(results, dict):
        results = {}
    try:
        cb(int(code), results)
    except Exception as exc:
        import traceback
        log('callback do portal falhou: %s\n%s' % (exc, traceback.format_exc()))


def ensure_portal_subscription():
    if PORTAL_SUB_ID[0]:
        return
    PORTAL_SUB_ID[0] = DBUS.conn.signal_subscribe(
        PORTAL_NAME, REQUEST_IFACE, 'Response', None, None,
        Gio.DBusSignalFlags.NONE, on_portal_response
    )


def portal_call(method, params, token, callback):
    ensure_portal_subscription()
    predicted = portal_request_path(token)
    PORTAL_PENDING[predicted] = callback
    try:
        reply = DBUS.conn.call_sync(
            PORTAL_NAME, PORTAL_PATH, SCREENCAST_IFACE, method,
            params, None, Gio.DBusCallFlags.NONE, 8000, None
        )
        actual = str(reply.unpack()[0])
    except Exception:
        PORTAL_PENDING.pop(predicted, None)
        raise
    if actual != predicted:
        cb = PORTAL_PENDING.pop(predicted, None)
        if cb is not None:
            PORTAL_PENDING[actual] = cb
    return actual


class Portal(object):
    """Proxy do org.freedesktop.portal.ScreenCast com propriedades em cache."""

    def __init__(self, conn):
        self.conn = conn
        self.proxy = None
        self.version = 0
        self.source_types = 0
        self.cursor_modes = 0
        self.error = ''
        try:
            self.proxy = Gio.DBusProxy.new_sync(
                conn, Gio.DBusProxyFlags.NONE, None,
                PORTAL_NAME, PORTAL_PATH, SCREENCAST_IFACE, None
            )
            self.version = self._uint('version')
            self.source_types = self._uint('AvailableSourceTypes')
            self.cursor_modes = self._uint('AvailableCursorModes')
        except Exception as exc:
            self.proxy = None
            self.error = str(exc)

    def _uint(self, name):
        try:
            v = self.proxy.get_cached_property(name) if self.proxy else None
            return int(v.unpack()) if v is not None else 0
        except Exception:
            return 0

    @property
    def available(self):
        return self.proxy is not None and (self.source_types & (CAPTURE_MONITOR | CAPTURE_WINDOW)) != 0

    @property
    def supports_restore_token(self):
        return self.available and self.version >= PORTAL_MIN_VERSION_RESTORE

    def public(self):
        return {
            'name': PORTAL_NAME,
            'available': bool(self.available),
            'version': int(self.version),
            'sourceTypes': int(self.source_types),
            'cursorModes': int(self.cursor_modes),
            'monitor': bool(self.source_types & CAPTURE_MONITOR),
            'window': bool(self.source_types & CAPTURE_WINDOW),
            'virtual': bool(self.source_types & CAPTURE_VIRTUAL),
            'supportsRestoreToken': bool(self.supports_restore_token),
            'persistMode': PERSIST_MODE_PERMANENT,
            'error': self.error or '',
        }


def resolve_portal_types(target):
    """Converte o alvo da UI nos tipos do ScreenCast (MONITOR / WINDOW)."""
    target = target or {}
    for key in ('portalTypes', 'portalType', 'types'):
        try:
            raw = target.get(key)
            if raw is None or raw == '':
                continue
            val = int(raw)
            if val > 0:
                return val & (CAPTURE_MONITOR | CAPTURE_WINDOW | CAPTURE_VIRTUAL)
        except Exception:
            pass
    ctype = str(target.get('captureType') or '').strip().lower()
    if ctype in ('crop', 'monitor', 'screen', 'desktop', 'display'):
        return CAPTURE_MONITOR
    if ctype in ('window', 'app', 'portal-window'):
        return CAPTURE_WINDOW
    return CAPTURE_MONITOR | CAPTURE_WINDOW


def resolve_pw_serial_portal(node_id, attempts=6):
    if not node_id:
        return 0
    pw_dump = shutil.which('pw-dump')
    if not pw_dump:
        return 0
    for attempt in range(max(1, attempts)):
        try:
            out = subprocess.run([pw_dump], capture_output=True, text=True, timeout=2.0).stdout
            data = json.loads(out) if out.strip() else []
            for node in data:
                if not isinstance(node, dict) or node.get('id') != node_id:
                    continue
                serial = ((node.get('info') or {}).get('props') or {}).get('object.serial')
                if serial:
                    return int(serial)
        except Exception as exc:
            if CAPTURE_DEBUG and attempt == 0:
                log('pw-dump falhou para node %s: %s' % (node_id, exc))
        if attempt + 1 < attempts:
            time.sleep(0.12)
    return 0


def open_pipewire_remote(session_handle):
    reply, fd_list = DBUS.conn.call_with_unix_fd_list_sync(
        PORTAL_NAME, PORTAL_PATH, SCREENCAST_IFACE, 'OpenPipeWireRemote',
        GLib.Variant('(oa{sv})', (session_handle, {})),
        None, Gio.DBusCallFlags.NONE, 8000, None, None
    )
    idx = int(reply.unpack()[0])
    fd = fd_list.get(idx)
    if fd is None or fd < 0:
        raise RuntimeError('fd inválido devolvido por OpenPipeWireRemote')
    return int(fd)


class FpsThrottle(object):
    """Limita a taxa descartando quadros logo na saída do pipewiresrc.

    O probe roda antes de videoconvert/videoscale/jpegenc: mudar a taxa em tempo
    de execução (ocioso / janela oculta / sessão ativa) não renegocia caps nem
    reinicia a sessão do portal — apenas deixa passar menos quadros.
    """

    def __init__(self, fps):
        self.fps = max(1, int(fps or OUTPUT_FPS))
        self._last_ns = 0

    def set_fps(self, fps):
        self.fps = max(1, min(OUTPUT_FPS, int(fps or 1)))

    def probe(self, pad, info):
        now = time.monotonic_ns()
        fps = self.fps
        if fps >= OUTPUT_FPS:
            self._last_ns = now
            return Gst.PadProbeReturn.OK
        gap = 1000000000 // fps
        if self._last_ns and (now - self._last_ns) < gap:
            return Gst.PadProbeReturn.DROP
        self._last_ns = now
        return Gst.PadProbeReturn.OK


class PortalStream(object):
    """Sessão ScreenCast + stream PipeWire + pipeline GStreamer (JPEG latest-frame)."""

    def __init__(self, app, client_id, req_id, profile, target, restore_token=''):
        self.app = app
        self.client_id = str(client_id or '')
        self.req_id = req_id
        self.profile = profile or DEFAULT_CAPTURE_PROFILE
        self.target = target or {}
        self.types = resolve_portal_types(self.target)
        self.token_key = str(self.target.get('portalTokenKey') or ('portal:%d' % self.types))
        self.restore_token = str(restore_token or self.target.get('restoreToken') or '')
        self.cursor_visible = self.target.get('cursorVisible', True) is not False

        self.seq_id = next_portal_token('p')
        self.stream_id = 'portal:%s' % self.seq_id
        self.session_handle = ''
        self.node_id = 0
        self.pw_serial = 0
        self.source_type = 0
        self.handle = ''
        self.width = 0
        self.height = 0
        self.generation = 0
        self.seq = 0
        self.responded = False
        self.closed = False
        self.running = False
        self.last_error = ''
        self.last_frame_at = 0.0
        self.frames_sent = 0
        self.pipeline = None
        self.pump = None
        self.rate = None
        self.ratecaps = None
        self.throttle = None
        self.tuned_fps = 0
        self.bus_watch_id = 0
        self.session_sub_id = 0
        self.current_request_path = ''
        self.selector_open = False
        self.suspended = False

    def _forget(self):
        try:
            if self.app.portals.get(self.client_id) is self:
                self.app.portals.pop(self.client_id, None)
        except Exception:
            pass

    def _selector(self, is_open):
        if self.selector_open == bool(is_open):
            return
        self.selector_open = bool(is_open)
        try:
            send_event('portal-selector', open=self.selector_open, stream=self.stream_id, clientId=self.client_id)
        except Exception:
            pass

    def _cancel_request(self):
        path = self.current_request_path
        self.current_request_path = ''
        if not path:
            return
        PORTAL_PENDING.pop(path, None)
        try:
            DBUS.conn.call_sync(
                PORTAL_NAME, path, REQUEST_IFACE, 'Close', None, None,
                Gio.DBusCallFlags.NONE, 1500, None
            )
        except Exception:
            pass

    def _unsubscribe_session(self):
        sid = self.session_sub_id
        self.session_sub_id = 0
        if sid:
            try:
                DBUS.conn.signal_unsubscribe(sid)
            except Exception:
                pass

    def _close_session(self):
        sess = self.session_handle
        self.session_handle = ''
        if not sess:
            return
        try:
            DBUS.conn.call_sync(
                PORTAL_NAME, str(sess), SESSION_IFACE, 'Close', None, None,
                Gio.DBusCallFlags.NONE, 1500, None
            )
        except Exception as exc:
            text = str(exc)
            if CAPTURE_DEBUG and 'UnknownMethod' not in text and 'does not exist' not in text:
                log('fechar sessão %s: %s' % (sess, exc))

    def _teardown_pipeline(self):
        self.running = False
        pump = self.pump
        self.pump = None
        if pump is not None:
            try:
                pump.stop()
            except Exception:
                pass
        p = self.pipeline
        self.pipeline = None
        self.rate = None
        self.ratecaps = None
        self.throttle = None
        if p is not None:
            if self.bus_watch_id:
                hid = self.bus_watch_id
                self.bus_watch_id = 0
                try:
                    bus = p.get_bus()
                    if bus is not None:
                        bus.disconnect(hid)
                        bus.remove_signal_watch()
                except Exception:
                    pass
            try:
                p.set_state(Gst.State.NULL)
                try:
                    p.get_state(Gst.SECOND)
                except Exception:
                    pass
            except Exception as exc:
                log('erro ao parar pipeline %s: %s' % (self.stream_id, exc))

    def _fail(self, message, **extra):
        if self.closed:
            return
        self.last_error = str(message)
        self.closed = True
        self.running = False
        sess = self.session_handle
        node = self.node_id
        self._selector(False)
        self._cancel_request()
        self._teardown_pipeline()
        self._unsubscribe_session()
        self._close_session()
        self._forget()
        if not self.responded:
            self.responded = True
            send_response(self.req_id, False, error=message, backend=BACKEND, clientId=self.client_id, **extra)
        lifecycle('error', self.stream_id, self.generation, 0, 0, 'image/jpeg', '',
                  reason=message, session=sess, node=node)

    def _on_source_lost(self, reason):
        if self.closed:
            return False
        self.closed = True
        self.running = False
        self.last_error = str(reason)
        was_responded = self.responded
        self._selector(False)
        self._cancel_request()
        self._teardown_pipeline()
        self._unsubscribe_session()
        sess = self.session_handle
        node = self.node_id
        self._close_session()
        self._forget()
        payload = dict(
            source_id=self.stream_id, stream=self.stream_id,
            generation=self.generation, width=self.width, height=self.height,
            format='image/jpeg', handle=self.handle, reason=str(reason),
            session=sess, sessionHandle=sess, node=node, nodeId=node,
        )
        try:
            send_event('capture-source-lost', **payload)
        except Exception:
            pass
        lifecycle('lost', self.stream_id, self.generation, self.width, self.height,
                  'image/jpeg', self.handle, reason=str(reason), session=sess, node=node)
        lifecycle('closed', self.stream_id, self.generation, self.width, self.height,
                  'image/jpeg', self.handle, reason=str(reason), session=sess, node=node)
        if not was_responded:
            self.responded = True
            send_response(self.req_id, False,
                          error='Fonte de captura encerrada pelo sistema (%s).' % reason,
                          sourceLost=True, backend=BACKEND, clientId=self.client_id)
        return False

    def start(self):
        if not PORTAL or not PORTAL.available:
            self._fail('Portal XDG Desktop (ScreenCast) indisponível: %s' %
                       ((PORTAL.error if PORTAL else '') or 'sem suporte a monitor/janela'))
            return
        if (self.types & PORTAL.source_types) == 0:
            self._fail('O portal não oferece o tipo de captura solicitado (types=%d, disponível=%d).' %
                       (self.types, PORTAL.source_types))
            return
        self.generation = 1
        self._create_session()

    def _create_session(self):
        token = next_portal_token('lc')
        session_token = next_portal_token('lcs')
        opts = {
            'handle_token': GLib.Variant('s', token),
            'session_handle_token': GLib.Variant('s', session_token),
        }
        try:
            self.current_request_path = portal_call(
                'CreateSession', GLib.Variant('(a{sv})', (opts,)), token,
                lambda code, results: self._on_response('create-session', code, results, self._on_session_created)
            )
        except Exception as exc:
            self._fail('ScreenCast.CreateSession falhou: %s' % exc)

    def _on_session_created(self, results):
        sess = results.get('session_handle')
        if isinstance(sess, GLib.Variant):
            sess = sess.unpack()
        if not sess:
            self._fail('O portal não devolveu session_handle.')
            return
        self.session_handle = str(sess)
        try:
            self.session_sub_id = DBUS.conn.signal_subscribe(
                PORTAL_NAME, SESSION_IFACE, 'Closed', self.session_handle, None,
                Gio.DBusSignalFlags.NONE, self._on_session_closed
            )
        except Exception as exc:
            if CAPTURE_DEBUG:
                log('não foi possível assinar Session.Closed: %s' % exc)
        lifecycle('session-created', self.stream_id, self.generation, 0, 0, 'image/jpeg', '',
                  session=self.session_handle, node=0)
        self._select_sources()

    def _pick_cursor_mode(self):
        modes = PORTAL.cursor_modes if PORTAL else 0
        if (modes & CURSOR_EMBEDDED) and self.cursor_visible:
            return CURSOR_EMBEDDED
        if modes & CURSOR_METADATA:
            return CURSOR_METADATA
        if (modes & CURSOR_HIDDEN) or not self.cursor_visible:
            return CURSOR_HIDDEN
        return CURSOR_EMBEDDED

    def _select_sources(self):
        token = next_portal_token('lcsel')
        opts = {
            'handle_token': GLib.Variant('s', token),
            'types': GLib.Variant('u', int(self.types)),
            'multiple': GLib.Variant('b', False),
            'cursor_mode': GLib.Variant('u', int(self._pick_cursor_mode())),
        }
        # persist_mode=2 + restore_token (OBS / portal >= 4)
        if PORTAL.supports_restore_token:
            opts['persist_mode'] = GLib.Variant('u', int(PERSIST_MODE_PERMANENT))
            if self.restore_token:
                opts['restore_token'] = GLib.Variant('s', self.restore_token)
        try:
            self.current_request_path = portal_call(
                'SelectSources', GLib.Variant('(oa{sv})', (self.session_handle, opts)), token,
                lambda code, results: self._on_response('select-sources', code, results, self._on_selected)
            )
        except Exception as exc:
            self._fail('ScreenCast.SelectSources falhou: %s' % exc)

    def _on_selected(self, _results):
        token = next_portal_token('lcstart')
        opts = {'handle_token': GLib.Variant('s', token)}
        try:
            self.current_request_path = portal_call(
                'Start', GLib.Variant('(osa{sv})', (self.session_handle, '', opts)), token,
                lambda code, results: self._on_response('start', code, results, self._on_started)
            )
            self._selector(True)
            lifecycle('awaiting-selection', self.stream_id, self.generation, 0, 0, 'image/jpeg', '',
                      session=self.session_handle, node=0, types=self.types,
                      restoreAvailable=bool(self.restore_token))
        except Exception as exc:
            self._fail('ScreenCast.Start falhou: %s' % exc)

    def _on_response(self, step, code, results, callback):
        if self.closed:
            return
        self.current_request_path = ''
        self._selector(False)
        if code != 0:
            if step == 'start':
                msg = 'Captura cancelada no seletor do sistema.' if code == 1 else \
                      'O seletor do sistema recusou a captura (código %d).' % code
            elif step == 'select-sources':
                msg = 'Seleção de fontes cancelada no seletor do sistema.' if code == 1 else \
                      'Falha ao selecionar fontes no portal (código %d).' % code
            elif step == 'create-session':
                msg = 'Não foi possível criar a sessão do ScreenCast (código %d).' % code
            else:
                msg = 'Portal retornou código %d.' % code
            self._fail(msg, canceled=(code == 1), stage=step)
            return
        callback(results)

    def _on_started(self, results):
        streams = results.get('streams')
        if isinstance(streams, GLib.Variant):
            streams = streams.unpack()
        if not streams:
            self._fail('O seletor do sistema não retornou nenhum stream PipeWire.')
            return
        last = streams[-1]
        try:
            node_id, props = last[0], (last[1] if len(last) > 1 else {})
            self.node_id = int(node_id)
            if isinstance(props, GLib.Variant):
                props = props.unpack()
            props = props or {}
            stype = props.get('source_type')
            if isinstance(stype, GLib.Variant):
                stype = stype.unpack()
            if stype is not None:
                self.source_type = int(stype)
        except Exception as exc:
            self._fail('Resposta de "streams" inválida do portal: %s' % exc)
            return
        new_token = results.get('restore_token')
        if isinstance(new_token, GLib.Variant):
            new_token = new_token.unpack()
        if isinstance(new_token, str) and new_token:
            self.restore_token = new_token
            try:
                send_event(
                    'portal-restore-token', tokenKey=self.token_key, types=int(self.types),
                    restoreToken=new_token, session=self.session_handle, nodeId=self.node_id
                )
            except Exception:
                pass
        self._open_remote()

    def _open_remote(self, fatal=True):
        try:
            fd = open_pipewire_remote(self.session_handle)
        except Exception as exc:
            if fatal:
                self._fail('ScreenCast.OpenPipeWireRemote falhou: %s' % exc)
            else:
                log('portal %s: falha ao reabrir PipeWire remoto: %s' % (self.stream_id, exc))
            return False
        return self._start_pipeline(fd, fatal=fatal)

    def set_rate(self, fps):
        """Ajusta a taxa efetiva do pipeline vivo (throttle antes do videoconvert)."""
        self.tuned_fps = max(1, min(OUTPUT_FPS, int(fps or 0) or self.tuned_fps or OUTPUT_FPS))
        th = self.throttle
        if th is None:
            # Pipeline ainda vai subir (on_pw_added) ou está suspenso: o tuned_fps
            # guardado será usado como taxa inicial quando o pipeline subir.
            return True
        th.set_fps(self.tuned_fps)
        return True

    def suspend(self):
        """Suspende o pipeline ocioso mantendo a sessão do portal/restore token.

        Sem consumidor PipeWire o Mutter para de compor/copiar quadros do jogo;
        a sessão continua viva para retomar sem reabrir o seletor do sistema.
        """
        if self.closed or not self.responded:
            return False
        if self.suspended and self.pipeline is None:
            return False
        self.suspended = True
        had_pipeline = self.pipeline is not None
        self._teardown_pipeline()
        if had_pipeline:
            lifecycle('suspended', self.stream_id, self.generation, self.width, self.height,
                      'image/jpeg', self.handle, session=self.session_handle, node=self.node_id)
        return had_pipeline

    def resume(self):
        """Reabre o PipeWire da mesma sessão e recria o pipeline na taxa pedida."""
        if self.closed or not self.responded or not self.session_handle or not self.node_id:
            return False
        if self.pipeline is not None and self.running:
            self.suspended = False
            return False
        was_suspended = self.suspended
        self.suspended = False
        ok = self._open_remote(fatal=False)
        if not ok:
            self.suspended = True
            return False
        if was_suspended:
            lifecycle('resumed', self.stream_id, self.generation, self.width, self.height,
                      'image/jpeg', self.handle, session=self.session_handle, node=self.node_id)
        return True

    def _start_pipeline(self, fd, fatal=True):
        first_start = not self.responded
        wfd = -1
        try:
            profile = self.profile or DEFAULT_CAPTURE_PROFILE
            max_w = even(clamp(profile.get('width', 1920), 160, 3840))
            max_h = even(clamp(profile.get('height', 1080), 120, 2160))
            quality = int(clamp(profile.get('quality', 82), 1, 100))
            want_fps = int(clamp(profile.get('fps') or OUTPUT_FPS, 1, OUTPUT_FPS))

            serial = resolve_pw_serial_portal(self.node_id, attempts=6)
            self.pw_serial = int(serial or 0)
            target_obj = str(serial or self.node_id)
            handle = 'portal:node:%s/serial:%s' % (self.node_id, serial or '?')
            self.handle = handle

            wfd = os.dup(fd)
            try:
                os.close(fd)
            except Exception:
                pass

            pipeline = Gst.Pipeline.new('lc-portal-%s' % self.seq_id)
            src = Gst.ElementFactory.make('pipewiresrc', 'src')
            if src is None:
                raise RuntimeError('elemento GStreamer pipewiresrc ausente')
            src.set_property('fd', int(wfd))
            src.set_property('target-object', target_obj)
            src.set_property('client-name', 'livecore-portal')
            try:
                # Sem always-copy o pipewiresrc entrega o buffer DMA-BUF sem copiar
                # (o FpsThrottle descarta o excedente antes de qualquer download) e
                # só os quadros que passam são convertidos pelo videoconvert.
                src.set_property('always-copy', False)
            except Exception:
                pass
            wfd = -1  # posse transferida ao pipewiresrc

            conv = Gst.ElementFactory.make('videoconvert', 'conv')
            scale = Gst.ElementFactory.make('videoscale', 'scale')
            if scale is not None:
                try:
                    scale.set_property('add-borders', False)
                except Exception:
                    pass
            rate = Gst.ElementFactory.make('videorate', 'rate')
            initial_fps = min(want_fps, int(self.tuned_fps)) if self.tuned_fps else want_fps
            initial_fps = max(1, min(OUTPUT_FPS, initial_fps))
            if rate is not None:
                try:
                    # drop-only: nunca duplica quadros para "atingir" a taxa.
                    rate.set_property('drop-only', True)
                    rate.set_property('skip-to-first', True)
                except Exception:
                    pass
            ratecaps = Gst.ElementFactory.make('capsfilter', 'ratecaps')
            ratecaps.set_property('caps', Gst.Caps.from_string('video/x-raw,framerate=%d/1' % want_fps))
            # Throttle antes de qualquer conversão/encode: quadros descartados
            # não passam por videoconvert, videoscale nem jpegenc.
            self.throttle = FpsThrottle(initial_fps)
            try:
                spad = src.get_static_pad('src')
                if spad is not None:
                    spad.add_probe(Gst.PadProbeType.BUFFER, self.throttle.probe)
            except Exception as exc:
                log('portal %s: probe de taxa indisponível: %s' % (self.stream_id, exc))
            capsf = Gst.ElementFactory.make('capsfilter', 'caps')
            capsf.set_property('caps', Gst.Caps.from_string(
                # Sem pixel-aspect-ratio fixo: o pipewiresrc do Mutter entrega PAR
                # 1/2147483647 e o videoscale falha ao fixar tamanho com PAR 1/1.
                'video/x-raw,format=RGB,width=[1,%d],height=[1,%d]' % (max_w, max_h)
            ))
            jpeg = Gst.ElementFactory.make('jpegenc', 'jpeg')
            if jpeg is not None:
                try:
                    jpeg.set_property('quality', quality)
                except Exception:
                    pass
            sink = Gst.ElementFactory.make('appsink', 'sink')
            sink.set_property('emit-signals', True)
            sink.set_property('max-buffers', 1)
            sink.set_property('drop', True)
            sink.set_property('sync', False)

            # O videorate vem antes do videoconvert: quadros descartados não são
            # convertidos nem escalados (antes o convert rodava na taxa nativa da
            # tela mesmo com a saída em 15 fps ou 4 fps).
            chain = [src, rate, ratecaps, conv, scale, capsf, jpeg, sink]
            for el in chain:
                if el is None:
                    raise RuntimeError('elemento GStreamer ausente no pipeline do portal')
                pipeline.add(el)
            for a, b in zip(chain, chain[1:]):
                if not a.link(b):
                    raise RuntimeError('falha ao conectar o pipeline do portal')

            self.pipeline = pipeline
            self.rate = rate
            self.ratecaps = ratecaps
            self.width = max_w
            self.height = max_h
            gen = self.generation
            dims = {'w': max_w, 'h': max_h}

            def emit_frame(jpeg_bytes, meta):
                if gen != self.generation or self.pipeline is not pipeline or self.closed:
                    return
                self.seq += 1
                m = meta or {}
                w = int(m.get('width') or dims['w'])
                h = int(m.get('height') or dims['h'])
                self.frames_sent += 1
                self.last_frame_at = time.time()
                send_frame(
                    self.stream_id, self.seq, w, h, jpeg_bytes,
                    generation=gen, source_id=self.stream_id,
                    fmt='image/jpeg', handle=handle
                )

            pump = LatestFramePump(self.stream_id, gen, want_fps, emit_frame, mode='portal')
            self.pump = pump
            pump.start()

            def on_sample(s):
                if gen != self.generation or self.pipeline is not pipeline or self.closed:
                    return False
                try:
                    sample = s.emit('pull-sample')
                    if not sample:
                        return False
                    buf = sample.get_buffer()
                    if not buf:
                        return False
                    w, h = dims['w'], dims['h']
                    try:
                        pad = s.get_static_pad('sink')
                        caps = pad.get_current_caps() if pad else None
                        if caps and caps.get_size() > 0:
                            st = caps.get_structure(0)
                            cw = st.get_value('width') if st.has_field('width') else 0
                            ch = st.get_value('height') if st.has_field('height') else 0
                            if cw and ch:
                                w, h = int(cw), int(ch)
                                dims['w'], dims['h'] = w, h
                    except Exception:
                        pass
                    data = buf.extract_dup(0, buf.get_size())
                    if data:
                        pump.push(data, {'width': w, 'height': h})
                except Exception as exc:
                    log('portal %s: erro no appsink: %s' % (self.stream_id, exc))
                return False

            sink.connect('new-sample', on_sample)
            try:
                bus = pipeline.get_bus()
                bus.add_signal_watch()
                self.bus_watch_id = int(bus.connect('message', self._on_bus_message) or 0)
            except Exception:
                pass

            ret = pipeline.set_state(Gst.State.PLAYING)
            if ret == Gst.StateChangeReturn.FAILURE:
                raise RuntimeError('GStreamer recusou PLAYING no stream do portal')

            self.running = True
            if first_start:
                self.responded = True
                send_response(
                    self.req_id, True,
                    clientId=self.client_id,
                    streamId=self.stream_id,
                    sourceId=self.stream_id,
                    generation=gen,
                    format='image/jpeg',
                    handle=handle,
                    width=max_w, height=max_h,
                    fps=want_fps,
                    captureType='portal',
                    sourceWidth=max_w, sourceHeight=max_h,
                    portalType=self.source_type,
                    nodeId=self.node_id,
                    node=self.node_id,
                    pwSerial=self.pw_serial,
                    sessionHandle=self.session_handle,
                    session=self.session_handle,
                    restoreToken=self.restore_token,
                    restoreAvailable=bool(self.restore_token),
                    tokenKey=self.token_key,
                    backend=BACKEND,
                )
            if first_start:
                lifecycle('created', self.stream_id, gen, max_w, max_h, 'image/jpeg', handle,
                          session=self.session_handle, node=self.node_id, portalType=self.source_type)
            lifecycle('attached', self.stream_id, gen, max_w, max_h, 'image/jpeg', handle,
                      session=self.session_handle, node=self.node_id, portalType=self.source_type)
            return True
        except Exception as exc:
            if wfd >= 0:
                try:
                    os.close(wfd)
                except Exception:
                    pass
            self._teardown_pipeline()
            if fatal:
                self._fail('Falha ao capturar a fonte escolhida via PipeWire: %s' % exc)
            else:
                self.suspended = True
                log('portal %s: falha ao retomar pipeline: %s' % (self.stream_id, exc))
            return False

    def _on_bus_message(self, _bus, message):
        if self.closed:
            return False
        try:
            mtype = message.type
            if mtype == Gst.MessageType.ERROR:
                err, _dbg = message.parse_error()
                reason = 'pipewire-error: %s' % (err.message if err else 'erro desconhecido')
                GLib.idle_add(self._on_source_lost, reason)
                return True
            if mtype == Gst.MessageType.EOS:
                GLib.idle_add(self._on_source_lost, 'eos')
                return True
            if mtype == Gst.MessageType.STATE_CHANGED and message.src is self.pipeline:
                _old, new, _pending = message.parse_state_changed()
                if new == Gst.State.NULL and self.running and not self.closed:
                    GLib.idle_add(self._on_source_lost, 'pipeline-null')
                    return True
        except Exception as exc:
            log('erro no bus do GStreamer (%s): %s' % (self.stream_id, exc))
        return True

    def _on_session_closed(self, _conn, _sender, _path, _iface, _signal, _params):
        GLib.idle_add(self._on_source_lost, 'portal-session-closed')
        return False

    def stop(self, reason='release'):
        if self.closed:
            self._forget()
            return
        self.closed = True
        self.running = False
        self._selector(False)
        self._cancel_request()
        self._teardown_pipeline()
        self._unsubscribe_session()
        sess = self.session_handle
        node = self.node_id
        self._close_session()
        self._forget()
        if not self.responded:
            self.responded = True
            send_response(
                self.req_id, False,
                error=('Captura cancelada.' if reason in ('release', 'reacquire') else 'Aplicativo encerrando.'),
                canceled=(reason in ('release', 'reacquire')),
                reason=reason, backend=BACKEND, clientId=self.client_id
            )
        lifecycle('released', self.stream_id, self.generation, self.width, self.height,
                  'image/jpeg', self.handle, reason=reason, session=sess, node=node)


def portal_selector_entries(restore_keys=None):
    """Catálogo de cartões do seletor do sistema (o portal não enumera janelas)."""
    restore_keys = set(restore_keys or [])
    suffix = ' • retomada disponível'

    def entry(types, ident, label, kind='window'):
        has_restore = ('portal:%d' % types) in restore_keys
        return {
            'id': ident,
            'name': label + (suffix if has_restore else ''),
            'title': '',
            'appName': '',
            'pid': None,
            'kind': kind,
            'captureType': 'portal',
            'portalTypes': types,
            'portalType': types,
            'previewStreamId': '',
            'x': 0, 'y': 0, 'width': 1920, 'height': 1080,
            'resolution': 'Seletor do sistema',
            'live': False,
            'helperPortal': True,
            'restoreAvailable': has_restore,
            'backend': BACKEND,
        }

    out = []
    avail = PORTAL.source_types if PORTAL else 0
    if (avail & CAPTURE_MONITOR) and (avail & CAPTURE_WINDOW):
        out.append(entry(CAPTURE_MONITOR | CAPTURE_WINDOW, 'helper:portal:unified',
                         'Tela ou janela (seletor do sistema)'))
    if avail & CAPTURE_MONITOR:
        out.append(entry(CAPTURE_MONITOR, 'helper:portal:monitor',
                         'Monitor / tela inteira (seletor do sistema)', kind='screen'))
    if avail & CAPTURE_WINDOW:
        out.append(entry(CAPTURE_WINDOW, 'helper:portal:window',
                         'Janela / Aplicativo (seletor do sistema)'))
    return out


# ---------------------------------------------------------------------------
# Stream de monitor via Mutter ScreenCast + GStreamer
# ---------------------------------------------------------------------------

class MonitorStream(object):
    def __init__(self, app, info):
        self.app = app
        self.connector = info['connector']
        self.info = info
        self.width = int(info.get('width') or 1920)
        self.height = int(info.get('height') or 1080)
        self.x = int(info.get('x') or 0)
        self.y = int(info.get('y') or 0)
        self.stream_id = 'monitor:%s' % self.connector
        self.preview_requested = False
        self.capture_clients = {}
        self.active_profile = None
        self.active_source_key = None
        self.running = False
        self.gen = 0
        self.created_gen = 0
        self.teardown_gen = 0
        self.session_path = None
        self.stream_path = None
        self.pipeline = None
        self.rate = None
        self.ratecaps = None
        self.throttle = None
        self.tuned_fps = 0
        self.pw_node = None
        self.pump = None
        self.active_handle = ''
        self.capture_mode = 'monitor'
        self.seq = 0
        self.last_start_error = ''

    def set_rate(self, fps):
        """Ajusta a taxa efetiva do pipeline vivo (throttle antes do videoconvert)."""
        self.tuned_fps = max(1, min(OUTPUT_FPS, int(fps or 0) or self.tuned_fps or OUTPUT_FPS))
        th = self.throttle
        if th is None:
            # Pipeline ainda vai subir (on_pw_added): o tuned_fps já guardado
            # será usado como taxa inicial em start_pipeline.
            return True
        th.set_fps(self.tuned_fps)
        return True

    def update_info(self, info):
        self.info = info
        self.width = int(info.get('width') or self.width)
        self.height = int(info.get('height') or self.height)
        self.x = int(info.get('x') or self.x)
        self.y = int(info.get('y') or self.y)

    def desired_profile(self):
        if not self.capture_clients and not self.preview_requested:
            return None
        if self.capture_clients:
            chosen = None
            chosen_key = None
            for cl in self.capture_clients.values():
                prof = cl.get('profile') or DEFAULT_CAPTURE_PROFILE
                key = (int(prof.get('width', 1920)) * int(prof.get('height', 1080)),
                       int(prof.get('fps') or 0))
                if chosen is None or key > chosen_key:
                    chosen = prof
                    chosen_key = key
            return fit_profile(chosen, self.width, self.height)
        return fit_profile(PREVIEW_PROFILE, self.width, self.height)

    def reconcile(self, force=False):
        desired = self.desired_profile()
        source_key = (int(self.width), int(self.height))
        profile_changed = profile_key(desired) != profile_key(self.active_profile)
        source_changed = self.active_source_key is not None and source_key != self.active_source_key
        if not force and not profile_changed and not source_changed and self.running:
            return self.active_profile
        if desired is not None and self.active_profile is not None and (profile_changed or source_changed or force):
            lifecycle(
                'resized', self.stream_id, self.gen,
                desired['width'], desired['height'], 'image/jpeg',
                self.stream_path or self.session_path or '',
                reason='profile' if profile_changed else ('source_size' if source_changed else 'forced'),
                source_width=self.width, source_height=self.height
            )
        self.stop(reason='reconfigure')
        if desired is None:
            self.active_source_key = None
            self.active_profile = None
            return None
        self.active_source_key = source_key
        self.active_profile = desired
        self.start(desired)
        return desired

    def start(self, profile):
        self.gen += 1
        gen = self.gen
        self.created_gen = gen
        self.pipeline = None
        self.pw_node = None
        self.active_handle = ''
        self.running = False
        self.last_start_error = ''
        try:
            reply = DBUS.call(SC_PATH, SC_IFACE, 'CreateSession', GLib.Variant('(a{sv})', ({},)))
            session_path = reply.unpack()[0]
            self.session_path = session_path
            # RecordArea em vez de RecordMonitor: o stream de monitor do Mutter
            # (buffers SHM) para de entregar quadros quando uma janela em tela
            # cheia entra em direct scanout (mutter#3074 / #3903), congelando a
            # captura do jogo. O stream de área sempre recompõe a região, então
            # continua recebendo quadros durante o direct scanout.
            area_mode = 'area'
            try:
                reply = DBUS.call(
                    session_path, SC_SESSION_IFACE, 'RecordArea',
                    GLib.Variant('(iiiia{sv})', (
                        int(self.x), int(self.y),
                        max(1, int(self.width)), max(1, int(self.height)), {}
                    ))
                )
            except Exception as exc_area:
                area_mode = 'monitor'
                log('monitor %s: RecordArea indisponível (%s); usando RecordMonitor' % (self.connector, exc_area))
                reply = DBUS.call(
                    session_path, SC_SESSION_IFACE, 'RecordMonitor',
                    GLib.Variant('(sa{sv})', (self.connector, {}))
                )
            self.capture_mode = area_mode
            stream_path = reply.unpack()[0]
            self.stream_path = stream_path
            self.app.stream_map[stream_path] = (self, gen)
            lifecycle(
                'created', self.stream_id, gen,
                profile['width'], profile['height'], 'image/jpeg', stream_path,
                session=session_path
            )
            DBUS.call(session_path, SC_SESSION_IFACE, 'Start', None)
            self.running = True
            self.last_start_error = ''
            log('monitor %s: sessão %s stream %s perfil %sx%s@%s' % (
                self.connector, session_path, stream_path,
                profile['width'], profile['height'], profile['fps']))
        except Exception as exc:
            self.last_start_error = str(exc)
            log('monitor %s: falha ao iniciar sessão: %s' % (self.connector, exc))
            self.stop(reason='start_error')

    def on_pw_added(self, gen, node_id):
        if gen != self.gen or not self.running:
            return
        self.pw_node = node_id
        profile = self.active_profile
        if not profile:
            return
        serial = resolve_pw_serial(node_id)
        if not serial:
            log('monitor %s: serial PipeWire não resolvido (node %s)' % (self.connector, node_id))
            GLib.timeout_add_seconds(2, self._retry_pipeline_later, gen)
            return
        self.start_pipeline(gen, serial, profile)

    def start_pipeline(self, gen, serial, profile):
        if gen != self.gen or not self.running:
            return
        out_w = int(profile['width'])
        out_h = int(profile['height'])
        fps = int(profile.get('fps') or 0)  # 0 = captura livre na taxa nativa
        quality = int(profile['quality'])
        handle = 'pw:%s/serial:%s' % (self.pw_node, serial)
        self.active_handle = handle
        try:
            pipeline = Gst.Pipeline.new('lc-mon-%s-%s' % (self.connector, gen))
            src = Gst.ElementFactory.make('pipewiresrc', 'src')
            src.set_property('target-object', str(serial))
            src.set_property('client-name', 'livecore-capture')
            # Sem always-copy o buffer chega por DMA-BUF e só é copiado/convertido
            # nos quadros que passam pelo FpsThrottle (antes do videoconvert).
            try:
                src.set_property('always-copy', False)
            except Exception:
                pass
            conv = Gst.ElementFactory.make('videoconvert', 'conv')
            scale = Gst.ElementFactory.make('videoscale', 'scale')
            capsf = Gst.ElementFactory.make('capsfilter', 'caps')
            base_fps = fps if fps > 0 else OUTPUT_FPS
            initial_fps = min(base_fps, int(self.tuned_fps)) if self.tuned_fps else base_fps
            initial_fps = max(1, min(OUTPUT_FPS, initial_fps))
            # O videorate vem antes do videoconvert/videoscale (teto OUTPUT_FPS)
            # e o FpsThrottle descarta o excedente já na saída do pipewiresrc:
            # quadros descartados não são convertidos, escalados nem codificados.
            rate = Gst.ElementFactory.make('videorate', 'rate')
            rate.set_property('drop-only', True)
            rate.set_property('skip-to-first', True)
            ratecaps = Gst.ElementFactory.make('capsfilter', 'ratecaps')
            ratecaps.set_property('caps', Gst.Caps.from_string('video/x-raw,framerate=%d/1' % base_fps))
            self.throttle = FpsThrottle(initial_fps)
            try:
                spad = src.get_static_pad('src')
                if spad is not None:
                    spad.add_probe(Gst.PadProbeType.BUFFER, self.throttle.probe)
            except Exception as exc:
                log('monitor %s: probe de taxa indisponível: %s' % (self.connector, exc))
            capsf.set_property('caps', Gst.Caps.from_string(
                'video/x-raw,format=RGB,width=%d,height=%d' % (out_w, out_h)))
            jpeg = Gst.ElementFactory.make('jpegenc', 'jpeg')
            try:
                jpeg.set_property('quality', quality)
            except Exception:
                pass
            sink = Gst.ElementFactory.make('appsink', 'sink')
            sink.set_property('emit-signals', True)
            sink.set_property('max-buffers', 1)
            sink.set_property('drop', True)
            sink.set_property('sync', False)
            chain = [src, rate, ratecaps, conv, scale, capsf, jpeg, sink]
            for el in chain:
                if el is None:
                    raise RuntimeError('elemento GStreamer ausente')
                pipeline.add(el)
            for a, b in zip(chain, chain[1:]):
                if not a.link(b):
                    raise RuntimeError('falha ao conectar pipeline GStreamer')
            self.pipeline = pipeline
            self.rate = rate
            self.ratecaps = ratecaps

            def emit_frame(jpeg_bytes, _meta):
                if gen != self.gen or self.pipeline is not pipeline:
                    return
                self.seq += 1
                send_frame(
                    self.stream_id, self.seq, out_w, out_h, jpeg_bytes,
                    generation=gen, source_id=self.stream_id,
                    fmt='image/jpeg', handle=handle
                )

            pump = LatestFramePump(
                self.stream_id, gen, OUTPUT_FPS, emit_frame,
                mode='monitor' if fps == 0 else 'monitor@%dfps' % fps
            )
            self.pump = pump
            pump.start()

            def on_sample(s):
                if gen != self.gen or self.pipeline is not pipeline:
                    return False
                try:
                    sample = s.emit('pull-sample')
                    if not sample:
                        return False
                    buf = sample.get_buffer()
                    if not buf:
                        return False
                    data = buf.extract_dup(0, buf.get_size())
                    if not data:
                        return False
                    pump.push(data, None)
                except Exception as exc:
                    log('monitor %s: erro no appsink: %s' % (self.connector, exc))
                return False

            sink.connect('new-sample', on_sample)
            ret = pipeline.set_state(Gst.State.PLAYING)
            if ret == Gst.StateChangeReturn.FAILURE:
                raise RuntimeError('GStreamer recusou PLAYING')
            lifecycle(
                'attached', self.stream_id, gen,
                out_w, out_h, 'image/jpeg', handle,
                source_width=self.width, source_height=self.height,
                fps=fps
            )
            log('monitor %s: pipewiresrc node=%s serial=%s modo=%s -> %dx%d@%s' % (
                self.connector, self.pw_node, serial, self.capture_mode, out_w, out_h,
                'livre' if fps == 0 else str(fps)))
        except Exception as exc:
            log('monitor %s: falha no pipeline: %s' % (self.connector, exc))
            self.last_start_error = str(exc)
            self.stop_pipeline_only()
            # tenta novamente mais tarde se ainda houver demanda
            GLib.timeout_add_seconds(2, self._retry_pipeline_later, gen)

    def _retry_pipeline_later(self, gen):
        if gen != self.gen or not self.running or not self.active_profile:
            return False
        if self.pipeline is not None:
            return False
        if self.pw_node is not None:
            serial = resolve_pw_serial(self.pw_node)
            if serial:
                self.start_pipeline(gen, serial, self.active_profile)
            else:
                GLib.timeout_add_seconds(2, self._retry_pipeline_later, gen)
        return False

    def stop_pipeline_only(self):
        pump = self.pump
        self.pump = None
        if pump is not None:
            try:
                pump.stop()
            except Exception:
                pass
        p = self.pipeline
        self.pipeline = None
        self.rate = None
        self.ratecaps = None
        self.throttle = None
        if p is not None:
            try:
                p.set_state(Gst.State.NULL)
                try:
                    p.get_state(Gst.SECOND)
                except Exception:
                    pass
            except Exception:
                pass

    def _emit_teardown(self, gen, reason='stop'):
        if gen <= 0 or gen != self.created_gen or self.teardown_gen == gen:
            return
        self.teardown_gen = gen
        profile = self.active_profile or {}
        handle = self.active_handle or self.pw_node or (self.stream_path or self.session_path or '')
        lifecycle(
            'detached', self.stream_id, gen,
            int(profile.get('width', 0) or 0), int(profile.get('height', 0) or 0),
            'image/jpeg', handle, reason=reason, session=self.session_path or ''
        )
        lifecycle(
            'destroyed', self.stream_id, gen,
            int(profile.get('width', 0) or 0), int(profile.get('height', 0) or 0),
            'image/jpeg', handle, reason=reason, session=self.session_path or ''
        )

    def stop(self, reason='stop'):
        old_gen = self.gen
        self._emit_teardown(old_gen, reason)
        self.gen += 1
        self.running = False
        self.stop_pipeline_only()
        if self.stream_path:
            self.app.stream_map.pop(self.stream_path, None)
        sess = self.session_path
        self.session_path = None
        self.stream_path = None
        self.pw_node = None
        self.active_handle = ''
        self.active_profile = None
        if sess:
            try:
                DBUS.call(sess, SC_SESSION_IFACE, 'Stop', None, timeout=2500)
            except Exception:
                pass


# ---------------------------------------------------------------------------
# Stream direto de janela X11 (XWayland) via ffmpeg x11grab
# Fallback: o caminho padrão para janelas X11/XWayland é 'crop' (stream do
# monitor via PipeWire/Mutter + recorte), que não faz XGetImage na janela.
# ---------------------------------------------------------------------------

def detect_x11_refresh():
    """Taxa nativa aproximada da saída X11 (refresh ativo), sem cap fixo 30/60."""
    override = os.environ.get('LIVECORE_X11_CAPTURE_FPS')
    if override:
        try:
            v = int(round(float(override)))
            if 1 <= v <= 360:
                return v
        except Exception:
            pass
    rates = []
    try:
        raw = subprocess.check_output(
            ['xrandr', '--current'], stderr=subprocess.DEVNULL, timeout=2
        ).decode('utf-8', 'replace')
        for line in raw.splitlines():
            if '*' not in line:
                continue
            for m in re.finditer(r'(\d+(?:\.\d+)?)\s*\*', line):
                try:
                    rates.append(float(m.group(1)))
                except Exception:
                    pass
    except Exception:
        pass
    if rates:
        return clamp(int(round(max(rates))), 24, 360)
    return 60


class X11Stream(object):
    def __init__(self, app, xid, geom):
        self.app = app
        self.xid = self.norm_xid(xid)
        self.update_geom(geom)
        self.stream_id = 'x11:%s' % self.xid
        self.preview_requested = False
        self.capture_clients = {}
        self.active_profile = None
        self.active_geom = None
        self.active_handle = ''
        self.proc = None
        self.reader = None
        self.pump = None
        self.gen = 0
        self.created_gen = 0
        self.teardown_gen = 0
        self.running = False
        self.seq = 0
        self.last_start_error = ''

    @staticmethod
    def norm_xid(xid):
        s = str(xid or '').strip()
        if not s:
            return '0x0'
        try:
            return hex(int(s, 16))
        except Exception:
            try:
                return hex(int(s))
            except Exception:
                return s

    def update_geom(self, geom):
        self.geom = {
            'x': int(geom.get('x') or 0),
            'y': int(geom.get('y') or 0),
            'width': max(1, int(geom.get('width') or geom.get('w') or 1920)),
            'height': max(1, int(geom.get('height') or geom.get('h') or 1080)),
            'title': geom.get('title') or geom.get('name') or '',
        }

    def geom_key(self):
        g = self.geom or {}
        return (
            int(g.get('x') or 0), int(g.get('y') or 0),
            int(g.get('width') or 0), int(g.get('height') or 0)
        )

    def desired_profile(self):
        if not self.capture_clients and not self.preview_requested:
            return None
        if self.capture_clients:
            chosen = None
            chosen_key = None
            for cl in self.capture_clients.values():
                prof = cl.get('profile') or DEFAULT_CAPTURE_PROFILE
                key = (int(prof.get('width', 1920)) * int(prof.get('height', 1080)),
                       int(prof.get('fps') or 0))
                if chosen is None or key > chosen_key:
                    chosen = prof
                    chosen_key = key
            return fit_profile(chosen, self.geom['width'], self.geom['height'])
        return fit_profile(PREVIEW_PROFILE, self.geom['width'], self.geom['height'])

    def _handle(self, pid=None):
        p = pid if pid is not None else (self.proc.pid if self.proc is not None else 0)
        return 'x11:%s/pid:%s' % (self.xid, p) if p else 'x11:%s' % self.xid

    def _emit_teardown(self, gen, reason='stop', code=None):
        if gen <= 0 or gen != self.created_gen or self.teardown_gen == gen:
            return
        self.teardown_gen = gen
        profile = self.active_profile or {}
        geom = self.geom or {}
        handle = self.active_handle or self._handle()
        extra = {'reason': reason, 'window': '%sx%s' % (geom.get('width', 0), geom.get('height', 0))}
        if code is not None:
            extra['code'] = code
        lifecycle(
            'detached', self.stream_id, gen,
            int(profile.get('width', 0) or 0), int(profile.get('height', 0) or 0),
            'image/jpeg', handle, **extra
        )
        lifecycle(
            'destroyed', self.stream_id, gen,
            int(profile.get('width', 0) or 0), int(profile.get('height', 0) or 0),
            'image/jpeg', handle, **extra
        )

    def reconcile(self, force=False):
        desired = self.desired_profile()
        geom_key = self.geom_key()
        proc_alive = self.proc is not None and self.proc.poll() is None
        profile_changed = profile_key(desired) != profile_key(self.active_profile)
        geom_changed = self.active_geom is not None and geom_key != self.active_geom
        if not force and not profile_changed and not geom_changed and self.running and proc_alive:
            return self.active_profile
        if desired is not None and self.active_profile is not None and (
            profile_changed or geom_changed or force
        ):
            lifecycle(
                'resized', self.stream_id, self.gen,
                desired['width'], desired['height'], 'image/jpeg',
                self._handle(),
                reason='profile' if profile_changed else ('geometry' if geom_changed else 'forced'),
                source_width=self.geom.get('width', 0), source_height=self.geom.get('height', 0)
            )
        self.stop(reason='reconfigure')
        if desired is None:
            self.active_profile = None
            self.active_geom = None
            return None
        self.active_profile = desired
        self.active_geom = geom_key
        self.start(desired)
        return desired

    def start(self, profile):
        self.gen += 1
        gen = self.gen
        self.created_gen = gen
        geom = dict(self.geom)
        out_w = int(profile['width'])
        out_h = int(profile['height'])
        fps = int(profile.get('fps') or 0)  # 0 = captura livre na taxa nativa
        capture_fps = fps if fps > 0 else detect_x11_refresh()
        quality = int(profile['quality'])
        qscale = clamp(int(round((100 - quality) / 4.5)) + 2, 2, 31)
        # yuvj420p exige dimensões pares; o ffmpeg escala o quadro da janela.
        vf = 'scale=%d:%d:flags=bilinear,format=yuvj420p' % (out_w, out_h)
        cmd = [
            'ffmpeg', '-hide_banner', '-loglevel', 'error', '-nostdin',
            '-f', 'x11grab', '-draw_mouse', '1',
            '-framerate', str(capture_fps),
            '-window_id', self.xid,
            '-video_size', '%dx%d' % (geom['width'], geom['height']),
            '-i', ':0.0',
            # Evita duplicação/rajadas do muxer quando o x11grab estima mal o
            # r_frame_rate para certos refresh rates (ex.: 144 Hz): cada quadro
            # capturado segue direto para o pump "latest frame wins".
            '-fps_mode', 'passthrough',
            '-an', '-vf', vf,
            '-c:v', 'mjpeg', '-q:v', str(qscale),
            '-f', 'image2pipe', '-vcodec', 'mjpeg', 'pipe:1'
        ]
        self.running = False
        self.proc = None
        self.reader = None
        self.last_start_error = ''
        try:
            proc = subprocess.Popen(
                cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                stdin=subprocess.DEVNULL, bufsize=0
            )
        except Exception as exc:
            self.last_start_error = str(exc)
            log('x11 %s: falha ao iniciar ffmpeg: %s' % (self.xid, exc))
            self.stop(reason='start_error')
            return
        self.proc = proc
        self.running = True
        handle = self._handle(proc.pid)
        self.active_handle = handle
        lifecycle(
            'created', self.stream_id, gen,
            out_w, out_h, 'image/jpeg', handle,
            window='%sx%s' % (geom['width'], geom['height']), pid=proc.pid
        )

        def emit_frame(jpeg_bytes, _meta):
            if gen != self.gen:
                return
            self.seq += 1
            send_frame(
                self.stream_id, self.seq, out_w, out_h, jpeg_bytes,
                generation=gen, source_id=self.stream_id,
                fmt='image/jpeg', handle=handle
            )

        pump = LatestFramePump(
            self.stream_id, gen, OUTPUT_FPS, emit_frame,
            mode='x11' if fps == 0 else 'x11@%dfps' % fps
        )
        self.pump = pump
        pump.start()

        def reader():
            buf = bytearray()
            code = None
            try:
                while gen == self.gen and proc.poll() is None:
                    chunk = proc.stdout.read(65536)
                    if not chunk:
                        break
                    buf.extend(chunk)
                    while True:
                        start = buf.find(b'\xff\xd8')
                        if start < 0:
                            if len(buf) > 1:
                                del buf[:-1]
                            break
                        end = buf.find(b'\xff\xd9', start + 2)
                        if end < 0:
                            if start > 0:
                                del buf[:start]
                            # evita crescimento ilimitado se vier lixo
                            if len(buf) > 16 * 1024 * 1024:
                                del buf[:-2]
                            break
                        jpeg = bytes(buf[start:end + 2])
                        del buf[:end + 2]
                        if gen != self.gen:
                            return
                        if len(jpeg) > 64:
                            pump.push(jpeg, None)
            except Exception as exc:
                if gen == self.gen:
                    log('x11 %s: leitor encerrou: %s' % (self.xid, exc))
            finally:
                try:
                    if proc.stdout:
                        proc.stdout.close()
                except Exception:
                    pass
                if gen == self.gen:
                    # ffmpeg terminou sozinho (janela fechada/inválida): teardown + aviso.
                    self.running = False
                    if self.proc is proc:
                        self.proc = None
                    if self.pump is pump:
                        self.pump = None
                    try:
                        pump.stop()
                    except Exception:
                        pass
                    try:
                        code = proc.wait(timeout=1.0)
                    except Exception:
                        code = proc.poll()
                    self._emit_teardown(gen, 'source_lost', code)
                    try:
                        send_event(
                            'capture-source-lost',
                            source_id=self.stream_id, generation=gen,
                            width=out_w, height=out_h, format='image/jpeg',
                            handle=handle, code=code
                        )
                    except Exception:
                        pass

        self.reader = threading.Thread(target=reader, name='x11-%s' % self.xid, daemon=True)
        self.reader.start()
        lifecycle(
            'attached', self.stream_id, gen,
            out_w, out_h, 'image/jpeg', handle,
            window='%sx%s' % (geom['width'], geom['height']), fps=fps,
            capture_fps=capture_fps
        )
        log('x11 %s: ffmpeg iniciado %dx%d@%s (captura %dfps, janela %dx%d)' % (
            self.xid, out_w, out_h, 'livre' if fps == 0 else str(fps),
            capture_fps, geom['width'], geom['height']))

    def stop(self, reason='stop'):
        old_gen = self.gen
        self._emit_teardown(old_gen, reason)
        self.gen += 1
        self.running = False
        pump = self.pump
        self.pump = None
        if pump is not None:
            try:
                pump.stop()
            except Exception:
                pass
        proc = self.proc
        self.proc = None
        if proc is not None:
            try:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=0.8)
                    except Exception:
                        proc.kill()
                        try:
                            proc.wait(timeout=0.8)
                        except Exception:
                            pass
            except Exception:
                pass
            try:
                if proc.stdout:
                    proc.stdout.close()
            except Exception:
                pass
        reader = self.reader
        self.reader = None
        if reader is not None and reader is not threading.current_thread():
            try:
                reader.join(timeout=1.2)
            except Exception:
                pass
        self.active_profile = None
        self.active_geom = None
        self.active_handle = ''


# ---------------------------------------------------------------------------
# Enumeração de monitores / janelas
# ---------------------------------------------------------------------------

def atspi_extents(acc):
    try:
        r = Atspi.Component.get_extents(acc, Atspi.CoordType.SCREEN)
        if r:
            return int(r.x), int(r.y), int(r.width), int(r.height)
    except Exception:
        pass
    return None


def atspi_states(acc):
    out = set()
    try:
        ss = Atspi.Accessible.get_state_set(acc)
        if ss:
            for st in ss.get_states():
                try:
                    out.add(Atspi.StateType(st).value_nick)
                except Exception:
                    pass
    except Exception:
        pass
    return out


def list_monitors():
    monitors = []
    try:
        state = DBUS.conn.call_sync(
            'org.gnome.Mutter.DisplayConfig',
            '/org/gnome/Mutter/DisplayConfig',
            'org.gnome.Mutter.DisplayConfig',
            'GetCurrentState', None, None, Gio.DBusCallFlags.NONE, 2500, None
        ).unpack()
        raw_monitors = state[1] if len(state) > 1 else []
        logical = state[2] if len(state) > 2 else []
        info_by_connector = {}
        for entry in raw_monitors:
            try:
                ident, modes = entry[0], entry[1]
                connector = str(ident[0])
                modes_l = list(modes)
                cur = None
                for mode in modes_l:
                    try:
                        mode_props = mode[6] if len(mode) > 6 else {}
                        if isinstance(mode_props, dict) and mode_props.get('is-current'):
                            cur = mode
                            break
                    except Exception:
                        pass
                if cur is None and modes_l:
                    cur = modes_l[0]
                if cur is not None:
                    info_by_connector[connector] = {
                        'connector': connector,
                        'physW': int(cur[1]),
                        'physH': int(cur[2]),
                    }
            except Exception:
                pass
        idx = 0
        for lm in logical:
            try:
                x, y, scale, transform, primary, mon_refs, _props = lm
                scale = float(scale or 1.0)
                for ref in mon_refs:
                    connector = str(ref[0])
                    details = info_by_connector.get(connector, {})
                    pw = int(details.get('physW') or 0)
                    ph = int(details.get('physH') or 0)
                    if not pw or not ph:
                        continue
                    # O modo do DisplayConfig é físico; coordenadas lógicas
                    # são divididas pela escala do monitor.
                    lw = int(round(pw / scale))
                    lh = int(round(ph / scale))
                    if int(transform or 0) in (1, 3):
                        lw, lh = lh, lw
                    idx += 1
                    monitors.append({
                        'connector': connector,
                        'id': connector,
                        'index': idx,
                        'name': 'Monitor %d — %s (%dx%d)' % (idx, connector, lw, lh),
                        'x': int(x),
                        'y': int(y),
                        'width': lw,
                        'height': lh,
                        'scale': scale,
                        'primary': bool(primary),
                        'resolution': '%dx%d' % (lw, lh)
                    })
            except Exception:
                pass
    except Exception as exc:
        log('DisplayConfig falhou: %s' % exc)
    if not monitors:
        # fallback básico (sessão X11 ou DisplayConfig indisponível)
        try:
            out = subprocess.check_output(['xrandr', '--listmonitors'], stderr=subprocess.DEVNULL, timeout=2).decode('utf-8', 'replace')
            idx = 0
            for line in out.splitlines():
                m = re.search(r'(\d+)/\d+x(\d+)/\d+\+(\d+)\+(\d+)\s+(\S+)', line)
                if not m:
                    continue
                w, h, x, y, conn = int(m.group(1)), int(m.group(2)), int(m.group(3)), int(m.group(4)), m.group(5)
                idx += 1
                monitors.append({
                    'connector': conn, 'id': conn, 'index': idx,
                    'name': 'Monitor %d — %s (%dx%d)' % (idx, conn, w, h),
                    'x': x, 'y': y, 'width': w, 'height': h, 'scale': 1.0,
                    'primary': idx == 1, 'resolution': '%dx%d' % (w, h)
                })
        except Exception:
            pass
    if not monitors:
        monitors.append({
            'connector': 'screen', 'id': 'screen', 'index': 1,
            'name': 'Monitor 1 (1920x1080)', 'x': 0, 'y': 0,
            'width': 1920, 'height': 1080, 'scale': 1.0,
            'primary': True, 'resolution': '1920x1080'
        })
    return monitors


def get_shell_actors():
    actors = []
    try:
        desktop = Atspi.get_desktop(0)
        shell = None
        for i in range(Atspi.Accessible.get_child_count(desktop)):
            app = Atspi.Accessible.get_child_at_index(desktop, i)
            if app and Atspi.Accessible.get_name(app) == 'gnome-shell':
                shell = app
                break
        if not shell:
            return actors

        def find_group(acc, depth=0):
            if acc is None or depth > 7:
                return None
            try:
                name = Atspi.Accessible.get_name(acc) or ''
                role = Atspi.Accessible.get_role_name(acc)
            except Exception:
                return None
            if name == 'Window group' and role == 'panel':
                return acc
            cnt = 0
            try:
                cnt = Atspi.Accessible.get_child_count(acc)
            except Exception:
                pass
            # O grupo de janelas fica nos primeiros níveis da árvore do shell.
            for j in range(min(cnt, 12)):
                try:
                    child = Atspi.Accessible.get_child_at_index(acc, j)
                except Exception:
                    child = None
                found = find_group(child, depth + 1)
                if found is not None:
                    return found
            return None

        group = find_group(shell)
        if not group:
            return actors
        cnt = Atspi.Accessible.get_child_count(group)
        order = 0
        for j in range(cnt):
            try:
                ch = Atspi.Accessible.get_child_at_index(group, j)
            except Exception:
                ch = None
            if not ch:
                continue
            try:
                role = Atspi.Accessible.get_role_name(ch)
                name = Atspi.Accessible.get_name(ch) or ''
            except Exception:
                continue
            if name not in ('Wayland window', 'X11 window'):
                continue
            ext = atspi_extents(ch)
            if not ext:
                continue
            x, y, w, h = ext
            if w < 100 or h < 80:
                continue
            order += 1
            actors.append({'x': x, 'y': y, 'width': w, 'height': h, 'order': order, 'type': name})
    except Exception as exc:
        log('AT-SPI shell falhou: %s' % exc)
    return actors


def own_process_ids():
    """PIDs da árvore do Livecore (processo Tauri atual + auxiliar) para excluir a própria janela."""
    pids = set()
    try:
        pids.add(int(os.getpid()))
        pids.add(int(os.getppid()))
    except Exception:
        pass
    cur = os.getppid()
    for _ in range(6):
        try:
            stat = open('/proc/%d/stat' % cur, 'r').read()
            ppid = int(stat.rsplit(')', 1)[1].split()[1])
            if ppid <= 1 or ppid == cur:
                break
            pids.add(ppid)
            cur = ppid
        except Exception:
            break
    return pids


def is_own_window(app_name='', title='', pid=None):
    pids = own_process_ids()
    try:
        if pid is not None and int(pid) in pids:
            return True
    except Exception:
        pass
    name = str(app_name or '').strip().lower()
    ttl = str(title or '').strip().lower()
    if 'livecore' in name or name in ('livecore-studio', 'livecore studio'):
        return True
    if ttl in ('livecore studio', 'livecore studio — estúdio') or 'livecore studio' in ttl:
        return True
    return False


def get_app_frames():
    frames = []
    skip_apps = {'gnome-shell', 'gjs', 'mutter-x11-frames', 'xdg-desktop-portal-gnome', 'livecore-studio'}
    self_pid = os.getppid()
    try:
        desktop = Atspi.get_desktop(0)
        for i in range(Atspi.Accessible.get_child_count(desktop)):
            try:
                app = Atspi.Accessible.get_child_at_index(desktop, i)
                if not app:
                    continue
                app_name = str(Atspi.Accessible.get_name(app) or '')
                if app_name in skip_apps or 'livecore' in app_name.lower():
                    continue
                pid = None
                try:
                    pid = int(app.get_process_id())
                except Exception:
                    pass
                if pid and (pid == self_pid or pid in own_process_ids()) or is_own_window(app_name, '', pid):
                    continue
                cnt = min(Atspi.Accessible.get_child_count(app), 24)
                seen = set()
                for j in range(cnt):
                    try:
                        w = Atspi.Accessible.get_child_at_index(app, j)
                    except Exception:
                        w = None
                    if not w:
                        continue
                    try:
                        role = Atspi.Accessible.get_role_name(w)
                        title = (Atspi.Accessible.get_name(w) or '').strip()
                    except Exception:
                        continue
                    if role not in ('frame', 'window', 'dialog', 'alert'):
                        continue
                    if not title:
                        continue
                    ext = atspi_extents(w)
                    if not ext:
                        continue
                    x, y, fw, fh = ext
                    if fw < 120 or fh < 80:
                        continue
                    states = atspi_states(w)
                    if 'iconified' in states:
                        continue
                    key = (title, fw, fh)
                    if key in seen:
                        continue
                    seen.add(key)
                    frames.append({
                        'appName': app_name,
                        'title': title,
                        'pid': pid,
                        'width': fw,
                        'height': fh,
                        'ax': x, 'ay': y,
                        'showing': ('showing' in states),
                        'active': ('active' in states),
                        'role': role
                    })
            except Exception:
                pass
    except Exception as exc:
        log('AT-SPI apps falhou: %s' % exc)
    return frames


def read_xprop_value(xid, prop):
    try:
        out = subprocess.check_output(['xprop', '-id', xid, prop], stderr=subprocess.DEVNULL, timeout=1.5)
        return out.decode('utf-8', 'replace').strip()
    except Exception:
        return ''


def parse_xprop_string(text):
    if not text:
        return ''
    # remove prefixo "PROP(...) = "
    if '=' in text:
        text = text.split('=', 1)[1].strip()
    m = re.search(r'"((?:[^"\\]|\\.)*)"', text)
    if not m:
        return ''
    try:
        return bytes(m.group(1), 'utf-8').decode('unicode_escape')
    except Exception:
        return m.group(1)


def get_x11_windows():
    result = []
    try:
        root_prop = subprocess.check_output(
            ['xprop', '-root', '_NET_CLIENT_LIST'], stderr=subprocess.DEVNULL, timeout=1.5
        ).decode('utf-8', 'replace')
    except Exception:
        return result
    ids = re.findall(r'0x[0-9a-fA-F]+', root_prop.split('=', 1)[-1] if '=' in root_prop else root_prop)
    for raw_id in ids:
        try:
            xid_int = int(raw_id, 16)
            xid = hex(xid_int)
        except Exception:
            continue
        try:
            info = subprocess.check_output(
                ['xwininfo', '-id', xid], stderr=subprocess.DEVNULL, timeout=1.5
            ).decode('utf-8', 'replace')
        except Exception:
            continue
        if 'IsViewable' not in info:
            continue

        def grab(label):
            m = re.search(r'^\s*' + re.escape(label) + r':\s*(-?\d+)', info, re.MULTILINE)
            return int(m.group(1)) if m else 0

        x = grab('Absolute upper-left X')
        y = grab('Absolute upper-left Y')
        w = grab('Width')
        h = grab('Height')
        if w < 120 or h < 80:
            continue
        title = parse_xprop_string(read_xprop_value(xid, '_NET_WM_NAME'))
        if not title:
            title = parse_xprop_string(read_xprop_value(xid, 'WM_NAME'))
        if not title:
            continue
        cls_raw = read_xprop_value(xid, 'WM_CLASS')
        classes = re.findall(r'"([^"]*)"', cls_raw)
        app_name = classes[-1] if classes else (classes[0] if classes else '')
        state_raw = read_xprop_value(xid, '_NET_WM_STATE')
        if '_NET_WM_STATE_HIDDEN' in state_raw:
            continue
        pid = None
        pid_raw = read_xprop_value(xid, '_NET_WM_PID')
        mpid = re.search(r'=\s*(\d+)', pid_raw)
        if mpid:
            try:
                pid = int(mpid.group(1))
            except Exception:
                pass
        # Nunca lista a própria janela do Livecore (evita auto-espelhamento e
        # permite manter o app em tela cheia mostrando a cena sem capturá-lo).
        if is_own_window(app_name, title, pid):
            continue
        result.append({
            'xid': xid, 'xidInt': xid_int,
            'title': title, 'appName': app_name, 'pid': pid,
            'x': x, 'y': y, 'width': w, 'height': h,
            'fullscreen': '_NET_WM_STATE_FULLSCREEN' in state_raw
        })
    return result


def screencast_available():
    """True quando o ScreenCast do Mutter está no barramento (PipeWire)."""
    try:
        reply = DBUS.conn.call_sync(
            'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
            'NameHasOwner', GLib.Variant('(s)', (SC_NAME,)),
            None, Gio.DBusCallFlags.NONE, 1500, None
        )
        return bool(reply.unpack()[0])
    except Exception:
        return False


def window_capture_type(app, x11_id=None):
    """Escolhe 'crop' ou 'x11' para uma janela.

    'crop' reaproveita o stream PipeWire do monitor e recorta a geometria da
    janela no front-end (mesmo caminho das janelas Wayland nativas): não faz
    readback da superfície da janela, então não derruba o FPS de jogos
    Vulkan/XWayland (CS2). 'x11' usa ffmpeg x11grab -window_id (XGetImage) e
    fica apenas como fallback quando não há ScreenCast do Mutter disponível.
    """
    if not x11_id:
        return 'crop'
    mode = X11_WINDOW_CAPTURE
    if mode in ('x11', 'direct', 'off', '0', 'false'):
        return 'x11'
    if mode in ('crop', 'monitor', '1', 'true'):
        return 'crop'
    return 'crop' if screencast_available() else 'x11'


def make_window_source(app, title, app_name, pid, rect, mon, capture_type, x11_id=None, stable='', stable_id=None):
    x, y, w, h = rect
    if w < 80 or h < 60:
        return None
    # monitor que contém a maior parte da janela
    if mon is None:
        best = 0
        for ms in app.monitors.values():
            m = ms.info
            ix = min(x + w, m['x'] + m['width']) - max(x, m['x'])
            iy = min(y + h, m['y'] + m['height']) - max(y, m['y'])
            area = max(0, ix) * max(0, iy)
            if area > best:
                best = area
                mon = m
    if mon is None:
        return None
    # recorte visível dentro do monitor
    cx1 = max(x, mon['x'])
    cy1 = max(y, mon['y'])
    cx2 = min(x + w, mon['x'] + mon['width'])
    cy2 = min(y + h, mon['y'] + mon['height'])
    if cx2 - cx1 < 40 or cy2 - cy1 < 40:
        return None
    crop = {'x': cx1, 'y': cy1, 'w': cx2 - cx1, 'h': cy2 - cy1}

    label_title = title.strip() or app_name or 'Janela'
    # nome amigável sem repetir app quando o título já é o app
    name = label_title
    if app_name and app_name.lower() not in label_title.lower() and app_name not in ('cs2',):
        app_label = app_name.replace('-client', ' Client') if app_name.endswith('-client') else app_name
        # não alonga demais títulos de navegador
        if len(label_title) < 48:
            name = '%s — %s' % (label_title, app_label)

    hay = '%s %s %s' % (title, app_name, x11_id or '')
    kind = 'game' if GAME_RE.search(hay) else 'window'
    slug_src = '%s|%s|%s|%s|%s|%s|%s' % (app_name, title, pid, x, y, w, h)
    slug = hashlib.sha1(slug_src.encode('utf-8', 'replace')).hexdigest()[:8]
    if x11_id:
        if capture_type == 'x11':
            sid = 'window:x11:%s' % x11_id
            preview_stream = 'x11:%s' % x11_id
        else:
            # Janela X11/XWayland capturada por recorte do monitor: o XID é
            # estável mesmo se a janela mudar de posição/tamanho.
            sid = 'window:x11crop:%s' % x11_id
            preview_stream = 'monitor:%s' % mon['connector']
    else:
        sid = stable_id or ('window:wl:%s:%s:%s' % (pid or 0, slug, stable or 'w'))
        preview_stream = 'monitor:%s' % mon['connector']

    return {
        'id': sid,
        'name': name,
        'title': label_title,
        'appName': app_name,
        'pid': pid,
        'kind': kind,
        'captureType': capture_type,   # 'x11' ou 'crop'
        'x11Id': x11_id or '',
        'monitorId': mon['connector'],
        'monitorX': mon['x'],
        'monitorY': mon['y'],
        'monitorW': mon['width'],
        'monitorH': mon['height'],
        'x': x, 'y': y, 'width': w, 'height': h,
        'rect': crop,
        'previewStreamId': preview_stream,
        'captureStreamId': ('x11:%s' % x11_id) if capture_type == 'x11' else ('monitor:%s' % mon['connector']),
        'resolution': '%dx%d' % (w, h)
    }


def enumerate_sources(app, preview=False):
    monitors = list_monitors()
    app._wl_used = set()
    # atualiza / cria MonitorStreams
    by_conn = {m['connector']: m for m in monitors}
    for c, m in by_conn.items():
        ms = app.monitors.get(c)
        if ms is None:
            ms = MonitorStream(app, m)
            app.monitors[c] = ms
        else:
            ms.update_info(m)

    if preview:
        app.preview_active = True

    windows = []
    actors = get_shell_actors()
    x11wins = get_x11_windows()
    x11_actor_used = set()

    # 1) Janelas X11/XWayland: com o ScreenCast do Mutter disponível, usa o
    #    mesmo caminho das janelas Wayland nativas ('crop': stream do monitor
    #    via PipeWire + recorte da geometria no front-end). O ffmpeg x11grab
    #    só é usado como fallback: em jogos Vulkan (CS2) o XGetImage por
    #    quadro prende o present da swapchain e derruba o FPS (300 -> 80).
    for xw in x11wins:
        matched_actor = None
        for ai, act in enumerate(actors):
            if ai in x11_actor_used:
                continue
            if abs(act['x'] - xw['x']) <= 2 and abs(act['y'] - xw['y']) <= 2 and \
               abs(act['width'] - xw['width']) <= 2 and abs(act['height'] - xw['height']) <= 2:
                matched_actor = ai
                break
        if matched_actor is not None:
            x11_actor_used.add(matched_actor)
        ctype = window_capture_type(app, xw['xid'])

        src = make_window_source(
            app, xw['title'], xw['appName'], xw['pid'],
            (xw['x'], xw['y'], xw['width'], xw['height']),
            None, ctype, x11_id=xw['xid'], stable='x11'
        )
        if src:
            windows.append(src)
            # Preview via x11grab somente para janelas que realmente capturam
            # via 'x11'. No modo 'crop' o preview vem do stream do monitor;
            # iniciar um X11Stream aqui abriria um ffmpeg x11grab na janela do
            # jogo só por abrir o diálogo de fontes.
            if ctype == 'x11' and app.preview_active:
                st = app.x11_streams.get(xw['xid'])
                if st is None:
                    st = X11Stream(app, xw['xid'], src)
                    app.x11_streams[xw['xid']] = st
                else:
                    st.update_geom(src)
                st.preview_requested = True

    # 2) Janelas Wayland nativas: posição vem dos atores do gnome-shell;
    #    título/tamanho vêm da árvore AT-SPI de cada aplicativo.
    frames = get_app_frames()
    used_actors = set(x11_actor_used)
    matched_frames = set()
    # primeiro casamento exato, depois com sombra/CSD de 28px por lado
    for mode in ('exact', 'shadow'):
        for fi, fr in enumerate(frames):
            if fi in matched_frames:
                continue
            best = None
            for ai, act in enumerate(actors):
                if ai in used_actors:
                    continue
                if mode == 'exact':
                    if act['width'] == fr['width'] and act['height'] == fr['height']:
                        best = ai
                        break
                else:
                    if act['width'] - 56 == fr['width'] and act['height'] - 56 == fr['height']:
                        if best is None:
                            best = ai
            if best is None:
                continue
            act = actors[best]
            if mode == 'exact':
                rect = (act['x'], act['y'], act['width'], act['height'])
            else:
                rect = (act['x'] + 28, act['y'] + 28, act['width'] - 56, act['height'] - 56)
            used_actors.add(best)
            matched_frames.add(fi)
            stable_id = app.wayland_window_id(fr.get('pid'), fr.get('appName') or '', fr.get('title') or '', rect)
            src = make_window_source(
                app, fr['title'], fr['appName'], fr['pid'], rect, None, 'crop',
                stable='wl', stable_id=stable_id
            )
            if src:
                windows.append(src)

    now = time.time()
    app.wl_windows = [
        e for e in app.wl_windows
        if e['id'] in app._wl_used or (now - e.get('last_seen', now)) < 30
    ]

    # completa preview dos streams X11; quem não está mais aberto perde preview
    current_x11 = set()
    for w in windows:
        if w.get('captureType') == 'x11' and w.get('x11Id'):
            current_x11.add(w['x11Id'])
    for xid, st in list(app.x11_streams.items()):
        if xid not in current_x11 and st.preview_requested:
            st.preview_requested = False
            st.reconcile()
        elif app.preview_active and xid in current_x11:
            st.preview_requested = True

    # Reconcilia streams de monitor (preview e/ou capturas ativas)
    for ms in app.monitors.values():
        ms.preview_requested = bool(app.preview_active)
        ms.reconcile()
    # Reconcilia streams X11 (preview e/ou capturas ativas)
    for st in app.x11_streams.values():
        st.reconcile()

    # ordena monitores primeiro, depois janelas por tipo (jogo antes) e nome
    windows.sort(key=lambda w: (0 if w['kind'] == 'game' else 1, w['name'].lower()))
    return {'monitors': monitors, 'windows': windows, 'preview': bool(app.preview_active)}


# ---------------------------------------------------------------------------
# Aplicação / comandos
# ---------------------------------------------------------------------------

class CaptureApp(object):
    def __init__(self):
        self.monitors = {}
        self.portals = {}
        self.x11_streams = {}
        self.stream_map = {}
        self.preview_active = False
        self.shutting_down = False
        # IDs estáveis para janelas Wayland durante a sessão do auxiliar, para
        # que a atualização automática do diálogo não perca seleções quando o
        # título ou a posição da janela mudarem.
        self.wl_windows = []
        self.wl_id_seq = 0
        self._wl_used = set()

    def wayland_window_id(self, pid, app_name, title, rect):
        x, y, w, h = [float(v) for v in rect]
        best = None
        best_score = 0.0
        for entry in self.wl_windows:
            if entry['id'] in self._wl_used:
                continue
            if entry.get('pid') != pid or entry.get('appName') != app_name:
                continue
            ex, ey, ew, eh = entry.get('rect') or (0, 0, 0, 0)
            ix1 = max(x, ex)
            iy1 = max(y, ey)
            ix2 = min(x + w, ex + ew)
            iy2 = min(y + h, ey + eh)
            inter = max(0.0, ix2 - ix1) * max(0.0, iy2 - iy1)
            union = max(1.0, w * h + ew * eh - inter)
            iou = inter / union
            same_title = entry.get('title') == title
            score = iou + (0.6 if same_title else 0.0)
            if (iou >= 0.5 or same_title) and score > best_score:
                best = entry
                best_score = score
        now = time.time()
        if best is None:
            self.wl_id_seq += 1
            best = {
                'id': 'window:wl:%s:%d' % (pid or 0, self.wl_id_seq),
                'pid': pid,
                'appName': app_name,
                'title': title,
                'rect': (x, y, w, h),
                'last_seen': now
            }
            self.wl_windows.append(best)
        else:
            best['title'] = title
            best['rect'] = (x, y, w, h)
            best['last_seen'] = now
        self._wl_used.add(best['id'])
        return best['id']

    def info(self):
        needed = ['pipewiresrc', 'videoconvert', 'videoscale', 'capfilter', 'jpegenc', 'appsink']
        needed = ['pipewiresrc', 'videoconvert', 'videoscale', 'capsfilter', 'jpegenc', 'appsink']
        missing = [n for n in needed if Gst.ElementFactory.find(n) is None]
        portal_pub = PORTAL.public() if PORTAL else {'available': False, 'error': 'portal não inicializado'}
        return {
            'helper': 'capture-helper',
            'backend': BACKEND if (PORTAL and PORTAL.available) else 'mutter-screencast',
            'portal': portal_pub,
            'gst': {
                'version': Gst.version_string(),
                'missing': missing,
                'pipewiresrc': 'pipewiresrc' not in missing,
                'appsink': 'appsink' not in missing,
            },
            'outputFps': OUTPUT_FPS,
            'activeStreams': len(self.portals) + sum(len(m.capture_clients) for m in self.monitors.values()),
            'restoreTokenSupport': bool(PORTAL and PORTAL.supports_restore_token),
        }

    def portal_sources(self, restore_keys=None):
        mons = list_monitors()
        # Cartões de monitor também passam pelo seletor do portal (MONITOR),
        # garantindo captura direta via PipeWire sem o ScreenCast privado.
        wins = portal_selector_entries(restore_keys)
        return {
            'monitors': mons,
            'windows': wins,
            'portal': PORTAL.public() if PORTAL else {'available': False},
            'preview': False,
            'selectorMode': 'xdg-desktop-portal',
            'backend': BACKEND,
            'note': 'Captura de tela/janela via XDG Desktop Portal ScreenCast + PipeWire',
        }

    def handle_command(self, msg):
        req_id = msg.get('id')
        cmd = msg.get('cmd')
        try:
            if cmd == 'ping':
                send_response(req_id, True, pong=True, info=self.info())
            elif cmd == 'info':
                send_response(req_id, True, info=self.info(), portal=PORTAL.public() if PORTAL else {})
            elif cmd == 'sources':
                preview = bool(msg.get('preview'))
                restore_keys = msg.get('restoreKeys') or []
                if PORTAL and PORTAL.available:
                    data = self.portal_sources(restore_keys=restore_keys)
                else:
                    data = enumerate_sources(self, preview=preview)
                send_response(req_id, True, **data)
            elif cmd == 'preview_stop':
                self.preview_active = False
                for ms in self.monitors.values():
                    ms.preview_requested = False
                    ms.reconcile()
                for st in self.x11_streams.values():
                    st.preview_requested = False
                    st.reconcile()
                send_response(req_id, True)
            elif cmd == 'acquire':
                self.cmd_acquire(req_id, msg)
            elif cmd == 'tune':
                fps = clamp(msg.get('fps', 0) or OUTPUT_FPS, 1, OUTPUT_FPS)
                suspend = bool(msg.get('suspend'))
                stream_id = str(msg.get('streamId') or '')
                applied = []
                suspended = []
                for pst in list(self.portals.values()):
                    if stream_id and pst.stream_id != stream_id:
                        continue
                    pst.set_rate(fps)
                    if suspend:
                        if pst.suspend():
                            suspended.append(pst.stream_id)
                    elif pst.resume() or pst.running:
                        applied.append(pst.stream_id)
                for ms in list(self.monitors.values()):
                    if stream_id and ms.stream_id != stream_id:
                        continue
                    if ms.set_rate(fps):
                        applied.append(ms.stream_id)
                send_response(req_id, True, fps=fps, applied=applied, suspended=suspended, suspend=suspend)
            elif cmd == 'release':
                self.cmd_release(req_id, msg)
            elif cmd == 'status':
                self.cmd_status(req_id)
            elif cmd == 'shutdown':
                send_response(req_id, True)
                self.shutdown()
            else:
                send_response(req_id, False, error='comando desconhecido: %s' % cmd)
        except Exception as exc:
            import traceback
            log('erro no comando %s: %s\n%s' % (cmd, exc, traceback.format_exc()))
            try:
                send_response(req_id, False, error=str(exc))
            except Exception:
                pass
        return False

    def cmd_acquire(self, req_id, msg):
        client_id = str(msg.get('clientId') or '')
        target = msg.get('target') or {}
        profile = msg.get('profile') or DEFAULT_CAPTURE_PROFILE
        if not client_id:
            raise ValueError('clientId obrigatório')
        ctype = str(target.get('captureType') or '').strip().lower()
        # Caminho principal: XDG Desktop Portal ScreenCast + PipeWire (cobre
        # monitores, janelas e o seletor unificado; restore_token injetado pelo Rust).
        portal_opt_out = str(os.environ.get('LIVECORE_CAPTURE_PORTAL', '1')).strip().lower() in ('0', 'off', 'false', 'no', 'legacy')
        if PORTAL and PORTAL.available and not portal_opt_out and ctype not in ('camera', 'webcam', 'v4l2', 'capture-card'):
            old = self.portals.pop(client_id, None)
            if old is not None:
                try:
                    old.stop(reason='reacquire')
                except Exception:
                    pass
            types = resolve_portal_types(target)
            target = dict(target)
            target['portalTypes'] = int(types)
            restore_token = str(msg.get('restoreToken') or target.get('restoreToken') or '')
            token_key = str(msg.get('tokenKey') or target.get('portalTokenKey') or ('portal:%d' % types))
            target['portalTokenKey'] = token_key
            pst = PortalStream(self, client_id, req_id, profile, target, restore_token=restore_token)
            self.portals[client_id] = pst
            pst.start()
            return
        if ctype not in ('x11', 'crop'):
            ctype = window_capture_type(self, target.get('x11Id'))
        if ctype == 'x11' and target.get('x11Id'):
            xid = X11Stream.norm_xid(target.get('x11Id'))
            st = self.x11_streams.get(xid)
            geom = {
                'x': target.get('x'), 'y': target.get('y'),
                'width': target.get('width'), 'height': target.get('height'),
                'title': target.get('title') or target.get('name')
            }
            if st is None:
                st = X11Stream(self, xid, geom)
                self.x11_streams[xid] = st
            else:
                st.update_geom(geom)
            st.capture_clients[client_id] = {'profile': profile}
            desired = st.reconcile()
            send_response(
                req_id, True,
                streamId=st.stream_id,
                sourceId=st.stream_id,
                generation=st.gen,
                format='image/jpeg',
                handle=st.active_handle or st._handle(),
                width=desired['width'], height=desired['height'],
                fps=desired['fps'],
                captureType='x11',
                sourceWidth=st.geom['width'], sourceHeight=st.geom['height']
            )
            return
        connector = target.get('monitorId') or target.get('connector')
        if not connector:
            # sem monitor explícito: usa o primeiro monitor disponível
            connector = next(iter(self.monitors.keys()), 'DP-2')
        ms = self.monitors.get(connector)
        if ms is None:
            mons = list_monitors()
            info = next((m for m in mons if m['connector'] == connector), mons[0])
            ms = MonitorStream(self, info)
            self.monitors[ms.connector] = ms
        ms.capture_clients[client_id] = {'profile': profile}
        desired = ms.reconcile()
        send_response(
            req_id, True,
            streamId=ms.stream_id,
            sourceId=ms.stream_id,
            generation=ms.gen,
            format='image/jpeg',
            handle=ms.active_handle or (str(ms.pw_node) if ms.pw_node is not None else (ms.stream_path or ms.session_path or '')),
            width=desired['width'], height=desired['height'],
            fps=desired['fps'],
            captureType='crop',
            sourceWidth=ms.width, sourceHeight=ms.height,
            monitor={'connector': ms.connector, 'x': ms.x, 'y': ms.y,
                     'width': ms.width, 'height': ms.height}
        )

    def cmd_release(self, req_id, msg):
        client_id = str(msg.get('clientId') or '')
        stream_id = str(msg.get('streamId') or '')
        removed = False
        for cid, obj in list(self.portals.items()):
            if cid != client_id and (not stream_id or getattr(obj, 'stream_id', '') != stream_id):
                continue
            if stream_id and getattr(obj, 'stream_id', '') != stream_id:
                continue
            self.portals.pop(cid, None)
            try:
                obj.stop(reason='release')
            except Exception as exc:
                log('erro ao liberar stream do portal %s: %s' % (stream_id or cid, exc))
            removed = True
        for ms in self.monitors.values():
            if client_id in ms.capture_clients:
                if not stream_id or ms.stream_id == stream_id:
                    ms.capture_clients.pop(client_id, None)
                    ms.reconcile()
                    removed = True
        for st in self.x11_streams.values():
            if client_id in st.capture_clients:
                if not stream_id or st.stream_id == stream_id:
                    st.capture_clients.pop(client_id, None)
                    st.reconcile()
                    removed = True
        send_response(req_id, True, removed=removed)

    def cmd_status(self, req_id):
        portals = []
        for pst in self.portals.values():
            portals.append({
                'clientId': pst.client_id, 'streamId': pst.stream_id,
                'generation': pst.generation, 'running': pst.running,
                'started': pst.responded and pst.running, 'nodeId': pst.node_id,
                'pwSerial': pst.pw_serial, 'sessionHandle': pst.session_handle,
                'sourceType': pst.source_type, 'handle': pst.handle,
                'suspended': bool(pst.suspended),
                'width': pst.width, 'height': pst.height,
                'frames': pst.frames_sent, 'lastError': pst.last_error,
            })
        mons = []
        for ms in self.monitors.values():
            mons.append({
                'connector': ms.connector, 'streamId': ms.stream_id,
                'generation': ms.gen, 'running': ms.running,
                'profile': ms.active_profile, 'clients': len(ms.capture_clients),
                'preview': ms.preview_requested, 'error': ms.last_start_error,
                'handle': ms.active_handle or (str(ms.pw_node) if ms.pw_node is not None else (ms.stream_path or ''))
            })
        x11 = []
        for st in self.x11_streams.values():
            x11.append({
                'xid': st.xid, 'streamId': st.stream_id,
                'generation': st.gen, 'running': st.running,
                'profile': st.active_profile, 'clients': len(st.capture_clients),
                'preview': st.preview_requested, 'error': st.last_start_error,
                'handle': st.active_handle
            })
        send_response(req_id, True, monitors=mons, x11=x11, portals=portals,
                      preview=self.preview_active, info=self.info())

    def shutdown(self):
        if self.shutting_down:
            return
        self.shutting_down = True
        self.preview_active = False
        for pst in list(self.portals.values()):
            try:
                pst.stop(reason='shutdown')
            except Exception:
                pass
        self.portals.clear()
        for ms in list(self.monitors.values()):
            try:
                ms.stop()
            except Exception:
                pass
        for st in list(self.x11_streams.values()):
            try:
                st.stop()
            except Exception:
                pass
        GLib.timeout_add(120, lambda: (self.loop.quit(), False)[1])

    def on_pw_added(self, _conn, _sender, obj_path, _iface, _signal, params):
        entry = self.stream_map.get(obj_path)
        if not entry:
            return
        ms, gen = entry
        try:
            node_id = params.unpack()[0]
        except Exception as exc:
            log('PipeWireStreamAdded inválido: %s' % exc)
            return
        try:
            ms.on_pw_added(gen, int(node_id))
        except Exception as exc:
            log('erro ao tratar PipeWireStreamAdded: %s' % exc)

    def run(self):
        self.loop = GLib.MainLoop()
        DBUS.conn.signal_subscribe(
            SC_NAME, 'org.gnome.Mutter.ScreenCast.Stream',
            'PipeWireStreamAdded', None, None,
            Gio.DBusSignalFlags.NONE, self.on_pw_added
        )

        def stdin_thread():
            pending = b''
            try:
                while True:
                    chunk = os.read(0, 65536)
                    if not chunk:
                        break
                    pending += chunk
                    while True:
                        nl = pending.find(b'\n')
                        if nl < 0:
                            break
                        raw = pending[:nl].strip()
                        pending = pending[nl + 1:]
                        if not raw:
                            continue
                        try:
                            msg = json.loads(raw.decode('utf-8', 'replace'))
                        except Exception as exc:
                            log('JSON inválido: %s' % exc)
                            continue
                        GLib.idle_add(self.handle_command, msg)
            except Exception as exc:
                log('stdin encerrou: %s' % exc)
            GLib.idle_add(self.shutdown)

        t = threading.Thread(target=stdin_thread, name='stdin-reader', daemon=True)
        t.start()
        self.loop.run()


def main():
    global DBUS, PORTAL
    try:
        DBUS = DBus()
    except Exception as exc:
        log('não foi possível conectar ao barramento da sessão: %s' % exc)
        # responde falhas para qualquer comando recebido
        def fail_loop():
            for raw in sys.stdin.buffer:
                try:
                    msg = json.loads(raw.decode('utf-8', 'replace'))
                    send_response(msg.get('id'), False, error='D-Bus indisponível: %s' % exc)
                except Exception:
                    pass
        fail_loop()
        return 1
    try:
        PORTAL = Portal(DBUS.conn)
    except Exception as exc:
        log('falha ao inicializar Portal: %s' % exc)
        PORTAL = None
    if CAPTURE_DEBUG:
        log('portal: %s' % json.dumps((PORTAL.public() if PORTAL else {'available': False}), ensure_ascii=False))
    app = CaptureApp()

    def _on_signal(_signum, _frame):
        try:
            GLib.idle_add(app.shutdown)
        except Exception:
            pass

    try:
        signal.signal(signal.SIGTERM, _on_signal)
        signal.signal(signal.SIGINT, _on_signal)
    except Exception:
        pass
    app.run()
    return 0


if __name__ == '__main__':
    sys.exit(main())
