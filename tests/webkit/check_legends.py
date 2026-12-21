"""Draws the app's overlay page in WebKit (Safari's engine, which the web views of macOS and
Linux use) and checks from a picture that every key's legend is painted inside its key.

    python tests/webkit/check_legends.py --url http://127.0.0.1:5391/?hostOverlay=1 [--shot out.png]

Needs a running Keybard Overlay to serve the page (any board, or --demo-pointing) and
Playwright with WebKit (`pip install playwright pillow`, `playwright install webkit`).

Why this exists: WebKit paints HTML inside an SVG <foreignObject> at the SVG's corner when
that HTML has a filter, an opacity, clipping or positioning. Keybard's overlay once drew its
legends that way, and on a Mac every legend was piled in the top-left corner over blank
keys, while the page's layout still said each was in its key. Keybard now draws the legends
as HTML over the SVG (its own tests/e2e/overlay_legends_e2e.py checks that); this checks the
Keybard build bundled in the app, in the macOS build.
"""
import argparse
import sys
from pathlib import Path

from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[2]

# Each key's outline on the page.
KEYS = """() => [...document.querySelectorAll('.trainer-legends > div')].map(legend => {
    const r = document.querySelector(`.trainer-surface svg g[data-key-id="${legend.dataset.keyId}"] rect`).getBoundingClientRect();
    return [r.left, r.top, r.right, r.bottom];
})"""
# Takes the legends off the page, so a second picture shows what they added.
HIDE = """() => {
    const style = document.createElement('style');
    style.textContent = '.trainer-legends, .trainer-surface svg foreignObject, .trainer-surface svg text { display: none !important; }';
    document.head.appendChild(style);
}"""


def painted(with_legends, without):
    """The pixels the legends painted: where the two pictures differ."""
    from PIL import Image, ImageChops
    import io
    a, b = (Image.open(io.BytesIO(data)).convert('RGB') for data in (with_legends, without))
    difference = ImageChops.difference(a, b).convert('L').point(lambda v: 255 if v > 24 else 0)
    width, height = difference.size
    data = difference.tobytes()
    return [(i % width, i // width) for i in range(len(data)) if data[i]]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--url', required=True)
    parser.add_argument('--shot')
    parser.add_argument('--engine', default='webkit', choices=['webkit', 'chromium'])
    args = parser.parse_args()
    with sync_playwright() as playwright:
        browser = getattr(playwright, args.engine).launch()
        page = browser.new_page(viewport={'width': 1050, 'height': 320})
        page.goto(args.url)
        page.wait_for_function("document.querySelectorAll('.trainer-legends > div').length >= 40", timeout=30000)
        page.wait_for_timeout(1000)
        keys = page.evaluate(KEYS)
        shot = page.screenshot()
        if args.shot: Path(args.shot).write_bytes(shot)
        page.evaluate(HIDE)
        page.wait_for_timeout(300)
        bare = page.screenshot()
        browser.close()
    # Where the legends' ink is: the layout says they are in their keys either way, so only
    # the picture can tell where WebKit really painted them.
    ink = painted(shot, bare)
    inside = [0] * len(keys)
    stray = 0
    for x, y in ink:
        for i, (left, top, right, bottom) in enumerate(keys):
            if left - 1 <= x <= right + 1 and top - 1 <= y <= bottom + 1:
                inside[i] += 1
                break
        else:
            stray += 1
    lettered = sum(1 for n in inside if n)
    print(f'{args.engine}: {len(keys)} keys with legends; ink in {lettered} of them; '
          f'{sum(inside)} legend pixels inside keys, {stray} outside')
    ok = len(keys) >= 40 and lettered >= len(keys) * 0.8 and stray <= max(20, sum(inside) * 0.02)
    print('PASS: legends are drawn inside their keys' if ok else 'FAIL: legends are not drawn inside their keys')
    sys.exit(0 if ok else 1)


if __name__ == '__main__': main()
