"""Runs a built Keybard Overlay for an end-to-end test: windows parked off-screen, its own
port and data folder, and Chromium's DevTools protocol to look inside its web views.

Nothing here shows a window, moves the mouse, takes the focus or reads the screen: pictures
come from the web views themselves. Boards are opened only when a test names a serial.
"""
import ctypes
import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from ctypes import wintypes
from pathlib import Path

import base64
import itertools

import websocket  # websocket-client

ROOT = Path(__file__).resolve().parents[2]
TARGET = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target'))
EXE = Path(os.environ.get('KEYBARD_OVERLAY_EXE', TARGET / 'debug' / 'keybard-overlay.exe'))
user32 = ctypes.WinDLL('user32', use_last_error=True)
user32.GetForegroundWindow.restype = wintypes.HWND
# Real pixels, not coordinates scaled for a program that ignores the display scale.
user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_EX_LAYERED, WS_EX_NOACTIVATE = 0x8, 0x20, 0x80000, 0x08000000


def free_port():
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


def windows_of(pid):
    """Top-level windows of a process: {title: dict(rect, visible, exstyle)}."""
    found = {}

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def each(hwnd, _):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid:
            title = ctypes.create_unicode_buffer(256)
            user32.GetWindowTextW(hwnd, title, 256)
            rect = wintypes.RECT()
            user32.GetWindowRect(hwnd, ctypes.byref(rect))
            if title.value:
                found[title.value] = dict(rect=(rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top),
                                          visible=bool(user32.IsWindowVisible(hwnd)),
                                          exstyle=user32.GetWindowLongW(hwnd, -20) & 0xFFFFFFFF, hwnd=hwnd)
        return True
    user32.EnumWindows(each, 0)
    return found


def remove_folder(path):
    """Deletes a test's folder. The web view's processes let go of their files a moment after the app exits."""
    for _ in range(20):
        shutil.rmtree(path, ignore_errors=True)
        if not Path(path).exists(): return
        time.sleep(0.25)


class Overlay:
    def __init__(self, *args, port=None, data=None, serials=('none',), demo=True, wait=True, exe=None, env=None):
        self.port = port or free_port()
        self.debug_port = free_port()
        self.own_data = data is None
        self.data = Path(data or tempfile.mkdtemp(prefix='kbo-e2e-'))
        self.url = f'http://127.0.0.1:{self.port}'
        self.log_path = self.data / f'log-{self.port}-{time.time_ns()}.txt'
        self.log_file = open(self.log_path, 'w', encoding='utf-8', errors='replace')
        command = [str(exe or EXE), '--port', str(self.port), '--data-dir', str(self.data), '--offscreen', '--no-open']
        for serial in serials: command += ['--only-serial', serial]
        if demo: command.append('--demo-pointing')
        env = dict(os.environ, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f'--remote-debugging-port={self.debug_port}', **(env or {}))
        self.focus_before = user32.GetForegroundWindow()
        self.started = time.monotonic()
        self.process = subprocess.Popen(command + list(args), stdin=subprocess.PIPE, stdout=self.log_file, stderr=subprocess.STDOUT, env=env)
        self.views = {}
        if wait: self.wait_ready()

    def wait_ready(self, timeout=30):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.process.poll() is not None: raise RuntimeError(f'Overlay exited early ({self.process.returncode}): {self.log()}')
            try:
                self.bootstrap = self.get('/api/host/bootstrap')[1]
                self.token = self.bootstrap['token']
                return
            except (OSError, ValueError, KeyError, TypeError): time.sleep(0.1)
        raise TimeoutError(self.log())

    def log(self):
        if not self.log_file.closed: self.log_file.flush()
        return self.log_path.read_text(encoding='utf-8', errors='replace')

    def wait_log(self, text, timeout=10):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if text in self.log(): return True
            time.sleep(0.05)
        raise TimeoutError(f'{text!r} not in log:\n{self.log()}')

    def request(self, path, data=None, headers=None, method=None):
        """(status, parsed JSON or text, response headers), sent as a plain local program would."""
        request = urllib.request.Request(self.url + path, data=None if data is None else json.dumps(data).encode(), headers=headers or {}, method=method)
        if data is not None: request.add_header('Content-Type', 'application/json')
        try:
            with urllib.request.urlopen(request, timeout=5) as r: status, body, got = r.status, r.read(), r.headers
        except urllib.error.HTTPError as e: status, body, got = e.code, e.read(), e.headers
        try: return status, json.loads(body), got
        except ValueError: return status, body.decode('utf-8', 'replace'), got

    def get(self, path, **headers): return self.request(path, headers=headers)

    def post(self, path, data, token=True, **headers):
        if token: headers['X-Keybard-Token'] = self.token
        return self.request(path, data, headers)

    def state(self): return self.get('/api/host/state')[1]

    def until(self, check, timeout=8, what='condition'):
        deadline = time.monotonic() + timeout
        while True:
            value = check()
            if value: return value
            if time.monotonic() > deadline: raise TimeoutError(f'{what}: {value!r}\n{self.log()[-2000:]}')
            time.sleep(0.05)

    def menu(self, entry):
        """Chooses a menu entry by id, the way a click on the real menu would."""
        self.process.stdin.write(f'menu {entry}\n'.encode()); self.process.stdin.flush()

    def windows(self): return windows_of(self.process.pid)

    def page(self, part, timeout=15):
        """The web view whose address contains `part`, through the DevTools protocol."""
        deadline = time.monotonic() + timeout
        while True:
            try:
                with urllib.request.urlopen(f'http://127.0.0.1:{self.debug_port}/json', timeout=2) as r: targets = json.load(r)
            except (OSError, ValueError): targets = []
            for target in targets:
                if target.get('type') == 'page' and part in target.get('url', ''):
                    key = target['id']
                    if key not in self.views: self.views[key] = View(target['webSocketDebuggerUrl'])
                    return self.views[key]
            if time.monotonic() > deadline: raise TimeoutError(f'no web view at {part}: {[t.get("url") for t in targets]}')
            time.sleep(0.2)

    def quit(self, timeout=15):
        """Quit from the tray menu; returns the exit code."""
        if self.process.poll() is None:
            try:
                self.process.stdin.write(b'quit\n'); self.process.stdin.flush()
            except OSError: pass
        try: code = self.process.wait(timeout)
        except subprocess.TimeoutExpired:
            self.process.kill(); code = None
        self.close()
        return code

    def close(self):
        for view in self.views.values(): view.close()
        self.views = {}
        if self.process.poll() is None: self.process.kill(); self.process.wait(10)
        self.log_file.close()

    def cleanup(self):
        self.close()
        if self.own_data: remove_folder(self.data)


