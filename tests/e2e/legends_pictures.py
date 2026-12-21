"""Pictures and a painted-ink check of the overlay's legends on Windows: this app (WebView2) and
the Python Overlay (QtWebEngine), each reading one test board, off-screen.

    python tests/e2e/legends_pictures.py --exe <keybard-overlay.exe> --serial <test board> --out <folder>
        [--python <python.exe with PySide6> --python-overlay <overlay-host folder>
         --web <web build> --web-before <web build to compare with>]

For every picture it also takes one with the legends taken off the page; where the two differ
is where the legends were painted. It reports, per picture, how many keys have legend ink
inside them and how much ink is outside every key, and writes results.json.

Nothing is shown on screen: this app runs with --offscreen and Qt draws to memory. Only the
named board is opened, read-only.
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

sys.path.insert(0, str(Path(__file__).resolve().parent))
from harness import Overlay, View, free_port, remove_folder  # noqa: E402

# Works for both ways Keybard has drawn legends: HTML over the drawing, or inside foreignObject.
KEYS = """() => {
    const layer = [...document.querySelectorAll('.trainer-legends > div')];
    const rect = g => { const r = g.querySelector('rect').getBoundingClientRect(); return [r.left, r.top, r.right, r.bottom]; };
    if (layer.length) return layer.map(l => rect(document.querySelector(`svg g[data-key-id="${l.dataset.keyId}"]`)));
    return [...document.querySelectorAll('svg foreignObject')].map(f => rect(f.parentNode));
}"""
HIDE = """(hide) => {
    let style = document.getElementById('kbo-hide');
    if (!style) { style = document.createElement('style'); style.id = 'kbo-hide'; document.head.appendChild(style); }
    style.textContent = hide ? '.trainer-legends, svg foreignObject, .trainer-surface svg text, .trainer-native-surface svg text { display: none !important; } canvas { visibility: hidden !important; }'
                             : 'canvas { visibility: hidden !important; }';
}"""
READY = "() => document.querySelectorAll('.trainer-legends > div, svg foreignObject').length >= 40"


def shot(view):
    return Image.open(io.BytesIO(__import__('base64').b64decode(view.call('Page.captureScreenshot', format='png')['data']))).convert('RGB')


def measure(view, name, out, results, scale=None):
    """Takes the picture (at a display scale, or as the web view really is) and counts legend ink."""
    if scale:
        # The app zooms the overlay page (to cancel Windows' Text size), and the emulated scale is
        # multiplied by that zoom: ask for what makes the page's own scale come out as wanted.
        view.viewport(1050, 320, scale)
        zoom = view.evaluate('() => devicePixelRatio') / scale
        view.viewport(1050, 320, scale / zoom)
    view.wait_for(READY, timeout=30)
    # A dark page behind the transparent overlay, so light legends show in the saved picture.
    view.evaluate("() => { document.documentElement.style.background = '#20262d'; }")
    view.evaluate(HIDE, False)
    time.sleep(0.6)
    keys = view.evaluate(KEYS)
    ratio = view.evaluate('() => devicePixelRatio')
    picture = shot(view)
    view.evaluate(HIDE, True)
    time.sleep(0.4)
    bare = shot(view)
    view.evaluate(HIDE, False)
    picture.save(out / f'{name}.png')
    px = picture.size[0] / view.evaluate('() => innerWidth')  # picture pixels per CSS pixel
    difference = ImageChops.difference(picture, bare).convert('L').point(lambda v: 255 if v > 24 else 0)
    width, _ = difference.size
    data = difference.tobytes()
    inside, stray = [0] * len(keys), 0
    for i in range(len(data)):
        if not data[i]: continue
        x, y = (i % width) / px, (i // width) / px
        for k, (left, top, right, bottom) in enumerate(keys):
            if left - 1 <= x <= right + 1 and top - 1 <= y <= bottom + 1:
                inside[k] += 1
                break
        else:
            stray += 1
    lettered = sum(1 for n in inside if n)
    ok = len(keys) >= 40 and lettered >= len(keys) * 0.9 and stray <= max(20, sum(inside) * 0.02)
    results[name] = dict(keys=len(keys), keys_with_ink=lettered, ink_inside=sum(inside), ink_outside=stray, page_scale=ratio,
                         size=list(picture.size), passed=ok)
    print(f'{"PASS" if ok else "FAIL"} {name}: {len(keys)} keys with legends, ink in {lettered}; {sum(inside)} px inside keys, {stray} outside; page scale {ratio}')
    if scale: view.real_viewport()
    return picture


def python_overlay(python, source, web, serial, out, name, results):
    data = Path(tempfile.mkdtemp(prefix='kbo-py-'))
    port, debug = free_port(), free_port()
    log = open(data / 'log.txt', 'w')
    process = subprocess.Popen(
        [python, str(Path(__file__).with_name('python_overlay.py')), source, str(data), '--port', str(port), '--no-open', '--assets', str(web)],
        stdout=log, stderr=subprocess.STDOUT,
        env=dict(os.environ, QT_QPA_PLATFORM='offscreen', QTWEBENGINE_REMOTE_DEBUGGING=str(debug), KBO_ONLY_SERIAL=serial))
    try:
        deadline = time.monotonic() + 60
        target = None
        while time.monotonic() < deadline and target is None:
            try:
                with urllib.request.urlopen(f'http://127.0.0.1:{debug}/json', timeout=2) as r:
                    target = next((t for t in json.load(r) if 'hostOverlay' in t.get('url', '')), None)
            except (OSError, ValueError): pass
            time.sleep(0.3)
        if target is None: raise RuntimeError('the Python Overlay page did not appear: ' + (data / 'log.txt').read_text(errors='replace')[-800:])
        view = View(target['webSocketDebuggerUrl'])
        picture = measure(view, name, out, results)
        view.close()
        return picture
    finally:
        process.kill(); process.wait(10); log.close(); remove_folder(data)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--exe', required=True)
    parser.add_argument('--serial', required=True)
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--python')
    parser.add_argument('--python-overlay')
    parser.add_argument('--web', type=Path)
    parser.add_argument('--web-before', type=Path)
    args = parser.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    results = {}

    app = Overlay(serials=(args.serial,), demo=False, exe=args.exe)
    try:
        app.until(lambda: app.state()['valid'] and app.state()['board'], timeout=30, what='board read')
        view = app.page('hostOverlay')
        results['build'] = {k: app.bootstrap[k] for k in ('version', 'keybardCommit')}
        measure(view, 'windows-tauri-as-on-this-pc', args.out, results)
        measure(view, 'windows-tauri-100', args.out, results, scale=1)
        measure(view, 'windows-tauri-150', args.out, results, scale=1.5)
    finally:
        app.quit(); app.cleanup()

    if args.python and args.python_overlay and args.web:
        after = python_overlay(args.python, args.python_overlay, args.web, args.serial, args.out, 'windows-python-qt-with-158', results)
        if args.web_before:
            before = python_overlay(args.python, args.python_overlay, args.web_before, args.serial, args.out, 'windows-python-qt-before', results)
            if before.size == after.size:
                difference = ImageChops.difference(before, after).convert('L')
                histogram = difference.histogram()
                total = before.size[0] * before.size[1]
                results['python_before_and_after'] = dict(pixels=total, differing_by_more_than_24=sum(histogram[25:]), differing_at_all=sum(histogram[1:]))
                print(f'Python Overlay before and after: {sum(histogram[25:])} of {total} pixels differ by more than 24 levels')
    (args.out / 'results.json').write_text(json.dumps(results, indent=2))
    sys.exit(0 if all(r.get('passed', True) for r in results.values() if isinstance(r, dict)) else 1)


if __name__ == '__main__': main()
