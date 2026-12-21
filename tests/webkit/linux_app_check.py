"""Runs the Linux build of the app (WebKitGTK) on a virtual display and checks, from pictures of
that display, that the overlay's legends are painted inside its keys.

    xvfb-run -a -s "-screen 0 1600x900x24" dbus-run-session -- \
        python3 tests/webkit/linux_app_check.py --exe target/debug/keybard-overlay --out <folder>

It needs no board (the app's own illustration board is drawn) and shows nothing on a real
screen: everything happens on Xvfb's display. Needs xdotool, ImageMagick's `import` and
Pillow.

How it tells where legends are painted without looking inside the web view: one picture of
the overlay as it is, then one with every legend hidden (the practice command Keybard's
Trainer uses, which the app forgets by itself after 2.5 s). Where the two differ is legend
ink. The keys' places come from the board in the app's state and the overlay window's place,
with the same arithmetic the page uses to fit its drawing.
"""
import argparse
import io
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

from PIL import Image, ImageChops

PORT = 5396


def get(path):
    with urllib.request.urlopen(f'http://127.0.0.1:{PORT}{path}', timeout=3) as r: return json.load(r)


def post(path, body, token):
    request = urllib.request.Request(f'http://127.0.0.1:{PORT}{path}', data=json.dumps(body).encode(),
                                     headers={'Content-Type': 'application/json', 'X-Keybard-Token': token})
    with urllib.request.urlopen(request, timeout=3) as r: return r.status


def grab():
    return Image.open(io.BytesIO(subprocess.run(['import', '-window', 'root', 'png:-'], capture_output=True, check=True).stdout)).convert('RGB')


def window(title, small=False):
    ids = subprocess.run(['xdotool', 'search', '--name', title], capture_output=True, text=True).stdout.split()
    for wid in ids:
        geometry = subprocess.run(['xdotool', 'getwindowgeometry', '--shell', wid], capture_output=True, text=True).stdout
        values = dict(line.split('=') for line in geometry.split() if '=' in line)
        if (int(values.get('WIDTH', 0)) > 300) != small and int(values.get('WIDTH', 0)) > 20: return {k: int(values[k]) for k in ('X', 'Y', 'WIDTH', 'HEIGHT')}
    return None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--exe', required=True)
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--serial', default='none', help='the one test board to read; without it the illustration board is drawn')
    parser.add_argument('--name', default='linux-webkitgtk')
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    data = tempfile.mkdtemp(prefix='kbo-linux-')
    env = dict(os.environ, GDK_BACKEND='x11', WEBKIT_DISABLE_COMPOSITING_MODE='1', LIBGL_ALWAYS_SOFTWARE='1')
    env.pop('WAYLAND_DISPLAY', None)
    log = open(args.out / 'linux-app.log', 'w')
    app = subprocess.Popen([args.exe, '--port', str(PORT), '--data-dir', data, '--only-serial', args.serial, '--no-open'] + (['--demo-pointing'] if args.serial == 'none' else []),
                           stdout=log, stderr=subprocess.STDOUT, env=env)
    result = dict(passed=False)
    try:
        deadline = time.monotonic() + 60
        boot = None
        while time.monotonic() < deadline and boot is None:
            try: boot = get('/api/host/bootstrap')
            except Exception: time.sleep(0.3)
        if boot is None: raise RuntimeError('the app did not start serving')
        result['build'] = {k: boot[k] for k in ('version', 'keybardCommit')}
        time.sleep(12)  # the page loads and draws
        state = get('/api/host/state')
        place = window('Keybard · Overlay')
        if place is None: raise RuntimeError('no overlay window on the display')
        result['window'] = place
        result['controls_window'] = window('Keybard · Overlay controls', small=True)
        if args.serial != 'none':
            board = state.get('board') or {}
            result['board'] = dict(valid=state.get('valid'), keys=len(board.get('keylayout', {})), layers=len(board.get('keymap', [])),
                                   device=state.get('device') or state.get('deviceName'))
        # Pointing devices off for both pictures: their motion would differ between them.
        config = dict(state['config'], showPointing=False, pointingPills=False)
        post('/api/host/config', dict(config=config, revision=state['revision']), boot['token'])
        time.sleep(1.5)
        shown = grab()
        post('/api/host/command', dict(op='practice', hidden=list(range(60)), target=None), boot['token'])
        time.sleep(1.0)
        hidden = grab()
        shown.save(args.out / f'{args.name}-display.png')
        crop = (place['X'], max(0, place['Y'] - 40), place['X'] + place['WIDTH'], place['Y'] + place['HEIGHT'])
        shown.crop(crop).save(args.out / f'{args.name}-overlay.png')
        # Where the page draws each key: its drawing is fitted inside the window, centered.
        layout = list(state['board']['keylayout'].values())
        min_x, min_y = min(k['x'] for k in layout), min(k['y'] for k in layout)
        view_w = (max(k['x'] + k['w'] for k in layout) - min_x) * 40 + 8
        view_h = (max(k['y'] + k['h'] for k in layout) - min_y) * 40 + 8
        scale = min(place['WIDTH'] / view_w, place['HEIGHT'] / view_h)
        left = place['X'] + (place['WIDTH'] - view_w * scale) / 2
        top = place['Y'] + (place['HEIGHT'] - view_h * scale) / 2
        keys = [(left + ((k['x'] - min_x) * 40 + 4) * scale, top + ((k['y'] - min_y) * 40 + 4) * scale,
                 left + ((k['x'] - min_x) * 40 + 4 + k['w'] * 40 - 3) * scale, top + ((k['y'] - min_y) * 40 + 4 + k['h'] * 40 - 3) * scale) for k in layout]
        difference = ImageChops.difference(shown, hidden).convert('L').point(lambda v: 255 if v > 24 else 0)
        width, _ = difference.size
        raw = difference.tobytes()
        inside, stray = [0] * len(keys), 0
        for i in range(len(raw)):
            if not raw[i]: continue
            x, y = i % width, i // width
            for n, (l, t, r, b) in enumerate(keys):
                if l - 2 <= x <= r + 2 and t - 2 <= y <= b + 2:
                    inside[n] += 1
                    break
            else:
                stray += 1
        lettered = sum(1 for n in inside if n)
        ok = lettered >= len(keys) * 0.9 and stray <= max(30, sum(inside) * 0.03)
        result.update(keys=len(keys), keys_with_ink=lettered, ink_inside=sum(inside), ink_outside=stray, passed=ok)
        print(f'{"PASS" if ok else "FAIL"} Linux app (WebKitGTK): {len(keys)} keys, legend ink in {lettered}; {sum(inside)} px inside keys, {stray} outside')
    except Exception as e:
        result['error'] = str(e)
        print('FAIL', e)
    finally:
        app.terminate()
        try: app.wait(10)
        except subprocess.TimeoutExpired: app.kill()
        log.close()
        (args.out / f'{args.name}-result.json').write_text(json.dumps(result, indent=2))
    sys.exit(0 if result['passed'] else 1)


if __name__ == '__main__': main()