class View:
    """One web view, driven over the DevTools protocol: scripts, synthetic mouse input that
    goes to the page alone (the real pointer never moves), and pictures drawn by the web view."""

    def __init__(self, url):
        self.socket = websocket.create_connection(url, timeout=20, suppress_origin=True)
        self.ids = itertools.count(1)

    def call(self, method, **params):
        wanted = next(self.ids)
        self.socket.send(json.dumps(dict(id=wanted, method=method, params=params)))
        while True:
            message = json.loads(self.socket.recv())
            if message.get('id') == wanted:
                if 'error' in message: raise RuntimeError(f'{method}: {message["error"]}')
                return message.get('result', {})

    def evaluate(self, function, arg=None):
        """Calls a JavaScript function (given as source) with one JSON argument; promises are awaited."""
        result = self.call('Runtime.evaluate', expression=f'({function})({json.dumps(arg)})', awaitPromise=True, returnByValue=True)
        if 'exceptionDetails' in result: raise RuntimeError(result['exceptionDetails'].get('exception', {}).get('description') or str(result['exceptionDetails']))
        return result['result'].get('value')

    def wait_for(self, function, arg=None, timeout=10):
        deadline = time.monotonic() + timeout
        while True:
            value = self.evaluate(function, arg)
            if value: return value
            if time.monotonic() > deadline: raise TimeoutError(f'{function} stayed {value!r}')
            time.sleep(0.05)

    @property
    def url(self): return self.evaluate('() => location.href')

    def center(self, selector):
        box = self.evaluate('s => { const r = document.querySelector(s).getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; }', selector)
        return box[0], box[1]

    def mouse(self, kind, x, y, buttons=0):
        self.call('Input.dispatchMouseEvent', type=kind, x=x, y=y, button='left' if kind != 'mouseMoved' else 'none',
                  buttons=buttons, clickCount=1 if kind != 'mouseMoved' else 0)

    def click(self, selector):
        # The page may still be loading when a test reaches for it.
        self.wait_for('s => !!document.querySelector(s)', selector)
        x, y = self.center(selector)
        self.mouse('mouseMoved', x, y); self.mouse('mousePressed', x, y, 1); self.mouse('mouseReleased', x, y)

    def color_scheme(self, scheme):
        self.call('Emulation.setEmulatedMedia', features=[dict(name='prefers-color-scheme', value=scheme)])

    def viewport(self, width, height, scale=1):
        """Lays the page out as on a screen at this size in CSS pixels and this page scale
        (off-screen, the web view's own scale differs)."""
        self.call('Emulation.setDeviceMetricsOverride', width=width, height=height, deviceScaleFactor=scale, mobile=False)

    def real_viewport(self):
        self.call('Emulation.clearDeviceMetricsOverride')

    def screenshot(self, path):
        data = self.call('Page.captureScreenshot', format='png')['data']
        Path(path).write_bytes(base64.b64decode(data))

    def close(self):
        try: self.socket.close()
        except Exception: pass
